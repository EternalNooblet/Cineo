//! The voice take runner helpers: a clip cut to IN/OUT, a gain for listening,
//! the measured facts, and the naming rules, ported from
//! `core/dashboard/voice/runner.py` and the audible part of
//! `core/dashboard/timeline/footage.py`.

use std::path::{Path, PathBuf};
use std::process::Command;

use regex::Regex;
use serde_json::{json, Value};

pub const TAKE_SUFFIX: &str = ".flac";
pub const POLL_SECONDS: f64 = 1.0;
pub const TAKE_TIMEOUT_SECONDS: f64 = 1800.0;

pub const DESCRIPTION_WORDS_REASON: &str = "Voice description not understood: the voice model takes only these words, comma separated: gender (male, female), age (child, teenager, young adult, middle-aged, elderly), pitch (very low pitch, low pitch, moderate pitch, high pitch, very high pitch), style (whisper), English accent (american, australian, british, canadian, chinese, indian, japanese, korean, portuguese, russian accent) or Chinese dialect (\u{6cb3}\u{5357}\u{8bdd}, \u{9655}\u{897f}\u{8bdd}, \u{56db}\u{5ddd}\u{8bdd}, \u{8d35}\u{5dde}\u{8bdd}, \u{4e91}\u{5357}\u{8bdd}, \u{6842}\u{6797}\u{8bdd}, \u{6d4e}\u{5357}\u{8bdd}, \u{77f3}\u{5bb6}\u{5e84}\u{8bdd}, \u{7518}\u{8083}\u{8bdd}, \u{5b81}\u{590f}\u{8bdd}, \u{9752}\u{5c9b}\u{8bdd}, \u{4e1c}\u{5317}\u{8bdd}), e.g. female, young adult, low pitch, british accent.";
pub const DESCRIPTION_WORDS_SHORT: &str = "Voice description not understood: the voice model takes only gender, age, pitch, style (whisper), English accent or Chinese dialect words, comma separated (e.g. female, young adult, low pitch, british accent); the take names every word.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceRunError {
    pub message: String,
}

impl VoiceRunError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for VoiceRunError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for VoiceRunError {}

pub fn safe_name(text: &str, limit: usize) -> String {
    let keep: String = text
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() || matches!(ch, ' ' | '-' | '_') {
                ch
            } else {
                ' '
            }
        })
        .collect();
    let joined = keep.split_whitespace().collect::<Vec<_>>().join("-");
    let joined: String = joined.chars().take(limit).collect();
    if joined.is_empty() {
        "line".to_string()
    } else {
        joined
    }
}

pub fn cut_clip(
    source: &Path,
    start: f64,
    end: Option<f64>,
    ffmpeg: &Path,
    scratch: &Path,
) -> Result<Vec<u8>, VoiceRunError> {
    std::fs::create_dir_all(scratch)
        .map_err(|_| VoiceRunError::new("The voice clip could not be read"))?;
    let output = scratch.join(format!("clip-{}.wav", uuid::Uuid::new_v4().simple()));
    let mut command = Command::new(ffmpeg);
    command
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .arg("-ss")
        .arg(format!("{start:.3}"))
        .arg("-i")
        .arg(source);
    if let Some(end) = end {
        command
            .arg("-t")
            .arg(format!("{:.3}", (end - start).max(0.0)));
    }
    command
        .arg("-map")
        .arg("0:a:0")
        .arg("-c:a")
        .arg("pcm_s16le")
        .arg(&output);
    let done = command.output();
    let result = (|| {
        let done = done.map_err(|_| VoiceRunError::new("The voice clip could not be read"))?;
        let size = std::fs::metadata(&output)
            .map(|meta| meta.len())
            .unwrap_or(0);
        if !done.status.success() || size <= 44 {
            return Err(VoiceRunError::new("The voice clip could not be read"));
        }
        std::fs::read(&output).map_err(|_| VoiceRunError::new("The voice clip could not be read"))
    })();
    let _ = std::fs::remove_file(&output);
    result
}

pub fn apply_gain(
    path: &Path,
    gain_db: f64,
    ffmpeg: &Path,
    scratch: &Path,
) -> Result<Vec<u8>, VoiceRunError> {
    if gain_db.abs() < 0.05 {
        return std::fs::read(path).map_err(|_| VoiceRunError::new("The take could not be read"));
    }
    std::fs::create_dir_all(scratch)
        .map_err(|_| VoiceRunError::new("The take could not be read"))?;
    let output = scratch.join(format!("gain-{}.flac", uuid::Uuid::new_v4().simple()));
    let done = Command::new(ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(path)
        .arg("-af")
        .arg(format!("volume={gain_db:.2}dB"))
        .arg(&output)
        .output();
    let result = (|| {
        let done = done.map_err(|_| VoiceRunError::new("The take could not be read"))?;
        if !done.status.success() || !output.is_file() {
            return Err(VoiceRunError::new("The take could not be read"));
        }
        std::fs::read(&output).map_err(|_| VoiceRunError::new("The take could not be read"))
    })();
    let _ = std::fs::remove_file(&output);
    result
}

fn sound_stream(path: &Path, ffprobe: &Path) -> Result<(u32, u32, String), VoiceRunError> {
    let output = Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=sample_rate,channels,codec_name",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .map_err(|_| VoiceRunError::new("The take could not be read"))?;
    if !output.status.success() {
        return Err(VoiceRunError::new("The take could not be read"));
    }
    let payload: Value = serde_json::from_slice(&output.stdout)
        .map_err(|_| VoiceRunError::new("The take could not be read"))?;
    let stream = payload
        .get("streams")
        .and_then(Value::as_array)
        .and_then(|streams| streams.first())
        .ok_or_else(|| VoiceRunError::new("The take could not be read"))?;
    let rate = stream
        .get("sample_rate")
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(0);
    let channels = stream.get("channels").and_then(Value::as_u64).unwrap_or(0) as u32;
    let codec = stream
        .get("codec_name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .chars()
        .take(40)
        .collect::<String>();
    if rate < 1000 || channels < 1 {
        return Err(VoiceRunError::new("The take could not be read"));
    }
    Ok((rate, channels, codec))
}

fn rounded(value: Option<f64>) -> Value {
    value
        .filter(|value| value.is_finite())
        .map(|value| json!(round_places(value, 1)))
        .unwrap_or(Value::Null)
}

fn round_places(value: f64, places: usize) -> f64 {
    format!("{value:.places$}").parse::<f64>().unwrap_or(value)
}

/// The reference's `probe_audio`: decoded samples, header facts and EBU R128
/// loudness from one ffmpeg decode.
pub fn measure(path: &Path, ffprobe: &Path, ffmpeg: &Path) -> Result<Value, VoiceRunError> {
    let (sample_rate, channels, codec) = sound_stream(path, ffprobe)?;
    let output = Command::new(ffmpeg)
        .args([
            "-hide_banner",
            "-nostats",
            "-i",
        ])
        .arg(path)
        .args([
            "-map",
            "0:a:0",
            "-af",
            "astats=measure_perchannel=none:measure_overall=Number_of_samples,ebur128=peak=true:framelog=quiet",
            "-f",
            "null",
            "-",
        ])
        .output()
        .map_err(|_| VoiceRunError::new("The take could not be read"))?;
    let text = String::from_utf8_lossy(&output.stderr).to_string();
    if !output.status.success() || !text.contains("Summary:") {
        return Err(VoiceRunError::new("The take could not be read"));
    }
    let samples = Regex::new(r"Number of samples:\s+(\d+)")
        .expect("samples regex")
        .captures_iter(&text)
        .last()
        .and_then(|captures| captures.get(1))
        .and_then(|value| value.as_str().parse::<u64>().ok())
        .unwrap_or(0);
    if samples < 1 {
        return Err(VoiceRunError::new("The take could not be read"));
    }
    let summary = &text[text.rfind("Summary:").unwrap_or(0)..];
    let lufs = Regex::new(r"I:\s+(-?[\d.]+|-inf) LUFS")
        .expect("lufs regex")
        .captures(summary)
        .and_then(|captures| captures.get(1))
        .and_then(|value| value.as_str().parse::<f64>().ok())
        .filter(|value| *value > -70.0);
    let peak = Regex::new(r"Peak:\s+(-?[\d.]+|-inf) dBFS")
        .expect("peak regex")
        .captures(summary)
        .and_then(|captures| captures.get(1))
        .and_then(|value| value.as_str().parse::<f64>().ok());
    let lra = Regex::new(r"LRA:\s+(-?[\d.]+|-inf) LU\b")
        .expect("lra regex")
        .captures(summary)
        .and_then(|captures| captures.get(1))
        .and_then(|value| value.as_str().parse::<f64>().ok());
    let seconds = round_places(samples as f64 / sample_rate as f64, 3);
    Ok(json!({
        "seconds": seconds,
        "loudness": {
            "integrated_lufs": rounded(lufs),
            "true_peak_dbtp": rounded(peak),
            "lra_lu": rounded(lra)
        },
        "sample_rate": sample_rate,
        "channels": channels,
        "samples": samples,
        "codec": codec
    }))
}

pub fn audio_suffix(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .is_some_and(|suffix| {
            matches!(
                suffix.as_str(),
                "wav" | "mp3" | "flac" | "opus" | "ogg" | "oga" | "m4a" | "aac"
            )
        })
}

pub fn file_sha256(path: &Path) -> Result<String, VoiceRunError> {
    use sha2::{Digest, Sha256};
    let bytes =
        std::fs::read(path).map_err(|_| VoiceRunError::new("The file could not be read"))?;
    Ok(hex::encode(Sha256::digest(bytes)))
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), VoiceRunError> {
    let Some(parent) = path.parent() else {
        return Err(VoiceRunError::new("The take could not be written"));
    };
    std::fs::create_dir_all(parent)
        .map_err(|_| VoiceRunError::new("The take could not be written"))?;
    let temporary = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("take"),
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(&temporary, bytes)
        .map_err(|_| VoiceRunError::new("The take could not be written"))?;
    match std::fs::rename(&temporary, path) {
        Ok(()) => Ok(()),
        Err(_) => {
            let _ = std::fs::remove_file(&temporary);
            Err(VoiceRunError::new("The take could not be written"))
        }
    }
}

/// `runner.match_gains`: one gain per measured take so the line sits at one
/// loudness. Kept here beside the runner measurement it complements.
pub fn match_gains(
    loudness: &serde_json::Map<String, Value>,
    target_lufs: Option<f64>,
) -> serde_json::Map<String, Value> {
    let mut measured: Vec<f64> = loudness
        .values()
        .filter_map(Value::as_f64)
        .filter(|value| value.is_finite())
        .collect();
    if measured.is_empty() {
        return loudness
            .keys()
            .map(|key| (key.clone(), json!(0.0)))
            .collect();
    }
    measured.sort_by(|left, right| left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal));
    let target = target_lufs.unwrap_or_else(|| {
        let middle = measured.len() / 2;
        if measured.len().is_multiple_of(2) {
            (measured[middle - 1] + measured[middle]) / 2.0
        } else {
            measured[middle]
        }
    });
    loudness
        .iter()
        .map(|(key, value)| {
            let gain = value
                .as_f64()
                .map(|value| round_places((target - value).clamp(-24.0, 24.0), 1))
                .unwrap_or(0.0);
            (key.clone(), json!(gain))
        })
        .collect()
}

pub fn ffmpeg_path() -> PathBuf {
    cineo_media::probe::locate("ffmpeg")
}

pub fn ffprobe_path() -> PathBuf {
    cineo_media::probe::locate("ffprobe")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_names_keep_letters_and_one_dash() {
        assert_eq!(safe_name("Alice: Hello, world!", 48), "Alice-Hello-world");
        assert_eq!(safe_name("***", 48), "line");
        assert_eq!(safe_name("abcdef", 3), "abc");
    }

    #[test]
    fn audio_suffixes_match_the_voice_set() {
        assert!(audio_suffix(Path::new("a.WAV")));
        assert!(audio_suffix(Path::new("a.oga")));
        assert!(!audio_suffix(Path::new("a.mp4")));
    }
}
