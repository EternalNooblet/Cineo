//! The artist's own footage and sound as timeline sources:
//! `file:<sha256 of the content>`, the private per-project index and probes.
//!
//! Ported from `core/dashboard/timeline/footage.py`. Answers never carry a
//! path; the route layer keeps the path private.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::UNIX_EPOCH;

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

pub const INDEX_SCHEMA: &str = "studio.footage-index/1";
pub const INDEX_MAX_FILES: usize = 5000;
pub const AUDIO_SUFFIXES: &[&str] = &["wav", "mp3", "flac", "opus", "ogg", "oga", "m4a", "aac"];
pub const STILL_SUFFIXES: &[&str] = &["png", "jpg", "jpeg", "webp", "tif", "tiff", "bmp"];
pub const MOVING_SUFFIXES: &[&str] = &["mp4", "mov", "m4v", "mkv", "webm"];
const VFR_TOLERANCE: f64 = 0.001;

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct FootageError {
    pub code: String,
    pub message: String,
}

impl FootageError {
    pub fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
        }
    }
}

fn suffix(path: &Path) -> String {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default()
}

pub fn is_audio(path: &Path) -> bool {
    AUDIO_SUFFIXES.contains(&suffix(path).as_str())
}

fn is_still(path: &Path) -> bool {
    STILL_SUFFIXES.contains(&suffix(path).as_str())
}

fn is_moving(path: &Path) -> bool {
    MOVING_SUFFIXES.contains(&suffix(path).as_str())
}

fn sha256_file(path: &Path) -> Result<String, FootageError> {
    let mut file = std::fs::File::open(path)
        .map_err(|_| FootageError::new("unreadable", "The file could not be read."))?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0_u8; 4 * 1024 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|_| FootageError::new("unreadable", "The file could not be read."))?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(hex::encode(digest.finalize()))
}

fn integer(value: Option<&Value>) -> Option<i64> {
    value.and_then(|value| {
        value
            .as_i64()
            .or_else(|| value.as_str().and_then(|text| text.parse::<i64>().ok()))
    })
}

fn run(ffprobe: &Path, args: &[&str]) -> Result<Value, FootageError> {
    let output = Command::new(ffprobe)
        .args(args)
        .output()
        .map_err(|_| FootageError::new("unreadable", "ffprobe could not read the file."))?;
    if !output.status.success() {
        return Err(FootageError::new(
            "unreadable",
            "ffprobe could not read the file.",
        ));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|_| FootageError::new("unreadable", "ffprobe could not read the file."))
}

fn fraction(value: Option<&Value>) -> Option<(i64, i64)> {
    let text = value?.as_str()?;
    let (a, b) = text.split_once('/')?;
    let num: i64 = a.parse().ok()?;
    let den: i64 = b.parse().ok()?;
    (num > 0 && den > 0).then_some((num, den))
}

const STANDARD: [(i64, i64); 10] = [
    (24000, 1001),
    (24, 1),
    (25, 1),
    (30000, 1001),
    (30, 1),
    (48, 1),
    (50, 1),
    (60000, 1001),
    (60, 1),
    (120, 1),
];

fn nominal_rate(avg: Option<(i64, i64)>, real: Option<(i64, i64)>) -> (Option<(i64, i64)>, bool) {
    match (avg, real) {
        (None, None) => (None, false),
        (None, Some(real)) => (Some(real), false),
        (Some(avg), None) => (Some(avg), false),
        (Some(avg), Some(real)) => {
            let ratio = (avg.0 as f64 / avg.1 as f64) / (real.0 as f64 / real.1 as f64);
            if (ratio - 1.0).abs() <= VFR_TOLERANCE {
                (Some(avg), false)
            } else {
                let average = avg.0 as f64 / avg.1 as f64;
                let best = STANDARD
                    .iter()
                    .min_by(|a, b| {
                        (a.0 as f64 / a.1 as f64 - average)
                            .abs()
                            .partial_cmp(&(b.0 as f64 / b.1 as f64 - average).abs())
                            .unwrap_or(std::cmp::Ordering::Equal)
                    })
                    .copied()
                    .expect("rates");
                (Some(best), true)
            }
        }
    }
}

fn rate_value(rate: Option<(i64, i64)>) -> Value {
    rate.map(|(num, den)| json!({"num": num, "den": den}))
        .unwrap_or(Value::Null)
}

/// kind, frames, rate, width, height, has_audio, codec, vfr of one approved file.
pub fn probe_footage(path: &Path, ffprobe: &Path) -> Result<Value, FootageError> {
    if !is_still(path) && !is_moving(path) {
        return Err(FootageError::new(
            "unsupported",
            "Only videos (MP4, MOV, M4V, MKV, WebM), pictures and sound files (WAV, MP3, FLAC, Opus, Ogg, M4A, AAC) go into the cut.",
        ));
    }
    let path_text = path.to_string_lossy().to_string();
    let mut args: Vec<&str> = vec!["-v", "error"];
    if is_moving(path) {
        args.push("-count_packets");
    }
    args.extend([
        "-show_entries",
        "stream=codec_type,codec_name,width,height,avg_frame_rate,r_frame_rate,nb_frames,nb_read_packets",
        "-of",
        "json",
        &path_text,
    ]);
    let payload = run(ffprobe, &args)?;
    let streams = payload
        .get("streams")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let Some(video) = streams
        .iter()
        .find(|stream| stream.get("codec_type").and_then(Value::as_str) == Some("video"))
    else {
        return Err(FootageError::new("unreadable", "The file has no picture."));
    };
    let width = integer(video.get("width")).unwrap_or(0);
    let height = integer(video.get("height")).unwrap_or(0);
    let codec = video
        .get("codec_name")
        .and_then(Value::as_str)
        .unwrap_or("");
    if is_still(path) {
        return Ok(json!({
            "kind": "still", "frames": null, "rate": null,
            "width": if width > 0 { json!(width) } else { Value::Null },
            "height": if height > 0 { json!(height) } else { Value::Null },
            "has_audio": false, "codec": codec.chars().take(40).collect::<String>(), "vfr": false
        }));
    }
    let frames = ["nb_read_packets", "nb_frames"]
        .iter()
        .find_map(|key| integer(video.get(*key)))
        .unwrap_or(0);
    let (rate, vfr) = nominal_rate(
        fraction(video.get("avg_frame_rate")),
        fraction(video.get("r_frame_rate")),
    );
    if frames < 1 || rate.is_none() {
        return Err(FootageError::new(
            "unreadable",
            "The file has no frame count or frame rate.",
        ));
    }
    Ok(json!({
        "kind": "video", "frames": frames, "rate": rate_value(rate),
        "width": if width > 0 { json!(width) } else { Value::Null },
        "height": if height > 0 { json!(height) } else { Value::Null },
        "has_audio": streams.iter().any(|stream| stream.get("codec_type").and_then(Value::as_str) == Some("audio")),
        "codec": codec.chars().take(40).collect::<String>(),
        "vfr": vfr
    }))
}

fn ffmpeg_of(ffprobe: &Path) -> PathBuf {
    let name = ffprobe
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("ffprobe")
        .replace("ffprobe", "ffmpeg");
    ffprobe.with_file_name(name)
}

fn measure_loudness(path: &Path, ffprobe: &Path) -> Result<Value, FootageError> {
    let ffmpeg = ffmpeg_of(ffprobe);
    let output = Command::new(ffmpeg)
        .args([
            "-hide_banner",
            "-nostats",
            "-i",
            &path.to_string_lossy(),
            "-map",
            "0:a:0",
            "-af",
            "astats=measure_perchannel=none:measure_overall=Number_of_samples,ebur128=peak=true:framelog=quiet",
            "-f",
            "null",
            "-",
        ])
        .output()
        .map_err(|_| FootageError::new("unreadable", "ffmpeg could not read the sound."))?;
    if !output.status.success() {
        return Err(FootageError::new(
            "unreadable",
            "ffmpeg could not read the sound.",
        ));
    }
    let text = String::from_utf8_lossy(&output.stderr).to_string();
    let summary = text
        .rfind("Summary:")
        .map(|index| &text[index..])
        .unwrap_or("");
    let samples = text
        .lines()
        .rev()
        .filter_map(|line| line.rsplit(':').next())
        .map(str::trim)
        .find(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    let value = |pattern: &str| -> Option<f64> {
        let index = summary.find(pattern)?;
        let rest = &summary[index + pattern.len()..];
        let token = rest.split_whitespace().next()?;
        if token == "-inf" {
            return None;
        }
        token
            .parse::<f64>()
            .ok()
            .map(|value| (value * 10.0).round() / 10.0)
    };
    let lufs = value("I:").filter(|value| *value > -70.0);
    Ok(json!({
        "samples": samples,
        "integrated_lufs": lufs,
        "true_peak_dbtp": value("Peak:"),
        "lra_lu": value("LRA:")
    }))
}

/// kind audio: samples (per channel, decoded), sample_rate, channels, codec and loudness.
pub fn probe_audio(path: &Path, ffprobe: &Path) -> Result<Value, FootageError> {
    let path_text = path.to_string_lossy().to_string();
    let payload = run(
        ffprobe,
        &[
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=codec_name,sample_rate,channels",
            "-of",
            "json",
            &path_text,
        ],
    )?;
    let Some(stream) = payload
        .get("streams")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .next()
    else {
        return Err(FootageError::new("unreadable", "The file has no sound."));
    };
    let sample_rate = stream
        .get("sample_rate")
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    let channels = integer(stream.get("channels")).unwrap_or(0);
    if sample_rate < 1000 || channels < 1 {
        return Err(FootageError::new(
            "unreadable",
            "The sound has no sample rate or channels.",
        ));
    }
    let measured = measure_loudness(path, ffprobe)?;
    if measured.get("samples").and_then(Value::as_i64).unwrap_or(0) < 1 {
        return Err(FootageError::new(
            "unreadable",
            "The sound decodes to no samples.",
        ));
    }
    Ok(json!({
        "kind": "audio", "frames": null, "rate": null, "width": null, "height": null,
        "has_audio": true,
        "codec": stream.get("codec_name").and_then(Value::as_str).unwrap_or("").chars().take(40).collect::<String>(),
        "vfr": false,
        "samples": measured["samples"],
        "sample_rate": sample_rate,
        "channels": channels,
        "loudness": {
            "integrated_lufs": measured["integrated_lufs"],
            "true_peak_dbtp": measured["true_peak_dbtp"],
            "lra_lu": measured["lra_lu"]
        }
    }))
}

pub fn probe_media(path: &Path, ffprobe: &Path) -> Result<Value, FootageError> {
    if is_audio(path) {
        probe_audio(path, ffprobe)
    } else {
        probe_footage(path, ffprobe)
    }
}

/// A sound file's whole frames at the timeline rate.
pub fn audio_frames(facts: &Value, rate: &Value) -> i64 {
    let samples = facts.get("samples").and_then(Value::as_i64).unwrap_or(0);
    let sample_rate = facts
        .get("sample_rate")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let num = rate.get("num").and_then(Value::as_i64).unwrap_or(0);
    let den = rate.get("den").and_then(Value::as_i64).unwrap_or(1);
    if sample_rate <= 0 || num <= 0 {
        return 0;
    }
    samples
        .saturating_mul(num)
        .div_euclid(sample_rate.saturating_mul(den))
}

fn read_index(path: &Path, project_id: &str) -> Map<String, Value> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Map::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return Map::new();
    };
    if value.get("schema").and_then(Value::as_str) != Some(INDEX_SCHEMA)
        || value.get("project_id").and_then(Value::as_str) != Some(project_id)
    {
        return Map::new();
    }
    value
        .get("files")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn write_index(
    path: &Path,
    project_id: &str,
    files: &Map<String, Value>,
) -> Result<(), FootageError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|_| {
            FootageError::new("unreadable", "The footage index could not be written.")
        })?;
    }
    let payload = json!({
        "schema": INDEX_SCHEMA,
        "project_id": project_id,
        "files": Value::Object(files.clone())
    });
    let text = serde_json::to_string(&payload)
        .map_err(|_| FootageError::new("unreadable", "The footage index could not be written."))?;
    let temporary = path.with_file_name(format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("index"),
        std::process::id()
    ));
    std::fs::write(&temporary, text.as_bytes())
        .and_then(|_| std::fs::rename(&temporary, path))
        .map_err(|_| {
            let _ = std::fs::remove_file(&temporary);
            FootageError::new("unreadable", "The footage index could not be written.")
        })
}

fn mtime_ns(metadata: &std::fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0)
}

/// Register one confined file: `{ref, name, facts}`. Hashes only a new or changed file.
pub fn add(
    path: &Path,
    project_id: &str,
    index_path: &Path,
    ffprobe: &Path,
    audio: bool,
) -> Result<Value, FootageError> {
    let metadata = std::fs::metadata(path)
        .map_err(|_| FootageError::new("file_missing", "The file does not exist."))?;
    if !metadata.is_file() {
        return Err(FootageError::new(
            "file_missing",
            "The file does not exist.",
        ));
    }
    let mut files = read_index(index_path, project_id);
    let matching = files.iter().find_map(|(sha, entry)| {
        let same_path = entry.get("path").and_then(Value::as_str) == Some(&path.to_string_lossy());
        let same_size = entry.get("size").and_then(Value::as_u64) == Some(metadata.len());
        let same_mtime = entry.get("mtime_ns").and_then(Value::as_u64) == Some(mtime_ns(&metadata));
        (same_path && same_size && same_mtime).then(|| sha.clone())
    });
    let sha = match matching {
        Some(sha) => sha,
        None => {
            let sha = sha256_file(path)?;
            let facts = if audio {
                probe_media(path, ffprobe)?
            } else {
                probe_footage(path, ffprobe)?
            };
            if !files.contains_key(&sha) && files.len() >= INDEX_MAX_FILES {
                return Err(FootageError::new(
                    "too_many",
                    &format!("A project holds at most {INDEX_MAX_FILES} footage files."),
                ));
            }
            files.insert(
                sha.clone(),
                json!({
                    "path": path.to_string_lossy(),
                    "size": metadata.len(),
                    "mtime_ns": mtime_ns(&metadata),
                    "name": path.file_name().and_then(|name| name.to_str()).unwrap_or("").chars().take(200).collect::<String>(),
                    "facts": facts
                }),
            );
            write_index(index_path, project_id, &files)?;
            sha
        }
    };
    let entry = files.get(&sha).cloned().unwrap_or(Value::Null);
    Ok(json!({
        "ref": format!("file:{sha}"),
        "name": entry.get("name").cloned().unwrap_or(Value::Null),
        "facts": entry.get("facts").cloned().unwrap_or(Value::Null)
    }))
}

fn inside(path: &Path, roots: &[String]) -> bool {
    let Ok(candidate) = std::fs::canonicalize(path) else {
        return false;
    };
    roots.iter().any(|root| {
        std::fs::canonicalize(root)
            .map(|root| candidate == root || candidate.starts_with(&root))
            .unwrap_or(false)
    })
}

/// `(file, facts)` of one id, or the offline reason.
pub fn locate(
    reference: &str,
    roots: &[String],
    index_path: &Path,
    project_id: &str,
) -> Result<(PathBuf, Value), FootageError> {
    let Some(sha) = reference.strip_prefix("file:") else {
        return Err(FootageError::new("unknown_ref", "Not a footage id."));
    };
    if sha.len() != 64 || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(FootageError::new("unknown_ref", "Not a footage id."));
    }
    let files = read_index(index_path, project_id);
    let Some(entry) = files.get(sha) else {
        return Err(FootageError::new(
            "not_found",
            "This footage was never added to this project here.",
        ));
    };
    let facts = entry.get("facts").cloned().unwrap_or(Value::Null);
    let Some(path) = entry.get("path").and_then(Value::as_str).map(PathBuf::from) else {
        return Err(FootageError::new(
            "not_found",
            "This footage was never added to this project here.",
        ));
    };
    if !inside(&path, roots) {
        return Err(FootageError::new(
            "outside_roots",
            "Its folder is no longer one of the project's folders.",
        ));
    }
    let metadata = std::fs::metadata(&path)
        .map_err(|_| FootageError::new("file_missing", "The file was moved or deleted."))?;
    if !metadata.is_file() {
        return Err(FootageError::new(
            "file_missing",
            "The file was moved or deleted.",
        ));
    }
    let size = entry.get("size").and_then(Value::as_u64);
    let mtime = entry.get("mtime_ns").and_then(Value::as_u64);
    if size != Some(metadata.len()) || mtime != Some(mtime_ns(&metadata)) {
        if size != Some(metadata.len()) || sha256_file(&path)? != sha {
            return Err(FootageError::new(
                "changed",
                "The file at that place now holds other bytes.",
            ));
        }
        // Touched, same bytes: remember the new mtime, never hash it again.
        let mut files = files;
        if let Some(entry) = files.get_mut(sha).and_then(Value::as_object_mut) {
            entry.insert("mtime_ns".to_string(), Value::from(mtime_ns(&metadata)));
        }
        let _ = write_index(index_path, project_id, &files);
    }
    Ok((path, facts))
}

/// The private index path of one project under the state folder.
pub fn index_path(state_root: &Path, project_id: &str) -> PathBuf {
    state_root
        .join("timeline-footage")
        .join(format!("{project_id}.json"))
}

/// Public facts of an added footage entry: no path.
pub fn public_footage(added: &Value) -> Value {
    let facts = added.get("facts").cloned().unwrap_or(Value::Null);
    let seconds = facts
        .get("frames")
        .and_then(Value::as_i64)
        .zip(facts.get("rate"))
        .map(|(frames, rate)| {
            let num = rate.get("num").and_then(Value::as_i64).unwrap_or(1);
            let den = rate.get("den").and_then(Value::as_i64).unwrap_or(1);
            ((frames as f64 * den as f64 / num as f64) * 1000.0).round() / 1000.0
        });
    json!({
        "ref": added.get("ref"),
        "name": added.get("name"),
        "kind": facts.get("kind"),
        "frames": facts.get("frames"),
        "rate": facts.get("rate"),
        "duration_seconds": seconds,
        "width": facts.get("width"),
        "height": facts.get("height"),
        "has_audio": facts.get("has_audio").and_then(Value::as_bool).unwrap_or(false),
        "codec": facts.get("codec").and_then(Value::as_str).unwrap_or(""),
        "vfr": facts.get("vfr").and_then(Value::as_bool).unwrap_or(false)
    })
}

pub fn public_audio(added: &Value) -> Value {
    let facts = added.get("facts").cloned().unwrap_or(Value::Null);
    let samples = facts.get("samples").and_then(Value::as_i64);
    let rate = facts.get("sample_rate").and_then(Value::as_i64);
    let seconds = samples
        .zip(rate)
        .map(|(samples, rate)| ((samples as f64 / rate as f64) * 1000.0).round() / 1000.0);
    json!({
        "ref": added.get("ref"),
        "name": added.get("name"),
        "kind": "audio",
        "samples": samples,
        "sample_rate": rate,
        "channels": facts.get("channels"),
        "duration_seconds": seconds,
        "codec": facts.get("codec").and_then(Value::as_str).unwrap_or(""),
        "loudness": facts.get("loudness").cloned().unwrap_or_else(|| json!({}))
    })
}

pub fn facts_of(added: &Value) -> Value {
    added.get("facts").cloned().unwrap_or(Value::Null)
}

pub fn entry_paths(files: &Map<String, Value>) -> HashMap<String, String> {
    files
        .iter()
        .filter_map(|(sha, entry)| {
            entry
                .get("path")
                .and_then(Value::as_str)
                .map(|path| (format!("file:{sha}"), path.to_string()))
        })
        .collect()
}
