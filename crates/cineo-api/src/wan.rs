//! `/api/projects/{project_id}/wan`: the local Wan 2.2 TI2V 5B target over
//! ComfyUI, ported from `local/cineo/wan.py`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Path as AxumPath, State};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use uuid::Uuid;

use crate::{json_error, AppState, AuthKind};

const STORE_NAME: &str = "wan-jobs.json";
const DEFAULT_WIDTH: i64 = 640;
const DEFAULT_HEIGHT: i64 = 384;
const DEFAULT_FRAMES: i64 = 33;
const DEFAULT_STEPS: i64 = 10;
const DEFAULT_CFG: f64 = 5.0;
const DEFAULT_SEED: u64 = 42;
const MAX_FRAMES: i64 = 161;
const MAX_STEPS: i64 = 40;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WanBody {
    prompt: String,
    #[serde(default = "default_width")]
    width: i64,
    #[serde(default = "default_height")]
    height: i64,
    #[serde(default = "default_frames")]
    frames: i64,
    #[serde(default = "default_steps")]
    steps: i64,
    #[serde(default = "default_cfg")]
    cfg: f64,
    #[serde(default = "default_seed")]
    seed: u64,
}

fn default_width() -> i64 {
    DEFAULT_WIDTH
}
fn default_height() -> i64 {
    DEFAULT_HEIGHT
}
fn default_frames() -> i64 {
    DEFAULT_FRAMES
}
fn default_steps() -> i64 {
    DEFAULT_STEPS
}
fn default_cfg() -> f64 {
    DEFAULT_CFG
}
fn default_seed() -> u64 {
    DEFAULT_SEED
}

fn store_path(state: &AppState) -> PathBuf {
    state.layout.home.join(STORE_NAME)
}

fn store_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn read_store(path: &Path) -> Map<String, Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.get("jobs").and_then(Value::as_object).cloned())
        .unwrap_or_default()
}

fn write_store(path: &Path, jobs: &Map<String, Value>) {
    let document = json!({"jobs": jobs});
    let mut text = serde_json::to_string_pretty(&document).unwrap_or_else(|_| "{}".to_string());
    text.push('\n');
    let _ = cineo_store::atomic_write(path, text.as_bytes(), 0o600);
}

fn now_text() -> String {
    Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn safe_text(value: &str, limit: usize) -> String {
    let collapsed = value.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(limit).collect()
}

fn prompt_text(prompt: &str) -> String {
    prompt
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(4000)
        .collect()
}

fn grid(value: i64, step: i64, min: i64, max: i64) -> i64 {
    (value / step * step).clamp(min, max)
}

fn create_job(state: &AppState, project_id: &str, body: &WanBody) -> Value {
    let job = json!({
        "id": format!("wan_{}", Uuid::new_v4().simple()),
        "project_id": project_id,
        "state": "queued",
        "progress": 0.0,
        "created_at": now_text(),
        "updated_at": now_text(),
        "prompt": prompt_text(&body.prompt),
        "width": grid(body.width, 16, 256, 1024),
        "height": grid(body.height, 16, 256, 1024),
        "frames": (((body.frames - 1) / 4) * 4 + 1).clamp(17, MAX_FRAMES),
        "steps": body.steps.clamp(4, MAX_STEPS),
        "cfg": body.cfg.clamp(1.0, 20.0),
        "seed": body.seed.min(9_223_372_036_854_775_807),
        "provider_job_id": null,
        "media_name": null,
        "duration_seconds": null,
        "reason": null
    });
    let path = store_path(state);
    let _guard = store_lock();
    let mut jobs = read_store(&path);
    if let Some(id) = job.get("id").and_then(Value::as_str) {
        jobs.insert(id.to_string(), job.clone());
    }
    write_store(&path, &jobs);
    job
}

fn update_job(state: &AppState, job_id: &str, fields: &[(&str, Value)]) -> Option<Value> {
    let path = store_path(state);
    let _guard = store_lock();
    let mut jobs = read_store(&path);
    let job = jobs.get_mut(job_id)?.as_object_mut()?;
    for (key, value) in fields {
        job.insert((*key).to_string(), value.clone());
    }
    job.insert("updated_at".to_string(), Value::String(now_text()));
    let job = Value::Object(job.clone());
    write_store(&path, &jobs);
    Some(job)
}

fn get_job(state: &AppState, job_id: &str) -> Option<Value> {
    let path = store_path(state);
    let _guard = store_lock();
    read_store(&path).get(job_id).cloned()
}

fn list_jobs(state: &AppState, project_id: &str, limit: usize) -> Vec<Value> {
    let path = store_path(state);
    let _guard = store_lock();
    let mut jobs: Vec<Value> = read_store(&path)
        .values()
        .filter(|job| job.get("project_id").and_then(Value::as_str) == Some(project_id))
        .cloned()
        .collect();
    jobs.sort_by(|left, right| {
        right
            .get("created_at")
            .and_then(Value::as_str)
            .unwrap_or("")
            .cmp(left.get("created_at").and_then(Value::as_str).unwrap_or(""))
    });
    jobs.truncate(limit);
    jobs
}

fn payload(state: &AppState, job: &Value, folder: Option<&Path>) -> Value {
    let mut payload = json!({
        "id": job.get("id"),
        "job_id": job.get("id"),
        "kind": "video",
        "module": "wan",
        "label": job.get("prompt").and_then(Value::as_str).filter(|value| !value.is_empty()).unwrap_or("Wan clip"),
        "prompt": job.get("prompt"),
        "state": job.get("state"),
        "progress": job.get("progress"),
        "by": "artist",
        "created_at": job.get("created_at"),
        "updated_at": job.get("updated_at"),
        "reason_text": job.get("reason"),
        "width": job.get("width"),
        "height": job.get("height"),
        "frames": job.get("frames"),
        "steps": job.get("steps"),
        "cfg": job.get("cfg"),
        "seed": job.get("seed"),
        "duration_seconds": job.get("duration_seconds")
    });
    let name = job.get("media_name").and_then(Value::as_str).unwrap_or("");
    if let (Some(folder), true) = (folder, !name.is_empty()) {
        let path = folder.join("media").join("uploads").join(name);
        if path.is_file() {
            let reference = state.media_refs.put(crate::delivery::MediaRef {
                path,
                media_kind: "video".to_string(),
                roots: vec![folder.to_string_lossy().to_string()],
            });
            payload["media_name"] = Value::String(name.to_string());
            payload["stream_url"] = Value::String(format!("/media/stream?ref={reference}"));
            payload["thumb_url"] = Value::String(format!("/media/thumb?ref={reference}"));
        }
    }
    payload
}

fn origin(state: &AppState) -> Result<String, String> {
    let configured = state
        .config
        .comfy_url()
        .unwrap_or_else(|| crate::comfy::DEFAULT_ORIGIN.to_string());
    crate::comfy::normalize(configured.trim())
}

fn graph(job: &Value, prompt: &str) -> Value {
    json!({
        "1": {"class_type": "UnetLoaderGGUF", "inputs": {"unet_name": "Wan2.2-TI2V-5B-Q8_0.gguf"}},
        "2": {"class_type": "CLIPLoader", "inputs": {
            "clip_name": "umt5_xxl_fp8_e4m3fn_scaled.safetensors", "type": "wan", "device": "default"
        }},
        "3": {"class_type": "VAELoader", "inputs": {"vae_name": "Wan2.2_VAE.safetensors"}},
        "4": {"class_type": "CLIPTextEncode", "inputs": {"text": prompt, "clip": ["2", 0]}},
        "5": {"class_type": "CLIPTextEncode", "inputs": {
            "text": "blurry, low quality, distorted, watermark", "clip": ["2", 0]
        }},
        "6": {"class_type": "EmptyHunyuanLatentVideo", "inputs": {
            "width": job["width"], "height": job["height"], "length": job["frames"], "batch_size": 1
        }},
        "7": {"class_type": "ModelSamplingSD3", "inputs": {"model": ["1", 0], "shift": 8.0}},
        "8": {"class_type": "KSampler", "inputs": {
            "model": ["7", 0], "seed": job["seed"], "steps": job["steps"], "cfg": job["cfg"],
            "sampler_name": "euler", "scheduler": "simple", "denoise": 1.0,
            "positive": ["4", 0], "negative": ["5", 0], "latent_image": ["6", 0]
        }},
        "9": {"class_type": "VAEDecode", "inputs": {"samples": ["8", 0], "vae": ["3", 0]}},
        "10": {"class_type": "CreateVideo", "inputs": {"images": ["9", 0], "fps": 24.0}},
        "11": {"class_type": "SaveVideo", "inputs": {
            "video": ["10", 0], "filename_prefix": format!("cineo_wan_{}", job["id"]), "format": "auto"
        }}
    })
}

async fn run(state: Arc<AppState>, job: Value, folder: PathBuf) {
    let job_id = job
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if job_id.is_empty() {
        return;
    }
    let failed = |reason: String| {
        let state = state.clone();
        let job_id = job_id.clone();
        async move {
            let _ = update_job(
                &state,
                &job_id,
                &[
                    ("state", json!("failed")),
                    ("reason", json!(safe_text(&reason, 300))),
                ],
            );
        }
    };
    let origin = match origin(&state) {
        Ok(origin) => origin,
        Err(reason) => {
            failed(reason).await;
            return;
        }
    };
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            failed(format!("{error}")).await;
            return;
        }
    };
    match client
        .get(format!("{origin}/object_info/UnetLoaderGGUF"))
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => {}
        Ok(response) => {
            failed(format!(
                "ComfyUI answered the model check ({})",
                response.status()
            ))
            .await;
            return;
        }
        Err(error) => {
            failed(format!("ComfyUI is unreachable: {error}")).await;
            return;
        }
    }
    let receipt = match client
        .post(format!("{origin}/prompt"))
        .json(&json!({
            "prompt": graph(&job, job.get("prompt").and_then(Value::as_str).unwrap_or("")),
            "client_id": format!("cineo-{job_id}")
        }))
        .send()
        .await
    {
        Ok(receipt) => receipt,
        Err(error) => {
            failed(format!("ComfyUI is unreachable: {error}")).await;
            return;
        }
    };
    if receipt.status().as_u16() != 200 {
        failed(format!(
            "ComfyUI refused the graph ({})",
            receipt.status().as_u16()
        ))
        .await;
        return;
    }
    let receipt: Value = receipt.json().await.unwrap_or(Value::Null);
    let Some(prompt_id) = receipt
        .get("prompt_id")
        .and_then(Value::as_str)
        .map(ToString::to_string)
    else {
        failed("ComfyUI returned no prompt id".to_string()).await;
        return;
    };
    let _ = update_job(
        &state,
        &job_id,
        &[
            ("state", json!("running")),
            ("progress", json!(0.05)),
            ("provider_job_id", json!(prompt_id)),
        ],
    );
    let deadline = Instant::now() + Duration::from_secs(1800);
    let mut output: Option<Value> = None;
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_secs(3)).await;
        let history = client
            .get(format!("{origin}/history/{prompt_id}"))
            .send()
            .await;
        let Ok(history) = history else {
            failed("ComfyUI stopped answering".to_string()).await;
            return;
        };
        if !history.status().is_success() {
            failed(format!(
                "ComfyUI returned the history ({})",
                history.status()
            ))
            .await;
            return;
        }
        let history: Value = history.json().await.unwrap_or(Value::Null);
        let Some(item) = history.get(&prompt_id) else {
            continue;
        };
        let status = item.get("status").filter(|value| value.is_object());
        let progress = status
            .and_then(|status| status.get("progress"))
            .and_then(Value::as_f64)
            .unwrap_or(0.1);
        let _ = update_job(
            &state,
            &job_id,
            &[("progress", json!(progress.clamp(0.05, 0.95)))],
        );
        if status
            .and_then(|status| status.get("status_str"))
            .and_then(Value::as_str)
            == Some("error")
        {
            let mut reason = String::new();
            if let Some(messages) = status
                .and_then(|status| status.get("messages"))
                .and_then(Value::as_array)
            {
                for message in messages {
                    let Some(message) = message.as_array() else {
                        continue;
                    };
                    if message.len() > 1 {
                        if let Some(text) =
                            message[1].get("exception_message").and_then(Value::as_str)
                        {
                            reason = text.to_string();
                        }
                    }
                }
            }
            failed(if reason.is_empty() {
                "ComfyUI failed the graph".to_string()
            } else {
                reason
            })
            .await;
            return;
        }
        if status
            .and_then(|status| status.get("completed"))
            .and_then(Value::as_bool)
            != Some(true)
        {
            continue;
        }
        let outputs = item.get("outputs").and_then(Value::as_object);
        if let Some(outputs) = outputs {
            'nodes: for node in outputs.values() {
                let Some(node) = node.as_object() else {
                    continue;
                };
                for key in ["images", "gifs", "video"] {
                    if let Some(first) = node
                        .get(key)
                        .and_then(Value::as_array)
                        .and_then(|items| items.first())
                        .filter(|value| value.is_object())
                    {
                        output = Some(first.clone());
                        break 'nodes;
                    }
                }
            }
        }
        if output.is_some() {
            break;
        }
    }
    let Some(output) = output else {
        failed("Wan did not finish before the timeout".to_string()).await;
        return;
    };
    let Some(filename) = output.get("filename").and_then(Value::as_str) else {
        failed("Wan returned no video file".to_string()).await;
        return;
    };
    let subfolder = output
        .get("subfolder")
        .and_then(Value::as_str)
        .unwrap_or("");
    let response = client
        .get(format!("{origin}/view"))
        .query(&[
            ("filename", filename),
            ("subfolder", subfolder),
            ("type", "output"),
        ])
        .send()
        .await;
    let Ok(response) = response else {
        failed("ComfyUI did not send the video".to_string()).await;
        return;
    };
    if !response.status().is_success() {
        failed(format!(
            "ComfyUI did not send the video ({})",
            response.status()
        ))
        .await;
        return;
    }
    let bytes = match response.bytes().await {
        Ok(bytes) => bytes,
        Err(_) => {
            failed("ComfyUI did not send the video".to_string()).await;
            return;
        }
    };
    let uploads = folder.join("media").join("uploads");
    if tokio::fs::create_dir_all(&uploads).await.is_err() {
        failed("The video could not be saved".to_string()).await;
        return;
    }
    let target = uploads.join(format!("wan-{job_id}.mp4"));
    if tokio::fs::write(&target, &bytes).await.is_err() {
        failed("The video could not be saved".to_string()).await;
        return;
    }
    let meta = output.get("metadata").filter(|value| value.is_object());
    let width = meta
        .and_then(|meta| meta.get("width"))
        .cloned()
        .unwrap_or_else(|| job.get("width").cloned().unwrap_or(Value::Null));
    let height = meta
        .and_then(|meta| meta.get("height"))
        .cloned()
        .unwrap_or_else(|| job.get("height").cloned().unwrap_or(Value::Null));
    let duration = meta
        .and_then(|meta| meta.get("duration"))
        .cloned()
        .unwrap_or(Value::Null);
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    let _ = update_job(
        &state,
        &job_id,
        &[
            ("state", json!("published")),
            ("progress", json!(1.0)),
            ("media_name", json!(name)),
            ("duration_seconds", duration),
            ("width", width),
            ("height", height),
        ],
    );
}

fn valid_job_id(value: &str) -> bool {
    value.len() == 36
        && value.starts_with("wan_")
        && value[4..].bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub async fn submit(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthKind>,
    AxumPath(project_id): AxumPath<String>,
    Json(body): Json<WanBody>,
) -> Response {
    if auth != AuthKind::Cookie {
        return json_error(
            axum::http::StatusCode::FORBIDDEN,
            "artist_only",
            "Generation is a browser action",
        );
    }
    if !crate::valid_project_id(&project_id) {
        return json_error(
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_project",
            "Invalid project ID",
        );
    }
    let prompt = body.prompt.trim();
    if prompt.is_empty()
        || prompt.chars().count() > 4000
        || !(256..=1024).contains(&body.width)
        || !(256..=1024).contains(&body.height)
        || !(17..=161).contains(&body.frames)
        || !(4..=40).contains(&body.steps)
        || !(1.0..=20.0).contains(&body.cfg)
        || body.seed > 9_223_372_036_854_775_807
    {
        return json_error(
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The Wan request is invalid",
        );
    }
    let folder = match crate::delivery::project_folder(&state, &project_id) {
        Ok(folder) => folder,
        Err(response) => return *response,
    };
    let job = create_job(&state, &project_id, &body);
    if let Some(job_id) = job.get("id").and_then(Value::as_str) {
        let job_id = job_id.to_string();
        let worker_state = state.clone();
        let worker_folder = folder.clone();
        let worker_job = job.clone();
        tokio::spawn(async move {
            run(worker_state, worker_job, worker_folder).await;
        });
        return Json(json!({
            "ok": true,
            "job": payload(&state, &job, Some(&folder)),
            "job_id": job_id
        }))
        .into_response();
    }
    json_error(
        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
        "wan_failed",
        "The Wan job could not be created",
    )
}

pub async fn jobs(
    State(state): State<Arc<AppState>>,
    AxumPath(project_id): AxumPath<String>,
) -> Response {
    if !crate::valid_project_id(&project_id) {
        return json_error(
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_project",
            "Invalid project ID",
        );
    }
    let folder = crate::delivery::project_folder(&state, &project_id).ok();
    let jobs = list_jobs(&state, &project_id, 200);
    let mut running = 0;
    let mut waiting = 0;
    let mut failed = 0;
    for job in &jobs {
        match job.get("state").and_then(Value::as_str) {
            Some("queued" | "waiting") => waiting += 1,
            Some("running" | "submitted") => running += 1,
            Some("failed" | "cancelled" | "error") => failed += 1,
            _ => {}
        }
    }
    let jobs: Vec<Value> = jobs
        .iter()
        .map(|job| payload(&state, job, folder.as_deref()))
        .collect();
    Json(json!({
        "ok": true,
        "jobs": jobs,
        "counts": {"running": running, "waiting": waiting, "failed": failed}
    }))
    .into_response()
}

pub async fn job(
    State(state): State<Arc<AppState>>,
    AxumPath((project_id, job_id)): AxumPath<(String, String)>,
) -> Response {
    if !crate::valid_project_id(&project_id) || !valid_job_id(&job_id) {
        return json_error(
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_job",
            "Invalid job",
        );
    }
    let Some(job) = get_job(&state, &job_id) else {
        return json_error(
            axum::http::StatusCode::NOT_FOUND,
            "job_not_found",
            "That Wan job was not found",
        );
    };
    if job.get("project_id").and_then(Value::as_str) != Some(project_id.as_str()) {
        return json_error(
            axum::http::StatusCode::NOT_FOUND,
            "job_not_found",
            "That Wan job was not found",
        );
    }
    let folder = crate::delivery::project_folder(&state, &project_id).ok();
    Json(json!({"ok": true, "job": payload(&state, &job, folder.as_deref())})).into_response()
}
