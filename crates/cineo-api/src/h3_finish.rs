//! `/api/generation/take/finish`: MiniMax H3 latent upscale (lbh, 1.5 MP,
//! multiple of 32) and RIFE 48 fps on a finished local H3 take. The source is
//! named by its job id; the backend reads the file it published and verifies
//! its `.mctx.safetensors` pair before anything is staged or submitted.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::generation_health::{public_reason, workflow_static_health};
use crate::pinned_workflow;
use crate::{valid_project_id, AppState, ProjectReferenceBody};

const TARGET_ID: &str = "minimax-h3-finish-v1";
const TARGET_MANIFEST_SHA: &str =
    "9fbecb0cd75aceef79179cdee22c58a017cd1d8e0ab2658a63c46a6be4ade369";
const TARGET_API_SHA: &str = "acda458f2f9159317afe48a5ecb728658f84faed8d7cdcdb049c9b7eac016a3d";
const UPSCALE_MEGAPIXELS: f64 = 1.5;
const UPSCALE_ALIGN: i64 = 32;
const LATENT_DOWNSAMPLE: i64 = 16;
const RIFE_MULTIPLIER: i64 = 2;
const FPS: f64 = 24.0;
const STAGED: &str = "studio-h3/staged";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinishBody {
    client_request_id: String,
    studio_job_id: String,
    #[serde(default = "default_upscale")]
    upscale: bool,
    #[serde(default)]
    rife: bool,
    #[serde(default)]
    save_to: Option<String>,
    #[serde(default)]
    requested_basename: Option<String>,
    #[serde(default)]
    approved_roots: Vec<String>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
}

fn default_upscale() -> bool {
    true
}

#[derive(Debug, Clone)]
struct FinishError {
    code: String,
    message: String,
}

impl FinishError {
    fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
        }
    }
}

fn py_round(value: f64) -> f64 {
    let floor = value.floor();
    if value - floor == 0.5 {
        if (floor / 2.0).fract() == 0.0 {
            floor
        } else {
            floor + 1.0
        }
    } else {
        value.round()
    }
}

fn sha256_bytes(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn valid_take_id(value: &str) -> bool {
    let Some(body) = value.strip_prefix("studio:") else {
        return false;
    };
    // The Rust ledger names rows with a UUID; the Python contract's 32 hex
    // characters are accepted too so both spellings resolve.
    body.len() == 32 && body.bytes().all(|byte| byte.is_ascii_hexdigit())
        || body.len() == 36
            && body
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
            && body.split('-').map(str::len).collect::<Vec<_>>() == [8, 4, 4, 4, 12]
}

pub fn upscaled_size(width: i64, height: i64) -> (i64, i64) {
    let w_in = (width / LATENT_DOWNSAMPLE).max(1);
    let h_in = (height / LATENT_DOWNSAMPLE).max(1);
    let aspect = w_in as f64 / h_in as f64;
    let h_target = (UPSCALE_MEGAPIXELS * 1024.0 * 1024.0 / aspect).sqrt();
    let w_target = h_target * aspect;
    let w_aligned = py_round(w_target / UPSCALE_ALIGN as f64) * UPSCALE_ALIGN as f64;
    let h_aligned = py_round(h_target / UPSCALE_ALIGN as f64) * UPSCALE_ALIGN as f64;
    let w_out = ((py_round(w_aligned / LATENT_DOWNSAMPLE as f64) * LATENT_DOWNSAMPLE as f64)
        as i64)
        / LATENT_DOWNSAMPLE;
    let h_out = ((py_round(h_aligned / LATENT_DOWNSAMPLE as f64) * LATENT_DOWNSAMPLE as f64)
        as i64)
        / LATENT_DOWNSAMPLE;
    (
        w_out.max(1) * LATENT_DOWNSAMPLE,
        h_out.max(1) * LATENT_DOWNSAMPLE,
    )
}

fn input_media() -> Value {
    json!([{"role": "source", "key": "source/0"}])
}

fn output_facts(upscale: bool, rife: bool, facts: &cineo_generation::mctx::PairFacts) -> Value {
    let (width, height) = if upscale {
        upscaled_size(facts.width, facts.height)
    } else {
        (facts.width, facts.height)
    };
    let frames = if rife {
        (facts.delivered_frames - 1) * RIFE_MULTIPLIER + 1
    } else {
        facts.delivered_frames
    };
    json!({
        "canvas": {"width": width, "height": height},
        "frames": frames,
        "fps": FPS * if rife { RIFE_MULTIPLIER as f64 } else { 1.0 }
    })
}

fn validate_plan(body: &FinishBody) -> Result<(), FinishError> {
    if !valid_take_id(&body.studio_job_id) {
        return Err(FinishError::new(
            "invalid_request",
            "take must be a finished take's studio job id",
        ));
    }
    if !body.upscale && !body.rife {
        return Err(FinishError::new(
            "invalid_request",
            "neither upscale nor RIFE 48 fps is on",
        ));
    }
    Ok(())
}

struct Source {
    path: PathBuf,
    facts: cineo_generation::mctx::PairFacts,
    row: cineo_generation::JobRow,
}

fn resolve_source(
    home: &Path,
    take: &str,
    project_id: Option<&str>,
) -> Result<Source, FinishError> {
    let row = cineo_generation::read_job(home, take).ok_or_else(|| {
        FinishError::new(
            "invalid_request",
            "That take is not a finished H3 take of this scope",
        )
    })?;
    let is_take = row.provider_id == "comfyui-local"
        && row.target_id.starts_with("minimax-h3-")
        && row.target_id != TARGET_ID;
    if row.row_contract != Some(4)
        || !is_take
        || row.state != "ready"
        || row.project_id.as_deref() != project_id
    {
        return Err(FinishError::new(
            "invalid_request",
            "That take is not a finished H3 take of this scope",
        ));
    }
    let path = row
        .published_path
        .as_deref()
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .ok_or_else(|| FinishError::new("invalid_request", "The take's file cannot be read"))?;
    let facts = cineo_generation::mctx::verify_pair(&path)
        .map_err(|error| FinishError::new(&error.code, &error.message))?;
    Ok(Source { path, facts, row })
}

fn project_scope(
    state: &AppState,
    body: &FinishBody,
) -> Result<Option<(String, PathBuf)>, FinishError> {
    match (&body.project_id, &body.project_ref) {
        (None, None) => Ok(None),
        (Some(project_id), Some(reference)) if reference.project_id == *project_id => {
            if !valid_project_id(project_id) {
                return Err(FinishError::new(
                    "invalid_request",
                    "The project identity is invalid",
                ));
            }
            let directory = crate::planning_directory(state, reference).map_err(|_| {
                FinishError::new("invalid_request", "The project folder was not found")
            })?;
            Ok(Some((project_id.clone(), directory)))
        }
        _ => Err(FinishError::new(
            "invalid_request",
            "project_id and project_ref must be supplied together",
        )),
    }
}

fn destination(
    state: &AppState,
    directory: Option<&Path>,
    body: &FinishBody,
) -> Result<(PathBuf, String), FinishError> {
    let folder = body
        .save_to
        .as_deref()
        .filter(|value| Path::new(value).is_absolute())
        .map(PathBuf::from)
        .or_else(|| directory.map(|directory| directory.join("output")))
        .unwrap_or_else(|| state.layout.scratch());
    let basename = body
        .requested_basename
        .as_deref()
        .map(|value| {
            value
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(value)
                .trim()
                .to_string()
        })
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "take.mp4".to_string());
    if !basename.to_ascii_lowercase().ends_with(".mp4")
        || basename.contains('/')
        || basename.contains('\\')
        || basename == "."
        || basename == ".."
    {
        return Err(FinishError::new(
            "invalid_request",
            "requested basename is invalid",
        ));
    }
    Ok((folder, basename))
}

fn compile(
    workflow: &pinned_workflow::PinnedWorkflow,
    staged: &str,
    upscale: bool,
    rife: bool,
    facts: &cineo_generation::mctx::PairFacts,
) -> Result<Value, FinishError> {
    if !staged.ends_with(".mp4") || staged.contains("..") {
        return Err(FinishError::new(
            "invalid_request",
            "the staged take does not match the request",
        ));
    }
    if facts.delivered_frames < 2 {
        return Err(FinishError::new(
            "invalid_request",
            "this take is too short to finish",
        ));
    }
    let mut graph = workflow.graph.clone();
    pinned_workflow::node_inputs(&mut graph, "40")
        .map_err(|message| FinishError::new("workflow_drift", &message))?
        .insert("clip".to_string(), Value::String(staged.to_string()));
    {
        let inputs = pinned_workflow::node_inputs(&mut graph, "44")
            .map_err(|message| FinishError::new("workflow_drift", &message))?;
        inputs.insert(
            "batch_index".to_string(),
            Value::from(facts.pinned_head_frames),
        );
        inputs.insert("length".to_string(), Value::from(facts.delivered_frames));
    }
    {
        let inputs = pinned_workflow::node_inputs(&mut graph, "45")
            .map_err(|message| FinishError::new("workflow_drift", &message))?;
        inputs.insert(
            "start_index".to_string(),
            json!((py_round(facts.pinned_head_frames as f64 / FPS * 1_000_000.0)) / 1_000_000.0),
        );
        inputs.insert(
            "duration".to_string(),
            json!((py_round(facts.delivered_frames as f64 / FPS * 1_000_000.0)) / 1_000_000.0),
        );
    }
    if !upscale {
        pinned_workflow::remove_nodes(&mut graph, &["41", "42", "43"]);
        pinned_workflow::set_link(&mut graph, "15", "samples", "40", 2)
            .map_err(|message| FinishError::new("workflow_drift", &message))?;
    }
    if !rife {
        pinned_workflow::remove_nodes(&mut graph, &["50", "51"]);
        pinned_workflow::set_link(&mut graph, "18", "images", "44", 0)
            .map_err(|message| FinishError::new("workflow_drift", &message))?;
        if let Ok(inputs) = pinned_workflow::node_inputs(&mut graph, "18") {
            inputs.insert("fps".to_string(), json!(FPS));
        }
    }
    pinned_workflow::check_edited(&graph, &workflow.manifest)
        .map_err(|message| FinishError::new("workflow_drift", &message))?;
    let output = output_facts(upscale, rife, facts);
    Ok(json!({
        "graph": graph,
        "effective_frames": output["frames"],
        "canvas": output["canvas"],
        "media": input_media(),
        "prompt_sent": null,
        "finish": {
            "relation": "finishes",
            "source": facts.self_id,
            "upscale": upscale,
            "rife": rife,
            "upscale_method": if upscale { Value::String("lbh".to_string()) } else { Value::Null },
            "megapixels": if upscale { json!(UPSCALE_MEGAPIXELS) } else { Value::Null },
            "fps": output["fps"],
            "frames": output["frames"],
            "canvas": output["canvas"],
            "source_canvas": {"width": facts.width, "height": facts.height},
            "source_frames": facts.delivered_frames
        }
    }))
}

fn staged_names(studio_job_id: &str) -> String {
    let tag = hex::encode(Sha256::digest(studio_job_id.as_bytes()));
    format!("{}_0", &tag[..16])
}

async fn stage_pair(
    client: &cineo_generation::ComfyClient,
    source: &Source,
    name: &str,
) -> Result<String, String> {
    let video =
        std::fs::read(&source.path).map_err(|_| "the take's file cannot be read".to_string())?;
    if sha256_bytes(&video) != source.facts.self_id {
        return Err("the take changed after it was checked".to_string());
    }
    let sidecar =
        cineo_generation::mctx::sidecar_bytes(&source.path).map_err(|error| error.message)?;
    let filename = format!("{name}.mp4");
    let answer = client
        .upload_file(&video, &filename, "output", STAGED, "video/mp4")
        .await
        .map_err(|_| "The input upload to ComfyUI did not complete".to_string())?;
    if answer.get("name").and_then(Value::as_str) != Some(filename.as_str())
        || answer.get("type").and_then(Value::as_str) != Some("output")
        || answer.get("subfolder").and_then(Value::as_str) != Some(STAGED)
    {
        return Err("ComfyUI did not keep the staged take under its name".to_string());
    }
    let sidecar_name = format!("{name}.mctx.safetensors");
    let answer = client
        .upload_file(
            &sidecar,
            &sidecar_name,
            "output",
            STAGED,
            "application/octet-stream",
        )
        .await
        .map_err(|_| "The input upload to ComfyUI did not complete".to_string())?;
    if answer.get("name").and_then(Value::as_str) != Some(sidecar_name.as_str())
        || answer.get("type").and_then(Value::as_str) != Some("output")
        || answer.get("subfolder").and_then(Value::as_str) != Some(STAGED)
    {
        return Err("ComfyUI did not keep the staged take under its name".to_string());
    }
    Ok(format!("{STAGED}/{filename}"))
}

fn refusal(error: &FinishError) -> Response {
    if error.code == "invalid_request" {
        Json(json!({
            "error": "Generation submission failed: Generation request is invalid",
            "reason_code": "invalid_request"
        }))
        .into_response()
    } else {
        Json(json!({
            "error": "Generation submission failed: Some settings are missing or not valid",
            "reason_code": "payload_invalid"
        }))
        .into_response()
    }
}

fn folder_refusal(code: &str) -> Response {
    Json(json!({
        "ok": false,
        "error": "Folder not approved.",
        "message": "Folder not approved.",
        "reason_code": code
    }))
    .into_response()
}

fn failed_receipt(home: &Path, job_id: &str, reason: &str, text: &str) -> Response {
    let row = cineo_generation::transition_job(home, job_id, "failed", Some(reason));
    let Some(row) = row else {
        return Json(json!({
            "error": text,
            "reason_code": reason
        }))
        .into_response();
    };
    let mut receipt = receipt_with_facts(home, &row);
    receipt["reason_text"] = Value::String(text.to_string());
    Json(receipt).into_response()
}

pub(crate) fn receipt_with_facts(home: &Path, row: &cineo_generation::JobRow) -> Value {
    let mut receipt = cineo_generation::receipt(row);
    if let Some(facts) = cineo_generation::take_facts::public_take_facts(home, &row.studio_job_id) {
        if let (Some(details), Some(facts)) = (
            receipt.get_mut("details").and_then(Value::as_object_mut),
            facts.as_object(),
        ) {
            for (key, value) in facts {
                details.insert(key.clone(), value.clone());
            }
        }
    }
    receipt
}

pub async fn finish(State(state): State<Arc<AppState>>, Json(body): Json<FinishBody>) -> Response {
    if body.client_request_id.len() > 200 || body.client_request_id.is_empty() {
        return Json(json!({
            "error": "Generation submission failed: Generation request is invalid",
            "reason_code": "invalid_request"
        }))
        .into_response();
    }
    if let Some(project_id) = body.project_id.as_deref() {
        if !valid_project_id(project_id) {
            return Json(json!({
                "error": "Generation submission failed: Generation request is invalid",
                "reason_code": "invalid_request"
            }))
            .into_response();
        }
    }
    let reference = body.project_ref.as_ref().map(|reference| {
        (
            reference.project_id.as_str(),
            reference.directory.as_deref(),
        )
    });
    let roots = match cineo_store::roots::resolve_roots(
        &state.layout.home,
        reference,
        &body.approved_roots,
        &[],
        false,
        cineo_store::roots::Caller::Artist,
    ) {
        Ok(roots) => roots,
        Err(error) => return folder_refusal(error.code()),
    };
    if let Err(error) = validate_plan(&body) {
        return refusal(&error);
    }
    let scope = match project_scope(&state, &body) {
        Ok(scope) => scope,
        Err(error) => return refusal(&error),
    };
    let project_id = scope.as_ref().map(|(project, _)| project.as_str());
    let source = match resolve_source(&state.layout.home, &body.studio_job_id, project_id) {
        Ok(source) => source,
        Err(error) => return refusal(&error),
    };
    let (destination, basename) = match destination(
        &state,
        scope.as_ref().map(|(_, directory)| directory.as_path()),
        &body,
    ) {
        Ok(destination) => destination,
        Err(error) => return refusal(&error),
    };
    let workflow =
        match pinned_workflow::load(&state, TARGET_ID, TARGET_MANIFEST_SHA, TARGET_API_SHA) {
            Ok(workflow) => workflow,
            Err(message) => return refusal(&FinishError::new("workflow_drift", &message)),
        };
    let request = json!({
        "schema": "studio.generation-request/1",
        "client_request_id": body.client_request_id,
        "provider_id": "comfyui-local",
        "target_id": TARGET_ID,
        "args": {
            "take": body.studio_job_id,
            "sha256": source.facts.self_id,
            "upscale": body.upscale,
            "rife": body.rife
        },
        "save_to": destination.to_string_lossy(),
        "approved_roots": roots,
        "project_id": project_id
    });
    let expected_hash = cineo_generation::request_hash(&request);
    let insert = cineo_generation::PendingComfyJobInsert {
        project_id: project_id.map(ToString::to_string),
        target_id: TARGET_ID.to_string(),
        client_request_id: body.client_request_id.clone(),
        requested_basename: basename,
        destination,
        request,
    };
    let row = match cineo_generation::insert_pending_comfy_job(&state.layout.home, &insert) {
        Ok(row) => row,
        Err(error) => {
            return Json(json!({"error": error.message, "reason_code": error.code})).into_response()
        }
    };
    if row.target_id != TARGET_ID || row.client_request_id != body.client_request_id {
        return Json(json!({
            "error": "Generation submission failed: This id was already used for another take",
            "reason_code": "request_id_conflict"
        }))
        .into_response();
    }
    if row.request_hash.as_deref() != Some(expected_hash.as_str()) {
        return Json(json!({
            "error": "Generation submission failed: This id was already used for another take",
            "reason_code": "request_id_conflict"
        }))
        .into_response();
    }
    if row.provider_job_id.is_some() || row.state != "submitting" {
        return Json(receipt_with_facts(&state.layout.home, &row)).into_response();
    }
    let health =
        workflow_static_health(&state, TARGET_ID, &workflow.manifest, &workflow.graph).await;
    if health.state != "ready_static" {
        let reason = health
            .reason_code
            .clone()
            .unwrap_or_else(|| "unverified_runtime".to_string());
        let text = public_reason(&reason).to_string();
        return failed_receipt(&state.layout.home, &row.studio_job_id, &reason, &text);
    }
    let origin = state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
    let Ok(client) = cineo_generation::ComfyClient::new(&origin) else {
        return failed_receipt(
            &state.layout.home,
            &row.studio_job_id,
            "unreachable",
            public_reason("unreachable"),
        );
    };
    let name = staged_names(&row.studio_job_id);
    let staged = match stage_pair(&client, &source, &name).await {
        Ok(staged) => staged,
        Err(message) => {
            return failed_receipt(
                &state.layout.home,
                &row.studio_job_id,
                "unreachable",
                &message,
            )
        }
    };
    let compiled = match compile(&workflow, &staged, body.upscale, body.rife, &source.facts) {
        Ok(compiled) => compiled,
        Err(error) => {
            return failed_receipt(
                &state.layout.home,
                &row.studio_job_id,
                &error.code,
                &error.message,
            )
        }
    };
    let provider_job_id = match client
        .submit(&compiled["graph"], &body.client_request_id)
        .await
    {
        Ok(provider_job_id) => provider_job_id,
        Err(error) => {
            let reason = if error.code == "rejected" {
                "provider_refused"
            } else {
                "unreachable"
            };
            return failed_receipt(
                &state.layout.home,
                &row.studio_job_id,
                reason,
                &error.message,
            );
        }
    };
    let Some(row) =
        cineo_generation::bind_comfy_job(&state.layout.home, &row.studio_job_id, &provider_job_id)
    else {
        return Json(json!({
            "error": "The job could not be updated",
            "reason_code": "ledger_unavailable"
        }))
        .into_response();
    };
    let mut finish = compiled["finish"].clone();
    finish["source_job"] = Value::String(source.row.studio_job_id.clone());
    let facts = json!({
        "effective_frames": compiled["effective_frames"],
        "canvas": compiled["canvas"],
        "media": compiled["media"],
        "prompt_sent": compiled["prompt_sent"],
        "finish": finish,
        "staged": [staged],
        "source_job": source.row.studio_job_id
    });
    let _ = cineo_generation::take_facts::merge_take_facts(
        &state.layout.home,
        &row.studio_job_id,
        &facts,
    );
    Json(receipt_with_facts(&state.layout.home, &row)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(home: &Path) -> AppState {
        let config = cineo_store::Config::load(Some(home.to_path_buf()));
        let layout = cineo_store::Layout::new(home);
        layout.create().unwrap();
        AppState::new(config, layout)
    }

    fn facts(delivered: i64) -> cineo_generation::mctx::PairFacts {
        cineo_generation::mctx::PairFacts {
            self_id: "a".repeat(64),
            width: 960,
            height: 544,
            delivered_frames: delivered,
            pinned_head_frames: 0,
            pinned_tail_frames: 0,
            raw_frames: delivered,
            parent_id: String::new(),
            relation: "root".to_string(),
        }
    }

    #[test]
    fn the_upscaler_targets_one_and_a_half_megapixels() {
        assert_eq!(upscaled_size(960, 544), (1664, 960));
        assert_eq!(upscaled_size(544, 960), (960, 1664));
        assert_eq!(upscaled_size(1280, 720), (1664, 928));
    }

    #[test]
    fn the_pinned_finish_graph_compiles_every_switch() {
        let home = tempfile::tempdir().unwrap();
        let state = state(home.path());
        let workflow =
            pinned_workflow::load(&state, TARGET_ID, TARGET_MANIFEST_SHA, TARGET_API_SHA).unwrap();
        let source = facts(107);

        let compiled = compile(
            &workflow,
            "studio-h3/staged/take_0.mp4",
            true,
            true,
            &source,
        )
        .unwrap();
        assert_eq!(compiled["effective_frames"], 213);
        assert_eq!(compiled["finish"]["fps"], 48.0);
        assert_eq!(compiled["canvas"]["width"], 1664);
        assert_eq!(
            compiled["graph"]["18"]["inputs"]["images"],
            json!(["51", 0])
        );

        let compiled = compile(
            &workflow,
            "studio-h3/staged/take_0.mp4",
            false,
            true,
            &source,
        )
        .unwrap();
        assert!(compiled["graph"].get("42").is_none());
        assert_eq!(
            compiled["graph"]["15"]["inputs"]["samples"],
            json!(["40", 2])
        );
        assert_eq!(compiled["canvas"]["width"], 960);

        let compiled = compile(
            &workflow,
            "studio-h3/staged/take_0.mp4",
            true,
            false,
            &source,
        )
        .unwrap();
        assert!(compiled["graph"].get("50").is_none());
        assert_eq!(
            compiled["graph"]["18"]["inputs"]["images"],
            json!(["44", 0])
        );
        assert_eq!(compiled["graph"]["18"]["inputs"]["fps"], 24.0);
        assert_eq!(compiled["effective_frames"], 107);

        let error = compile(
            &workflow,
            "studio-h3/staged/take_0.mp4",
            true,
            true,
            &facts(1),
        )
        .unwrap_err();
        assert_eq!(error.message, "this take is too short to finish");
    }
}
