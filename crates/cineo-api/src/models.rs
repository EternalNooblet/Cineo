//! `/api/models/catalog` and `/api/models/missing`: the public model-family
//! catalog with this machine's files, and the model-source checklist. Ported
//! from `core/dashboard/generation/model_catalog.py`,
//! `core/dashboard/routes/generation/model_catalog_1.py` and
//! `core/dashboard/routes/generation/model_sources_1.py`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::stream::{self, StreamExt};
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::comfy;
use crate::AppState;

const MODEL_SUFFIXES: &[&str] = &[
    ".safetensors",
    ".gguf",
    ".ckpt",
    ".pt",
    ".pth",
    ".bin",
    ".sft",
];
const MAX_DEPTH: usize = 3;
const MAX_ENTRIES: usize = 4000;
const MAX_SCAN: usize = 20000;
const HASH_INLINE_BYTES: u64 = 64 << 20;
const DEFAULT_KINDS: [&str; 2] = ["image", "video"];

fn error(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": message}})),
    )
        .into_response()
}

fn catalog_unavailable() -> Response {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "model_catalog_unavailable",
        "Model catalog is unavailable",
    )
}

fn folder_error(failure: &comfy::FolderError) -> Response {
    error(
        StatusCode::CONFLICT,
        "comfy_folder_invalid",
        &failure.message,
    )
}

fn now() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

// --- catalog route -------------------------------------------------------------------------

fn parse_catalog_body(body: &Value) -> Result<(bool, Option<Vec<String>>), ()> {
    let object = body.as_object().ok_or(())?;
    if object
        .keys()
        .any(|key| !matches!(key.as_str(), "check_classes" | "kinds"))
    {
        return Err(());
    }
    let check_classes = match object.get("check_classes") {
        None => true,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err(()),
    };
    let kinds = match object.get("kinds") {
        None | Some(Value::Null) => None,
        Some(Value::Array(items)) => {
            let mut kinds = Vec::new();
            for item in items {
                let Some(kind) = item.as_str() else {
                    return Err(());
                };
                if !matches!(kind, "image" | "video" | "voice") {
                    return Err(());
                }
                kinds.push(kind.to_string());
            }
            Some(kinds)
        }
        Some(_) => return Err(()),
    };
    Ok((check_classes, kinds))
}

fn invalid_catalog_request() -> Response {
    error(
        StatusCode::UNPROCESSABLE_ENTITY,
        "invalid_model_catalog_request",
        "Model catalog request is invalid",
    )
}

pub async fn catalog(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let (check_classes, kinds) = match parse_catalog_body(&body) {
        Ok(parsed) => parsed,
        Err(()) => return invalid_catalog_request(),
    };
    if let Some(kinds) = kinds.as_deref() {
        if kinds.is_empty()
            || kinds.len() > 3
            || kinds
                .iter()
                .any(|kind| !matches!(kind.as_str(), "image" | "video" | "voice"))
        {
            return invalid_catalog_request();
        }
    }
    let config = comfy::reload(&state).await;
    let root = match comfy::comfy_root(&config) {
        Ok(root) => root,
        Err(failure) => return folder_error(&failure),
    };
    let kinds: Vec<String> =
        kinds.unwrap_or_else(|| DEFAULT_KINDS.iter().map(ToString::to_string).collect());
    let catalog_value = cineo_contracts::model_catalog_v1();
    let required = required_classes(&catalog_value);
    let mut classes: Option<HashSet<String>> = None;
    let mut engine_files: HashSet<String> = HashSet::new();
    let mut readiness: Option<HashMap<String, Value>> = None;
    let mut engine = None;
    if check_classes {
        let origin = match comfy::comfy_origin(&config).await {
            Ok(origin) => origin,
            Err(_) => {
                return error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "model_catalog_unavailable",
                    "Model catalog is unavailable",
                )
            }
        };
        let (probed, files, version) = probe_engine(&origin, &required).await;
        classes = probed;
        engine_files = files;
        let engine_version = version;
        let found = discover(&root);
        let found = with_engine_files(&found, &engine_files);
        let unreachable = comfy::unreachable_reason(&config);
        readiness = Some(readiness_map(
            &catalog_value,
            classes.as_ref(),
            &found,
            engine_version.as_deref(),
            Some(&unreachable),
        ));
        engine = Some(comfy::engine_state(&config, Some(classes.is_some())).await);
    }
    let found = {
        let scanned = discover(&root);
        with_engine_files(&scanned, &engine_files)
    };
    let evidence = cineo_contracts::model_evidence_v1();
    let mut out = match build_catalog(
        &catalog_value,
        &found,
        classes.as_ref(),
        &kinds,
        &evidence,
        readiness.as_ref(),
    ) {
        Ok(out) => out,
        Err(_) => return catalog_unavailable(),
    };
    add_submit_rows(&mut out);
    if let Some(engine) = engine {
        out["engine"] = engine;
    }
    Json(out).into_response()
}

fn discover(root: &Path) -> HashMap<String, BTreeSet<String>> {
    let roots = comfy::model_roots(root);
    let mut found = HashMap::new();
    for (kind, paths) in roots {
        let mut names = BTreeSet::new();
        let mut budget = MAX_SCAN;
        for path in paths {
            if scan_root(&path, &mut names, &mut budget) {
                break;
            }
        }
        found.insert(kind.to_string(), names);
    }
    found
}

fn scan_root(root: &Path, names: &mut BTreeSet<String>, budget: &mut usize) -> bool {
    let Ok(metadata) = std::fs::symlink_metadata(root) else {
        return false;
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return false;
    }
    let mut stack = vec![(root.to_path_buf(), String::new(), 1_usize)];
    while let Some((directory, prefix, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        let mut listing: Vec<_> = entries.flatten().collect();
        listing.sort_by_key(|entry| entry.file_name());
        for entry in listing {
            if *budget == 0 {
                return true;
            }
            *budget -= 1;
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            let relative = format!("{prefix}{}", entry.file_name().to_string_lossy());
            if file_type.is_dir() {
                if depth < MAX_DEPTH {
                    stack.push((entry.path(), format!("{relative}/"), depth + 1));
                }
            } else if file_type.is_file() {
                let name = entry.file_name().to_string_lossy().to_lowercase();
                if MODEL_SUFFIXES.iter().any(|suffix| name.ends_with(suffix)) {
                    if names.len() >= MAX_ENTRIES {
                        return true;
                    }
                    names.insert(relative);
                }
            }
        }
    }
    false
}

fn with_engine_files(
    found: &HashMap<String, BTreeSet<String>>,
    engine_files: &HashSet<String>,
) -> HashMap<String, BTreeSet<String>> {
    if engine_files.is_empty() {
        return found.clone();
    }
    found
        .iter()
        .map(|(kind, names)| {
            let mut names = names.clone();
            names.extend(engine_files.iter().cloned());
            (kind.clone(), names)
        })
        .collect()
}

fn required_classes(catalog: &Value) -> Vec<String> {
    let mut names = BTreeSet::new();
    if let Some(families) = catalog.get("families").and_then(Value::as_array) {
        for family in families {
            let Some(variants) = family.get("variants").and_then(Value::as_array) else {
                continue;
            };
            for variant in variants {
                if let Some(entries) = variant.get("required_classes").and_then(Value::as_array) {
                    for entry in entries {
                        match entry {
                            Value::String(name) => {
                                names.insert(name.clone());
                            }
                            Value::Array(options) => {
                                for option in options.iter().filter_map(Value::as_str) {
                                    names.insert(option.to_string());
                                }
                            }
                            _ => {}
                        }
                    }
                }
                if let Some(stages) = variant.get("stages").and_then(Value::as_array) {
                    for stage in stages {
                        if let Some(classes) = stage.get("classes").and_then(Value::as_array) {
                            for class in classes.iter().filter_map(Value::as_str) {
                                names.insert(class.to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    names.into_iter().collect()
}

async fn probe_engine(
    origin: &str,
    required: &[String],
) -> (Option<HashSet<String>>, HashSet<String>, Option<String>) {
    let Ok(client) = cineo_generation::ComfyClient::new(origin) else {
        return (None, HashSet::new(), None);
    };
    let client = Arc::new(client);
    let stats = client.system_stats().await;
    let version = stats.as_ref().ok().and_then(|stats| {
        stats
            .get("system")
            .and_then(|system| system.get("comfyui_version"))
            .and_then(Value::as_str)
            .map(ToString::to_string)
    });
    if stats.is_err() {
        return (None, HashSet::new(), version);
    }
    let worked = tokio::time::timeout(Duration::from_secs(20), async {
        let bodies = stream::iter(required.iter().cloned())
            .map(|class| {
                let client = Arc::clone(&client);
                async move {
                    let body = client.object_info(&class).await.map_err(|_| ())?;
                    Ok::<_, ()>((class, body))
                }
            })
            .buffer_unordered(8)
            .collect::<Vec<_>>()
            .await;
        let mut classes = HashSet::new();
        let mut infos = Vec::new();
        for item in bodies {
            let (class, body) = item.map_err(|_| ())?;
            if body
                .as_object()
                .is_some_and(|object| object.contains_key(&class))
            {
                classes.insert(class);
            }
            infos.push(body);
        }
        Ok::<_, ()>((classes, engine_file_names(&infos)))
    })
    .await;
    match worked {
        Ok(Ok((classes, files))) => (Some(classes), files, version),
        _ => (None, HashSet::new(), version),
    }
}

fn engine_file_names(infos: &[Value]) -> HashSet<String> {
    let mut names = HashSet::new();
    for info in infos {
        let Some(nodes) = info.as_object() else {
            continue;
        };
        for node in nodes.values() {
            let Some(inputs) = node.get("input").and_then(Value::as_object) else {
                continue;
            };
            for group in inputs.values() {
                let Some(group) = group.as_object() else {
                    continue;
                };
                for spec in group.values() {
                    let Some(spec) = spec.as_array() else {
                        continue;
                    };
                    let options = match spec.first().and_then(Value::as_array) {
                        Some(options) => Some(options),
                        None => spec
                            .get(1)
                            .and_then(|value| value.get("options"))
                            .and_then(Value::as_array),
                    };
                    for option in options.into_iter().flatten().filter_map(Value::as_str) {
                        if option.len() < 400
                            && Path::new(option)
                                .extension()
                                .and_then(|extension| extension.to_str())
                                .is_some_and(|extension| {
                                    let extension = extension.to_ascii_lowercase();
                                    MODEL_SUFFIXES
                                        .iter()
                                        .any(|suffix| suffix.trim_start_matches('.') == extension)
                                })
                        {
                            names.insert(option.replace('\\', "/"));
                        }
                    }
                }
            }
        }
    }
    names
}

fn health(
    variant: &Value,
    found: &HashMap<String, BTreeSet<String>>,
    classes: Option<&HashSet<String>>,
    checked_at: &str,
) -> Value {
    let mut missing_files = Vec::new();
    if let Some(files) = variant.get("files").and_then(Value::as_object) {
        for spec in files.values() {
            if spec.get("required").and_then(Value::as_bool) != Some(true) {
                continue;
            }
            let folder = spec.get("folder").and_then(Value::as_str).unwrap_or("");
            let names: Vec<String> = spec
                .get("names")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect();
            if !names.iter().any(|name| present(found, folder, name)) {
                missing_files.push(names.join(" | "));
            }
        }
    }
    let mut missing_classes = None;
    if let Some(classes) = classes {
        let mut missing = Vec::new();
        if let Some(entries) = variant.get("required_classes").and_then(Value::as_array) {
            for entry in entries {
                let options: Vec<String> = match entry {
                    Value::String(name) => vec![name.clone()],
                    Value::Array(options) => options
                        .iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect(),
                    _ => Vec::new(),
                };
                if !options.iter().any(|name| classes.contains(name)) {
                    missing.push(options.join(" | "));
                }
            }
        }
        missing_classes = Some(missing);
    }
    let state = if !missing_files.is_empty()
        || missing_classes
            .as_ref()
            .is_some_and(|missing| !missing.is_empty())
    {
        "missing"
    } else if missing_classes.is_none() {
        "unchecked"
    } else {
        "ready"
    };
    json!({
        "state": state,
        "selectable": state != "missing",
        "missing_files": missing_files,
        "missing_classes": missing_classes,
        "checked_at": checked_at
    })
}

fn present(found: &HashMap<String, BTreeSet<String>>, folder: &str, name: &str) -> bool {
    found.get(folder).is_some_and(|names| names.contains(name))
}

fn variant_files(variant: &Value, found: &HashMap<String, BTreeSet<String>>) -> Value {
    let mut out = Map::new();
    if let Some(files) = variant.get("files").and_then(Value::as_object) {
        for (role, spec) in files {
            let folder = spec.get("folder").and_then(Value::as_str).unwrap_or("");
            let rows: Vec<Value> = spec
                .get("names")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|name| json!({"name": name, "present": present(found, folder, name)}))
                .collect();
            out.insert(role.clone(), Value::Array(rows));
        }
    }
    Value::Object(out)
}

fn variant_evidence(evidence: &Value, family_id: &str, variant_id: &str) -> Value {
    let key = format!("{family_id}/{variant_id}");
    let Some(entry) = evidence
        .get("variants")
        .and_then(|variants| variants.get(&key))
    else {
        return json!({"state": "unproven", "reason": "No render through the Suite on record"});
    };
    let state = entry.get("state").and_then(Value::as_str).unwrap_or("");
    let date = entry.get("date").and_then(Value::as_str).unwrap_or("");
    let mut out = Map::new();
    out.insert("state".into(), Value::String(state.to_string()));
    out.insert("date".into(), Value::String(date.to_string()));
    if let Some(seconds) = entry.get("seconds") {
        out.insert("seconds".into(), seconds.clone());
    }
    let reason = if state == "rendered" {
        match entry.get("seconds") {
            Some(seconds) => format!("Rendered {date} in {} s", format_number(seconds)),
            None => format!("Rendered {date}"),
        }
    } else {
        format!(
            "Fails in the image engine: {}",
            entry.get("error").and_then(Value::as_str).unwrap_or("")
        )
    };
    out.insert("reason".into(), Value::String(reason));
    if let Some(comfyui) = entry.get("comfyui").and_then(Value::as_str) {
        out.insert("comfyui".into(), Value::String(comfyui.to_string()));
    }
    Value::Object(out)
}

fn format_number(value: &Value) -> String {
    if let Some(number) = value.as_f64() {
        if number.fract() == 0.0 {
            format!("{}", number as i64)
        } else {
            format!("{number}")
        }
    } else {
        value.to_string()
    }
}

const IMAGE_WORKFLOW_ADAPTERS: &[&str] = &[
    "qwen_image_2_1",
    "anima",
    "flux2_klein",
    "ideogram4",
    "moss_image",
    "flux3_klein",
    "p_h3_image",
    "minimax_h3_image",
    "krea2",
    "gpt_image",
];

const DECLARED_REASON: &str = "Declared only: no Suite workflow runs this variant";
const KREA2_TARGET: &str = "krea2-turbo-t2i-create";

fn readiness_map(
    catalog: &Value,
    classes: Option<&HashSet<String>>,
    found: &HashMap<String, BTreeSet<String>>,
    version: Option<&str>,
    unreachable: Option<&str>,
) -> HashMap<String, Value> {
    let engine = version
        .map(|version| format!("ComfyUI {version}"))
        .unwrap_or_else(|| "The image engine".to_string());
    let mut out = HashMap::new();
    if classes.is_none() {
        let reason = unreachable.unwrap_or("The image engine does not answer");
        if let Some(families) = catalog.get("families").and_then(Value::as_array) {
            for family in families {
                if family.get("kind").and_then(Value::as_str) != Some("image") {
                    continue;
                }
                let Some(variants) = family.get("variants").and_then(Value::as_array) else {
                    continue;
                };
                for variant in variants {
                    let target = variant
                        .get("workflow")
                        .and_then(|workflow| workflow.get("descriptor"))
                        .and_then(|descriptor| descriptor.get("target_id"))
                        .and_then(Value::as_str)
                        .unwrap_or_else(|| {
                            if variant
                                .get("suite_targets")
                                .and_then(Value::as_array)
                                .is_some_and(|targets| targets == &[json!(KREA2_TARGET)])
                            {
                                KREA2_TARGET
                            } else {
                                ""
                            }
                        });
                    if target.is_empty() {
                        continue;
                    }
                    let answer = json!({
                        "schema": "studio.image-target-readiness/1",
                        "target_id": target,
                        "provider_id": "comfyui-local",
                        "state": "unreachable",
                        "ready": false,
                        "reason": reason,
                        "missing_classes": [],
                        "missing_files": [],
                        "schema_mismatches": [],
                        "schema_problems": [],
                        "inference_tested": false,
                        "engine": {"reachable": false, "address": null, "version": null}
                    });
                    if target == KREA2_TARGET {
                        let profile = variant.get("id").and_then(Value::as_str).unwrap_or("turbo");
                        let mut profiles = Map::new();
                        profiles.insert(profile.to_string(), answer.clone());
                        let mut with_profiles = answer;
                        with_profiles["profiles"] = Value::Object(profiles);
                        out.insert(target.to_string(), with_profiles);
                    } else {
                        out.insert(target.to_string(), answer);
                    }
                }
            }
        }
        return out;
    }
    let Some(families) = catalog.get("families").and_then(Value::as_array) else {
        return out;
    };
    for family in families {
        if family.get("kind").and_then(Value::as_str) != Some("image") {
            continue;
        }
        let Some(variants) = family.get("variants").and_then(Value::as_array) else {
            continue;
        };
        for variant in variants {
            let target = variant
                .get("workflow")
                .and_then(|workflow| workflow.get("descriptor"))
                .and_then(|descriptor| descriptor.get("target_id"))
                .and_then(Value::as_str)
                .unwrap_or_else(|| {
                    if variant
                        .get("suite_targets")
                        .and_then(Value::as_array)
                        .is_some_and(|targets| targets == &[json!(KREA2_TARGET)])
                    {
                        KREA2_TARGET
                    } else {
                        ""
                    }
                });
            if target.is_empty() {
                continue;
            }
            let variant_health = health(variant, found, classes, &now());
            let missing_classes = variant_health["missing_classes"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let missing_files = variant_health["missing_files"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let mut parts = Vec::new();
            if !missing_classes.is_empty() {
                parts.push(format!(
                    "{engine} has no node {}",
                    missing_classes
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            if !missing_files.is_empty() {
                parts.push(format!(
                    "{engine} does not list {}",
                    missing_files
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            let ready = parts.is_empty();
            let reason = if ready {
                format!("Ready on {engine}")
            } else {
                parts.join("; ")
            };
            let answer = json!({
                "schema": "studio.image-target-readiness/1",
                "target_id": target,
                "provider_id": "comfyui-local",
                "state": if ready { "ready_static" } else { "missing" },
                "ready": ready,
                "reason": reason,
                "missing_classes": missing_classes,
                "missing_files": missing_files,
                "schema_mismatches": [],
                "schema_problems": [],
                "inference_tested": false,
                "engine": {"reachable": true, "address": null, "version": version}
            });
            if target == KREA2_TARGET {
                let profile = variant.get("id").and_then(Value::as_str).unwrap_or("turbo");
                let mut profiles = Map::new();
                profiles.insert(profile.to_string(), answer.clone());
                let mut with_profiles = answer.clone();
                with_profiles["profiles"] = Value::Object(profiles);
                out.insert(target.to_string(), with_profiles);
            } else {
                out.insert(target.to_string(), answer);
            }
        }
    }
    out
}

fn krea2_answer(readiness: Option<&HashMap<String, Value>>, profile: &str) -> Option<Value> {
    let answer = readiness?.get(KREA2_TARGET)?;
    if answer.get("state").and_then(Value::as_str) == Some("unreachable") {
        return Some(answer.clone());
    }
    answer
        .get("profiles")
        .and_then(|profiles| profiles.get(profile))
        .cloned()
        .or_else(|| Some(answer.clone()))
}

fn build_catalog(
    catalog: &Value,
    found: &HashMap<String, BTreeSet<String>>,
    classes: Option<&HashSet<String>>,
    kinds: &[String],
    evidence: &Value,
    readiness: Option<&HashMap<String, Value>>,
) -> Result<Value, ()> {
    let checked_at = now();
    let wanted: HashSet<&str> = kinds.iter().map(String::as_str).collect();
    let connected = false;
    let mut families = Vec::new();
    let Some(raw_families) = catalog.get("families").and_then(Value::as_array) else {
        return Err(());
    };
    for family in raw_families {
        let kind = family.get("kind").and_then(Value::as_str).unwrap_or("");
        if !wanted.contains(kind) {
            continue;
        }
        let family_id = family.get("id").and_then(Value::as_str).unwrap_or("");
        let mut variants = Vec::new();
        for variant in family
            .get("variants")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let variant_id = variant.get("id").and_then(Value::as_str).unwrap_or("");
            let workflow_descriptor = variant
                .get("workflow")
                .and_then(|workflow| workflow.get("descriptor"))
                .cloned();
            let mut targets: Vec<String> = variant
                .get("suite_targets")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect();
            let variant_health = health(variant, found, classes, &checked_at);
            let proof = variant_evidence(evidence, family_id, variant_id);
            if let Some(workflow) = workflow_descriptor.as_ref() {
                if IMAGE_WORKFLOW_ADAPTERS.contains(&family_id) {
                    if let Some(target) = workflow.get("target_id").and_then(Value::as_str) {
                        targets = vec![target.to_string()];
                    }
                }
            }
            let offered = !targets.is_empty() && kind == "image";
            let mut availability: Option<&'static str> = None;
            let mut reason: Option<String> = None;
            let provider_group = family.get("provider_group").is_some();
            if offered && provider_group {
                if connected {
                    availability = Some("runnable");
                    reason = Some("Connected".to_string());
                } else {
                    availability = Some("unavailable");
                    reason = Some("Not connected".to_string());
                }
            } else if offered
                && !variant_health["missing_files"]
                    .as_array()
                    .is_none_or(|files| files.is_empty())
            {
                let missing = variant_health["missing_files"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ");
                availability = Some("unavailable");
                reason = Some(format!("Missing model files: {missing}"));
            } else if offered && proof.get("state").and_then(Value::as_str) == Some("failed") {
                availability = Some("unavailable");
                reason = proof
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
            } else if offered
                && workflow_descriptor.is_some()
                && IMAGE_WORKFLOW_ADAPTERS.contains(&family_id)
            {
                let target = workflow_descriptor
                    .as_ref()
                    .and_then(|workflow| workflow.get("target_id"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let ready = readiness.and_then(|readiness| readiness.get(target));
                let proof_fact = match proof.get("comfyui").and_then(Value::as_str) {
                    Some(comfyui) => format!(
                        "{} on ComfyUI {comfyui}",
                        proof.get("reason").and_then(Value::as_str).unwrap_or("")
                    ),
                    None => proof
                        .get("reason")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                };
                match ready {
                    None => {
                        availability = Some("runnable");
                        reason = Some(proof_fact);
                    }
                    Some(ready) if ready["ready"].as_bool().unwrap_or(false) => {
                        availability = Some("runnable");
                        reason = Some(format!(
                            "{} · {proof_fact}",
                            ready["reason"].as_str().unwrap_or("")
                        ));
                    }
                    Some(ready) => {
                        availability = Some("unavailable");
                        reason = ready
                            .get("reason")
                            .and_then(Value::as_str)
                            .map(ToString::to_string);
                    }
                }
            } else if offered
                && targets == [KREA2_TARGET.to_string()]
                && krea2_answer(readiness, variant_id).is_some()
            {
                let ready = krea2_answer(readiness, variant_id).unwrap_or(Value::Null);
                let proof_fact = match proof.get("comfyui").and_then(Value::as_str) {
                    Some(comfyui) => format!(
                        "{} on ComfyUI {comfyui}",
                        proof.get("reason").and_then(Value::as_str).unwrap_or("")
                    ),
                    None => proof
                        .get("reason")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                };
                if ready["ready"].as_bool().unwrap_or(false) {
                    availability = Some("runnable");
                    reason = Some(format!(
                        "{} · {proof_fact}",
                        ready["reason"].as_str().unwrap_or("")
                    ));
                } else {
                    availability = Some("unavailable");
                    reason = ready
                        .get("reason")
                        .and_then(Value::as_str)
                        .map(ToString::to_string);
                }
            } else if offered {
                availability = Some("runnable");
                reason = Some(
                    proof
                        .get("reason")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                );
            } else if kind == "image" && workflow_descriptor.is_none() {
                availability = Some("declared");
                reason = Some(DECLARED_REASON.to_string());
            }
            if availability == Some("unavailable") {
                targets.clear();
            }
            let mut workflow = workflow_descriptor.clone();
            if let (Some(workflow), true) =
                (&mut workflow, IMAGE_WORKFLOW_ADAPTERS.contains(&family_id))
            {
                if let Some(object) = workflow.as_object_mut() {
                    object.insert(
                        "availability".into(),
                        availability
                            .map(|value| Value::String(value.to_string()))
                            .unwrap_or(Value::Null),
                    );
                    object.insert(
                        "reason".into(),
                        reason
                            .as_ref()
                            .map(|value| Value::String(value.clone()))
                            .unwrap_or(Value::Null),
                    );
                    object.insert(
                        "run".into(),
                        run_descriptor(
                            object
                                .get("target_id")
                                .and_then(Value::as_str)
                                .unwrap_or(""),
                            family_id,
                        ),
                    );
                }
            }
            let presets: Vec<Value> = variant
                .get("presets")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|preset| {
                    json!({
                        "id": preset.get("id"),
                        "label": preset.get("label"),
                        "values": preset.get("values")
                    })
                })
                .collect();
            let mut evidence_row = proof;
            if let Some(availability) = availability {
                evidence_row["availability"] = json!(availability);
                evidence_row["reason"] = json!(reason);
            }
            let mut row = Map::new();
            row.insert(
                "id".into(),
                variant.get("id").cloned().unwrap_or(Value::Null),
            );
            row.insert(
                "label".into(),
                variant.get("label").cloned().unwrap_or(Value::Null),
            );
            row.insert(
                "operations".into(),
                variant
                    .get("operations")
                    .cloned()
                    .unwrap_or_else(|| json!([])),
            );
            row.insert(
                "prompt_grammar".into(),
                variant
                    .get("prompt_grammar")
                    .cloned()
                    .unwrap_or(Value::Null),
            );
            row.insert(
                "inputs".into(),
                variant.get("inputs").cloned().unwrap_or_else(|| json!([])),
            );
            row.insert("presets".into(), Value::Array(presets));
            row.insert("files".into(), variant_files(variant, found));
            row.insert("health".into(), variant_health);
            row.insert("evidence".into(), evidence_row);
            row.insert(
                "lora_max".into(),
                variant.get("lora_max").cloned().unwrap_or(Value::Null),
            );
            row.insert(
                "resolution".into(),
                variant.get("resolution").cloned().unwrap_or(Value::Null),
            );
            row.insert(
                "stages".into(),
                variant.get("stages").cloned().unwrap_or_else(|| json!([])),
            );
            row.insert(
                "notes".into(),
                variant.get("notes").cloned().unwrap_or_else(|| json!([])),
            );
            row.insert(
                "suite_targets".into(),
                Value::Array(targets.into_iter().map(Value::String).collect()),
            );
            if let Some(workflow) = workflow {
                row.insert("workflow".into(), workflow);
            }
            variants.push(Value::Object(row));
        }
        let mut family_row = Map::new();
        family_row.insert(
            "id".into(),
            family.get("id").cloned().unwrap_or(Value::Null),
        );
        family_row.insert(
            "label".into(),
            family.get("label").cloned().unwrap_or(Value::Null),
        );
        family_row.insert(
            "kind".into(),
            family.get("kind").cloned().unwrap_or(Value::Null),
        );
        family_row.insert(
            "prompt_grammar".into(),
            family.get("prompt_grammar").cloned().unwrap_or(Value::Null),
        );
        family_row.insert("variants".into(), Value::Array(variants));
        if let Some(group) = family.get("provider_group").and_then(Value::as_object) {
            let mut group = group.clone();
            group.insert("connected".into(), Value::Bool(connected));
            family_row.insert("provider_group".into(), Value::Object(group));
        }
        families.push(Value::Object(family_row));
    }
    Ok(json!({"schema": "studio.model-catalog/1", "families": families}))
}

const LORA_ROOTS: &[&str] = &[
    "anima-turbo-create-v1",
    "flux2-klein-9b-t2i-v1",
    "flux3-klein-sd-create-v1",
    "moss-image-sft-create-v1",
    "qwen-image-2.1-create-pe-v3-v2",
    "qwen-image-2.1-edit-pe-v3-v2",
    "krea2-general-edit-v2",
    "krea2-identity-edit-v2",
    "p-h3-image-lora-t2i-v1",
    "p-h3-image-lora-edit-v1",
    "ideogram4-create-v1",
];

const LORA_UNSUPPORTED: &[(&str, &str)] = &[
    (
        "gpt-image-2-create-v1",
        "GPT Image is made by your ChatGPT (Codex) subscription; it takes no LoRA",
    ),
    (
        "gpt-image-2-edit-v1",
        "GPT Image is made by your ChatGPT (Codex) subscription; it takes no LoRA",
    ),
    (
        "minimax-h3-image-create-v1",
        "MiniMax H3 video LoRAs were trained on another transformer; MiniMax-H3-Image takes none of them",
    ),
];

const LORA_EVIDENCE: &[(&str, &str)] = &[
    ("anima-turbo-create-v1", "2026-10-21"),
    ("qwen-image-2.1-create-pe-v3-v2", "2026-10-21"),
    ("krea2-general-edit-v2", "2026-10-21"),
];

fn family_label(family_id: &str) -> String {
    match family_id {
        "anima" => "Anima",
        "flux2_klein" => "FLUX.2 Klein",
        "flux3_klein" => "FLUX.3 Klein",
        "moss_image" => "MOSS-Image",
        "qwen_image_2_1" => "Qwen-Image 2.1",
        "krea2" => "Krea 2",
        "ideogram4" => "Ideogram 4",
        "p_h3_image" => "MiniMax H3",
        "minimax_h3_image" => "MiniMax-H3-Image",
        other => other,
    }
    .to_string()
}

fn lora_support(target_id: &str, family_id: &str) -> Value {
    let label = family_label(family_id);
    if let Some((_, reason)) = LORA_UNSUPPORTED
        .iter()
        .find(|(target, _)| *target == target_id)
    {
        return json!({
            "state": "unsupported",
            "available": false,
            "family": label,
            "reason": reason
        });
    }
    if !LORA_ROOTS.contains(&target_id) {
        return json!({
            "state": "unsupported",
            "available": false,
            "family": label,
            "reason": "This model's workflow takes no LoRA"
        });
    }
    let proof = LORA_EVIDENCE
        .iter()
        .find(|(target, _)| *target == target_id)
        .map(|(_, date)| *date);
    let offered = json!({
        "available": true,
        "family": label,
        "max": 32,
        "strength": {"min": 0.0, "max": 2.0},
        "roles": ["style", "character", "subject", "detail", "other"]
    });
    let article = if label
        .chars()
        .next()
        .is_some_and(|character| "AEIOU".contains(character.to_ascii_uppercase()))
    {
        "an"
    } else {
        "a"
    };
    let (state, reason) = match proof {
        None => (
            "wired",
            format!("No render with {article} {label} LoRA on record"),
        ),
        Some(date) => (
            "rendered",
            format!("Rendered with {article} {label} LoRA on {date}"),
        ),
    };
    let mut out = offered.as_object().cloned().unwrap_or_default();
    out.insert("state".into(), Value::String(state.to_string()));
    out.insert("reason".into(), Value::String(reason));
    Value::Object(out)
}

fn run_descriptor(target_id: &str, family_id: &str) -> Value {
    let mut out = Map::new();
    if matches!(target_id, "gpt-image-2-create-v1" | "gpt-image-2-edit-v1") {
        out.insert("batch".into(), json!({"min": 1, "max": 1, "seed": "none"}));
    } else {
        out.insert(
            "batch".into(),
            json!({"min": 1, "max": 8, "seed": "seed + index"}),
        );
    }
    out.insert("loras".into(), lora_support(target_id, family_id));
    if target_id == "ideogram4-create-v1" {
        out.insert("size".into(), json!({"max_side_px": 2048}));
    } else if target_id == "minimax-h3-image-create-v1" {
        out.insert("size".into(), json!({"soft_above_mp_with_references": 4.0}));
    }
    Value::Object(out)
}

fn add_submit_rows(out: &mut Value) {
    let render_spec = cineo_contracts::krea2_render_spec_v2();
    let Some(families) = out.get_mut("families").and_then(Value::as_array_mut) else {
        return;
    };
    for family in families {
        if family.get("kind").and_then(Value::as_str) != Some("image") {
            continue;
        }
        let family_id = family
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let Some(variants) = family.get_mut("variants").and_then(Value::as_array_mut) else {
            continue;
        };
        for variant in variants {
            let target = variant
                .get("workflow")
                .and_then(|workflow| workflow.get("target_id"))
                .and_then(Value::as_str)
                .map(ToString::to_string);
            if let Some(target) = target {
                variant["submit"] = json!({
                    "tool": "continuo_image_workflow_submit",
                    "target_id": target
                });
                continue;
            }
            let variant_id = variant.get("id").and_then(Value::as_str).unwrap_or("");
            if family_id != "krea2" || !matches!(variant_id, "turbo" | "raw") {
                continue;
            }
            let profile = &render_spec["profiles"][variant_id];
            let values = &profile["values"];
            variant["submit"] = json!({
                "tool": "continuo_image_submit",
                "render_spec": {
                    "schema": "studio.krea2-render-spec/2",
                    "profile": variant_id,
                    "steps": values["steps"],
                    "cfg": values["cfg"],
                    "sampler": values["sampler"],
                    "scheduler": values["scheduler"],
                    "seed": 0,
                    "width": 1024,
                    "height": 1024,
                    "batch_size": 1,
                    "batch_index": 0,
                    "negative": "",
                    "loras": [],
                    "files": profile["files"]
                }
            });
        }
    }
}

// --- models/missing ------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct MissingQuery {
    workflow: Option<String>,
}

fn workflow_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9.\-]{0,79}$").expect("workflow regex"))
}

pub async fn missing(
    State(state): State<Arc<AppState>>,
    Query(query): Query<MissingQuery>,
) -> Response {
    let workflow = query.workflow.filter(|value| !value.is_empty());
    if let Some(workflow) = workflow.as_deref() {
        if !workflow_re().is_match(workflow) {
            return error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_request",
                "workflow is an id like minimax-h3-frames-v1",
            );
        }
    }
    let config = comfy::reload(&state).await;
    let models_root = match comfy::comfy_models(&config) {
        Ok(Some(models)) => models,
        Ok(None) => match comfy::comfy_root(&config) {
            Ok(root) => root.join("models"),
            Err(failure) => return folder_error(&failure),
        },
        Err(failure) => return folder_error(&failure),
    };
    let sources = cineo_contracts::model_sources();
    let answer = match models_missing(&state, &models_root, &sources, workflow.as_deref()) {
        Ok(answer) => answer,
        Err(failure) => return failure.response(),
    };
    let engine = comfy::engine_state(&config, None).await;
    let mut out = answer;
    out["engine"] = engine;
    Json(out).into_response()
}

fn models_hash_path(state: &AppState) -> Option<PathBuf> {
    let root =
        cineo_store::roots::state_root(&state.layout.home.join("plugin-data"), "model-hashes.json")
            .ok()?;
    Some(root.join("model-hashes.json"))
}

fn read_hash_cache(path: Option<&Path>) -> HashMap<String, String> {
    let Some(path) = path else {
        return HashMap::new();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return HashMap::new();
    };
    let Ok(Value::Object(object)) = serde_json::from_str::<Value>(&text) else {
        return HashMap::new();
    };
    object
        .into_iter()
        .filter_map(|(key, value)| value.as_str().map(|value| (key, value.to_string())))
        .collect()
}

fn write_hash_cache(path: Option<&Path>, cache: &HashMap<String, String>) {
    let Some(path) = path else {
        return;
    };
    let value = serde_json::to_vec(&cache).unwrap_or_else(|_| b"{}".to_vec());
    let _ = cineo_store::atomic_write(path, &value, 0o600);
}

fn hash_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut digest = Sha256::new();
    std::io::copy(&mut file, &mut digest)?;
    Ok(format!("{:x}", digest.finalize()))
}

fn text_sha256(path: &Path) -> Option<String> {
    if std::fs::metadata(path).ok()?.len() > 64 * 1024 {
        return None;
    }
    let text = std::fs::read(path).ok()?;
    let text = String::from_utf8(text).ok()?;
    let text = text.replace("\r\n", "\n");
    Some(format!("{:x}", Sha256::digest(text.trim().as_bytes())))
}

fn hash_key(path: &Path) -> Option<(String, u64)> {
    let metadata = std::fs::metadata(path).ok()?;
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    Some((
        format!("{}|{}|{}", path.display(), metadata.len(), modified),
        metadata.len(),
    ))
}

fn hash_ready(
    path: &Path,
    cache: &HashMap<String, String>,
    cache_path: Option<PathBuf>,
) -> Option<String> {
    let (key, size) = hash_key(path)?;
    if let Some(hash) = cache.get(&key) {
        return Some(hash.clone());
    }
    if size <= HASH_INLINE_BYTES {
        let hash = hash_file(path).ok()?;
        update_hash_cache(cache_path.as_deref(), &key, &hash);
        return Some(hash);
    }
    static PENDING: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let pending = PENDING.get_or_init(|| Mutex::new(HashSet::new()));
    {
        let mut pending = pending.lock().expect("hash pending lock");
        if !pending.insert(key.clone()) {
            return None;
        }
    }
    let path = path.to_path_buf();
    std::thread::spawn(move || {
        if let Ok(hash) = hash_file(&path) {
            update_hash_cache(cache_path.as_deref(), &key, &hash);
        }
        if let Some(pending) = PENDING.get() {
            pending.lock().expect("hash pending lock").remove(&key);
        }
    });
    None
}

fn update_hash_cache(path: Option<&Path>, key: &str, hash: &str) {
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().expect("hash cache lock");
    let mut cache = read_hash_cache(path);
    cache.insert(key.to_string(), hash.to_string());
    write_hash_cache(path, &cache);
}

fn model_folder_roots(models_root: &Path, folder: &str) -> Vec<PathBuf> {
    let aliases: &[&str] = match folder {
        "diffusion_models" => &["diffusion_models", "unet"],
        "text_encoders" => &["text_encoders", "clip"],
        other => &[other],
    };
    let mut roots: Vec<PathBuf> = aliases
        .iter()
        .map(|alias| models_root.join(alias))
        .collect();
    for (base, section) in comfy::extra_model_paths(models_root.parent().unwrap_or(models_root)) {
        let Some((_, lines)) = section.iter().find(|(key, _)| key == folder) else {
            continue;
        };
        for line in lines.iter().take(16) {
            let candidate = base.join(line);
            if !roots.contains(&candidate) {
                roots.push(candidate);
            }
        }
    }
    roots
}

fn model_file_path(models_root: &Path, folder: &str, name: &str) -> PathBuf {
    let roots = model_folder_roots(models_root, folder);
    for root in &roots {
        let candidate = root.join(name);
        if candidate.is_file() {
            return candidate;
        }
    }
    roots
        .first()
        .cloned()
        .unwrap_or_else(|| models_root.join(folder).join(name))
}

struct MissingFailure {
    status: StatusCode,
    code: &'static str,
    message: &'static str,
}

impl MissingFailure {
    fn response(self) -> Response {
        error(self.status, self.code, self.message)
    }
}

fn models_missing(
    state: &AppState,
    models_root: &Path,
    sources: &Value,
    workflow: Option<&str>,
) -> Result<Value, MissingFailure> {
    let Some(models) = sources.get("models").and_then(Value::as_object) else {
        return Err(MissingFailure {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "model_sources_unavailable",
            message: "The model source list is unavailable",
        });
    };
    let Some(workflows) = sources.get("workflows").and_then(Value::as_object) else {
        return Err(MissingFailure {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "model_sources_unavailable",
            message: "The model source list is unavailable",
        });
    };
    if let Some(workflow) = workflow {
        if !workflows.contains_key(workflow) {
            return Err(MissingFailure {
                status: StatusCode::NOT_FOUND,
                code: "unknown_workflow",
                message: "That workflow is not in the catalog",
            });
        }
    }
    let cache_path = models_hash_path(state);
    let cache = read_hash_cache(cache_path.as_deref());
    let workflow_ids: Vec<String> = match workflow {
        Some(workflow) => vec![workflow.to_string()],
        None => {
            let mut ids: Vec<String> = workflows.keys().cloned().collect();
            ids.sort();
            ids
        }
    };
    let mut answer = Map::new();
    for workflow_id in workflow_ids {
        let Some(workflow_row) = workflows.get(&workflow_id) else {
            continue;
        };
        let mut missing = Vec::new();
        for key in workflow_row
            .get("models")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let Some(entry) = models.get(key) else {
                continue;
            };
            let name = entry.get("name").and_then(Value::as_str).unwrap_or("");
            let folder = entry.get("folder").and_then(Value::as_str).unwrap_or("");
            let path = model_file_path(models_root, folder, name);
            let state_name = if !path.is_file() {
                Some("absent")
            } else {
                let bytes = entry.get("bytes").and_then(Value::as_i64);
                let text = entry.get("text_sha256").and_then(Value::as_str);
                let sha = entry.get("sha256").and_then(Value::as_str);
                if let Some(bytes) = bytes {
                    if text.is_none()
                        && std::fs::metadata(&path)
                            .map(|metadata| metadata.len() != bytes as u64)
                            .unwrap_or(false)
                    {
                        Some("wrong_hash")
                    } else if let Some(expected) = text {
                        if text_sha256(&path).as_deref() == Some(expected) {
                            None
                        } else {
                            Some("wrong_hash")
                        }
                    } else if let Some(expected) = sha {
                        match hash_ready(&path, &cache, cache_path.clone()) {
                            None => Some("unverified"),
                            Some(digest) if digest != expected => Some("wrong_hash"),
                            Some(_) => None,
                        }
                    } else {
                        None
                    }
                } else if let Some(expected) = text {
                    if text_sha256(&path).as_deref() == Some(expected) {
                        None
                    } else {
                        Some("wrong_hash")
                    }
                } else if let Some(expected) = sha {
                    match hash_ready(&path, &cache, cache_path.clone()) {
                        None => Some("unverified"),
                        Some(digest) if digest != expected => Some("wrong_hash"),
                        Some(_) => None,
                    }
                } else {
                    None
                }
            };
            let Some(state_name) = state_name else {
                continue;
            };
            let bytes = entry.get("bytes").and_then(Value::as_i64);
            let gb = bytes.filter(|bytes| *bytes > 0).map(|bytes| {
                let value = (bytes as f64 / 1e9 * 100.0).round() / 100.0;
                Value::from(value)
            });
            let mut row = Map::new();
            row.insert("name".into(), json!(name));
            row.insert("folder".into(), json!(folder));
            row.insert("state".into(), json!(state_name));
            row.insert(
                "url".into(),
                entry.get("url").cloned().unwrap_or(Value::Null),
            );
            row.insert("gb".into(), gb.unwrap_or(Value::Null));
            row.insert(
                "sha256".into(),
                entry.get("sha256").cloned().unwrap_or(Value::Null),
            );
            row.insert(
                "license".into(),
                entry.get("license").cloned().unwrap_or(Value::Null),
            );
            row.insert(
                "gated".into(),
                entry.get("gated").cloned().unwrap_or(Value::Null),
            );
            row.insert(
                "reason".into(),
                entry.get("reason").cloned().unwrap_or(Value::Null),
            );
            if entry.get("optional").and_then(Value::as_bool) == Some(true) {
                row.insert("optional".into(), Value::Bool(true));
            }
            missing.push(Value::Object(row));
        }
        answer.insert(
            workflow_id,
            json!({
                "missing": missing,
                "node_packages": workflow_row.get("node_packages").cloned().unwrap_or_else(|| json!([]))
            }),
        );
    }
    Ok(json!({"schema": "studio.models-missing/1", "workflows": answer}))
}
