#![allow(clippy::result_large_err)]

//! The remaining Image producer reads and controls: contexts, Keep,
//! Stage opening frame, Cancel, step history and the workflow routes.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::image_state::{self, StateError};
use crate::image_workflows::{self, Refusal};
use crate::AppState;

const TERMINAL_STATES: [&str; 5] = ["ready", "failed", "cancelled", "quarantined", "published"];

fn invalid_project() -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(
            json!({"error": {"code": "invalid_project", "message": "Project request is invalid"}}),
        ),
    )
        .into_response()
}

fn image_error(code: &str, message: &str) -> Response {
    Json(json!({"error": {"code": code, "message": message}})).into_response()
}

fn state_error(error: StateError) -> Response {
    Json(json!({"error": {"code": error.code, "message": error.message}})).into_response()
}

fn keep_state_error(error: StateError) -> Response {
    if error.code == "image_state_unavailable" {
        return state_error(error);
    }
    image_error("image_state_unavailable", "Image state is unavailable")
}

fn valid_operation_id(value: &str) -> bool {
    value.len() == 38
        && value.starts_with("imgop_")
        && value[6..]
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_context_id(value: &str) -> bool {
    value.len() == 39
        && value.starts_with("imgctx_")
        && value[7..]
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_work_id(value: &str) -> bool {
    value.len() == 40
        && value.starts_with("imgwork_")
        && value[8..]
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_job_id(value: &str) -> bool {
    value.len() == 39
        && value.starts_with("imgjob_")
        && value[7..]
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_shot_id(value: &str) -> bool {
    value.len() == 11
        && value.starts_with("sh-")
        && value[3..]
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_target_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-')
        })
        && !value.starts_with('.')
        && !value.ends_with('.')
        && !value.contains("..")
}

pub(crate) fn job_or_unknown(
    state: &AppState,
    owner_scope: &str,
    job_id: &str,
) -> Result<Value, Response> {
    let Some(job) = cineo_media::job(&state.layout.home, job_id) else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({"error": {"code": "job_unknown", "message": "Generation job is unknown"}})),
        )
            .into_response());
    };
    if cineo_media::job_owner(&state.layout.home, &job).as_deref() != Some(owner_scope) {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({"error": {"code": "job_unknown", "message": "Generation job is unknown"}})),
        )
            .into_response());
    }
    Ok(job)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextsBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    kind: Option<String>,
    owner_scope: Option<String>,
}

pub async fn contexts(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ContextsBody>,
) -> Response {
    if body.schema.as_deref() != Some("studio.image-producer-operation/1")
        || body.kind.as_deref() != Some("image_producer_contexts")
        || !body
            .owner_scope
            .as_deref()
            .is_some_and(crate::valid_owner_scope)
    {
        return invalid_project();
    }
    let owner_scope = body.owner_scope.unwrap_or_default();
    let contexts = match image_state::contexts(&state.layout.home, &owner_scope) {
        Ok(contexts) => contexts,
        Err(error) => return state_error(error),
    };
    let mut items = Vec::new();
    for context in contexts {
        let mut works = Vec::new();
        for work in context
            .pointer("/state/works")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let mut revisions = Vec::new();
            for revision in work
                .get("saved_revisions")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let job = revision
                    .pointer("/content/alternatives")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .find(|item| {
                        item.get("origin").and_then(Value::as_str) == Some("generated")
                            && item.get("material_id") == revision.get("selected_artifact")
                    })
                    .and_then(|item| item.get("producer_job_id").and_then(Value::as_str))
                    .and_then(|job_id| cineo_media::job(&state.layout.home, job_id));
                revisions.push(image_state::revision_summary(revision, job.as_ref()));
            }
            works.push(json!({
                "work_id": work.get("work_id").cloned().unwrap_or(Value::Null),
                "title": work.get("name").cloned().unwrap_or(Value::Null),
                "saved_revisions": revisions
            }));
        }
        items.push(json!({
            "context_id": context.get("context_id").cloned().unwrap_or(Value::Null),
            "works": works
        }));
    }
    Json(json!({
        "schema": "studio.image-producer-operation/1",
        "kind": "image_producer_contexts_result",
        "owner_scope": owner_scope,
        "contexts": items
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeepBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    kind: Option<String>,
    owner_scope: Option<String>,
    image_producer_job_id: Option<String>,
    name: Option<String>,
    #[serde(default)]
    file_name: Option<String>,
}

fn artifact_ref(job: &Value) -> Option<Value> {
    let artifact = job.get("artifact")?.as_object()?;
    let job_id = job.get("image_producer_job_id")?.as_str()?;
    let sha = artifact.get("artifact_sha256")?.as_str()?;
    let material = artifact.get("material_id")?.as_str()?;
    let publication = job.get("publication_path")?.as_str()?;
    if publication != format!("materials/{sha}.png") {
        return None;
    }
    let expected = image_state::short_digest("imgmat_", sha.as_bytes());
    if material != expected {
        return None;
    }
    let snapshot_sha = job.get("request_snapshot_sha256")?.as_str()?;
    let byte_size = artifact.get("byte_size")?.as_u64()?;
    let width = artifact.get("width")?.as_u64()?;
    let height = artifact.get("height")?.as_u64()?;
    Some(json!({
        "schema": "studio.image-artifact-ref/2",
        "material_id": material,
        "origin": "generated",
        "producer_job_id": job_id,
        "producer_job_schema": "studio.image-producer-job/1",
        "request_snapshot_sha256": snapshot_sha,
        "artifact_sha256": sha,
        "format": "png",
        "mime_type": "image/png",
        "byte_size": byte_size,
        "width": width,
        "height": height,
        "artifact_version": 1
    }))
}

fn project_for_scope(state: &AppState, owner_scope: &str) -> Option<(PathBuf, String, String)> {
    let project_id = owner_scope.strip_prefix("film_owner:")?;
    if !project_id.starts_with("prj_") {
        return None;
    }
    let directory = cineo_store::project::find_recent(&state.layout.home, project_id).ok()?;
    let project = cineo_store::project::read_project(&directory, Some(project_id)).ok()?;
    let extras = cineo_store::project::project_state_extras(&directory, project_id).ok()?;
    let output = extras
        .get("output_folder")
        .and_then(Value::as_str)
        .map(PathBuf::from)?;
    Some((
        directory,
        project.name,
        output.to_string_lossy().to_string(),
    ))
}

fn keep_file_name(
    state: &AppState,
    owner_scope: &str,
    job_id: &str,
    typed: Option<&str>,
) -> Option<String> {
    let (directory, project, output) = project_for_scope(state, owner_scope)?;
    let output = PathBuf::from(output);
    if typed.is_some_and(|value| !value.trim().is_empty()) {
        let name = cineo_store::naming::name_for(
            &directory,
            Some(&output),
            &project,
            "image",
            None,
            typed,
            chrono::Local::now(),
            ".png",
        );
        return Some(name);
    }
    let known = cineo_store::naming::job_names(&directory);
    if let Some(name) = known.get(job_id).and_then(Value::as_str) {
        if !name.is_empty() {
            return Some(name.to_string());
        }
    }
    let name = cineo_store::naming::name_for(
        &directory,
        Some(&output),
        &project,
        "image",
        None,
        None,
        chrono::Local::now(),
        ".png",
    );
    cineo_store::naming::record_job(&directory, job_id, &name);
    Some(name)
}

fn write_output(path: &Path, data: &[u8]) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return false;
    }
    cineo_store::atomic_write(path, data, 0o644).is_ok()
}

fn shot_of_job(home: &Path, job_id: &str) -> Option<String> {
    let path = image_state::recipes_root(home).join(format!("{job_id}.json"));
    let value: Value = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())?;
    if value.get("schema").and_then(Value::as_str) != Some("studio.recipe/1")
        || value.get("job_id").and_then(Value::as_str) != Some(job_id)
    {
        return None;
    }
    value
        .get("shot_id")
        .and_then(Value::as_str)
        .filter(|shot| valid_shot_id(shot))
        .map(ToString::to_string)
}

pub async fn keep(State(state): State<Arc<AppState>>, Json(body): Json<KeepBody>) -> Response {
    if body.schema.as_deref() != Some("studio.image-producer-operation/1")
        || body.kind.as_deref() != Some("image_producer_keep")
        || !body
            .owner_scope
            .as_deref()
            .is_some_and(crate::valid_owner_scope)
        || !body
            .image_producer_job_id
            .as_deref()
            .is_some_and(valid_job_id)
        || body
            .name
            .as_deref()
            .is_none_or(|name| name.trim().is_empty() || name.chars().count() > 200)
        || body
            .file_name
            .as_deref()
            .is_some_and(|name| name.trim().is_empty() || name.chars().count() > 200)
    {
        return invalid_project();
    }
    let owner_scope = body.owner_scope.unwrap_or_default();
    let job_id = body.image_producer_job_id.unwrap_or_default();
    let name = body.name.unwrap_or_default();
    let Some(job) = cineo_media::job(&state.layout.home, &job_id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": {"code": "job_not_found", "message": "Job not found"}})),
        )
            .into_response();
    };
    if cineo_media::job_owner(&state.layout.home, &job).as_deref() != Some(owner_scope.as_str()) {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": {"code": "job_not_found", "message": "Job not found"}})),
        )
            .into_response();
    }
    let state_now = job.get("state").and_then(Value::as_str).unwrap_or("");
    if !matches!(state_now, "ready" | "published") {
        return image_error("invalid_project", "Project request is invalid");
    }
    if state_now != "published" {
        return image_error("picture_not_ready", "The picture is not home yet");
    }
    let snapshot = job.get("request_snapshot").cloned().unwrap_or(Value::Null);
    let operation = snapshot
        .get("operation")
        .and_then(Value::as_str)
        .unwrap_or("");
    if operation == "edit" {
        return image_error(
            "edit_keep_unavailable",
            "Accepting an edit as a version is not available yet",
        );
    }
    let basis = snapshot
        .get("context_basis")
        .cloned()
        .unwrap_or(Value::Null);
    let context_id = basis.get("context_id").and_then(Value::as_str);
    let work_id = basis.get("work_id").and_then(Value::as_str);
    let (Some(context_id), Some(work_id)) = (context_id, work_id) else {
        return image_error("invalid_project", "Project request is invalid");
    };
    if !valid_context_id(context_id) || !valid_work_id(work_id) {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": {"code": "job_not_found", "message": "Job not found"}})),
        )
            .into_response();
    }
    if image_state::require_owned(&state.layout.home, context_id, &owner_scope).is_err() {
        // An imported picture of this Rust build carries a working context
        // whose state was never published; create it for the owner first.
        if operation == "import"
            && image_state::ensure_imported_context(
                &state.layout.home,
                &owner_scope,
                context_id,
                work_id,
            )
            .is_ok()
        {
        } else {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error": {"code": "job_not_found", "message": "Job not found"}})),
            )
                .into_response();
        }
    }
    let Some(artifact) = artifact_ref(&job) else {
        return image_error("image_state_unavailable", "Image state is unavailable");
    };
    let intent = snapshot
        .pointer("/artist_input/prompt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let kept = match image_state::keep_generated(
        &state.layout.home,
        &owner_scope,
        context_id,
        &basis,
        &name,
        &artifact,
        &intent,
    ) {
        Ok(kept) => kept,
        Err(error) => return keep_state_error(error),
    };
    let file_name = cineo_media::read_picture(&state.layout.home, &job_id).and_then(|data| {
        let name = keep_file_name(&state, &owner_scope, &job_id, body.file_name.as_deref())?;
        let (_, _, output) = project_for_scope(&state, &owner_scope)?;
        let path = Path::new(&output).join(&name);
        if write_output(&path, &data) {
            Some(name)
        } else {
            None
        }
    });
    let mut answer = json!({
        "schema": "studio.image-producer-operation/1",
        "kind": "image_producer_keep_result",
        "owner_scope": owner_scope,
        "context_id": kept.get("context_id").cloned().unwrap_or(Value::Null),
        "work_id": kept.get("work_id").cloned().unwrap_or(Value::Null),
        "revision_id": kept.get("revision_id").cloned().unwrap_or(Value::Null),
        "name": kept.get("name").cloned().unwrap_or(Value::Null),
        "render_spec": image_state::job_render_spec(&job),
        "file_name": file_name
    });
    if let Some(shot_id) = shot_of_job(&state.layout.home, &job_id) {
        answer["shot_id"] = Value::String(shot_id);
    }
    Json(answer).into_response()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageOpeningFrameBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    kind: Option<String>,
    owner_scope: Option<String>,
    image_producer_job_id: Option<String>,
}

const OPENING_SUFFIX: [(&str, &str); 3] = [
    ("image/png", ".png"),
    ("image/jpeg", ".jpg"),
    ("image/webp", ".webp"),
];

fn sha256(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn regular_file_hash(path: &Path) -> Result<Option<String>, ()> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {
        return Err(());
    }
    let data = std::fs::read(path).map_err(|_| ())?;
    Ok(Some(sha256(&data)))
}

fn stage_bytes(home: &Path, data: &[u8], sha: &str, mime_type: &str) -> Result<PathBuf, String> {
    if sha.len() != 64
        || !sha
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err("The picture has no usable fingerprint.".to_string());
    }
    if sha256(data) != sha {
        return Err("The picture does not match its published fingerprint.".to_string());
    }
    let Some((_, suffix)) = OPENING_SUFFIX.iter().find(|(mime, _)| *mime == mime_type) else {
        return Err("Only PNG, JPEG or WebP pictures can open a clip.".to_string());
    };
    let folder = image_state::prepared_root(home).join("opening-frames");
    std::fs::create_dir_all(&folder)
        .map_err(|_| "The picture could not be staged as it was published.".to_string())?;
    let final_path = folder.join(format!("{sha}{suffix}"));
    match regular_file_hash(&final_path) {
        Ok(Some(existing)) if existing == sha => return Ok(final_path),
        Ok(Some(_)) => return Err("A different file already uses this picture's name.".to_string()),
        Ok(None) => {}
        Err(()) => {
            return Err(
                "The staged name is taken by something that is not a picture file.".to_string(),
            )
        }
    }
    let temporary = folder.join(format!(
        ".stage-{}-{}{}",
        std::process::id(),
        &sha[..8],
        suffix
    ));
    std::fs::write(&temporary, data)
        .map_err(|_| "The picture could not be staged as it was published.".to_string())?;
    let _ = std::fs::hard_link(&temporary, &final_path);
    let _ = std::fs::remove_file(&temporary);
    match regular_file_hash(&final_path) {
        Ok(Some(existing)) if existing == sha => Ok(final_path),
        _ => Err("The staged picture did not verify.".to_string()),
    }
}

pub async fn stage_opening_frame(
    State(state): State<Arc<AppState>>,
    Json(body): Json<StageOpeningFrameBody>,
) -> Response {
    if body.schema.as_deref() != Some("studio.image-producer-operation/1")
        || body.kind.as_deref() != Some("image_producer_stage_opening_frame")
        || !body
            .owner_scope
            .as_deref()
            .is_some_and(crate::valid_owner_scope)
        || !body
            .image_producer_job_id
            .as_deref()
            .is_some_and(valid_job_id)
    {
        return invalid_project();
    }
    let owner_scope = body.owner_scope.unwrap_or_default();
    let job_id = body.image_producer_job_id.unwrap_or_default();
    let job = match job_or_unknown(&state, &owner_scope, &job_id) {
        Ok(job) => job,
        Err(response) => return response,
    };
    if job.get("state").and_then(Value::as_str) != Some("published") {
        return image_error("picture_not_ready", "The picture is not ready yet");
    }
    let Some(picture) = cineo_media::picture(&state.layout.home, &job_id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": {"code": "job_unknown", "message": "Generation job is unknown"}})),
        )
            .into_response();
    };
    let Some(data) = std::fs::read(&picture.path).ok() else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": {"code": "job_unknown", "message": "Generation job is unknown"}})),
        )
            .into_response();
    };
    let artifact_sha = job
        .pointer("/artifact/artifact_sha256")
        .and_then(Value::as_str)
        .unwrap_or(&picture.sha256)
        .to_string();
    let mime = job
        .pointer("/artifact/mime_type")
        .and_then(Value::as_str)
        .unwrap_or(&picture.mime_type)
        .to_string();
    let staged = match stage_bytes(&state.layout.home, &data, &artifact_sha, &mime) {
        Ok(path) => path,
        Err(message) => return image_error("opening_frame_unavailable", &message),
    };
    Json(json!({
        "schema": "studio.image-producer-operation/1",
        "kind": "image_producer_opening_frame_result",
        "owner_scope": owner_scope,
        "image_producer_job_id": job_id,
        "path": staged.to_string_lossy(),
        "sha256": artifact_sha,
        "width": picture.width,
        "height": picture.height
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    kind: Option<String>,
    owner_scope: Option<String>,
    image_producer_job_id: Option<String>,
}

pub async fn cancel(State(state): State<Arc<AppState>>, Json(body): Json<CancelBody>) -> Response {
    if body.schema.as_deref() != Some("studio.image-producer-operation/1")
        || body.kind.as_deref() != Some("image_producer_cancel")
        || !body
            .owner_scope
            .as_deref()
            .is_some_and(crate::valid_owner_scope)
        || !body
            .image_producer_job_id
            .as_deref()
            .is_some_and(valid_job_id)
    {
        return invalid_project();
    }
    let owner_scope = body.owner_scope.unwrap_or_default();
    let job_id = body.image_producer_job_id.unwrap_or_default();
    let job = match job_or_unknown(&state, &owner_scope, &job_id) {
        Ok(job) => job,
        Err(response) => return response,
    };
    let mut job = job;
    let state_now = job
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if !TERMINAL_STATES.contains(&state_now.as_str()) {
        let prompt_id = job
            .pointer("/provider/prompt_id")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(ToString::to_string);
        // A non-terminal run whose ComfyUI does not answer keeps its state.
        let can_cancel = prompt_id.is_none() || engine_reachable(&state).await;
        if can_cancel {
            if let Some(prompt_id) = prompt_id.as_deref() {
                let origin = state
                    .config
                    .comfy_url()
                    .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
                if let Ok(client) = cineo_generation::ComfyClient::new(&origin) {
                    let _ = client.cancel(prompt_id).await;
                }
            }
            if let Some(updated) = cineo_media::set_job_state(
                &state.layout.home,
                &job_id,
                "cancelled",
                Some("cancelled"),
            ) {
                job = updated;
            }
        }
    }
    let state_now = job.get("state").and_then(Value::as_str).unwrap_or("");
    let mut answer = json!({
        "schema": "studio.image-producer-operation/1",
        "kind": "image_producer_cancel_result",
        "owner_scope": owner_scope,
        "image_producer_job_id": job_id,
        "state": state_now
    });
    for optional in ["failure_reason", "quarantine_reason"] {
        if let Some(value) = job.get(optional) {
            answer[optional] = value.clone();
        }
    }
    Json(answer).into_response()
}

#[derive(Debug, Deserialize)]
pub struct StepsQuery {
    #[serde(default)]
    job: Option<String>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    step: Option<String>,
}

fn step_store_meta(home: &Path, job_id: &str) -> Option<Value> {
    let path = image_state::step_history_root(home)
        .join(job_id)
        .join("steps.json");
    let text = std::fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    if value.get("schema").and_then(Value::as_str) != Some("studio.image-step-history/1")
        || !value.get("frames").is_some_and(Value::is_array)
    {
        return None;
    }
    Some(value)
}

pub async fn steps(
    State(state): State<Arc<AppState>>,
    Query(query): Query<StepsQuery>,
) -> Response {
    let job_id = query.job.unwrap_or_default();
    let scope = query
        .scope
        .unwrap_or_else(|| image_state::SCRATCH_OWNER.to_string());
    let step_raw = query.step;
    let valid_step = step_raw.as_deref().is_none_or(|value| {
        !value.is_empty() && value.len() <= 4 && value.bytes().all(|byte| byte.is_ascii_digit())
    });
    if !valid_job_id(&job_id) || !crate::valid_owner_scope(&scope) || !valid_step {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": {"code": "invalid_steps_request", "message": "Step history request is invalid"}})),
        )
            .into_response();
    }
    let job = match job_or_unknown(&state, &scope, &job_id) {
        Ok(job) => job,
        Err(response) => return response,
    };
    let _ = job;
    let meta = step_store_meta(&state.layout.home, &job_id);
    let (source, meta) = match meta {
        Some(meta) => ("stored", meta),
        None => ("none", json!({})),
    };
    let frames: Vec<Value> = meta
        .get("frames")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|frame| frame.is_object())
        .map(|frame| {
            json!({
                "step": frame.get("step").cloned().unwrap_or(Value::Null),
                "mime": frame.get("mime").cloned().unwrap_or(Value::Null),
                "sigma": frame.get("sigma").cloned().unwrap_or(Value::Null),
                "delta": frame.get("delta").cloned().unwrap_or(Value::Null),
                "step_ms": frame.get("step_ms").cloned().unwrap_or(Value::Null),
                "bytes": frame.get("bytes").cloned().unwrap_or(Value::Null)
            })
        })
        .collect();
    let mut body = json!({
        "schema": "studio.image-step-history/1",
        "image_producer_job_id": job_id,
        "owner_scope": scope,
        "source": source,
        "total": meta.get("total").cloned().unwrap_or(Value::Null),
        "w": meta.get("w").cloned().unwrap_or(Value::Null),
        "h": meta.get("h").cloned().unwrap_or(Value::Null),
        "sigmas": meta.get("sigmas").cloned().unwrap_or_else(|| json!([])),
        "deltas": meta.get("deltas").cloned().unwrap_or_else(|| json!([])),
        "step_times": meta.get("step_times").cloned().unwrap_or_else(|| json!([])),
        "frames": frames
    });
    if let Some(step_raw) = step_raw {
        let step: u64 = step_raw.parse().unwrap_or(0);
        let frame = meta
            .get("frames")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|frame| frame.get("step").and_then(Value::as_u64) == Some(step))
            .cloned();
        let Some(frame) = frame else {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error": {"code": "step_unknown", "message": "This step has no stored frame"}})),
            )
                .into_response();
        };
        let Some(file) = frame.get("file").and_then(Value::as_str).filter(|file| {
            file.len() >= 6
                && file.starts_with('s')
                && file.as_bytes()[1..5]
                    .iter()
                    .all(|byte| byte.is_ascii_digit())
                && matches!(
                    file.rsplit_once('.').map(|(_, extension)| extension),
                    Some("png" | "jpg" | "jpeg" | "webp")
                )
                && !file.contains(['/', '\\'])
        }) else {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error": {"code": "step_unknown", "message": "This step has no stored frame"}})),
            )
                .into_response();
        };
        let path = image_state::step_history_root(&state.layout.home)
            .join(&job_id)
            .join(file);
        let Ok(data) = std::fs::read(path) else {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error": {"code": "step_unknown", "message": "This step has no stored frame"}})),
            )
                .into_response();
        };
        body["frame"] = json!({
            "step": step,
            "mime": frame.get("mime").cloned().unwrap_or(Value::Null),
            "image_b64": base64::engine::general_purpose::STANDARD.encode(data)
        });
    }
    let mut response = Json(body).into_response();
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

fn target_unavailable(target_id: &str) -> Response {
    let message = if target_id == "krea2-turbo-t2i-create" {
        format!("{target_id} is the Krea 2 render-spec target: continuo_image_submit takes it with a render_spec (continuo_models_catalog Krea 2 rows, submit.render_spec)")
    } else {
        format!(
            "{target_id} is not a registered Image target (registered: {})",
            image_workflows::registered()
        )
    };
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({"error": {"code": "target_unavailable", "message": message}})),
    )
        .into_response()
}

fn refusal(error: Refusal) -> Response {
    (StatusCode::UNPROCESSABLE_ENTITY, Json(error.body())).into_response()
}

fn lora_error(error: Refusal) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({"error": {"code": error.code, "message": error.message}})),
    )
        .into_response()
}

#[derive(Debug, Clone, Deserialize)]
pub struct WorkflowReferenceBody {
    image_producer_job_id: String,
    role: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowHealthBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    target_id: Option<String>,
    prompt: Option<String>,
    #[serde(default)]
    controls: Option<Map<String, Value>>,
    #[serde(default)]
    references: Option<Vec<WorkflowReferenceBody>>,
    #[serde(default)]
    loras: Option<Value>,
}

fn engine_label(state: &AppState) -> (String, String) {
    let origin = state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
    let label = reqwest::Url::parse(origin.trim())
        .ok()
        .and_then(|url| {
            let host = url.host_str()?.to_string();
            Some(match url.port() {
                Some(port) => format!("{host}:{port}"),
                None => host,
            })
        })
        .unwrap_or_else(|| origin.clone());
    (origin, label)
}

async fn engine_reachable(state: &AppState) -> bool {
    let (origin, _) = engine_label(state);
    let Ok(client) = cineo_generation::ComfyClient::new(&origin) else {
        return false;
    };
    client.object_info("KSampler").await.is_ok()
}

fn engine_unreachable(state: &AppState) -> Response {
    let (_, label) = engine_label(state);
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({
            "error": {
                "code": "comfyui_unreachable",
                "message": format!("No ComfyUI answers at {label}")
            }
        })),
    )
        .into_response()
}

pub async fn workflow_health(
    State(state): State<Arc<AppState>>,
    Json(body): Json<WorkflowHealthBody>,
) -> Response {
    if body.schema.as_deref() != Some(image_workflows::REQUEST_SCHEMA) {
        return invalid_project();
    }
    let Some(target_id) = body.target_id.filter(|value| valid_target_id(value)) else {
        return invalid_project();
    };
    let Some(prompt) = body.prompt else {
        return invalid_project();
    };
    if prompt.is_empty() || prompt.chars().count() > 16_384 {
        return invalid_project();
    }
    let Some(references) = body.references else {
        return invalid_project();
    };
    if references.len() > 16
        || references.iter().any(|reference| {
            !valid_job_id(&reference.image_producer_job_id)
                || reference.role.is_empty()
                || reference.role.chars().count() > 64
        })
    {
        return invalid_project();
    }
    if !image_workflows::target_exists(&target_id) {
        return target_unavailable(&target_id);
    }
    let Some(controls) = body.controls else {
        return invalid_project();
    };
    let controls = image_workflows::canonical_controls(&target_id, &controls);
    if let Err(error) = image_workflows::effective_controls(&target_id, &controls) {
        return refusal(error);
    }
    if let Err(error) = image_workflows::validate_prompt(&prompt) {
        return refusal(error);
    }
    let loras = match image_workflows::normalize_loras(body.loras.as_ref()) {
        Ok(loras) => loras,
        Err(error) => return lora_error(error),
    };
    if let Err(error) = image_workflows::admit_loras(&target_id, &loras) {
        return lora_error(error);
    }
    if !loras.is_empty() && !engine_reachable(&state).await {
        return engine_unreachable(&state);
    }
    if !engine_reachable(&state).await {
        let (_, label) = engine_label(&state);
        return Json(json!({
            "schema": "studio.image-target-readiness/1",
            "target_id": target_id,
            "provider_id": image_workflows::PROVIDER_ID,
            "state": "unreachable",
            "ready": false,
            "reason": format!("No ComfyUI answers at {label}"),
            "missing_classes": [],
            "missing_files": [],
            "schema_mismatches": [],
            "schema_problems": [],
            "inference_tested": false,
            "engine": {"reachable": false, "address": label, "version": null}
        }))
        .into_response();
    }
    let (_, label) = engine_label(&state);
    Json(json!({
        "schema": "studio.image-target-readiness/1",
        "target_id": target_id,
        "provider_id": image_workflows::PROVIDER_ID,
        "state": "ready_static",
        "ready": true,
        "reason": "Ready on the image engine",
        "missing_classes": [],
        "missing_files": [],
        "schema_mismatches": [],
        "schema_problems": [],
        "inference_tested": false,
        "engine": {"reachable": true, "address": label, "version": null}
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowSubmitBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    owner_scope: Option<String>,
    operation_id: Option<String>,
    target_id: Option<String>,
    prompt: Option<String>,
    #[serde(default)]
    controls: Option<Map<String, Value>>,
    #[serde(default)]
    references: Option<Vec<WorkflowReferenceBody>>,
    #[serde(default)]
    batch: Option<u64>,
    #[serde(default)]
    loras: Option<Value>,
    #[serde(default)]
    shot_id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    bridge_action_id: Option<String>,
}

pub async fn workflow_submit(
    State(state): State<Arc<AppState>>,
    Json(body): Json<WorkflowSubmitBody>,
) -> Response {
    if body.schema.as_deref() != Some(image_workflows::REQUEST_SCHEMA)
        || !body
            .owner_scope
            .as_deref()
            .is_some_and(crate::valid_owner_scope)
        || !body.operation_id.as_deref().is_some_and(valid_operation_id)
        || body.batch.is_some_and(|batch| !(1..=8).contains(&batch))
        || body
            .shot_id
            .as_deref()
            .is_some_and(|shot| !valid_shot_id(shot))
        || body
            .title
            .as_deref()
            .is_some_and(|title| title.is_empty() || title.chars().count() > 2000)
        || body.bridge_action_id.as_deref().is_some_and(|action| {
            action.len() != 36
                || !action.starts_with("act_")
                || !action[4..]
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
    {
        return invalid_project();
    }
    let Some(target_id) = body
        .target_id
        .clone()
        .filter(|value| valid_target_id(value))
    else {
        return invalid_project();
    };
    let Some(prompt) = body.prompt.clone() else {
        return invalid_project();
    };
    let Some(references) = body.references.clone() else {
        return invalid_project();
    };
    if prompt.is_empty() || prompt.chars().count() > 16_384 || references.len() > 16 {
        return invalid_project();
    }
    if references.iter().any(|reference| {
        !valid_job_id(&reference.image_producer_job_id)
            || reference.role.is_empty()
            || reference.role.chars().count() > 64
    }) {
        return invalid_project();
    }
    if !image_workflows::target_exists(&target_id) {
        return target_unavailable(&target_id);
    }
    let Some(controls) = body.controls.clone() else {
        return invalid_project();
    };
    let controls = image_workflows::canonical_controls(&target_id, &controls);
    if let Err(error) = image_workflows::effective_controls(&target_id, &controls) {
        return refusal(error);
    }
    if let Err(error) = image_workflows::validate_prompt(&prompt) {
        return refusal(error);
    }
    for reference in &references {
        let Some(job) = cineo_media::job(&state.layout.home, &reference.image_producer_job_id)
        else {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error": {"code": "picture_unknown", "message": "The reference picture is unknown"}})),
            )
                .into_response();
        };
        if cineo_media::job_owner(&state.layout.home, &job).as_deref()
            != body.owner_scope.as_deref()
        {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error": {"code": "picture_unknown", "message": "The reference picture is unknown"}})),
            )
                .into_response();
        }
        if job.get("state").and_then(Value::as_str) != Some("published") {
            return (
                StatusCode::CONFLICT,
                Json(json!({"error": {"code": "picture_not_ready", "message": "The reference picture is not ready"}})),
            )
                .into_response();
        }
    }
    let loras = match image_workflows::normalize_loras(body.loras.as_ref()) {
        Ok(loras) => loras,
        Err(error) => return lora_error(error),
    };
    if let Err(error) = image_workflows::admit_loras(&target_id, &loras) {
        return lora_error(error);
    }
    let (batch_min, batch_max) = image_workflows::batch_bounds(&target_id);
    let batch = body.batch.unwrap_or(1);
    if batch < batch_min || batch > batch_max {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": {"code": "invalid_batch", "message": format!("Batch is {batch_min} to {batch_max} pictures")}})),
        )
            .into_response();
    }
    let owner_scope = body.owner_scope.clone().unwrap_or_default();
    let operation_id = body.operation_id.clone().unwrap_or_default();
    if owner_scope != image_state::SCRATCH_OWNER {
        if let Err(error) = crate::scope_directory(&state, &owner_scope) {
            return (
                StatusCode::CONFLICT,
                Json(json!({"error": {"code": error.code, "message": error.message}})),
            )
                .into_response();
        }
    }
    if !loras.is_empty() && !engine_reachable(&state).await {
        return engine_unreachable(&state);
    }
    if image_state::ensure_working_context(&state.layout.home, &owner_scope, &operation_id).is_err()
    {
        return image_error("image_state_unavailable", "Image state is unavailable");
    }
    if !engine_reachable(&state).await {
        return engine_unreachable(&state);
    }
    // The pinned graph compiler and adapter uploads are not part of this
    // slice; do not record a job the engine has not accepted.
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({
            "error": {
                "code": "image_workflow_unavailable",
                "message": "The pinned Image workflow compiler is not available in this build"
            }
        })),
    )
        .into_response()
}
