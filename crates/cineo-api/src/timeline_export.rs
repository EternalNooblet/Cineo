//! `/api/projects/timeline/{peaks,qc,footage/add,audio/add,use-in-cut}` and
//! `/api/projects/timeline/export*`, ported from
//! `core/dashboard/routes/projects/timeline_*_1.py` and
//! `core/dashboard/timeline_export`.

#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine as _;
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use cineo_export::model::{self, Plan};
use cineo_export::resolver::{self, ProbeResolver, ResolvedResolver};
use cineo_export::ExportError;

use crate::{AppState, ProjectReferenceBody};

const WAIT_MS_MAX: u64 = 20_000;
const PEAKS_MAX_SECONDS: u32 = 1800;
const PEAKS_SOUND_MAX_BYTES: usize = 96 * 1024 * 1024;
const AUDIO_MAX: usize = 50;
const FOOTAGE_MAX: usize = 50;
const JOB_SCHEMA: &str = "studio.timeline-export-job/1";
const QUEUE_SCHEMA: &str = "studio.timeline-export-queue/1";

fn refusal(code: &str, message: &str) -> Response {
    Json(json!({"error": {"code": code, "message": message, "retryable": false}})).into_response()
}

/// The export routes' own error shape: retryable and next are part of the answer.
fn export_refusal(code: &str, message: &str, retryable: bool, next: &str) -> Response {
    Json(json!({"error": {"code": code, "message": message, "retryable": retryable, "next": next}}))
        .into_response()
}

fn project_failure(error: cineo_store::project::ProjectError) -> Response {
    Json(json!({"error": {"code": error.code, "message": error.message}})).into_response()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimelinePeaksBody {
    project_ref: ProjectReferenceBody,
    #[serde(rename = "ref")]
    reference: String,
    #[serde(default = "default_buckets_per_second")]
    buckets_per_second: u32,
    #[serde(default)]
    sound: bool,
}

fn default_buckets_per_second() -> u32 {
    100
}

fn project_directory(
    state: &AppState,
    reference: &ProjectReferenceBody,
) -> Result<(PathBuf, cineo_store::project::ProjectSnapshot), Response> {
    let directory = crate::reference_directory(state, reference).map_err(|response| *response)?;
    let project = cineo_store::project::read_project(&directory, Some(&reference.project_id))
        .map_err(project_failure)?;
    let directory = std::fs::canonicalize(&directory)
        .map_err(|_| refusal("project_unavailable", "The project folder is unavailable"))?;
    Ok((directory, project))
}

fn project_roots(directory: &Path, project_id: &str) -> Result<Vec<String>, Response> {
    let mut roots =
        cineo_store::project::approved_roots(directory, project_id).map_err(project_failure)?;
    roots.push(directory.to_string_lossy().to_string());
    Ok(roots)
}

fn confined(raw: &str, roots: &[String]) -> Result<PathBuf, ()> {
    let candidate = std::fs::canonicalize(raw).map_err(|_| ())?;
    if roots.iter().any(|root| {
        cineo_store::roots::canonical(root)
            .map(|root| candidate.starts_with(&root))
            .unwrap_or(false)
    }) {
        Ok(candidate)
    } else {
        Err(())
    }
}

pub(crate) fn footage_index_path(state: &AppState, project_id: &str) -> Result<PathBuf, String> {
    let root = cineo_store::roots::state_root(&state.layout.home, "timeline-footage")
        .map_err(|_| "The footage index is unavailable.".to_string())?;
    Ok(cineo_media::footage::index_path(&root, project_id))
}

fn resolve_source_path(
    state: &AppState,
    project_id: &str,
    directory: &Path,
    roots: &[String],
    reference: &str,
) -> Result<(PathBuf, Option<Value>), String> {
    if reference.len() == 64 && reference.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        let Some((_json_path, wav)) =
            crate::music_cache::cache_paths(&state.layout.home, reference)
        else {
            return Err("file_missing".to_string());
        };
        if !wav.is_file() {
            return Err("file_missing".to_string());
        }
        return Ok((wav, None));
    }
    if reference.starts_with("file:") {
        let index = footage_index_path(state, project_id)?;
        let (path, facts) = cineo_media::footage::locate(reference, roots, &index, project_id)
            .map_err(|error| error.code)?;
        return Ok((path, Some(facts)));
    }
    if reference.starts_with("studio:") {
        return cineo_generation::published_take_path(&state.layout.home, project_id, reference)
            .map(|path| (path, None))
            .ok_or_else(|| "not_ready".to_string());
    }
    if reference.starts_with("imgjob_") {
        let Some(picture) = cineo_media::picture(&state.layout.home, reference) else {
            return Err("not_found".to_string());
        };
        if picture.owner_scope != format!("film_owner:{project_id}") {
            return Err("not_found".to_string());
        }
        if !picture.path.is_file() {
            return Err("file_missing".to_string());
        }
        return Ok((picture.path, None));
    }
    let _ = directory;
    Err("unknown_ref".to_string())
}

// --- peaks --------------------------------------------------------------------

fn ffprobe_sound(ffprobe: &Path, path: &Path) -> Result<(i64, i64), ExportError> {
    let output = Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=sample_rate,channels",
            "-of",
            "json",
            &path.to_string_lossy(),
        ])
        .output()
        .map_err(|_| {
            ExportError::new(
                "timeline_unavailable",
                "ffmpeg/ffprobe is not available at the configured path.",
            )
        })?;
    if !output.status.success() {
        return Err(ExportError::new("no_sound", "the source has no sound"));
    }
    let value: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| json!({}));
    let Some(stream) = value
        .get("streams")
        .and_then(Value::as_array)
        .and_then(|streams| streams.first())
    else {
        return Err(ExportError::new("no_sound", "the source has no sound"));
    };
    let rate = stream
        .get("sample_rate")
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    let channels = stream.get("channels").and_then(Value::as_i64).unwrap_or(0);
    if rate < 1 || channels < 1 {
        return Err(ExportError::new("no_sound", "the source has no sound"));
    }
    Ok((rate, channels))
}

fn decode_peaks(
    ffmpeg: &Path,
    path: &Path,
    per_second: u32,
    rate: i64,
    channels: i64,
) -> Result<(Vec<Value>, i64), ExportError> {
    let output = Command::new(ffmpeg)
        .args([
            "-v",
            "error",
            "-i",
            &path.to_string_lossy(),
            "-map",
            "0:a:0",
            "-t",
            &PEAKS_MAX_SECONDS.to_string(),
            "-f",
            "f32le",
            "-acodec",
            "pcm_f32le",
            "-",
        ])
        .output()
        .map_err(|_| ExportError::new("timeline_unavailable", "the sound could not be decoded"))?;
    if !output.status.success() {
        return Err(ExportError::new(
            "timeline_unavailable",
            "the sound could not be decoded",
        ));
    }
    let samples = output.stdout.len() / 4;
    let frames = samples / channels as usize;
    let buckets = if frames == 0 {
        0
    } else {
        (frames as u64 * per_second as u64).div_ceil(rate as u64) as usize
    };
    let mut peaks = Vec::with_capacity(buckets);
    for index in 0..buckets {
        let start = (index as u64 * rate as u64) / per_second as u64;
        let end = (((index + 1) as u64 * rate as u64) / per_second as u64).min(frames as u64);
        let mut low = f64::INFINITY;
        let mut high = f64::NEG_INFINITY;
        for frame in start..end {
            for channel in 0..channels as usize {
                let offset = (frame as usize * channels as usize + channel) * 4;
                let value = f64::from(f32::from_le_bytes([
                    output.stdout[offset],
                    output.stdout[offset + 1],
                    output.stdout[offset + 2],
                    output.stdout[offset + 3],
                ]));
                low = low.min(value);
                high = high.max(value);
            }
        }
        peaks.push(json!([round_f64(low, 5), round_f64(high, 5)]));
    }
    Ok((peaks, frames as i64))
}

fn round_f64(value: f64, digits: i32) -> f64 {
    let factor = 10_f64.powi(digits);
    (value * factor).round() / factor
}

fn flac_sound(ffmpeg: &Path, path: &Path, channels: i64) -> Result<Value, ExportError> {
    let output = Command::new(ffmpeg)
        .args([
            "-v",
            "error",
            "-i",
            &path.to_string_lossy(),
            "-map",
            "0:a:0",
            "-vn",
            "-t",
            &PEAKS_MAX_SECONDS.to_string(),
            "-c:a",
            "flac",
            "-sample_fmt",
            "s16",
            "-compression_level",
            "0",
            "-map_metadata",
            "-1",
            "-f",
            "flac",
            "-",
        ])
        .output()
        .map_err(|_| {
            ExportError::new(
                "timeline_unavailable",
                "the sound could not be prepared for the preview",
            )
        })?;
    if !output.status.success() || !output.stdout.starts_with(b"fLaC") {
        return Err(ExportError::new(
            "timeline_unavailable",
            "the sound could not be prepared for the preview",
        ));
    }
    if output.stdout.len() > PEAKS_SOUND_MAX_BYTES {
        return Err(ExportError::new(
            "timeline_too_large",
            "the sound is too long for the preview",
        ));
    }
    Ok(json!({
        "mime": "audio/flac",
        "bytes": output.stdout.len(),
        "channels": channels,
        "data_base64": base64::engine::general_purpose::STANDARD.encode(&output.stdout)
    }))
}

fn peaks_answer(
    state: &AppState,
    project_id: &str,
    directory: &Path,
    reference: &str,
    per_second: u32,
    sound: bool,
) -> Result<Value, ExportError> {
    let roots = project_roots(directory, project_id).map_err(|_| {
        ExportError::new(
            "timeline_unavailable",
            "the project folders could not be read",
        )
    })?;
    let (path, facts) = resolve_source_path(state, project_id, directory, &roots, reference)
        .map_err(|reason| {
            ExportError::new(
                "source_offline",
                &format!("{reference} is not available ({reason})"),
            )
        })?;
    let ffmpeg = cineo_media::probe::locate("ffmpeg");
    let ffprobe = cineo_media::probe::locate("ffprobe");
    let (rate, channels) = ffprobe_sound(&ffprobe, &path)?;
    let (peaks, count) = decode_peaks(&ffmpeg, &path, per_second, rate, channels)?;
    let audio = facts
        .as_ref()
        .and_then(|facts| facts.get("loudness"))
        .filter(|value| !value.is_null())
        .cloned();
    let kind = if reference.len() == 64 {
        "music"
    } else if reference.starts_with("file:") {
        "media"
    } else if reference.starts_with("studio:") {
        "take"
    } else if reference.starts_with("imgjob_") {
        "picture"
    } else {
        "media"
    };
    let mut answer = json!({
        "ref": reference,
        "kind": kind,
        "samples": count,
        "sample_rate": rate,
        "channels": channels,
        "duration_seconds": round_f64(count as f64 / rate as f64, 3),
        "buckets_per_second": per_second,
        "peaks": peaks,
        "loudness": audio
    });
    if sound {
        let mut sound_value = flac_sound(&ffmpeg, &path, channels)?;
        sound_value["sample_rate"] = Value::from(rate);
        answer["sound"] = sound_value;
    }
    Ok(answer)
}

pub async fn peaks(
    State(state): State<Arc<AppState>>,
    Json(body): Json<TimelinePeaksBody>,
) -> Response {
    if !crate::valid_project_id(&body.project_ref.project_id)
        || body.reference.is_empty()
        || body.reference.chars().count() > 200
        || !(1..=1000).contains(&body.buckets_per_second)
    {
        return crate::json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The timeline request is invalid",
        );
    }
    let (directory, _project) = match project_directory(&state, &body.project_ref) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let project_id = body.project_ref.project_id.clone();
    let reference = body.reference.clone();
    let result = tokio::task::spawn_blocking(move || {
        peaks_answer(
            &state,
            &project_id,
            &directory,
            &reference,
            body.buckets_per_second,
            body.sound,
        )
    })
    .await;
    match result {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(error)) => refusal(&error.code, &error.message),
        Err(_) => refusal("timeline_unavailable", "the sound could not be read"),
    }
}

// --- qc -----------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimelineQcBody {
    project_ref: ProjectReferenceBody,
    #[serde(default)]
    job_id: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    refresh: bool,
}

fn qc_cache() -> &'static Mutex<Vec<(String, Value)>> {
    static CACHE: OnceLock<Mutex<Vec<(String, Value)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

fn qc_job_file(_state: &AppState, job_id: &str) -> Result<(PathBuf, Value), String> {
    let (job, folder) = job_and_folder(job_id).ok_or_else(|| "job_unknown".to_string())?;
    let (state_name, kind, result) = {
        let snapshot = job.lock().expect("job lock");
        (
            snapshot.state.clone(),
            snapshot.kind.clone(),
            snapshot.result.clone().unwrap_or(Value::Null),
        )
    };
    if state_name != "done" || kind != "film" {
        return Err("not_a_film".to_string());
    }
    let folder = folder.ok_or_else(|| "not_a_film".to_string())?;
    let name = result
        .get("files")
        .and_then(|files| files.get("film"))
        .and_then(Value::as_str)
        .ok_or_else(|| "not_a_film".to_string())?;
    let path = folder.join(name);
    Ok((path, result))
}

fn measure_file(path: &Path, refresh: bool) -> Result<Value, ExportError> {
    if !path.is_file() {
        return Err(ExportError::new("file_missing", "The file is missing."));
    }
    let metadata = std::fs::metadata(path)
        .map_err(|_| ExportError::new("file_missing", "The file is missing."))?;
    let key = format!(
        "{}|{}|{}",
        path.to_string_lossy(),
        metadata.len(),
        metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    );
    if !refresh {
        let cache = qc_cache().lock().expect("qc cache");
        if let Some((_, value)) = cache.iter().find(|(cached, _)| cached == &key) {
            return Ok(value.clone());
        }
    }
    let ffmpeg = cineo_media::probe::locate("ffmpeg");
    let ffprobe = cineo_media::probe::locate("ffprobe");
    let mut answer = cineo_export::qc::check_file(path, &ffmpeg, &ffprobe)?;
    answer["file"] = Value::String(
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("")
            .to_string(),
    );
    answer["bytes"] = Value::from(metadata.len());
    let mut cache = qc_cache().lock().expect("qc cache");
    if cache.len() >= 64 {
        cache.remove(0);
    }
    cache.push((key, answer.clone()));
    Ok(answer)
}

pub async fn qc(State(state): State<Arc<AppState>>, Json(body): Json<TimelineQcBody>) -> Response {
    if body.job_id.is_some() == body.path.is_some() {
        return Json(json!({"error": {"code": "invalid_request", "message": "Needs exactly one of an export job or a file.", "retryable": false}})).into_response();
    }
    if let Some(job_id) = &body.job_id {
        let valid = job_id.strip_prefix("tlexp_").is_some_and(|rest| {
            rest.len() == 32 && rest.bytes().all(|byte| byte.is_ascii_hexdigit())
        });
        if !valid {
            return crate::json_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_request",
                "The timeline request is invalid",
            );
        }
    }
    let (directory, _project) = match project_directory(&state, &body.project_ref) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let path = if let Some(job_id) = &body.job_id {
        match qc_job_file(&state, job_id) {
            Ok((path, _result)) => path,
            Err(code) => {
                let message = if code == "job_unknown" {
                    "Export job is unknown."
                } else {
                    "Only a finished film render has a movie to check."
                };
                return Json(
                    json!({"error": {"code": code, "message": message, "retryable": false}}),
                )
                .into_response();
            }
        }
    } else {
        let roots = match project_roots(&directory, &body.project_ref.project_id) {
            Ok(roots) => roots,
            Err(response) => return response,
        };
        let raw = body.path.as_deref().unwrap_or("");
        match confined(raw, &roots) {
            Ok(path) => path,
            Err(_) => {
                return Json(json!({"error": {"code": "file_outside_roots", "message": "The file is outside the project's approved folders.", "retryable": false}})).into_response()
            }
        }
    };
    let refresh = body.refresh;
    let job_id = body.job_id.clone();
    let result = tokio::task::spawn_blocking(move || measure_file(&path, refresh)).await;
    match result {
        Ok(Ok(mut value)) => {
            value["job_id"] = job_id.map(Value::String).unwrap_or(Value::Null);
            Json(value).into_response()
        }
        Ok(Err(error)) => refusal(&error.code, &error.message),
        Err(_) => refusal("qc_failed", "The check failed."),
    }
}

// --- footage and audio registration ------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimelineFootageAddBody {
    project_ref: ProjectReferenceBody,
    paths: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimelineAudioPlaceBody {
    expected_revision: u64,
    #[serde(default = "default_role")]
    role: String,
    #[serde(default)]
    track: Option<String>,
    #[serde(default)]
    at_frame: i64,
    #[serde(default)]
    timeline: Option<String>,
    #[serde(default = "default_by")]
    by: String,
}

fn default_role() -> String {
    "dialogue".to_string()
}

fn default_by() -> String {
    "hermes".to_string()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimelineAudioAddBody {
    project_ref: ProjectReferenceBody,
    paths: Vec<String>,
    #[serde(default)]
    place: Option<TimelineAudioPlaceBody>,
}

fn valid_by(by: &str) -> bool {
    by == "artist" || by == "hermes"
}

fn register_footage(
    state: &AppState,
    directory: &Path,
    project_id: &str,
    raw_paths: &[String],
    audio: bool,
) -> Value {
    let roots = match cineo_store::project::approved_roots(directory, project_id) {
        Ok(mut roots) => {
            roots.push(directory.to_string_lossy().to_string());
            roots
        }
        Err(_) => Vec::new(),
    };
    let index = match footage_index_path(state, project_id) {
        Ok(index) => index,
        Err(message) => {
            return json!({"footage": [], "audio": [], "errors": [{"index": 0, "code": "ledger_unavailable", "message": message}]})
        }
    };
    let ffprobe = cineo_media::probe::locate("ffprobe");
    let mut added = Vec::new();
    let mut errors = Vec::new();
    for (position, raw) in raw_paths.iter().enumerate() {
        let result = (|| -> Result<Value, cineo_media::footage::FootageError> {
            if roots.is_empty() {
                return Err(cineo_media::footage::FootageError::new(
                    "outside_roots",
                    "No project folder.",
                ));
            }
            let path = confined(raw, &roots).map_err(|_| {
                cineo_media::footage::FootageError::new(
                    "outside_roots",
                    "The file is outside the project's folders.",
                )
            })?;
            if !path.is_file() {
                return Err(cineo_media::footage::FootageError::new(
                    "file_missing",
                    "The file does not exist.",
                ));
            }
            if audio && !cineo_media::footage::is_audio(&path) {
                return Err(cineo_media::footage::FootageError::new(
                    "unsupported",
                    "Only sound files (WAV, MP3, FLAC, Opus, Ogg, M4A, AAC) go onto a sound track.",
                ));
            }
            let entry = cineo_media::footage::add(&path, project_id, &index, &ffprobe, audio)?;
            if audio
                && entry
                    .get("facts")
                    .and_then(|facts| facts.get("kind"))
                    .and_then(Value::as_str)
                    != Some("audio")
            {
                return Err(cineo_media::footage::FootageError::new(
                    "unsupported",
                    "The file holds no sound.",
                ));
            }
            Ok(entry)
        })();
        match result {
            Ok(entry) => added.push(entry),
            Err(error) => errors
                .push(json!({"index": position, "code": error.code, "message": error.message})),
        }
    }
    if audio {
        json!({
            "audio": added.iter().map(cineo_media::footage::public_audio).collect::<Vec<_>>(),
            "errors": errors
        })
    } else {
        json!({
            "footage": added.iter().map(cineo_media::footage::public_footage).collect::<Vec<_>>(),
            "errors": errors
        })
    }
}

pub async fn footage_add(
    State(state): State<Arc<AppState>>,
    Json(body): Json<TimelineFootageAddBody>,
) -> Response {
    if !crate::valid_project_id(&body.project_ref.project_id)
        || body.paths.is_empty()
        || body.paths.len() > FOOTAGE_MAX
        || body
            .paths
            .iter()
            .any(|path| path.is_empty() || path.chars().count() > 4096)
    {
        return crate::json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The timeline request is invalid",
        );
    }
    let (directory, _project) = match project_directory(&state, &body.project_ref) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let project_id = body.project_ref.project_id.clone();
    let paths = body.paths.clone();
    let result = tokio::task::spawn_blocking(move || {
        register_footage(&state, &directory, &project_id, &paths, false)
    })
    .await;
    match result {
        Ok(value) => Json(value).into_response(),
        Err(_) => refusal("timeline_unavailable", "The files could not be read"),
    }
}

fn timeline_current(
    state: &AppState,
    directory: &Path,
    project_id: &str,
) -> Result<(u64, Value), Response> {
    let timeline = cineo_store::project::read_timeline(
        &state.layout.home,
        project_id,
        Some(&directory.to_string_lossy()),
    )
    .map_err(|error| timeline_refusal(&error.code, &error.message))?;
    if timeline.get("exists").and_then(Value::as_bool) != Some(true) {
        return Ok((0, cineo_timeline::default_state()));
    }
    Ok((
        timeline
            .get("revision")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        timeline
            .get("state")
            .cloned()
            .unwrap_or_else(cineo_timeline::default_state),
    ))
}

fn timeline_refusal(code: &str, message: &str) -> Response {
    Json(json!({"error": {"code": code, "message": message, "retryable": false}})).into_response()
}

fn place_audio_tracks(
    state: &AppState,
    directory: &Path,
    project_id: &str,
    audio: &[Value],
    place: &TimelineAudioPlaceBody,
) -> Result<Value, ExportError> {
    if !valid_by(&place.by) {
        return Err(ExportError::new(
            "invalid_op",
            "by must be artist or hermes",
        ));
    }
    if !matches!(place.role.as_str(), "dialogue" | "music" | "effects") {
        return Err(ExportError::new(
            "invalid_op",
            "role must be one of dialogue, music, effects",
        ));
    }
    let (revision, before) = timeline_current(state, directory, project_id)
        .map_err(|_| ExportError::new("timeline_unavailable", "the timeline could not be read"))?;
    if place.expected_revision != revision {
        return Err(ExportError::new(
            "timeline_conflict",
            &format!("the timeline is at revision {revision}"),
        ));
    }
    let timeline = if let Some(wanted) = &place.timeline {
        before
            .get("timelines")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|timeline| timeline.get("id").and_then(Value::as_str) == Some(wanted.as_str()))
            .cloned()
            .ok_or_else(|| ExportError::new("not_found", "timeline is not in this document"))?
    } else {
        before
            .get("timelines")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|timeline| {
                timeline.get("id").and_then(Value::as_str)
                    == before.get("active").and_then(Value::as_str)
            })
            .or_else(|| {
                before
                    .get("timelines")
                    .and_then(Value::as_array)
                    .and_then(|items| items.first())
            })
            .cloned()
            .ok_or_else(|| ExportError::new("invalid_timeline", "timelines is missing"))?
    };
    let rate = timeline
        .get("rate")
        .cloned()
        .unwrap_or_else(|| json!({"num": 24, "den": 1}));
    let mut ops = Vec::new();
    let mut at = place.at_frame;
    for entry in audio {
        let facts = entry.get("facts").cloned().unwrap_or(Value::Null);
        let frames = cineo_media::footage::audio_frames(&facts, &rate);
        if frames < 1 {
            continue;
        }
        let mut op = json!({
            "op": "place_audio",
            "at_frame": at,
            "clip": {
                "source": {"kind": "media", "ref": entry.get("ref")},
                "source_rate": rate,
                "label": entry.get("name").and_then(Value::as_str).unwrap_or("").chars().take(200).collect::<String>(),
                "media_info": {
                    "frames": frames,
                    "sample_rate": facts.get("sample_rate"),
                    "channels": facts.get("channels")
                }
            }
        });
        if let Some(track) = &place.track {
            op["track"] = Value::String(track.clone());
        } else {
            op["role"] = Value::String(place.role.clone());
        }
        if let Some(timeline) = &place.timeline {
            op["timeline"] = Value::String(timeline.clone());
        }
        ops.push(op);
        at += frames;
    }
    if ops.is_empty() {
        return Err(ExportError::new("invalid_op", "no sound file to place"));
    }
    let (after, results) = cineo_timeline::apply_ops(&before, &ops, false)
        .map_err(|error| ExportError::new(&error.code, &error.message))?;
    let summary = cineo_timeline::summarize(&before, &after);
    let track = results
        .first()
        .and_then(|result| result.get("track"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let label = format!(
        "Add {} sound{} to {track}",
        ops.len(),
        if ops.len() == 1 { "" } else { "s" }
    );
    let written = cineo_store::project::write_timeline(
        &state.layout.home,
        project_id,
        Some(&directory.to_string_lossy()),
        revision,
        after,
        &label,
        &place.by,
        "",
    )
    .map_err(|error| ExportError::new(&error.code, &error.message))?;
    Ok(json!({
        "track": track,
        "revision": written["revision"],
        "label": label,
        "created": summary["created"],
        "placed_refs": summary["placed_refs"]
    }))
}

pub async fn audio_add(
    State(state): State<Arc<AppState>>,
    Json(body): Json<TimelineAudioAddBody>,
) -> Response {
    if !crate::valid_project_id(&body.project_ref.project_id)
        || body.paths.is_empty()
        || body.paths.len() > AUDIO_MAX
        || body
            .paths
            .iter()
            .any(|path| path.is_empty() || path.chars().count() > 4096)
    {
        return crate::json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The timeline request is invalid",
        );
    }
    if let Some(place) = &body.place {
        if !valid_by(&place.by)
            || !matches!(place.role.as_str(), "dialogue" | "music" | "effects")
            || place
                .track
                .as_deref()
                .is_some_and(|track| track.is_empty() || track.chars().count() > 64)
            || place.at_frame < 0
            || place
                .timeline
                .as_deref()
                .is_some_and(|timeline| timeline.is_empty() || timeline.chars().count() > 64)
        {
            return crate::json_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_request",
                "The timeline request is invalid",
            );
        }
    }
    let (directory, _project) = match project_directory(&state, &body.project_ref) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let project_id = body.project_ref.project_id.clone();
    let paths = body.paths.clone();
    let place = body.place.clone();
    let result = tokio::task::spawn_blocking(move || {
        let mut registered = register_footage(&state, &directory, &project_id, &paths, true);
        let audio = registered
            .get("audio")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if let Some(place) = &place {
            if !audio.is_empty() {
                // The registered public rows do not carry facts; read them from the index again
                // by ref so the placement uses exact samples.
                let facts: Vec<Value> = audio
                    .iter()
                    .map(|entry| {
                        let reference = entry.get("ref").and_then(Value::as_str).unwrap_or("");
                        let index = footage_index_path(&state, &project_id).ok();
                        let mut roots =
                            cineo_store::project::approved_roots(&directory, &project_id)
                                .unwrap_or_default();
                        roots.push(directory.to_string_lossy().to_string());
                        match index {
                            Some(index) => {
                                cineo_media::footage::locate(reference, &roots, &index, &project_id)
                                    .map(|(_path, facts)| json!({"ref": reference, "facts": facts}))
                                    .unwrap_or(Value::Null)
                            }
                            None => Value::Null,
                        }
                    })
                    .filter(|entry| !entry.is_null())
                    .collect();
                if facts.is_empty() {
                    registered["errors"] = json!([]);
                } else {
                    match place_audio_tracks(&state, &directory, &project_id, &facts, place) {
                        Ok(placed) => registered["placed"] = placed,
                        Err(error) => return json!({"error": error.as_dict()}),
                    }
                }
            }
        }
        registered
    })
    .await;
    match result {
        Ok(value) if value.get("error").is_some() => Json(value).into_response(),
        Ok(value) => Json(value).into_response(),
        Err(_) => refusal("timeline_unavailable", "The files could not be read"),
    }
}

// --- Use in Cut ---------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UseInCutRangeBody {
    start: f64,
    end: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UseInCutSongBody {
    track_sha256: String,
    map_id: String,
    seconds: f64,
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UseInCutBody {
    project_ref: ProjectReferenceBody,
    #[serde(default)]
    song: Option<UseInCutSongBody>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default, rename = "range")]
    range: Option<UseInCutRangeBody>,
    #[serde(default)]
    expected_revision: Option<u64>,
    #[serde(default = "default_by")]
    by: String,
    #[serde(default)]
    request_id: Option<String>,
}

fn use_in_cut_error(code: &str, message: &str) -> Response {
    Json(json!({"error": {"code": code, "message": message, "retryable": false, "next": Value::Null}}))
        .into_response()
}

fn song_op(
    song: &UseInCutSongBody,
    range: Option<&UseInCutRangeBody>,
    rate: &Value,
) -> Result<Value, ExportError> {
    let num = rate.get("num").and_then(Value::as_i64).unwrap_or(24) as f64;
    let den = rate.get("den").and_then(Value::as_i64).unwrap_or(1) as f64;
    let fps = num / den;
    let (start, end) = match range {
        None => (0.0, song.seconds),
        Some(range) => (range.start.max(0.0), song.seconds.min(range.end)),
    };
    let source_in = (start * fps).round() as i64;
    let duration = ((end * fps) as i64 - source_in).max(1);
    Ok(json!({
        "op": "place_music",
        "track_sha256": song.track_sha256,
        "map_id": song.map_id,
        "record_start_frame": 0,
        "source_in_frame": source_in,
        "duration_frames": duration
    }))
}

fn song_from_path(
    state: &AppState,
    directory: &Path,
    project_id: &str,
    raw: &str,
) -> Result<UseInCutSongBody, String> {
    let roots = cineo_store::project::approved_roots(directory, project_id)
        .map_err(|_| "ledger_unavailable".to_string())?;
    let mut roots = roots;
    roots.push(directory.to_string_lossy().to_string());
    let path = confined(raw, &roots).map_err(|_| "outside_roots".to_string())?;
    if !path.is_file() {
        return Err("use_in_cut_invalid".to_string());
    }
    let sha = resolver::sha256_file(&path).map_err(|_| "use_in_cut_invalid".to_string())?;
    let analysis = crate::music_cache::cached_analysis(&state.layout.home, &sha)
        .ok_or_else(|| "song_not_analysed".to_string())?;
    let map_id = analysis
        .get("map_id")
        .and_then(Value::as_str)
        .or_else(|| {
            analysis
                .get("map")
                .and_then(|map| map.get("map_id"))
                .and_then(Value::as_str)
        })
        .ok_or_else(|| "song_not_analysed".to_string())?;
    let seconds = analysis
        .get("duration")
        .and_then(Value::as_f64)
        .or_else(|| analysis.get("source_duration").and_then(Value::as_f64))
        .unwrap_or(0.0);
    if seconds <= 0.0 {
        return Err("song_not_analysed".to_string());
    }
    Ok(UseInCutSongBody {
        track_sha256: sha,
        map_id: map_id.to_string(),
        seconds,
        name: path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("")
            .chars()
            .take(80)
            .collect(),
    })
}

pub async fn use_in_cut(
    State(state): State<Arc<AppState>>,
    Json(body): Json<UseInCutBody>,
) -> Response {
    if !crate::valid_project_id(&body.project_ref.project_id)
        || !valid_by(&body.by)
        || body
            .range
            .as_ref()
            .is_some_and(|range| range.start < 0.0 || range.end <= range.start)
        || body
            .path
            .as_deref()
            .is_some_and(|path| path.is_empty() || path.chars().count() > 4096)
        || body.request_id.as_deref().is_some_and(|id| {
            !(8..=64).contains(&id.len())
                || !id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        })
        || (body.song.is_some() == body.path.is_some())
    {
        return use_in_cut_error(
            "use_in_cut_invalid",
            "Send song (an analysed song with its map) or path (a sound file), not both.",
        );
    }
    if let Some(song) = &body.song {
        if !(song.track_sha256.len() == 64
            && song
                .track_sha256
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit()))
            || !(song.map_id.len() == 64
                && song.map_id.bytes().all(|byte| byte.is_ascii_hexdigit()))
            || song.seconds <= 0.0
            || song.name.chars().count() > 80
        {
            return crate::json_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_request",
                "The timeline request is invalid",
            );
        }
    }
    let (directory, _project) = match project_directory(&state, &body.project_ref) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let project_id = body.project_ref.project_id.clone();
    let mut song = body.song.clone();
    if body.path.is_some() && body.range.is_some() {
        let raw = body.path.clone().unwrap_or_default();
        match song_from_path(&state, &directory, &project_id, &raw) {
            Ok(found) => song = Some(found),
            Err(code) => {
                let message = match code.as_str() {
                    "outside_roots" => "The file is outside the project's folders.",
                    "song_not_analysed" => "The song has no analysis yet: analyse it, or send path without range for the whole file.",
                    _ => "The sound file could not be read.",
                };
                return use_in_cut_error(&code, message);
            }
        }
    } else if body.path.is_some() {
        let place = TimelineAudioPlaceBody {
            expected_revision: body.expected_revision.unwrap_or(0),
            role: "music".to_string(),
            track: None,
            at_frame: 0,
            timeline: None,
            by: body.by.clone(),
        };
        let expected = if body.expected_revision.is_some() {
            place
        } else {
            match timeline_current(&state, &directory, &project_id) {
                Ok((revision, _state)) => TimelineAudioPlaceBody {
                    expected_revision: revision,
                    ..place
                },
                Err(response) => return response,
            }
        };
        let audio_body = TimelineAudioAddBody {
            project_ref: body.project_ref.clone(),
            paths: vec![body.path.clone().unwrap_or_default()],
            place: Some(expected),
        };
        let response = audio_add(State(state.clone()), Json(audio_body)).await;
        let status = response.status();
        let bytes = match axum::body::to_bytes(response.into_body(), usize::MAX).await {
            Ok(bytes) => bytes,
            Err(_) => return refusal("use_in_cut_invalid", "The sound file could not be read."),
        };
        let mut value: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
        if value.get("error").is_some() {
            return Json(value).into_response();
        }
        if value.get("placed").is_none() {
            let first = value
                .get("errors")
                .and_then(Value::as_array)
                .and_then(|errors| errors.first())
                .cloned()
                .unwrap_or_else(|| json!({}));
            let mut error = json!({
                "error": {
                    "code": first.get("code").and_then(Value::as_str).unwrap_or("not_placed"),
                    "message": first.get("message").and_then(Value::as_str).unwrap_or("Nothing was placed."),
                    "retryable": false,
                    "next": null
                }
            });
            error["errors"] = value.get("errors").cloned().unwrap_or_else(|| json!([]));
            return (status, Json(error)).into_response();
        }
        value["use"] = Value::String("file".to_string());
        return Json(value).into_response();
    }
    let Some(song) = song else {
        return use_in_cut_error("use_in_cut_invalid", "Send song or path.");
    };
    let (revision, state_value) = match timeline_current(&state, &directory, &project_id) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let expected = body.expected_revision.unwrap_or(revision);
    let rate = state_value
        .get("timelines")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|timeline| {
            timeline.get("id").and_then(Value::as_str)
                == state_value.get("active").and_then(Value::as_str)
        })
        .and_then(|timeline| timeline.get("rate"))
        .cloned()
        .unwrap_or_else(|| json!({"num": 24, "den": 1}));
    let op = match song_op(&song, body.range.as_ref(), &rate) {
        Ok(op) => op,
        Err(error) => return refusal(&error.code, &error.message),
    };
    let label = format!(
        "Place {} at the start",
        if song.name.is_empty() {
            "the song"
        } else {
            song.name.as_str()
        }
    );
    let label: String = label.chars().take(120).collect();
    let result = tokio::task::spawn_blocking(move || {
        cineo_store::project::apply_timeline(
            &state.layout.home,
            &project_id,
            Some(&directory.to_string_lossy()),
            expected,
            std::slice::from_ref(&op),
            &label,
            &body.by,
            "",
            body.request_id.as_deref(),
            false,
        )
        .map(|value| (op, value))
    })
    .await;
    match result {
        Ok(Ok((op, value))) => {
            let mut answer = value;
            answer["use"] = Value::String("song".to_string());
            answer["placed"] = op;
            Json(answer).into_response()
        }
        Ok(Err(error)) => timeline_refusal(&error.code, &error.message),
        Err(_) => refusal("timeline_unavailable", "The timeline is unavailable"),
    }
}

// --- export jobs --------------------------------------------------------------

type Work =
    Box<dyn FnOnce(&dyn Fn(f64, &str), &dyn Fn() -> bool) -> Result<Value, ExportError> + Send>;

struct ExportJob {
    id: String,
    key: String,
    kind: String,
    label: String,
    project_id: String,
    number: u64,
    created: Instant,
    state: String,
    progress: f64,
    stage: String,
    result: Option<Value>,
    error: Option<Value>,
    request: Value,
    settings: Value,
    cancel: Arc<AtomicBool>,
    folder: Option<PathBuf>,
    work: Option<Work>,
    /// Wall clock (unix seconds) the job started: another process reads it for elapsed.
    started_at: f64,
    /// Its row reached the project's queue store once (lane w20-dlv).
    stored: bool,
    /// Another process took it out of the queue while it waited.
    removed: bool,
    /// Set once the job's final answer is in the store (lane w20-dlv): a waiter
    /// is woken only then, so it never reads a store older than its answer.
    finished: bool,
    /// Monotonic time of the last progress write to the store (throttled).
    written: Option<Instant>,
}

struct JobStore {
    jobs: HashMap<String, Arc<Mutex<ExportJob>>>,
    order: Vec<String>,
    running: Option<String>,
    /// project_id -> its `state/export-queue.json` (lane w20-dlv: the store is
    /// the one queue of the project for every process).
    stores: HashMap<String, PathBuf>,
    /// project_id -> the highest job number handed out for it (numbers come
    /// from the store, so they never collide).
    next_number: HashMap<String, u64>,
    /// `<pid>:<token>` — every stored row names its owner.
    owner: String,
}

impl JobStore {
    fn last_number(&self, project_id: &str) -> u64 {
        self.next_number.get(project_id).copied().unwrap_or(0)
    }

    fn bump_number(&mut self, project_id: &str, last: u64) {
        let highest = self.last_number(project_id).max(last);
        self.next_number.insert(project_id.to_string(), highest);
    }
}

fn job_store() -> &'static Mutex<JobStore> {
    static STORE: OnceLock<Mutex<JobStore>> = OnceLock::new();
    STORE.get_or_init(|| {
        Mutex::new(JobStore {
            jobs: HashMap::new(),
            order: Vec::new(),
            running: None,
            next_number: HashMap::new(),
            stores: HashMap::new(),
            owner: format!(
                "{}:{}",
                std::process::id(),
                &uuid::Uuid::new_v4().simple().to_string()[..12]
            ),
        })
    })
}

// --- the queue store (state/export-queue.json) --------------------------------
//
// Lane p12-cut (CUT-006) and w20-dlv (HER-031/HER-047): the queue is written to
// the project so it survives a restart, and the store is the ONE queue of the
// project for every process. Every row names its owner (pid + token); a row
// whose owner is gone comes back failed / app_closed; numbers come from the
// store, so they never collide; one job renders at a time across processes (the
// turn is claimed inside the store lock). Every read and write holds the store's
// lock file, so a replace never meets a reader. A store write that fails is an
// error, never "the queue still works in memory": a job is admitted only once
// its waiting row is on disk.

const STORE_SCHEMA: &str = "studio.timeline-export-queue-store/1";
const STORE_MAX_JOBS: usize = 32;
const STORE_WRITE_FAILED: &str = "The render queue could not be saved.";
const STORE_UNREADABLE: &str = "The render queue file could not be read.";
const NOT_ADDED: &str = " The job was not added.";
const STORE_POLL: Duration = Duration::from_millis(200);
const PROGRESS_WRITE: Duration = Duration::from_millis(250);

struct QueueStoreError {
    code: &'static str,
    message: &'static str,
}

impl QueueStoreError {
    fn write_failed() -> Self {
        Self { code: "queue_write_failed", message: STORE_WRITE_FAILED }
    }

    fn unreadable() -> Self {
        Self { code: "queue_unreadable", message: STORE_UNREADABLE }
    }

    /// The error an admission answers (the reason the job was not queued).
    fn not_added(&self) -> ExportError {
        let mut message = String::from(self.message);
        message.push_str(NOT_ADDED);
        ExportError::new(self.code, &message)
    }
}

fn wall_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs_f64())
        .unwrap_or_default()
}

fn app_closed() -> Value {
    json!({"code": "app_closed", "message": "App closed while rendering"})
}

fn pid_alive(pid: u32) -> bool {
    if pid == std::process::id() {
        return true;
    }
    // Signal 0 only checks existence; EPERM means the process is there.
    // SAFETY: kill(2) with signal 0 touches no memory.
    let killed = unsafe { libc::kill(pid as libc::pid_t, 0) };
    killed == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

fn owner_str_alive(owner: Option<&str>, me: &str) -> bool {
    let Some(text) = owner else {
        return false;
    };
    if text == me {
        return true;
    }
    let Some((pid, _)) = text.split_once(':') else {
        return false;
    };
    let Ok(pid) = pid.parse::<u32>() else {
        return false;
    };
    // This process holds exactly one queue, so a row written by our own pid is
    // alive; another process counts while its pid runs.
    pid_alive(pid)
}

fn active_state(state: Option<&str>) -> bool {
    matches!(state, Some("waiting") | Some("running"))
}

fn row_active(row: &Value) -> bool {
    active_state(row.get("state").and_then(Value::as_str))
}

fn number_of(row: &Value) -> u64 {
    match row.get("number") {
        Some(Value::Number(number)) => number.as_u64().unwrap_or(0),
        Some(Value::String(text)) => text.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

fn job_row(job: &ExportJob, old: Option<&Value>, owner: &str) -> Value {
    let cancel_requested = old
        .and_then(|old| old.get("cancel_requested"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
        && active_state(Some(job.state.as_str()));
    json!({
        "job_id": job.id,
        "key": job.key,
        "kind": job.kind,
        "state": job.state,
        "number": job.number,
        "label": job.label,
        "progress": (job.progress * 10_000.0).round() / 10_000.0,
        "stage": job.stage,
        "result": job.result,
        "error": job.error,
        "request": job.request,
        "settings": job.settings,
        "owner": owner,
        "started_at": job.started_at,
        "cancel_requested": cancel_requested,
    })
}

/// A stored job another process renders, read as a status answer.
fn row_snapshot(row: &Value) -> Value {
    let started = row.get("started_at").and_then(Value::as_f64);
    let elapsed = started.map(|started| (wall_now() - started).max(0.0) * 1000.0).unwrap_or(0.0);
    let mut out = json!({
        "job_id": row.get("job_id").cloned().unwrap_or(Value::Null),
        "kind": row.get("kind").and_then(Value::as_str).unwrap_or_default(),
        "state": row.get("state").and_then(Value::as_str).unwrap_or_default(),
        "number": number_of(row),
        "progress": round_f64(row.get("progress").and_then(Value::as_f64).unwrap_or(0.0), 4),
        "stage": row.get("stage").and_then(Value::as_str).unwrap_or_default(),
        "elapsed_ms": elapsed as u64,
    });
    if let Some(result) = row.get("result") {
        if !result.is_null() {
            out["result"] = result.clone();
        }
    }
    if let Some(error) = row.get("error") {
        if !error.is_null() {
            out["error"] = error.clone();
        }
    }
    out
}

/// An active row whose owner is gone (not one of this process's live jobs).
fn normalize_rows(rows: &mut [Value], jobs: &HashMap<String, Arc<Mutex<ExportJob>>>, me: &str) -> bool {
    let mut changed = false;
    for row in rows.iter_mut() {
        if !row_active(row) {
            continue;
        }
        let closed = match row.get("owner").and_then(Value::as_str) {
            Some(owner) if owner == me => {
                let id = row.get("job_id").and_then(Value::as_str).unwrap_or_default();
                !jobs.contains_key(id)
            }
            owner => !owner_str_alive(owner, me),
        };
        if closed {
            row["state"] = json!("failed");
            row["error"] = app_closed();
            row["cancel_requested"] = json!(false);
            changed = true;
        }
    }
    changed
}

fn store_file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "export-queue.json".to_string())
}

/// Rename a damaged queue file to `<name>.corrupt-<stamp>` (bytes kept for recovery);
/// refuse when it cannot be moved.
fn keep_aside(path: &Path) -> Result<(), QueueStoreError> {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let aside = path.with_file_name(format!(
        "{}.corrupt-{}-{}",
        store_file_name(path),
        stamp,
        &uuid::Uuid::new_v4().simple().to_string()[..6]
    ));
    match std::fs::rename(path, &aside) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(QueueStoreError::unreadable()),
    }
}

fn read_store(path: &Path) -> Result<(Vec<Value>, u64), QueueStoreError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), 0)),
        // Not text: damaged, kept aside below.
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => None,
        // Denied, locked: never replaced by an empty queue.
        Err(_) => return Err(QueueStoreError::unreadable()),
    };
    let saved = match text {
        Some(text) => serde_json::from_str::<Value>(&text).unwrap_or(Value::Null),
        None => {
            keep_aside(path)?;
            return Ok((Vec::new(), 0));
        }
    };
    let valid = saved.is_object()
        && saved.get("schema").and_then(Value::as_str) == Some(STORE_SCHEMA)
        && saved.get("jobs").and_then(Value::as_array).is_some();
    if !valid {
        keep_aside(path)?;
        return Ok((Vec::new(), 0));
    }
    let mut last = match saved.get("last_number") {
        Some(Value::Number(number)) => number.as_u64().unwrap_or(0),
        Some(Value::String(text)) => text.trim().parse().unwrap_or(0),
        _ => 0,
    };
    let mut rows = Vec::new();
    if let Some(jobs) = saved.get("jobs").and_then(Value::as_array) {
        for row in jobs {
            if row.is_object() && row.get("job_id").and_then(Value::as_str).is_some() {
                last = last.max(number_of(row));
                rows.push(row.clone());
            }
        }
    }
    Ok((rows, last))
}

fn write_store(path: &Path, rows: &mut Vec<Value>, last: u64) -> Result<(), QueueStoreError> {
    rows.sort_by_key(|row| number_of(row));
    while rows.len() > STORE_MAX_JOBS {
        match rows.iter().position(|row| !row_active(row)) {
            Some(index) => {
                rows.remove(index);
            }
            None => break,
        }
    }
    let tmp = path.with_file_name(format!("{}.tmp", store_file_name(path)));
    let body = json!({"schema": STORE_SCHEMA, "last_number": last, "jobs": rows});
    let written = std::fs::File::create(&tmp).and_then(|mut file| {
        file.write_all(body.to_string().as_bytes())?;
        file.sync_all()?;
        Ok(())
    });
    match written.and_then(|()| std::fs::rename(&tmp, path)) {
        Ok(()) => Ok(()),
        Err(_) => {
            let _ = std::fs::remove_file(&tmp);
            Err(QueueStoreError::write_failed())
        }
    }
}

/// Exclusive lock on `<store>.lock` across processes (blocks until it is free).
fn lock_store(path: &Path) -> Option<std::fs::File> {
    let lock = path.with_file_name(format!("{}.lock", store_file_name(path)));
    let file = std::fs::OpenOptions::new().create(true).write(true).open(lock).ok()?;
    let _ = file.lock_exclusive();
    Some(file)
}

/// Put this process's jobs of the project into `rows`; a stored own job whose row
/// another process deleted (Remove / Clear finished) leaves here too (a waiting
/// one is cancelled and never runs).
fn sync_own(store: &mut JobStore, project_id: &str, rows: &mut Vec<Value>) {
    let mut dropped = Vec::new();
    for id in store.order.clone() {
        let Some(handle) = store.jobs.get(&id).cloned() else {
            continue;
        };
        let mut job = handle.lock().expect("job lock");
        if job.project_id != project_id {
            continue;
        }
        let index = rows
            .iter()
            .position(|row| row.get("job_id").and_then(Value::as_str) == Some(job.id.as_str()));
        match index {
            Some(index) => {
                let old_cancel = rows[index]
                    .get("cancel_requested")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if old_cancel && active_state(Some(job.state.as_str())) {
                    job.cancel.store(true, Ordering::SeqCst);
                }
                rows[index] = job_row(&job, Some(&rows[index]), &store.owner);
            }
            None if job.stored && job.state != "running" => {
                if job.state == "waiting" {
                    job.removed = true;
                    job.cancel.store(true, Ordering::SeqCst);
                }
                dropped.push(job.id.clone());
            }
            None if job.removed => continue,
            None => rows.push(job_row(&job, None, &store.owner)),
        }
    }
    for id in dropped {
        store.jobs.remove(&id);
        store.order.retain(|kept| kept != &id);
    }
}

/// Read-modify-write one project's store under its lock; this process's jobs are
/// written as they are now. Answers the stored rows (this process's jobs
/// overlaid), sorted by number.
fn sync_store(store: &mut JobStore, project_id: &str) -> Result<Vec<Value>, QueueStoreError> {
    let Some(path) = store.stores.get(project_id).cloned() else {
        return Ok(Vec::new());
    };
    // Lane w22-cut (CUT-176): a project folder that is gone reads like no store:
    // no file, no folder.
    if !path.parent().and_then(Path::parent).is_some_and(|root| root.is_dir()) {
        return Ok(Vec::new());
    }
    let _lock = lock_store(&path);
    let (mut rows, last_file) = read_store(&path)?;
    let before = (serde_json::to_string(&rows).unwrap_or_default(), last_file);
    sync_own(store, project_id, &mut rows);
    normalize_rows(&mut rows, &store.jobs, &store.owner);
    let last = last_file.max(store.last_number(project_id));
    sync_own(store, project_id, &mut rows);
    let changed =
        (serde_json::to_string(&rows).unwrap_or_default(), last) != before || !path.is_file();
    if changed {
        write_store(&path, &mut rows, last)?;
    }
    store.bump_number(project_id, last);
    let on_disk: Vec<String> = rows
        .iter()
        .filter_map(|row| row.get("job_id").and_then(Value::as_str).map(str::to_string))
        .collect();
    for handle in store.jobs.values() {
        let mut job = handle.lock().expect("job lock");
        if job.project_id == project_id && on_disk.iter().any(|id| id == &job.id) {
            job.stored = true;
        }
    }
    rows.sort_by_key(|row| number_of(row));
    Ok(rows)
}

/// Bind `project_id`'s jobs to its store (the one queue of the project); a job an
/// earlier process left waiting or running is marked failed / app_closed. A store
/// that cannot be read stays bound: every admission answers the reason until the
/// file is readable again.
fn bind_store(project_id: &str, directory: &Path) {
    let path = directory.join("state").join("export-queue.json");
    let mut store = job_store().lock().expect("job store");
    if store.stores.contains_key(project_id) {
        return;
    }
    store.stores.insert(project_id.to_string(), path);
    let _ = sync_store(&mut store, project_id);
}

fn find_row_in(store: &mut JobStore, job_id: &str) -> Option<(String, Value)> {
    for (project_id, _) in store.stores.clone() {
        let Ok(rows) = sync_store(store, &project_id) else {
            continue;
        };
        if let Some(row) = rows
            .iter()
            .find(|row| row.get("job_id").and_then(Value::as_str) == Some(job_id))
        {
            return Some((project_id, row.clone()));
        }
    }
    None
}

fn find_row(job_id: &str) -> Option<(String, Value)> {
    let mut store = job_store().lock().expect("job store");
    find_row_in(&mut store, job_id)
}

/// The full export request of a job, from this process or from a stored row
/// (Render again after a restart).
fn request_of(job_id: &str) -> Option<Value> {
    if let Some(handle) = find_job(job_id) {
        let request = handle.lock().expect("job lock").request.clone();
        return (!request.is_null()).then_some(request);
    }
    let (_, row) = find_row(job_id)?;
    let request = row.get("request").cloned()?;
    request.is_object().then_some(request)
}

/// (project_id, the job's row as stored: state, kind, result) for a job of this
/// process or of the stores it knows (Show in folder across a restart).
fn stored_of(job_id: &str) -> Option<(String, Value)> {
    if let Some(handle) = find_job(job_id) {
        let job = handle.lock().expect("job lock");
        return Some((
            job.project_id.clone(),
            json!({"state": job.state, "kind": job.kind, "result": job.result}),
        ));
    }
    let (project_id, row) = find_row(job_id)?;
    Some((
        project_id,
        json!({"state": row.get("state"), "kind": row.get("kind"), "result": row.get("result")}),
    ))
}

/// Lane w20-dlv (HER-031): the queue that knows `job_id`. A job id alone (status,
/// Stop) may name a job another process renders: bind the stored queues of the
/// recent projects, then look again.
fn jobs_knowing(job_id: &str, home: &Path) -> bool {
    if find_job(job_id).is_some() || find_row(job_id).is_some() {
        return true;
    }
    let Some(registry) = cineo_store::project::recent_registry(home) else {
        return false;
    };
    let Ok(raw) = std::fs::read_to_string(&registry) else {
        return find_row(job_id).is_some();
    };
    let Ok(Value::Array(entries)) = serde_json::from_str::<Value>(&raw) else {
        return find_row(job_id).is_some();
    };
    for entry in entries {
        let Some(directory) = entry.get("directory").and_then(Value::as_str) else {
            continue;
        };
        let Some(project_id) = entry.get("project_id").and_then(Value::as_str) else {
            continue;
        };
        let store = Path::new(directory).join("state").join("export-queue.json");
        if store.is_file() {
            bind_store(project_id, Path::new(directory));
        }
    }
    find_row(job_id).is_some()
}

fn trim_finished(store: &mut JobStore) {
    while store.jobs.len() > STORE_MAX_JOBS {
        match store.order.iter().position(|id| {
            store
                .jobs
                .get(id)
                .and_then(|handle| handle.lock().ok())
                .is_some_and(|job| !active_state(Some(job.state.as_str())))
        }) {
            Some(index) => {
                let id = store.order.remove(index);
                store.jobs.remove(&id);
            }
            None => return,
        }
    }
}

fn job_snapshot(job: &ExportJob) -> Value {
    let mut value = json!({
        "job_id": job.id,
        "kind": job.kind,
        "state": job.state,
        "number": job.number,
        "progress": (job.progress * 10_000.0).round() / 10_000.0,
        "stage": job.stage,
        "elapsed_ms": job.created.elapsed().as_millis() as u64
    });
    if let Some(result) = &job.result {
        value["result"] = result.clone();
    }
    if let Some(error) = &job.error {
        value["error"] = error.clone();
    }
    value
}

fn job_answer(job: &ExportJob) -> Value {
    let mut value = job_snapshot(job);
    value["schema"] = Value::String(JOB_SCHEMA.to_string());
    value
}

fn find_job(job_id: &str) -> Option<Arc<Mutex<ExportJob>>> {
    job_store()
        .lock()
        .expect("job store")
        .jobs
        .get(job_id)
        .cloned()
}

fn job_and_folder(job_id: &str) -> Option<(Arc<Mutex<ExportJob>>, Option<PathBuf>)> {
    let handle = find_job(job_id)?;
    let folder = handle.lock().expect("job lock").folder.clone();
    Some((handle, folder))
}

fn job_unknown() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({"error": {"code": "job_unknown", "message": "Export job is unknown"}})),
    )
        .into_response()
}

enum Started {
    /// A job of this process: its live handle.
    Live(Arc<Mutex<ExportJob>>),
    /// The same settings already in the queue of another process: that job's
    /// stored row (Deliver: "Show Job N").
    Foreign(Value),
}

fn start_job(
    key: String,
    kind: String,
    label: String,
    project_id: String,
    request: Value,
    settings: Value,
    work: Work,
) -> Result<Started, ExportError> {
    let mut store = job_store().lock().expect("job store");
    if let Some(existing) = store.jobs.values().find(|job| {
        let job = job.lock().expect("job lock");
        job.key == key && active_state(Some(job.state.as_str()))
    }) {
        return Ok(Started::Live(existing.clone()));
    }
    let id = format!("tlexp_{}", &uuid::Uuid::new_v4().simple().to_string()[..32]);
    let store_path = store.stores.get(&project_id).cloned();
    let number;
    let handle = if let Some(path) = store_path {
        let _lock = lock_store(&path);
        let (mut rows, last_file) = read_store(&path).map_err(|error| error.not_added())?;
        // The same settings already in the queue of another process: that job.
        if !key.is_empty() {
            if let Some(row) = rows.iter().find(|row| {
                row.get("key").and_then(Value::as_str) == Some(key.as_str()) && row_active(row)
            }) {
                return Ok(Started::Foreign(row_snapshot(row)));
            }
        }
        normalize_rows(&mut rows, &store.jobs, &store.owner);
        let last = last_file.max(store.last_number(&project_id)) + 1;
        number = last;
        let handle = Arc::new(Mutex::new(ExportJob {
            id: id.clone(),
            key,
            kind,
            label,
            project_id: project_id.clone(),
            number,
            created: Instant::now(),
            state: "waiting".to_string(),
            progress: 0.0,
            stage: String::new(),
            result: None,
            error: None,
            request,
            settings,
            cancel: Arc::new(AtomicBool::new(false)),
            folder: None,
            work: Some(work),
            started_at: wall_now(),
            stored: false,
            removed: false,
            finished: false,
            written: None,
        }));
        store.jobs.insert(id.clone(), handle.clone());
        store.order.push(id.clone());
        sync_own(&mut store, &project_id, &mut rows);
        if let Err(error) = write_store(&path, &mut rows, last) {
            // Admission fails closed: a job whose waiting row is not on disk is
            // never queued.
            store.jobs.remove(&id);
            store.order.retain(|kept| kept != &id);
            return Err(error.not_added());
        }
        store.bump_number(&project_id, last);
        handle.lock().expect("job lock").stored = true;
        handle
    } else {
        let last = store.last_number(&project_id) + 1;
        number = last;
        store.bump_number(&project_id, last);
        let handle = Arc::new(Mutex::new(ExportJob {
            id: id.clone(),
            key,
            kind,
            label,
            project_id,
            number,
            created: Instant::now(),
            state: "waiting".to_string(),
            progress: 0.0,
            stage: String::new(),
            result: None,
            error: None,
            request,
            settings,
            cancel: Arc::new(AtomicBool::new(false)),
            folder: None,
            work: Some(work),
            started_at: wall_now(),
            stored: false,
            removed: false,
            finished: false,
            written: None,
        }));
        store.jobs.insert(id.clone(), handle.clone());
        store.order.push(id);
        handle
    };
    trim_finished(&mut store);
    drop(store);
    let worker = handle.clone();
    std::thread::spawn(move || run_job(worker));
    Ok(Started::Live(handle))
}

fn run_job(handle: Arc<Mutex<ExportJob>>) {
    let project_id = handle.lock().expect("job lock").project_id.clone();
    // Wait for the turn (FIFO by number). Another process may have stopped or
    // removed this job through the store; the poll below picks that up.
    loop {
        let id = handle.lock().expect("job lock").id.clone();
        let cancelled = handle
            .lock()
            .expect("job lock")
            .cancel
            .load(Ordering::SeqCst);
        if cancelled {
            let mut job = handle.lock().expect("job lock");
            job.state = "cancelled".to_string();
            job.error = Some(json!({"code": "cancelled", "message": "The export was cancelled."}));
            drop(job);
            save_project(&project_id);
            return;
        }
        let runnable = {
            let mut store = job_store().lock().expect("job store");
            if store.running.is_none() {
                let next = store
                    .order
                    .iter()
                    .filter_map(|candidate| {
                        let job = store.jobs.get(candidate)?;
                        let job = job.lock().ok()?;
                        (job.state == "waiting" && !job.cancel.load(Ordering::SeqCst))
                            .then_some((job.number, candidate.clone()))
                    })
                    .min_by_key(|(number, _)| *number)
                    .map(|(_, candidate)| candidate);
                if next.as_deref() == Some(id.as_str()) && claim_turn(&mut store, &id) {
                    store.running = Some(id.clone());
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if runnable {
            break;
        }
        refresh_store(&project_id);
        std::thread::sleep(STORE_POLL);
    }
    let work = {
        let mut job = handle.lock().expect("job lock");
        job.state = "running".to_string();
        job.stage = "starting".to_string();
        job.work.take()
    };
    save_project(&project_id);
    let progress_handle = handle.clone();
    let progress_project = project_id.clone();
    let progress_id = handle.lock().expect("job lock").id.clone();
    let progress = move |fraction: f64, stage: &str| {
        let write = {
            let mut job = progress_handle.lock().expect("job lock");
            let moved = stage != job.stage;
            job.progress = job.progress.max(fraction.clamp(0.0, 1.0));
            job.stage = stage.to_string();
            moved || job.written.is_none_or(|written| written.elapsed() >= PROGRESS_WRITE)
        };
        if write {
            if let Ok(mut store) = job_store().lock() {
                if let Some(job) = store.jobs.get(&progress_id) {
                    job.lock().expect("job lock").written = Some(Instant::now());
                }
                let _ = sync_store(&mut store, &progress_project);
            }
        }
    };
    let cancel_handle = handle.clone();
    let cancel_project = project_id.clone();
    let checked = std::cell::Cell::new(None::<Instant>);
    let cancelled = move || {
        if cancel_handle
            .lock()
            .expect("job lock")
            .cancel
            .load(Ordering::SeqCst)
        {
            return true;
        }
        // Stop from another process arrives as cancel_requested in the store
        // (read at most every STORE_POLL); sync_own applies it to the job.
        let now = Instant::now();
        if checked.get().is_none_or(|at| now.duration_since(at) >= STORE_POLL) {
            checked.set(Some(now));
            refresh_store(&cancel_project);
        }
        cancel_handle
            .lock()
            .expect("job lock")
            .cancel
            .load(Ordering::SeqCst)
    };
    let result = match work {
        Some(work) => work(&progress, &cancelled),
        None => Err(ExportError::new("export_failed", "The export failed.")),
    };
    let mut folder = None;
    let removed = {
        let mut job = handle.lock().expect("job lock");
        match result {
            Ok(mut value) => {
                folder = value
                    .get("__folder")
                    .and_then(Value::as_str)
                    .map(PathBuf::from);
                if let Some(object) = value.as_object_mut() {
                    object.remove("__folder");
                }
                job.progress = 1.0;
                job.stage = "done".to_string();
                job.state = "done".to_string();
                job.result = Some(value);
            }
            Err(error) => {
                job.state = if error.code == "cancelled" {
                    "cancelled".to_string()
                } else {
                    "failed".to_string()
                };
                job.error = Some(error.as_dict());
            }
        }
        job.folder = folder.clone();
        job.removed
    };
    let mut store = job_store().lock().expect("job store");
    if store.running.as_deref() == Some(handle.lock().expect("job lock").id.as_str()) {
        store.running = None;
    }
    // Stored before anyone woken by `finished` reads the store.
    if !removed {
        let _ = sync_store(&mut store, &project_id);
    }
    handle.lock().expect("job lock").finished = true;
}

/// May `id` render now (no running job of a live owner, no earlier waiting one)?
/// If so it becomes running in the store at once. Call with the store lock held.
fn claim_turn(store: &mut JobStore, id: &str) -> bool {
    let project_id = store.jobs.get(id).map(|job| job.lock().expect("job lock").project_id.clone());
    let Some(project_id) = project_id else {
        return true;
    };
    let number = store.jobs.get(id).map(|job| job.lock().expect("job lock").number);
    let Some(path) = store.stores.get(&project_id).cloned() else {
        return true;
    };
    let _lock = lock_store(&path);
    let (mut rows, last) = read_store(&path).unwrap_or((Vec::new(), store.last_number(&project_id)));
    normalize_rows(&mut rows, &store.jobs, &store.owner);
    for row in &rows {
        if row.get("job_id").and_then(Value::as_str) == Some(id) {
            continue;
        }
        match row.get("state").and_then(Value::as_str) {
            Some("running") if owner_str_alive(row.get("owner").and_then(Value::as_str), &store.owner) => {
                return false;
            }
            Some("waiting")
                if number_of(row) < number.unwrap_or(u64::MAX)
                    && !row.get("cancel_requested").and_then(Value::as_bool).unwrap_or(false) =>
            {
                return false;
            }
            _ => {}
        }
    }
    if let Some(handle) = store.jobs.get(id) {
        let mut job = handle.lock().expect("job lock");
        job.state = "running".to_string();
        job.stage = "starting".to_string();
    }
    sync_own(store, &project_id, &mut rows);
    let _ = write_store(&path, &mut rows, last.max(store.last_number(&project_id)));
    true
}

/// Re-read this project's store (another process may have stopped or removed the
/// job); this process's jobs are written as they are now.
fn refresh_store(project_id: &str) {
    let mut store = job_store().lock().expect("job store");
    if store.stores.contains_key(project_id) {
        let _ = sync_store(&mut store, project_id);
    }
}

/// Write this process's jobs of one project to its store (a background write that
/// fails keeps the render going; the next write tries again).
fn save_project(project_id: &str) {
    let mut store = job_store().lock().expect("job store");
    let _ = sync_store(&mut store, project_id);
}

async fn wait_job(handle: &Arc<Mutex<ExportJob>>, wait_ms: u64) -> Value {
    let deadline = Instant::now() + Duration::from_millis(wait_ms.min(WAIT_MS_MAX));
    loop {
        let (snapshot, settled) = {
            let job = handle.lock().expect("job lock");
            let active = matches!(job.state.as_str(), "waiting" | "running");
            // The store holds the job's final answer only once it is finished
            // (stored before anyone woken by `finished` reads the store).
            (job_answer(&job), !active && job.finished)
        };
        if settled || wait_ms == 0 || Instant::now() >= deadline {
            return snapshot;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The job's answer whether this process renders it or another one does: a
/// long-poll on the live job, else a poll of the project's store until it
/// finishes or the wait ends. None when no queue holds the job.
async fn wait_by_id(job_id: &str, wait_ms: u64) -> Option<Value> {
    if let Some(handle) = find_job(job_id) {
        return Some(wait_job(&handle, wait_ms).await);
    }
    let deadline = Instant::now() + Duration::from_millis(wait_ms.min(WAIT_MS_MAX));
    loop {
        let (_, row) = find_row(job_id)?;
        let active = row_active(&row);
        let mut value = row_snapshot(&row);
        value["schema"] = Value::String(JOB_SCHEMA.to_string());
        if !active || wait_ms == 0 || Instant::now() >= deadline {
            return Some(value);
        }
        tokio::time::sleep(STORE_POLL).await;
    }
}

// --- source binding -----------------------------------------------------------

fn project_resolver(
    state: &AppState,
    project_id: &str,
    directory: &Path,
    document: &Value,
) -> Result<ResolvedResolver, ExportError> {
    let roots = cineo_store::project::approved_roots(directory, project_id)
        .map_err(|error| ExportError::new(&error.code, &error.message))?;
    let mut roots = roots;
    roots.push(directory.to_string_lossy().to_string());
    let index = footage_index_path(state, project_id).map_err(|_| {
        ExportError::new("timeline_unavailable", "The footage index is unavailable.")
    })?;
    let mut paths: HashMap<String, PathBuf> = HashMap::new();
    let mut music_paths: HashMap<String, PathBuf> = HashMap::new();
    let mut links: HashMap<String, PathBuf> = HashMap::new();
    let push_ref = |reference: &str, paths: &mut HashMap<String, PathBuf>| {
        if paths.contains_key(reference) {
            return;
        }
        if reference.starts_with("file:") {
            if let Ok((path, _facts)) =
                cineo_media::footage::locate(reference, &roots, &index, project_id)
            {
                paths.insert(reference.to_string(), path);
            }
        } else if reference.starts_with("studio:") {
            if let Some(path) =
                cineo_generation::published_take_path(&state.layout.home, project_id, reference)
            {
                paths.insert(reference.to_string(), path);
            }
        } else if reference.starts_with("imgjob_") {
            if let Some(picture) = cineo_media::picture(&state.layout.home, reference) {
                if picture.owner_scope == format!("film_owner:{project_id}")
                    && picture.path.is_file()
                {
                    paths.insert(reference.to_string(), picture.path);
                }
            }
        }
    };
    let state_value = document.get("state").unwrap_or(document);
    for timeline in state_value
        .get("timelines")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        for track in timeline
            .get("tracks")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if track.get("kind").and_then(Value::as_str) == Some("music") {
                if let Some(sha) = track
                    .get("music")
                    .and_then(|music| music.get("track_sha256"))
                    .and_then(Value::as_str)
                {
                    push_music(state, sha, &mut music_paths, &mut links);
                }
            }
            for item in track
                .get("items")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if item.get("type").and_then(Value::as_str) != Some("clip") {
                    continue;
                }
                if let Some(reference) = item
                    .get("source")
                    .and_then(|source| source.get("ref"))
                    .and_then(Value::as_str)
                {
                    push_ref(reference, &mut paths);
                }
            }
        }
    }
    Ok(ResolvedResolver::new(
        paths,
        music_paths,
        links,
        cineo_media::probe::locate("ffprobe"),
    ))
}

fn push_music(
    state: &AppState,
    sha: &str,
    music_paths: &mut HashMap<String, PathBuf>,
    links: &mut HashMap<String, PathBuf>,
) {
    let Some((json_path, wav)) = crate::music_cache::cache_paths(&state.layout.home, sha) else {
        return;
    };
    if !wav.is_file() {
        return;
    }
    music_paths.insert(sha.to_string(), wav);
    if let Ok(text) = std::fs::read_to_string(&json_path) {
        if let Ok(value) = serde_json::from_str::<Value>(&text) {
            if let Some(source) = value.get("source_path").and_then(Value::as_str) {
                let source = PathBuf::from(source);
                if source.is_file() {
                    links.insert(format!("file:{sha}"), source);
                }
            }
        }
    }
}

fn named_resolver(
    _state: &AppState,
    roots: &[String],
    sources: &HashMap<String, String>,
    music: &HashMap<String, String>,
) -> ProbeResolver {
    let mut paths = sources.clone();
    for (sha, path) in music {
        paths.insert(format!("file:{sha}"), path.clone());
    }
    let roots = roots.to_vec();
    let confine = move |raw: &str| confined(raw, &roots);
    ProbeResolver::new(
        paths,
        music.clone(),
        cineo_media::probe::locate("ffprobe"),
        confine,
    )
}

#[allow(clippy::too_many_arguments)]
fn plan_for(
    state: &AppState,
    project_id: &str,
    directory: &Path,
    document: &Value,
    sources: &HashMap<String, String>,
    music: &HashMap<String, String>,
    range: Option<(i64, i64)>,
    timeline_id: Option<&str>,
) -> Result<Plan, ExportError> {
    let cropped;
    let document = match range {
        Some((in_frame, out_frame)) => {
            cropped = model::crop_document(document, in_frame, out_frame, timeline_id)?;
            &cropped
        }
        None => document,
    };
    let mut plan = if sources.is_empty() && music.is_empty() {
        let resolver = project_resolver(state, project_id, directory, document)?;
        model::build_plan(document, &resolver, timeline_id)?
    } else {
        let mut roots = cineo_store::project::approved_roots(directory, project_id)
            .map_err(|error| ExportError::new(&error.code, &error.message))?;
        roots.push(directory.to_string_lossy().to_string());
        let resolver = named_resolver(state, &roots, sources, music);
        model::build_plan(document, &resolver, timeline_id)?
    };
    if plan.project_id.is_empty() {
        plan.project_id = project_id.to_string();
    }
    Ok(plan)
}

// --- pre-render check ---------------------------------------------------------

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TimelineExportRangeBody {
    in_frame: i64,
    out_frame: i64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimelineExportCheckBody {
    project_ref: ProjectReferenceBody,
    #[serde(default)]
    timeline_id: Option<String>,
    document: Value,
    #[serde(default)]
    sources: HashMap<String, String>,
    #[serde(default)]
    music: HashMap<String, String>,
    #[serde(default, rename = "range")]
    range: Option<TimelineExportRangeBody>,
}

pub async fn export_check(
    State(state): State<Arc<AppState>>,
    Json(body): Json<TimelineExportCheckBody>,
) -> Response {
    if !crate::valid_project_id(&body.project_ref.project_id)
        || body.sources.len() > 2000
        || body.music.len() > 8
        || body
            .timeline_id
            .as_deref()
            .is_some_and(|id| id.is_empty() || id.chars().count() > 120)
        || body
            .range
            .as_ref()
            .is_some_and(|range| range.in_frame < 0 || range.out_frame <= range.in_frame)
    {
        return crate::json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The timeline request is invalid",
        );
    }
    let (directory, project) = match project_directory(&state, &body.project_ref) {
        Ok(value) => value,
        Err(response) => return response,
    };
    if let Some(project_id) = body
        .document
        .get("project_id")
        .and_then(Value::as_str)
        .filter(|value| *value != body.project_ref.project_id)
    {
        let _ = project_id;
        return refusal(
            "project_scope_mismatch",
            "The timeline belongs to another project.",
        );
    }
    let project_id = body.project_ref.project_id.clone();
    let range = body
        .range
        .as_ref()
        .map(|range| (range.in_frame, range.out_frame));
    let check_state = state.clone();
    let check_directory = directory.clone();
    let check_project = project_id.clone();
    let check_document = body.document.clone();
    let check_sources = body.sources.clone();
    let check_music = body.music.clone();
    let check_timeline = body.timeline_id.clone();
    let check = tokio::task::spawn_blocking(move || {
        let resolver = if check_sources.is_empty() && check_music.is_empty() {
            project_resolver(
                &check_state,
                &check_project,
                &check_directory,
                &check_document,
            )
            .map(|resolver| Box::new(resolver) as Box<dyn resolver::Resolver + Send>)
        } else {
            let mut roots = cineo_store::project::approved_roots(&check_directory, &check_project)
                .unwrap_or_default();
            roots.push(check_directory.to_string_lossy().to_string());
            Ok(Box::new(named_resolver(
                &check_state,
                &roots,
                &check_sources,
                &check_music,
            )) as Box<dyn resolver::Resolver + Send>)
        };
        match resolver {
            Ok(resolver) => model::check_document(
                &check_document,
                resolver.as_ref(),
                check_timeline.as_deref(),
                range,
            )
            .map_err(|error| error.code),
            Err(error) => Err(error.code),
        }
    })
    .await;
    let mut answer = match check {
        Ok(Ok(value)) => value,
        Ok(Err(code)) => return refusal(&code, "The check failed."),
        Err(_) => return refusal("check_failed", "The check failed."),
    };
    let output = cineo_store::project::project_folders(&directory, &project_id)
        .ok()
        .map(|folders| folders.output_folder);
    if let Some(output) = output {
        let name = project.name;
        let now = chrono::Local::now();
        answer["package_name"] = Value::String(cineo_store::naming::preview(
            &directory,
            Some(&output),
            &name,
            "deliver",
            None,
            now,
            "",
            None,
        ));
        answer["package_stamp"] = Value::String(now.format("%Y%m%d-%H%M%S").to_string());
    }
    Json(answer).into_response()
}

// --- export -------------------------------------------------------------------

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TimelineExportBody {
    #[serde(rename = "schema")]
    schema_: String,
    project_ref: ProjectReferenceBody,
    kind: String,
    #[serde(default)]
    timeline_id: Option<String>,
    document: Value,
    #[serde(default)]
    sources: HashMap<String, String>,
    #[serde(default)]
    music: HashMap<String, String>,
    #[serde(default)]
    quality: Option<String>,
    #[serde(default)]
    loudness: Option<Value>,
    #[serde(default)]
    music_dry: bool,
    #[serde(default, rename = "range")]
    range: Option<TimelineExportRangeBody>,
    #[serde(default)]
    folder: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    wait_ms: Option<u64>,
    #[serde(default)]
    subtitles: Option<String>,
}

fn valid_export_body(body: &TimelineExportBody) -> bool {
    body.schema_ == "studio.timeline-export-request/1"
        && crate::valid_project_id(&body.project_ref.project_id)
        && cineo_export::package::KINDS.contains(&body.kind.as_str())
        && body.sources.len() <= 2000
        && body.music.len() <= 8
        && body
            .quality
            .as_deref()
            .is_none_or(|value| cineo_export::film::Quality::parse(value).is_some())
        && body.wait_ms.unwrap_or(0) <= WAIT_MS_MAX
        && body
            .subtitles
            .as_deref()
            .is_none_or(|value| matches!(value, "files" | "burn" | "off"))
        && body
            .timeline_id
            .as_deref()
            .is_none_or(|id| !id.is_empty() && id.chars().count() <= 120)
        && body
            .folder
            .as_deref()
            .is_none_or(|folder| !folder.is_empty() && folder.chars().count() <= 2000)
        && body
            .name
            .as_deref()
            .is_none_or(|name| !name.is_empty() && name.chars().count() <= 60)
        && body.range.as_ref().is_none_or(|range| {
            range.in_frame >= 0 && range.out_frame >= 1 && range.out_frame > range.in_frame
        })
        && cineo_export::mix::Delivery::from_request(body.loudness.as_ref()).is_ok()
}

fn settings_of(body: &TimelineExportBody) -> Value {
    json!({
        "kind": body.kind,
        "timeline_id": body.timeline_id,
        "quality": if body.kind == "film" { body.quality.clone().or(Some("review".to_string())) } else { None },
        "loudness": body.loudness.clone(),
        "range": body.range.as_ref().map(|range| json!({"in_frame": range.in_frame, "out_frame": range.out_frame})),
        "name": body.name.clone(),
        "folder": if body.folder.is_some() { "chosen" } else { "project output" },
        "music_dry": body.music_dry
    })
}

async fn begin_export(state: Arc<AppState>, body: TimelineExportBody) -> Result<Value, Response> {
    let (directory, project) = project_directory(&state, &body.project_ref)?;
    if body
        .document
        .get("project_id")
        .and_then(Value::as_str)
        .is_some_and(|value| value != body.project_ref.project_id)
    {
        return Err(refusal(
            "project_scope_mismatch",
            "The timeline belongs to another project.",
        ));
    }
    let project_id = body.project_ref.project_id.clone();
    // Lane p12-cut (CUT-006): the project's queue store — jobs are written to
    // state/export-queue.json and read back after a restart (the manifest was
    // validated by project_directory above, like the original's store check).
    bind_store(&project_id, &directory);
    let delivery = cineo_export::mix::Delivery::from_request(body.loudness.as_ref())
        .map_err(|_| refusal("invalid_request", "The timeline request is invalid"))?;
    let manifest_roots = project_roots(&directory, &project_id)?;
    let mut export_root = cineo_store::project::project_folders(&directory, &project_id)
        .map_err(project_failure)?
        .output_folder;
    if body.folder.is_some() {
        let raw = body.folder.as_deref().unwrap_or("");
        export_root = confined(raw, &manifest_roots).map_err(|_| {
            refusal(
                "folder_outside_roots",
                "The folder is outside the project's approved folders.",
            )
        })?;
        if !export_root.is_dir() {
            return Err(refusal("folder_missing", "The folder does not exist."));
        }
    } else {
        std::fs::create_dir_all(&export_root).map_err(|_| {
            refusal(
                "export_failed",
                "The project output folder could not be made.",
            )
        })?;
    }
    let document = body.document.clone();
    let sources = body.sources.clone();
    let music = body.music.clone();
    let range = body
        .range
        .as_ref()
        .map(|range| (range.in_frame, range.out_frame));
    let timeline_id = body.timeline_id.clone();
    let plan_state = state.clone();
    let plan_directory = directory.clone();
    let plan_project = project_id.clone();
    let built = tokio::task::spawn_blocking(move || {
        plan_for(
            &plan_state,
            &plan_project,
            &plan_directory,
            &document,
            &sources,
            &music,
            range,
            timeline_id.as_deref(),
        )
    })
    .await
    .map_err(|_| refusal("export_failed", "The export failed."))?;
    let plan = match built {
        Ok(plan) => plan,
        Err(error) => return Err(Json(error.as_dict()).into_response()),
    };
    // Lane w23-subs: the stored subtitles of the exported cut (None when the
    // entry has no cues), cropped and rebased like the range.
    let mut subtitles_entry: Option<Value> = None;
    if body.subtitles.as_deref() != Some("off") {
        let wanted = body
            .timeline_id
            .clone()
            .or_else(|| {
                body.document
                    .get("state")
                    .and_then(|state| state.get("active"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .or_else(|| Some(plan.timeline_id.clone()));
        if let Some(wanted) = wanted {
            if let Ok(document) = crate::subtitles::load_document(&directory) {
                if let Some(entry) = document
                    .get("timelines")
                    .and_then(|timelines| timelines.get(&wanted))
                {
                    subtitles_entry = Some(entry.clone());
                }
            }
        }
    }
    if let Some(entry) = subtitles_entry.as_mut() {
        if let Some(range) = body.range.as_ref() {
            *entry = cineo_subtitles::crop(entry, range.in_frame, range.out_frame);
        }
        if entry
            .get("cues")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty)
        {
            subtitles_entry = None;
        }
    }
    let key = {
        let payload = json!([
            project_id,
            body.kind.clone(),
            body.quality.clone().unwrap_or_else(|| "review".to_string()),
            body.timeline_id.clone(),
            body.document.clone(),
            body.sources.clone(),
            body.music.clone(),
            export_root.to_string_lossy(),
            body.music_dry,
            body.name.clone(),
            body.loudness.clone(),
            if subtitles_entry.is_some() {
                json!([
                    "subtitles",
                    body.subtitles
                        .clone()
                        .unwrap_or_else(|| "files".to_string()),
                    subtitles_entry.clone()
                ])
            } else {
                Value::Null
            }
        ]);
        let text = serde_json::to_string(&payload).unwrap_or_default();
        hex::encode(Sha256::digest(text.as_bytes()))
    };
    let settings = settings_of(&body);
    let label = format!(
        "{} \u{b7} {}{}",
        body.name.clone().unwrap_or_else(|| plan.name.clone()),
        body.kind.clone(),
        if body.kind == "film" {
            format!(" \u{b7} {}", body.quality.as_deref().unwrap_or("review"))
        } else {
            String::new()
        }
    );
    let request = serde_json::to_value(&body).unwrap_or(Value::Null);
    let kind = body.kind.clone();
    let kind_for_job = kind.clone();
    let quality = body.quality.clone();
    let typed_name = body.name.clone();
    let burn_subtitles = body.subtitles.as_deref() == Some("burn");
    let music_dry_work = body.music_dry;
    let subtitles_work = subtitles_entry;
    let project_dir = directory.clone();
    let project_name = project.name.clone();
    let export_root_work = export_root.clone();
    let plan_work = plan.clone();
    let work: Work = Box::new(move |progress, cancel| {
        let rule = if typed_name.is_none() {
            Some(cineo_store::naming::name_for(
                &project_dir,
                Some(&export_root_work),
                &project_name,
                "deliver",
                None,
                None,
                chrono::Local::now(),
                "",
            ))
        } else {
            None
        };
        let (name, folder_name) = match (&typed_name, &rule) {
            (Some(name), _) => (Some(name.clone()), None),
            (None, Some(rule)) => (Some(rule.clone()), Some(rule.clone())),
            _ => (None, None),
        };
        progress(0.02, "starting");
        let result = cineo_export::package::export_package(
            &plan_work,
            &export_root_work,
            &kind,
            &cineo_media::probe::locate("ffmpeg"),
            &cineo_media::probe::locate("ffprobe"),
            quality.as_deref(),
            name.as_deref(),
            folder_name.as_deref(),
            Some(cancel),
            delivery,
            subtitles_work.as_ref(),
            burn_subtitles,
            music_dry_work,
        )?;
        progress(0.99, "manifest");
        let manifest = result.manifest;
        let files: Map<String, Value> = manifest
            .get("files")
            .and_then(Value::as_object)
            .map(|files| {
                files
                    .iter()
                    .filter(|(key, _)| !key.starts_with("media:"))
                    .map(|(key, entry)| {
                        (
                            key.clone(),
                            entry.get("name").cloned().unwrap_or(Value::Null),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let media_files = manifest
            .get("files")
            .and_then(Value::as_object)
            .map(|files| files.keys().filter(|key| key.starts_with("media:")).count())
            .unwrap_or(0);
        let bytes: u64 = manifest
            .get("files")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter(|(key, _)| !key.starts_with("media:"))
            .filter_map(|(_, entry)| entry.get("bytes").and_then(Value::as_u64))
            .sum();
        let folder = if let Ok(relative) = result.folder.strip_prefix(&project_dir) {
            relative.to_string_lossy().replace('\\', "/")
        } else {
            result.folder.to_string_lossy().to_string()
        };
        let mut answer = json!({
            "folder": folder,
            "range": range.map(|(in_frame, out_frame)| json!({"in_frame": in_frame, "out_frame": out_frame})),
            "files": files,
            "media_files": media_files,
            "bytes": bytes,
            "total_frames": manifest.get("total_frames").cloned().unwrap_or(Value::Null),
            "verification": manifest
                .get("verification")
                .and_then(|verification| verification.get("summary"))
                .cloned()
                .unwrap_or(Value::Null),
            "warnings": manifest.get("warnings").cloned().unwrap_or_else(|| json!([])),
            "audio": manifest.get("audio").cloned().filter(|value| !value.is_null()),
            "master": manifest.get("master").cloned().filter(|value| !value.is_null()),
            "__folder": result.folder.to_string_lossy().to_string()
        });
        if let Some(object) = answer.as_object_mut() {
            for key in ["audio", "master"] {
                if object.get(key).is_some_and(Value::is_null) {
                    object.remove(key);
                }
            }
        }
        Ok(answer)
    });
    let started = start_job(key, kind_for_job, label, project_id, request, settings, work)
        .map_err(|error| Json(json!({"schema": JOB_SCHEMA, "error": error.as_dict()})).into_response())?;
    let wait = body.wait_ms.unwrap_or(0);
    match started {
        Started::Live(handle) => Ok(wait_job(&handle, wait).await),
        Started::Foreign(snapshot) => {
            let job_id = snapshot
                .get("job_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            Ok(wait_by_id(&job_id, wait)
                .await
                .unwrap_or_else(|| {
                    let mut value = snapshot;
                    value["schema"] = Value::String(JOB_SCHEMA.to_string());
                    value
                }))
        }
    }
}

pub async fn export(
    State(state): State<Arc<AppState>>,
    Json(body): Json<TimelineExportBody>,
) -> Response {
    if !valid_export_body(&body) {
        return crate::json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The timeline request is invalid",
        );
    }
    match begin_export(state, body).await {
        Ok(value) => Json(value).into_response(),
        Err(response) => response,
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimelineExportStatusBody {
    job_id: String,
    #[serde(default)]
    wait_ms: Option<u64>,
}

fn valid_job_id(job_id: &str) -> bool {
    job_id
        .strip_prefix("tlexp_")
        .is_some_and(|rest| rest.len() == 32 && rest.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

pub async fn export_status(
    State(state): State<Arc<AppState>>,
    Json(body): Json<TimelineExportStatusBody>,
) -> Response {
    if !valid_job_id(&body.job_id) || body.wait_ms.unwrap_or(0) > WAIT_MS_MAX {
        return crate::json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The timeline request is invalid",
        );
    }
    // Lane w20-dlv (HER-031): a job id alone may name a job another process
    // renders; the recent projects' stores are bound, then the job is looked up
    // again (and long-polled through its store).
    if !jobs_knowing(&body.job_id, &state.layout.home) {
        return job_unknown();
    }
    match wait_by_id(&body.job_id, body.wait_ms.unwrap_or(0)).await {
        Some(value) => Json(value).into_response(),
        None => job_unknown(),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimelineExportJobBody {
    job_id: String,
}

pub async fn export_cancel(
    State(state): State<Arc<AppState>>,
    Json(body): Json<TimelineExportJobBody>,
) -> Response {
    if !valid_job_id(&body.job_id) {
        return crate::json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The timeline request is invalid",
        );
    }
    if !jobs_knowing(&body.job_id, &state.layout.home) {
        return job_unknown();
    }
    if let Some(handle) = find_job(&body.job_id) {
        handle
            .lock()
            .expect("job lock")
            .cancel
            .store(true, Ordering::SeqCst);
        let job = handle.lock().expect("job lock");
        return Json(job_answer(&job)).into_response();
    }
    // Another process renders it: the Stop arrives as cancel_requested in the
    // store, which its render reads through its cancelled() callable.
    let Some((project_id, row)) = find_row(&body.job_id) else {
        return job_unknown();
    };
    let mut answer = row_snapshot(&row);
    if row_active(&row) {
        let mut store = job_store().lock().expect("job store");
        let Some(path) = store.stores.get(&project_id).cloned() else {
            drop(store);
            answer["schema"] = Value::String(JOB_SCHEMA.to_string());
            return Json(answer).into_response();
        };
        let _lock = lock_store(&path);
        match read_store(&path) {
            Ok((mut rows, last)) => {
                for row in rows.iter_mut() {
                    if row.get("job_id").and_then(Value::as_str) == Some(body.job_id.as_str())
                        && row_active(row)
                    {
                        row["cancel_requested"] = json!(true);
                    }
                }
                match write_store(&path, &mut rows, last.max(store.last_number(&project_id))) {
                    Ok(()) => store.bump_number(&project_id, last),
                    Err(error) => {
                        // The Stop did not reach the other process: say so, never pretend.
                        answer["error"] = json!({"code": error.code, "message": format!("{} The job was not stopped.", error.message)});
                    }
                }
            }
            Err(error) => {
                answer["error"] = json!({"code": error.code, "message": format!("{} The job was not stopped.", error.message)});
            }
        }
    }
    answer["schema"] = Value::String(JOB_SCHEMA.to_string());
    Json(answer).into_response()
}

pub async fn export_reveal(
    State(state): State<Arc<AppState>>,
    Json(body): Json<TimelineExportJobBody>,
) -> Response {
    if !valid_job_id(&body.job_id) {
        return crate::json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The timeline request is invalid",
        );
    }
    if !jobs_knowing(&body.job_id, &state.layout.home) {
        return job_unknown();
    }
    let Some((project_id, stored)) = stored_of(&body.job_id) else {
        return job_unknown();
    };
    let done = stored.get("state").and_then(Value::as_str) == Some("done");
    // Lane w20-dlv: a done job of the queue keeps Show in folder after a restart
    // and from another process — the folder is the stored answer's, relative to
    // the project (or the artist's chosen folder), confined to the project and
    // its approved folders.
    let folder_text = stored
        .get("result")
        .and_then(Value::as_object)
        .and_then(|result| result.get("folder"))
        .and_then(Value::as_str)
        .filter(|folder| !folder.is_empty())
        .map(str::to_string);
    let directory = {
        let store = job_store().lock().expect("job store");
        store
            .stores
            .get(&project_id)
            .and_then(|path| path.parent().and_then(Path::parent))
            .map(Path::to_path_buf)
    };
    let folder = match folder_text {
        Some(folder) => match directory {
            Some(directory) => {
                let roots = match project_roots(&directory, &project_id) {
                    Ok(roots) => roots,
                    Err(_) => {
                        return export_refusal("not_done", "The export has no folder to show.", false, "The export is not done.")
                    }
                };
                confined(&folder, &roots).ok()
            }
            None => None,
        },
        None => {
            // The job's own record when this process rendered it.
            find_job(&body.job_id)
                .and_then(|handle| handle.lock().expect("job lock").folder.clone())
        }
    };
    let Some(folder) = folder else {
        return export_refusal("not_done", "The export has no folder to show.", false, "The export is not done.");
    };
    if !done || !folder.is_dir() {
        return export_refusal("not_done", "The export has no folder to show.", false, "The export is not done.");
    }
    let opener = if cfg!(target_os = "windows") {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    match Command::new(opener).arg(&folder).spawn() {
        Ok(_) => Json(json!({"ok": true, "job_id": body.job_id, "shown": true})).into_response(),
        Err(_) => export_refusal("reveal_failed", "The folder could not be shown.", true, ""),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimelineExportQueueBody {
    project_ref: ProjectReferenceBody,
    #[serde(default = "default_queue_action")]
    action: String,
    #[serde(default)]
    job_id: Option<String>,
}

fn default_queue_action() -> String {
    "list".to_string()
}

fn files_missing(directory: &Path, result: &Value, project_id: &str) -> bool {
    let Some(folder) = result.get("folder").and_then(Value::as_str) else {
        return false;
    };
    let folder = {
        let candidate = PathBuf::from(folder);
        if candidate.is_absolute() {
            candidate
        } else {
            directory.join(candidate)
        }
    };
    let roots = cineo_store::project::approved_roots(directory, project_id).unwrap_or_default();
    let inside = roots.iter().any(|root| {
        cineo_store::roots::canonical(root)
            .map(|root| folder.starts_with(&root))
            .unwrap_or(false)
    }) || folder.starts_with(directory);
    if !inside || !folder.is_dir() {
        return true;
    }
    result
        .get("files")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .any(|(_, name)| {
            name.as_str()
                .is_some_and(|name| !name.is_empty() && !folder.join(name).is_file())
        })
}

pub async fn export_queue(
    State(state): State<Arc<AppState>>,
    Json(body): Json<TimelineExportQueueBody>,
) -> Response {
    if !crate::valid_project_id(&body.project_ref.project_id)
        || !matches!(
            body.action.as_str(),
            "list" | "remove" | "clear_finished" | "again"
        )
        || body.job_id.as_deref().is_some_and(|id| !valid_job_id(id))
    {
        return crate::json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The timeline request is invalid",
        );
    }
    let (directory, _project) = match project_directory(&state, &body.project_ref) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let project_id = body.project_ref.project_id.clone();
    // Lane p12-cut (CUT-006): the project's stored queue is read back on the
    // first look after a start.
    bind_store(&project_id, &directory);
    let mut answer = json!({
        "schema": QUEUE_SCHEMA,
        "action": body.action
    });
    if body.action == "again" {
        let Some(job_id) = body.job_id.as_deref() else {
            return job_unknown();
        };
        // The full export request of the job — this process's, or a stored row
        // (Render again after a restart).
        let Some(request) = request_of(job_id) else {
            return job_unknown();
        };
        let Ok(mut parsed) = serde_json::from_value::<TimelineExportBody>(request) else {
            return job_unknown();
        };
        parsed.wait_ms = Some(0);
        match begin_export(state.clone(), parsed).await {
            Ok(value) => answer["again"] = value.get("job_id").cloned().unwrap_or(Value::Null),
            Err(response) => return response,
        }
    }
    if body.action == "remove" {
        let Some(job_id) = body.job_id.as_deref() else {
            return export_refusal("invalid_request", "remove needs job_id.", false, "No job_id.");
        };
        match remove_job(job_id) {
            Ok(()) => answer["removed"] = json!([job_id]),
            Err(response) => return response,
        }
    } else if body.action == "clear_finished" {
        answer["cleared"] = json!(clear_finished(&project_id));
    }
    // The render queue lists the project's whole queue (every process) from the
    // store, this process's jobs overlaid live; a done job whose written folder
    // or files are gone reads files_missing, checked now on every list.
    let (rows, running, waiting) = queue_rows(&directory, &project_id);
    answer["jobs"] = Value::Array(rows);
    answer["running"] = running.map(Value::String).unwrap_or(Value::Null);
    answer["waiting"] = Value::from(waiting);
    Json(answer).into_response()
}

/// Take a waiting job out of the queue: it never runs and leaves the list, in
/// this process or in the project's store.
fn remove_job(job_id: &str) -> Result<(), Response> {
    let mut store = job_store().lock().expect("job store");
    if let Some(handle) = store.jobs.get(job_id).cloned() {
        let (state, number) = {
            let job = handle.lock().expect("job lock");
            (job.state.clone(), job.number)
        };
        if state != "waiting" {
            return Err(export_refusal(
                "not_waiting",
                &format!("Job {number} is {state}; only a waiting job can be removed."),
                false,
                "A running job is not removed; continuo_timeline_export_cancel cancels it.",
            ));
        }
        let project_id = handle.lock().expect("job lock").project_id.clone();
        handle.lock().expect("job lock").cancel.store(true, Ordering::SeqCst);
        handle.lock().expect("job lock").removed = true;
        store.jobs.remove(job_id);
        store.order.retain(|id| id != job_id);
        // The stored row leaves too (the job never runs).
        if store.stores.contains_key(&project_id) {
            let _ = drop_rows(&mut store, &project_id, job_id);
        }
        return Ok(());
    }
    // A stored row (another process, or before a restart).
    let Some((project_id, row)) = find_row_in(&mut store, job_id) else {
        return Err(job_unknown());
    };
    if row.get("state").and_then(Value::as_str) != Some("waiting") {
        let state = row.get("state").and_then(Value::as_str).unwrap_or_default();
        return Err(export_refusal(
            "not_waiting",
            &format!("Job {} is {state}; only a waiting job can be removed.", number_of(&row)),
            false,
            "A running job is not removed; continuo_timeline_export_cancel cancels it.",
        ));
    }
    match drop_rows(&mut store, &project_id, job_id) {
        Ok(()) => Ok(()),
        Err(error) => Err(export_refusal(
            error.code,
            error.message,
            false,
            "A running job is not removed; continuo_timeline_export_cancel cancels it.",
        )),
    }
}

fn drop_rows(store: &mut JobStore, project_id: &str, job_id: &str) -> Result<(), QueueStoreError> {
    let Some(path) = store.stores.get(project_id).cloned() else {
        return Ok(());
    };
    let _lock = lock_store(&path);
    let (mut rows, last) = read_store(&path)?;
    rows.retain(|row| row.get("job_id").and_then(Value::as_str) != Some(job_id));
    write_store(&path, &mut rows, last.max(store.last_number(project_id)))?;
    store.bump_number(project_id, last);
    Ok(())
}

/// Drop done / failed / cancelled jobs of one project, in this process and in its
/// store; answers their ids.
fn clear_finished(project_id: &str) -> Vec<String> {
    let mut store = job_store().lock().expect("job store");
    let mut gone: Vec<String> = Vec::new();
    let finished: Vec<String> = store
        .order
        .iter()
        .filter_map(|id| {
            let handle = store.jobs.get(id)?;
            let job = handle.lock().ok()?;
            (job.project_id == project_id && !active_state(Some(job.state.as_str())))
                .then_some(id.clone())
        })
        .collect();
    for id in &finished {
        store.jobs.remove(id);
    }
    store.order.retain(|id| !finished.contains(id));
    gone.extend(finished);
    if store.stores.contains_key(project_id) {
        // The stored finished rows go too; a store that cannot be read keeps
        // them (the next Clear tries again).
        if let Some(path) = store.stores.get(project_id).cloned() {
            let _lock = lock_store(&path);
            if let Ok((mut rows, last)) = read_store(&path) {
                let dropped: Vec<String> = rows
                    .iter()
                    .filter(|row| !row_active(row))
                    .filter_map(|row| {
                        row.get("job_id").and_then(Value::as_str).map(str::to_string)
                    })
                    .collect();
                rows.retain(|row| row_active(row));
                if write_store(&path, &mut rows, last.max(store.last_number(project_id))).is_ok() {
                    store.bump_number(project_id, last);
                    let fresh: Vec<String> =
                        dropped.into_iter().filter(|id| !gone.contains(id)).collect();
                    gone.extend(fresh);
                }
            }
        }
    }
    gone
}

/// The project's whole queue: stored rows (every process) with this process's
/// jobs overlaid live; a waiting job has `position` (1 = runs next).
fn queue_rows(directory: &Path, project_id: &str) -> (Vec<Value>, Option<String>, usize) {
    let rows: Vec<Value> = {
        let mut store = job_store().lock().expect("job store");
        let stored = if store.stores.contains_key(project_id) {
            Some(sync_store(&mut store, project_id))
        } else {
            None
        };
        match stored {
            // Lane w32-rel: an unreadable store lists this process's own jobs
            // (admission says why).
            Some(Ok(rows)) => rows,
            _ => store
                .order
                .iter()
                .filter_map(|id| {
                    let handle = store.jobs.get(id)?;
                    let job = handle.lock().ok()?;
                    (job.project_id == project_id).then(|| job_row(&job, None, &store.owner))
                })
                .collect(),
        }
    };
    let mut waiting: Vec<String> = Vec::new();
    let mut answers: Vec<(Value, String)> = Vec::new();
    for row in &rows {
        let id = row
            .get("job_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let mut stopped = row.get("cancel_requested").and_then(Value::as_bool).unwrap_or(false);
        let mut snapshot = if let Some(handle) = find_job(&id) {
            let job = handle.lock().expect("job lock");
            stopped = stopped || job.cancel.load(Ordering::SeqCst);
            let mut snapshot = job_snapshot(&job);
            snapshot["label"] = Value::String(job.label.clone());
            snapshot["settings"] = job.settings.clone();
            snapshot
        } else {
            let mut snapshot = row_snapshot(row);
            snapshot["label"] = row
                .get("label")
                .cloned()
                .unwrap_or_else(|| Value::String(String::new()));
            snapshot["settings"] = row.get("settings").cloned().unwrap_or(Value::Null);
            snapshot
        };
        let state = snapshot
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if state == "waiting" && !stopped {
            waiting.push(id);
        }
        if state == "done" {
            let result = snapshot
                .get("result")
                .cloned()
                .filter(|result| result.is_object());
            snapshot["files_missing"] = Value::Bool(
                result
                    .as_ref()
                    .is_some_and(|result| files_missing(directory, result, project_id)),
            );
        }
        answers.push((snapshot, state));
    }
    let mut rows_out = Vec::new();
    for (mut snapshot, state) in answers {
        snapshot["position"] = if state == "waiting" {
            waiting
                .iter()
                .position(|id| {
                    id == snapshot.get("job_id").and_then(Value::as_str).unwrap_or_default()
                })
                .map(|index| Value::from(index + 1))
                .unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        rows_out.push(snapshot);
    }
    let running = rows_out
        .iter()
        .find(|row| row.get("state").and_then(Value::as_str) == Some("running"))
        .and_then(|row| row.get("job_id").and_then(Value::as_str).map(str::to_string));
    let waiting_count = rows_out
        .iter()
        .filter(|row| row.get("state").and_then(Value::as_str) == Some("waiting"))
        .count();
    (rows_out, running, waiting_count)
}
