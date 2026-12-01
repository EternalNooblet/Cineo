//! `/api/projects/{project_id}/export`, `/exports` and the export file, plus
//! the MCP `export` and `artifact_path` composites. Mirrors
//! `local/cineo/app.py` (`project_export*`) and `local/cineo/mcp.py`
//! (`_export`, `_artifact_path`).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{Path as AxumPath, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::delivery::project_folder;
use crate::{json_error, mcp, valid_project_id, AppState};

const QUEUE_SCHEMA: &str = "studio.timeline-export-queue-store/1";
const FINAL_STATES: &[&str] = &[
    "published",
    "done",
    "completed",
    "finished",
    "failed",
    "error",
    "cancelled",
    "canceled",
    "ready",
];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportBody {
    #[serde(default = "film")]
    kind: String,
    #[serde(default = "review")]
    quality: String,
    #[serde(default)]
    timeline_id: Option<String>,
    #[serde(default)]
    range: Option<Value>,
    #[serde(default)]
    folder: Option<String>,
    #[serde(default = "files")]
    subtitles: String,
    #[serde(default = "default_wait")]
    wait_ms: i64,
}

fn invalid_project() -> Response {
    json_error(
        StatusCode::UNPROCESSABLE_ENTITY,
        "invalid_project",
        "Invalid project ID",
    )
}

fn film() -> String {
    "film".to_string()
}

fn review() -> String {
    "review".to_string()
}

fn files() -> String {
    "files".to_string()
}

fn default_wait() -> i64 {
    20_000
}

fn valid_export_body(body: &ExportBody) -> bool {
    body.kind.chars().count() <= 16
        && body.quality.chars().count() <= 32
        && body
            .timeline_id
            .as_deref()
            .is_none_or(|value| value.chars().count() <= 120)
        && body
            .folder
            .as_deref()
            .is_none_or(|value| !value.is_empty() && value.chars().count() <= 4096)
        && body.subtitles.chars().count() <= 16
        && (0..=60_000).contains(&body.wait_ms)
}

pub async fn export(
    State(state): State<Arc<AppState>>,
    AxumPath(project_id): AxumPath<String>,
    Json(body): Json<ExportBody>,
) -> Response {
    if !valid_project_id(&project_id) {
        return invalid_project();
    }
    if !valid_export_body(&body) {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The export request is invalid",
        );
    }
    let mut args = Map::new();
    args.insert("project_id".to_string(), Value::String(project_id.clone()));
    args.insert("kind".to_string(), Value::String(body.kind));
    args.insert("quality".to_string(), Value::String(body.quality));
    args.insert("subtitles".to_string(), Value::String(body.subtitles));
    args.insert("wait_ms".to_string(), Value::from(body.wait_ms));
    if let Some(timeline_id) = body.timeline_id {
        args.insert("timeline_id".to_string(), Value::String(timeline_id));
    }
    if let Some(range) = body.range {
        args.insert("range".to_string(), range);
    }
    if let Some(folder) = body.folder {
        args.insert("folder".to_string(), Value::String(folder));
    }
    let result = export_cut(&state, &Value::Object(args)).await;
    let Some(job_id) = result
        .get("job_id")
        .and_then(Value::as_str)
        .filter(|value| valid_export_job_id(value))
    else {
        return Json(result).into_response();
    };
    if result.get("ok").and_then(Value::as_bool) != Some(true) {
        return Json(result).into_response();
    }
    let detail = match mcp::call_upstream(
        &state,
        "continuo_timeline_export_status",
        &json!({"job_id": job_id, "wait_ms": 0}),
    )
    .await
    {
        answer if answer.get("ok").and_then(Value::as_bool) == Some(true) => {
            answer.get("data").cloned().unwrap_or(Value::Null)
        }
        _ => result.get("result").cloned().unwrap_or(Value::Null),
    };
    Json(export_payload(&project_id, job_id, &detail, &result)).into_response()
}

pub async fn exports(
    State(state): State<Arc<AppState>>,
    AxumPath(project_id): AxumPath<String>,
) -> Response {
    if !valid_project_id(&project_id) {
        return invalid_project();
    }
    let directory = match cineo_store::project::find_recent(&state.layout.home, &project_id) {
        Ok(directory) => directory,
        Err(error) => {
            return Json(
                json!({"ok": false, "error": {"code": error.code, "message": error.message}}),
            )
            .into_response()
        }
    };
    let jobs: Vec<Value> = read_export_rows(&directory)
        .iter()
        .map(export_snapshot)
        .map(|job| {
            let job_id = job
                .get("job_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            export_payload(&project_id, &job_id, &job, &Value::Null)
        })
        .collect();
    Json(json!({"ok": true, "jobs": jobs})).into_response()
}

pub async fn export_file(
    State(state): State<Arc<AppState>>,
    AxumPath((project_id, job_id, name)): AxumPath<(String, String, String)>,
    request: Request,
) -> Response {
    if !valid_project_id(&project_id) || !valid_export_job_id(&job_id) {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_export",
            "Invalid export",
        );
    }
    let folder = match project_folder(&state, &project_id) {
        Ok(folder) => folder,
        Err(response) => return *response,
    };
    let Some(row) = read_export_rows(&folder)
        .into_iter()
        .find(|row| row.get("job_id").and_then(Value::as_str) == Some(job_id.as_str()))
    else {
        return json_error(
            StatusCode::NOT_FOUND,
            "export_not_found",
            "That export was not found",
        );
    };
    let result = row.get("result").filter(|value| value.is_object());
    let files = result
        .and_then(|result| result.get("files"))
        .filter(|value| value.is_object())
        .or_else(|| row.get("files").filter(|value| value.is_object()));
    let filename = files
        .and_then(|files| files.get(&name))
        .and_then(Value::as_str)
        .unwrap_or("");
    let safe_name = !filename.is_empty()
        && Path::new(filename)
            .file_name()
            .and_then(|value| value.to_str())
            == Some(filename)
        && !Path::new(filename).is_absolute();
    if !safe_name {
        return json_error(
            StatusCode::NOT_FOUND,
            "export_not_found",
            "That export file was not found",
        );
    }
    let export_folder = result
        .and_then(|result| result.get("folder"))
        .and_then(Value::as_str)
        .or_else(|| row.get("folder").and_then(Value::as_str));
    let Some(export_folder) = export_folder.filter(|value| !value.is_empty()) else {
        return json_error(
            StatusCode::CONFLICT,
            "export_not_ready",
            "The export has no folder yet",
        );
    };
    let project_root = std::fs::canonicalize(&folder).unwrap_or_else(|_| folder.clone());
    let base = if Path::new(export_folder).is_absolute() {
        PathBuf::from(export_folder)
    } else {
        folder.join(export_folder)
    };
    let Some(target) = std::fs::canonicalize(base.join(filename)).ok() else {
        return json_error(
            StatusCode::NOT_FOUND,
            "export_not_found",
            "That export file was not found",
        );
    };
    if !target.starts_with(&project_root) || !target.is_file() {
        return json_error(
            StatusCode::NOT_FOUND,
            "export_not_found",
            "That export file was not found",
        );
    }
    crate::serve_file_named(target, request, Some(filename)).await
}

fn read_export_rows(directory: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(directory.join("state").join("export-queue.json")).ok();
    let Some(document) = text.and_then(|text| serde_json::from_str::<Value>(&text).ok()) else {
        return Vec::new();
    };
    if document.get("schema").and_then(Value::as_str) != Some(QUEUE_SCHEMA) {
        return Vec::new();
    }
    let Some(rows) = document.get("jobs").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut rows: Vec<Value> = rows
        .iter()
        .filter(|row| {
            row.get("job_id")
                .and_then(Value::as_str)
                .is_some_and(valid_export_job_id)
        })
        .cloned()
        .collect();
    rows.sort_by_key(|row| row.get("number").and_then(Value::as_u64).unwrap_or(0));
    rows
}

fn export_snapshot(row: &Value) -> Value {
    let mut state = row
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut error = row.get("error").cloned().unwrap_or(Value::Null);
    if matches!(state.as_str(), "waiting" | "running")
        && !owner_alive(row.get("owner").and_then(Value::as_str))
    {
        state = "failed".to_string();
        error = json!({"code": "app_closed", "message": "App closed while rendering"});
    }
    let progress = row.get("progress").and_then(Value::as_f64).unwrap_or(0.0);
    let progress = (progress * 10_000.0).round() / 10_000.0;
    let started = row
        .get("started_at")
        .and_then(Value::as_f64)
        .unwrap_or_else(now_seconds);
    let elapsed = ((now_seconds() - started) * 1000.0).max(0.0) as i64;
    let mut snapshot = json!({
        "job_id": row.get("job_id").cloned().unwrap_or(Value::Null),
        "kind": row.get("kind").and_then(Value::as_str).unwrap_or(""),
        "state": state,
        "number": row.get("number").and_then(Value::as_u64).unwrap_or(0),
        "progress": progress,
        "stage": row.get("stage").and_then(Value::as_str).unwrap_or(""),
        "elapsed_ms": elapsed
    });
    if let Some(result) = row.get("result").filter(|value| !value.is_null()) {
        snapshot["result"] = result.clone();
    }
    if !error.is_null() {
        snapshot["error"] = error;
    }
    snapshot
}

fn now_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

fn owner_alive(owner: Option<&str>) -> bool {
    let Some(owner) = owner else {
        return false;
    };
    let Some((pid, _token)) = owner.split_once(':') else {
        return false;
    };
    let Ok(pid) = pid.parse::<u32>() else {
        return false;
    };
    if pid == std::process::id() {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        Path::new(&format!("/proc/{pid}")).exists()
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(Value::String(value)) => !value.is_empty(),
        Some(Value::Number(value)) => value.as_f64().is_some_and(|value| value != 0.0),
        Some(Value::Array(value)) => !value.is_empty(),
        Some(Value::Object(value)) => !value.is_empty(),
    }
}

fn pick(detail: &Value, job: &Value, key: &str) -> Value {
    let value = detail.get(key);
    if truthy(value) {
        return value.cloned().unwrap_or(Value::Null);
    }
    job.get(key).cloned().unwrap_or(Value::Null)
}

fn export_payload(project_id: &str, job_id: &str, detail: &Value, job: &Value) -> Value {
    let result = detail.get("result").filter(|value| value.is_object());
    let folder = result
        .and_then(|result| result.get("folder"))
        .filter(|value| truthy(Some(value)))
        .cloned()
        .or_else(|| {
            detail
                .get("folder")
                .filter(|value| truthy(Some(value)))
                .cloned()
        })
        .unwrap_or(Value::Null);
    let files = result
        .and_then(|result| result.get("files"))
        .filter(|value| value.is_object())
        .or_else(|| detail.get("files").filter(|value| value.is_object()));
    let mut download = Vec::new();
    if let Some(files) = files.and_then(Value::as_object) {
        for (key, filename) in files {
            let Some(filename) = filename.as_str() else {
                continue;
            };
            download.push(json!({
                "name": filename,
                "key": key,
                "url": format!("/api/projects/{project_id}/exports/{job_id}/file/{key}")
            }));
        }
    }
    json!({
        "job_id": job_id,
        "kind": pick(detail, job, "kind"),
        "state": pick(detail, job, "state"),
        "progress": pick(detail, job, "progress"),
        "folder": folder,
        "files": download,
        "number": pick(detail, job, "number"),
        "elapsed_ms": detail.get("elapsed_ms").cloned().unwrap_or(Value::Null)
    })
}

fn valid_export_job_id(value: &str) -> bool {
    value.len() == 38
        && value.starts_with("tlexp_")
        && value[6..].bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn find_key(value: &Value, key: &str) -> Option<Value> {
    fn walk(value: &Value, key: &str, depth: usize) -> Option<Value> {
        if depth > 20 {
            return None;
        }
        match value {
            Value::Object(object) => {
                if let Some(found) = object.get(key) {
                    return Some(found.clone());
                }
                for item in object.values() {
                    if let Some(found) = walk(item, key, depth + 1) {
                        return Some(found);
                    }
                }
            }
            Value::Array(items) => {
                for item in items.iter().take(50) {
                    if let Some(found) = walk(item, key, depth + 1) {
                        return Some(found);
                    }
                }
            }
            _ => {}
        }
        None
    }
    walk(value, key, 0)
}

fn find_job_id(value: &Value) -> Option<String> {
    for key in ["job_id", "id"] {
        let Some(Value::String(found)) = find_key(value, key) else {
            continue;
        };
        if valid_export_job_id(&found) {
            return Some(found);
        }
    }
    None
}

fn job_state(value: &Value) -> Option<String> {
    for key in ["state", "status", "raw_state"] {
        if let Some(Value::String(state)) = find_key(value, key) {
            return Some(state.to_lowercase());
        }
    }
    None
}

fn add_optional(payload: &mut Map<String, Value>, args: &Value, keys: &[&str]) {
    for key in keys {
        if let Some(value) = args.get(*key).filter(|value| !value.is_null()) {
            payload.insert((*key).to_string(), value.clone());
        }
    }
}

/// `local/cineo/mcp.py` `_export`: read the cut, check it, start the export
/// and poll its job. Answered in the composite's wire shape.
pub(crate) async fn export_cut(state: &AppState, args: &Value) -> Value {
    let Some(project_id) = args.get("project_id").and_then(Value::as_str) else {
        return json!({"ok": false, "error": {"code": "invalid_arguments", "message": "project_id is required"}});
    };
    let reference = json!({"project_id": project_id});
    let mut document = args
        .get("document")
        .filter(|value| value.is_object())
        .cloned();
    if document.is_none() {
        let read = mcp::call_upstream(
            state,
            "continuo_timeline_read",
            &json!({"project_ref": reference, "detail": "full"}),
        )
        .await;
        if read.get("ok").and_then(Value::as_bool) != Some(true) {
            return read;
        }
        let data = read.get("data").cloned().unwrap_or(Value::Null);
        if let Some(object) = data.as_object() {
            document = object
                .get("state")
                .filter(|value| value.is_object())
                .cloned()
                .or_else(|| {
                    object
                        .get("document")
                        .filter(|value| value.is_object())
                        .cloned()
                })
                .or_else(|| Some(data.clone()));
        }
    }
    let Some(document) = document.filter(|value| value.is_object()) else {
        return json!({"ok": false, "error": {"code": "timeline_unavailable", "message": "Could not read the timeline document"}});
    };
    let mut common = Map::new();
    common.insert("project_ref".to_string(), reference.clone());
    common.insert("document".to_string(), document.clone());
    add_optional(
        &mut common,
        args,
        &["timeline_id", "range", "sources", "music"],
    );
    let check = mcp::call_upstream(
        state,
        "continuo_timeline_export_check",
        &Value::Object(common),
    )
    .await;
    if check.get("ok").and_then(Value::as_bool) != Some(true) {
        return check;
    }
    let kind = args
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("film")
        .to_string();
    let quality = args
        .get("quality")
        .and_then(Value::as_str)
        .unwrap_or("review")
        .to_string();
    let wait_ms = args
        .get("wait_ms")
        .and_then(Value::as_i64)
        .unwrap_or(20_000)
        .clamp(0, 20_000);
    let subtitles = args
        .get("subtitles")
        .and_then(Value::as_str)
        .unwrap_or("files")
        .to_string();
    let mut payload = Map::new();
    payload.insert(
        "schema".to_string(),
        Value::String("studio.timeline-export-request/1".to_string()),
    );
    payload.insert("project_ref".to_string(), reference);
    payload.insert("kind".to_string(), Value::String(kind));
    payload.insert("document".to_string(), document);
    payload.insert("quality".to_string(), Value::String(quality));
    payload.insert("subtitles".to_string(), Value::String(subtitles));
    payload.insert("wait_ms".to_string(), Value::from(wait_ms));
    add_optional(
        &mut payload,
        args,
        &["timeline_id", "range", "folder", "sources", "music"],
    );
    let start =
        mcp::call_upstream(state, "continuo_timeline_export", &Value::Object(payload)).await;
    if start.get("ok").and_then(Value::as_bool) != Some(true) {
        return start;
    }
    let Some(job_id) = find_job_id(start.get("data").unwrap_or(&Value::Null)) else {
        return start;
    };
    let deadline = Instant::now() + Duration::from_millis(wait_ms as u64);
    let mut current = start;
    let mut state_name = job_state(&current);
    while !state_name
        .as_deref()
        .is_some_and(|value| FINAL_STATES.contains(&value))
    {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let wait = remaining.as_millis().min(20_000) as u64;
        current = mcp::call_upstream(
            state,
            "continuo_timeline_export_status",
            &json!({"job_id": job_id, "wait_ms": wait}),
        )
        .await;
        state_name = job_state(&current);
    }
    let final_state = state_name
        .as_deref()
        .is_some_and(|value| FINAL_STATES.contains(&value));
    json!({
        "ok": true,
        "job_id": job_id,
        "state": state_name,
        "timed_out": !final_state,
        "result": current.get("data").cloned().unwrap_or(Value::Null)
    })
}

fn resolved_path(path: PathBuf) -> PathBuf {
    std::fs::canonicalize(&path).unwrap_or(path)
}

fn absolute_path(value: &str) -> PathBuf {
    let path = PathBuf::from(value);
    if path.is_absolute() {
        resolved_path(path)
    } else {
        let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        resolved_path(base.join(path))
    }
}

fn resolve_inside(base: &Path, value: &str) -> PathBuf {
    let candidate = if Path::new(value).is_absolute() {
        PathBuf::from(value)
    } else {
        base.join(value)
    };
    resolved_path(candidate)
}

/// `local/cineo/mcp.py` `_artifact_path`: resolve a finished export, a local
/// file or a media item to a path on this machine.
pub(crate) async fn artifact_path(state: &AppState, args: &Value) -> Value {
    let project_id = args.get("project_id").and_then(Value::as_str);
    let job_id = args.get("job_id").and_then(Value::as_str);
    if let Some(job_id) = job_id.filter(|value| !value.is_empty()) {
        let answer = mcp::call_upstream(
            state,
            "continuo_timeline_export_status",
            &json!({"job_id": job_id, "wait_ms": 0}),
        )
        .await;
        if answer.get("ok").and_then(Value::as_bool) != Some(true) {
            return answer;
        }
        let data = answer.get("data").cloned().unwrap_or(Value::Null);
        let folder = find_key(&data, "folder");
        let files = find_key(&data, "files");
        let mut resolved = folder.clone();
        if let (Some(folder), Some(project_id)) =
            (folder.as_ref().and_then(Value::as_str), project_id)
        {
            if let Ok(directory) = cineo_store::project::find_recent(&state.layout.home, project_id)
            {
                let project_root = resolved_path(directory);
                let candidate = resolve_inside(&project_root, folder);
                if !candidate.starts_with(&project_root) {
                    return json!({"ok": false, "error": {"code": "artifact_outside_project", "message": "The export folder is outside the project"}});
                }
                resolved = Some(Value::String(candidate.to_string_lossy().to_string()));
            }
        }
        let has_folder = resolved.as_ref().is_some_and(Value::is_string);
        let has_files = files
            .as_ref()
            .is_some_and(|value| value.is_object() || value.is_array());
        if has_folder || has_files {
            let paths = match (
                resolved.as_ref().and_then(Value::as_str),
                files.as_ref().and_then(Value::as_object),
            ) {
                (Some(base), Some(files)) => {
                    let mut paths = Map::new();
                    for (name, value) in files {
                        let Some(value) = value.as_str() else {
                            continue;
                        };
                        paths.insert(
                            name.clone(),
                            Value::String(
                                resolve_inside(Path::new(base), value)
                                    .to_string_lossy()
                                    .to_string(),
                            ),
                        );
                    }
                    Some(Value::Object(paths))
                }
                _ => None,
            };
            let absolute = resolved
                .as_ref()
                .and_then(Value::as_str)
                .is_some_and(|path| Path::new(path).is_absolute());
            return json!({
                "ok": true,
                "sensitive": true,
                "job_id": job_id,
                "folder": resolved,
                "files": files,
                "paths": paths,
                "absolute": absolute
            });
        }
        return json!({"ok": false, "error": {"code": "artifact_not_ready", "message": "The export has no folder yet"}});
    }
    let path = args.get("path").and_then(Value::as_str);
    if let Some(path) = path.filter(|value| !value.is_empty()) {
        let mut payload = Map::new();
        payload.insert("path".to_string(), Value::String(path.to_string()));
        if let Some(project_id) = project_id {
            payload.insert("project_ref".to_string(), json!({"project_id": project_id}));
        }
        let answer =
            mcp::call_upstream(state, "continuo_media_probe", &Value::Object(payload)).await;
        if answer.get("ok").and_then(Value::as_bool) == Some(true) {
            return json!({
                "ok": true,
                "sensitive": true,
                "path": absolute_path(path).to_string_lossy(),
                "facts": answer.get("data").cloned().unwrap_or(Value::Null)
            });
        }
        return answer;
    }
    let item_id = args.get("item_id").and_then(Value::as_str);
    if let (Some(project_id), Some(item_id)) = (project_id, item_id) {
        let answer = mcp::call_upstream(
            state,
            "continuo_media_feed",
            &json!({
                "schema": "studio.media-feed/1",
                "owner_scope": format!("film_owner:{project_id}"),
                "limit": 500
            }),
        )
        .await;
        if answer.get("ok").and_then(Value::as_bool) != Some(true) {
            return answer;
        }
        let data = answer.get("data").cloned().unwrap_or(Value::Null);
        if let Some(items) = find_key(&data, "items").and_then(|value| value.as_array().cloned()) {
            for item in items {
                let matches = item.get("item_id").and_then(Value::as_str) == Some(item_id)
                    || item.get("id").and_then(Value::as_str) == Some(item_id);
                if !matches {
                    continue;
                }
                for key in ["path", "file", "source_path"] {
                    if let Some(path) = item.get(key).and_then(Value::as_str) {
                        return json!({"ok": true, "sensitive": true, "path": path, "item": item});
                    }
                }
                return json!({"ok": false, "error": {"code": "path_not_exposed", "message": "The item has no raw path; use media_probe with its approved path"}});
            }
        }
    }
    json!({"ok": false, "error": {"code": "artifact_path_unavailable", "message": "Pass job_id with project_id, path, or project_id with item_id"}})
}
