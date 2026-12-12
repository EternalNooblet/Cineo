//! Retime verbs: constant speed, fit-to-fill, freeze frames and speed curves (lane w6-tempo).
//!
//! Port of `dashboard/timeline/ops_pro.py` (the retime and speed-curve verbs), the speed-curve
//! mapping of `dashboard/timeline/speed_curve.py` (ported as [`crate::speed_curve`]) and the
//! music-event grid of `ops.py` (`music_event_frames`, the one `snap_speed_key` needs).
//!
//! - `set_retime {clip, speed {num, den} | percent, reverse?, sampling?}`: constant speed on a
//!   picture clip. The clip keeps the source frames it shows and its length follows (ripple on
//!   V1); `percent: 100` without reverse removes the retime.
//! - `fit_to_fill {clip, duration_frames}`: keeps the source frames and sets the exact speed
//!   that fills the new length.
//! - `freeze_frame {clip, at_frame, duration_frames}`: holds the frame under `at_frame` for N
//!   frames on V1 (the clip is cut there and the hold inserted, rippling the rest).
//! - `set_speed_curve` / `add_speed_key` / `move_speed_key` / `remove_speed_key` / `add_hold` /
//!   `snap_speed_key`: the curve verbs (the mapping is `speed_curve.rs`). Every result carries
//!   `keys` (each with the source frame it lands on) and `duration_frames`.
//!
//! [`curve_guard`] runs after every edit that has a target timeline: speed keys count from a
//! clip's first frame, so an edit that moves that frame's source (a trim of its start, a split,
//! a cut over IN-OUT) is refused; trims of the end, moves and the curve verbs themselves pass.

use num_bigint::BigInt;
use num_rational::Ratio;
use num_traits::Zero;
use serde_json::{json, Value};

use crate::speed_curve::{self, Fract, Key};
use crate::TimelineError;

const INF: i64 = 1_i64 << 40; // MAX_FRAME
const MAX_SPEED: i64 = 100; // 10 000 %
const MAX_KEY_FRAME: i64 = 1_i64 << 40;
const SAMPLINGS: [&str; 4] = ["nearest", "blend", "flow", "ai"];
/// Measured: flow beats blend and nearest on 6 of 6 real takes at 50 %.
const DEFAULT_SAMPLING: &str = "flow";

fn bad(message: impl Into<String>) -> TimelineError {
    TimelineError::new("invalid_op", &message.into())
}

/// `o._int`: a whole number in `minimum..=maximum` (the reference's default bounds are -INF..INF).
fn int_value(value: &Value, name: &str, minimum: i64, maximum: i64) -> Result<i64, TimelineError> {
    match value {
        Value::Number(number) if number.is_i64() => {
            let value = number.as_i64().unwrap_or(0);
            if (minimum..=maximum).contains(&value) {
                Ok(value)
            } else {
                Err(bad(format!("{name} must be an integer in {minimum}..{maximum}")))
            }
        }
        _ => Err(bad(format!("{name} must be an integer in {minimum}..{maximum}"))),
    }
}

fn int_arg(op: &Value, name: &str, minimum: i64, maximum: i64) -> Result<i64, TimelineError> {
    let value = op
        .get(name)
        .ok_or_else(|| bad(format!("{name}: missing argument")))?;
    int_value(value, name, minimum, maximum)
}

/// `_speed`: the speed argument as a normalised `{num, den}` (a freeze is `0/1`).
fn speed_arg(op: &Value) -> Result<(i64, i64), TimelineError> {
    let has_speed = op.get("speed").is_some();
    let has_percent = op.get("percent").is_some();
    if has_speed == has_percent {
        return Err(bad("set_retime takes speed {num, den} or percent"));
    }
    let (num, den);
    if has_percent {
        num = int_value(op.get("percent").unwrap_or(&Value::Null), "percent", 0, MAX_SPEED * 100)?;
        den = 100;
    } else {
        let speed = op.get("speed").cloned().unwrap_or(Value::Null);
        let Some(object) = speed.as_object() else {
            return Err(bad("speed must be {num, den}"));
        };
        if object.len() != 2 || !object.contains_key("num") || !object.contains_key("den") {
            return Err(bad("speed must be {num, den}"));
        }
        num = int_value(&speed["num"], "speed.num", 0, 1_000_000)?;
        den = int_value(&speed["den"], "speed.den", 1, 1_000_000)?;
    }
    if num == 0 {
        return Ok((0, 1));
    }
    if num > MAX_SPEED * den || num * 100 < den {
        return Err(bad("speed must be 1 % .. 10 000 %"));
    }
    let k = gcd_i64(num, den);
    Ok((num / k, den / k))
}

fn gcd_i64(mut a: i64, mut b: i64) -> i64 {
    a = a.abs();
    b = b.abs();
    while b != 0 {
        let rest = a % b;
        a = b;
        b = rest;
    }
    a.max(1)
}

/// `sound_follows`: true when a retimed clip's own sound plays retimed (pitch-corrected): one
/// speed of 50 .. 200 % forward. A curve, a hold, a freeze or reverse keeps it off.
fn sound_follows(item: &Value) -> bool {
    let Some(retime) = item.get("retime") else {
        return true;
    };
    let speed = retime.get("speed");
    let num = speed.and_then(|speed| speed.get("num")).and_then(Value::as_i64).unwrap_or(1);
    let den = speed.and_then(|speed| speed.get("den")).and_then(Value::as_i64).unwrap_or(1);
    !retime.get("curve").is_some()
        && retime.get("reverse").and_then(Value::as_bool) != Some(true)
        && den <= 2 * num
        && num <= 2 * den
}

/// `_set_speed`: write (or, at 100 % forward, remove) a clip's constant speed; its own sound
/// follows only at one speed of 50 .. 200 % forward.
fn set_speed(item: &mut Value, speed: (i64, i64), reverse: bool, sampling: &str) {
    let (num, den) = speed;
    if num == den && !reverse {
        item.as_object_mut().expect("item").remove("retime");
    } else {
        let reverse = if num == 0 { false } else { reverse };
        item["retime"] = json!({"speed": {"num": num, "den": den}, "reverse": reverse, "sampling": sampling});
    }
    if item.get("retime").is_some() && !sound_follows(item) {
        item["audio"] = Value::String("off".to_string());
    }
}

/// `_rec_floor`: source frames -> record frames (floor), at the clip's current speed.
fn rec_floor(frames: i64, item: &Value, rate: &Value) -> i64 {
    let eff = crate::effective_rate(item);
    let eff_num = eff.get("num").and_then(Value::as_i64).unwrap_or(1);
    let eff_den = eff.get("den").and_then(Value::as_i64).unwrap_or(1);
    let rate_num = rate.get("num").and_then(Value::as_i64).unwrap_or(1);
    let rate_den = rate.get("den").and_then(Value::as_i64).unwrap_or(1);
    (frames as i128 * eff_den as i128 * rate_num as i128 / (eff_num as i128 * rate_den as i128)) as i64
}

/// `_picture_on`: the clip is a picture clip on a video track, unlocked, moving, and no linked
/// sound holds it. Returns `(timeline_index, track_index, item_index)`.
fn picture_on(state: &Value, op: &Value) -> Result<(usize, usize, usize), TimelineError> {
    // The reference compares `item["id"] == args["clip"]` on the raw value: a non-string clip
    // matches nothing and refuses as not found.
    let clip = op.get("clip").cloned().unwrap_or(Value::Null);
    let timeline_index = crate::active_timeline_index(state, op)?;
    let timeline = &state["timelines"][timeline_index];
    let tracks = timeline["tracks"].as_array().ok_or_else(|| TimelineError::new("invalid_timeline", "tracks is missing"))?;
    // `_find` over the item tracks (video + audio kinds, in document order).
    let mut found: Option<(usize, usize)> = None;
    for (track_index, track) in tracks.iter().enumerate() {
        let kind = track.get("kind").and_then(Value::as_str).unwrap_or("");
        if kind != "video" && kind != "audio" {
            continue;
        }
        for (item_index, item) in track.get("items").and_then(Value::as_array).into_iter().flatten().enumerate() {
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
        TimelineError::new("not_found", &format!("clip {} does not exist", crate::render_value(&clip)))
    })?;
    let track = &tracks[track_index];
    let item = &track["items"][item_index];
    // The reference's messages render the argument's clip id (the item's own id is the same).
    let item_id = crate::render_value(&clip);
    if item.get("type").and_then(Value::as_str) != Some("clip") {
        return Err(bad(format!("{item_id} is a gap, not a clip")));
    }
    if track.get("kind").and_then(Value::as_str) != Some("video") {
        return Err(bad(format!("{item_id} is a sound clip; this verb is for picture clips")));
    }
    if track.get("locked").and_then(Value::as_bool) == Some(true) {
        let id = track.get("id").and_then(Value::as_str).unwrap_or("track");
        return Err(TimelineError::new("locked", &format!("track {id} is locked")));
    }
    if !crate::moving(item) {
        return Err(bad(format!("{item_id} is a still; a still has no speed")));
    }
    // A linked sound clip is not retimed.
    for sound_track in tracks {
        if sound_track.get("kind").and_then(Value::as_str) != Some("audio") {
            continue;
        }
        for sound in sound_track.get("items").and_then(Value::as_array).into_iter().flatten() {
            let linked = sound
                .get("link")
                .and_then(|link| link.get("clip"))
                .and_then(Value::as_str);
            if linked == clip.as_str() {
                let id = sound_track.get("id").and_then(Value::as_str).unwrap_or("?");
                return Err(TimelineError::new(
                    "linked",
                    &format!("{item_id} has its sound linked on {id} (sound is not retimed yet)"),
                ));
            }
        }
    }
    Ok((timeline_index, track_index, item_index))
}

/// The reference's `validate_state` refuses a retime on a nested cut; the verbs refuse it too
/// (the mutation is discarded with the op).
fn refuse_cut_retime(timeline_index: usize, track_index: usize, item_index: usize) -> TimelineError {
    TimelineError::new(
        "invalid_timeline",
        &format!(
            "state.timelines[{timeline_index}].tracks[{track_index}].items[{item_index}]: a nested cut keeps its own speed and sound (no retime, audio off)"
        ),
    )
}

fn item_is_cut(state: &Value, timeline_index: usize, track_index: usize, item_index: usize) -> bool {
    state["timelines"][timeline_index]["tracks"][track_index]["items"][item_index]
        .get("source")
        .and_then(|source| source.get("kind"))
        .and_then(Value::as_str)
        == Some("cut")
}

// --- set_retime / fit_to_fill / freeze_frame ---------------------------------------------------

/// `op_set_retime`: constant speed on a picture clip; the clip keeps the source frames it
/// shows and its length follows.
pub fn op_set_retime(state: &mut Value, op: &Value) -> Result<Value, TimelineError> {
    crate::check_args(op, &["clip"], &["speed", "percent", "reverse", "sampling"])?;
    let (timeline_index, track_index, item_index) = picture_on(state, op)?;
    let rate = state["timelines"][timeline_index]["rate"].clone();
    let item_path = (timeline_index, track_index, item_index);
    let old = state["timelines"][item_path.0]["tracks"][item_path.1]["items"][item_path.2]
        .get("retime")
        .cloned()
        .unwrap_or(Value::Null);
    let old_object = old.as_object();
    let reverse = match op.get("reverse") {
        Some(value) => match value {
            Value::Bool(flag) => *flag,
            _ => return Err(bad("reverse must be true or false")),
        },
        None => old_object
            .and_then(|old| old.get("reverse"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
    };
    let sampling = match op.get("sampling") {
        Some(value) => value.as_str().map(ToString::to_string).unwrap_or_default(),
        None => old_object
            .and_then(|old| old.get("sampling"))
            .and_then(Value::as_str)
            .unwrap_or(DEFAULT_SAMPLING)
            .to_string(),
    };
    if !SAMPLINGS.contains(&sampling.as_str()) {
        return Err(bad(format!("sampling must be {}", SAMPLINGS.join(" | "))));
    }
    let has_curve = old_object.and_then(|old| old.get("curve")).is_some();
    if has_curve && op.get("speed").is_none() && op.get("percent").is_none() {
        // Reverse / sampling on a clip with a speed curve: the curve stays, the source range too.
        state["timelines"][item_path.0]["tracks"][item_path.1]["items"][item_path.2]["retime"]["reverse"] = json!(reverse);
        state["timelines"][item_path.0]["tracks"][item_path.1]["items"][item_path.2]["retime"]["sampling"] = json!(sampling);
        let item = &state["timelines"][item_path.0]["tracks"][item_path.1]["items"][item_path.2];
        let speed = old_object.and_then(|old| old.get("speed")).cloned().unwrap_or(Value::Null);
        return Ok(json!({
            "op": "set_retime",
            "duration_frames": item.get("duration_frames").cloned().unwrap_or(Value::Null),
            "speed": speed,
            "reverse": crate::reversed_clip(item),
        }));
    }
    let speed = if op.get("speed").is_some() || op.get("percent").is_some() {
        speed_arg(op)?
    } else {
        let speed = old_object
            .and_then(|old| old.get("speed"))
            .cloned()
            .unwrap_or_else(|| json!({"num": 1, "den": 1}));
        (
            speed.get("num").and_then(Value::as_i64).unwrap_or(1),
            speed.get("den").and_then(Value::as_i64).unwrap_or(1),
        )
    };
    if speed.0 == 0 {
        return Err(bad("a freeze is freeze_frame"));
    }
    if crate::frozen(&state["timelines"][item_path.0]["tracks"][item_path.1]["items"][item_path.2]) {
        let id = state["timelines"][item_path.0]["tracks"][item_path.1]["items"][item_path.2]
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("?");
        return Err(bad(format!("{id} is a freeze frame; trim changes its length")));
    }
    let shown = crate::clip_source_frames(&state["timelines"][item_path.0]["tracks"][item_path.1]["items"][item_path.2], &rate);
    set_speed(
        &mut state["timelines"][item_path.0]["tracks"][item_path.1]["items"][item_path.2],
        speed,
        reverse,
        &sampling,
    );
    let duration = {
        let item = &mut state["timelines"][item_path.0]["tracks"][item_path.1]["items"][item_path.2];
        let duration = rec_floor(shown, item, &rate).max(1);
        item["duration_frames"] = json!(duration);
        duration
    };
    if item_is_cut(state, item_path.0, item_path.1, item_path.2)
        && state["timelines"][item_path.0]["tracks"][item_path.1]["items"][item_path.2].get("retime").is_some()
    {
        return Err(refuse_cut_retime(item_path.0, item_path.1, item_path.2));
    }
    if crate::free_track(&state["timelines"][item_path.0]["tracks"][item_path.1]) {
        crate::sort_overlay(&mut state["timelines"][item_path.0]["tracks"][item_path.1]);
    }
    let reverse = crate::reversed_clip(&state["timelines"][item_path.0]["tracks"][item_path.1]["items"][item_path.2]);
    Ok(json!({
        "op": "set_retime",
        "duration_frames": duration,
        "speed": {"num": speed.0, "den": speed.1},
        "reverse": reverse,
    }))
}

/// `op_fit_to_fill`: keep the source frames, set the exact speed that fills the new length.
pub fn op_fit_to_fill(state: &mut Value, op: &Value) -> Result<Value, TimelineError> {
    crate::check_args(op, &["clip", "duration_frames"], &["sampling"])?;
    let (timeline_index, track_index, item_index) = picture_on(state, op)?;
    let rate = state["timelines"][timeline_index]["rate"].clone();
    let item_path = (timeline_index, track_index, item_index);
    if crate::frozen(&state["timelines"][item_path.0]["tracks"][item_path.1]["items"][item_path.2]) {
        let id = state["timelines"][item_path.0]["tracks"][item_path.1]["items"][item_path.2]
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("?");
        return Err(bad(format!("{id} is a freeze frame; trim changes its length")));
    }
    let duration = int_arg(op, "duration_frames", 1, INF)?;
    let shown = crate::clip_source_frames(&state["timelines"][item_path.0]["tracks"][item_path.1]["items"][item_path.2], &rate);
    let source = state["timelines"][item_path.0]["tracks"][item_path.1]["items"][item_path.2]
        .get("source_rate")
        .cloned()
        .unwrap_or_else(|| rate.clone());
    let source_num = source.get("num").and_then(Value::as_i64).unwrap_or(1);
    let source_den = source.get("den").and_then(Value::as_i64).unwrap_or(1);
    let rate_num = rate.get("num").and_then(Value::as_i64).unwrap_or(1);
    let rate_den = rate.get("den").and_then(Value::as_i64).unwrap_or(1);
    // speed * source_rate / rate * duration = shown  ->  speed = shown * rate / (duration * source_rate)
    let num = shown as i128 * rate_num as i128 * source_den as i128;
    let den = duration as i128 * rate_den as i128 * source_num as i128;
    let k = gcd_i64(num as i64, den as i64); // the reference's gcd on exact ints; fits i64 for real media
    let speed = (num as i64 / k, den as i64 / k);
    if speed.0 > MAX_SPEED * speed.1 || speed.0 * 100 < speed.1 {
        return Err(bad("fit to fill needs 1 % .. 10 000 %"));
    }
    let sampling = match op.get("sampling") {
        Some(value) => value.as_str().map(ToString::to_string).unwrap_or_default(),
        None => state["timelines"][item_path.0]["tracks"][item_path.1]["items"][item_path.2]
            .get("retime")
            .and_then(|retime| retime.get("sampling"))
            .and_then(Value::as_str)
            .unwrap_or(DEFAULT_SAMPLING)
            .to_string(),
    };
    if !SAMPLINGS.contains(&sampling.as_str()) {
        return Err(bad(format!("sampling must be {}", SAMPLINGS.join(" | "))));
    }
    let reverse = crate::reversed_clip(&state["timelines"][item_path.0]["tracks"][item_path.1]["items"][item_path.2]);
    set_speed(
        &mut state["timelines"][item_path.0]["tracks"][item_path.1]["items"][item_path.2],
        speed,
        reverse,
        &sampling,
    );
    state["timelines"][item_path.0]["tracks"][item_path.1]["items"][item_path.2]["duration_frames"] = json!(duration);
    if item_is_cut(state, item_path.0, item_path.1, item_path.2)
        && state["timelines"][item_path.0]["tracks"][item_path.1]["items"][item_path.2].get("retime").is_some()
    {
        return Err(refuse_cut_retime(item_path.0, item_path.1, item_path.2));
    }
    Ok(json!({"op": "fit_to_fill", "speed": {"num": speed.0, "den": speed.1}}))
}

/// `op_freeze_frame`: hold the frame under `at_frame` for N frames on V1 (the clip is cut
/// there and the hold inserted, rippling the rest).
pub fn op_freeze_frame(state: &mut Value, op: &Value) -> Result<Value, TimelineError> {
    crate::check_args(op, &["clip", "at_frame", "duration_frames"], &[])?;
    let (timeline_index, track_index, index) = picture_on(state, op)?;
    let track = &state["timelines"][timeline_index]["tracks"][track_index];
    if track.get("role").and_then(Value::as_str) != Some("storyline") {
        return Err(bad("freeze_frame holds a frame on the storyline (V1)"));
    }
    let rate = state["timelines"][timeline_index]["rate"].clone();
    let duration = int_arg(op, "duration_frames", 1, INF)?;
    let track_starts = crate::starts(track);
    let start = track_starts.get(index).copied().unwrap_or(0);
    let item = &track["items"][index];
    let item_duration = item.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
    let at = int_arg(op, "at_frame", start, start + item_duration - 1)?;
    let offset = at - start;
    // The source frame on screen at `at`: the frame index a clip shows `offset` frames in.
    let frame = if crate::frozen(item) {
        item.get("source_in_frame").and_then(Value::as_i64).unwrap_or(0)
    } else if item
        .get("retime")
        .and_then(|retime| retime.get("curve"))
        .is_some()
    {
        speed_curve::source_map(item, &rate, offset, Some(1))
            .first()
            .copied()
            .unwrap_or(0)
    } else {
        let eff = crate::effective_rate(item);
        let eff_num = eff.get("num").and_then(Value::as_i64).unwrap_or(1);
        let eff_den = eff.get("den").and_then(Value::as_i64).unwrap_or(1);
        let rate_num = rate.get("num").and_then(Value::as_i64).unwrap_or(1);
        let rate_den = rate.get("den").and_then(Value::as_i64).unwrap_or(1);
        let step = offset as i128 * eff_num as i128 * rate_den as i128 / (eff_den as i128 * rate_num as i128);
        let source_in = item.get("source_in_frame").and_then(Value::as_i64).unwrap_or(0);
        let last = source_in + crate::clip_source_frames(item, &rate) - 1;
        if crate::reversed_clip(item) {
            last - step as i64
        } else {
            source_in + step as i64
        }
    };
    let mut reserved: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut insert_at = index;
    let mut created: Vec<String> = Vec::new();
    if offset > 0 {
        // Blade the clip at `at` (the track leaves the document while the blade runs).
        let right_id = {
            let track = &state["timelines"][timeline_index]["tracks"][track_index];
            let prefix = crate::split_prefix(&track["items"][index], track);
            crate::new_id_reserved(state, prefix, &reserved)
        };
        reserved.insert(right_id.clone());
        let mut track = state["timelines"][timeline_index]["tracks"]
            .as_array_mut()
            .expect("tracks")
            .remove(track_index);
        crate::split_item(state, timeline_index, &rate, &mut track, index, at, &mut reserved, right_id.clone())?;
        state["timelines"][timeline_index]["tracks"]
            .as_array_mut()
            .expect("tracks")
            .insert(track_index, track);
        created.push(right_id);
        insert_at = index + 1;
    }
    // The hold copies the (left) clip and freezes the frame under `at`.
    let mut hold = state["timelines"][timeline_index]["tracks"][track_index]["items"][index].clone();
    let hold_id = crate::new_id_reserved(state, "c", &reserved);
    reserved.insert(hold_id.clone());
    hold["id"] = json!(hold_id);
    hold["duration_frames"] = json!(duration);
    hold["source_in_frame"] = json!(frame);
    hold["audio"] = json!("off");
    hold["retime"] = json!({"speed": {"num": 0, "den": 1}, "reverse": false, "sampling": "nearest"});
    hold["anchors"] = json!({"in": null, "out": null});
    // A nested cut keeps its own speed and sound: the hold's retime refuses (the reference's
    // validate_state refuses the same).
    if hold.get("source").and_then(|source| source.get("kind")).and_then(Value::as_str) == Some("cut") {
        return Err(refuse_cut_retime(timeline_index, track_index, insert_at));
    }
    state["timelines"][timeline_index]["tracks"][track_index]
        .get_mut("items")
        .and_then(Value::as_array_mut)
        .expect("items")
        .insert(insert_at, hold);
    created.insert(0, hold_id);
    Ok(json!({"op": "freeze_frame", "created": created, "source_frame": frame}))
}

// --- speed curves -----------------------------------------------------------------------------

/// `_curve_item`: a picture clip that is not a freeze (a freeze has no speed curve).
fn curve_item(state: &Value, op: &Value) -> Result<(usize, usize, usize), TimelineError> {
    let located = picture_on(state, op)?;
    let (timeline_index, track_index, item_index) = located;
    let item = &state["timelines"][timeline_index]["tracks"][track_index]["items"][item_index];
    if crate::frozen(item) {
        let id = item.get("id").and_then(Value::as_str).unwrap_or("?");
        return Err(bad(format!("{id} is a freeze frame; a freeze has no speed curve")));
    }
    Ok(located)
}

/// `_current_keys`: the clip's curve, or its constant speed as one key (whole percent).
fn current_keys(item: &Value) -> Result<Vec<Key>, TimelineError> {
    if let Some(keys) = speed_curve::keys_of(item) {
        return Ok(keys);
    }
    let speed = item
        .get("retime")
        .and_then(|retime| retime.get("speed"))
        .cloned()
        .unwrap_or_else(|| json!({"num": 1, "den": 1}));
    let num = speed.get("num").and_then(Value::as_i64).unwrap_or(1);
    let den = speed.get("den").and_then(Value::as_i64).unwrap_or(1);
    if (num * 100) % den != 0 {
        let id = item.get("id").and_then(Value::as_str).unwrap_or("?");
        return Err(bad(format!("{id} runs at {num}/{den}, not a whole percent")));
    }
    Ok(vec![Key {
        frame: 0,
        percent: Ratio::from_integer(BigInt::from(num * 100 / den)),
        ease: "linear".to_string(),
    }])
}

/// `_ease`: the ease name must be one of the curve's.
fn ease_of(value: &Value) -> Result<String, TimelineError> {
    let value = value.as_str().unwrap_or("");
    if !speed_curve::EASES.contains(&value) {
        return Err(bad(format!("ease must be {}", speed_curve::EASES.join(" | "))));
    }
    Ok(value.to_string())
}

/// `_key_args`: a list of 1..200 `{frame, percent, ease?}` keys.
fn key_args(raw: &Value, name: &str) -> Result<Vec<Key>, TimelineError> {
    let Some(array) = raw.as_array() else {
        return Err(bad(format!("{name} must be a list of 1..200 keys")));
    };
    if array.is_empty() || array.len() > 200 {
        return Err(bad(format!("{name} must be a list of 1..200 keys")));
    }
    let mut out = Vec::new();
    for (index, key) in array.iter().enumerate() {
        let Some(object) = key.as_object() else {
            return Err(bad(format!("{name}[{index}] must be {{frame, percent, ease?}}")));
        };
        let allowed = ["frame", "percent", "ease"];
        if !object.contains_key("frame") || !object.contains_key("percent") || object.len() > 3 {
            return Err(bad(format!("{name}[{index}] must be {{frame, percent, ease?}}")));
        }
        if !object.keys().all(|key| allowed.contains(&key.as_str())) {
            return Err(bad(format!("{name}[{index}] must be {{frame, percent, ease?}}")));
        }
        let frame = int_value(&key["frame"], &format!("{name}[{index}].frame"), 0, INF)?;
        let percent = int_value(&key["percent"], &format!("{name}[{index}].percent"), 0, 10_000)?;
        let ease = match key.get("ease") {
            Some(value) => ease_of(value)?,
            None => "linear".to_string(),
        };
        out.push(Key {
            frame,
            percent: Ratio::from_integer(BigInt::from(percent)),
            ease,
        });
    }
    Ok(out)
}

/// `_apply_curve`: write `keys` on the clip keeping its source range; the length follows.
fn apply_curve(
    state: &mut Value,
    timeline_index: usize,
    track_index: usize,
    item_index: usize,
    keys: Vec<Key>,
    sampling: Option<&str>,
    verb: &str,
) -> Result<Value, TimelineError> {
    let rate = state["timelines"][timeline_index]["rate"].clone();
    let item = &state["timelines"][timeline_index]["tracks"][track_index]["items"][item_index];
    let shown = crate::clip_source_frames(item, &rate);
    let reverse = crate::reversed_clip(item);
    let sampling = match sampling {
        Some(value) => value.to_string(),
        None => item
            .get("retime")
            .and_then(|retime| retime.get("sampling"))
            .and_then(Value::as_str)
            .unwrap_or(DEFAULT_SAMPLING)
            .to_string(),
    };
    if !SAMPLINGS.contains(&sampling.as_str()) {
        return Err(bad(format!("sampling must be {}", SAMPLINGS.join(" | "))));
    }
    let mut keys = keys;
    keys.sort_by_key(|key| key.frame);
    let uniform = keys.windows(2).all(|pair| pair[0].percent == pair[1].percent);
    if (verb == "set_speed_curve" || verb == "remove_speed_key") && uniform && keys.first().is_some_and(|key| key.frame == 0)
    {
        keys.truncate(1); // one speed throughout: no curve
    }
    if keys.len() == 1 {
        if keys[0].frame != 0 {
            return Err(bad("a single key sits on frame 0"));
        }
        if keys[0].percent.is_zero() {
            return Err(bad("a whole-clip hold is freeze_frame"));
        }
        let percent = fraction_to_i64(&keys[0].percent);
        let k = gcd_i64(percent, 100);
        set_speed(
            &mut state["timelines"][timeline_index]["tracks"][track_index]["items"][item_index],
            (percent / k, 100 / k),
            reverse,
            &sampling,
        );
        let item = &mut state["timelines"][timeline_index]["tracks"][track_index]["items"][item_index];
        let duration = rec_floor(shown, item, &rate).max(1);
        item["duration_frames"] = json!(duration);
    } else {
        let keys_value: Vec<Value> = keys
            .iter()
            .map(|key| {
                json!({
                    "frame": key.frame,
                    "percent": fraction_to_i64(&key.percent),
                    "ease": key.ease,
                })
            })
            .collect();
        if let Some(why) = speed_curve::check_keys(&json!(keys_value), "keys") {
            return Err(TimelineError::new("invalid_op", &why));
        }
        let source_rate = state["timelines"][timeline_index]["tracks"][track_index]["items"][item_index]
            .get("source_rate")
            .cloned()
            .unwrap_or_else(|| rate.clone());
        let q = speed_curve::q_of(&source_rate, &rate);
        let duration = speed_curve::duration_for(&keys, &q, shown).expect("a checked curve ends moving");
        let item = &mut state["timelines"][timeline_index]["tracks"][track_index]["items"][item_index];
        item["retime"] = json!({
            "speed": {"num": 1, "den": 1},
            "reverse": reverse,
            "sampling": sampling,
            "curve": keys_value,
        });
        item["audio"] = json!("off");
        item["duration_frames"] = json!(duration);
        if keys.last().is_some_and(|key| key.frame >= duration) {
            let last = keys.last().map(|key| key.frame).unwrap_or(0);
            return Err(TimelineError::new(
                "speed_curve",
                &format!("the key at frame {last} would lie past the clip's end ({duration} frames at these speeds)"),
            ));
        }
    }
    if crate::free_track(&state["timelines"][timeline_index]["tracks"][track_index]) {
        crate::sort_overlay(&mut state["timelines"][timeline_index]["tracks"][track_index]);
    }
    let item = &state["timelines"][timeline_index]["tracks"][track_index]["items"][item_index];
    if item_is_cut(state, timeline_index, track_index, item_index) && item.get("retime").is_some() {
        return Err(refuse_cut_retime(timeline_index, track_index, item_index));
    }
    let rate = state["timelines"][timeline_index]["rate"].clone();
    let keys = speed_curve::key_rows(item, &rate);
    let clip = item.get("id").cloned().unwrap_or(Value::Null);
    let duration = item.get("duration_frames").cloned().unwrap_or(Value::Null);
    Ok(json!({"op": verb, "clip": clip, "duration_frames": duration, "keys": keys}))
}

/// Python `int()` on a Fraction: truncate toward zero.
fn frac_to_int(value: &Fract) -> i64 {
    let truncated = value.to_integer(); // BigInt, toward zero
    i64::try_from(truncated).unwrap_or(0)
}

/// The whole-percent value of a key's percent (percents are whole by construction).
fn fraction_to_i64(value: &Fract) -> i64 {
    frac_to_int(value)
}

/// `_key_index`: the index of the key at `frame`.
fn key_index(keys: &[Key], frame_value: &Value) -> Result<usize, TimelineError> {
    let frame = int_value(frame_value, "frame", 0, INF)?;
    for (index, key) in keys.iter().enumerate() {
        if key.frame == frame {
            return Ok(index);
        }
    }
    let frames: Vec<String> = keys.iter().map(|key| key.frame.to_string()).collect();
    Err(TimelineError::new(
        "not_found",
        &format!("no speed key at frame {frame} (keys at {})", frames.join(", ")),
    ))
}

/// `op_set_speed_curve`: the whole curve; one key is a constant speed, one key at 100 % removes
/// the retime.
pub fn op_set_speed_curve(state: &mut Value, op: &Value) -> Result<Value, TimelineError> {
    crate::check_args(op, &["clip", "keys"], &["sampling"])?;
    let (timeline_index, track_index, item_index) = curve_item(state, op)?;
    let keys = key_args(op.get("keys").unwrap_or(&Value::Null), "keys")?;
    let sampling = op.get("sampling").and_then(Value::as_str);
    apply_curve(state, timeline_index, track_index, item_index, keys, sampling, "set_speed_curve")
}

/// `op_add_speed_key`: a key at `frame` (percent defaults to the curve's speed there).
pub fn op_add_speed_key(state: &mut Value, op: &Value) -> Result<Value, TimelineError> {
    crate::check_args(op, &["clip", "frame"], &["percent", "ease"])?;
    let (timeline_index, track_index, item_index) = curve_item(state, op)?;
    let item = state["timelines"][timeline_index]["tracks"][track_index]["items"][item_index].clone();
    let mut keys = current_keys(&item)?;
    let duration = item.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
    let frame = int_arg(op, "frame", 1, duration - 1)?;
    if keys.iter().any(|key| key.frame == frame) {
        return Err(TimelineError::new(
            "exists",
            &format!("a speed key already sits at frame {frame}; move_speed_key changes it"),
        ));
    }
    let here = speed_curve::speed_at(&keys, Ratio::from_integer(BigInt::from(frame)));
    let percent = match op.get("percent") {
        Some(value) => int_value(value, "percent", 0, 10_000)?,
        None => fraction_to_i64(&(here.clone() + Ratio::from_integer(BigInt::from(1)) / Ratio::from_integer(BigInt::from(2)))),
    };
    let before = keys
        .iter()
        .filter(|key| key.frame < frame)
        .max_by_key(|key| key.frame)
        .ok_or_else(|| bad("a key sits before the new one"))?;
    let ease = match op.get("ease") {
        Some(value) => ease_of(value)?,
        None => before.ease.clone(),
    };
    keys.push(Key {
        frame,
        percent: Ratio::from_integer(BigInt::from(percent)),
        ease,
    });
    apply_curve(state, timeline_index, track_index, item_index, keys, None, "add_speed_key")
}

/// `op_move_speed_key`: move a key's frame, or change its percent or ease.
pub fn op_move_speed_key(state: &mut Value, op: &Value) -> Result<Value, TimelineError> {
    crate::check_args(op, &["clip", "frame"], &["to_frame", "percent", "ease"])?;
    let touches = ["to_frame", "percent", "ease"].iter().any(|key| op.get(*key).is_some());
    if !touches {
        return Err(bad("move_speed_key names to_frame, percent or ease"));
    }
    let (timeline_index, track_index, item_index) = curve_item(state, op)?;
    let item = state["timelines"][timeline_index]["tracks"][track_index]["items"][item_index].clone();
    let mut keys = current_keys(&item)?;
    let index = key_index(&keys, op.get("frame").unwrap_or(&Value::Null))?;
    if let Some(value) = op.get("to_frame") {
        let to = int_value(value, "to_frame", 0, INF)?;
        if index == 0 && to != 0 {
            return Err(bad("the first key stays on the clip's first frame"));
        }
        let low = if index > 0 { keys[index - 1].frame + 1 } else { 0 };
        let high = if index + 1 < keys.len() {
            keys[index + 1].frame - 1
        } else {
            MAX_KEY_FRAME
        };
        if to < low || to > high {
            return Err(TimelineError::new(
                "out_of_range",
                &format!("the key can move between frames {low} and {high} (its neighbours)"),
            ));
        }
        keys[index].frame = to;
    }
    if let Some(value) = op.get("percent") {
        keys[index].percent = Ratio::from_integer(BigInt::from(int_value(value, "percent", 0, 10_000)?));
    }
    if let Some(value) = op.get("ease") {
        keys[index].ease = ease_of(value)?;
    }
    apply_curve(state, timeline_index, track_index, item_index, keys, None, "move_speed_key")
}

/// `op_remove_speed_key`: drop the key at `frame` (the first key stays).
pub fn op_remove_speed_key(state: &mut Value, op: &Value) -> Result<Value, TimelineError> {
    crate::check_args(op, &["clip", "frame"], &[])?;
    let (timeline_index, track_index, item_index) = curve_item(state, op)?;
    let item = state["timelines"][timeline_index]["tracks"][track_index]["items"][item_index].clone();
    let mut keys = current_keys(&item)?;
    let index = key_index(&keys, op.get("frame").unwrap_or(&Value::Null))?;
    if index == 0 {
        return Err(bad("the first key stays (set its speed instead)"));
    }
    keys.remove(index);
    apply_curve(state, timeline_index, track_index, item_index, keys, None, "remove_speed_key")
}

/// `op_add_hold`: the picture stops on the frame under `frame` for N frames (a key pair at
/// 0 %), then goes on at the speed it had.
pub fn op_add_hold(state: &mut Value, op: &Value) -> Result<Value, TimelineError> {
    crate::check_args(op, &["clip", "frame", "duration_frames"], &[])?;
    let (timeline_index, track_index, item_index) = curve_item(state, op)?;
    let item = state["timelines"][timeline_index]["tracks"][track_index]["items"][item_index].clone();
    let keys = current_keys(&item)?;
    let duration = item.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
    let frame = int_arg(op, "frame", 0, duration - 1)?;
    let length = int_arg(op, "duration_frames", 1, 100_000)?;
    let here = speed_curve::speed_at(&keys, Ratio::from_integer(BigInt::from(frame)));
    let after = fraction_to_i64(&(here + Ratio::from_integer(BigInt::from(1)) / Ratio::from_integer(BigInt::from(2))));
    let segment = keys
        .iter()
        .filter(|key| key.frame <= frame)
        .max_by_key(|key| key.frame)
        .ok_or_else(|| bad("a key sits at or before the hold"))?;
    if after == 0 {
        return Err(TimelineError::new(
            "exists",
            &format!("the clip already holds at frame {frame}"),
        ));
    }
    let mut out: Vec<Key> = keys.iter().filter(|key| key.frame < frame).cloned().collect();
    out.push(Key {
        frame,
        percent: Ratio::from_integer(BigInt::from(0)),
        ease: "linear".to_string(),
    });
    out.push(Key {
        frame: frame + length,
        percent: Ratio::from_integer(BigInt::from(after)),
        ease: segment.ease.clone(),
    });
    out.extend(
        keys.iter()
            .filter(|key| key.frame > frame)
            .map(|key| Key {
                frame: key.frame + length,
                percent: key.percent.clone(),
                ease: key.ease.clone(),
            }),
    );
    apply_curve(state, timeline_index, track_index, item_index, out, None, "add_hold")
}

/// `op_snap_speed_key`: move the key onto the nearest event of the cut's song (the same grid
/// as `fit_to_beats`).
pub fn op_snap_speed_key(state: &mut Value, op: &Value) -> Result<Value, TimelineError> {
    crate::check_args(op, &["clip", "frame", "grid", "map"], &["every"])?;
    let grid = op.get("grid").and_then(Value::as_str).unwrap_or("");
    if !["beat", "downbeat", "section"].contains(&grid) {
        return Err(bad("grid must be beat, downbeat or section"));
    }
    let (timeline_index, track_index, index) = curve_item(state, op)?;
    let item = state["timelines"][timeline_index]["tracks"][track_index]["items"][index].clone();
    let mut keys = current_keys(&item)?;
    let k = key_index(&keys, op.get("frame").unwrap_or(&Value::Null))?;
    if k == 0 {
        return Err(bad("the first key stays on the clip's first frame"));
    }
    let track = &state["timelines"][timeline_index]["tracks"][track_index];
    let track_starts = crate::starts(track);
    let start = track_starts.get(index).copied().unwrap_or(0);
    let duration = item.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
    let every = match op.get("every") {
        Some(value) => int_value(value, "every", 1, 1024)?,
        None => 1,
    };
    let low = start + keys[k - 1].frame + 1;
    let high = start + if k + 1 < keys.len() { keys[k + 1].frame - 1 } else { duration - 1 };
    let events = music_event_frames(state, timeline_index, op.get("map").unwrap_or(&Value::Null), grid)?;
    let events: Vec<_> = events
        .into_iter()
        .filter(|event| event.index % every == 0 && low <= event.frame && event.frame <= high)
        .collect();
    if events.is_empty() {
        return Err(TimelineError::new(
            "no_beat",
            &format!("no {grid} between the key's neighbours (frames {low}..{high})"),
        ));
    }
    let here = start + keys[k].frame;
    let mut best = &events[0];
    for event in &events[1..] {
        if (event.frame - here).abs() < (best.frame - here).abs() || ((event.frame - here).abs() == (best.frame - here).abs() && event.frame < best.frame) {
            best = event;
        }
    }
    keys[k].frame = best.frame - start;
    let mut out = apply_curve(state, timeline_index, track_index, index, keys, None, "snap_speed_key")?;
    out["beat"] = json!({
        "kind": grid,
        "index": best.index,
        "frame": best.frame,
        "residual_ppm": best.residual_ppm,
    });
    Ok(out)
}

// --- music events (the one `snap_speed_key` needs) -------------------------------------------

/// One map event: its row index, the record frame it lands on, and the sub-frame residual (ppm).
#[derive(Clone, Copy)]
struct MusicEvent {
    index: i64,
    frame: i64,
    residual_ppm: i64,
}

/// `_decimal`: an exact rational `(p, q)` from a JSON number's shortest decimal form.
fn decimal_of(value: &Value, name: &str) -> Result<(i128, i128), TimelineError> {
    match value {
        Value::Number(number) if number.is_i64() => Ok((number.as_i64().unwrap_or(0) as i128, 1)),
        Value::Number(number) => {
            let float = number.as_f64().ok_or_else(|| bad(format!("{name} must be a number")))?;
            if !float.is_finite() {
                return Err(bad(format!("{name} must be finite")));
            }
            // Rust's Display is the shortest round-trip form in fixed notation; Python's repr
            // switches to scientific notation for huge/tiny values, but the parsed (p, q) is the
            // same either way.
            let text = format!("{float}");
            let (sign, text) = match text.strip_prefix('-') {
                Some(rest) => (-1_i128, rest),
                None => (1_i128, text.as_str()),
            };
            let (whole, fraction) = match text.split_once('.') {
                Some((whole, fraction)) => (whole.to_string(), fraction.to_string()),
                None => (text.to_string(), String::new()),
            };
            let digits = format!("{whole}{fraction}");
            let p = digits
                .parse::<i128>()
                .map_err(|_| bad(format!("{name} must be finite")))?
                * sign;
            let q = 10_i128.pow(fraction.len() as u32);
            Ok((p, q))
        }
        _ => Err(bad(format!("{name} must be a number"))),
    }
}

/// `song_of`: the song the cut's beats come from (the legacy M1 lane when it holds one, else
/// the song clip of the music track).
fn song_of(state: &Value, timeline_index: usize, music_map: &Value) -> Option<Value> {
    let timeline = &state["timelines"][timeline_index];
    let tracks = timeline["tracks"].as_array()?;
    if let Some(lane) = tracks.iter().find(|track| track.get("kind").and_then(Value::as_str) == Some("music")) {
        if let Some(music) = lane.get("music").filter(|music| !music.is_null()) {
            return Some(music.clone());
        }
    }
    // `_song_items`: (track, item) of every sound clip of a music-role track that is a song file.
    let songs: Vec<&Value> = tracks
        .iter()
        .filter(|track| {
            track.get("kind").and_then(Value::as_str) == Some("audio")
                && track.get("role").and_then(Value::as_str) == Some("music")
        })
        .flat_map(|track| track.get("items").and_then(Value::as_array).into_iter().flatten())
        .filter(|item| {
            item.get("source").and_then(|source| source.get("kind")).and_then(Value::as_str) == Some("media")
                && item
                    .get("source")
                    .and_then(|source| source.get("ref"))
                    .and_then(Value::as_str)
                    .is_some_and(|reference| {
                        reference.strip_prefix("file:").is_some_and(|sha| sha.len() == 64 && sha.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
                    })
        })
        .collect();
    if songs.is_empty() {
        return None;
    }
    let wanted_map = music_map.get("map_id").and_then(Value::as_str);
    let wanted_sha = music_map.get("track_sha256").and_then(Value::as_str);
    let ref_sha = |item: &&Value| -> Option<String> {
        item.get("source")
            .and_then(|source| source.get("ref"))
            .and_then(Value::as_str)
            .map(|reference| reference[5..].to_string())
    };
    let pick = songs
        .iter()
        .find(|item| {
            item.get("map_id")
                .and_then(Value::as_str)
                .is_some_and(|map| wanted_map.is_some_and(|wanted| map == wanted))
        })
        .or_else(|| {
            songs.iter().find(|item| {
                item.get("map_id").is_none() && ref_sha(item).is_some_and(|sha| wanted_sha.is_some_and(|wanted| sha == wanted))
            })
        })
        .or_else(|| {
            songs
                .iter()
                .find(|item| ref_sha(item).is_some_and(|sha| wanted_sha.is_some_and(|wanted| sha == wanted)))
        })
        .or_else(|| songs.first())?;
    let track_sha = ref_sha(&pick).unwrap_or_default();
    let record_start = pick.get("record_start_frame").and_then(Value::as_i64).unwrap_or(0);
    let source_in = pick.get("source_in_frame").and_then(Value::as_i64).unwrap_or(0);
    let duration = pick.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
    Some(json!({
        "track_sha256": track_sha,
        "map_id": pick.get("map_id").cloned().unwrap_or(Value::Null),
        "record_start_frame": record_start,
        "source_in_frame": source_in,
        "duration_frames": duration,
    }))
}

/// `music_event_frames`: the map's events of one kind as record frames (nearest frame + sub-frame
/// residual ppm). A tempo fix re-pins the placed song's map_id in the same call.
fn music_event_frames(state: &mut Value, timeline_index: usize, music_map: &Value, grid: &str) -> Result<Vec<MusicEvent>, TimelineError> {
    let mut music = song_of(state, timeline_index, music_map).ok_or_else(|| {
        TimelineError::new("no_music_lane", "no music is placed on the timeline")
    })?;
    let track_sha = music.get("track_sha256").and_then(Value::as_str).unwrap_or("").to_string();
    if music_map.get("track_sha256").and_then(Value::as_str) != Some(track_sha.as_str()) {
        return Err(TimelineError::new("music_map_mismatch", "Song map changed"));
    }
    let pinned = music.get("map_id").and_then(Value::as_str).map(ToString::to_string);
    if let Some(pinned) = pinned {
        if music_map.get("map_id").and_then(Value::as_str) != Some(pinned.as_str()) {
            let new_map = music_map.get("map_id").and_then(Value::as_str).unwrap_or("");
            if new_map.len() != 64 || !new_map.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) {
                return Err(TimelineError::new("music_map_mismatch", "Song map changed"));
            }
            let new_map = new_map.to_string();
            // Re-pin the placed song's map_id (the legacy lane or the song clip).
            let timeline = &mut state["timelines"][timeline_index];
            let tracks = timeline["tracks"].as_array_mut().ok_or_else(|| TimelineError::new("invalid_timeline", "tracks is missing"))?;
            if let Some(lane) = tracks.iter_mut().find(|track| track.get("kind").and_then(Value::as_str) == Some("music")) {
                if lane.get("music").is_some_and(|music| !music.is_null()) {
                    lane["music"]["map_id"] = json!(new_map);
                }
            } else {
                for track in tracks.iter_mut() {
                    if !(track.get("kind").and_then(Value::as_str) == Some("audio")
                        && track.get("role").and_then(Value::as_str) == Some("music"))
                    {
                        continue;
                    }
                    for item in track.get_mut("items").and_then(Value::as_array_mut).into_iter().flatten() {
                        let matches = item.get("map_id").and_then(Value::as_str) == Some(pinned.as_str())
                            && item
                                .get("source")
                                .and_then(|source| source.get("ref"))
                                .and_then(Value::as_str)
                                .is_some_and(|reference| reference[5..] == track_sha);
                        if matches {
                            item["map_id"] = json!(new_map);
                        }
                    }
                }
            }
            music["map_id"] = json!(new_map);
        }
    }
    let (family, key) = match grid {
        "beat" => ("beats", "time_seconds"),
        "downbeat" => ("downbeats", "time_seconds"),
        _ => ("sections", "start_seconds"),
    };
    let rows = music_map
        .get(family)
        .and_then(Value::as_array)
        .ok_or_else(|| bad(format!("map.{family} must be a list")))?;
    let rate = state["timelines"][timeline_index]["rate"].clone();
    let rate_num = rate.get("num").and_then(Value::as_i64).unwrap_or(1) as i128;
    let rate_den = rate.get("den").and_then(Value::as_i64).unwrap_or(1) as i128;
    let record_start = music.get("record_start_frame").and_then(Value::as_i64).unwrap_or(0);
    let source_in = music.get("source_in_frame").and_then(Value::as_i64).unwrap_or(0);
    let duration = music.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
    let base = record_start - source_in;
    let lo = record_start;
    let hi = record_start + duration;
    let mut out = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let Some(row) = row.as_object() else {
            return Err(bad(format!("map.{family}[{index}] must be an object")));
        };
        let value = row.get(key).unwrap_or(&Value::Null);
        let (p, q) = decimal_of(value, &format!("map.{family}[{index}].{key}"))?;
        let num = p * rate_num;
        let den = q * rate_den;
        let nearest = (2 * num + den).div_euclid(2 * den);
        let residual = (2 * (num - nearest * den) * 1_000_000 + den).div_euclid(2 * den);
        let frame = base as i128 + nearest;
        if lo as i128 <= frame && frame <= hi as i128 {
            out.push(MusicEvent {
                index: index as i64,
                frame: frame as i64,
                residual_ppm: residual as i64,
            });
        }
    }
    Ok(out)
}

// --- curve guard ------------------------------------------------------------------------------

/// The verbs whose edits count from a clip's first frame (they move the frame themselves, by
/// design, and keep the mapping).
const CURVE_VERBS: [&str; 10] = [
    "set_speed_curve",
    "add_speed_key",
    "move_speed_key",
    "remove_speed_key",
    "add_hold",
    "snap_speed_key",
    "set_retime",
    "fit_to_fill",
    "slip",
    "swap_take",
];

/// The verbs that may place a new clip (a new curved clip is fine).
const CURVE_NEW_OK: [&str; 6] = [
    "append",
    "insert",
    "overwrite",
    "duplicate_timeline",
    "place_with_parent",
    "add_timeline",
];

/// `curve_heads`: clip id -> (source frame its first record frame shows, its keys) for clips
/// with a speed curve.
pub fn curve_heads(state: &Value, op: &Value) -> Vec<(String, i64, String)> {
    let Some(timeline_index) = timeline_of(state, op) else {
        return Vec::new();
    };
    let timeline = &state["timelines"][timeline_index];
    let rate = timeline.get("rate").cloned().unwrap_or_else(|| json!({"num": 24, "den": 1}));
    let mut out = Vec::new();
    for track in timeline.get("tracks").and_then(Value::as_array).into_iter().flatten() {
        for item in track.get("items").and_then(Value::as_array).into_iter().flatten() {
            let has_curve = item.get("type").and_then(Value::as_str) == Some("clip")
                && item
                    .get("retime")
                    .and_then(|retime| retime.get("curve"))
                    .is_some();
            if !has_curve {
                continue;
            }
            let head = speed_curve::source_map(item, &rate, 0, Some(1)).first().copied().unwrap_or(0);
            let keys = canonical_json(&item["retime"]["curve"]);
            let id = item.get("id").and_then(Value::as_str).unwrap_or("?").to_string();
            out.push((id, head, keys));
        }
    }
    out
}

fn timeline_of(state: &Value, op: &Value) -> Option<usize> {
    let timelines = state.get("timelines").and_then(Value::as_array)?;
    if let Some(wanted) = op.get("timeline").and_then(Value::as_str) {
        return timelines.iter().position(|timeline| timeline.get("id").and_then(Value::as_str) == Some(wanted));
    }
    let active = state.get("active").and_then(Value::as_str);
    Some(timelines
        .iter()
        .position(|timeline| timeline.get("id").and_then(Value::as_str) == active)
        .unwrap_or(0))
}

/// `json.dumps(value, sort_keys=True)`: a canonical serialisation whose object keys are sorted
/// (the guard compares keys byte-for-byte, so their order must not matter).
fn canonical_json(value: &Value) -> String {
    fn sort(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut out = serde_json::Map::new();
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                for key in keys {
                    out.insert(key.clone(), sort(&map[key]));
                }
                Value::Object(out)
            }
            Value::Array(items) => Value::Array(items.iter().map(sort).collect()),
            other => other.clone(),
        }
    }
    sort(value).to_string()
}

/// `curve_guard`: speed keys count from a clip's first frame: an edit that moves that frame's
/// source (a trim of its start, a roll or slide into it, a split, a cut over IN-OUT) would shift
/// the ramp, so it is refused with the way out. Trims of the end, moves and the curve verbs
/// themselves pass.
pub fn curve_guard(before: &[(String, i64, String)], after: &Value, verb: &str, op: &Value) -> Result<(), TimelineError> {
    if CURVE_VERBS.contains(&verb) {
        return Ok(());
    }
    let head_map: std::collections::BTreeMap<&str, (i64, &str)> = before
        .iter()
        .map(|(id, head, keys)| (id.as_str(), (*head, keys.as_str())))
        .collect();
    for (id, head, keys) in curve_heads(after, op) {
        match head_map.get(id.as_str()) {
            None => {
                if CURVE_NEW_OK.contains(&verb) {
                    continue;
                }
                return Err(TimelineError::new(
                    "speed_curve",
                    &format!("{verb} would cut a clip with a speed curve"),
                ));
            }
            Some((old_head, old_keys)) => {
                if *old_head != head || *old_keys != keys {
                    return Err(TimelineError::new(
                        "speed_curve",
                        &format!("{id} has a speed curve (its keys count from its first frame); {verb} would move that frame"),
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Whether `verb` has a target timeline (the reference's `apply_op` skips the guard for the
/// state-level verbs).
pub fn has_target(verb: &str) -> bool {
    !matches!(
        verb,
        "add_timeline" | "set_active" | "put_slot" | "duplicate_timeline" | "delete_timeline"
    )
}
