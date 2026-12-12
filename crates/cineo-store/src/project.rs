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
    pub(crate) fn new(code: &str, message: &str) -> Self {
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
    let mut state_value = state
        .get("state")
        .filter(|value| value.is_object())
        .cloned()
        .ok_or_else(|| ProjectError::new("project_invalid", "The project state is invalid"))?;
    if let Some(track) = state_value.get("musicTrack").and_then(Value::as_str) {
        let resolved = state_path_from_disk(track, &directory);
        state_value["musicTrack"] = Value::String(resolved);
    }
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

fn read_manifest(directory: &Path) -> Result<Value, ProjectError> {
    let manifest = read_bounded(&directory.join("project.json"), MAX_MANIFEST_BYTES)
        .and_then(|text| serde_json::from_str::<Value>(&text).map_err(|_| ()))
        .map_err(|_| ProjectError::new("project_invalid", "The project manifest is unavailable"))?;
    if manifest.get("schema").and_then(Value::as_str) != Some(MANIFEST_SCHEMA) {
        return Err(ProjectError::new(
            "project_invalid",
            "The project manifest is invalid",
        ));
    }
    Ok(manifest)
}

fn manifest_root_to_disk(value: &str, directory: &Path) -> String {
    if value.is_empty() {
        return value.to_string();
    }
    if Path::new(value).is_absolute() {
        return value.to_string();
    }
    let normalized = value.replace('\\', "/");
    let parts: Vec<&str> = normalized
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    if parts.is_empty() {
        return directory.to_string_lossy().to_string();
    }
    if parts.contains(&"..") {
        return value.to_string();
    }
    directory
        .join(parts.iter().collect::<PathBuf>())
        .to_string_lossy()
        .to_string()
}

fn manifest_roots(manifest: &Value, directory: &Path) -> Vec<String> {
    manifest
        .get("approved_roots")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|root| manifest_root_to_disk(root, directory))
        .collect()
}

fn state_output(directory: &Path) -> Option<String> {
    let text = read_bounded(&directory.join("state/shoot.json"), 4 * 1024 * 1024).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    let folder = value
        .get("state")
        .and_then(|state| state.get("outputFolder"))
        .and_then(Value::as_str)?;
    if folder.trim().is_empty() {
        None
    } else {
        Some(folder.to_string())
    }
}

/// The folders a project contributes to the approved-root resolver.
#[derive(Debug, Clone)]
pub struct ProjectFolders {
    pub directory: PathBuf,
    pub approved_roots: Vec<String>,
    pub output_folder: PathBuf,
    pub media_folder: PathBuf,
}

/// Read the manifest folders of one project (absolute, relative roots resolved
/// against the project folder) plus its output and media folder paths.
/// A relative root that tries to leave the project folder makes the manifest
/// invalid, exactly as `_root_from_disk` does in the Python reference.
pub fn project_folders(
    directory: &Path,
    expected_id: &str,
) -> Result<ProjectFolders, ProjectError> {
    let directory = fs::canonicalize(directory).map_err(|_| {
        ProjectError::new("project_unavailable", "The project folder is unavailable")
    })?;
    let manifest = read_manifest(&directory)?;
    if manifest.get("project_id").and_then(Value::as_str) != Some(expected_id) {
        return Err(ProjectError::new(
            "project_invalid",
            "The project identity does not match",
        ));
    }
    let stored = manifest
        .get("approved_roots")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ProjectError::new("project_invalid", "manifest approved roots are invalid")
        })?;
    if stored.len() > 64 {
        return Err(ProjectError::new(
            "project_invalid",
            "manifest approved roots are invalid",
        ));
    }
    let mut approved_roots = Vec::with_capacity(stored.len());
    for root in stored {
        let value = root.as_str().ok_or_else(|| {
            ProjectError::new("project_invalid", "manifest approved roots are invalid")
        })?;
        if value.is_empty() || value.chars().count() > 32767 || value.contains('\0') {
            return Err(ProjectError::new(
                "project_invalid",
                "manifest approved roots are invalid",
            ));
        }
        let text = value.replace('\\', "/");
        let absolute = Path::new(value).is_absolute()
            || text.starts_with('/')
            || (text.len() >= 2
                && text.as_bytes()[0].is_ascii_alphabetic()
                && text.as_bytes()[1] == b':');
        if absolute {
            approved_roots.push(value.to_string());
            continue;
        }
        let parts: Vec<&str> = text
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
            .collect();
        if parts.contains(&"..") {
            return Err(ProjectError::new(
                "project_invalid",
                "manifest approved roots are invalid",
            ));
        }
        let folder = if parts.is_empty() {
            directory.clone()
        } else {
            directory.join(parts.iter().collect::<PathBuf>())
        };
        approved_roots.push(folder.to_string_lossy().to_string());
    }
    let legacy = state_output(&directory);
    let (output_folder, _default) = output_folder(&manifest, &directory, legacy.as_deref());
    Ok(ProjectFolders {
        directory: directory.clone(),
        approved_roots,
        output_folder,
        media_folder: directory.join("media"),
    })
}

pub fn output_folder(
    manifest: &Value,
    directory: &Path,
    state_output: Option<&str>,
) -> (PathBuf, bool) {
    let default_folder = directory.join("output");
    if let Some(stored) = manifest
        .get("output_folder")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
    {
        let candidate = PathBuf::from(stored);
        let folder = if candidate.is_absolute() {
            candidate
        } else {
            directory.join(candidate)
        };
        let default = folder == default_folder;
        return (folder, default);
    }
    if let Some(folder) = state_output
        .map(str::trim)
        .filter(|value| !value.is_empty() && Path::new(value).is_absolute())
    {
        return (PathBuf::from(folder), false);
    }
    (default_folder, true)
}

/// The extra fields `POST /projects/state` answers: folders, output, offline roots
/// and the naming rule.
pub fn approved_roots(directory: &Path, project_id: &str) -> Result<Vec<String>, ProjectError> {
    let directory = fs::canonicalize(directory).map_err(|_| {
        ProjectError::new("project_unavailable", "The project folder is unavailable")
    })?;
    let manifest = read_manifest(&directory)?;
    if manifest.get("project_id").and_then(Value::as_str) != Some(project_id) {
        return Err(ProjectError::new(
            "project_invalid",
            "The project identity does not match",
        ));
    }
    Ok(manifest_roots(&manifest, &directory))
}

pub fn project_state_extras(directory: &Path, project_id: &str) -> Result<Value, ProjectError> {
    let manifest = read_manifest(directory)?;
    if manifest.get("project_id").and_then(Value::as_str) != Some(project_id) {
        return Err(ProjectError::new(
            "project_invalid",
            "The project identity does not match",
        ));
    }
    let name = manifest
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("Project");
    let roots = manifest_roots(&manifest, directory);
    let legacy = state_output(directory);
    let (output, output_default) = output_folder(&manifest, directory, legacy.as_deref());
    let offline: Vec<String> = roots
        .iter()
        .filter(|root| !Path::new(root).is_dir())
        .cloned()
        .collect();
    let mut approved = roots.clone();
    if output.is_dir() {
        let text = output.to_string_lossy().to_string();
        if !approved.contains(&text) {
            approved.push(text);
        }
    }
    let naming = crate::naming::public(directory, Some(output.as_path()), name);
    Ok(json!({
        "project_folder": directory.to_string_lossy(),
        "output_folder": output.to_string_lossy(),
        "output_folder_default": output_default,
        "approved_roots": approved,
        "offline_roots": offline,
        "name_template": naming["name_template"],
        "name_template_default": naming["name_template_default"],
        "name_example": naming["name_example"],
        "name_tokens": naming["name_tokens"]
    }))
}

pub fn write_metadata(
    directory: &Path,
    project_id: &str,
    expected_revision: u64,
    name: &str,
    approved_roots: &[String],
) -> Result<Value, ProjectError> {
    use std::sync::Mutex;
    static WRITE_LOCK: Mutex<()> = Mutex::new(());
    let _guard = WRITE_LOCK.lock().map_err(|_| {
        ProjectError::new(
            "project_unavailable",
            "The project write lock is unavailable",
        )
    })?;
    let directory = fs::canonicalize(directory).map_err(|_| {
        ProjectError::new("project_unavailable", "The project folder is unavailable")
    })?;
    let mut manifest = read_manifest(&directory)?;
    if manifest.get("project_id").and_then(Value::as_str) != Some(project_id) {
        return Err(ProjectError::new(
            "project_invalid",
            "The project identity does not match",
        ));
    }
    if manifest.get("revision").and_then(Value::as_u64) != Some(expected_revision) {
        return Err(ProjectError::new(
            "project_conflict",
            "The project changed meanwhile",
        ));
    }
    if name != name.trim() || name.is_empty() || name.chars().count() > 120 {
        return Err(ProjectError::new(
            "invalid_project",
            "project name is invalid",
        ));
    }
    if name.chars().any(|ch| ch.is_control()) {
        return Err(ProjectError::new(
            "invalid_project",
            "project name is invalid",
        ));
    }
    if approved_roots.len() > 64 {
        return Err(ProjectError::new(
            "invalid_project",
            "approved roots are invalid",
        ));
    }
    let mut normalized: Vec<String> = Vec::new();
    let mut identities: Vec<PathBuf> = Vec::new();
    for root in approved_roots {
        if root.is_empty() || root.chars().count() > 32767 {
            return Err(ProjectError::new(
                "invalid_project",
                "approved roots are invalid",
            ));
        }
        let canonical = fs::canonicalize(root)
            .map_err(|_| ProjectError::new("invalid_project", "approved roots are invalid"))?;
        if !canonical.is_dir() {
            return Err(ProjectError::new(
                "invalid_project",
                "approved roots are invalid",
            ));
        }
        if identities.contains(&canonical) {
            return Err(ProjectError::new(
                "invalid_project",
                "approved roots are not unique",
            ));
        }
        identities.push(canonical.clone());
        normalized.push(root_to_disk(&canonical, &directory));
    }
    let previous_updated = manifest
        .get("updated_at")
        .and_then(Value::as_str)
        .unwrap_or("");
    let updated_at = next_timestamp(previous_updated);
    manifest["name"] = Value::String(name.to_string());
    manifest["approved_roots"] = Value::Array(
        normalized
            .iter()
            .map(|root| Value::String(root.clone()))
            .collect(),
    );
    manifest["revision"] = Value::from(expected_revision + 1);
    manifest["updated_at"] = Value::String(updated_at.clone());
    let payload = serde_json::to_vec(&manifest)
        .map_err(|_| ProjectError::new("project_invalid", "The project manifest is invalid"))?;
    crate::atomic_write(&directory.join("project.json"), &payload, 0o600).map_err(|_| {
        ProjectError::new(
            "project_io_failed",
            "The project manifest could not be written",
        )
    })?;
    Ok(json!({
        "project_id": project_id,
        "name": name,
        "revision": expected_revision + 1,
        "created_at": manifest.get("created_at").cloned().unwrap_or(Value::Null),
        "updated_at": updated_at
    }))
}

pub fn write_output_folder(
    directory: &Path,
    project_id: &str,
    folder: Option<&str>,
) -> Result<Value, ProjectError> {
    use std::sync::Mutex;
    static WRITE_LOCK: Mutex<()> = Mutex::new(());
    let _guard = WRITE_LOCK.lock().map_err(|_| {
        ProjectError::new(
            "project_unavailable",
            "The project write lock is unavailable",
        )
    })?;
    let directory = fs::canonicalize(directory).map_err(|_| {
        ProjectError::new("project_unavailable", "The project folder is unavailable")
    })?;
    let mut manifest = read_manifest(&directory)?;
    if manifest.get("project_id").and_then(Value::as_str) != Some(project_id) {
        return Err(ProjectError::new(
            "project_invalid",
            "The project identity does not match",
        ));
    }
    let stored = match folder.map(str::trim).filter(|value| !value.is_empty()) {
        None => {
            let output = directory.join("output");
            fs::create_dir_all(&output).map_err(|_| {
                ProjectError::new(
                    "project_io_failed",
                    "The output folder could not be created",
                )
            })?;
            "output".to_string()
        }
        Some(folder) => {
            let chosen = fs::canonicalize(folder).map_err(|_| {
                ProjectError::new("invalid_project", "The output folder does not exist")
            })?;
            if !chosen.is_dir() {
                return Err(ProjectError::new(
                    "invalid_project",
                    "The output folder does not exist",
                ));
            }
            root_to_disk(&chosen, &directory)
        }
    };
    let previous_updated = manifest
        .get("updated_at")
        .and_then(Value::as_str)
        .unwrap_or("");
    let updated_at = next_timestamp(previous_updated);
    let revision = manifest
        .get("revision")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    manifest["output_folder"] = Value::String(stored);
    manifest["revision"] = Value::from(revision + 1);
    manifest["updated_at"] = Value::String(updated_at);
    let payload = serde_json::to_vec(&manifest)
        .map_err(|_| ProjectError::new("project_invalid", "The project manifest is invalid"))?;
    crate::atomic_write(&directory.join("project.json"), &payload, 0o600).map_err(|_| {
        ProjectError::new(
            "project_io_failed",
            "The project manifest could not be written",
        )
    })?;
    Ok(manifest)
}

pub fn rename_project(
    directory: &Path,
    project_id: &str,
    name: &str,
) -> Result<Value, ProjectError> {
    let directory = fs::canonicalize(directory).map_err(|_| {
        ProjectError::new("project_unavailable", "The project folder is unavailable")
    })?;
    let manifest = read_manifest(&directory)?;
    if manifest.get("project_id").and_then(Value::as_str) != Some(project_id) {
        return Err(ProjectError::new(
            "project_invalid",
            "The project identity does not match",
        ));
    }
    let current_name = manifest
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("Project");
    let revision = manifest
        .get("revision")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if current_name != name {
        let roots = manifest_roots(&manifest, &directory);
        write_metadata(&directory, project_id, revision, name, &roots)?;
    }
    Ok(json!({
        "project_id": project_id,
        "name": name,
        "revision": if current_name == name { revision } else { revision + 1 },
        "folder_renamed": false
    }))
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

fn read_timeline_envelope(path: &Path, project_id: &str) -> Result<Value, ProjectError> {
    let raw = read_bounded(path, 64 * 1024 * 1024)
        .map_err(|_| ProjectError::new("invalid_timeline", "The timeline document is invalid"))?;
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
    if !envelope.get("state").is_some_and(Value::is_object) {
        return Err(ProjectError::new(
            "invalid_timeline",
            "The timeline document is invalid",
        ));
    }
    Ok(envelope)
}

fn timeline_revision_row(envelope: &Value) -> Value {
    let mut row = json!({
        "revision": envelope.get("revision").and_then(Value::as_u64).unwrap_or(0),
        "updated_at": envelope.get("updated_at").cloned().unwrap_or(Value::Null),
        "label": envelope.get("label").and_then(Value::as_str).unwrap_or(""),
        "by": envelope.get("by").and_then(Value::as_str).unwrap_or("artist")
    });
    if let Some(reason) = envelope.get("reason") {
        row["reason"] = reason.clone();
    }
    if let Some(changes) = envelope
        .get("changes")
        .and_then(|changes| changes.get("counts"))
    {
        row["changes"] = changes.clone();
    }
    row
}

pub fn timeline_revisions(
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
    read_project(&directory, Some(project_id))?;
    let directory_text = directory.to_string_lossy().to_string();
    let current = read_timeline(home, project_id, Some(&directory_text))?;
    let mut revisions = Vec::new();
    if let Ok(entries) = fs::read_dir(directory.join("state")) {
        let mut files: Vec<(u64, PathBuf)> = entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name();
                let name = name.to_str()?;
                let number = name.strip_prefix("timeline.json.r")?;
                if number.is_empty()
                    || number.starts_with('0')
                    || !number.bytes().all(|b| b.is_ascii_digit())
                {
                    return None;
                }
                Some((number.parse().ok()?, entry.path()))
            })
            .collect();
        files.sort_by_key(|(number, _)| *number);
        for (number, path) in files {
            let envelope = read_timeline_envelope(&path, project_id)?;
            if envelope.get("revision").and_then(Value::as_u64) != Some(number) {
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("timeline");
                return Err(ProjectError::new(
                    "invalid_timeline",
                    &format!(
                        "{name} holds revision {}",
                        envelope
                            .get("revision")
                            .and_then(Value::as_u64)
                            .unwrap_or(0)
                    ),
                ));
            }
            revisions.push(timeline_revision_row(&envelope));
        }
    }
    Ok(json!({
        "revision": current.get("revision").and_then(Value::as_u64).unwrap_or(0),
        "revisions": revisions
    }))
}

pub fn read_timeline_revision(
    home: &Path,
    project_id: &str,
    directory: Option<&str>,
    revision: u64,
) -> Result<Value, ProjectError> {
    if revision < 1 {
        return Err(ProjectError::new(
            "invalid_timeline",
            "revision must be an integer >= 1",
        ));
    }
    let directory = match directory.filter(|value| !value.trim().is_empty()) {
        Some(directory) => PathBuf::from(directory),
        None => find_recent(home, project_id)?,
    };
    let directory = fs::canonicalize(directory).map_err(|_| {
        ProjectError::new("project_unavailable", "The project folder is unavailable")
    })?;
    read_project(&directory, Some(project_id))?;
    let path = directory
        .join("state")
        .join(format!("timeline.json.r{revision}"));
    if !path.exists() {
        return Err(ProjectError::new(
            "revision_unknown",
            &format!("revision {revision} is not kept"),
        ));
    }
    let envelope = read_timeline_envelope(&path, project_id)?;
    if envelope.get("revision").and_then(Value::as_u64) != Some(revision) {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("timeline");
        return Err(ProjectError::new(
            "invalid_timeline",
            &format!(
                "{name} holds revision {}",
                envelope
                    .get("revision")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
            ),
        ));
    }
    let mut answer = json!({
        "exists": true,
        "revision": envelope.get("revision").and_then(Value::as_u64).unwrap_or(0),
        "updated_at": envelope.get("updated_at").cloned().unwrap_or(Value::Null),
        "label": envelope.get("label").and_then(Value::as_str).unwrap_or(""),
        "by": envelope.get("by").and_then(Value::as_str).unwrap_or("artist"),
        "state": envelope.get("state").cloned().unwrap_or(Value::Null)
    });
    for key in ["reason", "changes"] {
        if let Some(value) = envelope.get(key) {
            answer[key] = value.clone();
        }
    }
    Ok(answer)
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
    let mut state = state;
    if let Some(track) = state.get("musicTrack").and_then(Value::as_str) {
        let stored = state_path_to_disk(track, &directory);
        state["musicTrack"] = Value::String(stored);
    }
    // The reference validates every shoot-state write against the v2.0
    // renderer allowlist, and mirrors the manifest's approved folders into the
    // state (the same folders in another spelling are the same mirror).
    let roots = approved_roots(&directory, project_id)?;
    mirror_manifest_roots(&mut state, &roots);
    let next_revision = expected_revision + 1;
    let updated_at = next_timestamp(current.updated_at.as_deref().unwrap_or(""));
    let envelope = json!({
        "schema": STATE_SCHEMA,
        "project_id": project_id,
        "revision": next_revision,
        "updated_at": updated_at,
        "state": state.clone()
    });
    crate::state::validate_state_v20(project_id, &roots, &envelope)?;
    let mut current_on_disk = current.state.clone();
    if let Some(track) = current_on_disk.get("musicTrack").and_then(Value::as_str) {
        let stored = state_path_to_disk(track, &directory);
        current_on_disk["musicTrack"] = Value::String(stored);
    }
    if current_on_disk == state {
        return Ok(current);
    }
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

/// The reference's `_mirror_manifest_roots`: the Shoot mirror may name the
/// manifest's folders in another spelling (a typed path or an agent's); the
/// same folders in the same order are the same mirror, so it is stored in the
/// manifest's own form. Anything else is left as sent and fails the mirror
/// check as before.
fn mirror_manifest_roots(state: &mut Value, roots: &[String]) {
    let Some(array) = state.get_mut("approvedRoots").and_then(Value::as_array_mut) else {
        return;
    };
    if array.len() != roots.len() {
        return;
    }
    let same = array.iter().zip(roots.iter()).all(|(left, right)| {
        let Some(text) = left.as_str() else {
            return false;
        };
        match (fs::canonicalize(text), fs::canonicalize(right)) {
            (Ok(left), Ok(right)) => left == right,
            _ => false,
        }
    });
    if same {
        for (slot, root) in array.iter_mut().zip(roots.iter()) {
            *slot = Value::String(root.clone());
        }
    }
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

fn state_path_from_disk(value: &str, directory: &Path) -> String {
    if value.is_empty() || Path::new(value).is_absolute() {
        return value.to_string();
    }
    let normalized = value.replace('\\', "/");
    let parts: Vec<&str> = normalized
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    if parts.is_empty() {
        return directory.to_string_lossy().to_string();
    }
    if parts.contains(&"..") {
        return value.to_string();
    }
    directory
        .join(parts.iter().collect::<PathBuf>())
        .to_string_lossy()
        .to_string()
}

fn state_path_to_disk(value: &str, directory: &Path) -> String {
    if value.is_empty() || !Path::new(value).is_absolute() {
        return value.to_string();
    }
    let stored = root_to_disk(Path::new(value), directory);
    if stored == "." {
        value.to_string()
    } else {
        stored
    }
}

fn root_to_disk(root: &Path, directory: &Path) -> String {
    let base = fs::canonicalize(directory).unwrap_or_else(|_| directory.to_path_buf());
    let target = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if let Ok(relative) = target.strip_prefix(&base) {
        if relative.as_os_str().is_empty() {
            ".".to_string()
        } else {
            relative.to_string_lossy().replace('\\', "/")
        }
    } else {
        target.to_string_lossy().to_string()
    }
}

pub fn create_project(
    home: &Path,
    target: &Path,
    name: &str,
) -> Result<ProjectSnapshot, ProjectError> {
    create_project_with_roots(home, target, name, &[])
}

pub fn create_project_with_roots(
    home: &Path,
    target: &Path,
    name: &str,
    approved_roots: &[String],
) -> Result<ProjectSnapshot, ProjectError> {
    create_project_inner(home, target, name, approved_roots, None)
}

/// Create a project whose shoot state is COPIED from another project's state
/// (the reference's `copy_state`): the copied state keeps its content but its
/// queues, outgoing job and submit marker are reset, its approved roots are
/// the new project's, and the whole envelope is validated as the v2.0 state —
/// a copy that does not validate is rejected (`invalid_project`), the project
/// is never created half-way.
pub fn create_project_with_copy(
    home: &Path,
    target: &Path,
    name: &str,
    approved_roots: &[String],
    copy_state: Option<&Value>,
) -> Result<ProjectSnapshot, ProjectError> {
    create_project_inner(home, target, name, approved_roots, copy_state)
}

fn create_project_inner(
    home: &Path,
    target: &Path,
    name: &str,
    approved_roots: &[String],
    copy_state: Option<&Value>,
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
    let roots: Vec<String> = approved_roots
        .iter()
        .map(|root| {
            fs::canonicalize(root)
                .unwrap_or_else(|_| PathBuf::from(root))
                .to_string_lossy()
                .to_string()
        })
        .collect();
    let stored_roots: Vec<String> = roots
        .iter()
        .map(|root| root_to_disk(Path::new(root), &target))
        .collect();
    let project_id = format!("prj_{}", random_hex(16));
    let timestamp = now_timestamp();
    let manifest = json!({
        "schema": MANIFEST_SCHEMA,
        "project_id": project_id,
        "name": name,
        "revision": 1,
        "created_at": timestamp,
        "updated_at": timestamp,
        "approved_roots": stored_roots
    });
    let state = match copy_state {
        None => default_state_with_roots(&roots),
        Some(copy) => {
            // The copied state keeps its content; the new project owns its
            // roots, queues, outgoing job and submit marker.
            let Some(candidate) = copy.as_object() else {
                return Err(ProjectError::new("invalid_project", "copy state is invalid"));
            };
            let mut candidate = candidate.clone();
            candidate.insert("approvedRoots".into(), json!(roots));
            candidate.insert("jobs".into(), json!([]));
            candidate.insert("pending".into(), json!([]));
            candidate.insert("outgoing".into(), Value::Null);
            candidate.insert("heldQueue".into(), json!([]));
            candidate.insert("lastSubmitAt".into(), json!(0));
            let envelope = json!({
                "schema": STATE_SCHEMA,
                "project_id": project_id,
                "revision": 1,
                "updated_at": timestamp,
                "state": candidate
            });
            crate::state::validate_state_v20(&project_id, &roots, &envelope)?;
            // Validation proved the state is an object; take it as written.
            envelope
                .get("state")
                .cloned()
                .filter(Value::is_object)
                .ok_or_else(|| ProjectError::new("invalid_project", "copy state is invalid"))?
        }
    };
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

fn default_state_with_roots(roots: &[String]) -> Value {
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
        "approvedRoots": roots,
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

fn sample_audio_facts(path: &Path, rate: &Value) -> (u64, u64, u64) {
    let num = rate.get("num").and_then(Value::as_u64).unwrap_or(24);
    let den = rate.get("den").and_then(Value::as_u64).unwrap_or(1);
    let probe = std::env::var("FFPROBE_PATH").unwrap_or_else(|_| "ffprobe".to_string());
    let output = std::process::Command::new(probe)
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=sample_rate,channels,duration",
            "-of",
            "json",
        ])
        .arg(path)
        .output();
    if let Ok(output) = output {
        if output.status.success() {
            if let Ok(value) = serde_json::from_slice::<Value>(&output.stdout) {
                let stream = value
                    .get("streams")
                    .and_then(Value::as_array)
                    .and_then(|items| items.first());
                if let Some(stream) = stream {
                    let sample_rate = stream
                        .get("sample_rate")
                        .and_then(Value::as_str)
                        .and_then(|text| text.parse::<u64>().ok());
                    let channels = stream.get("channels").and_then(Value::as_u64);
                    let duration = stream
                        .get("duration")
                        .and_then(Value::as_str)
                        .and_then(|text| text.parse::<f64>().ok());
                    if let (Some(sample_rate), Some(channels), Some(duration)) =
                        (sample_rate, channels, duration)
                    {
                        let samples = (duration * sample_rate as f64).round() as u64;
                        let frames = samples * num / (sample_rate * den);
                        if frames >= 1 {
                            return (frames, sample_rate, channels);
                        }
                    }
                }
            }
        }
    }
    (576, 44100, 1)
}

fn copy_sample_file(source: &Path, target: &Path, rel: &str) -> Result<PathBuf, ProjectError> {
    let destination = target.join(rel);
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent).map_err(|_| {
            ProjectError::new(
                "sample_folder_unavailable",
                "The sample media could not be copied.",
            )
        })?;
    }
    fs::copy(source.join(rel), &destination).map_err(|_| {
        ProjectError::new(
            "sample_folder_unavailable",
            "The sample media could not be copied.",
        )
    })?;
    Ok(destination)
}

fn remove_sample_recent(home: &Path, project_id: &str) {
    let Some(path) = recent_registry(home) else {
        return;
    };
    let Ok(raw) = fs::read_to_string(&path) else {
        return;
    };
    let Ok(Value::Array(entries)) = serde_json::from_str::<Value>(&raw) else {
        return;
    };
    let kept: Vec<Value> = entries
        .into_iter()
        .filter(|entry| entry.get("project_id").and_then(Value::as_str) != Some(project_id))
        .collect();
    if let Ok(bytes) = serde_json::to_vec(&Value::Array(kept)) {
        let _ = crate::atomic_write(&path, &bytes, 0o600);
    }
}

fn sample_folder_is_ours(target: &Path) -> bool {
    let Ok(entries) = fs::read_dir(target) else {
        return false;
    };
    entries.flatten().all(|entry| {
        matches!(
            entry.file_name().to_str(),
            Some("project.json" | "state" | "script" | "clips" | "sound" | "pictures")
        )
    })
}

fn rollback_sample(home: &Path, target: &Path, project_id: &str) {
    remove_sample_recent(home, project_id);
    if sample_folder_is_ours(target) {
        let _ = fs::remove_dir_all(target);
    }
}

fn build_sample(
    home: &Path,
    source: &Path,
    target: &Path,
    manifest: &Value,
    created_id: &mut Option<String>,
) -> Result<Value, ProjectError> {
    use sha2::{Digest, Sha256};
    let name = target
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("Sample film");
    let roots = vec![target.to_string_lossy().to_string()];
    let project = create_project_with_roots(home, target, name, &roots)?;
    let project_id = project.project_id.clone();
    *created_id = Some(project_id.clone());
    let directory = target.to_str().ok_or_else(|| {
        ProjectError::new(
            "sample_folder_unavailable",
            "The sample folder could not be made.",
        )
    })?;
    let script_rel = manifest
        .get("script")
        .and_then(Value::as_str)
        .unwrap_or("script.fountain");
    let script_text = fs::read_to_string(source.join(script_rel)).map_err(|_| {
        ProjectError::new(
            "sample_unavailable",
            "The sample script is not part of this install.",
        )
    })?;
    let imported = import_script(
        home,
        &project_id,
        Some(directory),
        0,
        "fountain",
        &script_text,
        script_rel,
        "artist",
    )?;
    let scenes = imported
        .get("order")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let rate = manifest
        .get("rate")
        .cloned()
        .unwrap_or_else(|| json!({"num": 24, "den": 1}));
    let format = manifest
        .get("format")
        .cloned()
        .unwrap_or_else(|| json!({"width": 1280, "height": 720}));
    let shots = manifest
        .get("shots")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut items = Vec::new();
    for (index, shot) in shots.iter().enumerate() {
        let rel = shot.get("clip").and_then(Value::as_str).unwrap_or("");
        if rel.is_empty() {
            continue;
        }
        let destination = copy_sample_file(source, target, rel)?;
        let digest = hex::encode(Sha256::digest(fs::read(&destination).unwrap_or_default()));
        items.push(json!({
            "id": format!("c{}", index + 1),
            "type": "clip",
            "duration_frames": shot.get("duration_frames").and_then(Value::as_u64).unwrap_or(96),
            "source": {"kind": "media", "ref": format!("file:{digest}")},
            "source_in_frame": 0,
            "source_rate": rate,
            "media_info": {
                "frames": shot.get("duration_frames").and_then(Value::as_u64).unwrap_or(96),
                "width": format.get("width").and_then(Value::as_u64).unwrap_or(1280),
                "height": format.get("height").and_then(Value::as_u64).unwrap_or(720),
                "has_audio": false
            },
            "audio": "off",
            "enabled": true,
            "label": shot.get("label").and_then(Value::as_str).unwrap_or(rel),
            "note": "",
            "anchors": {"in": null, "out": null}
        }));
    }
    let music_rel = manifest.get("music").and_then(Value::as_str).unwrap_or("");
    let mut music = None;
    if !music_rel.is_empty() {
        let destination = copy_sample_file(source, target, music_rel)?;
        let (frames, sample_rate, channels) = sample_audio_facts(&destination, &rate);
        let digest = hex::encode(Sha256::digest(fs::read(&destination).unwrap_or_default()));
        music = Some((frames, sample_rate, channels, digest));
    }
    let mut storyboard = 0_usize;
    let mut picture_jobs: Vec<Option<String>> = vec![None; shots.len()];
    for (index, shot) in shots.iter().enumerate() {
        let rel = shot.get("picture").and_then(Value::as_str).unwrap_or("");
        if rel.is_empty() {
            continue;
        }
        let data = match fs::read(source.join(rel)) {
            Ok(data) => data,
            Err(_) => {
                let _ = copy_sample_file(source, target, rel);
                continue;
            }
        };
        let operation = format!("{project_id}|sample|{index}");
        let operation_id = format!(
            "imgop_{}",
            &hex::encode(Sha256::digest(operation.as_bytes()))[..32]
        );
        let file_name = Path::new(rel)
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or(rel);
        match cineo_media::import_image(
            home,
            &format!("film_owner:{project_id}"),
            &operation_id,
            &data,
            file_name,
        ) {
            Ok((job, _)) => {
                picture_jobs[index] = Some(job.image_producer_job_id);
                storyboard += 1;
            }
            Err(_) => {
                let _ = copy_sample_file(source, target, rel);
            }
        }
    }
    let mut state = cineo_timeline::default_state();
    state["timelines"][0]["format"]["width"] =
        format.get("width").cloned().unwrap_or(Value::from(1280));
    state["timelines"][0]["format"]["height"] =
        format.get("height").cloned().unwrap_or(Value::from(720));
    state["timelines"][0]["rate"] = rate.clone();
    state["timelines"][0]["tracks"][0]["items"] = Value::Array(items);
    let mut written = write_timeline(
        home,
        &project_id,
        Some(directory),
        0,
        state.clone(),
        "Sample film opened",
        "artist",
        "",
    )?;
    let mut revision = written.get("revision").and_then(Value::as_u64).unwrap_or(1);
    if let Some((frames, sample_rate, channels, digest)) = music {
        let tracks = state["timelines"][0]["tracks"]
            .as_array_mut()
            .expect("tracks");
        tracks.push(json!({
            "id": "A1", "kind": "audio", "role": "music", "gain_db": 0, "mute": false, "solo": false,
            "locked": false,
            "items": [{
                "id": "a1", "type": "clip", "duration_frames": frames,
                "source": {"kind": "media", "ref": format!("file:{digest}")},
                "source_in_frame": 0, "source_rate": rate,
                "media_info": {"frames": frames, "sample_rate": sample_rate, "channels": channels},
                "record_start_frame": 0, "gain_db": 0, "fade_in_frames": 0, "fade_out_frames": 0,
                "enabled": true, "label": Path::new(music_rel).file_name().and_then(|name| name.to_str()).unwrap_or(music_rel), "note": ""
            }]
        }));
        written = write_timeline(
            home,
            &project_id,
            Some(directory),
            revision,
            state,
            "Add 1 sound to A1",
            "artist",
            "",
        )?;
        revision = written
            .get("revision")
            .and_then(Value::as_u64)
            .unwrap_or(revision + 1);
    }
    let script = read_script(home, &project_id, Some(directory), "structured")?;
    let script_state = script.get("state").cloned().unwrap_or(Value::Null);
    let mut elements = cineo_plan::empty_elements();
    cineo_plan::seed_elements(
        &mut elements,
        &cineo_plan::script_characters(&script_state),
        &cineo_plan::script_places(&script_state),
    );
    elements["revision"] = Value::from(1);
    crate::atomic_write(
        &target.join("state/elements.json"),
        &serde_json::to_vec(&elements)
            .map_err(|_| ProjectError::new("planning_unavailable", "The elements are invalid"))?,
        0o600,
    )
    .map_err(|_| ProjectError::new("planning_unavailable", "The elements could not be saved"))?;
    let mut changes = Vec::new();
    let mut manifest_index = 0_usize;
    for scene_id in script_state
        .get("order")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        let shots_in_scene = script_state
            .get("scenes")
            .and_then(|value| value.get(scene_id))
            .and_then(|value| value.get("shots"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for shot_id in shots_in_scene.iter().filter_map(Value::as_str) {
            let shot = shots.get(manifest_index);
            let mut change = json!({
                "shot": shot_id,
                "details": shot
                    .and_then(|value| value.get("details"))
                    .cloned()
                    .unwrap_or_else(|| json!({})),
                "pictures": []
            });
            if let Some(job_id) = picture_jobs.get(manifest_index).and_then(Option::as_deref) {
                change["pictures"] = json!([{"item": job_id, "role": "storyboard"}]);
            }
            changes.push(change);
            manifest_index += 1;
        }
    }
    let mut plan = cineo_plan::empty_shot_plan();
    let at = next_timestamp("");
    cineo_plan::apply_shot_plan(&mut plan, &changes, None, "artist", &at)
        .map_err(|error| ProjectError::new(&error.code, &error.message))?;
    plan["revision"] = Value::from(1);
    let mut previz = cineo_plan::empty_previz();
    let mut previz_cameras = 0_usize;
    for scene_id in script_state
        .get("order")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        let cameras = cineo_plan::block_scene(
            &mut previz,
            &mut plan,
            scene_id,
            &script_state,
            Some(&elements),
            "artist",
            &at,
        )
        .map_err(|error| ProjectError::new(&error.code, &error.message))?;
        previz_cameras += cameras.len();
    }
    if previz
        .get("proposals")
        .and_then(Value::as_array)
        .is_some_and(|proposals| !proposals.is_empty())
    {
        if let Some(proposals) = previz.get_mut("proposals").and_then(Value::as_array_mut) {
            for proposal in proposals {
                if proposal.get("state").and_then(Value::as_str) == Some("open") {
                    proposal["state"] = Value::String("accepted".to_string());
                }
            }
        }
        if let Some(revision) = previz.get("revision").and_then(Value::as_u64) {
            previz["revision"] = Value::from(revision + 1);
        }
    }
    let state_dir = target.join("state");
    crate::atomic_write(
        &state_dir.join("shot-plan.json"),
        &serde_json::to_vec(&plan)
            .map_err(|_| ProjectError::new("planning_unavailable", "The plan is invalid"))?,
        0o600,
    )
    .map_err(|_| ProjectError::new("planning_unavailable", "The plan could not be saved"))?;
    crate::atomic_write(
        &state_dir.join("previz.json"),
        &serde_json::to_vec(&previz)
            .map_err(|_| ProjectError::new("planning_unavailable", "The plan is invalid"))?,
        0o600,
    )
    .map_err(|_| ProjectError::new("planning_unavailable", "The plan could not be saved"))?;
    let current = read_project(target, Some(&project_id))?;
    let mut shoot = current.state;
    shoot["musicTrack"] = Value::String(music_rel.to_string());
    shoot["approvedRoots"] = json!(roots);
    let shoot = write_state(
        home,
        &project_id,
        Some(directory),
        current.state_revision,
        shoot,
    )?;
    fs::write(
        target.join("state/sample-landing.json"),
        br#"{"page": "timeline"}"#,
    )
    .map_err(|_| {
        ProjectError::new(
            "sample_folder_unavailable",
            "The sample landing marker could not be written.",
        )
    })?;
    let final_project = read_project(target, Some(&project_id))?;
    Ok(json!({
        "project": {
            "project_id": project_id,
            "name": final_project.name,
            "revision": project.project_revision
        },
        "shoot": {"revision": shoot.state_revision, "state": shoot.state},
        "sample": {
            "scenes": scenes,
            "clips": shots.len(),
            "music": if music_rel.is_empty() { 0 } else { 1 },
            "timeline_revision": revision,
            "shots": changes.len(),
            "storyboard": storyboard,
            "previz_cameras": previz_cameras
        }
    }))
}

pub fn open_sample(
    home: &Path,
    source: &Path,
    parent: Option<&str>,
) -> Result<Value, ProjectError> {
    let manifest: Value = serde_json::from_str(
        &fs::read_to_string(source.join("sample.json")).map_err(|_| {
            ProjectError::new(
                "sample_unavailable",
                "The sample film is not part of this install.",
            )
        })?,
    )
    .map_err(|_| {
        ProjectError::new(
            "sample_unavailable",
            "The sample film is not part of this install.",
        )
    })?;
    let name = manifest
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("Sample film");
    let base = parent
        .filter(|value| !value.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("Documents/Continuo"));
    fs::create_dir_all(&base).map_err(|_| {
        ProjectError::new(
            "sample_folder_unavailable",
            "The sample folder could not be made.",
        )
    })?;
    let mut target = None;
    for number in 1..=99 {
        let candidate = base.join(if number == 1 {
            name.to_string()
        } else {
            format!("{name} {number}")
        });
        if !candidate.exists() {
            target = Some(candidate);
            break;
        }
    }
    let target = target.ok_or_else(|| {
        ProjectError::new("project_not_empty", "every sample folder name is taken")
    })?;
    fs::create_dir_all(&target).map_err(|_| {
        ProjectError::new(
            "sample_folder_unavailable",
            "The sample folder could not be made.",
        )
    })?;
    let mut created_id = None;
    match build_sample(home, source, &target, &manifest, &mut created_id) {
        Ok(value) => Ok(value),
        Err(error) => {
            if let Some(project_id) = created_id {
                rollback_sample(home, &target, &project_id);
            } else if sample_folder_is_ours(&target) {
                let _ = fs::remove_dir_all(&target);
            }
            Err(error)
        }
    }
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
        "{}import {format}{}",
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
    let data: Vec<u8> = match format {
        "fountain" => cineo_script::write_fountain(&state, false).into_bytes(),
        "fdx" => cineo_script::write_fdx(&state).into_bytes(),
        "pdf" => cineo_script::write_pdf(&state),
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
    crate::atomic_write(&folder.join(&filename), &data, 0o600).map_err(|_| {
        ProjectError::new("script_unavailable", "script export could not be written")
    })?;
    Ok(json!({
        "revision": revision,
        "format": format,
        "file": format!("exports/script/{filename}"),
        "bytes": data.len(),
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

/// The cut as it stands (the reference's `_timeline_current`): its revision
/// and state, a fresh default document when none was ever written. An apply
/// reads this first, enriches its ops against it and commits the result.
pub fn timeline_before(
    home: &Path,
    project_id: &str,
    directory: Option<&str>,
) -> Result<(u64, Value), ProjectError> {
    let (_envelope, revision, state) = timeline_envelope(home, project_id, directory)?;
    Ok((revision, state))
}

/// Write an already-computed timeline (the reference's `store.write_timeline`
/// for an apply): the conflict check, the revision bump and the request record.
#[allow(clippy::too_many_arguments)]
pub fn commit_timeline(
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
    write_timeline_envelope(
        home,
        project_id,
        directory,
        expected_revision,
        state,
        label,
        by,
        reason,
        request_id,
    )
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
