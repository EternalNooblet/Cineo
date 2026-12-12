//! `/api/projects/timeline/refs`: every source ref the cut uses.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::{timeline_error, valid_project_id, AppState, ProjectReferenceBody};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimelineRefsBody {
    project_ref: ProjectReferenceBody,
    #[serde(default)]
    resolve: bool,
}

pub(crate) fn refs_of(state: &Value) -> Vec<Value> {
    let mut order: Vec<String> = Vec::new();
    let mut entries: HashMap<String, Map<String, Value>> = HashMap::new();
    let Some(timelines) = state.get("timelines").and_then(Value::as_array) else {
        return Vec::new();
    };
    for timeline in timelines {
        let Some(timeline_id) = timeline.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(tracks) = timeline.get("tracks").and_then(Value::as_array) else {
            continue;
        };
        for track in tracks {
            let Some(items) = track.get("items").and_then(Value::as_array) else {
                continue;
            };
            for item in items {
                if item.get("type").and_then(Value::as_str) != Some("clip") {
                    continue;
                }
                let Some(source) = item.get("source") else {
                    continue;
                };
                if source.get("kind").and_then(Value::as_str) == Some("cut") {
                    continue;
                }
                let Some(reference) = source.get("ref").and_then(Value::as_str) else {
                    continue;
                };
                if !entries.contains_key(reference) {
                    order.push(reference.to_string());
                    let mut entry = Map::new();
                    entry.insert("ref".to_string(), Value::String(reference.to_string()));
                    entry.insert(
                        "kind".to_string(),
                        source.get("kind").cloned().unwrap_or(Value::Null),
                    );
                    entry.insert("timelines".to_string(), json!([]));
                    entry.insert("clips".to_string(), json!(0));
                    entries.insert(reference.to_string(), entry);
                }
                let entry = entries.get_mut(reference).expect("entry");
                let clips = entry["clips"].as_u64().unwrap_or(0) + 1;
                entry.insert("clips".to_string(), Value::from(clips));
                let timelines = entry["timelines"].as_array_mut().expect("timelines");
                if !timelines
                    .iter()
                    .any(|value| value.as_str() == Some(timeline_id))
                {
                    timelines.push(Value::String(timeline_id.to_string()));
                }
            }
        }
    }
    order
        .into_iter()
        .filter_map(|reference| entries.remove(&reference))
        .map(Value::Object)
        .collect()
}

pub async fn refs(
    State(state): State<Arc<AppState>>,
    Json(body): Json<TimelineRefsBody>,
) -> Response {
    if !valid_project_id(&body.project_ref.project_id) {
        return timeline_error("invalid_timeline", "The project identity is invalid");
    }
    let directory = match body.project_ref.directory.clone() {
        Some(directory) if !directory.trim().is_empty() => std::path::PathBuf::from(directory),
        _ => match cineo_store::project::find_recent(
            &state.layout.home,
            &body.project_ref.project_id,
        ) {
            Ok(directory) => directory,
            Err(error) => return timeline_error(&error.code, &error.message),
        },
    };
    match cineo_store::project::read_timeline(
        &state.layout.home,
        &body.project_ref.project_id,
        body.project_ref.directory.as_deref(),
    ) {
        Ok(timeline) => {
            let state_value = timeline.get("state").cloned().unwrap_or(Value::Null);
            let mut payload = json!({
                "revision": timeline.get("revision").and_then(Value::as_u64).unwrap_or(0),
                "refs": refs_of(&state_value)
            });
            if body.resolve {
                payload["sources"] = json!(crate::timeline_resolve::sources(
                    &state,
                    &directory,
                    &body.project_ref.project_id,
                    &state_value
                ));
            }
            Json(payload).into_response()
        }
        Err(error) => timeline_error(&error.code, &error.message),
    }
}
