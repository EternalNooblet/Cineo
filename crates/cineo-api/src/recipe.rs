//! `/api/recipe/read`: the Suite recipe a media file carries.

use std::sync::Arc;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::{AppState, ProjectReferenceBody};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecipeReadBody {
    path: String,
    #[serde(default)]
    approved_roots: Vec<String>,
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
}

fn folder_refusal(error: cineo_store::roots::RootsError) -> Response {
    Json(json!({
        "recipe": null,
        "normalized_recipe": null,
        "ok": false,
        "error": "Folder not approved.",
        "reason_code": error.code(),
        "folder": error.folder()
    }))
    .into_response()
}

fn valid_recipe(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    let schema = object.get("schema").and_then(Value::as_str);
    matches!(
        schema,
        Some("studio.derivation/1" | "studio.recipe/1" | "flux3.recipe/2")
    ) || object.get("entry").is_some_and(Value::is_object)
}

fn normalized(recipe: &Value) -> Value {
    let Some(entry) = recipe.get("entry").filter(|entry| entry.is_object()) else {
        return Value::Null;
    };
    let provider = recipe
        .get("provider_id")
        .or_else(|| entry.get("providerId"))
        .and_then(Value::as_str)
        .unwrap_or("flux3-managed");
    let target = recipe
        .get("target_id")
        .or_else(|| entry.get("targetId"))
        .and_then(Value::as_str)
        .unwrap_or("text-to-video");
    let mut view = Map::new();
    view.insert(
        "schema".to_string(),
        Value::String("studio.recipe-view/1".to_string()),
    );
    view.insert(
        "provider_id".to_string(),
        Value::String(provider.to_string()),
    );
    view.insert("target_id".to_string(), Value::String(target.to_string()));
    view.insert("entry".to_string(), entry.clone());
    view.insert(
        "source_schema".to_string(),
        Value::String(
            recipe
                .get("schema")
                .and_then(Value::as_str)
                .unwrap_or("flux3.recipe/2")
                .to_string(),
        ),
    );
    Value::Object(view)
}

pub async fn read(
    State(state): State<Arc<AppState>>,
    Json(body): Json<RecipeReadBody>,
) -> Response {
    if body.path.trim().is_empty() || body.path.chars().count() > 4096 {
        return Json(json!({
            "recipe": null,
            "normalized_recipe": null,
            "error": "Stored recipe metadata is invalid: the path is invalid"
        }))
        .into_response();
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
        std::slice::from_ref(&body.path),
        false,
        cineo_store::roots::Caller::Artist,
    ) {
        Ok(roots) => roots,
        Err(error) => return folder_refusal(error),
    };
    let Ok(path) = std::fs::canonicalize(&body.path) else {
        return Json(json!({
            "recipe": null,
            "normalized_recipe": null,
            "error": "Stored recipe metadata is invalid: the file does not exist"
        }))
        .into_response();
    };
    let inside = roots.iter().any(|root| {
        cineo_store::roots::canonical(root)
            .map(|root| path.starts_with(root))
            .unwrap_or(false)
    });
    if !inside || !path.is_file() {
        return Json(json!({
            "recipe": null,
            "normalized_recipe": null,
            "error": "Stored recipe metadata is invalid: the file is outside the approved folders"
        }))
        .into_response();
    }
    let mut recipe = cineo_media::derivation::read_embedded_recipe(&path);
    if recipe.as_ref().is_none_or(|value| !valid_recipe(value)) {
        let sidecar = path.with_extension("flux3.json");
        recipe = std::fs::read_to_string(sidecar)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .filter(valid_recipe);
    }
    let Some(recipe) = recipe else {
        return Json(json!({"recipe": null, "normalized_recipe": null})).into_response();
    };
    if !valid_recipe(&recipe) {
        return Json(json!({
            "recipe": null,
            "normalized_recipe": null,
            "error": "Stored recipe metadata is invalid"
        }))
        .into_response();
    }
    Json(json!({
        "recipe": recipe,
        "normalized_recipe": normalized(&recipe)
    }))
    .into_response()
}

// --- stamping and backfill ---------------------------------------------------------------

use std::path::{Path, PathBuf};
use std::process::Command;

use axum::extract::Extension;
use chrono::Utc;
use sha2::{Digest, Sha256};

use crate::AuthKind;

const MAX_DERIVATION_TIME: f64 = 1_000_000_000.0;
const MAX_DERIVATION_FRAME: i64 = 9_007_199_254_740_991;

#[derive(Debug, Deserialize)]
pub struct RecipeStampBody {
    path: String,
    recipe: Map<String, Value>,
    #[serde(default)]
    approved_roots: Vec<String>,
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
    #[serde(default)]
    job_id: Option<String>,
    #[serde(default)]
    shot: Option<String>,
    #[serde(default)]
    take: Option<i64>,
    #[serde(default)]
    parent: Option<Map<String, Value>>,
}

#[derive(Debug, Deserialize)]
pub struct RecipeBackfillBody {
    #[serde(default)]
    jobs: Vec<Map<String, Value>>,
    #[serde(default)]
    approved_roots: Vec<String>,
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
}

fn sidecar_path(path: &Path) -> PathBuf {
    path.with_extension("flux3.json")
}

fn created_at() -> String {
    Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn looks_like_local_recipe_path(value: &str) -> bool {
    let text = value.trim();
    let lower = text.to_lowercase();
    if text.is_empty()
        || lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("data:")
    {
        return false;
    }
    let bytes = text.as_bytes();
    lower.starts_with("file:")
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || text.starts_with("\\\\")
        || text.starts_with("//")
        || text.starts_with('/')
        || text.starts_with("./")
        || text.starts_with("../")
        || text.starts_with(".\\")
        || text.starts_with("..\\")
        || text.starts_with("~/")
        || text.starts_with("~\\")
}

fn portable_identity(
    value: Option<&Value>,
    label: &str,
    max_length: usize,
) -> Result<Option<String>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let Some(text) = value.as_str() else {
        return Err(format!("{label} is invalid."));
    };
    if text.is_empty()
        || text != text.trim()
        || text.chars().count() > max_length
        || text.contains('\0')
        || text.contains('/')
        || text.contains('\\')
        || looks_like_local_recipe_path(text)
    {
        return Err(format!("{label} is invalid."));
    }
    Ok(Some(text.to_string()))
}

fn present_portable_identity(
    source: &Map<String, Value>,
    key: &str,
    label: &str,
) -> Result<Option<String>, String> {
    if !source.contains_key(key) {
        return Ok(None);
    }
    match portable_identity(source.get(key), label, 256)? {
        Some(value) => Ok(Some(value)),
        None => Err(format!("{label} is invalid.")),
    }
}

fn present_sha256(
    source: &Map<String, Value>,
    key: &str,
    label: &str,
) -> Result<Option<String>, String> {
    let Some(value) = source.get(key) else {
        return Ok(None);
    };
    let Some(text) = value.as_str() else {
        return Err(format!("{label} is invalid."));
    };
    if text.len() != 64
        || !text
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(format!("{label} is invalid."));
    }
    Ok(Some(text.to_string()))
}

fn equal_aliases(source: &Map<String, Value>, keys: &[&str], label: &str) -> Result<(), String> {
    let values: Vec<&Value> = keys.iter().filter_map(|key| source.get(*key)).collect();
    if values.len() > 1 && values.iter().any(|value| *value != values[0]) {
        return Err(format!("{label} aliases conflict."));
    }
    Ok(())
}

fn portable_alias(
    source: &Map<String, Value>,
    snake: &str,
    camel: &str,
    label: &str,
) -> Result<Option<String>, String> {
    let mut values = Vec::new();
    for key in [snake, camel] {
        if let Some(value) = present_portable_identity(source, key, label)? {
            values.push(value);
        }
    }
    if values.len() > 1 && values.iter().any(|value| *value != values[0]) {
        return Err(format!("{label} aliases conflict."));
    }
    Ok(values.into_iter().next())
}

fn sha256_alias(
    source: &Map<String, Value>,
    snake: &str,
    camel: &str,
    label: &str,
) -> Result<Option<String>, String> {
    let mut values = Vec::new();
    for key in [snake, camel] {
        if let Some(value) = present_sha256(source, key, label)? {
            values.push(value);
        }
    }
    if values.len() > 1 && values.iter().any(|value| *value != values[0]) {
        return Err(format!("{label} aliases conflict."));
    }
    Ok(values.into_iter().next())
}

fn validate_recipe_entry_identity_fields(entry: &Map<String, Value>) -> Result<(), String> {
    let identity = [
        ("job_id", "jobId", "Recipe entry job identity"),
        (
            "provider_job_id",
            "providerJobId",
            "Recipe entry provider job identity",
        ),
        ("root_job_id", "rootJobId", "Recipe entry root job identity"),
        (
            "provider_id",
            "providerId",
            "Recipe entry provider identity",
        ),
        ("target_id", "targetId", "Recipe entry target identity"),
    ];
    for (snake, camel, label) in identity {
        for key in [snake, camel] {
            if entry.contains_key(key) {
                present_portable_identity(entry, key, label)?;
            }
        }
        equal_aliases(entry, &[snake, camel], label)?;
    }
    let hashes = [
        (
            "source_media_sha256",
            "sourceMediaSha256",
            "Recipe entry source media hash",
        ),
        (
            "published_file_sha256",
            "publishedFileSha256",
            "Recipe entry published media hash",
        ),
        (
            "workflow_api_hash",
            "workflowApiHash",
            "Recipe entry workflow API hash",
        ),
        (
            "editor_template_hash",
            "editorTemplateHash",
            "Recipe entry editor template hash",
        ),
        (
            "prepared_sha256",
            "preparedSha256",
            "Recipe entry prepared media hash",
        ),
        ("file_sha256", "fileSha256", "Recipe entry file hash"),
    ];
    for (snake, camel, label) in hashes {
        for key in [snake, camel] {
            present_sha256(entry, key, label)?;
        }
        equal_aliases(entry, &[snake, camel], label)?;
    }
    Ok(())
}

fn validate_stored_identity_fields(recipe: &Map<String, Value>) -> Result<(), String> {
    validate_recipe_entry_identity_fields(recipe)
}

enum Portable {
    Keep(Value),
    Drop,
}

fn portable_recipe_value(value: &Value, key: Option<&str>) -> Result<Portable, String> {
    const LOCAL_ONLY: &[&str] = &[
        "folder",
        "saveTo",
        "source_path",
        "prepared_path",
        "keyframeSources",
    ];
    const PROMPT_KEYS: &[&str] = &["prompt", "negative_prompt", "system_prompt", "workflow"];
    const MEDIA_KEYS: &[&str] = &[
        "input_video",
        "input_image",
        "input_images",
        "reference_images",
    ];
    if key.is_some_and(|key| LOCAL_ONLY.contains(&key)) {
        return Ok(Portable::Drop);
    }
    if key.is_some_and(|key| PROMPT_KEYS.contains(&key)) {
        return Ok(Portable::Keep(value.clone()));
    }
    match value {
        Value::Object(object) => {
            let mut out = Map::new();
            for (child_key, child_value) in object {
                if let Portable::Keep(cleaned) =
                    portable_recipe_value(child_value, Some(child_key))?
                {
                    out.insert(child_key.clone(), cleaned);
                }
            }
            Ok(Portable::Keep(Value::Object(out)))
        }
        Value::Array(items) => {
            let mut out = Vec::new();
            for item in items {
                if let Portable::Keep(cleaned) = portable_recipe_value(item, key)? {
                    out.push(cleaned);
                }
            }
            Ok(Portable::Keep(Value::Array(out)))
        }
        Value::String(text) if key.is_some_and(|key| MEDIA_KEYS.contains(&key)) => {
            let trimmed = text.trim();
            let lower = trimmed.to_lowercase();
            if lower.starts_with("http://")
                || lower.starts_with("https://")
                || lower.starts_with("data:")
            {
                Ok(Portable::Keep(value.clone()))
            } else {
                Ok(Portable::Drop)
            }
        }
        Value::String(text)
            if !key.is_some_and(|key| PROMPT_KEYS.contains(&key))
                && looks_like_local_recipe_path(text) =>
        {
            Ok(Portable::Drop)
        }
        _ => Ok(Portable::Keep(value.clone())),
    }
}

fn portable_recipe_entry(entry: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    validate_recipe_entry_identity_fields(entry)?;
    match portable_recipe_value(&Value::Object(entry.clone()), None)? {
        Portable::Keep(Value::Object(cleaned)) => Ok(cleaned),
        _ => Ok(Map::new()),
    }
}

fn finite_number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|value| value.is_finite())
}

fn lineage_parent(
    entry: &Map<String, Value>,
    parent: Option<&Map<String, Value>>,
    _roots: &[String],
) -> Result<Option<Value>, String> {
    let candidate = match parent {
        Some(parent) => Some(parent),
        None => match entry.get("parent") {
            None | Some(Value::Null) => None,
            Some(Value::Object(parent)) => Some(parent),
            Some(_) => return Err("Continuation parent metadata is invalid.".into()),
        },
    };
    let Some(candidate) = candidate else {
        return Ok(None);
    };
    let mut result = Map::new();
    if candidate.contains_key("method") {
        if let Some(method) =
            portable_identity(candidate.get("method"), "Continuation parent method", 64)?
        {
            result.insert("method".into(), Value::String(method));
        }
    }
    let job_id = portable_alias(candidate, "job_id", "jobId", "Continuation parent job id")?;
    if let Some(job_id) = job_id {
        result.insert("job_id".into(), Value::String(job_id));
    }
    let prepared = sha256_alias(
        candidate,
        "prepared_sha256",
        "preparedSha256",
        "Continuation parent file hash",
    )?;
    let file = sha256_alias(
        candidate,
        "file_sha256",
        "fileSha256",
        "Continuation parent file hash",
    )?;
    if prepared.is_some() && file.is_some() && prepared != file {
        return Err("Continuation parent file hash is conflicting.".into());
    }
    if let Some(hash) = prepared.or(file) {
        result.insert("file_sha256".into(), Value::String(hash));
    }
    if let Some(trim) = candidate.get("trim").filter(|trim| !trim.is_null()) {
        let Some(trim) = trim.as_object() else {
            return Err("Continuation trim history is invalid.".into());
        };
        let mut safe = Map::new();
        for key in ["start", "end", "fps", "actual_duration"] {
            if let Some(value) = trim.get(key) {
                let Some(number) = finite_number(value) else {
                    return Err("Continuation trim history is invalid.".into());
                };
                if !(0.0..=MAX_DERIVATION_TIME).contains(&number) {
                    return Err("Continuation trim history is invalid.".into());
                }
                safe.insert(key.into(), value.clone());
            }
        }
        for key in ["inFrame", "outFrame", "in_frame", "out_frame"] {
            if let Some(value) = trim.get(key) {
                let Some(number) = value
                    .as_i64()
                    .filter(|value| (0..=MAX_DERIVATION_FRAME).contains(value))
                else {
                    return Err("Continuation trim history is invalid.".into());
                };
                safe.insert(key.into(), Value::from(number));
            }
        }
        if let Some(value) = trim.get("frame_accurate") {
            let Some(value) = value.as_bool() else {
                return Err("Continuation trim history is invalid.".into());
            };
            safe.insert("frame_accurate".into(), Value::Bool(value));
        }
        let start = safe.get("start").and_then(Value::as_f64);
        let end = safe.get("end").and_then(Value::as_f64);
        if start.is_none() || end.is_none() || end <= start {
            return Err("Continuation trim history is invalid.".into());
        }
        result.insert("trim".into(), Value::Object(safe));
    }
    Ok(Some(Value::Object(result)))
}

fn comfy_manifest(workflows_dir: &Path, target_id: &str) -> Option<Value> {
    let path = workflows_dir.join(target_id).join("manifest.json");
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn workflow_hashes(workflows_dir: &Path, target_id: &str) -> Option<(String, String)> {
    let manifest = comfy_manifest(workflows_dir, target_id)?;
    let workflow = manifest.get("workflow")?;
    let api = workflow.get("api_sha256").and_then(Value::as_str)?;
    let editor = workflow.get("editor_sha256").and_then(Value::as_str)?;
    if api.is_empty() || editor.is_empty() {
        return None;
    }
    Some((api.to_string(), editor.to_string()))
}

fn manifest_effective_frames(
    workflows_dir: &Path,
    target_id: &str,
    duration: Option<&Value>,
) -> Option<i64> {
    let manifest = comfy_manifest(workflows_dir, target_id)?;
    let rule = manifest.get("capabilities")?.get("duration")?;
    let effective = rule.get("effective_frames")?;
    if effective.get("rule").and_then(Value::as_str) != Some("round_fps_then_align_modulo") {
        return None;
    }
    let seconds = duration.and_then(finite_number)?;
    let minimum = rule.get("min").and_then(finite_number);
    let maximum = rule.get("max").and_then(finite_number);
    if minimum.is_some_and(|minimum| seconds < minimum)
        || maximum.is_some_and(|maximum| seconds > maximum)
        || (rule.get("request_type").and_then(Value::as_str) == Some("integer_seconds")
            && seconds.fract() != 0.0)
    {
        return None;
    }
    let fps = effective
        .get("fps")
        .or_else(|| rule.get("fps"))
        .and_then(Value::as_i64)
        .unwrap_or(24);
    let minimum_frames = effective
        .get("minimum_frames")
        .and_then(Value::as_i64)
        .unwrap_or(5);
    let modulus = effective
        .get("modulus")
        .and_then(Value::as_i64)
        .unwrap_or(17);
    let remainder = effective
        .get("remainder")
        .and_then(Value::as_i64)
        .unwrap_or(5);
    if modulus <= 0 {
        return None;
    }
    let base = minimum_frames.max((seconds * fps as f64).round() as i64);
    Some(base + (remainder - base).rem_euclid(modulus))
}

fn studio_recipe_envelope(
    entry: &Map<String, Value>,
    job_id: Option<&str>,
    parent: Option<&Map<String, Value>>,
    roots: &[String],
    workflows_dir: &Path,
) -> Result<Value, String> {
    let safe_parent = lineage_parent(entry, parent, roots)?;
    let mut embedded = portable_recipe_entry(entry)?;
    if embedded.contains_key("parent") {
        if let Some(parent) = safe_parent.clone() {
            embedded.insert("parent".into(), parent);
        } else {
            embedded.remove("parent");
        }
    }
    let save_to = entry.get("saveTo").and_then(Value::as_str).unwrap_or("");
    let asset_identity = if !save_to.is_empty() {
        Path::new(save_to)
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default()
    } else {
        entry
            .get("filename")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let provider_id = portable_alias(
        entry,
        "provider_id",
        "providerId",
        "Studio provider identity",
    )?;
    let target_id = portable_alias(entry, "target_id", "targetId", "Studio target identity")?;
    let args = entry
        .get("args")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut envelope = Map::new();
    envelope.insert("schema".into(), Value::String("studio.recipe/1".into()));
    envelope.insert("created_at".into(), Value::String(created_at()));
    envelope.insert(
        "provider_id".into(),
        provider_id
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    envelope.insert(
        "target_id".into(),
        target_id.clone().map(Value::String).unwrap_or(Value::Null),
    );
    envelope.insert("entry".into(), Value::Object(embedded));
    envelope.insert(
        "prompt".into(),
        args.get("prompt").cloned().unwrap_or_else(|| json!("")),
    );
    for key in [
        "duration_seconds",
        "effective_frames",
        "seed",
        "aspect_ratio",
        "megapixels",
    ] {
        envelope.insert(key.into(), args.get(key).cloned().unwrap_or(Value::Null));
    }
    envelope.insert("asset_identity".into(), Value::String(asset_identity));
    envelope.insert("parent".into(), safe_parent.unwrap_or(Value::Null));
    envelope.insert("tool".into(), json!({"plugin": "film-suite"}));
    if let Some(job_id) = job_id {
        envelope.insert("job_id".into(), Value::String(job_id.to_string()));
    }
    if let Some(target_id) = target_id {
        if let Some((api, editor)) = workflow_hashes(workflows_dir, &target_id) {
            envelope.insert("workflow_api_hash".into(), Value::String(api));
            envelope.insert("editor_template_hash".into(), Value::String(editor));
            envelope.insert(
                "effective_frames".into(),
                manifest_effective_frames(
                    workflows_dir,
                    &target_id,
                    envelope.get("duration_seconds"),
                )
                .map(Value::from)
                .unwrap_or(Value::Null),
            );
        }
    }
    Ok(Value::Object(envelope))
}

fn recipe_envelope(
    entry: &Map<String, Value>,
    job_id: Option<&str>,
    shot: Option<&str>,
    take: Option<i64>,
    parent: Option<&Map<String, Value>>,
    roots: &[String],
    workflows_dir: &Path,
) -> Result<Value, String> {
    let job_id = portable_identity(job_id.map(Value::from).as_ref(), "Recipe job identity", 256)?;
    let shot = portable_identity(shot.map(Value::from).as_ref(), "Recipe shot identity", 256)?;
    if entry.get("schema").and_then(Value::as_str) == Some("flux3.recipe/2") {
        let Some(source) = entry.get("entry").and_then(Value::as_object) else {
            return Err("Versioned FLUX recipe entry is invalid.".into());
        };
        validate_recipe_entry_identity_fields(source)?;
        let selected = parent.or_else(|| entry.get("parent").and_then(Value::as_object));
        let safe_parent = lineage_parent(source, selected, roots)?;
        let mut embedded = portable_recipe_entry(source)?;
        if embedded.contains_key("parent") {
            if let Some(parent) = safe_parent.clone() {
                embedded.insert("parent".into(), parent);
            } else {
                embedded.remove("parent");
            }
        }
        let mut envelope = Map::new();
        envelope.insert("schema".into(), Value::String("flux3.recipe/2".into()));
        envelope.insert("created_at".into(), Value::String(created_at()));
        envelope.insert("entry".into(), Value::Object(embedded));
        envelope.insert("parent".into(), safe_parent.unwrap_or(Value::Null));
        envelope.insert("tool".into(), json!({"plugin": "film-suite"}));
        if let Some(job_id) = job_id {
            envelope.insert("job_id".into(), Value::String(job_id));
        }
        if let Some(shot) = shot {
            envelope.insert("shot".into(), Value::String(shot));
        }
        if let Some(take) = take {
            envelope.insert("take".into(), Value::from(take));
        }
        return Ok(Value::Object(envelope));
    }
    validate_recipe_entry_identity_fields(entry)?;
    let provider_id = portable_alias(
        entry,
        "provider_id",
        "providerId",
        "Recipe provider identity",
    )?;
    portable_alias(entry, "target_id", "targetId", "Recipe target identity")?;
    if provider_id
        .as_deref()
        .is_some_and(|provider| matches!(provider, "comfyui-local" | "local-voice"))
    {
        return studio_recipe_envelope(entry, job_id.as_deref(), parent, roots, workflows_dir);
    }
    let safe_parent = lineage_parent(entry, parent, roots)?;
    let mut embedded = portable_recipe_entry(entry)?;
    if embedded.contains_key("parent") {
        if let Some(parent) = safe_parent.clone() {
            embedded.insert("parent".into(), parent);
        } else {
            embedded.remove("parent");
        }
    }
    let mut envelope = Map::new();
    envelope.insert("schema".into(), Value::String("flux3.recipe/2".into()));
    envelope.insert("created_at".into(), Value::String(created_at()));
    envelope.insert("entry".into(), Value::Object(embedded));
    envelope.insert("parent".into(), safe_parent.unwrap_or(Value::Null));
    envelope.insert("tool".into(), json!({"plugin": "film-suite"}));
    if let Some(job_id) = job_id {
        envelope.insert("job_id".into(), Value::String(job_id));
    }
    if let Some(shot) = shot {
        envelope.insert("shot".into(), Value::String(shot));
    }
    if let Some(take) = take {
        envelope.insert("take".into(), Value::from(take));
    }
    Ok(Value::Object(envelope))
}

fn validate_known_recipe_metadata(value: &Map<String, Value>) -> Result<(), String> {
    if let Some(schema) = value.get("schema") {
        let Some(schema) = schema.as_str() else {
            return Err("Stored recipe schema is invalid.".into());
        };
        if schema.is_empty()
            || schema != schema.trim()
            || schema.chars().count() > 128
            || schema.contains('\0')
        {
            return Err("Stored recipe schema is invalid.".into());
        }
    }
    let schema = value.get("schema").and_then(Value::as_str).unwrap_or("");
    if schema == "studio.derivation/1" {
        // A derivation record carries no recipe entry to sanitise here.
        return Ok(());
    }
    if !matches!(schema, "studio.recipe/1" | "flux3.recipe/2") {
        return Ok(());
    }
    let Some(entry) = value.get("entry").and_then(Value::as_object) else {
        return Err("Stored recipe entry is invalid.".into());
    };
    validate_recipe_entry_identity_fields(entry)?;
    validate_stored_identity_fields(value)?;
    if schema == "studio.recipe/1" {
        let provider =
            present_portable_identity(value, "provider_id", "Stored recipe provider identity")?;
        let target =
            present_portable_identity(value, "target_id", "Stored recipe target identity")?;
        if provider.is_none() || target.is_none() {
            return Err("Stored Studio recipe identity is missing.".into());
        }
        for (key, expected, label) in [
            (
                "providerId",
                provider.clone(),
                "Stored entry provider identity",
            ),
            ("targetId", target.clone(), "Stored entry target identity"),
        ] {
            if entry.contains_key(key) {
                let found = present_portable_identity(entry, key, label)?;
                if found != expected {
                    return Err(format!("{label} is conflicting."));
                }
            }
        }
        for (key, expected, label) in [
            ("provider_id", provider, "Stored recipe provider identity"),
            ("target_id", target, "Stored recipe target identity"),
        ] {
            if let Some(found) = entry.get(key) {
                if Some(found) != expected.as_ref().map(|_| entry.get(key).unwrap()) {
                    return Err(format!("{label} is conflicting."));
                }
                if found.as_str() != expected.as_deref() {
                    return Err(format!("{label} is conflicting."));
                }
            }
        }
    }
    if value.contains_key("parent") {
        let _ = lineage_parent(entry, value.get("parent").and_then(Value::as_object), &[])?;
    }
    Ok(())
}

fn read_embedded(path: &Path) -> Option<Map<String, Value>> {
    let mut recipe = cineo_media::derivation::read_embedded_recipe(path)?;
    let object = recipe.as_object().cloned()?;
    if validate_known_recipe_metadata(&object).is_err() {
        return None;
    }
    if matches!(
        object.get("schema").and_then(Value::as_str),
        Some("studio.derivation/1" | "studio.recipe/1" | "flux3.recipe/2")
    ) || object.get("entry").is_some_and(Value::is_object)
    {
        recipe = Value::Object(object.clone());
        return recipe.as_object().cloned();
    }
    None
}

fn read_sidecar(path: &Path) -> Option<Map<String, Value>> {
    let text = std::fs::read_to_string(sidecar_path(path)).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value.as_object().cloned()
}

fn published_file_sha256(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path)
        .map_err(|_| "The local video file does not exist.".to_string())?;
    let mut digest = Sha256::new();
    std::io::copy(&mut file, &mut digest)
        .map_err(|_| "The local video file could not be read.".to_string())?;
    Ok(format!("{:x}", digest.finalize()))
}

fn write_recipe_sidecar(path: &Path, envelope: &Value) -> Result<PathBuf, String> {
    let target = sidecar_path(path);
    let mut data = serde_json::to_vec(envelope)
        .map_err(|_| "The recipe sidecar could not be written.".to_string())?;
    data.push(b'\n');
    cineo_store::atomic_write(&target, &data, 0o600)
        .map_err(|_| "The recipe sidecar could not be written.".to_string())?;
    Ok(target)
}

fn native_comfy_metadata(path: &Path) -> Result<Map<String, Value>, String> {
    let ffprobe = cineo_media::probe::locate("ffprobe");
    let output = Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-show_entries",
            "format_tags=workflow,prompt",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .map_err(|_| "Could not read native ComfyUI metadata.".to_string())?;
    let payload: Value = serde_json::from_slice(&output.stdout)
        .map_err(|_| "Could not read native ComfyUI metadata.".to_string())?;
    let Some(format) = payload.get("format").and_then(Value::as_object) else {
        return Err("Could not read native ComfyUI metadata.".to_string());
    };
    let Some(tags) = format.get("tags") else {
        return Ok(Map::new());
    };
    let Some(tags) = tags.as_object() else {
        return Err("Could not read native ComfyUI metadata.".to_string());
    };
    let mut native = Map::new();
    for key in ["workflow", "prompt"] {
        if let Some(value) = tags.get(key) {
            let Some(value) = value.as_str() else {
                return Err("Could not read native ComfyUI metadata.".to_string());
            };
            native.insert(key.to_string(), Value::String(value.to_string()));
        }
    }
    Ok(native)
}

fn probe_facts(path: &Path) -> Result<(i64, f64), String> {
    let value = cineo_media::probe::probe_video(path)
        .map_err(|_| "The media could not be probed.".to_string())?;
    Ok((
        value
            .get("stream_count")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        value.get("duration").and_then(Value::as_f64).unwrap_or(0.0),
    ))
}

fn stamp_identity_matches(existing: &Map<String, Value>, requested: &Map<String, Value>) -> bool {
    if existing.get("schema") != requested.get("schema") {
        return false;
    }
    if existing.get("schema").and_then(Value::as_str) == Some("studio.derivation/1") {
        return ["derivation", "derivations", "root_job_id"]
            .iter()
            .all(|key| existing.get(*key) == requested.get(*key));
    }
    let Some(job_id) = requested.get("job_id").and_then(Value::as_str) else {
        return false;
    };
    !job_id.is_empty() && existing.get("job_id").and_then(Value::as_str) == Some(job_id)
}

fn stamp_request_projection(
    recipe: &Map<String, Value>,
    ignore_added_source_hash: bool,
) -> Map<String, Value> {
    let mut projected = recipe.clone();
    projected.remove("created_at");
    if ignore_added_source_hash {
        projected.remove("source_media_sha256");
    }
    projected
}

fn stamp_file(path: &Path, envelope: &Value) -> Result<PathBuf, String> {
    let envelope = envelope
        .as_object()
        .ok_or_else(|| "Stored recipe metadata is invalid.".to_string())?;
    validate_known_recipe_metadata(envelope)?;
    let sidecar = sidecar_path(path);
    let existing = read_embedded(path);
    if let Some(existing) = existing
        .as_ref()
        .filter(|existing| stamp_identity_matches(existing, envelope))
    {
        let ignore_added = !envelope.contains_key("source_media_sha256");
        if stamp_request_projection(existing, ignore_added)
            != stamp_request_projection(envelope, false)
        {
            return Err(
                "The existing stamp identity belongs to a different recipe request.".into(),
            );
        }
        let record = read_sidecar(path);
        if let Some(record) = record.as_ref() {
            validate_known_recipe_metadata(record)?;
        }
        let mut expected = existing.clone();
        expected.insert(
            "published_file_sha256".into(),
            Value::String(published_file_sha256(path)?),
        );
        if record.as_ref() != Some(&expected) {
            return Err("The stamped media does not have its matching recipe sidecar.".into());
        }
        return Ok(sidecar);
    }
    let (before_streams, before_duration) = probe_facts(path)?;
    let native = native_comfy_metadata(path)?;
    let source_hash = published_file_sha256(path)?;
    let mut stamped = envelope.clone();
    stamped.insert("source_media_sha256".into(), Value::String(source_hash));
    let comment = serde_json::to_string(&stamped)
        .map_err(|_| "Stored recipe metadata is invalid.".to_string())?;
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .unwrap_or_default();
    let suffix = path
        .extension()
        .map(|extension| extension.to_string_lossy().to_string())
        .unwrap_or_default();
    let temporary = path.with_file_name(format!(
        ".{stem}.flux3-stamp-{}{}",
        uuid::Uuid::new_v4().simple(),
        if suffix.is_empty() {
            String::new()
        } else {
            format!(".{suffix}")
        }
    ));
    let ffmpeg = cineo_media::probe::locate("ffmpeg");
    let status = Command::new(ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(path)
        .args([
            "-c",
            "copy",
            "-map",
            "0",
            "-map_metadata",
            "0",
            "-metadata",
            &format!("comment={comment}"),
            "-movflags",
            "use_metadata_tags",
        ])
        .arg(&temporary)
        .status();
    let Ok(status) = status else {
        let _ = std::fs::remove_file(&temporary);
        return Err("Recipe stamping failed: ffmpeg is unavailable.".into());
    };
    if !status.success() {
        let _ = std::fs::remove_file(&temporary);
        return Err("Recipe stamping failed: ffmpeg did not copy the file.".into());
    }
    let cleanup = || {
        let _ = std::fs::remove_file(&temporary);
    };
    let (after_streams, after_duration) = match probe_facts(&temporary) {
        Ok(facts) => facts,
        Err(error) => {
            cleanup();
            return Err(error);
        }
    };
    if after_streams != before_streams || (after_duration - before_duration).abs() > 0.01 {
        cleanup();
        return Err("ffmpeg changed the media duration or stream count.".into());
    }
    if native_comfy_metadata(&temporary).ok() != Some(native) {
        cleanup();
        return Err("ffmpeg did not preserve native ComfyUI metadata.".into());
    }
    let mut sidecar_envelope = stamped.clone();
    sidecar_envelope.insert(
        "published_file_sha256".into(),
        Value::String(published_file_sha256(&temporary)?),
    );
    let temporary_sidecar = match write_recipe_sidecar(&temporary, &Value::Object(sidecar_envelope))
    {
        Ok(path) => path,
        Err(error) => {
            cleanup();
            return Err(error);
        }
    };
    let sidecar_target = sidecar_path(path);
    let backup = if sidecar_target.is_file() {
        let backup_candidate = sidecar_target.with_file_name(format!(
            ".{}.flux3-sidecar-backup-{}.json",
            sidecar_target
                .file_stem()
                .map(|stem| stem.to_string_lossy().to_string())
                .unwrap_or_default(),
            uuid::Uuid::new_v4().simple()
        ));
        match std::fs::copy(&sidecar_target, &backup_candidate) {
            Ok(_) => Some(backup_candidate),
            Err(_) => {
                let _ = std::fs::remove_file(&temporary_sidecar);
                cleanup();
                return Err("Recipe publication failed.".into());
            }
        }
    } else {
        None
    };
    if std::fs::rename(&temporary_sidecar, &sidecar_target).is_err() {
        let _ = std::fs::remove_file(&temporary_sidecar);
        if let Some(backup) = backup.as_ref() {
            let _ = std::fs::remove_file(backup);
        }
        cleanup();
        return Err("Recipe publication failed.".into());
    }
    if std::fs::rename(&temporary, path).is_err() {
        match backup.as_ref() {
            Some(backup) => {
                let _ = std::fs::rename(backup, &sidecar_target);
            }
            None => {
                let _ = std::fs::remove_file(&sidecar_target);
            }
        }
        cleanup();
        return Err("Recipe publication failed.".into());
    }
    if let Some(backup) = backup {
        let _ = std::fs::remove_file(backup);
    }
    let _ = std::fs::remove_file(&temporary_sidecar);
    Ok(sidecar_target)
}

fn folder_refusal_value(error: &cineo_store::roots::RootsError) -> Value {
    json!({
        "ok": false,
        "error": "Folder not approved.",
        "reason_code": error.code(),
        "folder": error.folder()
    })
}

fn request_roots(
    state: &AppState,
    approved: &[String],
    project_ref: Option<&ProjectReferenceBody>,
    path: &str,
    caller: AuthKind,
) -> Result<Vec<String>, cineo_store::roots::RootsError> {
    let mut roots = cineo_store::roots::resolve_roots(
        &state.layout.home,
        project_ref.map(|reference| {
            (
                reference.project_id.as_str(),
                reference.directory.as_deref(),
            )
        }),
        approved,
        &[path.to_string()],
        false,
        if caller == AuthKind::Bearer {
            cineo_store::roots::Caller::Hermes
        } else {
            cineo_store::roots::Caller::Artist
        },
    )?;
    let prepared =
        cineo_store::roots::state_root(&state.layout.home.join("plugin-data"), "prepared")
            .map(|root| root.join("prepared"))
            .unwrap_or_else(|_| {
                state
                    .layout
                    .home
                    .join("plugin-data")
                    .join("hermes")
                    .join("film-suite")
                    .join("prepared")
            });
    if let Some(prepared) = cineo_store::roots::canonical(&prepared.to_string_lossy()) {
        roots.push(prepared.to_string_lossy().to_string());
    }
    Ok(roots)
}

fn confined_local_path(path: &str, roots: &[String]) -> Result<PathBuf, String> {
    let canonical = std::fs::canonicalize(path).map_err(|_| "the path is invalid".to_string())?;
    let inside = roots.iter().any(|root| {
        cineo_store::roots::canonical(root).is_some_and(|root| canonical.starts_with(root))
    });
    if !inside {
        return Err("Path is outside every approved root.".into());
    }
    if !canonical.is_file() {
        return Err("The local video file does not exist.".into());
    }
    Ok(canonical)
}

fn provider_prompt_id(state: &AppState, job_id: Option<&str>) -> Option<String> {
    let job_id = job_id?;
    if !job_id.starts_with("studio:") {
        return None;
    }
    cineo_generation::read_job(&state.layout.home, job_id).and_then(|row| row.provider_job_id)
}

struct StampInput<'a> {
    path: &'a str,
    recipe: &'a Map<String, Value>,
    approved: &'a [String],
    project_ref: Option<&'a ProjectReferenceBody>,
    job_id: Option<&'a str>,
    shot: Option<&'a str>,
    take: Option<i64>,
    parent: Option<&'a Map<String, Value>>,
    caller: AuthKind,
}

fn stamp_request(state: &AppState, input: StampInput<'_>) -> Value {
    let roots = match request_roots(
        state,
        input.approved,
        input.project_ref,
        input.path,
        input.caller,
    ) {
        Ok(roots) => roots,
        Err(error) => return folder_refusal_value(&error),
    };
    let path = match confined_local_path(input.path, &roots) {
        Ok(path) => path,
        Err(error) => return json!({"error": format!("Recipe stamping failed: {error}")}),
    };
    let mut envelope = match recipe_envelope(
        input.recipe,
        input.job_id,
        input.shot,
        input.take,
        input.parent,
        &roots,
        &state.config.workflows_dir(),
    ) {
        Ok(envelope) => envelope,
        Err(error) => return json!({"error": format!("Recipe stamping failed: {error}")}),
    };
    let provider = provider_prompt_id(state, input.job_id);
    if let Some(provider) = provider {
        envelope["provider_job_id"] = Value::String(provider);
    } else if input
        .job_id
        .is_some_and(|job_id| !job_id.starts_with("studio:"))
    {
        if let Some(job_id) = input.job_id {
            envelope["provider_job_id"] = Value::String(job_id.to_string());
        }
    } else if let Some(object) = envelope.as_object_mut() {
        object.remove("provider_job_id");
    }
    match stamp_file(&path, &envelope) {
        Ok(sidecar) => json!({
            "stamped": true,
            "path": path.to_string_lossy(),
            "sidecar": sidecar.to_string_lossy()
        }),
        Err(error) => json!({"error": format!("Recipe stamping failed: {error}")}),
    }
}

pub async fn stamp(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthKind>,
    Json(body): Json<RecipeStampBody>,
) -> Response {
    if body.path.trim().is_empty() {
        return Json(json!({"error": "Recipe stamping failed: A local path is required."}))
            .into_response();
    }
    Json(stamp_request(
        &state,
        StampInput {
            path: &body.path,
            recipe: &body.recipe,
            approved: &body.approved_roots,
            project_ref: body.project_ref.as_ref(),
            job_id: body.job_id.as_deref(),
            shot: body.shot.as_deref(),
            take: body.take,
            parent: body.parent.as_ref(),
            caller: auth,
        },
    ))
    .into_response()
}

fn existing_recipe(path: &Path) -> Option<Map<String, Value>> {
    let mut recipe = read_embedded(path);
    if recipe.is_none() {
        recipe = read_sidecar(path);
    }
    recipe.filter(|recipe| validate_known_recipe_metadata(recipe).is_ok())
}

pub async fn backfill(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthKind>,
    Json(body): Json<RecipeBackfillBody>,
) -> Response {
    let mut stamped = 0;
    let mut skipped = 0;
    let mut failed = 0;
    let mut errors = Vec::new();
    for job in &body.jobs {
        let saved_path = job
            .get("savedPath")
            .or_else(|| job.get("saved_path"))
            .and_then(Value::as_str);
        let entry = job.get("entry").and_then(Value::as_object);
        let (Some(saved_path), Some(entry)) = (saved_path, entry) else {
            skipped += 1;
            continue;
        };
        let Some(path) = std::fs::canonicalize(saved_path)
            .ok()
            .filter(|path| path.is_file())
        else {
            failed += 1;
            errors.push(json!({
                "id": job.get("id"),
                "path": saved_path,
                "error": "Recipe stamping failed: The local video file does not exist."
            }));
            continue;
        };
        if existing_recipe(&path).is_some() {
            skipped += 1;
            continue;
        }
        let result = stamp_request(
            &state,
            StampInput {
                path: saved_path,
                recipe: entry,
                approved: &body.approved_roots,
                project_ref: body.project_ref.as_ref(),
                job_id: job.get("id").and_then(Value::as_str),
                shot: job.get("shot").and_then(Value::as_str),
                take: job.get("take").and_then(Value::as_i64),
                parent: job.get("parent").and_then(Value::as_object),
                caller: auth,
            },
        );
        if result.get("stamped").and_then(Value::as_bool) == Some(true) {
            stamped += 1;
        } else {
            failed += 1;
            errors.push(json!({
                "id": job.get("id"),
                "path": saved_path,
                "error": result.get("error").and_then(Value::as_str).unwrap_or("unknown error")
            }));
        }
    }
    Json(json!({
        "stamped": stamped,
        "skipped": skipped,
        "failed": failed,
        "errors": errors
    }))
    .into_response()
}
