//! `/api/media/control/extract|status|stop`: the extraction job orchestration
//! around the control-layer store. Line art runs locally through ffmpeg; the
//! engine-backed pose/depth/edges/camera extractors are reported as problems
//! until their pipeline is ported.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::media_control::{alive, public_item};
use crate::{valid_owner_scope, AppState, ProjectReferenceBody};

const SCHEMA: &str = "studio.control-layers/1";
const LAYERS: [&str; 5] = ["pose", "depth", "edges", "lineart", "camera"];
const EXTRACTORS: [(&str, &str); 5] = [
    ("pose", "sdpose-rtdetr/1"),
    ("depth", "da2-vitl-levelled/2"),
    ("edges", "canny-aux-100-200/1"),
    ("lineart", "is-ffmpeg-medium/1"),
    ("camera", "subject-masked-solve/3"),
];
const MAX_SECONDS: f64 = 60.0;
const LINEART_CHAIN: &str = "[0:v]bilateral=sigmaS=6:sigmaR=0.12,format=gray,gblur=sigma=0.8,split[a][b];[a]dilation[d];[d][b]blend=all_mode=difference,lutyuv=y='clip((val-16-5)*9,0,255)':u=128:v=128,format=yuv420p[v]";

#[derive(Debug)]
struct Source {
    id: String,
    kind: String,
    path: PathBuf,
    label: String,
    sha256: String,
    fps: f64,
    frames: i64,
    width: i64,
    height: i64,
    seconds: f64,
}

#[derive(Debug)]
struct Job {
    id: String,
    owner_scope: String,
    source_id: String,
    layers: Vec<String>,
    state: String,
    current: Option<String>,
    done: Vec<String>,
    items: Vec<Map<String, Value>>,
    problems: Vec<Value>,
    started_at: f64,
    finished_at: Option<f64>,
    stop: bool,
}

impl Job {
    fn public(&self) -> Value {
        json!({
            "schema": SCHEMA,
            "job_id": self.id,
            "owner_scope": self.owner_scope,
            "source_id": self.source_id,
            "layers": self.layers,
            "state": self.state,
            "current": self.current,
            "done": self.done,
            "items": self.items.iter().map(public_item).collect::<Vec<_>>(),
            "problems": self.problems,
            "started_at": self.started_at,
            "finished_at": self.finished_at
        })
    }
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

fn sha256_file(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut digest = Sha256::new();
    std::io::copy(&mut file, &mut digest).ok()?;
    Some(hex::encode(digest.finalize()))
}

fn extractor(layer: &str) -> &'static str {
    EXTRACTORS
        .iter()
        .find(|(value, _)| *value == layer)
        .map(|(_, name)| *name)
        .unwrap_or("")
}

fn layer_label(layer: &str) -> &'static str {
    match layer {
        "pose" => "Pose",
        "depth" => "Depth",
        "edges" => "Edges",
        "lineart" => "Line art",
        "camera" => "Camera move",
        _ => "Layer",
    }
}

fn range_key(range_in: Option<f64>, range_out: Option<f64>) -> String {
    if range_in.is_none() && range_out.is_none() {
        return "all".to_string();
    }
    format!(
        "{:.3}-{}",
        range_in.unwrap_or(0.0),
        range_out
            .map(|value| format!("{value:.3}"))
            .unwrap_or_else(|| "end".to_string())
    )
}

fn item_id_for(source_sha: &str, layer: &str, rkey: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(format!("{source_sha}|{layer}|{}|{rkey}", extractor(layer)).as_bytes());
    format!("ctrl_{}", hex::encode(digest.finalize()))
}

fn project_id(owner_scope: &str) -> Option<&str> {
    owner_scope
        .strip_prefix("film_owner:")
        .filter(|value| *value != "scratch")
}

fn store_root(state: &AppState, owner_scope: &str) -> Result<PathBuf, String> {
    if let Some(project) = project_id(owner_scope) {
        let directory = cineo_store::project::find_recent(&state.layout.home, project)
            .map_err(|_| "Project not found".to_string())?;
        return Ok(directory.join("media").join("control"));
    }
    let root =
        cineo_store::roots::state_root(&state.layout.home.join("plugin-data"), "control-layers")
            .map_err(|_| "Control layers are unavailable right now.".to_string())?;
    Ok(root.join("control-layers"))
}

struct Store {
    root: PathBuf,
}

impl Store {
    fn raw(&self) -> Map<String, Value> {
        let Ok(text) = std::fs::read_to_string(self.root.join("index.json")) else {
            return Map::new();
        };
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            return Map::new();
        };
        if value.get("schema").and_then(Value::as_str) != Some(SCHEMA) {
            return Map::new();
        }
        value
            .get("items")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    }

    fn get(&self, item_id: &str) -> Option<Map<String, Value>> {
        self.raw()
            .into_values()
            .filter_map(|value| value.as_object().cloned())
            .find(|item| {
                item.get("key").and_then(Value::as_str) == Some(item_id)
                    || item.get("item_id").and_then(Value::as_str) == Some(item_id)
            })
            .filter(|item| alive(&self.root, item))
    }

    fn put(&self, item: Map<String, Value>) -> Result<(), String> {
        let Some(key) = item
            .get("key")
            .and_then(Value::as_str)
            .map(ToString::to_string)
        else {
            return Err("Control item has no key".to_string());
        };
        std::fs::create_dir_all(&self.root)
            .map_err(|_| "Control layers are unavailable right now.".to_string())?;
        let mut items = self.raw();
        items.insert(key, Value::Object(item));
        let document = json!({"schema": SCHEMA, "items": items});
        let text = cineo_store::naming::python_indent(&document, 1);
        cineo_store::atomic_write(&self.root.join("index.json"), text.as_bytes(), 0o600)
            .map_err(|_| "Control layers are unavailable right now.".to_string())
    }

    fn folder(&self) -> PathBuf {
        let _ = std::fs::create_dir_all(&self.root);
        self.root.clone()
    }
}

struct Service {
    jobs: Mutex<HashMap<String, Arc<Mutex<Job>>>>,
    lock: tokio::sync::Mutex<()>,
}

impl Service {
    fn new() -> Self {
        Self {
            jobs: Mutex::new(HashMap::new()),
            lock: tokio::sync::Mutex::new(()),
        }
    }

    fn get(&self, id: &str) -> Option<Arc<Mutex<Job>>> {
        self.jobs.lock().expect("control jobs").get(id).cloned()
    }

    fn start(
        self: &Arc<Self>,
        store_root: PathBuf,
        owner_scope: &str,
        source: Source,
        layers: Vec<String>,
        range_in: Option<f64>,
        range_out: Option<f64>,
    ) -> Arc<Mutex<Job>> {
        let mut problems = Vec::new();
        let mut wanted: Vec<String> = LAYERS
            .iter()
            .filter(|layer| layers.iter().any(|value| value == *layer))
            .map(|layer| layer.to_string())
            .collect();
        if source.kind == "image" && wanted.iter().any(|layer| layer == "camera") {
            wanted.retain(|layer| layer != "camera");
            problems.push(json!({
                "layer": "camera",
                "code": "camera_picture",
                "message": "A picture has no camera move."
            }));
        }
        let store = Store { root: store_root };
        let rkey = range_key(range_in, range_out);
        let cached: Vec<Option<Map<String, Value>>> = wanted
            .iter()
            .map(|layer| store.get(&item_id_for(&source.sha256, layer, &rkey)))
            .collect();
        let job = Job {
            id: format!("ctrljob_{}", uuid::Uuid::new_v4().simple()),
            owner_scope: owner_scope.to_string(),
            source_id: source.id.clone(),
            layers: wanted.clone(),
            state: "waiting".to_string(),
            current: None,
            done: Vec::new(),
            items: Vec::new(),
            problems,
            started_at: now(),
            finished_at: None,
            stop: false,
        };
        let job = Arc::new(Mutex::new(job));
        let job_id = job.lock().expect("control job").id.clone();
        if cached.iter().all(Option::is_some) {
            {
                let mut guard = job.lock().expect("control job");
                guard.items = cached.into_iter().flatten().collect();
                guard.done = wanted;
                guard.state = "done".to_string();
                guard.finished_at = Some(now());
            }
            self.jobs
                .lock()
                .expect("control jobs")
                .insert(job_id, job.clone());
            return job;
        }
        self.jobs
            .lock()
            .expect("control jobs")
            .insert(job_id, job.clone());
        let service = self.clone();
        let job_clone = job.clone();
        tokio::spawn(async move {
            let _guard = service.lock.lock().await;
            run(
                &service, job_clone, store, source, range_in, range_out, rkey,
            )
            .await;
        });
        job
    }

    fn stop(&self, id: &str) -> Option<Arc<Mutex<Job>>> {
        let job = self.get(id)?;
        let mut job = job.lock().expect("control job");
        if matches!(job.state.as_str(), "waiting" | "running") {
            job.stop = true;
        }
        drop(job);
        Some(self.get(id).expect("control job"))
    }

    async fn wait(&self, id: &str, wait_ms: u64) -> Option<Arc<Mutex<Job>>> {
        let job = self.get(id)?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(wait_ms);
        loop {
            {
                let state = job.lock().expect("control job").state.clone();
                if !matches!(state.as_str(), "waiting" | "running") {
                    break;
                }
            }
            if std::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        Some(job)
    }
}

async fn run(
    _service: &Service,
    job: Arc<Mutex<Job>>,
    store: Store,
    source: Source,
    range_in: Option<f64>,
    range_out: Option<f64>,
    rkey: String,
) {
    {
        let mut job = job.lock().expect("control job");
        job.state = "running".to_string();
    }
    let layers = job.lock().expect("control job").layers.clone();
    for layer in layers {
        if job.lock().expect("control job").stop {
            let mut job = job.lock().expect("control job");
            job.state = "stopped".to_string();
            job.current = None;
            job.finished_at = Some(now());
            return;
        }
        {
            let mut job = job.lock().expect("control job");
            job.current = Some(layer.clone());
        }
        let item_id = item_id_for(&source.sha256, &layer, &rkey);
        if let Some(cached) = store.get(&item_id) {
            let mut job = job.lock().expect("control job");
            job.items.push(cached);
            job.done.push(layer);
            continue;
        }
        match make_layer(
            &store, &source, &layer, range_in, range_out, &item_id, &rkey,
        )
        .await
        {
            Ok(item) => {
                let _ = store.put(item.clone());
                let mut job = job.lock().expect("control job");
                job.items.push(item);
                job.done.push(layer);
            }
            Err((code, message)) => {
                let mut job = job.lock().expect("control job");
                job.problems.push(json!({
                    "layer": layer,
                    "code": code,
                    "message": message
                }));
            }
        }
    }
    let mut job = job.lock().expect("control job");
    job.state = if job.done.is_empty() {
        "failed".to_string()
    } else {
        "done".to_string()
    };
    job.current = None;
    job.finished_at = Some(now());
}

async fn make_layer(
    store: &Store,
    source: &Source,
    layer: &str,
    range_in: Option<f64>,
    range_out: Option<f64>,
    item_id: &str,
    rkey: &str,
) -> Result<Map<String, Value>, (String, String)> {
    if layer != "lineart" {
        return Err((
            "extractor_unavailable".to_string(),
            format!(
                "The {} extractor still runs in the Python control service.",
                layer_label(layer).to_lowercase()
            ),
        ));
    }
    let folder = store.folder();
    let base = format!("{}-{}-{}", &source.sha256[..16], layer, rkey);
    let suffix = if source.kind == "video" {
        ".mp4"
    } else {
        ".png"
    };
    let target = folder.join(format!("{base}{suffix}"));
    let part = folder.join(format!("{base}.part{suffix}"));
    let mut command = Command::new(cineo_media::probe::locate("ffmpeg"));
    command.args(["-v", "error", "-y"]);
    if let Some(start) = range_in {
        command.args(["-ss", &format!("{start:.3}")]);
    }
    if let Some(end) = range_out {
        command.args(["-to", &format!("{end:.3}")]);
    }
    command.args(["-i", &source.path.to_string_lossy()]);
    let chain = if source.kind == "video" {
        LINEART_CHAIN.to_string()
    } else {
        LINEART_CHAIN.replace(",format=yuv420p[v]", ",format=gray[v]")
    };
    command.args(["-filter_complex", &chain, "-map", "[v]", "-an"]);
    if source.kind == "video" {
        command.args(["-c:v", "libx264", "-crf", "14", "-pix_fmt", "yuv420p"]);
    } else {
        command.args(["-frames:v", "1"]);
    }
    command.arg(&part);
    let output = command.output().map_err(|_| {
        (
            "no_frames".to_string(),
            "ffmpeg is not available.".to_string(),
        )
    })?;
    if !output.status.success() {
        let _ = std::fs::remove_file(&part);
        return Err((
            "no_frames".to_string(),
            format!("No frames could be read from this {}.", source.kind),
        ));
    }
    std::fs::rename(&part, &target).map_err(|_| {
        (
            "unreadable".to_string(),
            "The layer could not be written.".to_string(),
        )
    })?;
    let sha = sha256_file(&target).ok_or_else(|| {
        (
            "unreadable".to_string(),
            "The layer could not be read.".to_string(),
        )
    })?;
    let mut item = Map::new();
    item.insert("key".to_string(), Value::String(item_id.to_string()));
    item.insert("item_id".to_string(), Value::String(format!("file:{sha}")));
    item.insert("sha256".to_string(), Value::String(sha));
    item.insert("layer".to_string(), Value::String(layer.to_string()));
    item.insert(
        "label".to_string(),
        Value::String(layer_label(layer).to_string()),
    );
    item.insert("derived_from".to_string(), Value::String(source.id.clone()));
    item.insert(
        "source_label".to_string(),
        Value::String(source.label.clone()),
    );
    item.insert(
        "source_kind".to_string(),
        Value::String(source.kind.clone()),
    );
    item.insert(
        "extractor".to_string(),
        Value::String(extractor(layer).to_string()),
    );
    item.insert(
        "range_in".to_string(),
        range_in.map(Value::from).unwrap_or(Value::Null),
    );
    item.insert(
        "range_out".to_string(),
        range_out.map(Value::from).unwrap_or(Value::Null),
    );
    item.insert("created_at".to_string(), Value::from(now()));
    item.insert("width".to_string(), Value::from(source.width));
    item.insert("height".to_string(), Value::from(source.height));
    item.insert("kind".to_string(), Value::String(source.kind.clone()));
    item.insert(
        "path".to_string(),
        Value::String(target.to_string_lossy().to_string()),
    );
    Ok(item)
}

fn service() -> &'static Arc<Service> {
    static SERVICE: OnceLock<Arc<Service>> = OnceLock::new();
    SERVICE.get_or_init(|| Arc::new(Service::new()))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlExtractBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    owner_scope: String,
    #[serde(default)]
    source_id: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    approved_roots: Vec<String>,
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
    layers: Vec<String>,
    #[serde(default)]
    range_in: Option<f64>,
    #[serde(default)]
    range_out: Option<f64>,
    #[serde(default)]
    wait_ms: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlJobBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    owner_scope: String,
    job_id: String,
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

#[allow(clippy::result_large_err)]
fn source_from_request(state: &AppState, body: &ControlExtractBody) -> Result<Source, Response> {
    let scope = body.owner_scope.as_str();
    let project = project_id(scope);
    if let Some(source_id) = body.source_id.as_deref() {
        if source_id.starts_with("imgjob_") {
            let Some(picture) = cineo_media::picture(&state.layout.home, source_id) else {
                return Err(failure(
                    StatusCode::NOT_FOUND,
                    "control_source",
                    "That picture is not in this project.",
                ));
            };
            if picture.owner_scope != scope {
                return Err(failure(
                    StatusCode::NOT_FOUND,
                    "control_source",
                    "That picture is not in this project.",
                ));
            }
            return Ok(Source {
                id: source_id.to_string(),
                kind: "image".to_string(),
                path: picture.path,
                label: picture.prompt.chars().take(120).collect(),
                sha256: picture.sha256,
                fps: 0.0,
                frames: 1,
                width: picture.width as i64,
                height: picture.height as i64,
                seconds: 0.0,
            });
        }
        let Some(project) = project else {
            return Err(failure(
                StatusCode::NOT_FOUND,
                "control_source",
                "That take is not in this project.",
            ));
        };
        let Some(path) =
            cineo_generation::published_take_path(&state.layout.home, project, source_id)
        else {
            return Err(failure(
                StatusCode::NOT_FOUND,
                "control_source",
                "That take is not in this project.",
            ));
        };
        let kind = if matches!(
            path.extension().and_then(|extension| extension.to_str()),
            Some("mp4" | "mov" | "webm" | "mkv" | "avi" | "m4v")
        ) {
            "video"
        } else {
            return Err(failure(
                StatusCode::UNPROCESSABLE_ENTITY,
                "control_source",
                "Only clips and pictures have control layers.",
            ));
        };
        return Ok(Source {
            id: source_id.to_string(),
            kind: kind.to_string(),
            path: path.clone(),
            label: path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("Take")
                .chars()
                .take(120)
                .collect(),
            sha256: String::new(),
            fps: 0.0,
            frames: 0,
            width: 0,
            height: 0,
            seconds: 0.0,
        });
    }
    let Some(path) = body.path.as_deref().filter(|path| !path.trim().is_empty()) else {
        return Err(failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            "control_source",
            "No take, picture or file of the approved folders named.",
        ));
    };
    let reference = body.project_ref.as_ref().map(|reference| {
        (
            reference.project_id.as_str(),
            reference.directory.as_deref(),
        )
    });
    let roots = cineo_store::roots::resolve_roots(
        &state.layout.home,
        reference,
        &body.approved_roots,
        &[path.to_string()],
        true,
        cineo_store::roots::Caller::Artist,
    )
    .map_err(|error| failure(StatusCode::FORBIDDEN, error.code(), "Folder not approved."))?;
    let canonical = std::fs::canonicalize(path).map_err(|_| {
        failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            "control_source",
            "The source could not be read.",
        )
    })?;
    let inside = roots.iter().any(|root| {
        cineo_store::roots::canonical(root)
            .map(|root| canonical.starts_with(root))
            .unwrap_or(false)
    });
    if !inside {
        return Err(failure(
            StatusCode::FORBIDDEN,
            "folder_not_approved",
            "Folder not approved.",
        ));
    }
    let kind = match canonical
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png" | "jpg" | "jpeg" | "webp") => "image",
        Some("mp4" | "mov" | "webm" | "mkv" | "avi" | "m4v") => "video",
        _ => {
            return Err(failure(
                StatusCode::UNPROCESSABLE_ENTITY,
                "control_source",
                "Only clips and pictures have control layers.",
            ))
        }
    };
    Ok(Source {
        id: format!("file:{}", sha256_file(&canonical).unwrap_or_default()),
        kind: kind.to_string(),
        path: canonical.clone(),
        label: canonical
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("Source")
            .chars()
            .take(120)
            .collect(),
        sha256: String::new(),
        fps: 0.0,
        frames: 0,
        width: 0,
        height: 0,
        seconds: 0.0,
    })
}

#[allow(clippy::result_large_err)]
fn describe(mut source: Source) -> Result<Source, Response> {
    if source.sha256.is_empty() {
        source.sha256 = sha256_file(&source.path).ok_or_else(|| {
            failure(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unreadable",
                "The source could not be read.",
            )
        })?;
    }
    if source.kind == "video" {
        let facts = cineo_media::probe::probe_video(&source.path).map_err(|error| {
            failure(
                StatusCode::UNPROCESSABLE_ENTITY,
                "no_frames",
                &error.message,
            )
        })?;
        source.fps = facts.get("fps").and_then(Value::as_f64).unwrap_or(0.0);
        source.frames = facts
            .get("frame_count")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        source.seconds = facts.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
        source.width = 0;
        source.height = 0;
        if source.frames == 0 || source.fps <= 0.0 {
            return Err(failure(
                StatusCode::UNPROCESSABLE_ENTITY,
                "no_frames",
                "No frames could be read from this clip.",
            ));
        }
    } else {
        let facts = cineo_media::probe::probe_image(&source.path).map_err(|error| {
            failure(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unreadable",
                &error.message,
            )
        })?;
        source.width = facts.get("width").and_then(Value::as_i64).unwrap_or(0);
        source.height = facts.get("height").and_then(Value::as_i64).unwrap_or(0);
    }
    Ok(source)
}

#[allow(clippy::result_large_err)]
fn check_range(
    source: &Source,
    range_in: Option<f64>,
    range_out: Option<f64>,
) -> Result<(Option<f64>, Option<f64>), Response> {
    if source.kind == "image" {
        return Ok((None, None));
    }
    let start = range_in.unwrap_or(0.0);
    let end = range_out.unwrap_or(source.seconds);
    if start < 0.0 || end <= start || start >= source.seconds + 1e-3 || end > source.seconds + 0.05
    {
        return Err(failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            "bad_range",
            "The range is outside the clip.",
        ));
    }
    if end - start > MAX_SECONDS + 1e-6 {
        return Err(failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            "too_long",
            "Range longer than 60 s for control layers.",
        ));
    }
    Ok((
        if start > 0.0 { Some(start) } else { None },
        if range_out.is_none() || (end - source.seconds).abs() < 1e-3 {
            None
        } else {
            Some(end)
        },
    ))
}

#[allow(clippy::result_large_err)]
pub async fn extract(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ControlExtractBody>,
) -> Response {
    if body
        .schema
        .as_deref()
        .is_some_and(|schema| schema != SCHEMA)
        || !valid_owner_scope(&body.owner_scope)
        || body.layers.is_empty()
        || body.layers.len() > 5
        || body
            .layers
            .iter()
            .any(|layer| !LAYERS.contains(&layer.as_str()))
        || body.wait_ms > 20_000
    {
        return failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The control request is invalid",
        );
    }
    let store = match store_root(&state, &body.owner_scope) {
        Ok(store) => store,
        Err(message) => return failure(StatusCode::NOT_FOUND, "project_not_found", &message),
    };
    let source = match source_from_request(&state, &body) {
        Ok(source) => source,
        Err(response) => return response,
    };
    let source = tokio::task::spawn_blocking(move || describe(source))
        .await
        .unwrap_or_else(|_| {
            Err(failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "control_unavailable",
                "Control layers are unavailable right now.",
            ))
        });
    let source = match source {
        Ok(source) => source,
        Err(response) => return response,
    };
    let (range_in, range_out) = match check_range(&source, body.range_in, body.range_out) {
        Ok(range) => range,
        Err(response) => return response,
    };
    let job = service().start(
        store,
        &body.owner_scope,
        source,
        body.layers,
        range_in,
        range_out,
    );
    let job_id = job.lock().expect("control job").id.clone();
    let job = if body.wait_ms > 0 {
        service().wait(&job_id, body.wait_ms).await.unwrap_or(job)
    } else {
        job
    };
    let public = job.lock().expect("control job").public();
    Json(public).into_response()
}

pub async fn status(
    State(_state): State<Arc<AppState>>,
    Json(body): Json<ControlJobBody>,
) -> Response {
    if body
        .schema
        .as_deref()
        .is_some_and(|schema| schema != SCHEMA)
        || !valid_owner_scope(&body.owner_scope)
        || body.wait_ms > 20_000
    {
        return failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The control request is invalid",
        );
    }
    let Some(job) = service().wait(&body.job_id, body.wait_ms).await else {
        return failure(
            StatusCode::NOT_FOUND,
            "control_job_unknown",
            "That extraction is not known (it may be from before a restart).",
        );
    };
    let job = job.lock().expect("control job");
    if job.owner_scope != body.owner_scope {
        return failure(
            StatusCode::NOT_FOUND,
            "control_job_unknown",
            "That extraction is not known (it may be from before a restart).",
        );
    }
    Json(job.public()).into_response()
}

pub async fn stop(
    State(_state): State<Arc<AppState>>,
    Json(body): Json<ControlJobBody>,
) -> Response {
    if body
        .schema
        .as_deref()
        .is_some_and(|schema| schema != SCHEMA)
        || !valid_owner_scope(&body.owner_scope)
    {
        return failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The control request is invalid",
        );
    }
    let Some(job) = service().stop(&body.job_id) else {
        return failure(
            StatusCode::NOT_FOUND,
            "control_job_unknown",
            "That extraction is not known (it may be from before a restart).",
        );
    };
    let job = job.lock().expect("control job");
    if job.owner_scope != body.owner_scope {
        return failure(
            StatusCode::NOT_FOUND,
            "control_job_unknown",
            "That extraction is not known (it may be from before a restart).",
        );
    }
    Json(job.public()).into_response()
}
