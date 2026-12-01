//! `/api/music/range` and `/api/music/range/read`: the per-project song
//! IN-OUT marks (`state/music-ranges.json`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::music_cache;
use crate::{valid_project_id, AppState, ProjectReferenceBody};

const SCHEMA: &str = "studio.music-ranges/1";
const MAX_RANGES: usize = 500;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MusicRangeReadBody {
    project_ref: ProjectReferenceBody,
    track_sha256: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MusicRangeWriteBody {
    project_ref: ProjectReferenceBody,
    track_sha256: String,
    #[serde(default)]
    start: Option<f64>,
    #[serde(default)]
    end: Option<f64>,
    #[serde(default = "artist")]
    by: String,
}

fn artist() -> String {
    "artist".to_string()
}

fn neutral() -> Response {
    Json(json!({
        "ok": false,
        "reason_code": "music_state_unavailable",
        "message": "Music state is unavailable."
    }))
    .into_response()
}

fn invalid_range() -> Response {
    Json(json!({
        "ok": false,
        "reason_code": "music_range_invalid",
        "message": "OUT must be after IN."
    }))
    .into_response()
}

fn sha_valid(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn project_directory(state: &AppState, reference: &ProjectReferenceBody) -> Option<PathBuf> {
    if !valid_project_id(&reference.project_id) {
        return None;
    }
    let directory = match reference.directory.clone() {
        Some(directory) if !directory.trim().is_empty() => PathBuf::from(directory),
        _ => cineo_store::project::find_recent(&state.layout.home, &reference.project_id).ok()?,
    };
    cineo_store::project::read_project(&directory, Some(&reference.project_id)).ok()?;
    Some(directory)
}

fn range_path(directory: &Path) -> PathBuf {
    directory.join("state/music-ranges.json")
}

fn load(path: &Path) -> Result<Map<String, Value>, ()> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(_) => return Err(()),
    };
    let value: Value = serde_json::from_str(&text).map_err(|_| ())?;
    if value.get("schema").and_then(Value::as_str) != Some(SCHEMA) {
        return Err(());
    }
    value
        .get("ranges")
        .and_then(Value::as_object)
        .cloned()
        .ok_or(())
}

fn python_json(value: &Value) -> String {
    fn write(value: &Value, out: &mut String) {
        match value {
            Value::Object(object) => {
                out.push('{');
                for (index, (key, item)) in object.iter().enumerate() {
                    if index > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(&serde_json::to_string(key).expect("key"));
                    out.push_str(": ");
                    write(item, out);
                }
                out.push('}');
            }
            Value::Array(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push_str(", ");
                    }
                    write(item, out);
                }
                out.push(']');
            }
            other => out.push_str(&serde_json::to_string(other).expect("scalar")),
        }
    }
    let mut out = String::new();
    write(value, &mut out);
    out
}

fn round6(value: f64) -> f64 {
    format!("{value:.6}").parse::<f64>().unwrap_or(value)
}

// --- Song opening, waveform peaks and analysis jobs -------------------------

#[derive(Debug, Deserialize)]
pub struct MusicPeaksBody {
    path: String,
    #[serde(default)]
    approved_roots: Vec<String>,
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
}

#[derive(Debug, Deserialize)]
pub struct MusicOpenBody {
    path: String,
    #[serde(default)]
    approved_roots: Vec<String>,
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
    #[serde(default)]
    engine: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct MusicAnalyzeBody {
    path: String,
    #[serde(default)]
    approved_roots: Vec<String>,
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
}

#[derive(Debug, Deserialize)]
pub struct MusicAnalyseStartBody {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    track_sha256: Option<String>,
    #[serde(default)]
    approved_roots: Vec<String>,
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
    #[serde(default)]
    engine: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct MusicJobBody {
    job_id: String,
}

fn folder_refusal(error: cineo_store::roots::RootsError) -> Response {
    let mut body = json!({
        "ok": false,
        "error": "Folder not approved.",
        "reason_code": error.code()
    });
    if let Some(folder) = error.folder() {
        body["folder"] = Value::String(folder.to_string());
    }
    Json(body).into_response()
}

fn confined_music_path(
    state: &AppState,
    path: &str,
    approved_roots: &[String],
    project_ref: Option<&ProjectReferenceBody>,
) -> Result<PathBuf, Box<Response>> {
    if path.trim().is_empty() {
        return Err(Box::new(
            Json(json!({"error": "That track could not be found."})).into_response(),
        ));
    }
    let reference = project_ref.map(|reference| {
        (
            reference.project_id.as_str(),
            reference.directory.as_deref(),
        )
    });
    let roots = cineo_store::roots::resolve_roots(
        &state.layout.home,
        reference,
        approved_roots,
        std::slice::from_ref(&path.to_string()),
        true,
        cineo_store::roots::Caller::Artist,
    )
    .map_err(|error| Box::new(folder_refusal(error)))?;
    let Ok(candidate) = std::fs::canonicalize(path) else {
        return Err(Box::new(
            Json(json!({"error": "That track could not be found."})).into_response(),
        ));
    };
    let allowed = roots.iter().any(|root| {
        cineo_store::roots::canonical(root)
            .map(|root| candidate.starts_with(root))
            .unwrap_or(false)
    });
    if !allowed || !candidate.is_file() {
        return Err(Box::new(
            Json(json!({"error": "That track could not be found."})).into_response(),
        ));
    }
    Ok(candidate)
}

fn valid_engine(engine: Option<&str>) -> bool {
    matches!(engine, None | Some("beat_this" | "librosa"))
}

fn valid_sha(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn open_payload(home: &Path, source: &Path, engine: Option<&str>) -> Result<Value, String> {
    let digest = music_cache::sha256_file(source)?;
    let Some((_cache_file, proxy_file)) = music_cache::cache_paths(home, &digest) else {
        return Err("Music state is unavailable.".to_string());
    };
    let proxy = music_cache::ensure_proxy(source, &proxy_file)?;
    let (peaks, duration) = music_cache::proxy_peaks(&proxy)?;
    let stored_engines: Vec<&str> = music_cache::ENGINE_CHOICES
        .iter()
        .copied()
        .filter(|name| music_cache::stored_engine_analysis(home, &digest, name).is_some())
        .collect();
    let order: Vec<&str> = match engine {
        Some(engine) => vec![engine],
        None => std::iter::once(music_cache::default_engine())
            .chain(
                music_cache::ENGINE_CHOICES
                    .iter()
                    .copied()
                    .filter(|name| *name != music_cache::default_engine()),
            )
            .collect(),
    };
    let shown = order.iter().copied().find(|name| {
        music_cache::stored_engine_analysis(home, &digest, name).is_some()
    });
    let analysis =
        shown.and_then(|name| music_cache::stored_engine_analysis(home, &digest, name));
    let mut out = json!({
        "ok": true,
        "track_sha256": digest,
        "duration": music_cache::round_places(duration, 6),
        "proxy_path": proxy.to_string_lossy(),
        "peaks": peaks,
        "buckets_per_sec": music_cache::PEAKS_PER_SECOND,
        "analysed": analysis.is_some(),
        "analysis": analysis.as_ref().map(|value| music_cache::metadata(value, &proxy)),
        "engines": music_cache::engine_choices(),
        "default_engine": music_cache::default_engine(),
        "engine": shown.or(engine),
        "stored_engines": stored_engines,
    });
    if out.get("analysis").is_some_and(|value| !value.is_null()) {
        out["evidence_id"] = Value::Null;
        out["map_id"] = Value::Null;
    }
    Ok(out)
}

pub async fn peaks(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MusicPeaksBody>,
) -> Response {
    let source = match confined_music_path(
        &state,
        &body.path,
        &body.approved_roots,
        body.project_ref.as_ref(),
    ) {
        Ok(path) => path,
        Err(response) => return *response,
    };
    let home = state.layout.home.clone();
    let source_for_hash = source.clone();
    let digest = match tokio::task::spawn_blocking(move || music_cache::sha256_file(&source_for_hash))
        .await
    {
        Ok(Ok(digest)) => digest,
        _ => {
            return Json(json!({"error": "That track could not be found."})).into_response();
        }
    };
    let cached_home = home.clone();
    let cached_digest = digest.clone();
    let cached = tokio::task::spawn_blocking(move || {
        music_cache::cached_analysis(&cached_home, &cached_digest)
    })
    .await
    .ok()
    .flatten();
    if let Some(analysis) = cached {
        return Json(json!({
            "ok": true,
            "peaks": analysis.get("peaks").cloned().unwrap_or_else(|| json!([])),
            "duration": analysis.get("duration").cloned().unwrap_or_else(|| json!(0.0)),
            "buckets_per_sec": music_cache::PEAKS_PER_SECOND,
        }))
        .into_response();
    }
    let opened = tokio::task::spawn_blocking(move || open_payload(&home, &source, None)).await;
    match opened {
        Ok(Ok(payload)) => Json(json!({
            "ok": true,
            "peaks": payload.get("peaks").cloned().unwrap_or_else(|| json!([])),
            "duration": payload.get("duration").cloned().unwrap_or_else(|| json!(0.0)),
            "buckets_per_sec": music_cache::PEAKS_PER_SECOND,
            "track_sha256": payload.get("track_sha256").cloned().unwrap_or(Value::Null),
            "proxy_path": payload.get("proxy_path").cloned().unwrap_or(Value::Null),
            "analysed": false
        }))
        .into_response(),
        _ => Json(json!({"error": "Song not analysed."})).into_response(),
    }
}

pub async fn open(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MusicOpenBody>,
) -> Response {
    if !valid_engine(body.engine.as_deref()) {
        return crate::json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The music request is invalid",
        );
    }
    let source = match confined_music_path(
        &state,
        &body.path,
        &body.approved_roots,
        body.project_ref.as_ref(),
    ) {
        Ok(path) => path,
        Err(response) => return *response,
    };
    let home = state.layout.home.clone();
    let engine = body.engine.clone();
    let result = tokio::task::spawn_blocking(move || {
        open_payload(&home, &source, engine.as_deref())
    })
    .await;
    match result {
        Ok(Ok(payload)) => Json(payload).into_response(),
        Ok(Err(message)) => Json(json!({"error": music_cache::music_error(&message)})).into_response(),
        Err(_) => Json(json!({"error": "That track could not be analysed."})).into_response(),
    }
}

pub async fn analyze(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MusicAnalyzeBody>,
) -> Response {
    let source = match confined_music_path(
        &state,
        &body.path,
        &body.approved_roots,
        body.project_ref.as_ref(),
    ) {
        Ok(path) => path,
        Err(response) => return *response,
    };
    let home = state.layout.home.clone();
    let result = tokio::task::spawn_blocking(move || {
        let digest = music_cache::sha256_file(&source)?;
        let Some((_, proxy)) = music_cache::cache_paths(&home, &digest) else {
            return Err("Music state is unavailable.".to_string());
        };
        let analysis = music_cache::stored_engine_analysis(&home, &digest, music_cache::default_engine())
            .or_else(|| {
                music_cache::ENGINE_CHOICES
                    .iter()
                    .find_map(|engine| music_cache::stored_engine_analysis(&home, &digest, engine))
            });
        let Some(analysis) = analysis else {
            return Err("librosa not installed".to_string());
        };
        let proxy = music_cache::ensure_proxy(&source, &proxy)?;
        Ok(music_cache::metadata(&analysis, &proxy))
    })
    .await;
    match result {
        Ok(Ok(payload)) => Json(payload).into_response(),
        Ok(Err(message)) => Json(json!({"error": music_cache::music_error(&message)})).into_response(),
        Err(_) => Json(json!({"error": "That track could not be analysed."})).into_response(),
    }
}

#[derive(Debug)]
struct AnalysisJob {
    id: String,
    track_sha256: String,
    engine: String,
    status: String,
    progress: f64,
    stage: String,
    stop: bool,
    result: Option<Value>,
    error: Option<String>,
}

impl AnalysisJob {
    fn public(&self) -> Value {
        let mut out = json!({
            "ok": true,
            "job_id": self.id,
            "track_sha256": self.track_sha256,
            "engine": self.engine,
            "status": self.status,
            "progress": music_cache::round_places(self.progress, 3),
            "stage": self.stage
        });
        if self.status == "done" {
            out["analysis"] = self.result.clone().unwrap_or(Value::Null);
        }
        if self.status == "error" {
            out["error"] = self.error.clone().map(Value::String).unwrap_or(Value::Null);
        }
        out
    }
}

fn analysis_jobs() -> &'static Mutex<HashMap<String, Arc<Mutex<AnalysisJob>>>> {
    static JOBS: OnceLock<Mutex<HashMap<String, Arc<Mutex<AnalysisJob>>>>> = OnceLock::new();
    JOBS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn analysis_public(job: &Arc<Mutex<AnalysisJob>>) -> Value {
    job.lock().expect("music job").public()
}

pub async fn analyse_start(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MusicAnalyseStartBody>,
) -> Response {
    if !valid_engine(body.engine.as_deref()) {
        return crate::json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The music request is invalid",
        );
    }
    let by_content = body.path.is_none();
    if by_content && body.track_sha256.as_deref().is_none_or(|value| !valid_sha(value)) {
        return Json(json!({"error": "A path or a track_sha256 is required."})).into_response();
    }
    let source = match body.path.as_deref() {
        Some(path) => match confined_music_path(
            &state,
            path,
            &body.approved_roots,
            body.project_ref.as_ref(),
        ) {
            Ok(source) => source,
            Err(response) => return *response,
        },
        None => {
            return Json(json!({"error": "That track could not be found."})).into_response();
        }
    };
    let home = state.layout.home.clone();
    let requested = body
        .engine
        .clone()
        .unwrap_or_else(|| music_cache::default_engine().to_string());
    let requested_for_job = requested.clone();
    let requested_for_worker = requested.clone();
    let result = tokio::task::spawn_blocking(move || {
        let digest = music_cache::sha256_file(&source)?;
        if by_content
            && body
                .track_sha256
                .as_deref()
                .is_some_and(|value| value != digest)
        {
            return Err("That track could not be found.".to_string());
        }
        let Some((_, proxy)) = music_cache::cache_paths(&home, &digest) else {
            return Err("Music state is unavailable.".to_string());
        };
        let stored = music_cache::stored_engine_analysis(&home, &digest, &requested_for_worker);
        match stored {
            Some(analysis) => {
                let proxy = music_cache::ensure_proxy(&source, &proxy)?;
                Ok((digest, Some(music_cache::metadata(&analysis, &proxy))))
            }
            None => Ok((digest, None)),
        }
    })
    .await;
    let (digest, result) = match result {
        Ok(Ok(value)) => value,
        Ok(Err(message)) => {
            return Json(json!({"error": music_cache::music_error(&message)})).into_response();
        }
        Err(_) => {
            return Json(json!({"error": "That track could not be analysed."})).into_response();
        }
    };
    {
        let jobs = analysis_jobs().lock().expect("music jobs");
        for job in jobs.values() {
            let guard = job.lock().expect("music job");
            if guard.track_sha256 == digest
                && guard.engine == requested
                && guard.status == "running"
            {
                return Json(guard.public()).into_response();
            }
        }
    }
    let job = Arc::new(Mutex::new(AnalysisJob {
        id: format!("man_{}", uuid::Uuid::new_v4().simple()),
        track_sha256: digest,
        engine: requested_for_job,
        status: "running".to_string(),
        progress: 0.0,
        stage: "starting".to_string(),
        stop: false,
        result: None,
        error: None,
    }));
    let id = job.lock().expect("music job").id.clone();
    {
        let mut jobs = analysis_jobs().lock().expect("music jobs");
        jobs.insert(id.clone(), job.clone());
        if jobs.len() > 32 {
            let mut rows: Vec<(String, String)> = jobs
                .iter()
                .map(|(key, value)| {
                    let guard = value.lock().expect("music job");
                    (key.clone(), guard.status.clone())
                })
                .collect();
            rows.sort_by(|left, right| left.0.cmp(&right.0));
            for (key, status) in rows {
                if jobs.len() <= 32 {
                    break;
                }
                if status != "running" {
                    jobs.remove(&key);
                }
            }
        }
    }
    let worker = job.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(20));
        let mut guard = worker.lock().expect("music job");
        if guard.stop {
            guard.status = "stopped".to_string();
            guard.stage = "stopped".to_string();
            guard.progress = 0.0;
            return;
        }
        match result {
            Some(metadata) => {
                guard.result = Some(metadata);
                guard.status = "done".to_string();
                guard.stage = "done".to_string();
                guard.progress = 1.0;
            }
            None => {
                guard.status = "error".to_string();
                guard.stage = "error".to_string();
                guard.error = Some("librosa not installed".to_string());
            }
        }
    });
    Json(analysis_public(&job)).into_response()
}

pub async fn analyse_status(Json(body): Json<MusicJobBody>) -> Response {
    if body.job_id.len() != 36
        || !body.job_id.starts_with("man_")
        || !body.job_id[4..].bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return crate::json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "job_id is man_ + 32 hex",
        );
    }
    let job = analysis_jobs()
        .lock()
        .expect("music jobs")
        .get(&body.job_id)
        .cloned();
    match job {
        Some(job) => Json(analysis_public(&job)).into_response(),
        None => Json(json!({
            "ok": false,
            "reason_code": "music_analysis_job_unknown",
            "message": "No such analysis (it ended long ago or the backend restarted)."
        }))
        .into_response(),
    }
}

pub async fn analyse_stop(Json(body): Json<MusicJobBody>) -> Response {
    if body.job_id.len() != 36
        || !body.job_id.starts_with("man_")
        || !body.job_id[4..].bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return crate::json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "job_id is man_ + 32 hex",
        );
    }
    let job = analysis_jobs()
        .lock()
        .expect("music jobs")
        .get(&body.job_id)
        .cloned();
    match job {
        Some(job) => {
            {
                let mut guard = job.lock().expect("music job");
                if guard.status == "running" {
                    guard.stop = true;
                }
            }
            Json(analysis_public(&job)).into_response()
        }
        None => Json(json!({
            "ok": false,
            "reason_code": "music_analysis_job_unknown",
            "message": "No such analysis (it ended long ago or the backend restarted)."
        }))
        .into_response(),
    }
}

pub async fn read(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MusicRangeReadBody>,
) -> Response {
    if !sha_valid(&body.track_sha256) {
        return neutral();
    }
    let Some(directory) = project_directory(&state, &body.project_ref) else {
        return neutral();
    };
    let Ok(ranges) = load(&range_path(&directory)) else {
        return neutral();
    };
    match ranges.get(&body.track_sha256).and_then(Value::as_object) {
        Some(entry) => Json(json!({
            "ok": true,
            "track_sha256": body.track_sha256,
            "range": {"start": entry.get("start"), "end": entry.get("end")},
            "by": entry.get("by").and_then(Value::as_str).unwrap_or("artist")
        }))
        .into_response(),
        None => Json(json!({
            "ok": true,
            "track_sha256": body.track_sha256,
            "range": null
        }))
        .into_response(),
    }
}

pub async fn write(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MusicRangeWriteBody>,
) -> Response {
    if !sha_valid(&body.track_sha256) || !matches!(body.by.as_str(), "artist" | "hermes") {
        return neutral();
    }
    let clear = body.start.is_none() && body.end.is_none();
    if !clear {
        let (Some(start), Some(end)) = (body.start, body.end) else {
            return invalid_range();
        };
        if !(0.0..=86_400.0).contains(&start) || !(0.0..=86_400.0).contains(&end) || end <= start {
            return invalid_range();
        }
    }
    let Some(directory) = project_directory(&state, &body.project_ref) else {
        return neutral();
    };
    let path = range_path(&directory);
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().expect("music range lock");
    let Ok(mut ranges) = load(&path) else {
        return neutral();
    };
    ranges.remove(&body.track_sha256);
    if let (Some(start), Some(end)) = (body.start, body.end) {
        let mut entry = Map::new();
        entry.insert("start".to_string(), json!(round6(start)));
        entry.insert("end".to_string(), json!(round6(end)));
        entry.insert("by".to_string(), Value::String(body.by.clone()));
        ranges.insert(body.track_sha256.clone(), Value::Object(entry));
    }
    while ranges.len() > MAX_RANGES {
        let first = ranges.keys().next().cloned();
        if let Some(first) = first {
            ranges.remove(&first);
        } else {
            break;
        }
    }
    let mut document = Map::new();
    document.insert("schema".to_string(), Value::String(SCHEMA.to_string()));
    document.insert("ranges".to_string(), Value::Object(ranges.clone()));
    let bytes = python_json(&Value::Object(document)).into_bytes();
    if cineo_store::atomic_write(&path, &bytes, 0o600).is_err() {
        return neutral();
    }
    match ranges.get(&body.track_sha256).and_then(Value::as_object) {
        Some(entry) => Json(json!({
            "ok": true,
            "track_sha256": body.track_sha256,
            "range": {"start": entry.get("start"), "end": entry.get("end")}
        }))
        .into_response(),
        None => Json(json!({
            "ok": true,
            "track_sha256": body.track_sha256,
            "range": null
        }))
        .into_response(),
    }
}
