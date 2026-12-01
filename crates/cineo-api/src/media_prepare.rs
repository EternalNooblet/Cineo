//! `/api/media/prepare`: a frame-accurate cut cached under the plugin's
//! prepared folder, with the reference's cache key and eviction rules.

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use fs2::FileExt;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::{json_error, AppState, ProjectReferenceBody};

const MAX_AGE_SECONDS: u64 = 7 * 24 * 60 * 60;
const MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MIN_RESIDENCY_SECONDS: u64 = 30;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MediaPrepareBody {
    src: String,
    start: f64,
    end: f64,
    #[serde(default)]
    approved_roots: Vec<String>,
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
    #[serde(default)]
    in_frame: Option<i64>,
    #[serde(default)]
    out_frame: Option<i64>,
}

fn failure(message: &str) -> Response {
    Json(json!({"error": format!("Media preparation failed: {message}")})).into_response()
}

fn python_g(value: f64) -> String {
    if value == 0.0 {
        return "0".to_string();
    }
    let exponent = value.abs().log10().floor() as i32;
    let text = if !(-4..12).contains(&exponent) {
        let text = format!("{value:.11e}");
        let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
        let mantissa = mantissa.trim_end_matches('0').trim_end_matches('.');
        let exponent: i32 = exponent.parse().unwrap_or(0);
        format!("{mantissa}e{exponent:+03}")
    } else {
        let decimals = (11 - exponent).max(0) as usize;
        let text = format!("{value:.decimals$}");
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    };
    text
}

fn cache_dir(home: &Path) -> Option<PathBuf> {
    cineo_store::roots::state_root(home, "prepared")
        .ok()
        .map(|root| root.join("prepared"))
}

fn cache_key(source: &Path, source_hash: &str, in_frame: i64, out_frame: i64, fps: f64) -> String {
    let normalized = source
        .canonicalize()
        .unwrap_or_else(|_| source.to_path_buf())
        .to_string_lossy()
        .to_string();
    let material = format!(
        "{{\"encoder_profile\":\"libx264-crf16-fast-yuv420p-aac\",\"fps\":\"{}\",\"in_frame\":{},\"out_frame\":{},\"source_path\":\"{}\",\"source_sha256\":\"{}\",\"version\":\"prepare-byte-snapshot-v2\"}}",
        python_g(fps),
        in_frame,
        out_frame,
        normalized.replace('"', "\\\""),
        source_hash
    );
    let digest = Sha256::digest(material.as_bytes());
    hex::encode(digest)
}

fn hash_file(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut digest = Sha256::new();
    std::io::copy(&mut file, &mut digest).ok()?;
    Some(hex::encode(digest.finalize()))
}

fn modified(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn evict(directory: &Path, protected: &Path) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    let mut files: Vec<(PathBuf, u64, u64)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("mp4") {
                return None;
            }
            let metadata = entry.metadata().ok()?;
            if !metadata.is_file() || path == protected {
                return None;
            }
            let modified = modified(&path);
            Some((path, metadata.len(), modified))
        })
        .collect();
    for (path, _, modified) in &files {
        if now.saturating_sub(*modified) > MAX_AGE_SECONDS {
            let _ = std::fs::remove_file(path);
        }
    }
    files.retain(|(path, _, _)| path.exists());
    let mut total: u64 = files.iter().map(|(_, size, _)| *size).sum();
    files.sort_by_key(|(_, _, modified)| *modified);
    for (path, size, modified) in files {
        if total <= MAX_BYTES {
            break;
        }
        if now.saturating_sub(modified) < MIN_RESIDENCY_SECONDS {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(size);
        }
    }
}

fn cached_answer(
    cache_path: &Path,
    expected: &Value,
    source_path: &Path,
    start: f64,
    end: f64,
    in_frame: i64,
    out_frame: i64,
) -> Option<Value> {
    let media = cineo_media::probe::probe_video(cache_path).ok()?;
    let recipe = cineo_media::derivation::read_embedded_recipe(cache_path)?;
    if recipe.get("schema").and_then(Value::as_str) != Some("studio.derivation/1")
        || recipe.get("derivation") != expected.get("derivation")
        || recipe.get("derivations") != expected.get("derivations")
        || recipe.get("root_job_id") != expected.get("root_job_id")
    {
        return None;
    }
    let response = cineo_media::derivation::response(&recipe, cache_path).ok()?;
    Some(json!({
        "prepared": true,
        "cached": true,
        "prepared_path": cache_path.to_string_lossy(),
        "dest": cache_path.to_string_lossy(),
        "source_path": source_path.to_string_lossy(),
        "start": start,
        "end": end,
        "in_frame": in_frame,
        "out_frame": out_frame,
        "frame_accurate": true,
        "bytes": std::fs::metadata(cache_path).map(|metadata| metadata.len()).unwrap_or(0),
        "fps": media.get("fps"),
        "duration": media.get("duration"),
        "frame_count": media.get("frame_count"),
        "derivation": response["derivation"],
        "derivations": response["derivations"],
        "root_job_id": response["root_job_id"],
        "source_sha256": response["source_sha256"],
        "prepared_sha256": response["prepared_sha256"]
    }))
}

pub async fn prepare(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MediaPrepareBody>,
) -> Response {
    if !body.start.is_finite()
        || !body.end.is_finite()
        || body.start < 0.0
        || body.end <= body.start
    {
        return failure("Trim end must be greater than trim start, and both must be non-negative.");
    }
    if body.in_frame.is_some() != body.out_frame.is_some() {
        return failure("Both prepared frame bounds are required together.");
    }
    let Some(directory) = cache_dir(&state.layout.home) else {
        return failure("The prepared cache is unavailable.");
    };
    let reference = body.project_ref.as_ref().map(|reference| {
        (
            reference.project_id.as_str(),
            reference.directory.as_deref(),
        )
    });
    let roots = match cineo_store::roots::resolve_roots(
        &state.layout.home,
        reference,
        &body.approved_roots,
        std::slice::from_ref(&body.src),
        true,
        cineo_store::roots::Caller::Artist,
    ) {
        Ok(roots) => roots,
        Err(error) => {
            let mut answer = json!({
                "ok": false,
                "error": "Folder not approved.",
                "reason_code": error.code()
            });
            if let Some(folder) = error.folder() {
                answer["folder"] = Value::String(folder.to_string());
            }
            return Json(answer).into_response();
        }
    };
    let Ok(source) = std::fs::canonicalize(&body.src) else {
        return failure("The local video file does not exist.");
    };
    let inside = roots.iter().any(|root| {
        cineo_store::roots::canonical(root)
            .map(|root| source.starts_with(root))
            .unwrap_or(false)
    });
    if !inside || !source.is_file() {
        return failure("The local video file does not exist.");
    }
    if body.start > 1_000_000_000.0 || body.end > 1_000_000_000.0 {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The media request is invalid",
        );
    }
    let source_hash = match hash_file(&source) {
        Some(hash) => hash,
        None => return failure("The source file could not be read."),
    };
    let source_for_closure = source.clone();
    let directory_for_closure = directory.clone();
    let start = body.start;
    let end = body.end;
    let requested_in = body.in_frame;
    let requested_out = body.out_frame;
    let source_text = source.to_string_lossy().to_string();
    let result = tokio::task::spawn_blocking(move || {
        let media =
            cineo_media::probe::probe_video(&source_for_closure).map_err(|error| error.message)?;
        let fps = media.get("fps").and_then(Value::as_f64).unwrap_or(0.0);
        let duration = media.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
        if fps <= 0.0 || duration <= 0.0 {
            return Err("The source has no readable video stream.".to_string());
        }
        if !start.is_finite() || !end.is_finite() || start >= duration {
            return Err("Prepared trim points are outside the source clip.".to_string());
        }
        let frame_count = media
            .get("frame_count")
            .and_then(Value::as_u64)
            .unwrap_or(0) as i64;
        let (in_frame, out_frame, trim_start, trim_end) = match (requested_in, requested_out) {
            (Some(in_frame), Some(out_frame)) => {
                if in_frame < 0 || out_frame < in_frame || out_frame >= frame_count {
                    return Err("Prepared frame bounds are outside the source clip.".to_string());
                }
                (
                    in_frame,
                    out_frame,
                    in_frame as f64 / fps,
                    ((out_frame + 1) as f64 / fps).min(duration),
                )
            }
            _ => {
                let in_frame = ((start * fps) + 0.5).floor() as i64;
                let in_frame = in_frame.max(0);
                let out_frame =
                    (((end.min(duration) * fps) + 0.5).floor() as i64 - 1).max(in_frame);
                (in_frame, out_frame, start, end.min(duration))
            }
        };
        if out_frame < in_frame || trim_end <= trim_start {
            return Err("The prepared range does not contain a video frame.".to_string());
        }
        let params = json!({
            "start": trim_start,
            "end": trim_end,
            "in_frame": in_frame,
            "out_frame": out_frame,
            "fps": fps,
            "frame_accurate": true
        });
        let expected =
            cineo_media::derivation::envelope(&source_for_closure, "prepare", params.clone())
                .map_err(|error| error.message)?;
        let key = cache_key(&source_for_closure, &source_hash, in_frame, out_frame, fps);
        let cache_path = directory_for_closure.join(format!("{key}.mp4"));
        let lock_dir = directory_for_closure.join("locks");
        std::fs::create_dir_all(&lock_dir)
            .map_err(|_| "The prepared cache is unavailable.".to_string())?;
        let lock_path = lock_dir.join(format!("{key}.lock"));
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|_| "The prepared cache is unavailable.".to_string())?;
        let deadline = std::time::Instant::now() + Duration::from_secs(190);
        loop {
            match lock.try_lock_exclusive() {
                Ok(()) => break,
                Err(_) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(_) => return Err("Another preparation is still running.".to_string()),
            }
        }
        evict(&directory_for_closure, &cache_path);
        if cache_path.is_file() {
            if let Some(answer) = cached_answer(
                &cache_path,
                &expected,
                &source_for_closure,
                trim_start,
                trim_end,
                in_frame,
                out_frame,
            ) {
                let _ = lock.unlock();
                return Ok(answer);
            }
            let _ = std::fs::remove_file(&cache_path);
        }
        let mut trimmed = crate::media_trim::write_derived(
            &source_for_closure,
            &cache_path,
            trim_start,
            trim_end,
            true,
            "prepare",
            params,
        )?;
        let _ = lock.unlock();
        if let Some(fields) = trimmed.as_object_mut() {
            fields.insert("prepared".to_string(), Value::Bool(true));
            fields.insert("cached".to_string(), Value::Bool(false));
            fields.insert(
                "prepared_path".to_string(),
                Value::String(cache_path.to_string_lossy().to_string()),
            );
            fields.insert(
                "dest".to_string(),
                Value::String(cache_path.to_string_lossy().to_string()),
            );
            fields.insert("source_path".to_string(), Value::String(source_text));
            fields.insert("start".to_string(), json!(trim_start));
            fields.insert("end".to_string(), json!(trim_end));
            fields.insert("in_frame".to_string(), json!(in_frame));
            fields.insert("out_frame".to_string(), json!(out_frame));
            fields.insert("frame_accurate".to_string(), Value::Bool(true));
        }
        Ok(trimmed)
    })
    .await;
    match result {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(message)) => failure(&message),
        Err(_) => failure("The prepared file could not be written."),
    }
}
