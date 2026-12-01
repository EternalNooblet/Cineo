//! Read-only project and recent-registry compatibility.
//!
//! The Python reference is authoritative until the write paths are ported.
//! This module deliberately reads the same files without touching them.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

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

fn read_bounded(path: &Path, limit: u64) -> Result<String, ()> {
    let metadata = fs::metadata(path).map_err(|_| ())?;
    if metadata.len() > limit || !metadata.is_file() {
        return Err(());
    }
    fs::read_to_string(path).map_err(|_| ())
}
