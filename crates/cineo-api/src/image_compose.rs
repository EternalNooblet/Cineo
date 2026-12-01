#![allow(clippy::result_large_err)]

//! `/api/image/compose`: a picture the Suite flattened (accepted layers or an//! expanded canvas) becomes a picture of the ledger. The request, PNG, owner,
//! source and snapshot limits are fully checked; the passthrough engine
//! submission is not part of this slice, so an available engine answers a
//! finite `image_compose_unavailable` instead of recording a job.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::AppState;

use crate::image_edit_source::{self, ImageEditSource};

const SCHEMA: &str = "studio.image-compose-request/1";
const KINDS: [&str; 2] = ["accept", "expand"];
const B64_MAX: usize = 96 * 1024 * 1024;
const MAX_SOURCE_PIXELS: u64 = 67_108_864;
const RECIPE_MAX: usize = 4096;

#[derive(Debug, Deserialize)]
pub struct ComposeBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    owner_scope: String,
    operation_id: String,
    source: ImageEditSource,
    kind: String,
    png_b64: String,
    #[serde(default)]
    sha256: Option<String>,
    #[serde(default)]
    recipe: Option<Value>,
}

fn refuse(status: StatusCode, code: &str, message: &str) -> Response {
    image_edit_source::failure(status, code, message)
}

fn invalid_picture(message: &str) -> Response {
    refuse(StatusCode::UNPROCESSABLE_ENTITY, "invalid_picture", message)
}

fn png_size(data: &[u8]) -> Option<(u32, u32)> {
    if data.len() < 24 || !data.starts_with(b"\x89PNG\r\n\x1a\n") || &data[12..16] != b"IHDR" {
        return None;
    }
    Some((
        u32::from_be_bytes([data[16], data[17], data[18], data[19]]),
        u32::from_be_bytes([data[20], data[21], data[22], data[23]]),
    ))
}

fn check_png(data: &[u8]) -> Result<(u32, u32), Response> {
    let Some((width, height)) = png_size(data) else {
        return Err(invalid_picture("The picture is not a PNG"));
    };
    if u64::from(width) * u64::from(height) > MAX_SOURCE_PIXELS {
        return Err(refuse(
            StatusCode::UNPROCESSABLE_ENTITY,
            "picture_too_large",
            "The picture is too large",
        ));
    }
    let Ok(decoded) = image::load_from_memory_with_format(data, image::ImageFormat::Png) else {
        return Err(invalid_picture("The picture is not a PNG"));
    };
    if !matches!(
        decoded,
        image::DynamicImage::ImageLuma8(_)
            | image::DynamicImage::ImageLumaA8(_)
            | image::DynamicImage::ImageRgb8(_)
            | image::DynamicImage::ImageRgba8(_)
    ) {
        return Err(invalid_picture("The picture is not a PNG"));
    }
    Ok((width, height))
}

fn engine_unreachable(state: &AppState) -> Response {
    refuse(
        StatusCode::SERVICE_UNAVAILABLE,
        "comfyui_unreachable",
        &crate::comfy::unreachable_reason(&state.config),
    )
}

async fn engine_reachable(state: &AppState) -> bool {
    crate::comfy_status(state)
        .await
        .get("reachable")
        .and_then(Value::as_bool)
        == Some(true)
}

pub async fn submit(State(state): State<Arc<AppState>>, Json(body): Json<ComposeBody>) -> Response {
    if body.schema.as_deref() != Some(SCHEMA)
        || !crate::valid_owner_scope(&body.owner_scope)
        || !image_edit_source::valid_operation_id(&body.operation_id)
        || !KINDS.contains(&body.kind.as_str())
        || body.png_b64.len() < 8
        || body.png_b64.len() > B64_MAX
        || body
            .sha256
            .as_deref()
            .is_some_and(|sha| !image_edit_source::valid_sha256(sha))
        || body
            .source
            .image_producer_job_id
            .as_deref()
            .is_some_and(|id| !image_edit_source::valid_job_id(id))
        || body
            .source
            .revision_id
            .as_deref()
            .is_some_and(|id| !image_edit_source::valid_revision_id(id))
        || body
            .source
            .sha256
            .as_deref()
            .is_some_and(|sha| !image_edit_source::valid_sha256(sha))
    {
        return refuse(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_compose",
            "The compose request is invalid",
        );
    }
    let Ok(data) = base64::engine::general_purpose::STANDARD.decode(body.png_b64.as_bytes()) else {
        return invalid_picture("The picture is not valid base64");
    };
    let picture_sha256 = hex::encode(Sha256::digest(&data));
    if body
        .sha256
        .as_deref()
        .is_some_and(|sha| sha != picture_sha256)
    {
        return refuse(
            StatusCode::UNPROCESSABLE_ENTITY,
            "picture_hash_mismatch",
            "The picture does not match its fingerprint",
        );
    }
    let (width, height) = match check_png(&data) {
        Ok(size) => size,
        Err(response) => return response,
    };
    if let Err(error) =
        image_edit_source::resolve(&state.layout.home, &body.owner_scope, &body.source)
    {
        return image_edit_source::source_response(error);
    }
    let recipe = body.recipe.clone().unwrap_or_else(|| json!({}));
    if !recipe.is_object()
        || image_edit_source::canonical(&recipe).len() > RECIPE_MAX
        || !(16..=16_384).contains(&width)
        || !(16..=16_384).contains(&height)
    {
        return refuse(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_compose",
            "The composed picture request is invalid",
        );
    }
    // Compose is a LoadImage -> PreviewImage passthrough, but the ledger
    // submission is not part of this slice: answer the fact, not a fake job.
    if !engine_reachable(&state).await {
        return engine_unreachable(&state);
    }
    refuse(
        StatusCode::SERVICE_UNAVAILABLE,
        "image_compose_unavailable",
        "The composed-picture renderer is not available in this build",
    )
    .into_response()
}
