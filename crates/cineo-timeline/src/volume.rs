//! Volume automation on sound clips and dialogue ducking by role (lane fs-duck).
//!
//! Port of `dashboard/timeline/ops_volume.py`, the twin of
//! `desktop/film-suite/src/timeline/ops/timeline-volume.js`.
//!
//! A sound clip may carry `volume_keys`: `[{source_frame, gain_db, auto}]`, strictly rising in
//! `source_frame` (the clip's own source frames), so move / trim / roll / slip / split keep every
//! key on the same sound. `gain_db` (0.1 dB steps, -60..+24) is added to the clip + track gain;
//! between keys the level is linear in dB, before the first and after the last key it holds.
//!
//! `auto_duck` lowers every sound of `target_role` (default music) under every audible sound of
//! `key_role` (default dialogue) wherever that sound holds speech. Speech comes in
//! `speech: {source ref: [[start_ms, end_ms], ...]}` (source time of the file); the route fills it
//! from the speech detector when the op carries none. The run's parameters go on the target track
//! as its `duck` record; a track's ducking is on by default (no record = on).

use serde_json::{json, Value};

use crate::TimelineError;

const AUDIO_ROLES: [&str; 3] = ["dialogue", "music", "effects"];
const GAIN_MIN_DB: i64 = -60;
const GAIN_MAX_DB: i64 = 24;
const MAX_VOLUME_KEYS: usize = 2000;
const MAX_SPEECH_REGIONS: usize = 20000;
const MAX_SPEECH_MS: i64 = 24 * 3600 * 1000;

/// `DUCK_DEFAULTS` from the reference: depth in dB plus the envelope's four times in ms.
fn duck_defaults() -> [i64; 5] {
    [12, 250, 600, 250, 500]
}

const DUCK_LIMITS: [(&str, i64); 4] = [
    ("attack_ms", 5000),
    ("release_ms", 10000),
    ("lookahead_ms", 5000),
    ("hold_ms", 10000),
];

fn bad(message: impl Into<String>) -> TimelineError {
    let message = message.into();
    TimelineError::new("invalid_op", &message)
}

fn fail(code: &str, message: impl Into<String>) -> TimelineError {
    let message = message.into();
    TimelineError::new(code, &message)
}

/// `_args` from the reference: no unknown argument, every required one present.
fn args_check(
    op: &Value,
    required: &[&str],
    optional: &[&str],
) -> Result<(), TimelineError> {
    let name = op.get("op").and_then(Value::as_str).unwrap_or("");
    if let Some(map) = op.as_object() {
        for key in map.keys() {
            let known = required.contains(&key.as_str())
                || optional.contains(&key.as_str())
                || key == "op"
                || key == "timeline";
            if !known {
                return Err(bad(format!("{name}: unknown argument {key}")));
            }
        }
    }
    for key in required {
        if op.get(*key).is_none() {
            return Err(bad(format!("{name}: missing argument {key}")));
        }
    }
    Ok(())
}

/// `_int` from the reference: a JSON integer (not a float) inside `minimum..=maximum`.
fn int_arg(value: Option<&Value>, name: &str, minimum: i64, maximum: i64) -> Result<i64, TimelineError> {
    let Some(value) = value else {
        return Err(bad(format!("{name} must be an integer in {minimum}..{maximum}")));
    };
    let Some(number) = value.as_number() else {
        return Err(bad(format!("{name} must be an integer in {minimum}..{maximum}")));
    };
    if !number.is_i64() {
        return Err(bad(format!("{name} must be an integer in {minimum}..{maximum}")));
    }
    let value = number.as_i64().unwrap_or(minimum);
    if value < minimum || value > maximum {
        return Err(bad(format!("{name} must be an integer in {minimum}..{maximum}")));
    }
    Ok(value)
}

fn bool_arg(value: &Value) -> Result<bool, TimelineError> {
    value
        .as_bool()
        .ok_or_else(|| bad("auto_only must be true or false"))
}

/// `gain_tenths` from the reference: a gain in dB as whole tenths (`-3.5` -> `-35`), or None when
/// it is not a 0.1 dB step. Exact: the number's shortest decimal form is read, never a float
/// product, so 0.1 dB steps never drift.
pub fn gain_tenths(value: &Value) -> Option<i64> {
    let number = value.as_number()?;
    if let Some(whole) = number.as_i64() {
        return whole.checked_mul(10);
    }
    let float = number.as_f64()?;
    if float.is_nan() || float.is_infinite() {
        return None;
    }
    let text = format!("{float}");
    let bytes = text.as_bytes();
    let mut index = 0;
    let sign = if bytes.first() == Some(&b'-') {
        index = 1;
        true
    } else {
        false
    };
    let mut whole = String::new();
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        whole.push(bytes[index] as char);
        index += 1;
    }
    let mut fraction = String::new();
    if index < bytes.len() && bytes[index] == b'.' {
        index += 1;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            fraction.push(bytes[index] as char);
            index += 1;
        }
    }
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }
    let mut exponent: i32 = 0;
    if index < bytes.len() && (bytes[index] == b'e' || bytes[index] == b'E') {
        index += 1;
        let negative = bytes.get(index) == Some(&b'-');
        if bytes.get(index) == Some(&b'-') || bytes.get(index) == Some(&b'+') {
            index += 1;
        }
        let mut digits = String::new();
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            digits.push(bytes[index] as char);
            index += 1;
        }
        if digits.is_empty() {
            return None;
        }
        let parsed: i32 = digits.parse().ok()?;
        exponent = if negative { -parsed } else { parsed };
    }
    if index != bytes.len() {
        return None;
    }
    let digits: i128 = format!("{whole}{fraction}").parse().ok()?;
    let shift = i64::from(exponent) - fraction.len() as i64 + 1; // value * 10 = digits * 10**shift
    let tenths = if shift >= 0 {
        digits.checked_mul(10_i128.checked_pow(shift as u32)?)?
    } else {
        let divisor = 10_i128.checked_pow((-shift) as u32)?;
        let tenths = digits / divisor;
        if digits % divisor != 0 {
            return None;
        }
        tenths
    };
    let tenths = i64::try_from(tenths).ok()?;
    Some(if sign { -tenths } else { tenths })
}

/// `gain_value` from the reference: whole tenths back to the document's number.
fn gain_value(tenths: i64) -> Value {
    if tenths % 10 == 0 {
        Value::from(tenths / 10)
    } else {
        Value::from(tenths as f64 / 10.0)
    }
}

fn floor_div(numerator: i64, denominator: i64) -> i64 {
    numerator.div_euclid(denominator)
}

/// `_round_div` from the reference: n / d rounded half up (d > 0), exact on integers.
fn round_div(numerator: i64, denominator: i64) -> i64 {
    (2 * numerator + denominator).div_euclid(2 * denominator)
}

/// `_key_gain` from the reference: the gain as tenths, refused off a 0.1 dB step or out of range.
fn key_gain(value: &Value, name: &str) -> Result<i64, TimelineError> {
    match gain_tenths(value) {
        Some(tenths) if (GAIN_MIN_DB * 10..=GAIN_MAX_DB * 10).contains(&tenths) => Ok(tenths),
        _ => Err(bad(format!(
            "{name} must be a number in 0.1 dB steps in {GAIN_MIN_DB}..{GAIN_MAX_DB}"
        ))),
    }
}

fn role_of(value: Option<&Value>, name: &str) -> Result<String, TimelineError> {
    let Some(value) = value else {
        return Err(bad(format!(
            "{name} must be one of {}",
            AUDIO_ROLES.join(", ")
        )));
    };
    let text = value
        .as_str()
        .filter(|text| AUDIO_ROLES.contains(text))
        .ok_or_else(|| bad(format!("{name} must be one of {}", AUDIO_ROLES.join(", "))))?;
    Ok(text.to_string())
}

fn timeline_index(state: &Value, op: &Value) -> Result<usize, TimelineError> {
    let timelines = state
        .get("timelines")
        .and_then(Value::as_array)
        .ok_or_else(|| fail("invalid_timeline", "timelines is missing"))?;
    let wanted = match op.get("timeline") {
        Some(value) => value
            .as_str()
            .ok_or_else(|| fail("not_found", "timeline is not in this document"))?,
        None => state
            .get("active")
            .and_then(Value::as_str)
            .unwrap_or(""),
    };
    timelines
        .iter()
        .position(|timeline| timeline.get("id").and_then(Value::as_str) == Some(wanted))
        .ok_or_else(|| fail("not_found", format!("timeline {wanted} does not exist")))
}

fn timeline_at<'a>(state: &'a Value, op: &Value) -> Result<&'a Value, TimelineError> {
    let index = timeline_index(state, op)?;
    Ok(&state["timelines"][index])
}

fn audio_tracks(timeline: &Value) -> Vec<&Value> {
    timeline
        .get("tracks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|track| track.get("kind").and_then(Value::as_str) == Some("audio"))
        .collect()
}

fn video_tracks(timeline: &Value) -> Vec<&Value> {
    timeline
        .get("tracks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|track| track.get("kind").and_then(Value::as_str) == Some("video"))
        .collect()
}

fn track_by_id<'a>(timeline: &'a Value, track_id: &str) -> Result<&'a Value, TimelineError> {
    timeline
        .get("tracks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|track| track.get("id").and_then(Value::as_str) == Some(track_id))
        .ok_or_else(|| fail("not_found", format!("track {track_id} does not exist")))
}

/// `_clip` + `_sound` from the reference: a sound clip of this cut.
fn sound_clip<'a>(
    timeline: &'a Value,
    clip_id: &str,
) -> Result<(&'a Value, &'a Value), TimelineError> {
    for track in timeline
        .get("tracks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|track| {
            matches!(
                track.get("kind").and_then(Value::as_str),
                Some("video") | Some("audio")
            )
        })
    {
        for item in track
            .get("items")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if item.get("id").and_then(Value::as_str) == Some(clip_id) {
                if item.get("type").and_then(Value::as_str) != Some("clip") {
                    return Err(bad(format!("{clip_id} is a gap, not a clip")));
                }
                if track.get("kind").and_then(Value::as_str) != Some("audio") {
                    return Err(bad(format!(
                        "{clip_id} is a picture clip; volume keys are for sound clips"
                    )));
                }
                return Ok((track, item));
            }
        }
    }
    Err(fail("not_found", format!("clip {clip_id} does not exist")))
}

fn unlocked(track: &Value) -> Result<(), TimelineError> {
    if track.get("locked").and_then(Value::as_bool) == Some(true) {
        let id = track.get("id").and_then(Value::as_str).unwrap_or("track");
        return Err(fail("locked", format!("track {id} is locked")));
    }
    Ok(())
}

/// `_store` from the reference: keys rise in source frame; none leaves the field out.
fn store(item: &mut Value, mut keys: Vec<Value>, item_id: &str) -> Result<(), TimelineError> {
    keys.sort_by_key(|key| key.get("source_frame").and_then(Value::as_i64).unwrap_or(0));
    if keys.len() > MAX_VOLUME_KEYS {
        return Err(fail(
            "too_many_keys",
            format!("{item_id} would hold more than {MAX_VOLUME_KEYS} volume keys"),
        ));
    }
    if keys.is_empty() {
        item.as_object_mut().expect("item").remove("volume_keys");
    } else {
        item["volume_keys"] = Value::Array(keys);
    }
    Ok(())
}

fn existing_keys(item: &Value) -> Vec<Value> {
    item.get("volume_keys")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// `op_set_volume_key`: add or replace a key at `source_frame` (a hand key); `from_frame` moves
/// the key there.
pub fn op_set_volume_key(state: &mut Value, op: &Value) -> Result<Value, TimelineError> {
    args_check(op, &["clip", "source_frame", "gain_db"], &["from_frame"])?;
    let clip_id = op
        .get("clip")
        .and_then(Value::as_str)
        .ok_or_else(|| bad("clip is required"))?;
    let timeline = timeline_at(state, op)?;
    let (track, item) = sound_clip(timeline, clip_id)?;
    unlocked(track)?;
    let frames = item
        .get("media_info")
        .and_then(|info| info.get("frames"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let frame = int_arg(op.get("source_frame"), "source_frame", 0, frames)?;
    let tenths = key_gain(op.get("gain_db").ok_or_else(|| bad("gain_db is required"))?, "gain_db")?;
    let mut keys: Vec<Value> = existing_keys(item);
    if let Some(from) = op.get("from_frame") {
        let origin = int_arg(Some(from), "from_frame", 0, i64::MAX)?;
        if !keys
            .iter()
            .any(|key| key.get("source_frame").and_then(Value::as_i64) == Some(origin))
        {
            let item_id = item.get("id").and_then(Value::as_str).unwrap_or("");
            return Err(fail(
                "not_found",
                format!("{item_id} has no volume key at source frame {origin}"),
            ));
        }
        keys.retain(|key| key.get("source_frame").and_then(Value::as_i64) != Some(origin));
    }
    keys.retain(|key| key.get("source_frame").and_then(Value::as_i64) != Some(frame));
    keys.push(json!({"source_frame": frame, "gain_db": gain_value(tenths), "auto": false}));
    let item_id = item.get("id").and_then(Value::as_str).unwrap_or("").to_string();
    let count = keys.len();
    let item = item_mut_at(state, op, clip_id)?;
    store(item, keys, &item_id)?;
    Ok(json!({"op": "set_volume_key", "keys": count}))
}

fn item_mut_at<'a>(
    state: &'a mut Value,
    op: &Value,
    clip_id: &str,
) -> Result<&'a mut Value, TimelineError> {
    let index = timeline_index(state, op)?;
    let tracks = state["timelines"][index]["tracks"]
        .as_array_mut()
        .ok_or_else(|| fail("invalid_timeline", "tracks is missing"))?;
    for track in tracks.iter_mut() {
        if let Some(items) = track.get_mut("items").and_then(Value::as_array_mut) {
            for item in items.iter_mut() {
                if item.get("id").and_then(Value::as_str) == Some(clip_id) {
                    return Ok(item);
                }
            }
        }
    }
    Err(fail("not_found", format!("clip {clip_id} does not exist")))
}

/// `op_remove_volume_key`: drop the key at `source_frame`.
pub fn op_remove_volume_key(state: &mut Value, op: &Value) -> Result<Value, TimelineError> {
    args_check(op, &["clip", "source_frame"], &[])?;
    let clip_id = op
        .get("clip")
        .and_then(Value::as_str)
        .ok_or_else(|| bad("clip is required"))?;
    let timeline = timeline_at(state, op)?;
    let (track, item) = sound_clip(timeline, clip_id)?;
    unlocked(track)?;
    let frame = int_arg(op.get("source_frame"), "source_frame", 0, i64::MAX)?;
    let item_id = item.get("id").and_then(Value::as_str).unwrap_or("").to_string();
    let keys: Vec<Value> = existing_keys(item);
    if !keys
        .iter()
        .any(|key| key.get("source_frame").and_then(Value::as_i64) == Some(frame))
    {
        return Err(fail(
            "not_found",
            format!("{item_id} has no volume key at source frame {frame}"),
        ));
    }
    let kept: Vec<Value> = keys
        .into_iter()
        .filter(|key| key.get("source_frame").and_then(Value::as_i64) != Some(frame))
        .collect();
    let count = kept.len();
    let item = item_mut_at(state, op, clip_id)?;
    store(item, kept, &item_id)?;
    Ok(json!({"op": "remove_volume_key", "keys": count}))
}

/// `op_clear_volume_keys`: every key (or only the auto ones) of one clip or of every clip on one
/// track; a track's auto-only clear also forgets its `duck` (ducking off).
pub fn op_clear_volume_keys(state: &mut Value, op: &Value) -> Result<Value, TimelineError> {
    args_check(op, &[], &["clip", "track", "auto_only"])?;
    let has_clip = op.get("clip").is_some();
    let has_track = op.get("track").is_some();
    if has_clip == has_track {
        return Err(bad("clear_volume_keys takes clip or track"));
    }
    let auto_only = match op.get("auto_only") {
        Some(value) => bool_arg(value)?,
        None => false,
    };
    let mut removed = 0;
    if has_clip {
        let clip_id = op
            .get("clip")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("clip is required"))?;
        let timeline = timeline_at(state, op)?;
        let (track, item) = sound_clip(timeline, clip_id)?;
        unlocked(track)?;
        let keys = existing_keys(item);
        let kept: Vec<Value> = keys
            .iter()
            .filter(|key| {
                auto_only && key.get("auto").and_then(Value::as_bool) != Some(true)
            })
            .cloned()
            .collect();
        removed = keys.len() - kept.len();
        let item_id = item.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        let item = item_mut_at(state, op, clip_id)?;
        store(item, kept, &item_id)?;
    } else {
        let track_id = op
            .get("track")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("track is required"))?;
        let timeline = timeline_at(state, op)?;
        let track = track_by_id(timeline, track_id)?;
        if track.get("kind").and_then(Value::as_str) != Some("audio") {
            return Err(bad(format!("{track_id} is not a sound track")));
        }
        unlocked(track)?;
        let items: Vec<Value> = track
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for item in &items {
            let keys = existing_keys(item);
            let kept: Vec<Value> = keys
                .iter()
                .filter(|key| {
                    auto_only && key.get("auto").and_then(Value::as_bool) != Some(true)
                })
                .cloned()
                .collect();
            removed += keys.len() - kept.len();
        }
        if auto_only {
            // Off: the parameters stay, ducking is off until auto_duck (p12-cutb).
            let record = track.get("duck").cloned().unwrap_or_else(|| {
                json!({"key_role": "dialogue", "depth_db": 12, "attack_ms": 250, "release_ms": 600, "lookahead_ms": 250, "hold_ms": 500})
            });
            let mut record = record;
            if let Some(map) = record.as_object_mut() {
                map.remove("on");
                map.insert("on".to_string(), Value::Bool(false));
            }
            let index = timeline_index(state, op)?;
            let tracks = state["timelines"][index]["tracks"]
                .as_array_mut()
                .expect("tracks");
            if let Some(track) = tracks
                .iter_mut()
                .find(|track| track.get("id").and_then(Value::as_str) == Some(track_id))
            {
                track["duck"] = record;
            }
        }
        // Rewrite every item's keys on the mutable state.
        let index = timeline_index(state, op)?;
        let tracks = state["timelines"][index]["tracks"]
            .as_array_mut()
            .expect("tracks");
        if let Some(track) = tracks
            .iter_mut()
            .find(|track| track.get("id").and_then(Value::as_str) == Some(track_id))
        {
            if let Some(items) = track.get_mut("items").and_then(Value::as_array_mut) {
                for item in items.iter_mut() {
                    let item_id = item.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                    let keys = existing_keys(item);
                    let kept: Vec<Value> = keys
                        .iter()
                        .filter(|key| {
                            auto_only && key.get("auto").and_then(Value::as_bool) != Some(true)
                        })
                        .cloned()
                        .collect();
                    store(item, kept, &item_id)?;
                }
            }
        }
    }
    Ok(json!({"op": "clear_volume_keys", "removed": removed}))
}

/// One audible sound of a role: {ref, record_start, duration, source_in, source_rate}.
#[derive(Debug, Clone)]
pub struct KeySource {
    pub reference: String,
    pub record_start: i64,
    pub duration: i64,
    pub source_in: i64,
    pub source_rate: Value,
}

fn int_field(value: &Value, key: &str) -> i64 {
    value.get(key).and_then(Value::as_i64).unwrap_or(0)
}

/// `key_sources` from the reference: every audible sound of `key_role`.
pub fn key_sources(timeline: &Value, key_role: &str) -> Vec<KeySource> {
    let mut out = Vec::new();
    for track in audio_tracks(timeline) {
        if track.get("role").and_then(Value::as_str) != Some(key_role) {
            continue;
        }
        if track.get("mute").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        for item in track
            .get("items")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if item.get("enabled").and_then(Value::as_bool) != Some(true) {
                continue;
            }
            let Some(reference) = item
                .get("source")
                .and_then(|source| source.get("ref"))
                .and_then(Value::as_str)
            else {
                continue;
            };
            out.push(KeySource {
                reference: reference.to_string(),
                record_start: int_field(item, "record_start_frame"),
                duration: int_field(item, "duration_frames"),
                source_in: int_field(item, "source_in_frame"),
                source_rate: item.get("source_rate").cloned().unwrap_or(Value::Null),
            });
        }
    }
    if key_role == "dialogue" {
        for track in video_tracks(timeline) {
            if track.get("enabled").and_then(Value::as_bool) != Some(true) {
                continue;
            }
            let items = track
                .get("items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for (index, item) in items.iter().enumerate() {
                let moving = item.get("type").and_then(Value::as_str) == Some("clip")
                    && item
                        .get("media_info")
                        .and_then(|info| info.get("frames"))
                        .is_some();
                let has_audio = item
                    .get("media_info")
                    .and_then(|info| info.get("has_audio"))
                    .and_then(Value::as_bool)
                    == Some(true);
                if item.get("type").and_then(Value::as_str) != Some("clip")
                    || item.get("enabled").and_then(Value::as_bool) != Some(true)
                    || item.get("audio").and_then(Value::as_str) != Some("on")
                    || !moving
                    || !has_audio
                {
                    continue;
                }
                let Some(reference) = item
                    .get("source")
                    .and_then(|source| source.get("ref"))
                    .and_then(Value::as_str)
                else {
                    continue;
                };
                // `_starts`: the sound tracks and V2 are free; the storyline is magnetic.
                let record_start = if track.get("kind").and_then(Value::as_str) == Some("audio")
                    || track.get("role").and_then(Value::as_str) == Some("overlay")
                {
                    int_field(item, "record_start_frame")
                } else {
                    let mut at = 0;
                    for (position, entry) in items.iter().enumerate() {
                        if position == index {
                            break;
                        }
                        at += int_field(entry, "duration_frames");
                    }
                    at
                };
                out.push(KeySource {
                    reference: reference.to_string(),
                    record_start,
                    duration: int_field(item, "duration_frames"),
                    source_in: int_field(item, "source_in_frame"),
                    source_rate: item.get("source_rate").cloned().unwrap_or(Value::Null),
                });
            }
        }
    }
    out
}

fn rate_field(rate: &Value, key: &str) -> i64 {
    rate.get(key).and_then(Value::as_i64).unwrap_or(1)
}

/// `_record_frame` from the reference: source time `ms` of a key sound -> record frame (floor for
/// a start, ceil for an end).
fn record_frame(source: &KeySource, milliseconds: i64, rate: &Value, ceil: bool) -> i64 {
    let sn = rate_field(&source.source_rate, "num");
    let sd = rate_field(&source.source_rate, "den");
    let rate_num = rate_field(rate, "num");
    let rate_den = rate_field(rate, "den");
    let numerator = (milliseconds * sn - 1000 * source.source_in * sd) * rate_num;
    let denominator = 1000 * sn * rate_den;
    let step = if ceil {
        -floor_div(-numerator, denominator)
    } else {
        floor_div(numerator, denominator)
    };
    source.record_start + step
}

/// `speech_frames` from the reference: record-frame regions [start, end) where a key sound holds
/// speech, merged, sorted.
pub fn speech_frames(
    timeline: &Value,
    key_role: &str,
    speech: &std::collections::BTreeMap<String, Vec<(i64, i64)>>,
) -> Result<Vec<(i64, i64)>, TimelineError> {
    let rate = timeline.get("rate").cloned().unwrap_or_else(|| json!({"num": 24, "den": 1}));
    let mut regions: Vec<(i64, i64)> = Vec::new();
    for source in key_sources(timeline, key_role) {
        let Some(parsed) = speech.get(&source.reference) else {
            return Err(fail(
                "no_speech",
                format!("speech regions of {} are missing", source.reference),
            ));
        };
        let lo = source.record_start;
        let hi = source.record_start + source.duration;
        for (start_ms, end_ms) in parsed {
            let start = lo.max(record_frame(&source, *start_ms, &rate, false));
            let end = hi.min(record_frame(&source, *end_ms, &rate, true));
            if start < end {
                regions.push((start, end));
            }
        }
    }
    regions.sort();
    let mut merged: Vec<(i64, i64)> = Vec::new();
    for (start, end) in regions {
        if let Some(last) = merged.last_mut() {
            if start <= last.1 {
                last.1 = last.1.max(end);
                continue;
            }
        }
        merged.push((start, end));
    }
    Ok(merged)
}

fn frames_of_ms(milliseconds: i64, rate: &Value) -> i64 {
    round_div(
        milliseconds * rate_field(rate, "num"),
        1000 * rate_field(rate, "den"),
    )
}

/// `duck_points` from the reference: the duck envelope in record frames as (frame, tenths of dB)
/// points, 0 outside the ducks.
pub fn duck_points(
    regions: &[(i64, i64)],
    params: &DuckParams,
    rate: &Value,
) -> Vec<(i64, i64)> {
    let depth = params.depth_tenths;
    let look = frames_of_ms(params.lookahead_ms, rate);
    let attack = frames_of_ms(params.attack_ms, rate);
    let hold = frames_of_ms(params.hold_ms, rate);
    let release = frames_of_ms(params.release_ms, rate);
    let mut ducks: Vec<[i64; 4]> = Vec::new();
    for (start, end) in regions.iter() {
        let down0 = start - look;
        let down1 = down0 + attack;
        let up0 = (*end + hold).max(down1);
        if let Some(last) = ducks.last_mut() {
            if down0 <= last[3] {
                last[2] = last[2].max(up0);
                last[3] = last[2] + release;
                continue;
            }
        }
        ducks.push([down0, down1, up0, up0 + release]);
    }
    let mut points: Vec<(i64, i64)> = Vec::new();
    for [down0, down1, up0, up1] in ducks {
        points.push((down0, 0));
        points.push((down1, -depth));
        points.push((up0, -depth));
        points.push((up1, 0));
    }
    let mut out: Vec<(i64, i64)> = Vec::new();
    for (frame, value) in points {
        // a zero-length ramp keeps its later point
        if let Some(last) = out.last_mut() {
            if last.0 == frame {
                *last = (frame, value);
                continue;
            }
        }
        out.push((frame, value));
    }
    out
}

/// `_value_at` from the reference: tenths of dB of the envelope at `frame` (linear between
/// points, rounded half up).
fn value_at(points: &[(i64, i64)], frame: i64) -> i64 {
    let Some(first) = points.first() else {
        return 0;
    };
    if frame <= first.0 {
        return first.1;
    }
    for pair in points.windows(2) {
        let ((f0, v0), (f1, v1)) = (pair[0], pair[1]);
        if f0 <= frame && frame <= f1 {
            return if f1 > f0 {
                v0 + round_div((v1 - v0) * (frame - f0), f1 - f0)
            } else {
                v1
            };
        }
    }
    points.last().map(|pair| pair.1).unwrap_or(0)
}

/// `_source_frame` from the reference: a record frame -> the clip's source frame.
fn source_frame(item: &Value, record: i64, rate: &Value) -> i64 {
    let item_rate = item.get("source_rate").cloned().unwrap_or(Value::Null);
    let sn = rate_field(&item_rate, "num");
    let sd = rate_field(&item_rate, "den");
    int_field(item, "source_in_frame") + round_div(
        (record - int_field(item, "record_start_frame")) * sn * rate_field(rate, "den"),
        sd * rate_field(rate, "num"),
    )
}

/// `clip_keys` from the reference: the auto keys of one target clip: the envelope's points inside
/// the clip, plus its value at a clip edge that cuts into a duck.
fn clip_keys(item: &Value, points: &[(i64, i64)], rate: &Value) -> Vec<Value> {
    let lo = int_field(item, "record_start_frame");
    let hi = lo + int_field(item, "duration_frames");
    let mut chosen: Vec<(i64, i64)> = points
        .iter()
        .filter(|(frame, _)| lo <= *frame && *frame <= hi)
        .cloned()
        .collect();
    for edge in [lo, hi] {
        if !chosen.iter().any(|(frame, _)| *frame == edge) && value_at(points, edge) != 0 {
            chosen.push((edge, value_at(points, edge)));
        }
    }
    chosen.sort();
    let frames = item
        .get("media_info")
        .and_then(|info| info.get("frames"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let mut keys: Vec<Value> = Vec::new();
    for (frame, value) in chosen {
        let frame = source_frame(item, frame, rate);
        if !(0..=frames).contains(&frame) {
            continue;
        }
        let key = json!({"source_frame": frame, "gain_db": gain_value(value), "auto": true});
        if let Some(last) = keys.last() {
            if last.get("source_frame").and_then(Value::as_i64) == Some(frame) {
                let last = keys.last_mut().expect("keys");
                *last = key;
                continue;
            }
        }
        keys.push(key);
    }
    keys
}

/// The run's parameters (the reference's `duck_params` answer).
#[derive(Debug, Clone)]
pub struct DuckParams {
    pub depth_db: Value,
    pub depth_tenths: i64,
    pub attack_ms: i64,
    pub release_ms: i64,
    pub lookahead_ms: i64,
    pub hold_ms: i64,
}

fn ms_arg(op: &Value, name: &str, maximum: i64) -> Result<i64, TimelineError> {
    int_arg(op.get(name), name, 0, maximum)
}

/// `duck_params` from the reference: the op's, else the target track's last run, else the
/// defaults.
fn duck_params(op: &Value, track: Option<&Value>) -> Result<DuckParams, TimelineError> {
    // The base values stay in document units: depth in dB, the four times in ms.
    let mut base_depth: Value = json!(duck_defaults()[0]);
    let mut base_ms = [
        duck_defaults()[1],
        duck_defaults()[2],
        duck_defaults()[3],
        duck_defaults()[4],
    ];
    if let Some(record) = track
        .and_then(|track| track.get("duck"))
        .and_then(Value::as_object)
    {
        if let Some(value) = record.get("depth_db") {
            base_depth = value.clone();
        }
        let stored = [
            record.get("attack_ms"),
            record.get("release_ms"),
            record.get("lookahead_ms"),
            record.get("hold_ms"),
        ];
        for (slot, value) in stored.into_iter().enumerate() {
            if let Some(number) = value.and_then(Value::as_i64) {
                base_ms[slot] = number;
            }
        }
    }
    let depth_source = op.get("depth_db").cloned().unwrap_or(base_depth);
    let depth = match gain_tenths(&depth_source) {
        Some(depth) if (1..=600).contains(&depth) => depth,
        _ => return Err(bad("depth_db must be in 0.1..60")),
    };
    // A stored base value is re-validated like an op value (the reference runs every base
    // through `_ms` too).
    let mut ms = [0_i64; 4];
    for (slot, (name, maximum)) in DUCK_LIMITS.iter().enumerate() {
        ms[slot] = match op.get(*name) {
            Some(_) => ms_arg(op, name, *maximum)?,
            None if (0..=*maximum).contains(&base_ms[slot]) => base_ms[slot],
            None => {
                return Err(bad(format!(
                    "{name} must be an integer in 0..{maximum}"
                )));
            }
        };
    }
    Ok(DuckParams {
        depth_db: gain_value(depth),
        depth_tenths: depth,
        attack_ms: ms[0],
        release_ms: ms[1],
        lookahead_ms: ms[2],
        hold_ms: ms[3],
    })
}

/// `duck_on` from the reference: a sound track's ducking switch: no record or no `on` = on
/// (p12-cutb, on by default).
pub fn duck_on(track: &Value) -> bool {
    track
        .get("duck")
        .and_then(|duck| duck.get("on"))
        .and_then(Value::as_bool)
        != Some(false)
}

/// `duck_inputs` from the reference: what the duck depends on: where the key-role sound is and
/// where the target-role clips are (as comparable JSON).
pub fn duck_inputs(timeline: &Value) -> Value {
    let mut sources: Vec<(String, i64, i64, i64)> = key_sources(timeline, "dialogue")
        .into_iter()
        .map(|source| {
            (
                source.reference,
                source.record_start,
                source.duration,
                source.source_in,
            )
        })
        .collect();
    sources.sort();
    let sources: Vec<Value> = sources
        .into_iter()
        .map(|(reference, record_start, duration, source_in)| {
            json!([reference, record_start, duration, source_in])
        })
        .collect();
    let targets: Vec<Value> = audio_tracks(timeline)
        .iter()
        .filter(|track| track.get("role").and_then(Value::as_str) == Some("music"))
        .map(|track| {
            let items: Vec<Value> = track
                .get("items")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|item| {
                    json!([
                        item.get("id"),
                        int_field(item, "record_start_frame"),
                        int_field(item, "duration_frames"),
                        int_field(item, "source_in_frame")
                    ])
                })
                .collect();
            json!([
                track.get("id"),
                track.get("locked").and_then(Value::as_bool).unwrap_or(false),
                duck_on(track),
                items
            ])
        })
        .collect();
    json!([sources, targets])
}

fn params_record(params: &DuckParams) -> Value {
    json!({
        "depth_db": params.depth_db,
        "attack_ms": params.attack_ms,
        "release_ms": params.release_ms,
        "lookahead_ms": params.lookahead_ms,
        "hold_ms": params.hold_ms
    })
}

/// `reduck` from the reference: re-key every unlocked `target_role` track whose ducking is on
/// with its stored parameters (no record = the defaults); hand keys stay. Answers the ids of the
/// clips whose keys changed. The record itself is not written. Mutates `timeline` in place.
pub fn reduck(
    timeline: &mut Value,
    speech: &std::collections::BTreeMap<String, Vec<(i64, i64)>>,
) -> Result<Vec<String>, TimelineError> {
    let regions = speech_frames(timeline, "dialogue", speech)?;
    let rate = timeline.get("rate").cloned().unwrap_or_else(|| json!({"num": 24, "den": 1}));
    let mut changed: Vec<String> = Vec::new();
    let index = {
        // Re-key through the mutable document: collect the target tracks' positions first.
        let mut positions = Vec::new();
        let tracks = timeline
            .get("tracks")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for (track_index, track) in tracks.iter().enumerate() {
            if track.get("kind").and_then(Value::as_str) != Some("audio") {
                continue;
            }
            if track.get("role").and_then(Value::as_str) != Some("music") {
                continue;
            }
            if track.get("locked").and_then(Value::as_bool) == Some(true) || !duck_on(track) {
                continue;
            }
            let record = track.get("duck").cloned().unwrap_or(Value::Object(Default::default()));
            let key_role = record
                .get("key_role")
                .and_then(Value::as_str)
                .unwrap_or("dialogue");
            if key_role != "dialogue" {
                continue;
            }
            let params = duck_params(&json!({}), Some(track))?;
            positions.push((track_index, params));
        }
        positions
    };
    for (track_index, params) in index {
        let points = duck_points(&regions, &params, &rate);
        let items = timeline["tracks"][track_index]["items"]
            .as_array_mut()
            .into_iter()
            .flatten();
        for item in items {
            let item_id = item.get("id").and_then(Value::as_str).unwrap_or("").to_string();
            let manual: Vec<Value> = existing_keys(item)
                .into_iter()
                .filter(|key| key.get("auto").and_then(Value::as_bool) != Some(true))
                .collect();
            let taken: std::collections::BTreeSet<i64> = manual
                .iter()
                .filter_map(|key| key.get("source_frame").and_then(Value::as_i64))
                .collect();
            let fresh: Vec<Value> = clip_keys(item, &points, &rate)
                .into_iter()
                .filter(|key| {
                    !taken.contains(&key.get("source_frame").and_then(Value::as_i64).unwrap_or(-1))
                })
                .collect();
            let before = item.get("volume_keys").cloned();
            let mut keys = manual;
            keys.extend(fresh);
            store(item, keys, &item_id)?;
            if item.get("volume_keys").cloned() != before {
                changed.push(item_id);
            }
        }
    }
    Ok(changed)
}

/// `_speech` from the reference: parse and bound-check the speech map.
fn parse_speech(value: &Value) -> Result<std::collections::BTreeMap<String, Vec<(i64, i64)>>, TimelineError> {
    let Some(object) = value.as_object() else {
        return Err(bad("speech must be an object {source ref: [[start_ms, end_ms], ...]}"));
    };
    let mut out = std::collections::BTreeMap::new();
    let mut count = 0;
    for (reference, regions) in object {
        let Some(regions) = regions.as_array() else {
            return Err(bad(format!(
                "speech[{reference}] must be a list of [start_ms, end_ms]"
            )));
        };
        let mut last = -1;
        let mut parsed: Vec<(i64, i64)> = Vec::new();
        for region in regions {
            let Some(pair) = region.as_array() else {
                return Err(bad(format!(
                    "speech[{reference}] regions must be rising [start_ms, end_ms] pairs of integers"
                )));
            };
            if pair.len() != 2
                || !pair.iter().all(|value| value.as_i64().is_some())
            {
                return Err(bad(format!(
                    "speech[{reference}] regions must be rising [start_ms, end_ms] pairs of integers"
                )));
            }
            // A JSON float (5.0) is not an integer pair either.
            if !pair.iter().all(|value| {
                value
                    .as_number()
                    .is_some_and(serde_json::Number::is_i64)
            }) {
                return Err(bad(format!(
                    "speech[{reference}] regions must be rising [start_ms, end_ms] pairs of integers"
                )));
            }
            let start = pair[0].as_i64().unwrap_or(0);
            let end = pair[1].as_i64().unwrap_or(0);
            if !(last <= start && start < end && end <= MAX_SPEECH_MS) {
                return Err(bad(format!(
                    "speech[{reference}] regions must be rising [start_ms, end_ms] pairs of integers"
                )));
            }
            last = end;
            parsed.push((start, end));
        }
        count += parsed.len();
        out.insert(reference.clone(), parsed);
    }
    if count > MAX_SPEECH_REGIONS {
        return Err(bad(format!("speech holds more than {MAX_SPEECH_REGIONS} regions")));
    }
    Ok(out)
}

/// `op_auto_duck` from the reference: lower every target-role sound under every audible key-role
/// sound wherever it holds speech, and store the run's parameters on the target tracks.
pub fn op_auto_duck(state: &mut Value, op: &Value) -> Result<Value, TimelineError> {
    args_check(
        op,
        &[],
        &[
            "target_role",
            "key_role",
            "depth_db",
            "attack_ms",
            "release_ms",
            "lookahead_ms",
            "hold_ms",
            "speech",
        ],
    )?;
    let timeline = timeline_at(state, op)?;
    let target_value = op.get("target_role").cloned().unwrap_or_else(|| json!("music"));
    let target_role = role_of(Some(&target_value), "target_role")?;
    let key_value = op.get("key_role").cloned().unwrap_or_else(|| json!("dialogue"));
    let key_role = role_of(Some(&key_value), "key_role")?;
    if target_role == key_role {
        return Err(bad("target_role and key_role must differ"));
    }
    let targets: Vec<usize> = {
        let tracks = timeline
            .get("tracks")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        tracks
            .iter()
            .enumerate()
            .filter(|(_, track)| {
                track.get("kind").and_then(Value::as_str) == Some("audio")
                    && track.get("role").and_then(Value::as_str) == Some(target_role.as_str())
            })
            .map(|(index, _)| index)
            .collect()
    };
    if targets.is_empty() {
        return Err(fail(
            "no_target",
            format!("the cut has no {target_role} sound track"),
        ));
    }
    let speech = parse_speech(op.get("speech").unwrap_or(&json!({})))?;
    let regions = speech_frames(timeline, &key_role, &speech)?;
    let rate = timeline.get("rate").cloned().unwrap_or_else(|| json!({"num": 24, "den": 1}));
    let mut changed: Vec<String> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    let mut auto_keys = 0;
    let mut last_params: Option<DuckParams> = None;
    let timeline_index = timeline_index(state, op)?;
    for track_index in targets.iter().copied() {
        let track_id = state["timelines"][timeline_index]["tracks"][track_index]["id"]
            .as_str()
            .unwrap_or("track")
            .to_string();
        let locked = state["timelines"][timeline_index]["tracks"][track_index]
            .get("locked")
            .and_then(Value::as_bool)
            == Some(true);
        if locked {
            skipped.push(track_id);
            continue;
        }
        let track = state["timelines"][timeline_index]["tracks"][track_index].clone();
        let params = duck_params(op, Some(&track))?;
        let points = duck_points(&regions, &params, &rate);
        let items = state["timelines"][timeline_index]["tracks"][track_index]["items"]
            .as_array_mut()
            .into_iter()
            .flatten();
        for item in items {
            let item_id = item.get("id").and_then(Value::as_str).unwrap_or("").to_string();
            let manual: Vec<Value> = existing_keys(item)
                .into_iter()
                .filter(|key| key.get("auto").and_then(Value::as_bool) != Some(true))
                .collect();
            let taken: std::collections::BTreeSet<i64> = manual
                .iter()
                .filter_map(|key| key.get("source_frame").and_then(Value::as_i64))
                .collect();
            let fresh: Vec<Value> = clip_keys(item, &points, &rate)
                .into_iter()
                .filter(|key| {
                    !taken.contains(&key.get("source_frame").and_then(Value::as_i64).unwrap_or(-1))
                })
                .collect();
            let before = item.get("volume_keys").cloned();
            auto_keys += fresh.len();
            let mut keys = manual;
            keys.extend(fresh);
            store(item, keys, &item_id)?;
            if item.get("volume_keys").cloned() != before {
                changed.push(item_id);
            }
        }
        let mut record = params_record(&params);
        if let Some(map) = record.as_object_mut() {
            map.insert("key_role".to_string(), Value::String(key_role.clone()));
        }
        state["timelines"][timeline_index]["tracks"][track_index]["duck"] = record;
        last_params = Some(params);
    }
    if skipped.len() == targets.len() {
        return Err(fail(
            "locked",
            format!("every {target_role} sound track is locked"),
        ));
    }
    let used = last_params
        .as_ref()
        .map(params_record)
        .unwrap_or_else(|| json!({}));
    Ok(json!({
        "op": "auto_duck",
        "regions": regions.len(),
        "changed": changed,
        "auto_keys": auto_keys,
        "skipped": skipped,
        "params": used
    }))
}
#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    /// A cut with a dialogue clip (a1, frames 0-240) and a music clip (a2, frames 0-480).
    fn duck_state() -> Value {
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
                    {"id": "M1", "kind": "music", "enabled": true, "locked": false, "music": null},
                    {"id": "A1", "kind": "audio", "role": "dialogue", "gain_db": 0, "mute": false, "solo": false, "locked": false, "items": [
                        {"id": "a1", "type": "clip", "duration_frames": 240,
                         "source": {"kind": "media", "ref": "file:dial"}, "source_in_frame": 0,
                         "source_rate": {"num": 24, "den": 1},
                         "media_info": {"frames": 240, "sample_rate": 48000, "channels": 1},
                         "record_start_frame": 0, "gain_db": 0, "fade_in_frames": 0,
                         "fade_out_frames": 0, "enabled": true, "label": "Dialogue", "note": ""}
                    ]},
                    {"id": "A2", "kind": "audio", "role": "music", "gain_db": 0, "mute": false, "solo": false, "locked": false, "items": [
                        {"id": "a2", "type": "clip", "duration_frames": 480,
                         "source": {"kind": "media", "ref": "file:song"}, "source_in_frame": 0,
                         "source_rate": {"num": 24, "den": 1},
                         "media_info": {"frames": 480, "sample_rate": 48000, "channels": 2},
                         "record_start_frame": 0, "gain_db": 0, "fade_in_frames": 0,
                         "fade_out_frames": 0, "enabled": true, "label": "Song", "note": ""}
                    ]}
                ],
                "transitions": [],
                "markers": []
            }],
            "slots": []
        })
    }

    fn clip(state: &Value, id: &str) -> Value {
        for timeline in state["timelines"].as_array().unwrap() {
            for track in timeline["tracks"].as_array().unwrap() {
                for item in track["items"].as_array().into_iter().flatten() {
                    if item["id"] == id {
                        return item.clone();
                    }
                }
            }
        }
        panic!("no clip {id}")
    }

    fn track(state: &Value, id: &str) -> Value {
        for timeline in state["timelines"].as_array().unwrap() {
            for entry in timeline["tracks"].as_array().unwrap() {
                if entry["id"] == id {
                    return entry.clone();
                }
            }
        }
        panic!("no track {id}")
    }

    #[test]
    fn gain_tenths_reads_exact_decimal_steps() {
        assert_eq!(gain_tenths(&json!(-3.5)), Some(-35));
        assert_eq!(gain_tenths(&json!(-3)), Some(-30));
        assert_eq!(gain_tenths(&json!(0.1)), Some(1));
        assert_eq!(gain_tenths(&json!(1e-7)), None); // 0.0000001 dB is not a 0.1 dB step
        assert_eq!(gain_tenths(&json!("loud")), None);
        assert_eq!(gain_tenths(&json!(true)), None);
        assert_eq!(gain_value(-35), json!(-3.5));
        assert_eq!(gain_value(-30), json!(-3));
    }

    #[test]
    fn set_volume_key_adds_replaces_and_moves() {
        let mut state = duck_state();
        let op = json!({"op": "set_volume_key", "clip": "a2", "source_frame": 100, "gain_db": -6});
        let answer = op_set_volume_key(&mut state, &op).unwrap();
        assert_eq!(answer, json!({"op": "set_volume_key", "keys": 1}));
        assert_eq!(
            clip(&state, "a2")["volume_keys"],
            json!([{"source_frame": 100, "gain_db": -6, "auto": false}])
        );

        // Replace at the same source frame.
        let op = json!({"op": "set_volume_key", "clip": "a2", "source_frame": 100, "gain_db": -3.5});
        let answer = op_set_volume_key(&mut state, &op).unwrap();
        assert_eq!(answer["keys"], 1);
        assert_eq!(
            clip(&state, "a2")["volume_keys"],
            json!([{"source_frame": 100, "gain_db": -3.5, "auto": false}])
        );

        // Move a key with from_frame; the list stays sorted.
        let op = json!({"op": "set_volume_key", "clip": "a2", "source_frame": 50, "gain_db": -9, "from_frame": 100});
        let answer = op_set_volume_key(&mut state, &op).unwrap();
        assert_eq!(answer["keys"], 1);
        assert_eq!(
            clip(&state, "a2")["volume_keys"],
            json!([{"source_frame": 50, "gain_db": -9, "auto": false}])
        );

        // A missing from_frame is refused.
        let op = json!({"op": "set_volume_key", "clip": "a2", "source_frame": 10, "gain_db": -1, "from_frame": 99});
        let error = op_set_volume_key(&mut state, &op).unwrap_err();
        assert_eq!(error.code, "not_found");
    }

    #[test]
    fn volume_keys_refuse_bad_arguments() {
        let mut state = duck_state();
        let op = json!({"op": "set_volume_key", "clip": "a2", "source_frame": 1.5, "gain_db": -6});
        assert_eq!(op_set_volume_key(&mut state, &op).unwrap_err().code, "invalid_op");
        let op = json!({"op": "set_volume_key", "clip": "a2", "source_frame": 100, "gain_db": -6.05});
        assert_eq!(op_set_volume_key(&mut state, &op).unwrap_err().code, "invalid_op");
        let op = json!({"op": "set_volume_key", "clip": "a2", "source_frame": 481, "gain_db": -6});
        assert_eq!(op_set_volume_key(&mut state, &op).unwrap_err().code, "invalid_op");
        let op = json!({"op": "set_volume_key", "clip": "V1x", "source_frame": 1, "gain_db": -6});
        assert_eq!(op_set_volume_key(&mut state, &op).unwrap_err().code, "not_found");
        let op = json!({"op": "set_volume_key", "clip": "a2", "source_frame": 1, "gain_db": -6, "extra": 1});
        let error = op_set_volume_key(&mut state, &op).unwrap_err();
        assert_eq!(error.code, "invalid_op");
        assert_eq!(error.message, "set_volume_key: unknown argument extra");
    }

    #[test]
    fn remove_and_clear_volume_keys() {
        let mut state = duck_state();
        op_set_volume_key(&mut state, &json!({"op": "set_volume_key", "clip": "a2", "source_frame": 10, "gain_db": -6})).unwrap();
        op_set_volume_key(&mut state, &json!({"op": "set_volume_key", "clip": "a2", "source_frame": 20, "gain_db": -6})).unwrap();

        let answer = op_remove_volume_key(&mut state, &json!({"op": "remove_volume_key", "clip": "a2", "source_frame": 10})).unwrap();
        assert_eq!(answer["keys"], 1);
        let error = op_remove_volume_key(&mut state, &json!({"op": "remove_volume_key", "clip": "a2", "source_frame": 10})).unwrap_err();
        assert_eq!(error.code, "not_found");

        // Clear one clip's keys.
        let answer = op_clear_volume_keys(&mut state, &json!({"op": "clear_volume_keys", "clip": "a2"})).unwrap();
        assert_eq!(answer["removed"], 1);
        assert!(clip(&state, "a2").get("volume_keys").is_none());
    }

    #[test]
    fn auto_duck_writes_the_envelope_and_the_record() {
        let mut state = duck_state();
        let op = json!({"op": "auto_duck", "speech": {"file:dial": [[0, 5000]]}});
        let answer = op_auto_duck(&mut state, &op).unwrap();
        assert_eq!(answer["regions"], 1);
        assert_eq!(answer["changed"], json!(["a2"]));
        assert_eq!(answer["auto_keys"], 3);
        assert_eq!(answer["skipped"], json!([]));
        assert_eq!(
            answer["params"],
            json!({"depth_db": 12, "attack_ms": 250, "release_ms": 600, "lookahead_ms": 250, "hold_ms": 500})
        );
        // 24 fps: speech 0-5000 ms -> frames 0-120; defaults put the duck at -12 dB from frame 0
        // (the pre-roll before the clip starts is cut) and back up by frame 146.
        assert_eq!(
            clip(&state, "a2")["volume_keys"],
            json!([
                {"source_frame": 0, "gain_db": -12, "auto": true},
                {"source_frame": 132, "gain_db": -12, "auto": true},
                {"source_frame": 146, "gain_db": 0, "auto": true}
            ])
        );
        assert_eq!(
            track(&state, "A2")["duck"],
            json!({"key_role": "dialogue", "depth_db": 12, "attack_ms": 250, "release_ms": 600, "lookahead_ms": 250, "hold_ms": 500})
        );
        // The dialogue clip itself is untouched.
        assert!(clip(&state, "a1").get("volume_keys").is_none());
    }

    #[test]
    fn auto_duck_keeps_manual_keys_and_the_track_record() {
        let mut state = duck_state();
        op_set_volume_key(&mut state, &json!({"op": "set_volume_key", "clip": "a2", "source_frame": 132, "gain_db": -3})).unwrap();
        let op = json!({"op": "auto_duck", "speech": {"file:dial": [[0, 5000]]}, "depth_db": 6});
        let answer = op_auto_duck(&mut state, &op).unwrap();
        let keys = clip(&state, "a2")["volume_keys"].as_array().unwrap().clone();
        // The manual key at 132 stays; the auto keys dodge its source frame.
        assert!(keys.contains(&json!({"source_frame": 132, "gain_db": -3, "auto": false})));
        assert_eq!(answer["auto_keys"], 2);
        assert_eq!(track(&state, "A2")["duck"]["depth_db"], 6);
    }

    #[test]
    fn auto_duck_refuses_bad_roles_and_missing_tracks() {
        let mut state = duck_state();
        let op = json!({"op": "auto_duck", "target_role": "dialogue", "key_role": "dialogue", "speech": {}});
        let error = op_auto_duck(&mut state, &op).unwrap_err();
        assert_eq!(error.code, "invalid_op");
        assert_eq!(error.message, "target_role and key_role must differ");

        let op = json!({"op": "auto_duck", "speech": {"file:nope": [[0, 100]]}});
        let error = op_auto_duck(&mut state, &op).unwrap_err();
        assert_eq!(error.code, "no_speech");
        assert_eq!(error.message, "speech regions of file:dial are missing");

        let op = json!({"op": "auto_duck", "speech": {}});
        // An empty speech map over an audible dialogue source is refused the same way.
        let error = op_auto_duck(&mut state, &op).unwrap_err();
        assert_eq!(error.code, "no_speech");

        // No music track at all.
        let mut state = duck_state();
        state["timelines"][0]["tracks"].as_array_mut().unwrap().retain(|entry| entry["id"] != "A2");
        let op = json!({"op": "auto_duck", "speech": {}});
        let error = op_auto_duck(&mut state, &op).unwrap_err();
        assert_eq!(error.code, "no_target");
        assert_eq!(error.message, "the cut has no music sound track");
    }

    #[test]
    fn auto_duck_locked_track_is_skipped_and_all_locked_refuses() {
        let mut state = duck_state();
        state["timelines"][0]["tracks"].as_array_mut().unwrap()[4]["locked"] = Value::from(true); // A2
        let op = json!({"op": "auto_duck", "speech": {"file:dial": [[0, 5000]]}});
        let error = op_auto_duck(&mut state, &op).unwrap_err();
        assert_eq!(error.code, "locked");
        assert_eq!(error.message, "every music sound track is locked");
    }

    #[test]
    fn clear_volume_keys_auto_only_turns_ducking_off() {
        let mut state = duck_state();
        op_auto_duck(&mut state, &json!({"op": "auto_duck", "speech": {"file:dial": [[0, 5000]]}})).unwrap();
        let answer = op_clear_volume_keys(&mut state, &json!({"op": "clear_volume_keys", "track": "A2", "auto_only": true})).unwrap();
        assert_eq!(answer["removed"], 3);
        assert!(clip(&state, "a2").get("volume_keys").is_none());
        let duck = track(&state, "A2")["duck"].clone();
        assert_eq!(duck["on"], false);
        assert_eq!(duck["depth_db"], 12); // the parameters stay
        assert!(!duck_on(&track(&state, "A2")));
        // A hand clear leaves the record alone.
        op_set_volume_key(&mut state, &json!({"op": "set_volume_key", "clip": "a2", "source_frame": 5, "gain_db": -1})).unwrap();
        op_clear_volume_keys(&mut state, &json!({"op": "clear_volume_keys", "track": "A2"})).unwrap();
        assert!(track(&state, "A2").get("duck").is_some());
    }

    #[test]
    fn duck_inputs_notice_moved_speech_and_music() {
        let before = duck_state()["timelines"][0].clone();
        let mut after = duck_state()["timelines"][0].clone();
        after["tracks"].as_array_mut().unwrap()[3]["items"].as_array_mut().unwrap()[0]["record_start_frame"] = Value::from(24);
        assert_ne!(duck_inputs(&before), duck_inputs(&after));

        let mut after = duck_state()["timelines"][0].clone();
        after["tracks"].as_array_mut().unwrap()[4]["items"].as_array_mut().unwrap()[0]["record_start_frame"] = Value::from(48);
        assert_ne!(duck_inputs(&before), duck_inputs(&after));

        // Re-keying the music changes its keys but not its inputs.
        let mut keyed = duck_state();
        op_auto_duck(&mut keyed, &json!({"op": "auto_duck", "speech": {"file:dial": [[0, 5000]]}})).unwrap();
        let keyed = keyed["timelines"][0].clone();
        assert_eq!(duck_inputs(&before), duck_inputs(&keyed));
    }

    #[test]
    fn reduck_rekeys_music_and_keeps_hand_keys() {
        let mut state = duck_state();
        op_auto_duck(&mut state, &json!({"op": "auto_duck", "speech": {"file:dial": [[0, 5000]]}})).unwrap();
        op_set_volume_key(&mut state, &json!({"op": "set_volume_key", "clip": "a2", "source_frame": 132, "gain_db": -3})).unwrap();
        // Move the dialogue: the auto keys follow the new speech region, the hand key stays.
        state["timelines"][0]["tracks"].as_array_mut().unwrap()[3]["items"].as_array_mut().unwrap()[0]["record_start_frame"] = Value::from(48);
        state["timelines"][0]["tracks"].as_array_mut().unwrap()[3]["items"].as_array_mut().unwrap()[0]["source_in_frame"] = Value::from(48);
        let speech = BTreeMap::from([("file:dial".to_string(), vec![(0, 5000)])]);
        let changed = reduck(&mut state["timelines"][0], &speech).unwrap();
        assert_eq!(changed, vec!["a2".to_string()]);
        let keys = clip(&state, "a2")["volume_keys"].as_array().unwrap().clone();
        // The hand key at 132 survives (the auto key that landed there is dropped).
        assert!(keys.contains(&json!({"source_frame": 132, "gain_db": -3, "auto": false})));
        // The dialogue now holds speech at record frames 48-120, so the duck envelope lands at
        // 42 (0 dB), 48 (-12 dB) and 146 (back up); its 132 point is taken by the hand key.
        let auto: Vec<i64> = keys.iter().filter(|key| key["auto"] == true).filter_map(|key| key["source_frame"].as_i64()).collect();
        assert_eq!(auto, vec![42, 48, 146]);
    }

    #[test]
    fn apply_ops_answers_the_op_index_of_a_refusal() {
        let state = duck_state();
        let ops = vec![
            json!({"op": "set_volume_key", "clip": "a2", "source_frame": 10, "gain_db": -6}),
            json!({"op": "set_volume_key", "clip": "nope", "source_frame": 10, "gain_db": -6}),
        ];
        let error = crate::apply_ops(&state, &ops, false).unwrap_err();
        assert_eq!(error.op_index, Some(1));
    }
}
