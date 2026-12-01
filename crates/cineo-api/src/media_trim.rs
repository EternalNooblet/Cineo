//! `/api/media/trim`: one new MP4 cut from an approved source, with fresh
//! hash-only derivation metadata.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{json_error, AppState, ProjectReferenceBody};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MediaTrimBody {
    src: String,
    start: f64,
    end: f64,
    dest: String,
    #[serde(default)]
    approved_roots: Vec<String>,
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
    #[serde(default)]
    frame_accurate: bool,
}

fn failure(message: &str) -> Response {
    Json(json!({"error": format!("Media trim failed: {message}")})).into_response()
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn write_derived(
    source: &Path,
    destination: &Path,
    start: f64,
    end: f64,
    accurate: bool,
    operation: &str,
    params: Value,
) -> Result<Value, String> {
    let Some(parent) = destination.parent() else {
        return Err("The trim destination folder does not exist.".to_string());
    };
    let envelope = cineo_media::derivation::envelope(source, operation, params)
        .map_err(|error| error.message)?;
    let comment = cineo_media::derivation::comment_json(&envelope);
    let snapshot = parent.join(format!(".source-{}.mp4", uuid::Uuid::new_v4().simple()));
    std::fs::copy(source, &snapshot)
        .map_err(|_| "The source file could not be read.".to_string())?;
    let snapshot_text = snapshot.to_string_lossy().to_string();
    let temp = parent.join(format!(
        ".{}.trim-{}.mp4",
        destination
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("trim"),
        uuid::Uuid::new_v4().simple()
    ));
    let temp_text = temp.to_string_lossy().to_string();
    let mut command = Command::new("ffmpeg");
    command.args(["-hide_banner", "-loglevel", "error", "-y"]);
    if accurate {
        command.args([
            "-i",
            &snapshot_text,
            "-ss",
            &python_float(start),
            "-to",
            &python_float(end),
        ]);
    } else {
        command.args([
            "-ss",
            &python_float(start),
            "-to",
            &python_float(end),
            "-i",
            &snapshot_text,
        ]);
    }
    if accurate {
        command.args([
            "-c:v", "libx264", "-crf", "16", "-preset", "fast", "-pix_fmt", "yuv420p", "-c:a",
            "aac",
        ]);
    } else {
        command.args(["-c", "copy"]);
    }
    command.args([
        "-map_metadata",
        "-1",
        "-metadata",
        &format!("comment={comment}"),
        "-movflags",
        if accurate {
            "+faststart+use_metadata_tags"
        } else {
            "use_metadata_tags"
        },
        &temp_text,
    ]);
    let status = command.output();
    let _ = std::fs::remove_file(&snapshot);
    let status = status.map_err(|_| "ffmpeg is not available.".to_string())?;
    if !status.status.success() {
        let _ = std::fs::remove_file(&temp);
        return Err("The trim could not be written.".to_string());
    }
    let media = cineo_media::probe::probe_video(&temp)
        .map_err(|error| format!("ffmpeg produced an unreadable trim: {}", error.message))?;
    let stream_count = media
        .get("stream_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let duration = media.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
    if stream_count == 0 || duration <= 0.0 {
        let _ = std::fs::remove_file(&temp);
        return Err("ffmpeg produced an unreadable trim.".to_string());
    }
    if cineo_media::derivation::read_embedded_recipe(&temp) != Some(envelope.clone()) {
        let _ = std::fs::remove_file(&temp);
        return Err("ffmpeg did not write fresh derivation metadata.".to_string());
    }
    let response =
        cineo_media::derivation::response(&envelope, &temp).map_err(|error| error.message)?;
    std::fs::hard_link(&temp, destination)
        .or_else(|_| {
            if std::fs::symlink_metadata(destination).is_ok() {
                Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "exists",
                ))
            } else {
                std::fs::rename(&temp, destination)
            }
        })
        .map_err(|_| "The trim could not be published.".to_string())?;
    let _ = std::fs::remove_file(&temp);
    let bytes = std::fs::metadata(destination)
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    let mut answer = json!({
        "duration": media.get("duration"),
        "stream_count": media.get("stream_count"),
        "fps": media.get("fps"),
        "frame_count": media.get("frame_count"),
        "bytes": bytes
    });
    if let (Some(answer), Some(extra)) = (answer.as_object_mut(), response.as_object()) {
        for (key, value) in extra {
            answer.insert(key.clone(), value.clone());
        }
    }
    Ok(answer)
}

fn python_float(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{value:.1}")
    } else {
        format!("{value}")
    }
}

fn inside_roots(path: &Path, roots: &[String]) -> bool {
    roots.iter().any(|root| {
        cineo_store::roots::canonical(root)
            .map(|root| path.starts_with(root))
            .unwrap_or(false)
    })
}

pub async fn trim(State(state): State<Arc<AppState>>, Json(body): Json<MediaTrimBody>) -> Response {
    if !body.start.is_finite()
        || !body.end.is_finite()
        || body.start < 0.0
        || body.end <= body.start
        || body.start > 1_000_000_000.0
        || body.end > 1_000_000_000.0
    {
        return failure("Trim end must be greater than trim start, and both must be non-negative.");
    }
    if body.src.trim().is_empty() || body.dest.trim().is_empty() {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The media request is invalid",
        );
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
        &[body.src.clone(), body.dest.clone()],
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
    if !source.is_file() || !inside_roots(&source, &roots) {
        return failure("The local video file does not exist.");
    }
    let Some(destination) = cineo_store::roots::canonical(&body.dest) else {
        return failure("The trim destination folder does not exist.");
    };
    if !inside_roots(&destination, &roots) {
        return failure("The trim destination is outside the approved folders.");
    }
    if destination
        .extension()
        .and_then(|extension| extension.to_str())
        != Some("mp4")
    {
        return failure("Trim output must be an .mp4 file (the trim is written as MP4).");
    }
    if std::fs::symlink_metadata(&destination).is_ok() {
        return failure("Trim output must be a new file; an existing file is never replaced.");
    }
    if source == destination {
        return failure("Trim output must be a new file; the source is never overwritten.");
    }
    let Some(parent) = destination.parent().map(Path::to_path_buf) else {
        return failure("The trim destination folder does not exist.");
    };
    if !parent.is_dir() {
        return failure("The trim destination folder does not exist.");
    }

    let start = body.start;
    let end = body.end;
    let accurate = body.frame_accurate;
    let source_text = source.to_string_lossy().to_string();
    let destination_text = destination.to_string_lossy().to_string();
    let result = tokio::task::spawn_blocking(move || {
        let mut fields = write_derived(
            Path::new(&source_text),
            Path::new(&destination_text),
            start,
            end,
            accurate,
            "trim",
            json!({"start": start, "end": end, "frame_accurate": accurate}),
        )?;
        if let Some(fields) = fields.as_object_mut() {
            fields.insert("trimmed".to_string(), Value::Bool(true));
            fields.insert("src".to_string(), Value::String(source_text));
            fields.insert("dest".to_string(), Value::String(destination_text));
            fields.insert("start".to_string(), json!(start));
            fields.insert("end".to_string(), json!(end));
            fields.insert("frame_accurate".to_string(), Value::Bool(accurate));
        }
        Ok::<Value, String>(fields)
    })
    .await;
    match result {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(message)) => failure(&message),
        Err(_) => failure("The trim could not be written."),
    }
}
