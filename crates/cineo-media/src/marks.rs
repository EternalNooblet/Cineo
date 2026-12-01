use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{json, Map, Value};

use crate::{atomic_write, MediaError};

const SCHEMA: &str = "studio.media-marks/1";
const MAX_ITEMS: usize = 5000;

fn lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn project_id(owner_scope: &str) -> Option<&str> {
    owner_scope
        .strip_prefix("film_owner:")
        .filter(|value| *value != "scratch")
}

fn valid_project_id(value: &str) -> bool {
    value.len() == 36
        && value.starts_with("prj_")
        && value[4..].bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn scratch_file(home: &Path) -> PathBuf {
    let root = super::ledger::plugin_roots(home)
        .into_iter()
        .next()
        .unwrap_or_else(|| home.join("plugin-data/film-suite"));
    root.join("media-marks").join("no-project.json")
}

fn path_for(
    home: &Path,
    owner_scope: &str,
    directory: Option<&Path>,
) -> Result<PathBuf, MediaError> {
    if let Some(project_id) = project_id(owner_scope) {
        let Some(directory) = directory else {
            return Err(MediaError::new("project_not_found", "Project not found"));
        };
        if !valid_project_id(project_id) {
            return Err(MediaError::new("project_not_found", "Project not found"));
        }
        return Ok(directory.join("state").join("media-marks.json"));
    }
    Ok(scratch_file(home))
}

pub fn read(home: &Path, owner_scope: &str, directory: Option<&Path>) -> Result<Value, MediaError> {
    let path = path_for(home, owner_scope, directory)?;
    if !path.is_file() {
        return Ok(json!({
            "exists": false,
            "revision": 0,
            "updated_at": null,
            "items": {}
        }));
    }
    let raw = std::fs::read_to_string(&path).map_err(|_| {
        MediaError::new(
            "media_marks_unavailable",
            "The marks could not be read or saved.",
        )
    })?;
    let value: Value = serde_json::from_str(&raw).map_err(|_| {
        MediaError::new(
            "media_marks_unavailable",
            "The marks could not be read or saved.",
        )
    })?;
    let revision = value.get("revision").and_then(Value::as_u64);
    let items = value.get("items").and_then(Value::as_object);
    let expected = project_id(owner_scope);
    if value.get("schema").and_then(Value::as_str) != Some(SCHEMA)
        || revision.is_none()
        || items.is_none()
        || expected.is_some_and(|id| value.get("project_id").and_then(Value::as_str) != Some(id))
    {
        return Err(MediaError::new(
            "media_marks_unavailable",
            "The marks could not be read or saved.",
        ));
    }
    Ok(json!({
        "exists": true,
        "revision": revision.unwrap_or(0),
        "updated_at": value.get("updated_at").cloned().unwrap_or(Value::Null),
        "items": items.cloned().unwrap_or_default()
    }))
}

pub fn write(
    home: &Path,
    owner_scope: &str,
    directory: Option<&Path>,
    expected_revision: u64,
    items: Map<String, Value>,
) -> Result<Value, MediaError> {
    if items.len() > MAX_ITEMS {
        return Err(MediaError::new(
            "media_marks_full",
            "This project holds too many marks.",
        ));
    }
    let _guard = lock();
    let path = path_for(home, owner_scope, directory)?;
    let current = read(home, owner_scope, directory)?;
    let revision = current.get("revision").and_then(Value::as_u64).unwrap_or(0);
    if revision != expected_revision {
        return Err(MediaError::new(
            "media_marks_conflict",
            "The marks changed meanwhile.",
        ));
    }
    let updated_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let next = expected_revision + 1;
    let document = if let Some(project_id) = project_id(owner_scope) {
        json!({
            "schema": SCHEMA,
            "project_id": project_id,
            "revision": next,
            "updated_at": updated_at,
            "items": items
        })
    } else {
        json!({
            "schema": SCHEMA,
            "revision": next,
            "updated_at": updated_at,
            "items": items
        })
    };
    let bytes = serde_json::to_vec(&document).map_err(|_| {
        MediaError::new(
            "media_marks_unavailable",
            "The marks could not be read or saved.",
        )
    })?;
    atomic_write(&path, &bytes).map_err(|_| {
        MediaError::new(
            "media_marks_unavailable",
            "The marks could not be read or saved.",
        )
    })?;
    Ok(json!({
        "exists": true,
        "revision": next,
        "updated_at": updated_at,
        "items": document["items"]
    }))
}
