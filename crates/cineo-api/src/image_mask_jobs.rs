//! `/api/image/mask-job`: BiRefNet background and SAM3 click/box/text masks
//! for an owned, published picture. Ported from
//! `core/dashboard/generation/image_mask_jobs.py` and
//! `core/dashboard/routes/image/mask_1.py`. The graph, the ComfyUI round trip
//! and a bounded result cache are in this module; one job per (picture, mode,
//! prompt) and failures answer once, then retry.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::{valid_owner_scope, AppState};

const SCHEMA: &str = "studio.image-mask-job/1";
const CLIENT_ID: &str = "filmsuite-mask";
const SAM3_FILE: &str = "sam3.1_multiplex_fp16.safetensors";
const BIREFNET_FILE: &str = "birefnet.safetensors";
const MODES: [&str; 4] = ["background", "points", "box", "text"];
const MAX_POINTS: usize = 16;
const MAX_TEXT: usize = 120;
const UPLOAD_MAX_BYTES: usize = 64 * 1024 * 1024;
const JOB_TIMEOUT_SECONDS: f64 = 900.0;
const POLL_MILLIS: u64 = 250;
const CLASS_TTL: Duration = Duration::from_secs(120);
const CACHE_ENTRIES: usize = 48;
const WAIT_MAX_MS: u64 = 20_000;

#[derive(Debug)]
struct MaskJobError {
    code: String,
    message: String,
}

impl MaskJobError {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
        }
    }
}

enum RunFailure {
    Explicit(MaskJobError),
    Unreachable,
    Other,
}

fn explicit(code: &str, message: impl Into<String>) -> RunFailure {
    RunFailure::Explicit(MaskJobError::new(code, message))
}

#[derive(Debug, Deserialize)]
pub struct MaskJobPicture {
    image_producer_job_id: String,
}

#[derive(Debug, Deserialize)]
pub struct MaskJobBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    owner_scope: String,
    picture: MaskJobPicture,
    mode: String,
    #[serde(default)]
    points: Option<Vec<Value>>,
    #[serde(default, rename = "box")]
    box_pixels: Option<Vec<Value>>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default = "default_threshold")]
    threshold: f64,
    #[serde(default = "default_refine")]
    refine_iterations: i64,
    #[serde(default)]
    wait_ms: u64,
}

fn default_threshold() -> f64 {
    0.5
}

fn default_refine() -> i64 {
    2
}

fn valid_picture_job_id(value: &str) -> bool {
    value.len() == 39
        && value.starts_with("imgjob_")
        && value[7..].bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn failure(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": message}})),
    )
        .into_response()
}

fn job_unknown() -> Response {
    failure(
        StatusCode::NOT_FOUND,
        "job_unknown",
        "Generation job is unknown",
    )
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round_ties_even() / 1000.0
}

/// `json.dumps(..., sort_keys=True, separators=(",", ":"))` for the cache key.
fn canonical(value: &Value) -> String {
    match value {
        Value::Object(object) => {
            let mut keys: Vec<&String> = object.keys().collect();
            keys.sort();
            let rows: Vec<String> = keys
                .into_iter()
                .map(|key| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(key).unwrap_or_else(|_| "\"\"".to_string()),
                        canonical(&object[key])
                    )
                })
                .collect();
            format!("{{{}}}", rows.join(","))
        }
        Value::Array(rows) => format!(
            "[{}]",
            rows.iter().map(canonical).collect::<Vec<_>>().join(",")
        ),
        other => serde_json::to_string(other).unwrap_or_else(|_| "null".to_string()),
    }
}

struct NormalizeInput<'a> {
    mode: &'a str,
    points: Option<&'a [Value]>,
    box_pixels: Option<&'a [Value]>,
    text: Option<&'a str>,
    threshold: f64,
    refine_iterations: i64,
    width: u32,
    height: u32,
}

/// Validate and canonicalise one request against the picture size, with the
/// Python `normalize` messages.
fn normalize(input: &NormalizeInput<'_>) -> Result<Value, MaskJobError> {
    if !MODES.contains(&input.mode) {
        return Err(MaskJobError::new(
            "invalid_mask_request",
            format!("Mask mode is one of {}", MODES.join(", ")),
        ));
    }
    let mut out = Map::new();
    out.insert("mode".to_string(), Value::String(input.mode.to_string()));
    if !input.threshold.is_finite() || !(0.0..=1.0).contains(&input.threshold) {
        return Err(MaskJobError::new(
            "invalid_mask_request",
            "Mask threshold is a number from 0 to 1",
        ));
    }
    if !(0..=5).contains(&input.refine_iterations) {
        return Err(MaskJobError::new(
            "invalid_mask_request",
            "Mask refine_iterations is a whole number from 0 to 5",
        ));
    }
    if input.mode == "background" {
        return Ok(Value::Object(out));
    }
    out.insert(
        "threshold".to_string(),
        Value::from(round3(input.threshold)),
    );
    out.insert(
        "refine_iterations".to_string(),
        Value::from(input.refine_iterations),
    );
    match input.mode {
        "points" => {
            let points_error = || {
                MaskJobError::new(
                    "invalid_mask_request",
                    format!("Mask points is a list of 1 to {MAX_POINTS} points {{x, y, label}}"),
                )
            };
            let Some(points) = input.points else {
                return Err(points_error());
            };
            if points.is_empty() || points.len() > MAX_POINTS {
                return Err(points_error());
            }
            let (max_x, max_y) = (i64::from(input.width) - 1, i64::from(input.height) - 1);
            let mut clean = Vec::with_capacity(points.len());
            for (index, point) in points.iter().enumerate() {
                let coordinate_error = || {
                    MaskJobError::new(
                        "invalid_mask_request",
                        format!(
                            "Mask points[{index}] takes whole-pixel x 0-{max_x}, y 0-{max_y} and label 0 or 1"
                        ),
                    )
                };
                let Some(object) = point.as_object() else {
                    return Err(MaskJobError::new(
                        "invalid_mask_request",
                        format!("Mask points[{index}] is an object {{x, y, label}}"),
                    ));
                };
                let x = object
                    .get("x")
                    .and_then(Value::as_i64)
                    .ok_or_else(coordinate_error)?;
                let y = object
                    .get("y")
                    .and_then(Value::as_i64)
                    .ok_or_else(coordinate_error)?;
                let label = object
                    .get("label")
                    .map_or(Some(1), Value::as_i64)
                    .filter(|label| matches!(label, 0 | 1))
                    .ok_or_else(coordinate_error)?;
                if x < 0 || x > max_x || y < 0 || y > max_y {
                    return Err(coordinate_error());
                }
                clean.push(json!({"x": x, "y": y, "label": label}));
            }
            if !clean
                .iter()
                .any(|point| point.get("label").and_then(Value::as_i64) == Some(1))
            {
                return Err(MaskJobError::new(
                    "invalid_mask_request",
                    "Mask points need at least one point with label 1",
                ));
            }
            out.insert("points".to_string(), Value::Array(clean));
        }
        "box" => {
            let box_error = || {
                MaskJobError::new(
                    "invalid_mask_request",
                    "Mask box is [x, y, w, h] in whole pixels",
                )
            };
            let Some(box_pixels) = input.box_pixels else {
                return Err(box_error());
            };
            if box_pixels.len() != 4 {
                return Err(box_error());
            }
            let mut numbers = [0_i64; 4];
            for (slot, value) in numbers.iter_mut().zip(box_pixels) {
                *slot = value.as_i64().ok_or_else(box_error)?;
            }
            let [x, y, w, h] = numbers;
            let fits = |start: i64, length: i64, limit: u32| {
                start
                    .checked_add(length)
                    .is_none_or(|end| end <= i64::from(limit))
            };
            if x < 0
                || y < 0
                || w < 2
                || h < 2
                || !fits(x, w, input.width)
                || !fits(y, h, input.height)
            {
                return Err(MaskJobError::new(
                    "invalid_mask_request",
                    format!(
                        "Mask box must lie on the {} x {} picture and be at least 2 x 2 pixels",
                        input.width, input.height
                    ),
                ));
            }
            out.insert("box".to_string(), json!([x, y, w, h]));
        }
        _ => {
            let text_error = || {
                MaskJobError::new(
                    "invalid_mask_request",
                    format!("Mask text is one line of 1 to {MAX_TEXT} characters"),
                )
            };
            let Some(text) = input.text else {
                return Err(text_error());
            };
            if text.trim().is_empty()
                || text.chars().count() > MAX_TEXT
                || text.chars().any(|ch| u32::from(ch) < 32)
            {
                return Err(text_error());
            }
            out.insert(
                "text".to_string(),
                Value::String(text.split_whitespace().collect::<Vec<_>>().join(" ")),
            );
        }
    }
    Ok(Value::Object(out))
}

fn required_classes(mode: &str) -> Vec<&'static str> {
    if mode == "background" {
        return vec![
            "LoadImage",
            "LoadBackgroundRemovalModel",
            "RemoveBackground",
            "MaskToImage",
            "PreviewImage",
        ];
    }
    let mut classes = vec![
        "LoadImage",
        "CheckpointLoaderSimple",
        "SAM3_Detect",
        "MaskToImage",
        "PreviewImage",
    ];
    match mode {
        "points" => classes.push("PrimitiveString"),
        "box" => classes.push("PrimitiveBoundingBox"),
        _ => classes.push("CLIPTextEncode"),
    }
    classes
}

fn loader_options(info: &Value, field: &str) -> Vec<String> {
    let Some(spec) = info
        .get("input")
        .and_then(|value| value.get("required"))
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

fn coords(points: &[Value], label: i64) -> String {
    let rows: Vec<Value> = points
        .iter()
        .filter_map(|point| {
            let object = point.as_object()?;
            if object.get("label").and_then(Value::as_i64) != Some(label) {
                return None;
            }
            Some(json!({"x": object.get("x")?.as_i64()?, "y": object.get("y")?.as_i64()?}))
        })
        .collect();
    serde_json::to_string(&Value::Array(rows)).unwrap_or_else(|_| "[]".to_string())
}

/// The API-format graph for one normalised request (byte-stable), exactly as
/// the Python `build_graph`.
fn build_graph(spec: &Value, image_name: &str) -> Value {
    let mode = spec.get("mode").and_then(Value::as_str).unwrap_or("text");
    let mut graph = Map::new();
    graph.insert(
        "1".to_string(),
        json!({"class_type": "LoadImage", "inputs": {"image": image_name}}),
    );
    if mode == "background" {
        graph.insert(
            "2".to_string(),
            json!({"class_type": "LoadBackgroundRemovalModel", "inputs": {"bg_removal_name": BIREFNET_FILE}}),
        );
        graph.insert(
            "3".to_string(),
            json!({"class_type": "RemoveBackground", "inputs": {"bg_removal_model": ["2", 0], "image": ["1", 0]}}),
        );
    } else {
        graph.insert(
            "2".to_string(),
            json!({"class_type": "CheckpointLoaderSimple", "inputs": {"ckpt_name": SAM3_FILE}}),
        );
        let mut detect = Map::new();
        detect.insert("model".to_string(), json!(["2", 0]));
        detect.insert("image".to_string(), json!(["1", 0]));
        detect.insert(
            "threshold".to_string(),
            spec.get("threshold").cloned().unwrap_or_else(|| json!(0.5)),
        );
        detect.insert(
            "refine_iterations".to_string(),
            spec.get("refine_iterations")
                .cloned()
                .unwrap_or_else(|| json!(2)),
        );
        detect.insert("individual_masks".to_string(), json!(false));
        match mode {
            "points" => {
                let points = spec
                    .get("points")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                graph.insert(
                    "6".to_string(),
                    json!({"class_type": "PrimitiveString", "inputs": {"value": coords(points, 1)}}),
                );
                detect.insert("positive_coords".to_string(), json!(["6", 0]));
                let negative = coords(points, 0);
                if negative != "[]" {
                    graph.insert(
                        "7".to_string(),
                        json!({"class_type": "PrimitiveString", "inputs": {"value": negative}}),
                    );
                    detect.insert("negative_coords".to_string(), json!(["7", 0]));
                }
            }
            "box" => {
                let box_pixels = spec
                    .get("box")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let value =
                    |index: usize| box_pixels.get(index).and_then(Value::as_i64).unwrap_or(0);
                graph.insert(
                    "6".to_string(),
                    json!({"class_type": "PrimitiveBoundingBox", "inputs": {"x": value(0), "y": value(1), "width": value(2), "height": value(3)}}),
                );
                detect.insert("bboxes".to_string(), json!(["6", 0]));
            }
            _ => {
                let text = spec.get("text").and_then(Value::as_str).unwrap_or("");
                graph.insert(
                    "6".to_string(),
                    json!({"class_type": "CLIPTextEncode", "inputs": {"text": text, "clip": ["2", 1]}}),
                );
                detect.insert("conditioning".to_string(), json!(["6", 0]));
            }
        }
        graph.insert(
            "3".to_string(),
            json!({"class_type": "SAM3_Detect", "inputs": Value::Object(detect)}),
        );
    }
    graph.insert(
        "4".to_string(),
        json!({"class_type": "MaskToImage", "inputs": {"mask": ["3", 0]}}),
    );
    graph.insert(
        "5".to_string(),
        json!({"class_type": "PreviewImage", "inputs": {"images": ["4", 0]}}),
    );
    Value::Object(graph)
}

struct Entry {
    result: Option<Value>,
    started: Instant,
    last_used: Instant,
}

struct JobInput {
    spec: Value,
    picture: Vec<u8>,
    picture_sha256: String,
    width: u32,
    height: u32,
    origin: String,
}

struct Service {
    entries: Mutex<HashMap<String, Arc<Mutex<Entry>>>>,
    classes: Mutex<HashMap<String, (Instant, Option<Value>)>>,
}

impl Service {
    fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            classes: Mutex::new(HashMap::new()),
        }
    }

    fn peek(&self, key: &str) -> Option<Value> {
        let mut entries = self.entries.lock().expect("mask jobs");
        peek_locked(&mut entries, key)
    }

    fn start(&self, key: String, job: JobInput) -> Value {
        let mut entries = self.entries.lock().expect("mask jobs");
        if let Some(state) = peek_locked(&mut entries, &key) {
            return state;
        }
        let entry = Arc::new(Mutex::new(Entry {
            result: None,
            started: Instant::now(),
            last_used: Instant::now(),
        }));
        entries.insert(key, entry.clone());
        trim(&mut entries);
        drop(entries);
        tokio::spawn(async move {
            let result = run(job).await;
            let mut entry = entry.lock().expect("mask entry");
            entry.result = Some(result);
            entry.last_used = Instant::now();
        });
        json!({"state": "running", "elapsed_ms": 0})
    }

    async fn wait(&self, key: &str, wait_ms: u64) -> Option<Value> {
        let deadline = Instant::now() + Duration::from_millis(wait_ms);
        loop {
            let entry = self.entries.lock().expect("mask jobs").get(key).cloned()?;
            let done = entry.lock().expect("mask entry").result.is_some();
            if done || Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.peek(key)
    }

    async fn class_info(
        &self,
        client: &cineo_generation::ComfyClient,
        name: &str,
    ) -> Result<Option<Value>, RunFailure> {
        let cached = self
            .classes
            .lock()
            .expect("mask classes")
            .get(name)
            .cloned();
        if let Some((at, info)) = cached {
            if at.elapsed() < CLASS_TTL {
                return Ok(info);
            }
        }
        let body = match client.object_info(name).await {
            Ok(body) => body,
            Err(error) if error.code == "unreachable" => return Err(RunFailure::Unreachable),
            Err(_) => return Err(RunFailure::Other),
        };
        let info = body.get(name).filter(|value| value.is_object()).cloned();
        self.classes
            .lock()
            .expect("mask classes")
            .insert(name.to_string(), (Instant::now(), info.clone()));
        Ok(info)
    }

    async fn check_nodes(
        &self,
        client: &cineo_generation::ComfyClient,
        mode: &str,
    ) -> Result<(), RunFailure> {
        for name in required_classes(mode) {
            if self.class_info(client, name).await?.is_none() {
                return Err(explicit(
                    "mask_node_missing",
                    format!("ComfyUI has no {name} node"),
                ));
            }
        }
        let (loader, field, wanted) = if mode == "background" {
            (
                "LoadBackgroundRemovalModel",
                "bg_removal_name",
                BIREFNET_FILE,
            )
        } else {
            ("CheckpointLoaderSimple", "ckpt_name", SAM3_FILE)
        };
        let info = self
            .class_info(client, loader)
            .await?
            .unwrap_or_else(|| json!({}));
        if !loader_options(&info, field)
            .iter()
            .any(|name| name == wanted)
        {
            return Err(explicit(
                "mask_model_missing",
                format!("ComfyUI has no {wanted}"),
            ));
        }
        Ok(())
    }
}

fn peek_locked(entries: &mut HashMap<String, Arc<Mutex<Entry>>>, key: &str) -> Option<Value> {
    let entry = entries.get(key)?.clone();
    let mut entry = entry.lock().expect("mask entry");
    if let Some(result) = entry.result.clone() {
        if result.get("state").and_then(Value::as_str) == Some("failed") {
            drop(entry);
            entries.remove(key);
            return Some(result);
        }
        entry.last_used = Instant::now();
        return Some(result);
    }
    Some(json!({
        "state": "running",
        "elapsed_ms": entry.started.elapsed().as_millis() as u64
    }))
}

fn trim(entries: &mut HashMap<String, Arc<Mutex<Entry>>>) {
    while entries.len() > CACHE_ENTRIES {
        let oldest = entries
            .iter()
            .filter_map(|(key, entry)| {
                let entry = entry.lock().expect("mask entry");
                entry.result.as_ref()?;
                Some((key.clone(), entry.last_used))
            })
            .min_by_key(|(_, at)| *at)
            .map(|(key, _)| key);
        let Some(key) = oldest else {
            return;
        };
        entries.remove(&key);
    }
}

fn service() -> &'static Arc<Service> {
    static SERVICE: OnceLock<Arc<Service>> = OnceLock::new();
    SERVICE.get_or_init(|| Arc::new(Service::new()))
}

fn failed(prompt_id: Option<String>, error: MaskJobError) -> Value {
    json!({
        "state": "failed",
        "prompt_id": prompt_id,
        "error": {"code": error.code, "message": error.message}
    })
}

async fn run(job: JobInput) -> Value {
    let started = Instant::now();
    let mut prompt_id = None;
    match execute(&job, started, &mut prompt_id).await {
        Ok(value) => value,
        Err(RunFailure::Explicit(error)) => failed(prompt_id, error),
        Err(RunFailure::Unreachable) if prompt_id.is_none() => failed(
            None,
            MaskJobError::new("comfyui_unreachable", "ComfyUI is not running."),
        ),
        Err(RunFailure::Unreachable) => failed(
            prompt_id,
            MaskJobError::new("mask_job_failed", "The mask job failed"),
        ),
        Err(RunFailure::Other) => failed(
            prompt_id,
            MaskJobError::new("mask_job_failed", "The mask job failed"),
        ),
    }
}

async fn execute(
    job: &JobInput,
    started: Instant,
    prompt_id: &mut Option<String>,
) -> Result<Value, RunFailure> {
    let client = cineo_generation::ComfyClient::new(&job.origin).map_err(|error| {
        if error.code == "unreachable" {
            RunFailure::Unreachable
        } else {
            RunFailure::Other
        }
    })?;
    let mode = job
        .spec
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("text");
    service().check_nodes(&client, mode).await?;
    if job.picture.len() > UPLOAD_MAX_BYTES {
        return Err(explicit(
            "mask_picture_too_large",
            "The picture is too large for a mask job",
        ));
    }
    let suffix = &job.picture_sha256[..job.picture_sha256.len().min(32)];
    let image_name = client
        .upload_image(&job.picture, &format!("filmsuite-mask-{suffix}.png"))
        .await
        .map_err(|error| {
            if error.code == "unreachable" {
                RunFailure::Unreachable
            } else {
                explicit("mask_upload_failed", "ComfyUI did not take the picture")
            }
        })?;
    let graph = build_graph(&job.spec, &image_name);
    let prompt = match client
        .submit_extra(
            &graph,
            CLIENT_ID,
            json!({"studio": {"kind": "mask_job", "mode": mode}}),
        )
        .await
    {
        Ok(prompt) => prompt,
        Err(error) if error.code == "unreachable" => return Err(RunFailure::Unreachable),
        Err(error) if error.code == "rejected" => {
            return Err(explicit(
                "mask_job_rejected",
                "ComfyUI refused the mask job",
            ))
        }
        Err(_) => return Err(RunFailure::Other),
    };
    *prompt_id = Some(prompt.clone());
    let submit_at = Instant::now();
    let outputs = loop {
        if started.elapsed().as_secs_f64() >= JOB_TIMEOUT_SECONDS {
            return Err(explicit(
                "mask_job_timeout",
                "The mask job did not finish in time",
            ));
        }
        let history = client
            .history(&prompt)
            .await
            .map_err(|_| RunFailure::Other)?;
        if let Some(item) = history.get(&prompt).filter(|value| value.is_object()) {
            let status = item.get("status").unwrap_or(&Value::Null);
            if status.get("status_str").and_then(Value::as_str) == Some("error") {
                let detail = status
                    .get("messages")
                    .and_then(Value::as_array)
                    .and_then(|messages| {
                        messages.iter().find_map(|message| {
                            let parts = message.as_array()?;
                            if parts.first()?.as_str()? != "execution_error" {
                                return None;
                            }
                            parts.get(1)?.get("exception_message")?.as_str()
                        })
                    })
                    .unwrap_or("");
                let message = if detail.trim().is_empty() {
                    "ComfyUI could not make the mask".to_string()
                } else {
                    format!(
                        "ComfyUI could not make the mask: {}",
                        detail
                            .trim()
                            .lines()
                            .next()
                            .unwrap_or("")
                            .chars()
                            .take(160)
                            .collect::<String>()
                    )
                };
                return Err(explicit("mask_job_failed", message));
            }
            if status.get("completed").and_then(Value::as_bool) == Some(true)
                || status.get("status_str").and_then(Value::as_str) == Some("success")
            {
                break item.get("outputs").cloned().unwrap_or_else(|| json!({}));
            }
        }
        tokio::time::sleep(Duration::from_millis(POLL_MILLIS)).await;
    };
    let image = outputs
        .get("5")
        .and_then(|node| node.get("images"))
        .and_then(Value::as_array)
        .and_then(|images| images.first())
        .filter(|value| value.is_object());
    let Some(image) = image else {
        return Err(explicit("mask_job_failed", "ComfyUI made no mask"));
    };
    let mut reference = Map::new();
    for key in ["filename", "subfolder", "type"] {
        if let Some(value) = image.get(key) {
            reference.insert(
                key.to_string(),
                Value::String(match value {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                }),
            );
        }
    }
    let data = client
        .view(&Value::Object(reference))
        .await
        .map_err(|_| RunFailure::Other)?;
    let one_object = matches!(mode, "points" | "box");
    // w24-edit2 (owner decision 2, Photoshop Select Sky + Refine Edge): a
    // text mask for "sky" is refined by the picture's colour before it is
    // returned (image_mask_jobs.refine_sky_png).
    let sky = mode == "text"
        && job
            .spec
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .eq_ignore_ascii_case("sky");
    let (width, height) = (job.width, job.height);
    let picture = job.picture.clone();
    let mask = tokio::task::spawn_blocking(
        move || -> Result<cineo_media::mask::MaskOutput, cineo_media::mask::MaskError> {
            let mask = cineo_media::mask::mask_from_png(&data, width, height, one_object)?;
            if !sky {
                return Ok(mask);
            }
            let (png, bbox, coverage) = cineo_media::sky::refine_sky_png(&mask.png, &picture)?;
            Ok(cineo_media::mask::MaskOutput {
                sha256: hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&png)),
                png,
                bbox,
                coverage_pct: coverage,
            })
        },
    )
    .await
    .map_err(|_| RunFailure::Other)?
    .map_err(|_| RunFailure::Other)?;
    let model = if mode == "background" {
        json!({"class": "RemoveBackground", "file": BIREFNET_FILE})
    } else {
        json!({"class": "SAM3_Detect", "file": SAM3_FILE})
    };
    Ok(json!({
        "state": "done",
        "prompt_id": prompt,
        "empty": mask.bbox.is_none(),
        "mask": {
            "png_b64": base64::engine::general_purpose::STANDARD.encode(&mask.png),
            "width": job.width,
            "height": job.height,
            "bbox": mask.bbox,
            "coverage_pct": mask.coverage_pct,
            "sha256": mask.sha256
        },
        "model": model,
        "ms": started.elapsed().as_millis() as u64,
        "comfy_ms": submit_at.elapsed().as_millis() as u64
    }))
}

fn envelope(
    owner_scope: &str,
    job_id: &str,
    picture: &cineo_media::Picture,
    spec: &Value,
    state: Value,
) -> Value {
    let mut out = Map::new();
    out.insert("schema".to_string(), Value::String(SCHEMA.to_string()));
    out.insert(
        "owner_scope".to_string(),
        Value::String(owner_scope.to_string()),
    );
    out.insert(
        "image_producer_job_id".to_string(),
        Value::String(job_id.to_string()),
    );
    out.insert(
        "picture".to_string(),
        json!({"sha256": picture.sha256, "width": picture.width, "height": picture.height}),
    );
    out.insert("request".to_string(), spec.clone());
    if let Some(object) = state.as_object() {
        for (key, value) in object {
            out.insert(key.clone(), value.clone());
        }
    }
    Value::Object(out)
}

pub async fn mask_job(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MaskJobBody>,
) -> Response {
    if body
        .schema
        .as_deref()
        .is_some_and(|schema| schema != SCHEMA)
        || !valid_owner_scope(&body.owner_scope)
        || !valid_picture_job_id(&body.picture.image_producer_job_id)
        || body.wait_ms > WAIT_MAX_MS
    {
        return failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_mask_request",
            "The mask request is invalid",
        );
    }
    if !MODES.contains(&body.mode.as_str()) {
        return failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_mask_request",
            &format!("Mask mode is one of {}", MODES.join(", ")),
        );
    }
    let home = &state.layout.home;
    let job_id = body.picture.image_producer_job_id.as_str();
    if let Some(job) = cineo_generation::read_image_job(home, job_id) {
        if cineo_generation::image_owner(home, &job).as_deref() != Some(body.owner_scope.as_str()) {
            return job_unknown();
        }
        if job.get("state").and_then(Value::as_str) != Some("published") {
            return Json(json!({
                "error": {"code": "picture_not_ready", "message": "The picture is not ready yet"}
            }))
            .into_response();
        }
    }
    let Some(picture) = cineo_media::picture(home, job_id) else {
        return job_unknown();
    };
    if picture.owner_scope != body.owner_scope {
        return job_unknown();
    }
    let Ok(data) = tokio::fs::read(&picture.path).await else {
        return failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "mask_job_failed",
            "The mask job failed",
        );
    };
    let input = NormalizeInput {
        mode: &body.mode,
        points: body.points.as_deref(),
        box_pixels: body.box_pixels.as_deref(),
        text: body.text.as_deref(),
        threshold: body.threshold,
        refine_iterations: body.refine_iterations,
        width: picture.width,
        height: picture.height,
    };
    let spec = match normalize(&input) {
        Ok(spec) => spec,
        Err(error) => {
            return failure(
                StatusCode::UNPROCESSABLE_ENTITY,
                &error.code,
                &error.message,
            )
        }
    };
    let key = hex::encode(Sha256::digest(
        format!("{}|{}", picture.sha256, canonical(&spec)).as_bytes(),
    ));
    let origin = state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
    let job = JobInput {
        spec: spec.clone(),
        picture: data,
        picture_sha256: picture.sha256.clone(),
        width: picture.width,
        height: picture.height,
        origin,
    };
    let mut job_state = service().start(key.clone(), job);
    if job_state.get("state").and_then(Value::as_str) == Some("running") && body.wait_ms > 0 {
        if let Some(result) = service().wait(&key, body.wait_ms).await {
            job_state = result;
        }
    }
    Json(envelope(
        &body.owner_scope,
        job_id,
        &picture,
        &spec,
        job_state,
    ))
    .into_response()
}
