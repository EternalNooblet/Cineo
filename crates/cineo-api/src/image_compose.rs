#![allow(clippy::result_large_err)]

//! `/api/image/compose`: a picture the Suite flattened (accepted layers) or
//! expanded becomes a picture of the ledger. Ported from the `/image/compose`
//! route in `core/dashboard/routes/image/edit_1.py` and
//! `core/dashboard/generation/image_compose.py`: the same PNG checks, owner
//! claim, snapshot, passthrough graph, ComfyUI upload, idempotency key and
//! finite failures. The PNG is uploaded to ComfyUI's temp folder and a
//! `LoadImage -> PreviewImage` job publishes it like any other run; a picture
//! with transparency keeps its alpha through the measured `SolidMask` +
//! `MaskComposite` + `JoinImageWithAlpha` passthrough.

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::image_edit_source::{self, ImageEditSource};
use crate::image_state;
use crate::AppState;

const SCHEMA: &str = "studio.image-compose-request/1";
const SNAPSHOT_SCHEMA: &str = "studio.image-compose/1";
const TARGET_ID: &str = "filmsuite-compose-v1";
const OUTPUT_NODE: &str = "2";
const KINDS: [&str; 2] = ["accept", "expand"];
const B64_MAX: usize = 96 * 1024 * 1024;
const MAX_SOURCE_PIXELS: u64 = 67_108_864;
const RECIPE_MAX: usize = 4096;
const WAIT_SECONDS: u64 = 20;
const POLL_MILLIS: u64 = 250;
const ALPHA_EPSILON: f64 = 0.002;
const DONE: [&str; 4] = ["published", "failed", "cancelled", "quarantined"];
const SNAPSHOT_KEYS: [&str; 6] = [
    "schema",
    "kind",
    "source_job_id",
    "picture_sha256",
    "image",
    "recipe",
];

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

struct PngInfo {
    width: u32,
    height: u32,
    /// True when the picture carries transparency (`Remove background`).
    alpha: bool,
    /// True when the decoded picture has an alpha channel at all.
    alpha_channel: bool,
}

fn refuse(status: StatusCode, code: &str, message: &str) -> Response {
    image_edit_source::failure(status, code, message)
}

fn invalid_picture(message: &str) -> Response {
    refuse(StatusCode::UNPROCESSABLE_ENTITY, "invalid_picture", message)
}

fn state_unavailable() -> Response {
    refuse(
        StatusCode::INTERNAL_SERVER_ERROR,
        "image_state_unavailable",
        "Image state is unavailable",
    )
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

fn check_png(data: &[u8]) -> Result<PngInfo, Response> {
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
    let alpha_channel = decoded.color().has_alpha();
    let alpha = alpha_channel && decoded.to_rgba8().pixels().any(|pixel| pixel[3] < 255);
    Ok(PngInfo {
        width,
        height,
        alpha,
        alpha_channel,
    })
}

fn hex_digest(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn upload_name(picture_sha256: &str) -> String {
    format!("filmsuite-compose-{}.png [temp]", &picture_sha256[..32])
}

fn graph(image: &str, alpha: Option<(u32, u32)>) -> Value {
    let Some((width, height)) = alpha else {
        return json!({
            "1": {"class_type": "LoadImage", "inputs": {"image": image}},
            OUTPUT_NODE: {"class_type": "PreviewImage", "inputs": {"images": ["1", 0]}}
        });
    };
    json!({
        "1": {"class_type": "LoadImage", "inputs": {"image": image}},
        "3": {"class_type": "SolidMask", "inputs": {
            "value": ALPHA_EPSILON, "width": width, "height": height
        }},
        "4": {"class_type": "MaskComposite", "inputs": {
            "destination": ["1", 1], "source": ["3", 0],
            "x": 0, "y": 0, "operation": "subtract"
        }},
        "5": {"class_type": "JoinImageWithAlpha", "inputs": {
            "image": ["1", 0], "alpha": ["4", 0]
        }},
        OUTPUT_NODE: {"class_type": "PreviewImage", "inputs": {"images": ["5", 0]}}
    })
}

fn capability_manifest() -> Value {
    json!({
        "schema": SNAPSHOT_SCHEMA,
        "target_id": TARGET_ID,
        "classes": ["LoadImage", "PreviewImage"],
        "outputs": {"image": {"node_id": OUTPUT_NODE, "key": "images", "type": "temp"}}
    })
}

fn capability_sha() -> &'static str {
    static SHA: OnceLock<String> = OnceLock::new();
    SHA.get_or_init(|| hex_digest(image_edit_source::canonical(&capability_manifest()).as_bytes()))
}

fn graph_sha() -> &'static str {
    static SHA: OnceLock<String> = OnceLock::new();
    SHA.get_or_init(|| hex_digest(image_edit_source::canonical(&graph("{image}", None)).as_bytes()))
}

fn graph_alpha_sha() -> &'static str {
    static SHA: OnceLock<String> = OnceLock::new();
    SHA.get_or_init(|| {
        hex_digest(image_edit_source::canonical(&graph("{image}", Some((0, 0)))).as_bytes())
    })
}

fn snapshot_graph_sha(alpha: bool) -> &'static str {
    if alpha {
        graph_alpha_sha()
    } else {
        graph_sha()
    }
}

fn intent_for(
    kind: &str,
    source_job_id: &str,
    picture_sha256: &str,
    alpha: bool,
    recipe: &Value,
) -> Value {
    let mut compose = json!({
        "schema": SNAPSHOT_SCHEMA,
        "kind": kind,
        "source_job_id": source_job_id,
        "picture_sha256": picture_sha256,
        "image": upload_name(picture_sha256),
        "recipe": recipe
    });
    if alpha {
        compose["alpha"] = Value::Bool(true);
    }
    compose
}

fn build_snapshot(
    intent: &Value,
    width: u32,
    height: u32,
    basis: &Value,
    policy: &Value,
) -> Result<Value, ()> {
    let Some(compose) = intent.as_object() else {
        return Err(());
    };
    let mut keys: Vec<&str> = compose.keys().map(String::as_str).collect();
    keys.sort_unstable();
    let mut expected = SNAPSHOT_KEYS.to_vec();
    if compose.get("alpha").is_some() {
        expected.push("alpha");
    }
    expected.sort_unstable();
    if keys != expected {
        return Err(());
    }
    if compose.get("schema").and_then(Value::as_str) != Some(SNAPSHOT_SCHEMA)
        || compose
            .get("kind")
            .and_then(Value::as_str)
            .is_none_or(|kind| !KINDS.contains(&kind))
        || compose
            .get("alpha")
            .is_some_and(|alpha| alpha != &Value::Bool(true))
    {
        return Err(());
    }
    if compose
        .get("source_job_id")
        .and_then(Value::as_str)
        .is_none_or(|value| !image_edit_source::valid_job_id(value))
    {
        return Err(());
    }
    let Some(picture_sha256) = compose
        .get("picture_sha256")
        .and_then(Value::as_str)
        .filter(|value| image_edit_source::valid_sha256(value))
    else {
        return Err(());
    };
    if compose.get("image").and_then(Value::as_str) != Some(upload_name(picture_sha256).as_str()) {
        return Err(());
    }
    let Some(recipe) = compose.get("recipe").filter(|value| value.is_object()) else {
        return Err(());
    };
    if image_edit_source::canonical(recipe).len() > RECIPE_MAX {
        return Err(());
    }
    if !(16..=16_384).contains(&width) || !(16..=16_384).contains(&height) {
        return Err(());
    }
    let kind = compose
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let label = if kind == "accept" {
        "Accepted edit"
    } else {
        "Expanded picture"
    };
    let alpha = compose.get("alpha").is_some();
    let image = compose
        .get("image")
        .and_then(Value::as_str)
        .unwrap_or_default();
    Ok(json!({
        "operation": "compose",
        "target_id": TARGET_ID,
        "artist_input": {
            "prompt": label,
            "seed": 0,
            "width": width,
            "height": height
        },
        "effective_input": {
            "compose": compose,
            "graph": graph(image, if alpha { Some((width, height)) } else { None })
        },
        "context_basis": basis,
        "attach_policy": policy,
        "capability_manifest_sha256": capability_sha(),
        "api_graph_sha256": snapshot_graph_sha(alpha)
    }))
}

fn same_pixels(sent: &[u8], published: &[u8], sent_alpha_channel: bool) -> bool {
    let Ok(sent) = image::load_from_memory_with_format(sent, image::ImageFormat::Png) else {
        return false;
    };
    let Ok(published) = image::load_from_memory_with_format(published, image::ImageFormat::Png)
    else {
        return false;
    };
    if (sent.width(), sent.height()) != (published.width(), published.height()) {
        return false;
    }
    let sent = sent.to_rgba8();
    let published = published.to_rgba8();
    if sent.as_raw() == published.as_raw() {
        return true;
    }
    // A picture without transparency is compared on its colours; one with
    // transparency must come back with the same alpha, never flattened.
    !sent_alpha_channel
        && sent
            .pixels()
            .zip(published.pixels())
            .all(|(left, right)| left.0[..3] == right.0[..3])
}

fn failure_text(job: &Value) -> Option<&'static str> {
    let state = job.get("state").and_then(Value::as_str).unwrap_or_default();
    if !matches!(state, "failed" | "quarantined" | "cancelled") {
        return None;
    }
    let code = job
        .get("failure_reason")
        .or_else(|| job.get("quarantine_reason"))
        .and_then(Value::as_str)
        .unwrap_or(if state == "cancelled" {
            "cancelled"
        } else {
            ""
        });
    Some(match code {
        "submit-reconciliation-required" | "submission_unknown" => {
            "The image engine did not take the edit. Is ComfyUI running?"
        }
        "unreachable" => "The image engine is not reachable. Is ComfyUI running?",
        "execution_failed" => "The image engine stopped with an error on this edit",
        "job_lost" => "The image engine lost this edit. Was it restarted?",
        "output_invalid" => "The image engine returned no usable picture",
        "cancelled" => "Stopped",
        _ => "The image engine could not make this edit",
    })
}

fn claim_basis(claim: &Value) -> Value {
    json!({
        "context_id": claim.get("context_id").cloned().unwrap_or(Value::Null),
        "work_id": claim.get("work_id").cloned().unwrap_or(Value::Null),
        "basis_kind": claim.get("basis_kind").cloned().unwrap_or(Value::Null),
        "revision_id": claim.get("revision_id").cloned().unwrap_or(Value::Null),
        "draft_generation": claim.get("draft_generation").cloned().unwrap_or(Value::Null),
        "basis_content_sha256": claim.get("basis_content_sha256").cloned().unwrap_or(Value::Null)
    })
}

fn attach_policy(claim: &Value, basis: &Value) -> Value {
    let revision_id = basis.get("revision_id").and_then(Value::as_str);
    let mut policy = json!({
        "mode": if revision_id.is_some() { "specified" } else { "current" },
        "owner_token": claim.get("owner_token").cloned().unwrap_or(Value::Null),
        "expected_revision": claim.get("expected_revision").cloned().unwrap_or(Value::Null)
    });
    if revision_id.is_some() {
        policy["context_id"] = basis.get("context_id").cloned().unwrap_or(Value::Null);
        policy["work_id"] = basis.get("work_id").cloned().unwrap_or(Value::Null);
        policy["revision_id"] = basis.get("revision_id").cloned().unwrap_or(Value::Null);
    }
    policy
}

fn basis_home(
    source: &image_edit_source::SourceJob,
) -> Option<(String, String, String, Option<String>)> {
    let basis = source
        .job
        .pointer("/request_snapshot/context_basis")
        .or_else(|| source.job.get("context_basis"))?;
    let context_id = basis.get("context_id")?.as_str()?.to_string();
    let work_id = basis.get("work_id")?.as_str()?.to_string();
    let basis_kind = basis.get("basis_kind")?.as_str()?.to_string();
    let revision_id = basis
        .get("revision_id")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    Some((context_id, work_id, basis_kind, revision_id))
}

fn engine_unreachable(state: &AppState) -> Response {
    refuse(
        StatusCode::SERVICE_UNAVAILABLE,
        "comfyui_unreachable",
        &crate::comfy::unreachable_reason(&state.config),
    )
}

fn compose_output(history: &Value, prompt_id: &str) -> Option<Value> {
    let images = history
        .get(prompt_id)?
        .get("outputs")?
        .get(OUTPUT_NODE)?
        .get("images")?
        .as_array()?;
    if images.len() != 1 {
        return None;
    }
    let output = images[0].as_object()?;
    if output.get("type")?.as_str()? != "temp"
        || !output.get("subfolder")?.as_str()?.is_empty()
        || output.get("filename")?.as_str()?.is_empty()
    {
        return None;
    }
    Some(images[0].clone())
}

fn expected_identity(job: &Value) -> Value {
    json!({
        "provider_id": job.pointer("/provider/provider_id"),
        "image_producer_job_id": job.get("image_producer_job_id"),
        "client_request_id": job.get("client_request_id"),
        "target_id": job.pointer("/provider/target_id"),
        "request_snapshot_sha256": job.get("request_snapshot_sha256"),
        "capability_manifest_sha256": job.get("capability_manifest_sha256"),
        "api_graph_sha256": job.get("api_graph_sha256")
    })
}

fn history_identity_matches(history: &Value, prompt_id: &str, job: &Value) -> bool {
    history
        .get(prompt_id)
        .and_then(|entry| entry.get("prompt"))
        .and_then(Value::as_array)
        .and_then(|prompt| prompt.get(3))
        .and_then(|extra| extra.get("studio"))
        == Some(&expected_identity(job))
}

fn done(job: &Value) -> bool {
    job.get("state")
        .and_then(Value::as_str)
        .is_some_and(|state| DONE.contains(&state))
}

/// Poll history and queue until the job is terminal or 20 s pass, publishing
/// the one PreviewImage output exactly like `/projects/image-producer/status`.
/// A prompt no engine owns after the second read is `job_lost`, not a silent
/// queued row (Python's coordinator asks once more before it settles one).
async fn wait_for_terminal(
    state: &AppState,
    client: &cineo_generation::ComfyClient,
    mut job: Value,
) -> Value {
    let Some(prompt_id) = job
        .pointer("/provider/prompt_id")
        .and_then(Value::as_str)
        .map(ToString::to_string)
    else {
        return job;
    };
    let job_id = job
        .get("image_producer_job_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let deadline = Instant::now() + Duration::from_secs(WAIT_SECONDS);
    loop {
        if done(&job) || Instant::now() >= deadline {
            return job;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        let polled =
            tokio::time::timeout(remaining, crate::image_provider_poll(client, &prompt_id)).await;
        match polled {
            Ok(crate::ProviderPoll::History(history)) => {
                if let Some(entry) = history.get(&prompt_id) {
                    let status = entry.get("status");
                    let status_str = status
                        .and_then(|status| status.get("status_str"))
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let completed = status
                        .and_then(|status| status.get("completed"))
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    if matches!(status_str, "error" | "failed") {
                        if let Some(updated) = cineo_generation::mark_image_job_failed(
                            &state.layout.home,
                            &job_id,
                            cineo_generation::comfy_failure_reason(entry),
                        ) {
                            job = updated;
                        }
                    } else if status_str == "success" || completed {
                        if !history_identity_matches(&history, &prompt_id, &job) {
                            if let Some(updated) = cineo_generation::mark_image_job_failed(
                                &state.layout.home,
                                &job_id,
                                "output_invalid",
                            ) {
                                job = updated;
                            }
                        } else if let Some(output) = compose_output(&history, &prompt_id) {
                            if job.get("state").and_then(Value::as_str) == Some("queued") {
                                if let Some(updated) = cineo_generation::mark_image_job_running(
                                    &state.layout.home,
                                    &job_id,
                                ) {
                                    job = updated;
                                }
                            }
                            match client.view(&output).await {
                                Ok(bytes) => match cineo_generation::publish_image_job(
                                    &state.layout.home,
                                    &job_id,
                                    &bytes,
                                ) {
                                    Ok(updated) => job = updated,
                                    Err(error) => {
                                        if let Some(updated) =
                                            cineo_generation::mark_image_job_failed(
                                                &state.layout.home,
                                                &job_id,
                                                &error.code,
                                            )
                                        {
                                            job = updated;
                                        }
                                    }
                                },
                                Err(error) => {
                                    if let Some(updated) = cineo_generation::mark_image_job_failed(
                                        &state.layout.home,
                                        &job_id,
                                        &error.code,
                                    ) {
                                        job = updated;
                                    }
                                }
                            }
                        } else if let Some(updated) = cineo_generation::mark_image_job_failed(
                            &state.layout.home,
                            &job_id,
                            "output_invalid",
                        ) {
                            job = updated;
                        }
                    }
                }
            }
            Ok(crate::ProviderPoll::Running) => {
                if job.get("state").and_then(Value::as_str) == Some("queued") {
                    if let Some(updated) =
                        cineo_generation::mark_image_job_running(&state.layout.home, &job_id)
                    {
                        job = updated;
                    }
                }
            }
            Ok(crate::ProviderPoll::Queued | crate::ProviderPoll::Transport) | Err(_) => {}
            Ok(crate::ProviderPoll::Missing) => {
                if let Some(updated) =
                    cineo_generation::mark_image_job_lost(&state.layout.home, &job_id)
                {
                    job = updated;
                }
            }
        }
        if done(&job) || Instant::now() >= deadline {
            return job;
        }
        let pause = Duration::from_millis(POLL_MILLIS)
            .min(deadline.saturating_duration_since(Instant::now()));
        tokio::time::sleep(pause).await;
    }
}

struct AnswerRequest<'a> {
    owner_scope: &'a str,
    operation_id: &'a str,
    source_job_id: &'a str,
    kind: &'a str,
    width: u32,
    height: u32,
    picture_sha256: &'a str,
}

fn compose_answer(job: &Value, request: &AnswerRequest<'_>) -> Value {
    let state = job.get("state").and_then(Value::as_str).unwrap_or("queued");
    let error = if matches!(state, "failed" | "quarantined") {
        failure_text(job)
    } else {
        None
    };
    json!({
        "schema": "studio.image-compose-operation/1",
        "kind": "image_compose_status",
        "owner_scope": request.owner_scope,
        "operation_id": request.operation_id,
        "image_producer_job_id": job.get("image_producer_job_id").cloned().unwrap_or(Value::Null),
        "state": state,
        "source": {"image_producer_job_id": request.source_job_id},
        "compose_kind": request.kind,
        "width": request.width,
        "height": request.height,
        "picture_sha256": request.picture_sha256,
        "error": error
    })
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
    let picture_sha256 = hex_digest(&data);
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
    let info = match check_png(&data) {
        Ok(info) => info,
        Err(response) => return response,
    };
    let recipe = body.recipe.clone().unwrap_or_else(|| json!({}));
    if !recipe.is_object() || image_edit_source::canonical(&recipe).len() > RECIPE_MAX {
        return refuse(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_compose",
            "The composed picture request is invalid",
        );
    }
    let source =
        match image_edit_source::resolve(&state.layout.home, &body.owner_scope, &body.source) {
            Ok(source) => source,
            Err(error) => return image_edit_source::source_response(error),
        };
    let (context_id, work_id, basis_kind, revision_id) =
        if let Some(revision_id) = body.source.revision_id.as_deref() {
            let Some((context_id, work_id)) =
                image_state::revision_home(&state.layout.home, &body.owner_scope, revision_id)
            else {
                return state_unavailable();
            };
            (
                context_id,
                work_id,
                "saved_revision".to_string(),
                Some(revision_id.to_string()),
            )
        } else {
            let Some((context_id, work_id, basis_kind, revision_id)) = basis_home(&source) else {
                return state_unavailable();
            };
            (context_id, work_id, basis_kind, revision_id)
        };
    if image_state::context(&state.layout.home, &context_id).is_err() {
        let operation = source
            .job
            .pointer("/request_snapshot/operation")
            .and_then(Value::as_str);
        if operation != Some("import")
            || image_state::ensure_imported_context(
                &state.layout.home,
                &body.owner_scope,
                &context_id,
                &work_id,
            )
            .is_err()
        {
            return state_unavailable();
        }
    }
    let claim = match image_state::load_current_owner(
        &state.layout.home,
        &body.owner_scope,
        &context_id,
        &work_id,
        &basis_kind,
        revision_id.as_deref(),
    ) {
        Ok(claim) => claim,
        Err(_) => return state_unavailable(),
    };
    let basis = claim_basis(&claim);
    let policy = attach_policy(&claim, &basis);
    let intent = intent_for(
        &body.kind,
        &source.job_id,
        &picture_sha256,
        info.alpha,
        &recipe,
    );
    let snapshot = match build_snapshot(&intent, info.width, info.height, &basis, &policy) {
        Ok(snapshot) => snapshot,
        Err(()) => {
            return refuse(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_compose",
                "The composed picture request is invalid",
            )
        }
    };
    let snapshot_sha = hex_digest(cineo_generation::canonical_snapshot(&snapshot).as_bytes());
    let graph_sha = snapshot_graph_sha(info.alpha);
    let answer_request = AnswerRequest {
        owner_scope: &body.owner_scope,
        operation_id: &body.operation_id,
        source_job_id: &source.job_id,
        kind: &body.kind,
        width: info.width,
        height: info.height,
        picture_sha256: &picture_sha256,
    };

    if let Some(previous) =
        cineo_generation::find_image_job_by_idempotency_key(&state.layout.home, &body.operation_id)
    {
        let previous_context = previous
            .pointer("/request_snapshot/context_basis/context_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if image_state::require_owned(&state.layout.home, previous_context, &body.owner_scope)
            .is_err()
        {
            return image_edit_source::picture_unknown();
        }
        let same = previous.get("request_snapshot").is_some_and(|prior| {
            image_edit_source::canonical(prior) == image_edit_source::canonical(&snapshot)
        });
        if !same {
            return refuse(
                StatusCode::CONFLICT,
                "idempotency_conflict",
                "This operation id was already used for another compose",
            );
        }
        let client = match cineo_generation::ComfyClient::new(&origin(&state)) {
            Ok(client) => client,
            Err(_) => return engine_unreachable(&state),
        };
        let job = wait_for_terminal(&state, &client, previous).await;
        return match published_picture(&state, &job, &data, info.alpha_channel) {
            Ok(()) => Json(compose_answer(&job, &answer_request)).into_response(),
            Err(response) => response,
        };
    }

    let client = match cineo_generation::ComfyClient::new(&origin(&state)) {
        Ok(client) => client,
        Err(_) => return engine_unreachable(&state),
    };
    let name = upload_name(&picture_sha256);
    let filename = name.strip_suffix(" [temp]").unwrap_or(&name);
    let stored = match client.upload_image(&data, filename).await {
        Ok(stored) => stored,
        Err(error) if error.code == "unreachable" => return engine_unreachable(&state),
        Err(_) => return upload_failed(),
    };
    if stored != name {
        return upload_failed();
    }
    // Record the row before the provider boundary is crossed, exactly like
    // Python's coordinator accept: a refused or ambiguous submit leaves the
    // composed picture's snapshot in a quarantined row, not a bare 502.
    let (started, fresh) = match cineo_generation::begin_image_job(
        &state.layout.home,
        &cineo_generation::ImageJobStart {
            owner_scope: &body.owner_scope,
            idempotency_key: &body.operation_id,
            request_snapshot: &snapshot,
            target_id: TARGET_ID,
            capability_manifest_sha256: capability_sha(),
            api_graph_sha256: graph_sha,
        },
    ) {
        Ok(pair) => pair,
        Err(error) => {
            return refuse(StatusCode::SERVICE_UNAVAILABLE, &error.code, &error.message);
        }
    };
    if !fresh {
        // A concurrent caller won the idempotency key; its row is the one to
        // poll, so this request only waits for the passthrough it recorded.
        let job = wait_for_terminal(&state, &client, started).await;
        return match published_picture(&state, &job, &data, info.alpha_channel) {
            Ok(()) => Json(compose_answer(&job, &answer_request)).into_response(),
            Err(response) => response,
        };
    }
    let job_id = started
        .get("image_producer_job_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let extra = json!({"studio": {
        "provider_id": "local-comfyui",
        "image_producer_job_id": job_id,
        "client_request_id": body.operation_id,
        "target_id": TARGET_ID,
        "request_snapshot_sha256": snapshot_sha,
        "capability_manifest_sha256": capability_sha(),
        "api_graph_sha256": graph_sha
    }});
    let graph = snapshot
        .pointer("/effective_input/graph")
        .cloned()
        .unwrap_or(Value::Null);
    let prompt_id = match client.submit_extra(&graph, &body.operation_id, extra).await {
        Ok(prompt_id) => prompt_id,
        Err(_) => {
            let Some(job) =
                cineo_generation::mark_image_job_submit_unresolved(&state.layout.home, &job_id)
            else {
                return refuse(
                    StatusCode::BAD_GATEWAY,
                    "compose_submit_failed",
                    "The image engine did not take the prompt",
                );
            };
            return Json(compose_answer(&job, &answer_request)).into_response();
        }
    };
    let job = match cineo_generation::bind_image_job_prompt(&state.layout.home, &job_id, &prompt_id)
    {
        Some(job) => job,
        None => {
            let Some(job) =
                cineo_generation::mark_image_job_submit_unresolved(&state.layout.home, &job_id)
            else {
                return refuse(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "ledger_unavailable",
                    "The image job could not be recorded",
                );
            };
            return Json(compose_answer(&job, &answer_request)).into_response();
        }
    };
    let job = wait_for_terminal(&state, &client, job).await;
    match published_picture(&state, &job, &data, info.alpha_channel) {
        Ok(()) => Json(compose_answer(&job, &answer_request)).into_response(),
        Err(response) => response,
    }
}

fn origin(state: &AppState) -> String {
    state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string())
}

fn upload_failed() -> Response {
    refuse(
        StatusCode::BAD_GATEWAY,
        "edit_upload_failed",
        "The image engine did not take the crop",
    )
}

fn published_picture(
    state: &AppState,
    job: &Value,
    sent: &[u8],
    sent_alpha_channel: bool,
) -> Result<(), Response> {
    if job.get("state").and_then(Value::as_str) != Some("published") {
        return Ok(());
    }
    let job_id = job
        .get("image_producer_job_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let Some(published) = cineo_media::read_picture(&state.layout.home, job_id) else {
        return Err(state_unavailable());
    };
    if !same_pixels(sent, &published, sent_alpha_channel) {
        return Err(refuse(
            StatusCode::BAD_GATEWAY,
            "compose_mismatch",
            "The image engine changed the picture",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::ImageEncoder;

    #[test]
    fn python_manifest_and_graph_hashes_match() {
        assert_eq!(
            capability_sha(),
            "d69b72dda3682c907630f5965dbd01a330c728e890f3b672736461f9bc6a38e2"
        );
        assert_eq!(
            graph_sha(),
            "830a649eb28042b9f5de6bb3a9c633a13ecbbf427ef41b90b5525ec303e1adc7"
        );
        assert_eq!(
            graph_alpha_sha(),
            "76ce20447cf7a9c03c69c82fa38be1fbb15454c5a1fe912cb860356d0c9ea924"
        );
    }

    #[test]
    fn snapshot_builds_the_python_shape_and_refuses_unknown_keys() {
        let mut compose = intent_for(
            "accept",
            "imgjob_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            &"0".repeat(64),
            true,
            &json!({"layer": 2}),
        );
        let basis = json!({"context_id": "imgctx_x"});
        let policy = json!({"mode": "current"});
        let snapshot = build_snapshot(&compose, 64, 32, &basis, &policy).unwrap();
        assert_eq!(snapshot["operation"], "compose");
        assert_eq!(snapshot["target_id"], TARGET_ID);
        assert_eq!(snapshot["artist_input"]["prompt"], "Accepted edit");
        assert_eq!(
            snapshot["effective_input"]["graph"]["5"]["class_type"],
            "JoinImageWithAlpha"
        );
        assert_eq!(snapshot["api_graph_sha256"], graph_alpha_sha());
        assert_eq!(snapshot["context_basis"], basis);

        compose["extra"] = Value::Bool(true);
        assert!(build_snapshot(&compose, 64, 32, &basis, &policy).is_err());
    }

    #[test]
    fn same_pixels_accepts_reencoding_and_refuses_flattened_alpha() {
        let mut sent = Vec::new();
        let image = image::RgbaImage::from_fn(8, 8, |x, y| {
            image::Rgba([x as u8 * 30, y as u8 * 30, 90, 128])
        });
        image
            .write_to(
                &mut std::io::Cursor::new(&mut sent),
                image::ImageFormat::Png,
            )
            .unwrap();
        let mut reencoded = Vec::new();
        image::codecs::png::PngEncoder::new_with_quality(
            &mut std::io::Cursor::new(&mut reencoded),
            image::codecs::png::CompressionType::Fast,
            image::codecs::png::FilterType::NoFilter,
        )
        .write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            image::ExtendedColorType::Rgba8,
        )
        .unwrap();
        assert_ne!(sent, reencoded);
        assert!(same_pixels(&sent, &reencoded, true));

        let flattened = image::RgbaImage::from_fn(8, 8, |x, y| {
            image::Rgba([x as u8 * 30, y as u8 * 30, 90, 255])
        });
        let mut flat = Vec::new();
        flattened
            .write_to(
                &mut std::io::Cursor::new(&mut flat),
                image::ImageFormat::Png,
            )
            .unwrap();
        assert!(!same_pixels(&sent, &flat, true));
        assert!(same_pixels(&flat, &flat.clone(), false));
    }
}
