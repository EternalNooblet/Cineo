#![allow(clippy::result_large_err)]

//! `/api/image/preview` and `/api/image/preview/live`: the read-only live
//! preview of one owner-checked Image producer job.
//!
//! The Python plugin answers from an in-memory websocket preview hub and the
//! job ledger; this build has no websocket reader yet. The ledger half is
//! ported exactly (state mapping, ownership, job-key lookup, ETag/`since`
//! polling), and the hub half answers honestly as unavailable: no network
//! call, no frame, deterministic engine-down.

use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use crate::image_state;
use crate::AppState;

const JOB_UNKNOWN: &str = "job_unknown";
const JOB_UNKNOWN_MESSAGE: &str = "Generation job is unknown";

fn json_error(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": message}})),
    )
        .into_response()
}

fn unknown_job() -> Response {
    json_error(StatusCode::NOT_FOUND, JOB_UNKNOWN, JOB_UNKNOWN_MESSAGE)
}

fn invalid_preview() -> Response {
    json_error(
        StatusCode::UNPROCESSABLE_ENTITY,
        "invalid_project",
        "Project request is invalid",
    )
}

fn valid_job_id(value: &str) -> bool {
    value.len() == 39
        && value.starts_with("imgjob_")
        && value[7..]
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

/// The ledger state a job row reports in the two preview routes.
fn preview_state(ledger_state: &str) -> (&'static str, bool) {
    match ledger_state {
        "accepted" | "submitting" | "queued" => ("queued", ledger_state == "queued"),
        "ready" | "ingested" | "published" => ("done", false),
        "failed" | "quarantined" => ("error", false),
        "cancelled" => ("interrupted", false),
        _ => ("queued", false),
    }
}

/// One owner-checked ledger row, exactly like the Python route: the job is
/// looked up by key, then its own context must belong to the requested scope.
fn owned_job(state: &AppState, owner_scope: &str, job_id: &str) -> Result<Value, Response> {
    let job = crate::image_producer::job_or_unknown(state, owner_scope, job_id)?;
    let context_id = job
        .pointer("/request_snapshot/context_basis/context_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !valid_context_id(context_id)
        || image_state::require_owned(&state.layout.home, context_id, owner_scope).is_err()
    {
        return Err(unknown_job());
    }
    Ok(job)
}

fn string_field<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body.get(key).and_then(Value::as_str)
}

/// `POST /api/image/preview`: `{state, step, steps, data_url, updated_at}`.
pub async fn preview(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return invalid_preview();
    };
    let Some(object) = body.as_object() else {
        return invalid_preview();
    };
    if object.len() != 4
        || !object.contains_key("schema")
        || !object.contains_key("kind")
        || !object.contains_key("owner_scope")
        || !object.contains_key("image_producer_job_id")
    {
        return invalid_preview();
    }
    let schema = string_field(&body, "schema");
    let kind = string_field(&body, "kind");
    let owner_scope = string_field(&body, "owner_scope");
    let job_id = string_field(&body, "image_producer_job_id");
    if schema != Some("studio.image-producer-operation/1")
        || kind != Some("image_producer_preview")
        || !owner_scope.is_some_and(crate::valid_owner_scope)
        || !job_id.is_some_and(valid_job_id)
    {
        return invalid_preview();
    }
    let owner_scope = owner_scope.unwrap_or_default();
    let job_id = job_id.unwrap_or_default();
    let job = match owned_job(&state, owner_scope, job_id) {
        Ok(job) => job,
        Err(response) => return response,
    };
    let ledger_state = job.get("state").and_then(Value::as_str).unwrap_or("");
    let (state_name, _live) = preview_state(ledger_state);
    // No websocket hub in this build: there is never a frame or a step.
    let state_name = if matches!(state_name, "done" | "error" | "interrupted") {
        state_name
    } else {
        "queued"
    };
    Json(json!({
        "schema": "studio.image-producer-operation/1",
        "kind": "image_producer_preview_result",
        "owner_scope": owner_scope,
        "image_producer_job_id": job_id,
        "state": state_name,
        "step": null,
        "steps": null,
        "data_url": null,
        "updated_at": null
    }))
    .into_response()
}

fn state_revision_code(state: &str) -> u64 {
    match state {
        "queued" => 1,
        "running" => 2,
        "no_preview" => 3,
        "connecting" => 4,
        "done" => 5,
        "error" => 6,
        "interrupted" => 7,
        "unavailable" => 8,
        _ => 0,
    }
}

fn with_no_store(mut response: Response) -> Response {
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

/// `GET /api/image/preview/live?job=imgjob_…&scope=film_owner:…[&since=<rev>]`.
pub async fn live(
    State(state): State<Arc<AppState>>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let job_id = query.get("job").cloned().unwrap_or_default();
    let scope = query
        .get("scope")
        .cloned()
        .unwrap_or_else(|| image_state::SCRATCH_OWNER.to_string());
    let since = query.get("since").cloned();
    let valid_since = since.as_deref().is_none_or(|value| {
        !value.is_empty() && value.len() <= 12 && value.bytes().all(|byte| byte.is_ascii_digit())
    });
    if !valid_job_id(&job_id) || !crate::valid_owner_scope(&scope) || !valid_since {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_preview_request",
            "Preview request is invalid",
        );
    }
    let job = match owned_job(&state, &scope, &job_id) {
        Ok(job) => job,
        Err(response) => return response,
    };
    let ledger_state = job.get("state").and_then(Value::as_str).unwrap_or("");
    let (state_name, _) = preview_state(ledger_state);
    // The hub is absent, so the pane learns "unavailable" rather than a lie.
    let preview = "unavailable";
    let rev = state_revision_code(state_name);
    let etag = format!("W/\"{}-{rev}\"", &job_id[7..15]);
    let head = json!({
        "schema": "studio.image-preview-live/1",
        "image_producer_job_id": job_id,
        "owner_scope": scope,
        "state": state_name,
        "preview": preview,
        "rev": rev
    });
    let matches_since = since
        .as_deref()
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|value| value == rev);
    let matches_etag = headers
        .get(axum::http::header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        == Some(etag.as_str());
    if matches_since || matches_etag {
        let mut body = head;
        body["unchanged"] = Value::Bool(true);
        let mut response = Json(body).into_response();
        response.headers_mut().insert(
            axum::http::header::ETAG,
            axum::http::HeaderValue::from_str(&etag)
                .unwrap_or_else(|_| axum::http::HeaderValue::from_static("W/\"0\"")),
        );
        return with_no_store(response);
    }
    let mut body = head;
    body["unchanged"] = Value::Bool(false);
    for key in [
        "step",
        "total",
        "w",
        "h",
        "sigma",
        "delta",
        "step_ms",
        "avg_step_ms",
        "eta_ms",
        "source",
    ] {
        body[key] = Value::Null;
    }
    body["sigmas"] = json!([]);
    body["deltas"] = json!([]);
    body["step_times"] = json!([]);
    body["image_b64"] = Value::Null;
    body["mime"] = Value::Null;
    let mut response = Json(body).into_response();
    response.headers_mut().insert(
        axum::http::header::ETAG,
        axum::http::HeaderValue::from_str(&etag)
            .unwrap_or_else(|_| axum::http::HeaderValue::from_static("W/\"0\"")),
    );
    with_no_store(response)
}
