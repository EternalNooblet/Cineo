//! Nested cuts at export (lane w23-bins, CUT-180): a nested clip is replaced by
//! what it shows. Ports `dashboard/timeline_export/export_nest.py`.
//!
//! Reference: Resolve / Premiere render a nested timeline as the inner
//! timeline's picture and sound inside the clip's range. `flatten_document`
//! rewrites the exported cut so every nested clip becomes the inner cut's items
//! for that range (recursively), before `build_plan`. The film, its mix and
//! every writer then work on ordinary clips and stay frame-exact with the same
//! verifiers; the EDL has no nesting anyway (it gets a warning).
//!
//! Rules (Resolve's own where it has one):
//! - Picture: the inner V1 goes where the nested clip is and the inner V2 to the
//!   outer V2, cut to the nested clip's `[source_in, source_in + duration)`.
//!   Frames past the inner cut's end are black on V1 and empty on V2. A nest on
//!   V2 whose range holds inner V2 clips, or inner V2 clips over the outer V2
//!   clips, refuse (`nested_overlay`).
//! - Sound: a picture clip's own sound follows its piece; the inner A1-A3 clips
//!   go to the outer sound track of the same role (made when the cut has none
//!   and has room) and the inner song lane to the outer song lane when that is
//!   empty; anything that would overlap the outer cut's own sound is refused
//!   (`nested_sound_overlap`), never dropped.
//! - A retimed inner clip may be cut only at its tail by the nested clip's
//!   range (`nested_retime_cut` otherwise).
//! - Transitions whose two clips stay adjacent and whole are kept; others are
//!   dropped and named in the warnings.
//! - A disabled nested clip shows nothing and sounds nothing.
//! Piece ids are `<nest id>~<inner id>` (unique, and a writer can tell which
//! nest a piece came from).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Map, Value};

use crate::model::PlanClip;
use crate::timebase::Rational;
use crate::ExportError;

pub const SEP: &str = "~";
const KIND: &str = "cut";
const MAX_DEPTH: usize = 16;

fn invalid(message: &str) -> ExportError {
    ExportError::new("invalid_timeline", message)
}

fn rate_of(value: &Value) -> Rational {
    Rational::new(
        value.get("num").and_then(Value::as_i64).unwrap_or(1),
        value.get("den").and_then(Value::as_i64).unwrap_or(1),
    )
}

fn is_nest(item: &Value) -> bool {
    item.get("type").and_then(Value::as_str) == Some("clip")
        && item
            .get("source")
            .and_then(|source| source.get("kind"))
            .and_then(Value::as_str)
            == Some(KIND)
}

/// `has_nests`: the timeline places a nested cut on any picture track.
pub fn has_nests(timeline: &Value) -> bool {
    timeline
        .get("tracks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|track| track.get("kind").and_then(Value::as_str) == Some("video"))
        .flat_map(|track| {
            track
                .get("items")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        })
        .any(is_nest)
}

/// `_source_frames`: source frames `frames` record frames of a clip read
/// (constant speed; stills read none).
fn source_frames(item: &Value, frames: i64, rate: Rational) -> Rational {
    let mut speed = Rational::whole(1);
    if let Some(retime) = item.get("retime") {
        if let Some(speed_value) = retime.get("speed") {
            speed = Rational::new(
                speed_value.get("num").and_then(Value::as_i64).unwrap_or(1),
                speed_value.get("den").and_then(Value::as_i64).unwrap_or(1),
            );
        }
    }
    let item_rate = match item.get("source_rate") {
        Some(value) if !value.is_null() => rate_of(value),
        _ => rate,
    };
    Rational::whole(frames).times(item_rate).times(speed).over(rate)
}

/// Lane w46-d: a piece of a framed clip that starts `head` record frames into
/// it keeps the whole clip's move: `[offset of its first frame in the whole
/// clip, the whole clip's length]`. Framing is a later gap, so this is None
/// until items carry a `frame.move`.
fn frame_span(item: &Value, head: i64) -> Option<[i64; 2]> {
    let frame = item.get("frame")?.as_object()?;
    let move_ = frame.get("move")?;
    if !move_.is_object() {
        return None;
    }
    let (offset, whole) = if let Some(span) = item.get("__frame_span").and_then(Value::as_array) {
        (
            span.first().and_then(Value::as_i64).unwrap_or(0),
            span.get(1).and_then(Value::as_i64).unwrap_or(0),
        )
    } else if let Some(part) = move_.get("part").filter(|part| part.is_object()) {
        (
            part.get("at").and_then(Value::as_i64).unwrap_or(0),
            part.get("of").and_then(Value::as_i64).unwrap_or(0),
        )
    } else {
        (0, item.get("duration_frames").and_then(Value::as_i64).unwrap_or(0))
    };
    Some([offset + head, whole])
}

/// `_piece`: the part of clip `item` that starts `head` record frames into it
/// and runs `length` frames.
fn piece(
    item: &Value,
    head: i64,
    length: i64,
    rate: Rational,
    nest_id: &str,
) -> Result<Value, ExportError> {
    let Some(source) = item.as_object() else {
        return Err(invalid("A nested piece must be an object."));
    };
    let mut piece: Map<String, Value> = source
        .iter()
        .filter(|(key, _)| {
            !key.starts_with("__") && key.as_str() != "record_start_frame" && key.as_str() != "attach"
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    let item_id = item.get("id").and_then(Value::as_str).unwrap_or("");
    piece.insert("id".to_string(), json!(format!("{nest_id}{SEP}{item_id}")));
    piece.insert("duration_frames".to_string(), json!(length));
    if let Some(span) = frame_span(item, head) {
        piece.insert("__frame_span".to_string(), json!(span));
    }
    let is_picture = item
        .get("source")
        .and_then(|source| source.get("kind"))
        .and_then(Value::as_str)
        == Some("picture");
    if head != 0 && !is_picture {
        // a still ignores source_in (model._clip)
        if item.get("retime").is_some() {
            let label = item.get("label").and_then(Value::as_str).unwrap_or("");
            let shown = if label.is_empty() { item_id } else { label };
            return Err(ExportError::new(
                "nested_retime_cut",
                &format!(
                    "The nested clip starts inside the retimed clip {shown}; a retimed clip is exported whole or from its first frame."
                ),
            ));
        }
        let exact = source_frames(item, head, rate);
        let source_in = item.get("source_in_frame").and_then(Value::as_i64).unwrap_or(0);
        piece.insert(
            "source_in_frame".to_string(),
            json!(source_in + exact.floor()),
        );
    }
    if let Some(retime) = item.get("retime") {
        let duration = item.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
        if length < duration - head && retime.get("curve").is_some_and(|curve| !curve.is_null()) {
            let label = item.get("label").and_then(Value::as_str).unwrap_or("");
            let shown = if label.is_empty() { item_id } else { label };
            return Err(ExportError::new(
                "nested_retime_cut",
                &format!("The nested cut ends inside the speed ramp of {shown}."),
            ));
        }
    }
    Ok(Value::Object(piece))
}

/// `_inner`: the nested cut `ref`, at the outer cut's rate.
fn inner_cut(state: &Value, reference: &str, outer: &Value) -> Result<Value, ExportError> {
    let inner = state
        .get("timelines")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|timeline| timeline.get("id").and_then(Value::as_str) == Some(reference))
        .cloned();
    let Some(inner) = inner else {
        return Err(invalid(&format!(
            "The nested cut {reference} is not in the document."
        )));
    };
    if inner.get("rate") != outer.get("rate") {
        let name = inner.get("name").and_then(Value::as_str).unwrap_or(reference);
        return Err(invalid(&format!(
            "The nested cut {name} runs at another frame rate."
        )));
    }
    Ok(inner)
}

/// `_track_pieces`: `[(start, end, item | None)]` of the inner cut's `role`
/// picture track inside `[first, last)`, in inner record frames (None: nothing
/// shown there). Each item carries `__start`, its own record start.
fn track_pieces(inner: &Value, role: &str, first: i64, last: i64) -> Vec<(i64, i64, Option<Value>)> {
    let track = inner
        .get("tracks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|track| {
            track.get("kind").and_then(Value::as_str) == Some("video")
                && track.get("role").and_then(Value::as_str) == Some(role)
        });
    let Some(track) = track else { return Vec::new() };
    if role == "overlay" && !track.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut at = 0_i64;
    for item in track.get("items").and_then(Value::as_array).into_iter().flatten() {
        let start = if role == "storyline" {
            at
        } else {
            item.get("record_start_frame").and_then(Value::as_i64).unwrap_or(0)
        };
        let end = start + item.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
        if role == "storyline" {
            at = end;
        }
        let lo = start.max(first);
        let hi = end.min(last);
        if hi > lo {
            let shown = item.get("type").and_then(Value::as_str) == Some("clip")
                && item.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            let mut item = item.clone();
            if let Some(object) = item.as_object_mut() {
                object.insert("__start".to_string(), json!(start));
            }
            out.push((lo, hi, if shown { Some(item) } else { None }));
        }
    }
    out
}

/// `_expanded`: `timeline` with its own nests already flattened (inner cuts
/// first, recursively).
fn expanded(state: &Value, timeline: &Value, depth: usize) -> Result<Value, ExportError> {
    if depth > MAX_DEPTH {
        return Err(invalid("Nested cuts are nested too deep (or in a cycle)."));
    }
    if !has_nests(timeline) {
        return Ok(timeline.clone());
    }
    flatten_timeline(state, timeline, depth, &mut Vec::new())
}

/// `_flatten_timeline`: the exported cut with every nested clip replaced by
/// the inner cut's items for that range.
fn flatten_timeline(
    state: &Value,
    timeline: &Value,
    depth: usize,
    warnings: &mut Vec<String>,
) -> Result<Value, ExportError> {
    let mut out = timeline.clone();
    let rate = rate_of(out.get("rate").unwrap_or(&Value::Null));
    let nest_ids: BTreeMap<String, Value> = out
        .get("tracks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|track| track.get("kind").and_then(Value::as_str) == Some("video"))
        .flat_map(|track| {
            track
                .get("items")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        })
        .filter(|item| is_nest(item))
        .filter_map(|item| item.get("id").and_then(Value::as_str).map(|id| (id.to_string(), item.clone())))
        .collect();
    for transition in out
        .get("transitions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let left = transition.get("left").and_then(Value::as_str).unwrap_or("");
        let right = transition.get("right").and_then(Value::as_str).unwrap_or("");
        if nest_ids.contains_key(left) || nest_ids.contains_key(right) {
            let id = transition.get("id").and_then(Value::as_str).unwrap_or("?");
            return Err(ExportError::new(
                "nested_transition",
                &format!(
                    "Transition {id} joins a nested cut; the export blends clips inside one cut only, and a transition into or out of a nested cut is not exported yet."
                ),
            ));
        }
    }
    let mut extra_sounds: Vec<(String, Value)> = Vec::new();
    let mut extra_music: Vec<Value> = Vec::new();
    let mut extra_overlay: Vec<Value> = Vec::new();
    let mut kept_transitions: Vec<Value> = Vec::new();
    let tracks = out
        .get_mut("tracks")
        .and_then(|tracks| tracks.as_array_mut())
        .ok_or_else(|| invalid("The timeline has no tracks."))?;
    for track in tracks.iter_mut() {
        if track.get("kind").and_then(Value::as_str) != Some("video") {
            continue;
        }
        let storyline = track.get("role").and_then(Value::as_str) == Some("storyline");
        // snapshot the items (the rewrite replaces the whole list)
        let old_items = track
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut items: Vec<Value> = Vec::new();
        let mut at = 0_i64;
        for item in &old_items {
            let start = if storyline { at } else {
                item.get("record_start_frame").and_then(Value::as_i64).unwrap_or(0)
            };
            if storyline {
                at += item.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
            }
            if !is_nest(item) {
                items.push(item.clone());
                continue;
            }
            let reference = item
                .get("source")
                .and_then(|source| source.get("ref"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let inner = expanded(state, &inner_cut(state, reference, timeline)?, depth + 1)?;
            let first = item.get("source_in_frame").and_then(Value::as_i64).unwrap_or(0);
            let length = item.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
            let last = first + length;
            let on = item.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            // The inner V1 goes where the nest is (gaps stay gaps on V1, nothing
            // on V2); the inner V2 goes to V2.
            let item_id = item.get("id").and_then(Value::as_str).unwrap_or("");
            let mut pieces: Vec<Value> = Vec::new();
            for (lo, hi, inner_item) in track_pieces(&inner, "storyline", first, last) {
                // a disabled nest shows nothing: every range is black on V1
                if inner_item.is_none() || !on {
                    if storyline {
                        pieces.push(json!({"id": format!("{item_id}{SEP}g{lo}"), "type": "gap", "duration_frames": hi - lo}));
                    }
                    continue;
                }
                let inner_item = inner_item.unwrap_or(Value::Null);
                let inner_start = inner_item.get("__start").and_then(Value::as_i64).unwrap_or(0);
                let mut piece = piece(&inner_item, lo - inner_start, hi - lo, rate, item_id)?;
                if !storyline {
                    piece["record_start_frame"] = json!(start + (lo - first));
                }
                pieces.push(piece);
            }
            let covered: i64 = if storyline {
                pieces
                    .iter()
                    .map(|piece| piece.get("duration_frames").and_then(Value::as_i64).unwrap_or(0))
                    .sum()
            } else {
                0
            };
            if storyline && covered < length {
                // past the inner cut's end: black (Resolve)
                pieces.push(json!({"id": format!("{item_id}{SEP}black"), "type": "gap", "duration_frames": length - covered}));
            }
            items.extend(pieces.iter().cloned());
            if !on {
                continue;
            }
            for (lo, hi, inner_item) in track_pieces(&inner, "overlay", first, last) {
                let Some(inner_item) = inner_item else { continue };
                if !storyline {
                    let label = inner_item.get("label").and_then(Value::as_str).unwrap_or("");
                    let id = inner_item.get("id").and_then(Value::as_str).unwrap_or("");
                    let shown = if label.is_empty() { id } else { label };
                    let name = inner.get("name").and_then(Value::as_str).unwrap_or(reference);
                    return Err(ExportError::new(
                        "nested_overlay",
                        &format!(
                            "The nested cut {name} on V2 has a V2 clip of its own ({shown}); the film has one picture track above V1."
                        ),
                    ));
                }
                let inner_start = inner_item.get("__start").and_then(Value::as_i64).unwrap_or(0);
                let mut piece = piece(&inner_item, lo - inner_start, hi - lo, rate, item_id)?;
                piece["record_start_frame"] = json!(start + (lo - first));
                extra_overlay.push(piece);
            }
            let whole: BTreeMap<String, Value> = pieces
                .iter()
                .filter(|piece| piece.get("type").and_then(Value::as_str) == Some("clip"))
                .filter_map(|piece| piece.get("id").and_then(Value::as_str).map(|id| (id.to_string(), piece.clone())))
                .collect();
            for transition in inner
                .get("transitions")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let left = format!("{item_id}{SEP}{}", transition.get("left").and_then(Value::as_str).unwrap_or(""));
                let right = format!("{item_id}{SEP}{}", transition.get("right").and_then(Value::as_str).unwrap_or(""));
                if storyline && whole.contains_key(&left) && whole.contains_key(&right) {
                    let mut kept = transition.clone();
                    if let Some(object) = kept.as_object_mut() {
                        object.insert("id".to_string(), json!(format!("{item_id}{SEP}{}", transition.get("id").and_then(Value::as_str).unwrap_or(""))));
                        object.insert("left".to_string(), json!(left));
                        object.insert("right".to_string(), json!(right));
                    }
                    kept_transitions.push(kept);
                } else {
                    let name = inner.get("name").and_then(Value::as_str).unwrap_or(reference);
                    let id = transition.get("id").and_then(Value::as_str).unwrap_or("?");
                    warnings.push(format!(
                        "The nested cut {name}: transition {id} lies outside the nested clip's range and is left out."
                    ));
                }
            }
            for inner_track in inner
                .get("tracks")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if inner_track.get("kind").and_then(Value::as_str) == Some("audio")
                    && inner_track.get("mute").and_then(Value::as_bool) != Some(true)
                {
                    let role = inner_track.get("role").and_then(Value::as_str).unwrap_or("").to_string();
                    for sound in inner_track.get("items").and_then(Value::as_array).into_iter().flatten() {
                        let s = sound.get("record_start_frame").and_then(Value::as_i64).unwrap_or(0);
                        let end = s + sound.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
                        let lo = s.max(first);
                        let hi = end.min(last);
                        if hi <= lo || sound.get("enabled").and_then(Value::as_bool) != Some(true) {
                            continue;
                        }
                        let mut piece: Map<String, Value> = sound
                            .as_object()
                            .into_iter()
                            .flatten()
                            .filter(|(key, _)| key.as_str() != "attach" && key.as_str() != "link")
                            .map(|(key, value)| (key.clone(), value.clone()))
                            .collect();
                        let sound_id = sound.get("id").and_then(Value::as_str).unwrap_or("");
                        piece.insert("id".to_string(), json!(format!("{item_id}{SEP}{sound_id}")));
                        piece.insert("record_start_frame".to_string(), json!(start + (lo - first)));
                        piece.insert("duration_frames".to_string(), json!(hi - lo));
                        if lo > s {
                            let exact = {
                                let item_rate = match sound.get("source_rate") {
                                    Some(value) if !value.is_null() => rate_of(value),
                                    _ => rate,
                                };
                                Rational::whole(lo - s).times(item_rate).over(rate)
                            };
                            let source_in = sound.get("source_in_frame").and_then(Value::as_i64).unwrap_or(0);
                            piece.insert("source_in_frame".to_string(), json!(source_in + exact.floor()));
                            let fade_in = piece.get("fade_in_frames").and_then(Value::as_i64).unwrap_or(0);
                            piece.insert("fade_in_frames".to_string(), json!(0.max(fade_in - (lo - s))));
                        }
                        if hi < end {
                            let fade_out = piece.get("fade_out_frames").and_then(Value::as_i64).unwrap_or(0);
                            piece.insert("fade_out_frames".to_string(), json!(0.max(fade_out - (end - hi))));
                        }
                        extra_sounds.push((role.clone(), Value::Object(piece)));
                    }
                } else if inner_track.get("kind").and_then(Value::as_str) == Some("music")
                    && inner_track.get("music").is_some_and(|music| music.is_object())
                    && inner_track.get("enabled").and_then(Value::as_bool).unwrap_or(true)
                {
                    let music = inner_track.get("music").cloned().unwrap_or(Value::Null);
                    let s = music.get("record_start_frame").and_then(Value::as_i64).unwrap_or(0);
                    let end = s + music.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
                    let lo = s.max(first);
                    let hi = end.min(last);
                    if hi > lo {
                        let mut moved = music.clone();
                        if let Some(object) = moved.as_object_mut() {
                            object.insert("record_start_frame".to_string(), json!(start + (lo - first)));
                            let source_in = music.get("source_in_frame").and_then(Value::as_i64).unwrap_or(0);
                            object.insert("source_in_frame".to_string(), json!(source_in + (lo - s)));
                            object.insert("duration_frames".to_string(), json!(hi - lo));
                        }
                        extra_music.push(moved);
                    }
                }
            }
        }
        if let Some(object) = track.as_object_mut() {
            object.insert("items".to_string(), Value::Array(items));
        }
    }
    place_overlay(&mut out, extra_overlay)?;
    let mut kept_all: Vec<Value> = out
        .get("transitions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    kept_all.extend(kept_transitions);
    out["transitions"] = Value::Array(kept_all);
    place_sounds(&mut out, extra_sounds)?;
    place_music(&mut out, extra_music)?;
    Ok(out)
}

/// `_place_overlay`: the inner V2 pieces onto the outer V2 track.
fn place_overlay(timeline: &mut Value, pieces: Vec<Value>) -> Result<(), ExportError> {
    if pieces.is_empty() {
        return Ok(());
    }
    let index = timeline
        .get("tracks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .position(|track| {
            track.get("kind").and_then(Value::as_str) == Some("video")
                && track.get("role").and_then(Value::as_str) == Some("overlay")
        });
    let Some(index) = index else {
        return Err(ExportError::new(
            "nested_overlay",
            "The nested cut has V2 clips; this cut has no V2 track.",
        ));
    };
    let items = timeline
        .get_mut("tracks")
        .and_then(|tracks| tracks.as_array_mut())
        .expect("tracks")[index]
        .get_mut("items")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| invalid("The overlay track has no items list."))?;
    for piece in pieces {
        let start = piece.get("record_start_frame").and_then(Value::as_i64).unwrap_or(0);
        let end = start + piece.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
        for other in items.iter() {
            let other_start = other.get("record_start_frame").and_then(Value::as_i64).unwrap_or(0);
            let other_end = other_start + other.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
            if start < other_end && other_start < end {
                let label = piece.get("label").and_then(Value::as_str).unwrap_or("");
                let shown = if label.is_empty() {
                    piece.get("id").and_then(Value::as_str).unwrap_or("")
                } else {
                    label
                };
                let other_label = other.get("label").and_then(Value::as_str).unwrap_or("");
                let other_shown = if other_label.is_empty() {
                    other.get("id").and_then(Value::as_str).unwrap_or("")
                } else {
                    other_label
                };
                return Err(ExportError::new(
                    "nested_overlay",
                    &format!(
                        "The nested V2 clip {shown} overlaps {other_shown} on V2."
                    ),
                ));
            }
        }
        items.push(piece);
    }
    items.sort_by_key(|item| item.get("record_start_frame").and_then(Value::as_i64).unwrap_or(0));
    Ok(())
}

/// `_place_sounds`: the inner sound pieces onto the outer sound tracks of the
/// same role (a track is made when the cut has none and has room).
fn place_sounds(timeline: &mut Value, sounds: Vec<(String, Value)>) -> Result<(), ExportError> {
    for (role, sound) in sounds {
        let label = sound.get("label").and_then(Value::as_str).unwrap_or("");
        let shown = if label.is_empty() {
            sound.get("id").and_then(Value::as_str).unwrap_or("")
        } else {
            label
        };
        let found = timeline
            .get("tracks")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .position(|track| {
                track.get("kind").and_then(Value::as_str) == Some("audio")
                    && track.get("role").and_then(Value::as_str) == Some(role.as_str())
            });
        if let Some(index) = found {
            let track_id = timeline["tracks"].as_array().expect("tracks")[index]
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let track = &mut timeline["tracks"].as_array_mut().expect("tracks")[index];
            let items = track
                .get_mut("items")
                .and_then(Value::as_array_mut)
                .ok_or_else(|| invalid("A sound track has no items list."))?;
            place_sound_piece(items, &sound, shown, &track_id)?;
        } else {
            let ids: BTreeSet<String> = timeline
                .get("tracks")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|track| track.get("id").and_then(Value::as_str).map(ToString::to_string))
                .collect();
            let free = ["A1", "A2", "A3"]
                .iter()
                .copied()
                .find(|name| !ids.contains(*name))
                .map(ToString::to_string);
            let audio_count = timeline
                .get("tracks")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|track| track.get("kind").and_then(Value::as_str) == Some("audio"))
                .count();
            let Some(free) = free.filter(|_| audio_count < 3) else {
                return Err(ExportError::new(
                    "nested_sound_overlap",
                    &format!(
                        "The nested sound {shown} needs a {role} track; the cut has three sound tracks."
                    ),
                ));
            };
            // The document's empty sound track (timeline/schema.py new_audio_track).
            timeline
                .get_mut("tracks")
                .and_then(|tracks| tracks.as_array_mut())
                .expect("tracks")
                .push(json!({
                    "id": free, "kind": "audio", "role": role, "gain_db": 0,
                    "mute": false, "solo": false, "locked": false, "items": []
                }));
            let index = timeline["tracks"].as_array().expect("tracks").len() - 1;
            let track = &mut timeline["tracks"].as_array_mut().expect("tracks")[index];
            let items = track
                .get_mut("items")
                .and_then(Value::as_array_mut)
                .ok_or_else(|| invalid("A sound track has no items list."))?;
            place_sound_piece(items, &sound, shown, &free)?;
        }
    }
    Ok(())
}

fn place_sound_piece(
    items: &mut Vec<Value>,
    sound: &Value,
    shown: &str,
    track_id: &str,
) -> Result<(), ExportError> {
    let start = sound.get("record_start_frame").and_then(Value::as_i64).unwrap_or(0);
    let end = start + sound.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
    for other in items.iter() {
        let other_start = other.get("record_start_frame").and_then(Value::as_i64).unwrap_or(0);
        let other_end = other_start + other.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
        if start < other_end && other_start < end {
            let other_label = other.get("label").and_then(Value::as_str).unwrap_or("");
            let other_shown = if other_label.is_empty() {
                other.get("id").and_then(Value::as_str).unwrap_or("")
            } else {
                other_label
            };
            return Err(ExportError::new(
                "nested_sound_overlap",
                &format!("The nested sound {shown} overlaps {other_shown} on {track_id}."),
            ));
        }
    }
    items.push(sound.clone());
    items.sort_by_key(|item| item.get("record_start_frame").and_then(Value::as_i64).unwrap_or(0));
    Ok(())
}

/// `_place_music`: the inner song onto the outer song lane when that is empty.
fn place_music(timeline: &mut Value, music: Vec<Value>) -> Result<(), ExportError> {
    if music.is_empty() {
        return Ok(());
    }
    let Some(index) = timeline
        .get("tracks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .position(|track| track.get("kind").and_then(Value::as_str) == Some("music"))
    else {
        return Err(ExportError::new(
            "nested_sound_overlap",
            "The nested cut's song needs the song lane, and this cut already has a song there.",
        ));
    };
    let lane = &timeline["tracks"].as_array().expect("tracks")[index];
    if lane.get("music").is_some_and(|music| !music.is_null()) || music.len() > 1 {
        return Err(ExportError::new(
            "nested_sound_overlap",
            "The nested cut's song needs the song lane, and this cut already has a song there.",
        ));
    }
    timeline["tracks"].as_array_mut().expect("tracks")[index]["music"] = music[0].clone();
    Ok(())
}

/// `flatten_document`: `(document with the exported cut's nests replaced by
/// their pieces, warnings)`; unchanged without nests.
pub fn flatten_document(
    document: &Value,
    timeline_id: Option<&str>,
) -> Result<(Value, Vec<String>), ExportError> {
    if document.as_object().is_none() {
        return Err(invalid("The timeline document must be an object."));
    }
    let mut envelope = document.clone();
    // `state` may be the envelope itself
    let has_state = envelope.get("state").is_some();
    let state = if has_state {
        envelope.get("state").cloned().unwrap_or(Value::Null)
    } else {
        envelope.clone()
    };
    if !state.is_object() || !state.get("timelines").is_some_and(Value::is_array) {
        return Ok((envelope, Vec::new()));
    }
    let wanted = timeline_id
        .filter(|id| !id.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            state
                .get("active")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        });
    let timelines = state.get("timelines").and_then(Value::as_array).cloned().unwrap_or_default();
    let index = timelines.iter().position(|timeline| {
        timeline.is_object() && timeline.get("id").and_then(Value::as_str) == wanted.as_deref()
    });
    let Some(index) = index else {
        return Ok((envelope, Vec::new()));
    };
    if !has_nests(&timelines[index]) {
        return Ok((envelope, Vec::new()));
    }
    let mut warnings: Vec<String> = Vec::new();
    // names of every cut in the document (for the nest labels)
    let names: BTreeMap<String, String> = timelines
        .iter()
        .filter(|timeline| timeline.is_object())
        .filter_map(|timeline| {
            timeline
                .get("id")
                .and_then(Value::as_str)
                .map(|id| (id.to_string(), timeline.get("name").and_then(Value::as_str).unwrap_or("").to_string()))
        })
        .collect();
    let name_of = |reference: &str| -> String {
        names
            .get(reference)
            .filter(|name| !name.is_empty())
            .cloned()
            .unwrap_or_else(|| reference.to_string())
    };
    // The nested cut names of the exported cut (first-seen order), and the
    // nested clips of the exported cut by id -> the nested cut's name.
    let mut nests: Vec<String> = Vec::new();
    let mut nest_ids: BTreeMap<String, String> = BTreeMap::new();
    let state_before = timelines[index]
        .get("tracks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for track in &state_before {
        if track.get("kind").and_then(Value::as_str) != Some("video") {
            continue;
        }
        for item in track.get("items").and_then(Value::as_array).into_iter().flatten() {
            if !is_nest(item) {
                continue;
            }
            let reference = item
                .get("source")
                .and_then(|source| source.get("ref"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let name = name_of(reference);
            if !nests.iter().any(|seen| seen == &name) {
                nests.push(name.clone());
            }
            if let Some(id) = item.get("id").and_then(Value::as_str) {
                nest_ids.insert(id.to_string(), name);
            }
        }
    }
    // Flatten the exported cut (the state is deep-copied inside `envelope`).
    let flattened = {
        let state_ref: &Value = if has_state { &envelope["state"] } else { &envelope };
        flatten_timeline(state_ref, &timelines[index], 0, &mut warnings)?
    };
    if has_state {
        envelope["state"]["timelines"][index] = flattened;
    } else {
        envelope["timelines"][index] = flattened;
    }
    envelope["__nests"] = json!(nests);
    envelope["__nest_ids"] = json!(nest_ids);
    Ok((envelope, warnings))
}

/// `storyline_runs`: the storyline as `[(nest id | None, nest name, items)]`:
/// each nested clip's pieces (ids `<nest id>~...`) in one run, every other item
/// on its own. Interchange writers write a run as one nested sequence (compound
/// clip).
pub fn storyline_runs<'a>(
    storyline: &'a [PlanClip],
    nest_ids: &BTreeMap<String, String>,
) -> Vec<(Option<String>, String, Vec<&'a PlanClip>)> {
    let mut runs: Vec<(Option<String>, String, Vec<&'a PlanClip>)> = Vec::new();
    for item in storyline {
        let owner = item
            .id
            .split_once(SEP)
            .map(|(owner, _)| owner.to_string())
            .filter(|owner| nest_ids.contains_key(owner));
        if let Some(owner) = owner {
            let name = nest_ids.get(&owner).cloned().unwrap_or_default();
            if let Some(last) = runs.last_mut() {
                if last.0.as_deref() == Some(owner.as_str()) {
                    last.2.push(item);
                    continue;
                }
            }
            runs.push((Some(owner), name, vec![item]));
        } else {
            runs.push((None, String::new(), vec![item]));
        }
    }
    runs
}

/// `nest_names`: the nest ids a plan's item ids came from (`<nest id>~...`).
pub fn nest_names(plan_ids: &[String]) -> BTreeSet<String> {
    plan_ids
        .iter()
        .filter_map(|ident| ident.split_once(SEP).map(|(owner, _)| owner.to_string()))
        .collect()
}
