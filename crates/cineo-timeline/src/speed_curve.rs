//! Speed curves (lane w6-tempo): the ONE mapping from a clip's record frames to its source frames.
//!
//! Ported from `core/dashboard/timeline/speed_curve.py`. Pure (exact rationals only): the timeline
//! algebra (schema / ops_pro), the export (timeline_export/model, render_film) and the agent read it.
//!
//! A picture clip's `retime.curve` is a list of keys `{frame, percent, ease}`: `frame` is a record
//! frame inside the clip (0 = its first frame, strictly rising, the first key at 0), `percent` the
//! speed there (0 = hold, else 1 .. 10 000), `ease` the shape of the segment that starts at the key
//! (`linear`, `smooth` = smoothstep, `step` = the key's speed until the next key). A hold never
//! ramps: a 0 % key holds until the next key and the segment into a 0 % key keeps its own speed.
//! After the last key the speed stays at the last key's. A constant speed is the curve with one key,
//! stored as before (`retime.speed`; no `curve`), so old documents read unchanged. A hold is a key
//! pair at 0 %.
//!
//! Source position (source frames after `source_in_frame`) at record offset `x` is the integral of
//! the speed: `P(x) = sum over segments of integral(speed(u) du) * q` with `q = source_rate / rate`.
//! Record frame `k` shows source frame `floor(P(k))` (forward) or `last - floor(P(k))` (reverse);
//! the clip reads `max(1, ceil(P(duration)))` source frames and its duration is the longest `d` with
//! `P(d) <= source frames`. Every value is exact.

use num_bigint::{BigInt, Sign};
use num_integer::Integer;
use num_rational::{Ratio, BigRational};
use num_traits::Zero;
use serde_json::{json, Value};

pub const EASES: [&str; 3] = ["linear", "smooth", "step"];
pub const MAX_KEYS: i64 = 200;
pub const MAX_PERCENT: i64 = 10_000;

/// The exact rational the reference computes with (Python `Fraction`: arbitrary precision).
pub type Fract = BigRational;

pub fn fract(value: i64) -> Fract {
    Ratio::from_integer(BigInt::from(value))
}

/// A Fract as a JSON value: the whole number when it is one, else `{num, den}`.
fn fract_value(value: &Fract) -> Value {
    if value.is_integer() {
        json!(bigint_to_i64(value.numer()))
    } else {
        json!({"num": bigint_to_i64(value.numer()), "den": bigint_to_i64(value.denom())})
    }
}

fn ratio(value: &Value) -> Fract {
    let num = value.get("num").and_then(Value::as_i64).unwrap_or(1);
    let den = value.get("den").and_then(Value::as_i64).unwrap_or(1);
    if den == 0 {
        return fract(num);
    }
    Ratio::new(BigInt::from(num), BigInt::from(den))
}

fn ease_of(key: &Value) -> String {
    key.get("ease")
        .and_then(Value::as_str)
        .unwrap_or("linear")
        .to_string()
}

/// One parsed speed key. `percent` is exact (a constant speed can be a fraction of a percent).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    pub frame: i64,
    pub percent: Fract,
    pub ease: String,
}

impl Key {
    fn from_value(key: &Value) -> Option<Key> {
        Some(Key {
            frame: key.get("frame").and_then(Value::as_i64)?,
            percent: key.get("percent").and_then(Value::as_i64).map(fract)?,
            ease: ease_of(key),
        })
    }

    /// Reduced to `{frame, percent, ease}` (the verb layer writes it back into documents).
    #[allow(dead_code)]
    fn to_value(&self) -> Value {
        json!({"frame": self.frame, "percent": fract_value(&self.percent), "ease": self.ease})
    }
}

/// `keys_of`: the clip's speed keys, or None for a clip without a curve.
pub fn keys_of(item: &Value) -> Option<Vec<Key>> {
    let retime = item.get("retime")?;
    let curve = retime.get("curve")?.as_array()?;
    if curve.is_empty() {
        return None;
    }
    curve.iter().map(Key::from_value).collect()
}

/// `q_of`: source frames per record frame at 100 %.
pub fn q_of(source_rate: &Value, rate: &Value) -> Fract {
    ratio(source_rate) / ratio(rate)
}

fn segment_integral(a: Fract, b: Fract, length: i64, ease: &str, x: Fract) -> Fract {
    if a == b || ease == "step" || a.is_zero() || b.is_zero() {
        return a * x;
    }
    let length = fract(length);
    let t = x.clone() / length.clone();
    if ease == "smooth" {
        // speed = a + (b - a) * (3 t^2 - 2 t^3); integral of S = L (t^3 - t^4 / 2)
        let t2 = t.clone() * t.clone();
        let t3 = t2.clone() * t.clone();
        let t4 = t3.clone() * t;
        return a.clone() * x.clone() + (b - a) * length * (t3 - t4 / fract(2));
    }
    a.clone() * x.clone() + (b - a) * x * t / fract(2)
}

/// `position`: source frames passed after `x` record frames (exact).
pub fn position(keys: &[Key], q: &Fract, x: Fract) -> Fract {
    let mut total = fract(0);
    for (index, key) in keys.iter().enumerate() {
        let start = fract(key.frame);
        if x <= start {
            break;
        }
        let a = key.percent.clone();
        if index + 1 < keys.len() {
            let nxt = &keys[index + 1];
            let length = nxt.frame - key.frame;
            let span = if x < fract(nxt.frame) { x.clone() } else { fract(nxt.frame) } - start.clone();
            total = total + segment_integral(a, nxt.percent.clone(), length, &key.ease, span);
        } else {
            total = total + a * (x.clone() - start);
        }
    }
    total * q.clone() / fract(100)
}

/// `speed_at`: speed in percent at record offset `x` (the curve's value, exact).
pub fn speed_at(keys: &[Key], x: Fract) -> Fract {
    for (index, key) in keys.iter().enumerate() {
        if index + 1 < keys.len() && x >= fract(keys[index + 1].frame) {
            continue;
        }
        let a = key.percent.clone();
        if index + 1 >= keys.len() || x <= fract(key.frame) {
            return a;
        }
        let nxt = &keys[index + 1];
        let mut t = (x.clone() - fract(key.frame)) / fract(nxt.frame - key.frame);
        if key.ease == "step" || a.is_zero() || nxt.percent.is_zero() {
            return a;
        }
        if key.ease == "smooth" {
            let t2 = t.clone() * t.clone();
            let t3 = t2.clone() * t.clone();
            t = fract(3) * t2 - fract(2) * t3;
        }
        return a.clone() + (nxt.percent.clone() - a) * t;
    }
    keys.last().map(|key| key.percent.clone()).unwrap_or_default()
}

fn bigint_to_i64(value: &BigInt) -> i64 {
    use std::convert::TryFrom;
    i64::try_from(value).unwrap_or_else(|_| {
        if value.sign() == Sign::Minus {
            i64::MIN
        } else {
            i64::MAX
        }
    })
}

pub fn floor_value(value: &Fract) -> i64 {
    bigint_to_i64(&value.numer().div_floor(value.denom()))
}

fn ceil_value(value: &Fract) -> i64 {
    bigint_to_i64(&value.numer().div_ceil(value.denom()))
}

/// `source_frames`: source frames a clip of `duration` record frames reads (a whole hold reads one).
pub fn source_frames(keys: &[Key], q: &Fract, duration: i64) -> i64 {
    let position = position(keys, q, fract(duration));
    ceil_value(&position).max(1)
}

/// `duration_for`: the longest record duration whose source range fits `frames` source frames (>= 1).
pub fn duration_for(keys: &[Key], q: &Fract, frames: i64) -> Option<i64> {
    let last = keys.last()?;
    if last.percent <= fract(0) {
        return None; // "the last key holds: the clip would never end"
    }
    let tail_rate = last.percent.clone() * q.clone() / fract(100);
    let head_position = position(keys, q, fract(last.frame));
    // hi = last.frame + max(2, ceil((frames - P(last.frame)) / tail_rate) + 2)
    let extra = if tail_rate.is_zero() {
        i64::MAX
    } else {
        let remainder = fract(frames) - head_position;
        let estimate = ceil_value(&((remainder / tail_rate)));
        estimate.saturating_add(2).max(2)
    };
    let mut hi = last.frame.saturating_add(extra);
    let mut lo = 1_i64;
    if position(keys, q, fract(lo)) > fract(frames) {
        return Some(1);
    }
    while lo < hi {
        // largest d with P(d) <= frames
        let mid = ((lo as i128 + hi as i128 + 1) / 2) as i64;
        if position(keys, q, fract(mid)) <= fract(frames) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    Some(lo)
}

/// `offsets`: `floor(P(k))` for record offsets `first .. first + count - 1` (source offsets, forward).
pub fn offsets(keys: &[Key], q: &Fract, first: i64, count: i64) -> Vec<i64> {
    (first..first + count)
        .map(|k| floor_value(&position(keys, q, fract(k))))
        .collect()
}

/// `constant_keys`: a constant speed as the one-key curve (percent may be a fraction: never stored).
pub fn constant_keys(speed: &Value) -> Vec<Key> {
    let s = ratio(speed);
    vec![Key {
        frame: 0,
        percent: s * fract(100),
        ease: "linear".to_string(),
    }]
}

/// `average_speed`: the clip's average speed as whole percent (>= 1 %), what readers without curves see.
pub fn average_speed(keys: &[Key], q: &Fract, duration: i64) -> Value {
    let denominator = q.clone() * fract(duration);
    let avg = if denominator.is_zero() {
        fract(0)
    } else {
        position(keys, q, fract(duration)) / denominator * fract(100)
    };
    let rounded = floor_value(&(avg + fract(1) / fract(2)));
    let pct = rounded.clamp(1, MAX_PERCENT);
    let k = gcd_i64(pct, 100);
    json!({"num": pct / k, "den": 100 / k})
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

/// `check_keys`: shape of a key list: None when valid, else the reason (`where_` prefixes it).
pub fn check_keys(keys: &Value, where_: &str) -> Option<String> {
    let Some(array) = keys.as_array() else {
        return Some(format!(
            "{where_} must be a list of 2..{MAX_KEYS} keys (one speed is retime.speed)"
        ));
    };
    if array.len() < 2 || (array.len() as i64) > MAX_KEYS {
        return Some(format!(
            "{where_} must be a list of 2..{MAX_KEYS} keys (one speed is retime.speed)"
        ));
    }
    let mut previous = -1_i64;
    for (index, key) in array.iter().enumerate() {
        let path = format!("{where_}[{index}]");
        let Some(object) = key.as_object() else {
            return Some(format!("{path} must be {{frame, percent, ease}}"));
        };
        if object.len() != 3 || !object.contains_key("frame") || !object.contains_key("percent") || !object.contains_key("ease") {
            return Some(format!("{path} must be {{frame, percent, ease}}"));
        }
        let frame = match key.get("frame").and_then(Value::as_i64) {
            Some(frame) => frame,
            None => return Some(format!("{path}.frame must be a whole frame after the previous key")),
        };
        let percent = key.get("percent").and_then(Value::as_i64);
        if frame <= previous || frame < 0 {
            return Some(format!("{path}.frame must be a whole frame after the previous key"));
        }
        if index == 0 && frame != 0 {
            return Some(format!("{path}.frame: the first key sits on the clip's first frame (0)"));
        }
        let percent = match percent {
            Some(percent) if percent == 0 || (1..=MAX_PERCENT).contains(&percent) => percent,
            _ => return Some(format!("{path}.percent must be 0 (hold) or 1..{MAX_PERCENT}")),
        };
        let _ = percent;
        let ease = key.get("ease").and_then(Value::as_str).unwrap_or("");
        if !EASES.contains(&ease) {
            return Some(format!("{path}.ease must be {}", EASES.join(" | ")));
        }
        previous = frame;
    }
    if array.last().and_then(|key| key.get("percent")).and_then(Value::as_i64) == Some(0) {
        return Some(format!("{where_}: the last key holds; a hold ends with a key that moves on"));
    }
    None
}

/// `source_map`: the absolute source frame each record frame `first ..` of a moving picture clip
/// shows (speed, curve, reverse, freeze): the one mapping every reader uses.
pub fn source_map(item: &Value, rate: &Value, first: i64, count: Option<i64>) -> Vec<i64> {
    let duration = item.get("duration_frames").and_then(Value::as_i64).unwrap_or(0);
    let count = count.unwrap_or(duration - first);
    let source_in = item.get("source_in_frame").and_then(Value::as_i64).unwrap_or(0);
    let retime = item.get("retime");
    let (keys, q) = match retime {
        None => (
            vec![Key { frame: 0, percent: fract(100), ease: "linear".to_string() }],
            q_of(
                item.get("source_rate").unwrap_or(rate),
                rate,
            ),
        ),
        Some(retime) => {
            let speed = retime.get("speed");
            let frozen = speed.and_then(|speed| speed.get("num")).and_then(Value::as_i64) == Some(0);
            if frozen && retime.get("curve").and_then(Value::as_array).map(|curve| curve.is_empty()).unwrap_or(true) {
                return vec![source_in; count.max(0) as usize];
            }
            let keys = keys_of(item).unwrap_or_else(|| constant_keys(speed.unwrap_or(&json!({"num": 1, "den": 1}))));
            (keys, q_of(item.get("source_rate").unwrap_or(rate), rate))
        }
    };
    let steps = offsets(&keys, &q, first, count);
    let reverse = retime.and_then(|retime| retime.get("reverse")).and_then(Value::as_bool) == Some(true);
    if reverse {
        let last = source_in + source_frames(&keys, &q, duration) - 1;
        steps.into_iter().map(|step| last - step).collect()
    } else {
        steps.into_iter().map(|step| source_in + step).collect()
    }
}

/// `key_rows`: each key with the source frame it lands on (for op results, the UI and the agent).
pub fn key_rows(item: &Value, rate: &Value) -> Vec<Value> {
    let Some(keys) = keys_of(item) else {
        return Vec::new();
    };
    if keys.is_empty() {
        return Vec::new();
    }
    let q = q_of(item.get("source_rate").unwrap_or(rate), rate);
    let shown = source_map(item, rate, 0, None);
    keys.iter()
        .map(|key| {
            let index = key.frame.min(shown.len() as i64 - 1).max(0) as usize;
            json!({
                "frame": key.frame,
                "percent": fract_value(&key.percent),
                "ease": key.ease,
                "source_frame": shown.get(index).copied().unwrap_or(0),
                "source_position": fraction_text(&position(&keys, &q, fract(key.frame))),
            })
        })
        .collect()
}

/// Python `Fraction.__str__`: the numerator alone when the denominator is 1, else `num/den`.
pub fn fraction_text(value: &Fract) -> String {
    if value.is_integer() {
        value.numer().to_string()
    } else {
        format!("{}/{}", value.numer(), value.denom())
    }
}

/// `normalise`: each key reduced to `{frame, percent, ease}`.
pub fn normalise(keys: &[Value]) -> Vec<Value> {
    keys.iter()
        .map(|key| {
            json!({
                "frame": key.get("frame").cloned().unwrap_or(Value::Null),
                "percent": key.get("percent").cloned().unwrap_or(Value::Null),
                "ease": key.get("ease").and_then(Value::as_str).unwrap_or("linear"),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_speed_reads_its_source_frames() {
        let item = json!({
            "duration_frames": 48,
            "source_in_frame": 0,
            "source_rate": {"num": 24, "den": 1},
            "retime": {"speed": {"num": 2, "den": 1}, "reverse": false, "sampling": "nearest"}
        });
        // 48 record frames at 200 % of 24 fps reads 96 source frames.
        assert_eq!(source_frames(&keys_of(&item).unwrap_or_else(|| constant_keys(&item["retime"]["speed"])), &q_of(&item["source_rate"], &json!({"num": 24, "den": 1})), 48), 96);
    }

    #[test]
    fn a_hold_pair_holds_then_moves() {
        // 0 % holds frames 0..10 (a 0 %-start segment contributes nothing), then 100 %.
        let keys = vec![
            Key { frame: 0, percent: fract(0), ease: "linear".into() },
            Key { frame: 10, percent: fract(100), ease: "linear".into() },
            Key { frame: 20, percent: fract(100), ease: "linear".into() },
        ];
        let q = fract(1);
        // Verified against the Python reference: P(0)=0, P(10)=0, P(20)=10, P(30)=20.
        assert_eq!(floor_value(&position(&keys, &q, fract(0))), 0);
        assert_eq!(floor_value(&position(&keys, &q, fract(10))), 0);
        assert_eq!(floor_value(&position(&keys, &q, fract(20))), 10);
        assert_eq!(floor_value(&position(&keys, &q, fract(30))), 20);
        assert_eq!(speed_at(&keys, fract(5)), fract(0));
        assert_eq!(speed_at(&keys, fract(15)), fract(100));
        assert_eq!(source_frames(&keys, &q, 30), 20);
    }
}