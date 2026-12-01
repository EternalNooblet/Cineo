//! `/api/media/control/list` and `/api/media/control/use`: the derived
//! control layers of one scope, read from `index.json`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::{valid_owner_scope, AppState};

const SCHEMA: &str = "studio.control-layers/1";
const LAYERS: [&str; 5] = ["pose", "depth", "edges", "lineart", "camera"];
const LAYER_LABELS: [(&str, &str); 5] = [
    ("pose", "Pose"),
    ("depth", "Depth"),
    ("edges", "Edges"),
    ("lineart", "Line art"),
    ("camera", "Camera move"),
];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlListBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    owner_scope: String,
    #[serde(default)]
    derived_from: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlUseBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    owner_scope: String,
    item_id: String,
    #[serde(rename = "use")]
    usage: String,
}

fn error(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": message}})),
    )
        .into_response()
}

fn project_id(owner_scope: &str) -> Option<&str> {
    owner_scope
        .strip_prefix("film_owner:")
        .filter(|value| *value != "scratch")
}

fn store_root(state: &AppState, owner_scope: &str) -> Option<PathBuf> {
    if let Some(project) = project_id(owner_scope) {
        let directory = cineo_store::project::find_recent(&state.layout.home, project).ok()?;
        return Some(directory.join("media").join("control"));
    }
    let root =
        cineo_store::roots::state_root(&state.layout.home.join("plugin-data"), "control-layers")
            .ok()?;
    Some(root.join("control-layers"))
}

pub(crate) fn own_file(root: &Path, value: &Value) -> Option<PathBuf> {
    let text = value.as_str()?;
    if text.trim().is_empty() {
        return None;
    }
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let target = std::fs::canonicalize(text).ok()?;
    target.starts_with(&root).then_some(target)
}

fn sha256_file(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut digest = Sha256::new();
    std::io::copy(&mut file, &mut digest).ok()?;
    Some(hex::encode(digest.finalize()))
}

pub(crate) fn read_items(root: &Path) -> Result<Vec<Map<String, Value>>, String> {
    let text = match std::fs::read_to_string(root.join("index.json")) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err("Control layers are unavailable right now.".to_string()),
    };
    let value: Value = serde_json::from_str(&text)
        .map_err(|_| "Control layers are unavailable right now.".to_string())?;
    if value.get("schema").and_then(Value::as_str) != Some(SCHEMA) {
        return Err("Control layers are unavailable right now.".to_string());
    }
    let Some(items) = value.get("items").and_then(Value::as_object) else {
        return Err("Control layers are unavailable right now.".to_string());
    };
    let mut out = Vec::new();
    for (key, item) in items {
        let Some(mut item) = item.as_object().cloned() else {
            continue;
        };
        if !item.contains_key("key") {
            item.insert("key".to_string(), Value::String(key.clone()));
        }
        let path = own_file(root, item.get("path").unwrap_or(&Value::Null));
        if path.is_none() {
            continue;
        }
        let keypoints_ok = item
            .get("keypoints")
            .filter(|value| !value.is_null())
            .is_none_or(|value| own_file(root, value).is_some());
        if !keypoints_ok {
            continue;
        }
        let has_sha = item
            .get("sha256")
            .and_then(Value::as_str)
            .is_some_and(|value| !value.is_empty());
        if !has_sha {
            if let Some(path) = &path {
                if path.is_file() {
                    if let Some(sha) = sha256_file(path) {
                        item.insert("sha256".to_string(), Value::String(sha));
                    }
                }
            }
        }
        if !item.contains_key("item_id") {
            if let Some(sha) = item.get("sha256").and_then(Value::as_str) {
                item.insert("item_id".to_string(), Value::String(format!("file:{sha}")));
            }
        }
        out.push(item);
    }
    Ok(out)
}

pub(crate) fn alive(root: &Path, item: &Map<String, Value>) -> bool {
    if item.get("kind").and_then(Value::as_str) == Some("text") {
        return true;
    }
    own_file(root, item.get("path").unwrap_or(&Value::Null))
        .map(|path| path.is_file())
        .unwrap_or(false)
}

fn layer_index(layer: &str) -> usize {
    LAYERS
        .iter()
        .position(|value| *value == layer)
        .unwrap_or(99)
}

fn created(item: &Map<String, Value>) -> f64 {
    item.get("created_at")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
}

fn items(root: &Path, source: Option<&str>) -> Result<Vec<Map<String, Value>>, String> {
    let items = read_items(root)?;
    let mut newest: HashMap<(String, String, String, String), Map<String, Value>> = HashMap::new();
    for item in items {
        if let Some(source) = source {
            if item.get("derived_from").and_then(Value::as_str) != Some(source) {
                continue;
            }
        }
        if !alive(root, &item) {
            continue;
        }
        let slot = (
            item.get("derived_from")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            item.get("layer")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            item.get("range_in")
                .map(Value::to_string)
                .unwrap_or_default(),
            item.get("range_out")
                .map(Value::to_string)
                .unwrap_or_default(),
        );
        let replace = newest
            .get(&slot)
            .is_none_or(|current| created(&item) >= created(current));
        if replace {
            newest.insert(slot, item);
        }
    }
    let mut out: Vec<Map<String, Value>> = newest.into_values().collect();
    out.sort_by(|left, right| {
        let key = |item: &Map<String, Value>| {
            (
                item.get("derived_from")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                layer_index(item.get("layer").and_then(Value::as_str).unwrap_or("")),
                created(item),
            )
        };
        let left = key(left);
        let right = key(right);
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.cmp(&right.1))
            .then_with(|| {
                left.2
                    .partial_cmp(&right.2)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });
    Ok(out)
}

pub(crate) fn public_item(item: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    for (key, value) in item {
        if key != "keypoints" {
            out.insert(key.clone(), value.clone());
        }
    }
    Value::Object(out)
}

fn get(root: &Path, item_id: &str) -> Result<Option<Map<String, Value>>, String> {
    for item in read_items(root)? {
        let matches = item.get("key").and_then(Value::as_str) == Some(item_id)
            || item.get("item_id").and_then(Value::as_str) == Some(item_id);
        if matches && alive(root, &item) {
            return Ok(Some(item));
        }
    }
    Ok(None)
}

fn layer_label(layer: &str) -> &'static str {
    LAYER_LABELS
        .iter()
        .find(|(value, _)| *value == layer)
        .map(|(_, label)| *label)
        .unwrap_or("Layer")
}

fn handoff(item: &Map<String, Value>, usage: &str) -> Result<Value, String> {
    let layer = item.get("layer").and_then(Value::as_str).unwrap_or("");
    let item_id = item.get("item_id").cloned().unwrap_or(Value::Null);
    match usage {
        "motion_guide" => {
            if item.get("kind").and_then(Value::as_str) != Some("video")
                || !matches!(layer, "pose" | "depth" | "edges" | "lineart")
            {
                return Err("Only a pose, depth, edges or line-art clip guides motion.".to_string());
            }
            let path = item.get("path").cloned().unwrap_or(Value::Null);
            Ok(json!({
                "use": usage,
                "slot": "control_video",
                "path": path,
                "label": format!("{} · {}", layer_label(layer), item.get("source_label").and_then(Value::as_str).unwrap_or("clip")),
                "layer": layer,
                "item_id": item_id,
                "submit_args": {"control_video": item.get("path").cloned().unwrap_or(Value::Null)}
            }))
        }
        "camera" => {
            let Some(sentence) = item.get("sentence").filter(|value| !value.is_null()) else {
                return Err("Only a camera-move layer carries a camera sentence.".to_string());
            };
            if layer != "camera" {
                return Err("Only a camera-move layer carries a camera sentence.".to_string());
            }
            Ok(json!({
                "use": usage,
                "prompt_part": "camera",
                "text": sentence,
                "reliable": item.get("camera").and_then(|camera| camera.get("reliable")).cloned().unwrap_or(Value::Bool(false)),
                "item_id": item_id
            }))
        }
        "image_control" => {
            if item.get("kind").and_then(Value::as_str) != Some("image")
                || !matches!(layer, "pose" | "depth" | "edges" | "lineart")
            {
                return Err(
                    "Only a pose, depth, edges or line-art picture controls a picture.".to_string(),
                );
            }
            Ok(json!({
                "use": usage,
                "control": layer,
                "path": item.get("path").cloned().unwrap_or(Value::Null),
                "item_id": item_id,
                "width": item.get("width").cloned().unwrap_or(Value::Null),
                "height": item.get("height").cloned().unwrap_or(Value::Null)
            }))
        }
        _ => Err(format!("Unknown use {usage:?}.")),
    }
}

fn valid_schema(schema: Option<&str>) -> bool {
    schema.is_none_or(|schema| schema == SCHEMA)
}

pub async fn list(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ControlListBody>,
) -> Response {
    if !valid_schema(body.schema.as_deref()) || !valid_owner_scope(&body.owner_scope) {
        return error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The control request is invalid",
        );
    }
    let Some(root) = store_root(&state, &body.owner_scope) else {
        return error(
            StatusCode::NOT_FOUND,
            "project_not_found",
            "Project not found",
        );
    };
    let items = match items(&root, body.derived_from.as_deref()) {
        Ok(items) => items,
        Err(message) => {
            return error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "control_layers_unreadable",
                &message,
            )
        }
    };
    let mut groups: Vec<(String, Vec<Value>)> = Vec::new();
    for item in &items {
        let source = item
            .get("derived_from")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        match groups.iter_mut().find(|(key, _)| *key == source) {
            Some((_, values)) => values.push(public_item(item)),
            None => groups.push((source, vec![public_item(item)])),
        }
    }
    let groups: Vec<Value> = groups
        .into_iter()
        .map(|(source, values)| {
            json!({
                "derived_from": source,
                "source_label": values.first().and_then(|value| value.get("source_label")).cloned().unwrap_or(Value::Null),
                "source_kind": values.first().and_then(|value| value.get("source_kind")).cloned().unwrap_or(Value::Null),
                "items": values
            })
        })
        .collect();
    Json(json!({
        "schema": SCHEMA,
        "owner_scope": body.owner_scope,
        "groups": groups,
        "count": items.len()
    }))
    .into_response()
}

pub async fn use_layer(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ControlUseBody>,
) -> Response {
    if !valid_schema(body.schema.as_deref())
        || !valid_owner_scope(&body.owner_scope)
        || !body.item_id.starts_with("file:")
        || body.item_id.len() != 69
    {
        return error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The control request is invalid",
        );
    }
    if !matches!(
        body.usage.as_str(),
        "motion_guide" | "camera" | "image_control"
    ) {
        return error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The control request is invalid",
        );
    }
    let Some(root) = store_root(&state, &body.owner_scope) else {
        return error(
            StatusCode::NOT_FOUND,
            "project_not_found",
            "Project not found",
        );
    };
    let item = match get(&root, &body.item_id) {
        Ok(Some(item)) => item,
        Ok(None) => {
            return error(
                StatusCode::NOT_FOUND,
                "control_item_unknown",
                "That layer is not in this project.",
            )
        }
        Err(message) => {
            return error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "control_layers_unreadable",
                &message,
            )
        }
    };
    let answer = match handoff(&item, &body.usage) {
        Ok(answer) => answer,
        Err(message) => return error(StatusCode::UNPROCESSABLE_ENTITY, "wrong_use", &message),
    };
    if body.usage == "motion_guide" && project_id(&body.owner_scope).is_none() {
        return error(
            StatusCode::CONFLICT,
            "control_needs_project",
            "Motion guides need a project: open or create one, then extract the layer there.",
        );
    }
    let mut answer = answer;
    if answer.get("path").is_some() {
        answer["approve_root"] = Value::String(root.to_string_lossy().to_string());
    }
    Json(json!({
        "schema": SCHEMA,
        "owner_scope": body.owner_scope,
        "use": answer
    }))
    .into_response()
}
