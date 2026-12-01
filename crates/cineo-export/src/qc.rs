//! File QC of a written movie, measured with ffprobe and ffmpeg.
//!
//! Ported from `core/dashboard/review/file_qc.py`: A/V start offset, freeze
//! and black spans, integrated loudness / true peak and stream durations.

use std::path::Path;
use std::process::Command;

use serde_json::{json, Value};

use crate::mix;
use crate::timebase::Rational;
use crate::ExportError;

pub const SCHEMA: &str = "studio.file-qc/1";
pub const OFFSET_MAX_FRAMES: f64 = 0.5;
pub const FREEZE_NOISE_DB: f64 = -60.0;
pub const FREEZE_MIN_S: f64 = 0.5;
pub const BLACK_MIN_S: f64 = 0.25;
pub const BLACK_PIXEL_TH: f64 = 0.10;
pub const BLACK_PICTURE_TH: f64 = 0.98;
pub const DURATION_MAX_FRAMES: f64 = 1.0;
pub const TRUE_PEAK_MAX_DBTP: f64 = -1.0;
pub const LOUDNESS_MIN_LUFS: f64 = -30.0;

pub fn thresholds() -> Value {
    json!({
        "offset_max_frames": OFFSET_MAX_FRAMES,
        "freeze_noise_db": FREEZE_NOISE_DB,
        "freeze_min_s": FREEZE_MIN_S,
        "black_min_s": BLACK_MIN_S,
        "black_pixel_th": BLACK_PIXEL_TH,
        "black_picture_th": BLACK_PICTURE_TH,
        "duration_max_frames": DURATION_MAX_FRAMES,
        "true_peak_max_dbtp": TRUE_PEAK_MAX_DBTP,
        "loudness_min_lufs": LOUDNESS_MIN_LUFS
    })
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct QcError {
    pub code: String,
    pub message: String,
}

impl QcError {
    pub fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
        }
    }

    pub fn as_dict(&self) -> Value {
        json!({"code": self.code, "message": self.message, "retryable": false})
    }
}

fn probe(ffprobe: &Path, path: &Path) -> Result<Value, QcError> {
    let output = Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=index,codec_type,start_time,duration,r_frame_rate,avg_frame_rate,nb_frames:format=duration,start_time",
            "-of",
            "json",
            &path.to_string_lossy(),
        ])
        .output()
        .map_err(|_| QcError::new("qc_failed", "ffmpeg could not read the file."))?;
    if !output.status.success() {
        return Err(QcError::new(
            "not_a_movie",
            "The file could not be read as a movie.",
        ));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|_| QcError::new("not_a_movie", "The file could not be read as a movie."))
}

fn number(value: Option<&Value>) -> Option<f64> {
    value.and_then(|value| {
        value
            .as_f64()
            .or_else(|| value.as_str().and_then(|text| text.parse::<f64>().ok()))
    })
}

fn rate(stream: &Value) -> Option<Rational> {
    for key in ["r_frame_rate", "avg_frame_rate"] {
        let Some(raw) = stream.get(key).and_then(Value::as_str) else {
            continue;
        };
        let Some((a, b)) = raw.split_once('/') else {
            continue;
        };
        let (Ok(num), Ok(den)) = (a.parse::<i64>(), b.parse::<i64>()) else {
            continue;
        };
        if num > 0 && den > 0 {
            return Some(Rational::new(num, den));
        }
    }
    None
}

fn frames_text(frames: f64) -> String {
    let value = (frames * 10.0).round() / 10.0;
    let text = if value.fract() == 0.0 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    };
    if text == "1" {
        "1 frame".to_string()
    } else {
        format!("{text} frames")
    }
}

fn timecode(seconds: f64, fps: f64) -> String {
    let whole = (seconds * fps).round().max(0.0) as i64;
    let base = (fps.round() as i64).max(1);
    let (seconds, frames) = (whole / base, whole % base);
    let (hours, rest) = (seconds / 3600, seconds % 3600);
    let (minutes, seconds) = (rest / 60, rest % 60);
    format!("{hours:02}:{minutes:02}:{seconds:02}:{frames:02}")
}

fn find_all(text: &str, key: &str) -> Vec<f64> {
    let mut out = Vec::new();
    let mut search = text;
    while let Some(index) = search.find(key) {
        let rest = &search[index + key.len()..];
        let rest = rest.trim_start_matches([':', '=']).trim_start();
        let end = rest
            .find(|ch: char| !(ch.is_ascii_digit() || ch == '.' || ch == '-'))
            .unwrap_or(rest.len());
        if let Ok(value) = rest[..end].parse::<f64>() {
            out.push(value);
        }
        search = &rest[end.min(rest.len())..];
    }
    out
}

fn spans(text: &str, start_key: &str, end_key: &str) -> Vec<(f64, Option<f64>)> {
    let starts = find_all(text, start_key);
    let ends = find_all(text, end_key);
    starts
        .iter()
        .enumerate()
        .map(|(index, start)| (*start, ends.get(index).copied()))
        .collect()
}

pub type Span = (f64, Option<f64>);

fn detect_spans(ffmpeg: &Path, path: &Path) -> Result<(Vec<Span>, Vec<Span>), QcError> {
    let chain = format!(
        "freezedetect=n={FREEZE_NOISE_DB}dB:d={FREEZE_MIN_S},blackdetect=d={BLACK_MIN_S}:pix_th={BLACK_PIXEL_TH}:pic_th={BLACK_PICTURE_TH}"
    );
    let output = Command::new(ffmpeg)
        .args([
            "-hide_banner",
            "-nostats",
            "-i",
            &path.to_string_lossy(),
            "-map",
            "0:v:0",
            "-vf",
            &chain,
            "-an",
            "-f",
            "null",
            "-",
        ])
        .output()
        .map_err(|_| QcError::new("qc_failed", "ffmpeg could not read the picture."))?;
    if !output.status.success() {
        return Err(QcError::new(
            "qc_failed",
            "ffmpeg could not read the picture.",
        ));
    }
    let text = String::from_utf8_lossy(&output.stderr).to_string();
    Ok((
        spans(
            &text,
            "lavfi.freezedetect.freeze_start",
            "lavfi.freezedetect.freeze_end",
        ),
        spans(&text, "black_start", "black_end"),
    ))
}

/// The QC answer for one written movie: facts, findings and ok.
pub fn check_file(path: &Path, ffmpeg: &Path, ffprobe: &Path) -> Result<Value, ExportError> {
    check_file_with_loudness(path, ffmpeg, ffprobe, true)
}

fn check_file_with_loudness(
    path: &Path,
    ffmpeg: &Path,
    ffprobe: &Path,
    measure_loudness: bool,
) -> Result<Value, ExportError> {
    let info =
        probe(ffprobe, path).map_err(|error| ExportError::new(&error.code, &error.message))?;
    let streams = info
        .get("streams")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let video = streams
        .iter()
        .find(|stream| stream.get("codec_type").and_then(Value::as_str) == Some("video"))
        .cloned()
        .ok_or_else(|| ExportError::new("no_picture", "The file has no picture."))?;
    let audio = streams
        .iter()
        .find(|stream| stream.get("codec_type").and_then(Value::as_str) == Some("audio"))
        .cloned();
    let rate = rate(&video).unwrap_or(Rational::whole(24));
    let fps = rate.as_f64();
    let format_duration = number(info.get("format").and_then(|format| format.get("duration")));
    let v_start = number(video.get("start_time")).unwrap_or(0.0);
    let v_dur = number(video.get("duration")).or(format_duration);
    let a_start = audio
        .as_ref()
        .and_then(|stream| number(stream.get("start_time")));
    let a_dur = audio
        .as_ref()
        .and_then(|stream| number(stream.get("duration")).or(format_duration));
    let mut findings: Vec<Value> = Vec::new();
    let at = |seconds: f64| {
        let frame = (((seconds - v_start) * fps).round() as i64).max(0);
        json!({
            "at_s": ((seconds - v_start) * 10_000.0).round() / 10_000.0,
            "frame": frame,
            "timecode": timecode(seconds - v_start, fps)
        })
    };
    let mut offset = Value::Null;
    let mut offset_source = Value::Null;
    if let Some(a_start) = a_start {
        let delta = a_start - v_start;
        offset_source = Value::String("file_start".to_string());
        let ms = (delta * 1000.0 * 10.0).round() / 10.0;
        let frames = (delta * fps * 100.0).round() / 100.0;
        offset = json!({"ms": ms, "frames": frames});
        if (delta * fps).abs() > OFFSET_MAX_FRAMES {
            let mut finding = at(v_start);
            finding["code"] = Value::String("av_offset".to_string());
            finding["severity"] = Value::String("warn".to_string());
            finding["ms"] = json!(ms);
            finding["frames"] = json!(frames);
            finding["source"] = Value::String("file_start".to_string());
            finding["message"] = Value::String(format!(
                "Sound {} by {} ({:.0} ms).",
                if delta > 0.0 { "late" } else { "early" },
                frames_text(frames.abs()),
                ms.abs()
            ));
            findings.push(finding);
        }
    }
    let (freezes, blacks) = detect_spans(ffmpeg, path)
        .map_err(|error| ExportError::new(&error.code, &error.message))?;
    let end = v_start + v_dur.unwrap_or(0.0);
    for (start, stop) in freezes {
        let stop = stop.unwrap_or(end);
        let mut finding = at(start);
        finding["code"] = Value::String("freeze".to_string());
        finding["severity"] = Value::String("warn".to_string());
        finding["duration_s"] = json!(((stop - start) * 1000.0).round() / 1000.0);
        finding["frames"] = json!(((stop - start) * fps).round() as i64);
        finding["message"] = Value::String(format!("Picture holds for {:.2} s.", stop - start));
        findings.push(finding);
    }
    for (start, stop) in blacks {
        let stop = stop.unwrap_or(end);
        let mut finding = at(start);
        finding["code"] = Value::String("black".to_string());
        finding["severity"] = Value::String("warn".to_string());
        finding["duration_s"] = json!(((stop - start) * 1000.0).round() / 1000.0);
        finding["frames"] = json!(((stop - start) * fps).round() as i64);
        finding["message"] = Value::String(format!("Black for {:.2} s.", stop - start));
        findings.push(finding);
    }
    let mut duration = json!({
        "video_s": v_dur.map(|value| (value * 10_000.0).round() / 10_000.0),
        "audio_s": a_dur.map(|value| (value * 10_000.0).round() / 10_000.0)
    });
    if let (Some(v_dur), Some(a_dur)) = (v_dur, a_dur) {
        let delta = a_dur - v_dur;
        duration["delta_frames"] = json!((delta * fps * 100.0).round() / 100.0);
        if (delta * fps).abs() > DURATION_MAX_FRAMES {
            let mut finding = at(v_start + v_dur.min(a_dur));
            finding["code"] = Value::String("duration_mismatch".to_string());
            finding["severity"] = Value::String("warn".to_string());
            finding["message"] = Value::String(format!(
                "Sound is {:.2} s {} than the picture.",
                delta.abs(),
                if delta > 0.0 { "longer" } else { "shorter" }
            ));
            findings.push(finding);
        }
    }
    if audio.is_none() {
        let mut finding = at(v_start);
        finding["code"] = Value::String("no_sound".to_string());
        finding["severity"] = Value::String("info".to_string());
        finding["message"] = Value::String("The file has no sound.".to_string());
        findings.push(finding);
    }
    let mut loudness = Value::Null;
    if audio.is_some() && measure_loudness {
        if let Ok(measured) = mix::measure(ffmpeg, path) {
            loudness = json!({
                "integrated_lufs": measured.get("integrated_lufs"),
                "true_peak_dbtp": measured.get("true_peak_dbtp")
            });
            let peak = measured.get("true_peak_dbtp").and_then(Value::as_f64);
            let lufs = measured.get("integrated_lufs").and_then(Value::as_f64);
            if peak.is_some_and(|peak| peak > TRUE_PEAK_MAX_DBTP) {
                let mut finding = at(v_start);
                finding["code"] = Value::String("true_peak".to_string());
                finding["severity"] = Value::String("warn".to_string());
                finding["dbtp"] = json!(peak);
                finding["message"] = Value::String(format!(
                    "True peak {:+.1} dBTP is above {:+.1} dBTP.",
                    peak.unwrap_or(0.0),
                    TRUE_PEAK_MAX_DBTP
                ));
                findings.push(finding);
            }
            if lufs.is_none_or(|lufs| lufs < LOUDNESS_MIN_LUFS) {
                let mut finding = at(v_start);
                finding["code"] = Value::String("quiet".to_string());
                finding["severity"] = Value::String("warn".to_string());
                finding["lufs"] = json!(lufs);
                finding["message"] = Value::String(match lufs {
                    None => "The sound is silent.".to_string(),
                    Some(lufs) => format!(
                        "Integrated loudness {lufs:.1} LUFS is below {LOUDNESS_MIN_LUFS:.0} LUFS."
                    ),
                });
                findings.push(finding);
            }
        }
    }
    findings.sort_by(|a, b| {
        let left = a.get("at_s").and_then(Value::as_f64).unwrap_or(0.0);
        let right = b.get("at_s").and_then(Value::as_f64).unwrap_or(0.0);
        left.partial_cmp(&right)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                a.get("code")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .cmp(b.get("code").and_then(Value::as_str).unwrap_or(""))
            })
    });
    let blocking = findings
        .iter()
        .filter(|finding| finding.get("severity").and_then(Value::as_str) != Some("info"))
        .count();
    Ok(json!({
        "schema": SCHEMA,
        "ok": blocking == 0,
        "fps": (fps * 1000.0).round() / 1000.0,
        "offset": offset,
        "offset_source": offset_source,
        "duration": duration,
        "loudness": loudness,
        "findings": findings,
        "thresholds": thresholds()
    }))
}
