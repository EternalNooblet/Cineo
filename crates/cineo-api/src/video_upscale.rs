//! `/api/generation/take/upscale/settings`: the RelayVSR choices, the
//! project's remembered settings and (for a take) the concrete plan.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::AppState;

const TARGET_ID: &str = "relayvsr-video-upscale-v1";
const SCHEMA: &str = "studio.video-upscale-settings/1";
const DEFAULTS_DETAIL: f64 = 0.5;
const SEED_MAX: i64 = 4_294_967_295;
const SIDE_MIN: i64 = 64;
const SIDE_MAX: i64 = 8192;
const AUTO_X4_MAX_HEIGHT: i64 = 576;
const BYTES_PER_PIXEL: i64 = 12;
const SETTING_KEYS: [&str; 9] = [
    "model",
    "detail",
    "size",
    "width",
    "height",
    "filter",
    "seed",
    "in_frame",
    "out_frame",
];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpscaleSettingsBody {
    #[serde(default)]
    studio_job_id: Option<String>,
    #[serde(default)]
    settings: Map<String, Value>,
    #[serde(default)]
    remember: bool,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectReferenceBody {
    project_id: String,
    #[serde(default)]
    directory: Option<String>,
}

fn py_round(value: f64) -> f64 {
    let floor = value.floor();
    if value - floor == 0.5 {
        if (floor / 2.0).fract() == 0.0 {
            floor
        } else {
            floor + 1.0
        }
    } else {
        value.round()
    }
}

fn error(message: &str, code: &str) -> Response {
    Json(json!({"error": message, "reason_code": code})).into_response()
}

fn even(value: f64) -> i64 {
    (py_round(value / 2.0) * 2.0).max(2.0) as i64
}

fn options() -> Value {
    json!({
        "model": ["auto", "x2", "x4"],
        "detail": {"min": 0.0, "max": 1.0, "step": 0.01},
        "size": ["auto", "native", "1080p", "1440p", "2160p", "custom"],
        "custom": {"min": SIDE_MIN, "max": SIDE_MAX, "even": true},
        "filter": ["lanczos", "bicubic", "bilinear", "area", "nearest-exact"],
        "seed": {"min": 0, "max": SEED_MAX},
        "auto_rule": {"x4_max_height": AUTO_X4_MAX_HEIGHT, "x4_size": "1080p", "x2_size": "native"}
    })
}

fn integer(value: &Value, name: &str, low: i64, high: i64) -> Result<i64, String> {
    let Some(value) = value.as_i64() else {
        return Err(format!(
            "{name} must be a whole number from {low} to {high}"
        ));
    };
    if value < low || value > high {
        return Err(format!(
            "{name} must be a whole number from {low} to {high}"
        ));
    }
    Ok(value)
}

fn normalize(
    settings: &Map<String, Value>,
    remembered: Option<&Map<String, Value>>,
) -> Result<Map<String, Value>, String> {
    for key in settings.keys() {
        if !SETTING_KEYS.contains(&key.as_str()) {
            return Err(format!("unknown setting {key}"));
        }
    }
    let mut merged = Map::new();
    merged.insert("model".to_string(), Value::String("auto".to_string()));
    merged.insert("detail".to_string(), json!(DEFAULTS_DETAIL));
    merged.insert("size".to_string(), Value::String("auto".to_string()));
    merged.insert("filter".to_string(), Value::String("lanczos".to_string()));
    merged.insert("seed".to_string(), json!(0));
    if let Some(remembered) = remembered {
        for key in [
            "model", "detail", "size", "filter", "seed", "width", "height",
        ] {
            if !settings.contains_key(key) {
                if let Some(value) = remembered.get(key) {
                    merged.insert(key.to_string(), value.clone());
                }
            }
        }
    }
    for (key, value) in settings {
        merged.insert(key.clone(), value.clone());
    }
    if merged.get("size").and_then(Value::as_str) != Some("custom") {
        if settings.contains_key("width") || settings.contains_key("height") {
            return Err("width and height are for a custom size".to_string());
        }
        merged.remove("width");
        merged.remove("height");
    }
    let model = merged.get("model").and_then(Value::as_str).unwrap_or("");
    if !matches!(model, "auto" | "x2" | "x4") {
        return Err("model is auto, x2 or x4".to_string());
    }
    let detail = merged.get("detail").and_then(Value::as_f64).unwrap_or(0.5);
    if !detail.is_finite() || !(0.0..=1.0).contains(&detail) {
        return Err("detail is a number from 0 to 1".to_string());
    }
    let size = merged.get("size").and_then(Value::as_str).unwrap_or("");
    if !matches!(
        size,
        "auto" | "native" | "1080p" | "1440p" | "2160p" | "custom"
    ) {
        return Err("size is auto, native, 1080p, 1440p, 2160p or custom".to_string());
    }
    let filter = merged.get("filter").and_then(Value::as_str).unwrap_or("");
    if !matches!(
        filter,
        "lanczos" | "bicubic" | "bilinear" | "area" | "nearest-exact"
    ) {
        return Err("filter is lanczos, bicubic, bilinear, area, nearest-exact".to_string());
    }
    let seed = integer(merged.get("seed").unwrap_or(&json!(0)), "seed", 0, SEED_MAX)?;
    let mut out = Map::new();
    out.insert("model".to_string(), Value::String(model.to_string()));
    out.insert(
        "detail".to_string(),
        json!((detail * 10_000.0).round() / 10_000.0),
    );
    out.insert("size".to_string(), Value::String(size.to_string()));
    if size == "custom" {
        let Some(width) = merged.get("width") else {
            return Err("a custom size needs width and height".to_string());
        };
        let Some(height) = merged.get("height") else {
            return Err("a custom size needs width and height".to_string());
        };
        let width = integer(width, "width", SIDE_MIN, SIDE_MAX)?;
        let height = integer(height, "height", SIDE_MIN, SIDE_MAX)?;
        if width % 2 != 0 {
            return Err("width must be even (the video encoder needs it)".to_string());
        }
        if height % 2 != 0 {
            return Err("height must be even (the video encoder needs it)".to_string());
        }
        out.insert("width".to_string(), Value::from(width));
        out.insert("height".to_string(), Value::from(height));
    }
    out.insert("filter".to_string(), Value::String(filter.to_string()));
    out.insert("seed".to_string(), Value::from(seed));
    if merged.contains_key("in_frame") != merged.contains_key("out_frame") {
        return Err("IN and OUT go together".to_string());
    }
    if let (Some(in_frame), Some(out_frame)) = (merged.get("in_frame"), merged.get("out_frame")) {
        let in_frame = integer(in_frame, "in_frame", 0, 1_000_000)?;
        let out_frame = integer(out_frame, "out_frame", 0, 1_000_000)?;
        if out_frame < in_frame {
            return Err("OUT is before IN".to_string());
        }
        out.insert("in_frame".to_string(), Value::from(in_frame));
        out.insert("out_frame".to_string(), Value::from(out_frame));
    }
    Ok(out)
}

fn remembered_part(settings: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    for key in [
        "model", "detail", "size", "width", "height", "filter", "seed",
    ] {
        if let Some(value) = settings.get(key) {
            out.insert(key.to_string(), value.clone());
        }
    }
    out
}

fn read_remembered(directory: Option<&Path>) -> Map<String, Value> {
    let Some(directory) = directory else {
        return Map::new();
    };
    let Ok(text) = std::fs::read_to_string(directory.join("state/video-upscale.json")) else {
        return Map::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return Map::new();
    };
    if value.get("schema").and_then(Value::as_str) != Some(SCHEMA) {
        return Map::new();
    }
    let Some(settings) = value.get("settings").and_then(Value::as_object) else {
        return Map::new();
    };
    match normalize(&Map::new(), Some(settings)) {
        Ok(settings) => remembered_part(&settings),
        Err(_) => Map::new(),
    }
}

fn write_remembered(directory: &Path, settings: &Map<String, Value>) -> std::io::Result<()> {
    let document = json!({"schema": SCHEMA, "settings": remembered_part(settings)});
    let text = cineo_store::naming::python_indent(&document, 1);
    cineo_store::atomic_write(
        &directory.join("state/video-upscale.json"),
        text.as_bytes(),
        0o600,
    )
}

fn project_directory(state: &AppState, body: &UpscaleSettingsBody) -> Option<PathBuf> {
    let reference = body
        .project_ref
        .as_ref()
        .map(|reference| {
            (
                reference.project_id.as_str(),
                reference.directory.as_deref(),
            )
        })
        .or_else(|| body.project_id.as_deref().map(|project| (project, None)))?;
    let directory = match reference.1 {
        Some(directory) if !directory.trim().is_empty() => PathBuf::from(directory),
        _ => cineo_store::project::find_recent(&state.layout.home, reference.0).ok()?,
    };
    cineo_store::project::read_project(&directory, Some(reference.0)).ok()?;
    Some(directory)
}

struct SourceFacts {
    width: i64,
    height: i64,
    frames: i64,
    fps: f64,
    audio: bool,
}

fn probe(path: &Path) -> Result<SourceFacts, String> {
    let output = Command::new(cineo_media::probe::locate("ffprobe"))
        .args([
            "-v",
            "error",
            "-count_packets",
            "-show_entries",
            "stream=codec_type,width,height,avg_frame_rate,r_frame_rate,nb_read_packets",
            "-of",
            "json",
            &path.to_string_lossy(),
        ])
        .output()
        .map_err(|_| "the take could not be read as a video".to_string())?;
    if !output.status.success() {
        return Err("the take could not be read as a video".to_string());
    }
    let payload: Value = serde_json::from_slice(&output.stdout)
        .map_err(|_| "the take could not be read as a video".to_string())?;
    let streams = payload
        .get("streams")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let Some(video) = streams
        .iter()
        .find(|stream| stream.get("codec_type").and_then(Value::as_str) == Some("video"))
    else {
        return Err("the take could not be read as a video".to_string());
    };
    let rate = video
        .get("avg_frame_rate")
        .or_else(|| video.get("r_frame_rate"))
        .and_then(Value::as_str)
        .unwrap_or("0/1");
    let (num, den) = rate.split_once('/').unwrap_or((rate, "1"));
    let fps = num.parse::<f64>().unwrap_or(0.0) / den.parse::<f64>().unwrap_or(1.0);
    let width = video.get("width").and_then(Value::as_i64).unwrap_or(0);
    let height = video.get("height").and_then(Value::as_i64).unwrap_or(0);
    let frames = video
        .get("nb_read_packets")
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<i64>().ok())
        .or_else(|| video.get("nb_read_packets").and_then(Value::as_i64))
        .unwrap_or(0);
    if width <= 0 || height <= 0 || frames <= 0 || fps <= 0.0 {
        return Err("the take could not be read as a video".to_string());
    }
    Ok(SourceFacts {
        width,
        height,
        frames,
        fps: (fps * 1_000_000.0).round() / 1_000_000.0,
        audio: streams
            .iter()
            .any(|stream| stream.get("codec_type").and_then(Value::as_str) == Some("audio")),
    })
}

fn plan(settings: &Map<String, Value>, source: &SourceFacts) -> Result<Map<String, Value>, String> {
    let mut model = settings
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("auto")
        .to_string();
    if model == "auto" {
        model = if source.height <= AUTO_X4_MAX_HEIGHT {
            "x4".to_string()
        } else {
            "x2".to_string()
        };
    }
    let factor = if model == "x4" { 4 } else { 2 };
    let native = json!({"width": source.width * factor, "height": source.height * factor});
    let mut size = settings
        .get("size")
        .and_then(Value::as_str)
        .unwrap_or("auto")
        .to_string();
    if size == "auto" {
        size = if model == "x4" { "1080p" } else { "native" }.to_string();
    }
    let canvas = if size == "native" {
        native.clone()
    } else if size == "custom" {
        json!({
            "width": settings.get("width").and_then(Value::as_i64).unwrap_or(0),
            "height": settings.get("height").and_then(Value::as_i64).unwrap_or(0)
        })
    } else {
        let height = match size.as_str() {
            "1080p" => 1080,
            "1440p" => 1440,
            "2160p" => 2160,
            _ => 1080,
        };
        let width = even(height as f64 * source.width as f64 / source.height as f64);
        json!({"width": width, "height": height})
    };
    let width = canvas.get("width").and_then(Value::as_i64).unwrap_or(0);
    let height = canvas.get("height").and_then(Value::as_i64).unwrap_or(0);
    if !(SIDE_MIN..=SIDE_MAX).contains(&width) || !(SIDE_MIN..=SIDE_MAX).contains(&height) {
        return Err(format!(
            "the output {width}x{height} is outside {SIDE_MIN}-{SIDE_MAX} px"
        ));
    }
    let (mut first, mut last) = (0, source.frames - 1);
    if let (Some(in_frame), Some(out_frame)) = (
        settings.get("in_frame").and_then(Value::as_i64),
        settings.get("out_frame").and_then(Value::as_i64),
    ) {
        first = in_frame;
        last = out_frame;
        if last >= source.frames {
            return Err(format!(
                "OUT {last} is past the take's last frame {}",
                source.frames - 1
            ));
        }
    }
    let frames = last - first + 1;
    let mut out = Map::new();
    out.insert("model".to_string(), Value::String(model.clone()));
    out.insert("factor".to_string(), Value::from(factor));
    out.insert(
        "unet".to_string(),
        Value::String(
            if model == "x4" {
                "relayvsr_x4_int8_convrot.safetensors"
            } else {
                "relayvsr_x2_lightx2v_int8_convrot.safetensors"
            }
            .to_string(),
        ),
    );
    out.insert(
        "vae".to_string(),
        Value::String(
            if model == "x4" {
                "relayvsr_flash_vae_x4_fp32.safetensors"
            } else {
                "relayvsr_flash_vae_x2_fp32.safetensors"
            }
            .to_string(),
        ),
    );
    out.insert(
        "detail".to_string(),
        settings.get("detail").cloned().unwrap_or(json!(0.5)),
    );
    out.insert("size".to_string(), Value::String(size));
    out.insert(
        "filter".to_string(),
        settings.get("filter").cloned().unwrap_or(json!("lanczos")),
    );
    out.insert(
        "seed".to_string(),
        settings.get("seed").cloned().unwrap_or(json!(0)),
    );
    out.insert("native".to_string(), native.clone());
    out.insert("canvas".to_string(), canvas.clone());
    out.insert("scaled".to_string(), Value::Bool(canvas != native));
    out.insert("in_frame".to_string(), Value::from(first));
    out.insert("out_frame".to_string(), Value::from(last));
    out.insert("frames".to_string(), Value::from(frames));
    out.insert("fps".to_string(), json!(source.fps));
    out.insert("audio".to_string(), Value::Bool(source.audio));
    out.insert(
        "source_canvas".to_string(),
        json!({"width": source.width, "height": source.height}),
    );
    out.insert("source_frames".to_string(), Value::from(source.frames));
    out.insert(
        "memory_bytes".to_string(),
        Value::from(frames * width * height * BYTES_PER_PIXEL),
    );
    Ok(out)
}

pub async fn settings(
    State(state): State<Arc<AppState>>,
    Json(body): Json<UpscaleSettingsBody>,
) -> Response {
    let directory = project_directory(&state, &body);
    let remembered = read_remembered(directory.as_deref());
    let settings = match normalize(&body.settings, Some(&remembered)) {
        Ok(settings) => settings,
        Err(message) => return error(&message, "invalid_request"),
    };
    let remembered_after = if body.remember {
        let Some(directory) = directory.as_deref() else {
            return error(
                "Settings are remembered per project; open a project first",
                "project_folder_missing",
            );
        };
        if write_remembered(directory, &settings).is_err() {
            return error("The upscale settings could not be saved", "invalid_request");
        }
        remembered_part(&settings)
    } else {
        remembered
    };
    let mut answer = Map::new();
    answer.insert(
        "target_id".to_string(),
        Value::String(TARGET_ID.to_string()),
    );
    answer.insert("options".to_string(), options());
    answer.insert(
        "defaults".to_string(),
        json!({"model": "auto", "detail": DEFAULTS_DETAIL, "size": "auto", "filter": "lanczos", "seed": 0}),
    );
    answer.insert("remembered".to_string(), Value::Object(remembered_after));
    answer.insert("settings".to_string(), Value::Object(settings.clone()));
    if let Some(job_id) = body.studio_job_id.as_deref() {
        let project = body.project_id.as_deref().or_else(|| {
            body.project_ref
                .as_ref()
                .map(|reference| reference.project_id.as_str())
        });
        let Some(project) = project else {
            return error(
                "That take is not a finished take of this project",
                "invalid_request",
            );
        };
        let Some(path) = cineo_generation::published_take_path(&state.layout.home, project, job_id)
        else {
            return error(
                "That take is not a finished take of this project",
                "invalid_request",
            );
        };
        let path_text = path.to_string_lossy().to_string();
        let facts = tokio::task::spawn_blocking(move || probe(Path::new(&path_text)))
            .await
            .ok()
            .and_then(Result::ok);
        let Some(facts) = facts else {
            return error("the take could not be read as a video", "invalid_request");
        };
        let plan = match plan(&settings, &facts) {
            Ok(plan) => plan,
            Err(message) => return error(&message, "invalid_request"),
        };
        answer.insert(
            "source".to_string(),
            json!({
                "width": facts.width,
                "height": facts.height,
                "frames": facts.frames,
                "fps": facts.fps,
                "audio": facts.audio
            }),
        );
        let mut public_plan = Map::new();
        for key in [
            "model",
            "size",
            "filter",
            "detail",
            "seed",
            "native",
            "canvas",
            "scaled",
            "in_frame",
            "out_frame",
            "frames",
            "fps",
            "audio",
            "memory_bytes",
        ] {
            public_plan.insert(
                key.to_string(),
                plan.get(key).cloned().unwrap_or(Value::Null),
            );
        }
        answer.insert("plan".to_string(), Value::Object(public_plan));
        answer.insert(
            "memory".to_string(),
            json!({
                "need_bytes": plan.get("memory_bytes"),
                "free_bytes": null,
                "fits": null
            }),
        );
    }
    Json(Value::Object(answer)).into_response()
}
