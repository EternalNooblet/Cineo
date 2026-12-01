//! `/api/projects/image-producer/loras`: the engine's LoRA list plus the
//! builder catalog, with the local installation state.

use std::path::Path;
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::image_catalog::models_root;
use crate::lora_library::{self, LoraLibrary};
use crate::AppState;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LorasBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    refresh: bool,
}

fn error_response(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": message}})),
    )
        .into_response()
}

fn invalid() -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({"error": {"code": "invalid_request", "message": "The image request is invalid."}})),
    )
        .into_response()
}

fn loader_options(body: &Value, class_name: &str, field: &str) -> Vec<String> {
    let Some(spec) = body
        .get(class_name)
        .and_then(|info| info.get("input"))
        .and_then(|input| input.get("required"))
        .and_then(|required| required.get(field))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    if let Some(first) = spec.first().and_then(Value::as_array) {
        return first
            .iter()
            .filter_map(Value::as_str)
            .map(ToString::to_string)
            .collect();
    }
    spec.get(1)
        .and_then(|options| options.get("options"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(ToString::to_string)
        .collect()
}

fn catalog_loras() -> Map<String, Value> {
    let catalog = cineo_contracts::image_builder_catalog();
    let mut out = Map::new();
    if let Some(options) = catalog.get("options").and_then(Value::as_array) {
        for option in options {
            let Some(file) = option.get("file").and_then(Value::as_str) else {
                continue;
            };
            if option.get("axis").and_then(Value::as_str) == Some("lora") {
                out.insert(file.to_string(), option.clone());
            }
        }
    }
    out
}

fn installed(models: Option<&Path>, name: &str) -> bool {
    let Some(models) = models else {
        return false;
    };
    models.join("loras").join(name).is_file()
}

fn lora_rows(models: Option<&Path>, names: Vec<String>) -> Vec<Value> {
    let catalog = catalog_loras();
    let mut rows: Vec<Value> = Vec::new();
    for name in names {
        let known = catalog.get(&name);
        let is_installed = installed(models, &name);
        if !is_installed && known.is_none() {
            continue;
        }
        let stem = name
            .rsplit('/')
            .next()
            .unwrap_or(&name)
            .trim_end_matches(".safetensors");
        let label = known
            .and_then(|known| known.get("label"))
            .and_then(Value::as_str)
            .unwrap_or(stem);
        let mut row = Map::new();
        row.insert("name".to_string(), Value::String(name.clone()));
        row.insert("installed".to_string(), Value::Bool(is_installed));
        row.insert("known".to_string(), Value::Bool(known.is_some()));
        row.insert(
            "label".to_string(),
            Value::String(label.chars().take(120).collect()),
        );
        row.insert("base_model".to_string(), Value::String(String::new()));
        row.insert("triggers".to_string(), json!([]));
        row.insert("has_preview".to_string(), Value::Bool(false));
        row.insert("civitai".to_string(), Value::String("none".to_string()));
        row.insert(
            "folder".to_string(),
            Value::String(
                name.rsplit_once('/')
                    .map(|(folder, _)| folder.to_string())
                    .unwrap_or_default(),
            ),
        );
        if let Some(known) = known {
            for key in ["key", "catalog_thumb", "strength"] {
                if let Some(value) = known.get(key) {
                    row.insert(key.to_string(), value.clone());
                }
            }
        }
        rows.push(Value::Object(row));
    }
    rows.sort_by(|left, right| {
        let known = |row: &Value| row.get("known").and_then(Value::as_bool).unwrap_or(false);
        let label = |row: &Value| {
            row.get("label")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_lowercase()
        };
        (!known(left))
            .cmp(&!known(right))
            .then_with(|| label(left).cmp(&label(right)))
    });
    rows
}

pub(crate) async fn live_names(state: &AppState) -> Option<Vec<String>> {
    let origin = state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
    let client = cineo_generation::ComfyClient::new(&origin).ok()?;
    let mut names: Vec<String> = Vec::new();
    for class_name in ["LoraLoader", "LoraLoaderModelOnly"] {
        match client.object_info(class_name).await {
            Ok(value) => {
                for name in loader_options(&value, class_name, "lora_name") {
                    if !names.contains(&name) {
                        names.push(name);
                    }
                }
            }
            Err(_) if class_name == "LoraLoader" => return None,
            Err(_) => {}
        }
    }
    Some(names)
}

fn lora_root_for(state: &AppState) -> Option<std::path::PathBuf> {
    Some(models_root(state)?.join("loras"))
}

fn row_for(
    library: &LoraLibrary,
    models: Option<&Path>,
    name: &str,
    known: Option<&Value>,
) -> Value {
    let root = models.map(|models| models.join("loras"));
    let path = root
        .as_deref()
        .and_then(|root| lora_library::lora_file(root, name));
    let local = path
        .as_deref()
        .map(|path| library.local(path))
        .unwrap_or_else(|| serde_json::json!({"triggers": [], "base_model": "", "has_preview": false, "sources": []}));
    let record = path
        .as_deref()
        .and_then(|path| library.civitai_cached(path));
    let mut triggers = record
        .as_ref()
        .and_then(|record| record.get("triggers"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if triggers.is_empty() {
        triggers = local
            .get("triggers")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
    }
    let stem = name
        .rsplit('/')
        .next()
        .unwrap_or(name)
        .trim_end_matches(".safetensors");
    let label = known
        .and_then(|known| known.get("label"))
        .and_then(Value::as_str)
        .or_else(|| {
            record
                .as_ref()
                .and_then(|record| record.get("model_name"))
                .and_then(Value::as_str)
        })
        .or_else(|| local.get("model_name").and_then(Value::as_str))
        .unwrap_or(stem);
    let mut row = Map::new();
    row.insert("name".to_string(), Value::String(name.to_string()));
    row.insert("installed".to_string(), Value::Bool(path.is_some()));
    row.insert("known".to_string(), Value::Bool(known.is_some()));
    row.insert(
        "label".to_string(),
        Value::String(label.chars().take(120).collect()),
    );
    row.insert(
        "base_model".to_string(),
        Value::String(
            record
                .as_ref()
                .and_then(|record| record.get("base_model"))
                .and_then(Value::as_str)
                .or_else(|| local.get("base_model").and_then(Value::as_str))
                .unwrap_or("")
                .chars()
                .take(80)
                .collect(),
        ),
    );
    row.insert(
        "triggers".to_string(),
        json!(triggers.into_iter().take(24).collect::<Vec<_>>()),
    );
    row.insert(
        "has_preview".to_string(),
        Value::Bool(
            local.get("has_preview").and_then(Value::as_bool) == Some(true)
                || record
                    .as_ref()
                    .and_then(|record| record.get("examples"))
                    .and_then(Value::as_array)
                    .is_some_and(|examples| !examples.is_empty()),
        ),
    );
    row.insert(
        "civitai".to_string(),
        Value::String(lora_library::civitai_state(record.as_ref()).to_string()),
    );
    row.insert(
        "folder".to_string(),
        Value::String(
            name.rsplit_once('/')
                .map(|(folder, _)| folder.to_string())
                .unwrap_or_default(),
        ),
    );
    if let Some(known) = known {
        for key in ["key", "catalog_thumb", "strength"] {
            if let Some(value) = known.get(key) {
                row.insert(key.to_string(), value.clone());
            }
        }
    } else if let Some(strength) = local.get("strength") {
        if strength.is_f64() {
            row.insert("strength".to_string(), strength.clone());
        }
    }
    Value::Object(row)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoraThumbsBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    kind: Option<String>,
    names: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoraInfoBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    kind: Option<String>,
    name: String,
    #[serde(default)]
    fetch: bool,
}

fn check_loras_schema(schema: Option<&str>, kind: Option<&str>, expected: &str) -> bool {
    schema.is_none_or(|schema| schema == "studio.image-producer-operation/1")
        && kind.is_none_or(|kind| kind == expected)
}

pub async fn thumbs(
    State(state): State<Arc<AppState>>,
    Json(body): Json<LoraThumbsBody>,
) -> Response {
    if !check_loras_schema(
        body.schema.as_deref(),
        body.kind.as_deref(),
        "image_producer_lora_thumbs",
    ) || body.names.is_empty()
        || body.names.len() > 60
    {
        return invalid();
    }
    let catalog = catalog_loras();
    let live = live_names(&state).await;
    let library = LoraLibrary::open(&state);
    let models = models_root(&state);
    let mut out = Map::new();
    for name in body.names {
        if !lora_library::name_ok(&name) {
            continue;
        }
        let allowed =
            catalog.contains_key(&name) || live.as_ref().is_some_and(|names| names.contains(&name));
        if !allowed {
            continue;
        }
        let lora_path = models
            .as_deref()
            .and_then(|models| lora_library::lora_file(&models.join("loras"), &name));
        let thumb = lora_path.as_deref().and_then(|path| library.thumb(path));
        out.insert(name, thumb.map(Value::String).unwrap_or(Value::Null));
    }
    Json(json!({"thumbs": out})).into_response()
}

pub async fn info(State(state): State<Arc<AppState>>, Json(body): Json<LoraInfoBody>) -> Response {
    if !check_loras_schema(
        body.schema.as_deref(),
        body.kind.as_deref(),
        "image_producer_lora_info",
    ) || !lora_library::name_ok(&body.name)
    {
        return invalid();
    }
    let catalog = catalog_loras();
    let live = live_names(&state).await;
    let allowed = catalog.contains_key(&body.name)
        || live
            .as_ref()
            .is_some_and(|names| names.contains(&body.name));
    if !allowed {
        return error_response(
            StatusCode::NOT_FOUND,
            "lora_unknown",
            &format!("The image engine does not list the LoRA {}", body.name),
        );
    }
    let Some(root) = lora_root_for(&state) else {
        return error_response(
            StatusCode::NOT_FOUND,
            "lora_not_installed",
            "This LoRA file is not installed",
        );
    };
    let Some(path) = lora_library::lora_file(&root, &body.name) else {
        return error_response(
            StatusCode::NOT_FOUND,
            "lora_not_installed",
            "This LoRA file is not installed",
        );
    };
    let library = LoraLibrary::open(&state);
    let mut fetch_error = None;
    if body.fetch {
        if let Err(error) = library.fetch_civitai(&path).await {
            fetch_error = Some(json!({"code": error.code, "message": error.message}));
        }
    }
    let known = catalog.get(&body.name);
    let row = row_for(&library, models_root(&state).as_deref(), &body.name, known);
    let local = library.local(&path);
    let record = library.civitai_cached(&path);
    let mut examples = Vec::new();
    if let Some(record) = &record {
        if let Some(items) = record.get("examples").and_then(Value::as_array) {
            for item in items {
                let index = item.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let Some(src) = record
                    .get("sha256")
                    .and_then(Value::as_str)
                    .and_then(|digest| library.example_data_url(digest, index))
                else {
                    continue;
                };
                examples.push(json!({
                    "src": src,
                    "prompt": item.get("prompt").cloned().unwrap_or(Value::String(String::new())),
                    "width": item.get("width").cloned().unwrap_or(Value::Null),
                    "height": item.get("height").cloned().unwrap_or(Value::Null)
                }));
            }
        }
    }
    let mut answer = row.as_object().cloned().unwrap_or_default();
    answer.insert(
        "thumb".to_string(),
        library
            .thumb(&path)
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    answer.insert("examples".to_string(), Value::Array(examples));
    answer.insert(
        "description".to_string(),
        Value::String(
            record
                .as_ref()
                .and_then(|record| record.get("description"))
                .and_then(Value::as_str)
                .or_else(|| local.get("description").and_then(Value::as_str))
                .unwrap_or("")
                .chars()
                .take(2000)
                .collect(),
        ),
    );
    answer.insert(
        "model_name".to_string(),
        Value::String(
            record
                .as_ref()
                .and_then(|record| record.get("model_name"))
                .and_then(Value::as_str)
                .or_else(|| local.get("model_name").and_then(Value::as_str))
                .unwrap_or("")
                .to_string(),
        ),
    );
    answer.insert(
        "version_name".to_string(),
        Value::String(
            record
                .as_ref()
                .and_then(|record| record.get("version_name"))
                .and_then(Value::as_str)
                .or_else(|| local.get("version_name").and_then(Value::as_str))
                .unwrap_or("")
                .to_string(),
        ),
    );
    answer.insert(
        "tags".to_string(),
        local.get("tags").cloned().unwrap_or_else(|| json!([])),
    );
    answer.insert(
        "sources".to_string(),
        local.get("sources").cloned().unwrap_or_else(|| json!([])),
    );
    answer.insert(
        "link".to_string(),
        lora_library::civitai_link(record.as_ref(), &local)
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    answer.insert(
        "fetched_at".to_string(),
        record
            .as_ref()
            .and_then(|record| record.get("fetched_at"))
            .cloned()
            .unwrap_or(Value::Null),
    );
    answer.insert(
        "schema".to_string(),
        Value::String("studio.image-lora-info/1".to_string()),
    );
    if let Some(fetch_error) = fetch_error {
        answer.insert("fetch_error".to_string(), fetch_error);
    }
    Json(Value::Object(answer)).into_response()
}

pub async fn loras(State(state): State<Arc<AppState>>, Json(body): Json<LorasBody>) -> Response {
    if body
        .schema
        .as_deref()
        .is_some_and(|schema| schema != "studio.image-producer-operation/1")
        || body
            .kind
            .as_deref()
            .is_some_and(|kind| kind != "image_producer_loras")
    {
        return invalid();
    }
    let _ = body.refresh;
    let models = models_root(&state);
    let origin = state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
    let live = match cineo_generation::ComfyClient::new(&origin) {
        Ok(client) => {
            let mut names: Vec<String> = Vec::new();
            let mut failed = false;
            for class_name in ["LoraLoader", "LoraLoaderModelOnly"] {
                match client.object_info(class_name).await {
                    Ok(value) => {
                        for name in loader_options(&value, class_name, "lora_name") {
                            if !names.contains(&name) {
                                names.push(name);
                            }
                        }
                    }
                    Err(_) if class_name == "LoraLoader" => {
                        failed = true;
                        break;
                    }
                    Err(_) => {}
                }
            }
            if failed {
                None
            } else {
                Some(names)
            }
        }
        Err(_) => None,
    };
    let (state_name, rows) = match live {
        Some(mut names) => {
            for name in catalog_loras().keys() {
                if !names.contains(name) {
                    names.push(name.clone());
                }
            }
            ("ready", lora_rows(models.as_deref(), names))
        }
        None => (
            "unreachable",
            lora_rows(models.as_deref(), catalog_loras().keys().cloned().collect()),
        ),
    };
    Json(json!({
        "schema": "studio.image-loras/1",
        "state": state_name,
        "loras": rows
    }))
    .into_response()
}
