//! Cuts as items (lane w23-bins, CUT-180): a cut placed inside another cut (a
//! nested clip). Ports `dashboard/timeline/nest.py`.
//!
//! A nested clip is an ordinary clip whose `source` is
//! `{kind: "cut", ref: <timeline id>}`; its `media_info.frames` is the inner
//! cut's length when it was placed (the clip's own length rule), its
//! `source_rate` the inner cut's rate. Rules (refusals carry a reason code):
//! - `nest_cycle`: a cut never contains itself, directly or through other cuts;
//! - `nest_rate`: the inner cut runs at the outer cut's rate;
//! - `not_found`: the ref names a cut of this document;
//! - `nest_empty`: the inner cut has nothing to place.

use serde_json::{json, Value};

use crate::TimelineError;

pub const KIND: &str = "cut";

fn err(code: &str, message: String) -> TimelineError {
    TimelineError::new(code, &message)
}

/// The picture (video) tracks of a cut, in document order.
fn picture_tracks(timeline: &Value) -> Vec<&Value> {
    timeline
        .get("tracks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|track| track.get("kind").and_then(Value::as_str) == Some("video"))
        .collect()
}

/// The cut ids this cut's picture tracks place directly (first-seen order).
pub fn nested_refs(timeline: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for track in picture_tracks(timeline) {
        for item in track
            .get("items")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let source = item.get("source");
            if item.get("type").and_then(Value::as_str) == Some("clip")
                && source.and_then(|source| source.get("kind")).and_then(Value::as_str) == Some(KIND)
            {
                if let Some(reference) = source.and_then(|source| source.get("ref")).and_then(Value::as_str) {
                    if !out.iter().any(|seen| seen == reference) {
                        out.push(reference.to_string());
                    }
                }
            }
        }
    }
    out
}

/// The cut's length: the end of its last item on any track (timeline_export.model.timeline_end).
pub fn timeline_length(timeline: &Value) -> i64 {
    let mut end = 0_i64;
    for track in timeline
        .get("tracks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let kind = track.get("kind").and_then(Value::as_str).unwrap_or("");
        if kind == "music" {
            if let Some(music) = track.get("music").filter(|music| music.is_object()) {
                let start = music.get("record_start_frame").and_then(Value::as_i64).unwrap_or(0);
                let duration = music.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
                end = end.max(start + duration);
            }
            continue;
        }
        if kind == "video" && track.get("role").and_then(Value::as_str) == Some("storyline") {
            let total: i64 = track
                .get("items")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|item| item.get("duration_frames").and_then(Value::as_i64).unwrap_or(0))
                .sum();
            end = end.max(total);
            continue;
        }
        for item in track
            .get("items")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if item.get("type").and_then(Value::as_str) == Some("clip") {
                if let Some(start) = item.get("record_start_frame").and_then(Value::as_i64) {
                    let duration = item.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
                    end = end.max(start + duration);
                }
            }
        }
    }
    end
}

/// Every cut of the document by id (document order).
fn by_id(state: &Value) -> Vec<(String, Value)> {
    state
        .get("timelines")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|timeline| {
            timeline
                .get("id")
                .and_then(Value::as_str)
                .map(|id| (id.to_string(), timeline.clone()))
        })
        .collect()
}

fn cut_name(state: &Value, ident: &str) -> String {
    by_id(state)
        .into_iter()
        .find(|(id, _)| id == ident)
        .map(|(_, timeline)| {
            timeline
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(ident)
                .to_string()
        })
        .unwrap_or_else(|| ident.to_string())
}

/// The cuts that place cut `ident` directly (document order).
pub fn users(state: &Value, ident: &str) -> Vec<String> {
    by_id(state)
        .into_iter()
        .filter(|(_, timeline)| nested_refs(timeline).iter().any(|reference| reference == ident))
        .map(|(id, _)| id)
        .collect()
}

fn rate_of(timeline: &Value) -> Value {
    timeline.get("rate").cloned().unwrap_or_else(|| json!({"num": 24, "den": 1}))
}

fn same_rate(left: &Value, right: &Value) -> bool {
    left.get("num").and_then(Value::as_i64) == right.get("num").and_then(Value::as_i64)
        && left.get("den").and_then(Value::as_i64) == right.get("den").and_then(Value::as_i64)
}

/// Every nested clip names a cut of the document at its own rate, and no cut
/// contains itself (depth-first; a back edge is a cycle).
pub fn check_state(state: &Value) -> Result<(), TimelineError> {
    let cuts = by_id(state);
    for (_, timeline) in &cuts {
        for reference in nested_refs(timeline) {
            let Some((_, inner)) = cuts.iter().find(|(id, _)| *id == reference) else {
                return Err(err(
                    "not_found",
                    format!("{}: the nested cut {reference} does not exist", timeline.get("id").and_then(Value::as_str).unwrap_or("?")),
                ));
            };
            if !same_rate(&rate_of(inner), &rate_of(timeline)) {
                let inner_rate = rate_of(inner);
                let outer_rate = rate_of(timeline);
                return Err(err(
                    "nest_rate",
                    format!(
                        "{}: the nested cut {} runs at {}/{} fps, this cut at {}/{}",
                        timeline.get("id").and_then(Value::as_str).unwrap_or("?"),
                        inner.get("name").and_then(Value::as_str).unwrap_or(reference.as_str()),
                        inner_rate.get("num").and_then(Value::as_i64).unwrap_or(0),
                        inner_rate.get("den").and_then(Value::as_i64).unwrap_or(0),
                        outer_rate.get("num").and_then(Value::as_i64).unwrap_or(0),
                        outer_rate.get("den").and_then(Value::as_i64).unwrap_or(0),
                    ),
                ));
            }
        }
    }
    // Depth-first over the nest graph; a back edge is a cycle.
    let mut state_of: std::collections::BTreeMap<String, u8> = std::collections::BTreeMap::new();
    let mut path: Vec<String> = Vec::new();
    for (ident, _) in &cuts {
        if state_of.get(ident).is_none() {
            visit(state, &cuts, ident, &mut state_of, &mut path)?;
        }
    }
    Ok(())
}

fn visit(
    state: &Value,
    cuts: &[(String, Value)],
    ident: &str,
    state_of: &mut std::collections::BTreeMap<String, u8>,
    path: &mut Vec<String>,
) -> Result<(), TimelineError> {
    state_of.insert(ident.to_string(), 1);
    let timeline = cuts
        .iter()
        .find(|(id, _)| id == ident)
        .map(|(_, timeline)| timeline.clone())
        .unwrap_or_else(|| json!({}));
    for reference in nested_refs(&timeline) {
        if state_of.get(reference.as_str()) == Some(&1) {
            let mut names: Vec<String> = path.clone();
            names.push(ident.to_string());
            names.push(reference.clone());
            let names = names
                .iter()
                .map(|id| cut_name(state, id))
                .collect::<Vec<_>>()
                .join(" > ");
            return Err(err("nest_cycle", format!("a cut cannot contain itself ({names})")));
        }
        if state_of.get(reference.as_str()).is_none() {
            path.push(ident.to_string());
            visit(state, cuts, &reference, state_of, path)?;
            path.pop();
        }
    }
    state_of.insert(ident.to_string(), 2);
    Ok(())
}

/// `(media_info, source_rate)` of cut `reference` as a nested source; refuses
/// an unknown or empty cut. `outer` is the cut the nest is placed in (for the
/// self-containment check).
pub fn media_info(
    state: &Value,
    reference: &Value,
    outer: Option<&Value>,
) -> Result<(Value, Value), TimelineError> {
    // the reference reads a non-string ref as `by_id(state).get(ref)` -> None and
    // prints the ref the way Python would (None as "None", numbers bare)
    let shown = match reference {
        Value::String(text) => text.clone(),
        Value::Null => "None".to_string(),
        other => other.to_string(),
    };
    let inner = reference
        .as_str()
        .and_then(|reference| by_id(state).into_iter().find(|(id, _)| id == reference));
    let Some((_, inner)) = inner else {
        return Err(err("not_found", format!("the cut {shown} does not exist")));
    };
    let reference = reference.as_str().unwrap_or("");
    let frames = timeline_length(&inner);
    if frames < 1 {
        return Err(err(
            "nest_empty",
            format!("the cut {} is empty; there is nothing to place", inner.get("name").and_then(Value::as_str).unwrap_or(reference)),
        ));
    }
    if let Some(outer) = outer {
        if outer.get("id").and_then(Value::as_str) == Some(reference) {
            return Err(err(
                "nest_cycle",
                format!("a cut cannot contain itself ({})", inner.get("name").and_then(Value::as_str).unwrap_or(reference)),
            ));
        }
    }
    let info = json!({
        "frames": frames,
        "width": inner.get("format").and_then(|format| format.get("width")).cloned().unwrap_or(Value::Null),
        "height": inner.get("format").and_then(|format| format.get("height")).cloned().unwrap_or(Value::Null),
        "has_audio": false
    });
    Ok((info, rate_of(&inner)))
}

/// `delete_timeline`: delete one cut. Never the last cut (`last_cut`), never a
/// cut another cut places (`cut_in_use`). When it was the active cut, the next
/// cut in the list (else the previous) becomes active.
pub fn op_delete_timeline(state: &mut Value, op: &Value) -> Result<Value, TimelineError> {
    let ident = op
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| TimelineError::new("invalid_op", "id is required"))?;
    let unknown = !op
        .as_object()
        .into_iter()
        .flat_map(|map| map.keys())
        .any(|key| key == "id" || key == "op" || key == "timeline");
    if unknown {
        let extra = op
            .as_object()
            .into_iter()
            .flat_map(|map| map.keys())
            .filter(|key| key.as_str() != "id" && key.as_str() != "op" && key.as_str() != "timeline")
            .next();
        return Err(TimelineError::new(
            "invalid_op",
            &format!("delete_timeline: unknown argument {}", extra.cloned().unwrap_or_default()),
        ));
    }
    let timelines = state
        .get("timelines")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let Some(index) = timelines.iter().position(|timeline| timeline.get("id").and_then(Value::as_str) == Some(ident)) else {
        return Err(err("not_found", format!("timeline {ident} does not exist")));
    };
    if timelines.len() == 1 {
        let name = timelines[index].get("name").and_then(Value::as_str).unwrap_or(ident);
        return Err(err("last_cut", format!("{name} is the project's only cut")));
    }
    let holders: Vec<String> = users(state, ident).into_iter().filter(|holder| holder != ident).collect();
    if !holders.is_empty() {
        let names = holders
            .iter()
            .map(|holder| cut_name(state, holder))
            .collect::<Vec<_>>()
            .join(", ");
        let name = timelines[index].get("name").and_then(Value::as_str).unwrap_or(ident);
        return Err(err("cut_in_use", format!("{name} is inside {names}")));
    }
    let active = state.get("active").and_then(Value::as_str) == Some(ident);
    state["timelines"].as_array_mut().expect("timelines").remove(index);
    if active {
        let next = state["timelines"]
            .as_array()
            .expect("timelines")
            .get(index.min(state["timelines"].as_array().expect("timelines").len() - 1))
            .and_then(|timeline| timeline.get("id").cloned())
            .unwrap_or(Value::Null);
        state["active"] = next;
    }
    Ok(json!({"op": "delete_timeline", "removed": [ident]}))
}
