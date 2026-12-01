//! `/api/music/range` and `/api/music/range/read`: the per-project song
//! IN-OUT marks (`state/music-ranges.json`).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};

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
