//! `/mcp`: the MCP streamable-HTTP surface over the generated tool contracts.
//!
//! Route tools dispatch to this server's own `/api` (including the Python
//! proxy fallback), so the catalog and the HTTP API stay one source of truth.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use cineo_contracts::ToolContract;

use crate::AppState;

const INSTRUCTIONS: &str = "Cineo is the artist's local film workstation. These tools are the real Continuo route tools.\nWire tool names are unprefixed; OpenCode presents them as cineo_<name>. Read cineo://capabilities first.\nUse cineo_brief to read a project, then the narrow read/write tool you need.\nGeneration runs on the local ComfyUI; submit only when the artist asked for it.\nPoll jobs with cineo_wait instead of holding one call open.";
const MAX_TOOL_TEXT: usize = 400_000;
const DEFAULT_WAIT_MS: u64 = 30_000;
const MAX_WAIT_MS: u64 = 60_000;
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

fn tools() -> &'static Vec<ToolContract> {
    static TOOLS: OnceLock<Vec<ToolContract>> = OnceLock::new();
    TOOLS.get_or_init(cineo_contracts::tools)
}

fn tool_by_wire(wire: &str) -> Option<&'static ToolContract> {
    tools().iter().find(|tool| tool.wire == wire)
}

fn tool_by_upstream(upstream: &str) -> Option<&'static ToolContract> {
    tools().iter().find(|tool| tool.upstream == upstream)
}

fn normalize_name(name: &str) -> String {
    name.trim()
        .strip_prefix("cineo_")
        .unwrap_or(name.trim())
        .to_string()
}

fn compact(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "{}".to_string())
}

fn error(code: &str, message: &str) -> Value {
    json!({"ok": false, "error": {"code": code, "message": message}})
}

fn failed(data: &Value) -> bool {
    let Some(object) = data.as_object() else {
        return false;
    };
    if object.get("error").is_some_and(|value| !value.is_null())
        || object.get("ok").and_then(Value::as_bool) == Some(false)
    {
        return true;
    }
    for holder in [Some(data), object.get("details"), object.get("job")]
        .into_iter()
        .flatten()
    {
        if let Some(holder) = holder.as_object() {
            for key in ["state", "status"] {
                if holder
                    .get(key)
                    .and_then(Value::as_str)
                    .is_some_and(|state| {
                        matches!(state, "failed" | "error" | "moderated" | "quarantined")
                    })
                {
                    return true;
                }
            }
        }
    }
    false
}

async fn call_route(state: &AppState, method: &str, path: &str, arguments: &Value) -> Value {
    let host = state.config.host();
    let host = if matches!(host.as_str(), "0.0.0.0" | "::" | "[::]") {
        "127.0.0.1".to_string()
    } else {
        host
    };
    let port = state.config.port();
    let mut url = format!("http://{host}:{port}/api{path}");
    let mut body = None;
    if method == "GET" {
        let mut pairs: Vec<(String, String)> = Vec::new();
        if let Some(object) = arguments.as_object() {
            for (key, value) in object {
                if value.is_null() {
                    continue;
                }
                if let Some(items) = value.as_array() {
                    for item in items {
                        pairs.push((
                            key.clone(),
                            item.as_str()
                                .map(ToString::to_string)
                                .unwrap_or_else(|| compact(item)),
                        ));
                    }
                } else {
                    pairs.push((
                        key.clone(),
                        value
                            .as_str()
                            .map(ToString::to_string)
                            .unwrap_or_else(|| compact(value)),
                    ));
                }
            }
        }
        let query = pairs
            .iter()
            .map(|(key, value)| {
                format!(
                    "{}={}",
                    url::form_urlencoded::byte_serialize(key.as_bytes()).collect::<String>(),
                    url::form_urlencoded::byte_serialize(value.as_bytes()).collect::<String>()
                )
            })
            .collect::<Vec<_>>()
            .join("&");
        if !query.is_empty() {
            url.push('?');
            url.push_str(&query);
        }
    } else {
        body = Some(arguments.clone());
    }
    let token = state.auth.token(&state.layout).unwrap_or_default();
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
    {
        Ok(client) => client,
        Err(_) => {
            return error(
                "agent_backend_unavailable",
                "The Continuo backend is unavailable",
            )
        }
    };
    let mut request = client
        .request(
            reqwest::Method::from_bytes(method.as_bytes()).unwrap_or(reqwest::Method::GET),
            &url,
        )
        .header(header::AUTHORIZATION.as_str(), format!("Bearer {token}"));
    if let Some(body) = body {
        request = request.json(&body);
    }
    match request.send().await {
        Ok(response) => {
            let status = response.status().as_u16();
            match response.json::<Value>().await {
                Ok(data) => {
                    let ok = (200..300).contains(&status) && !failed(&data);
                    json!({"ok": ok, "http_status": status, "data": data})
                }
                Err(_) => error(
                    "agent_backend_unavailable",
                    "Continuo returned a non-JSON response",
                ),
            }
        }
        Err(_) => error(
            "agent_backend_unavailable",
            "The Continuo backend is unavailable",
        ),
    }
}

pub(crate) async fn call_upstream(state: &AppState, upstream: &str, arguments: &Value) -> Value {
    let Some(tool) = tool_by_upstream(upstream) else {
        return error("unknown_tool", &format!("No upstream tool {upstream}"));
    };
    let Some((method, path)) = tool.route_target() else {
        return error("unknown_tool", &format!("No route for {upstream}"));
    };
    call_route(state, method, path, arguments).await
}

fn tool_object(tool: &ToolContract) -> Value {
    let meta = if tool.composite {
        json!({"cineo": {
            "group": "composite",
            "opencode_name": format!("cineo_{}", tool.wire)
        }})
    } else {
        json!({"cineo": {
            "upstream": tool.upstream,
            "group": tool.group,
            "opencode_name": format!("cineo_{}", tool.wire)
        }})
    };
    json!({
        "name": tool.wire,
        "title": tool.title,
        "description": tool.description,
        "inputSchema": tool.input_schema,
        "annotations": tool.annotations,
        "_meta": meta
    })
}

fn ordered_tool_objects() -> Vec<Value> {
    let mut out: Vec<Value> = tools()
        .iter()
        .filter(|tool| !tool.composite)
        .map(tool_object)
        .collect();
    if let Some(composites) = composite_specs().as_array() {
        for composite in composites {
            if let Some(name) = composite.get("name").and_then(Value::as_str) {
                if let Some(tool) = tool_by_wire(name) {
                    out.push(tool_object(tool));
                }
            }
        }
    }
    out
}

fn composite_specs() -> Value {
    json!([
        {
            "name": "brief", "title": "Project Brief",
            "description": "Read project state, script summary, open jobs and recent media in one call.",
            "inputSchema": {"type": "object", "properties": {
                "project_id": {"type": "string", "pattern": "^prj_[0-9a-f]{32}$"},
                "directory": {"type": ["string", "null"]},
                "job_limit": {"type": "integer", "minimum": 1, "maximum": 100, "default": 20},
                "media_limit": {"type": "integer", "minimum": 1, "maximum": 100, "default": 12}
            }, "required": ["project_id"], "additionalProperties": false},
            "annotations": {"readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}
        },
        {
            "name": "wait", "title": "Wait for Jobs",
            "description": "Bounded wait (max 60 s) for image/video jobs; returns final states or a timeout.",
            "inputSchema": {"type": "object", "properties": {
                "jobs": {"type": "array", "minItems": 1, "maxItems": 20, "items": {"type": "object", "properties": {
                    "id": {"type": "string"}, "kind": {"type": "string", "enum": ["image", "video"]},
                    "owner_scope": {"type": "string"}, "expected_project_id": {"type": ["string", "null"]}
                }, "required": ["id", "kind"], "additionalProperties": false}},
                "timeout_ms": {"type": "integer", "minimum": 0, "maximum": 60000, "default": 30000},
                "poll_ms": {"type": "integer", "minimum": 250, "maximum": 5000, "default": 1000}
            }, "required": ["jobs"], "additionalProperties": false},
            "annotations": {"readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}
        },
        {
            "name": "script_apply", "title": "Apply Script Edits",
            "description": "Write several scene edits in one call; stops on the first conflict.",
            "inputSchema": {"type": "object", "properties": {
                "project_id": {"type": "string", "pattern": "^prj_[0-9a-f]{32}$"},
                "expected_revision": {"type": "integer", "minimum": 0},
                "edits": {"type": "array", "minItems": 1, "maxItems": 50, "items": {"type": "object", "properties": {
                    "scene": {"type": "string"}, "text": {"type": ["string", "null"]},
                    "synopsis": {"type": ["string", "null"]}, "shots": {"type": ["array", "null"], "items": {"type": "string"}}
                }, "required": ["scene"], "additionalProperties": false}}
            }, "required": ["project_id", "edits"], "additionalProperties": false},
            "annotations": {"readOnlyHint": false, "destructiveHint": true, "idempotentHint": false, "openWorldHint": false}
        },
        {
            "name": "media_import", "title": "Import Media",
            "description": "Import a picture, clip or sound from an approved root into the project.",
            "inputSchema": {"type": "object", "properties": {
                "project_id": {"type": "string", "pattern": "^prj_[0-9a-f]{32}$"},
                "path": {"type": "string", "minLength": 1},
                "kind": {"type": "string", "enum": ["auto", "image", "video", "audio"], "default": "auto"},
                "approved_roots": {"type": "array", "items": {"type": "string"}, "default": []},
                "operation_id": {"type": "string"}
            }, "required": ["project_id", "path"], "additionalProperties": false},
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false}
        },
        {
            "name": "export", "title": "Export Film",
            "description": "Start a timeline export and wait for its job state.",
            "inputSchema": {"type": "object", "properties": {
                "project_id": {"type": "string", "pattern": "^prj_[0-9a-f]{32}$"},
                "kind": {"type": "string"}, "quality": {"type": "string"},
                "timeline_id": {"type": ["string", "null"]}, "timeout_ms": {"type": "integer"}
            }, "required": ["project_id"], "additionalProperties": false},
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false}
        },
        {
            "name": "artifact_path", "title": "Artifact Path",
            "description": "Resolve an export job's file, a path, or a media item id to a local path.",
            "inputSchema": {"type": "object", "properties": {
                "job_id": {"type": "string"}, "path": {"type": "string"}, "item_id": {"type": "string"},
                "project_id": {"type": "string"}
            }, "additionalProperties": false},
            "annotations": {"readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}
        },
        {
            "name": "help", "title": "Cineo Help",
            "description": "The tool catalog, or one tool's full description, schema and annotations.",
            "inputSchema": {"type": "object", "properties": {"name": {"type": "string"}}, "additionalProperties": false},
            "annotations": {"readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}
        }
    ])
}

async fn brief(state: &AppState, args: &Value) -> Value {
    let Some(project_id) = args.get("project_id").and_then(Value::as_str) else {
        return error("invalid_arguments", "project_id is required");
    };
    let directory = args.get("directory").and_then(Value::as_str);
    let mut reference = Map::new();
    reference.insert(
        "project_id".to_string(),
        Value::String(project_id.to_string()),
    );
    if let Some(directory) = directory {
        reference.insert(
            "directory".to_string(),
            Value::String(directory.to_string()),
        );
    }
    let reference = Value::Object(reference);
    let job_limit = args
        .get("job_limit")
        .and_then(Value::as_u64)
        .unwrap_or(20)
        .clamp(1, 100);
    let media_limit = args
        .get("media_limit")
        .and_then(Value::as_u64)
        .unwrap_or(12)
        .clamp(1, 100);
    let scope = format!("film_owner:{project_id}");
    let state_answer = call_upstream(
        state,
        "continuo_project_state",
        &json!({"project_ref": reference}),
    )
    .await;
    let script = call_upstream(
        state,
        "continuo_script_read",
        &json!({"project_ref": reference, "view": "structured"}),
    )
    .await;
    let jobs = call_upstream(
        state,
        "continuo_jobs_list",
        &json!({"schema": "studio.jobs-list/1", "owner_scope": scope, "limit": job_limit}),
    )
    .await;
    let media = call_upstream(
        state,
        "continuo_media_feed",
        &json!({"schema": "studio.media-feed/1", "owner_scope": scope, "limit": media_limit}),
    )
    .await;
    let mut errors = Map::new();
    for (label, answer) in [
        ("project", &state_answer),
        ("script", &script),
        ("jobs", &jobs),
        ("media", &media),
    ] {
        if answer.get("ok").and_then(Value::as_bool) != Some(true) {
            errors.insert(
                label.to_string(),
                answer.get("error").cloned().unwrap_or(Value::Null),
            );
        }
    }
    let script_data = script.get("data").cloned().unwrap_or(Value::Null);
    let script_summary = if let Some(data) = script_data.as_object() {
        let script_state = data.get("state").and_then(Value::as_object);
        let scenes = script_state
            .and_then(|state| state.get("scenes"))
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut items = Vec::new();
        for (scene_id, scene) in scenes.iter().take(20) {
            let text = scene.get("text").and_then(Value::as_str).unwrap_or("");
            let heading = text.lines().next().unwrap_or("").trim();
            items.push(json!({
                "id": scene_id,
                "heading": heading,
                "synopsis": scene.get("synopsis"),
                "revision": scene.get("revision")
            }));
        }
        json!({
            "revision": data.get("revision"),
            "scene_count": scenes.len(),
            "scenes": items,
            "truncated": scenes.len() > 20,
            "title_page": script_state.and_then(|state| state.get("title_page"))
        })
    } else {
        script_data
    };
    let mut result = json!({
        "ok": true,
        "project_id": project_id,
        "project": state_answer.get("data"),
        "script": script_summary,
        "jobs": jobs.get("data"),
        "media": media.get("data")
    });
    if !errors.is_empty() {
        result["errors"] = Value::Object(errors);
    }
    result
}

fn job_state(value: &Value) -> Option<String> {
    fn find(value: &Value, key: &str, depth: usize) -> Option<Value> {
        if depth > 8 {
            return None;
        }
        match value {
            Value::Object(object) => {
                if let Some(found) = object.get(key) {
                    return Some(found.clone());
                }
                for item in object.values() {
                    if let Some(found) = find(item, key, depth + 1) {
                        return Some(found);
                    }
                }
            }
            Value::Array(items) => {
                for item in items.iter().take(50) {
                    if let Some(found) = find(item, key, depth + 1) {
                        return Some(found);
                    }
                }
            }
            _ => {}
        }
        None
    }
    for key in ["state", "status", "raw_state"] {
        if let Some(Value::String(state)) = find(value, key, 0) {
            return Some(state.to_lowercase());
        }
    }
    None
}

async fn wait(state: &AppState, args: &Value) -> Value {
    let Some(jobs) = args.get("jobs").and_then(Value::as_array) else {
        return error("invalid_arguments", "jobs must be a non-empty array");
    };
    if jobs.is_empty() {
        return error("invalid_arguments", "jobs must be a non-empty array");
    }
    let timeout_ms = args
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_WAIT_MS)
        .min(MAX_WAIT_MS);
    let poll_ms = args
        .get("poll_ms")
        .and_then(Value::as_u64)
        .unwrap_or(1000)
        .clamp(250, 5000);
    let mut pending: Map<String, Value> = Map::new();
    for item in jobs {
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            return error("invalid_arguments", "each job needs an id");
        };
        let kind =
            item.get("kind")
                .and_then(Value::as_str)
                .unwrap_or(if id.starts_with("imgjob_") {
                    "image"
                } else {
                    "video"
                });
        pending.insert(
            id.to_string(),
            json!({
                "id": id,
                "kind": kind,
                "owner_scope": item.get("owner_scope"),
                "expected_project_id": item.get("expected_project_id")
            }),
        );
    }
    let deadline = std::time::Instant::now() + Duration::from_millis(timeout_ms);
    let mut latest = Map::new();
    loop {
        let ids: Vec<String> = pending.keys().cloned().collect();
        for id in ids {
            let Some(item) = pending.get(&id).cloned() else {
                continue;
            };
            let kind = item.get("kind").and_then(Value::as_str).unwrap_or("video");
            let answer = if kind == "image" {
                let mut scope = item
                    .get("owner_scope")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                if scope.is_none() {
                    if let Some(project) = item.get("expected_project_id").and_then(Value::as_str) {
                        scope = Some(format!("film_owner:{project}"));
                    }
                }
                let Some(scope) = scope else {
                    latest.insert(
                        id.clone(),
                        error("invalid_arguments", "image jobs need owner_scope"),
                    );
                    pending.remove(&id);
                    continue;
                };
                call_upstream(
                    state,
                    "continuo_image_poll",
                    &json!({
                        "schema": "studio.image-producer-operation/1",
                        "kind": "image_producer_status",
                        "owner_scope": scope,
                        "image_producer_job_id": id
                    }),
                )
                .await
            } else {
                call_upstream(
                    state,
                    "continuo_video_poll",
                    &json!({"id": id, "expected_project_id": item.get("expected_project_id")}),
                )
                .await
            };
            if let Some(state_name) = job_state(&answer) {
                if FINAL_STATES.contains(&state_name.as_str()) {
                    pending.remove(&id);
                }
            }
            latest.insert(id, answer);
        }
        if pending.is_empty() || std::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(poll_ms)).await;
    }
    let mut pending_ids: Vec<String> = pending.keys().cloned().collect();
    pending_ids.sort();
    json!({
        "ok": true,
        "timed_out": !pending.is_empty(),
        "waited_ms": timeout_ms,
        "pending": pending_ids,
        "results": latest,
        "message": if pending.is_empty() { Value::Null } else { Value::String("Call wait again for pending jobs.".to_string()) }
    })
}

async fn script_apply(state: &AppState, args: &Value) -> Value {
    let Some(project_id) = args.get("project_id").and_then(Value::as_str) else {
        return error("invalid_arguments", "project_id and edits are required");
    };
    let Some(edits) = args.get("edits").and_then(Value::as_array) else {
        return error("invalid_arguments", "project_id and edits are required");
    };
    let reference = json!({"project_id": project_id});
    let mut revision = args.get("expected_revision").and_then(Value::as_i64);
    if revision.is_none() {
        let read = call_upstream(
            state,
            "continuo_script_read",
            &json!({"project_ref": reference, "view": "structured"}),
        )
        .await;
        revision = read
            .get("data")
            .and_then(|data| data.get("revision"))
            .and_then(Value::as_i64);
    }
    let Some(mut revision) = revision else {
        return error("script_unavailable", "Could not read the script revision");
    };
    let mut applied = Vec::new();
    for (index, edit) in edits.iter().enumerate() {
        let Some(scene) = edit.get("scene").and_then(Value::as_str) else {
            let mut answer = error("invalid_arguments", &format!("edit {index} needs a scene"));
            answer["applied"] = json!(applied);
            return answer;
        };
        let mut payload = Map::new();
        payload.insert("project_ref".to_string(), reference.clone());
        payload.insert("expected_revision".to_string(), json!(revision));
        payload.insert("scene".to_string(), Value::String(scene.to_string()));
        payload.insert("by".to_string(), Value::String("hermes".to_string()));
        for key in ["text", "synopsis", "shots"] {
            if let Some(value) = edit.get(key) {
                payload.insert(key.to_string(), value.clone());
            }
        }
        let answer = call_upstream(
            state,
            "continuo_script_scene_write",
            &Value::Object(payload),
        )
        .await;
        if answer.get("ok").and_then(Value::as_bool) != Some(true) {
            return json!({
                "ok": false,
                "applied": applied,
                "failed_edit": index,
                "revision": revision,
                "error": answer.get("error")
            });
        }
        revision = answer
            .get("data")
            .and_then(|data| data.get("revision"))
            .and_then(Value::as_i64)
            .unwrap_or(revision + 1);
        applied.push(json!({"scene": scene, "revision": revision}));
    }
    json!({"ok": true, "applied": applied, "revision": revision})
}

async fn media_import(state: &AppState, args: &Value) -> Value {
    let Some(project_id) = args.get("project_id").and_then(Value::as_str) else {
        return error("invalid_arguments", "project_id and path are required");
    };
    let Some(path) = args.get("path").and_then(Value::as_str) else {
        return error("invalid_arguments", "project_id and path are required");
    };
    let kind = args.get("kind").and_then(Value::as_str).unwrap_or("auto");
    let kind = if kind == "auto" {
        match std::path::Path::new(path)
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("png" | "jpg" | "jpeg" | "webp" | "tif" | "tiff") => "image",
            Some("wav" | "mp3" | "flac" | "opus" | "ogg" | "m4a" | "aac") => "audio",
            Some("mp4" | "mov" | "webm" | "mkv" | "avi" | "m4v") => "video",
            _ => "unknown",
        }
    } else {
        kind
    };
    let reference = json!({"project_id": project_id});
    let roots = args
        .get("approved_roots")
        .cloned()
        .unwrap_or_else(|| json!([]));
    let answer = match kind {
        "image" => {
            let operation_id = args
                .get("operation_id")
                .and_then(Value::as_str)
                .filter(|value| value.starts_with("imgop_") && value.len() == 38)
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("imgop_{}", uuid::Uuid::new_v4().simple()));
            call_upstream(
                state,
                "continuo_image_import",
                &json!({
                    "schema": "studio.image-import-request/1",
                    "owner_scope": format!("film_owner:{project_id}"),
                    "operation_id": operation_id,
                    "path": path,
                    "approved_roots": roots,
                    "project_ref": reference
                }),
            )
            .await
        }
        "video" => {
            call_upstream(
                state,
                "continuo_timeline_footage_add",
                &json!({"project_ref": reference, "paths": [path]}),
            )
            .await
        }
        "audio" => {
            call_upstream(
                state,
                "continuo_timeline_audio_add",
                &json!({"project_ref": reference, "paths": [path]}),
            )
            .await
        }
        _ => error(
            "unsupported_media_kind",
            &format!("Cannot import {path:?} as {kind:?}"),
        ),
    };
    let mut answer = answer;
    if answer.is_object() {
        answer["kind"] = Value::String(kind.to_string());
    }
    answer
}

async fn help(state: &AppState, args: &Value) -> Value {
    let name = args.get("name").and_then(Value::as_str).unwrap_or("");
    if name.trim().is_empty() {
        return json!({
            "ok": true,
            "server": "cineo",
            "instructions": INSTRUCTIONS,
            "tools": tools().iter().filter(|tool| !tool.composite).map(|tool| json!({
                "name": tool.wire,
                "opencode_name": format!("cineo_{}", tool.wire),
                "group": tool.group,
                "description": tool.description
            })).collect::<Vec<_>>(),
            "composites": composite_specs().as_array().cloned().unwrap_or_default().iter().map(|item| json!({
                "name": item["name"],
                "description": item["description"]
            })).collect::<Vec<_>>(),
            "resources": ["cineo://capabilities", "cineo://projects", "cineo://jobs", "cineo://catalog/tools"]
        });
    }
    let clean = name.trim();
    if clean.starts_with("cineo://") {
        return read_resource(state, clean).await;
    }
    let wire = normalize_name(clean);
    let Some(tool) = tool_by_wire(&wire) else {
        return error("unknown_tool", &format!("No Cineo tool named {name:?}"));
    };
    json!({
        "ok": true,
        "name": tool.wire,
        "opencode_name": format!("cineo_{}", tool.wire),
        "upstream": tool.upstream,
        "description": tool.description,
        "full_description": tool.full_description,
        "input_schema": tool.input_schema,
        "annotations": tool.annotations,
        "docs_resource": format!("cineo://docs/tools/{}", tool.wire)
    })
}

async fn python_mcp_call(state: &AppState, name: &str, arguments: &Value) -> Value {
    let Some(proxy) = &state.proxy else {
        return error(
            "not_ported",
            "This composite still runs in the Python MCP server, which is not configured",
        );
    };
    let token = state.auth.token(&state.layout).unwrap_or_default();
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(65))
        .build()
    {
        Ok(client) => client,
        Err(_) => {
            return error(
                "agent_backend_unavailable",
                "The Python MCP server is unavailable",
            )
        }
    };
    let response = client
        .post(format!("{}/mcp", proxy.base))
        .header(header::AUTHORIZATION.as_str(), format!("Bearer {token}"))
        .header(
            header::ACCEPT.as_str(),
            "application/json, text/event-stream",
        )
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments}
        }))
        .send()
        .await;
    let Ok(response) = response else {
        return error(
            "agent_backend_unavailable",
            "The Python MCP server did not answer",
        );
    };
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    let text = response.text().await.unwrap_or_default();
    let payload = if content_type.contains("text/event-stream") {
        let data: Vec<&str> = text
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .collect();
        serde_json::from_str::<Value>(&data.join("\n")).ok()
    } else {
        serde_json::from_str::<Value>(&text).ok()
    };
    let Some(payload) = payload else {
        return error(
            "agent_backend_unavailable",
            "The Python MCP server returned no answer",
        );
    };
    let Some(text) = payload
        .get("result")
        .and_then(|result| result.get("content"))
        .and_then(Value::as_array)
        .and_then(|content| content.first())
        .and_then(|content| content.get("text"))
        .and_then(Value::as_str)
    else {
        return error(
            "agent_backend_unavailable",
            "The Python MCP server returned no tool result",
        );
    };
    serde_json::from_str::<Value>(text).unwrap_or_else(|_| {
        error(
            "agent_backend_unavailable",
            "The Python MCP server returned an unreadable tool result",
        )
    })
}

async fn call_tool(state: &AppState, name: &str, arguments: &Value) -> Value {
    let wire = normalize_name(name);
    if let Some(tool) = tool_by_wire(&wire) {
        if !tool.composite {
            let Some((method, path)) = tool.route_target() else {
                return error("unknown_tool", &format!("No route for {wire}"));
            };
            return call_route(state, method, path, arguments).await;
        }
    }
    match wire.as_str() {
        "brief" => brief(state, arguments).await,
        "wait" => wait(state, arguments).await,
        "script_apply" => script_apply(state, arguments).await,
        "media_import" => media_import(state, arguments).await,
        "help" => help(state, arguments).await,
        "export" => python_mcp_call(state, "export", arguments).await,
        "artifact_path" => python_mcp_call(state, "artifact_path", arguments).await,
        _ => error("unknown_tool", &format!("No Cineo tool named {name:?}")),
    }
}

fn static_resources() -> Value {
    json!([
        {"uri": "cineo://capabilities", "name": "Cineo capabilities", "description": "Version, profile, tool naming and surface counts.", "mimeType": "application/json"},
        {"uri": "cineo://projects", "name": "Recent projects", "description": "The recent-project list.", "mimeType": "application/json"},
        {"uri": "cineo://jobs", "name": "Jobs by project", "description": "Open image/video jobs for recent projects.", "mimeType": "application/json"},
        {"uri": "cineo://catalog/tools", "name": "Compact tool catalog", "description": "Every exposed tool with its compact description.", "mimeType": "application/json"}
    ])
}

fn resource_templates() -> Value {
    json!([
        {"uriTemplate": "cineo://project/{project_id}/brief", "name": "Project brief", "description": "Project state, script, jobs and media.", "mimeType": "application/json"},
        {"uriTemplate": "cineo://project/{project_id}/script", "name": "Project script", "description": "The screenplay as Fountain.", "mimeType": "text/plain"},
        {"uriTemplate": "cineo://project/{project_id}/timeline", "name": "Project timeline", "description": "The cut summary.", "mimeType": "application/json"},
        {"uriTemplate": "cineo://media/{ref}", "name": "Media item", "description": "Media facts or a local path for one reference.", "mimeType": "application/json"},
        {"uriTemplate": "cineo://docs/tools/{name}", "name": "Tool documentation", "description": "The full upstream description of one tool.", "mimeType": "application/json"},
        {"uriTemplate": "cineo://skills/{name}", "name": "Cineo skill", "description": "A bundled skill markdown file.", "mimeType": "text/markdown"}
    ])
}

async fn read_resource(state: &AppState, uri: &str) -> Value {
    if uri == "cineo://capabilities" {
        return json!({
            "ok": true,
            "version": state.version(),
            "tools": {"total": tools().len(), "route_tools": tools().len().saturating_sub(7), "composites": 7, "core_profile": cineo_contracts::CORE_PROFILE_TOOL_COUNT},
            "resources": static_resources(),
            "resource_templates": resource_templates()
        });
    }
    if uri == "cineo://catalog/tools" {
        return json!({
            "ok": true,
            "tools": tools().iter().map(|tool| json!({
                "name": tool.wire,
                "opencode_name": format!("cineo_{}", tool.wire),
                "group": tool.group,
                "description": tool.description,
                "annotations": tool.annotations
            })).collect::<Vec<_>>(),
            "composites": composite_specs().as_array().cloned().unwrap_or_default().iter().map(|item| json!({
                "name": item["name"],
                "description": item["description"]
            })).collect::<Vec<_>>()
        });
    }
    if uri == "cineo://projects" {
        return call_upstream(state, "continuo_projects_list", &json!({})).await;
    }
    if uri == "cineo://jobs" {
        let projects = call_upstream(state, "continuo_projects_list", &json!({})).await;
        let mut scopes = Vec::new();
        if let Some(entries) = projects
            .get("data")
            .and_then(|data| data.get("projects"))
            .and_then(Value::as_array)
        {
            for entry in entries.iter().take(3) {
                if entry.get("available").and_then(Value::as_bool) == Some(false) {
                    continue;
                }
                let Some(project_id) = entry.get("project_id").and_then(Value::as_str) else {
                    continue;
                };
                let jobs = call_upstream(
                    state,
                    "continuo_jobs_list",
                    &json!({"schema": "studio.jobs-list/1", "owner_scope": format!("film_owner:{project_id}"), "limit": 20}),
                )
                .await;
                scopes.push(json!({"project_id": project_id, "jobs": jobs.get("data")}));
            }
        }
        return json!({"ok": true, "projects": scopes});
    }
    if let Some(rest) = uri.strip_prefix("cineo://project/") {
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() == 2 {
            let project_id = parts[0];
            let view = parts[1];
            let reference = json!({"project_id": project_id});
            return match view {
                "brief" => brief(state, &json!({"project_id": project_id})).await,
                "script" => {
                    call_upstream(
                        state,
                        "continuo_script_read",
                        &json!({"project_ref": reference, "view": "fountain"}),
                    )
                    .await
                }
                "timeline" => {
                    call_upstream(
                        state,
                        "continuo_timeline_read",
                        &json!({"project_ref": reference, "detail": "summary"}),
                    )
                    .await
                }
                _ => error("unknown_resource", "Unknown project resource"),
            };
        }
    }
    if let Some(rest) = uri.strip_prefix("cineo://docs/tools/") {
        let Some(tool) = tool_by_wire(rest) else {
            return error("unknown_resource", "Unknown tool");
        };
        return json!({
            "ok": true,
            "name": tool.wire,
            "upstream": tool.upstream,
            "full_description": tool.full_description,
            "input_schema": tool.input_schema,
            "annotations": tool.annotations
        });
    }
    if let Some(name) = uri.strip_prefix("cineo://skills/") {
        let valid = name.len() <= 80
            && name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'));
        if !valid {
            return error("unknown_resource", "Unknown skill");
        }
        let base = std::env::var_os("CINEO_SKILLS_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("core/skills"));
        let path = base.join(name).join("SKILL.md");
        return match std::fs::read_to_string(&path) {
            Ok(text) => {
                json!({"ok": true, "name": name, "path": path.to_string_lossy(), "content": text})
            }
            Err(_) => error("unknown_resource", "Unknown skill"),
        };
    }
    if let Some(reference) = uri.strip_prefix("cineo://media/") {
        if reference.starts_with("file:")
            || reference.starts_with("imgjob_")
            || reference.starts_with("studio:")
        {
            return json!({"ok": true, "ref": reference, "note": "Use continuo_media_probe or continuo_artifact_path for the file facts"});
        }
    }
    error("unknown_resource", "Unknown resource")
}

fn rpc_result(id: Option<Value>, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id.unwrap_or(Value::Null), "result": result})
}

fn rpc_error(id: Option<Value>, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id.unwrap_or(Value::Null), "error": {"code": code, "message": message}})
}

fn structured(value: Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(object),
        Value::Array(items) => Value::Array(items),
        other => json!({"ok": true, "value": other}),
    }
}

async fn handle(state: &AppState, request: Value) -> Value {
    let Some(object) = request.as_object() else {
        return rpc_error(None, -32600, "Invalid Request");
    };
    let id = object.get("id").cloned();
    if id.is_none() {
        return Value::Null;
    }
    let method = object.get("method").and_then(Value::as_str).unwrap_or("");
    let params = object.get("params").cloned().unwrap_or_else(|| json!({}));
    match method {
        "initialize" => {
            let version = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2025-06-18");
            rpc_result(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": {
                        "tools": {"listChanged": false},
                        "resources": {"subscribe": false, "listChanged": false}
                    },
                    "serverInfo": {"name": "cineo", "title": "Cineo", "version": state.version()},
                    "instructions": INSTRUCTIONS
                }),
            )
        }
        "ping" => rpc_result(id, json!({})),
        "tools/list" => {
            let tools_value = ordered_tool_objects();
            rpc_result(id, json!({"tools": tools_value}))
        }
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let result = call_tool(state, name, &arguments).await;
            let text = compact(&result);
            let result = if text.chars().count() > MAX_TOOL_TEXT {
                json!({"ok": false, "error": {"code": "response_too_large", "message": format!("The answer was {} characters. Ask for a narrower page or detail.", text.chars().count())}})
            } else {
                result
            };
            let is_error = result.get("ok").and_then(Value::as_bool) != Some(true);
            rpc_result(
                id,
                json!({
                    "content": [{"type": "text", "text": compact(&result)}],
                    "isError": is_error
                }),
            )
        }
        "resources/list" => rpc_result(id, json!({"resources": static_resources()})),
        "resources/templates/list" => {
            rpc_result(id, json!({"resourceTemplates": resource_templates()}))
        }
        "resources/read" => {
            let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
            let payload = read_resource(state, uri).await;
            rpc_result(
                id,
                json!({
                    "contents": [{
                        "uri": uri,
                        "mimeType": "application/json",
                        "text": compact(&payload)
                    }]
                }),
            )
        }
        _ => rpc_error(id, -32601, "Method not found"),
    }
}

#[derive(Debug, Deserialize)]
struct RpcBody {
    #[serde(default)]
    jsonrpc: Option<String>,
    #[serde(default)]
    id: Option<Value>,
    #[serde(default)]
    method: String,
    #[serde(default)]
    params: Option<Value>,
}

pub async fn handler(
    State(state): State<Arc<AppState>>,
    _headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let parsed: RpcBody = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(rpc_error(None, -32700, "Parse error")),
            )
                .into_response()
        }
    };
    let is_notification = parsed.id.is_none();
    let request = if parsed.jsonrpc.is_some() {
        json!({"jsonrpc": parsed.jsonrpc, "id": parsed.id, "method": parsed.method, "params": parsed.params.unwrap_or_else(|| json!({}))})
    } else {
        json!({"id": parsed.id, "method": parsed.method, "params": parsed.params.unwrap_or_else(|| json!({}))})
    };
    let response = handle(&state, request).await;
    if is_notification {
        return StatusCode::ACCEPTED.into_response();
    }
    let body = if response.is_null() {
        Body::empty()
    } else {
        Body::from(structured(response).to_string())
    };
    ([(header::CONTENT_TYPE, "application/json")], body).into_response()
}
