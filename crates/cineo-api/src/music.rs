//! `/api/music/range` and `/api/music/range/read`: the per-project song
//! IN-OUT marks (`state/music-ranges.json`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use axum::extract::{OriginalUri, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::audio_stems;
use crate::music_bridge;
use crate::music_cache;
use crate::music_contracts;
use crate::music_evidence;
use crate::music_gen;
use crate::music_resolver;
use crate::song_map;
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

// --- Interpretation read/write ---------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MusicInterpretationReadBody {
    track_sha256: String,
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MusicInterpretationWriteBody {
    track_sha256: String,
    #[serde(default = "missing_evidence")]
    evidence_id: Value,
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
    expected_revision: i64,
    value: Value,
}

fn missing_evidence() -> Value {
    Value::String("__missing__".to_string())
}

const MUSIC_NEUTRAL_MESSAGES: [(&str, &str); 8] = [
    ("invalid_music_request", "Music request is invalid."),
    (
        "music_evidence_missing",
        "Music evidence is unavailable. Song not analysed.",
    ),
    ("invalid_music_evidence", "Music evidence is invalid."),
    (
        "invalid_music_interpretation",
        "Music interpretation is invalid.",
    ),
    (
        "music_candidate_missing",
        "Selected music candidate is unavailable in the current evidence.",
    ),
    ("music_conflict", "Music interpretation changed elsewhere."),
    (
        "music_scope_mismatch",
        "Music interpretation belongs to another context.",
    ),
    ("music_state_unavailable", "Music state is unavailable."),
];

fn neutral_error(code: &str) -> Response {
    let code = if MUSIC_NEUTRAL_MESSAGES
        .iter()
        .any(|(known, _)| *known == code)
    {
        code
    } else {
        "music_state_unavailable"
    };
    let message = MUSIC_NEUTRAL_MESSAGES
        .iter()
        .find(|(known, _)| *known == code)
        .map(|(_, message)| *message)
        .unwrap_or("Music state is unavailable.");
    Json(json!({"ok": false, "reason_code": code, "message": message})).into_response()
}

fn invalid_request_response() -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({
            "ok": false,
            "reason_code": "invalid_music_request",
            "message": "Music request is invalid."
        })),
    )
        .into_response()
}

fn music_project_directory(state: &AppState, reference: &ProjectReferenceBody) -> Option<PathBuf> {
    project_directory(state, reference)
}

fn project_music_path(directory: &Path, track_sha256: &str) -> PathBuf {
    directory
        .join("state/music")
        .join(format!("{track_sha256}.json"))
}

fn scratch_music_path(state: &AppState, track_sha256: &str) -> Option<PathBuf> {
    Some(
        music_cache::music_root(&state.layout.home)?
            .join("scratch")
            .join(format!("{track_sha256}.json")),
    )
}

fn empty_interpretation() -> Value {
    json!({"exists": false, "revision": 0, "interpretation": null})
}

fn interpretation_result(interpretation: Value) -> Value {
    let revision = interpretation
        .get("revision")
        .cloned()
        .unwrap_or_else(|| json!(0));
    json!({"exists": true, "revision": revision, "interpretation": interpretation})
}

fn read_interpretation_file(
    path: &Path,
    track_sha256: &str,
    scope: &Value,
) -> Result<Option<Value>, &'static str> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("music_state_unavailable"),
    };
    if bytes.len() > 4 * 1024 * 1024 {
        return Err("invalid_music_interpretation");
    }
    let Ok(text) = String::from_utf8(bytes.clone()) else {
        return Err("invalid_music_interpretation");
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return Err("invalid_music_interpretation");
    };
    let Ok(validated) = music_contracts::validate_interpretation(&value, None) else {
        return Err("invalid_music_interpretation");
    };
    if validated.get("track_sha256").and_then(Value::as_str) != Some(track_sha256)
        || validated.get("scope") != Some(scope)
        || music_contracts::canonical_json(&validated).as_bytes() != bytes.as_slice()
    {
        return Err("invalid_music_interpretation");
    }
    Ok(Some(validated))
}

fn write_interpretation_file(path: &Path, interpretation: &Value) -> Result<(), &'static str> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|_| "music_state_unavailable")?;
    }
    let bytes = music_contracts::canonical_json(interpretation).into_bytes();
    if bytes.len() > 4 * 1024 * 1024 {
        return Err("invalid_music_interpretation");
    }
    cineo_store::atomic_write(path, &bytes, 0o600).map_err(|_| "music_state_unavailable")
}

fn read_interpretation(
    state: &AppState,
    track_sha256: &str,
    project_ref: Option<&ProjectReferenceBody>,
) -> Result<Value, &'static str> {
    match project_ref {
        None => {
            let Some(path) = scratch_music_path(state, track_sha256) else {
                return Err("music_state_unavailable");
            };
            let scope = json!({"kind": "scratch"});
            Ok(read_interpretation_file(&path, track_sha256, &scope)?
                .map(interpretation_result)
                .unwrap_or_else(empty_interpretation))
        }
        Some(reference) => {
            let directory =
                music_project_directory(state, reference).ok_or("music_state_unavailable")?;
            let scope = json!({"kind": "project", "project_id": &reference.project_id});
            Ok(read_interpretation_file(
                &project_music_path(&directory, track_sha256),
                track_sha256,
                &scope,
            )?
            .map(interpretation_result)
            .unwrap_or_else(empty_interpretation))
        }
    }
}

fn interpretation_failure_code(code: &str) -> &'static str {
    match code {
        "music_evidence_missing" | "invalid_music_evidence" | "music_candidate_missing" => {
            if code == "music_evidence_missing" {
                "music_evidence_missing"
            } else if code == "music_candidate_missing" {
                "music_candidate_missing"
            } else {
                "invalid_music_evidence"
            }
        }
        "invalid_music_interpretation" | "invalid_body" | "scratch_corrupt" => {
            "invalid_music_interpretation"
        }
        "music_conflict" | "scratch_conflict" => "music_conflict",
        "music_scope_mismatch" => "music_scope_mismatch",
        "invalid_music_request" => "invalid_music_request",
        _ => "music_state_unavailable",
    }
}

pub async fn interpretation_read(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MusicInterpretationReadBody>,
) -> Response {
    if !music_contracts::valid_sha(&body.track_sha256) {
        return invalid_request_response();
    }
    match read_interpretation(&state, &body.track_sha256, body.project_ref.as_ref()) {
        Ok(result) => {
            let mut out = json!({"ok": true});
            if let (Some(target), Some(source)) = (out.as_object_mut(), result.as_object()) {
                for (key, value) in source {
                    target.insert(key.clone(), value.clone());
                }
            }
            Json(out).into_response()
        }
        Err(code) => neutral_error(interpretation_failure_code(code)),
    }
}

fn invalid_interpretation_message(answer: &mut Value, value: &Value) {
    const KEYS: [&str; 5] = ["tempo", "meter", "downbeat", "sections", "lyrics"];
    if answer.get("reason_code").and_then(Value::as_str) != Some("invalid_music_interpretation") {
        return;
    }
    let Some(object) = value.as_object() else {
        return;
    };
    let unknown: Vec<&str> = object
        .keys()
        .map(String::as_str)
        .filter(|key| !KEYS.contains(key))
        .collect();
    let missing: Vec<&str> = KEYS
        .iter()
        .copied()
        .filter(|key| !object.contains_key(*key))
        .collect();
    if unknown.is_empty() && missing.is_empty() {
        return;
    }
    let mut parts = Vec::new();
    if !unknown.is_empty() {
        let mut unknown = unknown;
        unknown.sort_unstable();
        parts.push(format!("unknown: {}", unknown.join(", ")));
    }
    if !missing.is_empty() {
        parts.push(format!("missing: {}", missing.join(", ")));
    }
    answer["message"] = Value::String(format!(
        "Music interpretation is invalid ({}); value is the body only: {}.",
        parts.join("; "),
        KEYS.join(", ")
    ));
}

pub async fn interpretation_write(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MusicInterpretationWriteBody>,
) -> Response {
    if !music_contracts::valid_sha(&body.track_sha256)
        || body.expected_revision < 0
        || !body.value.is_object()
    {
        return invalid_request_response();
    }
    let evidence_id = match &body.evidence_id {
        Value::String(value) if value == "__missing__" => None,
        Value::Null => return invalid_request_response(),
        Value::String(value) if music_contracts::valid_sha(value) => Some(value.clone()),
        _ => return invalid_request_response(),
    };
    let body_value = body.value.clone();
    let validated = if let Some(evidence_id) = &evidence_id {
        let home = state.layout.home.clone();
        let track = body.track_sha256.clone();
        let evidence_id = evidence_id.clone();
        let value = body.value.clone();
        let result = tokio::task::spawn_blocking(move || {
            let store =
                music_evidence::EvidenceStore::new(&home).ok_or("music_state_unavailable")?;
            let evidence = store
                .read_evidence(&evidence_id)
                .map_err(|error| evidence_failure_code(&error))?;
            if evidence.get("track_sha256").and_then(Value::as_str) != Some(track.as_str()) {
                return Err("invalid_music_evidence");
            }
            let body = music_contracts::validate_interpretation_against_evidence(
                &value, &evidence, &track,
            )
            .map_err(|error| {
                if error
                    .0
                    .contains("absent from Evidence.families.tempo.candidates")
                {
                    "music_candidate_missing"
                } else {
                    "invalid_music_interpretation"
                }
            })?;
            music_resolver::preview_music_map(&evidence, &body).map_err(|error| {
                if error
                    .0
                    .contains("absent from Evidence.families.tempo.candidates")
                {
                    "music_candidate_missing"
                } else {
                    "invalid_music_interpretation"
                }
            })?;
            Ok::<_, &'static str>(body)
        })
        .await;
        match result {
            Ok(Ok(body)) => body,
            Ok(Err(code)) => return neutral_error(code),
            Err(_) => return neutral_error("music_state_unavailable"),
        }
    } else {
        match music_contracts::validate_interpretation_body(&body.value, None) {
            Ok(value) => value,
            Err(_) => {
                let mut rendered = json!({
                    "ok": false,
                    "reason_code": "invalid_music_interpretation",
                    "message": "Music interpretation is invalid."
                });
                invalid_interpretation_message(&mut rendered, &body_value);
                return Json(rendered).into_response();
            }
        }
    };
    let updated_at = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let scope = match body.project_ref.as_ref() {
        None => json!({"kind": "scratch"}),
        Some(reference) => json!({"kind": "project", "project_id": &reference.project_id}),
    };
    let directory = match body.project_ref.as_ref() {
        None => None,
        Some(reference) => match music_project_directory(&state, reference) {
            Some(directory) => Some(directory),
            None => return neutral_error("music_state_unavailable"),
        },
    };
    let path = match (&directory, &body.project_ref) {
        (Some(directory), _) => project_music_path(directory, &body.track_sha256),
        (None, _) => match scratch_music_path(&state, &body.track_sha256) {
            Some(path) => path,
            None => return neutral_error("music_state_unavailable"),
        },
    };
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().expect("music interpretation lock");
    let current = match read_interpretation_file(&path, &body.track_sha256, &scope) {
        Ok(value) => value,
        Err(code) => return neutral_error(interpretation_failure_code(code)),
    };
    let current_revision = current
        .as_ref()
        .and_then(|value| value.get("revision"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if body.expected_revision != current_revision {
        return neutral_error("music_conflict");
    }
    let interpretation = match music_contracts::build_interpretation(
        &body.track_sha256,
        &scope,
        current_revision + 1,
        &updated_at,
        &validated,
    ) {
        Ok(value) => value,
        Err(_) => return neutral_error("invalid_music_interpretation"),
    };
    if let Err(code) = write_interpretation_file(&path, &interpretation) {
        return neutral_error(interpretation_failure_code(code));
    }
    let result = interpretation_result(interpretation);
    let mut out = json!({"ok": true});
    if let (Some(target), Some(source)) = (out.as_object_mut(), result.as_object()) {
        for (key, value) in source {
            target.insert(key.clone(), value.clone());
        }
    }
    Json(out).into_response()
}

// --- Music generation targets and takes -------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MusicGenTargetsBody {
    #[allow(dead_code)]
    project_ref: ProjectReferenceBody,
    #[serde(default = "default_true")]
    check: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MusicGenTakesBody {
    project_ref: ProjectReferenceBody,
    #[serde(default)]
    take_ids: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MusicGenGenerateBody {
    project_ref: ProjectReferenceBody,
    target_id: String,
    #[serde(default = "empty_values")]
    values: Value,
    #[serde(default = "default_count")]
    count: usize,
    #[serde(default)]
    seeds: Option<Vec<i64>>,
    #[serde(default)]
    notes_from: Option<String>,
    #[serde(default)]
    request_id: Option<String>,
}

fn default_count() -> usize {
    1
}

fn empty_values() -> Value {
    json!({})
}

#[allow(clippy::result_large_err)]
fn music_gen_project(
    state: &AppState,
    reference: &ProjectReferenceBody,
) -> Result<(PathBuf, String), Response> {
    if !valid_project_id(&reference.project_id) {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": {"code": "invalid_request", "message": "The music request is invalid"}})),
        )
            .into_response());
    }
    let Some(directory) = music_project_directory(state, reference) else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({"error": {"code": "project_not_found", "message": "The project could not be read"}})),
        )
            .into_response());
    };
    let name = cineo_store::project::read_project(&directory, Some(&reference.project_id))
        .map(|project| project.name)
        .map_err(|_| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"error": {"code": "project_unavailable", "message": "The project could not be read"}})),
            )
                .into_response()
        })?;
    Ok((directory, name))
}

fn music_gen_error(error: &music_gen::MusicGenError) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({"error": {"code": error.code, "message": error.message}})),
    )
        .into_response()
}

pub async fn music_gen_targets(Json(body): Json<MusicGenTargetsBody>) -> Response {
    if !valid_project_id(&body.project_ref.project_id) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": {"code": "invalid_request", "message": "The music request is invalid"}})),
        )
            .into_response();
    }
    let mut targets = Vec::new();
    for target_id in music_gen::TARGET_IDS {
        let Some(manifest) = music_gen::manifest(target_id) else {
            return music_gen_error(&music_gen::MusicGenError::new(
                "manifest_invalid",
                "music workflow is unreadable",
            ));
        };
        let mut target = music_gen::public_target(&manifest);
        target["health"] = if body.check {
            music_gen::health(false)
        } else {
            json!({"ready": null, "reasons": ["Not checked"]})
        };
        targets.push(target);
    }
    Json(json!({"schema": music_gen::SCHEMA, "targets": targets})).into_response()
}

pub async fn music_gen_takes(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MusicGenTakesBody>,
) -> Response {
    if body.take_ids.as_ref().is_some_and(|ids| ids.len() > 64) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": {"code": "invalid_request", "message": "The music request is invalid"}})),
        )
            .into_response();
    }
    if let Err(response) = music_gen_project(&state, &body.project_ref) {
        return response;
    }
    let home = state.layout.home.clone();
    let project_id = body.project_ref.project_id.clone();
    let ids = body.take_ids.clone();
    let result = tokio::task::spawn_blocking(move || {
        music_gen::project_takes_body(&home, &project_id, ids.as_deref())
    })
    .await;
    match result {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(error)) => music_gen_error(&error),
        Err(_) => music_gen_error(&music_gen::MusicGenError::new(
            "take_failed",
            "The takes could not be read",
        )),
    }
}

pub async fn music_gen_generate(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MusicGenGenerateBody>,
) -> Response {
    if body.target_id.is_empty()
        || body.target_id.chars().count() > 64
        || !(1..=4).contains(&body.count)
        || body
            .seeds
            .as_ref()
            .is_some_and(|seeds| seeds.is_empty() || seeds.len() > 4)
        || body.notes_from.as_deref().is_some_and(|notes| {
            notes.len() != 18
                || !notes.starts_with("mtake_")
                || !notes[6..].bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        || body.request_id.as_deref().is_some_and(|id| {
            !(8..=64).contains(&id.len())
                || !id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        })
        || !body.values.is_object()
    {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": {"code": "invalid_request", "message": "The music request is invalid"}})),
        )
            .into_response();
    }
    let (directory, project_name) = match music_gen_project(&state, &body.project_ref) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let home = state.layout.home.clone();
    let request_digest = body.request_id.as_ref().map(|_| {
        let projection = json!({
            "project_ref": {
                "project_id": body.project_ref.project_id,
                "directory": body.project_ref.directory
            },
            "target_id": body.target_id,
            "values": body.values,
            "count": body.count,
            "seeds": body.seeds,
            "notes_from": body.notes_from
        });
        music_contracts::sha256_hex(&music_contracts::canonical_json(&projection))
    });
    let request = music_gen::GenerateRequest {
        project_id: body.project_ref.project_id.clone(),
        target_id: body.target_id.clone(),
        values: body.values.clone(),
        count: body.count,
        seeds: body.seeds.clone(),
        notes_from: body.notes_from.clone(),
        request_id: body.request_id.clone(),
        request_digest,
    };
    let result = tokio::task::spawn_blocking(move || {
        music_gen::generate(&home, &directory, &project_name, &request)
    })
    .await;
    match result {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(error)) => music_gen_error(&error),
        Err(_) => music_gen_error(&music_gen::MusicGenError::new(
            "take_failed",
            "The take could not be started",
        )),
    }
}

// --- Song map read, start and status ----------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SongMapStartBody {
    song: String,
    #[serde(default)]
    approved_roots: Vec<String>,
    #[serde(default)]
    project_ref: Option<MusicProjectRef>,
}

fn song_map_refused(message: &str) -> Response {
    Json(json!({
        "ok": false,
        "reason_code": "song_map_refused",
        "message": message
    }))
    .into_response()
}

fn song_map_confined(
    state: &AppState,
    song: &str,
    approved_roots: &[String],
    project_ref: Option<&ProjectReferenceBody>,
) -> Result<(PathBuf, String), Box<Response>> {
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
        std::slice::from_ref(&song.to_string()),
        true,
        cineo_store::roots::Caller::Artist,
    )
    .map_err(|error| Box::new(folder_refusal(error)))?;
    let Ok(candidate) = std::fs::canonicalize(song) else {
        return Err(Box::new(song_map_refused(&music_cache::music_error(
            "The local video file does not exist.",
        ))));
    };
    let allowed = roots.iter().any(|root| {
        cineo_store::roots::canonical(root)
            .map(|root| candidate.starts_with(root))
            .unwrap_or(false)
    });
    if !allowed || !candidate.is_file() {
        return Err(Box::new(song_map_refused(&music_cache::music_error(
            "The local video file does not exist.",
        ))));
    }
    let digest = song_map::sha256_file(&candidate)
        .map_err(|error| Box::new(song_map_refused(&music_cache::music_error(&error))))?;
    Ok((candidate, digest))
}

fn song_map_query(uri: &axum::http::Uri) -> Vec<(String, String)> {
    url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
        .into_owned()
        .collect()
}

pub async fn song_map_read(
    State(state): State<Arc<AppState>>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let pairs = song_map_query(&uri);
    let song = pairs
        .iter()
        .find(|(key, _)| key == "song")
        .map(|(_, value)| value.clone())
        .unwrap_or_default();
    let approved_roots: Vec<String> = pairs
        .iter()
        .filter(|(key, _)| key == "approved_roots")
        .map(|(_, value)| value.clone())
        .collect();
    let project_id = pairs
        .iter()
        .find(|(key, _)| key == "project_id")
        .map(|(_, value)| value.clone());
    if song.is_empty()
        || song.chars().count() > 4096
        || approved_roots.len() > 32
        || project_id
            .as_deref()
            .is_some_and(|value| !valid_project_id(value))
    {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": {"code": "invalid_request", "message": "song is a sound file path"}})),
        )
            .into_response();
    }
    let project_ref = project_id.map(|project_id| ProjectReferenceBody {
        project_id,
        directory: None,
    });
    let (_source, digest) =
        match song_map_confined(&state, &song, &approved_roots, project_ref.as_ref()) {
            Ok(value) => value,
            Err(response) => return *response,
        };
    let home = state.layout.home.clone();
    let track = digest.clone();
    let stored = tokio::task::spawn_blocking(move || song_map::read_cached(&home, &track))
        .await
        .ok()
        .flatten();
    let installed = song_map::locate().1.is_some();
    let map = if stored.is_none() && !installed {
        song_map::not_installed(&digest)
    } else {
        stored.unwrap_or(Value::Null)
    };
    Json(song_map::map_with_meta(&digest, Some(map))).into_response()
}

pub async fn song_map_start(
    State(state): State<Arc<AppState>>,
    Json(body): Json<SongMapStartBody>,
) -> Response {
    if body.song.is_empty() || body.song.chars().count() > 4096 || body.approved_roots.len() > 32 {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": {"code": "invalid_request", "message": "song is a sound file path"}})),
        )
            .into_response();
    }
    if let Some(reference) = &body.project_ref {
        if !valid_project_id(&reference.project_id) {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"error": {"code": "invalid_request", "message": "song is a sound file path"}})),
            )
                .into_response();
        }
    }
    let project_ref = body
        .project_ref
        .as_ref()
        .map(|reference| ProjectReferenceBody {
            project_id: reference.project_id.clone(),
            directory: None,
        });
    let (_source, digest) = match song_map_confined(
        &state,
        &body.song,
        &body.approved_roots,
        project_ref.as_ref(),
    ) {
        Ok(value) => value,
        Err(response) => return *response,
    };
    Json(song_map::start_job(&digest)).into_response()
}

pub async fn song_map_status(OriginalUri(uri): OriginalUri) -> Response {
    let pairs = song_map_query(&uri);
    let job_id = pairs
        .iter()
        .find(|(key, _)| key == "job_id")
        .map(|(_, value)| value.clone())
        .unwrap_or_default();
    let valid = job_id.len() == 37
        && job_id.starts_with("smap_")
        && job_id[5..]
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    if !valid {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": {"code": "invalid_request", "message": "job_id is smap_ + 32 hex"}})),
        )
            .into_response();
    }
    match song_map::job_by_id(&job_id) {
        Some(job) => Json(job).into_response(),
        None => Json(json!({
            "ok": false,
            "reason_code": "song_map_job_unknown",
            "message": "No such song map job (it ended long ago or the backend restarted)."
        }))
        .into_response(),
    }
}

// --- Audio stems -------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioStemsBody {
    path: String,
    #[serde(default)]
    approved_roots: Vec<String>,
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
    #[serde(default = "default_split")]
    split: String,
}

fn default_split() -> String {
    "four".to_string()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioStemsSoundBody {
    path: String,
    #[serde(default)]
    approved_roots: Vec<String>,
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
    #[serde(default = "default_split")]
    split: String,
    audible: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioStemsToMediaBody {
    path: String,
    #[serde(default)]
    approved_roots: Vec<String>,
    project_ref: ProjectReferenceBody,
    #[serde(default = "default_split")]
    split: String,
    #[serde(default)]
    stems: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioStemsJobBody {
    job_id: String,
}

fn stems_error(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": message}})),
    )
        .into_response()
}

fn stems_source(
    state: &AppState,
    body: &AudioStemsBody,
) -> Result<(PathBuf, String), Box<Response>> {
    if body.path.is_empty() || body.path.chars().count() > 4096 {
        return Err(Box::new(stems_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The stems request is invalid",
        )));
    }
    if !audio_stems::SPLITS.contains(&body.split.as_str()) {
        return Err(Box::new(stems_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "stems_split_unknown",
            "Split is 'vocals_rest' or 'four'",
        )));
    }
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
        std::slice::from_ref(&body.path),
        true,
        cineo_store::roots::Caller::Artist,
    )
    .map_err(|error| Box::new(folder_refusal(error)))?;
    let Ok(candidate) = std::fs::canonicalize(&body.path) else {
        return Err(Box::new(stems_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "stems_source_refused",
            "The local video file does not exist.",
        )));
    };
    let allowed = roots.iter().any(|root| {
        cineo_store::roots::canonical(root)
            .map(|root| candidate.starts_with(root))
            .unwrap_or(false)
    });
    if !allowed || !candidate.is_file() {
        return Err(Box::new(stems_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "stems_source_refused",
            "The local video file does not exist.",
        )));
    }
    let suffix = candidate
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if !matches!(
        suffix.as_str(),
        "wav" | "mp3" | "flac" | "opus" | "ogg" | "oga" | "m4a" | "aac"
    ) {
        return Err(Box::new(stems_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "stems_not_sound",
            "Only a sound file has stems",
        )));
    }
    let digest = match audio_stems::sha256_file(&candidate) {
        Ok(digest) => digest,
        Err(error) => {
            return Err(Box::new(stems_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                error.code,
                &error.message,
            )))
        }
    };
    Ok((candidate, digest))
}

fn stems_folder(state: &AppState, digest: &str, split: &str) -> Result<PathBuf, Box<Response>> {
    audio_stems::split_dir(&state.layout.home, digest, split).ok_or_else(|| {
        Box::new(stems_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "stems_failed",
            "The separation failed",
        ))
    })
}

pub async fn stems_read(
    State(state): State<Arc<AppState>>,
    Json(body): Json<AudioStemsBody>,
) -> Response {
    if body.approved_roots.len() > 32 {
        return stems_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The stems request is invalid",
        );
    }
    let (_source, digest) = match stems_source(&state, &body) {
        Ok(value) => value,
        Err(response) => return *response,
    };
    let folder = match stems_folder(&state, &digest, &body.split) {
        Ok(folder) => folder,
        Err(response) => return *response,
    };
    let kept = audio_stems::stored(&folder);
    Json(json!({
        "ok": true,
        "split": body.split,
        "result": kept,
        "splits": audio_stems::health(),
        "labels": audio_stems::labels(),
        "models": audio_stems::models()
    }))
    .into_response()
}

pub async fn stems_status(Json(body): Json<AudioStemsJobBody>) -> Response {
    if body.job_id.len() != 36
        || !body.job_id.starts_with("stm_")
        || !body.job_id[4..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return stems_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The stems request is invalid",
        );
    }
    Json(json!({
        "ok": false,
        "reason_code": "stems_job_unknown",
        "message": "No such separation (it ended long ago or the backend restarted)."
    }))
    .into_response()
}

pub async fn stems_stop(Json(body): Json<AudioStemsJobBody>) -> Response {
    if body.job_id.len() != 36
        || !body.job_id.starts_with("stm_")
        || !body.job_id[4..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return stems_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The stems request is invalid",
        );
    }
    Json(json!({
        "ok": false,
        "reason_code": "stems_job_unknown",
        "message": "No such separation."
    }))
    .into_response()
}

pub async fn stems_start(
    State(state): State<Arc<AppState>>,
    Json(body): Json<AudioStemsBody>,
) -> Response {
    if body.approved_roots.len() > 32 {
        return stems_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The stems request is invalid",
        );
    }
    let (_source, digest) = match stems_source(&state, &body) {
        Ok(value) => value,
        Err(response) => return *response,
    };
    let folder = match stems_folder(&state, &digest, &body.split) {
        Ok(folder) => folder,
        Err(response) => return *response,
    };
    if let Some(kept) = audio_stems::stored(&folder) {
        return Json(json!({
            "ok": true,
            "job_id": null,
            "split": body.split,
            "status": "done",
            "progress": 1.0,
            "stage": "stored",
            "result": kept
        }))
        .into_response();
    }
    let health = audio_stems::health();
    let entry = &health[&body.split];
    let reasons: Vec<&str> = entry["reasons"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    stems_error(
        StatusCode::UNPROCESSABLE_ENTITY,
        "stems_not_ready",
        &reasons.join("; "),
    )
}

pub async fn stems_sound(
    State(state): State<Arc<AppState>>,
    Json(body): Json<AudioStemsSoundBody>,
) -> Response {
    if body.audible.is_empty() || body.audible.len() > 4 {
        return stems_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The stems request is invalid",
        );
    }
    let request = AudioStemsBody {
        path: body.path.clone(),
        approved_roots: body.approved_roots.clone(),
        project_ref: body.project_ref.clone(),
        split: body.split.clone(),
    };
    let (_source, digest) = match stems_source(&state, &request) {
        Ok(value) => value,
        Err(response) => return *response,
    };
    let folder = match stems_folder(&state, &digest, &body.split) {
        Ok(folder) => folder,
        Err(response) => return *response,
    };
    let Some(kept) = audio_stems::stored(&folder) else {
        return stems_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "stems_missing",
            "Stems not separated",
        );
    };
    let audible: Vec<String> = kept["stems"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|stem| stem["id"].as_str())
        .filter(|id| body.audible.iter().any(|value| value == id))
        .map(ToString::to_string)
        .collect();
    match audio_stems::mix_audible(&folder, &kept, &audible) {
        Ok(bytes) => Json(audio_stems::sound_response(&bytes, &audible)).into_response(),
        Err(error) => stems_error(StatusCode::UNPROCESSABLE_ENTITY, error.code, &error.message),
    }
}

pub async fn stems_to_media(
    State(state): State<Arc<AppState>>,
    Json(body): Json<AudioStemsToMediaBody>,
) -> Response {
    if body.stems.as_ref().is_some_and(|stems| stems.len() > 4) {
        return stems_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The stems request is invalid",
        );
    }
    let request = AudioStemsBody {
        path: body.path.clone(),
        approved_roots: body.approved_roots.clone(),
        project_ref: Some(body.project_ref.clone()),
        split: body.split.clone(),
    };
    let (source, digest) = match stems_source(&state, &request) {
        Ok(value) => value,
        Err(response) => return *response,
    };
    let folder = match stems_folder(&state, &digest, &body.split) {
        Ok(folder) => folder,
        Err(response) => return *response,
    };
    let Some(kept) = audio_stems::stored(&folder) else {
        return stems_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "stems_missing",
            "Stems not separated",
        );
    };
    let Some(directory) = music_project_directory(&state, &body.project_ref) else {
        return stems_error(
            StatusCode::NOT_FOUND,
            "project_not_found",
            "The project could not be read",
        );
    };
    let folders =
        match cineo_store::project::project_folders(&directory, &body.project_ref.project_id) {
            Ok(folders) => folders,
            Err(error) => {
                return stems_error(
                    if error.code == "project_not_found" {
                        StatusCode::NOT_FOUND
                    } else {
                        StatusCode::SERVICE_UNAVAILABLE
                    },
                    &error.code,
                    "The project could not be read",
                )
            }
        };
    let project_name = cinneo_project_name(&directory, &body.project_ref.project_id);
    let song = source
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(|stem| audio_stems::safe_name(stem, 48))
        .unwrap_or_else(|| "song".to_string());
    let target = folders.output_folder.join("Stems").join(&song);
    if let Err(error) = std::fs::create_dir_all(&target) {
        return stems_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "stems_failed",
            &format!("The stems could not be copied: {error}"),
        );
    }
    let wanted: Vec<Value> = kept["stems"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|stem| {
            body.stems.as_ref().is_none_or(|wanted| {
                wanted
                    .iter()
                    .any(|id| Some(id.as_str()) == stem["id"].as_str())
            })
        })
        .collect();
    let mut rule_stem: Option<String> = None;
    let mut added = Vec::new();
    for stem in wanted {
        let Some(id) = stem["id"].as_str() else {
            continue;
        };
        let Some(label) = stem["label"].as_str() else {
            continue;
        };
        let Ok(data) = std::fs::read(folder.join(format!("{id}.flac"))) else {
            return stems_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "stems_missing",
                "Stems not separated",
            );
        };
        let existing = existing_stem(&target, label, &data);
        let out_name = match existing {
            Some(name) => name,
            None => {
                if rule_stem.is_none() {
                    rule_stem = Some(cineo_store::naming::name_for(
                        &directory,
                        Some(&target),
                        &project_name,
                        "audio",
                        None,
                        None,
                        chrono::Local::now(),
                        "",
                    ));
                }
                format!("{} · {label}.flac", rule_stem.clone().unwrap_or_default())
            }
        };
        let out = target.join(&out_name);
        if std::fs::read(&out).ok().as_deref() != Some(data.as_slice())
            && cineo_store::atomic_write(&out, &data, 0o600).is_err()
        {
            return stems_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "stems_failed",
                "The stems could not be copied",
            );
        }
        added.push(json!({
            "id": id,
            "label": label,
            "name": out_name,
            "item_id": format!("file:{}", music_cache::sha256_bytes(&data))
        }));
    }
    Json(json!({
        "ok": true,
        "folder": target.file_name().and_then(|name| name.to_str()).unwrap_or("Stems"),
        "added": added
    }))
    .into_response()
}

fn existing_stem(target: &Path, label: &str, data: &[u8]) -> Option<String> {
    let suffix = format!(" · {label}.flac");
    let Ok(entries) = std::fs::read_dir(target) else {
        return None;
    };
    let mut matches = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.ends_with(&suffix) && std::fs::read(entry.path()).ok().as_deref() == Some(data) {
            matches.push(name);
        }
    }
    matches.sort();
    matches.into_iter().next()
}

fn cinneo_project_name(directory: &Path, project_id: &str) -> String {
    cineo_store::project::read_project(directory, Some(project_id))
        .map(|project| project.name)
        .unwrap_or_else(|_| "Project".to_string())
}

// --- Bridge state, actions and acknowledgements -----------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MusicBridgeStateBody {
    window_id: String,
    state: Value,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MusicBridgeActionsBody {
    window_id: String,
    #[serde(default)]
    since: f64,
    #[serde(default)]
    context_epoch: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MusicBridgeAckBody {
    window_id: String,
    action_id: String,
    ack: Value,
}

fn bridge_error(error: &music_bridge::BridgeError) -> &'static str {
    let message = error.0.as_str();
    if message.contains("fields are invalid")
        || message.contains("is invalid")
        || message.contains("must be")
        || message.contains("out of range")
        || message.contains("needs")
        || message.contains("schema")
    {
        "invalid_music_request"
    } else {
        "music_state_unavailable"
    }
}

pub async fn bridge_state(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MusicBridgeStateBody>,
) -> Response {
    let store = match music_bridge::MusicBridgeStore::new(&state.layout.home) {
        Ok(store) => store,
        Err(_) => return neutral_error("music_state_unavailable"),
    };
    match store.write_snapshot(&body.window_id, &body.state) {
        Ok(record) => Json(json!({
            "ok": true,
            "schema": music_bridge::STATE_SCHEMA,
            "window_id": record["window_id"],
            "revision": record["revision"],
            "observed_at": record["observed_at"]
        }))
        .into_response(),
        Err(error) => neutral_error(bridge_error(&error)),
    }
}

pub async fn bridge_actions(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MusicBridgeActionsBody>,
) -> Response {
    if body.since < 0.0 || body.since.is_nan() {
        return neutral_error("invalid_music_request");
    }
    if body
        .context_epoch
        .as_deref()
        .is_some_and(|epoch| epoch.chars().count() > 160)
    {
        return neutral_error("invalid_music_request");
    }
    let store = match music_bridge::MusicBridgeStore::new(&state.layout.home) {
        Ok(store) => store,
        Err(_) => return neutral_error("music_state_unavailable"),
    };
    match store.pending_actions(&body.window_id, body.since, body.context_epoch.as_deref()) {
        Ok(actions) => Json(json!({"ok": true, "actions": actions})).into_response(),
        Err(error) => neutral_error(bridge_error(&error)),
    }
}

pub async fn bridge_ack(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MusicBridgeAckBody>,
) -> Response {
    let store = match music_bridge::MusicBridgeStore::new(&state.layout.home) {
        Ok(store) => store,
        Err(_) => return neutral_error("music_state_unavailable"),
    };
    match store.ack_action(&body.window_id, &body.action_id, &body.ack) {
        Ok(record) => Json(json!({
            "ok": true,
            "schema": music_bridge::ACK_SCHEMA,
            "action_id": record["action_id"],
            "window_id": record["window_id"]
        }))
        .into_response(),
        Err(error) => neutral_error(bridge_error(&error)),
    }
}

// --- Map preview and resolve ------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MusicProjectRef {
    project_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MusicMapResolveBody {
    track_sha256: String,
    evidence_id: String,
    #[serde(default)]
    project_ref: Option<MusicProjectRef>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MusicMapPreviewBody {
    track_sha256: String,
    evidence_id: String,
    value: Value,
}

fn map_contract_error(error: &music_contracts::ContractError) -> &'static str {
    if error
        .0
        .contains("absent from Evidence.families.tempo.candidates")
    {
        "music_candidate_missing"
    } else {
        "invalid_music_interpretation"
    }
}

pub async fn map_resolve(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MusicMapResolveBody>,
) -> Response {
    if !music_contracts::valid_sha(&body.track_sha256)
        || !music_contracts::valid_sha(&body.evidence_id)
    {
        return invalid_request_response();
    }
    if let Some(reference) = &body.project_ref {
        if !valid_project_id(&reference.project_id) {
            return invalid_request_response();
        }
    }
    let home = state.layout.home.clone();
    let track = body.track_sha256.clone();
    let evidence_id = body.evidence_id.clone();
    let project_reference = body
        .project_ref
        .as_ref()
        .map(|reference| ProjectReferenceBody {
            project_id: reference.project_id.clone(),
            directory: None,
        });
    let state_for_read = state.clone();
    let result = tokio::task::spawn_blocking(move || {
        let store = music_evidence::EvidenceStore::new(&home)
            .ok_or(music_evidence::EvidenceError("private_store_unavailable"))?;
        let evidence = store.read_evidence(&evidence_id)?;
        if evidence.get("track_sha256").and_then(Value::as_str) != Some(track.as_str()) {
            return Err(music_evidence::EvidenceError("invalid_artifact"));
        }
        Ok::<_, music_evidence::EvidenceError>(evidence)
    })
    .await;
    let evidence = match result {
        Ok(Ok(evidence)) => evidence,
        Ok(Err(error)) => return neutral_error(evidence_failure_code(&error)),
        Err(_) => return neutral_error("music_state_unavailable"),
    };
    let interpretation = match read_interpretation(
        &state_for_read,
        &body.track_sha256,
        project_reference.as_ref(),
    ) {
        Ok(value) => value,
        Err(code) => return neutral_error(interpretation_failure_code(code)),
    };
    let interpretation = if interpretation["exists"].as_bool().unwrap_or(false) {
        interpretation["interpretation"].clone()
    } else {
        Value::Null
    };
    match music_resolver::resolve_music_map(&evidence, &interpretation) {
        Ok(map) => Json(json!({"ok": true, "map": map})).into_response(),
        Err(error) => neutral_error(map_contract_error(&error)),
    }
}

pub async fn map_preview(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MusicMapPreviewBody>,
) -> Response {
    if !music_contracts::valid_sha(&body.track_sha256)
        || !music_contracts::valid_sha(&body.evidence_id)
        || !body.value.is_object()
    {
        return invalid_request_response();
    }
    let home = state.layout.home.clone();
    let track = body.track_sha256.clone();
    let evidence_id = body.evidence_id.clone();
    let value = body.value.clone();
    let result = tokio::task::spawn_blocking(move || {
        let store = music_evidence::EvidenceStore::new(&home).ok_or("music_state_unavailable")?;
        let evidence = store
            .read_evidence(&evidence_id)
            .map_err(|error| evidence_failure_code(&error))?;
        if evidence.get("track_sha256").and_then(Value::as_str) != Some(track.as_str()) {
            return Err("invalid_music_evidence");
        }
        let body =
            music_contracts::validate_interpretation_against_evidence(&value, &evidence, &track)
                .map_err(|error| {
                    if error
                        .0
                        .contains("absent from Evidence.families.tempo.candidates")
                    {
                        "music_candidate_missing"
                    } else {
                        "invalid_music_interpretation"
                    }
                })?;
        let preview = music_resolver::preview_music_map(&evidence, &body).map_err(|error| {
            if error
                .0
                .contains("absent from Evidence.families.tempo.candidates")
            {
                "music_candidate_missing"
            } else {
                "invalid_music_interpretation"
            }
        })?;
        Ok::<_, &'static str>(preview)
    })
    .await;
    match result {
        Ok(Ok(preview)) => Json(json!({"ok": true, "preview": preview})).into_response(),
        Ok(Err(code)) => neutral_error(code),
        Err(_) => neutral_error("music_state_unavailable"),
    }
}

// --- Evidence and waveform reads -------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MusicEvidenceReadBody {
    track_sha256: String,
    evidence_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MusicWaveformBody {
    track_sha256: String,
    evidence_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MusicEvidenceImportBody {
    track_sha256: String,
    #[serde(default)]
    engine: Option<String>,
}

fn evidence_failure_code(error: &music_evidence::EvidenceError) -> &'static str {
    match error.0 {
        "artifact_not_found" => "music_evidence_missing",
        "private_node_invalid" => "music_state_unavailable",
        "invalid_artifact" | "relation_mismatch" | "artifact_corrupt" | "artifact_collision" => {
            "invalid_music_evidence"
        }
        _ => "music_state_unavailable",
    }
}

pub async fn evidence_read(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MusicEvidenceReadBody>,
) -> Response {
    if !music_contracts::valid_sha(&body.track_sha256)
        || !music_contracts::valid_sha(&body.evidence_id)
    {
        return invalid_request_response();
    }
    let Some(store) = music_evidence::EvidenceStore::new(&state.layout.home) else {
        return neutral_error("music_state_unavailable");
    };
    let home = state.layout.home.clone();
    let track = body.track_sha256.clone();
    let evidence_id = body.evidence_id.clone();
    let result = tokio::task::spawn_blocking(move || {
        let store = music_evidence::EvidenceStore::new(&home)
            .ok_or(music_evidence::EvidenceError("private_store_unavailable"))?;
        let evidence = store.read_evidence(&evidence_id)?;
        if evidence.get("track_sha256").and_then(Value::as_str) != Some(track.as_str()) {
            return Err(music_evidence::EvidenceError("invalid_artifact"));
        }
        Ok::<_, music_evidence::EvidenceError>(evidence)
    })
    .await;
    let _ = store;
    match result {
        Ok(Ok(evidence)) => Json(json!({"ok": true, "evidence": evidence})).into_response(),
        Ok(Err(error)) => neutral_error(evidence_failure_code(&error)),
        Err(_) => neutral_error("music_state_unavailable"),
    }
}

pub async fn waveform(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MusicWaveformBody>,
) -> Response {
    if !music_contracts::valid_sha(&body.track_sha256)
        || !music_contracts::valid_sha(&body.evidence_id)
    {
        return invalid_request_response();
    }
    let home = state.layout.home.clone();
    let track = body.track_sha256.clone();
    let evidence_id = body.evidence_id.clone();
    let result = tokio::task::spawn_blocking(move || {
        let store = music_evidence::EvidenceStore::new(&home)
            .ok_or(music_evidence::EvidenceError("private_store_unavailable"))?;
        let evidence = store.read_evidence(&evidence_id)?;
        if evidence.get("track_sha256").and_then(Value::as_str) != Some(track.as_str()) {
            return Err(music_evidence::EvidenceError("invalid_artifact"));
        }
        let waveform_id = evidence
            .get("waveform")
            .and_then(|value| value.get("waveform_id"))
            .and_then(Value::as_str)
            .ok_or(music_evidence::EvidenceError("invalid_artifact"))?;
        let waveform = store.read_waveform(waveform_id)?;
        if waveform.get("track_sha256").and_then(Value::as_str) != Some(track.as_str()) {
            return Err(music_evidence::EvidenceError("invalid_artifact"));
        }
        Ok::<_, music_evidence::EvidenceError>(waveform)
    })
    .await;
    match result {
        Ok(Ok(waveform)) => Json(json!({"ok": true, "waveform": waveform})).into_response(),
        Ok(Err(error)) => neutral_error(evidence_failure_code(&error)),
        Err(_) => neutral_error("music_state_unavailable"),
    }
}

pub async fn evidence_import(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MusicEvidenceImportBody>,
) -> Response {
    if !music_contracts::valid_sha(&body.track_sha256)
        || !matches!(body.engine.as_deref(), None | Some("beat_this" | "librosa"))
    {
        return invalid_request_response();
    }
    let home = state.layout.home.clone();
    let track = body.track_sha256.clone();
    let engine = body.engine.clone();
    let result = tokio::task::spawn_blocking(move || {
        let (evidence, waveform) =
            music_evidence::import_from_cache(&home, &track, engine.as_deref())?;
        let store = music_evidence::EvidenceStore::new(&home)
            .ok_or(music_evidence::EvidenceError("private_store_unavailable"))?;
        let (evidence_id, waveform_id) = store.publish_pair(&evidence, &waveform)?;
        Ok::<_, music_evidence::EvidenceError>((evidence_id, waveform_id))
    })
    .await;
    match result {
        Ok(Ok((evidence_id, waveform_id))) => Json(json!({
            "ok": true,
            "track_sha256": body.track_sha256,
            "evidence_id": evidence_id,
            "waveform_id": waveform_id,
            "evidence_schema": "studio.music-evidence/1",
            "waveform_schema": "studio.music-waveform/1",
            "published": {"evidence": true, "waveform": true}
        }))
        .into_response(),
        Ok(Err(error)) => neutral_error(evidence_failure_code(&error)),
        Err(_) => neutral_error("music_state_unavailable"),
    }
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
    let shown = order
        .iter()
        .copied()
        .find(|name| music_cache::stored_engine_analysis(home, &digest, name).is_some());
    let analysis = shown.and_then(|name| music_cache::stored_engine_analysis(home, &digest, name));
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
    let digest =
        match tokio::task::spawn_blocking(move || music_cache::sha256_file(&source_for_hash)).await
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

pub async fn open(State(state): State<Arc<AppState>>, Json(body): Json<MusicOpenBody>) -> Response {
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
    let result =
        tokio::task::spawn_blocking(move || open_payload(&home, &source, engine.as_deref())).await;
    match result {
        Ok(Ok(mut payload)) => {
            if payload.get("analysed").and_then(Value::as_bool) == Some(true) {
                let digest = payload["track_sha256"].as_str().unwrap_or("").to_string();
                let shown = payload["engine"].as_str().map(ToString::to_string);
                let interpretation =
                    read_interpretation(&state, &digest, body.project_ref.as_ref())
                        .ok()
                        .filter(|value| value["exists"].as_bool() == Some(true))
                        .map(|value| value["interpretation"].clone())
                        .unwrap_or(Value::Null);
                let home = state.layout.home.clone();
                let ids = tokio::task::spawn_blocking(move || {
                    let (evidence, waveform) =
                        music_evidence::import_from_cache(&home, &digest, shown.as_deref())?;
                    let store = music_evidence::EvidenceStore::new(&home)
                        .ok_or(music_evidence::EvidenceError("private_store_unavailable"))?;
                    let (evidence_id, _waveform_id) = store.publish_pair(&evidence, &waveform)?;
                    let map = music_resolver::resolve_music_map(&evidence, &interpretation)
                        .map_err(|_| music_evidence::EvidenceError("invalid_artifact"))?;
                    Ok::<_, music_evidence::EvidenceError>((evidence_id, map["map_id"].clone()))
                })
                .await;
                let (evidence_id, map_id) = match ids {
                    Ok(Ok((evidence_id, map_id))) => (Value::String(evidence_id), map_id),
                    _ => (Value::Null, Value::Null),
                };
                payload["evidence_id"] = evidence_id;
                payload["map_id"] = map_id;
            }
            Json(payload).into_response()
        }
        Ok(Err(message)) => {
            Json(json!({"error": music_cache::music_error(&message)})).into_response()
        }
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
        let analysis =
            music_cache::stored_engine_analysis(&home, &digest, music_cache::default_engine())
                .or_else(|| {
                    music_cache::ENGINE_CHOICES.iter().find_map(|engine| {
                        music_cache::stored_engine_analysis(&home, &digest, engine)
                    })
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
        Ok(Err(message)) => {
            Json(json!({"error": music_cache::music_error(&message)})).into_response()
        }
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

fn song_audio_suffix(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("wav" | "mp3" | "flac" | "opus" | "ogg" | "oga" | "m4a" | "aac")
    )
}

/// A Cut can name a song by its content id; the project's own file of that
/// content is found by scanning its folders (the footage index's job).
fn song_by_content(
    state: &AppState,
    reference: &ProjectReferenceBody,
    track_sha256: &str,
) -> Option<PathBuf> {
    let directory = music_project_directory(state, reference)?;
    let folders = cineo_store::project::project_folders(&directory, &reference.project_id).ok()?;
    let mut roots = folders.approved_roots;
    for path in [folders.media_folder, folders.output_folder] {
        let text = path.to_string_lossy().to_string();
        if !roots.contains(&text) {
            roots.push(text);
        }
    }
    let mut stack: Vec<(PathBuf, usize)> =
        roots.iter().map(|root| (PathBuf::from(root), 0)).collect();
    let mut seen = 0_usize;
    while let Some((folder, depth)) = stack.pop() {
        if depth > 5 || seen > 20_000 {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() && !file_type.is_symlink() {
                stack.push((path, depth + 1));
                continue;
            }
            if !file_type.is_file() || !song_audio_suffix(&path) {
                continue;
            }
            if music_cache::sha256_file(&path).ok().as_deref() == Some(track_sha256) {
                return Some(path);
            }
        }
    }
    None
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
    if body
        .track_sha256
        .as_deref()
        .is_some_and(|value| !music_contracts::valid_sha(value))
        || body.path.as_deref().is_some_and(str::is_empty)
    {
        return invalid_request_response();
    }
    let by_content = body.path.is_none();
    if by_content && body.track_sha256.is_none() {
        return Json(json!({"error": "That track could not be analysed."})).into_response();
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
            let Some(reference) = body.project_ref.as_ref() else {
                return Json(json!({"error": "That track could not be analysed."})).into_response();
            };
            let Some(track) = body.track_sha256.as_deref() else {
                return Json(json!({"error": "That track could not be found."})).into_response();
            };
            match song_by_content(&state, reference, track) {
                Some(source) => source,
                None => {
                    return Json(json!({"error": "That track could not be found."})).into_response()
                }
            }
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
        || !body.job_id[4..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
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
        || !body.job_id[4..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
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
