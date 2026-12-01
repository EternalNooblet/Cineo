//! `/api/media/peaks`: one sound file's waveform buckets.

use std::path::Path;
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{json_error, valid_owner_scope, valid_studio_take_id, AppState, ProjectReferenceBody};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MediaPeaksBody {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    approved_roots: Vec<String>,
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
    #[serde(default)]
    owner_scope: Option<String>,
    #[serde(default)]
    studio_job_id: Option<String>,
    #[serde(default = "default_buckets")]
    buckets: usize,
}

fn default_buckets() -> usize {
    96
}

fn audio_suffix(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("wav" | "mp3" | "flac" | "opus" | "ogg" | "oga" | "m4a" | "aac")
    )
}

fn failure(message: &str) -> Response {
    Json(json!({"error": format!("Media peaks failed: {message}")})).into_response()
}

pub async fn peaks(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MediaPeaksBody>,
) -> Response {
    if !(8..=400).contains(&body.buckets) {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The media request is invalid",
        );
    }
    let path = if let Some(job) = body.studio_job_id.as_deref() {
        let Some(scope) = body.owner_scope.as_deref() else {
            return failure("A generated sound needs its owner_scope.");
        };
        if !valid_owner_scope(scope) || !valid_studio_take_id(job) {
            return json_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_request",
                "The media request is invalid",
            );
        }
        let project = scope.strip_prefix("film_owner:").unwrap_or("");
        if project == "scratch" {
            return failure("That sound is not in this project.");
        }
        let Some(path) = cineo_generation::published_take_path(&state.layout.home, project, job)
        else {
            return failure("That sound is not in this project.");
        };
        if !audio_suffix(&path) || !path.is_file() {
            return failure("That take has no sound file.");
        }
        path
    } else {
        let Some(raw_path) = body.path.as_deref().filter(|path| !path.trim().is_empty()) else {
            return failure("A path or a studio_job_id is required.");
        };
        if raw_path.chars().count() > 4096 {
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
            &[raw_path.to_string()],
            true,
            cineo_store::roots::Caller::Artist,
        ) {
            Ok(roots) => roots,
            Err(error) => {
                let mut body = json!({
                    "ok": false,
                    "error": "Folder not approved.",
                    "reason_code": error.code()
                });
                if let Some(folder) = error.folder() {
                    body["folder"] = Value::String(folder.to_string());
                }
                return Json(body).into_response();
            }
        };
        let Ok(candidate) = std::fs::canonicalize(raw_path) else {
            return failure("The local sound file does not exist.");
        };
        let allowed = roots.iter().any(|root| {
            cineo_store::roots::canonical(root)
                .map(|root| candidate.starts_with(root))
                .unwrap_or(false)
        });
        if !allowed || !candidate.is_file() {
            return failure("The local sound file does not exist.");
        }
        if !audio_suffix(&candidate) {
            return failure("Only sound files have a waveform here.");
        }
        candidate
    };
    let buckets = body.buckets;
    let result =
        tokio::task::spawn_blocking(move || cineo_media::peaks::media_peaks(&path, buckets)).await;
    match result {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(error)) => failure(&error.message),
        Err(_) => failure("The sound could not be read."),
    }
}
