//! `/api/projects/loose/folders` and `/api/projects/folder-grants`: the
//! server-side Loose-work list and the host's folder grants.

use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::AppState;

const LOOSE_SCHEMA: &str = "studio.loose-folders/1";
const GRANTS_SCHEMA: &str = "studio.folder-grants/1";
const LOOSE_FILE: &str = "loose-work-folders.json";
const GRANTS_FILE: &str = "folder-grants.json";
const LOOSE_MAX: usize = 64;
const GRANTS_MAX: usize = 256;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LooseFoldersBody {
    #[serde(default)]
    expected_revision: Option<u64>,
    approved_roots: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FolderGrantsBody {
    granted: Vec<String>,
}

fn path(state: &AppState, leaf: &str) -> Option<PathBuf> {
    cineo_store::roots::state_root(&state.layout.home, leaf)
        .ok()
        .map(|root| root.join(leaf))
}

fn read(path: &std::path::Path) -> Value {
    let Ok(text) = std::fs::read_to_string(path) else {
        return json!({"schema": LOOSE_SCHEMA, "revision": 0, "approved_roots": []});
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return json!({"schema": LOOSE_SCHEMA, "revision": 0, "approved_roots": [], "unreadable": true});
    };
    let roots = value.get("approved_roots").and_then(Value::as_array);
    let revision = value.get("revision").and_then(Value::as_u64);
    match (roots, revision) {
        (Some(roots), Some(revision)) if roots.iter().all(|root| root.is_string()) => {
            json!({
                "schema": LOOSE_SCHEMA,
                "revision": revision,
                "approved_roots": roots
            })
        }
        _ => {
            json!({"schema": LOOSE_SCHEMA, "revision": 0, "approved_roots": [], "unreadable": true})
        }
    }
}

fn write(path: &std::path::Path, value: &Value) -> std::io::Result<()> {
    let text = cineo_store::naming::python_indent(value, 2);
    cineo_store::atomic_write(path, text.as_bytes(), 0o600)
}

pub async fn loose(
    State(state): State<Arc<AppState>>,
    Json(body): Json<LooseFoldersBody>,
) -> Response {
    if body.approved_roots.len() > LOOSE_MAX {
        return Json(
            json!({"error": {"code": "invalid_project", "message": "Project request is invalid"}}),
        )
        .into_response();
    }
    let mut roots: Vec<String> = Vec::new();
    for root in &body.approved_roots {
        if cineo_store::roots::canonical(root).is_none()
            || !std::path::Path::new(root.trim()).is_dir()
        {
            return Json(json!({"error": {"code": "invalid_project", "message": "Project request is invalid"}}))
                .into_response();
        }
        let trimmed = root.trim().to_string();
        if !roots.contains(&trimmed) {
            roots.push(trimmed);
        }
    }
    let Some(path) = path(&state, LOOSE_FILE) else {
        return Json(json!({"error": {"code": "project_io_failed", "message": "Project could not be saved"}}))
            .into_response();
    };
    let current = read(&path);
    let revision = current.get("revision").and_then(Value::as_u64).unwrap_or(0);
    if let Some(expected) = body.expected_revision {
        if expected != revision {
            return Json(json!({
                "error": {"code": "project_conflict", "message": "Project changed since this revision"},
                "revision": revision
            }))
            .into_response();
        }
    }
    let document = json!({
        "schema": LOOSE_SCHEMA,
        "revision": revision + 1,
        "approved_roots": roots
    });
    if write(&path, &document).is_err() {
        return Json(json!({"error": {"code": "project_io_failed", "message": "Project could not be saved"}}))
            .into_response();
    }
    Json(json!({
        "revision": revision + 1,
        "approved_roots": document["approved_roots"]
    }))
    .into_response()
}

pub async fn grants(
    State(state): State<Arc<AppState>>,
    Json(body): Json<FolderGrantsBody>,
) -> Response {
    let Some(path) = path(&state, GRANTS_FILE) else {
        return Json(json!({"error": {"code": "project_io_failed", "message": "Project could not be saved"}}))
            .into_response();
    };
    let before: Value = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| json!({"schema": GRANTS_SCHEMA, "granted": [], "revoked": []}));
    let before_granted: Vec<String> = before
        .get("granted")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(ToString::to_string)
        .collect();
    let before_revoked: Vec<String> = before
        .get("revoked")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(ToString::to_string)
        .collect();
    let mut now: Vec<String> = Vec::new();
    for grant in &body.granted {
        if cineo_store::roots::canonical(grant).is_none() {
            continue;
        }
        let trimmed = grant.trim().to_string();
        if !now.contains(&trimmed) && now.len() < GRANTS_MAX {
            now.push(trimmed);
        }
    }
    let keys: Vec<PathBuf> = now
        .iter()
        .filter_map(|grant| cineo_store::roots::canonical(grant))
        .collect();
    let mut revoked: Vec<String> = Vec::new();
    for gone in before_revoked.iter().chain(before_granted.iter()) {
        let key = cineo_store::roots::canonical(gone);
        if key.is_some_and(|key| !keys.contains(&key))
            && !revoked.contains(gone)
            && revoked.len() < GRANTS_MAX
        {
            revoked.push(gone.clone());
        }
    }
    let mut document = Map::new();
    document.insert(
        "schema".to_string(),
        Value::String(GRANTS_SCHEMA.to_string()),
    );
    document.insert("granted".to_string(), json!(now));
    document.insert("revoked".to_string(), json!(revoked));
    let document = Value::Object(document);
    let unchanged = document["granted"] == json!(before_granted)
        && document["revoked"] == json!(before_revoked)
        && path.is_file();
    if !unchanged && write(&path, &document).is_err() {
        return Json(json!({"error": {"code": "project_io_failed", "message": "Project could not be saved"}}))
            .into_response();
    }
    Json(json!({
        "granted": document["granted"],
        "revoked": document["revoked"]
    }))
    .into_response()
}
