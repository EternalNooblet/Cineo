#![allow(dead_code)]
//! Analysis cache, playback proxy and waveform peaks shared by the music
//! routes (`core/dashboard/music_analysis.py` and `routes/music/cache_1.py`).
//!
//! The cache is keyed by the source file's SHA-256 under
//! `state_root(<home>/hermes, "analysis")`: `<sha>.json`, the per-engine
//! `<sha>.<engine>.json` and the playback proxy `<sha>.wav`. The waveform is
//! read from the proxy's 16-bit PCM samples at 200 buckets per second, exactly
//! as `_music_proxy_peaks` does.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

pub const SCHEMA: &str = "flux3.music/6";
pub const PEAKS_PER_SECOND: f64 = 200.0;
pub const ENGINE_CHOICES: [&str; 2] = ["beat_this", "librosa"];
const REQUIRED_KEYS: [&str; 24] = [
    "schema",
    "source_path",
    "source_sha256",
    "duration",
    "sample_rate",
    "analyzed_at",
    "tempo_curve",
    "tempo_curve_raw",
    "tempo_curve_status",
    "tempo_global",
    "beats",
    "meter",
    "downbeats",
    "downbeat_confidence",
    "sections",
    "accents",
    "energy",
    "key",
    "mode",
    "key_confidence",
    "brightness",
    "peaks",
    "integer_spans",
    "identified_recording",
];

fn cache_only(root: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    entries.flatten().all(|entry| {
        matches!(
            entry.file_name().to_str(),
            Some("lora-library" | "style-thumbs" | "engines")
        ) && entry.path().is_dir()
    })
}

/// `state_root(parent)` from `legacy_plugin_migration.py` for one parent
/// (the Hermes home or its `plugins` folder): the existing legacy or current
/// id root, never a second one beside it.
pub fn id_root_at(parent: &Path) -> PathBuf {
    let legacy = parent.join(cineo_store::LEGACY_ID);
    let current = parent.join(cineo_store::PLUGIN_ID);
    match (legacy.is_dir(), current.is_dir()) {
        (true, false) => legacy,
        (false, true) => current,
        (true, true) => legacy,
        (false, false) => {
            if legacy.is_dir() && (!current.is_dir() || cache_only(&current)) {
                legacy
            } else {
                current
            }
        }
    }
}

pub fn analysis_dir(home: &Path) -> Option<PathBuf> {
    Some(id_root_at(&home.join("hermes")).join("analysis"))
}

pub fn music_root(home: &Path) -> Option<PathBuf> {
    Some(id_root_at(&home.join("hermes")).join("music"))
}

pub fn stems_root(home: &Path) -> Option<PathBuf> {
    Some(id_root_at(&home.join("hermes")).join("stems"))
}

pub fn song_map_dir(home: &Path) -> Option<PathBuf> {
    Some(id_root_at(&home.join("hermes")).join("song-map"))
}

pub fn music_gen_dir(home: &Path) -> Option<PathBuf> {
    Some(id_root_at(&home.join("hermes")).join("music-gen"))
}

pub fn bridge_dir(home: &Path) -> Option<PathBuf> {
    Some(id_root_at(&home.join("hermes/plugins")).join("music-bridge"))
}

pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path)
        .map_err(|error| format!("could not read file to hash: {error}"))?;
    let mut digest = Sha256::new();
    std::io::copy(&mut file, &mut digest).map_err(|error| error.to_string())?;
    Ok(hex::encode(digest.finalize()))
}

pub fn sha256_bytes(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn cache_paths(home: &Path, digest: &str) -> Option<(PathBuf, PathBuf)> {
    let directory = analysis_dir(home)?;
    Some((
        directory.join(format!("{digest}.json")),
        directory.join(format!("{digest}.wav")),
    ))
}

fn valid_entry(cached: &Value, digest: &str) -> bool {
    cached.get("schema").and_then(Value::as_str) == Some(SCHEMA)
        && cached.get("source_sha256").and_then(Value::as_str) == Some(digest)
        && REQUIRED_KEYS.iter().all(|key| cached.get(*key).is_some())
}

fn read_json(path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn engine_of(analysis: &Value) -> &'static str {
    if analysis
        .get("engine")
        .and_then(Value::as_object)
        .and_then(|engine| engine.get("id"))
        .and_then(Value::as_str)
        == Some("beat_this")
    {
        "beat_this"
    } else {
        "librosa"
    }
}

/// The stored analysis of one engine, or `None`; never computes.
pub fn stored_engine_analysis(home: &Path, digest: &str, engine: &str) -> Option<Value> {
    if !ENGINE_CHOICES.contains(&engine) {
        return None;
    }
    let directory = analysis_dir(home)?;
    for name in [format!("{digest}.{engine}.json"), format!("{digest}.json")] {
        let Some(cached) = read_json(&directory.join(name)) else {
            continue;
        };
        if valid_entry(&cached, digest) && engine_of(&cached) == engine {
            return Some(cached);
        }
    }
    None
}

/// The stored analysis of this file from any engine, or `None`.
pub fn cached_analysis(home: &Path, digest: &str) -> Option<Value> {
    let (path, _) = cache_paths(home, digest)?;
    let cached = read_json(&path)?;
    valid_entry(&cached, digest).then_some(cached)
}

pub fn cached_metadata(home: &Path, digest: &str) -> Option<Value> {
    let analysis = cached_analysis(home, digest)?;
    let (_, proxy) = cache_paths(home, digest)?;
    Some(metadata(&analysis, &proxy))
}

/// `_music_metadata`: analysis without peaks, plus summary and proxy facts.
pub fn metadata(analysis: &Value, proxy: &Path) -> Value {
    let mut out = analysis.as_object().cloned().unwrap_or_else(Map::new);
    out.remove("peaks");
    out.insert("ok".to_string(), Value::Bool(true));
    out.insert("summary".to_string(), Value::String(summarize(analysis)));
    out.insert(
        "proxy_path".to_string(),
        Value::String(proxy.to_string_lossy().to_string()),
    );
    out.insert(
        "proxy_bytes".to_string(),
        Value::from(std::fs::metadata(proxy).map(|meta| meta.len()).unwrap_or(0)),
    );
    out.insert("schema".to_string(), Value::String(SCHEMA.to_string()));
    Value::Object(out)
}

pub fn engine_choices() -> Value {
    json!([
        {"id": "beat_this", "label": "Beat This!", "installed": false, "default": false},
        {"id": "librosa", "label": "librosa", "installed": true, "default": true}
    ])
}

pub fn default_engine() -> &'static str {
    "librosa"
}

/// `_ensure_music_proxy`: a stereo 44.1 kHz 16-bit WAV beside the cache.
pub fn ensure_proxy(source: &Path, proxy: &Path) -> Result<PathBuf, String> {
    if proxy.is_file() {
        if let Ok(metadata) = std::fs::metadata(proxy) {
            if metadata.len() >= 44 {
                let mut header = [0_u8; 12];
                if let Ok(mut handle) = std::fs::File::open(proxy) {
                    if handle.read_exact(&mut header).is_ok()
                        && &header[0..4] == b"RIFF"
                        && &header[8..12] == b"WAVE"
                    {
                        return Ok(proxy.to_path_buf());
                    }
                }
            }
        }
        let _ = std::fs::remove_file(proxy);
    }
    if let Some(parent) = proxy.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|_| "The playback proxy was not created.".to_string())?;
    }
    let temporary = proxy.with_file_name(format!(
        ".{}.tmp-{}",
        proxy
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("music"),
        uuid::Uuid::new_v4().simple()
    ));
    let output = Command::new(cineo_media::probe::locate("ffmpeg"))
        .args([
            "-v",
            "error",
            "-y",
            "-i",
            &source.to_string_lossy(),
            "-vn",
            "-ac",
            "2",
            "-ar",
            "44100",
            "-c:a",
            "pcm_s16le",
            "-f",
            "wav",
            &temporary.to_string_lossy(),
        ])
        .output();
    let result = match output {
        Ok(output) if output.status.success() => {
            let size = std::fs::metadata(&temporary)
                .map(|meta| meta.len())
                .unwrap_or(0);
            if size < 44 {
                Err("The playback proxy was not created.".to_string())
            } else {
                std::fs::rename(&temporary, proxy)
                    .map(|_| proxy.to_path_buf())
                    .map_err(|_| "The playback proxy could not be created.".to_string())
            }
        }
        Ok(_) => Err("The playback proxy could not be created.".to_string()),
        Err(_) => Err("The local audio service is unavailable.".to_string()),
    };
    let _ = std::fs::remove_file(&temporary);
    result
}

fn le_u16(bytes: &[u8]) -> u16 {
    u16::from_le_bytes([bytes[0], bytes[1]])
}

fn le_u32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn round_half_even(value: f64) -> f64 {
    let floor = value.floor();
    let fraction = value - floor;
    if (fraction - 0.5).abs() < f64::EPSILON {
        if (floor as i64) % 2 == 0 {
            floor
        } else {
            floor + 1.0
        }
    } else {
        value.round()
    }
}

pub fn round_places(value: f64, places: u32) -> f64 {
    let factor = 10_f64.powi(places as i32);
    (value * factor).round() / factor
}

struct Wav {
    rate: u32,
    channels: usize,
    frames: usize,
    samples: Vec<i16>,
}

fn parse_wav(proxy: &Path) -> Result<Wav, String> {
    let bytes =
        std::fs::read(proxy).map_err(|_| "The playback proxy could not be read.".to_string())?;
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("The playback proxy is not a WAV file.".to_string());
    }
    let mut offset = 12_usize;
    let mut rate = 0_u32;
    let mut channels = 0_usize;
    let mut data: &[u8] = &[];
    while offset + 8 <= bytes.len() {
        let id = &bytes[offset..offset + 4];
        let size = le_u32(&bytes[offset + 4..offset + 8]) as usize;
        let body_start = offset + 8;
        let body_end = body_start.saturating_add(size).min(bytes.len());
        let body = &bytes[body_start..body_end];
        if id == b"fmt " && body.len() >= 16 {
            let format = le_u16(body);
            channels = le_u16(&body[2..]) as usize;
            rate = le_u32(&body[4..]);
            let bits = le_u16(&body[14..]);
            if format != 1 || bits != 16 || channels == 0 || rate == 0 {
                return Err("The playback proxy is not 16-bit PCM.".to_string());
            }
        } else if id == b"data" {
            data = body;
        }
        offset = body_end + (size & 1);
    }
    if rate == 0 || channels == 0 {
        return Err("The playback proxy is not a WAV file.".to_string());
    }
    let usable = data.len() - data.len() % (2 * channels);
    let mut samples = Vec::with_capacity(usable / 2);
    for chunk in data[..usable].chunks(2) {
        if let [low, high] = chunk {
            samples.push(i16::from_le_bytes([*low, *high]));
        }
    }
    let frames = samples.len() / channels;
    Ok(Wav {
        rate,
        channels,
        frames,
        samples,
    })
}

/// `_music_proxy_peaks`: 200 buckets per second of the proxy, mono min/max.
pub fn proxy_peaks(proxy: &Path) -> Result<(Vec<Value>, f64), String> {
    let wav = parse_wav(proxy)?;
    let duration = wav.frames as f64 / wav.rate as f64;
    let size = (round_half_even(wav.rate as f64 / PEAKS_PER_SECOND).max(1.0)) as usize;
    let mut mono = Vec::with_capacity(wav.frames);
    for frame in wav.samples.chunks_exact(wav.channels) {
        let total: i64 = frame.iter().map(|value| i64::from(*value)).sum();
        mono.push(total as f64 / wav.channels as f64 / 32768.0);
    }
    let count = mono.len() / size;
    let mut peaks = Vec::with_capacity(count + 1);
    for chunk in mono[..count * size].chunks_exact(size) {
        let mut low = f64::INFINITY;
        let mut high = f64::NEG_INFINITY;
        for value in chunk {
            low = low.min(*value);
            high = high.max(*value);
        }
        peaks.push(json!([round_places(low, 4), round_places(high, 4)]));
    }
    let rest = &mono[count * size..];
    if !rest.is_empty() {
        let low = rest.iter().copied().fold(f64::INFINITY, f64::min);
        let high = rest.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        peaks.push(json!([round_places(low, 4), round_places(high, 4)]));
    }
    Ok((peaks, duration))
}

/// `_music_error`: translate an engine failure to the finite route sentence.
pub fn music_error(message: &str) -> String {
    let lowered = message.to_lowercase();
    if lowered.contains("outside every approved root")
        || lowered.contains("approved root")
        || lowered.contains("unc paths")
    {
        return message.to_string();
    }
    if [
        "no audio",
        "no streams",
        "audio stream",
        "matches no stream",
    ]
    .iter()
    .any(|token| lowered.contains(token))
    {
        return "This file has no audio.".to_string();
    }
    if ["too short", "at least 3", "minimum duration"]
        .iter()
        .any(|token| lowered.contains(token))
    {
        return "That file is too short to analyse.".to_string();
    }
    if [
        "does not exist",
        "could not read",
        "not found",
        "file is empty",
    ]
    .iter()
    .any(|token| lowered.contains(token))
    {
        return "That track could not be found.".to_string();
    }
    "That track could not be analysed.".to_string()
}

pub fn confidence_word(value: f64) -> &'static str {
    if value >= 0.7 {
        "high"
    } else if value >= 0.4 {
        "moderate"
    } else if value > 0.0 {
        "low"
    } else {
        "none"
    }
}

fn f64_at(value: &Value, key: &str) -> Option<f64> {
    value.get(key).and_then(Value::as_f64)
}

fn array_at<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn fmt_mmss(seconds: f64) -> String {
    let seconds = seconds.max(0.0);
    let mut minutes = (seconds / 60.0) as i64;
    let mut rest = (seconds - minutes as f64 * 60.0).round() as i64;
    if rest == 60 {
        rest = 0;
        minutes += 1;
    }
    format!("{minutes}:{rest:02}")
}

fn brightness_word(hz: f64) -> &'static str {
    if hz <= 0.0 {
        return "dark";
    }
    let lo = 200.0_f64.ln();
    let hi = 5000.0_f64.ln();
    let normalized = ((hz.ln() - lo) / (hi - lo)).clamp(0.0, 1.0);
    if normalized < 0.45 {
        "dark"
    } else if normalized < 0.70 {
        "warm"
    } else {
        "bright"
    }
}

pub fn summarize(analysis: &Value) -> String {
    let sections = array_at(analysis, "sections");
    let energy = array_at(analysis, "energy");
    let tempo_global = analysis.get("tempo_global").unwrap_or(&Value::Null);
    let global_bpm = f64_at(tempo_global, "bpm").unwrap_or(0.0);
    let downbeats: Vec<f64> = array_at(analysis, "downbeats")
        .iter()
        .filter_map(Value::as_f64)
        .collect();
    let accents = array_at(analysis, "accents");
    let brightness_hz = analysis
        .get("brightness")
        .and_then(|value| value.get("hz"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);

    let energy_pairs: Vec<(f64, f64)> = energy
        .iter()
        .filter_map(|point| {
            Some((
                f64_at(point, "time")?,
                f64_at(point, "value").unwrap_or(0.0),
            ))
        })
        .collect();
    let max_energy = energy_pairs
        .iter()
        .map(|(_, value)| *value)
        .fold(0.0_f64, f64::max)
        .max(f64::MIN_POSITIVE);
    let energy_near = |time: f64| -> f64 {
        energy_pairs
            .iter()
            .min_by(|left, right| {
                (left.0 - time)
                    .abs()
                    .partial_cmp(&(right.0 - time).abs())
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|(_, value)| *value)
            .unwrap_or(0.0)
    };
    let energy_word = |value: f64| -> &'static str {
        let ratio = value / max_energy;
        if ratio < 0.35 {
            "low energy"
        } else if ratio < 0.7 {
            "moderate energy"
        } else {
            "high energy"
        }
    };
    let mut bar_len = None;
    if downbeats.len() >= 2 {
        let mut diffs: Vec<f64> = downbeats.windows(2).map(|pair| pair[1] - pair[0]).collect();
        diffs.sort_by(|left, right| left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal));
        if !diffs.is_empty() {
            let middle = diffs.len() / 2;
            bar_len = Some(if diffs.len().is_multiple_of(2) {
                (diffs[middle - 1] + diffs[middle]) / 2.0
            } else {
                diffs[middle]
            });
        }
    }

    let mut lines = Vec::new();
    for section in sections {
        let start = f64_at(section, "start").unwrap_or(0.0);
        let end = f64_at(section, "end").unwrap_or(0.0);
        let mid = (start + end) / 2.0;
        let word = energy_word(energy_near(mid));
        let pulse = if global_bpm <= 0.0 || f64_at(tempo_global, "confidence").unwrap_or(0.0) < 0.2
        {
            "no strong pulse".to_string()
        } else {
            format!("~{global_bpm:.0} BPM")
        };
        let mut phrase = String::new();
        if let Some(bar_len) = bar_len {
            if bar_len > 0.0 {
                let bars = (end - start) / bar_len;
                if bars >= 1.5 {
                    let count = bars.round() as i64;
                    if count <= 8 {
                        phrase = format!(", {count}-bar phrase");
                    } else {
                        phrase = format!(", ≈{count} bars");
                    }
                }
            }
        }
        let label = section.get("label").and_then(Value::as_str).unwrap_or("?");
        let confidence = section
            .get("confidence")
            .and_then(Value::as_f64)
            .map(|value| format!(" (boundary confidence {})", confidence_word(value)))
            .unwrap_or_default();
        lines.push(format!(
            "{}-{}  section {label}, {pulse}{phrase}, {word}, {}{confidence}",
            fmt_mmss(start),
            fmt_mmss(end),
            brightness_word(brightness_hz)
        ));
    }

    for accent in accents {
        let strength = f64_at(accent, "strength").unwrap_or(0.0);
        if strength < 0.85 {
            continue;
        }
        let time = f64_at(accent, "time").unwrap_or(0.0);
        if time < 5.0 {
            continue;
        }
        let before: Vec<f64> = energy_pairs
            .iter()
            .filter(|(at, _)| *at >= time - 5.0 && *at < time)
            .map(|(_, value)| *value)
            .collect();
        let at: Vec<f64> = energy_pairs
            .iter()
            .filter(|(when, _)| *when >= time && *when <= time + 1.0)
            .map(|(_, value)| *value)
            .collect();
        if before.is_empty() || at.is_empty() {
            continue;
        }
        let mean = |values: &[f64]| values.iter().sum::<f64>() / values.len() as f64;
        let before_mean = mean(&before);
        let at_mean = mean(&at);
        if at_mean > 1e-9 && before_mean <= at_mean * 0.5 {
            lines.push(format!("{}       first strong hit.", fmt_mmss(time)));
            break;
        }
    }

    lines.push(String::new());
    let key = analysis.get("key").and_then(Value::as_str).unwrap_or("?");
    let mode = analysis.get("mode").and_then(Value::as_str).unwrap_or("?");
    let key_confidence = f64_at(analysis, "key_confidence").unwrap_or(0.0);
    let meter = analysis.get("meter").unwrap_or(&Value::Null);
    let meter_value = meter.get("value").and_then(Value::as_i64);
    let meter_status =
        meter
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or(if meter_value.is_some() {
                "fixed"
            } else {
                "none"
            });
    let meter_clause = match meter_status {
        "fixed" if meter_value.is_some() => format!(
            "meter {} beats/bar (confidence {})",
            meter_value.unwrap_or(0),
            confidence_word(f64_at(meter, "confidence").unwrap_or(0.0))
        ),
        "mixed" => {
            let values: Vec<String> = array_at(meter, "candidates")
                .iter()
                .filter_map(|row| row.get("value").map(|value| value.to_string()))
                .collect();
            if values.is_empty() {
                "mixed meter".to_string()
            } else {
                format!("mixed meter ({})", values.join("/"))
            }
        }
        "ambiguous" => "meter intentionally reported as ambiguous".to_string(),
        _ => "no defensible meter".to_string(),
    };
    lines.push(format!(
        "Key: {key} {mode} (confidence {}). Tempo confidence {}, downbeat confidence {}, {meter_clause}.",
        confidence_word(key_confidence),
        confidence_word(f64_at(tempo_global, "confidence").unwrap_or(0.0)),
        confidence_word(f64_at(analysis, "downbeat_confidence").unwrap_or(0.0))
    ));
    let tempo_status = tempo_global
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or(if f64_at(tempo_global, "bpm").is_some() {
            "fixed"
        } else {
            "none"
        });
    match tempo_status {
        "none" => {
            lines.push("No detectable tempo: this track has no defensible pulse.".to_string())
        }
        "variable" => lines.push(
            "Tempo varies through the recording; no single global BPM is asserted.".to_string(),
        ),
        "ambiguous" => {
            let rendered: Vec<String> = array_at(tempo_global, "candidates")
                .iter()
                .filter_map(|row| f64_at(row, "bpm"))
                .map(|bpm| {
                    let text = format!("{bpm:.2}");
                    text.trim_end_matches('0').trim_end_matches('.').to_string()
                })
                .collect();
            if rendered.is_empty() {
                lines.push("Tempo has multiple defensible pulse levels.".to_string());
            } else {
                lines.push(format!(
                    "Tempo has multiple defensible pulse levels: {} BPM.",
                    rendered.join(", ")
                ));
            }
        }
        _ => {
            if tempo_global
                .get("octave_ambiguous")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                lines.push(format!(
                    "Tempo could plausibly also be read as ~{} BPM (half/double-time ambiguity -- both are near-equally strong readings of the same pulse).",
                    tempo_global.get("alt_bpm").and_then(Value::as_f64).unwrap_or(0.0)
                ));
            }
        }
    }

    let spans = array_at(analysis, "integer_spans");
    let clean: Vec<&Value> = spans
        .iter()
        .filter(|span| span.get("clean").and_then(Value::as_bool).unwrap_or(false))
        .collect();
    if !clean.is_empty() {
        let rendered: Vec<String> = clean
            .iter()
            .filter_map(|span| {
                let bars = span.get("bars")?.as_i64()?;
                let seconds = span.get("seconds")?.as_f64()?;
                let conventional = span
                    .get("conventional")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                Some(format!(
                    "{bars} bars = {seconds} s{}",
                    if conventional {
                        ""
                    } else {
                        " (unconventional)"
                    }
                ))
            })
            .collect();
        lines.push(format!(
            "Exact-integer spans at this tempo: {}.",
            rendered.join(", ")
        ));
    } else if spans.is_empty() {
        lines.push("Exact-integer spans at this tempo: none (tempo or meter unknown).".to_string());
    } else {
        let rendered: Vec<String> = spans
            .iter()
            .take(3)
            .filter_map(|span| {
                let bars = span.get("bars")?.as_i64()?;
                let seconds = span.get("seconds")?.as_f64()?;
                let drift = span.get("drift_frames")?.as_f64()?.abs();
                let direction = span.get("direction")?.as_str()?;
                Some(format!(
                    "{bars} bars -> {seconds} s ({drift:.1} frames {direction})"
                ))
            })
            .collect();
        lines.push(format!(
            "Exact-integer spans at this tempo: none land clean; closest candidates: {}.",
            rendered.join(", ")
        ));
    }
    lines.join("\n")
}

pub fn required_key_set() -> HashSet<&'static str> {
    REQUIRED_KEYS.into_iter().collect()
}
