//! Shared picture resolution for the image job routes (`upscale`, `compose`,
//! `geometry-job`, `export`): the same source envelope, owner check and
//! published-artifact read the Python `_edit_source_job_id` / `_edit_owned_job`
//! pair performs for an owned producer job or a kept revision.

use std::path::Path;

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ImageEditSource {
    #[serde(default)]
    pub image_producer_job_id: Option<String>,
    #[serde(default)]
    pub revision_id: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
}

pub struct SourceJob {
    /// Read by the export answer; the upscale and compose slices only need the artifact.
    #[allow(dead_code)]
    pub job_id: String,
    /// Read by the export recipe; the upscale and compose slices only need the artifact.
    #[allow(dead_code)]
    pub job: Value,
    pub artifact: Value,
}

#[derive(Debug)]
pub enum SourceFailure {
    Unknown,
    NotReady,
    Changed,
    Unavailable,
}

pub fn valid_job_id(value: &str) -> bool {
    value.len() == 39
        && value.starts_with("imgjob_")
        && value[7..]
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn valid_revision_id(value: &str) -> bool {
    value.len() == 39
        && value.starts_with("imgrev_")
        && value[7..]
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn valid_operation_id(value: &str) -> bool {
    value.len() == 38
        && value.starts_with("imgop_")
        && value[6..]
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// `json.dumps(..., sort_keys=True, separators=(",", ":"))`.
pub fn canonical(value: &Value) -> String {
    match value {
        Value::Object(object) => {
            let mut keys: Vec<&String> = object.keys().collect();
            keys.sort();
            let rows: Vec<String> = keys
                .into_iter()
                .map(|key| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(key).unwrap_or_else(|_| "\"\"".to_string()),
                        canonical(&object[key])
                    )
                })
                .collect();
            format!("{{{}}}", rows.join(","))
        }
        Value::Array(rows) => format!(
            "[{}]",
            rows.iter().map(canonical).collect::<Vec<_>>().join(",")
        ),
        other => serde_json::to_string(other).unwrap_or_else(|_| "null".to_string()),
    }
}

pub fn failure(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": message}})),
    )
        .into_response()
}

pub fn picture_unknown() -> Response {
    failure(
        StatusCode::NOT_FOUND,
        "picture_unknown",
        "The picture is unknown",
    )
}

pub fn picture_not_ready() -> Response {
    failure(
        StatusCode::CONFLICT,
        "picture_not_ready",
        "The picture is not ready yet",
    )
}

pub fn source_changed() -> Response {
    failure(
        StatusCode::CONFLICT,
        "source_changed",
        "The picture changed since it was selected",
    )
}

fn revision_job_id(home: &Path, owner_scope: &str, revision_id: &str) -> Option<String> {
    for context in crate::image_state::contexts(home, owner_scope).ok()? {
        for work in context
            .pointer("/state/works")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            for revision in work
                .get("saved_revisions")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if revision.get("revision_id").and_then(Value::as_str) != Some(revision_id) {
                    continue;
                }
                let selected = revision.get("selected_artifact").and_then(Value::as_str);
                let generated = revision
                    .pointer("/content/alternatives")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .find(|item| {
                        item.get("origin").and_then(Value::as_str) == Some("generated")
                            && item.get("material_id").and_then(Value::as_str) == selected
                    });
                if let Some(job_id) = generated
                    .and_then(|item| item.get("producer_job_id"))
                    .and_then(Value::as_str)
                {
                    return Some(job_id.to_string());
                }
            }
        }
    }
    None
}

/// Resolve the source picture of an edit-family request. Direct job ids and
/// kept revisions both land on a producer job of `owner_scope`; the artifact
/// carries the published bytes' sha256 and size.
pub fn resolve(
    home: &Path,
    owner_scope: &str,
    source: &ImageEditSource,
) -> Result<SourceJob, SourceFailure> {
    let job_id = match source.image_producer_job_id.as_deref() {
        Some(job_id) if valid_job_id(job_id) => job_id.to_string(),
        Some(_) => return Err(SourceFailure::Unknown),
        None => {
            let Some(revision_id) = source.revision_id.as_deref() else {
                return Err(SourceFailure::Unknown);
            };
            if !valid_revision_id(revision_id) {
                return Err(SourceFailure::Unknown);
            }
            revision_job_id(home, owner_scope, revision_id).ok_or(SourceFailure::Unknown)?
        }
    };
    let Some(job) = cineo_media::job(home, &job_id) else {
        return Err(SourceFailure::Unknown);
    };
    if cineo_media::job_owner(home, &job).as_deref() != Some(owner_scope) {
        return Err(SourceFailure::Unknown);
    }
    if job.get("state").and_then(Value::as_str) != Some("published") {
        return Err(SourceFailure::NotReady);
    }
    let Some(artifact) = job
        .get("artifact")
        .filter(|value| value.is_object())
        .cloned()
    else {
        return Err(SourceFailure::Unavailable);
    };
    let Some(artifact_sha) = artifact.get("artifact_sha256").and_then(Value::as_str) else {
        return Err(SourceFailure::Unavailable);
    };
    if source
        .sha256
        .as_deref()
        .is_some_and(|sha| sha != artifact_sha)
    {
        return Err(SourceFailure::Changed);
    }
    let Some(_picture) = cineo_media::picture(home, &job_id) else {
        return Err(SourceFailure::Unavailable);
    };
    Ok(SourceJob {
        job_id,
        job,
        artifact,
    })
}

pub fn source_response(error: SourceFailure) -> Response {
    match error {
        SourceFailure::Unknown => picture_unknown(),
        SourceFailure::NotReady => picture_not_ready(),
        SourceFailure::Changed => source_changed(),
        SourceFailure::Unavailable => failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "image_state_unavailable",
            "Image state is unavailable",
        ),
    }
}
