//! Re-cut pauses of a take without re-speaking it, ported from
//! `core/dashboard/voice/takecut.py`.
//!
//! The take's words carry times. A pause is the gap between two words. `plan`
//! turns the asked pause lengths into pieces of the source and digital silence;
//! `splice` applies the plan to 16-bit PCM with a 4 ms fade at every join.

use serde_json::{json, Value};

pub const MAX_PAUSE_SECONDS: f64 = 10.0;
pub const FADE_SECONDS: f64 = 0.004;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakeCutError {
    pub code: String,
    pub message: String,
}

impl TakeCutError {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for TakeCutError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for TakeCutError {}

fn seconds(value: Option<&Value>, where_: &str) -> Result<f64, TakeCutError> {
    let Some(value) = value else {
        return Err(TakeCutError::new(
            "invalid_pauses",
            format!("{where_} must be 0 to {MAX_PAUSE_SECONDS} seconds"),
        ));
    };
    let Some(number) = value.as_f64() else {
        return Err(TakeCutError::new(
            "invalid_pauses",
            format!("{where_} must be 0 to {MAX_PAUSE_SECONDS} seconds"),
        ));
    };
    if value.is_boolean() || !number.is_finite() || !(0.0..=MAX_PAUSE_SECONDS).contains(&number) {
        return Err(TakeCutError::new(
            "invalid_pauses",
            format!("{where_} must be 0 to {MAX_PAUSE_SECONDS} seconds"),
        ));
    }
    Ok(number)
}

/// Words in time order with start <= end (raises when there are none to cut between).
pub fn clean_words(words: Option<&Value>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for item in words.and_then(Value::as_array).into_iter().flatten() {
        let Some(object) = item.as_object() else {
            continue;
        };
        let (Some(start_value), Some(end_value)) = (object.get("start"), object.get("end")) else {
            continue;
        };
        if start_value.is_boolean() || end_value.is_boolean() {
            continue;
        }
        let (Some(start), Some(end)) = (start_value.as_f64(), end_value.as_f64()) else {
            continue;
        };
        if !start.is_finite() || !end.is_finite() {
            continue;
        }
        let start = start.max(0.0);
        out.push(json!({
            "w": object.get("w").and_then(Value::as_str).unwrap_or("").chars().take(80).collect::<String>(),
            "start": start,
            "end": end.max(start)
        }));
    }
    out.sort_by(|left, right| {
        left["start"]
            .as_f64()
            .unwrap_or(0.0)
            .partial_cmp(&right["start"].as_f64().unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    for index in 1..out.len() {
        let (left, right) = out.split_at_mut(index);
        let end = left[index - 1]["end"].as_f64().unwrap_or(0.0);
        if right[0]["start"].as_f64().unwrap_or(0.0) < end {
            right[0]["start"] = Value::from(end);
            let end = right[0]["end"].as_f64().unwrap_or(0.0).max(end);
            right[0]["end"] = Value::from(end);
        }
    }
    out
}

/// The pause after each word but the last (seconds, 3 decimals).
pub fn pauses_of(words: &[Value]) -> Vec<f64> {
    words
        .windows(2)
        .map(|pair| {
            round_places(
                (pair[1]["start"].as_f64().unwrap_or(0.0) - pair[0]["end"].as_f64().unwrap_or(0.0))
                    .max(0.0),
                3,
            )
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq)]
pub enum Piece {
    Keep(f64, f64),
    Silence(f64),
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub pieces: Vec<Piece>,
    pub words: Vec<Value>,
    pub pauses_before: Vec<f64>,
    pub pauses_after: Vec<f64>,
    pub end_before: f64,
    pub end_after: f64,
    pub seconds: f64,
}

/// `{pieces, words, pauses_before, pauses_after, seconds}` from the reference.
/// `gaps` sets the pause after word `index`; `max_pause` shortens every longer
/// pause; `end_pause` sets the sound after the last word.
pub fn plan(
    words: Option<&Value>,
    total_seconds: f64,
    gaps: &serde_json::Map<String, Value>,
    max_pause: Option<f64>,
    end_pause: Option<f64>,
) -> Result<Plan, TakeCutError> {
    let timed = clean_words(words);
    if timed.len() < 2 && end_pause.is_none() {
        return Err(TakeCutError::new(
            "no_words",
            "The take needs word timings with at least two words",
        ));
    }
    if timed.is_empty() {
        return Err(TakeCutError::new(
            "no_words",
            "The take has no word timings yet",
        ));
    }
    let total = total_seconds;
    let before = pauses_of(&timed);
    let mut wanted = before.clone();
    if let Some(cap) = max_pause {
        let cap = seconds(Some(&Value::from(cap)), "max_pause")?;
        wanted = wanted.into_iter().map(|gap| gap.min(cap)).collect();
    }
    for (key, value) in gaps {
        let index: i64 = key.trim().parse().map_err(|_| {
            TakeCutError::new(
                "invalid_pauses",
                "a pause is named by the index of the word before it",
            )
        })?;
        if index < 0 || index as usize >= before.len() {
            return Err(TakeCutError::new(
                "invalid_pauses",
                format!(
                    "pause {index} does not exist (the take has {})",
                    before.len()
                ),
            ));
        }
        wanted[index as usize] = seconds(Some(value), &format!("pause {index}"))?;
    }
    let wanted: Vec<f64> = wanted.into_iter().map(|gap| round_places(gap, 3)).collect();
    let tail_before = (total - timed.last().unwrap()["end"].as_f64().unwrap_or(0.0)).max(0.0);
    let tail = match end_pause {
        Some(value) => seconds(Some(&Value::from(value)), "end_pause")?,
        None => tail_before,
    };
    if wanted == before && (tail - tail_before).abs() < 0.0005 {
        return Err(TakeCutError::new(
            "nothing_to_cut",
            "Those are the pauses the take already has",
        ));
    }
    let mut pieces: Vec<Piece> = Vec::new();
    let mut cursor = 0.0;
    let mut shift = 0.0;
    let mut moved = vec![timed[0].clone()];
    for index in 0..before.len() {
        let gap = before[index];
        let wanted_gap = wanted[index];
        let end_i = timed[index]["end"].as_f64().unwrap_or(0.0);
        let start_next = timed[index + 1]["start"].as_f64().unwrap_or(0.0);
        if wanted_gap <= gap {
            pieces.push(Piece::Keep(cursor, end_i + wanted_gap / 2.0));
            cursor = start_next - wanted_gap / 2.0;
        } else {
            let middle = end_i + gap / 2.0;
            pieces.push(Piece::Keep(cursor, middle));
            pieces.push(Piece::Silence(wanted_gap - gap));
            cursor = middle;
        }
        shift += wanted_gap - gap;
        let mut word = timed[index + 1].clone();
        word["start"] = Value::from(round_places(
            word["start"].as_f64().unwrap_or(0.0) + shift,
            3,
        ));
        word["end"] = Value::from(round_places(word["end"].as_f64().unwrap_or(0.0) + shift, 3));
        moved.push(word);
    }
    let last_end = timed.last().unwrap()["end"].as_f64().unwrap_or(0.0);
    if tail <= tail_before {
        pieces.push(Piece::Keep(cursor, last_end + tail));
    } else {
        pieces.push(Piece::Keep(cursor, total));
        pieces.push(Piece::Silence(tail - tail_before));
    }
    pieces.retain(|piece| match piece {
        Piece::Silence(_) => true,
        Piece::Keep(start, end) => end - start > 1e-6,
    });
    let seconds = pieces
        .iter()
        .map(|piece| match piece {
            Piece::Silence(value) => *value,
            Piece::Keep(start, end) => end - start,
        })
        .sum();
    Ok(Plan {
        pieces,
        words: moved,
        pauses_before: before,
        pauses_after: wanted,
        end_before: round_places(tail_before, 3),
        end_after: round_places(tail, 3),
        seconds: round_places(seconds, 3),
    })
}

/// Apply a plan to interleaved 16-bit PCM; a short fade where two pieces meet.
#[allow(clippy::chunks_exact_to_as_chunks)]
pub fn splice(pcm: &[u8], sample_rate: u32, channels: usize, pieces: &[Piece]) -> Vec<u8> {
    if channels == 0 {
        return Vec::new();
    }
    let usable = pcm.len() - pcm.len() % (2 * channels);
    let samples: Vec<i16> = pcm[..usable]
        .chunks_exact(2)
        .map(|bytes| i16::from_le_bytes([bytes[0], bytes[1]]))
        .collect();
    let frames = samples.len() / channels;
    let fade = ((FADE_SECONDS * sample_rate as f64).round() as usize).max(1);
    let mut out: Vec<i16> = Vec::new();
    for (index, piece) in pieces.iter().enumerate() {
        match piece {
            Piece::Silence(seconds) => {
                let count = (seconds * sample_rate as f64).round() as usize;
                out.extend(std::iter::repeat_n(0_i16, count.saturating_mul(channels)));
            }
            Piece::Keep(start, end) => {
                let a = ((start * sample_rate as f64).round() as usize).min(frames);
                let b = ((end * sample_rate as f64).round() as usize)
                    .max(a)
                    .min(frames);
                let mut chunk: Vec<i16> = samples[a * channels..b * channels].to_vec();
                let count = b - a;
                if index > 0 {
                    for frame in 0..fade.min(count) {
                        for channel in 0..channels {
                            let at = frame * channels + channel;
                            chunk[at] = ((chunk[at] as i64 * frame as i64) / fade as i64) as i16;
                        }
                    }
                }
                if index + 1 < pieces.len() {
                    for frame in 0..fade.min(count) {
                        let at = (count - 1 - frame) * channels;
                        for channel in 0..channels {
                            chunk[at + channel] =
                                ((chunk[at + channel] as i64 * frame as i64) / fade as i64) as i16;
                        }
                    }
                }
                out.extend(chunk);
            }
        }
    }
    let mut bytes = Vec::with_capacity(out.len() * 2);
    for sample in out {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

fn round_places(value: f64, places: usize) -> f64 {
    if !value.is_finite() {
        return value;
    }
    format!("{value:.places$}").parse::<f64>().unwrap_or(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn words() -> Value {
        json!([
            {"w": "one", "start": 0.0, "end": 0.5},
            {"w": "two", "start": 1.0, "end": 1.5}
        ])
    }

    #[test]
    fn clean_words_orders_and_removes_overlap() {
        let cleaned = clean_words(Some(&json!([
            {"w": "b", "start": 0.75, "end": 0.9},
            {"w": "a", "start": 0.0, "end": 0.8}
        ])));
        assert_eq!(cleaned[0]["w"], "a");
        assert_eq!(cleaned[1]["start"], 0.8);
        assert_eq!(cleaned[1]["end"], 0.9);
    }

    #[test]
    fn a_shortened_pause_removes_half_from_each_side() {
        let plan = plan(
            Some(&words()),
            2.0,
            &serde_json::Map::new(),
            Some(0.2),
            None,
        )
        .unwrap();
        assert_eq!(plan.pauses_before, vec![0.5]);
        assert_eq!(plan.pauses_after, vec![0.2]);
        assert_eq!(plan.pieces.len(), 2);
        assert_eq!(plan.words[1]["start"], 0.7);
        assert_eq!(plan.words[1]["end"], 1.2);
    }

    #[test]
    fn unchanged_pauses_are_refused() {
        let error = plan(Some(&words()), 2.0, &serde_json::Map::new(), None, None).unwrap_err();
        assert_eq!(error.code, "nothing_to_cut");
    }

    #[test]
    fn splice_keeps_channels_and_fades_joins() {
        let pcm = vec![100_u8, 0, 100, 0, 100, 0, 100, 0];
        let spliced = splice(
            &pcm,
            1000,
            1,
            &[Piece::Keep(0.0, 0.002), Piece::Silence(0.001)],
        );
        assert_eq!(spliced.len(), 2 * 3);
        assert_eq!(spliced, vec![25, 0, 0, 0, 0, 0]);
    }
}
