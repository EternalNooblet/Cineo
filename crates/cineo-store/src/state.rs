//! The v2.0 shoot-state validation — the Python reference's
//! `_validate_state_v20` and its helpers, verbatim in behavior: the renderer's
//! 33-field allowlist, the queue / draft / parent / range shapes, the
//! path-text limits and the JSON tree bounds. A state that fails here is
//! rejected (`invalid_project`) wherever the reference rejects it: project
//! creation with `copy_state` and every shoot-state write.

use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Map, Value};

use crate::project::ProjectError;

const STATE_SCHEMA: &str = "hermes-film-shoot-state/v1";
const JSON_MAX_DEPTH: usize = 12;
const JSON_MAX_OBJECT_KEYS: usize = 256;
const JSON_MAX_LIST_ITEMS: usize = 1000;
const JSON_MAX_STRING_BYTES: usize = 256 * 1024;
const PATH_TEXT_MAX_CHARS: usize = 32_767;
const CATALOG_DRAFTS_MAX: usize = 64;

const STATE_KEYS: [&str; 33] = [
    "mode",
    "aspectRatio",
    "durationText",
    "audio",
    "grounding",
    "outputFolder",
    "filename",
    "prompt",
    "seed",
    "version",
    "image",
    "video",
    "parent",
    "approvedRoots",
    "mediaAudit",
    "musicTrack",
    "musicSelection",
    "keyframes",
    "jobs",
    "pending",
    "outgoing",
    "lastSubmitAt",
    "sequence",
    "selectedProviderId",
    "selectedTargetId",
    "heldQueue",
    "queueSchemaVersion",
    "drafts",
    "h3Prompt",
    "h3Duration",
    "h3Seed",
    "h3Aspect",
    "h3Megapixels",
];
const H3_SAMPLING_KEYS: [&str; 3] = ["h3Steps", "h3Sampler", "h3Scheduler"];
const CATALOG_DRAFT_FIELDS: [&str; 6] = ["prompt", "values", "media", "sound", "h3x", "continueOut"];
const H3_LEGACY_DRAFT_KEYS: [&str; 6] = ["kind", "prompt", "duration", "seed", "aspect", "megapixels"];
const H3_SAMPLING_DRAFT_KEYS: [&str; 3] = ["steps", "sampler_name", "scheduler"];
const H3_SAMPLING_DRAFT_IDENTITY: &str = "comfyui-local|minimax-h3-t2v-sampling-v2";
const FLUX_PROVIDER_ID: &str = "flux3-managed";
const FLUX_TARGET_BY_MODE: [(&str, &str); 4] = [
    ("text_to_video", "text-to-video"),
    ("image_to_video", "image-to-video"),
    ("keyframes_to_video", "keyframes-to-video"),
    ("video_continuation", "video-continuation"),
];
const PATH_TEXT_KEYS: [&str; 15] = [
    "outputFolder",
    "image",
    "video",
    "musicTrack",
    "root",
    "source",
    "source_path",
    "prepared_path",
    "folder",
    "saveTo",
    "save_to",
    "input_image",
    "input_images",
    "input_video",
    "keyframeSources",
];
const ENVELOPE_KEYS: [&str; 5] = ["schema", "project_id", "revision", "updated_at", "state"];
const RANGE_KEYS: [&str; 10] = [
    "start",
    "end",
    "inFrame",
    "outFrame",
    "in_frame",
    "out_frame",
    "fps",
    "frame_accurate",
    "actual_duration",
    "actual_bytes",
];
const PARENT_KEYS: [&str; 8] = [
    "method",
    "source_path",
    "prepared_path",
    "trim",
    "job_id",
    "prepared_sha256",
    "prepared_frame_count",
    "derivations",
];

fn invalid(message: &str) -> ProjectError {
    ProjectError::new("invalid_project", message)
}

fn field_invalid(field: &str) -> ProjectError {
    invalid(&format!("shoot {field} is invalid"))
}

fn draft_identity_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[^|]{1,256}\|[^|]{1,256}$").expect("draft identity regex"))
}

fn sha256_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[0-9a-f]{64}$").expect("sha256 regex"))
}

fn timestamp_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$").expect("timestamp regex")
    })
}

/// The reference's `_validate_tree`: bounded depth, object keys, list items and
/// string size; every finite JSON value.
fn validate_tree(value: &Value, depth: usize) -> Result<(), ProjectError> {
    if depth > JSON_MAX_DEPTH {
        return Err(invalid("project JSON is too deeply nested"));
    }
    match value {
        Value::Object(map) => {
            if map.len() > JSON_MAX_OBJECT_KEYS {
                return Err(invalid("project JSON has too many object keys"));
            }
            for (key, child) in map {
                validate_tree(&Value::String(key.clone()), depth + 1)?;
                validate_tree(child, depth + 1)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            if items.len() > JSON_MAX_LIST_ITEMS {
                return Err(invalid("project JSON list is too large"));
            }
            for child in items {
                validate_tree(child, depth + 1)?;
            }
            Ok(())
        }
        Value::String(text) => {
            if text.len() > JSON_MAX_STRING_BYTES {
                return Err(invalid("project JSON string is too large"));
            }
            Ok(())
        }
        Value::Number(number) => {
            if number.as_f64().is_some_and(|number| !number.is_finite()) {
                return Err(invalid("project JSON number is invalid"));
            }
            Ok(())
        }
        Value::Bool(_) | Value::Null => Ok(()),
    }
}

/// The reference's `_timestamp`: the exact UTC shape and a real calendar date.
fn timestamp(value: &Value) -> Result<(), ProjectError> {
    let Some(text) = value.as_str() else {
        return Err(invalid("project timestamp is invalid"));
    };
    if !timestamp_re().is_match(text)
        || chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%SZ").is_err()
    {
        return Err(invalid("project timestamp is invalid"));
    }
    Ok(())
}

/// The reference's `_exact_object`: the key set must match exactly.
fn exact_object<'a>(
    value: &'a Value,
    keys: &[&str],
    field: &str,
) -> Result<&'a Map<String, Value>, ProjectError> {
    match value.as_object() {
        Some(map) if map.len() == keys.len() && keys.iter().all(|key| map.contains_key(*key)) => {
            Ok(map)
        }
        _ => Err(field_invalid(field)),
    }
}

/// The reference's `_finite_number`: a finite JSON number, never a bool.
fn finite_number(value: &Value, field: &str) -> Result<(), ProjectError> {
    if value.is_boolean() || value.as_f64().is_none_or(|number| !number.is_finite()) {
        return Err(field_invalid(field));
    }
    Ok(())
}

/// The reference's `_integer`: a JSON integer, never a bool or a float.
fn integer(value: &Value, field: &str, minimum: Option<i64>) -> Result<(), ProjectError> {
    if value.is_boolean() || !(value.is_u64() || value.is_i64()) {
        return Err(field_invalid(field));
    }
    let Some(number) = value.as_i64().or_else(|| value.as_u64().and_then(|v| i64::try_from(v).ok()))
    else {
        return Err(field_invalid(field));
    };
    if let Some(minimum) = minimum {
        if number < minimum {
            return Err(field_invalid(field));
        }
    }
    Ok(())
}

/// The reference's `_state_string`.
fn state_string(value: &Value, field: &str) -> Result<(), ProjectError> {
    if value.as_str().is_none() {
        return Err(field_invalid(field));
    }
    Ok(())
}

/// The reference's `_validate_range`.
fn validate_range(value: &Value, field: &str) -> Result<(), ProjectError> {
    if value.is_null() {
        return Ok(());
    }
    let object = value.as_object().ok_or_else(|| field_invalid(field))?;
    if !object.keys().all(|key| RANGE_KEYS.contains(&key.as_str())) {
        return Err(field_invalid(field));
    }
    for key in ["start", "end", "fps", "actual_duration", "actual_bytes"] {
        if let Some(value) = object.get(key) {
            finite_number(value, &format!("{field} {key}"))?;
        }
    }
    for key in ["inFrame", "outFrame", "in_frame", "out_frame"] {
        if let Some(value) = object.get(key) {
            integer(value, &format!("{field} {key}"), Some(0))?;
        }
    }
    if let Some(value) = object.get("frame_accurate") {
        if !value.is_boolean() {
            return Err(field_invalid(field));
        }
    }
    Ok(())
}

/// The reference's `_validate_parent`.
fn validate_parent(value: &Value, field: &str) -> Result<(), ProjectError> {
    if value.is_null() {
        return Ok(());
    }
    let object = value.as_object().ok_or_else(|| field_invalid(field))?;
    if !object.keys().all(|key| PARENT_KEYS.contains(&key.as_str())) {
        return Err(field_invalid(field));
    }
    for key in ["method", "source_path", "prepared_path", "job_id"] {
        if let Some(value) = object.get(key) {
            state_string(value, &format!("{field} {key}"))?;
        }
    }
    if let Some(value) = object.get("prepared_sha256") {
        state_string(value, &format!("{field} prepared_sha256"))?;
        if !sha256_re().is_match(value.as_str().unwrap_or_default()) {
            return Err(field_invalid(field));
        }
    }
    if let Some(value) = object.get("prepared_frame_count") {
        integer(value, &format!("{field} prepared_frame_count"), Some(1))?;
    }
    if let Some(value) = object.get("trim") {
        validate_range(value, &format!("{field} trim"))?;
    }
    if let Some(value) = object.get("derivations") {
        let Some(items) = value.as_array() else {
            return Err(invalid(&format!("shoot {field} derivations are invalid")));
        };
        for derivation in items {
            let Some(derivation) = derivation.as_object() else {
                return Err(invalid(&format!("shoot {field} derivations are invalid")));
            };
            if let Some(params) = derivation.get("params") {
                if !params.is_object() {
                    return Err(invalid(&format!("shoot {field} derivations are invalid")));
                }
            }
        }
    }
    Ok(())
}

/// The reference's `_validate_media_audit`.
fn validate_media_audit(value: &Value) -> Result<(), ProjectError> {
    let Some(items) = value.as_array() else {
        return Err(invalid("shoot media audit is invalid"));
    };
    for item in items {
        let row = exact_object(item, &["at", "action", "root"], "media audit entry")?;
        state_string(&row["at"], "media audit timestamp")?;
        if !matches!(row["action"].as_str(), Some("added") | Some("removed")) {
            return Err(invalid("shoot media audit action is invalid"));
        }
        state_string(&row["root"], "media audit root")?;
    }
    Ok(())
}

/// The reference's `_validate_identity_object`.
fn validate_identity_object(value: &Value, field: &str) -> Result<(), ProjectError> {
    let Some(object) = value.as_object() else {
        return Err(invalid(&format!("shoot {field} entry is invalid")));
    };
    let has_provider = object.contains_key("providerId");
    let has_target = object.contains_key("targetId");
    if has_provider != has_target {
        return Err(invalid(&format!("shoot {field} identity is invalid")));
    }
    if has_provider {
        let provider = object.get("providerId").and_then(Value::as_str);
        let target = object.get("targetId").and_then(Value::as_str);
        if provider.is_none_or(str::is_empty) || target.is_none_or(str::is_empty) {
            return Err(invalid(&format!("shoot {field} identity is invalid")));
        }
    }
    if let Some(entry) = object.get("entry") {
        if !entry.is_null() {
            validate_identity_object(entry, &format!("{field} entry"))?;
        }
    }
    Ok(())
}

/// The reference's `_validate_queue`.
fn validate_queue(value: &Value, field: &str) -> Result<(), ProjectError> {
    let Some(items) = value.as_array() else {
        return Err(field_invalid(field));
    };
    for item in items {
        validate_identity_object(item, field)?;
    }
    Ok(())
}

/// The reference's `_validate_keyframes`.
fn validate_keyframes(value: &Value) -> Result<(), ProjectError> {
    let Some(items) = value.as_array() else {
        return Err(invalid("shoot keyframes are invalid"));
    };
    for item in items {
        let row = exact_object(item, &["id", "source", "frame", "fit"], "keyframe")?;
        state_string(&row["id"], "keyframe id")?;
        state_string(&row["source"], "keyframe source")?;
        integer(&row["frame"], "keyframe frame", Some(0))?;
        if !matches!(row["fit"].as_str(), Some("original") | Some("fill") | Some("fit")) {
            return Err(invalid("shoot keyframe fit is invalid"));
        }
    }
    Ok(())
}

/// The reference's H3 draft branch: the legacy six fields stay exact for every
/// target; only the sampling-v2 identity may additionally carry all three
/// sampling fields.
fn validate_h3_draft(draft: &Value, identity: &str) -> Result<(), ProjectError> {
    let mut all_keys: Vec<&str> = H3_LEGACY_DRAFT_KEYS.to_vec();
    all_keys.extend_from_slice(&H3_SAMPLING_DRAFT_KEYS);
    let sampling_shape = identity == H3_SAMPLING_DRAFT_IDENTITY
        && draft.as_object().is_some_and(|map| {
            map.len() == all_keys.len() && all_keys.iter().all(|key| map.contains_key(*key))
        });
    if sampling_shape {
        exact_object(draft, &all_keys, "h3 draft")?;
        for key in ["sampler_name", "scheduler", "steps"] {
            state_string(draft.get(key).unwrap_or(&Value::Null), &format!("h3 draft {key}"))?;
        }
    } else {
        exact_object(draft, &H3_LEGACY_DRAFT_KEYS, "h3 draft")?;
    }
    state_string(draft.get("prompt").unwrap_or(&Value::Null), "h3 draft prompt")?;
    integer(draft.get("duration").unwrap_or(&Value::Null), "h3 draft duration", Some(1))?;
    state_string(draft.get("seed").unwrap_or(&Value::Null), "h3 draft seed")?;
    state_string(draft.get("aspect").unwrap_or(&Value::Null), "h3 draft aspect")?;
    state_string(
        draft.get("megapixels").unwrap_or(&Value::Null),
        "h3 draft megapixels",
    )?;
    Ok(())
}

/// The reference's FLUX draft branch.
fn validate_flux_draft(draft: &Value) -> Result<(), ProjectError> {
    let keys = [
        "kind",
        "mode",
        "prompt",
        "image",
        "video",
        "parent",
        "continuationRange",
        "keyframes",
        "aspectRatio",
        "durationText",
        "audio",
        "grounding",
        "version",
        "seed",
    ];
    let item = exact_object(draft, &keys, "flux draft")?;
    let mode = item["mode"].as_str().unwrap_or_default();
    if !FLUX_TARGET_BY_MODE.iter().any(|(key, _)| *key == mode) {
        return Err(invalid("shoot flux draft mode is invalid"));
    }
    for key in ["prompt", "image", "video", "aspectRatio", "durationText", "version", "seed"] {
        state_string(item.get(key).unwrap_or(&Value::Null), &format!("flux draft {key}"))?;
    }
    if !item["audio"].is_boolean() || !item["grounding"].is_boolean() {
        return Err(invalid("shoot flux draft audio flags are invalid"));
    }
    validate_parent(item.get("parent").unwrap_or(&Value::Null), "flux draft parent")?;
    validate_range(
        item.get("continuationRange").unwrap_or(&Value::Null),
        "flux draft continuation range",
    )?;
    validate_keyframes(item.get("keyframes").unwrap_or(&Value::Null))?;
    Ok(())
}

/// The reference's `_validate_drafts`.
fn validate_drafts(value: &Value) -> Result<(), ProjectError> {
    let Some(object) = value.as_object() else {
        return Err(invalid("shoot drafts are invalid"));
    };
    for (identity, draft) in object {
        if !draft_identity_re().is_match(identity) {
            return Err(invalid("shoot draft identity is invalid"));
        }
        if !draft.is_object() {
            return Err(invalid("shoot draft is invalid"));
        }
        match draft.get("kind").and_then(Value::as_str) {
            Some("h3") => validate_h3_draft(draft, identity)?,
            Some("flux") => validate_flux_draft(draft)?,
            _ => return Err(invalid("shoot draft is invalid")),
        }
    }
    Ok(())
}

/// The reference's `_validate_catalog_drafts` (shape only; a submit validates
/// its own args).
fn validate_catalog_drafts(value: &Value) -> Result<(), ProjectError> {
    let Some(object) = value.as_object() else {
        return Err(invalid("shoot catalog drafts are invalid"));
    };
    if object.len() > CATALOG_DRAFTS_MAX {
        return Err(invalid("shoot catalog drafts are invalid"));
    }
    for (identity, draft) in object {
        if !draft_identity_re().is_match(identity) {
            return Err(invalid("shoot catalog draft identity is invalid"));
        }
        if !draft.is_object()
            || !draft
                .as_object()
                .expect("draft object")
                .keys()
                .all(|key| CATALOG_DRAFT_FIELDS.contains(&key.as_str()))
        {
            return Err(invalid("shoot catalog draft is invalid"));
        }
        if let Some(prompt) = draft.get("prompt") {
            state_string(prompt, "catalog draft prompt")?;
        }
        for key in ["values", "media", "sound", "h3x"] {
            if let Some(value) = draft.get(key) {
                if !value.is_object() {
                    return Err(invalid(&format!("shoot catalog draft {key} is invalid")));
                }
            }
        }
        if let Some(value) = draft.get("continueOut") {
            if !value.is_null() && !value.is_object() {
                return Err(invalid("shoot catalog draft continueOut is invalid"));
            }
        }
    }
    Ok(())
}

/// The reference's `_validate_path_text`.
fn validate_path_text(value: &Value, field: &str) -> Result<(), ProjectError> {
    if let Some(text) = value.as_str() {
        if text.chars().count() > PATH_TEXT_MAX_CHARS {
            return Err(invalid(&format!("shoot {field} path is too long")));
        }
        return Ok(());
    }
    if let Some(items) = value.as_array() {
        for item in items {
            validate_path_text(item, field)?;
        }
        return Ok(());
    }
    Err(invalid(&format!("shoot {field} path is invalid")))
}

/// The reference's `_validate_path_texts`.
fn validate_path_texts(value: &Value) -> Result<(), ProjectError> {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                if PATH_TEXT_KEYS.contains(&key.as_str()) {
                    validate_path_text(child, key)?;
                } else {
                    validate_path_texts(child)?;
                }
            }
            Ok(())
        }
        Value::Array(items) => {
            for child in items {
                validate_path_texts(child)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Validate one state envelope (the reference's `_validate_state_v20`): the
/// renderer's allowlist, every queue / draft / parent / range shape, the
/// path-text limits, and the manifest's approved roots. `roots` are the
/// project's approved folders in their stored (absolute) form.
pub fn validate_state_v20(
    project_id: &str,
    roots: &[String],
    envelope: &Value,
) -> Result<(), ProjectError> {
    validate_tree(envelope, 0)?;
    let Some(envelope) = envelope.as_object() else {
        return Err(invalid("shoot state keys are not the V1 allowlist"));
    };
    if envelope.len() != ENVELOPE_KEYS.len()
        || !ENVELOPE_KEYS.iter().all(|key| envelope.contains_key(*key))
    {
        return Err(invalid("shoot state keys are not the V1 allowlist"));
    }
    if envelope.get("schema").and_then(Value::as_str) != Some(STATE_SCHEMA)
        || envelope.get("project_id").and_then(Value::as_str) != Some(project_id)
    {
        return Err(invalid("shoot state identity is invalid"));
    }
    let revision = envelope.get("revision").unwrap_or(&Value::Null);
    if revision.is_boolean() || !(revision.is_u64() || revision.is_i64())
        || revision.as_i64().is_none_or(|revision| revision < 1)
    {
        return Err(invalid("shoot state revision is invalid"));
    }
    timestamp(envelope.get("updated_at").unwrap_or(&Value::Null))?;
    let state_value = envelope.get("state").unwrap_or(&Value::Null);
    let Some(state) = state_value.as_object() else {
        return Err(invalid("shoot state fields are not the renderer allowlist"));
    };
    let mut keys: HashSet<&str> = state.keys().map(String::as_str).collect();
    keys.remove("catalogDrafts");
    let base: HashSet<&str> = STATE_KEYS.into_iter().collect();
    let with_h3: HashSet<&str> = base
        .iter()
        .copied()
        .chain(H3_SAMPLING_KEYS.iter().copied())
        .collect();
    if keys != base && keys != with_h3 {
        return Err(invalid("shoot state fields are not the renderer allowlist"));
    }
    if let Some(catalog) = state.get("catalogDrafts") {
        validate_catalog_drafts(catalog)?;
    }
    let mode = state.get("mode").unwrap_or(&Value::Null);
    state_string(mode, "mode")?;
    let mode = mode.as_str().unwrap_or_default();
    if !FLUX_TARGET_BY_MODE.iter().any(|(key, _)| *key == mode) {
        return Err(invalid("shoot mode is invalid"));
    }
    for field in [
        "aspectRatio",
        "durationText",
        "outputFolder",
        "filename",
        "prompt",
        "seed",
        "version",
        "image",
        "video",
        "musicTrack",
        "h3Prompt",
        "h3Seed",
        "h3Aspect",
        "h3Megapixels",
    ] {
        state_string(state.get(field).unwrap_or(&Value::Null), field)?;
    }
    for field in ["h3Sampler", "h3Scheduler", "h3Steps"] {
        if let Some(value) = state.get(field) {
            state_string(value, field)?;
        }
    }
    let audio = state.get("audio").unwrap_or(&Value::Null);
    let grounding = state.get("grounding").unwrap_or(&Value::Null);
    if !audio.is_boolean() || !grounding.is_boolean() {
        return Err(invalid("shoot audio flags are invalid"));
    }
    validate_parent(state.get("parent").unwrap_or(&Value::Null), "parent")?;
    let state_roots = state.get("approvedRoots").unwrap_or(&Value::Null);
    let Some(root_list) = state_roots.as_array() else {
        return Err(invalid("shoot approved roots do not match the manifest"));
    };
    if root_list.len() > 64 {
        return Err(invalid("shoot approved roots do not match the manifest"));
    }
    for root in root_list {
        let Some(text) = root.as_str() else {
            return Err(invalid("shoot approved roots do not match the manifest"));
        };
        if text.chars().count() > PATH_TEXT_MAX_CHARS {
            return Err(invalid("shoot approved roots do not match the manifest"));
        }
    }
    if root_list.len() != roots.len()
        || root_list
            .iter()
            .zip(roots.iter())
            .any(|(left, right)| left.as_str() != Some(right.as_str()))
    {
        return Err(invalid("shoot approved roots do not match the manifest"));
    }
    validate_media_audit(state.get("mediaAudit").unwrap_or(&Value::Null))?;
    let music_selection = state.get("musicSelection").unwrap_or(&Value::Null);
    if !music_selection.is_null() {
        let item = exact_object(music_selection, &["start", "end"], "music selection")?;
        finite_number(&item["start"], "music selection start")?;
        finite_number(&item["end"], "music selection end")?;
    }
    validate_keyframes(state.get("keyframes").unwrap_or(&Value::Null))?;
    validate_queue(state.get("jobs").unwrap_or(&Value::Null), "jobs")?;
    validate_queue(state.get("pending").unwrap_or(&Value::Null), "pending")?;
    let outgoing = state.get("outgoing").unwrap_or(&Value::Null);
    if !outgoing.is_null() {
        validate_identity_object(outgoing, "outgoing")?;
    }
    validate_queue(state.get("heldQueue").unwrap_or(&Value::Null), "held queue")?;
    validate_drafts(state.get("drafts").unwrap_or(&Value::Null))?;
    validate_path_texts(state_value)?;
    if state
        .get("jobs")
        .and_then(Value::as_array)
        .is_some_and(|jobs| jobs.len() > 40)
    {
        return Err(invalid("shoot jobs are too numerous"));
    }
    if state
        .get("pending")
        .and_then(Value::as_array)
        .is_some_and(|queue| queue.len() > 100)
        || state
            .get("heldQueue")
            .and_then(Value::as_array)
            .is_some_and(|queue| queue.len() > 100)
    {
        return Err(invalid("shoot queue is too large"));
    }
    let provider = state.get("selectedProviderId").unwrap_or(&Value::Null);
    state_string(provider, "provider")?;
    if provider.as_str().is_none_or(|text| text.is_empty() || text.chars().count() > 256) {
        return Err(invalid("shoot provider is invalid"));
    }
    let target = state.get("selectedTargetId").unwrap_or(&Value::Null);
    state_string(target, "target")?;
    if target
        .as_str()
        .is_none_or(|text| text.is_empty() || text.chars().count() > 256 || text.contains('|'))
    {
        return Err(invalid("shoot target is invalid"));
    }
    let provider = provider.as_str().unwrap_or_default();
    let target = target.as_str().unwrap_or_default();
    if provider == FLUX_PROVIDER_ID {
        let expected = FLUX_TARGET_BY_MODE
            .iter()
            .find(|(key, _)| *key == mode)
            .map_or("", |(_, value)| *value);
        if target != expected {
            return Err(invalid("shoot target does not match mode"));
        }
    }
    if FLUX_TARGET_BY_MODE.iter().any(|(_, value)| *value == target) {
        return Err(invalid("shoot target must be an unqualified catalog key"));
    }
    integer(state.get("sequence").unwrap_or(&Value::Null), "sequence", Some(1))?;
    let last_submit = state.get("lastSubmitAt").unwrap_or(&Value::Null);
    finite_number(last_submit, "timestamp marker")?;
    if last_submit.as_f64().is_some_and(|value| value < 0.0) {
        return Err(invalid("shoot timestamp marker is invalid"));
    }
    integer(state.get("h3Duration").unwrap_or(&Value::Null), "h3 duration", Some(1))?;
    let queue_version = state.get("queueSchemaVersion").unwrap_or(&Value::Null);
    if queue_version.is_boolean() || queue_version.as_f64() != Some(2.0) {
        return Err(invalid("shoot queue schema is unsupported"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn valid_state(roots: &[&str]) -> Value {
        let mut state = serde_json::Map::new();
        state.insert("mode".into(), json!("text_to_video"));
        for key in [
            "aspectRatio",
            "durationText",
            "outputFolder",
            "filename",
            "prompt",
            "seed",
            "version",
            "image",
            "video",
            "musicTrack",
            "h3Prompt",
            "h3Seed",
            "h3Aspect",
            "h3Megapixels",
        ] {
            state.insert(key.into(), json!(""));
        }
        state.insert("audio".into(), json!(true));
        state.insert("grounding".into(), json!(true));
        state.insert("parent".into(), Value::Null);
        state.insert(
            "approvedRoots".into(),
            json!(roots),
        );
        state.insert("mediaAudit".into(), json!([]));
        state.insert("musicSelection".into(), Value::Null);
        state.insert("keyframes".into(), json!([{"id": "a", "source": "", "frame": 0, "fit": "original"}]));
        state.insert("jobs".into(), json!([]));
        state.insert("pending".into(), json!([]));
        state.insert("outgoing".into(), Value::Null);
        state.insert("lastSubmitAt".into(), json!(0));
        state.insert("sequence".into(), json!(1));
        state.insert("selectedProviderId".into(), json!("comfyui-local"));
        state.insert("selectedTargetId".into(), json!("minimax-h3-t2v"));
        state.insert("heldQueue".into(), json!([]));
        state.insert("queueSchemaVersion".into(), json!(2));
        state.insert("drafts".into(), json!({}));
        state.insert("h3Duration".into(), json!(5));
        Value::Object(state)
    }

    fn envelope(state: Value) -> Value {
        json!({
            "schema": "hermes-film-shoot-state/v1",
            "project_id": "prj_00000000000000000000000000000000",
            "revision": 1,
            "updated_at": "2026-12-12T00:00:00Z",
            "state": state
        })
    }

    #[test]
    fn valid_state_passes() {
        let roots = vec!["/tmp/film".to_string()];
        let value = envelope(valid_state(&["/tmp/film"]));
        assert!(validate_state_v20("prj_00000000000000000000000000000000", &roots, &value).is_ok());
    }

    #[test]
    fn partial_state_is_rejected() {
        let roots = vec!["/tmp/film".to_string()];
        let value = envelope(json!({"mode": "text_to_video", "prompt": "written"}));
        let error =
            validate_state_v20("prj_00000000000000000000000000000000", &roots, &value).unwrap_err();
        assert_eq!(error.code, "invalid_project");
        assert_eq!(error.message, "shoot state fields are not the renderer allowlist");
    }

    #[test]
    fn roots_must_match() {
        let roots = vec!["/tmp/film".to_string()];
        let value = envelope(valid_state(&["/tmp/other"]));
        let error =
            validate_state_v20("prj_00000000000000000000000000000000", &roots, &value).unwrap_err();
        assert_eq!(error.message, "shoot approved roots do not match the manifest");
    }

    #[test]
    fn h3_sampling_draft_is_optional_and_additive() {
        let roots = vec!["/tmp/film".to_string()];
        let mut state = valid_state(&["/tmp/film"]).as_object().cloned().unwrap();
        state.insert("h3Steps".into(), json!(""));
        state.insert("h3Sampler".into(), json!(""));
        state.insert("h3Scheduler".into(), json!(""));
        let value = envelope(Value::Object(state));
        assert!(validate_state_v20("prj_00000000000000000000000000000000", &roots, &value).is_ok());
    }
}
