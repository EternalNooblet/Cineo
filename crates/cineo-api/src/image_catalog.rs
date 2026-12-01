//! `/api/projects/image-producer/catalog`: the bundled builder catalog with
//! the sampling and Krea 2 render-spec contracts.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::AppState;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageCatalogBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    #[serde(default)]
    kind: Option<String>,
}

pub(crate) fn models_root(state: &AppState) -> Option<PathBuf> {
    if let Some(folder) = state
        .config
        .setting("comfy_models")
        .filter(|value| !value.trim().is_empty())
    {
        return Some(PathBuf::from(folder));
    }
    state.config.comfy_root().map(|root| root.join("models"))
}

pub(crate) fn installed(models: Option<&Path>, role: &str, name: &str) -> bool {
    let Some(models) = models else {
        return false;
    };
    let folders: &[&str] = match role {
        "diffusion_model" => &["diffusion_models", "unet"],
        "text_encoder" => &["text_encoders", "clip"],
        "vae" => &["vae"],
        _ => &[],
    };
    folders
        .iter()
        .any(|folder| models.join(folder).join(name).is_file())
}

pub async fn catalog(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ImageCatalogBody>,
) -> Response {
    if body
        .schema
        .as_deref()
        .is_some_and(|schema| schema != "studio.image-producer-operation/1")
        || body
            .kind
            .as_deref()
            .is_some_and(|kind| kind != "image_producer_catalog")
    {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": {"code": "invalid_request", "message": "The image request is invalid."}})),
        )
            .into_response();
    }
    let mut payload = cineo_contracts::image_builder_catalog();
    let render_spec = cineo_contracts::krea2_render_spec_v2();
    payload["sampling"] = json!({
        "samplers": render_spec["samplers"],
        "schedulers": render_spec["schedulers"],
        "batch_max": 1
    });
    let models = models_root(&state);
    let mut render_spec = render_spec;
    if let Some(files) = render_spec.get_mut("files").and_then(Value::as_object_mut) {
        for (role, entries) in files.iter_mut() {
            if let Some(entries) = entries.as_array_mut() {
                for entry in entries {
                    let name = entry
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    entry["installed"] = Value::Bool(installed(models.as_deref(), role, &name));
                }
            }
        }
    }
    payload["render_spec_v2"] = render_spec;
    Json(payload).into_response()
}
