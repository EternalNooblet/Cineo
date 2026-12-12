//! Per-clip framing, the pure numbers (lane w46-d, issue #4).
//!
//! Ported from `core/dashboard/timeline/frame_math.py`: no dependencies outside the workspace's
//! exact-rationals stack, so the export (`timeline_export/frame_chain.py`) reads it like speed_curve.
//!
//! `frame {fit?, zoom, x, y, move?}` is documented in `ops_frame.py`. `value_at` is the
//! whole-permille value a split hands on; `progress` is the exact share of a move on a record frame
//! that the viewer and the export draw. A split clip's `move.part {at, of}` (lane w47-p3) makes it
//! show frames `at ..` of the original `of`-frame move.

use num_bigint::BigInt;
use num_integer::Integer;
use num_rational::{Ratio, BigRational};
use num_traits::{Signed, ToPrimitive, Zero};
use serde_json::{json, Value};

pub const FITS: [&str; 3] = ["fit", "fill", "stretch"];
pub const ZOOM_MIN: i64 = 1000;
pub const ZOOM_MAX: i64 = 8000;
pub const SHIFT_MAX: i64 = 1000;
pub const FRAME_EASES: [&str; 2] = ["linear", "smooth"];

/// The reference's `NEUTRAL`: a frame that says nothing.
pub fn neutral() -> Value {
    json!({"zoom": 1000, "x": 0, "y": 0})
}

/// Why `value` is not a valid clip frame (`None` when it is). Shared by the schema; `duration`
/// (the clip's frames, when given) bounds `move.part`.
pub fn check_frame(value: &Value, path: &str, duration: Option<i64>) -> Option<String> {
    let Some(object) = value.as_object() else {
        return Some(format!("{path}: must be an object"));
    };
    let keys: Vec<&str> = object.keys().map(String::as_str).collect();
    if keys.contains(&"part") && !keys.contains(&"move") {
        return Some(format!("{path}.part: a part belongs to a move, and this clip has no move"));
    }
    let missing = !keys.contains(&"zoom") || !keys.contains(&"x") || !keys.contains(&"y");
    let unknown = keys
        .iter()
        .any(|key| !["fit", "zoom", "x", "y", "move"].contains(key));
    if missing || unknown {
        return Some(format!("{path}: holds zoom, x, y and optionally fit and move"));
    }
    if let Some(fit) = object.get("fit") {
        if fit.as_str().is_none_or(|fit| !FITS.contains(&fit)) {
            return Some(format!("{path}.fit: must be one of {}", FITS.join("|")));
        }
    }
    for (name, part) in [("", value), (".move", object.get("move").unwrap_or(&Value::Null))] {
        if !name.is_empty() && !keys.contains(&"move") {
            continue;
        }
        if !name.is_empty() {
            let Some(part) = part.as_object() else {
                return Some(format!("{path}.move: holds zoom, x, y, ease and optionally part"));
            };
            let part_keys: Vec<&str> = part.keys().map(String::as_str).collect();
            let mut ok = part_keys.contains(&"zoom") && part_keys.contains(&"x") && part_keys.contains(&"y");
            ok = ok
                && part_keys
                    .iter()
                    .all(|key| ["zoom", "x", "y", "ease", "part"].contains(key));
            if !ok {
                return Some(format!("{path}.move: holds zoom, x, y, ease and optionally part"));
            }
            let ease = part.get("ease");
            if ease.and_then(Value::as_str).is_none_or(|ease| !FRAME_EASES.contains(&ease)) {
                return Some(format!("{path}.move.ease: must be one of {}", FRAME_EASES.join("|")));
            }
            if let Some(part_ref) = part.get("part") {
                if let Some(why) = check_part(part_ref, &format!("{path}.move.part"), duration) {
                    return Some(why);
                }
            }
        }
        if let Some(why) = check_values(part, &format!("{path}{name}")) {
            return Some(why);
        }
    }
    None
}

fn check_part(part: &Value, path: &str, duration: Option<i64>) -> Option<String> {
    let Some(object) = part.as_object() else {
        return Some(format!("{path}: holds at and of"));
    };
    let keys: Vec<&str> = object.keys().map(String::as_str).collect();
    if keys != ["at", "of"] && keys != ["of", "at"] {
        return Some(format!("{path}: holds at and of"));
    }
    let at = object.get("at");
    let of = object.get("of");
    if at.and_then(Value::as_i64).is_none_or(|at| at < 0) || of.and_then(Value::as_i64).is_none_or(|of| of < 1) {
        return Some(format!(
            "{path}: at is a whole number from 0 and of a whole number from 1"
        ));
    }
    if let (Some(duration), Some(at), Some(of)) = (duration, at.and_then(Value::as_i64), of.and_then(Value::as_i64)) {
        if at + duration > of {
            return Some(format!(
                "{path}: the clip's {duration} frames from frame {at} run past the move's {of} frames"
            ));
        }
    }
    None
}

fn check_values(part: &Value, path: &str) -> Option<String> {
    let zoom = part.get("zoom");
    if zoom.and_then(Value::as_i64).is_none_or(|zoom| !(ZOOM_MIN..=ZOOM_MAX).contains(&zoom)) {
        return Some(format!("{path}.zoom: must be an integer in {ZOOM_MIN}..{ZOOM_MAX}"));
    }
    for key in ["x", "y"] {
        let value = part.get(key);
        if value
            .and_then(Value::as_i64)
            .is_none_or(|value| !(-SHIFT_MAX..=SHIFT_MAX).contains(&value))
        {
            return Some(format!(
                "{path}.{key}: must be an integer in {}..{}",
                -SHIFT_MAX, SHIFT_MAX
            ));
        }
    }
    None
}

/// Round half up to a whole permille: `(2*num + den) // (2*den)` (Python floor division).
fn round_half_up(num: &BigInt, den: &BigInt) -> BigInt {
    let two = BigInt::from(2);
    let numerator = num * &two + den;
    numerator.div_floor(&(den * &two))
}

/// The value on frame `k` (0-based) of a move from `start` (frame 0) to `end` (frame
/// `duration - 1`), rounded half up to a whole permille. linear: t = k / (D - 1);
/// smooth: 3 t^2 - 2 t^3 (smoothstep).
pub fn value_at(start: i64, end: i64, ease: &str, k: i64, duration: i64) -> i64 {
    if duration <= 1 || k <= 0 {
        return start;
    }
    if k >= duration - 1 {
        return end;
    }
    let n = BigInt::from(duration - 1);
    let index = BigInt::from(k);
    let delta = BigInt::from(end) - BigInt::from(start);
    let (num, den) = if ease == "smooth" {
        (
            &delta * (&index * &index * &n * 3 - &index * &index * &index * 2),
            &n * &n * &n,
        )
    } else {
        (&delta * &index, n.clone())
    };
    let quotient = round_half_up(&num, &den);
    start + quotient.to_i64().unwrap_or(if quotient.is_negative() { i64::MIN } else { i64::MAX })
}

/// The share (0..1) of a move on record frame `k` of `duration` (frames past either end hold).
pub fn progress(ease: &str, k: i64, duration: i64) -> BigRational {
    if duration <= 1 || k <= 0 {
        return BigRational::zero();
    }
    if k >= duration - 1 {
        return Ratio::from_integer(BigInt::from(1));
    }
    let t = Ratio::from_integer(BigInt::from(k)) / Ratio::from_integer(BigInt::from(duration - 1));
    if ease == "smooth" {
        let t2 = &t * &t;
        let t3 = &t2 * &t;
        Ratio::from_integer(BigInt::from(3)) * &t2 - Ratio::from_integer(BigInt::from(2)) * &t3
    } else {
        t
    }
}

/// (frame index in the move, the move's frames) for frame `offset` of a `whole`-frame clip.
pub fn part_span(move_: Option<&Value>, offset: i64, whole: i64) -> (i64, i64) {
    let part = move_.and_then(|move_| move_.get("part"));
    match part {
        Some(part) => (
            part.get("at").and_then(Value::as_i64).unwrap_or(0) + offset,
            part.get("of").and_then(Value::as_i64).unwrap_or(0),
        ),
        None => (offset, whole),
    }
}

/// zoom, x, y (whole permille) of a clip's frame on its record frame `k` (0-based) of `duration`.
pub fn values_at(frame: &Value, k: i64, duration: i64) -> (i64, i64, i64) {
    let Some(move_) = frame.get("move") else {
        return (
            frame.get("zoom").and_then(Value::as_i64).unwrap_or(1000),
            frame.get("x").and_then(Value::as_i64).unwrap_or(0),
            frame.get("y").and_then(Value::as_i64).unwrap_or(0),
        );
    };
    let (index, whole) = part_span(Some(move_), k, duration);
    let ease = move_.get("ease").and_then(Value::as_str).unwrap_or("smooth");
    let at = |start: i64, end: i64| value_at(start, end, ease, index, whole);
    (
        at(
            frame.get("zoom").and_then(Value::as_i64).unwrap_or(1000),
            move_.get("zoom").and_then(Value::as_i64).unwrap_or(1000),
        ),
        at(
            frame.get("x").and_then(Value::as_i64).unwrap_or(0),
            move_.get("x").and_then(Value::as_i64).unwrap_or(0),
        ),
        at(
            frame.get("y").and_then(Value::as_i64).unwrap_or(0),
            move_.get("y").and_then(Value::as_i64).unwrap_or(0),
        ),
    )
}

/// The exact share of the move on the clip's record frame `k` (0 without a move).
pub fn progress_of(frame: &Value, k: i64, duration: i64) -> BigRational {
    let Some(move_) = frame.get("move") else {
        return BigRational::zero();
    };
    let (index, whole) = part_span(Some(move_), k, duration);
    let ease = move_.get("ease").and_then(Value::as_str).unwrap_or("smooth");
    progress(ease, index, whole)
}

/// A frame with `move.part` as a move of its own: start and end become the values on this
/// clip's first and last frame (whole permille), `part` is dropped. Any other frame comes back
/// unchanged.
pub fn rebase(frame: &Value, duration: i64) -> Value {
    let Some(move_) = frame.get("move") else {
        return frame.clone();
    };
    if move_.get("part").is_none() {
        return frame.clone();
    }
    let mut out = frame
        .as_object()
        .into_iter()
        .flat_map(|object| object.iter())
        .filter(|(key, _)| key.as_str() != "move")
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect::<serde_json::Map<String, Value>>();
    let (zoom, x, y) = values_at(frame, 0, duration);
    out.insert("zoom".to_string(), json!(zoom));
    out.insert("x".to_string(), json!(x));
    out.insert("y".to_string(), json!(y));
    let (zoom, x, y) = values_at(frame, duration - 1, duration);
    let ease = move_.get("ease").and_then(Value::as_str).unwrap_or("smooth");
    out.insert(
        "move".to_string(),
        json!({"zoom": zoom, "x": x, "y": y, "ease": ease}),
    );
    Value::Object(out)
}

/// False when a clip's `move.part` no longer holds its `duration` frames (an edit moved an edge
/// past it).
pub fn part_fits(frame: Option<&Value>, duration: i64) -> bool {
    let Some(part) = frame
        .and_then(|frame| frame.get("move"))
        .and_then(|move_| move_.get("part"))
    else {
        return true;
    };
    let at = part.get("at").and_then(Value::as_i64).unwrap_or(0);
    let of = part.get("of").and_then(Value::as_i64).unwrap_or(0);
    at >= 0 && at + duration <= of
}
