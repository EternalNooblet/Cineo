//! `/api/image/upscale`: upscale one owned picture with the local SeedVR2 7B
//! through ComfyUI, record it as an ordinary Image producer job and answer the
//! `studio.image-upscale-operation/1` status the Python route answers.
//!
//! Ported from `core/dashboard/routes/image/upscale_1.py` and
//! `core/dashboard/generation/image_upscale.py`: the same validation, graph,
//! engine probe, idempotency key, snapshot claim and finite failures. The
//! picture is uploaded to ComfyUI's temp folder; the completed output is
//! published by the existing `/projects/image-producer/status` publisher.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::image_edit_source::{self, ImageEditSource};
use crate::image_state;
use crate::AppState;

const SCHEMA: &str = "studio.image-upscale-request/1";
const SNAPSHOT_SCHEMA: &str = "studio.image-upscale/1";
const TARGET_ID: &str = "filmsuite-seedvr2-upscale-v1";
const OUTPUT_NODE: &str = "11";
const MODEL_FILE: &str = "seedvr2_7b_int8_convrot.safetensors";
const VAE_FILE: &str = "seedvr2_ema_vae_fp16.safetensors";
const MODEL_LABEL: &str = "SeedVR2 7B";
const FACTORS: [u64; 2] = [2, 4];
const TILE_SIZES: [u64; 4] = [256, 512, 768, 1024];
const TILE_OVERLAPS: [u64; 2] = [64, 128];
const COLOR_CORRECTIONS: [&str; 4] = ["lab", "wavelet", "adain", "none"];
const DEFAULT_TILE_SIZE: u64 = 512;
const DEFAULT_TILE_OVERLAP: u64 = 128;
const DEFAULT_COLOR_CORRECTION: &str = "lab";
const DEFAULT_SEED: u64 = 42;
const LONG_EDGE_MIN: u64 = 512;
const OUTPUT_MAX_SIDE: u64 = 8192;
const OUTPUT_MAX_PIXELS: u64 = 8192 * 8192;
const SOURCE_MAX_SIDE: u64 = 16_384;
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
const READY_TTL: Duration = Duration::from_secs(120);
const NOT_READY_TTL: Duration = Duration::from_secs(10);
const SNAPSHOT_KEYS: [&str; 13] = [
    "schema",
    "source_job_id",
    "source_sha256",
    "source_size",
    "image",
    "mode",
    "factor",
    "long_edge",
    "tile_size",
    "tile_overlap",
    "color_correction",
    "model",
    "vae",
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

#[derive(Debug)]
struct Settings {
    mode: &'static str,
    factor: Option<u64>,
    long_edge: Option<u64>,
    tile_size: u64,
    tile_overlap: u64,
    color_correction: String,
    seed: u64,
    width: u64,
    height: u64,
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
struct UpscaleError {
    code: &'static str,
    message: String,
}

impl UpscaleError {
    fn invalid(message: &str) -> Self {
        Self {
            code: "invalid_upscale",
            message: message.to_string(),
        }
    }

    fn too_large(message: String) -> Self {
        Self {
            code: "upscale_too_large",
            message,
        }
    }
}

fn hex_digest(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn invalid(message: &str) -> Response {
    image_edit_source::failure(StatusCode::UNPROCESSABLE_ENTITY, "invalid_upscale", message)
}

fn upscale_failure(error: &UpscaleError) -> Response {
    image_edit_source::failure(StatusCode::UNPROCESSABLE_ENTITY, error.code, &error.message)
}

fn state_unavailable() -> Response {
    image_edit_source::failure(
        StatusCode::INTERNAL_SERVER_ERROR,
        "image_state_unavailable",
        "Image state is unavailable",
    )
}

fn upload_name(source_sha256: &str) -> String {
    format!("filmsuite-upscale-{}.png [temp]", &source_sha256[..32])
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
        let factor = factor.unwrap_or(2) as f64;
        (
            (width as f64 * factor).round_ties_even() as u64,
            (height as f64 * factor).round_ties_even() as u64,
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

fn label(mode: &str, factor: Option<u64>, long_edge: Option<u64>) -> String {
    if mode == "factor" {
        format!("Upscale {}x", factor.unwrap_or(2))
    } else {
        format!("Upscale to {} px", long_edge.unwrap_or(LONG_EDGE_MIN))
    }
}

/// JSON numbers that are whole are the integers the Python contract compares
/// with `==`; booleans are never numbers here.
fn integral(value: &Value) -> Option<u64> {
    if value.is_boolean() {
        return None;
    }
    if let Some(number) = value.as_u64() {
        return Some(number);
    }
    let number = value.as_f64()?;
    if number.is_finite() && number >= 0.0 && number.fract() == 0.0 {
        return Some(number as u64);
    }
    None
}

fn raw_from_body(body: &UpscaleBody) -> Map<String, Value> {
    let mut raw = Map::new();
    for (key, value) in [
        ("factor", &body.factor),
        ("long_edge", &body.long_edge),
        ("tile_size", &body.tile_size),
        ("tile_overlap", &body.tile_overlap),
        ("color_correction", &body.color_correction),
        ("seed", &body.seed),
    ] {
        if let Some(value) = value {
            if !value.is_null() {
                raw.insert(key.to_string(), value.clone());
            }
        }
    }
    raw
}

fn choice(
    raw: &Map<String, Value>,
    key: &str,
    allowed: &[u64],
    default: u64,
    text: &str,
) -> Result<u64, UpscaleError> {
    let Some(value) = raw.get(key) else {
        return Ok(default);
    };
    let Some(number) = integral(value).filter(|number| allowed.contains(number)) else {
        return Err(UpscaleError::invalid(text));
    };
    Ok(number)
}

fn normalize_request(
    raw: &Map<String, Value>,
    source_size: (u64, u64),
) -> Result<Settings, UpscaleError> {
    let factor = raw.get("factor").filter(|value| !value.is_null());
    let long_edge = raw.get("long_edge").filter(|value| !value.is_null());
    if factor.is_some() == long_edge.is_some() {
        return Err(UpscaleError::invalid(
            "Upscale needs exactly one of a factor (2 or 4) or a target long edge",
        ));
    }
    let (mode, factor, long_edge) = if let Some(value) = factor {
        let Some(factor) = integral(value).filter(|factor| FACTORS.contains(factor)) else {
            return Err(UpscaleError::invalid("The factor is 2 or 4"));
        };
        ("factor", Some(factor), None)
    } else {
        let Some(value) = long_edge.and_then(Value::as_u64) else {
            return Err(UpscaleError::invalid(&format!(
                "The long edge is an even number from {LONG_EDGE_MIN} to {OUTPUT_MAX_SIDE}"
            )));
        };
        if !(LONG_EDGE_MIN..=OUTPUT_MAX_SIDE).contains(&value) || value % 2 != 0 {
            return Err(UpscaleError::invalid(&format!(
                "The long edge is an even number from {LONG_EDGE_MIN} to {OUTPUT_MAX_SIDE}"
            )));
        }
        if value <= source_size.0.max(source_size.1) {
            return Err(UpscaleError::invalid(
                "The long edge must be larger than the picture's",
            ));
        }
        ("long_edge", None, Some(value))
    };
    let tile_size = choice(
        raw,
        "tile_size",
        &TILE_SIZES,
        DEFAULT_TILE_SIZE,
        "Tile size must be one of 256, 512, 768, 1024",
    )?;
    let tile_overlap = choice(
        raw,
        "tile_overlap",
        &TILE_OVERLAPS,
        DEFAULT_TILE_OVERLAP,
        "Tile overlap must be one of 64, 128",
    )?;
    let color_correction = match raw.get("color_correction") {
        None => DEFAULT_COLOR_CORRECTION.to_string(),
        Some(value) => {
            let Some(value) = value
                .as_str()
                .filter(|value| COLOR_CORRECTIONS.contains(value))
            else {
                return Err(UpscaleError::invalid(
                    "Color correction must be one of lab, wavelet, adain, none",
                ));
            };
            value.to_string()
        }
    };
    let seed = match raw.get("seed") {
        None => DEFAULT_SEED,
        Some(value) => value
            .as_u64()
            .filter(|seed| *seed <= SEED_MAX)
            .ok_or_else(|| UpscaleError::invalid("The seed is invalid"))?,
    };
    let (width, height) = output_size(source_size, mode, factor, long_edge);
    if width > OUTPUT_MAX_SIDE
        || height > OUTPUT_MAX_SIDE
        || width * height > OUTPUT_MAX_PIXELS
        || width.min(height) < 16
    {
        return Err(UpscaleError::too_large(format!(
            "The upscaled picture would be {width} x {height}; at most {OUTPUT_MAX_SIDE} per side"
        )));
    }
    Ok(Settings {
        mode,
        factor,
        long_edge,
        tile_size,
        tile_overlap,
        color_correction,
        seed,
        width,
        height,
    })
}

struct GraphInput<'a> {
    image: &'a str,
    mode: &'a str,
    factor: Option<u64>,
    long_edge: Option<u64>,
    tile_size: u64,
    tile_overlap: u64,
    color_correction: &'a str,
    model: &'a str,
    vae: &'a str,
}

fn graph(up: &GraphInput<'_>, seed: u64) -> Value {
    let resize = if up.mode == "factor" {
        json!({
            "resize_type": "scale by multiplier",
            "resize_type.multiplier": up.factor.unwrap_or(2) as f64
        })
    } else {
        json!({
            "resize_type": "scale longer dimension",
            "resize_type.longer_size": up.long_edge.unwrap_or(LONG_EDGE_MIN)
        })
    };
    let mut resize_inputs = Map::new();
    resize_inputs.insert("input".to_string(), json!(["1", 0]));
    if let Some(object) = resize.as_object() {
        for (key, value) in object {
            resize_inputs.insert(key.clone(), value.clone());
        }
    }
    resize_inputs.insert("scale_method".to_string(), json!("lanczos"));
    let tiles = json!({
        "tile_size": up.tile_size,
        "overlap": up.tile_overlap,
        "temporal_size": 64,
        "temporal_overlap": 8
    });
    let mut encode_inputs = Map::new();
    encode_inputs.insert("pixels".to_string(), json!(["3", 0]));
    encode_inputs.insert("vae".to_string(), json!(["5", 0]));
    if let Some(object) = tiles.as_object() {
        for (key, value) in object {
            encode_inputs.insert(key.clone(), value.clone());
        }
    }
    let mut decode_inputs = Map::new();
    decode_inputs.insert("samples".to_string(), json!(["8", 0]));
    decode_inputs.insert("vae".to_string(), json!(["5", 0]));
    if let Some(object) = tiles.as_object() {
        for (key, value) in object {
            decode_inputs.insert(key.clone(), value.clone());
        }
    }
    json!({
        "1": {"class_type": "LoadImage", "inputs": {"image": up.image}},
        "2": {"class_type": "ResizeImageMaskNode", "inputs": resize_inputs},
        "3": {"class_type": "SeedVR2Preprocess", "inputs": {"resized_images": ["2", 0]}},
        "4": {"class_type": "UNETLoader", "inputs": {"unet_name": up.model, "weight_dtype": "default"}},
        "5": {"class_type": "VAELoader", "inputs": {"vae_name": up.vae}},
        "6": {"class_type": "VAEEncodeTiled", "inputs": encode_inputs},
        "7": {"class_type": "SeedVR2Conditioning", "inputs": {"model": ["4", 0], "vae_conditioning": ["6", 0]}},
        "8": {"class_type": "KSampler", "inputs": {
            "model": ["4", 0], "positive": ["7", 0], "negative": ["7", 1], "latent_image": ["6", 0],
            "seed": seed, "steps": 1, "cfg": 1.0, "sampler_name": "euler", "scheduler": "simple", "denoise": 1.0
        }},
        "9": {"class_type": "VAEDecodeTiled", "inputs": decode_inputs},
        "10": {"class_type": "SeedVR2PostProcessing", "inputs": {
            "images": ["9", 0], "original_resized_images": ["2", 0],
            "color_correction_method": up.color_correction
        }},
        OUTPUT_NODE: {"class_type": "PreviewImage", "inputs": {"images": ["10", 0]}}
    })
}

fn shape_graph(mode: &str, factor: Option<u64>, long_edge: Option<u64>) -> Value {
    graph(
        &GraphInput {
            image: "{image}",
            mode,
            factor,
            long_edge,
            tile_size: DEFAULT_TILE_SIZE,
            tile_overlap: DEFAULT_TILE_OVERLAP,
            color_correction: DEFAULT_COLOR_CORRECTION,
            model: MODEL_FILE,
            vae: VAE_FILE,
        },
        0,
    )
}

fn capability_manifest() -> Value {
    json!({
        "schema": SNAPSHOT_SCHEMA,
        "target_id": TARGET_ID,
        "classes": CLASSES,
        "model": MODEL_FILE,
        "vae": VAE_FILE,
        "outputs": {"image": {"node_id": OUTPUT_NODE, "key": "images", "type": "temp"}}
    })
}

fn capability_sha() -> &'static str {
    static SHA: OnceLock<String> = OnceLock::new();
    SHA.get_or_init(|| hex_digest(image_edit_source::canonical(&capability_manifest()).as_bytes()))
}

fn graph_sha() -> &'static str {
    static SHA: OnceLock<String> = OnceLock::new();
    SHA.get_or_init(|| {
        hex_digest(image_edit_source::canonical(&shape_graph("factor", Some(2), None)).as_bytes())
    })
}

fn graph_long_edge_sha() -> &'static str {
    static SHA: OnceLock<String> = OnceLock::new();
    SHA.get_or_init(|| {
        hex_digest(
            image_edit_source::canonical(&shape_graph("long_edge", None, Some(4096))).as_bytes(),
        )
    })
}

fn valid_hex64(value: &str) -> bool {
    value.len() == 64 && image_edit_source::valid_sha256(value)
}

fn intent_for(
    source_job_id: &str,
    source_sha256: &str,
    source_size: (u64, u64),
    settings: &Settings,
) -> Value {
    json!({
        "schema": SNAPSHOT_SCHEMA,
        "source_job_id": source_job_id,
        "source_sha256": source_sha256,
        "source_size": [source_size.0, source_size.1],
        "image": upload_name(source_sha256),
        "mode": settings.mode,
        "factor": settings.factor,
        "long_edge": settings.long_edge,
        "tile_size": settings.tile_size,
        "tile_overlap": settings.tile_overlap,
        "color_correction": settings.color_correction,
        "model": MODEL_FILE,
        "vae": VAE_FILE
    })
}

fn build_snapshot(
    intent: &Value,
    settings: &Settings,
    basis: &Value,
    policy: &Value,
) -> Result<Value, UpscaleError> {
    let Some(up) = intent.as_object() else {
        return Err(UpscaleError::invalid("upscale-shape"));
    };
    let keys: HashSet<&str> = up.keys().map(String::as_str).collect();
    if keys != SNAPSHOT_KEYS.into_iter().collect() {
        return Err(UpscaleError::invalid("upscale-shape"));
    }
    if up.get("schema").and_then(Value::as_str) != Some(SNAPSHOT_SCHEMA)
        || !matches!(
            up.get("mode").and_then(Value::as_str),
            Some("factor" | "long_edge")
        )
    {
        return Err(UpscaleError::invalid("upscale-shape"));
    }
    if up
        .get("source_job_id")
        .and_then(Value::as_str)
        .is_none_or(|value| !image_edit_source::valid_job_id(value))
    {
        return Err(UpscaleError::invalid("upscale-source"));
    }
    let Some(source_sha256) = up
        .get("source_sha256")
        .and_then(Value::as_str)
        .filter(|value| valid_hex64(value))
    else {
        return Err(UpscaleError::invalid("upscale-sha256"));
    };
    if up.get("image").and_then(Value::as_str) != Some(upload_name(source_sha256).as_str()) {
        return Err(UpscaleError::invalid("upscale-image"));
    }
    let Some(size) = up.get("source_size").and_then(Value::as_array) else {
        return Err(UpscaleError::invalid("upscale-source-size"));
    };
    if size.len() != 2
        || size.iter().any(|value| {
            value
                .as_u64()
                .is_none_or(|value| !(1..=SOURCE_MAX_SIDE).contains(&value))
        })
    {
        return Err(UpscaleError::invalid("upscale-source-size"));
    }
    if up.get("model").and_then(Value::as_str) != Some(MODEL_FILE)
        || up.get("vae").and_then(Value::as_str) != Some(VAE_FILE)
    {
        return Err(UpscaleError::invalid("upscale-files"));
    }
    let mode = up.get("mode").and_then(Value::as_str).unwrap_or_default();
    let factor = up.get("factor").cloned().unwrap_or(Value::Null);
    let long_edge = up.get("long_edge").cloned().unwrap_or(Value::Null);
    if (mode == "factor" && !long_edge.is_null()) || (mode == "long_edge" && !factor.is_null()) {
        return Err(UpscaleError::invalid("upscale-mode"));
    }
    let mut raw = Map::new();
    for key in ["tile_size", "tile_overlap", "color_correction"] {
        raw.insert(key.to_string(), up.get(key).cloned().unwrap_or(Value::Null));
    }
    raw.insert("seed".to_string(), json!(settings.seed));
    raw.insert(
        if mode == "factor" {
            "factor"
        } else {
            "long_edge"
        }
        .to_string(),
        if mode == "factor" { factor } else { long_edge },
    );
    let normalized = normalize_request(
        &raw,
        (size[0].as_u64().unwrap_or(0), size[1].as_u64().unwrap_or(0)),
    )?;
    if (normalized.width, normalized.height) != (settings.width, settings.height) {
        return Err(UpscaleError::invalid("upscale-output-size"));
    }
    let label = label(
        mode,
        up.get("factor").and_then(Value::as_u64),
        up.get("long_edge").and_then(Value::as_u64),
    );
    let graph = graph(
        &GraphInput {
            image: up.get("image").and_then(Value::as_str).unwrap_or_default(),
            mode,
            factor: up.get("factor").and_then(Value::as_u64),
            long_edge: up.get("long_edge").and_then(Value::as_u64),
            tile_size: normalized.tile_size,
            tile_overlap: normalized.tile_overlap,
            color_correction: &normalized.color_correction,
            model: MODEL_FILE,
            vae: VAE_FILE,
        },
        settings.seed,
    );
    Ok(json!({
        "operation": "upscale",
        "target_id": TARGET_ID,
        "artist_input": {
            "prompt": label,
            "seed": settings.seed,
            "width": settings.width,
            "height": settings.height
        },
        "effective_input": {"upscale": intent, "graph": graph},
        "context_basis": basis,
        "attach_policy": policy,
        "capability_manifest_sha256": capability_sha(),
        "api_graph_sha256": if mode == "factor" { graph_sha() } else { graph_long_edge_sha() }
    }))
}

fn recipe(snapshot: &Value) -> Value {
    let up = snapshot
        .pointer("/effective_input/upscale")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let artist = snapshot
        .get("artist_input")
        .cloned()
        .unwrap_or_else(|| json!({}));
    json!({
        "operation": "upscale",
        "model": MODEL_LABEL,
        "model_file": up.get("model").cloned().unwrap_or(Value::Null),
        "vae_file": up.get("vae").cloned().unwrap_or(Value::Null),
        "label": label(
            up.get("mode").and_then(Value::as_str).unwrap_or_default(),
            up.get("factor").and_then(Value::as_u64),
            up.get("long_edge").and_then(Value::as_u64)
        ),
        "mode": up.get("mode").cloned().unwrap_or(Value::Null),
        "factor": up.get("factor").cloned().unwrap_or(Value::Null),
        "long_edge": up.get("long_edge").cloned().unwrap_or(Value::Null),
        "tile_size": up.get("tile_size").cloned().unwrap_or(Value::Null),
        "tile_overlap": up.get("tile_overlap").cloned().unwrap_or(Value::Null),
        "color_correction": up.get("color_correction").cloned().unwrap_or(Value::Null),
        "seed": artist.get("seed").cloned().unwrap_or(Value::Null),
        "parent_sha256": up.get("source_sha256").cloned().unwrap_or(Value::Null),
        "parent_job_id": up.get("source_job_id").cloned().unwrap_or(Value::Null),
        "source_size": up.get("source_size").cloned().unwrap_or(Value::Null),
        "width": artist.get("width").cloned().unwrap_or(Value::Null),
        "height": artist.get("height").cloned().unwrap_or(Value::Null)
    })
}

fn upscale_answer(
    owner_scope: &str,
    operation_id: &str,
    job: &Value,
    source_job_id: &str,
    replayed: bool,
) -> Value {
    let snapshot = job.get("request_snapshot").cloned().unwrap_or(Value::Null);
    let recipe = recipe(&snapshot);
    let mut answer = json!({
        "schema": "studio.image-upscale-operation/1",
        "kind": "image_upscale_status",
        "owner_scope": owner_scope,
        "operation_id": operation_id,
        "image_producer_job_id": job.get("image_producer_job_id").cloned().unwrap_or(Value::Null),
        "state": job.get("state").cloned().unwrap_or(Value::Null),
        "replayed": replayed,
        "source": {
            "image_producer_job_id": source_job_id,
            "sha256": recipe.get("parent_sha256").cloned().unwrap_or(Value::Null)
        },
        "width": recipe.get("width").cloned().unwrap_or(Value::Null),
        "height": recipe.get("height").cloned().unwrap_or(Value::Null),
        "upscale": recipe,
        "history": {
            "label": format!(
                "{} · {}",
                recipe.get("label").and_then(Value::as_str).unwrap_or_default(),
                MODEL_LABEL
            ),
            "kind": "upscale",
            "parent_sha256": recipe.get("parent_sha256").cloned().unwrap_or(Value::Null)
        },
        "poll": {"route": "/projects/image-producer/status", "job_key": "image_producer_job_id"}
    });
    for optional in ["failure_reason", "quarantine_reason"] {
        if let Some(value) = job
            .get(optional)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
        {
            answer[optional] = Value::String(value.to_string());
        }
    }
    answer
}

// --- engine health ----------------------------------------------------------------------------

fn options(info: &Map<String, Value>, class_name: &str, field: &str) -> Vec<String> {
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

pub(crate) fn static_health(info: &Map<String, Value>) -> Value {
    let mut missing_classes: Vec<&str> = CLASSES
        .iter()
        .filter(|name| !info.get(**name).is_some_and(Value::is_object))
        .copied()
        .collect();
    missing_classes.sort_unstable();
    let mut missing_files = Vec::new();
    if !missing_classes.contains(&"UNETLoader")
        && !options(info, "UNETLoader", "unet_name")
            .iter()
            .any(|name| name == MODEL_FILE)
    {
        missing_files.push(MODEL_FILE);
    }
    if !missing_classes.contains(&"VAELoader")
        && !options(info, "VAELoader", "vae_name")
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

struct Probe {
    until: Instant,
    health: Value,
}

fn probes() -> &'static Mutex<HashMap<String, Probe>> {
    static PROBES: OnceLock<Mutex<HashMap<String, Probe>>> = OnceLock::new();
    PROBES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The SeedVR2 classes and both model files from `/object_info`, cached for
/// 120 s when ready and 10 s when not. A down engine is never cached, so the
/// next call asks again exactly like the Python probe.
pub(crate) async fn engine_health(state: &AppState) -> Result<Value, ()> {
    let origin = state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
    if let Ok(cache) = probes().lock() {
        if let Some(probe) = cache.get(&origin) {
            if Instant::now() < probe.until {
                return Ok(probe.health.clone());
            }
        }
    }
    let client = cineo_generation::ComfyClient::new(&origin).map_err(|_| ())?;
    let mut info = Map::new();
    for class_name in CLASSES {
        match client.object_info_optional(class_name).await {
            Ok(Some(body)) => {
                if let Some(value) = body.get(class_name).filter(|value| value.is_object()) {
                    info.insert(class_name.to_string(), value.clone());
                }
            }
            Ok(None) => {}
            Err(_) => return Err(()),
        }
    }
    let health = static_health(&info);
    let ttl = if health.get("state").and_then(Value::as_str) == Some("ready_static") {
        READY_TTL
    } else {
        NOT_READY_TTL
    };
    if let Ok(mut cache) = probes().lock() {
        cache.insert(
            origin,
            Probe {
                until: Instant::now() + ttl,
                health: health.clone(),
            },
        );
    }
    Ok(health)
}

pub(crate) fn health_missing(health: &Value) -> Vec<String> {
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
    missing
}

fn engine_unreachable(state: &AppState) -> Response {
    image_edit_source::failure(
        StatusCode::SERVICE_UNAVAILABLE,
        "comfyui_unreachable",
        &crate::comfy::unreachable_reason(&state.config),
    )
}

fn valid_source(source: &ImageEditSource) -> bool {
    source
        .image_producer_job_id
        .as_deref()
        .is_none_or(image_edit_source::valid_job_id)
        && source
            .revision_id
            .as_deref()
            .is_none_or(image_edit_source::valid_revision_id)
        && source
            .sha256
            .as_deref()
            .is_none_or(image_edit_source::valid_sha256)
}

fn basis_home(
    source: &image_edit_source::SourceJob,
) -> Option<(String, String, String, Option<String>)> {
    let basis = source
        .job
        .pointer("/request_snapshot/context_basis")
        .or_else(|| source.job.get("context_basis"))?;
    let context_id = basis.get("context_id")?.as_str()?.to_string();
    let work_id = basis.get("work_id")?.as_str()?.to_string();
    let basis_kind = basis.get("basis_kind")?.as_str()?.to_string();
    let revision_id = basis
        .get("revision_id")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    Some((context_id, work_id, basis_kind, revision_id))
}

fn claim_basis(claim: &Value) -> Value {
    json!({
        "context_id": claim.get("context_id").cloned().unwrap_or(Value::Null),
        "work_id": claim.get("work_id").cloned().unwrap_or(Value::Null),
        "basis_kind": claim.get("basis_kind").cloned().unwrap_or(Value::Null),
        "revision_id": claim.get("revision_id").cloned().unwrap_or(Value::Null),
        "draft_generation": claim.get("draft_generation").cloned().unwrap_or(Value::Null),
        "basis_content_sha256": claim.get("basis_content_sha256").cloned().unwrap_or(Value::Null)
    })
}

fn attach_policy(claim: &Value, basis: &Value) -> Value {
    let revision_id = basis.get("revision_id").and_then(Value::as_str);
    let mut policy = json!({
        "mode": if revision_id.is_some() { "specified" } else { "current" },
        "owner_token": claim.get("owner_token").cloned().unwrap_or(Value::Null),
        "expected_revision": claim.get("expected_revision").cloned().unwrap_or(Value::Null)
    });
    if revision_id.is_some() {
        policy["context_id"] = basis.get("context_id").cloned().unwrap_or(Value::Null);
        policy["work_id"] = basis.get("work_id").cloned().unwrap_or(Value::Null);
        policy["revision_id"] = basis.get("revision_id").cloned().unwrap_or(Value::Null);
    }
    policy
}

fn idempotency_key(owner_scope: &str, operation_id: &str) -> String {
    format!(
        "imgop_{}",
        &hex_digest(format!("upscale:{owner_scope}:{operation_id}").as_bytes())[..32]
    )
}

fn previous_matches(previous: &Value, intent: &Value, seed: u64) -> bool {
    let Some(prior) = previous.get("request_snapshot") else {
        return false;
    };
    prior.pointer("/effective_input/upscale") == Some(intent)
        && prior.pointer("/artist_input/seed").and_then(Value::as_u64) == Some(seed)
}

pub async fn submit(State(state): State<Arc<AppState>>, Json(body): Json<UpscaleBody>) -> Response {
    if body.schema.as_deref() != Some(SCHEMA)
        || !crate::valid_owner_scope(&body.owner_scope)
        || !image_edit_source::valid_operation_id(&body.operation_id)
        || !valid_source(&body.source)
    {
        return invalid("The upscale request is invalid");
    }
    let source =
        match image_edit_source::resolve(&state.layout.home, &body.owner_scope, &body.source) {
            Ok(source) => source,
            Err(error) => return image_edit_source::source_response(error),
        };
    let Some(width) = source.artifact.get("width").and_then(Value::as_u64) else {
        return state_unavailable();
    };
    let Some(height) = source.artifact.get("height").and_then(Value::as_u64) else {
        return state_unavailable();
    };
    let settings = match normalize_request(&raw_from_body(&body), (width, height)) {
        Ok(settings) => settings,
        Err(error) => return upscale_failure(&error),
    };
    let Some(source_sha256) = source
        .artifact
        .get("artifact_sha256")
        .and_then(Value::as_str)
        .filter(|sha| valid_hex64(sha))
    else {
        return state_unavailable();
    };
    let intent = intent_for(&source.job_id, source_sha256, (width, height), &settings);
    let key = idempotency_key(&body.owner_scope, &body.operation_id);
    let previous = cineo_generation::find_image_job_by_idempotency_key(&state.layout.home, &key);
    if let Some(previous) = previous {
        let context_id = previous
            .pointer("/request_snapshot/context_basis/context_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if image_state::require_owned(&state.layout.home, context_id, &body.owner_scope).is_err() {
            return image_edit_source::picture_unknown();
        }
        if !previous_matches(&previous, &intent, settings.seed) {
            return image_edit_source::failure(
                StatusCode::CONFLICT,
                "idempotency_conflict",
                "This operation id was already used for another upscale",
            );
        }
        return Json(upscale_answer(
            &body.owner_scope,
            &body.operation_id,
            &previous,
            &source.job_id,
            true,
        ))
        .into_response();
    }
    let health = match engine_health(&state).await {
        Ok(health) => health,
        Err(()) => return engine_unreachable(&state),
    };
    if health.get("state").and_then(Value::as_str) != Some("ready_static") {
        return image_edit_source::failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "upscale_not_ready",
            &format!(
                "The image engine cannot upscale: missing {}",
                health_missing(&health).join(", ")
            ),
        );
    }
    let (context_id, work_id, basis_kind, revision_id) =
        if let Some(revision_id) = body.source.revision_id.as_deref() {
            let Some((context_id, work_id)) =
                image_state::revision_home(&state.layout.home, &body.owner_scope, revision_id)
            else {
                return state_unavailable();
            };
            (
                context_id,
                work_id,
                "saved_revision".to_string(),
                Some(revision_id.to_string()),
            )
        } else {
            let Some((context_id, work_id, basis_kind, revision_id)) = basis_home(&source) else {
                return state_unavailable();
            };
            (context_id, work_id, basis_kind, revision_id)
        };
    if image_state::context(&state.layout.home, &context_id).is_err() {
        let operation = source
            .job
            .pointer("/request_snapshot/operation")
            .and_then(Value::as_str);
        if operation != Some("import")
            || image_state::ensure_imported_context(
                &state.layout.home,
                &body.owner_scope,
                &context_id,
                &work_id,
            )
            .is_err()
        {
            return state_unavailable();
        }
    }
    let claim = match image_state::load_current_owner(
        &state.layout.home,
        &body.owner_scope,
        &context_id,
        &work_id,
        &basis_kind,
        revision_id.as_deref(),
    ) {
        Ok(claim) => claim,
        Err(_) => return state_unavailable(),
    };
    let basis = claim_basis(&claim);
    let policy = attach_policy(&claim, &basis);
    let snapshot = match build_snapshot(&intent, &settings, &basis, &policy) {
        Ok(snapshot) => snapshot,
        Err(_) => return invalid("The upscale request is invalid"),
    };
    let Some(source_png) = cineo_media::read_picture(&state.layout.home, &source.job_id) else {
        return state_unavailable();
    };
    if hex_digest(&source_png) != source_sha256 {
        return state_unavailable();
    }
    let origin = state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
    let client = match cineo_generation::ComfyClient::new(&origin) {
        Ok(client) => client,
        Err(_) => return engine_unreachable(&state),
    };
    let upload_name = intent
        .get("image")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let filename = upload_name.strip_suffix(" [temp]").unwrap_or(upload_name);
    let stored = match client.upload_image(&source_png, filename).await {
        Ok(stored) => stored,
        Err(error) if error.code == "unreachable" => return engine_unreachable(&state),
        Err(_) => {
            return image_edit_source::failure(
                StatusCode::BAD_GATEWAY,
                "edit_upload_failed",
                "The image engine did not take the picture",
            )
        }
    };
    if stored != upload_name {
        return image_edit_source::failure(
            StatusCode::BAD_GATEWAY,
            "edit_upload_failed",
            "The image engine did not take the picture",
        );
    }
    let snapshot_sha = hex_digest(cineo_generation::canonical_snapshot(&snapshot).as_bytes());
    let graph_sha = if settings.mode == "factor" {
        graph_sha()
    } else {
        graph_long_edge_sha()
    };
    // Record the row before the provider boundary is crossed. A refused or
    // ambiguous submit then keeps Python's snapshot in a quarantined row
    // instead of leaving the caller with a bare 502 and no ledger evidence.
    let (started, fresh) = match cineo_generation::begin_image_job(
        &state.layout.home,
        &cineo_generation::ImageJobStart {
            owner_scope: &body.owner_scope,
            idempotency_key: &key,
            request_snapshot: &snapshot,
            target_id: TARGET_ID,
            capability_manifest_sha256: capability_sha(),
            api_graph_sha256: graph_sha,
        },
    ) {
        Ok(pair) => pair,
        Err(error) => {
            return image_edit_source::failure(
                StatusCode::SERVICE_UNAVAILABLE,
                &error.code,
                &error.message,
            )
        }
    };
    if !fresh {
        return Json(upscale_answer(
            &body.owner_scope,
            &body.operation_id,
            &started,
            &source.job_id,
            true,
        ))
        .into_response();
    }
    let job_id = started
        .get("image_producer_job_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let graph = snapshot
        .pointer("/effective_input/graph")
        .cloned()
        .unwrap_or(Value::Null);
    let extra = json!({"studio": {
        "provider_id": "local-comfyui",
        "image_producer_job_id": job_id,
        "client_request_id": key,
        "target_id": TARGET_ID,
        "request_snapshot_sha256": snapshot_sha,
        "capability_manifest_sha256": capability_sha(),
        "api_graph_sha256": graph_sha
    }});
    let prompt_id = match client.submit_extra(&graph, &key, extra).await {
        Ok(prompt_id) => prompt_id,
        Err(_) => {
            let Some(job) =
                cineo_generation::mark_image_job_submit_unresolved(&state.layout.home, &job_id)
            else {
                return image_edit_source::failure(
                    StatusCode::BAD_GATEWAY,
                    "upscale_submit_failed",
                    "The image engine did not take the prompt",
                );
            };
            return Json(upscale_answer(
                &body.owner_scope,
                &body.operation_id,
                &job,
                &source.job_id,
                false,
            ))
            .into_response();
        }
    };
    let job = match cineo_generation::bind_image_job_prompt(&state.layout.home, &job_id, &prompt_id)
    {
        Some(job) => job,
        None => {
            let Some(job) =
                cineo_generation::mark_image_job_submit_unresolved(&state.layout.home, &job_id)
            else {
                return image_edit_source::failure(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "ledger_unavailable",
                    "The image job could not be recorded",
                );
            };
            return Json(upscale_answer(
                &body.owner_scope,
                &body.operation_id,
                &job,
                &source.job_id,
                false,
            ))
            .into_response();
        }
    };
    Json(upscale_answer(
        &body.owner_scope,
        &body.operation_id,
        &job,
        &source.job_id,
        false,
    ))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_manifest_and_graph_hashes_match() {
        assert_eq!(
            capability_sha(),
            "fcdc407a4b006c1be38cb322da08c33b0ccbd7315b24ecad41c0870184d0c250"
        );
        assert_eq!(
            graph_sha(),
            "05f4c87de9cb012b2f9ec694e88b2590dfe07aecd114016ffcd28b88d2e45e4b"
        );
        assert_eq!(
            graph_long_edge_sha(),
            "fa1a46f0f613dd2ad60ceb13fb7e16536aef4039de6bfb0f0434036e4f065456"
        );
    }

    #[test]
    fn output_size_follows_the_nodes_rules() {
        assert_eq!(output_size((32, 32), "factor", Some(2), None), (64, 64));
        assert_eq!(
            output_size((100, 50), "long_edge", None, Some(512)),
            (512, 256)
        );
        assert_eq!(
            output_size((50, 100), "long_edge", None, Some(512)),
            (256, 512)
        );
        assert_eq!(output_size((33, 33), "factor", Some(4), None), (132, 132));
    }

    #[test]
    fn health_names_missing_classes_and_both_files() {
        let mut info = Map::new();
        for class_name in CLASSES {
            info.insert(class_name.to_string(), json!({"input": {"required": {}}}));
        }
        let health = static_health(&info);
        assert_eq!(health["state"], "missing");
        assert_eq!(health["missing_classes"], json!([]));
        assert_eq!(health["missing_files"], json!([MODEL_FILE, VAE_FILE]));

        let mut info = Map::new();
        info.insert(
            "UNETLoader".to_string(),
            json!({"input": {"required": {"unet_name": [[MODEL_FILE]]}}}),
        );
        info.insert(
            "VAELoader".to_string(),
            json!({"input": {"required": {"vae_name": [[VAE_FILE]]}}}),
        );
        for class_name in CLASSES {
            info.entry(class_name.to_string())
                .or_insert_with(|| json!({"input": {"required": {}}}));
        }
        let health = static_health(&info);
        assert_eq!(health["state"], "ready_static");
        assert_eq!(health["missing_classes"], json!([]));
        assert_eq!(health["missing_files"], json!([]));
    }

    #[test]
    fn normalization_refuses_the_python_limits() {
        let mut raw = Map::new();
        raw.insert("factor".to_string(), json!(4));
        let too_large = normalize_request(&raw, (4096, 4096)).unwrap_err();
        assert_eq!(too_large.code, "upscale_too_large");
        assert_eq!(
            too_large.message,
            "The upscaled picture would be 16384 x 16384; at most 8192 per side"
        );

        let mut raw = Map::new();
        raw.insert("long_edge".to_string(), json!(512));
        assert_eq!(
            normalize_request(&raw, (1024, 512)).unwrap_err().message,
            "The long edge must be larger than the picture's"
        );

        let mut raw = Map::new();
        raw.insert("factor".to_string(), json!(2));
        raw.insert("tile_size".to_string(), json!(1000));
        assert_eq!(
            normalize_request(&raw, (32, 32)).unwrap_err().message,
            "Tile size must be one of 256, 512, 768, 1024"
        );

        let mut raw = Map::new();
        raw.insert("factor".to_string(), json!(2));
        raw.insert("seed".to_string(), json!(true));
        assert_eq!(
            normalize_request(&raw, (32, 32)).unwrap_err().message,
            "The seed is invalid"
        );
    }
}
