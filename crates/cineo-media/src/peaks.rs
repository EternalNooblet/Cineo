//! Media waveform peaks: ffmpeg decode to f32le and min/max per bucket,
//! ported from `core/dashboard/routes/media/sound_1.py`.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{json, Value};

use crate::probe::{locate, probe_sound, round_digits, ProbeError};

const MAX_SECONDS: u32 = 1800;
const CHUNK_BYTES: usize = 1 << 20;

fn bounds(total: u64, buckets: usize) -> Vec<(u64, u64)> {
    (0..buckets)
        .map(|index| {
            let start = index as u64 * total / buckets as u64;
            let end = (((index + 1) as u64 * total) / buckets as u64).max(start + 1);
            (start, end.min(total))
        })
        .collect()
}

fn decode_pass(
    path: &Path,
    total_frames: u64,
    buckets: usize,
    channels: u32,
) -> Result<(Vec<(f64, f64)>, u64), ProbeError> {
    let mut child = Command::new(locate("ffmpeg"))
        .args([
            "-v",
            "error",
            "-i",
            &path.to_string_lossy(),
            "-map",
            "0:a:0",
            "-t",
            &MAX_SECONDS.to_string(),
            "-f",
            "f32le",
            "-acodec",
            "pcm_f32le",
            "-",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| {
            ProbeError::new(
                "unavailable",
                "ffmpeg/ffprobe is not available at the configured path.",
            )
        })?;
    let Some(mut stdout) = child.stdout.take() else {
        return Err(ProbeError::new("decode", "the sound could not be decoded"));
    };
    let ranges = bounds(total_frames, buckets);
    let mut peaks = vec![(0.0_f64, 0.0_f64); buckets];
    let mut seen = vec![false; buckets];
    let mut bucket = 0_usize;
    let mut carry: Vec<u8> = Vec::new();
    let mut frames = 0_u64;
    let mut in_frame = 0_u32;
    let mut frame_min = f64::INFINITY;
    let mut frame_max = f64::NEG_INFINITY;
    let mut buffer = vec![0_u8; CHUNK_BYTES];
    loop {
        let read = stdout
            .read(&mut buffer)
            .map_err(|_| ProbeError::new("decode", "the sound could not be decoded"))?;
        if read == 0 {
            break;
        }
        carry.extend_from_slice(&buffer[..read]);
        let usable = carry.len() - carry.len() % 4;
        let mut offset = 0;
        while offset < usable {
            let sample = f32::from_le_bytes([
                carry[offset],
                carry[offset + 1],
                carry[offset + 2],
                carry[offset + 3],
            ]) as f64;
            offset += 4;
            frame_min = frame_min.min(sample);
            frame_max = frame_max.max(sample);
            in_frame += 1;
            if in_frame == channels {
                while bucket + 1 < ranges.len() && frames >= ranges[bucket].1 {
                    bucket += 1;
                }
                if frames < total_frames && bucket < buckets {
                    let (start, end) = ranges[bucket];
                    if frames >= start && frames < end {
                        if !seen[bucket] {
                            peaks[bucket] = (frame_min, frame_max);
                            seen[bucket] = true;
                        } else {
                            peaks[bucket].0 = peaks[bucket].0.min(frame_min);
                            peaks[bucket].1 = peaks[bucket].1.max(frame_max);
                        }
                    }
                }
                frames += 1;
                in_frame = 0;
                frame_min = f64::INFINITY;
                frame_max = f64::NEG_INFINITY;
            }
        }
        carry.drain(..usable);
    }
    let _ = child.wait();
    Ok((peaks, frames))
}

pub fn media_peaks(path: &Path, buckets: usize) -> Result<Value, ProbeError> {
    let facts = probe_sound(path)?;
    let rate = facts
        .get("sample_rate")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    let channels = facts.get("channels").and_then(Value::as_u64).unwrap_or(0) as u32;
    if rate < 1 || channels < 1 {
        return Err(ProbeError::new(
            "no_sound",
            "No sound could be read from this file.",
        ));
    }
    let sample_frames = facts.get("samples").and_then(Value::as_u64).unwrap_or(0);
    let total_frames = if sample_frames > 0 {
        sample_frames
    } else {
        let seconds = facts.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
        (seconds * rate as f64).round() as u64
    };
    if total_frames == 0 {
        return Ok(json!({
            "item_id": facts.get("item_id").cloned().unwrap_or(Value::Null),
            "samples": 0,
            "sample_rate": rate,
            "channels": channels,
            "duration_seconds": 0.0,
            "buckets": 0,
            "peaks": []
        }));
    }
    let (first, actual) = decode_pass(path, total_frames, buckets, channels)?;
    let (peaks, total) = if actual == total_frames {
        (first, total_frames)
    } else {
        let (second, _) = decode_pass(path, actual, buckets, channels)?;
        (second, actual)
    };
    let peaks: Vec<Value> = peaks
        .into_iter()
        .map(|(min, max)| json!([round_digits(min, 4), round_digits(max, 4)]))
        .collect();
    Ok(json!({
        "item_id": facts.get("item_id").cloned().unwrap_or(Value::Null),
        "samples": total,
        "sample_rate": rate,
        "channels": channels,
        "duration_seconds": round_digits(total as f64 / rate as f64, 3),
        "buckets": peaks.len(),
        "peaks": peaks
    }))
}
