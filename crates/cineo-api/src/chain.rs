//! `/api/projects/chain/*`: shot chains (`studio.shot-chain/1`), ported from
//! `core/dashboard/routes/projects/chain_1.py` and
//! `core/dashboard/studio_core/project_store.py`'s chain methods.
//!
//! One document per shot in the project's private state
//! (`state/chains/<chain_id>.json`); revisions are kept like the timeline and
//! `expected_revision` guards every write. The pure verbs live in
//! `cineo-chain`; this module gives them their effects: `set_guide` probes and
//! hashes the clip, `add_mark` / `move_mark` pull the full-size guide frame and
//! make it an owned Image picture through the import + stage path the Image
//! producer uses, and `bind_picture` takes an Image result. `status` is
//! computed on every answer, never stored.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use cineo_chain::document as D;
use cineo_chain::ops::{self, Env};
use cineo_chain::status;

use crate::{valid_project_id, AppState, GenerationSubmitBody, ProjectReferenceBody};

const DEFAULT_FPS: i64 = 24;
const LABEL_MAX: usize = 120;
const SCALAR_KEYS: &[&str] = &[
    "prompt",
    "duration_seconds",
    "seed",
    "aspect_ratio",
    "megapixels",
    "steps",
    "sampler_name",
    "scheduler",
];
const ASPECT_RATIOS: &[&str] = &[
    "21:9 (Ultrawide)",
    "16:9 (Widescreen)",
    "4:3 (Standard)",
    "1:1 (Square)",
    "3:4 (Portrait Standard)",
    "9:16 (Portrait Widescreen)",
];
const SAMPLERS: &[&str] = &["er_sde", "res_multistep", "euler"];
const SCHEDULERS: &[&str] = &["beta", "simple"];
const PROMPT_SENTINEL: &str = "__STUDIO_PROMPT__";

// --- requests -----------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChainListBody {
    project_ref: ProjectReferenceBody,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChainReadBody {
    project_ref: ProjectReferenceBody,
    chain_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChainApplyBody {
    project_ref: ProjectReferenceBody,
    #[serde(default)]
    chain_id: Option<String>,
    expected_revision: u64,
    ops: Vec<Value>,
    #[serde(default)]
    by: Option<String>,
    #[serde(default)]
    request_id: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChainPlanBody {
    project_ref: ProjectReferenceBody,
    chain_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChainShootBody {
    project_ref: ProjectReferenceBody,
    chain_id: String,
    expected_revision: u64,
    client_request_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChainMeasureBody {
    project_ref: ProjectReferenceBody,
    chain_id: String,
    studio_job_id: String,
}

// --- errors -------------------------------------------------------------------

fn is_known_error(code: &str) -> bool {
    matches!(
        code,
        "chain_conflict"
            | "request_id_reused"
            | "invalid_chain"
            | "invalid_op"
            | "chain_unknown"
            | "mark_unknown"
            | "mark_frame_taken"
            | "frame_outside_guide"
            | "no_guide"
            | "guide_unreadable"
            | "still_failed"
            | "picture_not_kept"
            | "step_unknown"
            | "invalid_step_args"
            | "not_supported"
            | "take_unknown"
            | "submit_failed"
            | "measure_unavailable"
            | "chain_unavailable"
    )
}

fn chain_error(error: &D::ChainError) -> Response {
    let code = if is_known_error(&error.code) {
        error.code.as_str()
    } else {
        "chain_unavailable"
    };
    let message = if code == "chain_unavailable" {
        "The chain is unavailable."
    } else {
        error.message.as_str()
    };
    Json(json!({"error": D::error_body(code, message, error.op_index)})).into_response()
}

// --- project and storage ------------------------------------------------------

fn project_directory(
    state: &AppState,
    reference: &ProjectReferenceBody,
) -> Result<(PathBuf, Value), D::ChainError> {
    if !valid_project_id(&reference.project_id) {
        return Err(D::ChainError::new(
            "chain_unknown",
            "The project is unavailable.",
        ));
    }
    let directory = match reference
        .directory
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        Some(directory) => PathBuf::from(directory),
        None => cineo_store::project::find_recent(&state.layout.home, &reference.project_id)
            .map_err(|error| D::ChainError::new(&error.code, &error.message))?,
    };
    let directory = std::fs::canonicalize(&directory).map_err(|_| {
        D::ChainError::new("chain_unavailable", "The project folder is unavailable")
    })?;
    cineo_store::project::read_project(&directory, Some(&reference.project_id))
        .map_err(|error| D::ChainError::new(&error.code, &error.message))?;
    let manifest: Value = std::fs::read_to_string(directory.join("project.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .ok_or_else(|| D::ChainError::new("chain_unavailable", "The chain is unavailable."))?;
    let mut manifest = manifest;
    manifest["approved_roots"] = json!(approved_roots(&directory, &manifest));
    Ok((directory, manifest))
}

fn approved_roots(directory: &Path, manifest: &Value) -> Vec<String> {
    let mut roots: Vec<String> = Vec::new();
    for root in manifest
        .get("approved_roots")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        let path = if root == "." {
            directory.to_path_buf()
        } else if Path::new(root).is_absolute() {
            PathBuf::from(root)
        } else {
            directory.join(root)
        };
        if let Some(path) = cineo_store::roots::canonical(&path.to_string_lossy()) {
            let path = path.to_string_lossy().to_string();
            if !roots.contains(&path) {
                roots.push(path);
            }
        }
    }
    let project = std::fs::canonicalize(directory).unwrap_or_else(|_| directory.to_path_buf());
    let project = project.to_string_lossy().to_string();
    if !roots.contains(&project) {
        roots.push(project);
    }
    roots
}

/// Only the manifest's approved folders may hold a guide; the operation's own
/// list can narrow but never widen them.
fn confined(path: &str, roots: &[String]) -> Result<PathBuf, ()> {
    if cineo_store::roots::remote_path_reason(path).is_some() {
        return Err(());
    }
    let path = std::fs::canonicalize(path).map_err(|_| ())?;
    if !path.is_file() {
        return Err(());
    }
    let inside = roots.iter().any(|root| {
        cineo_store::roots::canonical(root)
            .map(|root| path == root || path.starts_with(&root))
            .unwrap_or(false)
    });
    if inside {
        Ok(path)
    } else {
        Err(())
    }
}

fn chains_dir(directory: &Path, create: bool) -> Result<Option<PathBuf>, D::ChainError> {
    let chains = directory.join("state").join("chains");
    match std::fs::symlink_metadata(&chains) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(D::ChainError::new(
                    "invalid_chain",
                    "the chains folder is not a folder",
                ));
            }
            Ok(Some(chains))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if !create {
                return Ok(None);
            }
            let state = directory.join("state");
            std::fs::create_dir_all(&state).map_err(|_| {
                D::ChainError::new(
                    "chain_unavailable",
                    "the chains folder could not be created",
                )
            })?;
            std::fs::create_dir(&chains).map_err(|_| {
                D::ChainError::new(
                    "chain_unavailable",
                    "the chains folder could not be created",
                )
            })?;
            Ok(Some(chains))
        }
        Err(_) => Err(D::ChainError::new(
            "chain_unavailable",
            "the chains folder could not be created",
        )),
    }
}

fn read_envelope(
    chains: &Path,
    project_id: &str,
    chain_id: &str,
) -> Result<Option<Value>, D::ChainError> {
    let path = chains.join(format!("{chain_id}.json"));
    if !path.exists() {
        return Ok(None);
    }
    let raw = std::fs::read(&path)
        .map_err(|_| D::ChainError::new("invalid_chain", "the chain could not be read"))?;
    if raw.len() > D::MAX_BYTES {
        return Err(D::ChainError::new(
            "invalid_chain",
            "the chain document exceeds 4 MiB",
        ));
    }
    let value: Value = serde_json::from_slice(&raw)
        .map_err(|_| D::ChainError::new("chain_unavailable", "The chain is unavailable."))?;
    D::check_envelope(&value, project_id)?;
    Ok(Some(value))
}

fn read_requests(
    chains: &Path,
    project_id: &str,
    chain_id: &str,
) -> Result<Vec<Value>, D::ChainError> {
    let path = chains.join(format!("{chain_id}.requests.json"));
    if !path.exists() {
        return Ok(Vec::new());
    }
    let raw = std::fs::read(&path).map_err(|_| {
        D::ChainError::new("invalid_chain", "the kept chain requests are unreadable")
    })?;
    if raw.len() > D::REQUESTS_MAX_BYTES {
        return Err(D::ChainError::new(
            "chain_unavailable",
            "the kept chain requests exceed their size",
        ));
    }
    let value: Value = serde_json::from_slice(&raw).map_err(|_| {
        D::ChainError::new("invalid_chain", "the kept chain requests are unreadable")
    })?;
    D::check_requests(&value, project_id, chain_id)
}

fn write_bytes(path: &Path, data: &[u8], code: &str) -> Result<(), D::ChainError> {
    cineo_store::atomic_write(path, data, 0o600)
        .map_err(|_| D::ChainError::new(code, "the chain could not be saved"))
}

fn next_timestamp(previous: &str) -> String {
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    if now.as_str() > previous {
        return now;
    }
    chrono::DateTime::parse_from_rfc3339(previous)
        .map(|value| {
            (value + chrono::Duration::seconds(1))
                .format("%Y-%m-%dT%H:%M:%SZ")
                .to_string()
        })
        .unwrap_or(now)
}

fn now_timestamp() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

struct Written {
    envelope: Value,
    kept: Option<Value>,
}

#[allow(clippy::too_many_arguments)]
fn write_chain(
    directory: &Path,
    project_id: &str,
    chain_id: &str,
    expected_revision: u64,
    chain: Value,
    bindings: Value,
    take_inputs: Value,
    by: &str,
    reason: &str,
    request: Option<(String, String, Value)>,
) -> Result<Written, D::ChainError> {
    if reason.len() > D::REASON_MAX {
        return Err(D::ChainError::new(
            "invalid_chain",
            &format!(
                "reason must be text of at most {} characters",
                D::REASON_MAX
            ),
        ));
    }
    let chains = chains_dir(directory, true)?.expect("created chains folder");
    let current = read_envelope(&chains, project_id, chain_id)?;
    let revision = current
        .as_ref()
        .map(|envelope| {
            envelope
                .get("chain")
                .and_then(|chain| chain.get("revision"))
                .and_then(Value::as_u64)
                .unwrap_or(0)
        })
        .unwrap_or(0);
    if let Some((request_id, digest, _answer)) = &request {
        if let Some(kept) = read_requests(&chains, project_id, chain_id)?
            .into_iter()
            .find(|entry| entry.get("request_id").and_then(Value::as_str) == Some(request_id))
        {
            if kept.get("ops_sha256").and_then(Value::as_str) != Some(digest.as_str()) {
                return Err(D::ChainError::new(
                    "request_id_reused",
                    "this request_id already applied other ops",
                ));
            }
            return Ok(Written {
                envelope: Value::Null,
                kept: Some(kept),
            });
        }
    }
    if expected_revision != revision {
        return Err(D::ChainError::new(
            "chain_conflict",
            &format!("the chain is at revision {revision}"),
        ));
    }
    let stamp = match &current {
        None => now_timestamp(),
        Some(envelope) => next_timestamp(
            envelope
                .get("chain")
                .and_then(|chain| chain.get("updated_at"))
                .and_then(Value::as_str)
                .unwrap_or(""),
        ),
    };
    let mut saved = chain;
    saved["chain_id"] = Value::String(chain_id.to_string());
    saved["project_id"] = Value::String(project_id.to_string());
    saved["revision"] = Value::from(revision + 1);
    saved["updated_at"] = Value::String(stamp);
    saved["by"] = Value::String(by.to_string());
    let envelope = D::envelope(project_id, saved, bindings, take_inputs, reason);
    D::check_envelope(&envelope, project_id)?;
    let payload = D::payload(&envelope)?;
    write_bytes(
        &chains.join(format!("{chain_id}.json")),
        &payload,
        "chain_unavailable",
    )?;
    write_bytes(
        &chains.join(format!("{chain_id}.json.r{}", revision + 1)),
        &payload,
        "chain_unavailable",
    )?;
    prune_revisions(&chains, chain_id);
    if let Some((request_id, digest, answer)) = request {
        let mut entries: Vec<Value> = read_requests(&chains, project_id, chain_id)?
            .into_iter()
            .filter(|entry| {
                entry.get("request_id").and_then(Value::as_str) != Some(request_id.as_str())
            })
            .collect();
        let mut answer = answer;
        answer["revision"] = Value::from(revision + 1);
        let entry = json!({
            "request_id": request_id,
            "ops_sha256": digest,
            "revision": revision + 1,
            "answer": answer
        });
        entries.push(entry.clone());
        let payload = D::requests_payload(project_id, chain_id, &entries)?;
        write_bytes(
            &chains.join(format!("{chain_id}.requests.json")),
            &payload,
            "chain_unavailable",
        )?;
        return Ok(Written {
            envelope,
            kept: Some(entry),
        });
    }
    Ok(Written {
        envelope,
        kept: None,
    })
}

fn prune_revisions(chains: &Path, chain_id: &str) {
    let prefix = format!("{chain_id}.json.r");
    let mut revisions: Vec<(u64, PathBuf)> = std::fs::read_dir(chains)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            let number = name.strip_prefix(&prefix)?;
            if number.is_empty() || number.starts_with('0') {
                return None;
            }
            Some((number.parse().ok()?, entry.path()))
        })
        .collect();
    revisions.sort_by_key(|(number, _)| std::cmp::Reverse(*number));
    for (_, path) in revisions.into_iter().skip(D::KEEP_REVISIONS) {
        let _ = std::fs::remove_file(path);
    }
}

// --- status and support -------------------------------------------------------

fn step_manifest(target_id: Option<&str>) -> Option<Value> {
    let target_id = target_id?;
    cineo_contracts::video_steps()
        .as_array()
        .and_then(|steps| {
            steps
                .iter()
                .find(|step| step.get("id").and_then(Value::as_str) == Some(target_id))
        })
        .cloned()
}

fn chain_fps(chain: &Value) -> i64 {
    step_manifest(
        chain
            .get("step")
            .and_then(|step| step.get("target_id"))
            .and_then(Value::as_str),
    )
    .and_then(|step| {
        step.get("frame_grid")
            .and_then(|grid| grid.get("fps"))
            .and_then(Value::as_i64)
    })
    .unwrap_or(DEFAULT_FPS)
}

fn support_body(chain: &Value, manifest: &Value) -> Option<Value> {
    let step = chain.get("step").filter(|value| !value.is_null())?;
    let guide = chain.get("guide").filter(|value| !value.is_null())?;
    let marks = chain.get("marks").and_then(Value::as_array)?;
    if marks.is_empty() {
        return None;
    }
    let fps = chain_fps(chain);
    let step_manifest = step_manifest(step.get("target_id").and_then(Value::as_str));
    let mut sorted = marks.clone();
    sorted.sort_by_key(|mark| mark.get("frame").and_then(Value::as_i64).unwrap_or(0));
    let keyframes: Vec<Value> = sorted
        .iter()
        .map(|mark| {
            json!({
                "frame": D::shot_frame(
                    Some(guide),
                    mark.get("frame").and_then(Value::as_i64).unwrap_or(0),
                    fps,
                    0
                ),
                "source": mark.get("picture").and_then(|picture| picture.get("path")).cloned().unwrap_or(Value::Null)
            })
        })
        .collect();
    let motion_guide = if step_manifest
        .as_ref()
        .and_then(|step| step.get("motion_guide"))
        .is_some_and(|value| !value.is_null())
    {
        json!({"source": guide.get("path").cloned().unwrap_or(Value::Null), "offset_frame": 0})
    } else {
        Value::Null
    };
    Some(json!({
        "target_id": step.get("target_id").cloned().unwrap_or(Value::Null),
        "duration_seconds": step.get("args").and_then(|args| args.get("duration_seconds")).cloned().unwrap_or(Value::Null),
        "keyframes": keyframes,
        "motion_guide": motion_guide,
        "approved_roots": manifest.get("approved_roots").cloned().unwrap_or_else(|| json!([]))
    }))
}

fn chain_status(
    state: &AppState,
    envelope: &Value,
    manifest: &Value,
    check_support: bool,
) -> Value {
    let chain = envelope.get("chain").cloned().unwrap_or(Value::Null);
    let mut reasons = status::base_reasons(&chain);
    if check_support && reasons.is_empty() {
        if let Some(body) = support_body(&chain, manifest) {
            let prepared = cineo_store::roots::state_root(&state.layout.home, "prepared")
                .ok()
                .map(|root| root.join("prepared"));
            let support = crate::video_support::support_body(&body, prepared.as_deref());
            if let Some(items) = support.get("reasons").and_then(Value::as_array) {
                reasons.extend(
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string),
                );
            }
        }
    }
    status::compute(
        &chain,
        envelope.get("bindings").unwrap_or(&Value::Null),
        envelope.get("take_inputs").unwrap_or(&Value::Null),
        chain_fps(&chain),
        &reasons,
    )
}

// --- routes -------------------------------------------------------------------

fn validate_reference(body: &ProjectReferenceBody) -> Option<Response> {
    if !valid_project_id(&body.project_id) {
        return Some(crate::json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The chain request is invalid",
        ));
    }
    None
}

pub async fn list(State(state): State<Arc<AppState>>, Json(body): Json<ChainListBody>) -> Response {
    if let Some(response) = validate_reference(&body.project_ref) {
        return response;
    }
    match list_sync(&state, &body) {
        Ok(value) => Json(value).into_response(),
        Err(error) => chain_error(&error),
    }
}

fn list_sync(state: &AppState, body: &ChainListBody) -> Result<Value, D::ChainError> {
    let (directory, manifest) = project_directory(state, &body.project_ref)?;
    let project_id = &body.project_ref.project_id;
    let Some(chains) = chains_dir(&directory, false)? else {
        return Ok(json!({"chains": []}));
    };
    let mut names: Vec<String> = std::fs::read_dir(&chains)
        .map_err(|_| {
            D::ChainError::new("chain_unavailable", "the chains folder could not be read")
        })?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            let body = name.strip_suffix(".json")?;
            D::valid_chain_id(body).then(|| name.clone())
        })
        .collect();
    names.sort();
    let mut rows = Vec::new();
    for name in names {
        let chain_id = name.trim_end_matches(".json");
        let Some(envelope) = read_envelope(&chains, project_id, chain_id)? else {
            continue;
        };
        let chain = envelope.get("chain").cloned().unwrap_or(Value::Null);
        let computed = chain_status(state, &envelope, &manifest, false);
        let stale = computed
            .get("stale")
            .and_then(Value::as_array)
            .is_some_and(|stale| !stale.is_empty())
            || computed
                .get("marks")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .any(|mark| mark.get("picture_stale").and_then(Value::as_bool) == Some(true));
        rows.push(json!({
            "chain_id": chain.get("chain_id").cloned().unwrap_or(Value::Null),
            "shot_id": chain.get("shot_id").cloned().unwrap_or(Value::Null),
            "label": chain.get("label").cloned().unwrap_or(Value::Null),
            "revision": chain.get("revision").cloned().unwrap_or(Value::from(0)),
            "marks": chain.get("marks").and_then(Value::as_array).map(Vec::len).unwrap_or(0),
            "takes": chain.get("takes").and_then(Value::as_array).map(Vec::len).unwrap_or(0),
            "stale": stale
        }));
    }
    Ok(json!({"chains": rows}))
}

fn read_envelope_for(
    state: &AppState,
    reference: &ProjectReferenceBody,
    chain_id: &str,
) -> Result<(PathBuf, Value, Value), D::ChainError> {
    let (directory, manifest) = project_directory(state, reference)?;
    if !D::valid_chain_id(chain_id) {
        return Err(D::ChainError::new(
            "chain_unknown",
            "chain_id must be ch- and 8 hex digits",
        ));
    }
    let Some(chains) = chains_dir(&directory, false)? else {
        return Err(D::ChainError::new(
            "chain_unknown",
            &format!("no chain {chain_id} in this project"),
        ));
    };
    let envelope = read_envelope(&chains, &reference.project_id, chain_id)?.ok_or_else(|| {
        D::ChainError::new(
            "chain_unknown",
            &format!("no chain {chain_id} in this project"),
        )
    })?;
    Ok((directory, manifest, envelope))
}

pub async fn read(State(state): State<Arc<AppState>>, Json(body): Json<ChainReadBody>) -> Response {
    if let Some(response) = validate_reference(&body.project_ref) {
        return response;
    }
    if !valid_chain(&body.chain_id) {
        return invalid_chain_body();
    }
    match read_sync(&state, &body) {
        Ok(value) => Json(value).into_response(),
        Err(error) => chain_error(&error),
    }
}

fn valid_chain(value: &str) -> bool {
    D::valid_chain_id(value)
}

fn invalid_chain_body() -> Response {
    crate::json_error(
        StatusCode::UNPROCESSABLE_ENTITY,
        "invalid_request",
        "The chain request is invalid",
    )
}

fn read_sync(state: &AppState, body: &ChainReadBody) -> Result<Value, D::ChainError> {
    let (_directory, manifest, envelope) =
        read_envelope_for(state, &body.project_ref, &body.chain_id)?;
    let mut answer = envelope.get("chain").cloned().unwrap_or(Value::Null);
    answer["status"] = chain_status(state, &envelope, &manifest, true);
    Ok(answer)
}

pub async fn apply(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ChainApplyBody>,
) -> Response {
    if let Some(response) = validate_reference(&body.project_ref) {
        return response;
    }
    if body.ops.is_empty()
        || body.ops.len() > 200
        || body
            .chain_id
            .as_deref()
            .is_some_and(|value| !valid_chain(value))
        || body
            .request_id
            .as_deref()
            .is_some_and(|value| !D::valid_request_id(value))
        || body
            .by
            .as_deref()
            .is_some_and(|by| !matches!(by, "artist" | "hermes"))
        || body
            .reason
            .as_deref()
            .is_some_and(|reason| reason.len() > D::REASON_MAX)
    {
        return invalid_chain_body();
    }
    match apply_sync(&state, &body) {
        Ok(value) => Json(value).into_response(),
        Err(error) => chain_error(&error),
    }
}

fn apply_sync(state: &AppState, body: &ChainApplyBody) -> Result<Value, D::ChainError> {
    let (directory, manifest) = project_directory(state, &body.project_ref)?;
    let project_id = &body.project_ref.project_id;
    let creating = body.chain_id.is_none();
    let digest = body
        .request_id
        .as_ref()
        .map(|_| D::ops_sha256(&json!({"chain_id": body.chain_id, "ops": body.ops})));
    let mut chain_id = body.chain_id.clone();
    if body.request_id.is_some() && chain_id.is_none() {
        let digest = D::sha256_hex(
            format!(
                "{project_id}:{}",
                body.request_id.clone().unwrap_or_default()
            )
            .as_bytes(),
        );
        chain_id = Some(format!("ch-{}", &digest[..8]));
    }
    let chain_id = chain_id.unwrap_or_else(D::new_chain_id);
    if let (Some(request_id), Some(digest)) = (&body.request_id, &digest) {
        let chains = chains_dir(&directory, false)?;
        if let Some(chains) = chains {
            if let Some(kept) = read_requests(&chains, project_id, &chain_id)?
                .into_iter()
                .find(|entry| {
                    entry.get("request_id").and_then(Value::as_str) == Some(request_id.as_str())
                })
            {
                if kept.get("ops_sha256").and_then(Value::as_str) != Some(digest.as_str()) {
                    return Err(D::ChainError::new(
                        "request_id_reused",
                        "this request_id already applied other ops",
                    ));
                }
                let revision = kept.get("revision").and_then(Value::as_u64).unwrap_or(0);
                let envelope = read_chain_revision(&chains, project_id, &chain_id, revision)?;
                return Ok(json!({
                    "revision": revision,
                    "chain": envelope.get("chain").cloned().unwrap_or(Value::Null),
                    "status": chain_status(state, &envelope, &manifest, true),
                    "replayed": true
                }));
            }
        }
    }
    ops::check_ops(&body.ops, creating)?;
    let by = body.by.as_deref().unwrap_or("artist");
    let (chain, bindings, take_inputs, revision) = if creating {
        if read_envelope_maybe(&directory, project_id, &chain_id)?.is_some() {
            return Err(D::ChainError::new(
                "chain_conflict",
                &format!("the chain {chain_id} exists already"),
            ));
        }
        (
            D::new_chain(&chain_id, project_id, "Shot", None, &now_timestamp(), by),
            json!({}),
            json!({}),
            0,
        )
    } else {
        let (_directory, _manifest, envelope) =
            read_envelope_for(state, &body.project_ref, &chain_id)?;
        (
            envelope.get("chain").cloned().unwrap_or(Value::Null),
            envelope
                .get("bindings")
                .cloned()
                .unwrap_or_else(|| json!({})),
            envelope
                .get("take_inputs")
                .cloned()
                .unwrap_or_else(|| json!({})),
            envelope
                .get("chain")
                .and_then(|chain| chain.get("revision"))
                .and_then(Value::as_u64)
                .unwrap_or(0),
        )
    };
    if body.expected_revision != revision {
        return Err(D::ChainError::new(
            "chain_conflict",
            &format!("the chain is at revision {revision}"),
        ));
    }
    let env = ChainEnv {
        state,
        project_id,
        manifest: &manifest,
    };
    let (chain, bindings, _results) = ops::apply(&chain, &bindings, &body.ops, &env)?;
    let request = body.request_id.as_ref().map(|request_id| {
        (
            request_id.clone(),
            digest.clone().unwrap_or_default(),
            json!({}),
        )
    });
    let written = write_chain(
        &directory,
        project_id,
        &chain_id,
        revision,
        chain,
        bindings,
        take_inputs,
        by,
        body.reason.as_deref().unwrap_or(""),
        request,
    )?;
    if written.envelope.is_null() {
        let kept = written.kept.unwrap_or(Value::Null);
        let revision = kept.get("revision").and_then(Value::as_u64).unwrap_or(0);
        let chains = chains_dir(&directory, false)?
            .ok_or_else(|| D::ChainError::new("chain_unavailable", "The chain is unavailable."))?;
        let envelope = read_chain_revision(&chains, project_id, &chain_id, revision)?;
        return Ok(json!({
            "revision": revision,
            "chain": envelope.get("chain").cloned().unwrap_or(Value::Null),
            "status": chain_status(state, &envelope, &manifest, true),
            "replayed": true
        }));
    }
    let revision = written
        .envelope
        .get("chain")
        .and_then(|chain| chain.get("revision"))
        .cloned()
        .unwrap_or(Value::from(0));
    let mut answer = json!({
        "revision": revision,
        "chain": written.envelope.get("chain").cloned().unwrap_or(Value::Null),
        "status": chain_status(state, &written.envelope, &manifest, true)
    });
    if body.request_id.is_some() {
        answer["replayed"] = Value::Bool(false);
    }
    Ok(answer)
}

fn read_envelope_maybe(
    directory: &Path,
    project_id: &str,
    chain_id: &str,
) -> Result<Option<Value>, D::ChainError> {
    let Some(chains) = chains_dir(directory, false)? else {
        return Ok(None);
    };
    read_envelope(&chains, project_id, chain_id)
}

fn read_chain_revision(
    chains: &Path,
    project_id: &str,
    chain_id: &str,
    revision: u64,
) -> Result<Value, D::ChainError> {
    if revision < 1 {
        return Err(D::ChainError::new(
            "invalid_chain",
            "revision must be an integer >= 1",
        ));
    }
    let path = chains.join(format!("{chain_id}.json.r{revision}"));
    if !path.exists() {
        return Err(D::ChainError::new(
            "chain_unknown",
            &format!("revision {revision} of {chain_id} is not kept"),
        ));
    }
    let raw = std::fs::read(&path)
        .map_err(|_| D::ChainError::new("invalid_chain", "the chain could not be read"))?;
    let value: Value = serde_json::from_slice(&raw)
        .map_err(|_| D::ChainError::new("chain_unavailable", "The chain is unavailable."))?;
    D::check_envelope(&value, project_id)?;
    if value
        .get("chain")
        .and_then(|chain| chain.get("revision"))
        .and_then(Value::as_u64)
        != Some(revision)
    {
        return Err(D::ChainError::new(
            "invalid_chain",
            &format!(
                "{} holds revision {}",
                path.file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("chain"),
                value
                    .get("chain")
                    .and_then(|chain| chain.get("revision"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
            ),
        ));
    }
    Ok(value)
}

// --- plan ---------------------------------------------------------------------

struct Planned {
    answer: Value,
    chain: Value,
    directory: PathBuf,
    project_id: String,
}

fn plan_sync(
    state: &AppState,
    reference: &ProjectReferenceBody,
    chain_id: &str,
    client_request_id: Option<&str>,
) -> Result<Planned, D::ChainError> {
    let (directory, manifest, envelope) = read_envelope_for(state, reference, chain_id)?;
    let chain = envelope.get("chain").cloned().unwrap_or(Value::Null);
    let reasons = status::base_reasons(&chain);
    let body = support_body(&chain, &manifest);
    let prepared = cineo_store::roots::state_root(&state.layout.home, "prepared")
        .ok()
        .map(|root| root.join("prepared"));
    let mut support = if body.is_some() && reasons.is_empty() {
        crate::video_support::support_body(
            body.as_ref().unwrap_or(&Value::Null),
            prepared.as_deref(),
        )
    } else {
        json!({"supported": false, "reasons": reasons, "effective": null})
    };
    if !reasons.is_empty() && body.is_some() {
        support["supported"] = Value::Bool(false);
        let mut merged = reasons.clone();
        if let Some(items) = support.get("reasons").and_then(Value::as_array) {
            merged.extend(
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string),
            );
        }
        support["reasons"] = json!(merged);
    }
    let plan_id = client_request_id
        .map(ToString::to_string)
        .unwrap_or_else(|| {
            format!(
                "chain-{chain_id}-r{}",
                chain.get("revision").and_then(Value::as_u64).unwrap_or(0)
            )
        });
    let submit_args = if reasons.is_empty() {
        Some(submit_args(
            state,
            reference,
            &manifest,
            &chain,
            &plan_id,
            client_request_id.is_some(),
        )?)
    } else {
        None
    };
    Ok(Planned {
        answer: json!({
            "submit_args": submit_args,
            "support": support,
            "inputs_sha256": D::inputs_sha256(&chain, chain_fps(&chain))
        }),
        chain,
        directory,
        project_id: reference.project_id.clone(),
    })
}

fn output_folder(
    state: &AppState,
    reference: &ProjectReferenceBody,
    create: bool,
) -> Result<PathBuf, D::ChainError> {
    let (directory, manifest) = project_directory(state, reference)?;
    let (folder, default) = cineo_store::project::output_folder(
        &manifest,
        &directory,
        state_output(&directory).as_deref(),
    );
    let roots = approved_roots(&directory, &manifest);
    let allowed = default
        || roots.iter().any(|root| {
            cineo_store::roots::canonical(root)
                .map(|root| folder == root || folder.starts_with(&root))
                .unwrap_or(false)
        })
        || folder.starts_with(&directory);
    if !allowed {
        return Err(D::ChainError::new(
            "chain_unavailable",
            "The output folder is outside the project's approved folders.",
        ));
    }
    if create && !folder.exists() {
        std::fs::create_dir_all(&folder).map_err(|_| {
            D::ChainError::new("chain_unavailable", "The output folder is unavailable.")
        })?;
    }
    Ok(folder)
}

fn state_output(directory: &Path) -> Option<String> {
    let text = std::fs::read_to_string(directory.join("state").join("shoot.json")).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value
        .get("state")
        .and_then(|state| state.get("outputFolder"))
        .and_then(Value::as_str)
        .filter(|folder| !folder.trim().is_empty())
        .map(ToString::to_string)
}

fn take_name(
    state: &AppState,
    reference: &ProjectReferenceBody,
    manifest: &Value,
    client_request_id: &str,
    reserve: bool,
) -> Result<String, D::ChainError> {
    if reserve {
        if let Some(row) =
            cineo_generation::find_job_by_client_request_id(&state.layout.home, client_request_id)
        {
            if !row.requested_basename.is_empty() {
                return Ok(row.requested_basename);
            }
        }
    }
    let (directory, _manifest) = project_directory(state, reference)?;
    let folder = output_folder(state, reference, reserve)?;
    let project_name = manifest
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("Project");
    let now = chrono::Local::now();
    let name = if reserve {
        cineo_store::naming::name_for(
            &directory,
            Some(&folder),
            project_name,
            "video",
            None,
            None,
            now,
            ".mp4",
        )
    } else {
        cineo_store::naming::preview(
            &directory,
            Some(&folder),
            project_name,
            "video",
            None,
            now,
            ".mp4",
            None,
        )
    };
    Ok(name)
}

fn submit_args(
    state: &AppState,
    reference: &ProjectReferenceBody,
    manifest: &Value,
    chain: &Value,
    client_request_id: &str,
    reserve: bool,
) -> Result<Value, D::ChainError> {
    let step = chain.get("step").cloned().unwrap_or(Value::Null);
    let guide = chain.get("guide").cloned().unwrap_or(Value::Null);
    let fps = chain_fps(chain);
    let mut args = step
        .get("args")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut marks: Vec<Value> = chain
        .get("marks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    marks.sort_by_key(|mark| mark.get("frame").and_then(Value::as_i64).unwrap_or(0));
    args.insert(
        "keyframes".to_string(),
        Value::Array(
            marks
                .iter()
                .map(|mark| {
                    json!({
                        "source": mark.get("picture").and_then(|picture| picture.get("path")).cloned().unwrap_or(Value::Null),
                        "frame": D::shot_frame(
                            Some(&guide),
                            mark.get("frame").and_then(Value::as_i64).unwrap_or(0),
                            fps,
                            0
                        )
                    })
                })
                .collect(),
        ),
    );
    let step_manifest = step_manifest(step.get("target_id").and_then(Value::as_str));
    if step_manifest
        .as_ref()
        .and_then(|step| step.get("motion_guide"))
        .is_some_and(|value| !value.is_null())
    {
        args.insert(
            "control_video".to_string(),
            guide.get("path").cloned().unwrap_or(Value::Null),
        );
    }
    let roots = manifest
        .get("approved_roots")
        .cloned()
        .unwrap_or_else(|| json!([]));
    let folder = output_folder(state, reference, true)?;
    let basename = take_name(state, reference, manifest, client_request_id, reserve)?;
    Ok(json!({
        "schema": "studio.generation-request/1",
        "provider_id": step_manifest.as_ref().and_then(|step| step.get("provider_id")).cloned().unwrap_or(Value::Null),
        "target_id": step.get("target_id").cloned().unwrap_or(Value::Null),
        "client_request_id": client_request_id,
        "args": Value::Object(args),
        "save_to": folder.to_string_lossy(),
        "requested_basename": basename,
        "approved_roots": roots,
        "project_id": reference.project_id,
        "project_ref": {"project_id": reference.project_id}
    }))
}

pub async fn plan(State(state): State<Arc<AppState>>, Json(body): Json<ChainPlanBody>) -> Response {
    if let Some(response) = validate_reference(&body.project_ref) {
        return response;
    }
    if !valid_chain(&body.chain_id) {
        return invalid_chain_body();
    }
    match plan_sync(&state, &body.project_ref, &body.chain_id, None) {
        Ok(plan) => Json(plan.answer).into_response(),
        Err(error) => chain_error(&error),
    }
}

// --- shoot --------------------------------------------------------------------

pub async fn shoot(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ChainShootBody>,
) -> Response {
    if let Some(response) = validate_reference(&body.project_ref) {
        return response;
    }
    if !valid_chain(&body.chain_id)
        || body.expected_revision < 1
        || !(8..=128).contains(&body.client_request_id.len())
        || !body
            .client_request_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b':' | b'-'))
    {
        return invalid_chain_body();
    }
    match shoot_sync(&state, &body).await {
        Ok(value) => Json(value).into_response(),
        Err(error) => chain_error(&error),
    }
}

async fn shoot_sync(state: &AppState, body: &ChainShootBody) -> Result<Value, D::ChainError> {
    let plan = plan_sync(
        state,
        &body.project_ref,
        &body.chain_id,
        Some(&body.client_request_id),
    )?;
    let chain = plan.chain.clone();
    let existing = if plan
        .answer
        .get("submit_args")
        .is_some_and(|value| !value.is_null())
    {
        cineo_generation::find_job_by_client_request_id(&state.layout.home, &body.client_request_id)
    } else {
        None
    };
    if let Some(row) = existing {
        if let Some(recorded) = chain
            .get("takes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|take| {
                take.get("studio_job_id").and_then(Value::as_str)
                    == Some(row.studio_job_id.as_str())
            })
        {
            return Ok(json!({
                "revision": chain.get("revision").cloned().unwrap_or(Value::from(0)),
                "studio_job_id": recorded.get("studio_job_id").cloned().unwrap_or(Value::Null),
                "inputs_sha256": recorded.get("inputs_sha256").cloned().unwrap_or(Value::Null),
                "replayed": true
            }));
        }
    }
    if body.expected_revision != chain.get("revision").and_then(Value::as_u64).unwrap_or(0) {
        return Err(D::ChainError::new(
            "chain_conflict",
            &format!(
                "the chain is at revision {}",
                chain.get("revision").and_then(Value::as_u64).unwrap_or(0)
            ),
        ));
    }
    let support = plan.answer.get("support").cloned().unwrap_or(Value::Null);
    if support.get("supported").and_then(Value::as_bool) != Some(true) {
        let reasons: Vec<String> = support
            .get("reasons")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(ToString::to_string)
            .collect();
        let message = if reasons.is_empty() {
            "The shot cannot be shot now.".to_string()
        } else {
            reasons.join(" ")
        };
        let mut error = D::error_body("not_supported", &message, None);
        error["reasons"] = json!(reasons);
        return Ok(json!({"error": error}));
    }
    let submit_args = plan
        .answer
        .get("submit_args")
        .cloned()
        .filter(|value| !value.is_null())
        .ok_or_else(|| D::ChainError::new("submit_failed", "the submit was refused"))?;
    let request: GenerationSubmitBody = serde_json::from_value(submit_args)
        .map_err(|_| D::ChainError::new("submit_failed", "the submit was refused"))?;
    let answer = crate::submit_generation(state, request).await;
    let status = answer.status();
    let body: Value = if status.is_success() {
        let bytes = axum::body::to_bytes(answer.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap_or_default();
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    } else {
        let bytes = axum::body::to_bytes(answer.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap_or_default();
        let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        let message = value
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("the submit was refused");
        let mut error = D::error_body("submit_failed", message, None);
        error["reason_code"] = value.get("reason_code").cloned().unwrap_or(Value::Null);
        return Ok(json!({"error": error}));
    };
    let job_id = body
        .get("details")
        .and_then(|details| details.get("id"))
        .and_then(Value::as_str);
    let Some(job_id) = job_id else {
        let message = body
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("the submit was refused");
        let mut error = D::error_body("submit_failed", message, None);
        error["reason_code"] = body.get("reason_code").cloned().unwrap_or(Value::Null);
        return Ok(json!({"error": error}));
    };
    let written = record_take(state, &plan, job_id)?;
    let take = written
        .get("chain")
        .and_then(|chain| chain.get("takes"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|take| take.get("studio_job_id").and_then(Value::as_str) == Some(job_id))
        .cloned()
        .unwrap_or(Value::Null);
    Ok(json!({
        "revision": written.get("chain").and_then(|chain| chain.get("revision")).cloned().unwrap_or(Value::from(0)),
        "studio_job_id": job_id,
        "inputs_sha256": take.get("inputs_sha256").cloned().unwrap_or(Value::Null)
    }))
}

fn record_take(
    state: &AppState,
    plan: &Planned,
    studio_job_id: &str,
) -> Result<Value, D::ChainError> {
    let chains = chains_dir(&plan.directory, false)?
        .ok_or_else(|| D::ChainError::new("chain_unavailable", "The chain is unavailable."))?;
    let chain_id = plan
        .chain
        .get("chain_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let envelope = read_envelope(&chains, &plan.project_id, chain_id)?.ok_or_else(|| {
        D::ChainError::new(
            "chain_unknown",
            &format!("no chain {chain_id} in this project"),
        )
    })?;
    let mut chain = envelope.get("chain").cloned().unwrap_or(Value::Null);
    if chain
        .get("takes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|take| take.get("studio_job_id").and_then(Value::as_str) == Some(studio_job_id))
    {
        return Ok(envelope);
    }
    let fps = chain_fps(&plan.chain);
    let take_inputs_source = D::take_record(&plan.chain, fps);
    if let Some(takes) = chain.get_mut("takes").and_then(Value::as_array_mut) {
        takes.push(json!({
            "studio_job_id": studio_job_id,
            "inputs_sha256": D::inputs_sha256(&plan.chain, fps),
            "made_at": now_timestamp(),
            "camera": null
        }));
    }
    let mut take_inputs = envelope
        .get("take_inputs")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    take_inputs.insert(studio_job_id.to_string(), take_inputs_source);
    let revision = chain.get("revision").and_then(Value::as_u64).unwrap_or(0);
    let written = write_chain(
        &plan.directory,
        &plan.project_id,
        chain_id,
        revision,
        chain,
        envelope
            .get("bindings")
            .cloned()
            .unwrap_or_else(|| json!({})),
        Value::Object(take_inputs),
        "artist",
        "take recorded",
        None,
    )?;
    let _ = state;
    Ok(written.envelope)
}

// --- measure ------------------------------------------------------------------

pub async fn measure(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ChainMeasureBody>,
) -> Response {
    if let Some(response) = validate_reference(&body.project_ref) {
        return response;
    }
    if !valid_chain(&body.chain_id)
        || body.studio_job_id.is_empty()
        || body.studio_job_id.len() > 120
    {
        return invalid_chain_body();
    }
    match measure_sync(&state, &body) {
        Ok(value) => Json(value).into_response(),
        Err(error) => chain_error(&error),
    }
}

fn measure_sync(state: &AppState, body: &ChainMeasureBody) -> Result<Value, D::ChainError> {
    let (_directory, _manifest, envelope) =
        read_envelope_for(state, &body.project_ref, &body.chain_id)?;
    let chain = envelope.get("chain").cloned().unwrap_or(Value::Null);
    let take = chain
        .get("takes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|take| {
            take.get("studio_job_id").and_then(Value::as_str) == Some(body.studio_job_id.as_str())
        });
    if take.is_none() {
        return Err(D::ChainError::new(
            "take_unknown",
            &format!("{} is not a take of this chain", body.studio_job_id),
        ));
    }
    if chain.get("guide").is_none_or(Value::is_null) {
        return Err(D::ChainError::new(
            "no_guide",
            "the chain has no guide to compare with",
        ));
    }
    // The camera measure runs in the optional scene engine (OpenCV) and is not
    // ported; the chain still answers with its own refusal envelope.
    Err(D::ChainError::new(
        "measure_unavailable",
        "The camera measure is unavailable on this machine.",
    ))
}

// --- the chain env ------------------------------------------------------------

struct ChainEnv<'a> {
    state: &'a AppState,
    project_id: &'a str,
    manifest: &'a Value,
}

impl ChainEnv<'_> {
    fn manifest_roots(&self) -> Vec<String> {
        self.manifest
            .get("approved_roots")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(ToString::to_string)
            .collect()
    }

    fn stored_guide(&self, guide: &Value) -> Result<PathBuf, D::ChainError> {
        let Some(path) = guide.get("path").and_then(Value::as_str) else {
            return Err(D::ChainError::new(
                "guide_unreadable",
                "the guide is missing or outside the project's approved folders",
            ));
        };
        confined(path, &self.manifest_roots()).map_err(|_| {
            D::ChainError::new(
                "guide_unreadable",
                "the guide is missing or outside the project's approved folders",
            )
        })
    }

    fn stage(&self, job_id: &str) -> Result<Value, D::ChainError> {
        let Some(picture) = cineo_media::picture(&self.state.layout.home, job_id) else {
            return Err(D::ChainError::new(
                "still_failed",
                "the picture could not be prepared for the shot",
            ));
        };
        let data = std::fs::read(&picture.path).map_err(|_| {
            D::ChainError::new(
                "still_failed",
                "the picture could not be prepared for the shot",
            )
        })?;
        let sha = D::sha256_hex(&data);
        let suffix = match picture.mime_type.as_str() {
            "image/png" => ".png",
            "image/jpeg" => ".jpg",
            "image/webp" => ".webp",
            _ => {
                return Err(D::ChainError::new(
                    "still_failed",
                    "Only PNG, JPEG or WebP pictures can open a clip.",
                ))
            }
        };
        let folder = cineo_store::roots::state_root(&self.state.layout.home, "prepared")
            .map_err(|_| {
                D::ChainError::new("chain_unavailable", "The prepared cache is unavailable.")
            })?
            .join("prepared")
            .join("opening-frames");
        std::fs::create_dir_all(&folder).map_err(|_| {
            D::ChainError::new("chain_unavailable", "The prepared cache is unavailable.")
        })?;
        let target = folder.join(format!("{sha}{suffix}"));
        if !target.is_file() {
            cineo_store::atomic_write(&target, &data, 0o600).map_err(|_| {
                D::ChainError::new(
                    "still_failed",
                    "the picture could not be prepared for the shot",
                )
            })?;
        }
        Ok(json!({
            "image_job_id": job_id,
            "path": target.to_string_lossy(),
            "sha256": sha
        }))
    }
}

impl Env for ChainEnv<'_> {
    fn probe_guide(&self, path: &str, approved_roots: &[String]) -> Result<Value, D::ChainError> {
        let file = confined(path, approved_roots).map_err(|_| {
            D::ChainError::new(
                "guide_unreadable",
                "the guide is missing or outside the project's approved folders",
            )
        })?;
        confined(&file.to_string_lossy(), &self.manifest_roots()).map_err(|_| {
            D::ChainError::new(
                "guide_unreadable",
                "the guide is missing or outside the project's approved folders",
            )
        })?;
        let facts = cineo_media::probe::probe_video_facts(&file).map_err(|_| {
            D::ChainError::new(
                "guide_unreadable",
                &format!(
                    "{} cannot be read as a video",
                    file.file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("The guide")
                ),
            )
        })?;
        let data = std::fs::read(&file)
            .map_err(|_| D::ChainError::new("guide_unreadable", "the guide could not be read"))?;
        let sha = D::sha256_hex(&data);
        let rate = facts.get("rate").cloned().unwrap_or(Value::Null);
        let num = rate.get("num").and_then(Value::as_i64).unwrap_or(1) as f64;
        let den = rate.get("den").and_then(Value::as_i64).unwrap_or(1) as f64;
        let fps = ((num / den) * 1_000_000.0).round() / 1_000_000.0;
        let label: String = file
            .file_stem()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default()
            .chars()
            .take(LABEL_MAX)
            .collect();
        let label = if label.is_empty() {
            "Guide".to_string()
        } else {
            label
        };
        Ok(json!({
            "path": file.to_string_lossy(),
            "media_id": format!("file:{sha}"),
            "sha256": sha,
            "fps": fps,
            "frames": facts.get("frames").cloned().unwrap_or(Value::from(1)),
            "width": facts.get("width").cloned().unwrap_or(Value::Null),
            "height": facts.get("height").cloned().unwrap_or(Value::Null),
            "label": label
        }))
    }

    fn pull_still(&self, guide: &Value, frame: i64) -> Result<Value, D::ChainError> {
        let stored = self.stored_guide(guide)?;
        let data = std::fs::read(&stored).map_err(|_| {
            D::ChainError::new("still_failed", "the guide file changed since it was set")
        })?;
        if D::sha256_hex(&data) != guide.get("sha256").and_then(Value::as_str).unwrap_or("") {
            return Err(D::ChainError::new(
                "still_failed",
                "the guide file changed since it was set",
            ));
        }
        let temporary = tempfile::Builder::new()
            .prefix("chain-still-")
            .suffix(".png")
            .tempfile()
            .map_err(|_| D::ChainError::new("still_failed", "the still could not be written"))?;
        let output = std::process::Command::new(cineo_media::probe::locate("ffmpeg"))
            .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
            .arg(&stored)
            .args([
                "-vf",
                &format!("select=eq(n\\,{frame})"),
                "-fps_mode",
                "passthrough",
                "-frames:v",
                "1",
            ])
            .arg(temporary.path())
            .output();
        let image = match output {
            Ok(output) if output.status.success() => {
                std::fs::read(temporary.path()).unwrap_or_default()
            }
            _ => Vec::new(),
        };
        if image.is_empty() {
            return Err(D::ChainError::new(
                "still_failed",
                &format!("frame {frame} of the guide could not be read"),
            ));
        }
        let operation_id = format!("imgop_{}", hex::encode(random_bytes(16)));
        let file_name = format!(
            "{} frame {frame}.png",
            guide
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("Guide")
        );
        let owner = format!("film_owner:{}", self.project_id);
        let (job, _replayed) = cineo_media::import_image(
            &self.state.layout.home,
            &owner,
            &operation_id,
            &image,
            &file_name,
        )
        .map_err(|error| D::ChainError::new("still_failed", &error.message))?;
        self.stage(&job.image_producer_job_id)
    }

    fn kept_picture(&self, image_job_id: &str) -> Result<Value, D::ChainError> {
        let owner = format!("film_owner:{}", self.project_id);
        let picture = cineo_media::picture(&self.state.layout.home, image_job_id)
            .filter(|picture| picture.owner_scope == owner)
            .filter(|picture| picture.path.is_file())
            .ok_or_else(|| {
                D::ChainError::new(
                    "picture_not_kept",
                    &format!("{image_job_id} is not a kept picture of this project"),
                )
            })?;
        Ok(json!({
            "image_job_id": picture.image_producer_job_id,
            "path": picture.path.to_string_lossy(),
            "sha256": picture.sha256
        }))
    }

    fn check_step(&self, target_id: &str, args: &Value) -> Result<Value, D::ChainError> {
        if step_manifest(Some(target_id)).is_none() {
            return Err(D::ChainError::new(
                "step_unknown",
                &format!("{target_id:?} is not a video step a chain can use"),
            ));
        }
        let Some(object) = args.as_object() else {
            return Err(D::ChainError::new(
                "invalid_step_args",
                "step args are exactly prompt, duration_seconds, seed, aspect_ratio, megapixels, steps, sampler_name, scheduler",
            ));
        };
        let names: BTreeSet<&str> = object.keys().map(String::as_str).collect();
        let wanted: BTreeSet<&str> = SCALAR_KEYS.iter().copied().collect();
        if names != wanted {
            return Err(D::ChainError::new(
                "invalid_step_args",
                &format!("step args are exactly {}", SCALAR_KEYS.join(", ")),
            ));
        }
        validate_step_args(object)?;
        Ok(args.clone())
    }
}

fn validate_step_args(args: &Map<String, Value>) -> Result<(), D::ChainError> {
    let fail = |message: &str| D::ChainError::new("invalid_step_args", message);
    let prompt = args.get("prompt").and_then(Value::as_str).unwrap_or("");
    if prompt.trim().is_empty() || prompt.contains(PROMPT_SENTINEL) {
        return Err(fail("prompt must contain text"));
    }
    let duration = args.get("duration_seconds").and_then(Value::as_i64);
    if !matches!(duration, Some(4..=15)) {
        return Err(fail("duration_seconds must be a whole number from 4 to 15"));
    }
    let seed = args.get("seed").and_then(Value::as_i64);
    if !matches!(seed, Some(0..=4_294_967_295)) {
        return Err(fail("seed must be a whole number from 0 to 4294967295"));
    }
    let aspect = args.get("aspect_ratio").and_then(Value::as_str);
    if !aspect.is_some_and(|aspect| ASPECT_RATIOS.contains(&aspect)) {
        return Err(fail("aspect_ratio is not an approved preset"));
    }
    let megapixels = args.get("megapixels").and_then(Value::as_f64);
    if !megapixels.is_some_and(|value| {
        [0.4, 0.5, 0.98, 1.0]
            .iter()
            .any(|accepted| (value - accepted).abs() < 1e-9)
    }) {
        return Err(fail("megapixels is not an approved size"));
    }
    let steps = args.get("steps").and_then(Value::as_i64);
    if !matches!(steps, Some(1..=100)) {
        return Err(fail("steps must be a whole number from 1 to 100"));
    }
    if !args
        .get("sampler_name")
        .and_then(Value::as_str)
        .is_some_and(|name| SAMPLERS.contains(&name))
    {
        return Err(fail("sampler_name is not an approved preset"));
    }
    if !args
        .get("scheduler")
        .and_then(Value::as_str)
        .is_some_and(|name| SCHEDULERS.contains(&name))
    {
        return Err(fail("scheduler is not an approved preset"));
    }
    Ok(())
}

fn random_bytes(count: usize) -> Vec<u8> {
    use rand::RngCore;
    let mut buffer = vec![0_u8; count];
    rand::rng().fill_bytes(&mut buffer);
    buffer
}
