//! `/api/generation/take/upscale` and `/api/generation/take/upscale/settings`:
//! the RelayVSR choices, the project's remembered settings, the concrete plan,
//! and one finished take's upscale into a new linked take.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::generation_health::{public_reason, workflow_static_health};
use crate::pinned_workflow;
use crate::{valid_project_id, AppState, ProjectReferenceBody};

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

// --- submit ------------------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpscaleBody {
    client_request_id: String,
    studio_job_id: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    detail: Option<f64>,
    #[serde(default)]
    size: Option<String>,
    #[serde(default)]
    width: Option<i64>,
    #[serde(default)]
    height: Option<i64>,
    #[serde(default)]
    filter: Option<String>,
    #[serde(default)]
    seed: Option<i64>,
    #[serde(default)]
    in_frame: Option<i64>,
    #[serde(default)]
    out_frame: Option<i64>,
    #[serde(default)]
    save_to: Option<String>,
    #[serde(default)]
    requested_basename: Option<String>,
    #[serde(default)]
    approved_roots: Vec<String>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
}

const VSR_MANIFEST_SHA: &str = "98069892c6b04d79d7e91497cb589a1b4ee23743fbe732c11bb307f536b897dd";
const VSR_API_SHA: &str = "47444ecc2521288789c285a9badb9eb5cbce5d6e273994e9037ded9830c082c2";
const RAM_FLOOR: i64 = 4 * 1024 * 1024 * 1024;
const UPLOAD_MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Debug, Clone)]
struct UpscaleFailure {
    code: String,
    message: String,
}

impl UpscaleFailure {
    fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
        }
    }
}

fn submit_refusal(error: &UpscaleFailure) -> Response {
    Json(json!({
        "error": format!("Generation submission failed: {}", error.message),
        "reason_code": error.code
    }))
    .into_response()
}

fn folder_refusal(code: &str) -> Response {
    Json(json!({
        "ok": false,
        "error": "Folder not approved.",
        "message": "Folder not approved.",
        "reason_code": code
    }))
    .into_response()
}

fn failed_receipt(home: &Path, job_id: &str, reason: &str, text: &str) -> Response {
    let Some(row) = cineo_generation::transition_job(home, job_id, "failed", Some(reason)) else {
        return Json(json!({"error": text, "reason_code": reason})).into_response();
    };
    let mut receipt = crate::h3_finish::receipt_with_facts(home, &row);
    receipt["reason_text"] = Value::String(text.to_string());
    Json(receipt).into_response()
}

fn settings_from_body(body: &UpscaleBody) -> Map<String, Value> {
    let mut settings = Map::new();
    if let Some(model) = &body.model {
        settings.insert("model".to_string(), Value::String(model.clone()));
    }
    if let Some(detail) = body.detail {
        settings.insert("detail".to_string(), json!(detail));
    }
    if let Some(size) = &body.size {
        settings.insert("size".to_string(), Value::String(size.clone()));
    }
    if let Some(width) = body.width {
        settings.insert("width".to_string(), Value::from(width));
    }
    if let Some(height) = body.height {
        settings.insert("height".to_string(), Value::from(height));
    }
    if let Some(filter) = &body.filter {
        settings.insert("filter".to_string(), Value::String(filter.clone()));
    }
    if let Some(seed) = body.seed {
        settings.insert("seed".to_string(), Value::from(seed));
    }
    if let Some(in_frame) = body.in_frame {
        settings.insert("in_frame".to_string(), Value::from(in_frame));
    }
    if let Some(out_frame) = body.out_frame {
        settings.insert("out_frame".to_string(), Value::from(out_frame));
    }
    settings
}

fn project_reference(body: &UpscaleBody) -> Option<ProjectReferenceBody> {
    let project_id = body.project_id.clone().or_else(|| {
        body.project_ref
            .as_ref()
            .map(|reference| reference.project_id.clone())
    })?;
    Some(match &body.project_ref {
        Some(reference) if reference.project_id == project_id => reference.clone(),
        _ => ProjectReferenceBody {
            project_id,
            directory: None,
        },
    })
}

fn resolve_project_directory(
    state: &AppState,
    reference: &ProjectReferenceBody,
) -> Option<PathBuf> {
    let directory = match reference
        .directory
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        Some(directory) => PathBuf::from(directory),
        None => {
            cineo_store::project::find_recent(&state.layout.home, &reference.project_id).ok()?
        }
    };
    cineo_store::project::read_project(&directory, Some(&reference.project_id)).ok()?;
    std::fs::canonicalize(directory).ok()
}

struct UpscaleSource {
    path: PathBuf,
    facts: SourceFacts,
    sha256: String,
    row: cineo_generation::JobRow,
}

fn resolve_source(
    state: &AppState,
    take: &str,
    project_id: Option<&str>,
) -> Result<UpscaleSource, UpscaleFailure> {
    let row = cineo_generation::read_job(&state.layout.home, take).ok_or_else(|| {
        UpscaleFailure::new(
            "invalid_request",
            "That take is not a finished take of this project on this machine",
        )
    })?;
    if row.row_contract != Some(4)
        || row.state != "ready"
        || row.project_id.as_deref() != project_id
    {
        return Err(UpscaleFailure::new(
            "invalid_request",
            "That take is not a finished take of this project on this machine",
        ));
    }
    let path = row
        .published_path
        .as_deref()
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .ok_or_else(|| UpscaleFailure::new("invalid_request", "The take's file cannot be read"))?;
    if path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
        != Some("mp4")
    {
        return Err(UpscaleFailure::new(
            "invalid_request",
            "That take is not a video file",
        ));
    }
    let facts = probe(&path).map_err(|message| UpscaleFailure::new("invalid_request", &message))?;
    let mut file = std::fs::File::open(&path)
        .map_err(|_| UpscaleFailure::new("invalid_request", "The take's file cannot be read"))?;
    let mut digest = Sha256::new();
    std::io::copy(&mut file, &mut digest)
        .map_err(|_| UpscaleFailure::new("invalid_request", "The take's file cannot be read"))?;
    Ok(UpscaleSource {
        path,
        facts,
        sha256: hex::encode(digest.finalize()),
        row,
    })
}

async fn ram_free(state: &AppState) -> Option<i64> {
    let origin = state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
    let client = cineo_generation::ComfyClient::new(&origin).ok()?;
    let stats = client.system_stats().await.ok()?;
    stats
        .get("system")
        .and_then(|system| system.get("ram_free"))
        .and_then(Value::as_f64)
        .map(|value| value as i64)
}

fn check_memory(plan: &Map<String, Value>, free: Option<i64>) -> Result<(), UpscaleFailure> {
    let Some(free) = free else {
        return Ok(());
    };
    let need = plan
        .get("memory_bytes")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let room = free - RAM_FLOOR;
    if need > room {
        let model = plan.get("model").and_then(Value::as_str).unwrap_or("x2");
        let fits = if model == "x4" {
            "x2 or a shorter IN–OUT fits"
        } else {
            "a shorter IN–OUT fits"
        };
        let native = plan.get("native").cloned().unwrap_or_else(|| json!({}));
        let frames = plan.get("frames").and_then(Value::as_i64).unwrap_or(0);
        let width = native.get("width").and_then(Value::as_i64).unwrap_or(0);
        let height = native.get("height").and_then(Value::as_i64).unwrap_or(0);
        return Err(UpscaleFailure::new(
            "vsr_memory",
            &format!(
                "This upscale needs {} of memory for {frames} frames at {width}x{height}; {} is free above the {} reserve ({fits})",
                gb(need as f64),
                gb(room.max(0) as f64),
                gb(RAM_FLOOR as f64)
            ),
        ));
    }
    Ok(())
}

fn gb(value: f64) -> String {
    format!("{:.1} GB", value / 1024_f64.powi(3))
}

fn upload_name(sha256: &str) -> String {
    format!(
        "filmsuite-vsr-{}.mp4 [temp]",
        &sha256[..32.min(sha256.len())]
    )
}

fn compile(
    workflow: &pinned_workflow::PinnedWorkflow,
    plan: &Map<String, Value>,
    upload: &str,
) -> Result<Value, UpscaleFailure> {
    if !upload.starts_with("filmsuite-vsr-")
        || !upload.ends_with(".mp4 [temp]")
        || upload.contains("..")
    {
        return Err(UpscaleFailure::new(
            "invalid_request",
            "the uploaded take does not match the request",
        ));
    }
    let mut graph = workflow.graph.clone();
    let drift = |message: String| UpscaleFailure::new("workflow_drift", &message);
    pinned_workflow::node_inputs(&mut graph, "1")
        .map_err(drift)?
        .insert("file".to_string(), Value::String(upload.to_string()));
    {
        let inputs = pinned_workflow::node_inputs(&mut graph, "3").map_err(drift)?;
        inputs.insert(
            "batch_index".to_string(),
            plan.get("in_frame").cloned().unwrap_or(json!(0)),
        );
        inputs.insert(
            "length".to_string(),
            plan.get("frames").cloned().unwrap_or(json!(0)),
        );
    }
    for (node, field, key) in [
        ("5", "unet_name", "unet"),
        ("8", "vae_name", "vae"),
        ("7", "seed", "seed"),
        ("9", "detail", "detail"),
    ] {
        let value = plan.get(key).cloned().unwrap_or(Value::Null);
        pinned_workflow::node_inputs(&mut graph, node)
            .map_err(drift)?
            .insert(field.to_string(), value);
    }
    let scaled = plan.get("scaled").and_then(Value::as_bool).unwrap_or(false);
    if scaled {
        let inputs = pinned_workflow::node_inputs(&mut graph, "10").map_err(drift)?;
        inputs.insert(
            "upscale_method".to_string(),
            plan.get("filter").cloned().unwrap_or(json!("lanczos")),
        );
        let canvas = plan.get("canvas").cloned().unwrap_or_else(|| json!({}));
        inputs.insert(
            "width".to_string(),
            canvas.get("width").cloned().unwrap_or(json!(0)),
        );
        inputs.insert(
            "height".to_string(),
            canvas.get("height").cloned().unwrap_or(json!(0)),
        );
    } else {
        pinned_workflow::remove_nodes(&mut graph, &["10"]);
        pinned_workflow::set_link(&mut graph, "11", "images", "9", 0).map_err(drift)?;
    }
    let audio = plan.get("audio").and_then(Value::as_bool).unwrap_or(false);
    if audio {
        let fps = plan.get("fps").and_then(Value::as_f64).unwrap_or(24.0);
        let first = plan.get("in_frame").and_then(Value::as_f64).unwrap_or(0.0);
        let frames = plan.get("frames").and_then(Value::as_f64).unwrap_or(0.0);
        let inputs = pinned_workflow::node_inputs(&mut graph, "4").map_err(drift)?;
        inputs.insert("start_index".to_string(), json!(round6(first / fps)));
        inputs.insert("duration".to_string(), json!(round6(frames / fps)));
    } else {
        pinned_workflow::remove_nodes(&mut graph, &["4"]);
        if let Ok(inputs) = pinned_workflow::node_inputs(&mut graph, "11") {
            inputs.remove("audio");
        }
    }
    pinned_workflow::check_edited(&graph, &workflow.manifest)
        .map_err(|message| UpscaleFailure::new("workflow_drift", &message))?;
    Ok(graph)
}

fn round6(value: f64) -> f64 {
    py_round(value * 1_000_000.0) / 1_000_000.0
}

fn take_facts(plan: &Map<String, Value>, source_job: &str, source_sha256: &str) -> Value {
    let get = |key: &str| plan.get(key).cloned().unwrap_or(Value::Null);
    json!({
        "relation": "upscales",
        "source_job": source_job,
        "source": source_sha256,
        "model": get("model"),
        "detail": get("detail"),
        "size": get("size"),
        "filter": if plan.get("scaled").and_then(Value::as_bool) == Some(true) { get("filter") } else { Value::Null },
        "seed": get("seed"),
        "canvas": get("canvas"),
        "frames": get("frames"),
        "fps": get("fps"),
        "in_frame": get("in_frame"),
        "out_frame": get("out_frame"),
        "source_canvas": get("source_canvas"),
        "source_frames": get("source_frames")
    })
}

async fn upload_temp(
    client: &cineo_generation::ComfyClient,
    source: &UpscaleSource,
) -> Result<String, UpscaleFailure> {
    let name = upload_name(&source.sha256);
    let filename = name.trim_end_matches(" [temp]").to_string();
    let data = std::fs::read(&source.path)
        .map_err(|_| UpscaleFailure::new("invalid_request", "The take's file cannot be read"))?;
    if data.len() as u64 > UPLOAD_MAX_BYTES {
        return Err(UpscaleFailure::new(
            "invalid_request",
            "the take is too large to upload",
        ));
    }
    if hex::encode(Sha256::digest(&data)) != source.sha256 {
        return Err(UpscaleFailure::new(
            "invalid_request",
            "the take changed after it was checked",
        ));
    }
    let answer = client
        .upload_file(&data, &filename, "temp", "", "video/mp4")
        .await
        .map_err(|_| UpscaleFailure::new("unreachable", "ComfyUI is unreachable"))?;
    if answer.get("name").and_then(Value::as_str) != Some(filename.as_str())
        || !answer
            .get("subfolder")
            .and_then(Value::as_str)
            .unwrap_or("")
            .is_empty()
        || answer.get("type").and_then(Value::as_str) != Some("temp")
    {
        return Err(UpscaleFailure::new(
            "unreachable",
            "ComfyUI did not keep the take under its name",
        ));
    }
    Ok(name)
}

pub async fn upscale(
    State(state): State<Arc<AppState>>,
    Json(body): Json<UpscaleBody>,
) -> Response {
    if body.client_request_id.is_empty() || body.client_request_id.len() > 200 {
        return Json(json!({
            "error": "Generation submission failed: Generation request is invalid",
            "reason_code": "invalid_request"
        }))
        .into_response();
    }
    if body
        .project_id
        .as_deref()
        .is_some_and(|project| !valid_project_id(project))
        || body
            .project_ref
            .as_ref()
            .is_some_and(|reference| !valid_project_id(&reference.project_id))
    {
        return Json(json!({
            "error": "Generation submission failed: Generation request is invalid",
            "reason_code": "invalid_request"
        }))
        .into_response();
    }
    if let (Some(project_id), Some(reference)) = (&body.project_id, &body.project_ref) {
        if project_id != &reference.project_id {
            return Json(json!({
                "error": "Generation submission failed: Generation request is invalid",
                "reason_code": "invalid_request"
            }))
            .into_response();
        }
    }
    let reference = project_reference(&body);
    let project_id = reference
        .as_ref()
        .map(|reference| reference.project_id.clone());
    let reference_row = reference.as_ref().map(|reference| {
        (
            reference.project_id.as_str(),
            reference.directory.as_deref(),
        )
    });
    let roots = match cineo_store::roots::resolve_roots(
        &state.layout.home,
        reference_row,
        &body.approved_roots,
        &[],
        false,
        cineo_store::roots::Caller::Artist,
    ) {
        Ok(roots) => roots,
        Err(error) => return folder_refusal(error.code()),
    };
    let directory = reference
        .as_ref()
        .and_then(|reference| resolve_project_directory(&state, reference));
    let remembered = read_remembered(directory.as_deref());
    let settings = match normalize(&settings_from_body(&body), Some(&remembered)) {
        Ok(settings) => settings,
        Err(message) => return submit_refusal(&UpscaleFailure::new("invalid_request", &message)),
    };
    let source = match resolve_source(&state, &body.studio_job_id, project_id.as_deref()) {
        Ok(source) => source,
        Err(error) => return submit_refusal(&error),
    };
    let plan = match plan(&settings, &source.facts) {
        Ok(plan) => plan,
        Err(message) => return submit_refusal(&UpscaleFailure::new("invalid_request", &message)),
    };
    if let Err(error) = check_memory(&plan, ram_free(&state).await) {
        return submit_refusal(&error);
    }
    let workflow = match pinned_workflow::load(&state, TARGET_ID, VSR_MANIFEST_SHA, VSR_API_SHA) {
        Ok(workflow) => workflow,
        Err(message) => return submit_refusal(&UpscaleFailure::new("workflow_drift", &message)),
    };
    let destination = body
        .save_to
        .as_deref()
        .filter(|value| Path::new(value).is_absolute())
        .map(PathBuf::from)
        .or_else(|| directory.as_ref().map(|directory| directory.join("output")))
        .unwrap_or_else(|| state.layout.scratch());
    let basename = body
        .requested_basename
        .as_deref()
        .map(|value| {
            value
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(value)
                .trim()
                .to_string()
        })
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "take.mp4".to_string());
    let mut identity_args = Map::new();
    identity_args.insert(
        "take".to_string(),
        Value::String(body.studio_job_id.clone()),
    );
    identity_args.insert("sha256".to_string(), Value::String(source.sha256.clone()));
    for (key, value) in &settings {
        identity_args.insert(key.clone(), value.clone());
    }
    let request = json!({
        "schema": "studio.generation-request/1",
        "client_request_id": body.client_request_id,
        "provider_id": "comfyui-local",
        "target_id": TARGET_ID,
        "args": identity_args,
        "save_to": destination.to_string_lossy(),
        "approved_roots": roots,
        "project_id": project_id
    });
    let expected_hash = cineo_generation::request_hash(&request);
    let insert = cineo_generation::PendingComfyJobInsert {
        project_id: project_id.clone(),
        target_id: TARGET_ID.to_string(),
        client_request_id: body.client_request_id.clone(),
        requested_basename: basename,
        destination,
        request,
    };
    let row = match cineo_generation::insert_pending_comfy_job(&state.layout.home, &insert) {
        Ok(row) => row,
        Err(error) => {
            return Json(json!({"error": error.message, "reason_code": error.code})).into_response()
        }
    };
    if row.target_id != TARGET_ID || row.request_hash.as_deref() != Some(expected_hash.as_str()) {
        return Json(json!({
            "error": "Generation submission failed: This id was already used for another take",
            "reason_code": "request_id_conflict"
        }))
        .into_response();
    }
    if row.provider_job_id.is_some() || row.state != "submitting" {
        return Json(crate::h3_finish::receipt_with_facts(
            &state.layout.home,
            &row,
        ))
        .into_response();
    }
    if let Some(directory) = directory.as_deref() {
        let _ = write_remembered(directory, &settings);
    }
    let health =
        workflow_static_health(&state, TARGET_ID, &workflow.manifest, &workflow.graph).await;
    if health.state != "ready_static" {
        let reason = health
            .reason_code
            .clone()
            .unwrap_or_else(|| "unverified_runtime".to_string());
        let text = public_reason(&reason).to_string();
        return failed_receipt(&state.layout.home, &row.studio_job_id, &reason, &text);
    }
    let origin = state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
    let Ok(client) = cineo_generation::ComfyClient::new(&origin) else {
        return failed_receipt(
            &state.layout.home,
            &row.studio_job_id,
            "unreachable",
            public_reason("unreachable"),
        );
    };
    let upload = match upload_temp(&client, &source).await {
        Ok(upload) => upload,
        Err(error) => {
            let code = if error.code == "unreachable" {
                "unreachable"
            } else {
                "invalid_request"
            };
            return failed_receipt(&state.layout.home, &row.studio_job_id, code, &error.message);
        }
    };
    let compiled = match compile(&workflow, &plan, &upload) {
        Ok(graph) => graph,
        Err(error) => {
            return failed_receipt(
                &state.layout.home,
                &row.studio_job_id,
                &error.code,
                &error.message,
            )
        }
    };
    let provider_job_id = match client.submit(&compiled, &body.client_request_id).await {
        Ok(provider_job_id) => provider_job_id,
        Err(error) => {
            let reason = if error.code == "rejected" {
                "provider_refused"
            } else {
                "unreachable"
            };
            return failed_receipt(
                &state.layout.home,
                &row.studio_job_id,
                reason,
                &error.message,
            );
        }
    };
    let Some(row) =
        cineo_generation::bind_comfy_job(&state.layout.home, &row.studio_job_id, &provider_job_id)
    else {
        return Json(json!({
            "error": "The job could not be updated",
            "reason_code": "ledger_unavailable"
        }))
        .into_response();
    };
    let facts = json!({
        "effective_frames": plan.get("frames").cloned().unwrap_or(Value::Null),
        "canvas": plan.get("canvas").cloned().unwrap_or(Value::Null),
        "media": [{"role": "source", "key": "source/0", "sha256": source.sha256}],
        "prompt_sent": null,
        "upscale": take_facts(&plan, &source.row.studio_job_id, &source.sha256)
    });
    let _ = cineo_generation::take_facts::merge_take_facts(
        &state.layout.home,
        &row.studio_job_id,
        &facts,
    );
    Json(crate::h3_finish::receipt_with_facts(
        &state.layout.home,
        &row,
    ))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(home: &Path) -> AppState {
        let config = cineo_store::Config::load(Some(home.to_path_buf()));
        let layout = cineo_store::Layout::new(home);
        layout.create().unwrap();
        AppState::new(config, layout)
    }

    fn job_plan(scaled: bool, audio: bool) -> Map<String, Value> {
        let mut plan = Map::new();
        plan.insert(
            "unet".to_string(),
            json!("relayvsr_x2_lightx2v_int8_convrot.safetensors"),
        );
        plan.insert(
            "vae".to_string(),
            json!("relayvsr_flash_vae_x2_fp32.safetensors"),
        );
        plan.insert("seed".to_string(), json!(7));
        plan.insert("detail".to_string(), json!(0.5));
        plan.insert("filter".to_string(), json!("lanczos"));
        plan.insert("in_frame".to_string(), json!(2));
        plan.insert("out_frame".to_string(), json!(11));
        plan.insert("frames".to_string(), json!(10));
        plan.insert("fps".to_string(), json!(24.0));
        plan.insert("scaled".to_string(), json!(scaled));
        plan.insert("audio".to_string(), json!(audio));
        plan.insert("model".to_string(), json!("x2"));
        plan.insert("size".to_string(), json!("native"));
        plan.insert("canvas".to_string(), json!({"width": 192, "height": 128}));
        plan
    }

    #[test]
    fn the_pinned_upscale_graph_compiles_every_choice() {
        let home = tempfile::tempdir().unwrap();
        let state = state(home.path());
        let workflow =
            pinned_workflow::load(&state, TARGET_ID, VSR_MANIFEST_SHA, VSR_API_SHA).unwrap();
        let name = upload_name(&"a".repeat(64));

        let graph = compile(&workflow, &job_plan(true, true), &name).unwrap();
        assert_eq!(graph["1"]["inputs"]["file"], name);
        assert_eq!(graph["3"]["inputs"]["batch_index"], 2);
        assert_eq!(graph["3"]["inputs"]["length"], 10);
        assert_eq!(graph["10"]["inputs"]["width"], 192);
        assert_eq!(graph["4"]["inputs"]["start_index"], 0.083333);
        assert_eq!(graph["4"]["inputs"]["duration"], 0.416667);

        let graph = compile(&workflow, &job_plan(false, false), &name).unwrap();
        assert!(graph.get("10").is_none());
        assert!(graph.get("4").is_none());
        assert_eq!(graph["11"]["inputs"]["images"], json!(["9", 0]));
        assert!(graph["11"]["inputs"].get("audio").is_none());

        let error = compile(&workflow, &job_plan(true, true), "take.mp4").unwrap_err();
        assert_eq!(
            error.message,
            "the uploaded take does not match the request"
        );
    }
}
