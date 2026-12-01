//! `/api/image/upscale/capabilities`: SeedVR2 choices plus live engine and
//! model readiness from ComfyUI's `/object_info` (the shared upscale probe).

use std::sync::Arc;

use axum::extract::State;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use crate::AppState;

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

pub async fn capabilities(State(state): State<Arc<AppState>>) -> Response {
    let mut body = base();
    let health = crate::image_upscale::engine_health(&state)
        .await
        .unwrap_or_else(|()| json!({"state": "unreachable"}));
    let available = health.get("state").and_then(Value::as_str) == Some("ready_static");
    let reason = if available {
        Value::Null
    } else if health.get("state").and_then(Value::as_str) == Some("unreachable") {
        Value::String("The image engine is not running".to_string())
    } else {
        Value::String(format!(
            "Missing {}",
            crate::image_upscale::health_missing(&health).join(", ")
        ))
    };
    body["available"] = Value::Bool(available);
    body["health"] = health;
    body["reason"] = reason;
    ([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}
