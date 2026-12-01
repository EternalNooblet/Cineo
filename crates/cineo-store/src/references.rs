//! Named references kept in a project (`state/references.json`).
//!
//! The Python reference is `core/dashboard/routes/projects/references_1.py`:
//! a project holds named lists of items ("Use as reference…"); the same name
//! in any letter case or spacing is one reference. The document is compact
//! JSON with the same field order the Python writer uses.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{json, Map, Value};

use crate::project::{find_recent, read_project, ProjectError};

pub const SCHEMA: &str = "studio.references/1";
pub const FILE: &str = "references.json";
pub const MAX_REFERENCES: usize = 500;
pub const MAX_ITEMS: usize = 200;
pub const MAX_NAME: usize = 60;

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct ReferenceError {
    /// A refusal reason (`ok: false, reason_code`) rather than a project error.
    pub reason_code: Option<String>,
    pub code: String,
    pub message: String,
}

impl ReferenceError {
    fn refusal(code: &str, message: &str) -> Self {
        Self {
            reason_code: Some(code.to_string()),
            code: code.to_string(),
            message: message.to_string(),
        }
    }

    fn project(error: ProjectError) -> Self {
        Self {
            reason_code: None,
            code: error.code,
            message: error.message,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Item {
    pub id: String,
    pub kind: String,
    pub label: String,
}

/// Resolve the project the same way the Python route does: a supplied
/// directory wins, an id-only reference goes through the private registry.
pub fn resolve_directory(
    home: &Path,
    project_id: &str,
    directory: Option<&str>,
) -> Result<PathBuf, ReferenceError> {
    let directory = match directory.filter(|value| !value.trim().is_empty()) {
        Some(directory) => PathBuf::from(directory),
        None => find_recent(home, project_id).map_err(ReferenceError::project)?,
    };
    let project = read_project(&directory, Some(project_id)).map_err(ReferenceError::project)?;
    let _ = project;
    fs::canonicalize(&directory).map_err(|_| {
        ReferenceError::project(ProjectError {
            code: "project_unavailable".to_string(),
            message: "The project folder is unavailable".to_string(),
        })
    })
}

fn references_file(directory: &Path) -> PathBuf {
    directory.join("state").join(FILE)
}

fn document(directory: &Path) -> Result<Value, ReferenceError> {
    let text = match fs::read_to_string(references_file(directory)) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(json!({"schema": SCHEMA, "revision": 0, "references": []}))
        }
        Err(_) => {
            return Err(ReferenceError::refusal(
                "references_unreadable",
                "The project's references could not be read.",
            ))
        }
    };
    let value: Value = serde_json::from_str(&text).map_err(|_| {
        ReferenceError::refusal(
            "references_unreadable",
            "The project's references could not be read.",
        )
    })?;
    if value.get("schema").and_then(Value::as_str) != Some(SCHEMA)
        || !value.get("references").is_some_and(Value::is_array)
    {
        return Err(ReferenceError::refusal(
            "references_unreadable",
            "The project's references could not be read.",
        ));
    }
    Ok(value)
}

fn public(document: &Value) -> Value {
    let mut references = Vec::new();
    if let Some(entries) = document.get("references").and_then(Value::as_array) {
        for entry in entries {
            let mut view = Map::new();
            view.insert(
                "name".to_string(),
                entry.get("name").cloned().unwrap_or(Value::Null),
            );
            view.insert(
                "key".to_string(),
                entry.get("key").cloned().unwrap_or(Value::Null),
            );
            view.insert(
                "items".to_string(),
                entry
                    .get("items")
                    .and_then(Value::as_array)
                    .cloned()
                    .map(Value::Array)
                    .unwrap_or_else(|| Value::Array(Vec::new())),
            );
            references.push(Value::Object(view));
        }
    }
    json!({
        "schema": SCHEMA,
        "revision": document.get("revision").and_then(Value::as_u64).unwrap_or(0),
        "references": references
    })
}

fn clean_name(raw: &str) -> Result<(String, String), ReferenceError> {
    if raw.chars().any(|ch| (ch as u32) < 32 || ch as u32 == 127) {
        return Err(ReferenceError::refusal(
            "name_invalid",
            "A name is one line without control characters.",
        ));
    }
    let name = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        return Err(ReferenceError::refusal(
            "name_empty",
            "A reference needs a name.",
        ));
    }
    let count = name.chars().count();
    if count > MAX_NAME {
        return Err(ReferenceError::refusal(
            "name_too_long",
            &format!("A name has at most {MAX_NAME} characters."),
        ));
    }
    Ok((name.clone(), name.to_lowercase()))
}

fn valid_item_id(value: &str) -> bool {
    fn hex(value: &str, len: usize) -> bool {
        value.len() == len && value.bytes().all(|byte| byte.is_ascii_hexdigit())
    }
    if let Some(body) = value.strip_prefix("imgjob_") {
        return hex(body, 32);
    }
    if let Some(body) = value.strip_prefix("file:") {
        return hex(body, 64);
    }
    if let Some(body) = value.strip_prefix("folder:") {
        return hex(body, 32);
    }
    if let Some(body) = value.strip_prefix("studio:") {
        if hex(body, 32) {
            return true;
        }
        let parts: Vec<&str> = body.split('-').collect();
        return parts.len() == 5
            && parts[0].len() == 8
            && parts[1].len() == 4
            && parts[2].len() == 4
            && parts[3].len() == 4
            && parts[4].len() == 12
            && parts
                .iter()
                .all(|part| part.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }
    false
}

fn validate_item(item: &Item) -> Result<(), ReferenceError> {
    if !valid_item_id(&item.id) {
        return Err(ReferenceError::refusal(
            "item_invalid",
            "The reference item is invalid.",
        ));
    }
    if !matches!(item.kind.as_str(), "image" | "audio" | "video") {
        return Err(ReferenceError::refusal(
            "item_invalid",
            "The reference item is invalid.",
        ));
    }
    if item.label.chars().count() > 200 {
        return Err(ReferenceError::refusal(
            "item_invalid",
            "The reference item is invalid.",
        ));
    }
    Ok(())
}

fn now_utc() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

pub fn read(
    home: &Path,
    project_id: &str,
    directory: Option<&str>,
) -> Result<Value, ReferenceError> {
    let directory = resolve_directory(home, project_id, directory)?;
    let document = document(&directory)?;
    Ok(public(&document))
}

pub fn use_item(
    home: &Path,
    project_id: &str,
    directory: Option<&str>,
    name: &str,
    item: &Item,
    by: &str,
) -> Result<Value, ReferenceError> {
    static LOCK: Mutex<()> = Mutex::new(());
    let (name, key) = clean_name(name)?;
    validate_item(item)?;
    let directory = resolve_directory(home, project_id, directory)?;
    let _guard = LOCK.lock().map_err(|_| {
        ReferenceError::project(ProjectError {
            code: "references_unreadable".to_string(),
            message: "The project's references could not be read.".to_string(),
        })
    })?;
    let mut document = document(&directory)?;
    let mut created = false;
    let mut added = false;
    let index = {
        let references = document
            .get("references")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        references
            .iter()
            .position(|entry| entry.get("key").and_then(Value::as_str) == Some(key.as_str()))
    };
    let index = match index {
        Some(index) => index,
        None => {
            let references = document
                .get_mut("references")
                .and_then(Value::as_array_mut)
                .expect("references array");
            if references.len() >= MAX_REFERENCES {
                return Err(ReferenceError::refusal(
                    "too_many_references",
                    &format!("A project holds at most {MAX_REFERENCES} names."),
                ));
            }
            references.push(json!({"name": name, "key": key, "items": []}));
            created = true;
            references.len() - 1
        }
    };
    {
        let reference = document
            .get_mut("references")
            .and_then(Value::as_array_mut)
            .and_then(|references| references.get_mut(index))
            .expect("reference");
        let items = reference
            .as_object_mut()
            .expect("reference object")
            .entry("items")
            .or_insert_with(|| Value::Array(Vec::new()));
        let items = items.as_array_mut().expect("reference items");
        let already = items
            .iter()
            .any(|existing| existing.get("id").and_then(Value::as_str) == Some(item.id.as_str()));
        if !already {
            if items.len() >= MAX_ITEMS {
                return Err(ReferenceError::refusal(
                    "too_many_items",
                    &format!("One name holds at most {MAX_ITEMS} items."),
                ));
            }
            let label: String = item.label.trim().chars().take(200).collect();
            items.push(json!({
                "id": item.id,
                "kind": item.kind,
                "label": label,
                "by": by,
                "at": now_utc()
            }));
            let revision = document
                .get("revision")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            document["revision"] = Value::from(revision + 1);
            added = true;
        }
    }
    if added {
        let bytes = serde_json::to_vec(&document).map_err(|_| {
            ReferenceError::project(ProjectError {
                code: "project_io_failed".to_string(),
                message: "The project could not be saved".to_string(),
            })
        })?;
        crate::atomic_write(&references_file(&directory), &bytes, 0o600).map_err(|_| {
            ReferenceError::project(ProjectError {
                code: "project_io_failed".to_string(),
                message: "The project could not be saved".to_string(),
            })
        })?;
    }
    let public = public(&document);
    let reference = public
        .get("references")
        .and_then(Value::as_array)
        .and_then(|references| {
            references
                .iter()
                .find(|entry| entry.get("key").and_then(Value::as_str) == Some(key.as_str()))
        })
        .cloned()
        .unwrap_or(Value::Null);
    Ok(json!({
        "created": created,
        "added": added,
        "reference": reference,
        "schema": public.get("schema").cloned().unwrap_or(Value::Null),
        "revision": public.get("revision").cloned().unwrap_or(Value::from(0)),
        "references": public.get("references").cloned().unwrap_or(Value::Array(Vec::new()))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_validation_collapses_spaces_and_casefolds() {
        let (name, key) = clean_name("  MARA   Kane ").unwrap();
        assert_eq!(name, "MARA Kane");
        assert_eq!(key, "mara kane");
        assert!(clean_name("  ").is_err());
        assert!(clean_name("a\nb").is_err());
        assert!(clean_name(&"x".repeat(61)).is_err());
    }

    #[test]
    fn item_ids_follow_the_python_pattern() {
        assert!(valid_item_id("imgjob_0123456789abcdef0123456789abcdef"));
        assert!(valid_item_id(&format!("file:{}", "a".repeat(64))));
        assert!(valid_item_id(&format!("folder:{}", "a".repeat(32))));
        assert!(valid_item_id("studio:0123456789abcdef0123456789abcdef"));
        assert!(valid_item_id("studio:01234567-89ab-cdef-0123-456789abcdef"));
        assert!(!valid_item_id("imgjob_0123"));
        assert!(!valid_item_id("file:abc"));
    }
}
