#![allow(dead_code)]
//! Song maps (`core/dashboard/music_core/song_map.py` and
//! `routes/music/song_map_1.py`): cached maps are read as stored, an absent
//! engine names every track "Not installed", and starts/status follow the
//! reference job envelope. The DSP engine itself is external.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::music_cache;

pub const SCHEMA: &str = "studio.song-map/1";
pub const ENGINE_SCHEMA: &str = "studio.song-engine/1";

const TRACKS: [(&str, &str, &str); 12] = [
    ("sections", "Sections", "spans"),
    ("loudness_mix", "Level", "curve"),
    ("loudness_instrumental", "Level (instr.)", "curve"),
    ("novelty", "Novelty", "curve"),
    ("kick", "Kick", "events"),
    ("snare", "Snare", "events"),
    ("hat", "Hat", "events"),
    ("crash", "Crash", "events"),
    ("silence", "Silence", "spans"),
    ("risers", "Risers", "spans"),
    ("melody", "Melody", "curve"),
    ("words", "Words", "events"),
];

pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path).map_err(|error| error.to_string())?;
    let mut digest = Sha256::new();
    std::io::copy(&mut file, &mut digest).map_err(|error| error.to_string())?;
    Ok(hex::encode(digest.finalize()))
}

pub fn engine_dir() -> PathBuf {
    if let Some(value) = std::env::var_os("FILM_SUITE_SONG_ENGINE_DIR") {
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
    base.join("hermes/film-suite/engines/song-analysis")
}

/// `locate()`: the installed engine record and the sha256 of `engine.json`.
pub fn locate() -> (Option<Value>, Option<String>) {
    let path = engine_dir().join("engine.json");
    let Ok(raw) = std::fs::read(&path) else {
        return (None, None);
    };
    let Ok(record) = serde_json::from_slice::<Value>(&raw) else {
        return (None, None);
    };
    if !record.is_object() || record.get("schema").and_then(Value::as_str) != Some(ENGINE_SCHEMA) {
        return (None, None);
    }
    let python = record.get("python").and_then(Value::as_str);
    let runner = record.get("runner").and_then(Value::as_str);
    let (Some(python), Some(runner)) = (python, runner) else {
        return (None, None);
    };
    if !Path::new(python).is_file() || !Path::new(runner).is_file() {
        return (None, None);
    }
    (Some(record), Some(music_cache::sha256_bytes(&raw)))
}

pub fn cache_path(cache_dir: &Path, track: &str, engine_sha: &str) -> PathBuf {
    cache_dir.join(format!("{track}-{}.json", &engine_sha[..16]))
}

pub fn read_cached(home: &Path, track: &str) -> Option<Value> {
    let (_record, engine_sha) = locate();
    let engine_sha = engine_sha?;
    let cache_dir = music_cache::song_map_dir(home)?;
    let text = std::fs::read_to_string(cache_path(&cache_dir, track, &engine_sha)).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    if value.get("schema").and_then(Value::as_str) != Some(SCHEMA)
        || value.get("track_sha256").and_then(Value::as_str) != Some(track)
        || value.get("engine_sha256").and_then(Value::as_str) != Some(engine_sha.as_str())
    {
        return None;
    }
    Some(value)
}

pub fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

fn track(id: &str, name: &str, kind: &str) -> Value {
    json!({
        "id": id,
        "name": name,
        "kind": kind,
        "status": "not_installed",
        "status_label": "Not installed",
        "reason": "not_installed",
        "reason_text": "The song engine is not installed",
        "engine": {"id": null, "version": null},
        "confidence": null,
        "data": null
    })
}

/// `assemble` with no engine: every track named "Not installed", never a
/// silent fallback to another method.
pub fn not_installed(track_sha256: &str) -> Value {
    let tracks: Vec<Value> = TRACKS
        .iter()
        .map(|(id, name, kind)| track(id, name, kind))
        .collect();
    json!({
        "schema": SCHEMA,
        "track_sha256": track_sha256,
        "engine_sha256": null,
        "lyrics_sha256": null,
        "duration": 0.0,
        "clock": {
            "unit": "seconds",
            "beats": [],
            "downbeats": [],
            "bars": [],
            "bar_rule": "bar = 1-based bar number + fraction of the bar (beats between downbeats split evenly)"
        },
        "tracks": tracks,
        "stems": {},
        "job": null,
        "made_at": now()
    })
}

#[derive(Debug)]
pub struct SongMapJob {
    pub id: String,
    pub track_sha256: String,
    pub status: String,
    pub progress: f64,
    pub stage: String,
    pub result: Option<Value>,
    pub error: Option<Value>,
    pub kind: String,
}

impl SongMapJob {
    pub fn public(&self) -> Value {
        let mut out = json!({
            "ok": true,
            "job_id": self.id,
            "track_sha256": self.track_sha256,
            "status": self.status,
            "progress": music_cache::round_places(self.progress, 3),
            "stage": self.stage,
            "kind": self.kind
        });
        if self.status == "done" {
            out["map"] = self.result.clone().unwrap_or(Value::Null);
        }
        if self.status == "error" {
            out["error"] = self.error.clone().unwrap_or(Value::Null);
        }
        out
    }
}

pub fn jobs() -> &'static Mutex<Vec<SongMapJob>> {
    static JOBS: OnceLock<Mutex<Vec<SongMapJob>>> = OnceLock::new();
    JOBS.get_or_init(|| Mutex::new(Vec::new()))
}

pub fn start_job(track_sha256: &str) -> Value {
    let mut guard = jobs().lock().expect("song map jobs");
    if let Some(job) = guard
        .iter()
        .find(|job| job.track_sha256 == track_sha256 && job.status == "running")
    {
        return job.public();
    }
    guard.retain(|job| job.status == "running" || job.status == "done" || job.status == "error");
    if guard.len() >= 16 {
        let excess = guard.len() - 15;
        guard.drain(0..excess);
    }
    guard.push(SongMapJob {
        id: format!("smap_{}", uuid::Uuid::new_v4().simple()),
        track_sha256: track_sha256.to_string(),
        status: "running".to_string(),
        progress: 0.0,
        stage: "starting".to_string(),
        result: None,
        error: None,
        kind: "map".to_string(),
    });
    let public = guard.last().expect("song map job").public();
    let id = guard.last().expect("song map job").id.clone();
    drop(guard);
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(20));
        let jobs = jobs();
        let mut jobs = jobs.lock().expect("song map jobs");
        if let Some(job) = jobs.iter_mut().find(|job| job.id == id) {
            if job.status == "running" {
                job.status = "error".to_string();
                job.stage = "error".to_string();
                job.error = Some(json!({
                    "code": "song_map_failed",
                    "message": "The song map failed",
                    "detail": "SongEngineUnavailable"
                }));
            }
        }
    });
    public
}

pub fn job_by_id(id: &str) -> Option<Value> {
    jobs()
        .lock()
        .expect("song map jobs")
        .iter()
        .find(|job| job.id == id)
        .map(SongMapJob::public)
}

pub fn running_for(track_sha256: &str) -> Option<Value> {
    jobs()
        .lock()
        .expect("song map jobs")
        .iter()
        .find(|job| job.track_sha256 == track_sha256 && job.status == "running")
        .map(SongMapJob::public)
}

pub fn map_with_meta(track_sha256: &str, stored: Option<Value>) -> Value {
    let (_record, engine_sha) = locate();
    json!({
        "ok": true,
        "schema": SCHEMA,
        "track_sha256": track_sha256,
        "map": stored,
        "engine": {"installed": engine_sha.is_some(), "engine_sha256": engine_sha},
        "job": running_for(track_sha256)
    })
}

#[allow(dead_code)]
fn _unused(map: &Map<String, Value>) -> usize {
    map.len()
}
