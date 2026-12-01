//! `/api/suite/bridge/*`: the frame's file-backed bridge routes.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Map, Value};

use crate::AppState;

fn refusal() -> Response {
    Json(json!({
        "ok": false,
        "reason_code": "invalid_suite_bridge_request",
        "message": "Suite bridge request is invalid."
    }))
    .into_response()
}

pub fn invalid_body() -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({
            "ok": false,
            "reason_code": "invalid_suite_bridge_request",
            "message": "Suite bridge request is invalid."
        })),
    )
        .into_response()
}

fn fields<'a>(value: &'a Value, expected: &[&str]) -> Option<&'a Map<String, Value>> {
    let object = value.as_object()?;
    if object.len() != expected.len() || expected.iter().any(|key| !object.contains_key(*key)) {
        return None;
    }
    Some(object)
}

pub async fn state(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let Some(body) = fields(&body, &["window_id", "state"]) else {
        return invalid_body();
    };
    let Some(window) = body["window_id"].as_str() else {
        return invalid_body();
    };
    if !body["state"].is_object() {
        return invalid_body();
    }
    let store = cineo_bridge::suite::SuiteStore::open(&state.layout.home);
    match store.write_snapshot(&Value::String(window.to_string()), &body["state"]) {
        Ok(record) => Json(json!({
            "ok": true,
            "schema": cineo_bridge::suite::STATE_SCHEMA,
            "window_id": record["window_id"],
            "revision": record["revision"]
        }))
        .into_response(),
        Err(_) => refusal(),
    }
}

pub async fn actions(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let Some(body) = fields(&body, &["window_id"]) else {
        return invalid_body();
    };
    let Some(window) = body["window_id"].as_str() else {
        return invalid_body();
    };
    let store = cineo_bridge::suite::SuiteStore::open(&state.layout.home);
    match store.pending(&Value::String(window.to_string())) {
        Ok(actions) => Json(json!({"ok": true, "actions": actions})).into_response(),
        Err(_) => refusal(),
    }
}

pub async fn ack(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let Some(body) = fields(&body, &["window_id", "action_id", "ack"]) else {
        return invalid_body();
    };
    let (Some(window), Some(action)) = (body["window_id"].as_str(), body["action_id"].as_str())
    else {
        return invalid_body();
    };
    if !body["ack"].is_object() {
        return invalid_body();
    }
    let store = cineo_bridge::suite::SuiteStore::open(&state.layout.home);
    match store.ack(
        &Value::String(window.to_string()),
        &Value::String(action.to_string()),
        &body["ack"],
    ) {
        Ok(record) => Json(json!({
            "ok": true,
            "schema": cineo_bridge::suite::ACK_SCHEMA,
            "action_id": record["action_id"]
        }))
        .into_response(),
        Err(_) => refusal(),
    }
}
