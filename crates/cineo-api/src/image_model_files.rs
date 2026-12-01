//! `/api/projects/image-producer/model-files`: the files ComfyUI lists for
//! the Krea 2 model roles, or the local folder scan when the engine is down.

use std::path::Path;
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::image_catalog::{installed, models_root};
use crate::AppState;

const ROLES: [(&str, &str, &str); 3] = [
    ("diffusion_model", "UNETLoader", "unet_name"),
    ("text_encoder", "CLIPLoader", "clip_name"),
    ("vae", "VAELoader", "vae_name"),
];
const FOLDERS: [(&str, &[&str]); 3] = [
    ("diffusion_model", &["diffusion_models", "unet"]),
    ("text_encoder", &["text_encoders", "clip"]),
    ("vae", &["vae"]),
];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelFilesBody {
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
            .take(4096)
            .map(ToString::to_string)
            .collect();
    }
    spec.get(1)
        .and_then(|options| options.get("options"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .take(4096)
        .map(ToString::to_string)
        .collect()
}

fn known_variants() -> std::collections::HashMap<String, std::collections::HashMap<String, String>>
{
    let spec = cineo_contracts::krea2_render_spec_v2();
    let mut out = std::collections::HashMap::new();
    if let Some(files) = spec.get("files").and_then(Value::as_object) {
        for (role, entries) in files {
            let mut known = std::collections::HashMap::new();
            if let Some(entries) = entries.as_array() {
                for entry in entries {
                    if let (Some(name), Some(variant)) = (
                        entry.get("name").and_then(Value::as_str),
                        entry.get("variant").and_then(Value::as_str),
                    ) {
                        known.insert(name.to_string(), variant.to_string());
                    }
                }
            }
            out.insert(role.clone(), known);
        }
    }
    out
}

fn rows(
    known: &std::collections::HashMap<String, std::collections::HashMap<String, String>>,
    role: &str,
    names: Vec<String>,
    models: Option<&Path>,
) -> Vec<Value> {
    let mut names: Vec<String> = names
        .into_iter()
        .filter(|name| {
            known
                .get(role)
                .is_some_and(|known| known.contains_key(name))
                || installed(models, role, name)
        })
        .collect();
    names.sort_by_key(|name| name.to_lowercase());
    names.dedup();
    names
        .into_iter()
        .map(|name| {
            let variant = known.get(role).and_then(|known| known.get(&name));
            let mut row = Map::new();
            row.insert("name".to_string(), Value::String(name.clone()));
            row.insert("known".to_string(), Value::Bool(variant.is_some()));
            if let Some(variant) = variant {
                row.insert("variant".to_string(), Value::String(variant.clone()));
            }
            Value::Object(row)
        })
        .collect()
}

fn local_lists(models: Option<&Path>) -> Map<String, Value> {
    let mut lists = Map::new();
    let Some(models) = models else {
        for (role, _, _) in ROLES {
            lists.insert(role.to_string(), Value::Array(Vec::new()));
        }
        return lists;
    };
    for (role, folders) in FOLDERS {
        let mut names = Vec::new();
        for folder in folders {
            let Ok(entries) = std::fs::read_dir(models.join(folder)) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(metadata) = entry.metadata() else {
                    continue;
                };
                if metadata.is_file() && !metadata.file_type().is_symlink() {
                    if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
                        names.push(name.to_string());
                    }
                }
            }
        }
        lists.insert(role.to_string(), json!(names));
    }
    lists
}

pub async fn model_files(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ModelFilesBody>,
) -> Response {
    if body
        .schema
        .as_deref()
        .is_some_and(|schema| schema != "studio.image-producer-operation/1")
        || body
            .kind
            .as_deref()
            .is_some_and(|kind| kind != "image_producer_model_files")
    {
        return invalid();
    }
    let _ = body.refresh;
    let known = known_variants();
    let models = models_root(&state);
    let origin = state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
    let live = match cineo_generation::ComfyClient::new(&origin) {
        Ok(client) => {
            let mut lists = Map::new();
            let mut failed = false;
            for (role, class_name, field) in ROLES {
                match client.object_info(class_name).await {
                    Ok(body) => {
                        lists.insert(
                            role.to_string(),
                            json!(loader_options(&body, class_name, field)),
                        );
                    }
                    Err(_) => {
                        failed = true;
                        break;
                    }
                }
            }
            if failed {
                None
            } else {
                Some(lists)
            }
        }
        Err(_) => None,
    };
    let Some(lists) = live else {
        let local = local_lists(models.as_deref());
        let mut rows_out = Map::new();
        for (role, _, _) in ROLES {
            let names = local
                .get(role)
                .and_then(Value::as_array)
                .map(|names| {
                    names
                        .iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            rows_out.insert(
                role.to_string(),
                Value::Array(rows(&known, role, names, models.as_deref())),
            );
        }
        return Json(json!({
            "schema": "studio.image-model-files/1",
            "state": "unreachable",
            "roles": null,
            "local": rows_out
        }))
        .into_response();
    };
    let mut roles = Map::new();
    for (role, _, _) in ROLES {
        let names = lists
            .get(role)
            .and_then(Value::as_array)
            .map(|names| {
                names
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        roles.insert(
            role.to_string(),
            Value::Array(rows(&known, role, names, models.as_deref())),
        );
    }
    Json(json!({
        "schema": "studio.image-model-files/1",
        "state": "ready",
        "roles": roles
    }))
    .into_response()
}
