//! `/api/image/upscale/capabilities`: SeedVR2 choices plus live engine and
//! model readiness from ComfyUI's `/object_info`.

use std::sync::Arc;

use axum::extract::State;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use crate::AppState;

const CLASSES: [&str; 11] = [
    "KSampler",
    "LoadImage",
    "PreviewImage",
    "ResizeImageMaskNode",
    "SeedVR2Conditioning",
    "SeedVR2PostProcessing",
    "SeedVR2Preprocess",
    "UNETLoader",
    "VAEDecodeTiled",
    "VAEEncodeTiled",
    "VAELoader",
];
const MODEL_FILE: &str = "seedvr2_7b_int8_convrot.safetensors";
const VAE_FILE: &str = "seedvr2_ema_vae_fp16.safetensors";

fn base() -> Value {
    json!({
        "schema": "studio.image-upscale-capabilities/1",
        "request_schema": "studio.image-upscale-request/1",
        "model": "SeedVR2 7B",
        "factors": [2, 4],
        "long_edge": {"min": 512, "max": 8192, "step": 2},
        "output_max_side": 8192,
        "tile_size": {"options": [256, 512, 768, 1024], "default": 512},
        "tile_overlap": {"options": [64, 128], "default": 128},
        "color_correction": {"options": ["lab", "wavelet", "adain", "none"], "default": "lab"}
    })
}

fn options(info: &Value, class_name: &str, field: &str) -> Vec<String> {
    let Some(spec) = info
        .get(class_name)
        .and_then(|value| value.get("input"))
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
        .and_then(|value| value.get("options"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(ToString::to_string)
        .collect()
}

async fn health(state: &AppState) -> Value {
    let comfy = crate::comfy_status(state).await;
    if comfy.get("reachable").and_then(Value::as_bool) != Some(true) {
        return json!({"state": "unreachable"});
    }
    let origin = state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
    let Ok(client) = cineo_generation::ComfyClient::new(&origin) else {
        return json!({"state": "unreachable"});
    };
    let mut info = serde_json::Map::new();
    for class_name in CLASSES {
        if let Ok(body) = client.object_info(class_name).await {
            if let Some(value) = body.get(class_name) {
                info.insert(class_name.to_string(), value.clone());
            }
        }
    }
    let missing_classes: Vec<&str> = CLASSES
        .iter()
        .filter(|name| !info.get(**name).is_some_and(Value::is_object))
        .copied()
        .collect();
    let mut missing_files = Vec::new();
    if !missing_classes.contains(&"UNETLoader")
        && !options(&Value::Object(info.clone()), "UNETLoader", "unet_name")
            .iter()
            .any(|name| name == MODEL_FILE)
    {
        missing_files.push(MODEL_FILE);
    }
    if !missing_classes.contains(&"VAELoader")
        && !options(&Value::Object(info), "VAELoader", "vae_name")
            .iter()
            .any(|name| name == VAE_FILE)
    {
        missing_files.push(VAE_FILE);
    }
    json!({
        "state": if missing_classes.is_empty() && missing_files.is_empty() { "ready_static" } else { "missing" },
        "missing_classes": missing_classes,
        "missing_files": missing_files,
        "inference_tested": false
    })
}

pub async fn capabilities(State(state): State<Arc<AppState>>) -> Response {
    let mut body = base();
    let health = health(&state).await;
    let available = health.get("state").and_then(Value::as_str) == Some("ready_static");
    let reason = if available {
        Value::Null
    } else if health.get("state").and_then(Value::as_str) == Some("unreachable") {
        Value::String("The image engine is not running".to_string())
    } else {
        let mut missing: Vec<String> = health
            .get("missing_classes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(ToString::to_string)
            .collect();
        missing.extend(
            health
                .get("missing_files")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(ToString::to_string),
        );
        Value::String(format!("Missing {}", missing.join(", ")))
    };
    body["available"] = Value::Bool(available);
    body["health"] = health;
    body["reason"] = reason;
    ([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}
