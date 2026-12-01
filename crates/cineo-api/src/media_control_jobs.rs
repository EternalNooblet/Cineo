//! `/api/media/control/extract|status|stop`: the extraction job orchestration
//! around the control-layer store. Pose, depth and edges run on ComfyUI through
//! the graphs of `core/dashboard/control/extract.py`; line art runs locally
//! through ffmpeg and the camera solve on the CPU.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::media_control::{alive, own_file, public_item};
use crate::media_control_camera::camera_facts;
use crate::media_control_depth::{level_and_write, probe_media};
use crate::media_control_engine::{
    check_comfy, comfy_graph, outputs, people_from_keypoints, run_comfy, ControlError, GraphSource,
    PeopleFrames,
};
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

#[derive(Debug, Clone)]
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
        let mut items = value
            .get("items")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        // An index written before layers had file ids (ctrl_ keys, no key): the
        // cache key is the index key and the Media id is file:<sha256>.
        for (key, value) in items.iter_mut() {
            let Some(item) = value.as_object_mut() else {
                continue;
            };
            if !item.contains_key("key") {
                item.insert("key".to_string(), Value::String(key.clone()));
            }
            let has_sha = item
                .get("sha256")
                .and_then(Value::as_str)
                .is_some_and(|value| !value.is_empty());
            if !has_sha {
                if let Some(path) = own_file(&self.root, item.get("path").unwrap_or(&Value::Null)) {
                    if path.is_file() {
                        if let Some(sha) = sha256_file(&path) {
                            item.insert("sha256".to_string(), Value::String(sha));
                        }
                    }
                }
            }
            if !item.contains_key("item_id") {
                if let Some(sha) = item.get("sha256").and_then(Value::as_str) {
                    item.insert("item_id".to_string(), Value::String(format!("file:{sha}")));
                }
            }
        }
        items
    }

    fn get(&self, item_id: &str) -> Option<Map<String, Value>> {
        for (key, value) in self.raw() {
            let Some(item) = value.as_object().cloned() else {
                continue;
            };
            let matches = key == item_id
                || item.get("key").and_then(Value::as_str) == Some(item_id)
                || item.get("item_id").and_then(Value::as_str) == Some(item_id);
            if matches && alive(&self.root, &item) {
                return Some(item);
            }
        }
        None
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

    #[allow(clippy::too_many_arguments)]
    fn start(
        self: &Arc<Self>,
        store_root: PathBuf,
        owner_scope: &str,
        source: Source,
        layers: Vec<String>,
        range_in: Option<f64>,
        range_out: Option<f64>,
        origin: String,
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
            .map(|layer| {
                placed(
                    &store,
                    store.get(&item_id_for(&source.sha256, layer, &rkey)),
                    &source,
                )
            })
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
                &service, job_clone, store, source, range_in, range_out, rkey, origin,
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

#[allow(clippy::too_many_arguments)]
async fn run(
    _service: &Service,
    job: Arc<Mutex<Job>>,
    store: Store,
    source: Source,
    range_in: Option<f64>,
    range_out: Option<f64>,
    rkey: String,
    origin: String,
) {
    {
        let mut job = job.lock().expect("control job");
        job.state = "running".to_string();
    }
    let layers = job.lock().expect("control job").layers.clone();
    let mut people: Option<PeopleFrames> = None;
    if let Some(pose_item) = placed(
        &store,
        store.get(&item_id_for(&source.sha256, "pose", &rkey)),
        &source,
    ) {
        if let Some(path) = pose_item.get("keypoints").and_then(Value::as_str) {
            people = people_from_keypoints(Path::new(path));
        }
    }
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
        if let Some(cached) = placed(&store, store.get(&item_id), &source) {
            let mut job = job.lock().expect("control job");
            job.items.push(cached);
            job.done.push(layer);
            continue;
        }
        match make_layer(
            &store, &source, &layer, range_in, range_out, &item_id, &rkey, &origin, &people,
        )
        .await
        {
            Ok(item) => {
                if layer == "pose" {
                    if let Some(path) = item.get("keypoints").and_then(Value::as_str) {
                        people = people_from_keypoints(Path::new(path));
                    }
                }
                let _ = store.put(item.clone());
                let mut job = job.lock().expect("control job");
                job.items.push(item);
                job.done.push(layer);
            }
            Err(error) => {
                let mut job = job.lock().expect("control job");
                job.problems.push(json!({
                    "layer": layer,
                    "code": error.code,
                    "message": error.message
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

/// A cached layer of a file made before layers carried `source_path`: asked
/// again from that file, it learns the path, so Media groups it under the file.
fn placed(
    store: &Store,
    item: Option<Map<String, Value>>,
    source: &Source,
) -> Option<Map<String, Value>> {
    let mut item = item?;
    if source.id.starts_with("file:") {
        let path = source.path.to_string_lossy().to_string();
        if item.get("source_path").and_then(Value::as_str) != Some(path.as_str()) {
            item.insert("source_path".to_string(), Value::String(path));
            let _ = store.put(item.clone());
        }
    }
    Some(item)
}

struct Made {
    kind: String,
    path: PathBuf,
    fields: Map<String, Value>,
}

#[allow(clippy::too_many_arguments)]
async fn make_layer(
    store: &Store,
    source: &Source,
    layer: &str,
    range_in: Option<f64>,
    range_out: Option<f64>,
    item_id: &str,
    rkey: &str,
    origin: &str,
    people: &Option<PeopleFrames>,
) -> Result<Map<String, Value>, ControlError> {
    let folder = store.folder();
    let base = format!("{}-{}-{}", &source.sha256[..16], layer, rkey);
    let started = Instant::now();
    let mut item = Map::new();
    item.insert("key".to_string(), Value::String(item_id.to_string()));
    item.insert("item_id".to_string(), Value::String(String::new()));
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
    if source.id.starts_with("file:") {
        item.insert(
            "source_path".to_string(),
            Value::String(source.path.to_string_lossy().to_string()),
        );
    }
    let made = if layer == "lineart" {
        make_lineart(source, range_in, range_out, &folder, &base)?
    } else if layer == "camera" {
        make_camera_layer(source, range_in, range_out, &folder, &base, people).await?
    } else {
        make_engine_layer(
            source, layer, range_in, range_out, &folder, &base, origin, people,
        )
        .await?
    };
    item.insert("kind".to_string(), Value::String(made.kind.clone()));
    item.insert(
        "path".to_string(),
        Value::String(made.path.to_string_lossy().to_string()),
    );
    for (key, value) in made.fields {
        item.insert(key, value);
    }
    item.insert(
        "seconds_to_make".to_string(),
        Value::from((started.elapsed().as_secs_f64() * 100.0).round() / 100.0),
    );
    if made.kind != "text" {
        enrich(source, &made.path, &mut item);
    }
    let sha = sha256_file(&made.path)
        .ok_or_else(|| ControlError::new("unreadable", "The layer could not be read."))?;
    item.insert("sha256".to_string(), Value::String(sha.clone()));
    item.insert("item_id".to_string(), Value::String(format!("file:{sha}")));
    Ok(item)
}

fn make_lineart(
    source: &Source,
    range_in: Option<f64>,
    range_out: Option<f64>,
    folder: &Path,
    base: &str,
) -> Result<Made, ControlError> {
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
    let output = command
        .output()
        .map_err(|_| ControlError::new("no_frames", "ffmpeg is not available."))?;
    if !output.status.success() {
        let _ = std::fs::remove_file(&part);
        return Err(ControlError::new(
            "no_frames",
            format!("No frames could be read from this {}.", source.kind),
        ));
    }
    std::fs::rename(&part, &target)
        .map_err(|_| ControlError::new("unreadable", "The layer could not be written."))?;
    Ok(Made {
        kind: source.kind.clone(),
        path: target,
        fields: Map::new(),
    })
}

async fn make_camera_layer(
    source: &Source,
    range_in: Option<f64>,
    range_out: Option<f64>,
    folder: &Path,
    base: &str,
    people: &Option<PeopleFrames>,
) -> Result<Made, ControlError> {
    if source.kind != "video" {
        return Err(ControlError::new(
            "camera_picture",
            "A picture has no camera move.",
        ));
    }
    let source_path = source.path.clone();
    let width = source.width;
    let height = source.height;
    let fps = source.fps;
    let people = people.clone();
    let facts = tokio::task::spawn_blocking(move || {
        camera_facts(
            &source_path,
            width,
            height,
            fps,
            range_in,
            range_out,
            people.as_ref(),
        )
    })
    .await
    .map_err(|_| ControlError::new("unexpected", "Extraction stopped."))??;
    let target = folder.join(format!("{base}.json"));
    let part = folder.join(format!("{base}.part.json"));
    std::fs::write(
        &part,
        serde_json::to_string(&facts).unwrap_or_else(|_| "{}".to_string()),
    )
    .map_err(|_| ControlError::new("unreadable", "The layer could not be written."))?;
    std::fs::rename(&part, &target)
        .map_err(|_| ControlError::new("unreadable", "The layer could not be written."))?;
    let mut fields = Map::new();
    fields.insert(
        "sentence".to_string(),
        facts.get("sentence").cloned().unwrap_or(Value::Null),
    );
    fields.insert(
        "camera".to_string(),
        json!({
            "moves": facts.get("moves").cloned().unwrap_or(Value::Null),
            "confidence": facts.get("confidence").cloned().unwrap_or(Value::Null),
            "reliable": facts.get("reliable").cloned().unwrap_or(Value::Null),
            "shake": facts.get("shake").cloned().unwrap_or(Value::Null),
            "subject_masked": facts.get("subject_masked").cloned().unwrap_or(Value::Null)
        }),
    );
    Ok(Made {
        kind: "text".to_string(),
        path: target,
        fields,
    })
}

#[allow(clippy::too_many_arguments)]
async fn make_engine_layer(
    source: &Source,
    layer: &str,
    range_in: Option<f64>,
    range_out: Option<f64>,
    folder: &Path,
    base: &str,
    origin: &str,
    people: &Option<PeopleFrames>,
) -> Result<Made, ControlError> {
    let client =
        cineo_generation::ComfyClient::new(origin).map_err(|_| ControlError::comfy_down())?;
    check_comfy(&client, layer).await?;
    let graph_source = GraphSource {
        kind: &source.kind,
        path: &source.path,
        fps: source.fps,
        seconds: source.seconds,
    };
    let graph = comfy_graph(layer, &graph_source, range_in, range_out);
    if graph.is_null() {
        return Err(ControlError::new(
            "extractor_unavailable",
            format!(
                "The {} extractor still runs in the Python control service.",
                layer_label(layer).to_lowercase()
            ),
        ));
    }
    let entry = run_comfy(&client, &graph).await?;
    let (files, texts) = outputs(&entry);
    let Some(file) = files.first() else {
        return Err(ControlError::job_failed(
            &layer_label(layer).to_lowercase(),
            "it returned no file",
        ));
    };
    let suffix = if source.kind == "video" {
        ".mp4"
    } else {
        ".png"
    };
    let target = folder.join(format!("{base}{suffix}"));
    let data = client.view(&file.reference()).await.map_err(|error| {
        if error.code == "unreachable" {
            ControlError::comfy_down()
        } else {
            ControlError::job_failed("control", &short(&error.message))
        }
    })?;
    let mut fields = Map::new();
    if layer == "pose" {
        let keypoints: Value = texts
            .first()
            .map(|text| serde_json::from_str(text))
            .transpose()
            .map_err(|_| ControlError::job_failed("pose", "it returned unreadable keypoints"))?
            .unwrap_or_else(|| Value::Array(Vec::new()));
        let has_people = keypoints.as_array().into_iter().flatten().any(|frame| {
            frame
                .get("people")
                .and_then(Value::as_array)
                .is_some_and(|people| !people.is_empty())
        });
        if !has_people {
            return Err(ControlError::new(
                "no_person",
                format!(
                    "No person was found in this {}.",
                    if source.kind == "video" {
                        "clip"
                    } else {
                        "picture"
                    }
                ),
            ));
        }
        let keypoints_path = folder.join(format!("{base}.keypoints.json"));
        std::fs::write(
            &keypoints_path,
            serde_json::to_string(&keypoints).unwrap_or_else(|_| "[]".to_string()),
        )
        .map_err(|_| ControlError::new("unreadable", "The layer could not be written."))?;
        fields.insert(
            "keypoints".to_string(),
            Value::String(keypoints_path.to_string_lossy().to_string()),
        );
        fields.insert(
            "people_frames".to_string(),
            Value::from(
                keypoints
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|frame| {
                        frame
                            .get("people")
                            .and_then(Value::as_array)
                            .is_some_and(|people| !people.is_empty())
                    })
                    .count() as i64,
            ),
        );
    }
    if layer == "depth" && source.kind == "video" {
        let source_path = source.path.clone();
        let data = data.clone();
        let target_clone = target.clone();
        let people = people.clone();
        let fps = source.fps;
        tokio::task::spawn_blocking(move || {
            level_and_write(
                &data,
                &target_clone,
                &source_path,
                range_in,
                range_out,
                people.as_ref(),
                fps,
            )
        })
        .await
        .map_err(|_| ControlError::new("unexpected", "Extraction stopped."))??;
        fields.insert("levelled".to_string(), Value::Bool(true));
    } else {
        let part = folder.join(format!("{base}.part{suffix}"));
        std::fs::write(&part, &data)
            .map_err(|_| ControlError::new("unreadable", "The layer could not be written."))?;
        std::fs::rename(&part, &target)
            .map_err(|_| ControlError::new("unreadable", "The layer could not be written."))?;
    }
    Ok(Made {
        kind: source.kind.clone(),
        path: target,
        fields,
    })
}

fn enrich(source: &Source, path: &Path, item: &mut Map<String, Value>) {
    if source.kind == "video" {
        if let Ok(facts) = probe_media(path) {
            item.insert("width".to_string(), Value::from(facts.width));
            item.insert("height".to_string(), Value::from(facts.height));
            item.insert("fps".to_string(), Value::from(facts.fps));
            item.insert("frames".to_string(), Value::from(facts.frames));
            item.insert(
                "duration_seconds".to_string(),
                Value::from((facts.seconds * 1000.0).round() / 1000.0),
            );
        }
    } else if let Ok((width, height)) = image::image_dimensions(path) {
        item.insert("width".to_string(), Value::from(width));
        item.insert("height".to_string(), Value::from(height));
    }
}

fn short(value: &str) -> String {
    value.chars().take(200).collect()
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
        let facts = probe_media(&source.path).map_err(|_| {
            failure(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unreadable",
                "The source could not be read.",
            )
        })?;
        source.fps = facts.fps;
        source.frames = facts.frames;
        source.seconds = facts.seconds;
        source.width = facts.width;
        source.height = facts.height;
        if source.frames == 0 || source.fps <= 0.0 {
            return Err(failure(
                StatusCode::UNPROCESSABLE_ENTITY,
                "no_frames",
                "No frames could be read from this clip.",
            ));
        }
    } else {
        let (width, height) = image::image_dimensions(&source.path).map_err(|_| {
            failure(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unreadable",
                "The source could not be read.",
            )
        })?;
        source.width = i64::from(width);
        source.height = i64::from(height);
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
    let uses_engine = body
        .layers
        .iter()
        .any(|layer| matches!(layer.as_str(), "pose" | "depth" | "edges"));
    let origin = if uses_engine {
        crate::comfy::comfy_origin(&state.config)
            .await
            .unwrap_or_else(|_| crate::comfy::DEFAULT_ORIGIN.to_string())
    } else {
        String::new()
    };
    let job = service().start(
        store,
        &body.owner_scope,
        source,
        body.layers,
        range_in,
        range_out,
        origin,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_keys_match_the_python_cache_key() {
        assert_eq!(range_key(None, None), "all");
        assert_eq!(range_key(Some(1.0), None), "1.000-end");
        assert_eq!(range_key(Some(0.0), Some(2.5)), "0.000-2.500");
        assert_eq!(range_key(Some(0.1), Some(0.4)), "0.100-0.400");
    }

    #[test]
    fn the_item_id_is_the_source_layer_extractor_and_range() {
        let first = item_id_for("abc", "edges", "all");
        assert!(first.starts_with("ctrl_"));
        assert_eq!(first, item_id_for("abc", "edges", "all"));
        assert_ne!(first, item_id_for("abc", "depth", "all"));
        assert_ne!(first, item_id_for("abc", "edges", "0.100-0.400"));
        assert_ne!(first, item_id_for("abd", "edges", "all"));
    }
}

#[cfg(test)]
mod legacy_tests {
    use super::*;

    #[test]
    fn a_legacy_index_item_is_found_by_its_key_and_gains_a_file_id() {
        let root = tempfile::tempdir().unwrap();
        let layer = root.path().join("layer.png");
        std::fs::write(&layer, b"layer bytes").unwrap();
        let sha = sha256_file(&layer).unwrap();
        let index = json!({
            "schema": SCHEMA,
            "items": {
                "ctrl_legacy": {
                    "layer": "edges",
                    "kind": "image",
                    "path": layer.to_string_lossy(),
                    "derived_from": "file:source",
                    "created_at": 1.0
                }
            }
        });
        std::fs::write(root.path().join("index.json"), index.to_string()).unwrap();
        let store = Store {
            root: root.path().to_path_buf(),
        };
        let item = store.get("ctrl_legacy").expect("legacy key");
        assert_eq!(item.get("key").and_then(Value::as_str), Some("ctrl_legacy"));
        assert_eq!(
            item.get("sha256").and_then(Value::as_str),
            Some(sha.as_str())
        );
        assert_eq!(
            item.get("item_id").and_then(Value::as_str),
            Some(format!("file:{sha}").as_str())
        );
        assert!(store.get(&format!("file:{sha}")).is_some());
    }
}
