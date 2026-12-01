//! Read-only project and recent-registry compatibility.
//!
//! The Python reference is authoritative until the write paths are ported.
//! This module deliberately reads the same files without touching them.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

const MANIFEST_SCHEMA: &str = "hermes-film-project/v1";
const STATE_SCHEMA: &str = "hermes-film-shoot-state/v1";
const RECENT_MAX_ENTRIES: usize = 12;
const MAX_MANIFEST_BYTES: u64 = 256 * 1024;
const MAX_STATE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct ProjectError {
    pub code: String,
    pub message: String,
}

impl ProjectError {
    fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct RecentProject {
    pub project_id: String,
    pub name: String,
    pub available: bool,
}

#[derive(Debug, Clone)]
pub struct ProjectSnapshot {
    pub project_id: String,
    pub name: String,
    pub project_revision: u64,
    pub state_revision: u64,
    pub updated_at: Option<String>,
    pub state: Value,
}

pub fn read_project(
    directory: &Path,
    expected_id: Option<&str>,
) -> Result<ProjectSnapshot, ProjectError> {
    let directory = fs::canonicalize(directory).map_err(|_| {
        ProjectError::new("project_unavailable", "The project folder is unavailable")
    })?;
    let manifest = read_bounded(&directory.join("project.json"), MAX_MANIFEST_BYTES)
        .and_then(|text| serde_json::from_str::<Value>(&text).map_err(|_| ()))
        .map_err(|_| ProjectError::new("project_invalid", "The project manifest is unavailable"))?;
    let project_id = manifest
        .get("project_id")
        .and_then(Value::as_str)
        .ok_or_else(|| ProjectError::new("project_invalid", "The project identity is invalid"))?;
    if manifest.get("schema").and_then(Value::as_str) != Some(MANIFEST_SCHEMA) {
        return Err(ProjectError::new(
            "project_invalid",
            "The project manifest is invalid",
        ));
    }
    if let Some(expected_id) = expected_id {
        if project_id != expected_id {
            return Err(ProjectError::new(
                "project_invalid",
                "The project identity does not match",
            ));
        }
    }
    let name = manifest
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| ProjectError::new("project_invalid", "The project name is invalid"))?;
    let project_revision = manifest
        .get("revision")
        .and_then(Value::as_u64)
        .ok_or_else(|| ProjectError::new("project_invalid", "The project revision is invalid"))?;
    let state = read_bounded(&directory.join("state/shoot.json"), MAX_STATE_BYTES)
        .and_then(|text| serde_json::from_str::<Value>(&text).map_err(|_| ()))
        .map_err(|_| ProjectError::new("project_invalid", "The project state is unavailable"))?;
    if state.get("schema").and_then(Value::as_str) != Some(STATE_SCHEMA) {
        return Err(ProjectError::new(
            "project_invalid",
            "The project state is invalid",
        ));
    }
    if state.get("project_id").and_then(Value::as_str) != Some(project_id) {
        return Err(ProjectError::new(
            "project_invalid",
            "The project state belongs to another project",
        ));
    }
    let state_revision = state
        .get("revision")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            ProjectError::new("project_invalid", "The project state revision is invalid")
        })?;
    let state_value = state
        .get("state")
        .filter(|value| value.is_object())
        .cloned()
        .ok_or_else(|| ProjectError::new("project_invalid", "The project state is invalid"))?;
    Ok(ProjectSnapshot {
        project_id: project_id.to_string(),
        name: name.to_string(),
        project_revision,
        state_revision,
        updated_at: state
            .get("updated_at")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        state: state_value,
    })
}

pub fn recent_registry(home: &Path) -> Option<PathBuf> {
    for base in [home.join("plugin-data"), home.join("hermes")] {
        for id in ["film-suite", "flux3-console"] {
            let path = base.join(id).join("recent-projects.json");
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

pub fn list_recent(home: &Path) -> Value {
    let Some(path) = recent_registry(home) else {
        return json!({"projects": [], "warning": "recents_unavailable"});
    };
    let Ok(raw) = read_bounded(&path, 64 * 1024) else {
        return json!({"projects": [], "warning": "recents_unavailable"});
    };
    let Ok(Value::Array(entries)) = serde_json::from_str::<Value>(&raw) else {
        return json!({"projects": [], "warning": "recents_unavailable"});
    };
    let mut projects: Vec<RecentProject> = Vec::new();
    for entry in entries.into_iter().take(RECENT_MAX_ENTRIES) {
        let Some(project_id) = entry.get("project_id").and_then(Value::as_str) else {
            continue;
        };
        let Some(name) = entry.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(directory) = entry.get("directory").and_then(Value::as_str) else {
            continue;
        };
        let available = read_project(Path::new(directory), Some(project_id)).is_ok();
        projects.push(RecentProject {
            project_id: project_id.to_string(),
            name: name.to_string(),
            available,
        });
    }
    json!({"projects": projects})
}

pub fn find_recent(home: &Path, project_id: &str) -> Result<PathBuf, ProjectError> {
    let Some(path) = recent_registry(home) else {
        return Err(ProjectError::new(
            "project_not_found",
            "recent project is unavailable",
        ));
    };
    let raw = read_bounded(&path, 64 * 1024)
        .map_err(|_| ProjectError::new("project_not_found", "recent project is unavailable"))?;
    let Ok(Value::Array(entries)) = serde_json::from_str::<Value>(&raw) else {
        return Err(ProjectError::new(
            "project_not_found",
            "recent project is unavailable",
        ));
    };
    for entry in entries {
        if entry.get("project_id").and_then(Value::as_str) == Some(project_id) {
            if let Some(directory) = entry.get("directory").and_then(Value::as_str) {
                return Ok(PathBuf::from(directory));
            }
        }
    }
    Err(ProjectError::new(
        "project_not_found",
        "recent project is unavailable",
    ))
}

pub fn read_timeline(
    home: &Path,
    project_id: &str,
    directory: Option<&str>,
) -> Result<Value, ProjectError> {
    let directory = match directory.filter(|value| !value.trim().is_empty()) {
        Some(directory) => PathBuf::from(directory),
        None => find_recent(home, project_id)?,
    };
    let directory = fs::canonicalize(directory).map_err(|_| {
        ProjectError::new("project_unavailable", "The project folder is unavailable")
    })?;
    let manifest = read_bounded(&directory.join("project.json"), MAX_MANIFEST_BYTES)
        .and_then(|text| serde_json::from_str::<Value>(&text).map_err(|_| ()))
        .map_err(|_| ProjectError::new("project_invalid", "The project manifest is unavailable"))?;
    if manifest.get("project_id").and_then(Value::as_str) != Some(project_id) {
        return Err(ProjectError::new(
            "project_invalid",
            "The project identity does not match",
        ));
    }
    let path = directory.join("state/timeline.json");
    let Ok(raw) = read_bounded(&path, 64 * 1024 * 1024) else {
        return Ok(json!({
            "exists": false,
            "revision": 0,
            "updated_at": null,
            "label": "",
            "by": "artist",
            "state": null
        }));
    };
    let envelope: Value = serde_json::from_str(&raw)
        .map_err(|_| ProjectError::new("invalid_timeline", "The timeline document is invalid"))?;
    if envelope.get("schema").and_then(Value::as_str) != Some("studio.timeline/1")
        && envelope.get("schema").and_then(Value::as_str) != Some("studio.timeline/1.1")
    {
        return Err(ProjectError::new(
            "invalid_timeline",
            "The timeline document is invalid",
        ));
    }
    if envelope.get("project_id").and_then(Value::as_str) != Some(project_id) {
        return Err(ProjectError::new(
            "invalid_timeline",
            "The timeline belongs to another project",
        ));
    }
    let Some(state) = envelope.get("state").filter(|value| value.is_object()) else {
        return Err(ProjectError::new(
            "invalid_timeline",
            "The timeline document is invalid",
        ));
    };
    Ok(json!({
        "exists": true,
        "revision": envelope.get("revision").and_then(Value::as_u64).unwrap_or(0),
        "updated_at": envelope.get("updated_at").cloned().unwrap_or(Value::Null),
        "label": envelope.get("label").and_then(Value::as_str).unwrap_or(""),
        "by": envelope.get("by").and_then(Value::as_str).unwrap_or("artist"),
        "state": state
    }))
}

pub fn write_state(
    home: &Path,
    project_id: &str,
    directory: Option<&str>,
    expected_revision: u64,
    state: Value,
) -> Result<ProjectSnapshot, ProjectError> {
    use std::sync::Mutex;
    static WRITE_LOCK: Mutex<()> = Mutex::new(());
    let _guard = WRITE_LOCK.lock().map_err(|_| {
        ProjectError::new(
            "project_unavailable",
            "The project write lock is unavailable",
        )
    })?;
    let directory = match directory.filter(|value| !value.trim().is_empty()) {
        Some(directory) => PathBuf::from(directory),
        None => find_recent(home, project_id)?,
    };
    let current = read_project(&directory, Some(project_id))?;
    if current.state_revision != expected_revision {
        return Err(ProjectError::new(
            "project_conflict",
            "The project state changed meanwhile",
        ));
    }
    if current.state == state {
        return Ok(current);
    }
    let next_revision = expected_revision + 1;
    let updated_at = next_timestamp(current.updated_at.as_deref().unwrap_or(""));
    let envelope = json!({
        "schema": STATE_SCHEMA,
        "project_id": project_id,
        "revision": next_revision,
        "updated_at": updated_at,
        "state": state
    });
    let payload = serde_json::to_vec(&envelope)
        .map_err(|_| ProjectError::new("project_invalid", "The project state is invalid"))?;
    if payload.len() > MAX_STATE_BYTES as usize {
        return Err(ProjectError::new(
            "project_invalid",
            "The project state is too large",
        ));
    }
    crate::atomic_write(
        &Path::new(&directory).join("state/shoot.json"),
        &payload,
        0o600,
    )
    .map_err(|_| {
        ProjectError::new(
            "project_io_failed",
            "The project state could not be written",
        )
    })?;
    read_project(&directory, Some(project_id))
}

fn next_timestamp(previous: &str) -> String {
    use chrono::{Duration, SecondsFormat, Utc};
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
    if now.as_str() > previous {
        return now;
    }
    chrono::DateTime::parse_from_rfc3339(previous)
        .map(|value| (value + Duration::seconds(1)).to_rfc3339_opts(SecondsFormat::Secs, true))
        .unwrap_or_else(|_| Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true))
}

pub fn create_project(
    home: &Path,
    target: &Path,
    name: &str,
) -> Result<ProjectSnapshot, ProjectError> {
    let name = clean_name(name)?;
    let target = target.canonicalize().map_err(|_| {
        ProjectError::new("project_invalid", "The project folder could not be created")
    })?;
    if !target.is_dir() {
        return Err(ProjectError::new(
            "project_invalid",
            "The project folder is not a directory",
        ));
    }
    if fs::read_dir(&target)
        .map_err(|_| ProjectError::new("project_invalid", "The project folder is not readable"))?
        .next()
        .is_some()
    {
        return Err(ProjectError::new(
            "project_not_empty",
            "project directory is not empty",
        ));
    }
    let project_id = format!("prj_{}", random_hex(16));
    let timestamp = now_timestamp();
    let manifest = json!({
        "schema": MANIFEST_SCHEMA,
        "project_id": project_id,
        "name": name,
        "revision": 1,
        "created_at": timestamp,
        "updated_at": timestamp,
        "approved_roots": []
    });
    let state = default_state();
    let state_envelope = json!({
        "schema": STATE_SCHEMA,
        "project_id": project_id,
        "revision": 1,
        "updated_at": timestamp,
        "state": state
    });
    fs::create_dir_all(target.join("state")).map_err(|_| {
        ProjectError::new(
            "project_io_failed",
            "The project state could not be created",
        )
    })?;
    crate::atomic_write(
        &target.join("project.json"),
        &serde_json::to_vec(&manifest)
            .map_err(|_| ProjectError::new("project_invalid", "The project manifest is invalid"))?,
        0o600,
    )
    .map_err(|_| {
        ProjectError::new(
            "project_io_failed",
            "The project manifest could not be written",
        )
    })?;
    crate::atomic_write(
        &target.join("state/shoot.json"),
        &serde_json::to_vec(&state_envelope)
            .map_err(|_| ProjectError::new("project_invalid", "The project state is invalid"))?,
        0o600,
    )
    .map_err(|_| {
        ProjectError::new(
            "project_io_failed",
            "The project state could not be written",
        )
    })?;
    let snapshot = read_project(&target, Some(&project_id))?;
    record_recent(home, &snapshot, &target)?;
    Ok(snapshot)
}

pub fn record_recent(
    home: &Path,
    project: &ProjectSnapshot,
    directory: &Path,
) -> Result<(), ProjectError> {
    let path = recent_registry(home).unwrap_or_else(|| {
        home.join("plugin-data")
            .join("film-suite")
            .join("recent-projects.json")
    });
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|_| {
            ProjectError::new("recents_unavailable", "recent registry is unavailable")
        })?;
    }
    let mut entries = fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default();
    entries.retain(|entry| {
        entry.get("project_id").and_then(Value::as_str) != Some(&project.project_id)
    });
    entries.insert(
        0,
        json!({
            "project_id": project.project_id,
            "name": project.name,
            "directory": directory.to_string_lossy(),
            "opened_at": now_timestamp()
        }),
    );
    entries.truncate(RECENT_MAX_ENTRIES);
    let payload = serde_json::to_vec(&entries)
        .map_err(|_| ProjectError::new("recents_unavailable", "recent registry is unavailable"))?;
    crate::atomic_write(&path, &payload, 0o600)
        .map_err(|_| ProjectError::new("recents_unavailable", "recent registry is unavailable"))?;
    Ok(())
}

pub fn clean_name(name: &str) -> Result<String, ProjectError> {
    let text = name.trim();
    if text.is_empty() || text.len() > 120 || text.chars().any(char::is_control) {
        return Err(ProjectError::new(
            "project_invalid",
            "The project name is invalid",
        ));
    }
    Ok(text.to_string())
}

pub fn project_folder_name(name: &str) -> String {
    let mut text: String = name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, ' ' | '.' | '_' | '-') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    text = text.trim_matches([' ', '.', '-', '_']).to_string();
    text.truncate(80);
    if text.is_empty() {
        "project".to_string()
    } else {
        text
    }
}

fn random_hex(bytes: usize) -> String {
    use rand::RngCore;
    let mut data = vec![0_u8; bytes];
    rand::rng().fill_bytes(&mut data);
    data.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn now_timestamp() -> String {
    use chrono::{SecondsFormat, Utc};
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn default_state() -> Value {
    json!({
        "mode": "text_to_video",
        "aspectRatio": "auto",
        "durationText": "",
        "audio": true,
        "grounding": true,
        "outputFolder": "",
        "filename": "",
        "prompt": "",
        "seed": "",
        "version": "",
        "image": "",
        "video": "",
        "parent": null,
        "approvedRoots": [],
        "mediaAudit": [],
        "musicTrack": "",
        "musicSelection": null,
        "keyframes": [{"id": random_hex(16), "source": "", "frame": 0, "fit": "original"}],
        "jobs": [],
        "pending": [],
        "outgoing": null,
        "lastSubmitAt": 0,
        "sequence": 1,
        "selectedProviderId": "comfyui-local",
        "selectedTargetId": "minimax-h3-t2v",
        "heldQueue": [],
        "queueSchemaVersion": 2,
        "drafts": {},
        "h3Prompt": "",
        "h3Duration": 5,
        "h3Seed": "",
        "h3Aspect": "",
        "h3Megapixels": ""
    })
}

pub fn read_script(
    home: &Path,
    project_id: &str,
    directory: Option<&str>,
    view: &str,
) -> Result<Value, ProjectError> {
    let directory = match directory.filter(|value| !value.trim().is_empty()) {
        Some(directory) => PathBuf::from(directory),
        None => find_recent(home, project_id)?,
    };
    let directory = fs::canonicalize(directory).map_err(|_| {
        ProjectError::new("project_unavailable", "The project folder is unavailable")
    })?;
    let manifest = read_bounded(&directory.join("project.json"), MAX_MANIFEST_BYTES)
        .and_then(|text| serde_json::from_str::<Value>(&text).map_err(|_| ()))
        .map_err(|_| ProjectError::new("project_invalid", "The project manifest is unavailable"))?;
    if manifest.get("project_id").and_then(Value::as_str) != Some(project_id) {
        return Err(ProjectError::new(
            "project_invalid",
            "The project identity does not match",
        ));
    }
    let path = directory.join("script/script.json");
    let Ok(raw) = read_bounded(&path, 8 * 1024 * 1024) else {
        return Ok(json!({
            "exists": false,
            "revision": 0,
            "updated_at": null,
            "label": "",
            "by": "artist",
            "fountain": "",
            "state": {"title_page": [], "scenes": {}, "order": [], "order_revision": 0, "numbers_locked": false},
            "derived": {"numbers": {}, "pages": {"total": 0}, "shots": [], "lines": [], "characters": []}
        }));
    };
    let envelope: Value = serde_json::from_str(&raw)
        .map_err(|_| ProjectError::new("invalid_script", "The script document is invalid"))?;
    if envelope.get("schema").and_then(Value::as_str) != Some("studio.script/1") {
        return Err(ProjectError::new(
            "invalid_script",
            "The script document is invalid",
        ));
    }
    if envelope.get("project_id").and_then(Value::as_str) != Some(project_id) {
        return Err(ProjectError::new(
            "invalid_script",
            "The script belongs to another project",
        ));
    }
    let state = envelope
        .get("state")
        .filter(|value| value.is_object())
        .cloned()
        .ok_or_else(|| ProjectError::new("invalid_script", "The script document is invalid"))?;
    let fountain = cineo_script::write_fountain(&state, true);
    let numbers: Value = state
        .get("scenes")
        .and_then(Value::as_object)
        .map(|scenes| {
            scenes
                .iter()
                .filter_map(|(id, scene)| {
                    scene
                        .get("number")
                        .and_then(Value::as_str)
                        .map(|number| (id.clone(), Value::String(number.to_string())))
                })
                .collect::<Map<String, Value>>()
                .into()
        })
        .unwrap_or_else(|| json!({}));
    let mut answer = json!({
        "exists": true,
        "revision": envelope.get("revision").and_then(Value::as_u64).unwrap_or(0),
        "updated_at": envelope.get("updated_at").cloned().unwrap_or(Value::Null),
        "label": envelope.get("label").and_then(Value::as_str).unwrap_or(""),
        "by": envelope.get("by").and_then(Value::as_str).unwrap_or("artist"),
        "derived": {"numbers": numbers, "pages": {"total": 0}, "shots": [], "lines": [], "characters": []}
    });
    if view != "structured" {
        answer["fountain"] = Value::String(fountain);
    }
    if view != "fountain" {
        answer["state"] = state;
    }
    Ok(answer)
}

pub fn write_script(
    home: &Path,
    project_id: &str,
    directory: Option<&str>,
    expected_revision: u64,
    fountain: &str,
    by: &str,
) -> Result<Value, ProjectError> {
    let current = read_script(home, project_id, directory, "structured")?;
    let revision = current.get("revision").and_then(Value::as_u64).unwrap_or(0);
    if expected_revision > revision {
        return Err(ProjectError::new(
            "script_conflict",
            &format!("expected_revision {expected_revision} is newer than the script (revision {revision})"),
        ));
    }
    let parsed = cineo_script::parse(fountain);
    let current_state = current
        .get("state")
        .cloned()
        .unwrap_or_else(|| json!({
            "title_page": [], "scenes": {}, "order": [], "order_revision": 0, "numbers_locked": false
        }));
    let (state, report) =
        cineo_script::apply_write(&current_state, expected_revision, revision + 1, by, &parsed)
            .map_err(|error| ProjectError::new(&error.code, &error.message))?;
    let unchanged = report
        .get("unchanged")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if unchanged {
        return Ok(json!({
            "saved": false,
            "revision": revision,
            "result": report,
            "state": current_state
        }));
    }
    let directory = match directory.filter(|value| !value.trim().is_empty()) {
        Some(directory) => PathBuf::from(directory),
        None => find_recent(home, project_id)?,
    };
    let directory = fs::canonicalize(directory).map_err(|_| {
        ProjectError::new("project_unavailable", "The project folder is unavailable")
    })?;
    let stamp = next_timestamp(
        current
            .get("updated_at")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    let envelope = json!({
        "schema": "studio.script/1",
        "project_id": project_id,
        "revision": revision + 1,
        "updated_at": stamp,
        "label": "write script",
        "by": by,
        "state": state
    });
    let payload = serde_json::to_vec(&envelope)
        .map_err(|_| ProjectError::new("invalid_script", "The script document is invalid"))?;
    if payload.len() > 4 * 1024 * 1024 {
        return Err(ProjectError::new(
            "script_too_large",
            "the script document exceeds 4 MiB",
        ));
    }
    let script_dir = directory.join("script");
    fs::create_dir_all(&script_dir).map_err(|_| {
        ProjectError::new("script_unavailable", "script folder could not be created")
    })?;
    crate::atomic_write(&script_dir.join("script.json"), &payload, 0o600)
        .map_err(|_| ProjectError::new("script_unavailable", "script could not be saved"))?;
    crate::atomic_write(
        &script_dir.join(format!("script.json.r{}", revision + 1)),
        &payload,
        0o600,
    )
    .map_err(|_| ProjectError::new("script_unavailable", "script could not be saved"))?;
    let plain = cineo_script::write_fountain(&state, false);
    crate::atomic_write(&script_dir.join("script.fountain"), plain.as_bytes(), 0o600)
        .map_err(|_| ProjectError::new("script_unavailable", "script could not be saved"))?;
    Ok(json!({
        "saved": true,
        "revision": revision + 1,
        "updated_at": stamp,
        "result": report,
        "state": state,
        "fountain_written": true,
        "review_saved": true
    }))
}

pub fn change_script(
    home: &Path,
    project_id: &str,
    directory: Option<&str>,
    expected_revision: u64,
    operation: &str,
    args: &Value,
    by: &str,
) -> Result<Value, ProjectError> {
    let current = read_script(home, project_id, directory, "structured")?;
    let revision = current.get("revision").and_then(Value::as_u64).unwrap_or(0);
    let current_state = current
        .get("state")
        .cloned()
        .unwrap_or_else(|| json!({
            "title_page": [], "scenes": {}, "order": [], "order_revision": 0, "numbers_locked": false
        }));
    let (state, result) = cineo_script::apply_operation(
        &current_state,
        operation,
        args,
        expected_revision,
        revision + 1,
        by,
    )
    .map_err(|error| ProjectError::new(&error.code, &error.message))?;
    let unchanged = result
        .get("unchanged")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if unchanged {
        let mut answer = json!({
            "saved": false,
            "revision": revision,
            "review_saved": true
        });
        if let Some(map) = result.as_object() {
            for (key, value) in map {
                answer[key] = value.clone();
            }
        }
        return Ok(answer);
    }
    let directory = resolve_directory(home, project_id, directory)?;
    let stamp = next_timestamp(
        current
            .get("updated_at")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    let label = match operation {
        "scene_add" => "add scene",
        "scene_write" => "write scene",
        "scene_omit" => "omit scene",
        "scene_delete" => "delete scene",
        "move" => "move",
        "aside" => "aside",
        "break_add" => "add act break",
        "break_rename" => "rename act break",
        "break_remove" => "remove act break",
        "numbers_lock" => "scene numbers",
        "title_page" => "title page",
        "page_size" => "page size",
        _ => "script change",
    };
    let envelope = json!({
        "schema": "studio.script/1",
        "project_id": project_id,
        "revision": revision + 1,
        "updated_at": stamp,
        "label": format!("{}: {label}", if by == "hermes" { "Hermes" } else { "" }).trim_start_matches(": ").to_string(),
        "by": by,
        "state": state
    });
    let payload = serde_json::to_vec(&envelope)
        .map_err(|_| ProjectError::new("invalid_script", "The script document is invalid"))?;
    let script_dir = directory.join("script");
    fs::create_dir_all(&script_dir).map_err(|_| {
        ProjectError::new("script_unavailable", "script folder could not be created")
    })?;
    crate::atomic_write(&script_dir.join("script.json"), &payload, 0o600)
        .map_err(|_| ProjectError::new("script_unavailable", "script could not be saved"))?;
    crate::atomic_write(
        &script_dir.join(format!("script.json.r{}", revision + 1)),
        &payload,
        0o600,
    )
    .map_err(|_| ProjectError::new("script_unavailable", "script could not be saved"))?;
    let plain = cineo_script::write_fountain(&state, false);
    crate::atomic_write(&script_dir.join("script.fountain"), plain.as_bytes(), 0o600)
        .map_err(|_| ProjectError::new("script_unavailable", "script could not be saved"))?;
    let mut answer = json!({
        "saved": true,
        "revision": revision + 1,
        "review_saved": true
    });
    if let Some(map) = result.as_object() {
        for (key, value) in map {
            answer[key] = value.clone();
        }
    }
    if let Some(scene_id) = result.get("scene").and_then(Value::as_str) {
        if let Some(scene) = state
            .get("scenes")
            .and_then(Value::as_object)
            .and_then(|scenes| scenes.get(scene_id))
        {
            let mut public = scene.clone();
            if let Some(map) = public.as_object_mut() {
                map.insert("id".into(), Value::String(scene_id.to_string()));
            }
            answer["scene_state"] = public;
        }
    }
    if matches!(
        operation,
        "scene_add"
            | "move"
            | "aside"
            | "break_add"
            | "break_remove"
            | "numbers_lock"
            | "scene_delete"
            | "write_fountain"
    ) {
        answer["order"] = state.get("order").cloned().unwrap_or(Value::Null);
        answer["numbers"] = Value::Object(cineo_script::scene_numbers(&state));
    }
    Ok(answer)
}

pub fn restore_script(
    home: &Path,
    project_id: &str,
    directory: Option<&str>,
    expected_revision: u64,
    target_revision: u64,
    by: &str,
) -> Result<Value, ProjectError> {
    let current = read_script(home, project_id, directory, "structured")?;
    let revision = current.get("revision").and_then(Value::as_u64).unwrap_or(0);
    if revision == 0 {
        return Err(ProjectError::new(
            "not_found",
            "the project has no script yet",
        ));
    }
    if expected_revision != revision {
        return Err(ProjectError::new(
            "script_conflict",
            &format!("restoring replaces the script and needs its current revision ({revision})"),
        ));
    }
    let target = read_script_revision(home, project_id, directory, target_revision, "structured")?;
    let mut state = target.get("state").cloned().unwrap_or(Value::Null);
    let current_state = current.get("state").cloned().unwrap_or(Value::Null);
    let current_scenes = current_state
        .get("scenes")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(scenes) = state.get_mut("scenes").and_then(Value::as_object_mut) {
        for (id, scene) in scenes.iter_mut() {
            let Some(old) = current_scenes.get(id).and_then(Value::as_object) else {
                scene["revision"] = Value::Number((revision + 1).into());
                scene["by"] = Value::String(by.to_string());
                continue;
            };
            let same = ["text", "synopsis", "omitted", "number", "numbered", "shots"]
                .iter()
                .all(|key| scene.get(*key) == old.get(*key));
            if same {
                scene["revision"] = old.get("revision").cloned().unwrap_or(Value::Null);
                scene["by"] = old.get("by").cloned().unwrap_or(Value::Null);
            } else {
                scene["revision"] = Value::Number((revision + 1).into());
                scene["by"] = Value::String(by.to_string());
            }
            if let (Some(card), Some(old_card)) = (scene.get_mut("card"), old.get("card")) {
                if card != old_card && !card.is_null() {
                    card["revision"] = Value::Number((revision + 1).into());
                }
            }
        }
    }
    let order_same = state.get("order") == current_state.get("order")
        && state.get("numbers_locked") == current_state.get("numbers_locked");
    state["order_revision"] = if order_same {
        current_state
            .get("order_revision")
            .cloned()
            .unwrap_or(Value::Number(0.into()))
    } else {
        Value::Number((revision + 1).into())
    };
    let directory = resolve_directory(home, project_id, directory)?;
    let stamp = next_timestamp(
        current
            .get("updated_at")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    let label = format!(
        "{}back to version {target_revision}",
        if by == "hermes" { "Hermes: " } else { "" }
    );
    let envelope = json!({
        "schema": "studio.script/1",
        "project_id": project_id,
        "revision": revision + 1,
        "updated_at": stamp,
        "label": label,
        "by": by,
        "state": state
    });
    let payload = serde_json::to_vec(&envelope)
        .map_err(|_| ProjectError::new("invalid_script", "The script document is invalid"))?;
    let script_dir = directory.join("script");
    crate::atomic_write(&script_dir.join("script.json"), &payload, 0o600)
        .map_err(|_| ProjectError::new("script_unavailable", "script could not be saved"))?;
    crate::atomic_write(
        &script_dir.join(format!("script.json.r{}", revision + 1)),
        &payload,
        0o600,
    )
    .map_err(|_| ProjectError::new("script_unavailable", "script could not be saved"))?;
    crate::atomic_write(
        &script_dir.join("script.fountain"),
        cineo_script::write_fountain(&state, false).as_bytes(),
        0o600,
    )
    .map_err(|_| ProjectError::new("script_unavailable", "script could not be saved"))?;
    Ok(json!({"saved": true, "revision": revision + 1, "restored": target_revision}))
}

fn review_path(directory: &Path) -> PathBuf {
    directory.join("script/review.json")
}

fn empty_review() -> Value {
    json!({"hermes_revision": 0, "at": null, "label": "", "scenes": {}})
}

fn read_review(directory: &Path) -> Value {
    read_bounded(&review_path(directory), 4 * 1024 * 1024)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .filter(|value| value.get("scenes").is_some_and(Value::is_object))
        .unwrap_or_else(empty_review)
}

fn prune_review(mut record: Value, state: &Value) -> Value {
    let scenes = state
        .get("scenes")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut kept = Map::new();
    if let Some(baselines) = record.get("scenes").and_then(Value::as_object) {
        for (id, baseline) in baselines {
            let Some(scene) = scenes.get(id) else {
                continue;
            };
            if scene
                .get("omitted")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                continue;
            }
            if scene.get("text") == Some(baseline) {
                continue;
            }
            kept.insert(id.clone(), baseline.clone());
        }
    }
    record["scenes"] = Value::Object(kept);
    record
}

pub fn script_review(
    home: &Path,
    project_id: &str,
    directory: Option<&str>,
    baselines: Option<&Value>,
    clear: bool,
    expected_hermes_revision: Option<u64>,
    base_revision: Option<u64>,
) -> Result<Value, ProjectError> {
    let directory = resolve_directory(home, project_id, directory)?;
    let current = read_script(home, project_id, directory.to_str(), "structured")?;
    let state = current.get("state").cloned().unwrap_or(Value::Null);
    let revision = current.get("revision").and_then(Value::as_u64).unwrap_or(0);
    let mut record = prune_review(read_review(&directory), &state);
    if baselines.is_some() || clear {
        let expected = expected_hermes_revision.ok_or_else(|| {
            ProjectError::new(
                "invalid_op",
                "baselines and clear need expected_hermes_revision",
            )
        })?;
        let actual = record
            .get("hermes_revision")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if expected != actual {
            return Err(ProjectError::new(
                "review_conflict",
                &format!(
                    "Hermes changed the script after hermes_revision {expected} (now {actual})"
                ),
            ));
        }
        if let (Some(base), Some(baselines)) = (base_revision, baselines.and_then(Value::as_object))
        {
            if let Some(scenes) = state.get("scenes").and_then(Value::as_object) {
                for id in baselines.keys() {
                    if scenes
                        .get(id)
                        .and_then(|scene| scene.get("revision"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                        > base
                    {
                        return Err(ProjectError::new(
                            "review_stale_base",
                            "a scene changed after base_revision; nothing was accepted",
                        ));
                    }
                }
            }
        }
        let mut merged = if clear {
            Map::new()
        } else {
            record
                .get("scenes")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default()
        };
        if let Some(baselines) = baselines.and_then(Value::as_object) {
            let scenes = state
                .get("scenes")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            for (id, value) in baselines {
                if !scenes.contains_key(id) {
                    return Err(ProjectError::new(
                        "review_unknown_scene",
                        &format!("baselines: no scene {id}"),
                    ));
                }
                if value.is_null() {
                    merged.remove(id);
                } else if let Some(text) = value.as_str() {
                    merged.insert(id.clone(), Value::String(text.to_string()));
                } else {
                    return Err(ProjectError::new(
                        "invalid_op",
                        "baselines: each value is text or null",
                    ));
                }
            }
        }
        record["scenes"] = Value::Object(merged);
        record = prune_review(record, &state);
        let payload = serde_json::to_vec(&record)
            .map_err(|_| ProjectError::new("invalid_script", "review.json is invalid"))?;
        crate::atomic_write(&review_path(&directory), &payload, 0o600).map_err(|_| {
            ProjectError::new("script_unavailable", "review.json could not be saved")
        })?;
    }
    record["revision"] = Value::Number(revision.into());
    Ok(record)
}

pub fn undo_script_review(
    home: &Path,
    project_id: &str,
    directory: Option<&str>,
    expected_revision: u64,
    undo: &Value,
    by: &str,
) -> Result<Value, ProjectError> {
    let directory = resolve_directory(home, project_id, directory)?;
    let record = read_review(&directory);
    let current = read_script(home, project_id, directory.to_str(), "structured")?;
    let revision = current.get("revision").and_then(Value::as_u64).unwrap_or(0);
    if expected_revision != revision {
        return Err(ProjectError::new(
            "script_conflict",
            "the script changed meanwhile",
        ));
    }
    let mut state = current.get("state").cloned().unwrap_or(Value::Null);
    let open = record
        .get("scenes")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut undone = Vec::new();
    let Some(items) = undo.as_array() else {
        return Err(ProjectError::new(
            "invalid_op",
            "undo: a list of {scene,text}",
        ));
    };
    for item in items {
        let Some(id) = item.get("scene").and_then(Value::as_str) else {
            continue;
        };
        if !open.contains_key(id) {
            return Err(ProjectError::new(
                "review_unknown_scene",
                &format!("undo: scene {id} is not among Hermes' changes"),
            ));
        }
        let text = item.get("text").and_then(Value::as_str).unwrap_or("");
        let (next, _result) = cineo_script::apply_operation(
            &state,
            "scene_write",
            &json!({"scene": id, "text": text}),
            expected_revision,
            revision + 1,
            by,
        )
        .map_err(|error| ProjectError::new(&error.code, &error.message))?;
        state = next;
        undone.push(Value::String(id.to_string()));
    }
    let stamp = next_timestamp(
        current
            .get("updated_at")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    let label = format!(
        "{}Undo Hermes change{}",
        if by == "hermes" { "Hermes: " } else { "" },
        if undone.len() > 1 { "s" } else { "" }
    );
    let envelope = json!({
        "schema": "studio.script/1",
        "project_id": project_id,
        "revision": revision + 1,
        "updated_at": stamp,
        "label": label,
        "by": by,
        "state": state
    });
    let payload = serde_json::to_vec(&envelope)
        .map_err(|_| ProjectError::new("invalid_script", "The script document is invalid"))?;
    let script_dir = directory.join("script");
    crate::atomic_write(&script_dir.join("script.json"), &payload, 0o600)
        .map_err(|_| ProjectError::new("script_unavailable", "script could not be saved"))?;
    crate::atomic_write(
        &script_dir.join(format!("script.json.r{}", revision + 1)),
        &payload,
        0o600,
    )
    .map_err(|_| ProjectError::new("script_unavailable", "script could not be saved"))?;
    let mut record = prune_review(record, &state);
    record["revision"] = Value::Number((revision + 1).into());
    let review_payload = serde_json::to_vec(&record)
        .map_err(|_| ProjectError::new("invalid_script", "review.json is invalid"))?;
    crate::atomic_write(&review_path(&directory), &review_payload, 0o600)
        .map_err(|_| ProjectError::new("script_unavailable", "review.json could not be saved"))?;
    Ok(json!({"saved": true, "revision": revision + 1, "undone": undone, "review": record}))
}

#[allow(clippy::too_many_arguments)]
pub fn import_script(
    home: &Path,
    project_id: &str,
    directory: Option<&str>,
    expected_revision: u64,
    format: &str,
    text: &str,
    name: &str,
    by: &str,
) -> Result<Value, ProjectError> {
    if format != "fountain" {
        return Err(ProjectError::new(
            "invalid_import",
            "Only Fountain import is ported yet",
        ));
    }
    let current = read_script(home, project_id, directory, "structured")?;
    let revision = current.get("revision").and_then(Value::as_u64).unwrap_or(0);
    if expected_revision != revision {
        return Err(ProjectError::new(
            "script_conflict",
            &format!("importing replaces the script and needs its current revision ({revision})"),
        ));
    }
    let (state, report) = if format == "fdx" {
        cineo_script::import_fdx(text, revision + 1, by)
            .map_err(|error| ProjectError::new(&error.code, &error.message))?
    } else if format == "fountain" {
        cineo_script::import_fountain(text, revision + 1, by)
    } else {
        return Err(ProjectError::new(
            "invalid_import",
            "format must be fountain or fdx",
        ));
    };
    let directory = resolve_directory(home, project_id, directory)?;
    let stamp = next_timestamp(
        current
            .get("updated_at")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    let label = format!(
        "{}import fountain{}",
        if by == "hermes" { "Hermes: " } else { "" },
        if name.is_empty() {
            String::new()
        } else {
            format!(" {name}")
        }
    );
    let envelope = json!({
        "schema": "studio.script/1",
        "project_id": project_id,
        "revision": revision + 1,
        "updated_at": stamp,
        "label": label,
        "by": by,
        "state": state
    });
    let payload = serde_json::to_vec(&envelope)
        .map_err(|_| ProjectError::new("invalid_script", "The script document is invalid"))?;
    let script_dir = directory.join("script");
    fs::create_dir_all(&script_dir).map_err(|_| {
        ProjectError::new("script_unavailable", "script folder could not be created")
    })?;
    crate::atomic_write(&script_dir.join("script.json"), &payload, 0o600)
        .map_err(|_| ProjectError::new("script_unavailable", "script could not be saved"))?;
    crate::atomic_write(
        &script_dir.join(format!("script.json.r{}", revision + 1)),
        &payload,
        0o600,
    )
    .map_err(|_| ProjectError::new("script_unavailable", "script could not be saved"))?;
    crate::atomic_write(
        &script_dir.join("script.fountain"),
        cineo_script::write_fountain(&state, false).as_bytes(),
        0o600,
    )
    .map_err(|_| ProjectError::new("script_unavailable", "script could not be saved"))?;
    Ok(json!({
        "saved": true,
        "revision": revision + 1,
        "imported": report,
        "order": state.get("order").cloned().unwrap_or(Value::Null),
        "numbers": Value::Object(cineo_script::scene_numbers(&state)),
        "aside": cineo_script::aside_ids(&state)
    }))
}

pub fn export_script(
    home: &Path,
    project_id: &str,
    directory: Option<&str>,
    format: &str,
    name: &str,
) -> Result<Value, ProjectError> {
    let current = read_script(home, project_id, directory, "structured")?;
    if !current
        .get("exists")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Err(ProjectError::new(
            "not_found",
            "the project has no script yet",
        ));
    }
    let state = current.get("state").cloned().unwrap_or(Value::Null);
    let revision = current.get("revision").and_then(Value::as_u64).unwrap_or(0);
    let text = match format {
        "fountain" => cineo_script::write_fountain(&state, false),
        "fdx" | "pdf" => {
            return Err(ProjectError::new(
                "invalid_export",
                &format!("{format} export is not ported yet"),
            ))
        }
        _ => {
            return Err(ProjectError::new(
                "invalid_import",
                "format must be fountain, fdx or pdf",
            ))
        }
    };
    let safe: String = (if name.is_empty() { "script" } else { name })
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | ' ' | '-') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let safe = safe
        .trim_matches([' ', '.', '-'])
        .chars()
        .take(120)
        .collect::<String>();
    let safe = if safe.is_empty() {
        "script".to_string()
    } else {
        safe
    };
    let filename = format!("{safe}-r{revision}.{format}");
    let directory = resolve_directory(home, project_id, directory)?;
    let folder = directory.join("exports/script");
    fs::create_dir_all(&folder).map_err(|_| {
        ProjectError::new("script_unavailable", "export folder could not be created")
    })?;
    crate::atomic_write(&folder.join(&filename), text.as_bytes(), 0o600).map_err(|_| {
        ProjectError::new("script_unavailable", "script export could not be written")
    })?;
    Ok(json!({
        "revision": revision,
        "format": format,
        "file": format!("exports/script/{filename}"),
        "bytes": text.len(),
        "not_exported": {}
    }))
}

pub fn script_revisions(
    home: &Path,
    project_id: &str,
    directory: Option<&str>,
) -> Result<Value, ProjectError> {
    let directory = resolve_directory(home, project_id, directory)?;
    let script_dir = directory.join("script");
    let current = read_script(home, project_id, directory.to_str(), "structured")?;
    let mut rows = Vec::new();
    if let Ok(entries) = fs::read_dir(&script_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let Some(number) = name
                .strip_prefix("script.json.r")
                .and_then(|value| value.parse::<u64>().ok())
            else {
                continue;
            };
            if let Ok(raw) = read_bounded(&entry.path(), 4 * 1024 * 1024) {
                if let Ok(envelope) = serde_json::from_str::<Value>(&raw) {
                    if envelope.get("revision").and_then(Value::as_u64) == Some(number) {
                        rows.push(json!({
                            "revision": number,
                            "updated_at": envelope.get("updated_at").cloned().unwrap_or(Value::Null),
                            "label": envelope.get("label").and_then(Value::as_str).unwrap_or(""),
                            "by": envelope.get("by").and_then(Value::as_str).unwrap_or("artist")
                        }));
                    }
                }
            }
        }
    }
    rows.sort_by_key(|row| {
        std::cmp::Reverse(row.get("revision").and_then(Value::as_u64).unwrap_or(0))
    });
    Ok(json!({
        "revision": current.get("revision").cloned().unwrap_or(Value::Number(0.into())),
        "revisions": rows
    }))
}

pub fn read_script_revision(
    home: &Path,
    project_id: &str,
    directory: Option<&str>,
    revision: u64,
    view: &str,
) -> Result<Value, ProjectError> {
    if revision == 0 {
        return Err(ProjectError::new(
            "invalid_op",
            "revision must be an integer >= 1",
        ));
    }
    let directory = resolve_directory(home, project_id, directory)?;
    let path = directory
        .join("script")
        .join(format!("script.json.r{revision}"));
    let raw = read_bounded(&path, 4 * 1024 * 1024).map_err(|_| {
        ProjectError::new(
            "revision_unknown",
            &format!("revision {revision} is not kept"),
        )
    })?;
    let envelope: Value = serde_json::from_str(&raw)
        .map_err(|_| ProjectError::new("invalid_script", "The script document is invalid"))?;
    if envelope.get("schema").and_then(Value::as_str) != Some("studio.script/1")
        || envelope.get("project_id").and_then(Value::as_str) != Some(project_id)
        || envelope.get("revision").and_then(Value::as_u64) != Some(revision)
    {
        return Err(ProjectError::new(
            "invalid_script",
            "The script document is invalid",
        ));
    }
    let state = envelope.get("state").cloned().unwrap_or(Value::Null);
    let mut answer = json!({
        "revision": revision,
        "updated_at": envelope.get("updated_at").cloned().unwrap_or(Value::Null),
        "label": envelope.get("label").and_then(Value::as_str).unwrap_or(""),
        "by": envelope.get("by").and_then(Value::as_str).unwrap_or("artist"),
        "derived": {"numbers": {}, "pages": {"total": 0}, "shots": [], "lines": [], "characters": []}
    });
    if view != "structured" {
        answer["fountain"] = Value::String(cineo_script::write_fountain(&state, false));
    }
    if view != "fountain" {
        answer["state"] = state;
    }
    Ok(answer)
}

fn resolve_directory(
    home: &Path,
    project_id: &str,
    directory: Option<&str>,
) -> Result<PathBuf, ProjectError> {
    let directory = match directory.filter(|value| !value.trim().is_empty()) {
        Some(directory) => PathBuf::from(directory),
        None => find_recent(home, project_id)?,
    };
    fs::canonicalize(directory)
        .map_err(|_| ProjectError::new("project_unavailable", "The project folder is unavailable"))
}

fn timeline_envelope(
    home: &Path,
    project_id: &str,
    directory: Option<&str>,
) -> Result<(Option<Value>, u64, Value), ProjectError> {
    let directory = resolve_directory(home, project_id, directory)?;
    let path = directory.join("state/timeline.json");
    let Ok(raw) = read_bounded(&path, 64 * 1024 * 1024) else {
        return Ok((None, 0, cineo_timeline::default_state()));
    };
    let envelope: Value = serde_json::from_str(&raw)
        .map_err(|_| ProjectError::new("invalid_timeline", "The timeline document is invalid"))?;
    if envelope.get("project_id").and_then(Value::as_str) != Some(project_id) {
        return Err(ProjectError::new(
            "invalid_timeline",
            "The timeline belongs to another project",
        ));
    }
    let revision = envelope
        .get("revision")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let state = envelope
        .get("state")
        .cloned()
        .unwrap_or_else(cineo_timeline::default_state);
    Ok((Some(envelope), revision, state))
}

fn timeline_schema(state: &Value) -> &'static str {
    let text = serde_json::to_string(state).unwrap_or_default();
    if text.contains("\"retime\"")
        || text.contains("\"transitions\":[{")
        || text.contains("\"frame\":{")
    {
        "studio.timeline/1.1"
    } else {
        "studio.timeline/1"
    }
}

#[allow(clippy::too_many_arguments)]
fn write_timeline_envelope(
    home: &Path,
    project_id: &str,
    directory: Option<&str>,
    expected_revision: u64,
    state: Value,
    label: &str,
    by: &str,
    reason: &str,
    request_id: Option<&str>,
) -> Result<Value, ProjectError> {
    if reason.chars().count() > 200 {
        return Err(ProjectError::new("invalid_timeline", "reason is too long"));
    }
    let directory = resolve_directory(home, project_id, directory)?;
    let (current, revision, before) = timeline_envelope(home, project_id, directory.to_str())?;
    if expected_revision != revision {
        return Err(ProjectError::new(
            "timeline_conflict",
            &format!("the timeline is at revision {revision}"),
        ));
    }
    if !state.get("timelines").is_some_and(Value::is_array) {
        return Err(ProjectError::new(
            "invalid_timeline",
            "timelines is missing",
        ));
    }
    let stamp = next_timestamp(
        current
            .as_ref()
            .and_then(|envelope| envelope.get("updated_at"))
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    let changes = cineo_timeline::changes_of(&before, &state);
    let envelope = json!({
        "schema": timeline_schema(&state),
        "project_id": project_id,
        "revision": revision + 1,
        "updated_at": stamp,
        "label": label,
        "by": by,
        "state": state,
        "changes": changes,
        "reason": reason
    });
    let payload = serde_json::to_vec(&envelope)
        .map_err(|_| ProjectError::new("invalid_timeline", "The timeline document is invalid"))?;
    let state_dir = directory.join("state");
    fs::create_dir_all(&state_dir).map_err(|_| {
        ProjectError::new(
            "timeline_unavailable",
            "timeline folder could not be created",
        )
    })?;
    crate::atomic_write(&state_dir.join("timeline.json"), &payload, 0o600)
        .map_err(|_| ProjectError::new("timeline_unavailable", "timeline could not be saved"))?;
    crate::atomic_write(
        &state_dir.join(format!("timeline.json.r{}", revision + 1)),
        &payload,
        0o600,
    )
    .map_err(|_| ProjectError::new("timeline_unavailable", "timeline could not be saved"))?;
    if let Some(request_id) = request_id {
        let requests_path = state_dir.join("timeline.requests.json");
        let mut entries: Vec<Value> = fs::read_to_string(&requests_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .and_then(|value| value.get("entries").and_then(Value::as_array).cloned())
            .unwrap_or_default();
        entries.retain(|entry| entry.get("request_id").and_then(Value::as_str) != Some(request_id));
        entries.push(json!({
            "request_id": request_id,
            "ops_sha256": "",
            "revision": revision + 1,
            "answer": {}
        }));
        let requests = json!({"schema": "studio.timeline-requests/1", "project_id": project_id, "entries": entries});
        if let Ok(bytes) = serde_json::to_vec(&requests) {
            let _ = crate::atomic_write(&requests_path, &bytes, 0o600);
        }
    }
    Ok(json!({
        "revision": revision + 1,
        "updated_at": stamp,
        "state": envelope["state"],
        "changes": changes
    }))
}

#[allow(clippy::too_many_arguments)]
pub fn write_timeline(
    home: &Path,
    project_id: &str,
    directory: Option<&str>,
    expected_revision: u64,
    state: Value,
    label: &str,
    by: &str,
    reason: &str,
) -> Result<Value, ProjectError> {
    let (before_envelope, _revision, before) = timeline_envelope(home, project_id, directory)?;
    let written = write_timeline_envelope(
        home,
        project_id,
        directory,
        expected_revision,
        state,
        label,
        by,
        reason,
        None,
    )?;
    let summary = cineo_timeline::summarize(&before, &written["state"]);
    let mut answer = json!({"revision": written["revision"], "updated_at": written["updated_at"]});
    if let Some(map) = summary.as_object() {
        for (key, value) in map {
            answer[key] = value.clone();
        }
    }
    let _ = before_envelope;
    Ok(answer)
}

#[allow(clippy::too_many_arguments)]
pub fn apply_timeline(
    home: &Path,
    project_id: &str,
    directory: Option<&str>,
    expected_revision: u64,
    ops: &[Value],
    label: &str,
    by: &str,
    reason: &str,
    request_id: Option<&str>,
    dry_run: bool,
) -> Result<Value, ProjectError> {
    let (_envelope, revision, before) = timeline_envelope(home, project_id, directory)?;
    if expected_revision != revision {
        return Err(ProjectError::new(
            "timeline_conflict",
            &format!("the timeline is at revision {revision}"),
        ));
    }
    let (after, results) = cineo_timeline::apply_ops(&before, ops, dry_run)
        .map_err(|error| ProjectError::new(&error.code, &error.message))?;
    let summary = cineo_timeline::summarize(&before, &after);
    if dry_run {
        let mut answer =
            json!({"dry_run": true, "revision": revision, "label": label, "results": results});
        if let Some(map) = summary.as_object() {
            for (key, value) in map {
                answer[key] = value.clone();
            }
        }
        return Ok(answer);
    }
    let written = write_timeline_envelope(
        home,
        project_id,
        directory,
        expected_revision,
        after.clone(),
        label,
        by,
        reason,
        request_id,
    )?;
    let summary = cineo_timeline::summarize(&before, &after);
    let mut answer = json!({
        "dry_run": false,
        "revision": written["revision"],
        "label": label,
        "results": results
    });
    if let Some(map) = summary.as_object() {
        for (key, value) in map {
            answer[key] = value.clone();
        }
    }
    Ok(answer)
}

fn read_bounded(path: &Path, limit: u64) -> Result<String, ()> {
    let metadata = fs::metadata(path).map_err(|_| ())?;
    if metadata.len() > limit || !metadata.is_file() {
        return Err(());
    }
    fs::read_to_string(path).map_err(|_| ())
}
