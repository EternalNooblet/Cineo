//! `/api/projects/subtitles/*`: the cut's subtitle track ST1
//! (`studio.subtitles/1`), ported from
//! `core/dashboard/routes/projects/subtitles_1.py` and
//! `core/dashboard/timeline_export/{subtitles,subtitle_store,subtitle_raster}.py`.
//!
//! One document per project (`state/subtitles.json`) keyed by the cut's
//! timeline id, with its own revision (a stale write is refused with
//! `subtitles_conflict`). The pure rules live in `cineo-subtitles`; this
//! module holds the store, the rasteriser, the in-process transcription jobs
//! and the routes. Answers never carry a filesystem path they were not asked
//! to name.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use ab_glyph::{Font, FontVec, Glyph, PxScale, ScaleFont};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine as _;
use image::{Rgba, RgbaImage};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::{valid_project_id, AppState, ProjectReferenceBody};

const NAME: &str = "subtitles.json";
const MAX_BYTES: usize = 8 * 1024 * 1024;
const WAIT_MS_MAX: u64 = 20_000;

// --- requests -----------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubtitlesReadBody {
    project_ref: ProjectReferenceBody,
    #[serde(default)]
    timeline_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubtitlesApplyBody {
    project_ref: ProjectReferenceBody,
    expected_revision: u64,
    #[serde(default)]
    timeline_id: Option<String>,
    ops: Vec<Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubtitlesRangeBody {
    in_frame: i64,
    out_frame: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubtitlesTranscribeBody {
    project_ref: ProjectReferenceBody,
    #[serde(default)]
    timeline_id: Option<String>,
    #[serde(default)]
    range: Option<SubtitlesRangeBody>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    preset: Option<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    wait_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubtitlesStatusBody {
    job_id: String,
    #[serde(default)]
    wait_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubtitlesExportBody {
    project_ref: ProjectReferenceBody,
    #[serde(default)]
    timeline_id: Option<String>,
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    range: Option<SubtitlesRangeBody>,
    #[serde(default)]
    folder: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubtitlesFrameBody {
    project_ref: ProjectReferenceBody,
    #[serde(default)]
    timeline_id: Option<String>,
    cue: String,
    #[serde(default)]
    active: Option<i64>,
}

// --- refusals -----------------------------------------------------------------

fn project_message(code: &str) -> &'static str {
    match code {
        "invalid_project" => "Project request is invalid",
        "project_not_found" => "Project not found",
        "project_folder_missing" => "The chosen folder does not exist",
        "project_manifest_missing" => "The project folder no longer has its project file",
        "project_incomplete" => "This project was not finished being created.",
        "project_exists" => "Project already exists",
        "project_not_empty" => "Project directory must be empty",
        "project_conflict" => "Project changed since this revision",
        "project_scope_mismatch" => "Project belongs to a different context",
        "project_io_failed" => "Project could not be saved",
        "project_busy" => {
            "Project is busy: another window or Hermes is saving it. Nothing was changed."
        }
        _ => "Project is unavailable",
    }
}

fn project_refusal(code: &str) -> Response {
    let known = matches!(
        code,
        "invalid_project"
            | "project_not_found"
            | "project_folder_missing"
            | "project_manifest_missing"
            | "project_incomplete"
            | "project_exists"
            | "project_not_empty"
            | "project_conflict"
            | "project_scope_mismatch"
            | "project_unavailable"
            | "project_io_failed"
            | "project_busy"
    );
    let code = if known { code } else { "project_unavailable" };
    Json(json!({
        "ok": false,
        "reason_code": code,
        "error": {"code": code, "message": project_message(code)}
    }))
    .into_response()
}

fn refusal(error: &cineo_subtitles::SubtitleRefusal) -> Response {
    Json(json!({
        "ok": false,
        "reason_code": error.reason_code,
        "message": error.message,
        "error": {"code": error.reason_code, "message": error.message}
    }))
    .into_response()
}

fn conflict(revision: u64) -> Response {
    let message = format!("The subtitles are at revision {revision}.");
    Json(json!({
        "ok": false,
        "reason_code": "subtitles_conflict",
        "message": message,
        "revision": revision,
        "error": {"code": "subtitles_conflict", "message": message}
    }))
    .into_response()
}

enum CutFailure {
    Project(String),
    Refusal(cineo_subtitles::SubtitleRefusal),
    Conflict(u64),
}

impl From<cineo_store::project::ProjectError> for CutFailure {
    fn from(error: cineo_store::project::ProjectError) -> Self {
        Self::Project(error.code)
    }
}

impl From<CutFailure> for Response {
    fn from(failure: CutFailure) -> Self {
        match failure {
            CutFailure::Project(code) => project_refusal(&code),
            CutFailure::Refusal(error) => refusal(&error),
            CutFailure::Conflict(revision) => conflict(revision),
        }
    }
}

// --- store --------------------------------------------------------------------

fn parse_document(raw: &[u8]) -> Result<Value, cineo_subtitles::SubtitleRefusal> {
    if raw.starts_with(&[0xef, 0xbb, 0xbf]) {
        return Err(cineo_subtitles::fail(
            "subtitles_document_invalid",
            &format!("{NAME} is not valid JSON; it was left as it is."),
        ));
    }
    let text = std::str::from_utf8(raw).map_err(|_| {
        cineo_subtitles::fail(
            "subtitles_document_invalid",
            &format!("{NAME} is not valid JSON; it was left as it is."),
        )
    })?;
    let value: Value = serde_json::from_str(text).map_err(|_| {
        cineo_subtitles::fail(
            "subtitles_document_invalid",
            &format!("{NAME} is not valid JSON; it was left as it is."),
        )
    })?;
    if let Some(problem) = cineo_subtitles::check_document(&value) {
        return Err(cineo_subtitles::fail(
            "subtitles_document_invalid",
            &format!("{NAME} is damaged ({problem}); it was left as it is."),
        ));
    }
    Ok(value)
}

fn load_document(directory: &Path) -> Result<Value, cineo_subtitles::SubtitleRefusal> {
    let path = directory.join("state").join(NAME);
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(cineo_subtitles::empty())
        }
        Err(_) => {
            return Err(cineo_subtitles::fail(
                "subtitles_document_invalid",
                &format!("{NAME} is not valid JSON; it was left as it is."),
            ))
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(cineo_subtitles::fail(
            "subtitles_document_invalid",
            &format!("{NAME} is not a plain file; it was left as it is."),
        ));
    }
    let raw = std::fs::read(&path).map_err(|_| {
        cineo_subtitles::fail(
            "subtitles_document_invalid",
            &format!("{NAME} is not valid JSON; it was left as it is."),
        )
    })?;
    if raw.len() > MAX_BYTES {
        return Err(cineo_subtitles::fail(
            "subtitles_document_invalid",
            &format!("{NAME} is not valid JSON; it was left as it is."),
        ));
    }
    parse_document(&raw)
}

fn save_document(
    directory: &Path,
    document: &Value,
) -> Result<(), cineo_subtitles::SubtitleRefusal> {
    if let Some(problem) = cineo_subtitles::check_document(document) {
        return Err(cineo_subtitles::fail(
            "subtitles_document_invalid",
            &format!("{NAME} would be invalid ({problem}); nothing was saved."),
        ));
    }
    let data = serde_json::to_vec(document).unwrap_or_default();
    if data.len() > MAX_BYTES {
        return Err(cineo_subtitles::fail(
            "subtitles_too_large",
            &format!("{NAME} would exceed 8 MiB; nothing was saved."),
        ));
    }
    let path = directory.join("state").join(NAME);
    cineo_store::atomic_write(&path, &data, 0o600).map_err(|_| {
        cineo_subtitles::fail("project_io_failed", &format!("{NAME} could not be saved"))
    })?;
    Ok(())
}

static SUBTITLES_LOCK: Mutex<()> = Mutex::new(());

fn lock() -> std::sync::MutexGuard<'static, ()> {
    SUBTITLES_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// --- the cut ------------------------------------------------------------------

fn cut(
    state: &AppState,
    reference: &ProjectReferenceBody,
    timeline_id: Option<&str>,
) -> Result<(PathBuf, Value), CutFailure> {
    if !valid_project_id(&reference.project_id) {
        return Err(CutFailure::Project("project_not_found".to_string()));
    }
    let directory = match reference
        .directory
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        Some(directory) => PathBuf::from(directory),
        None => cineo_store::project::find_recent(&state.layout.home, &reference.project_id)
            .map_err(|error| CutFailure::Project(error.code))?,
    };
    let directory = std::fs::canonicalize(&directory)
        .map_err(|_| CutFailure::Project("project_unavailable".to_string()))?;
    cineo_store::project::read_project(&directory, Some(&reference.project_id))
        .map_err(|error| CutFailure::Project(error.code))?;
    let current = cineo_store::project::read_timeline(
        &state.layout.home,
        &reference.project_id,
        Some(&directory.to_string_lossy()),
    )
    .map_err(|error| CutFailure::Project(error.code))?;
    let timeline_state = if current.get("exists").and_then(Value::as_bool) == Some(true) {
        current.get("state").cloned().unwrap_or(Value::Null)
    } else {
        cineo_timeline::default_state()
    };
    let wanted = timeline_id
        .map(ToString::to_string)
        .or_else(|| {
            timeline_state
                .get("active")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        })
        .unwrap_or_default();
    let timeline = timeline_state
        .get("timelines")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|timeline| timeline.get("id").and_then(Value::as_str) == Some(wanted.as_str()))
        .cloned();
    match timeline {
        Some(timeline) => Ok((directory, timeline)),
        None => Err(CutFailure::Refusal(cineo_subtitles::fail(
            "timeline_not_found",
            &format!("No cut {wanted}."),
        ))),
    }
}

fn timeline_end(timeline: &Value) -> i64 {
    let mut end = 0;
    for track in timeline
        .get("tracks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let kind = track.get("kind").and_then(Value::as_str).unwrap_or("");
        if kind == "music" {
            if let Some(music) = track.get("music").filter(|music| music.is_object()) {
                if let Some(duration) = music.get("duration_frames").and_then(Value::as_i64) {
                    end = end.max(
                        music
                            .get("record_start_frame")
                            .and_then(Value::as_i64)
                            .unwrap_or(0)
                            + duration,
                    );
                }
            }
            continue;
        }
        if kind == "video" && track.get("role").and_then(Value::as_str) == Some("storyline") {
            end = end.max(
                track
                    .get("items")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|item| item.get("duration_frames").and_then(Value::as_i64))
                    .sum::<i64>(),
            );
            continue;
        }
        for item in track
            .get("items")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if item.get("type").and_then(Value::as_str) == Some("clip") {
                let start = item.get("record_start_frame").and_then(Value::as_i64);
                let duration = item.get("duration_frames").and_then(Value::as_i64);
                if let (Some(start), Some(duration)) = (start, duration) {
                    end = end.max(start + duration);
                }
            }
        }
    }
    end
}

fn cut_facts(timeline: &Value) -> (Value, i64, Vec<i64>, Value) {
    let total = timeline_end(timeline);
    let mut cuts = Vec::new();
    let mut at = 0;
    for track in timeline
        .get("tracks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if track.get("kind").and_then(Value::as_str) == Some("video")
            && track.get("role").and_then(Value::as_str) == Some("storyline")
        {
            for item in track
                .get("items")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if at != 0 {
                    cuts.push(at);
                }
                at += item
                    .get("duration_frames")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
            }
        }
    }
    let rate = timeline.get("rate").cloned().unwrap_or(Value::Null);
    let format = timeline.get("format").cloned().unwrap_or(Value::Null);
    let format = json!({
        "width": format.get("width").and_then(Value::as_i64).unwrap_or(1920),
        "height": format.get("height").and_then(Value::as_i64).unwrap_or(1080)
    });
    (rate, total, cuts, format)
}

fn timeline_entry(document: &mut Value, timeline_id: &str, create: bool) -> Value {
    let timelines = document
        .get_mut("timelines")
        .and_then(Value::as_object_mut)
        .expect("document timelines");
    if let Some(entry) = timelines.get(timeline_id) {
        return entry.clone();
    }
    let entry = json!({"track": cineo_subtitles::default_track("classic"), "cues": []});
    if create {
        timelines.insert(timeline_id.to_string(), entry.clone());
    }
    entry
}

fn answer(document: &Value, timeline: &Value, extra: Map<String, Value>) -> Value {
    let (rate, total, cuts, format) = cut_facts(timeline);
    let timeline_id = timeline.get("id").and_then(Value::as_str).unwrap_or("");
    let entry = document
        .get("timelines")
        .and_then(|timelines| timelines.get(timeline_id))
        .cloned()
        .unwrap_or_else(|| json!({"track": cineo_subtitles::default_track("classic"), "cues": []}));
    let public = cineo_subtitles::public(&entry, &rate);
    let mut out = Map::new();
    out.insert("ok".to_string(), Value::Bool(true));
    out.insert("reason_code".to_string(), Value::Null);
    out.insert(
        "revision".to_string(),
        document.get("revision").cloned().unwrap_or(Value::from(0)),
    );
    out.insert(
        "timeline_id".to_string(),
        Value::String(timeline_id.to_string()),
    );
    out.insert("rate".to_string(), rate);
    out.insert("total_frames".to_string(), Value::from(total));
    out.insert("format".to_string(), format);
    out.insert("cuts".to_string(), json!(cuts));
    out.insert("track".to_string(), public["track"].clone());
    out.insert("cues".to_string(), public["cues"].clone());
    out.insert(
        "states".to_string(),
        Value::Array(cineo_subtitles::states(&entry)),
    );
    for (key, value) in extra {
        out.insert(key, value);
    }
    Value::Object(out)
}

// --- routes: read / apply -----------------------------------------------------

pub async fn read(
    State(state): State<Arc<AppState>>,
    Json(body): Json<SubtitlesReadBody>,
) -> Response {
    if !valid_project_id(&body.project_ref.project_id)
        || body
            .timeline_id
            .as_deref()
            .is_some_and(|value| value.is_empty() || value.len() > 120)
    {
        return crate::json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The subtitles request is invalid",
        );
    }
    match read_sync(&state, &body) {
        Ok(value) => Json(value).into_response(),
        Err(failure) => failure.into(),
    }
}

fn read_sync(state: &AppState, body: &SubtitlesReadBody) -> Result<Value, CutFailure> {
    let (directory, timeline) = cut(state, &body.project_ref, body.timeline_id.as_deref())?;
    let _guard = lock();
    let document = load_document(&directory).map_err(CutFailure::Refusal)?;
    Ok(answer(&document, &timeline, Map::new()))
}

pub async fn apply(
    State(state): State<Arc<AppState>>,
    Json(body): Json<SubtitlesApplyBody>,
) -> Response {
    if !valid_project_id(&body.project_ref.project_id)
        || body.ops.is_empty()
        || body.ops.len() > 200
    {
        return crate::json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The subtitles request is invalid",
        );
    }
    match apply_sync(&state, &body) {
        Ok(value) => Json(value).into_response(),
        Err(failure) => failure.into(),
    }
}

fn apply_sync(state: &AppState, body: &SubtitlesApplyBody) -> Result<Value, CutFailure> {
    let (directory, timeline) = cut(state, &body.project_ref, body.timeline_id.as_deref())?;
    let (rate, total, cuts, _format) = cut_facts(&timeline);
    let _guard = lock();
    let mut document = load_document(&directory).map_err(CutFailure::Refusal)?;
    let revision = document
        .get("revision")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if revision != body.expected_revision {
        return Err(CutFailure::Conflict(revision));
    }
    let timeline_id = timeline
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let entry = timeline_entry(&mut document, &timeline_id, false);
    let (entry, results) =
        cineo_subtitles::apply_ops(&entry, &body.ops, "artist", &rate, &cuts, Some(total))
            .map_err(CutFailure::Refusal)?;
    document["timelines"][&timeline_id] = entry;
    document["revision"] = Value::from(revision + 1);
    save_document(&directory, &document).map_err(CutFailure::Refusal)?;
    let mut extra = Map::new();
    extra.insert("results".to_string(), Value::Array(results));
    Ok(answer(&document, &timeline, extra))
}

// --- routes: export -----------------------------------------------------------

fn safe_name(text: &str, fallback: &str) -> String {
    let mut cleaned = String::new();
    let mut last_dash = false;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            cleaned.push(ch);
            last_dash = ch == '-';
        } else if !last_dash {
            cleaned.push('-');
            last_dash = true;
        }
    }
    let cleaned = cleaned.trim_matches(|ch| matches!(ch, '-' | '.' | '_'));
    let cleaned: String = cleaned.chars().take(60).collect();
    if cleaned.is_empty() {
        fallback.to_string()
    } else {
        cleaned
    }
}

fn state_output(directory: &Path) -> Option<String> {
    let path = directory.join("state").join("shoot.json");
    let text = std::fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value
        .get("state")
        .and_then(|state| state.get("outputFolder"))
        .and_then(Value::as_str)
        .filter(|folder| !folder.trim().is_empty())
        .map(ToString::to_string)
}

fn output_folder(directory: &Path) -> Result<PathBuf, CutFailure> {
    let manifest = std::fs::read_to_string(directory.join("project.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .ok_or_else(|| CutFailure::Project("project_invalid".to_string()))?;
    let (folder, default) = cineo_store::project::output_folder(
        &manifest,
        directory,
        state_output(directory).as_deref(),
    );
    let roots = cineo_store::project::approved_roots(
        directory,
        manifest
            .get("project_id")
            .and_then(Value::as_str)
            .unwrap_or(""),
    )
    .map_err(|error| CutFailure::Project(error.code))?;
    let allowed = default
        || roots.iter().any(|root| {
            cineo_store::roots::canonical(root)
                .map(|root| folder == root || folder.starts_with(&root))
                .unwrap_or(false)
        })
        || folder.starts_with(directory);
    if !allowed {
        return Err(CutFailure::Refusal(cineo_subtitles::fail(
            "output_folder_not_approved",
            "The output folder in Project settings is outside this project and its approved folders, and it was not chosen on this computer.",
        )));
    }
    if default && !folder.exists() {
        std::fs::create_dir_all(&folder)
            .map_err(|_| CutFailure::Project("project_io_failed".to_string()))?;
    }
    Ok(folder)
}

fn resolve_approved_folder(folder: &str, roots: &[String]) -> Result<PathBuf, ()> {
    let Some(path) = cineo_store::roots::canonical(folder) else {
        return Err(());
    };
    if roots.iter().any(|root| {
        cineo_store::roots::canonical(root)
            .map(|root| path == root || path.starts_with(&root))
            .unwrap_or(false)
    }) {
        Ok(path)
    } else {
        Err(())
    }
}

fn relative_or_name(target: &Path, project_dir: &Path) -> String {
    match target.strip_prefix(project_dir) {
        Ok(relative) => relative.to_string_lossy().replace('\\', "/"),
        Err(_) => target
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default(),
    }
}

fn entry_for_export(
    state: &AppState,
    body: &SubtitlesExportBody,
) -> Result<(PathBuf, Value, Value, Value), CutFailure> {
    let (directory, timeline) = cut(state, &body.project_ref, body.timeline_id.as_deref())?;
    let _guard = lock();
    let document = load_document(&directory).map_err(CutFailure::Refusal)?;
    let timeline_id = timeline.get("id").and_then(Value::as_str).unwrap_or("");
    let mut entry = document
        .get("timelines")
        .and_then(|timelines| timelines.get(timeline_id))
        .cloned()
        .unwrap_or_else(|| json!({"track": cineo_subtitles::default_track("classic"), "cues": []}));
    if let Some(range) = &body.range {
        entry = cineo_subtitles::crop(&entry, range.in_frame, range.out_frame);
    }
    Ok((directory, timeline, entry, document))
}

pub async fn export(
    State(state): State<Arc<AppState>>,
    Json(body): Json<SubtitlesExportBody>,
) -> Response {
    if !valid_project_id(&body.project_ref.project_id)
        || body
            .format
            .as_deref()
            .is_some_and(|format| !matches!(format, "srt" | "vtt"))
        || body
            .name
            .as_deref()
            .is_some_and(|name| name.is_empty() || name.len() > 60)
        || body
            .folder
            .as_deref()
            .is_some_and(|folder| folder.is_empty() || folder.len() > 2000)
    {
        return crate::json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The subtitles request is invalid",
        );
    }
    match export_sync(&state, &body) {
        Ok(value) => Json(value).into_response(),
        Err(failure) => failure.into(),
    }
}

fn export_sync(state: &AppState, body: &SubtitlesExportBody) -> Result<Value, CutFailure> {
    let (directory, timeline, entry, document) = entry_for_export(state, body)?;
    let cues = entry
        .get("cues")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if cues.is_empty() {
        return Err(CutFailure::Refusal(cineo_subtitles::fail(
            "no_subtitles",
            "The cut has no subtitles in the range.",
        )));
    }
    let rate = timeline.get("rate").cloned().unwrap_or(Value::Null);
    let format = body.format.as_deref().unwrap_or("srt");
    let rules = entry
        .get("track")
        .and_then(|track| track.get("rules"))
        .cloned()
        .unwrap_or(Value::Null);
    let style = entry
        .get("track")
        .and_then(|track| track.get("style"))
        .cloned();
    let text = if format == "srt" {
        cineo_subtitles::srt(&cues, &rate, &rules, style.as_ref())
    } else {
        cineo_subtitles::vtt(&cues, &rate, &rules, style.as_ref())
    };
    let project_dir = std::fs::canonicalize(&directory)
        .map_err(|_| CutFailure::Project("project_unavailable".to_string()))?;
    let mut root = output_folder(&directory)?;
    if let Some(folder) = body.folder.as_deref() {
        let manifest_roots =
            cineo_store::project::approved_roots(&directory, &body.project_ref.project_id)
                .map_err(|error| CutFailure::Project(error.code))?;
        let mut roots = manifest_roots;
        roots.push(project_dir.to_string_lossy().to_string());
        root = resolve_approved_folder(folder, &roots).map_err(|_| {
            CutFailure::Refusal(cineo_subtitles::fail(
                "folder_outside_roots",
                "The folder is outside the project's approved folders.",
            ))
        })?;
    }
    let base = safe_name(
        body.name
            .as_deref()
            .or_else(|| timeline.get("name").and_then(Value::as_str))
            .unwrap_or("subtitles"),
        "subtitles",
    );
    let mut target = root.join(format!("{base}.{format}"));
    let mut number = 2;
    while target.exists() {
        target = root.join(format!("{base}-{number}.{format}"));
        number += 1;
    }
    std::fs::write(&target, text.as_bytes()).map_err(|_| {
        CutFailure::Refusal(cineo_subtitles::fail(
            "export_failed",
            "The file could not be written.",
        ))
    })?;
    let shown = relative_or_name(
        &std::fs::canonicalize(&target).unwrap_or_else(|_| target.clone()),
        &project_dir,
    );
    Ok(json!({
        "ok": true,
        "reason_code": null,
        "file": shown,
        "format": format,
        "cues": cues.len(),
        "revision": document.get("revision").cloned().unwrap_or(Value::from(0)),
        "text": text
    }))
}

// --- routes: frame (the viewer's picture of one cue) ---------------------------

pub async fn frame(
    State(state): State<Arc<AppState>>,
    Json(body): Json<SubtitlesFrameBody>,
) -> Response {
    let valid_cue = body
        .cue
        .strip_prefix("st-")
        .is_some_and(|rest| rest.len() == 8 && rest.bytes().all(|byte| byte.is_ascii_hexdigit()));
    if !valid_project_id(&body.project_ref.project_id)
        || !valid_cue
        || body
            .active
            .is_some_and(|active| !(0..=500).contains(&active))
    {
        return crate::json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The subtitles request is invalid",
        );
    }
    match frame_sync(&state, &body) {
        Ok(value) => Json(value).into_response(),
        Err(failure) => failure.into(),
    }
}

fn frame_sync(state: &AppState, body: &SubtitlesFrameBody) -> Result<Value, CutFailure> {
    let export = SubtitlesExportBody {
        project_ref: ProjectReferenceBody {
            project_id: body.project_ref.project_id.clone(),
            directory: body.project_ref.directory.clone(),
        },
        timeline_id: body.timeline_id.clone(),
        format: None,
        range: None,
        folder: None,
        name: None,
    };
    let (_directory, timeline, entry, document) = entry_for_export(state, &export)?;
    let cue = entry
        .get("cues")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|cue| cue.get("id").and_then(Value::as_str) == Some(body.cue.as_str()))
        .cloned();
    let Some(cue) = cue else {
        return Err(CutFailure::Refusal(cineo_subtitles::fail(
            "cue_unknown",
            &format!("No cue {}.", body.cue),
        )));
    };
    let (_rate, _total, _cuts, format) = cut_facts(&timeline);
    let width = format.get("width").and_then(Value::as_u64).unwrap_or(1920) as u32;
    let height = format.get("height").and_then(Value::as_u64).unwrap_or(1080) as u32;
    let track = entry.get("track").cloned().unwrap_or(Value::Null);
    let key = raster::state_key(&track, &cue, body.active, width, height);
    let png = raster::png(&track, &cue, body.active, width, height);
    Ok(json!({
        "ok": true,
        "reason_code": null,
        "key": key,
        "width": width,
        "height": height,
        "png_base64": base64::engine::general_purpose::STANDARD.encode(png),
        "revision": document.get("revision").cloned().unwrap_or(Value::from(0))
    }))
}

// --- transcription jobs -------------------------------------------------------

#[derive(Clone)]
struct JobSnapshot {
    job_id: String,
    state: String,
    progress: f64,
    stage: String,
    result: Value,
    error: Value,
}

struct Job {
    snapshot: Mutex<JobSnapshot>,
    done: Condvar,
}

fn jobs() -> &'static Mutex<HashMap<String, Arc<Job>>> {
    static JOBS: OnceLock<Mutex<HashMap<String, Arc<Job>>>> = OnceLock::new();
    JOBS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn job_public(job: &JobSnapshot) -> Value {
    json!({
        "job_id": job.job_id,
        "state": job.state,
        "progress": job.progress,
        "stage": job.stage,
        "result": job.result,
        "error": job.error
    })
}

fn job_answer(job: &JobSnapshot) -> Value {
    let mut out = Map::new();
    out.insert("ok".to_string(), Value::Bool(job.state != "failed"));
    out.insert(
        "reason_code".to_string(),
        if job.state == "failed" {
            job.error.get("code").cloned().unwrap_or(Value::Null)
        } else {
            Value::Null
        },
    );
    if let Some(public) = job_public(job).as_object() {
        for (key, value) in public {
            out.insert(key.clone(), value.clone());
        }
    }
    Value::Object(out)
}

fn wait_for(job: &Arc<Job>, wait_ms: u64) -> JobSnapshot {
    let deadline = Instant::now() + Duration::from_millis(wait_ms.min(WAIT_MS_MAX));
    let mut snapshot = job.snapshot.lock().expect("job lock").clone();
    while snapshot.state == "running" && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
        snapshot = job.snapshot.lock().expect("job lock").clone();
    }
    snapshot
}

pub async fn transcribe(
    State(state): State<Arc<AppState>>,
    Json(body): Json<SubtitlesTranscribeBody>,
) -> Response {
    if !valid_project_id(&body.project_ref.project_id)
        || body.language.as_deref().is_some_and(|language| {
            language.len() != 2 || !language.bytes().all(|byte| byte.is_ascii_lowercase())
        })
        || body
            .preset
            .as_deref()
            .is_some_and(|preset| !matches!(preset, "classic" | "social"))
        || body
            .source
            .as_deref()
            .is_some_and(|source| !matches!(source, "dialogue" | "all"))
        || body.wait_ms.is_some_and(|wait| wait > WAIT_MS_MAX)
        || body
            .range
            .as_ref()
            .is_some_and(|range| range.in_frame < 0 || range.out_frame < 1)
    {
        return crate::json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The subtitles request is invalid",
        );
    }
    // The cut must exist before a job is registered (the Python route checks it
    // synchronously and answers the refusal, not a job envelope).
    if let Err(failure) = cut(&state, &body.project_ref, body.timeline_id.as_deref()) {
        return failure.into();
    }
    let job_id = format!("subtx_{}", hex::encode(random_bytes(16)));
    let job = Arc::new(Job {
        snapshot: Mutex::new(JobSnapshot {
            job_id: job_id.clone(),
            state: "running".to_string(),
            progress: 0.0,
            stage: "start".to_string(),
            result: Value::Null,
            error: Value::Null,
        }),
        done: Condvar::new(),
    });
    jobs()
        .lock()
        .expect("jobs lock")
        .insert(job_id.clone(), job.clone());
    let state_for_job = state.clone();
    let body_for_job = body.clone();
    let job_for_thread = job.clone();
    std::thread::spawn(move || {
        let result = transcribe_work(&state_for_job, &body_for_job, &job_for_thread);
        let mut snapshot = job_for_thread.snapshot.lock().expect("job lock");
        match result {
            Ok(value) => {
                snapshot.state = "done".to_string();
                snapshot.progress = 1.0;
                snapshot.stage = "done".to_string();
                snapshot.result = value;
            }
            Err(failure) => {
                let (code, message) = match failure {
                    CutFailure::Project(code) => (code, "The transcription failed.".to_string()),
                    CutFailure::Refusal(error) => (error.reason_code, error.message),
                    CutFailure::Conflict(_) => (
                        "subtitles_conflict".to_string(),
                        "The transcription failed.".to_string(),
                    ),
                };
                snapshot.state = "failed".to_string();
                snapshot.error = json!({"code": code, "message": message});
            }
        }
        job_for_thread.done.notify_all();
    });
    let wait = body.wait_ms.unwrap_or(0);
    let snapshot = if wait > 0 {
        wait_for(&job, wait)
    } else {
        job.snapshot.lock().expect("job lock").clone()
    };
    Json(job_answer(&snapshot)).into_response()
}

pub async fn transcribe_status(
    State(_state): State<Arc<AppState>>,
    Json(body): Json<SubtitlesStatusBody>,
) -> Response {
    let valid_job = body
        .job_id
        .strip_prefix("subtx_")
        .is_some_and(|rest| rest.len() == 32 && rest.bytes().all(|byte| byte.is_ascii_hexdigit()));
    if !valid_job || body.wait_ms.is_some_and(|wait| wait > WAIT_MS_MAX) {
        return crate::json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The subtitles request is invalid",
        );
    }
    let job = jobs().lock().expect("jobs lock").get(&body.job_id).cloned();
    let Some(job) = job else {
        return Json(json!({
            "ok": false,
            "reason_code": "job_unknown",
            "message": "No such transcription in this process.",
            "error": {"code": "job_unknown", "message": "No such transcription in this process."}
        }))
        .into_response();
    };
    let snapshot = if body.wait_ms.unwrap_or(0) > 0 {
        wait_for(&job, body.wait_ms.unwrap_or(0))
    } else {
        job.snapshot.lock().expect("job lock").clone()
    };
    Json(job_answer(&snapshot)).into_response()
}

fn random_bytes(count: usize) -> Vec<u8> {
    use rand::RngCore;
    let mut buffer = vec![0_u8; count];
    rand::rng().fill_bytes(&mut buffer);
    buffer
}

// --- transcription work -------------------------------------------------------

fn subtitles_asr_cache(state: &AppState) -> Option<PathBuf> {
    cineo_store::roots::state_root(&state.layout.home, "subtitles-asr")
        .ok()
        .map(|root| root.join("subtitles-asr"))
}

fn resolve_source(
    state: &AppState,
    project_id: &str,
    directory: &Path,
    reference: &str,
) -> Result<PathBuf, String> {
    if let Some(body) = reference.strip_prefix("file:") {
        if body.len() != 64 || !body.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("unknown_ref".to_string());
        }
        let index = cineo_store::roots::state_root(&state.layout.home, "timeline-footage")
            .map_err(|_| "ledger_unavailable".to_string())?
            .join("timeline-footage")
            .join(format!("{project_id}.json"));
        let text = std::fs::read_to_string(&index).map_err(|_| "not_found".to_string())?;
        let value: Value = serde_json::from_str(&text).map_err(|_| "not_found".to_string())?;
        let entry = value
            .get("files")
            .and_then(|files| files.get(body))
            .ok_or_else(|| "not_found".to_string())?;
        let path = entry
            .get("path")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .ok_or_else(|| "not_found".to_string())?;
        let roots = cineo_store::project::approved_roots(directory, project_id)
            .map_err(|_| "ledger_unavailable".to_string())?;
        let inside = roots.iter().any(|root| {
            cineo_store::roots::canonical(root)
                .map(|root| path == root || path.starts_with(&root))
                .unwrap_or(false)
        });
        if !inside {
            return Err("outside_roots".to_string());
        }
        let metadata = std::fs::metadata(&path).map_err(|_| "file_missing".to_string())?;
        if !metadata.is_file() {
            return Err("file_missing".to_string());
        }
        let size = entry.get("size").and_then(Value::as_u64);
        let mtime = entry.get("mtime_ns").and_then(Value::as_u64);
        let mtime_now = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos() as u64);
        if (size != Some(metadata.len()) || mtime != mtime_now)
            && (size != Some(metadata.len()) || sha256_file(&path) != body)
        {
            return Err("changed".to_string());
        }
        return Ok(path);
    }
    if reference.starts_with("studio:") {
        return cineo_generation::published_take_path(&state.layout.home, project_id, reference)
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
        return Ok(picture.path);
    }
    Err("unknown_ref".to_string())
}

fn sha256_file(path: &Path) -> String {
    let mut digest = Sha256::new();
    if let Ok(mut file) = std::fs::File::open(path) {
        let _ = std::io::copy(&mut file, &mut digest);
    }
    hex::encode(digest.finalize())
}

fn words_of(state: &AppState, path: &Path) -> Option<Value> {
    let cache = subtitles_asr_cache(state)?;
    let sha = sha256_file(path);
    let target = cache.join(format!("{sha}.json"));
    let cached = std::fs::read_to_string(&target)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .filter(|value| value.get("words").is_some_and(Value::is_array));
    if let Some(cached) = cached {
        return Some(cached);
    }
    // No local recognizer is embedded: the deterministic path reads words the
    // product's Words engine already wrote under this content hash.
    None
}

fn record_words(words: &[Value], source: &Map<String, Value>, rate: &Value) -> Vec<Value> {
    let source_rate = source.get("source_rate").cloned().unwrap_or(Value::Null);
    let source_num = source_rate
        .get("num")
        .and_then(Value::as_f64)
        .unwrap_or(1.0);
    let source_den = source_rate
        .get("den")
        .and_then(Value::as_f64)
        .unwrap_or(1.0);
    let time_num = rate.get("num").and_then(Value::as_f64).unwrap_or(1.0);
    let time_den = rate.get("den").and_then(Value::as_f64).unwrap_or(1.0);
    let record_start = source
        .get("record_start")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let source_in = source.get("source_in").and_then(Value::as_i64).unwrap_or(0);
    let duration = source.get("duration").and_then(Value::as_i64).unwrap_or(0);
    let head = source_in as f64 * source_den / source_num;
    let tail = head + duration as f64 * time_den / time_num;
    let mut out = Vec::new();
    for word in words {
        let start = word.get("start").and_then(Value::as_f64).unwrap_or(0.0);
        let end = word.get("end").and_then(Value::as_f64).unwrap_or(0.0);
        let mid = (start + end) / 2.0;
        if !(head <= mid && mid < tail) {
            continue;
        }
        let start_frame =
            record_start + ((start.max(head) - head) * time_num / time_den + 0.5).floor() as i64;
        let end_frame =
            record_start + ((end.min(tail) - head) * time_num / time_den + 0.5).floor() as i64;
        let text = word.get("w").and_then(Value::as_str).unwrap_or("").trim();
        if text.is_empty() {
            continue;
        }
        out.push(json!({
            "w": text,
            "start": start_frame,
            "end": end_frame.max(start_frame + 1)
        }));
    }
    out
}

fn dedupe(words: &mut Vec<Value>) {
    words.sort_by_key(|word| {
        (
            word.get("start").and_then(Value::as_i64).unwrap_or(0),
            word.get("end").and_then(Value::as_i64).unwrap_or(0),
        )
    });
    let mut out: Vec<Value> = Vec::new();
    for word in words.drain(..) {
        if let Some(last) = out.last() {
            let start = word.get("start").and_then(Value::as_i64).unwrap_or(0);
            let end = word.get("end").and_then(Value::as_i64).unwrap_or(0);
            let last_end = last.get("end").and_then(Value::as_i64).unwrap_or(0);
            if start < last_end && (end.min(last_end) - start) * 2 >= (end - start) {
                continue;
            }
        }
        out.push(word);
    }
    *words = out;
}

fn sources(timeline: &Value, source: &str) -> Vec<Map<String, Value>> {
    let roles: &[&str] = if source == "dialogue" {
        &["dialogue"]
    } else {
        &["dialogue", "music", "effects"]
    };
    let mut out = Vec::new();
    for track in timeline
        .get("tracks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let kind = track.get("kind").and_then(Value::as_str).unwrap_or("");
        let role = track.get("role").and_then(Value::as_str).unwrap_or("");
        if kind == "audio"
            && roles.contains(&role)
            && track.get("mute").and_then(Value::as_bool) != Some(true)
        {
            for item in track
                .get("items")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if item.get("enabled").and_then(Value::as_bool) == Some(false) {
                    continue;
                }
                let Some(source) = item.get("source") else {
                    continue;
                };
                out.push(map_of(json!({
                    "ref": source.get("ref").cloned().unwrap_or(Value::Null),
                    "record_start": item.get("record_start_frame").cloned().unwrap_or(Value::Null),
                    "duration": item.get("duration_frames").cloned().unwrap_or(Value::Null),
                    "source_in": item.get("source_in_frame").cloned().unwrap_or(Value::Null),
                    "source_rate": item.get("source_rate").cloned().unwrap_or(Value::Null),
                    "kind": "sound"
                })));
            }
        }
        if kind == "video" && track.get("enabled").and_then(Value::as_bool) != Some(false) {
            let storyline = role == "storyline";
            let mut at = 0_i64;
            for item in track
                .get("items")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let start = if storyline {
                    at
                } else {
                    item.get("record_start_frame")
                        .and_then(Value::as_i64)
                        .unwrap_or(0)
                };
                at += item
                    .get("duration_frames")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let media = item.get("media_info").cloned().unwrap_or(Value::Null);
                if item.get("type").and_then(Value::as_str) == Some("clip")
                    && item.get("enabled").and_then(Value::as_bool) != Some(false)
                    && item.get("audio").and_then(Value::as_str) == Some("on")
                    && item.get("retime").is_none_or(Value::is_null)
                    && media.get("has_audio").and_then(Value::as_bool) == Some(true)
                    && media.get("frames").is_some_and(|value| !value.is_null())
                {
                    let Some(source) = item.get("source") else {
                        continue;
                    };
                    out.push(map_of(json!({
                        "ref": source.get("ref").cloned().unwrap_or(Value::Null),
                        "record_start": start,
                        "duration": item.get("duration_frames").cloned().unwrap_or(Value::Null),
                        "source_in": item.get("source_in_frame").cloned().unwrap_or(Value::Null),
                        "source_rate": item.get("source_rate").cloned().unwrap_or(Value::Null),
                        "kind": "picture"
                    })));
                }
            }
        }
    }
    out
}

fn map_of(value: Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

fn transcribe_work(
    state: &AppState,
    body: &SubtitlesTranscribeBody,
    job: &Arc<Job>,
) -> Result<Value, CutFailure> {
    let (directory, timeline) = cut(state, &body.project_ref, body.timeline_id.as_deref())?;
    let (rate, total, cuts, _format) = cut_facts(&timeline);
    let lo = body.range.as_ref().map(|range| range.in_frame).unwrap_or(0);
    let hi = body
        .range
        .as_ref()
        .map(|range| range.out_frame)
        .unwrap_or(total);
    if hi <= lo {
        return Err(CutFailure::Refusal(cineo_subtitles::fail(
            "invalid_range",
            "The range needs in < out.",
        )));
    }
    let source = body.source.as_deref().unwrap_or("dialogue");
    let sources: Vec<Map<String, Value>> = sources(&timeline, source)
        .into_iter()
        .filter(|source| {
            let start = source
                .get("record_start")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let duration = source.get("duration").and_then(Value::as_i64).unwrap_or(0);
            start < hi && start + duration > lo
        })
        .collect();
    if sources.is_empty() {
        return Err(CutFailure::Refusal(cineo_subtitles::fail(
            "no_dialogue",
            if source == "dialogue" {
                "No audible dialogue in the range."
            } else {
                "No audible sound in the range."
            },
        )));
    }
    let mut all_words: Vec<Value> = Vec::new();
    let mut files: HashMap<PathBuf, Value> = HashMap::new();
    let mut language: Option<String> = None;
    for (index, source) in sources.iter().enumerate() {
        {
            let mut snapshot = job.snapshot.lock().expect("job lock");
            snapshot.progress = index as f64 / sources.len().max(1) as f64;
            snapshot.stage = "transcribe".to_string();
        }
        let reference = source.get("ref").and_then(Value::as_str).unwrap_or("");
        let path = resolve_source(state, &body.project_ref.project_id, &directory, reference)
            .map_err(|reason| {
                CutFailure::Refusal(cineo_subtitles::fail(
                    "source_offline",
                    &format!("{reference} is offline ({reason})."),
                ))
            })?;
        let found = match files.get(&path) {
            Some(found) => found.clone(),
            None => {
                let found = words_of(state, &path).ok_or_else(|| {
                    CutFailure::Refusal(cineo_subtitles::fail(
                        "asr_unavailable",
                        "The local speech recognizer (faster-whisper large-v3) is not installed.",
                    ))
                })?;
                files.insert(path.clone(), found.clone());
                if language.is_none() {
                    language = found
                        .get("language")
                        .and_then(Value::as_str)
                        .map(ToString::to_string);
                }
                found
            }
        };
        let words = found
            .get("words")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        all_words.extend(record_words(&words, source, &rate));
    }
    dedupe(&mut all_words);
    let words: Vec<Value> = all_words
        .into_iter()
        .filter(|word| {
            let start = word.get("start").and_then(Value::as_i64).unwrap_or(0);
            lo <= start && start < hi
        })
        .collect();
    {
        let mut snapshot = job.snapshot.lock().expect("job lock");
        snapshot.progress = 0.95;
        snapshot.stage = "split".to_string();
    }
    let _guard = lock();
    let mut document = load_document(&directory).map_err(CutFailure::Refusal)?;
    let timeline_id = timeline.get("id").and_then(Value::as_str).unwrap_or("");
    let fresh_track = document
        .get("timelines")
        .and_then(|timelines| timelines.get(timeline_id))
        .is_none();
    let mut entry = timeline_entry(&mut document, timeline_id, true);
    if fresh_track {
        if let Some(preset) = body.preset.as_deref() {
            entry["track"] = cineo_subtitles::default_track(preset);
        }
    }
    let rules = entry
        .get("track")
        .and_then(|track| track.get("rules"))
        .cloned()
        .unwrap_or(Value::Null);
    let taken: Vec<String> = entry
        .get("cues")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|cue| cue.get("id").and_then(Value::as_str))
        .map(ToString::to_string)
        .collect();
    let new =
        cineo_subtitles::build_cues(&words, &rate, &rules, &cuts, Some(total.min(hi)), &taken);
    let existing = entry
        .get("cues")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let (merged, counts) = cineo_subtitles::merge_transcription(&existing, &new, lo, hi);
    entry["cues"] = Value::Array(merged);
    let cue_count = entry
        .get("cues")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    document["revision"] = Value::from(
        document
            .get("revision")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            + 1,
    );
    document["timelines"][timeline_id] = entry.clone();
    save_document(&directory, &document).map_err(CutFailure::Refusal)?;
    let mut result = json!({
        "revision": document.get("revision").cloned().unwrap_or(Value::from(0)),
        "timeline_id": timeline_id,
        "range": {"in_frame": lo, "out_frame": hi},
        "words": words.len(),
        "language": language,
        "cues": cue_count,
        "by": "artist"
    });
    if let Some(counts) = counts.as_object() {
        for (key, value) in counts {
            result[key] = value.clone();
        }
    }
    Ok(result)
}

// --- raster -------------------------------------------------------------------

mod raster {
    use super::*;

    pub const RASTER_VERSION: &str = "w23-subs/1";

    fn font_file(name: &str) -> Option<String> {
        static CACHE: OnceLock<Mutex<HashMap<String, Option<String>>>> = OnceLock::new();
        let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Some(found) = cache.lock().expect("font cache").get(name) {
            return found.clone();
        }
        let candidates: &[&str] = match name {
            "sans" => &[
                "arial.ttf",
                "Arial.ttf",
                "Helvetica.ttc",
                "DejaVuSans.ttf",
                "LiberationSans-Regular.ttf",
            ],
            "sans_bold" => &[
                "arialbd.ttf",
                "Arial Bold.ttf",
                "HelveticaNeue.ttc",
                "DejaVuSans-Bold.ttf",
                "LiberationSans-Bold.ttf",
            ],
            "serif" => &[
                "georgia.ttf",
                "Georgia.ttf",
                "DejaVuSerif.ttf",
                "LiberationSerif-Regular.ttf",
            ],
            "mono" => &[
                "consola.ttf",
                "Menlo.ttc",
                "DejaVuSansMono.ttf",
                "LiberationMono-Regular.ttf",
            ],
            _ => &[],
        };
        let mut dirs: Vec<PathBuf> = Vec::new();
        if let Some(windir) = std::env::var_os("WINDIR") {
            dirs.push(PathBuf::from(windir).join("Fonts"));
        }
        dirs.push(PathBuf::from("/System/Library/Fonts"));
        dirs.push(PathBuf::from("/System/Library/Fonts/Supplemental"));
        dirs.push(PathBuf::from("/Library/Fonts"));
        dirs.push(PathBuf::from("/usr/share/fonts/truetype/dejavu"));
        dirs.push(PathBuf::from("/usr/share/fonts/truetype/liberation"));
        dirs.push(PathBuf::from("/usr/share/fonts"));
        let mut found = None;
        'outer: for candidate in candidates {
            for directory in &dirs {
                let path = directory.join(candidate);
                if path.is_file() {
                    found = Some(path.to_string_lossy().to_string());
                    break 'outer;
                }
            }
        }
        cache
            .lock()
            .expect("font cache")
            .insert(name.to_string(), found.clone());
        found
    }

    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                let mut out = Map::new();
                for key in keys {
                    out.insert(key.clone(), sorted(&map[key]));
                }
                Value::Object(out)
            }
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }

    pub fn state_key(
        track: &Value,
        cue: &Value,
        active: Option<i64>,
        width: u32,
        height: u32,
    ) -> String {
        let style = track.get("style").cloned().unwrap_or(Value::Null);
        let rules = track.get("rules").cloned().unwrap_or(Value::Null);
        let font = font_file(style.get("font").and_then(Value::as_str).unwrap_or("sans"));
        let payload = json!([
            RASTER_VERSION,
            width,
            height,
            style,
            rules,
            cue.get("text").cloned().unwrap_or(Value::Null),
            active,
            font
        ]);
        let bytes = serde_json::to_vec(&sorted(&payload)).unwrap_or_default();
        hex::encode(Sha256::digest(&bytes))[..32].to_string()
    }

    fn rgba(color: &str, alpha: f64) -> Rgba<u8> {
        let value = |start: usize| {
            u8::from_str_radix(color.get(start..start + 2).unwrap_or("00"), 16).unwrap_or(0)
        };
        Rgba([
            value(1),
            value(3),
            value(5),
            (255.0 * alpha).round().clamp(0.0, 255.0) as u8,
        ])
    }

    fn blend(image: &mut RgbaImage, x: i32, y: i32, color: Rgba<u8>, coverage: f32) {
        if x < 0 || y < 0 || x >= image.width() as i32 || y >= image.height() as i32 {
            return;
        }
        let alpha = (color.0[3] as f32 / 255.0) * coverage.clamp(0.0, 1.0);
        if alpha <= 0.0 {
            return;
        }
        let pixel = image.get_pixel_mut(x as u32, y as u32);
        let out_a = alpha + (pixel.0[3] as f32 / 255.0) * (1.0 - alpha);
        if out_a <= 0.0 {
            *pixel = Rgba([0, 0, 0, 0]);
            return;
        }
        for channel in 0..3 {
            pixel.0[channel] = (((color.0[channel] as f32 * alpha)
                + (pixel.0[channel] as f32 * (pixel.0[3] as f32 / 255.0) * (1.0 - alpha)))
                / out_a)
                .round()
                .clamp(0.0, 255.0) as u8;
        }
        pixel.0[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text(
        image: &mut RgbaImage,
        font: &FontVec,
        text: &str,
        x: f32,
        baseline: f32,
        size: f32,
        color: Rgba<u8>,
        stroke: u8,
        stroke_color: Rgba<u8>,
    ) {
        let scaled = font.as_scaled(PxScale::from(size));
        let mut caret = x;
        if stroke > 0 {
            for offset_x in -1..=1 {
                for offset_y in -1..=1 {
                    if offset_x == 0 && offset_y == 0 {
                        continue;
                    }
                    let mut caret = caret;
                    for ch in text.chars() {
                        let glyph_id = font.glyph_id(ch);
                        let glyph: Glyph = glyph_id.with_scale_and_position(
                            PxScale::from(size),
                            ab_glyph::point(
                                caret + offset_x as f32 * stroke as f32,
                                baseline + offset_y as f32 * stroke as f32,
                            ),
                        );
                        if let Some(outline) = font.outline_glyph(glyph) {
                            let bounds = outline.px_bounds();
                            outline.draw(|gx, gy, coverage| {
                                blend(
                                    image,
                                    bounds.min.x as i32 + gx as i32,
                                    bounds.min.y as i32 + gy as i32,
                                    stroke_color,
                                    coverage,
                                );
                            });
                        }
                        caret += scaled.h_advance(glyph_id);
                    }
                }
            }
        }
        for ch in text.chars() {
            let glyph_id = font.glyph_id(ch);
            let glyph: Glyph = glyph_id
                .with_scale_and_position(PxScale::from(size), ab_glyph::point(caret, baseline));
            if let Some(outline) = font.outline_glyph(glyph) {
                let bounds = outline.px_bounds();
                outline.draw(|gx, gy, coverage| {
                    blend(
                        image,
                        bounds.min.x as i32 + gx as i32,
                        bounds.min.y as i32 + gy as i32,
                        color,
                        coverage,
                    );
                });
            }
            caret += scaled.h_advance(glyph_id);
        }
    }

    fn font_bytes(name: &str) -> Option<Vec<u8>> {
        let path = font_file(name)?;
        std::fs::read(path).ok()
    }

    fn round_half_even(value: f64) -> f64 {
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

    pub fn render(
        track: &Value,
        cue: &Value,
        active: Option<i64>,
        width: u32,
        height: u32,
    ) -> RgbaImage {
        let style = track.get("style").cloned().unwrap_or(Value::Null);
        let rules = track.get("rules").cloned().unwrap_or(Value::Null);
        let text = cue.get("text").and_then(Value::as_str).unwrap_or("");
        let mut lines = cineo_subtitles::layout_lines(text, &rules);
        if style.get("uppercase").and_then(Value::as_bool) == Some(true) {
            lines = lines.into_iter().map(|line| line.to_uppercase()).collect();
        }
        let size = style.get("size").and_then(Value::as_f64).unwrap_or(5.0);
        let size_px = round_half_even(height as f64 * size / 100.0).max(8.0);
        let font_name = style.get("font").and_then(Value::as_str).unwrap_or("sans");
        let parsed = font_bytes(font_name)
            .and_then(|bytes| FontVec::try_from_vec(bytes).ok())
            .or_else(|| font_bytes("sans").and_then(|bytes| FontVec::try_from_vec(bytes).ok()));
        let mut image = RgbaImage::from_pixel(width, height, Rgba([0, 0, 0, 0]));
        let Some(font) = parsed else {
            return image;
        };
        let scaled = font.as_scaled(PxScale::from(size_px as f32));
        let space = scaled.h_advance(font.glyph_id(' '));
        let line_h = (size_px * 1.22).round() as i32;
        let pad_x = (size_px * 0.35).round() as f32;
        let pad_y = (size_px * 0.18).round() as f32;
        let widths: Vec<Vec<f32>> = lines
            .iter()
            .map(|line| {
                line.split_whitespace()
                    .map(|word| {
                        word.chars()
                            .map(|ch| scaled.h_advance(font.glyph_id(ch)))
                            .sum::<f32>()
                    })
                    .collect()
            })
            .collect();
        let line_w: Vec<f32> = widths
            .iter()
            .map(|words| words.iter().sum::<f32>() + space * words.len().saturating_sub(1) as f32)
            .collect();
        let block_h = line_h * lines.len() as i32;
        let cx = width as f64 * style.get("x").and_then(Value::as_f64).unwrap_or(50.0) / 100.0;
        let bottom = height as f64 * style.get("y").and_then(Value::as_f64).unwrap_or(92.0) / 100.0;
        let top =
            (bottom - block_h as f64).clamp(0.0, (height as i64 - block_h as i64).max(0) as f64);
        let color = rgba(
            style
                .get("color")
                .and_then(Value::as_str)
                .unwrap_or("#FFFFFF"),
            1.0,
        );
        let highlight = rgba(
            style
                .get("highlight")
                .and_then(Value::as_str)
                .unwrap_or("#FFFFFF"),
            1.0,
        );
        let outline_color = rgba(
            style
                .get("outline_color")
                .and_then(Value::as_str)
                .unwrap_or("#000000"),
            1.0,
        );
        let opacity = style
            .get("background_opacity")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        if opacity > 0.0 {
            let box_color = rgba(
                style
                    .get("background")
                    .and_then(Value::as_str)
                    .unwrap_or("#000000"),
                opacity,
            );
            for (index, width_of_line) in line_w.iter().enumerate() {
                let x0 = cx as f32 - width_of_line / 2.0 - pad_x;
                let y0 = top as f32 + index as f32 * line_h as f32 - pad_y + line_h as f32 * 0.08;
                let x1 = x0 + width_of_line + 2.0 * pad_x;
                let y1 = y0 + line_h as f32 + pad_y * 2.0 - line_h as f32 * 0.16;
                for y in y0.round() as i32..=y1.round() as i32 {
                    for x in x0.round() as i32..=x1.round() as i32 {
                        blend(&mut image, x, y, box_color, 1.0);
                    }
                }
            }
        }
        let ascent = scaled.ascent();
        let stroke = (size_px * style.get("outline").and_then(Value::as_f64).unwrap_or(0.0) / 100.0)
            .round() as u8;
        let active_word = style.get("active_word").and_then(Value::as_bool) == Some(true);
        let mut index = 0;
        for (line_index, line) in lines.iter().enumerate() {
            let x = cx as f32 - line_w[line_index] / 2.0;
            let y = top as f32
                + line_index as f32 * line_h as f32
                + (line_h as f32 - size_px as f32) / 2.0;
            let baseline = y + ascent;
            let mut caret = x;
            for (text, width_of_word) in line.split_whitespace().zip(widths[line_index].iter()) {
                let fill = if active_word && active == Some(index as i64) {
                    highlight
                } else {
                    color
                };
                draw_text(
                    &mut image,
                    &font,
                    text,
                    caret,
                    baseline,
                    size_px as f32,
                    fill,
                    stroke,
                    outline_color,
                );
                caret += width_of_word + space;
                index += 1;
            }
        }
        image
    }

    pub fn png(
        track: &Value,
        cue: &Value,
        active: Option<i64>,
        width: u32,
        height: u32,
    ) -> Vec<u8> {
        let image = render(track, cue, active, width, height);
        let mut cursor = std::io::Cursor::new(Vec::new());
        let _ = image.write_to(&mut cursor, image::ImageFormat::Png);
        cursor.into_inner()
    }
}
