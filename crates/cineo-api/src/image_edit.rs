#![allow(clippy::result_large_err)]

//! `/api/image/edit`: model-agnostic area edits.
//!
//! Ported from `core/dashboard/routes/image/edit_1.py` and
//! `core/dashboard/routes/image/edit_result_1.py`: request validation, the
//! owned picture, the on-disk record, per-variant ledger state, the built
//! result with its cache, and the per-family capability answer.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine as _;
use serde_json::{json, Map, Value};

use crate::image_edit_contract::{self as contract, EditRequestError};
use crate::image_edit_service::{self as service, EditServiceError};
use crate::image_edit_store as store;
use crate::image_state;
use crate::AppState;

const RESULT_CACHE_MAX: usize = 16;
const RESULT_WAIT_SECONDS: u64 = 40;

fn json_error(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": message}})),
    )
        .into_response()
}

fn invalid_project() -> Response {
    json_error(
        StatusCode::UNPROCESSABLE_ENTITY,
        "invalid_project",
        "Project request is invalid",
    )
}

fn edit_error(status: StatusCode, error: &EditRequestError) -> Response {
    (status, Json(error.body())).into_response()
}

fn refusal(error: EditRequestError) -> Response {
    edit_error(StatusCode::UNPROCESSABLE_ENTITY, &error)
}

fn service_error(error: EditServiceError) -> Response {
    let status = match error.code.as_str() {
        "inpaint_engine_missing" => StatusCode::SERVICE_UNAVAILABLE,
        "inpaint_engine_failed" => StatusCode::BAD_GATEWAY,
        _ => StatusCode::UNPROCESSABLE_ENTITY,
    };
    json_error(status, &error.code, &error.message)
}

fn picture_unknown() -> Response {
    json_error(
        StatusCode::NOT_FOUND,
        "picture_unknown",
        "The picture is unknown",
    )
}

fn edit_unknown() -> Response {
    json_error(StatusCode::NOT_FOUND, "edit_unknown", "The edit is unknown")
}

fn valid_owner_scope(value: &str) -> bool {
    if value == "film_owner:scratch" {
        return true;
    }
    let Some(project) = value.strip_prefix("film_owner:prj_") else {
        return false;
    };
    project.len() == 32
        && project
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_operation_id(value: &str) -> bool {
    value.len() == 38
        && value.starts_with("imgop_")
        && value[6..]
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_revision_id(value: &str) -> bool {
    value.len() == 39
        && value.starts_with("imgrev_")
        && value[7..]
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_bridge_action(value: &str) -> bool {
    value.len() == 36
        && value.starts_with("act_")
        && value[4..]
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_sha256(value: &str) -> bool {
    contract::valid_hex(value, 64)
}

fn owned_job(home: &Path, owner_scope: &str, job_id: &str) -> Option<Value> {
    let job = cineo_media::job(home, job_id)?;
    (cineo_media::job_owner(home, &job).as_deref() == Some(owner_scope)).then_some(job)
}

fn revision_job_id(home: &Path, owner_scope: &str, revision_id: &str) -> Option<String> {
    let contexts = image_state::contexts(home, owner_scope).ok()?;
    for context in contexts {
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
                let Some(selected) = revision.get("selected_artifact").and_then(Value::as_str)
                else {
                    continue;
                };
                let generated = revision
                    .pointer("/content/alternatives")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .find(|item| {
                        item.get("origin").and_then(Value::as_str) == Some("generated")
                            && item.get("material_id").and_then(Value::as_str) == Some(selected)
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

#[derive(Debug, Default)]
struct SourceSpec {
    job_id: Option<String>,
    revision_id: Option<String>,
    sha256: Option<String>,
}

fn source_spec(value: Option<&Value>) -> Option<SourceSpec> {
    let value = value?.as_object()?;
    let mut out = SourceSpec::default();
    for (key, slot, validate) in [
        (
            "image_producer_job_id",
            &mut out.job_id,
            valid_job_id as fn(&str) -> bool,
        ),
        ("revision_id", &mut out.revision_id, valid_revision_id),
        ("sha256", &mut out.sha256, valid_sha256),
    ] {
        let Some(value) = value.get(key) else {
            continue;
        };
        if value.is_null() {
            continue;
        }
        let text = value.as_str()?;
        if !validate(text) {
            return None;
        }
        *slot = Some(text.to_string());
    }
    Some(out)
}

fn valid_job_id(value: &str) -> bool {
    value.len() == 39
        && value.starts_with("imgjob_")
        && value[7..]
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

struct MaskSpec {
    png_b64: String,
    sha256: Option<String>,
}

fn mask_spec(value: Option<&Value>) -> Option<Option<MaskSpec>> {
    let Some(value) = value else {
        return Some(None);
    };
    if value.is_null() {
        return Some(None);
    }
    let value = value.as_object()?;
    let png_b64 = value.get("png_b64")?.as_str()?;
    if !(8..=48 * 1024 * 1024).contains(&png_b64.len()) {
        return None;
    }
    let sha256 = match value.get("sha256") {
        None => None,
        Some(sha) if sha.is_null() => None,
        Some(sha) => {
            let sha = sha.as_str()?;
            if !valid_sha256(sha) {
                return None;
            }
            Some(sha.to_string())
        }
    };
    Some(Some(MaskSpec {
        png_b64: png_b64.to_string(),
        sha256,
    }))
}

fn decode_mask(spec: &MaskSpec) -> Result<Vec<u8>, Response> {
    base64::engine::general_purpose::STANDARD
        .decode(&spec.png_b64)
        .map_err(|_| {
            json_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_mask",
                "The selection mask is not valid base64",
            )
        })
        .and_then(|data| {
            if let Some(expected) = &spec.sha256 {
                if contract::text_hash(&data) != *expected {
                    return Err(json_error(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "mask_hash_mismatch",
                        "The selection mask does not match its fingerprint",
                    ));
                }
            }
            Ok(data)
        })
}

fn decode_base(spec: &MaskSpec) -> Result<Vec<u8>, Response> {
    base64::engine::general_purpose::STANDARD
        .decode(&spec.png_b64)
        .map_err(|_| {
            json_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_base",
                "The light base is not valid base64",
            )
        })
        .and_then(|data| {
            if let Some(expected) = &spec.sha256 {
                if contract::text_hash(&data) != *expected {
                    return Err(json_error(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "invalid_base",
                        "The base must match its fingerprint",
                    ));
                }
            }
            Ok(data)
        })
}

fn read_published(home: &Path, job_id: &str) -> Option<(Vec<u8>, Value)> {
    let picture = cineo_media::picture(home, job_id)?;
    // The recorded path is always derived from a content hash; verify both
    // that it stays inside the profile and that the bytes are the ones named.
    let path = std::fs::canonicalize(&picture.path).ok()?;
    let profile = std::fs::canonicalize(home).ok()?;
    if !path.starts_with(&profile) {
        return None;
    }
    let data = std::fs::read(&path).ok()?;
    if !picture.sha256.is_empty() && contract::text_hash(&data) != picture.sha256 {
        return None;
    }
    let artifact = cineo_media::job(home, job_id)?.get("artifact").cloned()?;
    Some((data, artifact))
}

async fn refresh_jobs(state: &AppState, record: &Value) {
    let Some(variants) = record.get("variants").and_then(Value::as_array) else {
        return;
    };
    let origin = state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
    let Ok(client) = cineo_generation::ComfyClient::new(&origin) else {
        return;
    };
    for member in variants {
        let Some(job_id) = member.get("image_producer_job_id").and_then(Value::as_str) else {
            continue;
        };
        let Some(job) = cineo_media::job(&state.layout.home, job_id) else {
            continue;
        };
        let job_state = job.get("state").and_then(Value::as_str).unwrap_or("queued");
        if matches!(
            job_state,
            "published" | "failed" | "cancelled" | "quarantined"
        ) {
            continue;
        }
        let Some(prompt_id) = job
            .get("provider")
            .and_then(|provider| provider.get("prompt_id"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let Ok(history) = client.history(prompt_id).await else {
            continue;
        };
        let Some(entry) = history.get(prompt_id) else {
            continue;
        };
        let completed = entry
            .get("status")
            .and_then(|status| status.get("completed"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let failed = entry
            .get("status")
            .and_then(|status| status.get("status_str"))
            .and_then(Value::as_str)
            == Some("error");
        if completed && failed {
            let _ = cineo_generation::mark_image_job_failed(
                &state.layout.home,
                job_id,
                "execution_failed",
            );
        } else if completed {
            let Some(output) = crate::comfy_output(&history, prompt_id) else {
                let _ = cineo_generation::mark_image_job_failed(
                    &state.layout.home,
                    job_id,
                    "output_invalid",
                );
                continue;
            };
            match client.view(&output).await {
                Ok(bytes) => {
                    let _ = cineo_generation::publish_image_job(&state.layout.home, job_id, &bytes);
                }
                Err(error) => {
                    let _ = cineo_generation::mark_image_job_failed(
                        &state.layout.home,
                        job_id,
                        &error.code,
                    );
                }
            }
        }
    }
}

fn now_ms() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0)
}

fn engine_label(state: &AppState) -> String {
    let origin = state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
    reqwest::Url::parse(origin.trim())
        .ok()
        .and_then(|url| {
            let host = url.host_str()?.to_string();
            Some(match url.port() {
                Some(port) => format!("{host}:{port}"),
                None => host,
            })
        })
        .unwrap_or(origin)
}

async fn engine_reachable(state: &AppState) -> bool {
    let origin = state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
    let Ok(client) = cineo_generation::ComfyClient::new(&origin) else {
        return false;
    };
    client.object_info("KSampler").await.is_ok()
}

fn workflow_id_for(target_id: &str) -> &str {
    if target_id == "p-h3-image-lora-crop-edit-v1" {
        "p-h3-image-lora-edit-v1"
    } else {
        target_id
    }
}

async fn target_readiness(
    state: &AppState,
    client: &cineo_generation::ComfyClient,
    target_id: &str,
) -> Value {
    let Some(directory) =
        crate::workflow_directory(&state.config.workflows_dir(), workflow_id_for(target_id))
    else {
        return json!({
            "state": "missing",
            "ready": false,
            "workflow_missing": true,
            "reason": "The edit workflow is not installed. Reinstall Continuo"
        });
    };
    let Ok(workflow) = cineo_comfy::load_workflow(&directory) else {
        return json!({
            "state": "missing",
            "ready": false,
            "workflow_missing": true,
            "reason": "The edit workflow is not installed. Reinstall Continuo"
        });
    };
    let mut classes: Vec<String> = workflow
        .graph
        .as_object()
        .into_iter()
        .flat_map(|nodes| nodes.values())
        .filter_map(|node| node.get("class_type").and_then(Value::as_str))
        .map(ToString::to_string)
        .collect();
    classes.sort();
    classes.dedup();
    let mut missing = Vec::new();
    for class in classes {
        match client.object_info(&class).await {
            Ok(info) if info.get(&class).is_some() => {}
            Ok(_) => missing.push(class),
            Err(_) => {
                return json!({
                    "state": "unreachable",
                    "ready": false,
                    "reason": format!("No ComfyUI answers at {}", engine_label(state))
                })
            }
        }
    }
    if missing.is_empty() {
        json!({"state": "ready_static", "ready": true, "reason": "Ready on the image engine"})
    } else {
        json!({
            "state": "missing",
            "ready": false,
            "reason": format!("The image engine has no node {}", missing.join(", "))
        })
    }
}

fn engine_unreachable(state: &AppState) -> Response {
    json_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "comfyui_unreachable",
        &format!("No ComfyUI answers at {}", engine_label(state)),
    )
}

fn neutral_for(intent: &Value) -> Option<&'static str> {
    let operation = intent.get("operation").and_then(Value::as_str)?;
    if !matches!(operation, "fill" | "remove" | "outpaint") {
        return None;
    }
    if operation != "outpaint" && intent.get("strength").is_some() {
        return None;
    }
    if operation != "outpaint"
        && intent
            .get("target_id")
            .and_then(Value::as_str)
            .and_then(contract::target)
            .and_then(|target| target.fill_remove_on)
            == Some("original")
    {
        return None;
    }
    match operation {
        "fill" => Some("fill"),
        "remove" => Some("remove"),
        "outpaint" => Some("outpaint"),
        _ => None,
    }
}

fn latent_mask_for(intent: &Value) -> Option<Value> {
    let operation = intent.get("operation").and_then(Value::as_str)?;
    let target_id = intent.get("target_id").and_then(Value::as_str)?;
    let targets = [
        "qwen-image-2.1-edit-pe-v3",
        "flux3-klein-sd-edit-v1",
        "flux2-klein-9b-kv-edit-v1",
        "krea2-edit-kroma-v1",
    ];
    if !targets.contains(&target_id) {
        return None;
    }
    match operation {
        "replace" => Some(json!({
            "mode": "scaled", "feather_rel": 0.10, "feather_min_px": 32,
            "feather_max_short_rel": 0.25, "grow_offset_px": 4, "below_rel": 0.0,
            "keep_edge_objects": true, "denoise": 1.0
        })),
        "remove" => Some(json!({
            "grow_px": 10, "blur_px": 8, "denoise": 0.5,
            "prefill": "lama", "prefill_grow_px": 10
        })),
        _ => None,
    }
}

fn versioned_view(raw: &str) -> &'static str {
    match raw {
        "accepted" | "submitting" | "queued" => "queued",
        "running" => "running",
        "ready" | "ingested" | "published" => "done",
        "failed" | "quarantined" => "failed",
        "cancelled" => "cancelled",
        _ => "queued",
    }
}

fn failure_text(raw: &str, job: &Value) -> Option<String> {
    if !matches!(raw, "failed" | "quarantined" | "cancelled") {
        return None;
    }
    let code = job
        .get("failure_reason")
        .or_else(|| job.get("quarantine_reason"))
        .and_then(Value::as_str)
        .unwrap_or(if raw == "cancelled" { "cancelled" } else { "" });
    let text = match code {
        "submit-reconciliation-required" | "submission_unknown" => {
            "The image engine did not take the edit. Is ComfyUI running?"
        }
        "unreachable" => "The image engine is not reachable. Is ComfyUI running?",
        "execution_failed" => "The image engine stopped with an error on this edit",
        "job_lost" => "The image engine lost this edit. Was it restarted?",
        "output_invalid" => "The image engine returned no usable picture",
        "cancelled" => "Stopped",
        _ => "The image engine could not make this edit",
    };
    Some(text.to_string())
}

fn variant_view(job: &Value, member: &Value) -> Value {
    let raw = job.get("state").and_then(Value::as_str).unwrap_or("queued");
    let result = if raw == "published" {
        "available"
    } else if matches!(raw, "failed" | "cancelled" | "quarantined") {
        "none"
    } else {
        "pending"
    };
    let mut view = json!({
        "variant_index": member.get("variant_index").cloned().unwrap_or(Value::Null),
        "seed": member.get("seed").cloned().unwrap_or(Value::Null),
        "image_producer_job_id": member.get("image_producer_job_id").cloned().unwrap_or(Value::Null),
        "state": versioned_view(raw),
        "raw_state": raw,
        "result": result
    });
    for key in ["failure_reason", "quarantine_reason"] {
        if let Some(value) = job.get(key) {
            view[key] = value.clone();
        }
    }
    if let Some(text) = failure_text(raw, job) {
        view["failure_text"] = Value::String(text);
    }
    view
}

fn aggregate(views: &[Value]) -> &'static str {
    let states: Vec<&str> = views
        .iter()
        .filter_map(|view| view.get("state").and_then(Value::as_str))
        .collect();
    if states
        .iter()
        .any(|state| matches!(*state, "queued" | "running"))
    {
        return if states.contains(&"running") {
            "running"
        } else {
            "queued"
        };
    }
    let published = views
        .iter()
        .filter(|view| view.get("raw_state").and_then(Value::as_str) == Some("published"))
        .count();
    if published == views.len() {
        "done"
    } else if published > 0 {
        "partial"
    } else {
        "failed"
    }
}

fn status_body(home: &Path, record: &Value) -> Result<Value, EditRequestError> {
    let mut views = Vec::new();
    for member in record
        .get("variants")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let job = member
            .get("image_producer_job_id")
            .and_then(Value::as_str)
            .and_then(|job_id| cineo_media::job(home, job_id))
            .unwrap_or_else(|| json!({"state": "queued"}));
        views.push(variant_view(&job, member));
    }
    let intent = record.get("intent").cloned().unwrap_or_else(|| json!({}));
    let crop = record.get("crop").cloned().unwrap_or_else(|| json!({}));
    let box_ = crop
        .get("box")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let work = crop
        .get("work_size")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let instruction = record
        .pointer("/variants/0/instruction")
        .cloned()
        .unwrap_or(Value::Null);
    let mut body = json!({
        "schema": contract::OPERATION_SCHEMA,
        "kind": "image_edit_status",
        "owner_scope": record.get("owner_scope").cloned().unwrap_or(Value::Null),
        "edit_id": record.get("edit_id").cloned().unwrap_or(Value::Null),
        "operation_id": record.get("operation_id").cloned().unwrap_or(Value::Null),
        "operation": intent.get("operation").cloned().unwrap_or(Value::Null),
        "state": aggregate(&views),
        "variants": views,
        "model": {
            "family": record.get("family").cloned().unwrap_or(Value::Null),
            "variant": record.get("variant").cloned().unwrap_or(Value::Null),
            "target_id": record.get("target_id").cloned().unwrap_or(Value::Null)
        },
        "source": record.get("source").cloned().unwrap_or(Value::Null),
        "mask": record.get("mask").cloned().unwrap_or(Value::Null),
        "crop": {
            "x": box_.first().cloned().unwrap_or(Value::Null),
            "y": box_.get(1).cloned().unwrap_or(Value::Null),
            "w": box_.get(2).cloned().unwrap_or(Value::Null),
            "h": box_.get(3).cloned().unwrap_or(Value::Null),
            "work_w": work.first().cloned().unwrap_or(Value::Null),
            "work_h": work.get(1).cloned().unwrap_or(Value::Null)
        },
        "instruction": instruction,
        "warnings": intent.get("warnings").cloned().unwrap_or_else(|| json!([])),
        "preview": {"route": "/image/preview/live", "job_key": "job", "note": "poll it with each running variant's image_producer_job_id"}
    });
    if let Some(canvas) = record.get("canvas") {
        body["canvas"] = canvas.clone();
    }
    Ok(body)
}

fn record_for(home: &Path, edit_id: &str, scope: &str) -> Option<Value> {
    let record = store::get(home, edit_id)?;
    (record.get("owner_scope").and_then(Value::as_str) == Some(scope)).then_some(record)
}

fn query_parts(query: &HashMap<String, String>) -> Option<(String, String)> {
    let edit_id = query.get("edit").cloned().unwrap_or_default();
    let scope = query
        .get("scope")
        .cloned()
        .unwrap_or_else(|| "film_owner:scratch".to_string());
    if !contract::valid_edit_id(&edit_id) || !valid_owner_scope(&scope) {
        return None;
    }
    Some((edit_id, scope))
}

fn record_fingerprint(record: &Value) -> Option<&str> {
    record.get("fingerprint").and_then(Value::as_str)
}

fn status_response(home: &Path, record: &Value) -> Response {
    match status_body(home, record) {
        Ok(body) => Json(body).into_response(),
        Err(error) => refusal(error),
    }
}

// --- result cache -----------------------------------------------------------

fn cache() -> &'static Mutex<VecDeque<(String, Value)>> {
    static CACHE: OnceLock<Mutex<VecDeque<(String, Value)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn cache_get(key: &str) -> Option<Value> {
    let mut cache = cache().lock().ok()?;
    let index = cache.iter().position(|(found, _)| found == key)?;
    let entry = cache.remove(index)?;
    let value = entry.1.clone();
    cache.push_back(entry);
    Some(value)
}

fn cache_put(key: &str, body: &Value) {
    let Ok(mut cache) = cache().lock() else {
        return;
    };
    if let Some(index) = cache.iter().position(|(found, _)| found == key) {
        cache.remove(index);
    }
    cache.push_back((key.to_string(), body.clone()));
    while cache.len() > RESULT_CACHE_MAX {
        cache.pop_front();
    }
}

fn build_lock(key: &str) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    let locks = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut locks = locks.lock().expect("result locks");
    locks
        .entry(key.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

fn visible_record(record: &Value, index: usize) -> Option<&Value> {
    record
        .get("variants")
        .and_then(Value::as_array)
        .and_then(|variants| variants.get(index))
}

fn neutral_value(record: &Value) -> Option<&'static str> {
    match record.pointer("/crop/neutral") {
        Some(Value::String(value)) => match value.as_str() {
            "fill" => Some("fill"),
            "remove" => Some("remove"),
            "outpaint" => Some("outpaint"),
            _ => None,
        },
        Some(Value::Bool(true)) => Some("remove"),
        _ => None,
    }
}

fn build_result(
    home: &Path,
    record: &Value,
    member: &Value,
    index: usize,
    composite: bool,
) -> Result<Value, EditRequestError> {
    let job_id = member
        .get("image_producer_job_id")
        .and_then(Value::as_str)
        .ok_or_else(|| EditRequestError::new("edit_unknown", "The edit is unknown"))?;
    let (mut source_png, source_artifact) = read_published(
        home,
        record
            .pointer("/source/image_producer_job_id")
            .and_then(Value::as_str)
            .unwrap_or(""),
    )
    .ok_or_else(|| {
        EditRequestError::new("image_state_unavailable", "Image state is unavailable")
    })?;
    if source_artifact
        .get("artifact_sha256")
        .and_then(Value::as_str)
        != record.pointer("/source/sha256").and_then(Value::as_str)
    {
        return Err(EditRequestError::new(
            "source_changed",
            "The original picture changed",
        ));
    }
    let (output_png, _output_artifact) = read_published(home, job_id).ok_or_else(|| {
        EditRequestError::new("image_state_unavailable", "Image state is unavailable")
    })?;
    let mask_sha = record
        .pointer("/mask/sha256")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut mask_png = store::mask(home, mask_sha);
    if record.get("canvas").is_some() && mask_png.is_none() {
        mask_png = Some(Vec::new());
    }
    let Some(mut mask_png) = mask_png else {
        return Err(EditRequestError::new(
            "edit_mask_gone",
            "The selection of this edit is no longer stored",
        ));
    };
    if let Some(base_sha) = record.pointer("/base/sha256").and_then(Value::as_str) {
        source_png = store::mask(home, base_sha).ok_or_else(|| {
            EditRequestError::new(
                "edit_mask_gone",
                "The light base of this edit is no longer stored",
            )
        })?;
    }
    if let Some(canvas) = record.get("canvas") {
        let margins = canvas
            .get("margins")
            .and_then(Value::as_array)
            .and_then(|values| {
                Some([
                    values.first()?.as_i64()?,
                    values.get(1)?.as_i64()?,
                    values.get(2)?.as_i64()?,
                    values.get(3)?.as_i64()?,
                ])
            })
            .ok_or_else(|| {
                EditRequestError::new("image_state_unavailable", "Image state is unavailable")
            })?;
        let made = service::outpaint_canvas(&source_png, margins)
            .map_err(|error| EditRequestError::new(&error.code, &error.message))?;
        source_png = made.canvas_png;
        mask_png = made.mask_png;
    }
    let crop = record
        .pointer("/crop/box")
        .and_then(Value::as_array)
        .and_then(|values| {
            Some([
                values.first()?.as_i64()?,
                values.get(1)?.as_i64()?,
                values.get(2)?.as_i64()?,
                values.get(3)?.as_i64()?,
            ])
        })
        .ok_or_else(|| {
            EditRequestError::new("image_state_unavailable", "Image state is unavailable")
        })?;
    let latent = record.pointer("/crop/latent_mask").cloned();
    let intent = record.get("intent").cloned().unwrap_or_else(|| json!({}));
    let color_match = intent
        .get("color_match")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let (seam, matte, sky) = contract::paste_for(&intent);
    let stitched = service::stitch(
        &source_png,
        &mask_png,
        &output_png,
        crop,
        color_match,
        neutral_value(record),
        seam,
        matte,
        latent.as_ref(),
        sky.as_ref(),
    )
    .map_err(|error| EditRequestError::new(&error.code, &error.message))?;
    let width = record
        .pointer("/source/width")
        .cloned()
        .unwrap_or(Value::Null);
    let height = record
        .pointer("/source/height")
        .cloned()
        .unwrap_or(Value::Null);
    let mut proof = json!({
        "unmasked_sha256_before": stitched.unmasked_sha256_before,
        "unmasked_sha256_after": stitched.unmasked_sha256_after,
        "unmasked_identical": stitched.unmasked_sha256_before == stitched.unmasked_sha256_after,
        "changed_outside_mask": stitched.changed_outside_mask,
        "changed_pixels": stitched.changed_pixels,
        "changed_bbox": stitched.changed_bbox,
        "grow_px": stitched.grow_px,
    });
    if stitched.latent_mask {
        if let Some(latent) = record.pointer("/crop/latent_mask") {
            proof["latent_mask"] = latent.clone();
        }
    }
    if let Some(sky) = stitched.sky {
        // the reference includes the member only when the sky proof is truthy
        if sky.as_object().is_some_and(|map| !map.is_empty()) {
            proof["sky"] = sky;
        }
    }
    let mut body = json!({
        "schema": contract::RESULT_SCHEMA,
        "owner_scope": record.get("owner_scope").cloned().unwrap_or(Value::Null),
        "edit_id": record.get("edit_id").cloned().unwrap_or(Value::Null),
        "variant_index": index,
        "image_producer_job_id": job_id,
        "seed": member.get("seed").cloned().unwrap_or(Value::Null),
        "operation": intent.get("operation").cloned().unwrap_or(Value::Null),
        "model": {
            "family": record.get("family").cloned().unwrap_or(Value::Null),
            "variant": record.get("variant").cloned().unwrap_or(Value::Null),
            "target_id": record.get("target_id").cloned().unwrap_or(Value::Null)
        },
        "patch": {
            "mime": "image/png",
            "png_b64": base64::engine::general_purpose::STANDARD.encode(&stitched.patch_png),
            "width": width,
            "height": height,
            "sha256": contract::text_hash(&stitched.patch_png),
            "alpha": "soft_mask"
        },
        "placement": {"x": 0, "y": 0, "w": width, "h": height},
        "crop": {
            "x": crop[0], "y": crop[1], "w": crop[2], "h": crop[3],
            "work_w": record.pointer("/crop/work_size/0").cloned().unwrap_or(Value::Null),
            "work_h": record.pointer("/crop/work_size/1").cloned().unwrap_or(Value::Null),
            "model_output": [stitched.model_output_size.0, stitched.model_output_size.1]
        },
        "mask": record.get("mask").cloned().unwrap_or(Value::Null),
        "effective_prompt": {
            "instruction": member.get("instruction").cloned().unwrap_or(Value::Null),
            "sent_prompt": member.get("sent_prompt").cloned().unwrap_or(Value::Null),
            "prompt_enhancer": intent.get("prompt_enhancer").and_then(Value::as_bool).unwrap_or(false)
        },
        "timings": {"comfy_ms": member.get("comfy_ms").cloned().unwrap_or(Value::Null), "submitted_ms": record.get("created_ms").cloned().unwrap_or(Value::Null)},
        "proof": proof,
        "source": record.get("source").cloned().unwrap_or(Value::Null),
        "warnings": intent.get("warnings").cloned().unwrap_or_else(|| json!([])),
    });
    if let Some(canvas) = record.get("canvas") {
        let margins = canvas.get("margins").cloned().unwrap_or(Value::Null);
        let left = margins
            .as_array()
            .and_then(|values| values.first())
            .cloned()
            .unwrap_or(Value::Null);
        let top = margins
            .as_array()
            .and_then(|values| values.get(1))
            .cloned()
            .unwrap_or(Value::Null);
        body["canvas"] = json!({
            "margins": margins,
            "width": width,
            "height": height,
            "source": {
                "x": left,
                "y": top,
                "w": canvas.pointer("/source_size/0").cloned().unwrap_or(Value::Null),
                "h": canvas.pointer("/source_size/1").cloned().unwrap_or(Value::Null)
            }
        });
    }
    if composite {
        body["composite"] = json!({
            "mime": "image/png",
            "png_b64": base64::engine::general_purpose::STANDARD.encode(&stitched.composite_png)
        });
    }
    Ok(body)
}

// --- handlers ---------------------------------------------------------------

pub async fn capabilities(State(state): State<Arc<AppState>>) -> Response {
    let mut caps = contract::load_capabilities();
    caps["wired_operations"] = json!(contract::OPERATIONS_WIRED);
    caps["request_schema"] = Value::String(contract::REQUEST_SCHEMA.to_string());
    caps["result_schema"] = Value::String(contract::RESULT_SCHEMA.to_string());
    let reachable = engine_reachable(&state).await;
    let label = engine_label(&state);
    let reason = format!("No ComfyUI answers at {label}");
    let engine = json!({"reachable": reachable, "address": label, "version": Value::Null});
    let origin = state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
    let client = cineo_generation::ComfyClient::new(&origin).ok();
    let mut answers: HashMap<String, Value> = HashMap::new();
    if let Some(families) = caps.get_mut("families").and_then(Value::as_array_mut) {
        for family in families {
            let Some(operations) = family.get_mut("operations").and_then(Value::as_object_mut)
            else {
                continue;
            };
            for declared in operations.values_mut() {
                let Some(declared) = declared.as_object_mut() else {
                    continue;
                };
                if declared.get("available").and_then(Value::as_bool) != Some(true) {
                    continue;
                }
                let Some(target_id) = declared.get("target_id").and_then(Value::as_str) else {
                    continue;
                };
                if !contract::target_exists(target_id) {
                    continue;
                }
                let target_id = target_id.to_string();
                let readiness = if let Some(known) = answers.get(&target_id) {
                    known.clone()
                } else {
                    let answer = if let (true, Some(client)) = (reachable, client.as_ref()) {
                        target_readiness(&state, client, &target_id).await
                    } else {
                        json!({"state": "unreachable", "ready": false, "reason": reason})
                    };
                    answers.insert(target_id.clone(), answer.clone());
                    answer
                };
                let compact = json!({
                    "state": readiness.get("state").cloned().unwrap_or(Value::Null),
                    "ready": readiness.get("ready").cloned().unwrap_or(Value::Bool(false)),
                    "reason": readiness.get("reason").cloned().unwrap_or(Value::Null)
                });
                declared.insert("readiness".to_string(), compact);
                if readiness.get("state").and_then(Value::as_str) != Some("unreachable")
                    && readiness.get("ready").and_then(Value::as_bool) != Some(true)
                {
                    declared.insert("available".to_string(), Value::Bool(false));
                    declared.insert(
                        "reason".to_string(),
                        readiness.get("reason").cloned().unwrap_or(Value::Null),
                    );
                }
            }
        }
    }
    caps["engine"] = engine;
    let mut response = Json(caps).into_response();
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

pub async fn submit(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let Some(body) = body.as_object() else {
        return invalid_project();
    };
    let schema = body.get("schema").and_then(Value::as_str);
    let owner_scope = body.get("owner_scope").and_then(Value::as_str);
    let operation_id = body.get("operation_id").and_then(Value::as_str);
    let operation = body.get("operation").and_then(Value::as_str);
    if schema != Some(contract::REQUEST_SCHEMA)
        || !owner_scope.is_some_and(valid_owner_scope)
        || !operation_id.is_some_and(valid_operation_id)
        || !operation.is_some_and(|operation| (1..=40).contains(&operation.chars().count()))
        || body
            .get("bridge_action_id")
            .is_some_and(|value| value.as_str().is_none_or(|text| !valid_bridge_action(text)))
    {
        return invalid_project();
    }
    let Some(source) = source_spec(body.get("source")) else {
        return invalid_project();
    };
    let Some(mask) = mask_spec(body.get("mask")) else {
        return invalid_project();
    };
    let Some(base) = mask_spec(body.get("base")) else {
        return invalid_project();
    };
    let owner_scope = owner_scope.unwrap_or_default();
    let operation_id = operation_id.unwrap_or_default();
    let source_job_id = source.job_id.clone().or_else(|| {
        source
            .revision_id
            .as_deref()
            .and_then(|revision_id| revision_job_id(&state.layout.home, owner_scope, revision_id))
    });
    let Some(source_job_id) = source_job_id else {
        return picture_unknown();
    };
    let Some(source_job) = owned_job(&state.layout.home, owner_scope, &source_job_id) else {
        return picture_unknown();
    };
    if source_job.get("state").and_then(Value::as_str) != Some("published") {
        return json_error(
            StatusCode::CONFLICT,
            "picture_not_ready",
            "The picture is not ready yet",
        );
    }
    let intent = match contract::normalize_request(body) {
        Ok(intent) => intent,
        Err(error) => return refusal(error),
    };
    let operation = intent
        .get("operation")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if intent.get("box_pending").and_then(Value::as_bool) == Some(true) {
        if !engine_reachable(&state).await {
            return engine_unreachable(&state);
        }
        return json_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "edit_not_available",
            "Box rendering is not wired in the Rust port yet",
        );
    }
    let outpaint = operation == "outpaint";
    if outpaint != mask.is_none() {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_edit_request",
            "Outpaint takes no selection; every other edit needs one",
        );
    }
    let mut mask_png = if let Some(mask) = &mask {
        match decode_mask(mask) {
            Ok(data) => data,
            Err(response) => return response,
        }
    } else {
        Vec::new()
    };
    let mask_sha = if outpaint {
        format!(
            "outpaint:{}",
            intent
                .get("canvas")
                .and_then(Value::as_array)
                .map(|values| {
                    values
                        .iter()
                        .map(|value| value.to_string())
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .unwrap_or_default()
        )
    } else {
        contract::text_hash(&mask_png)
    };
    let base_png = if let Some(base) = &base {
        match decode_base(base) {
            Ok(data) => Some(data),
            Err(response) => return response,
        }
    } else {
        None
    };
    let edit_id = contract::edit_id_for(owner_scope, operation_id);
    let fingerprint = contract::fingerprint(
        &intent,
        &source_job_id,
        &match &base_png {
            Some(base) => format!("{mask_sha}|base:{}", contract::text_hash(base)),
            None => mask_sha.clone(),
        },
    );
    if let Some(known) = store::get(&state.layout.home, &edit_id) {
        if record_fingerprint(&known) != Some(fingerprint.as_str()) {
            return json_error(
                StatusCode::CONFLICT,
                "idempotency_conflict",
                "This operation id was already used for a different edit. Use a new operation id for every edit.",
            );
        }
        return status_response(&state.layout.home, &known);
    }
    let Some((source_png, artifact)) = read_published(&state.layout.home, &source_job_id) else {
        return json_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "image_state_unavailable",
            "Image state is unavailable",
        );
    };
    if let Some(expected) = &source.sha256 {
        if artifact.get("artifact_sha256").and_then(Value::as_str) != Some(expected.as_str()) {
            return json_error(
                StatusCode::CONFLICT,
                "source_changed",
                "The picture changed since it was selected",
            );
        }
    }
    let Some(target_id) = intent.get("target_id").and_then(Value::as_str) else {
        return refusal(EditRequestError::new(
            "edit_not_available",
            "This model has no wired edit workflow yet",
        ));
    };
    let Some(target) = contract::target(target_id) else {
        return refusal(EditRequestError::new(
            "edit_not_available",
            "This model has no wired edit workflow yet",
        ));
    };
    let mut source_png = source_png;
    if let Some(base) = &base_png {
        let source_size = service::png_size(&source_png).unwrap_or((0, 0));
        let base_size = service::png_size(base).unwrap_or((0, 0));
        let same = if outpaint {
            base_size.0 >= 1 && base_size.1 >= 1
        } else {
            base_size == source_size
        };
        if !same {
            return json_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_base",
                "The base must be a PNG the size of the picture (Outpaint: of the shown frame)",
            );
        }
        source_png = base.clone();
    }
    let mut canvas_meta: Option<Value> = None;
    if outpaint {
        let margins = intent
            .get("canvas")
            .and_then(Value::as_array)
            .and_then(|values| {
                Some([
                    values.first()?.as_i64()?,
                    values.get(1)?.as_i64()?,
                    values.get(2)?.as_i64()?,
                    values.get(3)?.as_i64()?,
                ])
            })
            .unwrap_or([0, 0, 0, 0]);
        let size = service::png_size(&source_png).unwrap_or((0, 0));
        if let Err(error) =
            contract::outpaint_canvas_size(i64::from(size.0), i64::from(size.1), &margins)
        {
            return refusal(error);
        }
        match service::outpaint_canvas(&source_png, margins) {
            Ok(made) => {
                source_png = made.canvas_png;
                mask_png = made.mask_png;
                canvas_meta = Some(json!({
                    "margins": margins,
                    "source_size": [made.source_size.0, made.source_size.1],
                    "band_px": made.band_px
                }));
            }
            Err(error) => return service_error(error),
        }
    }
    let latent = latent_mask_for(&intent);
    if latent
        .as_ref()
        .and_then(|latent| latent.get("prefill"))
        .is_some()
    {
        return json_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "inpaint_engine_missing",
            "Remove needs the LaMa inpaint engine, which is not installed",
        );
    }
    let factor = intent
        .get("context_factor")
        .and_then(Value::as_f64)
        .unwrap_or(contract::CONTEXT_FACTOR_DEFAULT);
    let prepared = match service::prepare(
        &source_png,
        &mask_png,
        factor,
        target,
        neutral_for(&intent),
        None,
        latent.as_ref(),
    ) {
        Ok(prepared) => prepared,
        Err(error) => return service_error(error),
    };
    let _ = &prepared.source_size;
    if !engine_reachable(&state).await {
        return engine_unreachable(&state);
    }
    let Some(workflow_dir) = crate::workflow_directory(&state.config.workflows_dir(), target_id)
    else {
        return json_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "edit_workflow_missing",
            "The edit workflow is not installed. Reinstall Continuo",
        );
    };
    let origin = state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
    let client = match cineo_generation::ComfyClient::new(&origin) {
        Ok(client) => client,
        Err(_) => return engine_unreachable(&state),
    };
    let upload_filename = contract::upload_name(&prepared.crop_sha256);
    let upload_filename = upload_filename
        .strip_suffix(" [temp]")
        .unwrap_or(&upload_filename);
    let stored = match client
        .upload_image(&prepared.crop_png, upload_filename)
        .await
    {
        Ok(stored) => stored,
        Err(error) if error.code == "unreachable" => return engine_unreachable(&state),
        Err(_) => {
            return json_error(
                StatusCode::BAD_GATEWAY,
                "edit_upload_failed",
                "The image engine did not take the crop",
            )
        }
    };
    if stored != contract::upload_name(&prepared.crop_sha256) {
        return json_error(
            StatusCode::BAD_GATEWAY,
            "edit_upload_failed",
            "The image engine did not take the crop",
        );
    }
    if let Err(error) = store::save_mask(&state.layout.home, &mask_png) {
        return edit_error(StatusCode::SERVICE_UNAVAILABLE, &error);
    }
    if let Some(base) = &base_png {
        if let Err(error) = store::save_mask(&state.layout.home, base) {
            return edit_error(StatusCode::SERVICE_UNAVAILABLE, &error);
        }
    }
    let basis_in = source_job
        .pointer("/request_snapshot/context_basis")
        .or_else(|| source_job.get("context_basis"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let basis = json!({
        "context_id": basis_in.get("context_id").cloned().unwrap_or(Value::Null),
        "work_id": basis_in.get("work_id").cloned().unwrap_or(Value::Null),
        "basis_kind": basis_in.get("basis_kind").cloned().unwrap_or(Value::Null),
        "revision_id": basis_in.get("revision_id").cloned().unwrap_or(Value::Null),
        "draft_generation": basis_in.get("draft_generation").cloned().unwrap_or(Value::from(0)),
        "basis_content_sha256": basis_in.get("basis_content_sha256").cloned().unwrap_or(Value::Null)
    });
    let policy = json!({
        "mode": if basis.get("revision_id").and_then(Value::as_str).is_some() { "specified" } else { "current" },
        "owner_token": format!("imgown_{}", &contract::text_hash(owner_scope.as_bytes())[..32]),
        "expected_revision": 1
    });
    let variants = intent.get("variants").and_then(Value::as_u64).unwrap_or(1);
    let mut members = Vec::new();
    for index in 0..variants {
        let mut edit = json!({
            "schema": contract::SNAPSHOT_EDIT_SCHEMA,
            "edit_id": edit_id,
            "operation": operation,
            "prompt": intent.get("prompt").cloned().unwrap_or(Value::Null),
            "negative": intent.get("negative").cloned().unwrap_or(Value::Null),
            "target": intent.get("target").cloned().unwrap_or(Value::Null),
            "instruction_mode": intent.get("instruction_mode").cloned().unwrap_or(Value::Null),
            "prompt_enhancer": intent.get("prompt_enhancer").cloned().unwrap_or(Value::Bool(false)),
            "color_match": intent.get("color_match").cloned().unwrap_or(Value::Bool(false)),
            "context_factor": intent.get("context_factor").cloned().unwrap_or(Value::Null),
            "references": intent.get("references").cloned().unwrap_or_else(|| json!([])),
            "variants": variants,
            "variant_index": index,
            "source_sha256": artifact.get("artifact_sha256").cloned().unwrap_or(Value::Null),
            "source_size": canvas_meta
                .as_ref()
                .and_then(|canvas| canvas.get("source_size"))
                .cloned()
                .unwrap_or_else(|| json!([prepared.source_size.0, prepared.source_size.1])),
            "mask_sha256": prepared.mask_sha256,
            "mask_bbox": prepared.mask_bbox,
            "crop_box": prepared.crop_box,
            "work_size": [prepared.work_size.0, prepared.work_size.1],
            "crop_sha256": prepared.crop_sha256,
            "image": stored
        });
        for (key, value) in contract::strength_fields(&intent) {
            edit[key] = value;
        }
        if let Some(latent) = &prepared.latent_mask {
            edit["latent_mask"] = latent.clone();
        }
        if let Some(canvas) = intent.get("canvas") {
            edit["canvas"] = canvas.clone();
        }
        let seed = intent.get("seed").and_then(Value::as_u64).unwrap_or(0) + index;
        let snapshot = match contract::build_edit_snapshot(&edit, target_id, &basis, &policy, seed)
        {
            Ok(snapshot) => snapshot,
            Err(error) => return refusal(error),
        };
        let graph = match compile_graph(&workflow_dir, &snapshot, &stored) {
            Ok(graph) => graph,
            Err(message) => {
                return json_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "edit_node_missing",
                    &message,
                )
            }
        };
        let key = contract::variant_key(operation_id, index);
        let extra = json!({"studio": {
            "provider_id": "local-comfyui",
            "target_id": target_id,
            "client_request_id": key,
            "request_snapshot_sha256": contract::text_hash(
                cineo_generation::canonical_snapshot(&snapshot).as_bytes()
            ),
            "capability_manifest_sha256": target.capability_sha,
            "api_graph_sha256": target.graph_sha
        }});
        let prompt_id = match client.submit_extra(&graph, &key, extra).await {
            Ok(prompt_id) => prompt_id,
            Err(error) if error.code == "unreachable" => return engine_unreachable(&state),
            Err(error) => {
                return json_error(
                    StatusCode::BAD_GATEWAY,
                    "edit_submit_failed",
                    &error.message,
                )
            }
        };
        let job = match cineo_generation::submit_image_edit_job(
            &state.layout.home,
            &cineo_generation::ImageEditSubmit {
                owner_scope,
                operation_id: &key,
                request_snapshot: &snapshot,
                provider_prompt_id: &prompt_id,
                target_id,
                capability_manifest_sha256: target.capability_sha,
                api_graph_sha256: target.graph_sha,
            },
        ) {
            Ok(job) => job,
            Err(error) => {
                return json_error(StatusCode::SERVICE_UNAVAILABLE, &error.code, &error.message)
            }
        };
        members.push(json!({
            "variant_index": index,
            "seed": seed,
            "image_producer_job_id": job["image_producer_job_id"],
            "instruction": snapshot["artist_input"]["prompt"]
        }));
    }
    let record = json!({
        "schema": "studio.image-edit-record/1",
        "edit_id": edit_id,
        "owner_scope": owner_scope,
        "operation_id": operation_id,
        "fingerprint": fingerprint,
        "created_ms": now_ms(),
        "intent": intent,
        "target_id": target_id,
        "family": target.family,
        "variant": target.variant,
        "source": {
            "image_producer_job_id": source_job_id,
            "sha256": artifact.get("artifact_sha256").cloned().unwrap_or(Value::Null),
            "width": prepared.source_size.0,
            "height": prepared.source_size.1
        },
        "mask": {
            "sha256": contract::text_hash(&mask_png),
            "bbox": prepared.mask_bbox,
            "coverage_pct": prepared.mask_coverage_pct
        },
        "crop": {
            "box": prepared.crop_box,
            "work_size": [prepared.work_size.0, prepared.work_size.1],
            "sha256": prepared.crop_sha256,
            "upload": stored,
            "neutral": prepared.neutral,
            "latent_mask": prepared.latent_mask.as_ref().map(|latent| {
                let mut latent = latent.as_object().cloned().unwrap_or_default();
                latent.insert("work_size".to_string(), json!([prepared.work_size.0, prepared.work_size.1]));
                Value::Object(latent)
            }).unwrap_or(Value::Null)
        },
        "variants": members
    });
    let mut record = record;
    if let Some(base) = &base_png {
        record["base"] = json!({"sha256": contract::text_hash(base)});
    }
    if let Some(canvas) = canvas_meta {
        record["canvas"] = canvas;
    }
    if let Err(error) = store::put(&state.layout.home, &record) {
        return edit_error(StatusCode::SERVICE_UNAVAILABLE, &error);
    }
    status_response(&state.layout.home, &record)
}

fn compile_graph(workflow_dir: &Path, snapshot: &Value, image: &str) -> Result<Value, String> {
    let workflow = cineo_comfy::load_workflow(workflow_dir)
        .map_err(|error| format!("The edit workflow is unavailable: {error}"))?;
    let pointers = workflow
        .manifest
        .get("mutable_json_pointers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut values = Map::new();
    for key in pointers.keys() {
        let value = match key.as_str() {
            "image" => Value::String(image.to_string()),
            "instruction" => snapshot
                .pointer("/artist_input/prompt")
                .cloned()
                .unwrap_or(Value::Null),
            "negative" => snapshot
                .pointer("/effective_input/edit/negative")
                .cloned()
                .unwrap_or(Value::String(String::new())),
            "seed" => snapshot
                .pointer("/artist_input/seed")
                .cloned()
                .unwrap_or(Value::from(0)),
            "prompt_enhancer" => snapshot
                .pointer("/effective_input/edit/prompt_enhancer")
                .cloned()
                .unwrap_or(Value::Bool(false)),
            _ => continue,
        };
        values.insert(key.clone(), value);
    }
    let compiled = workflow
        .compile(&values)
        .map_err(|error| format!("The edit workflow does not compile: {error}"))?;
    let mut graph = compiled.graph;
    if let Some(latent) = snapshot.pointer("/effective_input/edit/latent_mask") {
        if snapshot.get("target_id").and_then(Value::as_str) == Some("qwen-image-2.1-edit-pe-v3")
            && !latent.is_null()
        {
            let denoise = snapshot
                .pointer("/effective_input/denoise")
                .and_then(Value::as_f64)
                .unwrap_or(1.0);
            insert_qwen_latent_mask(&mut graph, denoise)?;
        }
    }
    Ok(graph)
}

fn insert_qwen_latent_mask(graph: &mut Value, denoise: f64) -> Result<(), String> {
    let Some(object) = graph.as_object_mut() else {
        return Err("The edit workflow graph is invalid".to_string());
    };
    if object.contains_key("940") || object.contains_key("941") || object.contains_key("943") {
        return Err("The edit workflow changed: latent mask node id taken".to_string());
    }
    let vae = object
        .get("484")
        .and_then(|node| node.get("class_type"))
        .and_then(Value::as_str)
        == Some("VAELoader");
    let load = object
        .get("492")
        .and_then(|node| node.get("class_type"))
        .and_then(Value::as_str)
        == Some("LoadImage");
    let model = object
        .get("487")
        .and_then(|node| node.get("inputs"))
        .and_then(|inputs| inputs.get("model"))
        .cloned();
    if !vae
        || !load
        || object
            .get("487")
            .and_then(|node| node.get("inputs"))
            .and_then(|inputs| inputs.get("latent_image"))
            .is_none()
    {
        return Err("The edit workflow changed: latent mask insertion point".to_string());
    }
    if let Some(model) = model {
        object.insert(
            "943".to_string(),
            json!({"class_type": "DifferentialDiffusion", "inputs": {"model": model, "strength": 1.0}}),
        );
        if let Some(sampler) = object.get_mut("487") {
            sampler["inputs"]["model"] = json!(["943", 0]);
        }
    }
    object.insert(
        "940".to_string(),
        json!({"class_type": "VAEEncode", "inputs": {"pixels": ["492", 0], "vae": ["484", 0]}}),
    );
    object.insert(
        "941".to_string(),
        json!({"class_type": "SetLatentNoiseMask", "inputs": {"samples": ["940", 0], "mask": ["492", 1]}}),
    );
    if let Some(sampler) = object.get_mut("487") {
        sampler["inputs"]["latent_image"] = json!(["941", 0]);
        sampler["inputs"]["denoise"] = json!(denoise);
    }
    Ok(())
}

pub async fn status(
    State(state): State<Arc<AppState>>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let Some((edit_id, scope)) = query_parts(&query) else {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_edit_request",
            "Edit status request is invalid",
        );
    };
    let Some(record) = record_for(&state.layout.home, &edit_id, &scope) else {
        return edit_unknown();
    };
    let unknown_member = record
        .get("variants")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|member| {
            member
                .get("image_producer_job_id")
                .and_then(Value::as_str)
                .is_none_or(|job_id| owned_job(&state.layout.home, &scope, job_id).is_none())
        });
    if unknown_member {
        return edit_unknown();
    }
    refresh_jobs(&state, &record).await;
    status_response(&state.layout.home, &record)
}

pub async fn result(
    State(state): State<Arc<AppState>>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let parsed = query_parts(&query);
    let variant_raw = query
        .get("variant")
        .cloned()
        .unwrap_or_else(|| "0".to_string());
    let composite = matches!(
        query.get("composite").map(String::as_str),
        Some("1" | "true")
    );
    if parsed.is_none()
        || !variant_raw.bytes().all(|byte| byte.is_ascii_digit())
        || variant_raw.len() != 1
    {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_edit_request",
            "Edit result request is invalid",
        );
    }
    let (edit_id, scope) = parsed.unwrap_or_default();
    let index = variant_raw.parse::<usize>().unwrap_or(0);
    let Some(record) = record_for(&state.layout.home, &edit_id, &scope) else {
        return edit_unknown();
    };
    let Some(member) = visible_record(&record, index) else {
        return edit_unknown();
    };
    let Some(job_id) = member.get("image_producer_job_id").and_then(Value::as_str) else {
        return edit_unknown();
    };
    let Some(job) = owned_job(&state.layout.home, &scope, job_id) else {
        return edit_unknown();
    };
    let Some(source_id) = record
        .pointer("/source/image_producer_job_id")
        .and_then(Value::as_str)
    else {
        return edit_unknown();
    };
    if owned_job(&state.layout.home, &scope, source_id).is_none() {
        return edit_unknown();
    }
    if job.get("state").and_then(Value::as_str) != Some("published") {
        return json_error(
            StatusCode::CONFLICT,
            "result_not_ready",
            "This variant is not ready yet",
        );
    }
    let key = format!("{job_id}|{}", u8::from(composite));
    // The cache and its build lock are process-wide; a profile switch (and a
    // test that opens several homes) must not read another profile's result.
    let cache_key = format!("{}|{key}", state.layout.home.display());
    if let Some(cached) = cache_get(&cache_key) {
        return Json(cached).into_response();
    }
    if let Some(kept) = store::result(&state.layout.home, &key) {
        cache_put(&cache_key, &kept);
        return Json(kept).into_response();
    }
    let lock = build_lock(&cache_key);
    let guard =
        match tokio::time::timeout(Duration::from_secs(RESULT_WAIT_SECONDS), lock.lock()).await {
            Err(_) => {
                return (
                    StatusCode::ACCEPTED,
                    Json(json!({"error": {
                        "code": "result_building",
                        "message": "The result is still being put together",
                        "retryable": true
                    }})),
                )
                    .into_response()
            }
            Ok(guard) => guard,
        };
    if let Some(cached) = cache_get(&cache_key) {
        drop(guard);
        return Json(cached).into_response();
    }
    if let Some(kept) = store::result(&state.layout.home, &key) {
        cache_put(&cache_key, &kept);
        drop(guard);
        return Json(kept).into_response();
    }
    let home = state.layout.home.clone();
    let record_owned = record.clone();
    let member_owned = member.clone();
    let built = tokio::task::spawn_blocking(move || {
        build_result(&home, &record_owned, &member_owned, index, composite)
    })
    .await;
    let built = match built {
        Ok(Ok(body)) => body,
        Ok(Err(error)) => {
            if error.code == "edit_mask_gone" {
                return edit_error(StatusCode::GONE, &error);
            }
            if error.code == "source_changed" {
                return edit_error(StatusCode::CONFLICT, &error);
            }
            return json_error(StatusCode::SERVICE_UNAVAILABLE, &error.code, &error.message);
        }
        Err(_) => {
            drop(guard);
            return json_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "image_state_unavailable",
                "Image state is unavailable",
            );
        }
    };
    cache_put(&cache_key, &built);
    if let Err(error) = store::put_result(&state.layout.home, &key, &built) {
        drop(guard);
        return edit_error(StatusCode::SERVICE_UNAVAILABLE, &error);
    }
    drop(guard);
    Json(built).into_response()
}
