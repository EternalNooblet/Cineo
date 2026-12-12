#![allow(clippy::result_large_err)]

//! Minimal `studio.timeline/1` mutation and summary support for the Rust port.

use std::collections::{BTreeMap, BTreeSet};

use num_traits::Zero;
use serde_json::{json, Value};

mod nest;
pub mod frame;
pub mod frame_math;
pub mod retime;
pub mod speed_curve;
mod volume;

pub use nest::{check_state as check_nest_state, media_info as nest_media_info, nested_refs, timeline_length};
pub use speed_curve::{
    average_speed, check_keys, constant_keys, duration_for, keys_of, key_rows, normalise, offsets,
    position, q_of, source_frames, source_map, speed_at, Fract, Key,
};
pub use volume::{duck_inputs, duck_on, key_sources, reduck, KeySource};

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct TimelineError {
    pub code: String,
    pub message: String,
    /// The batch position of the op that refused (lane parity: every refusal of an
    /// `apply_ops` batch answers `op_index`).
    pub op_index: Option<usize>,
}

impl TimelineError {
    pub fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
            op_index: None,
        }
    }
}

pub fn default_state() -> Value {
    json!({
        "active": "tl_1",
        "timelines": [{
            "id": "tl_1",
            "name": "Cut 1",
            "rate": {"num": 24, "den": 1},
            "format": {"width": 1280, "height": 704, "fit": "fit"},
            "start_tc_frame": 86400,
            "tracks": [
                {"id": "V1", "kind": "video", "role": "storyline", "enabled": true, "locked": false, "items": []},
                {"id": "V2", "kind": "video", "role": "overlay", "enabled": true, "locked": false, "items": []},
                {"id": "M1", "kind": "music", "enabled": true, "locked": false, "music": null}
            ],
            "transitions": [],
            "markers": []
        }],
        "slots": []
    })
}

fn active_timeline_index(state: &Value, op: &Value) -> Result<usize, TimelineError> {
    let timelines = state
        .get("timelines")
        .and_then(Value::as_array)
        .ok_or_else(|| TimelineError::new("invalid_timeline", "timelines is missing"))?;
    // `ops._timeline`: the wanted id is the raw `timeline` argument or the active id, compared
    // against the timeline ids; a miss refuses.
    let wanted = match op.get("timeline") {
        Some(value) => value.clone(),
        None => state.get("active").cloned().unwrap_or(Value::Null),
    };
    timelines
        .iter()
        .position(|timeline| timeline.get("id") == Some(&wanted))
        .ok_or_else(|| {
            TimelineError::new("not_found", &format!("timeline {} does not exist", render_value(&wanted)))
        })
}

/// Render a value the way the reference's f-strings do (a string renders bare; Python's
/// `True`/`False`/`None` keep their capitalisation).
pub(crate) fn render_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Null => "None".to_string(),
        other => other.to_string(),
    }
}

fn item_position(
    state: &Value,
    id: &str,
    op: &Value,
) -> Result<(usize, usize, usize), TimelineError> {
    let timeline_index = active_timeline_index(state, op)?;
    let timeline = &state["timelines"][timeline_index];
    for (track_index, track) in timeline["tracks"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        for (item_index, item) in track
            .get("items")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            if item.get("id").and_then(Value::as_str) == Some(id) {
                return Ok((timeline_index, track_index, item_index));
            }
        }
    }
    Err(TimelineError::new(
        "not_found",
        &format!("clip {id} is not in the cut"),
    ))
}

fn item_mut<'a>(
    state: &'a mut Value,
    id: &str,
    op: &Value,
) -> Result<&'a mut Value, TimelineError> {
    let (timeline_index, track_index, item_index) = item_position(state, id, op)?;
    Ok(&mut state["timelines"][timeline_index]["tracks"][track_index]["items"][item_index])
}

fn track_mut<'a>(
    state: &'a mut Value,
    id: &str,
    op: &Value,
) -> Result<&'a mut Value, TimelineError> {
    let timeline_index = active_timeline_index(state, op)?;
    state["timelines"][timeline_index]["tracks"]
        .as_array_mut()
        .and_then(|tracks| {
            tracks
                .iter_mut()
                .find(|track| track.get("id").and_then(Value::as_str) == Some(id))
        })
        .ok_or_else(|| TimelineError::new("not_found", &format!("track {id} is not in the cut")))
}

fn all_ids(state: &Value) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for timeline in state
        .get("timelines")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        for track in timeline
            .get("tracks")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            for item in track
                .get("items")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(id) = item.get("id").and_then(Value::as_str) {
                    out.insert(id.to_string());
                }
            }
        }
        for marker in timeline
            .get("markers")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(id) = marker.get("id").and_then(Value::as_str) {
                out.insert(id.to_string());
            }
        }
        for transition in timeline
            .get("transitions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(id) = transition.get("id").and_then(Value::as_str) {
                out.insert(id.to_string());
            }
        }
    }
    out
}

fn next_id(state: &Value, prefix: &str) -> String {
    let mut highest = 0_u64;
    for id in all_ids(state) {
        if let Some(number) = id
            .strip_prefix(prefix)
            .and_then(|value| value.parse::<u64>().ok())
        {
            highest = highest.max(number);
        }
    }
    format!("{prefix}{}", highest + 1)
}

fn audio_track_index(
    state: &Value,
    timeline_index: usize,
    op: &Value,
) -> Result<usize, TimelineError> {
    let tracks = state["timelines"][timeline_index]["tracks"]
        .as_array()
        .ok_or_else(|| TimelineError::new("invalid_timeline", "tracks is missing"))?;
    if op.get("track").is_some() && op.get("role").is_some() {
        return Err(TimelineError::new(
            "invalid_op",
            "place_audio takes track or role, not both",
        ));
    }
    if let Some(track_id) = op.get("track").and_then(Value::as_str) {
        let Some(index) = tracks
            .iter()
            .position(|track| track.get("id").and_then(Value::as_str) == Some(track_id))
        else {
            return Err(TimelineError::new(
                "not_found",
                &format!("track {track_id} does not exist"),
            ));
        };
        if tracks[index].get("kind").and_then(Value::as_str) != Some("audio") {
            return Err(TimelineError::new(
                "invalid_op",
                &format!("{track_id} is not a sound track"),
            ));
        }
        return Ok(index);
    }
    let role = op.get("role").and_then(Value::as_str).unwrap_or("dialogue");
    if !matches!(role, "dialogue" | "music" | "effects") {
        return Err(TimelineError::new(
            "invalid_op",
            "role must be one of dialogue, music, effects",
        ));
    }
    Ok(tracks
        .iter()
        .position(|track| {
            track.get("kind").and_then(Value::as_str) == Some("audio")
                && track.get("role").and_then(Value::as_str) == Some(role)
        })
        .unwrap_or(usize::MAX))
}

fn place_audio(state: &mut Value, op: &Value) -> Result<Value, TimelineError> {
    let at = op
        .get("at_frame")
        .and_then(Value::as_i64)
        .filter(|value| *value >= 0)
        .ok_or_else(|| TimelineError::new("invalid_op", "at_frame must be an integer in 0.."))?;
    let timeline_index = active_timeline_index(state, op)?;
    let mut track_index = audio_track_index(state, timeline_index, op)?;
    let timeline_rate = state["timelines"][timeline_index]["rate"].clone();
    if track_index == usize::MAX {
        let tracks = state["timelines"][timeline_index]["tracks"]
            .as_array()
            .ok_or_else(|| TimelineError::new("invalid_timeline", "tracks is missing"))?;
        let audio_count = tracks
            .iter()
            .filter(|track| track.get("kind").and_then(Value::as_str) == Some("audio"))
            .count();
        if audio_count >= 3 {
            return Err(TimelineError::new(
                "track_full",
                "a cut holds at most 3 sound tracks (A1-A3)",
            ));
        }
        let used: BTreeSet<String> = tracks
            .iter()
            .filter_map(|track| track.get("id").and_then(Value::as_str))
            .map(ToString::to_string)
            .collect();
        let ident = (1..=4)
            .map(|number| format!("A{number}"))
            .find(|candidate| !used.contains(candidate))
            .ok_or_else(|| {
                TimelineError::new("track_full", "a cut holds at most 3 sound tracks (A1-A3)")
            })?;
        let role = op.get("role").and_then(Value::as_str).unwrap_or("dialogue");
        let tracks = state["timelines"][timeline_index]["tracks"]
            .as_array_mut()
            .expect("tracks");
        tracks.push(json!({
            "id": ident,
            "kind": "audio",
            "role": role,
            "gain_db": 0,
            "mute": false,
            "solo": false,
            "locked": false,
            "items": []
        }));
        track_index = tracks.len() - 1;
    }
    if state["timelines"][timeline_index]["tracks"][track_index]
        .get("locked")
        .and_then(Value::as_bool)
        == Some(true)
    {
        let id = state["timelines"][timeline_index]["tracks"][track_index]["id"]
            .as_str()
            .unwrap_or("track");
        return Err(TimelineError::new(
            "locked",
            &format!("track {id} is locked"),
        ));
    }
    let Some(spec) = op.get("clip").and_then(Value::as_object) else {
        return Err(TimelineError::new("invalid_op", "clip must be an object"));
    };
    let source = spec
        .get("source")
        .cloned()
        .ok_or_else(|| TimelineError::new("invalid_op", "clip: missing field source"))?;
    let media_info = spec
        .get("media_info")
        .cloned()
        .ok_or_else(|| TimelineError::new("invalid_op", "clip: missing field media_info"))?;
    let frames = media_info
        .get("frames")
        .and_then(Value::as_i64)
        .ok_or_else(|| {
            TimelineError::new(
                "invalid_op",
                "clip: media_info.frames, source_in_frame or source_rate is invalid",
            )
        })?;
    let source_in = spec
        .get("source_in_frame")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let source_rate = spec
        .get("source_rate")
        .cloned()
        .unwrap_or(timeline_rate.clone());
    let rate_ok = ["num", "den"].iter().all(|key| {
        source_rate
            .get(*key)
            .and_then(Value::as_i64)
            .is_some_and(|value| value >= 1)
    });
    if frames < 0 || source_in < 0 || !rate_ok {
        return Err(TimelineError::new(
            "invalid_op",
            "clip: media_info.frames, source_in_frame or source_rate is invalid",
        ));
    }
    let gain = spec.get("gain_db").and_then(Value::as_f64).unwrap_or(0.0);
    if !(-60.0..=24.0).contains(&gain) {
        return Err(TimelineError::new(
            "invalid_op",
            "clip: gain_db must be a number in 0.1 dB steps in -60..24",
        ));
    }
    let gain = {
        let tenths = (gain * 10.0).round() as i64;
        if tenths % 10 == 0 {
            Value::from(tenths / 10)
        } else {
            Value::from(tenths as f64 / 10.0)
        }
    };
    let duration = spec
        .get("duration_frames")
        .and_then(Value::as_i64)
        .unwrap_or(frames - source_in);
    if duration < 0 {
        return Err(TimelineError::new(
            "invalid_op",
            "clip: duration_frames is invalid",
        ));
    }
    let ident = spec
        .get("id")
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .unwrap_or_else(|| next_id(state, "a"));
    if all_ids(state).contains(&ident) {
        return Err(TimelineError::new(
            "invalid_op",
            &format!("clip id {ident} is already used"),
        ));
    }
    let end = at + duration;
    let tracks = state["timelines"][timeline_index]["tracks"]
        .as_array()
        .expect("tracks");
    let track_id = tracks[track_index]
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if let Some(hit) = tracks[track_index]
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|item| {
            let start = item
                .get("record_start_frame")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let length = item
                .get("duration_frames")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            start < end && at < start + length
        })
        .and_then(|item| item.get("id").and_then(Value::as_str))
    {
        return Err(TimelineError::new(
            "overlap",
            &format!("{ident} would overlap {hit} on {track_id}"),
        ));
    }
    let item = json!({
        "id": ident,
        "type": "clip",
        "duration_frames": duration,
        "source": source,
        "source_in_frame": source_in,
        "source_rate": source_rate,
        "media_info": {
            "frames": media_info.get("frames").cloned().unwrap_or(Value::Null),
            "sample_rate": media_info.get("sample_rate").cloned().unwrap_or(Value::Null),
            "channels": media_info.get("channels").cloned().unwrap_or(Value::Null)
        },
        "record_start_frame": at,
        "gain_db": gain,
        "fade_in_frames": spec.get("fade_in_frames").and_then(Value::as_i64).unwrap_or(0),
        "fade_out_frames": spec.get("fade_out_frames").and_then(Value::as_i64).unwrap_or(0),
        "enabled": spec.get("enabled").and_then(Value::as_bool).unwrap_or(true),
        "label": spec.get("label").and_then(Value::as_str).unwrap_or(""),
        "note": spec.get("note").and_then(Value::as_str).unwrap_or("")
    });
    let tracks = state["timelines"][timeline_index]["tracks"]
        .as_array_mut()
        .expect("tracks");
    let items = tracks[track_index]["items"].as_array_mut().expect("items");
    items.push(item);
    items.sort_by_key(|item| {
        item.get("record_start_frame")
            .and_then(Value::as_i64)
            .unwrap_or(0)
    });
    Ok(json!({"op": "place_audio", "track": track_id, "created": [ident]}))
}

fn place_music(state: &mut Value, op: &Value) -> Result<Value, TimelineError> {
    let track_sha = op
        .get("track_sha256")
        .and_then(Value::as_str)
        .filter(|value| value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or_else(|| {
            TimelineError::new("invalid_op", "track_sha256 must be a sha256 (64 hex)")
        })?;
    let map_id = op
        .get("map_id")
        .and_then(Value::as_str)
        .filter(|value| value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or_else(|| TimelineError::new("invalid_op", "map_id must be a sha256 (64 hex)"))?;
    let start = op
        .get("record_start_frame")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let source_in = op
        .get("source_in_frame")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let duration = op
        .get("duration_frames")
        .and_then(Value::as_i64)
        .filter(|value| *value >= 1)
        .ok_or_else(|| {
            TimelineError::new("invalid_op", "duration_frames must be a whole number >= 1")
        })?;
    if start < 0 || source_in < 0 {
        return Err(TimelineError::new(
            "invalid_op",
            "record_start_frame and source_in_frame must be whole numbers >= 0",
        ));
    }
    let timeline_index = active_timeline_index(state, op)?;
    let ident = next_id(state, "a");
    let timeline_rate = state["timelines"][timeline_index]["rate"].clone();
    let tracks = state["timelines"][timeline_index]["tracks"]
        .as_array_mut()
        .ok_or_else(|| TimelineError::new("invalid_timeline", "tracks is missing"))?;
    if let Some(lane) = tracks
        .iter_mut()
        .find(|track| track.get("kind").and_then(Value::as_str) == Some("music"))
    {
        if lane.get("locked").and_then(Value::as_bool) == Some(true) {
            return Err(TimelineError::new("locked", "the music lane is locked"));
        }
        if lane.get("music").is_some_and(|music| !music.is_null()) {
            lane["music"] = Value::Null;
        }
    }
    let mut track_index = tracks.iter().position(|track| {
        track.get("kind").and_then(Value::as_str) == Some("audio")
            && track.get("role").and_then(Value::as_str) == Some("music")
    });
    if track_index.is_none() {
        let audio_count = tracks
            .iter()
            .filter(|track| track.get("kind").and_then(Value::as_str) == Some("audio"))
            .count();
        if audio_count >= 3 {
            return Err(TimelineError::new(
                "track_full",
                "a cut holds at most 3 sound tracks (A1-A3)",
            ));
        }
        let used: BTreeSet<String> = tracks
            .iter()
            .filter_map(|track| track.get("id").and_then(Value::as_str))
            .map(ToString::to_string)
            .collect();
        let ident = (1..=4)
            .map(|number| format!("A{number}"))
            .find(|candidate| !used.contains(candidate))
            .ok_or_else(|| {
                TimelineError::new("track_full", "a cut holds at most 3 sound tracks (A1-A3)")
            })?;
        tracks.push(json!({
            "id": ident,
            "kind": "audio",
            "role": "music",
            "gain_db": 0,
            "mute": false,
            "solo": false,
            "locked": false,
            "items": []
        }));
        track_index = Some(tracks.len() - 1);
    }
    let track_index = track_index.expect("music track");
    if tracks[track_index].get("locked").and_then(Value::as_bool) == Some(true) {
        let id = tracks[track_index]
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("track")
            .to_string();
        return Err(TimelineError::new(
            "locked",
            &format!("track {id} is locked"),
        ));
    }
    let track_id = tracks[track_index]
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let same = format!("file:{track_sha}");
    let mut removed = BTreeSet::new();
    if let Some(items) = tracks[track_index]
        .get_mut("items")
        .and_then(Value::as_array_mut)
    {
        items.retain(|item| {
            let referenced = item
                .get("source")
                .and_then(|source| source.get("ref"))
                .and_then(Value::as_str)
                == Some(same.as_str());
            let has_map = item.get("map_id").is_some_and(|value| !value.is_null());
            let drop = referenced || has_map;
            if drop {
                if let Some(id) = item.get("id").and_then(Value::as_str) {
                    removed.insert(id.to_string());
                }
            }
            !drop
        });
    }
    let end = start + duration;
    if let Some(hit) = tracks[track_index]
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|item| {
            let item_start = item
                .get("record_start_frame")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let item_length = item
                .get("duration_frames")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            item_start < end && start < item_start + item_length
        })
        .and_then(|item| item.get("id").and_then(Value::as_str))
    {
        return Err(TimelineError::new(
            "overlap",
            &format!("the song would overlap {hit} on {track_id}"),
        ));
    }
    let gain = op.get("gain_db").and_then(Value::as_f64).unwrap_or(0.0);
    if !(-60.0..=24.0).contains(&gain) {
        return Err(TimelineError::new(
            "invalid_op",
            "gain_db must be a number in -60..24",
        ));
    }
    tracks[track_index]["items"]
        .as_array_mut()
        .expect("items")
        .push(json!({
            "id": ident,
            "type": "clip",
            "duration_frames": duration,
            "source": {"kind": "media", "ref": same},
            "source_in_frame": source_in,
            "source_rate": timeline_rate,
            "media_info": {"frames": source_in + duration, "sample_rate": null, "channels": null},
            "record_start_frame": start,
            "gain_db": gain,
            "fade_in_frames": 0,
            "fade_out_frames": 0,
            "enabled": true,
            "label": "Song",
            "note": "",
            "map_id": map_id
        }));
    let items = tracks[track_index]["items"].as_array_mut().expect("items");
    items.sort_by_key(|item| {
        item.get("record_start_frame")
            .and_then(Value::as_i64)
            .unwrap_or(0)
    });
    Ok(json!({
        "op": "place_music",
        "track": track_id,
        "created": [ident],
        "removed": removed.into_iter().collect::<Vec<_>>()
    }))
}

// --- the edit algebra (lane w23-bins and the basic picture verbs) -----------------------
//
// Ports the clip-construction and placement helpers of
// `dashboard/timeline/ops.py` (`_starts`, `_end`, `_make_clip`, `_split_item`,
// `_shift_in`/`_shift_out`, `_insert`) and the `append`/`insert`/`overwrite`
// verbs, plus `delete_timeline` from `nest.py`. The state is navigated by
// indices (the reference deep-copies; this port mutates the batch state in
// place, which `apply_ops` already clones per batch).

const INF: i64 = 1_i64 << 40; // MAX_FRAME

fn bad(message: String) -> TimelineError {
    TimelineError::new("invalid_op", &message)
}

/// `_args`: every argument is one of `required | optional | {op, timeline}`.
fn check_args(op: &Value, required: &[&str], optional: &[&str]) -> Result<(), TimelineError> {
    for key in op.as_object().into_iter().flat_map(|map| map.keys()) {
        let known = required.contains(&key.as_str())
            || optional.contains(&key.as_str())
            || key == "op"
            || key == "timeline";
        if !known {
            return Err(bad(format!(
                "{}: unknown argument {key}",
                op.get("op").and_then(Value::as_str).unwrap_or("?")
            )));
        }
    }
    for key in required {
        if op.get(*key).is_none() {
            return Err(bad(format!(
                "{}: missing argument {key}",
                op.get("op").and_then(Value::as_str).unwrap_or("?")
            )));
        }
    }
    Ok(())
}

fn int_arg(op: &Value, name: &str, minimum: i64, maximum: i64) -> Result<i64, TimelineError> {
    match op.get(name).and_then(Value::as_i64) {
        Some(value) if (minimum..=maximum).contains(&value) => Ok(value),
        _ => Err(bad(format!("{name} must be an integer in {minimum}..{maximum}"))),
    }
}

/// `_free`: items at their own record frames (V2 and the sound tracks), not a
/// magnetic storyline.
fn free_track(track: &Value) -> bool {
    track.get("kind").and_then(Value::as_str) == Some("audio")
        || track.get("role").and_then(Value::as_str) == Some("overlay")
}

/// `_starts`: the record start frame of every item of a track. A storyline is
/// magnetic (items butt up); a free track keeps each item's own start.
fn starts(track: &Value) -> Vec<i64> {
    let items = track.get("items").and_then(Value::as_array);
    if free_track(track) {
        return items
            .into_iter()
            .flatten()
            .map(|item| item.get("record_start_frame").and_then(Value::as_i64).unwrap_or(0))
            .collect();
    }
    let mut out = Vec::new();
    let mut at = 0_i64;
    for item in items.into_iter().flatten() {
        out.push(at);
        at += item.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
    }
    out
}

/// `_end`: the record frame just past the track's last item.
fn end_of(track: &Value) -> i64 {
    let items = track.get("items").and_then(Value::as_array);
    let Some(items) = items else { return 0 };
    let Some(last) = items.last() else { return 0 };
    let starts = starts(track);
    let start = starts.last().copied().unwrap_or(0);
    start + last.get("duration_frames").and_then(Value::as_i64).unwrap_or(0)
}

/// `_moving`: a picture clip with a frame count reads media (a still does not).
fn moving(item: &Value) -> bool {
    item.get("type").and_then(Value::as_str) == Some("clip")
        && item
            .get("media_info")
            .and_then(|info| info.get("frames"))
            .is_some_and(|frames| !frames.is_null())
}

/// `_to_src`: record frames -> source frames, toward zero.
fn to_src(frames: i64, item: &Value, rate: &Value) -> i64 {
    let source_rate = item.get("source_rate").cloned().unwrap_or_else(|| rate.clone());
    let magnitude = (frames.abs()
        * source_rate.get("num").and_then(Value::as_i64).unwrap_or(1)
        * rate.get("den").and_then(Value::as_i64).unwrap_or(1))
        / (source_rate.get("den").and_then(Value::as_i64).unwrap_or(1)
            * rate.get("num").and_then(Value::as_i64).unwrap_or(1));
    if frames >= 0 {
        magnitude
    } else {
        -magnitude
    }
}

/// `_to_rec`: source frames -> record frames, toward zero.
fn to_rec(frames: i64, item: &Value, rate: &Value) -> i64 {
    let source_rate = item.get("source_rate").cloned().unwrap_or_else(|| rate.clone());
    (frames
        * source_rate.get("den").and_then(Value::as_i64).unwrap_or(1)
        * rate.get("num").and_then(Value::as_i64).unwrap_or(1))
        / (source_rate.get("num").and_then(Value::as_i64).unwrap_or(1)
            * rate.get("den").and_then(Value::as_i64).unwrap_or(1))
}

/// `used_source_frames`: source frames a clip of `duration` record frames
/// consumes (rounded up).
fn used_source_frames(duration: i64, source_rate: &Value, rate: &Value) -> i64 {
    let numerator = duration
        * source_rate.get("num").and_then(Value::as_i64).unwrap_or(1)
        * rate.get("den").and_then(Value::as_i64).unwrap_or(1);
    let denominator = source_rate.get("den").and_then(Value::as_i64).unwrap_or(1)
        * rate.get("num").and_then(Value::as_i64).unwrap_or(1);
    if denominator == 0 {
        return 0;
    }
    (numerator + denominator - 1) / denominator // ceiling division
}

/// `clip_source_frames`: source frames a picture clip reads (a freeze reads one; a speed
/// curve integrates the keys; a constant-speed clip reads `duration * speed`; stills read none).
fn clip_source_frames(item: &Value, rate: &Value) -> i64 {
    let retime = item.get("retime");
    if let Some(retime) = retime {
        let speed = retime.get("speed");
        if speed.and_then(|speed| speed.get("num")).and_then(Value::as_i64) == Some(0) {
            return 1; // a freeze reads one frame
        }
        if let Some(keys) = speed_curve::keys_of(item) {
            let source_rate = item.get("source_rate").cloned().unwrap_or_else(|| rate.clone());
            let q = speed_curve::q_of(&source_rate, rate);
            let duration = item.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
            return speed_curve::source_frames(&keys, &q, duration);
        }
        if let Some(speed) = speed {
            let effective = json!({
                "num": rate.get("num").and_then(Value::as_i64).unwrap_or(1)
                    * speed.get("num").and_then(Value::as_i64).unwrap_or(1),
                "den": rate.get("den").and_then(Value::as_i64).unwrap_or(1)
                    * speed.get("den").and_then(Value::as_i64).unwrap_or(1),
            });
            let duration = item.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
            return used_source_frames(duration, &effective, rate);
        }
    }
    let source_rate = item.get("source_rate").cloned().unwrap_or_else(|| rate.clone());
    let duration = item.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
    used_source_frames(duration, &source_rate, rate)
}

/// `handles`: record frames of media before the clip's first frame and after
/// its last (`INF` for stills, gaps and freezes). A reversed clip's first frame
/// is its last source frame. The trim/roll/slip verbs of the speed-ramps gap
/// are the first callers.
fn handles(item: &Value, rate: &Value) -> (i64, i64) {
    let frames = item
        .get("media_info")
        .and_then(|info| info.get("frames"))
        .and_then(Value::as_i64);
    let frozen = item
        .get("retime")
        .and_then(|retime| retime.get("speed"))
        .and_then(|speed| speed.get("num"))
        .and_then(Value::as_i64)
        == Some(0);
    if item.get("type").and_then(Value::as_str) != Some("clip") || frames.is_none() || frozen {
        return (INF, INF);
    }
    let frames = frames.unwrap_or(0);
    let source_in = item.get("source_in_frame").and_then(Value::as_i64).unwrap_or(0);
    let duration = item.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
    let reversed = item
        .get("retime")
        .and_then(|retime| retime.get("reverse"))
        .and_then(Value::as_bool)
        == Some(true);
    // A curve's handles run at its edge speeds (a hold at an edge repeats that frame).
    if let Some(keys) = speed_curve::keys_of(item) {
        let source_rate = item.get("source_rate").cloned().unwrap_or_else(|| rate.clone());
        let q = speed_curve::q_of(&source_rate, rate);
        let used = clip_source_frames(item, rate);
        let low = source_in;
        let high = frames - source_in - used;
        let first = keys.first().map(|key| key.percent.clone()).unwrap_or_default();
        let last = keys.last().map(|key| key.percent.clone()).unwrap_or_default();
        let position = speed_curve::position(&keys, &q, speed_curve::fract(duration));
        let rest = speed_curve::fract(high + used) - position;
        let hundred = speed_curve::fract(100);
        let b = if first.is_zero() {
            INF
        } else {
            speed_curve::floor_value(&(speed_curve::fract(low) * hundred.clone() / (q.clone() * first)))
        };
        let a = if last.is_zero() {
            INF
        } else {
            speed_curve::floor_value(&(rest * hundred / (q * last)))
        };
        return if reversed { (a, b) } else { (b, a) };
    }
    // effective rate = source rate times the clip's speed
    let source_rate = item.get("source_rate").cloned().unwrap_or_else(|| rate.clone());
    let mut effective = source_rate.clone();
    if let Some(speed) = item.get("retime").and_then(|retime| retime.get("speed")) {
        effective = json!({
            "num": source_rate.get("num").and_then(Value::as_i64).unwrap_or(1)
                * speed.get("num").and_then(Value::as_i64).unwrap_or(1),
            "den": source_rate.get("den").and_then(Value::as_i64).unwrap_or(1)
                * speed.get("den").and_then(Value::as_i64).unwrap_or(1),
        });
    }
    let rec_floor = |frames: i64| -> i64 {
        (frames
            * effective.get("den").and_then(Value::as_i64).unwrap_or(1)
            * rate.get("num").and_then(Value::as_i64).unwrap_or(1))
            / (effective.get("num").and_then(Value::as_i64).unwrap_or(1)
                * rate.get("den").and_then(Value::as_i64).unwrap_or(1))
    };
    let before = rec_floor(source_in);
    let after = rec_floor(frames - source_in) - duration;
    if reversed {
        (after, before)
    } else {
        (before, after)
    }
}

fn head_of(item: &Value, rate: &Value) -> i64 {
    if moving(item) {
        handles(item, rate).0
    } else {
        INF
    }
}

fn tail_of(item: &Value, rate: &Value) -> i64 {
    if moving(item) {
        handles(item, rate).1
    } else {
        INF
    }
}

fn retimed(item: &Value) -> bool {
    item.get("type").and_then(Value::as_str) == Some("clip") && item.get("retime").is_some()
}

/// `_all_ids`: every id in the document (slots, cuts, markers, transitions,
/// tracks and items) — the id space `new_id` counts past.
fn all_ids_full(state: &Value) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for slot in state.get("slots").and_then(Value::as_array).into_iter().flatten() {
        if let Some(id) = slot.get("id").and_then(Value::as_str) {
            out.insert(id.to_string());
        }
    }
    for timeline in state.get("timelines").and_then(Value::as_array).into_iter().flatten() {
        if let Some(id) = timeline.get("id").and_then(Value::as_str) {
            out.insert(id.to_string());
        }
        for marker in timeline.get("markers").and_then(Value::as_array).into_iter().flatten() {
            if let Some(id) = marker.get("id").and_then(Value::as_str) {
                out.insert(id.to_string());
            }
        }
        for transition in timeline.get("transitions").and_then(Value::as_array).into_iter().flatten() {
            if let Some(id) = transition.get("id").and_then(Value::as_str) {
                out.insert(id.to_string());
            }
        }
        for track in timeline.get("tracks").and_then(Value::as_array).into_iter().flatten() {
            if let Some(id) = track.get("id").and_then(Value::as_str) {
                out.insert(id.to_string());
            }
            for item in track.get("items").and_then(Value::as_array).into_iter().flatten() {
                if let Some(id) = item.get("id").and_then(Value::as_str) {
                    out.insert(id.to_string());
                }
            }
        }
    }
    out
}

/// `new_id` with a reserved set: one past the highest `<prefix><n>` in use.
fn new_id_reserved(state: &Value, prefix: &str, reserved: &BTreeSet<String>) -> String {
    let mut highest = 0_u64;
    for id in all_ids_full(state).union(reserved) {
        if let Some(number) = id
            .strip_prefix(prefix)
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|_| id.len() <= prefix.len() + 9)
        {
            highest = highest.max(number);
        }
    }
    format!("{prefix}{}", highest + 1)
}

/// `_make_clip`: build the clip item from a placement spec. `media_info` must
/// already be resolved (the enrich step fills a nested cut's from the document).
fn make_clip(
    state: &Value,
    timeline: &Value,
    spec: &Value,
    overlay: bool,
    start: i64,
    reserved: &mut BTreeSet<String>,
) -> Result<Value, TimelineError> {
    let Some(spec) = spec.as_object() else {
        return Err(bad("clip must be an object".to_string()));
    };
    let allowed = [
        "id", "source", "source_in_frame", "duration_frames", "source_rate", "media_info", "audio",
        "enabled", "label", "note",
    ];
    for key in spec.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(bad(format!("clip: unknown field {key}")));
        }
    }
    for key in ["source", "media_info"] {
        if spec.get(key).is_none() {
            return Err(bad(format!("clip: missing field {key}")));
        }
    }
    let timeline_rate = timeline.get("rate").cloned().unwrap_or_else(|| json!({"num": 24, "den": 1}));
    // `spec.get("id") or new_id(...)`: a falsy id (None or "") falls back to the counter.
    let ident = match spec.get("id").and_then(Value::as_str) {
        Some(id) if !id.is_empty() => id.to_string(),
        _ => new_id_reserved(state, "c", reserved),
    };
    if all_ids_full(state).contains(&ident) || reserved.contains(&ident) {
        return Err(bad(format!("clip id {ident} is already used")));
    }
    // `spec.get("source_in_frame", 0)`, then a strict int type check (a float or a
    // string refuses; the reference's `type(...) is not int` rejects bools too).
    let source_in = match spec.get("source_in_frame") {
        None => 0,
        Some(Value::Number(number)) if number.is_i64() => number.as_i64().unwrap_or(0),
        Some(_) => {
            return Err(bad(
                "clip: media_info, source_in_frame or source_rate is invalid".to_string(),
            ))
        }
    };
    let source_rate = spec
        .get("source_rate")
        .cloned()
        .unwrap_or_else(|| timeline_rate.clone());
    let media_info = spec.get("media_info").cloned().unwrap_or(Value::Null);
    let rate_ok = source_rate.is_object()
        && ["num", "den"].iter().all(|key| match source_rate.get(*key) {
            Some(Value::Number(number)) if number.is_i64() => number.as_i64().is_some_and(|value| value >= 1),
            _ => false,
        });
    if !rate_ok || !media_info.is_object() {
        return Err(bad("clip: media_info, source_in_frame or source_rate is invalid".to_string()));
    }
    let frames = media_info.get("frames");
    let duration = if let Some(duration) = spec.get("duration_frames") {
        // the reference stores whatever was given (validate_state refuses the rest)
        duration.clone()
    } else if let Some(frames) = frames.filter(|frames| frames.is_i64()) {
        let probe = json!({"source_rate": source_rate});
        Value::from(to_rec(
            frames.as_i64().unwrap_or(0) - source_in,
            &probe,
            &timeline_rate,
        ))
    } else {
        return Err(bad("clip: a still needs duration_frames".to_string()));
    };
    let mut item = json!({
        "id": ident,
        "type": "clip",
        "duration_frames": duration,
        "source": spec.get("source").cloned().unwrap_or(Value::Null),
        "source_in_frame": source_in,
        "source_rate": source_rate,
        "media_info": media_info,
        "audio": spec.get("audio").and_then(Value::as_str).unwrap_or("off"),
        "enabled": spec.get("enabled").and_then(Value::as_bool).unwrap_or(true),
        "label": spec.get("label").and_then(Value::as_str).unwrap_or(""),
        "note": spec.get("note").and_then(Value::as_str).unwrap_or(""),
        "anchors": {"in": null, "out": null}
    });
    if overlay {
        item["record_start_frame"] = Value::from(start);
    }
    reserved.insert(ident);
    Ok(item)
}

/// `frozen`: a retimed clip at speed 0.
fn frozen(item: &Value) -> bool {
    item.get("retime")
        .and_then(|retime| retime.get("speed"))
        .and_then(|speed| speed.get("num"))
        .and_then(Value::as_i64)
        == Some(0)
}

/// `reversed_clip`: a retimed clip playing backwards.
fn reversed_clip(item: &Value) -> bool {
    item.get("retime")
        .and_then(|retime| retime.get("reverse"))
        .and_then(Value::as_bool)
        == Some(true)
}

/// `effective_rate`: the source rate times the clip's speed.
fn effective_rate(item: &Value) -> Value {
    let rate = item.get("source_rate").cloned().unwrap_or_else(|| json!({"num": 1, "den": 1}));
    let Some(speed) = item.get("retime").and_then(|retime| retime.get("speed")) else {
        return rate;
    };
    json!({
        "num": rate.get("num").and_then(Value::as_i64).unwrap_or(1)
            * speed.get("num").and_then(Value::as_i64).unwrap_or(1),
        "den": rate.get("den").and_then(Value::as_i64).unwrap_or(1)
            * speed.get("den").and_then(Value::as_i64).unwrap_or(1),
    })
}

/// `_edge_moved`: after a retimed clip's `edge` moved (its duration is already
/// new) the source end that edge shows follows, the other end stays. A forward
/// clip's in edge shows its lowest source frame, a reversed clip's out edge
/// does; a freeze keeps its one frame.
fn edge_moved(item: &mut Value, edge: &str, old_duration: i64, rate: &Value) {
    if !moving(item) || frozen(item) {
        return;
    }
    if (edge == "in") != reversed_clip(item) {
        let mut probe = item.clone();
        probe["duration_frames"] = Value::from(old_duration);
        let source_in = item.get("source_in_frame").and_then(Value::as_i64).unwrap_or(0);
        let high = source_in + clip_source_frames(&probe, rate);
        item["source_in_frame"] = Value::from(high - clip_source_frames(item, rate));
    }
}

/// `_shift_in`: the in edge moved `applied` record frames later and the
/// duration shrank by it.
fn shift_in(item: &mut Value, applied: i64, rate: &Value) {
    // Lane w47-p3: a part of a split move keeps its frames of the move.
    crate::frame::shift_part(item, applied);
    if retimed(item) {
        let duration = item.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
        item["duration_frames"] = Value::from(duration - applied);
        edge_moved(item, "in", duration, rate);
        return;
    }
    if moving(item) {
        let source_in = item.get("source_in_frame").and_then(Value::as_i64).unwrap_or(0);
        item["source_in_frame"] = Value::from(source_in + to_src(applied, item, rate));
    }
    let duration = item.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
    item["duration_frames"] = Value::from(duration - applied);
}

/// `_shift_out`: the out edge moved `applied` record frames later (the duration
/// grew by it).
fn shift_out(item: &mut Value, applied: i64, rate: &Value) {
    let duration = item.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
    item["duration_frames"] = Value::from(duration + applied);
    if retimed(item) {
        edge_moved(item, "out", duration, rate);
    }
}

/// `_clamp`: the reference clamps into `[lo, max(lo, hi)]`.
fn clamp(value: i64, lo: i64, hi: i64) -> i64 {
    lo.max(value.min(lo.max(hi)))
}

/// `op_trim`: move a clip's in or out edge. The applied delta is clamped to the
/// media handles (and, on a free track, to the neighbouring items); an edge the
/// artist moves leaves its beat anchor.
fn op_trim(next: &mut Value, op: &Value) -> Result<Value, TimelineError> {
    check_args(op, &["clip", "edge", "delta"], &[])?;
    let clip = op.get("clip").cloned().unwrap_or(Value::Null);
    let timeline_index = active_timeline_index(next, op)?;
    let timeline = &next["timelines"][timeline_index];
    let rate = timeline.get("rate").cloned().unwrap_or_default();
    let tracks = timeline
        .get("tracks")
        .and_then(Value::as_array)
        .ok_or_else(|| TimelineError::new("invalid_timeline", "tracks is missing"))?;
    // `_find` over the item tracks (video + audio kinds, in document order).
    let mut found: Option<(usize, usize)> = None;
    for (track_index, track) in tracks.iter().enumerate() {
        let kind = track.get("kind").and_then(Value::as_str).unwrap_or("");
        if kind != "video" && kind != "audio" {
            continue;
        }
        for (item_index, item) in track
            .get("items")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            if item.get("id") == Some(&clip) {
                found = Some((track_index, item_index));
                break;
            }
        }
        if found.is_some() {
            break;
        }
    }
    let (track_index, item_index) = found.ok_or_else(|| {
        TimelineError::new("not_found", &format!("clip {} does not exist", render_value(&clip)))
    })?;
    let track = &tracks[track_index];
    if track.get("locked").and_then(Value::as_bool) == Some(true) {
        let id = track.get("id").and_then(Value::as_str).unwrap_or("track");
        return Err(TimelineError::new("locked", &format!("track {id} is locked")));
    }
    let item = &track["items"][item_index];
    // `_not_linked`: a linked sound is cut, trimmed and moved with its picture.
    if let Some(link) = item.get("link") {
        let owner = link.get("clip").and_then(Value::as_str).unwrap_or("?");
        let id = item.get("id").and_then(Value::as_str).unwrap_or("?");
        return Err(TimelineError::new("linked", &format!("{id} is the linked sound of {owner}")));
    }
    let edge = op.get("edge").and_then(Value::as_str).unwrap_or("");
    if edge != "in" && edge != "out" {
        return Err(bad("edge must be in or out".to_string()));
    }
    let delta = int_arg(op, "delta", -INF, INF)?;
    let overlay = free_track(track);
    let duration = item.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
    let record_start = item.get("record_start_frame").and_then(Value::as_i64).unwrap_or(0);
    let applied = if edge == "in" {
        let mut lo = -head_of(item, &rate);
        if overlay {
            let items = track.get("items").and_then(Value::as_array);
            let prev_end = if item_index == 0 {
                0
            } else {
                let prev = &items.expect("items")[item_index - 1];
                prev.get("record_start_frame").and_then(Value::as_i64).unwrap_or(0)
                    + prev.get("duration_frames").and_then(Value::as_i64).unwrap_or(0)
            };
            lo = lo.max(-(record_start - prev_end));
        }
        clamp(delta, lo, duration - 1)
    } else {
        let mut hi = tail_of(item, &rate);
        if overlay {
            let items = track.get("items").and_then(Value::as_array);
            let next_start = match items {
                Some(items) if item_index + 1 < items.len() => items[item_index + 1]
                    .get("record_start_frame")
                    .and_then(Value::as_i64)
                    .unwrap_or(0),
                _ => INF,
            };
            hi = hi.min(next_start - (record_start + duration));
        }
        clamp(delta, -(duration - 1), hi)
    };
    let item = &mut next["timelines"][timeline_index]["tracks"][track_index]["items"][item_index];
    // An edge the artist moves leaves its beat.
    if applied != 0
        && item.get("type").and_then(Value::as_str) == Some("clip")
        && item.get("anchors").is_some()
    {
        if let Some(anchors) = item.get_mut("anchors").and_then(Value::as_object_mut) {
            anchors.insert(edge.to_string(), Value::Null);
        }
    }
    if edge == "in" {
        shift_in(item, applied, &rate);
        if overlay {
            let start = item.get("record_start_frame").and_then(Value::as_i64).unwrap_or(0);
            item["record_start_frame"] = Value::from(start + applied);
            if let Some(attach) = item.get_mut("attach") {
                let offset = attach.get("offset_frames").and_then(Value::as_i64).unwrap_or(0);
                attach["offset_frames"] = Value::from(offset + applied);
            }
        }
    } else {
        shift_out(item, applied, &rate);
    }
    Ok(json!({"op": "trim", "requested": delta, "applied": applied}))
}

/// `_split_retimed`: source ranges of the two parts of a retimed clip
/// (durations already set): a forward clip's right part starts where the left
/// part's frames run to; a reversed clip's right part keeps the lowest frames
/// and the left part keeps the highest end.
fn split_retimed(left: &mut Value, right: &mut Value, whole: i64, rate: &Value) {
    if frozen(left) || !moving(left) {
        return;
    }
    if reversed_clip(left) {
        let mut probe = left.clone();
        probe["duration_frames"] = Value::from(whole);
        let source_in = left.get("source_in_frame").and_then(Value::as_i64).unwrap_or(0);
        let high = source_in + clip_source_frames(&probe, rate);
        left["source_in_frame"] = Value::from(high - clip_source_frames(left, rate));
    } else {
        let eff = effective_rate(left);
        let probe = json!({"source_rate": eff});
        let duration = left.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
        let source_in = left.get("source_in_frame").and_then(Value::as_i64).unwrap_or(0);
        right["source_in_frame"] = Value::from(source_in + to_src(duration, &probe, rate));
    }
}

/// `split_prefix`: the id prefix `_split_item` gives the right part (a gap
/// stays a gap, a sound track's clip is an `a` id, a picture's a `c` id).
fn split_prefix(item: &Value, track: &Value) -> &'static str {
    if item.get("type").and_then(Value::as_str) == Some("gap") {
        "g"
    } else if track.get("kind").and_then(Value::as_str) == Some("audio") {
        "a"
    } else {
        "c"
    }
}

/// `_split_item`: blade one item at record frame `at` (strictly inside). The
/// right part's id is precomputed by the caller (the track it splits sits
/// outside `state` while the blade runs, so the counter must see the whole
/// document). Returns the right part's id.
fn split_item(
    state: &mut Value,
    timeline_index: usize,
    rate: &Value,
    track: &mut Value,
    index: usize,
    at: i64,
    reserved: &mut BTreeSet<String>,
    right_id: String,
) -> Result<String, TimelineError> {
    let track_starts = starts(track);
    let start = track_starts.get(index).copied().unwrap_or(0);
    let offset = at - start;
    // capture the track's shape before the items borrow
    let free = free_track(track);
    let video = track.get("kind").and_then(Value::as_str) == Some("video");
    let items = track.get_mut("items").and_then(Value::as_array_mut).expect("items");
    let mut right = items[index].clone();
    reserved.insert(right_id.clone());
    right["id"] = Value::from(right_id.clone());
    let duration = items[index].get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
    right["duration_frames"] = Value::from(duration - offset);
    items[index]["duration_frames"] = Value::from(offset);
    if items[index].get("type").and_then(Value::as_str) == Some("clip") {
        let whole = duration;
        // Lane w47-p3: both parts keep the original move (move.part).
        crate::frame::split_frame(&mut items[index], &mut right, whole);
        if retimed(&items[index]) {
            split_retimed(&mut items[index], &mut right, whole, rate);
        } else if moving(&items[index]) {
            let source_in = items[index].get("source_in_frame").and_then(Value::as_i64).unwrap_or(0);
            right["source_in_frame"] = Value::from(source_in + to_src(offset, &items[index], rate));
        }
        if items[index].get("anchors").is_some() {
            let old_out = items[index]["anchors"]["out"].clone();
            let old_in = items[index]["anchors"]["in"].clone();
            right["anchors"] = json!({"in": null, "out": old_out});
            items[index]["anchors"] = json!({"in": old_in, "out": null});
        } else {
            // a sound clip: the left part keeps the fade in, the right the fade out
            let left_fade_in = items[index].get("fade_in_frames").and_then(Value::as_i64).unwrap_or(0);
            let left_duration = items[index].get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
            let right_fade_out = right.get("fade_out_frames").and_then(Value::as_i64).unwrap_or(0);
            let right_duration = right.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
            right["fade_in_frames"] = Value::from(0);
            items[index]["fade_out_frames"] = Value::from(0);
            items[index]["fade_in_frames"] = Value::from(left_fade_in.min(left_duration));
            right["fade_out_frames"] = Value::from(right_fade_out.min(right_duration));
        }
        if free {
            right["record_start_frame"] = Value::from(at);
            if let Some(attach) = right.get_mut("attach").filter(|attach| attach.is_object()) {
                let offset_frames = attach.get("offset_frames").and_then(Value::as_i64).unwrap_or(0);
                attach["offset_frames"] = Value::from(offset_frames + offset);
            }
        }
    }
    items.insert(index + 1, right);
    // `split_linked`: a picture cut in two: each sound linked to it is cut too
    // (the right part links the right picture).
    if video && items[index].get("type").and_then(Value::as_str) == Some("clip") {
        let left_id = items[index].get("id").and_then(Value::as_str).unwrap_or("").to_string();
        let audio_tracks: Vec<usize> = state["timelines"][timeline_index]
            .get("tracks")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
            .filter(|(_, track)| track.get("kind").and_then(Value::as_str) == Some("audio"))
            .map(|(index, _)| index)
            .collect();
        for audio_index in audio_tracks {
            let mut index = 0_usize;
            while index < state["timelines"][timeline_index]["tracks"][audio_index]
                .get("items")
                .and_then(Value::as_array)
                .map(|items| items.len())
                .unwrap_or(0)
            {
                let links_to_left = state["timelines"][timeline_index]["tracks"][audio_index]["items"][index]
                    .get("link")
                    .and_then(|link| link.get("clip"))
                    .and_then(Value::as_str)
                    == Some(left_id.as_str());
                if !links_to_left {
                    index += 1;
                    continue;
                }
                let new_id = new_id_reserved(state, "a", reserved);
                reserved.insert(new_id.clone());
                let mut piece = state["timelines"][timeline_index]["tracks"][audio_index]["items"][index].clone();
                piece["id"] = Value::from(new_id);
                if let Some(link) = piece.get_mut("link").filter(|link| link.is_object()) {
                    link["clip"] = Value::from(right_id.clone());
                }
                piece["fade_in_frames"] = Value::from(0);
                {
                    let items = state["timelines"][timeline_index]["tracks"][audio_index]
                        .get_mut("items")
                        .and_then(Value::as_array_mut)
                        .expect("items");
                    items[index]["fade_out_frames"] = Value::from(0);
                    items.insert(index + 1, piece);
                }
                index += 2;
            }
        }
    }
    Ok(right_id)
}

/// `_sort_overlay`: a free track's items sorted by their own record start.
fn sort_overlay(track: &mut Value) {
    if let Some(items) = track.get_mut("items").and_then(Value::as_array_mut) {
        items.sort_by_key(|item| item.get("record_start_frame").and_then(Value::as_i64).unwrap_or(0));
    }
}

/// `_insert`: place a clip on a video track (append at the end, or insert at
/// `at_frame`). Returns the verb's result.
fn insert_clip(state: &mut Value, op: &Value, append: bool) -> Result<Value, TimelineError> {
    let verb = op.get("op").and_then(Value::as_str).unwrap_or("");
    if append {
        check_args(op, &["clip"], &["track", "attach"])?;
    } else {
        check_args(op, &["clip", "at_frame"], &["track", "attach"])?;
    }
    let timeline_index = active_timeline_index(state, op)?;
    // `_track(timeline, args.get("track", _storyline(timeline)["id"]))`: the
    // storyline when no track is named, then the locked check, then the kind.
    let default_track = {
        let timeline = &state["timelines"][timeline_index];
        timeline
            .get("tracks")
            .and_then(Value::as_array)
            .and_then(|tracks| {
                tracks.iter().find(|track| {
                    track.get("role").and_then(Value::as_str) == Some("storyline")
                })
            })
            .and_then(|track| track.get("id").and_then(Value::as_str).map(ToString::to_string))
            .unwrap_or_default()
    };
    let wanted_track = op
        .get("track")
        .and_then(Value::as_str)
        .unwrap_or(default_track.as_str());
    let track_index = {
        let timeline = &state["timelines"][timeline_index];
        let tracks = timeline.get("tracks").and_then(Value::as_array).expect("tracks");
        tracks
            .iter()
            .position(|track| track.get("id").and_then(Value::as_str) == Some(wanted_track))
            .ok_or_else(|| TimelineError::new("not_found", &format!("track {wanted_track} does not exist")))?
    };
    if state["timelines"][timeline_index]["tracks"][track_index]
        .get("locked")
        .and_then(Value::as_bool)
        == Some(true)
    {
        let id = state["timelines"][timeline_index]["tracks"][track_index]["id"]
            .as_str()
            .unwrap_or("track");
        return Err(TimelineError::new("locked", &format!("track {id} is locked")));
    }
    if state["timelines"][timeline_index]["tracks"][track_index]
        .get("kind")
        .and_then(Value::as_str)
        != Some("video")
    {
        return Err(bad("clips go on a video track".to_string()));
    }
    let at = if append {
        end_of(&state["timelines"][timeline_index]["tracks"][track_index])
    } else {
        int_arg(op, "at_frame", 0, INF)?
    };
    let role = state["timelines"][timeline_index]["tracks"][track_index]
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let track_id = state["timelines"][timeline_index]["tracks"][track_index]["id"]
        .as_str()
        .unwrap_or("")
        .to_string();
    let mut reserved: BTreeSet<String> = BTreeSet::new();
    let mut result = json!({"op": verb});
    if role == "storyline" {
        if op.get("attach").is_some() {
            return Err(bad("attach is for overlay clips".to_string()));
        }
        let end = end_of(&state["timelines"][timeline_index]["tracks"][track_index]);
        if at > end {
            return Err(TimelineError::new(
                "out_of_range",
                &format!("at_frame {at} is past the end ({end})"),
            ));
        }
        let track_starts = starts(&state["timelines"][timeline_index]["tracks"][track_index]);
        let items_len = state["timelines"][timeline_index]["tracks"][track_index]
            .get("items")
            .and_then(Value::as_array)
            .map(|items| items.len())
            .unwrap_or(0);
        let mut index = items_len;
        for (position, start) in track_starts.iter().enumerate() {
            let duration = state["timelines"][timeline_index]["tracks"][track_index]["items"][position]
                .get("duration_frames")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let end = start + duration;
            if *start == at {
                index = position;
                break;
            }
            if *start < at && at < end {
                // split the item the insert lands inside; the right part's id is
                // precomputed while the track still sits in the document
                let rate = state["timelines"][timeline_index]["rate"].clone();
                let right_id = {
                    let track = &state["timelines"][timeline_index]["tracks"][track_index];
                    let prefix = split_prefix(&track["items"][position], track);
                    new_id_reserved(state, prefix, &reserved)
                };
                let mut track = state["timelines"][timeline_index]["tracks"]
                    .as_array_mut()
                    .expect("tracks")
                    .remove(track_index);
                split_item(state, timeline_index, &rate, &mut track, position, at, &mut reserved, right_id.clone())?;
                state["timelines"][timeline_index]["tracks"]
                    .as_array_mut()
                    .expect("tracks")
                    .insert(track_index, track);
                result["split"] = json!(right_id);
                index = position + 1;
                break;
            }
        }
        let timeline_snapshot = state["timelines"][timeline_index].clone();
        let spec = op.get("clip").cloned().unwrap_or(Value::Null);
        let clip = make_clip(state, &timeline_snapshot, &spec, false, 0, &mut reserved)?;
        result["created"] = json!([clip.get("id").and_then(Value::as_str).unwrap_or("")]);
        state["timelines"][timeline_index]["tracks"][track_index]
            .get_mut("items")
            .and_then(Value::as_array_mut)
            .expect("items")
            .insert(index, clip);
    } else {
        // an overlay (free) track: the new clip must not overlap anything there
        let timeline_snapshot = state["timelines"][timeline_index].clone();
        let spec = op.get("clip").cloned().unwrap_or(Value::Null);
        let mut clip = make_clip(state, &timeline_snapshot, &spec, true, at, &mut reserved)?;
        let clip_id = clip.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        if let Some(attach) = op.get("attach").filter(|attach| !attach.is_null()) {
            let attach_id = attach
                .as_str()
                .ok_or_else(|| bad("attach must name a clip".to_string()))?;
            let (attach_track, attach_index, _) = find_clip(state, attach_id)?;
            if state["timelines"][timeline_index]["tracks"][attach_track]
                .get("role")
                .and_then(Value::as_str)
                != Some("storyline")
            {
                return Err(bad("attach names a storyline clip".to_string()));
            }
            let attach_start = starts(&state["timelines"][timeline_index]["tracks"][attach_track])
                .get(attach_index)
                .copied()
                .unwrap_or(0);
            clip["attach"] = json!({"clip": attach_id, "offset_frames": at - attach_start});
        }
        let clip_duration = clip.get("duration_frames").and_then(Value::as_i64);
        let end = match clip_duration {
            Some(duration) => at + duration,
            None => at, // a non-int duration makes the overlap check degenerate
        };
        let items = state["timelines"][timeline_index]["tracks"][track_index]
            .get("items")
            .and_then(Value::as_array)
            .expect("items");
        for item in items {
            let item_start = item.get("record_start_frame").and_then(Value::as_i64).unwrap_or(0);
            let item_duration = item.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
            if item_start < end && at < item_start + item_duration {
                let other = item.get("id").and_then(Value::as_str).unwrap_or("");
                return Err(TimelineError::new(
                    "overlap",
                    &format!("{clip_id} would overlap {other} on {track_id}"),
                ));
            }
        }
        state["timelines"][timeline_index]["tracks"][track_index]
            .get_mut("items")
            .and_then(Value::as_array_mut)
            .expect("items")
            .push(clip);
        sort_overlay(&mut state["timelines"][timeline_index]["tracks"][track_index]);
        result["created"] = json!([clip_id]);
    }
    Ok(result)
}

/// `op_overwrite`: place a clip on an overlay track, cutting away whatever it
/// covers.
fn op_overwrite(state: &mut Value, op: &Value) -> Result<Value, TimelineError> {
    check_args(op, &["clip", "at_frame"], &["track"])?;
    let timeline_index = active_timeline_index(state, op)?;
    let wanted_track = op.get("track").and_then(Value::as_str).unwrap_or("V2");
    let track_index = {
        let timeline = &state["timelines"][timeline_index];
        timeline
            .get("tracks")
            .and_then(Value::as_array)
            .expect("tracks")
            .iter()
            .position(|track| track.get("id").and_then(Value::as_str) == Some(wanted_track))
            .ok_or_else(|| TimelineError::new("not_found", &format!("track {wanted_track} does not exist")))?
    };
    if state["timelines"][timeline_index]["tracks"][track_index]
        .get("locked")
        .and_then(Value::as_bool)
        == Some(true)
    {
        let id = state["timelines"][timeline_index]["tracks"][track_index]["id"]
            .as_str()
            .unwrap_or("track");
        return Err(TimelineError::new("locked", &format!("track {id} is locked")));
    }
    let kind = state["timelines"][timeline_index]["tracks"][track_index]
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let role = state["timelines"][timeline_index]["tracks"][track_index]
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if kind != "video" || role != "overlay" {
        return Err(TimelineError::new(
            "not_on_storyline",
            "overwrite places on an overlay track; the storyline is always rippled",
        ));
    }
    let at = int_arg(op, "at_frame", 0, INF)?;
    let timeline_rate = state["timelines"][timeline_index]["rate"].clone();
    let mut reserved: BTreeSet<String> = BTreeSet::new();
    let timeline_snapshot = state["timelines"][timeline_index].clone();
    let spec = op.get("clip").cloned().unwrap_or(Value::Null);
    let clip = make_clip(state, &timeline_snapshot, &spec, true, at, &mut reserved)?;
    let created = clip.get("id").and_then(Value::as_str).map(ToString::to_string);
    // `end = at + _int(clip["duration_frames"], "duration_frames", 1)`
    let clip_duration = match clip.get("duration_frames") {
        Some(Value::Number(number)) if number.is_i64() => number.as_i64().unwrap_or(0),
        _ => {
            return Err(bad(format!(
                "duration_frames must be an integer in 1..{INF}"
            )))
        }
    };
    if clip_duration < 1 {
        return Err(bad(format!(
            "duration_frames must be an integer in 1..{INF}"
        )));
    }
    let end = at + clip_duration;
    let mut removed: Vec<String> = Vec::new();
    let mut index = 0_usize;
    while index < state["timelines"][timeline_index]["tracks"][track_index]
        .get("items")
        .and_then(Value::as_array)
        .map(|items| items.len())
        .unwrap_or(0)
    {
        let item_start = state["timelines"][timeline_index]["tracks"][track_index]["items"][index]
            .get("record_start_frame")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let item_duration = state["timelines"][timeline_index]["tracks"][track_index]["items"][index]
            .get("duration_frames")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let stop = item_start + item_duration;
        if stop <= at || item_start >= end {
            index += 1;
            continue;
        }
        if item_start >= at && stop <= end {
            let id = state["timelines"][timeline_index]["tracks"][track_index]["items"][index]
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            removed.push(id);
            state["timelines"][timeline_index]["tracks"][track_index]
                .get_mut("items")
                .and_then(Value::as_array_mut)
                .expect("items")
                .remove(index);
            continue;
        }
        if item_start < at && stop > end {
            // the left part now ends at `end` and is cut next round; the right
            // part's id is precomputed while the track still sits in the document
            let right_id = {
                let track = &state["timelines"][timeline_index]["tracks"][track_index];
                let prefix = split_prefix(&track["items"][index], track);
                new_id_reserved(state, prefix, &reserved)
            };
            let mut track = state["timelines"][timeline_index]["tracks"]
                .as_array_mut()
                .expect("tracks")
                .remove(track_index);
            split_item(state, timeline_index, &timeline_rate, &mut track, index, end, &mut reserved, right_id)?;
            state["timelines"][timeline_index]["tracks"]
                .as_array_mut()
                .expect("tracks")
                .insert(track_index, track);
            continue;
        }
        if item_start < at {
            let applied = (at - item_start) - item_duration;
            let items = state["timelines"][timeline_index]["tracks"][track_index]
                .get_mut("items")
                .and_then(Value::as_array_mut)
                .expect("items");
            shift_out(&mut items[index], applied, &timeline_rate);
            items[index]["anchors"]["out"] = Value::Null;
        } else {
            let cut = end - item_start;
            let items = state["timelines"][timeline_index]["tracks"][track_index]
                .get_mut("items")
                .and_then(Value::as_array_mut)
                .expect("items");
            shift_in(&mut items[index], cut, &timeline_rate);
            items[index]["record_start_frame"] = Value::from(end);
            items[index]["anchors"]["in"] = Value::Null;
            if let Some(attach) = items[index].get_mut("attach").filter(|attach| attach.is_object()) {
                let offset_frames = attach.get("offset_frames").and_then(Value::as_i64).unwrap_or(0);
                attach["offset_frames"] = Value::from(offset_frames + cut);
            }
        }
        index += 1;
    }
    state["timelines"][timeline_index]["tracks"][track_index]
        .get_mut("items")
        .and_then(Value::as_array_mut)
        .expect("items")
        .push(clip);
    sort_overlay(&mut state["timelines"][timeline_index]["tracks"][track_index]);
    Ok(json!({"op": "overwrite", "created": [created.unwrap_or_default()], "removed": removed}))
}

/// Locate a clip (not a gap) by id: (timeline, track, item) indices. A gap
/// refuses like the reference's `_clip` ("is a gap, not a clip").
fn find_clip(state: &Value, id: &str) -> Result<(usize, usize, usize), TimelineError> {
    let (timeline_index, track_index, item_index) = item_position(state, id, &json!({}))?;
    if state["timelines"][timeline_index]["tracks"][track_index]["items"][item_index]
        .get("type")
        .and_then(Value::as_str)
        != Some("clip")
    {
        return Err(bad(format!("{id} is a gap, not a clip")));
    }
    Ok((timeline_index, track_index, item_index))
}

pub fn apply_ops(
    state: &Value,
    ops: &[Value],
    dry_run: bool,
) -> Result<(Value, Vec<Value>), TimelineError> {
    let mut next = state.clone();
    let mut results = Vec::new();
    for (index, op) in ops.iter().enumerate() {
        // Lane w6-tempo: speed keys count from a clip's first frame, so the reference snapshots
        // the curved clips before the edit and refuses an edit that would move that frame's source.
        let name = op.get("op").and_then(Value::as_str).unwrap_or("");
        let heads = if retime::has_target(name) {
            retime::curve_heads(&next, op)
        } else {
            Vec::new()
        };
        let result = apply_one(&mut next, op).map_err(|mut error| {
            error.op_index = Some(index);
            error
        })?;
        if retime::has_target(name) {
            retime::curve_guard(&heads, &next, name, op).map_err(|mut error| {
                error.op_index = Some(index);
                error
            })?;
            // Lane w47-p3: a part that an edit pushed outside its move becomes the clip's own move.
            if let Ok(target) = active_timeline_index(&next, op) {
                frame::fix_parts(&mut next["timelines"][target]);
            }
        }
        results.push(result);
    }
    if dry_run {
        return Ok((state.clone(), results));
    }
    Ok((next, results))
}

fn apply_one(next: &mut Value, op: &Value) -> Result<Value, TimelineError> {
    let name = op
        .get("op")
        .and_then(Value::as_str)
        .ok_or_else(|| TimelineError::new("invalid_op", "op is required"))?;
    let result = match name {
            "set_gain" => {
                let id = op
                    .get("clip")
                    .and_then(Value::as_str)
                    .ok_or_else(|| TimelineError::new("invalid_op", "clip is required"))?;
                let gain = op
                    .get("gain_db")
                    .and_then(Value::as_f64)
                    .ok_or_else(|| TimelineError::new("invalid_op", "gain_db is required"))?;
                item_mut(next, id, op)?.as_object_mut().expect("item")["gain_db"] =
                    Value::from(gain);
                json!({"op": "set_gain"})
            }
            "set_fades" => {
                let id = op
                    .get("clip")
                    .and_then(Value::as_str)
                    .ok_or_else(|| TimelineError::new("invalid_op", "clip is required"))?;
                let item = item_mut(next, id, op)?.as_object_mut().expect("item");
                if let Some(value) = op.get("fade_in_frames").and_then(Value::as_u64) {
                    item["fade_in_frames"] = Value::from(value);
                }
                if let Some(value) = op.get("fade_out_frames").and_then(Value::as_u64) {
                    item["fade_out_frames"] = Value::from(value);
                }
                json!({"op": "set_fades"})
            }
            "set_track" => {
                let id = op
                    .get("track")
                    .and_then(Value::as_str)
                    .ok_or_else(|| TimelineError::new("invalid_op", "track is required"))?;
                let track = track_mut(next, id, op)?
                    .as_object_mut()
                    .expect("track");
                for key in ["gain_db", "mute", "solo", "locked"] {
                    if let Some(value) = op.get(key) {
                        track[key] = value.clone();
                    }
                }
                json!({"op": "set_track", "track": id})
            }
            "add_marker" => {
                let frame = op
                    .get("frame")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| TimelineError::new("invalid_op", "frame is required"))?;
                let id = op
                    .get("id")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
                    .unwrap_or_else(|| next_id(next, "m"));
                let timeline_index = active_timeline_index(next, op)?;
                let marker = json!({
                    "id": id, "frame": frame, "duration_frames": op.get("duration_frames").and_then(Value::as_u64).unwrap_or(0),
                    "name": op.get("name").and_then(Value::as_str).unwrap_or(""),
                    "note": op.get("note").and_then(Value::as_str).unwrap_or(""),
                    "kind": op.get("kind").and_then(Value::as_str).unwrap_or("note"),
                    "color": op.get("color").and_then(Value::as_str).unwrap_or(""),
                    "shot_id": op.get("shot_id").cloned().unwrap_or(Value::Null),
                    "by": op.get("by").and_then(Value::as_str).unwrap_or("artist")
                });
                let markers = next["timelines"][timeline_index]["markers"]
                    .as_array_mut()
                    .expect("markers");
                markers.push(marker);
                markers
                    .sort_by_key(|marker| marker.get("frame").and_then(Value::as_u64).unwrap_or(0));
                json!({"op": "add_marker", "created": [id]})
            }
            "move" => {
                let ids = op
                    .get("clips")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                for id in ids.iter().filter_map(Value::as_str) {
                    let item = item_mut(next, id, op)?.as_object_mut().expect("item");
                    if let Some(delta) = op.get("delta").and_then(Value::as_i64) {
                        let start = item
                            .get("record_start_frame")
                            .and_then(Value::as_i64)
                            .unwrap_or(0);
                        item["record_start_frame"] = Value::from((start + delta).max(0));
                    }
                }
                json!({"op": "move"})
            }
            "delete" => {
                let ids: BTreeSet<String> = op
                    .get("clips")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect();
                let timeline_index = active_timeline_index(next, op)?;
                if let Some(tracks) = next["timelines"][timeline_index]["tracks"].as_array_mut() {
                    for track in tracks {
                        if let Some(items) = track.get_mut("items").and_then(Value::as_array_mut) {
                            items.retain(|item| {
                                item.get("id")
                                    .and_then(Value::as_str)
                                    .is_none_or(|id| !ids.contains(id))
                            });
                        }
                    }
                }
                json!({"op": "delete", "removed": ids})
            }
            "set_active" => {
                // The reference reads `id` (ops.py op_set_active: _args(args, ("id",))
                // then _timeline(state, {"timeline": args["id"]})), not `timeline`.
                check_args(op, &["id"], &[])?;
                let id = op.get("id").cloned().unwrap_or(Value::Null);
                let wanted = match &id {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                };
                let timelines = next
                    .get("timelines")
                    .and_then(Value::as_array)
                    .ok_or_else(|| TimelineError::new("invalid_timeline", "timelines is missing"))?;
                if !timelines.iter().any(|timeline| timeline.get("id") == Some(&id)) {
                    return Err(TimelineError::new(
                        "not_found",
                        &format!("timeline {wanted} does not exist"),
                    ));
                }
                next["active"] = id;
                json!({"op": "set_active"})
            }
            "place_audio" => place_audio(next, op)?,
            "place_music" => place_music(next, op)?,
            // The placement verbs and delete_timeline: the reference validates
            // every result (validate_state runs nest.check_state), so a
            // placement may not create a cycle, a rate mismatch or a dangling
            // cut reference.
            "append" => {
                let result = insert_clip(next, op, true)?;
                check_nest_state(next)?;
                result
            }
            "insert" => {
                let result = insert_clip(next, op, false)?;
                check_nest_state(next)?;
                result
            }
            "overwrite" => {
                let result = op_overwrite(next, op)?;
                check_nest_state(next)?;
                result
            }
            "delete_timeline" => {
                let result = nest::op_delete_timeline(next, op)?;
                check_nest_state(next)?;
                result
            }
            "set_volume_key" => volume::op_set_volume_key(next, op)?,
            "remove_volume_key" => volume::op_remove_volume_key(next, op)?,
            "clear_volume_keys" => volume::op_clear_volume_keys(next, op)?,
            "auto_duck" => volume::op_auto_duck(next, op)?,
            "set_retime" => retime::op_set_retime(next, op)?,
            "fit_to_fill" => retime::op_fit_to_fill(next, op)?,
            "freeze_frame" => retime::op_freeze_frame(next, op)?,
            "set_speed_curve" => retime::op_set_speed_curve(next, op)?,
            "add_speed_key" => retime::op_add_speed_key(next, op)?,
            "move_speed_key" => retime::op_move_speed_key(next, op)?,
            "remove_speed_key" => retime::op_remove_speed_key(next, op)?,
            "add_hold" => retime::op_add_hold(next, op)?,
            "snap_speed_key" => retime::op_snap_speed_key(next, op)?,
            "trim" => op_trim(next, op)?,
            "set_frame" => frame::op_set_frame(next, op)?,
            "split" => {
                crate::check_args(op, &["at_frame"], &["tracks"])?;
                if let Some(tracks_arg) = op.get("tracks") {
                    let distinct = tracks_arg
                        .as_array()
                        .is_some_and(|ids| {
                            !ids.is_empty()
                                && ids.iter().all(|id| id.is_string())
                                && {
                                    let mut seen = BTreeSet::new();
                                    ids.iter().all(|id| seen.insert(id.as_str().unwrap_or("").to_string()))
                                }
                        });
                    if !distinct {
                        return Err(bad("tracks must be a non-empty list of distinct ids".to_string()));
                    }
                }
                let at = int_arg(op, "at_frame", 1, i64::MAX)?;
                let timeline_index = active_timeline_index(next, op)?;
                let rate = next["timelines"][timeline_index]["rate"].clone();
                let tracks_len = next["timelines"][timeline_index]["tracks"]
                    .as_array()
                    .map(|tracks| tracks.len())
                    .unwrap_or(0);
                // `op_split`: the named tracks (each unlocked), or every unlocked picture/sound track.
                let mut selected: Vec<usize> = Vec::new();
                if let Some(ids) = op.get("tracks").and_then(Value::as_array) {
                    for id in ids {
                        let wanted = crate::render_value(id);
                        let position = {
                            let tracks = next["timelines"][timeline_index]["tracks"]
                                .as_array()
                                .expect("tracks");
                            tracks.iter().position(|track| {
                                track.get("id").and_then(Value::as_str) == Some(wanted.as_str())
                            })
                        };
                        let position = position.ok_or_else(|| {
                            TimelineError::new("not_found", &format!("track {wanted} does not exist"))
                        })?;
                        if next["timelines"][timeline_index]["tracks"][position]
                            .get("locked")
                            .and_then(Value::as_bool)
                            == Some(true)
                        {
                            let track_id = next["timelines"][timeline_index]["tracks"][position]["id"]
                                .as_str()
                                .unwrap_or("track");
                            return Err(TimelineError::new(
                                "locked",
                                &format!("track {track_id} is locked"),
                            ));
                        }
                        selected.push(position);
                    }
                } else {
                    for position in 0..tracks_len {
                        let track = &next["timelines"][timeline_index]["tracks"][position];
                        let kind = track.get("kind").and_then(Value::as_str).unwrap_or("");
                        if kind != "video" && kind != "audio" {
                            continue;
                        }
                        if track.get("locked").and_then(Value::as_bool) == Some(true) {
                            continue;
                        }
                        selected.push(position);
                    }
                }
                let mut created: Vec<String> = Vec::new();
                let mut reserved: BTreeSet<String> = BTreeSet::new();
                for track_index in selected {
                    let kind = next["timelines"][timeline_index]["tracks"][track_index]
                        .get("kind")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if kind != "video" && kind != "audio" {
                        return Err(bad("split cuts picture and sound tracks".to_string()));
                    }
                    let track_starts = starts(&next["timelines"][timeline_index]["tracks"][track_index]);
                    let items_len = next["timelines"][timeline_index]["tracks"][track_index]
                        .get("items")
                        .and_then(Value::as_array)
                        .map(|items| items.len())
                        .unwrap_or(0);
                    for index in 0..items_len {
                        let item = &next["timelines"][timeline_index]["tracks"][track_index]["items"][index];
                        if item.get("link").is_some() {
                            continue; // a linked sound is cut with its picture
                        }
                        let duration = item.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
                        let start = track_starts.get(index).copied().unwrap_or(0);
                        if item.get("type").and_then(Value::as_str) == Some("clip")
                            && start < at
                            && at < start + duration
                        {
                            let right_id = {
                                let prefix = split_prefix(
                                    item,
                                    &next["timelines"][timeline_index]["tracks"][track_index],
                                );
                                new_id_reserved(next, prefix, &reserved)
                            };
                            let mut track = next["timelines"][timeline_index]["tracks"]
                                .as_array_mut()
                                .expect("tracks")
                                .remove(track_index);
                            split_item(
                                next,
                                timeline_index,
                                &rate,
                                &mut track,
                                index,
                                at,
                                &mut reserved,
                                right_id.clone(),
                            )?;
                            next["timelines"][timeline_index]["tracks"]
                                .as_array_mut()
                                .expect("tracks")
                                .insert(track_index, track);
                            created.push(right_id);
                            break;
                        }
                    }
                }
                if created.is_empty() {
                    return Err(TimelineError::new(
                        "nothing_to_split",
                        &format!("no clip runs across frame {at}"),
                    ));
                }
                json!({"op": "split", "created": created})
            }
            other => {
                return Err(TimelineError::new(
                    "unknown_op",
                    &format!("unknown op {other}"),
                ))
            }
        };
        Ok(result)
}

fn index(state: &Value) -> BTreeMap<String, (String, Value)> {
    let mut out = BTreeMap::new();
    for timeline in state
        .get("timelines")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        for track in timeline
            .get("tracks")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            for item in track
                .get("items")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(id) = item.get("id").and_then(Value::as_str) {
                    out.insert(
                        id.to_string(),
                        (
                            track
                                .get("id")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            item.clone(),
                        ),
                    );
                }
            }
        }
        for marker in timeline
            .get("markers")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(id) = marker.get("id").and_then(Value::as_str) {
                out.insert(id.to_string(), ("markers".to_string(), marker.clone()));
            }
        }
        for transition in timeline
            .get("transitions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(id) = transition.get("id").and_then(Value::as_str) {
                out.insert(
                    id.to_string(),
                    ("transitions".to_string(), transition.clone()),
                );
            }
        }
    }
    out
}

pub fn changes_of(before: &Value, after: &Value) -> Value {
    let old = index(before);
    let new = index(after);
    let created: Vec<_> = new
        .keys()
        .filter(|id| !old.contains_key(*id))
        .cloned()
        .collect();
    let removed: Vec<_> = old
        .keys()
        .filter(|id| !new.contains_key(*id))
        .cloned()
        .collect();
    let changed: Vec<_> = new
        .iter()
        .filter(|(id, (_, item))| old.get(*id).is_some_and(|(_, old)| old != item))
        .map(|(id, _)| id.clone())
        .collect();
    json!({
        "created": created,
        "removed": removed,
        "changed": changed,
        "counts": {"created": created.len(), "removed": removed.len(), "changed": changed.len()}
    })
}

pub fn summarize(before: &Value, after: &Value) -> Value {
    let old = index(before);
    let new = index(after);
    let created: Vec<_> = new
        .keys()
        .filter(|id| !old.contains_key(*id))
        .cloned()
        .collect();
    let removed: Vec<_> = old
        .keys()
        .filter(|id| !new.contains_key(*id))
        .cloned()
        .collect();
    let mut changed = Vec::new();
    for (id, (track, item)) in &new {
        if let Some((_, old_item)) = old.get(id) {
            if old_item != item {
                changed.push(json!({"track": track, "item": item}));
            }
        } else {
            changed.push(json!({"track": track, "item": item}));
        }
    }
    json!({
        "created": created,
        "removed": removed,
        "changed": changed,
        "placed_refs": [],
        "active": after.get("active").cloned().unwrap_or(Value::Null),
        "timelines": after.get("timelines").and_then(Value::as_array).into_iter().flatten().filter_map(|timeline| timeline.get("id").and_then(Value::as_str)).collect::<Vec<_>>()
    })
}

pub fn summary_of(state: &Value) -> Value {
    let timelines: Vec<Value> = state.get("timelines").and_then(Value::as_array).into_iter().flatten().map(|timeline| {
        let mut tracks = Vec::new();
        for track in timeline.get("tracks").and_then(Value::as_array).into_iter().flatten() {
            let items: Vec<Value> = track.get("items").and_then(Value::as_array).into_iter().flatten().map(|item| {
                json!([item.get("id"), item.get("source").and_then(|source| source.get("kind")), item.get("label"), item.get("record_start_frame"), item.get("duration_frames"), item.get("source").and_then(|source| source.get("ref"))])
            }).collect();
            tracks.push(json!({"id": track.get("id"), "items": items}));
        }
        json!({"id": timeline.get("id"), "name": timeline.get("name"), "rate": timeline.get("rate"), "length": timeline.get("length").cloned().unwrap_or(Value::from(0)), "tracks": tracks})
    }).collect();
    json!({"active": state.get("active").cloned().unwrap_or(Value::Null), "timelines": timelines})
}
