//! `/api/media/thumb`: a small JPEG for one picture, clip or sound.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::{AppState, ProjectReferenceBody};

const MIN_SIZE: u32 = 16;
const MAX_SIZE: u32 = 384;
const MAX_STILL_SIZE: u32 = 1920;
const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;
const POSTER_AT: f64 = 0.10;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MediaThumbBody {
    #[serde(default)]
    path: Option<String>,
    #[serde(default, rename = "ref")]
    reference: Option<String>,
    #[serde(default)]
    approved_roots: Vec<String>,
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
    #[serde(default = "default_size")]
    size: u32,
    #[serde(default = "default_format")]
    format: String,
    #[serde(default)]
    reframe: bool,
}

fn default_size() -> u32 {
    256
}

fn default_format() -> String {
    "jpeg".to_string()
}

fn unavailable() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({"error": "thumbnail unavailable"})),
    )
        .into_response()
}

fn kind(path: &Path) -> Option<&'static str> {
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png" | "jpg" | "jpeg" | "webp") => Some("image"),
        Some("mp4" | "mov" | "webm" | "mkv" | "avi" | "m4v") => Some("video"),
        Some("wav" | "mp3" | "flac" | "opus" | "ogg" | "oga" | "m4a" | "aac") => Some("audio"),
        _ => None,
    }
}

fn poster_dir(home: &Path) -> Option<PathBuf> {
    cineo_store::roots::state_root(home, "media-posters")
        .ok()
        .map(|root| root.join("media-posters"))
}

fn poster_path(home: &Path, path: &Path, size: u32) -> Option<(PathBuf, u128)> {
    let metadata = std::fs::metadata(path).ok()?;
    let mtime = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let key = Sha256::digest(
        format!(
            "{}|{}|{mtime}|{size}",
            path.to_string_lossy(),
            metadata.len()
        )
        .as_bytes(),
    );
    let key = hex::encode(key);
    let dir = poster_dir(home)?;
    Some((dir.join(&key[..2]).join(format!("{key}.jpg")), mtime))
}

fn poster(home: &Path, path: &Path, size: u32) -> Option<Vec<u8>> {
    let (target, _) = poster_path(home, path, size)?;
    if let Ok(bytes) = std::fs::read(&target) {
        if !bytes.is_empty() {
            return Some(bytes);
        }
    }
    let media = cineo_media::probe::probe_video(path).ok()?;
    let duration = media.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
    let at = (duration * POSTER_AT).max(0.0);
    let bytes = cineo_media::probe::extract_poster(path, at, size).ok()?;
    let _ = cineo_store::atomic_write(&target, &bytes, 0o600);
    Some(bytes)
}

fn respond(bytes: Vec<u8>, format: &str) -> Response {
    if format == "data_url" {
        let data = base64::engine::general_purpose::STANDARD.encode(bytes);
        (
            [(
                header::CACHE_CONTROL,
                header::HeaderValue::from_static("private, max-age=300"),
            )],
            Json(json!({"data_url": format!("data:image/jpeg;base64,{data}")})),
        )
            .into_response()
    } else {
        (
            [
                (
                    header::CONTENT_TYPE,
                    header::HeaderValue::from_static("image/jpeg"),
                ),
                (
                    header::CACHE_CONTROL,
                    header::HeaderValue::from_static("private, max-age=300"),
                ),
            ],
            bytes,
        )
            .into_response()
    }
}

pub async fn thumb(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MediaThumbBody>,
) -> Response {
    if !matches!(body.format.as_str(), "jpeg" | "data_url") {
        return unavailable();
    }
    if body.reference.is_some() {
        // Cut refs need the private footage index; the folder picture path remains
        // the supported form.
        return unavailable();
    }
    let Some(raw_path) = body.path.as_deref().filter(|path| !path.trim().is_empty()) else {
        return unavailable();
    };
    if raw_path.chars().count() > 4096 {
        return unavailable();
    }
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
        &[raw_path.to_string()],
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
            return (StatusCode::FORBIDDEN, Json(answer)).into_response();
        }
    };
    let Ok(path) = std::fs::canonicalize(raw_path) else {
        return unavailable();
    };
    let inside = roots.iter().any(|root| {
        cineo_store::roots::canonical(root)
            .map(|root| path.starts_with(root))
            .unwrap_or(false)
    });
    if !inside || !path.is_file() {
        return unavailable();
    }
    let Some(kind) = kind(&path) else {
        return unavailable();
    };
    let limit = if body.reframe && kind == "image" {
        MAX_STILL_SIZE
    } else {
        MAX_SIZE
    };
    let size = body.size.clamp(MIN_SIZE, limit);
    match kind {
        "image" => {
            let Ok(metadata) = std::fs::metadata(&path) else {
                return unavailable();
            };
            if metadata.len() > MAX_SOURCE_BYTES {
                return unavailable();
            }
            let path = path.clone();
            match tokio::task::spawn_blocking(move || cineo_media::thumbnail_file(&path, size, 80))
                .await
            {
                Ok(Some(bytes)) => respond(bytes, &body.format),
                _ => unavailable(),
            }
        }
        "video" => {
            let path = path.clone();
            let home = state.layout.home.clone();
            match tokio::task::spawn_blocking(move || poster(&home, &path, size)).await {
                Ok(Some(bytes)) => respond(bytes, &body.format),
                _ => unavailable(),
            }
        }
        _ => unavailable(),
    }
}
