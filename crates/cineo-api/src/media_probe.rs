//! `/api/media/probe` and `/api/media/frame`: one approved file, probed on
//! request, and one JPEG frame at a time.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{json_error, AppState, ProjectReferenceBody};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MediaProbeBody {
    path: String,
    #[serde(default)]
    approved_roots: Vec<String>,
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MediaFrameBody {
    path: String,
    frame: i64,
    fps: f64,
    #[serde(default = "default_width")]
    width: u32,
    #[serde(default)]
    approved_roots: Vec<String>,
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
}

fn default_width() -> u32 {
    320
}

fn folder_refusal(error: cineo_store::roots::RootsError) -> Response {
    let mut body = json!({
        "ok": false,
        "error": "Folder not approved.",
        "reason_code": error.code()
    });
    if let Some(folder) = error.folder() {
        body["folder"] = Value::String(folder.to_string());
    }
    Json(body).into_response()
}

fn operation_error(prefix: &str, message: &str) -> Response {
    Json(json!({"error": format!("{prefix}: {message}")})).into_response()
}

fn media_kind(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("wav" | "mp3" | "flac" | "opus" | "ogg" | "oga" | "m4a" | "aac") => "audio",
        Some("png" | "jpg" | "jpeg" | "webp") => "image",
        Some("mp4" | "mov" | "webm" | "mkv" | "avi" | "m4v") => "video",
        _ => "unknown",
    }
}

fn confined(
    state: &AppState,
    body_path: &str,
    approved_roots: &[String],
    project_ref: Option<&ProjectReferenceBody>,
) -> Result<(PathBuf, Vec<String>), Box<Response>> {
    let reference = project_ref.map(|reference| {
        (
            reference.project_id.as_str(),
            reference.directory.as_deref(),
        )
    });
    let roots = cineo_store::roots::resolve_roots(
        &state.layout.home,
        reference,
        approved_roots,
        std::slice::from_ref(&body_path.to_string()),
        true,
        cineo_store::roots::Caller::Artist,
    )
    .map_err(|error| Box::new(folder_refusal(error)))?;
    let Ok(candidate) = std::fs::canonicalize(body_path) else {
        return Err(Box::new(operation_error(
            "Media probe failed",
            "The local video file does not exist.",
        )));
    };
    let allowed = roots.iter().any(|root| {
        cineo_store::roots::canonical(root)
            .map(|root| candidate.starts_with(root))
            .unwrap_or(false)
    });
    if !allowed || !candidate.is_file() {
        return Err(Box::new(operation_error(
            "Media probe failed",
            "The local video file does not exist.",
        )));
    }
    Ok((candidate, roots))
}

pub async fn probe(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MediaProbeBody>,
) -> Response {
    if body.path.trim().is_empty() || body.path.chars().count() > 4096 {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The media request is invalid",
        );
    }
    let (path, _roots) = match confined(
        &state,
        &body.path,
        &body.approved_roots,
        body.project_ref.as_ref(),
    ) {
        Ok(value) => value,
        Err(response) => return *response,
    };
    let kind = media_kind(&path);
    let path_text = path.to_string_lossy().to_string();
    let result = tokio::task::spawn_blocking(move || {
        if kind == "audio" {
            cineo_media::probe::probe_sound(Path::new(&path_text))
        } else {
            cineo_media::probe::probe_video(Path::new(&path_text))
        }
    })
    .await;
    match result {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(error)) => operation_error("Media probe failed", &error.message),
        Err(_) => operation_error("Media probe failed", "Media command failed."),
    }
}

pub async fn frame(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MediaFrameBody>,
) -> Response {
    if body.path.trim().is_empty()
        || body.path.chars().count() > 4096
        || body.frame < 0
        || !body.fps.is_finite()
        || body.fps <= 0.0
        || body.width == 0
    {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The media request is invalid",
        );
    }
    let (path, _roots) = match confined(
        &state,
        &body.path,
        &body.approved_roots,
        body.project_ref.as_ref(),
    ) {
        Ok(value) => value,
        Err(response) => return *response,
    };
    let path_text = path.to_string_lossy().to_string();
    let probe = tokio::task::spawn_blocking({
        let path_text = path_text.clone();
        move || cineo_media::probe::probe_video(Path::new(&path_text))
    })
    .await;
    let media = match probe {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => return operation_error("Media frame failed", &error.message),
        Err(_) => return operation_error("Media frame failed", "Media command failed."),
    };
    let frame_count = media
        .get("frame_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if body.frame as u64 >= frame_count {
        return operation_error(
            "Media frame failed",
            &format!(
                "Frame {} is outside the clip; valid frames are 0 through {}.",
                body.frame,
                frame_count.saturating_sub(1)
            ),
        );
    }
    let duration = media.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
    let fps = body.fps;
    let frame_half = 0.5 / fps;
    let mut timestamp = ((body.frame as f64) + 0.5) / fps;
    timestamp = timestamp.min(duration - frame_half);
    timestamp = timestamp.max(0.0).min(duration - (1.0 / fps));
    let width = body.width.clamp(16, 640);
    let frame_result = tokio::task::spawn_blocking(move || {
        cineo_media::probe::extract_frame_at(Path::new(&path_text), timestamp, width)
    })
    .await;
    match frame_result {
        Ok(Ok(jpeg)) => {
            let data = base64::engine::general_purpose::STANDARD.encode(jpeg);
            Json(json!({
                "path": path.to_string_lossy(),
                "frame": body.frame,
                "fps": fps,
                "width": width,
                "media_time": timestamp,
                "data_url": format!("data:image/jpeg;base64,{data}")
            }))
            .into_response()
        }
        Ok(Err(error)) => operation_error("Media frame failed", &error.message),
        Err(_) => operation_error("Media frame failed", "Media command failed."),
    }
}
