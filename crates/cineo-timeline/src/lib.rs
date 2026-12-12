#![allow(clippy::result_large_err)]

//! Minimal `studio.timeline/1` mutation and summary support for the Rust port.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

mod volume;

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
    if let Some(wanted) = op.get("timeline").and_then(Value::as_str) {
        return timelines
            .iter()
            .position(|timeline| timeline.get("id").and_then(Value::as_str) == Some(wanted))
            .ok_or_else(|| TimelineError::new("not_found", "timeline is not in this document"));
    }
    let active = state.get("active").and_then(Value::as_str);
    Ok(timelines
        .iter()
        .position(|timeline| timeline.get("id").and_then(Value::as_str) == active)
        .unwrap_or(0))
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

pub fn apply_ops(
    state: &Value,
    ops: &[Value],
    dry_run: bool,
) -> Result<(Value, Vec<Value>), TimelineError> {
    let mut next = state.clone();
    let mut results = Vec::new();
    for (index, op) in ops.iter().enumerate() {
        let result = apply_one(&mut next, op).map_err(|mut error| {
            error.op_index = Some(index);
            error
        })?;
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
                let id = op
                    .get("timeline")
                    .and_then(Value::as_str)
                    .ok_or_else(|| TimelineError::new("invalid_op", "timeline is required"))?;
                let index = active_timeline_index(next, &json!({"timeline": id}))?;
                next["active"] = next["timelines"][index]["id"].clone();
                json!({"op": "set_active"})
            }
            "place_audio" => place_audio(next, op)?,
            "place_music" => place_music(next, op)?,
            "set_volume_key" => volume::op_set_volume_key(next, op)?,
            "remove_volume_key" => volume::op_remove_volume_key(next, op)?,
            "clear_volume_keys" => volume::op_clear_volume_keys(next, op)?,
            "auto_duck" => volume::op_auto_duck(next, op)?,
            "trim" => {
                let id = op
                    .get("clip")
                    .and_then(Value::as_str)
                    .ok_or_else(|| TimelineError::new("invalid_op", "clip is required"))?;
                let delta = op.get("delta").and_then(Value::as_i64).unwrap_or(0);
                let item = item_mut(next, id, op)?.as_object_mut().expect("item");
                let duration = item
                    .get("duration_frames")
                    .and_then(Value::as_i64)
                    .unwrap_or(1);
                item["duration_frames"] = Value::from((duration + delta).max(1));
                json!({"op": "trim", "requested": delta, "applied": delta})
            }
            "split" => {
                let frame = op
                    .get("at_frame")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| TimelineError::new("invalid_op", "at_frame is required"))?;
                let mut created = Vec::new();
                let mut taken = all_ids(next);
                let timeline_index = active_timeline_index(next, op)?;
                let tracks = next["timelines"][timeline_index]["tracks"]
                    .as_array_mut()
                    .expect("tracks");
                for track in tracks {
                    let Some(items) = track.get_mut("items").and_then(Value::as_array_mut) else {
                        continue;
                    };
                    let mut at = 0_u64;
                    let mut new_items = Vec::new();
                    for item in items.drain(..) {
                        let start = item
                            .get("record_start_frame")
                            .and_then(Value::as_u64)
                            .unwrap_or(at);
                        let duration = item
                            .get("duration_frames")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let end = start + duration;
                        if frame > start && frame < end {
                            let left = frame - start;
                            let right = end - frame;
                            let mut first = item.clone();
                            first["duration_frames"] = Value::from(left);
                            let mut second = item;
                            let mut number = 1_u64;
                            while taken.contains(&format!("c{number}")) {
                                number += 1;
                            }
                            let id = format!("c{number}");
                            taken.insert(id.clone());
                            second["id"] = Value::String(id.clone());
                            second["record_start_frame"] = Value::from(frame);
                            second["duration_frames"] = Value::from(right);
                            new_items.push(first);
                            new_items.push(second);
                            created.push(id);
                        } else {
                            new_items.push(item);
                        }
                        at = end;
                    }
                    *items = new_items;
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
