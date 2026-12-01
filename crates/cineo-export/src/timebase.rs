//! Rational time: frame <-> seconds, FCPXML time strings, SMPTE timecode.
//!
//! Ported from `core/dashboard/timeline_export/timebase.py`. Integer frames and
//! rational rates only; seconds appear at the ffmpeg edge.

use serde_json::Value;

use crate::ExportError;

/// An exact rational number (frames per second or seconds).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Rational {
    pub num: i64,
    pub den: i64,
}

fn gcd(mut a: i64, mut b: i64) -> i64 {
    a = a.abs();
    b = b.abs();
    while b != 0 {
        let rest = a % b;
        a = b;
        b = rest;
    }
    a.max(1)
}

impl Rational {
    pub fn new(num: i64, den: i64) -> Self {
        if den < 0 {
            Self {
                num: -num,
                den: -den,
            }
        } else {
            let divisor = gcd(num, den);
            Self {
                num: num / divisor,
                den: den / divisor,
            }
        }
    }

    pub fn whole(value: i64) -> Self {
        Self { num: value, den: 1 }
    }

    pub fn from_value(value: &Value) -> Option<Self> {
        match value {
            Value::Number(number) => number.as_i64().filter(|value| *value > 0).map(Self::whole),
            Value::Object(map) => {
                let num = map.get("num").and_then(Value::as_i64)?;
                let den = map.get("den").and_then(Value::as_i64).unwrap_or(1);
                if num <= 0 || den <= 0 {
                    return None;
                }
                Some(Self::new(num, den))
            }
            _ => None,
        }
    }

    pub fn rate(value: &Value, where_: &str) -> Result<Self, ExportError> {
        let rate = Self::from_value(value).ok_or_else(|| {
            ExportError::new(
                "invalid_timeline",
                &format!("{where_} must be a rational rate {{num, den}}."),
            )
        })?;
        if rate.as_f64() > 1000.0 {
            return Err(ExportError::new(
                "invalid_timeline",
                &format!("{where_} is outside 0-1000 frames per second."),
            ));
        }
        Ok(rate)
    }

    pub fn as_f64(self) -> f64 {
        self.num as f64 / self.den as f64
    }

    pub fn to_value(self) -> Value {
        serde_json::json!({"num": self.num, "den": self.den})
    }

    pub fn plus(self, other: Self) -> Self {
        Self::new(
            self.num * other.den + other.num * self.den,
            self.den * other.den,
        )
    }

    pub fn minus(self, other: Self) -> Self {
        Self::new(
            self.num * other.den - other.num * self.den,
            self.den * other.den,
        )
    }

    pub fn times(self, other: Self) -> Self {
        Self::new(self.num * other.num, self.den * other.den)
    }

    pub fn over(self, other: Self) -> Self {
        Self::new(self.num * other.den, self.den * other.num)
    }

    /// `round(self)` half away from zero (the rates and positions used here are positive).
    pub fn round(self) -> i64 {
        let value = self.num as i128 * 2 + self.den as i128;
        (value / (2 * self.den as i128)) as i64
    }

    /// `floor(self)` for the positive values the catalog uses.
    pub fn floor(self) -> i64 {
        self.num.div_euclid(self.den)
    }

    /// `ceil(self)` for the positive values the catalog uses.
    pub fn ceil(self) -> i64 {
        -(-self.num).div_euclid(self.den)
    }

    pub fn is_drop_rate(self) -> bool {
        self == Self::new(30000, 1001) || self == Self::new(60000, 1001)
    }

    pub fn timecode_base(self) -> i64 {
        (self.num + self.den - 1) / self.den
    }
}

pub fn seconds(frames: i64, rate: Rational) -> Rational {
    Rational::new(frames, 1).over(rate)
}

/// Frames at `rate` as FCPXML rational seconds: `N*den/num s`, never a decimal.
pub fn fcpx_time(frames: i64, rate: Rational) -> String {
    if frames == 0 {
        return "0s".to_string();
    }
    let numerator = frames * rate.den;
    let denominator = rate.num;
    if denominator == 1 {
        format!("{numerator}s")
    } else {
        format!("{numerator}/{denominator}s")
    }
}

pub fn fcpx_seconds(value: Rational) -> String {
    if value.num == 0 {
        "0s".to_string()
    } else if value.den == 1 {
        format!("{}s", value.num)
    } else {
        format!("{}/{}s", value.num, value.den)
    }
}

pub fn ffmpeg_seconds(value: Rational) -> String {
    format!("{:.9}", value.as_f64())
}

pub fn ffmpeg_rate(rate: Rational) -> String {
    format!("{}/{}", rate.num, rate.den)
}

fn dropped(rate: Rational) -> i64 {
    (rate.timecode_base() as f64 / 15.0).round() as i64
}

/// SMPTE timecode: non-drop `HH:MM:SS:FF`; drop-frame at 29.97 / 59.94.
pub fn timecode(frame: i64, rate: Rational, drop: bool) -> Result<String, ExportError> {
    if frame < 0 {
        return Err(ExportError::new(
            "invalid_timeline",
            "A timecode cannot be negative.",
        ));
    }
    let base = rate.timecode_base().max(1);
    let mut frame = frame;
    let mut separator = ":";
    if drop && rate.is_drop_rate() {
        let d = dropped(rate);
        let per_minute = base * 60 - d;
        let per_ten = per_minute * 10 + d;
        let tens = frame / per_ten;
        let rest = frame % per_ten;
        frame += 9 * d * tens
            + if rest >= d {
                d * ((rest - d) / per_minute)
            } else {
                0
            };
        separator = ";";
    }
    let ff = frame % base;
    let total_seconds = frame / base;
    Ok(format!(
        "{:02}:{:02}:{:02}{separator}{:02}",
        total_seconds / 3600 % 24,
        total_seconds / 60 % 60,
        total_seconds % 60,
        ff
    ))
}

/// Read `HH:MM:SS:FF` (non-drop) or `HH:MM:SS;FF` (drop frame) back to frames.
pub fn timecode_frames(text: &str, rate: Rational) -> Option<i64> {
    let drop = text.contains(';');
    let parts: Vec<i64> = text
        .replace(';', ":")
        .split(':')
        .map(|part| part.trim().parse::<i64>().ok())
        .collect::<Option<Vec<_>>>()?;
    if parts.len() != 4 {
        return None;
    }
    let base = rate.timecode_base().max(1);
    let mut frames = ((parts[0] * 60 + parts[1]) * 60 + parts[2]) * base + parts[3];
    if drop && rate.is_drop_rate() {
        let minutes = parts[0] * 60 + parts[1];
        frames -= dropped(rate) * (minutes - minutes / 10);
    }
    Some(frames)
}

impl std::fmt::Display for Rational {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.den == 1 {
            write!(formatter, "{}", self.num)
        } else {
            write!(formatter, "{}/{}", self.num, self.den)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rationals_normalize_and_convert() {
        assert_eq!(Rational::new(48, 2), Rational::whole(24));
        assert_eq!(Rational::new(30000, 1001).as_f64(), 29.97002997002997);
        assert_eq!(Rational::new(1, 2).round(), 1);
        assert_eq!(Rational::new(3, 2).ceil(), 2);
    }

    #[test]
    fn timecodes_match_smpte() {
        assert_eq!(
            timecode(86400, Rational::whole(24), false).unwrap(),
            "01:00:00:00"
        );
        assert_eq!(
            timecode_frames("01:00:00:00", Rational::whole(24)).unwrap(),
            86400
        );
        assert_eq!(
            timecode(1800, Rational::new(30000, 1001), true).unwrap(),
            "00:01:00;02"
        );
    }

    #[test]
    fn fcpx_times_are_rational() {
        assert_eq!(fcpx_time(240, Rational::new(24000, 1001)), "240240/24000s");
        assert_eq!(fcpx_time(0, Rational::whole(24)), "0s");
    }
}
