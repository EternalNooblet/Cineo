//! `/api/image/geometry-job`: MoGe-2 surface normals and depth of an owned,
//! published picture. Ported from
//! `core/dashboard/generation/image_geometry_jobs.py` and the geometry section
//! of `core/dashboard/routes/image/mask_1.py`. The mask-job machinery's shape
//! is reused: one cached job per picture, the same queueing, long-poll and
//! finite ComfyUI failures.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine as _;
use image::imageops::FilterType;
use image::ImageEncoder;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::AppState;

const SCHEMA: &str = "studio.image-geometry-job/1";
const CLIENT_ID: &str = "filmsuite-geometry";
const MOGE_FILE: &str = "moge_2_vitl_normal_fp16.safetensors";
const RESOLUTION_LEVEL: u64 = 9;
const REQUIRED_CLASSES: [&str; 5] = [
    "LoadImage",
    "LoadMoGeModel",
    "MoGeInference",
    "MoGeRender",
    "PreviewImage",
];
const UPLOAD_MAX_BYTES: usize = 64 * 1024 * 1024;
const JOB_TIMEOUT_SECONDS: f64 = 900.0;
const POLL_MILLIS: u64 = 250;
const CLASS_TTL: Duration = Duration::from_secs(120);
const CACHE_ENTRIES: usize = 48;
const WAIT_MAX_MS: u64 = 20_000;

#[derive(Debug)]
struct GeometryError {
    code: String,
    message: String,
}

impl GeometryError {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
        }
    }
}

enum RunFailure {
    Explicit(GeometryError),
    Unreachable,
    Other,
}

fn explicit(code: &str, message: impl Into<String>) -> RunFailure {
    RunFailure::Explicit(GeometryError::new(code, message))
}

#[derive(Debug, Deserialize)]
pub struct GeometryPicture {
    image_producer_job_id: String,
}

#[derive(Debug, Deserialize)]
pub struct GeometryBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    owner_scope: String,
    picture: GeometryPicture,
    #[serde(default)]
    wait_ms: u64,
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

fn valid_picture_job_id(value: &str) -> bool {
    value.len() == 39
        && value.starts_with("imgjob_")
        && value[7..]
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// The API-format graph (byte-stable), exactly as the Python `build_graph`.
fn build_graph(image_name: &str) -> Value {
    json!({
        "1": {"class_type": "LoadImage", "inputs": {"image": image_name}},
        "2": {"class_type": "LoadMoGeModel", "inputs": {"model_name": MOGE_FILE}},
        "3": {"class_type": "MoGeInference", "inputs": {
            "moge_model": ["2", 0], "image": ["1", 0], "resolution_level": RESOLUTION_LEVEL,
            "fov_x_degrees": 0.0, "batch_size": 1, "force_projection": true,
            "apply_mask": false, "refine_steps": 0
        }},
        "4": {"class_type": "MoGeRender", "inputs": {"moge_geometry": ["3", 0], "output": "normal_opengl"}},
        "5": {"class_type": "PreviewImage", "inputs": {"images": ["4", 0]}},
        "6": {"class_type": "MoGeRender", "inputs": {"moge_geometry": ["3", 0], "output": "depth"}},
        "7": {"class_type": "PreviewImage", "inputs": {"images": ["6", 0]}}
    })
}

fn cache_key(picture_sha256: &str) -> String {
    hex::encode(Sha256::digest(
        format!("{picture_sha256}|geometry+depth|{MOGE_FILE}|{RESOLUTION_LEVEL}").as_bytes(),
    ))
}

fn encode_png(
    width: u32,
    height: u32,
    color: image::ExtendedColorType,
    data: &[u8],
) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out)
        .write_image(data, width, height, color)
        .ok()?;
    Some(out)
}

/// MoGeRender output -> RGB PNG at source size, and the mean z (a
/// frontal-plane sanity value).
fn normals_from_png(data: &[u8], width: u32, height: u32) -> Option<(Vec<u8>, f64)> {
    let decoded = image::load_from_memory(data).ok()?;
    let mut normal = decoded.to_rgb8();
    if normal.dimensions() != (width, height) {
        normal = image::imageops::resize(&normal, width, height, FilterType::Triangle);
    }
    let total = f64::from(width) * f64::from(height);
    let sum: u64 = normal.pixels().map(|pixel| u64::from(pixel[2])).sum();
    let mean_z = ((sum as f64) / total) / 255.0 * 2.0 - 1.0;
    let mean_z = (mean_z * 1000.0).round_ties_even() / 1000.0;
    let png = encode_png(
        width,
        height,
        image::ExtendedColorType::Rgb8,
        normal.as_raw(),
    )?;
    Some((png, mean_z))
}

/// MoGeRender depth output -> one-channel (L) PNG at source size.
fn depth_from_png(data: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let decoded = image::load_from_memory(data).ok()?;
    let mut depth = decoded.to_luma8();
    if depth.dimensions() != (width, height) {
        depth = image::imageops::resize(&depth, width, height, FilterType::Triangle);
    }
    encode_png(width, height, image::ExtendedColorType::L8, depth.as_raw())
}

struct Entry {
    result: Option<Value>,
    started: Instant,
    last_used: Instant,
}

struct JobInput {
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
        let mut entries = self.entries.lock().expect("geometry jobs");
        peek_locked(&mut entries, key)
    }

    fn start(&self, key: String, job: JobInput) -> Value {
        let mut entries = self.entries.lock().expect("geometry jobs");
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
            let mut entry = entry.lock().expect("geometry entry");
            entry.result = Some(result);
            entry.last_used = Instant::now();
        });
        json!({"state": "running", "elapsed_ms": 0})
    }

    async fn wait(&self, key: &str, wait_ms: u64) -> Option<Value> {
        let deadline = Instant::now() + Duration::from_millis(wait_ms);
        loop {
            let entry = self
                .entries
                .lock()
                .expect("geometry jobs")
                .get(key)
                .cloned()?;
            let done = entry.lock().expect("geometry entry").result.is_some();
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
            .expect("geometry classes")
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
            .expect("geometry classes")
            .insert(name.to_string(), (Instant::now(), info.clone()));
        Ok(info)
    }

    async fn check_nodes(&self, client: &cineo_generation::ComfyClient) -> Result<(), RunFailure> {
        for name in REQUIRED_CLASSES {
            if self.class_info(client, name).await?.is_none() {
                return Err(explicit(
                    "geometry_node_missing",
                    format!("ComfyUI has no {name} node"),
                ));
            }
        }
        let info = self
            .class_info(client, "LoadMoGeModel")
            .await?
            .unwrap_or_else(|| json!({}));
        if !loader_options(&info, "model_name")
            .iter()
            .any(|name| name == MOGE_FILE)
        {
            return Err(explicit(
                "geometry_model_missing",
                format!("ComfyUI has no {MOGE_FILE}"),
            ));
        }
        Ok(())
    }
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

fn peek_locked(entries: &mut HashMap<String, Arc<Mutex<Entry>>>, key: &str) -> Option<Value> {
    let entry = entries.get(key)?.clone();
    let mut entry = entry.lock().expect("geometry entry");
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
                let entry = entry.lock().expect("geometry entry");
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

fn failed(prompt_id: Option<String>, error: GeometryError) -> Value {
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
            GeometryError::new("comfyui_unreachable", "ComfyUI is not running."),
        ),
        Err(RunFailure::Unreachable) | Err(RunFailure::Other) => failed(
            prompt_id,
            GeometryError::new("geometry_job_failed", "The geometry job failed"),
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
    service().check_nodes(&client).await?;
    if job.picture.len() > UPLOAD_MAX_BYTES {
        return Err(explicit(
            "geometry_picture_too_large",
            "The picture is too large for the light tool",
        ));
    }
    let suffix = &job.picture_sha256[..job.picture_sha256.len().min(32)];
    let image_name = client
        .upload_image(&job.picture, &format!("filmsuite-geometry-{suffix}.png"))
        .await
        .map_err(|error| {
            if error.code == "unreachable" {
                RunFailure::Unreachable
            } else {
                RunFailure::Other
            }
        })?;
    let prompt = match client
        .submit_extra(
            &build_graph(&image_name),
            CLIENT_ID,
            json!({"studio": {"kind": "geometry_job"}}),
        )
        .await
    {
        Ok(prompt) if !prompt.is_empty() => prompt,
        Ok(_) => {
            return Err(explicit(
                "geometry_job_rejected",
                "ComfyUI refused the geometry job",
            ))
        }
        Err(error) if error.code == "unreachable" => return Err(RunFailure::Unreachable),
        Err(error) if error.code == "rejected" => {
            return Err(explicit(
                "geometry_job_rejected",
                "ComfyUI refused the geometry job",
            ))
        }
        Err(_) => return Err(RunFailure::Other),
    };
    *prompt_id = Some(prompt.clone());
    let outputs = loop {
        if started.elapsed().as_secs_f64() >= JOB_TIMEOUT_SECONDS {
            return Err(explicit(
                "geometry_job_timeout",
                "The geometry job did not finish in time",
            ));
        }
        let history = client
            .history(&prompt)
            .await
            .map_err(|_| RunFailure::Other)?;
        if let Some(item) = history.get(&prompt).filter(|value| value.is_object()) {
            let status = item.get("status").unwrap_or(&Value::Null);
            if status.get("status_str").and_then(Value::as_str) == Some("error") {
                return Err(explicit(
                    "geometry_job_failed",
                    "ComfyUI could not read the shapes of the picture",
                ));
            }
            if status.get("completed").and_then(Value::as_bool) == Some(true)
                || status.get("status_str").and_then(Value::as_str) == Some("success")
            {
                break item.get("outputs").cloned().unwrap_or_else(|| json!({}));
            }
        }
        tokio::time::sleep(Duration::from_millis(POLL_MILLIS)).await;
    };
    let normal_image = outputs
        .get("5")
        .and_then(|node| node.get("images"))
        .and_then(Value::as_array)
        .and_then(|images| images.first())
        .filter(|value| value.is_object())
        .cloned();
    let Some(normal_image) = normal_image else {
        return Err(explicit(
            "geometry_job_failed",
            "ComfyUI made no normal map",
        ));
    };
    let normal_data = client
        .view(&normal_image)
        .await
        .map_err(|_| RunFailure::Other)?;
    let (width, height) = (job.width, job.height);
    let normal_block =
        tokio::task::spawn_blocking(move || normals_from_png(&normal_data, width, height))
            .await
            .map_err(|_| RunFailure::Other)?;
    let Some((normal_png, mean_z)) = normal_block else {
        return Err(RunFailure::Other);
    };
    let depth_image = outputs
        .get("7")
        .and_then(|node| node.get("images"))
        .and_then(Value::as_array)
        .and_then(|images| images.first())
        .filter(|value| value.is_object())
        .cloned();
    let Some(depth_image) = depth_image else {
        return Err(explicit("geometry_job_failed", "ComfyUI made no depth map"));
    };
    let depth_data = client
        .view(&depth_image)
        .await
        .map_err(|_| RunFailure::Other)?;
    let (width, height) = (job.width, job.height);
    let depth_png = tokio::task::spawn_blocking(move || depth_from_png(&depth_data, width, height))
        .await
        .map_err(|_| RunFailure::Other)?;
    let Some(depth_png) = depth_png else {
        return Err(RunFailure::Other);
    };
    Ok(json!({
        "state": "done",
        "prompt_id": prompt,
        "normals": {
            "png_b64": base64::engine::general_purpose::STANDARD.encode(&normal_png),
            "width": job.width,
            "height": job.height,
            "convention": "opengl",
            "mean_z": mean_z,
            "sha256": hex::encode(Sha256::digest(&normal_png))
        },
        "depth": {
            "png_b64": base64::engine::general_purpose::STANDARD.encode(&depth_png),
            "width": job.width,
            "height": job.height,
            "convention": "disparity",
            "sha256": hex::encode(Sha256::digest(&depth_png))
        },
        "model": {"class": "MoGeInference", "file": MOGE_FILE},
        "ms": started.elapsed().as_millis() as u64
    }))
}

fn envelope(
    owner_scope: &str,
    job_id: &str,
    picture: &cineo_media::Picture,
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
    if let Some(object) = state.as_object() {
        for (key, value) in object {
            out.insert(key.clone(), value.clone());
        }
    }
    Value::Object(out)
}

pub async fn job(State(state): State<Arc<AppState>>, Json(body): Json<GeometryBody>) -> Response {
    if body
        .schema
        .as_deref()
        .is_some_and(|schema| schema != SCHEMA)
        || !crate::valid_owner_scope(&body.owner_scope)
        || !valid_picture_job_id(&body.picture.image_producer_job_id)
        || body.wait_ms > WAIT_MAX_MS
    {
        return failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_geometry_request",
            "The geometry request is invalid",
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
            "image_state_unavailable",
            "Image state is unavailable",
        );
    };
    let key = cache_key(&picture.sha256);
    let origin = state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
    let input = JobInput {
        picture: data,
        picture_sha256: picture.sha256.clone(),
        width: picture.width,
        height: picture.height,
        origin,
    };
    let mut job_state = service().start(key.clone(), input);
    if job_state.get("state").and_then(Value::as_str) == Some("running") && body.wait_ms > 0 {
        if let Some(result) = service().wait(&key, body.wait_ms).await {
            job_state = result;
        }
    }
    Json(envelope(&body.owner_scope, job_id, &picture, job_state)).into_response()
}
