//! `/api/image/upscale`: validate a SeedVR2 upscale of an owned picture and
//! answer the engine state. The picture, owner, source hash and request are
//! fully checked here; the graph submission itself is not part of this slice,
//! so a running engine with every class and file answers a finite
//! `upscale_unavailable` instead of recording a job it did not submit.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::AppState;

use crate::image_edit_source::{self, ImageEditSource};

const SCHEMA: &str = "studio.image-upscale-request/1";
const MODEL_FILE: &str = "seedvr2_7b_int8_convrot.safetensors";
const VAE_FILE: &str = "seedvr2_ema_vae_fp16.safetensors";
const FACTORS: [u64; 2] = [2, 4];
const TILE_SIZES: [u64; 4] = [256, 512, 768, 1024];
const TILE_OVERLAPS: [u64; 2] = [64, 128];
const COLOR_CORRECTIONS: [&str; 4] = ["lab", "wavelet", "adain", "none"];
const LONG_EDGE_MIN: u64 = 512;
const OUTPUT_MAX_SIDE: u64 = 8192;
const OUTPUT_MAX_PIXELS: u64 = 8192 * 8192;
const SEED_MAX: u64 = 4_294_967_295;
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

#[derive(Debug, Deserialize)]
pub struct UpscaleBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    owner_scope: String,
    operation_id: String,
    source: ImageEditSource,
    #[serde(default)]
    factor: Option<Value>,
    #[serde(default)]
    long_edge: Option<Value>,
    #[serde(default)]
    tile_size: Option<Value>,
    #[serde(default)]
    tile_overlap: Option<Value>,
    #[serde(default)]
    color_correction: Option<Value>,
    #[serde(default)]
    seed: Option<Value>,
}

fn invalid(message: &str) -> Response {
    image_edit_source::failure(StatusCode::UNPROCESSABLE_ENTITY, "invalid_upscale", message)
}

fn even(value: u64) -> u64 {
    value - (value % 2)
}

fn output_size(
    (width, height): (u64, u64),
    mode: &str,
    factor: Option<u64>,
    long_edge: Option<u64>,
) -> (u64, u64) {
    let (tw, th) = if mode == "factor" {
        let factor = factor.unwrap_or(2);
        (
            (width as f64 * factor as f64).round_ties_even() as u64,
            (height as f64 * factor as f64).round_ties_even() as u64,
        )
    } else if height > width {
        let edge = long_edge.unwrap_or(LONG_EDGE_MIN);
        (
            ((width as f64 / height as f64) * edge as f64).round_ties_even() as u64,
            edge,
        )
    } else if width > height {
        let edge = long_edge.unwrap_or(LONG_EDGE_MIN);
        (
            edge,
            ((height as f64 / width as f64) * edge as f64).round_ties_even() as u64,
        )
    } else {
        let edge = long_edge.unwrap_or(LONG_EDGE_MIN);
        (edge, edge)
    };
    (even(tw), even(th))
}

fn choice_u64(value: Option<&Value>, choices: &[u64]) -> Option<u64> {
    let value = value?;
    if value.is_boolean() {
        return None;
    }
    let number = value.as_u64()?;
    choices.iter().copied().find(|choice| *choice == number)
}

fn choice_text(value: Option<&Value>, choices: &[&str]) -> Option<String> {
    let value = value?.as_str()?;
    choices
        .iter()
        .find(|choice| **choice == value)
        .map(|choice| (*choice).to_string())
}

fn normalize(body: &UpscaleBody, size: (u64, u64)) -> Result<(), String> {
    let factor = body.factor.as_ref();
    let long_edge = body.long_edge.as_ref();
    if factor.is_some() == long_edge.is_some() {
        return Err(
            "Upscale needs exactly one of a factor (2 or 4) or a target long edge".to_string(),
        );
    }
    let (mode, factor, long_edge) = if let Some(factor) = factor {
        let Some(factor) = choice_u64(Some(factor), &FACTORS) else {
            return Err("The factor is 2 or 4".to_string());
        };
        ("factor", Some(factor), None)
    } else {
        let Some(value) = long_edge.and_then(Value::as_u64) else {
            return Err(format!(
                "The long edge is an even number from {LONG_EDGE_MIN} to {OUTPUT_MAX_SIDE}"
            ));
        };
        if !(LONG_EDGE_MIN..=OUTPUT_MAX_SIDE).contains(&value) || value % 2 != 0 {
            return Err(format!(
                "The long edge is an even number from {LONG_EDGE_MIN} to {OUTPUT_MAX_SIDE}"
            ));
        }
        if value <= size.0.max(size.1) {
            return Err("The long edge must be larger than the picture's".to_string());
        }
        ("long_edge", None, Some(value))
    };
    if let Some(value) = body.tile_size.as_ref() {
        if choice_u64(Some(value), &TILE_SIZES).is_none() {
            return Err("Tile size must be one of 256, 512, 768, 1024".to_string());
        }
    }
    if let Some(value) = body.tile_overlap.as_ref() {
        if choice_u64(Some(value), &TILE_OVERLAPS).is_none() {
            return Err("Tile overlap must be one of 64, 128".to_string());
        }
    }
    if let Some(value) = body.color_correction.as_ref() {
        if choice_text(Some(value), &COLOR_CORRECTIONS).is_none() {
            return Err("Color correction must be one of lab, wavelet, adain, none".to_string());
        }
    }
    if let Some(value) = body.seed.as_ref() {
        if value.as_u64().filter(|seed| *seed <= SEED_MAX).is_none() {
            return Err("The seed is invalid".to_string());
        }
    }
    let (width, height) = output_size(size, mode, factor, long_edge);
    if width > OUTPUT_MAX_SIDE
        || height > OUTPUT_MAX_SIDE
        || width * height > OUTPUT_MAX_PIXELS
        || width.min(height) < 16
    {
        return Err(format!(
            "The upscaled picture would be {width} x {height}; at most {OUTPUT_MAX_SIDE} per side"
        ));
    }
    Ok(())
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

fn static_health(info: &Map<String, Value>) -> Value {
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
        && !options(&Value::Object(info.clone()), "VAELoader", "vae_name")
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

async fn engine_health(state: &AppState) -> Result<Value, ()> {
    if crate::comfy_status(state)
        .await
        .get("reachable")
        .and_then(Value::as_bool)
        != Some(true)
    {
        return Err(());
    }
    let origin = state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
    let client = cineo_generation::ComfyClient::new(&origin).map_err(|_| ())?;
    let mut info = Map::new();
    for class_name in CLASSES {
        let body = client.object_info(class_name).await.map_err(|_| ())?;
        if let Some(value) = body.get(class_name).filter(|value| value.is_object()) {
            info.insert(class_name.to_string(), value.clone());
        }
    }
    Ok(static_health(&info))
}

fn engine_unreachable(state: &AppState) -> Response {
    image_edit_source::failure(
        StatusCode::SERVICE_UNAVAILABLE,
        "comfyui_unreachable",
        &crate::comfy::unreachable_reason(&state.config),
    )
}

pub async fn submit(State(state): State<Arc<AppState>>, Json(body): Json<UpscaleBody>) -> Response {
    if body.schema.as_deref() != Some(SCHEMA)
        || !crate::valid_owner_scope(&body.owner_scope)
        || !image_edit_source::valid_operation_id(&body.operation_id)
        || body
            .source
            .image_producer_job_id
            .as_deref()
            .is_some_and(|id| {
                id.len() != 39
                    || !id.starts_with("imgjob_")
                    || !id[7..]
                        .bytes()
                        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
            })
        || body
            .source
            .revision_id
            .as_deref()
            .is_some_and(|id| !image_edit_source::valid_revision_id(id))
        || body
            .source
            .sha256
            .as_deref()
            .is_some_and(|sha| !image_edit_source::valid_sha256(sha))
    {
        return invalid("The upscale request is invalid");
    }
    let source =
        match image_edit_source::resolve(&state.layout.home, &body.owner_scope, &body.source) {
            Ok(source) => source,
            Err(error) => return image_edit_source::source_response(error),
        };
    let Some(width) = source.artifact.get("width").and_then(Value::as_u64) else {
        return image_edit_source::failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "image_state_unavailable",
            "Image state is unavailable",
        );
    };
    let Some(height) = source.artifact.get("height").and_then(Value::as_u64) else {
        return image_edit_source::failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "image_state_unavailable",
            "Image state is unavailable",
        );
    };
    if let Err(message) = normalize(&body, (width, height)) {
        return invalid(&message);
    }
    let health = match engine_health(&state).await {
        Ok(health) => health,
        Err(()) => return engine_unreachable(&state),
    };
    if health.get("state").and_then(Value::as_str) != Some("ready_static") {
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
        return image_edit_source::failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "upscale_not_ready",
            &format!(
                "The image engine cannot upscale: missing {}",
                missing.join(", ")
            ),
        );
    }
    // The SeedVR2 submission (upload, graph, ledger row, publication) is not
    // part of this slice: answer the fact instead of fabricating a job.
    image_edit_source::failure(
        StatusCode::SERVICE_UNAVAILABLE,
        "upscale_unavailable",
        "The SeedVR2 upscale renderer is not available in this build",
    )
    .into_response()
}
