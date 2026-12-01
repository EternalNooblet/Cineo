//! `/api/media/feed/poster`: one small JPEG of a finished take.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine as _;
use serde::Deserialize;
use serde_json::json;

use crate::{valid_owner_scope, valid_studio_take_id, AppState};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MediaPosterBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    owner_scope: String,
    studio_job_id: String,
}

fn error(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": message}})),
    )
        .into_response()
}

pub async fn poster(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MediaPosterBody>,
) -> Response {
    if body
        .schema
        .as_deref()
        .is_some_and(|schema| schema != "studio.media-feed/1")
        || body
            .kind
            .as_deref()
            .is_some_and(|kind| kind != "media_feed_poster")
        || !valid_owner_scope(&body.owner_scope)
        || !valid_studio_take_id(&body.studio_job_id)
    {
        return error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The poster request is invalid",
        );
    }
    let project_id = body
        .owner_scope
        .strip_prefix("film_owner:")
        .unwrap_or("")
        .to_string();
    if project_id == "scratch" {
        return error(
            StatusCode::NOT_FOUND,
            "media_not_found",
            "That clip is not in this project.",
        );
    }
    let Some(path) =
        cineo_generation::published_take_path(&state.layout.home, &project_id, &body.studio_job_id)
    else {
        return error(
            StatusCode::NOT_FOUND,
            "media_not_found",
            "That clip is not in this project.",
        );
    };
    let result =
        tokio::task::spawn_blocking(move || cineo_media::probe::extract_frame_at(&path, 0.1, 320))
            .await;
    match result {
        Ok(Ok(jpeg)) => {
            let data = base64::engine::general_purpose::STANDARD.encode(jpeg);
            Json(json!({
                "schema": "studio.media-feed/1",
                "mime_type": "image/jpeg",
                "data_base64": data
            }))
            .into_response()
        }
        _ => error(
            StatusCode::CONFLICT,
            "poster_unavailable",
            "No frame could be read from this clip.",
        ),
    }
}
