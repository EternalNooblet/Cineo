#![allow(dead_code)]
//! Audio stems (`core/dashboard/generation/audio_stems.py` and
//! `routes/audio/stems_1.py`): stored per (content sha256, split), a stored
//! answer at once, FLAC mix for Solo/Mute and the Media copy.
//!
//! The separation itself runs on the local ComfyUI; without a reachable engine
//! a new separation is refused by name, exactly as Python's health gate does.
//! Stored results, reads, status/stop, the mix and to-media are native.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use base64::Engine as _;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::music_cache;

pub const SCHEMA: &str = "studio.audio-stems/1";
pub const SPLITS: [&str; 2] = ["vocals_rest", "four"];
const MANIFEST: &str = include_str!("../../../core/dashboard/workflows/audio-stems-v1/manifest.json");

#[derive(Debug, Clone)]
pub struct StemsError {
    pub code: &'static str,
    pub message: String,
}

impl StemsError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for StemsError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for StemsError {}

fn manifest() -> Value {
    serde_json::from_str(MANIFEST).unwrap_or_else(|_| json!({"splits": {}}))
}

pub fn labels() -> Value {
    let manifest = manifest();
    let mut out = Map::new();
    for split in SPLITS {
        if let Some(entry) = manifest.get("splits").and_then(|value| value.get(split)) {
            out.insert(
                split.to_string(),
                entry.get("label").cloned().unwrap_or(Value::Null),
            );
        }
    }
    Value::Object(out)
}

pub fn models() -> Value {
    let manifest = manifest();
    let mut out = Map::new();
    for split in SPLITS {
        if let Some(entry) = manifest.get("splits").and_then(|value| value.get(split)) {
            out.insert(
                split.to_string(),
                entry.get("model_label").cloned().unwrap_or(Value::Null),
            );
        }
    }
    Value::Object(out)
}

pub fn split_dir(home: &Path, digest: &str, split: &str) -> Option<PathBuf> {
    Some(music_cache::stems_root(home)?.join(digest).join(split))
}

pub fn stored(folder: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(folder.join("result.json")).ok()?;
    let result: Value = serde_json::from_str(&text).ok()?;
    let stems = result.get("stems").and_then(Value::as_array)?;
    for stem in stems {
        let id = stem.get("id").and_then(Value::as_str)?;
        if !folder.join(format!("{id}.flac")).is_file() {
            return None;
        }
    }
    Some(result)
}

pub fn sha256_file(path: &Path) -> Result<String, StemsError> {
    let mut file = std::fs::File::open(path)
        .map_err(|_| StemsError::new("stems_source_refused", "The sound file could not be read"))?;
    let mut digest = Sha256::new();
    std::io::copy(&mut file, &mut digest)
        .map_err(|_| StemsError::new("stems_source_refused", "The sound file could not be read"))?;
    Ok(hex::encode(digest.finalize()))
}

/// The engine health every split reports; without a reachable local ComfyUI
/// every split fails closed with the reference's reason.
pub fn health() -> Value {
    let mut out = Map::new();
    for split in SPLITS {
        out.insert(
            split.to_string(),
            json!({"ready": false, "reasons": ["The local engine is not reachable"]}),
        );
    }
    Value::Object(out)
}

pub fn safe_name(text: &str, limit: usize) -> String {
    let mut keep = String::new();
    for character in text.chars() {
        if character.is_alphanumeric() || matches!(character, ' ' | '-' | '_') {
            keep.push(character);
        } else {
            keep.push(' ');
        }
    }
    let joined = keep
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-");
    if joined.is_empty() {
        "song".to_string()
    } else {
        joined.chars().take(limit).collect()
    }
}

fn decode_flac(
    path: &Path,
    rate: Option<u32>,
    channels: Option<u32>,
) -> Result<(Vec<f32>, u32, u32), StemsError> {
    let mut command = Command::new(cineo_media::probe::locate("ffmpeg"));
    command.args(["-v", "error", "-i", &path.to_string_lossy()]);
    if let Some(rate) = rate {
        command.args(["-ar", &rate.to_string()]);
    }
    if let Some(channels) = channels {
        command.args(["-ac", &channels.to_string()]);
    }
    command.args(["-f", "f32le", "-acodec", "pcm_f32le", "-"]);
    let output = command
        .output()
        .map_err(|_| StemsError::new("stems_decode_failed", "A sound file could not be decoded"))?;
    if !output.status.success() {
        return Err(StemsError::new(
            "stems_decode_failed",
            "A sound file could not be decoded",
        ));
    }
    let (rate, channels) = match (rate, channels) {
        (Some(rate), Some(channels)) => (rate, channels),
        _ => {
            let probe = Command::new(cineo_media::probe::locate("ffprobe"))
                .args([
                    "-v",
                    "error",
                    "-select_streams",
                    "a:0",
                    "-show_entries",
                    "stream=sample_rate,channels",
                    "-of",
                    "json",
                    &path.to_string_lossy(),
                ])
                .output()
                .map_err(|_| {
                    StemsError::new("stems_decode_failed", "A sound file could not be decoded")
                })?;
            let parsed: Value = serde_json::from_slice(&probe.stdout).unwrap_or_else(|_| json!({}));
            let stream = parsed
                .get("streams")
                .and_then(Value::as_array)
                .and_then(|streams| streams.first())
                .cloned()
                .unwrap_or_else(|| json!({}));
            (
                rate.unwrap_or_else(|| {
                    stream
                        .get("sample_rate")
                        .and_then(Value::as_str)
                        .and_then(|value| value.parse().ok())
                        .unwrap_or(44100)
                }),
                channels.unwrap_or_else(|| {
                    stream
                        .get("channels")
                        .and_then(Value::as_u64)
                        .and_then(|value| u32::try_from(value).ok())
                        .unwrap_or(2)
                }),
            )
        }
    };
    let mut samples = Vec::with_capacity(output.stdout.len() / 4);
    for chunk in output.stdout.chunks_exact(4) {
        samples.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Ok((samples, rate, channels))
}

fn write_flac(samples: &[f32], rate: u32, channels: u32, target: &Path) -> Result<(), StemsError> {
    let mut child = Command::new(cineo_media::probe::locate("ffmpeg"))
        .args([
            "-v",
            "error",
            "-y",
            "-f",
            "f32le",
            "-ar",
            &rate.to_string(),
            "-ac",
            &channels.to_string(),
            "-i",
            "-",
            "-c:a",
            "flac",
            "-sample_fmt",
            "s32",
            &target.to_string_lossy(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| StemsError::new("stems_write_failed", "A stem could not be written"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let mut bytes = Vec::with_capacity(samples.len() * 4);
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        let _ = std::io::Write::write_all(&mut stdin, &bytes);
    }
    let status = child
        .wait()
        .map_err(|_| StemsError::new("stems_write_failed", "A stem could not be written"))?;
    if !status.success() {
        let _ = std::fs::remove_file(target);
        return Err(StemsError::new(
            "stems_write_failed",
            "A stem could not be written",
        ));
    }
    Ok(())
}

/// `mix_audible`: the sum of the audible stems as FLAC bytes.
pub fn mix_audible(
    folder: &Path,
    result: &Value,
    audible: &[String],
) -> Result<Vec<u8>, StemsError> {
    let stems = result
        .get("stems")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let ids: Vec<String> = stems
        .iter()
        .filter_map(|stem| stem.get("id").and_then(Value::as_str))
        .filter(|id| audible.iter().any(|value| value == id))
        .map(ToString::to_string)
        .collect();
    if ids.is_empty() {
        return Err(StemsError::new("stems_all_muted", "Every stem is muted"));
    }
    let rate = result
        .get("sample_rate")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok());
    let mut total: Vec<f32> = Vec::new();
    let mut final_rate = rate.unwrap_or(44100);
    let mut channels = result
        .get("channels")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .unwrap_or(2);
    for id in ids {
        let (samples, rate, decoded_channels) =
            decode_flac(&folder.join(format!("{id}.flac")), rate, Some(channels))?;
        final_rate = rate;
        channels = decoded_channels;
        if total.is_empty() {
            total = samples;
        } else {
            let length = total.len().min(samples.len());
            for index in 0..length {
                total[index] += samples[index];
            }
            total.truncate(length);
        }
    }
    let scratch = folder.parent().unwrap_or(folder).join("scratch");
    std::fs::create_dir_all(&scratch)
        .map_err(|_| StemsError::new("stems_write_failed", "A stem could not be written"))?;
    let target = scratch.join(format!("stems-{}.flac", uuid::Uuid::new_v4().simple()));
    write_flac(&total, final_rate, channels, &target)?;
    let mut bytes = Vec::new();
    std::fs::File::open(&target)
        .and_then(|mut file| file.read_to_end(&mut bytes))
        .map_err(|_| StemsError::new("stems_write_failed", "A stem could not be written"))?;
    let _ = std::fs::remove_file(&target);
    Ok(bytes)
}

pub fn sound_response(bytes: &[u8], audible: &[String]) -> Value {
    json!({
        "ok": true,
        "mime": "audio/flac",
        "audible": audible,
        "data_b64": base64::engine::general_purpose::STANDARD.encode(bytes)
    })
}
