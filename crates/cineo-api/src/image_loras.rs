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
