//! `/api/projects/film-image/*`: session-only Image-to-Film new-reference
//! preview, prepare, execute and status, ported from
//! `core/dashboard/routes/projects/film_image_1.py`,
//! `core/dashboard/routes/image/producer_1.py` (inspect) and
//! `core/dashboard/studio_core/image_core/{preview_authority,film_adoption,
//! film_binding_store,image_store,receipt_key_enrollment}.py`.
//!
//! The accepted stores keep their exact on-disk shape:
//! `<project>/state/image-bindings/r<20 digits>-append-<imgop>.json` (compact,
//! sorted JSON) and the profile's `image-contexts/<imgctx>/state/*.json`.
//! Preview and prepare are process-only (a preview token and its bounded
//! record); only execute publishes one append-only binding revision. An
//! execute replayed after a restart is answered from the durable receipt when
//! its request matches exactly.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine as _;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::{valid_project_id, AppState};

const V2_SCHEMA: &str = "studio.image-operation/2";
const BRANCH_VERSION: &str = "new_reference/1";
const PREVIEW_KIND: &str = "film_image_preview_new_reference";
const PREVIEW_READY_KIND: &str = "film_image_preview_new_reference_ready";
const CANCEL_KIND: &str = "film_image_preview_cancel";
const CANCELLED_KIND: &str = "film_image_preview_cancelled";
const PREPARE_KIND: &str = "image_prepare_operation";
const PREPARED_KIND: &str = "image_operation_prepared";
const ADOPT_KIND: &str = "film_image_adopt_new_reference";
const RECEIPT_KIND: &str = "image_operation_receipt";
const STATUS_KIND: &str = "image_operation_status";
const STATUS_RESULT_KIND: &str = "image_operation_status_result";
const ERROR_KIND: &str = "image_operation_error";
const BINDINGS_V2_SCHEMA: &str = "studio.image-bindings/2";
const IMAGE_STATE_SCHEMA: &str = "studio.image-state/2";
const ENROLLMENT_SCHEMA: &str = "studio.receipt-key-enrollment/1";
const ENROLLMENT_DOMAIN: &[u8] = b"hermes-studio/profile-receipt-enrollment-id/v1";
const PREVIEW_TTL_SECONDS: i64 = 10 * 60;
const OPERATION_TTL_SECONDS: i64 = 24 * 60 * 60;
const SESSION: &str = "imgcaller_local";

// --- requests -----------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewTargetScope {
    scope_kind: String,
    project_id: String,
    binding_id: Option<Value>,
    film_reference_id: Option<Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AssignedTargetScope {
    scope_kind: String,
    project_id: String,
    binding_id: String,
    film_reference_id: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OperationIntent {
    branch_version: String,
    target_scope: AssignedTargetScope,
    expected_revision: u64,
    label: String,
    source_context_id: String,
    source_work_id: String,
    source_revision_id: String,
    snapshot_sha256: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilmImagePreviewBody {
    #[serde(rename = "schema")]
    schema: String,
    kind: String,
    branch_version: String,
    expected_revision: u64,
    target_scope: PreviewTargetScope,
    label: String,
    source_context_id: String,
    source_work_id: String,
    source_revision_id: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilmImageCancelBody {
    #[serde(rename = "schema")]
    schema: String,
    kind: String,
    branch_version: String,
    owner_scope: String,
    expected_revision: u64,
    target_scope: AssignedTargetScope,
    operation_intent: OperationIntent,
    preview_token: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OperationPayload {
    preview_token: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilmImagePrepareBody {
    #[serde(rename = "schema")]
    schema: String,
    kind: String,
    branch_version: String,
    owner_scope: String,
    context_id: String,
    target_kind: String,
    expected_revision: u64,
    target_scope: AssignedTargetScope,
    operation_intent: OperationIntent,
    payload: OperationPayload,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilmImageExecuteBody {
    #[serde(rename = "schema")]
    schema: String,
    kind: String,
    branch_version: String,
    owner_scope: String,
    context_id: String,
    operation_id: String,
    issued_at: String,
    expected_revision: u64,
    target_scope: AssignedTargetScope,
    operation_intent: OperationIntent,
    payload: OperationPayload,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilmImageStatusBody {
    #[serde(rename = "schema")]
    schema: String,
    kind: String,
    branch_version: String,
    owner_scope: String,
    operation_id: String,
    operation_kind: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilmImageInspectBody {
    #[serde(rename = "schema")]
    schema: String,
    kind: String,
    project_id: String,
    #[serde(default)]
    binding_id: Option<String>,
    film_reference_id: String,
}

// --- ids and timestamps -------------------------------------------------------

fn hex_token(bytes: usize) -> String {
    use rand::RngCore;
    let mut buffer = vec![0_u8; bytes];
    rand::rng().fill_bytes(&mut buffer);
    hex::encode(buffer)
}

fn valid_hex(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn valid_context(value: &str) -> bool {
    value
        .strip_prefix("imgctx_")
        .is_some_and(|body| valid_hex(body, 32))
}

fn valid_work(value: &str) -> bool {
    value
        .strip_prefix("imgwork_")
        .is_some_and(|body| valid_hex(body, 32))
}

fn valid_revision(value: &str) -> bool {
    value
        .strip_prefix("imgrev_")
        .is_some_and(|body| valid_hex(body, 32))
}

fn valid_binding(value: &str) -> bool {
    value
        .strip_prefix("imgbind_")
        .is_some_and(|body| valid_hex(body, 32))
}

fn valid_film_reference(value: &str) -> bool {
    value
        .strip_prefix("filmref_")
        .is_some_and(|body| valid_hex(body, 32))
}

fn valid_operation(value: &str) -> bool {
    value
        .strip_prefix("imgop_")
        .is_some_and(|body| valid_hex(body, 32))
}

fn valid_material(value: &str) -> bool {
    value
        .strip_prefix("imgmat_")
        .is_some_and(|body| valid_hex(body, 32))
}

fn valid_owner(value: &str) -> bool {
    value
        .strip_prefix("film_owner:")
        .is_some_and(|body| body == "scratch" || valid_project_id(body))
}

fn valid_token(value: &str) -> bool {
    value.len() == 43
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn valid_sha(value: &str) -> bool {
    valid_hex(value, 64)
}

fn valid_timestamp(value: &str) -> bool {
    value.len() == 20
        && value.as_bytes()[4] == b'-'
        && value.as_bytes()[7] == b'-'
        && value.as_bytes()[10] == b'T'
        && value.as_bytes()[13] == b':'
        && value.as_bytes()[16] == b':'
        && value.as_bytes()[19] == b'Z'
        && value.bytes().enumerate().all(|(index, byte)| {
            matches!(index, 4 | 7 | 10 | 13 | 16 | 19) || byte.is_ascii_digit()
        })
        && chrono::DateTime::parse_from_rfc3339(value).is_ok()
}

fn now_timestamp() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn epoch(value: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(value)
        .map(|value| value.timestamp())
        .unwrap_or(0)
}

fn timestamp_after(value: &str, seconds: i64) -> String {
    chrono::DateTime::parse_from_rfc3339(value)
        .map(|value| {
            (value + chrono::Duration::seconds(seconds))
                .format("%Y-%m-%dT%H:%M:%SZ")
                .to_string()
        })
        .unwrap_or_else(|_| now_timestamp())
}

fn canonical(value: &Value) -> Vec<u8> {
    cineo_chain::canonical(value)
}

fn digest(value: &Value) -> String {
    hex::encode(Sha256::digest(canonical(value)))
}

// --- error envelopes ----------------------------------------------------------

fn image_message(code: &str) -> &'static str {
    match code {
        "image_film_unavailable" => "Image and Film state is unavailable",
        "image_key_unavailable" => "Image state key is unavailable",
        "image_state_unavailable" => "Image state is unavailable",
        "image_state_not_private" => {
            "Image state files lost their private access rights (copied home folder)"
        }
        "image_context_not_owned" => "This image belongs to another project",
        "binding-target-required" => "A binding or Film reference is required",
        "binding-id-invalid" => "The Image binding identifier is invalid",
        "film-reference-id-invalid" => "The Film reference identifier is invalid",
        "binding-missing" => "The Image binding was not found",
        "caller_identity_unavailable" => "Caller identity is unavailable",
        "caller_identity_invalid" => "Caller identity is invalid",
        "project_unavailable" => "Project is unavailable",
        "project_not_found" => "Project not found",
        "project_invalid" => "Project request is invalid",
        _ => "Image state is unavailable",
    }
}

fn error_envelope(code: &str) -> Response {
    let known = matches!(
        code,
        "image_film_unavailable"
            | "image_key_unavailable"
            | "image_state_unavailable"
            | "image_state_not_private"
            | "image_context_not_owned"
            | "binding-target-required"
            | "binding-id-invalid"
            | "film-reference-id-invalid"
            | "binding-missing"
            | "caller_identity_unavailable"
            | "caller_identity_invalid"
            | "project_unavailable"
            | "project_not_found"
            | "project_invalid"
    );
    let code = if known {
        code
    } else {
        "image_state_unavailable"
    };
    Json(json!({"error": {"code": code, "message": image_message(code)}})).into_response()
}

fn operation_error(
    operation_kind: &str,
    reason: &str,
    target_scope: Option<&AssignedTargetScope>,
    project_id: &str,
    operation_id: Option<&str>,
) -> Response {
    let status = match reason {
        "image_operation_conflict" | "image_conflict" => "conflict",
        "image_operation_expired" | "image_preview_expired" => "expired",
        "image_operation_no_effect"
        | "image_preview_cancelled"
        | "image_preview_consumed"
        | "image_capacity" => "no_effect",
        "image_wrong_session"
        | "image_source_unavailable"
        | "image_authorization_denied"
        | "image_operation_not_yet_valid"
        | "image_key_unavailable"
        | "image_state_unavailable" => "failed",
        _ => "conflict",
    };
    let reason = if status == "conflict"
        && !matches!(reason, "image_operation_conflict" | "image_conflict")
    {
        "image_operation_conflict"
    } else {
        reason
    };
    let kind = if matches!(
        operation_kind,
        PREVIEW_KIND | CANCEL_KIND | PREPARE_KIND | ADOPT_KIND
    ) {
        operation_kind
    } else {
        ADOPT_KIND
    };
    let target_scope = target_scope
        .map(assigned_scope_value)
        .unwrap_or_else(|| unassigned_scope(project_id));
    Json(json!({
        "schema": V2_SCHEMA,
        "kind": ERROR_KIND,
        "branch_version": BRANCH_VERSION,
        "owner_scope": format!("film_owner:{project_id}"),
        "operation_kind": kind,
        "status": status,
        "reason_code": reason,
        "operation_id": operation_id,
        "target_scope": target_scope
    }))
    .into_response()
}

fn unassigned_scope(project_id: &str) -> Value {
    json!({
        "scope_kind": "film_binding_new_reference",
        "project_id": project_id,
        "binding_id": null,
        "film_reference_id": null
    })
}

fn assigned_scope_value(scope: &AssignedTargetScope) -> Value {
    json!({
        "scope_kind": scope.scope_kind,
        "project_id": scope.project_id,
        "binding_id": scope.binding_id,
        "film_reference_id": scope.film_reference_id
    })
}

// --- profile enrollment -------------------------------------------------------

struct Enrollment {
    id: String,
    fingerprint: String,
    key: Vec<u8>,
}

fn profile_root(home: &Path) -> PathBuf {
    home.join("plugin-data").join("film-suite")
}

fn load_enrollment(home: &Path) -> Result<Enrollment, String> {
    let key_path = profile_root(home).join("path-identity.key");
    std::fs::create_dir_all(key_path.parent().unwrap_or(home))
        .map_err(|_| "image_state_unavailable".to_string())?;
    let key = match std::fs::read(&key_path) {
        Ok(key) => key,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut key = vec![0_u8; 32];
            use rand::RngCore;
            rand::rng().fill_bytes(&mut key);
            cineo_store::atomic_write(&key_path, &key, 0o600)
                .map_err(|_| "image_state_unavailable".to_string())?;
            key
        }
        Err(_) => return Err("image_key_unavailable".to_string()),
    };
    if key.len() != 32 {
        return Err("image_key_unavailable".to_string());
    }
    let fingerprint = hex::encode(Sha256::digest(&key));
    let enrollment_path = home
        .join("hermes")
        .join(cineo_store::PLUGIN_ID)
        .join("receipt-key")
        .join("enrollment-v1.json");
    let enrollment: Value = match std::fs::read(&enrollment_path) {
        Ok(raw) => {
            serde_json::from_slice(&raw).map_err(|_| "image_state_unavailable".to_string())?
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let record = json!({
                "enrollment_id": enrollment_id(&key),
                "enrollment_revision": 1,
                "enrolled_at": now_timestamp(),
                "key_length": 32,
                "owner_scope": "profile",
                "receipt_key_fingerprint": fingerprint,
                "schema": ENROLLMENT_SCHEMA
            });
            std::fs::create_dir_all(enrollment_path.parent().unwrap_or(home))
                .map_err(|_| "image_state_unavailable".to_string())?;
            cineo_store::atomic_write(&enrollment_path, &canonical(&record), 0o600)
                .map_err(|_| "image_state_unavailable".to_string())?;
            record
        }
        Err(_) => return Err("image_state_unavailable".to_string()),
    };
    if enrollment.get("schema").and_then(Value::as_str) != Some(ENROLLMENT_SCHEMA)
        || enrollment
            .get("receipt_key_fingerprint")
            .and_then(Value::as_str)
            != Some(fingerprint.as_str())
        || enrollment.get("key_length").and_then(Value::as_u64) != Some(32)
    {
        return Err("image_state_unavailable".to_string());
    }
    let id = enrollment
        .get("enrollment_id")
        .and_then(Value::as_str)
        .filter(|id| id.starts_with("imgkey_") && valid_hex(&id[7..], 32))
        .ok_or_else(|| "image_state_unavailable".to_string())?
        .to_string();
    Ok(Enrollment {
        id,
        fingerprint,
        key,
    })
}

fn enrollment_id(key: &[u8]) -> String {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("hmac key");
    mac.update(ENROLLMENT_DOMAIN);
    format!("imgkey_{}", &hex::encode(mac.finalize().into_bytes())[..32])
}

fn hmac_hex(key: &[u8], bytes: &[u8]) -> String {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("hmac key");
    mac.update(bytes);
    hex::encode(mac.finalize().into_bytes())
}

fn operation_signature(key: &[u8], projection: &Value, issued_at: &str) -> String {
    let signed = hmac_hex(key, &canonical(projection));
    format!("imgop_{:016x}{}", epoch(issued_at), &signed[..16])
}

// --- project and stores -------------------------------------------------------

fn project_directory(state: &AppState, project_id: &str) -> Result<PathBuf, String> {
    if !valid_project_id(project_id) {
        return Err("project_not_found".to_string());
    }
    let directory = cineo_store::project::find_recent(&state.layout.home, project_id)
        .map_err(|error| error.code)?;
    cineo_store::project::read_project(&directory, Some(project_id)).map_err(|error| error.code)?;
    std::fs::canonicalize(&directory).map_err(|_| "project_unavailable".to_string())
}

fn preflight(state: &AppState, project_id: &str) -> Result<(), String> {
    project_directory(state, project_id)?;
    load_enrollment(&profile_home(state))?;
    Ok(())
}

fn binding_root(directory: &Path) -> PathBuf {
    directory.join("state").join("image-bindings")
}

fn load_film_state(
    directory: &Path,
    project_id: &str,
    enrollment: &Enrollment,
) -> Result<Option<Value>, String> {
    let root = binding_root(directory);
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Ok(None);
    };
    let mut files: Vec<(u64, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            let rest = name.strip_prefix('r')?;
            let (number, rest) = rest.split_once('-')?;
            if number.len() != 20 {
                return None;
            }
            let number: u64 = number.parse().ok()?;
            let (kind, rest) = rest.split_once('-')?;
            if !matches!(kind, "append" | "upgrade") {
                return None;
            }
            let operation = rest.strip_suffix(".json")?;
            if !valid_operation(operation) {
                return None;
            }
            Some((number, entry.path()))
        })
        .collect();
    files.sort_by_key(|(number, _)| *number);
    let Some((_, path)) = files.last() else {
        return Ok(None);
    };
    let raw = std::fs::read(path).map_err(|_| "image_state_unavailable".to_string())?;
    let state: Value =
        serde_json::from_slice(&raw).map_err(|_| "image_state_unavailable".to_string())?;
    if state.get("schema").and_then(Value::as_str) != Some(BINDINGS_V2_SCHEMA)
        || state.get("project_id").and_then(Value::as_str) != Some(project_id)
        || !state
            .get("revision")
            .and_then(Value::as_u64)
            .is_some_and(|revision| revision >= 1)
        || state
            .get("receipt_key_enrollment_id")
            .and_then(Value::as_str)
            != Some(enrollment.id.as_str())
        || state.get("receipt_key_fingerprint").and_then(Value::as_str)
            != Some(enrollment.fingerprint.as_str())
    {
        return Err("image_state_unavailable".to_string());
    }
    Ok(Some(state))
}

fn film_revision(
    directory: &Path,
    project_id: &str,
    enrollment: &Enrollment,
) -> Result<u64, String> {
    Ok(load_film_state(directory, project_id, enrollment)?
        .and_then(|state| state.get("revision").and_then(Value::as_u64))
        .unwrap_or(0))
}

struct Snapshot {
    value: Value,
    sha: String,
}

fn snapshot_identity(snapshot: &Value) -> Value {
    let mut identity = snapshot.clone();
    if let Some(materials) = identity.get_mut("materials").and_then(Value::as_array_mut) {
        for material in materials {
            if let Some(material) = material.as_object_mut() {
                material.remove("availability");
            }
        }
    }
    identity
}

// --- process session ----------------------------------------------------------

#[derive(Clone)]
struct Target {
    binding_id: String,
    film_reference_id: String,
}

#[derive(Clone)]
struct PreviewRecord {
    token: String,
    request: Value,
    response: Value,
    snapshot: Value,
    issued_at: String,
    expires_epoch: i64,
    state: String,
    operation_id: Option<String>,
}

#[derive(Clone)]
struct OperationRecord {
    projection: Value,
    prepared: Value,
    token: String,
    state: String,
    expires_epoch: i64,
    failure: Option<String>,
}

#[derive(Default)]
struct FilmSession {
    previews: HashMap<String, PreviewRecord>,
    operations: HashMap<String, OperationRecord>,
    completed: HashMap<String, String>,
}

fn sessions() -> &'static Mutex<FilmSession> {
    static SESSIONS: OnceLock<Mutex<FilmSession>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(FilmSession::default()))
}

fn lock() -> std::sync::MutexGuard<'static, FilmSession> {
    sessions()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn logical_now(directory: &Path, project_id: &str, enrollment: &Enrollment) -> String {
    let wall = now_timestamp();
    if let Ok(Some(state)) = load_film_state(directory, project_id, enrollment) {
        if let Some(floor) = state
            .get("state")
            .and_then(|state| state.get("receipt_floor_at"))
            .and_then(Value::as_str)
        {
            if floor > wall.as_str() {
                return floor.to_string();
            }
        }
    }
    wall
}

// --- request validation -------------------------------------------------------

fn valid_assigned_scope(scope: &AssignedTargetScope) -> bool {
    scope.scope_kind == "film_binding"
        && valid_project_id(&scope.project_id)
        && valid_binding(&scope.binding_id)
        && valid_film_reference(&scope.film_reference_id)
}

fn valid_intent(intent: &OperationIntent) -> bool {
    intent.branch_version == BRANCH_VERSION
        && valid_assigned_scope(&intent.target_scope)
        && !intent.label.is_empty()
        && intent.label.len() <= 160
        && valid_context(&intent.source_context_id)
        && valid_work(&intent.source_work_id)
        && valid_revision(&intent.source_revision_id)
        && valid_sha(&intent.snapshot_sha256)
}

fn valid_preview(body: &FilmImagePreviewBody) -> bool {
    body.schema == V2_SCHEMA
        && body.kind == PREVIEW_KIND
        && body.branch_version == BRANCH_VERSION
        && body.target_scope.scope_kind == "film_binding_new_reference"
        && valid_project_id(&body.target_scope.project_id)
        && body.target_scope.binding_id.is_none()
        && body.target_scope.film_reference_id.is_none()
        && !body.label.is_empty()
        && body.label.len() <= 160
        && valid_context(&body.source_context_id)
        && valid_work(&body.source_work_id)
        && valid_revision(&body.source_revision_id)
}

fn valid_assigned_identity(
    owner_scope: &str,
    context_id: &str,
    expected_revision: u64,
    target: &AssignedTargetScope,
    intent: &OperationIntent,
) -> bool {
    valid_assigned_scope(target)
        && valid_intent(intent)
        && target.project_id == intent.target_scope.project_id
        && target.binding_id == intent.target_scope.binding_id
        && target.film_reference_id == intent.target_scope.film_reference_id
        && expected_revision == intent.expected_revision
        && context_id == intent.source_context_id
        && owner_scope == format!("film_owner:{}", target.project_id)
}

fn profile_home(state: &AppState) -> PathBuf {
    state.layout.home.clone()
}

fn image_contexts_root(state: &AppState) -> PathBuf {
    cineo_store::roots::state_root(&state.layout.home, "image-contexts")
        .map(|root| root.join("image-contexts"))
        .unwrap_or_else(|_| profile_home(state).join("image-contexts"))
}

fn load_image_state(
    state: &AppState,
    context_id: &str,
    enrollment: &Enrollment,
) -> Result<Value, String> {
    let root = image_contexts_root(state);
    let state_dir = root.join(context_id).join("state");
    let Ok(entries) = std::fs::read_dir(&state_dir) else {
        return Err("image_source_unavailable".to_string());
    };
    let mut files: Vec<(u64, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            let rest = name.strip_prefix('r')?;
            let (number, rest) = rest.split_once('-')?;
            if number.len() != 20 {
                return None;
            }
            let number: u64 = number.parse().ok()?;
            if !valid_operation(rest.strip_suffix(".json")?) {
                return None;
            }
            Some((number, entry.path()))
        })
        .collect();
    files.sort_by_key(|(number, _)| *number);
    let Some((_, path)) = files.last() else {
        return Err("image_source_unavailable".to_string());
    };
    let raw = std::fs::read(path).map_err(|_| "image_source_unavailable".to_string())?;
    let image: Value =
        serde_json::from_slice(&raw).map_err(|_| "image_source_unavailable".to_string())?;
    if image.get("schema").and_then(Value::as_str) != Some(IMAGE_STATE_SCHEMA)
        || image.get("context_id").and_then(Value::as_str) != Some(context_id)
    {
        return Err("image_source_unavailable".to_string());
    }
    if image
        .get("receipt_key_enrollment_id")
        .and_then(Value::as_str)
        != Some(enrollment.id.as_str())
        || image.get("receipt_key_fingerprint").and_then(Value::as_str)
            != Some(enrollment.fingerprint.as_str())
    {
        return Err("image_authorization_denied".to_string());
    }
    Ok(image)
}

fn load_snapshot_from(
    state: &AppState,
    context_id: &str,
    work_id: &str,
    revision_id: &str,
    enrollment: &Enrollment,
    require_available: bool,
) -> Result<Snapshot, String> {
    let image = load_image_state(state, context_id, enrollment)?;
    let body = image
        .get("state")
        .and_then(Value::as_object)
        .ok_or_else(|| "image_source_unavailable".to_string())?;
    let works = body
        .get("works")
        .and_then(Value::as_array)
        .ok_or_else(|| "image_source_unavailable".to_string())?;
    let work = works
        .iter()
        .filter(|work| work.get("work_id").and_then(Value::as_str) == Some(work_id))
        .collect::<Vec<_>>();
    if work.len() != 1 {
        return Err("image_source_unavailable".to_string());
    }
    let revisions = work[0]
        .get("saved_revisions")
        .and_then(Value::as_array)
        .ok_or_else(|| "image_source_unavailable".to_string())?;
    let revision = revisions
        .iter()
        .find(|revision| revision.get("revision_id").and_then(Value::as_str) == Some(revision_id))
        .ok_or_else(|| "image_source_unavailable".to_string())?;
    if revision.get("work_id").and_then(Value::as_str) != Some(work_id) {
        return Err("image_source_unavailable".to_string());
    }
    let content = revision
        .get("content")
        .ok_or_else(|| "image_source_unavailable".to_string())?;
    let material_ids: Vec<&str> = revision
        .get("material_ids")
        .and_then(Value::as_array)
        .ok_or_else(|| "image_source_unavailable".to_string())?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    if material_ids.len() > 128 || !material_ids.iter().all(|id| valid_material(id)) {
        return Err("image_source_unavailable".to_string());
    }
    let mut closure: Vec<String> = Vec::new();
    for reference in content
        .get("references")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(id) = reference.get("material_id").and_then(Value::as_str) {
            closure.push(id.to_string());
        }
    }
    for alternative in content
        .get("alternatives")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(id) = alternative.get("material_id").and_then(Value::as_str) {
            closure.push(id.to_string());
        }
    }
    if let Some(selected) = revision.get("selected_artifact").and_then(Value::as_str) {
        closure.push(selected.to_string());
    }
    let wanted: std::collections::BTreeSet<&str> = material_ids.iter().copied().collect();
    let found: std::collections::BTreeSet<&str> = closure.iter().map(String::as_str).collect();
    if wanted != found {
        return Err("image_source_unavailable".to_string());
    }
    let materials = body
        .get("materials")
        .and_then(Value::as_array)
        .ok_or_else(|| "image_source_unavailable".to_string())?;
    let mut selected = Vec::new();
    for id in &material_ids {
        let material = materials
            .iter()
            .find(|material| material.get("material_id").and_then(Value::as_str) == Some(id))
            .ok_or_else(|| "image_source_unavailable".to_string())?;
        let availability = material
            .get("availability")
            .and_then(Value::as_str)
            .ok_or_else(|| "image_source_unavailable".to_string())?;
        if !matches!(availability, "available" | "missing" | "denied")
            || material.get("media_type").and_then(Value::as_str) != Some("image")
            || !material
                .get("sha256")
                .and_then(Value::as_str)
                .is_some_and(valid_sha)
        {
            return Err("image_source_unavailable".to_string());
        }
        if require_available && availability != "available" {
            return Err("image_source_unavailable".to_string());
        }
        selected.push(material.clone());
    }
    let snapshot = json!({"revision": revision, "materials": selected});
    let sha = digest(&snapshot);
    Ok(Snapshot {
        value: snapshot,
        sha,
    })
}

// --- preview ------------------------------------------------------------------

fn mint_target(state: &AppState) -> Result<Target, String> {
    let used = state
        .layout
        .home
        .join("runtime")
        .join("film-image-targets.json");
    let _ = used;
    Ok(Target {
        binding_id: format!("imgbind_{}", hex_token(16)),
        film_reference_id: format!("filmref_{}", hex_token(16)),
    })
}

pub async fn preview(
    State(state): State<Arc<AppState>>,
    Json(body): Json<FilmImagePreviewBody>,
) -> Response {
    if !valid_preview(&body) {
        return operation_error(
            PREVIEW_KIND,
            "image_operation_conflict",
            None,
            &body.target_scope.project_id,
            None,
        );
    }
    let project_id = body.target_scope.project_id.clone();
    if let Err(code) = preflight(&state, &project_id) {
        return error_envelope(&code);
    }
    match preview_sync(&state, &body) {
        Ok(value) => Json(value).into_response(),
        Err((reason, target)) => {
            let target = target.as_ref();
            operation_error(PREVIEW_KIND, &reason, target, &project_id, None)
        }
    }
}

fn preview_sync(
    state: &AppState,
    body: &FilmImagePreviewBody,
) -> Result<Value, (String, Option<AssignedTargetScope>)> {
    let project_id = &body.target_scope.project_id;
    let directory = project_directory(state, project_id).map_err(|code| (code, None))?;
    let enrollment = load_enrollment(&profile_home(state)).map_err(|code| (code, None))?;
    let revision =
        film_revision(&directory, project_id, &enrollment).map_err(|code| (code, None))?;
    if body.expected_revision != revision {
        return Err(("image_conflict".to_string(), None));
    }
    let snapshot = load_snapshot_from(
        state,
        &body.source_context_id,
        &body.source_work_id,
        &body.source_revision_id,
        &enrollment,
        true,
    )
    .map_err(|code| (code, None))?;
    let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode({
        use rand::RngCore;
        let mut buffer = vec![0_u8; 32];
        rand::rng().fill_bytes(&mut buffer);
        buffer
    });
    let issued_at = logical_now(&directory, project_id, &enrollment);
    let expires_at = timestamp_after(&issued_at, PREVIEW_TTL_SECONDS);
    let target = mint_target(state).map_err(|code| (code, None))?;
    let assigned = AssignedTargetScope {
        scope_kind: "film_binding".to_string(),
        project_id: project_id.clone(),
        binding_id: target.binding_id.clone(),
        film_reference_id: target.film_reference_id.clone(),
    };
    let intent = json!({
        "branch_version": BRANCH_VERSION,
        "target_scope": assigned_scope_value(&assigned),
        "expected_revision": body.expected_revision,
        "label": body.label,
        "source_context_id": body.source_context_id,
        "source_work_id": body.source_work_id,
        "source_revision_id": body.source_revision_id,
        "snapshot_sha256": snapshot.sha
    });
    let response = json!({
        "schema": V2_SCHEMA,
        "kind": PREVIEW_READY_KIND,
        "branch_version": BRANCH_VERSION,
        "owner_scope": format!("film_owner:{project_id}"),
        "expected_revision": body.expected_revision,
        "target_scope": assigned_scope_value(&assigned),
        "operation_intent": intent,
        "preview_token": token,
        "expires_at": expires_at,
        "label": body.label,
        "source_context_id": body.source_context_id,
        "source_work_id": body.source_work_id,
        "source_revision_id": body.source_revision_id,
        "snapshot_sha256": snapshot.sha,
        "snapshot": snapshot.value
    });
    let now = epoch(&now_timestamp());
    let mut session = lock();
    for record in session.previews.values_mut() {
        if record.state == "open" && record.expires_epoch <= now {
            record.state = "expired".to_string();
        }
    }
    if let Some(record) = session
        .previews
        .values()
        .find(|record| record.state == "open")
    {
        if record.request == serde_json::to_value(body).unwrap_or(Value::Null)
            && record.expires_epoch > now
        {
            return Ok(record.response.clone());
        }
        return Err(("image_operation_conflict".to_string(), None));
    }
    if session
        .previews
        .values()
        .filter(|record| record.state == "open")
        .count()
        >= 16
    {
        return Err(("image_capacity".to_string(), None));
    }
    session.previews.insert(
        token.clone(),
        PreviewRecord {
            token: token.clone(),
            request: serde_json::to_value(body).unwrap_or(Value::Null),
            response: response.clone(),
            snapshot: snapshot.value,
            issued_at,
            expires_epoch: epoch(&expires_at),
            state: "open".to_string(),
            operation_id: None,
        },
    );
    Ok(response)
}

// --- prepare ------------------------------------------------------------------

pub async fn prepare(
    State(state): State<Arc<AppState>>,
    Json(body): Json<FilmImagePrepareBody>,
) -> Response {
    if body.schema != V2_SCHEMA
        || body.kind != PREPARE_KIND
        || body.branch_version != BRANCH_VERSION
        || body.target_kind != ADOPT_KIND
        || !valid_assigned_identity(
            &body.owner_scope,
            &body.context_id,
            body.expected_revision,
            &body.target_scope,
            &body.operation_intent,
        )
        || !valid_token(&body.payload.preview_token)
    {
        return operation_error(
            PREPARE_KIND,
            "image_operation_conflict",
            None,
            &body.target_scope.project_id,
            None,
        );
    }
    if let Err(code) = preflight(&state, &body.target_scope.project_id) {
        return error_envelope(&code);
    }
    match prepare_sync(&state, &body) {
        Ok(value) => Json(value).into_response(),
        Err(reason) => operation_error(
            PREPARE_KIND,
            &reason,
            Some(&body.target_scope),
            &body.target_scope.project_id,
            None,
        ),
    }
}

fn prepare_sync(state: &AppState, body: &FilmImagePrepareBody) -> Result<Value, String> {
    let project_id = &body.target_scope.project_id;
    let directory = project_directory(state, project_id)?;
    let enrollment = load_enrollment(&profile_home(state))?;
    let now = epoch(&now_timestamp());
    let mut session = lock();
    let (response, record_snapshot, issued_at) = {
        let Some(record) = session.previews.get_mut(&body.payload.preview_token) else {
            return Err("image_preview_expired".to_string());
        };
        if record.state == "cancelled" {
            return Err("image_preview_cancelled".to_string());
        }
        if record.state == "consumed" {
            return Err("image_preview_consumed".to_string());
        }
        if record.state == "expired" || record.expires_epoch <= now {
            record.state = "expired".to_string();
            return Err("image_preview_expired".to_string());
        }
        (
            record.response.clone(),
            record.snapshot.clone(),
            record.issued_at.clone(),
        )
    };
    if body.owner_scope != response["owner_scope"]
        || body.context_id != response["source_context_id"]
        || body.expected_revision != response["expected_revision"]
        || assigned_scope_value(&body.target_scope) != response["target_scope"]
        || serde_json::to_value(&body.operation_intent).unwrap_or(Value::Null)
            != response["operation_intent"]
    {
        return Err("image_operation_conflict".to_string());
    }
    let revision = film_revision(&directory, project_id, &enrollment)?;
    if body.expected_revision != revision {
        return Err("image_conflict".to_string());
    }
    let current = load_snapshot_from(
        state,
        &body.context_id,
        &body.operation_intent.source_work_id,
        &body.operation_intent.source_revision_id,
        &enrollment,
        true,
    )?;
    if digest(&snapshot_identity(&current.value)) != digest(&snapshot_identity(&record_snapshot))
        || current.sha != digest(&record_snapshot)
    {
        return Err("image_source_unavailable".to_string());
    }
    let payload_sha = digest(&serde_json::to_value(&body.payload).unwrap_or(Value::Null));
    let projection = json!({
        "schema": V2_SCHEMA,
        "branch_version": BRANCH_VERSION,
        "operation_kind": ADOPT_KIND,
        "owner_scope": body.owner_scope,
        "expected_revision": body.expected_revision,
        "target_scope": assigned_scope_value(&body.target_scope),
        "operation_intent": serde_json::to_value(&body.operation_intent).unwrap_or(Value::Null),
        "payload_sha256": payload_sha,
        "issued_at": issued_at
    });
    let operation_id = operation_signature(&enrollment.key, &projection, &issued_at);
    if let Some(previous) = session.operations.get(&operation_id) {
        if previous.projection != projection || previous.token != body.payload.preview_token {
            return Err("image_operation_conflict".to_string());
        }
        return Ok(previous.prepared.clone());
    }
    let prepared = json!({
        "schema": V2_SCHEMA,
        "kind": PREPARED_KIND,
        "branch_version": BRANCH_VERSION,
        "owner_scope": body.owner_scope,
        "context_id": body.context_id,
        "target_kind": ADOPT_KIND,
        "operation_id": operation_id,
        "issued_at": issued_at,
        "expires_at": timestamp_after(&issued_at, OPERATION_TTL_SECONDS),
        "expected_revision": body.expected_revision,
        "target_scope": assigned_scope_value(&body.target_scope),
        "operation_intent": serde_json::to_value(&body.operation_intent).unwrap_or(Value::Null),
        "payload_sha256": payload_sha
    });
    let pending = session
        .operations
        .values()
        .filter(|operation| operation.state == "pending")
        .count();
    if pending >= 128 {
        return Err("image_capacity".to_string());
    }
    session.operations.insert(
        operation_id.clone(),
        OperationRecord {
            projection,
            prepared: prepared.clone(),
            token: body.payload.preview_token.clone(),
            state: "pending".to_string(),
            expires_epoch: epoch(&timestamp_after(&issued_at, OPERATION_TTL_SECONDS)),
            failure: None,
        },
    );
    if let Some(record) = session.previews.get_mut(&body.payload.preview_token) {
        record.operation_id = Some(operation_id);
    }
    Ok(prepared)
}

// --- execute ------------------------------------------------------------------

pub async fn execute(
    State(state): State<Arc<AppState>>,
    Json(body): Json<FilmImageExecuteBody>,
) -> Response {
    if body.schema != V2_SCHEMA
        || body.kind != ADOPT_KIND
        || body.branch_version != BRANCH_VERSION
        || !valid_assigned_identity(
            &body.owner_scope,
            &body.context_id,
            body.expected_revision,
            &body.target_scope,
            &body.operation_intent,
        )
        || !valid_operation(&body.operation_id)
        || !valid_timestamp(&body.issued_at)
        || !valid_token(&body.payload.preview_token)
    {
        return operation_error(
            ADOPT_KIND,
            "image_operation_conflict",
            None,
            &body.target_scope.project_id,
            None,
        );
    }
    if let Err(code) = preflight(&state, &body.target_scope.project_id) {
        return error_envelope(&code);
    }
    match execute_sync(&state, &body).await {
        Ok(value) => Json(value).into_response(),
        Err(reason) => operation_error(
            ADOPT_KIND,
            &reason,
            Some(&body.target_scope),
            &body.target_scope.project_id,
            Some(&body.operation_id),
        ),
    }
}

fn request_intent(body: &FilmImageExecuteBody) -> Value {
    serde_json::to_value(&body.operation_intent).unwrap_or(Value::Null)
}

fn request_matches_receipt(
    body: &FilmImageExecuteBody,
    receipt: &Value,
    enrollment: &Enrollment,
) -> bool {
    let Some(intent) = receipt.get("operation_intent") else {
        return false;
    };
    receipt.get("schema").and_then(Value::as_str) == Some(V2_SCHEMA)
        && receipt.get("branch_version").and_then(Value::as_str) == Some(BRANCH_VERSION)
        && receipt.get("owner_scope").and_then(Value::as_str) == Some(body.owner_scope.as_str())
        && receipt.get("operation_id").and_then(Value::as_str) == Some(body.operation_id.as_str())
        && receipt.get("issued_at").and_then(Value::as_str) == Some(body.issued_at.as_str())
        && receipt.get("expected_revision").and_then(Value::as_u64) == Some(body.expected_revision)
        && receipt.get("target_scope") == Some(&assigned_scope_value(&body.target_scope))
        && intent == &request_intent(body)
        && receipt.get("payload_sha256").and_then(Value::as_str)
            == Some(digest(&serde_json::to_value(&body.payload).unwrap_or(Value::Null)).as_str())
        && body.context_id == body.operation_intent.source_context_id
        && !enrollment.key.is_empty()
}

async fn execute_sync(state: &AppState, body: &FilmImageExecuteBody) -> Result<Value, String> {
    let project_id = &body.target_scope.project_id;
    let directory = project_directory(state, project_id)?;
    let enrollment = load_enrollment(&profile_home(state))?;
    if let Some(receipt) = durable_receipt(&directory, project_id, &enrollment, &body.operation_id)?
    {
        if !request_matches_receipt(body, &receipt, &enrollment) {
            return Err("image_operation_conflict".to_string());
        }
        return Ok(receipt);
    }
    let now = epoch(&now_timestamp());
    let mut session = lock();
    let Some(operation) = session.operations.get(&body.operation_id).cloned() else {
        return Err("image_preview_expired".to_string());
    };
    if operation.state == "cancelled" {
        return Err("image_preview_cancelled".to_string());
    }
    if operation.state == "failed" {
        return Err(operation
            .failure
            .unwrap_or_else(|| "image_source_unavailable".to_string()));
    }
    if operation.state == "expired" || operation.expires_epoch <= now {
        if let Some(record) = session.operations.get_mut(&body.operation_id) {
            record.state = "expired".to_string();
        }
        return Err("image_operation_expired".to_string());
    }
    if operation.projection != execute_projection(body)
        || operation_signature(&enrollment.key, &operation.projection, &body.issued_at)
            != body.operation_id
    {
        return Err("image_operation_conflict".to_string());
    }
    let Some(record) = session.previews.get(&body.payload.preview_token) else {
        return Err("image_preview_expired".to_string());
    };
    if record.operation_id.as_deref() != Some(body.operation_id.as_str()) {
        return Err("image_preview_expired".to_string());
    }
    if record.state == "cancelled" {
        return Err("image_preview_cancelled".to_string());
    }
    if record.state == "consumed" {
        return Err("image_preview_consumed".to_string());
    }
    if record.state == "expired" || record.expires_epoch <= now {
        return Err("image_preview_expired".to_string());
    }
    if body.issued_at != record.issued_at
        || serde_json::to_value(&body.payload).unwrap_or(Value::Null)
            != json!({"preview_token": record.token})
    {
        return Err("image_operation_conflict".to_string());
    }
    let revision = film_revision(&directory, project_id, &enrollment)?;
    if body.expected_revision != revision {
        if let Some(operation) = session.operations.get_mut(&body.operation_id) {
            operation.state = "conflict".to_string();
        }
        return Err("image_conflict".to_string());
    }
    let current = load_snapshot_from(
        state,
        &body.context_id,
        &body.operation_intent.source_work_id,
        &body.operation_intent.source_revision_id,
        &enrollment,
        true,
    )?;
    if digest(&snapshot_identity(&current.value)) != digest(&snapshot_identity(&record.snapshot)) {
        return Err("image_source_unavailable".to_string());
    }
    let receipt = publish(
        &directory,
        project_id,
        &enrollment,
        body,
        record,
        revision,
        &current,
    )?;
    let completed = durable_receipt(&directory, project_id, &enrollment, &body.operation_id)?;
    let Some(completed) = completed else {
        return Err("image_state_unavailable".to_string());
    };
    if !request_matches_receipt(body, &completed, &enrollment) {
        return Err("image_state_unavailable".to_string());
    }
    if let Some(record) = session.previews.get_mut(&body.payload.preview_token) {
        record.state = "consumed".to_string();
    }
    session.operations.remove(&body.operation_id);
    session
        .completed
        .insert(body.operation_id.clone(), SESSION.to_string());
    let _ = receipt;
    Ok(completed)
}

fn execute_projection(body: &FilmImageExecuteBody) -> Value {
    json!({
        "schema": V2_SCHEMA,
        "branch_version": BRANCH_VERSION,
        "operation_kind": ADOPT_KIND,
        "owner_scope": body.owner_scope,
        "expected_revision": body.expected_revision,
        "target_scope": assigned_scope_value(&body.target_scope),
        "operation_intent": request_intent(body),
        "payload_sha256": digest(&serde_json::to_value(&body.payload).unwrap_or(Value::Null)),
        "issued_at": body.issued_at
    })
}

fn adoption_id(operation_id: &str) -> String {
    format!(
        "imgadopt_{}",
        &hex::encode(Sha256::digest(operation_id.as_bytes()))[..32]
    )
}

fn publish(
    directory: &Path,
    project_id: &str,
    enrollment: &Enrollment,
    body: &FilmImageExecuteBody,
    record: &PreviewRecord,
    revision: u64,
    snapshot: &Snapshot,
) -> Result<Value, String> {
    let current = load_film_state(directory, project_id, enrollment)?;
    let updated_at = logical_now(directory, project_id, enrollment);
    let mut candidate = if revision == 0 {
        if current.is_some() {
            return Err("image_conflict".to_string());
        }
        json!({
            "schema": BINDINGS_V2_SCHEMA,
            "project_id": project_id,
            "revision": 1,
            "updated_at": updated_at,
            "receipt_key_fingerprint": enrollment.fingerprint,
            "receipt_key_enrollment_id": enrollment.id,
            "state": {"bindings": [], "receipts": [], "receipt_floor_at": updated_at}
        })
    } else {
        let Some(current) = current else {
            return Err("image_conflict".to_string());
        };
        if current.get("revision").and_then(Value::as_u64) != Some(revision) {
            return Err("image_conflict".to_string());
        }
        let mut candidate = current;
        candidate["revision"] = Value::from(revision + 1);
        candidate["updated_at"] = Value::String(updated_at);
        candidate
    };
    let adoption = adoption_id(&body.operation_id);
    let binding = json!({
        "binding_id": body.target_scope.binding_id,
        "label": body.operation_intent.label,
        "film_reference_id": body.target_scope.film_reference_id,
        "active_adoption_id": adoption,
        "adoptions": [{
            "adoption_id": adoption,
            "source_context_id": record.response["source_context_id"],
            "source_work_id": record.response["source_work_id"],
            "source_revision_id": record.response["source_revision_id"],
            "snapshot": snapshot.value,
            "adopted_at": body.issued_at,
            "operation_id": body.operation_id
        }]
    });
    let receipt = json!({
        "operation_id": body.operation_id,
        "operation_kind": ADOPT_KIND,
        "issued_at": body.issued_at,
        "expires_at": timestamp_after(&body.issued_at, OPERATION_TTL_SECONDS),
        "payload_sha256": digest(&serde_json::to_value(&body.payload).unwrap_or(Value::Null)),
        "expected_revision": revision,
        "target_scope": assigned_scope_value(&body.target_scope),
        "status": "committed",
        "committed_revision": revision + 1,
        "result": {
            "context_id": record.response["source_context_id"],
            "work_id": record.response["source_work_id"],
            "revision_id": record.response["source_revision_id"],
            "material_id": null,
            "binding_id": body.target_scope.binding_id,
            "adoption_id": adoption
        }
    });
    if let Some(bindings) = candidate["state"]["bindings"].as_array_mut() {
        bindings.push(binding);
    }
    if let Some(receipts) = candidate["state"]["receipts"].as_array_mut() {
        receipts.push(receipt);
    }
    let raw = canonical(&candidate);
    let root = binding_root(directory);
    std::fs::create_dir_all(&root).map_err(|_| "image_state_unavailable".to_string())?;
    let name = format!("r{:020}-append-{}.json", revision + 1, body.operation_id);
    let target = root.join(name);
    if target.is_file() {
        let existing = std::fs::read(&target).map_err(|_| "image_state_unavailable".to_string())?;
        if existing != raw {
            return Err("image_operation_conflict".to_string());
        }
    } else {
        cineo_store::atomic_write(&target, &raw, 0o600)
            .map_err(|_| "image_state_unavailable".to_string())?;
    }
    receive_receipt(directory, project_id, enrollment, &body.operation_id)?
        .ok_or_else(|| "image_state_unavailable".to_string())
}

fn receive_receipt(
    directory: &Path,
    project_id: &str,
    enrollment: &Enrollment,
    operation_id: &str,
) -> Result<Option<Value>, String> {
    durable_receipt(directory, project_id, enrollment, operation_id)
}

fn durable_receipt(
    directory: &Path,
    project_id: &str,
    enrollment: &Enrollment,
    operation_id: &str,
) -> Result<Option<Value>, String> {
    if !valid_operation(operation_id) {
        return Err("image_operation_conflict".to_string());
    }
    let Some(state) = load_film_state(directory, project_id, enrollment)? else {
        return Ok(None);
    };
    let Some(body) = state.get("state").and_then(Value::as_object) else {
        return Err("image_state_unavailable".to_string());
    };
    let receipts = body
        .get("receipts")
        .and_then(Value::as_array)
        .ok_or_else(|| "image_state_unavailable".to_string())?;
    let matching: Vec<&Value> = receipts
        .iter()
        .filter(|receipt| receipt.get("operation_id").and_then(Value::as_str) == Some(operation_id))
        .collect();
    if matching.is_empty() {
        return Ok(None);
    }
    if matching.len() != 1 {
        return Err("image_state_unavailable".to_string());
    }
    let durable = matching[0];
    let result = durable
        .get("result")
        .and_then(Value::as_object)
        .ok_or_else(|| "image_state_unavailable".to_string())?;
    let binding_id = result
        .get("binding_id")
        .and_then(Value::as_str)
        .ok_or_else(|| "image_state_unavailable".to_string())?;
    let adoption = result
        .get("adoption_id")
        .and_then(Value::as_str)
        .ok_or_else(|| "image_state_unavailable".to_string())?;
    let bindings = body
        .get("bindings")
        .and_then(Value::as_array)
        .ok_or_else(|| "image_state_unavailable".to_string())?;
    let binding_matches: Vec<&Value> = bindings
        .iter()
        .filter(|binding| binding.get("binding_id").and_then(Value::as_str) == Some(binding_id))
        .collect();
    if binding_matches.len() != 1 {
        return Err("image_state_unavailable".to_string());
    }
    let binding = binding_matches[0];
    let adoptions = binding
        .get("adoptions")
        .and_then(Value::as_array)
        .ok_or_else(|| "image_state_unavailable".to_string())?;
    let adoption_matches: Vec<&Value> = adoptions
        .iter()
        .filter(|item| item.get("adoption_id").and_then(Value::as_str) == Some(adoption))
        .collect();
    if adoption_matches.len() != 1 {
        return Err("image_state_unavailable".to_string());
    }
    let stored_adoption = adoption_matches[0];
    let snapshot = stored_adoption
        .get("snapshot")
        .cloned()
        .ok_or_else(|| "image_state_unavailable".to_string())?;
    let intent = json!({
        "branch_version": BRANCH_VERSION,
        "target_scope": durable.get("target_scope").cloned().unwrap_or(Value::Null),
        "expected_revision": durable.get("expected_revision").cloned().unwrap_or(Value::Null),
        "label": binding.get("label").cloned().unwrap_or(Value::Null),
        "source_context_id": stored_adoption.get("source_context_id").cloned().unwrap_or(Value::Null),
        "source_work_id": stored_adoption.get("source_work_id").cloned().unwrap_or(Value::Null),
        "source_revision_id": stored_adoption.get("source_revision_id").cloned().unwrap_or(Value::Null),
        "snapshot_sha256": digest(&snapshot)
    });
    let projection = json!({
        "schema": V2_SCHEMA,
        "branch_version": BRANCH_VERSION,
        "operation_kind": ADOPT_KIND,
        "owner_scope": format!("film_owner:{project_id}"),
        "expected_revision": durable.get("expected_revision").cloned().unwrap_or(Value::Null),
        "target_scope": durable.get("target_scope").cloned().unwrap_or(Value::Null),
        "operation_intent": intent,
        "payload_sha256": durable.get("payload_sha256").cloned().unwrap_or(Value::Null),
        "issued_at": durable.get("issued_at").cloned().unwrap_or(Value::Null)
    });
    let issued_at = durable
        .get("issued_at")
        .and_then(Value::as_str)
        .or_else(|| stored_adoption.get("adopted_at").and_then(Value::as_str))
        .ok_or_else(|| "image_state_unavailable".to_string())?;
    if operation_signature(&enrollment.key, &projection, issued_at) != operation_id {
        return Err("image_state_unavailable".to_string());
    }
    Ok(Some(json!({
        "schema": V2_SCHEMA,
        "kind": RECEIPT_KIND,
        "branch_version": BRANCH_VERSION,
        "owner_scope": format!("film_owner:{project_id}"),
        "operation_id": operation_id,
        "operation_kind": ADOPT_KIND,
        "issued_at": durable.get("issued_at").cloned().unwrap_or(Value::Null),
        "expires_at": durable.get("expires_at").cloned().unwrap_or(Value::Null),
        "payload_sha256": durable.get("payload_sha256").cloned().unwrap_or(Value::Null),
        "expected_revision": durable.get("expected_revision").cloned().unwrap_or(Value::Null),
        "target_scope": durable.get("target_scope").cloned().unwrap_or(Value::Null),
        "operation_intent": intent,
        "status": "committed",
        "committed_revision": durable.get("committed_revision").cloned().unwrap_or(Value::Null),
        "result": result
    })))
}

// --- cancel and status --------------------------------------------------------

pub async fn cancel(
    State(state): State<Arc<AppState>>,
    Json(body): Json<FilmImageCancelBody>,
) -> Response {
    if body.schema != V2_SCHEMA
        || body.kind != CANCEL_KIND
        || body.branch_version != BRANCH_VERSION
        || !valid_owner(&body.owner_scope)
        || !valid_assigned_identity(
            &body.owner_scope,
            &body.operation_intent.source_context_id,
            body.expected_revision,
            &body.target_scope,
            &body.operation_intent,
        )
        || !valid_token(&body.preview_token)
    {
        return operation_error(
            CANCEL_KIND,
            "image_operation_conflict",
            None,
            &body.target_scope.project_id,
            None,
        );
    }
    if let Err(code) = preflight(&state, &body.target_scope.project_id) {
        return error_envelope(&code);
    }
    match cancel_sync(&state, &body) {
        Ok(value) => Json(value).into_response(),
        Err((reason, target)) => operation_error(
            CANCEL_KIND,
            &reason,
            target.as_ref(),
            &body.target_scope.project_id,
            None,
        ),
    }
}

fn cancel_sync(
    state: &AppState,
    body: &FilmImageCancelBody,
) -> Result<Value, (String, Option<AssignedTargetScope>)> {
    let directory = match project_directory(state, &body.target_scope.project_id) {
        Ok(directory) => directory,
        Err(code) => return Err((code, Some(body.target_scope.clone()))),
    };
    let enrollment = match load_enrollment(&profile_home(state)) {
        Ok(enrollment) => enrollment,
        Err(code) => return Err((code, Some(body.target_scope.clone()))),
    };
    let now = epoch(&now_timestamp());
    let mut session = lock();
    let operation_id = {
        let Some(record) = session.previews.get_mut(&body.preview_token) else {
            return Err((
                "image_preview_expired".to_string(),
                Some(body.target_scope.clone()),
            ));
        };
        if record.state == "consumed" {
            return Err((
                "image_preview_consumed".to_string(),
                Some(body.target_scope.clone()),
            ));
        }
        if record.state == "expired" || record.expires_epoch <= now {
            record.state = "expired".to_string();
            return Err((
                "image_preview_expired".to_string(),
                Some(body.target_scope.clone()),
            ));
        }
        if record.state != "open"
            || assigned_scope_value(&body.target_scope) != record.response["target_scope"]
            || body.expected_revision != record.response["expected_revision"]
            || serde_json::to_value(&body.operation_intent).unwrap_or(Value::Null)
                != record.response["operation_intent"]
        {
            return Err((
                "image_operation_conflict".to_string(),
                Some(body.target_scope.clone()),
            ));
        }
        record.state = "cancelled".to_string();
        record.operation_id.clone()
    };
    let _ = &enrollment;
    let _ = &directory;
    if let Some(operation_id) = operation_id {
        if let Some(operation) = session.operations.get_mut(&operation_id) {
            if operation.state == "pending" {
                operation.state = "cancelled".to_string();
            }
        }
    }
    Ok(json!({
        "schema": V2_SCHEMA,
        "kind": CANCELLED_KIND,
        "branch_version": BRANCH_VERSION,
        "owner_scope": body.owner_scope,
        "expected_revision": body.expected_revision,
        "target_scope": assigned_scope_value(&body.target_scope),
        "operation_intent": serde_json::to_value(&body.operation_intent).unwrap_or(Value::Null),
        "preview_token": body.preview_token,
        "status": "cancelled",
        "writes": false
    }))
}

pub async fn status(
    State(state): State<Arc<AppState>>,
    Json(body): Json<FilmImageStatusBody>,
) -> Response {
    if body.schema != V2_SCHEMA
        || body.kind != STATUS_KIND
        || body.branch_version != BRANCH_VERSION
        || !valid_owner(&body.owner_scope)
        || !valid_operation(&body.operation_id)
        || body.operation_kind != ADOPT_KIND
    {
        return operation_error(ADOPT_KIND, "image_operation_conflict", None, "", None);
    }
    let Some(project_id) = body.owner_scope.strip_prefix("film_owner:") else {
        return error_envelope("image_state_unavailable");
    };
    if project_id == "scratch" {
        return error_envelope("image_state_unavailable");
    }
    if let Err(code) = preflight(&state, project_id) {
        return error_envelope(&code);
    }
    match status_sync(&state, &body) {
        Ok(value) => Json(value).into_response(),
        Err(reason) => operation_error(ADOPT_KIND, &reason, None, "", Some(&body.operation_id)),
    }
}

fn status_sync(state: &AppState, body: &FilmImageStatusBody) -> Result<Value, String> {
    let Some(project_id) = body.owner_scope.strip_prefix("film_owner:") else {
        return Err("image_state_unavailable".to_string());
    };
    if project_id == "scratch" {
        return Err("image_state_unavailable".to_string());
    }
    let project_id = project_id.to_string();
    let directory = project_directory(state, &project_id)?;
    let enrollment = load_enrollment(&profile_home(state))?;
    let session = lock();
    let completed = session.completed.get(&body.operation_id).cloned();
    drop(session);
    if let Some(receipt) =
        durable_receipt(&directory, &project_id, &enrollment, &body.operation_id)?
    {
        if completed.as_deref() == Some(SESSION) {
            return Ok(json!({
                "schema": V2_SCHEMA,
                "kind": STATUS_RESULT_KIND,
                "branch_version": BRANCH_VERSION,
                "owner_scope": body.owner_scope,
                "operation_id": body.operation_id,
                "operation_kind": ADOPT_KIND,
                "status": "committed",
                "reason_code": null,
                "receipt": receipt
            }));
        }
        return Ok(status_unknown(
            &body.owner_scope,
            &body.operation_id,
            "image_operation_unknown",
        ));
    }
    let now = epoch(&now_timestamp());
    let session = lock();
    let operation = session.operations.get(&body.operation_id).cloned();
    drop(session);
    if let Some(operation) = operation {
        if operation.state == "pending" {
            if operation.expires_epoch <= now {
                return Ok(status_unknown(
                    &body.owner_scope,
                    &body.operation_id,
                    "image_operation_expired",
                ));
            }
            return Ok(json!({
                "schema": V2_SCHEMA,
                "kind": STATUS_RESULT_KIND,
                "branch_version": BRANCH_VERSION,
                "owner_scope": body.owner_scope,
                "operation_id": body.operation_id,
                "operation_kind": ADOPT_KIND,
                "status": "pending",
                "reason_code": "image_operation_pending",
                "receipt": null
            }));
        }
        if operation.state == "expired" {
            return Ok(status_unknown(
                &body.owner_scope,
                &body.operation_id,
                "image_operation_expired",
            ));
        }
        if operation.state == "failed" {
            return Ok(json!({
                "schema": V2_SCHEMA,
                "kind": STATUS_RESULT_KIND,
                "branch_version": BRANCH_VERSION,
                "owner_scope": body.owner_scope,
                "operation_id": body.operation_id,
                "operation_kind": ADOPT_KIND,
                "status": "failed",
                "reason_code": operation.failure.unwrap_or_else(|| "image_source_unavailable".to_string()),
                "receipt": null
            }));
        }
    }
    let state = load_film_state(&directory, &project_id, &enrollment)?;
    let floor = state
        .as_ref()
        .and_then(|state| state.get("state"))
        .and_then(|state| state.get("receipt_floor_at"))
        .and_then(Value::as_str);
    let issued: i64 = i64::from_str_radix(&body.operation_id[6..22], 16).unwrap_or(0);
    let floor_second = floor.map(epoch).unwrap_or(-1);
    if issued <= floor_second {
        Ok(status_unknown(
            &body.owner_scope,
            &body.operation_id,
            "image_operation_expired",
        ))
    } else {
        Ok(status_unknown(
            &body.owner_scope,
            &body.operation_id,
            "image_operation_unknown",
        ))
    }
}

fn status_unknown(owner: &str, operation_id: &str, reason: &str) -> Value {
    let status = if reason == "image_operation_expired" {
        "expired"
    } else {
        "unknown"
    };
    json!({
        "schema": V2_SCHEMA,
        "kind": STATUS_RESULT_KIND,
        "branch_version": BRANCH_VERSION,
        "owner_scope": owner,
        "operation_id": operation_id,
        "operation_kind": ADOPT_KIND,
        "status": status,
        "reason_code": reason,
        "receipt": null
    })
}

// --- inspect ------------------------------------------------------------------

pub async fn inspect(
    State(state): State<Arc<AppState>>,
    Json(body): Json<FilmImageInspectBody>,
) -> Response {
    if body.schema != "studio.image-operation/1"
        || body.kind != "film_image_inspect"
        || !valid_project_id(&body.project_id)
        || body
            .binding_id
            .as_deref()
            .is_some_and(|binding| !valid_binding(binding))
        || !valid_film_reference(&body.film_reference_id)
    {
        return error_envelope("caller_identity_invalid");
    }
    match inspect_sync(&state, &body) {
        Ok(value) => Json(value).into_response(),
        Err(code) => error_envelope(&code),
    }
}

fn inspect_sync(state: &AppState, body: &FilmImageInspectBody) -> Result<Value, String> {
    let directory = project_directory(state, &body.project_id)?;
    let enrollment = load_enrollment(&profile_home(state))?;
    let Some(film) = load_film_state(&directory, &body.project_id, &enrollment)? else {
        return Err("binding-missing".to_string());
    };
    let bindings = film
        .get("state")
        .and_then(|state| state.get("bindings"))
        .and_then(Value::as_array)
        .ok_or_else(|| "image_state_unavailable".to_string())?;
    let matches: Vec<&Value> = bindings
        .iter()
        .filter(|binding| {
            body.binding_id
                .as_deref()
                .is_none_or(|id| binding.get("binding_id").and_then(Value::as_str) == Some(id))
                && binding.get("film_reference_id").and_then(Value::as_str)
                    == Some(body.film_reference_id.as_str())
        })
        .collect();
    if matches.len() != 1 {
        return Err("binding-missing".to_string());
    }
    let binding = matches[0].clone();
    let active_id = binding
        .get("active_adoption_id")
        .and_then(Value::as_str)
        .ok_or_else(|| "image_state_unavailable".to_string())?;
    let active = binding
        .get("adoptions")
        .and_then(Value::as_array)
        .and_then(|adoptions| {
            adoptions.iter().find(|adoption| {
                adoption.get("adoption_id").and_then(Value::as_str) == Some(active_id)
            })
        })
        .cloned()
        .ok_or_else(|| "image_state_unavailable".to_string())?;
    let snapshot = active
        .get("snapshot")
        .cloned()
        .ok_or_else(|| "image_state_unavailable".to_string())?;
    let (availability, use_allowed) = current_availability(state, &active, &snapshot, &enrollment);
    Ok(json!({
        "schema": "studio.image-binding-inspect/1",
        "project_id": body.project_id,
        "bindings_revision": film.get("revision").cloned().unwrap_or(Value::from(0)),
        "binding": binding,
        "active_adoption": active,
        "snapshot": snapshot,
        "availability": availability,
        "use_allowed": use_allowed
    }))
}

fn current_availability(
    state: &AppState,
    adoption: &Value,
    snapshot: &Value,
    enrollment: &Enrollment,
) -> (&'static str, bool) {
    let context = adoption
        .get("source_context_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let work = adoption
        .get("source_work_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let revision = adoption
        .get("source_revision_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let current = load_snapshot_from(state, context, work, revision, enrollment, false);
    let current = match current {
        Ok(current) => current,
        Err(code) if code == "image_authorization_denied" => return ("denied", false),
        Err(_) => return ("missing", false),
    };
    if digest(&snapshot_identity(&current.value)) != digest(&snapshot_identity(snapshot)) {
        return ("changed", false);
    }
    let materials = current
        .value
        .get("materials")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if materials
        .iter()
        .any(|material| material.get("availability").and_then(Value::as_str) == Some("denied"))
    {
        return ("denied", false);
    }
    if materials
        .iter()
        .any(|material| material.get("availability").and_then(Value::as_str) == Some("missing"))
    {
        return ("missing", false);
    }
    ("available", true)
}

// --- unused -------------------------------------------------------------------

#[allow(dead_code)]
fn unused_operation_error(status: StatusCode) -> Response {
    status.into_response()
}
