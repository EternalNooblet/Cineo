//! Media probing and frame extraction, ported from the Python reference:
//! `core/dashboard/routes/media/probe_1.py` (video probe), `sound_1.py`
//! (sound header) and the `/media/frame` timestamp rules in `routes_1.py`.
//!
//! ffmpeg/ffprobe are located like `generation/ffmpeg_locate.py`: the
//! `FLUX3_FFMPEG` / `FLUX3_FFPROBE` overrides, then `FFMPEG_PATH`'s folder,
//! then `PATH`, then (on Windows) `<SystemDrive>\ffmpeg\bin`, else the bare
//! name so the spawn itself fails with "not found".

use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

const MAX_SOUND_HASH_BYTES: u64 = 512 * 1024 * 1024;
const SOUND_HASH_BLOCK_BYTES: usize = 4 * 1024 * 1024;
const FRAME_MIN_WIDTH: u32 = 16;
const FRAME_MAX_WIDTH: u32 = 640;

const UNAVAILABLE: &str = "ffmpeg/ffprobe is not available at the configured path.";
const COMMAND_FAILED: &str = "Media command failed.";
const UNREADABLE_PROBE: &str = "ffprobe returned unreadable media information.";
const NO_VIDEO_STREAM: &str = "ffprobe found no video stream.";
const NO_FRAME_RATE: &str = "ffprobe did not report a video frame rate.";
const NO_FRAME_COUNT: &str = "ffprobe did not report a video frame count.";
const EMPTY_SOUND: &str = "The file is empty.";
const NO_SOUND: &str = "No sound could be read from this file.";
const UNREADABLE_SOUND: &str = "The file could not be read.";
const NO_FRAME: &str = "No frame at that position.";
const BAD_FRAME: &str = "ffmpeg produced an empty or invalid JPEG frame.";

/// A media probe/frame failure. The HTTP route wraps the message in its own
/// `Media probe failed: ...` / `Media frame failed: ...` envelope.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct ProbeError {
    pub code: String,
    pub message: String,
}

impl ProbeError {
    pub(crate) fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
        }
    }
}

fn executable_name(name: &str) -> OsString {
    #[cfg(windows)]
    {
        OsString::from(format!("{name}.exe"))
    }
    #[cfg(not(windows))]
    {
        OsString::from(name)
    }
}

/// Where ffmpeg/ffprobe is, following the Python locator's order.
pub fn locate(name: &str) -> PathBuf {
    let override_name = if name == "ffmpeg" {
        "FLUX3_FFMPEG"
    } else {
        "FLUX3_FFPROBE"
    };
    if let Some(value) = std::env::var_os(override_name) {
        if !value.to_string_lossy().trim().is_empty() {
            return PathBuf::from(value.to_string_lossy().trim());
        }
    }
    if let Some(configured) = std::env::var_os("FFMPEG_PATH") {
        let configured = configured.to_string_lossy();
        let configured = configured.trim();
        if !configured.is_empty() {
            return PathBuf::from(configured).with_file_name(executable_name(name));
        }
    }
    if let Some(found) = which(name) {
        return found;
    }
    #[cfg(windows)]
    {
        if let Some(drive) = std::env::var_os("SystemDrive") {
            let candidate = PathBuf::from(format!("{}\\", drive.to_string_lossy()))
                .join("ffmpeg")
                .join("bin")
                .join(executable_name(name));
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    PathBuf::from(executable_name(name))
}

fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for directory in std::env::split_paths(&path) {
        for candidate in path_candidates(&directory, name) {
            if is_executable(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

fn path_candidates(directory: &Path, name: &str) -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let mut candidates = Vec::new();
        let extensions = std::env::var_os("PATHEXT")
            .map(|value| {
                value
                    .to_string_lossy()
                    .split(';')
                    .filter(|extension| !extension.is_empty())
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_else(|| vec![".exe".to_string()]);
        for extension in extensions {
            candidates.push(directory.join(format!("{name}{extension}")));
        }
        candidates
    }
    #[cfg(not(windows))]
    {
        vec![directory.join(name)]
    }
}

fn is_executable(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path)
            .map(|metadata| metadata.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Python's `float(value)`: JSON numbers, numeric strings (and bools) parse;
/// anything else is not a number.
fn python_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        _ => None,
    }
}

/// Python's `int(float(value))`, which truncates toward zero.
fn python_integer(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64().or_else(|| {
            number
                .as_f64()
                .filter(|value| value.is_finite())
                .map(|value| value.trunc() as i64)
        }),
        Value::String(text) => text
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())
            .map(|value| value.trunc() as i64),
        Value::Bool(flag) => Some(i64::from(*flag)),
        _ => None,
    }
}

/// Python's `int(value)` for JSON values: numeric strings must be integer
/// text (Python's `int("48000.0")` raises), numbers truncate toward zero.
fn python_int_cast(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64().or_else(|| {
            number
                .as_f64()
                .filter(|value| value.is_finite())
                .map(|value| value.trunc() as i64)
        }),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        Value::Bool(flag) => Some(i64::from(*flag)),
        _ => None,
    }
}

/// `_parse_frame_rate`: a positive rate from a number or an `"n/d"` string,
/// otherwise 0.
fn parse_frame_rate(value: Option<&Value>) -> f64 {
    let Some(value) = value else {
        return 0.0;
    };
    let rate = match value {
        Value::Number(_) | Value::Bool(_) => python_number(value).unwrap_or(0.0),
        Value::String(text) => {
            let text = text.trim();
            if text.is_empty() {
                return 0.0;
            }
            match text.split_once('/') {
                Some((numerator, denominator)) => {
                    let numerator = numerator.trim().parse::<f64>();
                    let denominator = denominator.trim().parse::<f64>();
                    match (numerator, denominator) {
                        (Ok(numerator), Ok(denominator)) if denominator != 0.0 => {
                            numerator / denominator
                        }
                        _ => return 0.0,
                    }
                }
                None => match text.parse::<f64>() {
                    Ok(rate) => rate,
                    Err(_) => return 0.0,
                },
            }
        }
        _ => return 0.0,
    };
    if rate.is_finite() && rate > 0.0 {
        rate
    } else {
        0.0
    }
}

/// Python's `round()` without digits: round half to even.
fn python_round(value: f64) -> f64 {
    if !value.is_finite() {
        return value;
    }
    let floor = value.floor();
    if value - floor == 0.5 {
        if (floor / 2.0).fract() == 0.0 {
            floor
        } else {
            floor + 1.0
        }
    } else {
        value.round()
    }
}

/// Python's `round(value, digits)`.
pub(crate) fn round_digits(value: f64, digits: usize) -> f64 {
    if !value.is_finite() {
        return value;
    }
    format!("{:.*}", digits, value)
        .parse::<f64>()
        .unwrap_or(value)
}

/// The first positive, finite duration of `values`, else 0.
fn first_duration<'a>(values: impl IntoIterator<Item = Option<&'a Value>>) -> f64 {
    for value in values {
        if let Some(duration) = value.and_then(python_number) {
            if duration.is_finite() && duration > 0.0 {
                return duration;
            }
        }
    }
    0.0
}

/// Probe one video file with the Python video probe's argv and fallbacks.
pub fn probe_video(path: &Path) -> Result<Value, ProbeError> {
    let metadata = fs::metadata(path).map_err(|error| {
        ProbeError::new(
            "media_unreadable",
            &format!("The file could not be read: {error}"),
        )
    })?;
    let output = Command::new(locate("ffprobe"))
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration:stream=codec_type,avg_frame_rate,r_frame_rate,nb_frames,duration",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                ProbeError::new("media_unavailable", UNAVAILABLE)
            } else {
                ProbeError::new("media_command_failed", COMMAND_FAILED)
            }
        })?;
    if !output.status.success() {
        return Err(ProbeError::new("media_command_failed", COMMAND_FAILED));
    }
    let payload: Value = serde_json::from_slice(&output.stdout)
        .map_err(|_| ProbeError::new("media_probe_unreadable", UNREADABLE_PROBE))?;
    parse_video_payload(path, metadata.len(), &payload)
}

fn parse_video_payload(path: &Path, bytes: u64, payload: &Value) -> Result<Value, ProbeError> {
    let format = payload.get("format");
    let streams = payload.get("streams").and_then(Value::as_array);
    let stream_count = streams.map_or(0, Vec::len);
    let video_stream = streams.and_then(|streams| {
        streams
            .iter()
            .find(|stream| stream.get("codec_type").and_then(Value::as_str) == Some("video"))
    });
    let Some(video_stream) = video_stream else {
        return Err(ProbeError::new("media_no_video_stream", NO_VIDEO_STREAM));
    };

    let duration = first_duration([
        video_stream.get("duration"),
        format.and_then(|format| format.get("duration")),
    ]);

    let fps = {
        let average = parse_frame_rate(video_stream.get("avg_frame_rate"));
        if average > 0.0 {
            average
        } else {
            parse_frame_rate(video_stream.get("r_frame_rate"))
        }
    };
    if fps <= 0.0 {
        return Err(ProbeError::new("media_no_frame_rate", NO_FRAME_RATE));
    }

    let mut frame_count = video_stream
        .get("nb_frames")
        .and_then(python_integer)
        .unwrap_or(0);
    if frame_count <= 0 && duration > 0.0 {
        frame_count = python_round(duration * fps).max(1.0) as i64;
    }
    if frame_count <= 0 {
        return Err(ProbeError::new("media_no_frame_count", NO_FRAME_COUNT));
    }

    Ok(json!({
        "path": path.to_string_lossy(),
        "bytes": bytes,
        "duration": duration,
        "stream_count": stream_count,
        "fps": fps,
        "frame_count": frame_count,
    }))
}

/// Probe one video for the shot-chain guide: frames, a rational rate, size and
/// audio, exactly like `timeline/resolver.ffprobe_facts` (count_packets).
pub fn probe_video_facts(path: &Path) -> Result<Value, ProbeError> {
    let metadata = fs::metadata(path)
        .map_err(|_| ProbeError::new("media_unreadable", "The file could not be read."))?;
    let output = Command::new(locate("ffprobe"))
        .args([
            "-v",
            "error",
            "-count_packets",
            "-show_entries",
            "stream=codec_type,width,height,avg_frame_rate,r_frame_rate,nb_frames,nb_read_packets",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                ProbeError::new("media_unavailable", UNAVAILABLE)
            } else {
                ProbeError::new("media_command_failed", COMMAND_FAILED)
            }
        })?;
    if !output.status.success() {
        return Err(ProbeError::new("media_command_failed", COMMAND_FAILED));
    }
    let payload: Value = serde_json::from_slice(&output.stdout)
        .map_err(|_| ProbeError::new("media_probe_unreadable", UNREADABLE_PROBE))?;
    let streams = payload
        .get("streams")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let Some(video) = streams
        .iter()
        .find(|stream| stream.get("codec_type").and_then(Value::as_str) == Some("video"))
    else {
        return Err(ProbeError::new("media_no_video_stream", NO_VIDEO_STREAM));
    };
    let frames = ["nb_frames", "nb_read_packets"]
        .into_iter()
        .filter_map(|key| python_integer(video.get(key).unwrap_or(&Value::Null)))
        .find(|frames| *frames > 0)
        .ok_or_else(|| ProbeError::new("media_no_frame_count", NO_FRAME_COUNT))?;
    let rate = rational_rate(video.get("avg_frame_rate"))
        .or_else(|| rational_rate(video.get("r_frame_rate")))
        .filter(|(num, den)| *num > 0 && *den > 0)
        .ok_or_else(|| ProbeError::new("media_no_frame_rate", NO_FRAME_RATE))?;
    Ok(json!({
        "path": path.to_string_lossy(),
        "bytes": metadata.len(),
        "frames": frames,
        "rate": {"num": rate.0, "den": rate.1},
        "width": video.get("width").and_then(python_integer).unwrap_or(0),
        "height": video.get("height").and_then(python_integer).unwrap_or(0),
        "has_audio": streams.iter().any(|stream| stream.get("codec_type").and_then(Value::as_str) == Some("audio")),
    }))
}

fn rational_rate(value: Option<&Value>) -> Option<(i64, i64)> {
    let Value::String(text) = value? else {
        return None;
    };
    let (numerator, denominator) = text.trim().split_once('/')?;
    let numerator = numerator.trim().parse::<i64>().ok()?;
    let denominator = denominator.trim().parse::<i64>().ok()?;
    if numerator <= 0 || denominator <= 0 {
        return None;
    }
    let divisor = gcd(numerator, denominator);
    Some((numerator / divisor, denominator / divisor))
}

fn gcd(mut left: i64, mut right: i64) -> i64 {
    while right != 0 {
        let remainder = left % right;
        left = right;
        right = remainder;
    }
    left.abs().max(1)
}

/// Probe one sound file: the first sound stream's header plus `file:<sha256>`.
pub fn probe_sound(path: &Path) -> Result<Value, ProbeError> {
    let metadata = fs::metadata(path)
        .map_err(|_| ProbeError::new("media_sound_unreadable", UNREADABLE_SOUND))?;
    let bytes = metadata.len();
    if bytes == 0 {
        return Err(ProbeError::new("media_empty", EMPTY_SOUND));
    }
    let output = Command::new(locate("ffprobe"))
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "format=duration:stream=codec_name,sample_rate,channels,duration_ts,time_base,duration",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .map_err(|_| ProbeError::new("media_sound_unreadable", UNREADABLE_SOUND))?;
    let payload: Value = if output.status.success() {
        serde_json::from_slice(&output.stdout).unwrap_or_else(|_| json!({}))
    } else {
        json!({})
    };
    let facts = parse_sound_payload(&payload)?;
    let mut out = Map::new();
    out.insert("path".to_string(), json!(path.to_string_lossy()));
    out.insert("bytes".to_string(), json!(bytes));
    out.insert("kind".to_string(), json!("audio"));
    out.insert("duration".to_string(), json!(facts.duration));
    out.insert("samples".to_string(), json!(facts.samples));
    out.insert("sample_rate".to_string(), json!(facts.sample_rate));
    out.insert("channels".to_string(), json!(facts.channels));
    out.insert("codec".to_string(), json!(facts.codec));
    if bytes <= MAX_SOUND_HASH_BYTES {
        if let Some(item_id) = sound_item_id(path) {
            out.insert("item_id".to_string(), json!(item_id));
        }
    }
    Ok(Value::Object(out))
}

#[derive(Debug, Clone, PartialEq)]
struct SoundFacts {
    duration: f64,
    samples: u64,
    sample_rate: u64,
    channels: u64,
    codec: String,
}

fn sound_int(value: Option<&Value>) -> Result<i64, ()> {
    match value {
        None | Some(Value::Null) => Ok(0),
        Some(Value::String(text)) if text.is_empty() => Ok(0),
        Some(value) => python_int_cast(value).ok_or(()),
    }
}

fn python_text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(flag)) => {
            if *flag {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Some(Value::Number(number)) => number.to_string(),
        Some(value) => value.to_string(),
    }
}

fn parse_sound_payload(payload: &Value) -> Result<SoundFacts, ProbeError> {
    let stream = payload
        .get("streams")
        .and_then(Value::as_array)
        .and_then(|streams| streams.first())
        .ok_or_else(|| ProbeError::new("media_no_sound", NO_SOUND))?;

    let (rate, channels) = match (
        sound_int(stream.get("sample_rate")),
        sound_int(stream.get("channels")),
    ) {
        (Ok(rate), Ok(channels)) => (rate, channels),
        _ => (0, 0),
    };
    if rate < 1000 || channels < 1 {
        return Err(ProbeError::new("media_no_sound", NO_SOUND));
    }
    let rate = rate as u64;
    let channels = channels as u64;

    let mut seconds = first_duration([
        stream.get("duration"),
        payload
            .get("format")
            .and_then(|format| format.get("duration")),
    ]);

    let mut samples = 0_u64;
    let base = parse_frame_rate(stream.get("time_base"));
    let ticks = stream
        .get("duration_ts")
        .and_then(python_int_cast)
        .unwrap_or(0);
    if base > 0.0 && (base * rate as f64 - 1.0).abs() < 1e-9 && ticks > 0 {
        samples = ticks as u64;
    }
    if samples == 0 && seconds > 0.0 {
        samples = python_round(seconds * rate as f64) as u64;
    }
    if samples == 0 {
        return Err(ProbeError::new("media_no_sound", NO_SOUND));
    }
    if seconds <= 0.0 {
        seconds = samples as f64 / rate as f64;
    }

    Ok(SoundFacts {
        duration: round_digits(seconds, 4),
        samples,
        sample_rate: rate,
        channels,
        codec: python_text(stream.get("codec_name"))
            .chars()
            .take(40)
            .collect(),
    })
}

/// The Python mark id: `file:<sha256>` of the whole file. Omitted by the
/// caller when the file is over 512 MiB or cannot be read.
fn sound_item_id(path: &Path) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0_u8; SOUND_HASH_BLOCK_BYTES];
    loop {
        let read = file.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Some(format!("file:{}", hex::encode(digest.finalize())))
}

/// Python's `/media/frame` timestamp: the middle of the target frame, clamped
/// so input-side `-ss` still has one frame of decode headroom at EOF.
pub fn frame_timestamp(frame: i64, fps: f64, duration: f64) -> f64 {
    if !fps.is_finite() || fps <= 0.0 || !duration.is_finite() {
        return 0.0;
    }
    let frame = frame.max(0) as f64;
    let half = 0.5 / fps;
    let timestamp = ((frame + 0.5) / fps).min(duration - half);
    timestamp.max(0.0).min(duration - 1.0 / fps).max(0.0)
}

/// Extract one JPEG frame at `frame / fps`, clamped to the Python width range.
pub fn extract_frame(path: &Path, frame: i64, fps: f64, width: u32) -> Result<Vec<u8>, ProbeError> {
    if frame < 0 {
        return Err(ProbeError::new(
            "media_frame_arguments",
            "Frame must be a non-negative whole number.",
        ));
    }
    if !fps.is_finite() || fps <= 0.0 {
        return Err(ProbeError::new(
            "media_frame_arguments",
            "FPS must be a positive number.",
        ));
    }
    if width == 0 {
        return Err(ProbeError::new(
            "media_frame_arguments",
            "Frame width must be a positive whole number.",
        ));
    }
    extract_frame_at(path, frame as f64 / fps, width)
}

/// Extract one JPEG frame at an already computed media time.
/// Dimensions of one picture, without decoding it into memory.
pub fn probe_image(path: &Path) -> Result<Value, ProbeError> {
    let (width, height) = image::image_dimensions(path)
        .map_err(|_| ProbeError::new("unreadable", "The picture could not be read."))?;
    Ok(json!({
        "width": width,
        "height": height,
        "frames": 1,
        "fps": 0.0,
        "seconds": 0.0
    }))
}

/// One poster frame scaled to fit `size` x `size` (the media tile).
pub fn extract_poster(path: &Path, media_time: f64, size: u32) -> Result<Vec<u8>, ProbeError> {
    let temporary = tempfile::Builder::new()
        .prefix("cineo-poster-")
        .suffix(".jpg")
        .tempfile()
        .map_err(|_| ProbeError::new("temp", "The frame could not be written."))?;
    let output = Command::new(locate("ffmpeg"))
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-ss",
            &format!("{media_time:.3}"),
            "-i",
            &path.to_string_lossy(),
            "-frames:v",
            "1",
            "-vf",
            &format!("scale={size}:{size}:force_original_aspect_ratio=decrease"),
            "-q:v",
            "4",
            "-f",
            "image2",
            "-vcodec",
            "mjpeg",
            "-pix_fmt",
            "yuvj420p",
            "-y",
            &temporary.path().to_string_lossy(),
        ])
        .output()
        .map_err(|_| {
            ProbeError::new(
                "unavailable",
                "ffmpeg/ffprobe is not available at the configured path.",
            )
        })?;
    if !output.status.success() {
        return Err(ProbeError::new("frame", "No frame at that position."));
    }
    let bytes = std::fs::read(temporary.path())
        .map_err(|_| ProbeError::new("frame", "No frame at that position."))?;
    if bytes.is_empty() || !bytes.starts_with(&[0xff, 0xd8]) {
        return Err(ProbeError::new(
            "frame",
            "ffmpeg produced an empty or invalid JPEG frame.",
        ));
    }
    Ok(bytes)
}

pub fn extract_frame_at(path: &Path, media_time: f64, width: u32) -> Result<Vec<u8>, ProbeError> {
    if !media_time.is_finite() || media_time < 0.0 {
        return Err(ProbeError::new(
            "media_frame_arguments",
            "The frame time must be a finite non-negative number.",
        ));
    }
    if width == 0 {
        return Err(ProbeError::new(
            "media_frame_arguments",
            "Frame width must be a positive whole number.",
        ));
    }
    let width = width.clamp(FRAME_MIN_WIDTH, FRAME_MAX_WIDTH);
    let temporary = tempfile::Builder::new()
        .prefix("flux3-frame-")
        .suffix(".jpg")
        .tempfile()
        .map_err(|_| ProbeError::new("media_frame_failed", COMMAND_FAILED))?
        .into_temp_path();

    let output = Command::new(locate("ffmpeg"))
        .args(["-hide_banner", "-loglevel", "error", "-ss"])
        .arg(media_time.to_string())
        .arg("-i")
        .arg(path)
        .args([
            "-frames:v",
            "1",
            "-vf",
            &format!("scale={width}:-2"),
            "-q:v",
            "4",
            "-f",
            "image2",
            "-vcodec",
            "mjpeg",
            "-pix_fmt",
            "yuvj420p",
            "-y",
        ])
        .arg(&temporary)
        .output()
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                ProbeError::new("media_unavailable", UNAVAILABLE)
            } else {
                ProbeError::new("media_frame_failed", COMMAND_FAILED)
            }
        })?;

    let readable = fs::metadata(&temporary)
        .map(|metadata| metadata.len() > 0)
        .unwrap_or(false);
    if !output.status.success() {
        return Err(if readable {
            ProbeError::new("media_command_failed", COMMAND_FAILED)
        } else {
            ProbeError::new("media_no_frame", NO_FRAME)
        });
    }
    if !readable {
        return Err(ProbeError::new("media_no_frame", NO_FRAME));
    }
    let bytes = fs::read(&temporary).map_err(|_| ProbeError::new("media_no_frame", NO_FRAME))?;
    if !bytes.starts_with(&[0xff, 0xd8]) {
        return Err(ProbeError::new("media_bad_frame", BAD_FRAME));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_rates_parse_like_python() {
        assert_eq!(
            parse_frame_rate(Some(&json!("30000/1001"))),
            30000.0 / 1001.0
        );
        assert_eq!(parse_frame_rate(Some(&json!("25/1"))), 25.0);
        assert_eq!(parse_frame_rate(Some(&json!(" 24 "))), 24.0);
        assert_eq!(parse_frame_rate(Some(&json!(30))), 30.0);
        assert_eq!(parse_frame_rate(Some(&json!("0/0"))), 0.0);
        assert_eq!(parse_frame_rate(Some(&json!("1/0"))), 0.0);
        assert_eq!(parse_frame_rate(Some(&json!("N/A"))), 0.0);
        assert_eq!(parse_frame_rate(Some(&json!(""))), 0.0);
        assert_eq!(parse_frame_rate(Some(&json!("-30/1"))), 0.0);
        assert_eq!(parse_frame_rate(None), 0.0);
    }

    #[test]
    fn rounding_is_half_to_even_like_python() {
        assert_eq!(python_round(2.5), 2.0);
        assert_eq!(python_round(3.5), 4.0);
        assert_eq!(python_round(-2.5), -2.0);
        assert_eq!(python_round(2.4), 2.0);
        assert_eq!(python_round(2.6), 3.0);
        assert_eq!(round_digits(1.23456, 4), 1.2346);
        assert_eq!(round_digits(1.23454, 4), 1.2345);
        assert_eq!(round_digits(1.0 / 3.0, 4), 0.3333);
    }

    #[test]
    fn video_probe_uses_stream_duration_nb_frames_and_average_rate() {
        let payload = json!({
            "format": {"duration": "4.004"},
            "streams": [
                {"codec_type": "audio", "duration": "4.004"},
                {
                    "codec_type": "video",
                    "avg_frame_rate": "30000/1001",
                    "r_frame_rate": "25/1",
                    "nb_frames": "120",
                    "duration": "4.000"
                }
            ]
        });
        let value = parse_video_payload(Path::new("clip.mp4"), 4096, &payload).unwrap();
        assert_eq!(value["path"], json!("clip.mp4"));
        assert_eq!(value["bytes"], json!(4096));
        assert_eq!(value["duration"], json!(4.0));
        assert_eq!(value["stream_count"], json!(2));
        assert!((value["fps"].as_f64().unwrap() - 30000.0 / 1001.0).abs() < 1e-12);
        assert_eq!(value["frame_count"], json!(120));
    }

    #[test]
    fn video_probe_falls_back_to_r_frame_rate_and_formats_duration() {
        let payload = json!({
            "format": {"duration": "5.0"},
            "streams": [
                {
                    "codec_type": "video",
                    "avg_frame_rate": "0/0",
                    "r_frame_rate": "25/1",
                    "nb_frames": "N/A"
                }
            ]
        });
        let value = parse_video_payload(Path::new("clip.mp4"), 1, &payload).unwrap();
        assert_eq!(value["duration"], json!(5.0));
        assert_eq!(value["fps"], json!(25.0));
        assert_eq!(value["frame_count"], json!(125));
    }

    #[test]
    fn video_probe_rounds_duration_times_fps_half_to_even() {
        let payload = json!({
            "format": {"duration": "1.0"},
            "streams": [
                {"codec_type": "video", "avg_frame_rate": "5/2"}
            ]
        });
        let value = parse_video_payload(Path::new("clip.mp4"), 1, &payload).unwrap();
        assert_eq!(value["fps"], json!(2.5));
        // Python round(1.0 * 2.5) == 2 (half to even), then max(1, 2).
        assert_eq!(value["frame_count"], json!(2));
    }

    #[test]
    fn video_probe_rejects_missing_video_stream_rate_or_frame_count() {
        let audio_only = json!({"streams": [{"codec_type": "audio"}]});
        let error = parse_video_payload(Path::new("clip.mp4"), 1, &audio_only).unwrap_err();
        assert_eq!(error.message, NO_VIDEO_STREAM);

        let no_rate = json!({
            "streams": [{"codec_type": "video", "nb_frames": "10"}]
        });
        let error = parse_video_payload(Path::new("clip.mp4"), 1, &no_rate).unwrap_err();
        assert_eq!(error.message, NO_FRAME_RATE);

        let no_count = json!({
            "streams": [{"codec_type": "video", "avg_frame_rate": "25/1"}]
        });
        let error = parse_video_payload(Path::new("clip.mp4"), 1, &no_count).unwrap_err();
        assert_eq!(error.message, NO_FRAME_COUNT);
    }

    #[test]
    fn sound_probe_uses_sample_clock_ticks() {
        let payload = json!({
            "format": {"duration": "2.5"},
            "streams": [{
                "codec_name": "pcm_s16le",
                "sample_rate": "48000",
                "channels": 2,
                "duration_ts": 120000,
                "time_base": "1/48000",
                "duration": "2.5"
            }]
        });
        let facts = parse_sound_payload(&payload).unwrap();
        assert_eq!(
            facts,
            SoundFacts {
                duration: 2.5,
                samples: 120000,
                sample_rate: 48000,
                channels: 2,
                codec: "pcm_s16le".to_string(),
            }
        );
    }

    #[test]
    fn sound_probe_falls_back_to_seconds_times_rate() {
        let payload = json!({
            "format": {"duration": "1.234567"},
            "streams": [{
                "codec_name": "mp3",
                "sample_rate": "48000",
                "channels": "1",
                "duration_ts": 1234,
                "time_base": "1/1000",
                "duration": "1.234567"
            }]
        });
        let facts = parse_sound_payload(&payload).unwrap();
        // round(1.234567 * 48000) == 59259; duration round(..., 4) == 1.2346.
        assert_eq!(facts.samples, 59259);
        assert_eq!(facts.duration, 1.2346);
        assert_eq!(facts.sample_rate, 48000);
        assert_eq!(facts.channels, 1);
        assert_eq!(facts.codec, "mp3");
    }

    #[test]
    fn sound_probe_derives_duration_when_missing_and_truncates_codec() {
        let payload = json!({
            "streams": [{
                "codec_name": "abcdefghijklmnopqrstuvwxyz0123456789ABCDEF",
                "sample_rate": 44100,
                "channels": 1,
                "duration_ts": 88200,
                "time_base": "1/44100"
            }]
        });
        let facts = parse_sound_payload(&payload).unwrap();
        assert_eq!(facts.samples, 88200);
        assert_eq!(facts.duration, 2.0);
        assert_eq!(facts.codec.chars().count(), 40);
        assert_eq!(facts.codec, "abcdefghijklmnopqrstuvwxyz0123456789ABCD");
    }

    #[test]
    fn sound_probe_uses_python_int_semantics_for_headers() {
        let bad_rate = json!({
            "streams": [{"sample_rate": "48000.0", "channels": 1}]
        });
        let error = parse_sound_payload(&bad_rate).unwrap_err();
        assert_eq!(error.message, NO_SOUND);

        let float_ticks = json!({
            "format": {"duration": "2.0"},
            "streams": [{
                "sample_rate": "48000",
                "channels": 2,
                "duration_ts": "96000.0",
                "time_base": "1/48000",
                "duration": "2.0"
            }]
        });
        let facts = parse_sound_payload(&float_ticks).unwrap();
        // int("96000.0") raises in Python, so the seconds x rate fallback wins.
        assert_eq!(facts.samples, 96000);
    }

    #[test]
    fn sound_probe_rejects_files_without_a_readable_stream() {
        for payload in [
            json!({}),
            json!({"streams": []}),
            json!({"streams": [{"sample_rate": "800", "channels": 2}]}),
            json!({"streams": [{"sample_rate": "48000", "channels": 0}]}),
            json!({"streams": [{"sample_rate": "48000", "channels": 2}]}),
        ] {
            let error = parse_sound_payload(&payload).unwrap_err();
            assert_eq!(error.message, NO_SOUND);
        }
    }

    #[test]
    fn frame_timestamp_matches_python_clamping() {
        assert!((frame_timestamp(0, 10.0, 1.0) - 0.05).abs() < 1e-12);
        assert_eq!(frame_timestamp(9, 10.0, 1.0), 0.9);
        assert_eq!(frame_timestamp(5, 10.0, 0.0), 0.0);
        assert_eq!(frame_timestamp(-1, 10.0, 1.0), 0.05);
    }

    #[test]
    #[ignore = "needs ffmpeg; set CINEO_FFMPEG_TEST=1 and run with --ignored"]
    fn probes_and_extracts_generated_media() {
        if std::env::var("CINEO_FFMPEG_TEST").as_deref() != Ok("1") {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let video = directory.path().join("video.mp4");
        let sound = directory.path().join("sound.wav");

        let status = Command::new(locate("ffmpeg"))
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=1:size=64x48:rate=10",
                "-c:v",
                "mpeg4",
                "-pix_fmt",
                "yuv420p",
                "-y",
            ])
            .arg(&video)
            .status()
            .unwrap();
        assert!(status.success());
        let status = Command::new(locate("ffmpeg"))
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=0.5:sample_rate=48000",
                "-c:a",
                "pcm_s16le",
                "-y",
            ])
            .arg(&sound)
            .status()
            .unwrap();
        assert!(status.success());

        let info = probe_video(&video).unwrap();
        assert_eq!(info["stream_count"], json!(1));
        assert!((info["duration"].as_f64().unwrap() - 1.0).abs() < 0.01);
        assert!((info["fps"].as_f64().unwrap() - 10.0).abs() < 1e-9);
        assert_eq!(info["frame_count"], json!(10));
        assert!(info["bytes"].as_u64().unwrap() > 0);

        let jpeg = extract_frame(&video, 5, 10.0, 64).unwrap();
        assert!(jpeg.starts_with(&[0xff, 0xd8]));
        let image = image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg).unwrap();
        assert_eq!(image.width(), 64);
        assert_eq!(image.height(), 48);

        let facts = probe_sound(&sound).unwrap();
        assert_eq!(facts["kind"], json!("audio"));
        assert_eq!(facts["samples"], json!(24000));
        assert_eq!(facts["sample_rate"], json!(48000));
        assert_eq!(facts["channels"], json!(1));
        assert_eq!(facts["codec"], json!("pcm_s16le"));
        assert!((facts["duration"].as_f64().unwrap() - 0.5).abs() < 1e-4);
        let item_id = facts["item_id"].as_str().unwrap();
        assert!(item_id.starts_with("file:"));
        assert_eq!(item_id.len(), "file:".len() + 64);
    }
}
