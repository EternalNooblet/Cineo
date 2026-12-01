//! Small host reads: core health, dependencies and the event ping.

use std::process::Command;
use std::sync::Arc;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use crate::AppState;

pub const EVENTS: [&str; 9] = [
    "hello",
    "jobs.changed",
    "media.changed",
    "bridge.action",
    "preview.frame",
    "timeline.changed",
    "script.changed",
    "shoot.changed",
    "project.changed",
];

pub async fn core_health() -> Json<Value> {
    Json(json!({"available": false}))
}

fn tool_runs(name: &str) -> bool {
    Command::new(cineo_media::probe::locate(name))
        .arg("-version")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

pub async fn dependencies(State(state): State<Arc<AppState>>) -> Response {
    let mut missing = Vec::new();
    let mut tools = serde_json::Map::new();
    for name in ["ffmpeg", "ffprobe"] {
        let available = tool_runs(name);
        tools.insert(name.to_string(), Value::Bool(available));
        if !available {
            missing.push(Value::String(name.to_string()));
        }
    }
    let engine = crate::comfy_status(&state).await;
    Json(json!({
        "ready": true,
        "state": "ready",
        "missing": [],
        "tools": tools,
        "missing_tools": missing,
        "tools_fix": {"setting": "FFMPEG_PATH", "download": "https://ffmpeg.org/download.html"},
        "engine": engine
    }))
    .into_response()
}

pub async fn events_ping() -> Json<Value> {
    Json(json!({"ok": true, "v": 1, "events": EVENTS}))
}
