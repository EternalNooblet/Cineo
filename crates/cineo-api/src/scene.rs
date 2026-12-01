//! `/api/scene/analyse`, `/api/scene/map` and `/api/scene/camera`: the scene
//! engine job, the stored `studio.scene-map/1` and the camera measure. Ported
//! from `core/dashboard/routes/scene/scene_1.py`,
//! `core/dashboard/scene_core/scene_engine.py` and
//! `core/dashboard/scene_core/camera_flow.py`.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::Json;
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::comfy;
use crate::{AppState, ProjectReferenceBody};

const SCENE_SCHEMA: &str = "studio.scene-map/1";
const RESULT_SCHEMA: &str = "studio.scene-runner-result/1";
const REQUEST_SCHEMA: &str = "studio.scene-runner-request/1";
const RUN_TIMEOUT: Duration = Duration::from_secs(1800);
const CAMERA_TIMEOUT: Duration = Duration::from_secs(600);
const JOBS_KEEP: usize = 32;
const PARTS: [&str; 4] = ["cuts", "speakers", "sync", "motion"];

#[derive(Debug)]
struct SceneError {
    code: &'static str,
    message: &'static str,
}

impl SceneError {
    fn new(code: &'static str, message: &'static str) -> Self {
        Self { code, message }
    }

    fn value(&self) -> Value {
        json!({"error": {"code": self.code, "message": self.message, "retryable": false}})
    }
}

fn scene_error(code: &'static str, message: &'static str) -> Response {
    Json(json!({"error": {"code": code, "message": message, "retryable": false}})).into_response()
}

fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut digest = Sha256::new();
    std::io::copy(&mut file, &mut digest)?;
    Ok(format!("{:x}", digest.finalize()))
}

fn valid_project_id(value: &str) -> bool {
    value.len() == 36
        && value.starts_with("prj_")
        && value[4..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn project_directory(
    state: &AppState,
    reference: &ProjectReferenceBody,
) -> Result<PathBuf, SceneError> {
    if !valid_project_id(&reference.project_id) {
        return Err(SceneError::new(
            "invalid_request",
            "The project is invalid.",
        ));
    }
    let directory = match reference
        .directory
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        Some(directory) => PathBuf::from(directory),
        None => cineo_store::project::find_recent(&state.layout.home, &reference.project_id)
            .map_err(|_| {
                SceneError::new(
                    "invalid_request",
                    "That project is not open on this computer.",
                )
            })?,
    };
    cineo_store::project::read_project(&directory, Some(&reference.project_id)).map_err(|_| {
        SceneError::new(
            "invalid_request",
            "That project is not open on this computer.",
        )
    })?;
    std::fs::canonicalize(&directory)
        .map_err(|_| SceneError::new("invalid_request", "The project is unavailable."))
}

fn project_roots(
    state: &AppState,
    reference: &ProjectReferenceBody,
) -> Result<(PathBuf, Vec<PathBuf>), SceneError> {
    let directory = project_directory(state, reference)?;
    let folders = cineo_store::project::project_folders(&directory, &reference.project_id)
        .map_err(|_| SceneError::new("invalid_request", "The project is unavailable."))?;
    let mut roots: Vec<PathBuf> = folders
        .approved_roots
        .iter()
        .filter_map(|root| cineo_store::roots::canonical(root))
        .collect();
    roots.push(directory.clone());
    Ok((directory, roots))
}

struct SceneFile {
    path: PathBuf,
    sha256: String,
    source: Value,
}

fn scene_file(
    state: &AppState,
    reference: &ProjectReferenceBody,
    take_id: Option<&str>,
    media_id: Option<&str>,
    path: Option<&str>,
) -> Result<SceneFile, SceneError> {
    if take_id.is_some() == path.is_some() {
        return Err(SceneError::new(
            "invalid_request",
            "Needs exactly one of a take or a file.",
        ));
    }
    let (_directory, roots) = project_roots(state, reference)?;
    let path = if let Some(take_id) = take_id {
        let row = cineo_generation::read_job(&state.layout.home, take_id)
            .filter(|row| {
                row.state == "ready" && row.project_id.as_deref() == Some(&reference.project_id)
            })
            .ok_or_else(|| {
                SceneError::new(
                    "take_unknown",
                    "That take is not a finished take of this project.",
                )
            })?;
        let Some(published) = row.published_path.filter(|path| !path.is_empty()) else {
            return Err(SceneError::new(
                "take_unreadable",
                "The take's file cannot be read.",
            ));
        };
        PathBuf::from(published)
    } else {
        let path = path.unwrap_or("");
        let canonical = std::fs::canonicalize(path).map_err(|_| {
            SceneError::new(
                "file_outside_roots",
                "The file is outside the project's approved folders.",
            )
        })?;
        if !roots.iter().any(|root| canonical.starts_with(root)) {
            return Err(SceneError::new(
                "file_outside_roots",
                "The file is outside the project's approved folders.",
            ));
        }
        canonical
    };
    if !path.is_file() {
        return Err(SceneError::new("file_missing", "The file is missing."));
    }
    let sha256 =
        sha256_file(&path).map_err(|_| SceneError::new("file_missing", "The file is missing."))?;
    if let Some(media_id) = media_id {
        if media_id != format!("file:{sha256}") {
            return Err(SceneError::new(
                "media_mismatch",
                "The file is not that Media item.",
            ));
        }
    }
    let source = json!({
        "take_id": take_id,
        "media_id": format!("file:{sha256}"),
        "sha256": sha256
    });
    Ok(SceneFile {
        path,
        sha256,
        source,
    })
}

fn engine_dir(state: &AppState) -> PathBuf {
    if let Some(value) = std::env::var_os("FILM_SUITE_SCENE_ENGINE_DIR") {
        return PathBuf::from(value);
    }
    let root = cineo_store::roots::state_root(&state.layout.home.join("plugin-data"), "engines")
        .unwrap_or_else(|_| {
            state
                .layout
                .home
                .join("plugin-data")
                .join("hermes")
                .join("film-suite")
        });
    root.join("engines").join("scene-analysis")
}

#[derive(Debug, Clone)]
struct EngineRecord {
    python: PathBuf,
    runner: PathBuf,
    weights: Value,
    weights_sha256: Value,
    comfy_root: Option<String>,
    versions: Value,
}

fn locate(engine_dir: &Path) -> Option<EngineRecord> {
    let text = std::fs::read_to_string(engine_dir.join("engine.json")).ok()?;
    let record: Value = serde_json::from_str(&text).ok()?;
    if record.get("schema").and_then(Value::as_str) != Some("studio.scene-engine/1") {
        return None;
    }
    let python = PathBuf::from(record.get("python").and_then(Value::as_str)?);
    let runner = PathBuf::from(record.get("runner").and_then(Value::as_str)?);
    if !python.is_file() || !runner.is_file() {
        return None;
    }
    Some(EngineRecord {
        python,
        runner,
        weights: record.get("weights").cloned().unwrap_or_else(|| json!({})),
        weights_sha256: record
            .get("weights_sha256")
            .cloned()
            .unwrap_or_else(|| json!({})),
        comfy_root: record
            .get("comfy_root")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        versions: record.get("versions").cloned().unwrap_or_else(|| json!({})),
    })
}

fn scene_cache_dir(state: &AppState) -> PathBuf {
    cineo_store::roots::state_root(&state.layout.home.join("plugin-data"), "scene")
        .unwrap_or_else(|_| {
            state
                .layout
                .home
                .join("plugin-data")
                .join("hermes")
                .join("film-suite")
        })
        .join("scene")
}

fn cached_scene(state: &AppState, sha: &str) -> Option<Value> {
    let text = std::fs::read_to_string(scene_cache_dir(state).join(format!("{sha}.json"))).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    if value.get("schema").and_then(Value::as_str) == Some(SCENE_SCHEMA) {
        Some(value)
    } else {
        None
    }
}

fn write_scene_cache(state: &AppState, sha: &str, value: &Value) {
    let directory = scene_cache_dir(state);
    if std::fs::create_dir_all(&directory).is_err() {
        return;
    }
    let path = directory.join(format!("{sha}.json"));
    let data = serde_json::to_vec(value).unwrap_or_default();
    let _ = cineo_store::atomic_write(&path, &data, 0o600);
}

fn not_installed_map(source: Value) -> Value {
    json!({
        "schema": SCENE_SCHEMA,
        "source": source,
        "clock": null,
        "cuts": null,
        "speakers": null,
        "sync": null,
        "motion": null,
        "errors": {},
        "engine": {"id": "scene-analysis", "state": "not_installed", "label": "Not installed"}
    })
}

fn at(frame: f64, fps: f64) -> (i64, f64) {
    (frame.round() as i64, round4(frame / fps))
}

fn round4(value: f64) -> f64 {
    (value * 10_000.0).round() / 10_000.0
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

fn sync_text(frames: i64, fps: f64) -> String {
    let ms = (frames.unsigned_abs() as f64 * 1000.0 / fps).round() as u64;
    let sign = if frames > 0 {
        "+"
    } else if frames < 0 {
        "\u{2212}"
    } else {
        ""
    };
    format!("{sign}{} f \u{b7} {ms} ms", frames.abs())
}

fn build_map(out: &Value, source: &Value) -> Value {
    let parts = out.get("parts").cloned().unwrap_or_else(|| json!({}));
    let errors = out.get("errors").cloned().unwrap_or_else(|| json!({}));
    let fps = parts
        .get("cuts")
        .and_then(|cuts| cuts.get("fps"))
        .or_else(|| parts.get("motion").and_then(|motion| motion.get("fps")))
        .and_then(Value::as_f64)
        .unwrap_or(24.0);
    let n_frames = parts
        .get("cuts")
        .and_then(|cuts| cuts.get("n_frames"))
        .and_then(Value::as_i64)
        .or_else(|| {
            parts
                .get("motion")
                .and_then(|motion| motion.get("energy"))
                .and_then(Value::as_array)
                .map(|energy| energy.len() as i64)
        })
        .unwrap_or(0);
    let cuts = parts.get("cuts").map(|cuts| {
        let mut rows = Vec::new();
        for event in cuts
            .get("events")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let kind = match event.get("kind").and_then(Value::as_str) {
                Some("hard") => "hard",
                Some("dissolve") => "dissolve",
                _ => "transition",
            };
            let start_frame = event
                .get("start_frame")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let (frame, seconds) = at(start_frame, fps);
            let mut row = Map::new();
            row.insert("kind".into(), Value::String(kind.to_string()));
            row.insert("at_frame".into(), json!(frame));
            row.insert("at_s".into(), json!(seconds));
            if kind != "hard" {
                let end_frame = event
                    .get("end_frame")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                let (end_f, end_s) = at(end_frame, fps);
                row.insert(
                    "range".into(),
                    json!({"start": {"frame": frame, "s": seconds}, "end": {"frame": end_f, "s": end_s}}),
                );
            }
            rows.push(Value::Object(row));
        }
        Value::Array(rows)
    });
    let speakers = parts.get("speakers").map(|speakers| {
        let turns: Vec<Value> = speakers
            .get("turns")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|turn| {
                let start = turn.get("start_s").and_then(Value::as_f64).unwrap_or(0.0) * fps;
                let end = turn.get("end_s").and_then(Value::as_f64).unwrap_or(0.0) * fps;
                let (start_frame, start_s) = at(start, fps);
                let (end_frame, end_s) = at(end, fps);
                json!({
                    "speaker": turn.get("speaker"),
                    "start": {"frame": start_frame, "s": start_s},
                    "end": {"frame": end_frame, "s": end_s}
                })
            })
            .collect();
        json!({
            "count": speakers.get("count").and_then(Value::as_i64).unwrap_or(0),
            "provisional": true,
            "turns": turns
        })
    });
    let sync = parts.get("sync").map(|sync| {
        if sync.get("available").and_then(Value::as_bool) != Some(true) {
            return json!({"available": false, "reason": sync.get("reason")});
        }
        let frames = sync
            .get("offset_frames")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let drift = sync.get("drift").filter(|drift| !drift.is_null());
        let offset_only = sync
            .get("offset_only")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let offset_only_reason = sync.get("offset_only_reason").and_then(Value::as_str);
        let drift_row = match drift {
            Some(drift)
                if !offset_only
                    && drift.get("measurable").and_then(Value::as_bool) == Some(true) =>
            {
                json!({
                    "frames": drift.get("frames"),
                    "slope_frames_per_s": drift.get("slope_frames_per_s"),
                    "found": drift.get("found")
                })
            }
            _ => Value::Null,
        };
        let frozen = if offset_only && offset_only_reason != Some("drift_not_measurable") {
            json!([])
        } else {
            Value::Array(
                sync.get("frozen")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(|frozen| {
                        let start = frozen.get("start_frame").and_then(Value::as_f64).unwrap_or(0.0);
                        let end = frozen.get("end_frame").and_then(Value::as_f64).unwrap_or(0.0);
                        let (start_frame, start_s) = at(start, fps);
                        let (end_frame, end_s) = at(end, fps);
                        json!({"start": {"frame": start_frame, "s": start_s}, "end": {"frame": end_frame, "s": end_s}})
                    })
                    .collect(),
            )
        };
        json!({
            "available": true,
            "offset_frames": frames,
            "offset_ms": (frames as f64 * 1000.0 / fps).round() as i64,
            "text": sync_text(frames, fps),
            "offset_only": offset_only,
            "offset_only_reason": offset_only_reason,
            "material": sync.get("material"),
            "foreign": sync.get("foreign"),
            "drift": drift_row,
            "frozen": frozen,
            "face_rate": sync.get("face_rate")
        })
    });
    let motion = parts.get("motion").map(|motion| {
        json!({
            "per_frame": motion.get("energy").cloned().unwrap_or_else(|| json!([])),
            "measure": "mean absolute luma difference to the previous frame (0-1)"
        })
    });
    json!({
        "schema": SCENE_SCHEMA,
        "source": source,
        "clock": {
            "fps": round3(fps),
            "frames": n_frames,
            "seconds": round4(n_frames as f64 / fps)
        },
        "cuts": cuts,
        "speakers": speakers,
        "sync": sync,
        "motion": motion,
        "errors": errors,
        "engine": {"id": "scene-analysis", "state": "ok", "versions": out.get("versions"), "job": out.get("job")}
    })
}

// --- child processes -----------------------------------------------------------------------

fn child_env(extra: &[(&str, &str)]) -> HashMap<String, String> {
    const ALLOWED: &[&str] = &[
        "SystemRoot",
        "windir",
        "SystemDrive",
        "PATH",
        "PATHEXT",
        "TEMP",
        "TMP",
        "TMPDIR",
        "USERPROFILE",
        "HOME",
        "HOMEDRIVE",
        "HOMEPATH",
        "USERNAME",
        "USER",
        "LOGNAME",
        "LOCALAPPDATA",
        "APPDATA",
        "ProgramData",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "CommonProgramFiles",
        "CommonProgramFiles(x86)",
        "CommonProgramW6432",
        "COMSPEC",
        "NUMBER_OF_PROCESSORS",
        "PROCESSOR_ARCHITECTURE",
        "OS",
        "LANG",
        "LANGUAGE",
        "TZ",
        "LD_LIBRARY_PATH",
        "DYLD_LIBRARY_PATH",
        "DYLD_FALLBACK_LIBRARY_PATH",
        "CUDA_VISIBLE_DEVICES",
        "CUDA_DEVICE_ORDER",
        "HF_HOME",
        "HF_HUB_CACHE",
        "HUGGINGFACE_HUB_CACHE",
        "TRANSFORMERS_CACHE",
        "XDG_CACHE_HOME",
        "TORCH_HOME",
    ];
    let mut env = HashMap::new();
    for (key, value) in std::env::vars() {
        if ALLOWED.contains(&key.as_str())
            || key.starts_with("LC_")
            || (key.contains("_PROXY") && !key.contains("PASSWORD"))
        {
            env.insert(key, value);
        }
    }
    for (key, value) in extra {
        env.insert((*key).to_string(), (*value).to_string());
    }
    env
}

fn run_child(
    program: &Path,
    args: &[&Path],
    stdin: Option<&[u8]>,
    timeout: Duration,
    extra_env: &[(&str, &str)],
) -> std::io::Result<(Option<i32>, Vec<u8>, Vec<u8>)> {
    let mut command = Command::new(program);
    command.args(args);
    command.env_clear();
    command.envs(child_env(extra_env));
    command.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    command.stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    let mut child = command.spawn()?;
    if let (Some(input), Some(mut handle)) = (stdin, child.stdin.take()) {
        handle.write_all(input)?;
    }
    drop(child.stdin.take());
    let stdout_handle = child.stdout.take().map(|mut stdout| {
        std::thread::spawn(move || {
            let mut output = Vec::new();
            let _ = stdout.read_to_end(&mut output);
            output
        })
    });
    let stderr_handle = child.stderr.take().map(|mut stderr| {
        std::thread::spawn(move || {
            let mut output = Vec::new();
            let _ = stderr.read_to_end(&mut output);
            output
        })
    });
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            let output = stdout_handle
                .map(|handle| handle.join().unwrap_or_default())
                .unwrap_or_default();
            let error = stderr_handle
                .map(|handle| handle.join().unwrap_or_default())
                .unwrap_or_default();
            return Ok((status.code(), output, error));
        }
        if started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Ok((None, Vec::new(), b"timeout".to_vec()));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn nvidia_memory() -> Option<i64> {
    let output = Command::new("nvidia-smi")
        .args(["--query-gpu=memory.used", "--format=csv,noheader,nounits"])
        .env_clear()
        .envs(child_env(&[]))
        .output()
        .ok()?;
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()?
        .trim()
        .parse()
        .ok()
}

struct EngineLock {
    path: PathBuf,
}

impl EngineLock {
    fn acquire(path: PathBuf) -> Result<Self, ()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|_| ())?;
        }
        let deadline = Instant::now() + RUN_TIMEOUT;
        loop {
            match std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&path)
            {
                Ok(mut handle) => {
                    let _ = write!(handle, "{}", std::process::id());
                    return Ok(Self { path });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    if std::fs::metadata(&path)
                        .and_then(|metadata| metadata.modified())
                        .ok()
                        .and_then(|modified| modified.elapsed().ok())
                        .is_some_and(|elapsed| elapsed > RUN_TIMEOUT)
                    {
                        let _ = std::fs::remove_file(&path);
                        continue;
                    }
                    if Instant::now() > deadline {
                        return Err(());
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(_) => return Err(()),
            }
        }
    }
}

impl Drop for EngineLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

async fn queue_state(origin: &str) -> String {
    {
        let Ok(client) = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
        else {
            return "unreachable".to_string();
        };
        let Ok(response) = client
            .get(format!("{origin}/queue"))
            .timeout(Duration::from_millis(1500))
            .send()
            .await
        else {
            return "unreachable".to_string();
        };
        let Ok(body) = response.json::<Value>().await else {
            return "unreachable".to_string();
        };
        if body
            .get("queue_running")
            .and_then(Value::as_array)
            .is_some_and(|running| !running.is_empty())
            || body
                .get("queue_pending")
                .and_then(Value::as_array)
                .is_some_and(|pending| !pending.is_empty())
        {
            "busy".to_string()
        } else {
            "empty".to_string()
        }
    }
}

fn choose_device(queue: &str) -> String {
    if let Ok(forced) = std::env::var("FILM_SUITE_SCENE_DEVICE") {
        if matches!(forced.as_str(), "cuda" | "mps" | "cpu") {
            return forced;
        }
    }
    let gpu = if cfg!(target_os = "macos") {
        "mps"
    } else {
        "cuda"
    };
    if queue == "empty" {
        gpu.to_string()
    } else {
        "cpu".to_string()
    }
}

fn run_engine(
    state: &AppState,
    engine_dir: &Path,
    record: &EngineRecord,
    file: &Path,
    parts: &[String],
    queue: &str,
    device: &str,
) -> Value {
    let comfy_root = record
        .comfy_root
        .clone()
        .map(PathBuf::from)
        .or_else(|| comfy::comfy_root(&state.config).ok())
        .map(|path| path.to_string_lossy().to_string())
        .unwrap_or_default();
    let request = json!({
        "schema": REQUEST_SCHEMA,
        "video_path": file.to_string_lossy(),
        "device": device,
        "parts": parts,
        "weights": record.weights,
        "weights_sha256": record.weights_sha256,
        "comfy_root": comfy_root
    });
    let mut job = json!({
        "requested_device": device,
        "queue": queue
    });
    let lock = match EngineLock::acquire(engine_dir.join("scene-engine.lock")) {
        Ok(lock) => lock,
        Err(()) => {
            job["stderr_tail"] = json!("scene engine is busy");
            return json!({"ok": false, "reason": "runner_failed", "job": job});
        }
    };
    job["nvidia_smi_before_mb"] = json!(nvidia_memory());
    let started = Instant::now();
    let input = serde_json::to_vec(&request).unwrap_or_default();
    let result = run_child(
        &record.python,
        &[Path::new("-I"), &record.runner],
        Some(&input),
        RUN_TIMEOUT,
        &[],
    );
    job["wall_s"] = json!(round3(started.elapsed().as_secs_f64()));
    let (code, stdout, stderr) = match result {
        Ok(result) => result,
        Err(error) => {
            job["exit_code"] = Value::Null;
            job["nvidia_smi_after_mb"] = json!(nvidia_memory());
            job["stderr_tail"] = json!(error.kind().to_string());
            drop(lock);
            return json!({"ok": false, "reason": "runner_failed", "job": job});
        }
    };
    job["exit_code"] = json!(code);
    job["nvidia_smi_after_mb"] = json!(nvidia_memory());
    drop(lock);
    let text = String::from_utf8_lossy(&stdout);
    let parsed = text.lines().rev().find_map(|line| {
        serde_json::from_str::<Value>(line.trim())
            .ok()
            .filter(|value| value.get("schema").and_then(Value::as_str) == Some(RESULT_SCHEMA))
    });
    if code != Some(0)
        || parsed
            .as_ref()
            .is_none_or(|value| value.get("ok") != Some(&json!(true)))
    {
        job["stderr_tail"] = json!(String::from_utf8_lossy(&stderr)
            .chars()
            .rev()
            .take(400)
            .collect::<String>()
            .chars()
            .rev()
            .collect::<String>());
        return json!({
            "ok": false,
            "reason": "runner_failed",
            "job": job,
            "detail": parsed.as_ref().and_then(|value| value.get("reason")).cloned()
        });
    }
    let parsed = parsed.expect("checked");
    job["device"] = parsed
        .get("device")
        .cloned()
        .unwrap_or_else(|| json!(device));
    job["peak_vram_mb"] = parsed.get("peak_vram_mb").cloned().unwrap_or(Value::Null);
    job["timing"] = parsed.get("timing").cloned().unwrap_or(Value::Null);
    let mut versions = record.versions.as_object().cloned().unwrap_or_default();
    if let Some(extra) = parsed.get("versions").and_then(Value::as_object) {
        for (key, value) in extra {
            versions.insert(key.clone(), value.clone());
        }
    }
    json!({
        "ok": true,
        "parts": parsed.get("parts").cloned().unwrap_or_else(|| json!({})),
        "errors": parsed.get("errors").cloned().unwrap_or_else(|| json!({})),
        "versions": versions,
        "job": job
    })
}

// --- jobs ----------------------------------------------------------------------------------

fn jobs() -> &'static Mutex<Vec<(String, Value)>> {
    static JOBS: OnceLock<Mutex<Vec<(String, Value)>>> = OnceLock::new();
    JOBS.get_or_init(|| Mutex::new(Vec::new()))
}

fn public_job(job: &Value) -> Value {
    let mut out = Map::new();
    out.insert(
        "job_id".into(),
        job.get("job_id").cloned().unwrap_or(Value::Null),
    );
    out.insert(
        "state".into(),
        job.get("state").cloned().unwrap_or(Value::Null),
    );
    out.insert(
        "source".into(),
        job.get("source").cloned().unwrap_or(Value::Null),
    );
    if job.get("state").and_then(Value::as_str) == Some("done") {
        out.insert("map".into(), job.get("map").cloned().unwrap_or(Value::Null));
    }
    if job.get("state").and_then(Value::as_str) == Some("failed") {
        out.insert(
            "error".into(),
            job.get("error").cloned().unwrap_or(Value::Null),
        );
    }
    Value::Object(out)
}

struct SceneJobSpec {
    file: PathBuf,
    parts: Vec<String>,
    engine_dir: PathBuf,
    record: EngineRecord,
    queue: String,
    device: String,
}

fn job_run(state: &AppState, job_id: &str, spec: SceneJobSpec) {
    let SceneJobSpec {
        file,
        parts,
        engine_dir,
        record,
        queue,
        device,
    } = spec;
    let outcome = run_engine(state, &engine_dir, &record, &file, &parts, &queue, &device);
    let mut job = {
        let guard = jobs().lock().expect("scene jobs lock");
        guard
            .iter()
            .find(|(id, _)| id == job_id)
            .map(|(_, job)| job.clone())
            .unwrap_or_else(|| json!({}))
    };
    if outcome.get("ok").and_then(Value::as_bool) == Some(true) {
        let map = build_map(&outcome, &job["source"]);
        if let Some(sha) = job["source"].get("sha256").and_then(Value::as_str) {
            write_scene_cache(state, sha, &map);
        }
        job["state"] = json!("done");
        job["map"] = map;
    } else if outcome.get("reason").and_then(Value::as_str) == Some("not_installed") {
        job["state"] = json!("done");
        job["map"] = not_installed_map(job["source"].clone());
    } else {
        job["state"] = json!("failed");
        job["error"] = json!({
            "code": outcome.get("reason").and_then(Value::as_str).unwrap_or("runner_failed"),
            "message": "The scene engine failed.",
            "retryable": true
        });
        job["engine_job"] = outcome.get("job").cloned().unwrap_or(Value::Null);
    }
    job["finished_at"] = json!(chrono::Utc::now().timestamp() as f64);
    let mut guard = jobs().lock().expect("scene jobs lock");
    if let Some(entry) = guard.iter_mut().find(|(id, _)| id == job_id) {
        entry.1 = job;
    }
}

// --- requests ------------------------------------------------------------------------------

fn default_parts() -> Vec<String> {
    PARTS.iter().map(ToString::to_string).collect()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalyseBody {
    project_ref: ProjectReferenceBody,
    #[serde(default)]
    take_id: Option<String>,
    #[serde(default)]
    media_id: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default = "default_parts")]
    parts: Vec<String>,
    #[serde(default)]
    refresh: bool,
}

fn media_id_valid(value: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^file:[0-9a-f]{64}$").expect("media id regex"))
        .is_match(value)
}

pub async fn analyse(
    State(state): State<std::sync::Arc<AppState>>,
    Json(body): Json<AnalyseBody>,
) -> Response {
    if body
        .take_id
        .as_deref()
        .is_some_and(|value| value.is_empty() || value.len() > 120)
        || body
            .path
            .as_deref()
            .is_some_and(|value| value.is_empty() || value.len() > 4096)
        || body
            .media_id
            .as_deref()
            .is_some_and(|value| !media_id_valid(value))
        || body.parts.is_empty()
        || body.parts.len() > 4
        || body
            .parts
            .iter()
            .any(|part| !PARTS.contains(&part.as_str()))
    {
        return (
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": {"code": "invalid_request", "message": "The scene request is invalid.", "retryable": false}})),
        )
            .into_response();
    }
    let file = match scene_file(
        &state,
        &body.project_ref,
        body.take_id.as_deref(),
        body.media_id.as_deref(),
        body.path.as_deref(),
    ) {
        Ok(file) => file,
        Err(error) => return Json(error.value()).into_response(),
    };
    let directory = engine_dir(&state);
    let Some(record) = locate(&directory) else {
        return Json(json!({
            "job_id": null,
            "state": "done",
            "map": not_installed_map(file.source)
        }))
        .into_response();
    };
    if !body.refresh {
        if let Some(cached) = cached_scene(&state, &file.sha256) {
            if body
                .parts
                .iter()
                .all(|part| cached.get(part).is_some_and(|value| !value.is_null()))
            {
                let mut map = cached.clone();
                if let Some(source) = map.get_mut("source") {
                    if let (Some(stored), Some(current)) =
                        (source.as_object_mut(), file.source.as_object())
                    {
                        for (key, value) in current {
                            stored.insert(key.clone(), value.clone());
                        }
                    }
                } else {
                    map["source"] = file.source.clone();
                }
                return Json(json!({"job_id": null, "state": "done", "map": map})).into_response();
            }
        }
    }
    let origin = comfy::comfy_origin(&comfy::reload(&state).await)
        .await
        .unwrap_or_else(|_| comfy::DEFAULT_ORIGIN.to_string());
    let queue = queue_state(&origin).await;
    let device = choose_device(&queue);
    let job_id = format!("scn_{}", uuid::Uuid::new_v4().simple());
    let job = json!({
        "job_id": job_id,
        "state": "running",
        "source": file.source,
        "parts": body.parts,
        "started_at": chrono::Utc::now().timestamp() as f64
    });
    {
        let mut guard = jobs().lock().expect("scene jobs lock");
        guard.push((job_id.clone(), job));
        while guard.len() > JOBS_KEEP {
            guard.remove(0);
        }
    }
    let state_clone = std::sync::Arc::clone(&state);
    let id_clone = job_id.clone();
    let file_path = file.path.clone();
    let parts = body.parts.clone();
    std::thread::spawn(move || {
        job_run(
            &state_clone,
            &id_clone,
            SceneJobSpec {
                file: file_path,
                parts,
                engine_dir: directory,
                record,
                queue,
                device,
            },
        );
    });
    Json(json!({"job_id": job_id, "state": "running", "source": file.source})).into_response()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MapBody {
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
    #[serde(default)]
    job_id: Option<String>,
    #[serde(default)]
    take_id: Option<String>,
    #[serde(default)]
    media_id: Option<String>,
    #[serde(default)]
    path: Option<String>,
}

fn scene_job_id_valid(value: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^scn_[0-9a-f]{32}$").expect("scene job regex"))
        .is_match(value)
}

fn map_sync(
    state: &AppState,
    job_id: Option<&str>,
    project_ref: Option<&ProjectReferenceBody>,
    take_id: Option<&str>,
    media_id: Option<&str>,
    path: Option<&str>,
) -> Value {
    if let Some(job_id) = job_id {
        let guard = jobs().lock().expect("scene jobs lock");
        return guard
            .iter()
            .find(|(id, _)| id == job_id)
            .map(|(_, job)| public_job(job))
            .unwrap_or_else(|| {
                json!({"error": {"code": "job_unknown", "message": "That scene job is unknown.", "retryable": false}})
            });
    }
    let Some(project_ref) = project_ref else {
        return json!({"error": {"code": "invalid_request", "message": "Name the job, or the project with the take or the file.", "retryable": false}});
    };
    let file = match scene_file(state, project_ref, take_id, media_id, path) {
        Ok(file) => file,
        Err(error) => return error.value(),
    };
    if let Some(cached) = cached_scene(state, &file.sha256) {
        let mut map = cached;
        if let Some(source) = map.get_mut("source") {
            if let (Some(stored), Some(current)) = (source.as_object_mut(), file.source.as_object())
            {
                for (key, value) in current {
                    stored.insert(key.clone(), value.clone());
                }
            }
        }
        return json!({"job_id": null, "state": "done", "map": map});
    }
    if locate(&engine_dir(state)).is_none() {
        return json!({"job_id": null, "state": "done", "map": not_installed_map(file.source)});
    }
    let guard = jobs().lock().expect("scene jobs lock");
    if let Some((_, job)) = guard.iter().find(|(_, job)| {
        job.get("state").and_then(Value::as_str) == Some("running")
            && job
                .get("source")
                .and_then(|source| source.get("sha256"))
                .and_then(Value::as_str)
                == Some(file.sha256.as_str())
    }) {
        return public_job(job);
    }
    json!({"job_id": null, "state": "none", "source": file.source})
}

pub async fn map_post(
    State(state): State<std::sync::Arc<AppState>>,
    Json(body): Json<MapBody>,
) -> Response {
    if body
        .job_id
        .as_deref()
        .is_some_and(|value| !scene_job_id_valid(value))
        || body
            .take_id
            .as_deref()
            .is_some_and(|value| value.is_empty() || value.len() > 120)
        || body
            .path
            .as_deref()
            .is_some_and(|value| value.is_empty() || value.len() > 4096)
        || body
            .media_id
            .as_deref()
            .is_some_and(|value| !media_id_valid(value))
    {
        return (
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": {"code": "invalid_request", "message": "The scene request is invalid.", "retryable": false}})),
        )
            .into_response();
    }
    Json(map_sync(
        &state,
        body.job_id.as_deref(),
        body.project_ref.as_ref(),
        body.take_id.as_deref(),
        body.media_id.as_deref(),
        body.path.as_deref(),
    ))
    .into_response()
}

#[derive(Debug, Deserialize)]
pub struct MapQuery {
    job_id: Option<String>,
}

pub async fn map_get(
    State(state): State<std::sync::Arc<AppState>>,
    Query(query): Query<MapQuery>,
) -> Response {
    if let Some(job_id) = query.job_id.as_deref() {
        if !scene_job_id_valid(job_id) {
            return scene_error("invalid_request", "That is not a scene job id.");
        }
    }
    Json(map_sync(
        &state,
        query.job_id.as_deref(),
        None,
        None,
        None,
        None,
    ))
    .into_response()
}

// --- camera --------------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraBody {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    take_id: Option<String>,
    #[serde(default)]
    approved_roots: Vec<String>,
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
}

fn camera_cache() -> &'static Mutex<Vec<(String, Value)>> {
    static CACHE: OnceLock<Mutex<Vec<(String, Value)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

fn camera_script(engine_dir: &Path) -> Option<PathBuf> {
    if let Some(value) = std::env::var_os("FILM_SUITE_SCENE_CAMERA_SCRIPT") {
        let path = PathBuf::from(value);
        if path.is_file() {
            return Some(path);
        }
    }
    for candidate in [
        engine_dir.join("camera_flow.py"),
        engine_dir.join("scene_core").join("camera_flow.py"),
    ] {
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let repository = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../core/dashboard/scene_core/camera_flow.py");
    repository.is_file().then_some(repository)
}

fn camera_measure(state: &AppState, file: &Path) -> Result<Value, SceneError> {
    if !file.is_file() {
        return Err(SceneError::new("file_missing", "The file is missing."));
    }
    let sha =
        sha256_file(file).map_err(|_| SceneError::new("file_missing", "The file is missing."))?;
    {
        let cache = camera_cache().lock().expect("camera cache lock");
        if let Some((_, value)) = cache.iter().find(|(key, _)| *key == sha) {
            return Ok(value.clone());
        }
    }
    let directory = engine_dir(state);
    let Some(record) = locate(&directory) else {
        return Err(SceneError::new(
            "engine_missing",
            "The scene engine is not installed, so the camera move cannot be measured.",
        ));
    };
    let Some(script) = camera_script(&directory) else {
        return Err(SceneError::new(
            "engine_missing",
            "The camera measure is unavailable.",
        ));
    };
    let clip = file.to_string_lossy().to_string();
    let result = run_child(
        &record.python,
        &[Path::new("-I"), &script, Path::new(&clip)],
        None,
        CAMERA_TIMEOUT,
        &[
            ("HF_HUB_OFFLINE", "1"),
            ("TRANSFORMERS_OFFLINE", "1"),
            ("OPENCV_LOG_LEVEL", "ERROR"),
        ],
    );
    let (code, stdout, stderr) = result
        .map_err(|_| SceneError::new("measure_failed", "The camera move could not be measured."))?;
    if code != Some(0) {
        let _ = &stderr;
        return Err(SceneError::new(
            "measure_failed",
            "The camera move could not be measured.",
        ));
    }
    let text = String::from_utf8_lossy(&stdout);
    let answer = text
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .ok_or_else(|| SceneError::new("engine_missing", "The camera measure did not answer."))?;
    if answer.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(SceneError::new(
            "measure_failed",
            "The camera move could not be measured.",
        ));
    }
    let camera = answer.get("camera").cloned().ok_or_else(|| {
        SceneError::new("measure_failed", "The camera move could not be measured.")
    })?;
    let mut part = Map::new();
    for key in ["zoom", "tx", "ty", "rot_deg", "inliers"] {
        part.insert(
            key.to_string(),
            camera.get(key).cloned().unwrap_or(Value::Null),
        );
    }
    let part = Value::Object(part);
    let mut cache = camera_cache().lock().expect("camera cache lock");
    if cache.len() >= 64 {
        cache.remove(0);
    }
    cache.push((sha, part.clone()));
    Ok(part)
}

fn camera_take_file(
    state: &AppState,
    take_id: &str,
    project_id: Option<&str>,
) -> Result<PathBuf, SceneError> {
    let row = cineo_generation::read_job(&state.layout.home, take_id)
        .ok_or_else(|| SceneError::new("take_unknown", "That take is not a finished take."))?;
    if !matches!(row.state.as_str(), "ready" | "succeeded") {
        return Err(SceneError::new(
            "take_unknown",
            "That take is not a finished take.",
        ));
    }
    if let Some(project_id) = project_id {
        if row.project_id.as_deref() != Some(project_id) {
            return Err(SceneError::new(
                "take_unknown",
                "That take is not a finished take of this project.",
            ));
        }
    }
    row.published_path
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| SceneError::new("take_unknown", "That take is not a finished take."))
}

enum CameraPathError {
    FolderApproved,
    Outside,
}

fn camera_path(
    state: &AppState,
    path: &str,
    approved_roots: &[String],
    project_ref: Option<&ProjectReferenceBody>,
) -> Result<PathBuf, CameraPathError> {
    let roots = match cineo_store::roots::resolve_roots(
        &state.layout.home,
        project_ref.map(|reference| {
            (
                reference.project_id.as_str(),
                reference.directory.as_deref(),
            )
        }),
        approved_roots,
        &[path.to_string()],
        false,
        cineo_store::roots::Caller::Artist,
    ) {
        Ok(roots) => roots,
        Err(_) => return Err(CameraPathError::FolderApproved),
    };
    let Ok(canonical) = std::fs::canonicalize(path) else {
        return Err(CameraPathError::Outside);
    };
    let inside = roots.iter().any(|root| {
        cineo_store::roots::canonical(root).is_some_and(|root| canonical.starts_with(root))
    });
    if !inside || !canonical.is_file() {
        return Err(CameraPathError::Outside);
    }
    Ok(canonical)
}

pub async fn camera(
    State(state): State<std::sync::Arc<AppState>>,
    Json(body): Json<CameraBody>,
) -> Response {
    if body.take_id.is_some() == body.path.is_some() {
        return scene_error("invalid_request", "Needs exactly one of a take or a file.");
    }
    if body
        .take_id
        .as_deref()
        .is_some_and(|value| value.is_empty() || value.len() > 120)
        || body
            .path
            .as_deref()
            .is_some_and(|value| value.is_empty() || value.len() > 4096)
        || body.approved_roots.len() > 64
    {
        return (
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": {"code": "invalid_request", "message": "The camera request is invalid."}})),
        )
            .into_response();
    }
    if body.path.as_deref().is_some_and(|path| {
        path.starts_with('\\')
            || path.starts_with("//")
            || cineo_store::roots::canonical(path).is_none()
    }) {
        return scene_error(
            "file_outside_roots",
            "The file is missing or outside the approved folders.",
        );
    }
    let file = if let Some(take_id) = body.take_id.as_deref() {
        match camera_take_file(
            &state,
            take_id,
            body.project_ref
                .as_ref()
                .map(|reference| reference.project_id.as_str()),
        ) {
            Ok(file) => file,
            Err(error) => return Json(error.value()).into_response(),
        }
    } else {
        match camera_path(
            &state,
            body.path.as_deref().unwrap_or(""),
            &body.approved_roots,
            body.project_ref.as_ref(),
        ) {
            Ok(file) => file,
            Err(CameraPathError::FolderApproved) => {
                return Json(json!({
                    "error": {"code": "folder_not_approved", "message": "Folder not approved.", "retryable": false},
                    "ok": false,
                    "reason_code": "folder_not_approved"
                }))
                .into_response()
            }
            Err(CameraPathError::Outside) => {
                return scene_error(
                    "file_outside_roots",
                    "The file is missing or outside the approved folders.",
                )
            }
        }
    };
    match camera_measure(&state, &file) {
        Ok(part) => Json(part).into_response(),
        Err(error) => Json(error.value()).into_response(),
    }
}
