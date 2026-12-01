//! Source resolver: `ref -> {path, frames, rate, width, height, has_audio}`.
//!
//! Ported from `core/dashboard/timeline_export/resolver.py`. Facts are measured
//! with ffprobe; a still has no frame count and spans any length.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::timebase::Rational;
use crate::ExportError;

pub const STILL_SUFFIXES: &[&str] = &["png", "jpg", "jpeg", "webp", "tif", "tiff", "bmp"];
pub const MOVING_SUFFIXES: &[&str] = &["mp4", "mov", "m4v", "mkv", "webm"];

pub fn suffix_is_still(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .is_some_and(|suffix| STILL_SUFFIXES.contains(&suffix.as_str()))
}

pub fn suffix_is_moving(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .is_some_and(|suffix| MOVING_SUFFIXES.contains(&suffix.as_str()))
}

#[derive(Clone, Debug)]
pub struct SourceInfo {
    pub path: PathBuf,
    pub frames: Option<i64>,
    pub rate: Option<Rational>,
    pub width: i64,
    pub height: i64,
    pub has_audio: bool,
    pub vfr: bool,
}

impl SourceInfo {
    pub fn is_still(&self) -> bool {
        self.frames.is_none()
    }
}

#[derive(Clone, Debug)]
pub struct MusicInfo {
    pub path: PathBuf,
    pub duration: Rational,
    pub sample_rate: i64,
    pub channels: i64,
    pub link: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct SoundInfo {
    pub path: PathBuf,
    pub sample_rate: i64,
    pub channels: i64,
    pub samples: Option<i64>,
    pub link: Option<PathBuf>,
}

pub trait Resolver {
    fn resolve(&self, source: &Value) -> Option<SourceInfo>;
    fn resolve_music(&self, music: &Value) -> Option<MusicInfo>;
    fn resolve_sound(&self, source: &Value) -> Option<SoundInfo> {
        let info = self.resolve(source)?;
        if !info.has_audio {
            return None;
        }
        Some(SoundInfo {
            path: info.path,
            sample_rate: 48000,
            channels: 2,
            samples: None,
            link: None,
        })
    }
}

const UNAVAILABLE: &str = "ffmpeg/ffprobe is not available at the configured path.";

pub fn probe_error(message: &str) -> ExportError {
    ExportError::new("source_unreadable", message)
}

/// Run one fixed argv with an optional Stop poll, answering stdout.
pub fn run_capture(
    args: &[String],
    cancel: Option<&dyn Fn() -> bool>,
    timeout: Duration,
    failure: ExportError,
) -> Result<String, ExportError> {
    let mut child = Command::new(&args[0])
        .args(&args[1..])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| ExportError::new("ffmpeg_unavailable", UNAVAILABLE))?;
    let deadline = Instant::now() + timeout;
    let mut cancelled = false;
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {}
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(failure);
            }
        }
        if cancel.is_some_and(|should_cancel| should_cancel()) {
            cancelled = true;
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        if Instant::now() > deadline {
            timed_out = true;
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if cancelled {
        return Err(ExportError::new("cancelled", "The export was cancelled."));
    }
    if timed_out {
        return Err(failure);
    }
    let output = child
        .wait_with_output()
        .map_err(|_| ExportError::new("ffmpeg_unavailable", UNAVAILABLE))?;
    if !output.status.success() {
        return Err(failure);
    }
    String::from_utf8(output.stdout).map_err(|_| failure)
}

fn ffprobe_json(ffprobe: &Path, path: &Path) -> Result<Value, ExportError> {
    let args: Vec<String> = vec![
        ffprobe.to_string_lossy().to_string(),
        "-v".into(),
        "error".into(),
        "-show_entries".into(),
        "format=duration:stream=index,codec_type,codec_name,width,height,avg_frame_rate,r_frame_rate,nb_frames,duration,sample_rate,channels".into(),
        "-of".into(),
        "json".into(),
        path.to_string_lossy().to_string(),
    ];
    let stdout = run_capture(
        &args,
        None,
        Duration::from_secs(120),
        ExportError::new(
            "source_unreadable",
            &format!("ffprobe could not read {}.", path.display()),
        ),
    )?;
    serde_json::from_str(&stdout).map_err(|_| {
        ExportError::new(
            "source_unreadable",
            &format!("ffprobe could not read {}.", path.display()),
        )
    })
}

fn rational_text(text: Option<&Value>) -> Option<Rational> {
    let text = text?.as_str()?;
    let (a, b) = text.split_once('/')?;
    let num: i64 = a.parse().ok()?;
    let den: i64 = b.parse().ok()?;
    if num <= 0 || den <= 0 {
        return None;
    }
    Some(Rational::new(num, den))
}

const STANDARD_RATES: [Rational; 10] = [
    Rational {
        num: 24000,
        den: 1001,
    },
    Rational { num: 24, den: 1 },
    Rational { num: 25, den: 1 },
    Rational {
        num: 30000,
        den: 1001,
    },
    Rational { num: 30, den: 1 },
    Rational { num: 48, den: 1 },
    Rational { num: 50, den: 1 },
    Rational {
        num: 60000,
        den: 1001,
    },
    Rational { num: 60, den: 1 },
    Rational { num: 120, den: 1 },
];

pub fn nominal_rate(avg: Option<Rational>, real: Option<Rational>) -> (Option<Rational>, bool) {
    match (avg, real) {
        (None, None) => (None, false),
        (None, Some(real)) => (Some(real), false),
        (Some(avg), None) => (Some(avg), false),
        (Some(avg), Some(real)) => {
            let diff = avg.over(real).minus(Rational::whole(1)).as_f64().abs();
            if diff <= 0.001 {
                (Some(avg), false)
            } else {
                let best = STANDARD_RATES
                    .iter()
                    .min_by(|a, b| {
                        (a.as_f64() - avg.as_f64())
                            .abs()
                            .partial_cmp(&(b.as_f64() - avg.as_f64()).abs())
                            .unwrap_or(std::cmp::Ordering::Equal)
                    })
                    .copied()
                    .expect("rates");
                (Some(best), true)
            }
        }
    }
}

/// Decoded video frame count (exact, slower than the container's nb_frames).
pub fn count_frames(
    ffprobe: &Path,
    path: &Path,
    cancel: Option<&dyn Fn() -> bool>,
) -> Result<i64, ExportError> {
    let unreadable = ExportError::new(
        "source_unreadable",
        &format!("ffprobe could not count frames of {}.", path.display()),
    );
    let args: Vec<String> = vec![
        ffprobe.to_string_lossy().to_string(),
        "-v".into(),
        "error".into(),
        "-count_frames".into(),
        "-select_streams".into(),
        "v:0".into(),
        "-show_entries".into(),
        "stream=nb_read_frames".into(),
        "-of".into(),
        "default=nw=1:nk=1".into(),
        path.to_string_lossy().to_string(),
    ];
    let stdout = run_capture(&args, cancel, Duration::from_secs(600), unreadable)?;
    Ok(stdout
        .trim()
        .lines()
        .next()
        .and_then(|line| line.trim().parse::<i64>().ok())
        .unwrap_or(0))
}

pub fn probe_source(ffprobe: &Path, path: &Path) -> Result<SourceInfo, ExportError> {
    let payload = ffprobe_json(ffprobe, path)?;
    let streams = payload
        .get("streams")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let Some(video) = streams
        .iter()
        .find(|stream| stream.get("codec_type").and_then(Value::as_str) == Some("video"))
    else {
        return Err(probe_error(&format!("{} has no picture.", path.display())));
    };
    let width = video.get("width").and_then(Value::as_i64).unwrap_or(0);
    let height = video.get("height").and_then(Value::as_i64).unwrap_or(0);
    if width <= 0 || height <= 0 {
        return Err(probe_error(&format!(
            "{} has no picture size.",
            path.display()
        )));
    }
    let has_audio = streams
        .iter()
        .any(|stream| stream.get("codec_type").and_then(Value::as_str) == Some("audio"));
    if suffix_is_still(path) {
        return Ok(SourceInfo {
            path: path.to_path_buf(),
            frames: None,
            rate: None,
            width,
            height,
            has_audio: false,
            vfr: false,
        });
    }
    let (rate, vfr) = nominal_rate(
        rational_text(video.get("avg_frame_rate")),
        rational_text(video.get("r_frame_rate")),
    );
    let Some(rate) = rate else {
        return Err(probe_error(&format!(
            "{} has no frame rate.",
            path.display()
        )));
    };
    let frames = count_frames(ffprobe, path, None)?;
    if frames <= 0 {
        return Err(probe_error(&format!(
            "{} has no decodable frames.",
            path.display()
        )));
    }
    Ok(SourceInfo {
        path: path.to_path_buf(),
        frames: Some(frames),
        rate: Some(rate),
        width,
        height,
        has_audio,
        vfr,
    })
}

pub fn probe_music(ffprobe: &Path, path: &Path) -> Result<MusicInfo, ExportError> {
    let payload = ffprobe_json(ffprobe, path)?;
    let audio = payload
        .get("streams")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|stream| stream.get("codec_type").and_then(Value::as_str) == Some("audio"));
    let Some(audio) = audio else {
        return Err(probe_error(&format!("{} has no audio.", path.display())));
    };
    let duration_text = audio.get("duration").and_then(Value::as_str).or_else(|| {
        payload
            .get("format")
            .and_then(|format| format.get("duration"))
            .and_then(Value::as_str)
    });
    let duration = duration_text
        .and_then(parse_seconds)
        .ok_or_else(|| probe_error(&format!("{} has no duration.", path.display())))?;
    Ok(MusicInfo {
        path: path.to_path_buf(),
        duration,
        sample_rate: audio
            .get("sample_rate")
            .and_then(Value::as_str)
            .and_then(|value| value.parse().ok())
            .unwrap_or(48000),
        channels: audio.get("channels").and_then(Value::as_i64).unwrap_or(2),
        link: None,
    })
}

fn parse_seconds(text: &str) -> Option<Rational> {
    if let Some((whole, fraction)) = text.split_once('.') {
        let whole: i64 = whole.parse().ok()?;
        let digits = fraction.len() as i64;
        let value: i64 = fraction.parse().ok()?;
        Some(Rational::new(
            whole
                .saturating_mul(10_i64.pow(digits as u32))
                .saturating_add(value),
            10_i64.pow(digits as u32),
        ))
    } else {
        text.parse::<i64>().ok().map(Rational::whole)
    }
}

pub fn probe_sound(ffprobe: &Path, path: &Path) -> Result<SoundInfo, ExportError> {
    let payload = ffprobe_json(ffprobe, path)?;
    let audio = payload
        .get("streams")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|stream| stream.get("codec_type").and_then(Value::as_str) == Some("audio"));
    let Some(audio) = audio else {
        return Err(probe_error(&format!("{} has no sound.", path.display())));
    };
    let rate = audio
        .get("sample_rate")
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    let channels = audio.get("channels").and_then(Value::as_i64).unwrap_or(0);
    if rate < 1000 || channels < 1 {
        return Err(probe_error(&format!(
            "{} has no sample rate or channels.",
            path.display()
        )));
    }
    let samples = count_samples(ffprobe, path).unwrap_or(0);
    if samples < 1 {
        return Err(probe_error(&format!(
            "{} decodes to no samples.",
            path.display()
        )));
    }
    Ok(SoundInfo {
        path: path.to_path_buf(),
        sample_rate: rate,
        channels,
        samples: Some(samples),
        link: None,
    })
}

fn ffmpeg_next_to(ffprobe: &Path) -> PathBuf {
    let name = ffprobe
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("ffprobe")
        .replace("ffprobe", "ffmpeg");
    ffprobe.with_file_name(name)
}

pub fn count_samples(ffprobe: &Path, path: &Path) -> Result<i64, ExportError> {
    let ffmpeg = ffmpeg_next_to(ffprobe);
    let args: Vec<String> = vec![
        ffmpeg.to_string_lossy().to_string(),
        "-hide_banner".into(),
        "-nostats".into(),
        "-i".into(),
        path.to_string_lossy().to_string(),
        "-map".into(),
        "0:a:0".into(),
        "-af".into(),
        "astats=measure_perchannel=none:measure_overall=Number_of_samples".into(),
        "-f".into(),
        "null".into(),
        "-".into(),
    ];
    let failure = ExportError::new(
        "source_unreadable",
        &format!("ffmpeg could not decode {}.", path.display()),
    );
    let output = Command::new(&args[0])
        .args(&args[1..])
        .output()
        .map_err(|_| ExportError::new("ffmpeg_unavailable", UNAVAILABLE))?;
    if !output.status.success() {
        return Err(failure);
    }
    let text = String::from_utf8_lossy(&output.stderr);
    let found = text
        .lines()
        .rev()
        .filter_map(|line| line.rsplit(':').next())
        .map(str::trim)
        .find(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()));
    found
        .and_then(|value| value.parse::<i64>().ok())
        .ok_or(failure)
}

pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    let mut file = std::fs::File::open(path)?;
    let mut digest = Sha256::new();
    std::io::copy(&mut file, &mut digest)?;
    Ok(hex::encode(digest.finalize()))
}

/// `ref -> path` and `track_sha256 -> path` supplied by the caller; facts are measured.
pub type Confine = Box<dyn Fn(&str) -> Result<PathBuf, ()> + Send + Sync>;

pub struct ProbeResolver {
    paths: HashMap<String, PathBuf>,
    music_paths: HashMap<String, PathBuf>,
    ffprobe: PathBuf,
    confine: Confine,
    sources: RefCell<HashMap<String, Option<SourceInfo>>>,
}

impl ProbeResolver {
    pub fn new(
        paths: HashMap<String, String>,
        music_paths: HashMap<String, String>,
        ffprobe: PathBuf,
        confine: impl Fn(&str) -> Result<PathBuf, ()> + Send + Sync + 'static,
    ) -> Self {
        Self {
            paths: paths
                .into_iter()
                .map(|(key, value)| (key, PathBuf::from(value)))
                .collect(),
            music_paths: music_paths
                .into_iter()
                .map(|(key, value)| (key, PathBuf::from(value)))
                .collect(),
            ffprobe,
            confine: Box::new(confine),
            sources: RefCell::new(HashMap::new()),
        }
    }
}

impl Resolver for ProbeResolver {
    fn resolve(&self, source: &Value) -> Option<SourceInfo> {
        let reference = source.get("ref").and_then(Value::as_str)?;
        let raw = self.paths.get(reference)?;
        if let Some(cached) = self.sources.borrow().get(reference) {
            return cached.clone();
        }
        let path = (self.confine)(&raw.to_string_lossy()).ok()?;
        let facts = if path.is_file() {
            probe_source(&self.ffprobe, &path).ok()
        } else {
            None
        };
        self.sources
            .borrow_mut()
            .insert(reference.to_string(), facts.clone());
        facts
    }

    fn resolve_music(&self, music: &Value) -> Option<MusicInfo> {
        let sha = music.get("track_sha256").and_then(Value::as_str)?;
        let raw = self.music_paths.get(sha)?;
        let path = (self.confine)(&raw.to_string_lossy()).ok()?;
        if !path.is_file() || sha256_file(&path).ok()? != sha {
            return None;
        }
        probe_music(&self.ffprobe, &path).ok()
    }

    fn resolve_sound(&self, source: &Value) -> Option<SoundInfo> {
        let reference = source.get("ref").and_then(Value::as_str)?;
        let raw = self.paths.get(reference)?;
        let path = (self.confine)(&raw.to_string_lossy()).ok()?;
        if !path.is_file() {
            return None;
        }
        probe_sound(&self.ffprobe, &path).ok()
    }
}

/// Files already bound by the project's own resolver.
pub struct ResolvedResolver {
    paths: HashMap<String, PathBuf>,
    music_paths: HashMap<String, PathBuf>,
    links: HashMap<String, PathBuf>,
    ffprobe: PathBuf,
    sources: RefCell<HashMap<String, Option<SourceInfo>>>,
    sounds: RefCell<HashMap<String, Option<SoundInfo>>>,
    music: RefCell<HashMap<String, Option<MusicInfo>>>,
}

impl ResolvedResolver {
    pub fn new(
        paths: HashMap<String, PathBuf>,
        music_paths: HashMap<String, PathBuf>,
        links: HashMap<String, PathBuf>,
        ffprobe: PathBuf,
    ) -> Self {
        Self {
            paths,
            music_paths,
            links,
            ffprobe,
            sources: RefCell::new(HashMap::new()),
            sounds: RefCell::new(HashMap::new()),
            music: RefCell::new(HashMap::new()),
        }
    }
}

impl Resolver for ResolvedResolver {
    fn resolve(&self, source: &Value) -> Option<SourceInfo> {
        let reference = source.get("ref").and_then(Value::as_str)?;
        let path = self.paths.get(reference)?;
        if !path.is_file() {
            return None;
        }
        if let Some(cached) = self.sources.borrow().get(reference) {
            return cached.clone();
        }
        let facts = probe_source(&self.ffprobe, path).ok();
        self.sources
            .borrow_mut()
            .insert(reference.to_string(), facts.clone());
        facts
    }

    fn resolve_music(&self, music: &Value) -> Option<MusicInfo> {
        let sha = music.get("track_sha256").and_then(Value::as_str)?;
        let path = self.music_paths.get(sha)?;
        if !path.is_file() {
            return None;
        }
        if let Some(cached) = self.music.borrow().get(sha) {
            return cached.clone();
        }
        let facts = probe_music(&self.ffprobe, path).ok().map(|mut facts| {
            facts.link = self.links.get(&format!("file:{sha}")).cloned();
            facts
        });
        self.music
            .borrow_mut()
            .insert(sha.to_string(), facts.clone());
        facts
    }

    fn resolve_sound(&self, source: &Value) -> Option<SoundInfo> {
        let reference = source.get("ref").and_then(Value::as_str)?;
        let path = self.paths.get(reference)?;
        if !path.is_file() {
            return None;
        }
        if let Some(cached) = self.sounds.borrow().get(reference) {
            return cached.clone();
        }
        let facts = probe_sound(&self.ffprobe, path).ok().map(|mut facts| {
            facts.link = self.links.get(reference).cloned();
            facts
        });
        self.sounds
            .borrow_mut()
            .insert(reference.to_string(), facts.clone());
        facts
    }
}

/// The plan's manifest view of a source: the file name only, never a path.
pub fn public_source(info: &SourceInfo) -> Value {
    json!({
        "file_name": info.path.file_name().and_then(|name| name.to_str()).unwrap_or(""),
        "frames": info.frames,
        "rate": info.rate.map(Rational::to_value),
        "width": info.width,
        "height": info.height,
        "has_audio": info.has_audio,
        "vfr": info.vfr,
        "still": info.is_still()
    })
}
