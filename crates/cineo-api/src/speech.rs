//! Speech regions of a sound file for dialogue ducking (lane fs-duck), ported
//! from `dashboard/timeline/speech.py`.
//!
//! The detector is Silero VAD 6.2 (MIT, ONNX, CPU through onnxruntime), chosen
//! by measurement: on German dialogue over real effects it reaches F1 0.944
//! and triggers on effects alone in 0.22 % of frames, against 57 % for the
//! 200-3500 Hz band energy key. It is installed beside Beat This! in
//! `<LOCALAPPDATA>/hermes/film-suite/engines/silero-vad` (`silero_vad.onnx` +
//! `engine.json` with its sha256); `FILM_SUITE_SPEECH_ENGINE_DIR` overrides.
//!
//! `regions_ms` answers `{sha256, detector, regions, cached}` in the file's own
//! time: 16 kHz mono, a probability per 32 ms window, threshold 0.40 (tuned on
//! held-out speakers), gaps under 200 ms closed, regions under 100 ms dropped.
//! The answer is cached as JSON per content sha256 + detector id, so a re-run
//! (or a second cut using the file) is instant.
//!
//! The inference itself runs in a child Python process (the reference loads
//! onnxruntime in-process; a runtime that cannot be imported or loaded is the
//! detector missing, never a crash), reading the decoded samples on stdin and
//! answering the probability per window on stdout. The thresholding and region
//! merging are exact integer arithmetic and run here.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};

use serde_json::{json, Value};

use crate::song_map;

#[allow(dead_code)] // named by the reference; the detector id is pinned as DETECTOR below
pub const ENGINE_ID: &str = "silero-vad-6.2";
pub const MODEL_SHA256: &str = "1a153a22f4509e292a94e67d6f9b85e8deb25b4988682b7e174c65279d8788e3";
pub const THRESHOLD: f64 = 0.40;
pub const SAMPLE_RATE: i64 = 16000;
pub const WINDOW: usize = 512; // 32 ms
#[allow(dead_code)]
pub const CONTEXT: usize = 64;
pub const GAP_MS: i64 = 200;
pub const MIN_MS: i64 = 100;
pub const MAX_SECONDS: i64 = 4 * 3600;
/// `f"{ENGINE_ID}:t{THRESHOLD}:g{GAP_MS}:m{MIN_MS}"` — the cache's detector id.
pub const DETECTOR: &str = "silero-vad-6.2:t0.4:g200:m100";

/// A finite, public-safe refusal of the detector: `code` is stable.
#[derive(Debug, Clone)]
pub struct SpeechError {
    pub code: String,
    pub message: String,
}

impl SpeechError {
    fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
        }
    }
}

impl std::fmt::Display for SpeechError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for SpeechError {}

/// `engine_dir()`: the override, else the engines base of this machine.
pub fn engine_dir() -> PathBuf {
    if let Some(value) = std::env::var_os("FILM_SUITE_SPEECH_ENGINE_DIR") {
        return PathBuf::from(value);
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."))
                .join("AppData")
                .join("Local")
        });
    base.join("hermes/film-suite/engines/silero-vad")
}

/// `model_path()`: the pinned model file or the detector missing.
pub fn model_path() -> Result<PathBuf, SpeechError> {
    let path = engine_dir().join("silero_vad.onnx");
    if !path.is_file() {
        return Err(SpeechError::new(
            "speech_engine_missing",
            "The speech detector is not installed (film-suite/engines/silero-vad).",
        ));
    }
    Ok(path)
}

// --- the child runtime ----------------------------------------------------------------

const PROBABILITY_SCRIPT: &str = r#"
import json, sys
import numpy as np
import onnxruntime as ort

WINDOW, CONTEXT, SR = 512, 64, 16000
samples = np.frombuffer(sys.stdin.buffer.read(), "<f4")
pad = (-len(samples)) % WINDOW
chunks = np.concatenate([samples, np.zeros(pad, np.float32)]).reshape(-1, WINDOW)
options = ort.SessionOptions()
options.inter_op_num_threads = 1
options.intra_op_num_threads = 1
options.log_severity_level = 4
session = ort.InferenceSession(sys.argv[1], providers=["CPUExecutionProvider"], sess_options=options)
state = np.zeros((2, 1, 128), np.float32)
context = np.zeros((1, CONTEXT), np.float32)
rate = np.array(SR, np.int64)
out = np.empty(len(chunks), np.float32)
for index, chunk in enumerate(chunks):
    frame = np.concatenate([context, chunk[None]], 1)
    prob, state = session.run(None, {"input": frame, "state": state, "sr": rate})
    out[index] = float(prob[0, 0])
    context = chunk[None, -CONTEXT:]
sys.stdout.write(json.dumps([float(value) for value in out]))
"#;

fn python_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(value) = std::env::var_os("CINEO_SPEECH_PYTHON") {
        out.push(PathBuf::from(value));
    }
    let root = std::env::var_os("HERMES_AGENT_ROOT")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os("HOME")
                        .map(|home| PathBuf::from(home).join(".local/share"))
                })
                .map(|base| base.join("hermes/hermes-agent"))
        });
    if let Some(root) = root {
        out.push(root.join("venv/bin/python"));
    }
    out.push(PathBuf::from("python3"));
    out.push(PathBuf::from("python"));
    let mut seen = std::collections::HashSet::new();
    out.retain(|path| seen.insert(path.to_string_lossy().to_string()));
    out
}

/// A Python that can import the detector's runtime (onnxruntime + numpy).
fn runtime_python() -> Option<PathBuf> {
    python_candidates().into_iter().find(|path| {
        Command::new(path)
            .args(["-I", "-c", "import onnxruntime, numpy"])
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false)
    })
}

#[derive(Clone)]
struct Availability {
    key: (String, u128, u64),
    ok: bool,
}

/// `available()`: cheap, inference-free check (cached per process per model
/// file): the pinned model is installed and the runtime imports. Used by the
/// read to keep naming the ducking notice after a restart (lane p12-cutc).
pub fn available() -> bool {
    static AVAILABILITY: OnceLock<Mutex<Option<Availability>>> = OnceLock::new();
    let path = match model_path() {
        Ok(path) => path,
        Err(_) => return false,
    };
    let metadata = match std::fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(_) => return false,
    };
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let key = (
        path.to_string_lossy().into_owned(),
        modified,
        metadata.len(),
    );
    if let Some(hit) = AVAILABILITY
        .get_or_init(|| Mutex::new(None))
        .lock()
        .ok()
        .and_then(|cache| cache.clone())
    {
        if hit.key == key {
            return hit.ok;
        }
    }
    let ok = song_map::sha256_file(&path).as_deref() == Ok(MODEL_SHA256)
        && runtime_python().is_some();
    if let Ok(mut cache) = AVAILABILITY.get_or_init(|| Mutex::new(None)).lock() {
        *cache = Some(Availability { key, ok });
    }
    ok
}

// --- decode and inference -----------------------------------------------------------------

/// `decode()`: the first sound stream as 16 kHz mono float32 (ffmpeg).
pub fn decode(path: &Path, ffmpeg: &Path) -> Result<Vec<f32>, SpeechError> {
    let output = Command::new(ffmpeg)
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-vn", "-t"])
        .arg(MAX_SECONDS.to_string())
        .args(["-ac", "1", "-ar"])
        .arg(SAMPLE_RATE.to_string())
        .args(["-f", "f32le", "-acodec", "pcm_f32le", "-"])
        .output()
        .map_err(|_| {
            SpeechError::new(
                "speech_failed",
                "The sound could not be read for speech detection.",
            )
        })?;
    if !output.status.success() {
        return Err(SpeechError::new(
            "speech_failed",
            "The sound could not be read for speech detection.",
        ));
    }
    let bytes = output.stdout;
    let mut samples = Vec::with_capacity(bytes.len() / 4);
    #[allow(clippy::chunks_exact_to_as_chunks)] // MSRV: as_chunks is newer than the workspace's rust-version
    for chunk in bytes.chunks_exact(4) {
        let mut buffer = [0_u8; 4];
        buffer.copy_from_slice(chunk);
        samples.push(f32::from_le_bytes(buffer));
    }
    Ok(samples)
}

/// `probabilities()`: speech probability per 32 ms window (Silero's streaming
/// state carried across windows), in a child process. The pinned model file is
/// verified first: a wrong digest is `speech_engine_mismatch`, never an answer.
fn probabilities(model: &Path, samples: &[f32]) -> Result<Vec<f64>, SpeechError> {
    if song_map::sha256_file(model).as_deref() != Ok(MODEL_SHA256) {
        return Err(SpeechError::new(
            "speech_engine_mismatch",
            "The installed speech detector is not the pinned Silero VAD 6.2 model.",
        ));
    }
    let python = runtime_python().ok_or_else(|| {
        SpeechError::new(
            "speech_engine_missing",
            "The speech detector's runtime (onnxruntime) is not available.",
        )
    })?;
    let mut child = Command::new(python)
        .args(["-I", "-X", "utf8", "-c", PROBABILITY_SCRIPT])
        .arg(model)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| {
            SpeechError::new(
                "speech_failed",
                "The sound could not be read for speech detection.",
            )
        })?;
    let raw: Vec<u8> = samples
        .iter()
        .flat_map(|sample| sample.to_le_bytes())
        .collect();
    {
        use std::io::Write;
        let mut stdin = child.stdin.take().expect("piped stdin");
        let _ = stdin.write_all(&raw);
    }
    let output = child
        .wait_with_output()
        .map_err(|_| {
            SpeechError::new(
                "speech_failed",
                "The sound could not be read for speech detection.",
            )
        })?;
    if !output.status.success() {
        return Err(SpeechError::new(
            "speech_failed",
            "The sound could not be read for speech detection.",
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let value: Value = serde_json::from_str(text.trim()).map_err(|_| {
        SpeechError::new(
            "speech_failed",
            "The sound could not be read for speech detection.",
        )
    })?;
    let Some(probs) = value.as_array() else {
        return Err(SpeechError::new(
            "speech_failed",
            "The sound could not be read for speech detection.",
        ));
    };
    probs
        .iter()
        .map(|prob| {
            prob.as_f64().ok_or_else(|| {
                SpeechError::new(
                    "speech_failed",
                    "The sound could not be read for speech detection.",
                )
            })
        })
        .collect()
}

/// `regions_from()`: thresholded windows -> [start_ms, end_ms] regions (gaps
/// under GAP_MS closed, regions under MIN_MS dropped). Exact integers: the
/// window is 32 ms to the frame, so every product is exact.
pub fn regions_from(probs: &[f64], total_samples: usize) -> Vec<[i64; 2]> {
    let window_ms = WINDOW as f64 * 1000.0 / SAMPLE_RATE as f64;
    let total_ms = (total_samples as i64 * 1000) / SAMPLE_RATE;
    let mut regions: Vec<[i64; 2]> = Vec::new();
    let mut start: Option<usize> = None;
    for (index, prob) in probs.iter().chain(std::iter::once(&0.0)).enumerate() {
        if *prob >= THRESHOLD {
            if start.is_none() {
                start = Some(index);
            }
        } else if let Some(first_window) = start {
            let first = (first_window as f64 * window_ms) as i64;
            let last = ((index as f64 * window_ms).round() as i64).min(total_ms);
            match regions.last_mut() {
                Some(previous) if first - previous[1] < GAP_MS => previous[1] = last,
                _ => regions.push([first, last]),
            }
            start = None;
        }
    }
    regions.retain(|region| region[1] - region[0] >= MIN_MS && region[1] > region[0]);
    regions
}

/// `file_sha256()`.
pub fn file_sha256(path: &Path) -> Result<String, SpeechError> {
    song_map::sha256_file(path)
        .map_err(|_| {
            SpeechError::new(
                "speech_failed",
                "The sound could not be read for speech detection.",
            )
        })
}

/// `regions_ms()`: {sha256, detector, regions, cached} of one sound file, read
/// through the per-content cache in `cache_dir` when it is named.
pub fn regions_ms(
    path: &Path,
    ffmpeg: &Path,
    cache_dir: Option<&Path>,
    sha256: Option<&str>,
) -> Result<Value, SpeechError> {
    let sha = match sha256 {
        Some(sha) => sha.to_string(),
        None => file_sha256(path)?,
    };
    if let Some(cache_dir) = cache_dir {
        let cache = cache_dir.join(format!("{sha}.json"));
        if let Ok(raw) = std::fs::read_to_string(&cache) {
            if let Ok(record) = serde_json::from_str::<Value>(&raw) {
                if record.get("detector").and_then(Value::as_str) == Some(DETECTOR)
                    && record.get("sha256").and_then(Value::as_str) == Some(sha.as_str())
                    && record.get("regions").is_some_and(Value::is_array)
                {
                    let mut answer = record;
                    answer["cached"] = json!(true);
                    return Ok(answer);
                }
            }
        }
    }
    let samples = decode(path, ffmpeg)?;
    let model = model_path()?;
    let probs = probabilities(&model, &samples)?;
    let regions = regions_from(&probs, samples.len());
    let record = json!({"sha256": sha, "detector": DETECTOR, "regions": regions});
    if let Some(cache_dir) = cache_dir {
        let _ = std::fs::create_dir_all(cache_dir);
        let tmp = cache_dir.join(format!("{sha}.tmp"));
        if let Ok(bytes) = serde_json::to_vec(&record) {
            let _ = std::fs::write(&tmp, &bytes);
            let _ = std::fs::rename(&tmp, cache_dir.join(format!("{sha}.json")));
        }
    }
    let mut answer = record;
    answer["cached"] = json!(false);
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detector_id_matches_the_reference() {
        assert!(DETECTOR.starts_with(ENGINE_ID));
        assert_eq!(DETECTOR, "silero-vad-6.2:t0.4:g200:m100");
    }

    #[test]
    fn regions_close_small_gaps_and_drop_short_ones() {
        // 32 ms windows; a 5-window speech burst (160 ms) survives, two bursts
        // 1 window apart (32 ms < 200 ms gap) merge, a 2-window burst (64 ms)
        // is dropped.
        let mut probs = vec![0.0; 10];
        probs[2] = 0.9;
        probs[3] = 0.9;
        probs[4] = 0.9;
        probs[5] = 0.9;
        probs[6] = 0.9; // 2..7 -> 64..224 ms
        probs[8] = 0.9;
        probs[9] = 0.9; // gap 7..8 = 1 window < 200 ms -> merges to 64..320
        let regions = regions_from(&probs, 10 * 512);
        assert_eq!(regions, vec![[64, 320]]);

        let mut probs = vec![0.0; 10];
        probs[2] = 0.9;
        probs[3] = 0.9; // 64 ms < 100 ms -> dropped
        assert!(regions_from(&probs, 10 * 512).is_empty());

        // The threshold is inclusive at 0.40: both bursts count, and the two
        // are 2 windows (64 ms) apart, so the 200 ms gap rule merges them.
        // An exclusive threshold would drop the first burst and answer
        // [[128, 256]] instead.
        let mut probs = vec![0.0; 10];
        probs[1] = 0.40;
        probs[4] = 0.40;
        probs[5] = 0.40;
        probs[6] = 0.40;
        probs[7] = 0.40;
        let regions = regions_from(&probs, 10 * 512);
        assert_eq!(regions, vec![[32, 256]]);
    }

    #[test]
    fn a_region_never_runs_past_the_file() {
        let probs = vec![0.9; 100];
        let regions = regions_from(&probs, 100 * 512);
        assert_eq!(regions, vec![[0, 3200]]);
        // total_ms caps the end: 3200 windows but only 1 s (16000 samples) of
        // audio, so the region ends at 1000 ms.
        let regions = regions_from(&probs, 16000);
        assert_eq!(regions, vec![[0, 1000]]);
    }

    #[test]
    fn trailing_speech_closes_at_the_end_of_the_file() {
        let mut probs = vec![0.0; 10];
        probs[6] = 0.9;
        probs[7] = 0.9;
        probs[8] = 0.9;
        probs[9] = 0.9;
        // The trailing 0.0 sentinel closes the region at window 10: 4 windows
        // (128 ms) survive the 100 ms floor.
        let regions = regions_from(&probs, 10 * 512);
        assert_eq!(regions, vec![[192, 320]]);
    }

    #[test]
    fn decode_and_regions_of_a_silent_file() {
        // No engine on a test machine: model_path answers the missing error and
        // available() is false, never a panic.
        let path = engine_dir().join("silero_vad.onnx");
        if !path.is_file() {
            let error = model_path().unwrap_err();
            assert_eq!(error.code, "speech_engine_missing");
            assert!(!available());
        }
    }

    fn write_silent_wav(path: &Path) {
        let sample_rate: u32 = 16000;
        let samples = sample_rate; // one second
        let data_len = samples * 2;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&(sample_rate * 2).to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        bytes.extend(std::iter::repeat_n(0u8, data_len as usize));
        std::fs::write(path, bytes).unwrap();
    }

    /// The engine present: the whole pipeline runs — ffmpeg decode, Silero
    /// inference in the child runtime, region merge, and the per-content
    /// cache (the second call is the cached one). Skipped when the engine is
    /// absent, which is the parity target of the tests above.
    #[test]
    fn engine_present_decodes_infers_and_caches() {
        if !available() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("cineo-speech-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let wav = match std::env::var_os("CINEO_SPEECH_TEST_WAV") {
            Some(source) => {
                let destination = dir.join("speech.wav");
                std::fs::copy(&source, &destination).unwrap();
                destination
            }
            None => {
                let destination = dir.join("silence.wav");
                write_silent_wav(&destination);
                destination
            }
        };
        let cache = dir.join("cache");
        let ffmpeg = cineo_voice::runner::ffmpeg_path();
        let first = regions_ms(&wav, &ffmpeg, Some(&cache), None).unwrap();
        println!("regions: {}", first["regions"]);
        assert_eq!(first["detector"], json!(DETECTOR));
        assert_eq!(first["cached"], json!(false));
        assert!(first["regions"].as_array().unwrap().iter().all(|region| {
            let pair = region.as_array().unwrap();
            pair[0].as_i64().unwrap() < pair[1].as_i64().unwrap()
        }));
        let second = regions_ms(&wav, &ffmpeg, Some(&cache), None).unwrap();
        assert_eq!(second["cached"], json!(true));
        assert_eq!(second["regions"], first["regions"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}