//! Per-clip framing verbs (lane w46-d, issue #4; `studio.timeline/1.1`).
//!
//! Port of `dashboard/timeline/ops_frame.py`: `set_frame` sets a V1 picture clip's
//! `frame {fit?, zoom, x, y, move?}`; a split keeps the original move on both parts
//! (`move.part`, lane w47-p3) and a trim of a part's in edge moves its `at` with it;
//! [`fix_parts`] runs after every edit and rebases a part an edit pushed outside the
//! original move onto the clip. The pure numbers live in [`crate::frame_math`].

use serde_json::{json, Value};

use crate::frame_math::{self, FITS, FRAME_EASES, SHIFT_MAX, ZOOM_MAX, ZOOM_MIN};
use crate::TimelineError;

fn bad(message: impl Into<String>) -> TimelineError {
    TimelineError::new("invalid_op", &message.into())
}

fn int_value(value: &Value, name: &str, minimum: i64, maximum: i64) -> Result<i64, TimelineError> {
    match value.as_i64() {
        Some(value) if (minimum..=maximum).contains(&value) => Ok(value),
        _ => Err(bad(format!("{name} must be an integer in {minimum}..{maximum}"))),
    }
}

/// `_tidy`: drop a move that goes nowhere; `None` for a frame that says nothing.
fn tidy(frame: &mut Value) -> Option<Value> {
    let drop_move = frame.get("move").is_some_and(|move_| {
        ["zoom", "x", "y"]
            .iter()
            .all(|key| move_.get(*key) == frame.get(*key))
    });
    if drop_move {
        if let Some(object) = frame.as_object_mut() {
            object.remove("move");
        }
    }
    let says_nothing = frame.get("fit").is_none()
        && frame.get("move").is_none()
        && ["zoom", "x", "y"]
            .iter()
            .all(|key| frame.get(*key) == frame_math::neutral().get(*key));
    if says_nothing {
        None
    } else {
        Some(frame.clone())
    }
}

/// `split_frame`: after a split (durations already set) both parts keep the original
/// move; `part` names their frames of it.
pub fn split_frame(left: &mut Value, right: &mut Value, whole: i64) {
    let Some(frame) = left.get("frame").cloned() else {
        return;
    };
    let Some(move_) = frame.get("move").cloned() else {
        return;
    };
    let (at, of) = frame_math::part_span(Some(&move_), 0, whole);
    let left_duration = left.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
    let mut left_frame = frame.clone();
    let mut left_move = move_.clone();
    left_move["part"] = json!({"at": at, "of": of});
    left_frame["move"] = left_move;
    left["frame"] = left_frame;
    let mut right_frame = frame;
    let mut right_move = move_;
    right_move["part"] = json!({"at": at + left_duration, "of": of});
    right_frame["move"] = right_move;
    right["frame"] = right_frame;
}

/// `shift_part`: the clip's in edge moved `applied` record frames later: its first
/// frame is that much further into the move.
pub fn shift_part(item: &mut Value, applied: i64) {
    if applied == 0 {
        return;
    }
    let Some(part) = item
        .get_mut("frame")
        .and_then(|frame| frame.get_mut("move"))
        .and_then(|move_| move_.get_mut("part"))
    else {
        return;
    };
    let at = part.get("at").and_then(Value::as_i64).unwrap_or(0);
    part["at"] = Value::from(at + applied);
}

/// `fix_parts`: after any verb, a part whose clip now reaches outside the original
/// move is rebased onto the clip.
pub fn fix_parts(timeline: &mut Value) {
    let Some(tracks) = timeline.get_mut("tracks").and_then(Value::as_array_mut) else {
        return;
    };
    for track in tracks {
        let Some(items) = track.get_mut("items").and_then(Value::as_array_mut) else {
            continue;
        };
        for item in items {
            if item.get("type").and_then(Value::as_str) != Some("clip") {
                continue;
            }
            let frame = item.get("frame").cloned();
            let duration = item.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
            if frame_math::part_fits(frame.as_ref(), duration) {
                continue;
            }
            let mut rebased = frame_math::rebase(frame.as_ref().unwrap_or(&json!({})), duration);
            match tidy(&mut rebased) {
                None => {
                    if let Some(object) = item.as_object_mut() {
                        object.remove("frame");
                    }
                }
                Some(tidy) => item["frame"] = tidy,
            }
        }
    }
}

/// `op_set_frame {clip, fit? (null = the cut's fit), zoom?, x?, y?, move? | null}`:
/// set the clip's framing. Keys not given keep their value; a move's missing keys take
/// the clip's start values and `ease` defaults to `smooth`.
pub fn op_set_frame(next: &mut Value, op: &Value) -> Result<Value, TimelineError> {
    crate::check_args(op, &["clip"], &["fit", "zoom", "x", "y", "move"])?;
    if !["fit", "zoom", "x", "y", "move"].iter().any(|key| op.get(*key).is_some()) {
        return Err(bad("set_frame takes fit, zoom, x, y and/or move"));
    }
    let clip = op.get("clip").cloned().unwrap_or(Value::Null);
    let timeline_index = crate::active_timeline_index(next, op)?;
    let timeline = &next["timelines"][timeline_index];
    let tracks = timeline
        .get("tracks")
        .and_then(Value::as_array)
        .ok_or_else(|| TimelineError::new("invalid_timeline", "tracks is missing"))?;
    // `_picture`: `_find` over the item tracks, then the clip and picture-kind checks.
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
        TimelineError::new("not_found", &format!("clip {} does not exist", crate::render_value(&clip)))
    })?;
    let track = &tracks[track_index];
    let item = &track["items"][item_index];
    let item_id = crate::render_value(&clip);
    if item.get("type").and_then(Value::as_str) != Some("clip") {
        return Err(bad(format!("{item_id} is a gap, not a clip")));
    }
    if track.get("kind").and_then(Value::as_str) != Some("video") {
        return Err(bad(format!("{item_id} is a sound clip; this verb is for picture clips")));
    }
    if track.get("role").and_then(Value::as_str) != Some("storyline") {
        let track_id = track.get("id").and_then(Value::as_str).unwrap_or("?");
        return Err(TimelineError::new(
            "not_framable",
            &format!("{item_id} is on {track_id}; framing is for picture clips on V1"),
        ));
    }
    if item
        .get("source")
        .and_then(|source| source.get("kind"))
        .and_then(Value::as_str)
        == Some("cut")
    {
        return Err(TimelineError::new(
            "not_framable",
            &format!("{item_id} is a nested cut; it keeps the framing of its own clips"),
        ));
    }
    if track.get("locked").and_then(Value::as_bool) == Some(true) {
        let track_id = track.get("id").and_then(Value::as_str).unwrap_or("track");
        return Err(TimelineError::new("locked", &format!("track {track_id} is locked")));
    }
    let duration = item.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
    let mut frame = item
        .get("frame")
        .cloned()
        .filter(|frame| frame.is_object())
        .unwrap_or_else(frame_math::neutral);
    // Lane w47-p3: a part of a split move becomes its own move.
    if ["zoom", "x", "y", "move"].iter().any(|key| op.get(*key).is_some()) {
        frame = frame_math::rebase(&frame, duration);
    }
    if let Some(fit) = op.get("fit") {
        if fit.is_null() {
            if let Some(object) = frame.as_object_mut() {
                object.remove("fit");
            }
        } else {
            match fit.as_str() {
                Some(fit) if FITS.contains(&fit) => frame["fit"] = json!(fit),
                _ => return Err(bad(format!("fit must be {} or null", FITS.join(" | ")))),
            }
        }
    }
    if let Some(zoom) = op.get("zoom") {
        frame["zoom"] = Value::from(int_value(zoom, "zoom", ZOOM_MIN, ZOOM_MAX)?);
    }
    for key in ["x", "y"] {
        if let Some(value) = op.get(key) {
            frame[key] = Value::from(int_value(value, key, -SHIFT_MAX, SHIFT_MAX)?);
        }
    }
    if let Some(move_arg) = op.get("move") {
        if move_arg.is_null() {
            if let Some(object) = frame.as_object_mut() {
                object.remove("move");
            }
        } else {
            let Some(move_object) = move_arg.as_object() else {
                return Err(bad("move must be {zoom?, x?, y?, ease?} or null"));
            };
            if move_object
                .keys()
                .any(|key| !["zoom", "x", "y", "ease"].contains(&key.as_str()))
            {
                return Err(bad("move must be {zoom?, x?, y?, ease?} or null"));
            }
            let old = frame.get("move").cloned().unwrap_or_else(|| json!({}));
            let ease = move_object
                .get("ease")
                .or_else(|| old.get("ease"))
                .cloned()
                .unwrap_or_else(|| json!("smooth"));
            let ease = match ease.as_str() {
                Some(ease) if FRAME_EASES.contains(&ease) => ease,
                _ => return Err(bad(format!("move.ease must be {}", FRAME_EASES.join(" | ")))),
            };
            let zoom = int_value(
                move_object
                    .get("zoom")
                    .or_else(|| old.get("zoom"))
                    .or_else(|| frame.get("zoom"))
                    .unwrap_or(&json!(1000)),
                "move.zoom",
                ZOOM_MIN,
                ZOOM_MAX,
            )?;
            let x = int_value(
                move_object
                    .get("x")
                    .or_else(|| old.get("x"))
                    .or_else(|| frame.get("x"))
                    .unwrap_or(&json!(0)),
                "move.x",
                -SHIFT_MAX,
                SHIFT_MAX,
            )?;
            let y = int_value(
                move_object
                    .get("y")
                    .or_else(|| old.get("y"))
                    .or_else(|| frame.get("y"))
                    .unwrap_or(&json!(0)),
                "move.y",
                -SHIFT_MAX,
                SHIFT_MAX,
            )?;
            frame["move"] = json!({"zoom": zoom, "x": x, "y": y, "ease": ease});
        }
    }
    let mut subset = serde_json::Map::new();
    for key in ["fit", "zoom", "x", "y", "move"] {
        if let Some(value) = frame.get(key) {
            subset.insert(key.to_string(), value.clone());
        }
    }
    let mut tidy_frame = Value::Object(subset);
    let tidy = tidy(&mut tidy_frame);
    let item = &mut next["timelines"][timeline_index]["tracks"][track_index]["items"][item_index];
    match &tidy {
        None => {
            if let Some(object) = item.as_object_mut() {
                object.remove("frame");
            }
        }
        Some(tidy) => item["frame"] = tidy.clone(),
    }
    Ok(json!({"op": "set_frame", "clip": item_id, "frame": tidy.unwrap_or(Value::Null)}))
}
