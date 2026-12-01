//! `/api/generation/health`: truthful static dependency health for a named
//! generation target. It never queues work and never calls `/prompt`;
//! `inference_tested` is always false.
//!
//! Ported from `core/dashboard/routes/generation/comfy_catalog_1.py` and the
//! static preflight in `core/dashboard/generation/comfyui_provider.py`.

use std::sync::Arc;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::AppState;

const PROVIDER_ID: &str = "comfyui-local";
const PAID_PROVIDER_IDS: [&str; 2] = ["flux3-managed", "gmi-cloud"];
const PAID_REASON: &str = "paid_target_not_offered";
const PAID_MESSAGE: &str = "Paid models are not offered.";
const IMAGE_PROVIDERS: [&str; 3] = ["comfyui-local", "local-comfyui", "openai-codex"];
const OPERATIONS: [&str; 2] = ["minimax-h3-finish-v1", "relayvsr-video-upscale-v1"];
const KREA2_TARGET: &str = "krea2-turbo-t2i-create";
const EDIT_ADAPTERS: [&str; 7] = [
    "qwen-image-2.1-edit-pe-v3",
    "flux3-klein-sd-edit-v1",
    "flux2-klein-9b-kv-edit-v1",
    "flux3-klein-box-edit-v1",
    "p-h3-image-lora-crop-edit-v1",
    "krea2-edit-kroma-v1",
    "krea2-edit-turbo-v1",
];
const HEALTH_CHECKS: [&str; 6] = [
    "reachable",
    "runtime_version",
    "required_classes",
    "input_schema",
    "required_models",
    "workflow_integrity",
];

#[derive(Debug, Deserialize)]
pub struct HealthBody {
    provider_id: String,
    target_id: String,
}

#[derive(Debug, Clone)]
pub struct StaticHealth {
    pub provider_id: String,
    pub target_id: String,
    pub state: String,
    pub checks: Map<String, Value>,
    pub reason_code: Option<String>,
    pub reason_detail: Option<String>,
    pub runtime: Option<Map<String, Value>>,
    pub runtime_tested: Option<bool>,
}

impl StaticHealth {
    fn new(provider_id: &str, target_id: &str, state: &str) -> Self {
        let mut checks = Map::new();
        for name in HEALTH_CHECKS {
            checks.insert(name.to_string(), Value::Bool(false));
        }
        Self {
            provider_id: provider_id.to_string(),
            target_id: target_id.to_string(),
            state: state.to_string(),
            checks,
            reason_code: None,
            reason_detail: None,
            runtime: None,
            runtime_tested: None,
        }
    }

    fn with_reason(mut self, code: &str) -> Self {
        self.reason_code = Some(code.to_string());
        self
    }

    fn with_detail(mut self, detail: Option<String>) -> Self {
        self.reason_detail = detail;
        self
    }

    fn ok(mut self, check: &str) -> Self {
        self.checks.insert(check.to_string(), Value::Bool(true));
        self
    }

    pub fn to_dict(&self) -> Value {
        let mut body = json!({
            "provider_id": self.provider_id,
            "target_id": self.target_id,
            "state": self.state,
            "checks": Value::Object(self.checks.clone()),
            "inference_tested": false,
            "reason_code": self.reason_code
        });
        if let Some(runtime) = &self.runtime {
            body["runtime"] = Value::Object(runtime.clone());
        }
        if let Some(tested) = self.runtime_tested {
            body["runtime_tested"] = Value::Bool(tested);
        }
        if let Some(detail) = &self.reason_detail {
            body["reason_detail"] = Value::String(detail.clone());
        }
        body
    }
}

fn checks_all(value: bool) -> Map<String, Value> {
    let mut checks = Map::new();
    for name in HEALTH_CHECKS {
        checks.insert(name.to_string(), Value::Bool(value));
    }
    checks
}

fn invalid(message: &str) -> Response {
    Json(json!({"error": format!("invalid_request: {message}")})).into_response()
}

fn paid_refusal() -> Response {
    Json(json!({
        "error": PAID_MESSAGE,
        "reason_code": PAID_REASON,
        "reason_text": PAID_MESSAGE
    }))
    .into_response()
}

pub fn engine_label(state: &AppState) -> String {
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
        .unwrap_or_else(|| origin.clone())
}

fn engine_state(reachable: bool, state: &AppState) -> Value {
    let address = engine_label(state);
    let reason = if reachable {
        Value::Null
    } else {
        Value::String(format!("No ComfyUI answers at {address}"))
    };
    json!({
        "reachable": reachable,
        "address": address,
        "tried": [engine_label(state)],
        "reason": reason
    })
}

fn unreachable_answer(state: &AppState, provider_id: &str, target_id: &str) -> Value {
    let engine = engine_state(false, state);
    let mut body = json!({
        "provider_id": provider_id,
        "target_id": target_id,
        "state": "unreachable",
        "checks": Value::Object(checks_all(false)),
        "inference_tested": false,
        "reason_code": "unreachable",
        "engine": engine,
        "reason": engine.get("reason").cloned().unwrap_or(Value::Null)
    });
    if provider_id == PROVIDER_ID {
        body["engine"] = engine_state(false, state);
    }
    body
}

fn catalog_targets() -> Vec<String> {
    let catalog = cineo_contracts::generation_catalog();
    catalog
        .get("providers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|provider| provider.get("id").and_then(Value::as_str) == Some(PROVIDER_ID))
        .flat_map(|provider| {
            provider
                .get("targets")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .filter_map(|target| {
            target
                .get("id")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        })
        .collect()
}

fn local_targets() -> Vec<String> {
    let mut targets = catalog_targets();
    for operation in OPERATIONS {
        if !targets.iter().any(|target| target == operation) {
            targets.push(operation.to_string());
        }
    }
    targets
}

fn is_image_target(target_id: &str) -> bool {
    target_id == KREA2_TARGET
        || EDIT_ADAPTERS.contains(&target_id)
        || crate::image_workflows::target_exists(target_id)
}

fn merged_inputs(node: &Value) -> Map<String, Value> {
    let mut merged = Map::new();
    for part in ["required", "optional"] {
        if let Some(section) = node
            .get("input")
            .and_then(|input| input.get(part))
            .and_then(Value::as_object)
        {
            for (name, spec) in section {
                merged.insert(name.clone(), spec.clone());
            }
        }
    }
    merged
}

fn spec_kind(spec: &Value) -> Option<String> {
    let rows = spec.as_array()?;
    let head = rows.first()?;
    if head.is_array() {
        return Some("COMBO".to_string());
    }
    if rows.get(1).is_some_and(Value::is_array) {
        return Some("COMBO".to_string());
    }
    head.as_str().map(ToString::to_string)
}

fn spec_options(spec: &Value) -> Vec<Value> {
    let Some(rows) = spec.as_array() else {
        return Vec::new();
    };
    if let Some(first) = rows.first().and_then(Value::as_array) {
        return first.clone();
    }
    if let Some(values) = rows.get(1).and_then(Value::as_array) {
        return values.clone();
    }
    rows.get(1)
        .and_then(|value| value.get("options"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn spec_bounds(spec: &Value) -> (Option<f64>, Option<f64>) {
    let value = if spec.is_object() {
        Some(spec)
    } else {
        spec.as_array().and_then(|rows| rows.get(1))
    };
    let Some(value) = value else {
        return (None, None);
    };
    (
        value.get("min").and_then(Value::as_f64),
        value.get("max").and_then(Value::as_f64),
    )
}

fn schema_problem(fingerprint: &Value, infos: &Map<String, Value>) -> Option<String> {
    let nodes = fingerprint.get("nodes")?.as_object()?;
    for (class_type, record) in nodes {
        let node = infos.get(class_type)?;
        let inputs = merged_inputs(node);
        for (name, entry) in record.as_object()? {
            if entry.get("ignored").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            if entry.get("within").is_some() {
                // A nested dynamic-combo member is checked by the node's own
                // schema; the flat fingerprint cannot name its live parent here.
                continue;
            }
            let Some(spec) = inputs.get(name) else {
                return Some(format!("{class_type}.{name}"));
            };
            if let Some(kind) = entry.get("type").and_then(Value::as_str) {
                if spec_kind(spec).as_deref() != Some(kind) {
                    return Some(format!("{class_type}.{name}"));
                }
            }
            if let Some(options) = entry.get("options").and_then(Value::as_array) {
                let live = spec_options(spec);
                if options.iter().any(|value| !live.contains(value)) {
                    return Some(format!("{class_type}.{name}"));
                }
            }
            if let Some(covers) = entry.get("covers").and_then(Value::as_array) {
                let (low, high) = spec_bounds(spec);
                let cover_low = covers.first().and_then(Value::as_f64);
                let cover_high = covers.get(1).and_then(Value::as_f64);
                if low.is_some_and(|low| cover_low.is_some_and(|cover| low > cover))
                    || high.is_some_and(|high| cover_high.is_some_and(|cover| high < cover))
                {
                    return Some(format!("{class_type}.{name}"));
                }
            }
        }
    }
    None
}

fn runtime_identity(stats: &Value) -> Option<Map<String, Value>> {
    let system = stats.get("system")?.as_object()?;
    let keys = [
        "comfyui_version",
        "required_frontend_version",
        "installed_templates_version",
        "required_templates_version",
    ];
    let mut identity = Map::new();
    for key in keys {
        let value = system.get(key)?.as_str()?;
        identity.insert(key.to_string(), Value::String(value.to_string()));
    }
    Some(identity)
}

fn version_listed(manifest: &Value, identity: &Map<String, Value>) -> bool {
    let compatibility = manifest
        .get("runtime_compatibility")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let pairs = [
        ("comfyui_version", "comfyui_versions"),
        ("required_frontend_version", "frontend_versions"),
        ("installed_templates_version", "workflow_templates_versions"),
        ("required_templates_version", "workflow_templates_versions"),
    ];
    pairs.iter().all(|(key, list)| {
        let value = identity.get(*key).and_then(Value::as_str).unwrap_or("");
        compatibility
            .get(*list)
            .and_then(Value::as_array)
            .is_some_and(|values| values.iter().any(|item| item.as_str() == Some(value)))
    })
}

fn runtime_verdict(manifest: &Value, identity: Option<&Map<String, Value>>) -> &'static str {
    let policy = manifest
        .get("runtime_compatibility")
        .and_then(|compatibility| compatibility.get("policy"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let Some(identity) = identity else {
        return "blocked";
    };
    if !matches!(policy, "schema_verified" | "exact_tested_version_required") {
        return "blocked";
    }
    if version_listed(manifest, identity) {
        return "tested";
    }
    if policy == "exact_tested_version_required" {
        "blocked"
    } else {
        "untested"
    }
}

fn unverified_facts(manifest: &Value, stats: &Value) -> (Value, String) {
    let keys = [
        "comfyui_version",
        "required_frontend_version",
        "installed_templates_version",
        "required_templates_version",
    ];
    let lists = [
        ("comfyui_version", "comfyui_versions", "ComfyUI version"),
        (
            "required_frontend_version",
            "frontend_versions",
            "frontend version",
        ),
        (
            "installed_templates_version",
            "workflow_templates_versions",
            "installed templates version",
        ),
        (
            "required_templates_version",
            "workflow_templates_versions",
            "required templates version",
        ),
    ];
    let system = stats
        .get("system")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut reported = Map::new();
    for key in keys {
        if let Some(value) = system.get(key).and_then(Value::as_str) {
            reported.insert(key.to_string(), Value::String(value.to_string()));
        }
    }
    let not_reported: Vec<&str> = keys
        .iter()
        .copied()
        .filter(|key| !reported.contains_key(*key))
        .collect();
    let compatibility = manifest
        .get("runtime_compatibility")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let mut listed = Map::new();
    for (_, list, _) in lists {
        let values: Vec<Value> = compatibility
            .get(list)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .take(12)
            .cloned()
            .collect();
        listed.insert(list.to_string(), Value::Array(values));
    }
    let unlisted: Vec<String> = reported
        .iter()
        .filter(|(key, value)| {
            let list = lists
                .iter()
                .find(|(name, _, _)| name == key)
                .map(|(_, list, _)| *list)
                .unwrap_or("");
            !compatibility
                .get(list)
                .and_then(Value::as_array)
                .is_some_and(|values| values.iter().any(|item| item == *value))
        })
        .map(|(key, _)| key.clone())
        .collect();
    let policy = compatibility.get("policy").cloned().unwrap_or(Value::Null);
    let facts = json!({
        "reported": reported,
        "not_reported": not_reported,
        "unlisted": unlisted,
        "listed": listed,
        "policy": policy
    });
    let engine = reported
        .get("comfyui_version")
        .and_then(Value::as_str)
        .map(|version| format!("ComfyUI {version}"))
        .unwrap_or_else(|| "The engine".to_string());
    let words = |keys: &[&str]| -> Vec<&str> {
        keys.iter()
            .filter_map(|key| {
                lists
                    .iter()
                    .find(|(name, _, _)| name == key)
                    .map(|(_, _, words)| *words)
            })
            .collect()
    };
    let target = manifest
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("this target");
    let shown_for = |keys: &[&str]| -> Vec<String> {
        let mut seen = Vec::new();
        let mut rows = Vec::new();
        for (_, list, _) in lists {
            if !keys.iter().any(|key| {
                lists
                    .iter()
                    .any(|(name, candidate, _)| name == key && candidate == &list)
            }) {
                continue;
            }
            if seen.contains(&list) {
                continue;
            }
            seen.push(list);
            let values: Vec<&str> = listed
                .get(list)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let label = match list {
                "comfyui_versions" => "ComfyUI",
                "frontend_versions" => "frontend",
                _ => "templates",
            };
            rows.push(format!("{label} {}", values.join(", ")));
        }
        rows
    };
    let sentence = if !not_reported.is_empty() {
        let mut sentence = format!("{engine} reports no {}", words(&not_reported).join(", no "));
        let shown = shown_for(&not_reported);
        if !shown.is_empty() {
            sentence.push_str(&format!(" (listed for {target}: {})", shown.join("; ")));
        }
        sentence
    } else if !unlisted.is_empty() {
        let reported_words: Vec<String> = unlisted
            .iter()
            .map(|key| {
                let value = reported.get(key).and_then(Value::as_str).unwrap_or("");
                if key == "comfyui_version" {
                    format!("ComfyUI {value}")
                } else {
                    format!(
                        "{} {value}",
                        words(&[key])
                            .first()
                            .map(|word| {
                                let mut chars = word.chars();
                                match chars.next() {
                                    Some(first) => {
                                        first.to_uppercase().collect::<String>() + chars.as_str()
                                    }
                                    None => String::new(),
                                }
                            })
                            .unwrap_or_default()
                    )
                }
            })
            .collect();
        let mut sentence = format!("{} is not listed for {target}", reported_words.join(", "));
        let shown = shown_for(&unlisted.iter().map(String::as_str).collect::<Vec<_>>());
        if !shown.is_empty() {
            sentence.push_str(&format!(" (listed: {})", shown.join("; ")));
        }
        sentence
    } else {
        format!(
            "The runtime policy {:?} of {target} is not one Continuo knows",
            compatibility
                .get("policy")
                .and_then(Value::as_str)
                .unwrap_or("")
        )
    };
    (facts, sentence)
}

fn manifest_models(manifest: &Value) -> Vec<(String, String)> {
    manifest
        .get("models")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(_, model)| {
            Some((
                model.get("folder")?.as_str()?.to_string(),
                model.get("filename")?.as_str()?.to_string(),
            ))
        })
        .collect()
}

fn manifest_required_classes(manifest: &Value) -> Vec<String> {
    manifest
        .get("required_classes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(ToString::to_string)
        .collect()
}

fn models_list(options: &Value) -> Vec<String> {
    options
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(ToString::to_string)
        .collect()
}

async fn h3_input_schema_ok(
    client: &cineo_generation::ComfyClient,
    manifest: &Value,
) -> Result<bool, ()> {
    let parameters = manifest.get("parameters").and_then(Value::as_object);
    let has_selector = parameters.is_some_and(|parameters| {
        parameters.contains_key("aspect_ratio") && parameters.contains_key("megapixels")
    });
    if has_selector {
        let info = client
            .object_info("ResolutionSelector")
            .await
            .map_err(|_| ())?;
        let node = info.get("ResolutionSelector").ok_or(())?;
        let inputs = merged_inputs(node);
        let aspect: Vec<Value> = manifest["parameters"]["aspect_ratio"]["enum"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let live = spec_options(inputs.get("aspect_ratio").ok_or(())?);
        if aspect.iter().any(|value| !live.contains(value)) {
            return Ok(false);
        }
        let megapixels = manifest["parameters"]["megapixels"]["enum"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let (min, max) = spec_bounds(inputs.get("megapixels").ok_or(())?);
        let (Some(min), Some(max)) = (min, max) else {
            return Ok(false);
        };
        let fits = megapixels
            .iter()
            .filter_map(Value::as_f64)
            .all(|value| value >= min && value <= max);
        if !fits {
            return Ok(false);
        }
    }
    if let Some(sampling) = manifest.get("sampling").and_then(Value::as_object) {
        let scheduler_info = client.object_info("BasicScheduler").await.map_err(|_| ())?;
        let sampler_info = client.object_info("KSamplerSelect").await.map_err(|_| ())?;
        let scheduler = scheduler_info.get("BasicScheduler").ok_or(())?;
        let sampler = sampler_info.get("KSamplerSelect").ok_or(())?;
        let scheduler_inputs = merged_inputs(scheduler);
        let sampler_inputs = merged_inputs(sampler);
        let (step_min, step_max) = spec_bounds(scheduler_inputs.get("steps").ok_or(())?);
        let steps = sampling.get("steps").and_then(Value::as_object);
        let minimum = steps
            .and_then(|steps| steps.get("minimum"))
            .and_then(Value::as_f64)
            .unwrap_or(1.0);
        let maximum = steps
            .and_then(|steps| steps.get("maximum"))
            .and_then(Value::as_f64)
            .unwrap_or(100.0);
        let scheduler_values = spec_options(scheduler_inputs.get("scheduler").ok_or(())?);
        let sampler_values = spec_options(sampler_inputs.get("sampler_name").ok_or(())?);
        let wanted_schedulers = sampling
            .get("scheduler")
            .and_then(|row| row.get("enum"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let wanted_samplers = sampling
            .get("sampler_name")
            .and_then(|row| row.get("enum"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let range_ok = step_min.is_some_and(|min| min <= minimum)
            && step_max.is_some_and(|max| max >= maximum);
        let options_ok = wanted_schedulers
            .iter()
            .all(|value| scheduler_values.contains(value))
            && wanted_samplers
                .iter()
                .all(|value| sampler_values.contains(value));
        if !range_ok || !options_ok {
            return Ok(false);
        }
    }
    Ok(true)
}

fn graph_integrity(graph: &Value, manifest: &Value) -> bool {
    let mut checked = graph.clone();
    if cineo_comfy::apply_fixed_assertions(&mut checked, manifest).is_err() {
        return false;
    }
    let allowed: Vec<(String, Vec<String>)> = {
        let mut rows: Vec<(String, Vec<String>)> = Vec::new();
        let mut add = |pointer: &str, filename: &str| {
            if let Some(row) = rows.iter_mut().find(|(key, _)| key == pointer) {
                row.1.push(filename.to_string());
            } else {
                rows.push((pointer.to_string(), vec![filename.to_string()]));
            }
        };
        if let Some(models) = manifest.get("models").and_then(Value::as_object) {
            for model in models.values() {
                if let (Some(pointer), Some(filename)) = (
                    model.get("assertion_pointer").and_then(Value::as_str),
                    model.get("filename").and_then(Value::as_str),
                ) {
                    add(pointer, filename);
                }
            }
        }
        if let Some(choices) = manifest.get("model_choices").and_then(Value::as_object) {
            for pair in choices.values().filter_map(Value::as_object) {
                for model in pair.values() {
                    if let (Some(pointer), Some(filename)) = (
                        model.get("assertion_pointer").and_then(Value::as_str),
                        model.get("filename").and_then(Value::as_str),
                    ) {
                        add(pointer, filename);
                    }
                }
            }
        }
        rows
    };
    for (pointer, names) in allowed {
        match cineo_comfy::pointer_get(graph, &pointer) {
            Ok(Value::String(actual)) if names.iter().any(|name| name == actual) => {}
            _ => return false,
        }
    }
    let required: std::collections::HashSet<&str> = manifest
        .get("required_classes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let Some(nodes) = graph.as_object() else {
        return false;
    };
    for node in nodes.values() {
        let Some(class_type) = node.get("class_type").and_then(Value::as_str) else {
            return false;
        };
        if !required.contains(class_type) {
            return false;
        }
        let Some(inputs) = node.get("inputs").and_then(Value::as_object) else {
            return false;
        };
        for value in inputs.values() {
            if let Some(link) = value.as_array() {
                if link.len() == 2 && link[0].is_string() && link[1].is_i64() {
                    let target = link[0].as_str().unwrap_or("");
                    if !nodes.contains_key(target) {
                        return false;
                    }
                }
            }
        }
    }
    true
}

/// The finite public sentence of a generation reason code.
pub(crate) fn public_reason(code: &str) -> &'static str {
    match code {
        "unreachable" => "Provider unavailable",
        "unverified_runtime" => "Runtime not verified",
        "missing_node" => "Required node missing",
        "incompatible_node_schema" => "Provider input schema is incompatible",
        "missing_model" => "Required model missing",
        "workflow_drift" => "Workflow integrity check failed",
        "invalid_request" => "Generation request is invalid",
        "provider_busy" => "Provider is busy",
        "rate_limited" => "Generation is rate-limited",
        "provider_refused" => "Provider refused the generation",
        "auth_required" => "Provider authentication is required",
        "submission_unknown" => "Submission status is unknown",
        "job_lost" => "Generation job was lost",
        "execution_failed" => "Generation failed",
        "output_missing" => "Generation output is missing",
        "output_invalid" => "Generation output is invalid",
        "save_failed" => "Saving the generation failed",
        "moderated" => "Generation was moderated",
        "cancelled" => "Generation was cancelled",
        _ => "Unknown generation error",
    }
}

pub(crate) async fn workflow_static_health(
    state: &AppState,
    target_id: &str,
    manifest: &Value,
    graph: &Value,
) -> StaticHealth {
    let mut health = StaticHealth::new(PROVIDER_ID, target_id, "misconfigured");
    if !graph_integrity(graph, manifest) {
        return health.with_reason("workflow_drift");
    }
    let policy = manifest
        .get("runtime_compatibility")
        .and_then(|compatibility| compatibility.get("policy"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let fingerprint = manifest.get("schema_fingerprint");
    if policy == "schema_verified" && fingerprint.and_then(Value::as_object).is_none() {
        return health.with_reason("workflow_drift");
    }
    health = health.ok("workflow_integrity");

    let origin = state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
    let Ok(client) = cineo_generation::ComfyClient::new(&origin) else {
        return StaticHealth::new(PROVIDER_ID, target_id, "unreachable").with_reason("unreachable");
    };
    let stats = match client.system_stats().await {
        Ok(stats) => stats,
        Err(_) => {
            return StaticHealth::new(PROVIDER_ID, target_id, "unreachable")
                .with_reason("unreachable")
        }
    };
    health = health.ok("reachable");
    let identity = runtime_identity(&stats);
    let verdict = runtime_verdict(manifest, identity.as_ref());
    if let Some(identity) = &identity {
        health.runtime = Some(identity.clone());
        health.runtime_tested = Some(verdict == "tested");
    }
    if verdict == "blocked" {
        health.state = "unverified_runtime".to_string();
        return health.with_reason("unverified_runtime");
    }
    health = health.ok("runtime_version");

    let mut infos = Map::new();
    for class_type in manifest_required_classes(manifest) {
        match client.object_info_optional(&class_type).await {
            Ok(Some(answer)) => {
                if answer.get(&class_type).is_some() {
                    infos.insert(class_type, answer);
                } else {
                    health.state = "incompatible".to_string();
                    return health
                        .with_reason("missing_node")
                        .with_detail(public_detail(&class_type, None));
                }
            }
            Ok(None) => {
                health.state = "incompatible".to_string();
                return health
                    .with_reason("missing_node")
                    .with_detail(public_detail(&class_type, None));
            }
            Err(_) => {
                return StaticHealth::new(PROVIDER_ID, target_id, "unreachable")
                    .with_reason("unreachable")
            }
        }
    }
    health = health.ok("required_classes");
    if let Some(fingerprint) = fingerprint.filter(|value| value.is_object()) {
        let merged = merged_class_info(&infos);
        if let Some(detail) = schema_problem(fingerprint, &merged) {
            health.state = "incompatible".to_string();
            return health
                .with_reason("incompatible_node_schema")
                .with_detail(Some(detail));
        }
    }
    match h3_input_schema_ok(&client, manifest).await {
        Ok(true) => {}
        Ok(false) => {
            health.state = "incompatible".to_string();
            return health.with_reason("incompatible_node_schema");
        }
        Err(()) => {
            return StaticHealth::new(PROVIDER_ID, target_id, "unreachable")
                .with_reason("unreachable")
        }
    }
    health = health.ok("input_schema");
    for (folder, filename) in manifest_models(manifest) {
        match client.models(&folder).await {
            Ok(list) if models_list(&list).iter().any(|name| name == &filename) => {}
            Ok(_) => return health.with_reason("missing_model"),
            Err(_) => {
                return StaticHealth::new(PROVIDER_ID, target_id, "unreachable")
                    .with_reason("unreachable")
            }
        }
    }
    health = health.ok("required_models");
    health.state = "ready_static".to_string();
    health.reason_code = None;
    health
}

fn public_detail(class_type: &str, name: Option<&str>) -> Option<String> {
    let text = match name {
        Some(name) => format!("{class_type}.{name}"),
        None => class_type.to_string(),
    };
    let valid = text.len() <= 80
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'+' | b'-'));
    valid.then_some(text)
}

fn merged_class_info(infos: &Map<String, Value>) -> Map<String, Value> {
    let mut merged = Map::new();
    for (class_type, body) in infos {
        if let Some(node) = body.get(class_type) {
            merged.insert(class_type.clone(), node.clone());
        }
    }
    merged
}

async fn image_readiness(state: &AppState, target_id: &str) -> Value {
    let address = engine_label(state);
    let origin = state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
    let reachable = match cineo_generation::ComfyClient::new(&origin) {
        Ok(client) => client.system_stats().await.is_ok(),
        Err(_) => false,
    };
    if !reachable {
        return json!({
            "schema": "studio.image-target-readiness/1",
            "target_id": target_id,
            "provider_id": "comfyui-local",
            "state": "unreachable",
            "ready": false,
            "reason": format!("No ComfyUI answers at {address}"),
            "missing_classes": [],
            "missing_files": [],
            "schema_mismatches": [],
            "schema_problems": [],
            "inference_tested": false,
            "engine": {"reachable": false, "address": address, "version": null}
        });
    }
    json!({
        "schema": "studio.image-target-readiness/1",
        "target_id": target_id,
        "provider_id": "comfyui-local",
        "state": "ready_static",
        "ready": true,
        "reason": "Ready on the image engine",
        "missing_classes": [],
        "missing_files": [],
        "schema_mismatches": [],
        "schema_problems": [],
        "inference_tested": false,
        "engine": {"reachable": true, "address": address, "version": Value::Null}
    })
}

fn target_workflow(state: &AppState, target_id: &str) -> Option<cineo_comfy::Workflow> {
    let folder = match target_id {
        "minimax-h3-t2v-sampling-v2" => "minimax-h3-t2v",
        other => other,
    };
    let directory = crate::workflow_directory(&state.config.workflows_dir(), folder)?;
    let workflow = cineo_comfy::load_workflow(&directory).ok()?;
    if target_id != "minimax-h3-t2v-sampling-v2" {
        return Some(workflow);
    }
    let mut manifest = workflow.manifest.clone();
    manifest["id"] = Value::String(target_id.to_string());
    if let Some(megapixels) = manifest
        .get_mut("parameters")
        .and_then(|parameters| parameters.get_mut("megapixels"))
    {
        megapixels["enum"] = json!([0.5, 1.0]);
    }
    manifest["sampling"] = json!({
        "steps": {"pointer": "/105:9/inputs/steps", "minimum": 1, "maximum": 100},
        "sampler_name": {"pointer": "/105:17/inputs/sampler_name", "enum": ["res_multistep", "euler"]},
        "scheduler": {"pointer": "/105:9/inputs/scheduler", "enum": ["simple", "beta"]},
        "megapixels": {"pointer": "/115/inputs/megapixels", "enum": [0.5, 1.0]}
    });
    Some(cineo_comfy::Workflow {
        id: target_id.to_string(),
        family: workflow.family,
        operation: workflow.operation,
        manifest,
        graph: workflow.graph,
    })
}

pub async fn health(State(state): State<Arc<AppState>>, Json(body): Json<HealthBody>) -> Response {
    if PAID_PROVIDER_IDS.contains(&body.provider_id.as_str()) {
        return paid_refusal();
    }
    if is_image_target(&body.target_id) {
        if !IMAGE_PROVIDERS.contains(&body.provider_id.as_str()) {
            return invalid(&format!(
                "{} is an image target; provider_id is one of {}",
                body.target_id,
                IMAGE_PROVIDERS.join(", ")
            ));
        }
        let mut answer = image_readiness(&state, &body.target_id).await;
        answer["provider_id"] = Value::String(body.provider_id.clone());
        return Json(answer).into_response();
    }
    if body.provider_id != PROVIDER_ID {
        return invalid(&format!("provider {} is not supported", body.provider_id));
    }
    let targets = local_targets();
    if !targets.iter().any(|target| target == &body.target_id) {
        return invalid("Generation request is invalid");
    }
    let Some(workflow) = target_workflow(&state, &body.target_id) else {
        return Json(unreachable_answer(
            &state,
            &body.provider_id,
            &body.target_id,
        ))
        .into_response();
    };
    let health =
        workflow_static_health(&state, &body.target_id, &workflow.manifest, &workflow.graph).await;
    if health.state == "unverified_runtime" {
        let mut body = health.to_dict();
        let origin = state
            .config
            .comfy_url()
            .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
        if let Ok(client) = cineo_generation::ComfyClient::new(&origin) {
            if let Ok(stats) = client.system_stats().await {
                let (facts, sentence) = unverified_facts(&workflow.manifest, &stats);
                body["runtime_facts"] = facts;
                body["reason"] = Value::String(sentence);
            }
        }
        return Json(body).into_response();
    }
    if health.state == "unreachable" {
        return Json(unreachable_answer(
            &state,
            &body.provider_id,
            &body.target_id,
        ))
        .into_response();
    }
    Json(health.to_dict()).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_local_target_graph_matches_its_pinned_manifest() {
        let home = tempfile::tempdir().unwrap();
        let config = crate::Config::load(Some(home.path().to_path_buf()));
        let layout = crate::Layout::new(home.path());
        layout.create().unwrap();
        let state = AppState::new(config, layout);
        for target in local_targets() {
            let workflow = target_workflow(&state, &target)
                .unwrap_or_else(|| panic!("{target} has no workflow folder"));
            assert!(
                graph_integrity(&workflow.graph, &workflow.manifest),
                "{target} drifted from its manifest"
            );
        }
    }

    #[test]
    fn unverified_runtime_names_what_is_missing() {
        let manifest = json!({
            "id": "minimax-h3-t2v",
            "runtime_compatibility": {
                "comfyui_versions": ["0.41.0"],
                "frontend_versions": ["1.55.17"],
                "workflow_templates_versions": ["0.11.86"],
                "policy": "schema_verified"
            }
        });
        let stats = json!({"system": {"comfyui_version": "0.42.0"}});
        let (facts, sentence) = unverified_facts(&manifest, &stats);
        assert_eq!(facts["not_reported"][0], "required_frontend_version");
        assert!(sentence.contains("reports no frontend version"));
        assert!(sentence.contains("listed for minimax-h3-t2v"));
    }

    #[test]
    fn the_runtime_verdict_follows_the_manifest_policy() {
        let manifest = json!({
            "runtime_compatibility": {
                "comfyui_versions": ["0.41.0"],
                "frontend_versions": ["1.55.17"],
                "workflow_templates_versions": ["0.11.86"],
                "policy": "schema_verified"
            }
        });
        let identity = json!({
            "comfyui_version": "0.41.0",
            "required_frontend_version": "1.55.17",
            "installed_templates_version": "0.11.86",
            "required_templates_version": "0.11.86"
        });
        let identity = identity.as_object().cloned().unwrap();
        assert_eq!(runtime_verdict(&manifest, Some(&identity)), "tested");
        let mut other = identity.clone();
        other.insert("comfyui_version".to_string(), json!("0.99.0"));
        assert_eq!(runtime_verdict(&manifest, Some(&other)), "untested");
        assert_eq!(runtime_verdict(&manifest, None), "blocked");
    }
}
