//! Voice targets: one pinned ComfyUI graph + manifest per (engine, operation),
//! ported from `core/dashboard/voice/targets.py`.
//!
//! A target is data only: the pinned graph under
//! `workflows/<target>/workflow-api.json` and its `studio.voice-workflow/1`
//! manifest. Validation fails closed on every rule the reference enforces;
//! health reports one readable reason per missing class, input or model.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

pub const SCHEMA: &str = "studio.voice-workflow/1";
pub const TARGET_IDS: [&str; 3] = [
    "omnivoice-clone-v1",
    "omnivoice-design-v1",
    "drama3-clone-v1",
];

const SECTIONS: [&str; 3] = ["delivery", "pauses", "performance"];
const MANIFEST_KEYS: [&str; 27] = [
    "schema",
    "id",
    "version",
    "kind",
    "provider_id",
    "api_file",
    "api_sha256",
    "engine",
    "engine_label",
    "operation",
    "label",
    "voice_from",
    "cue_dialect",
    "direction",
    "sample_rate",
    "text",
    "words",
    "reference",
    "description",
    "parameters",
    "controls",
    "fixed",
    "required_classes",
    "models",
    "output",
    "source",
    "policy",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceTargetError {
    pub message: String,
}

impl VoiceTargetError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for VoiceTargetError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for VoiceTargetError {}

fn fail<T>(message: impl Into<String>) -> Result<T, VoiceTargetError> {
    Err(VoiceTargetError::new(message))
}

/// A verified manifest and a fresh copy of its graph.
#[derive(Debug, Clone)]
pub struct Target {
    pub manifest: Value,
    pub graph: Value,
}

fn policy() -> Value {
    serde_json::json!({
        "graph_mutation": "declared_pointers_only",
        "custom_node_install": "never",
        "model_download": "never_automatic",
        "submission_requires_explicit_user_intent": true
    })
}

fn valid_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty()
        || bytes.len() > 64
        || (!bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit())
    {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
}

fn pointer_parts(pointer: &str) -> Result<Vec<String>, VoiceTargetError> {
    if !pointer.starts_with('/') || pointer.chars().count() > 200 {
        return fail("invalid pointer");
    }
    Ok(pointer[1..]
        .split('/')
        .map(|part| part.replace("~1", "/").replace("~0", "~"))
        .collect())
}

pub fn read_pointer(graph: &Value, pointer: &str) -> Result<Value, VoiceTargetError> {
    let mut node = graph;
    for part in pointer_parts(pointer)? {
        let Some(object) = node.as_object() else {
            return fail(format!("pointer {pointer} is not in the graph"));
        };
        let Some(value) = object.get(&part) else {
            return fail(format!("pointer {pointer} is not in the graph"));
        };
        node = value;
    }
    Ok(node.clone())
}

pub fn write_pointer(
    graph: &mut Value,
    pointer: &str,
    value: Value,
) -> Result<(), VoiceTargetError> {
    let parts = pointer_parts(pointer)?;
    let (last, parents) = parts
        .split_last()
        .ok_or_else(|| VoiceTargetError::new("invalid pointer"))?;
    let mut node = graph;
    for part in parents {
        let Some(object) = node.as_object_mut() else {
            return fail(format!("pointer {pointer} is not in the graph"));
        };
        let Some(next) = object.get_mut(part) else {
            return fail(format!("pointer {pointer} is not in the graph"));
        };
        node = next;
    }
    let Some(object) = node.as_object_mut() else {
        return fail(format!("pointer {pointer} is not in the graph"));
    };
    let Some(slot) = object.get_mut(last) else {
        return fail(format!("pointer {pointer} is not in the graph"));
    };
    if slot.is_array() {
        return fail(format!("pointer {pointer} is a graph link"));
    }
    *slot = value;
    Ok(())
}

fn check_control(control: &Value, ids: &mut HashSet<String>) -> Result<(), VoiceTargetError> {
    let Some(object) = control.as_object() else {
        return fail("invalid control");
    };
    let required = ["id", "label", "section", "kind", "default"];
    let allowed = [
        "id", "label", "section", "kind", "default", "min", "max", "step", "options",
    ];
    if !required.iter().all(|key| object.contains_key(*key))
        || !object.keys().all(|key| allowed.contains(&key.as_str()))
    {
        return fail("invalid control");
    }
    let Some(ident) = object.get("id").and_then(Value::as_str) else {
        return fail("invalid control");
    };
    let Some(kind) = object.get("kind").and_then(Value::as_str) else {
        return fail("invalid control");
    };
    let Some(section) = object.get("section").and_then(Value::as_str) else {
        return fail("invalid control");
    };
    if !matches!(kind, "integer" | "number" | "boolean" | "choice")
        || !SECTIONS.contains(&section)
        || !ids.insert(ident.to_string())
    {
        return fail("invalid control");
    }
    if kind == "choice" {
        let options = object.get("options");
        let keys: HashSet<&str> = object.keys().map(String::as_str).collect();
        let Some(options) = options.and_then(Value::as_array) else {
            return fail("invalid control");
        };
        let mut seen = HashSet::new();
        let all_words = options
            .iter()
            .all(|option| option.as_str().is_some_and(|value| seen.insert(value)));
        let default = object.get("default").and_then(Value::as_str);
        if keys.len() != required.len() + 1
            || !required.iter().all(|key| keys.contains(key))
            || !all_words
            || default.is_none()
            || !default.is_some_and(|value| seen.contains(value))
        {
            return fail("invalid control");
        }
        return Ok(());
    }
    if object.contains_key("options") {
        return fail("invalid control");
    }
    if kind == "boolean" {
        if !matches!(object.get("default"), Some(Value::Bool(_))) || object.len() != required.len()
        {
            return fail("invalid control");
        }
        return Ok(());
    }
    let integer = kind == "integer";
    for key in ["default", "min", "max", "step"] {
        let Some(value) = object.get(key) else {
            return fail("invalid control");
        };
        if integer {
            if value.as_i64().is_none() && value.as_u64().is_none() {
                return fail("invalid control");
            }
        } else if !matches!(value, Value::Number(number) if number.as_f64().is_some_and(f64::is_finite))
        {
            return fail("invalid control");
        }
    }
    let minimum = number(object.get("min")).unwrap_or(f64::NAN);
    let maximum = number(object.get("max")).unwrap_or(f64::NAN);
    let default = number(object.get("default")).unwrap_or(f64::NAN);
    let step = number(object.get("step")).unwrap_or(f64::NAN);
    if !(minimum <= default && default <= maximum && step > 0.0) {
        return fail("invalid control");
    }
    Ok(())
}

fn number(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite())
}

fn same_type(left: &Value, right: &Value) -> bool {
    fn tag(value: &Value) -> u8 {
        match value {
            Value::Null => 0,
            Value::Bool(_) => 1,
            Value::Number(number) if number.is_i64() || number.is_u64() => 2,
            Value::Number(_) => 3,
            Value::String(_) => 4,
            Value::Array(_) => 5,
            Value::Object(_) => 6,
        }
    }
    tag(left) == tag(right)
}

fn required_classes(graph: &Value) -> BTreeSet<String> {
    graph
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(_, node)| node.get("class_type").and_then(Value::as_str))
        .map(ToString::to_string)
        .collect()
}

pub fn validate(manifest: &Value, graph: &Value, api_bytes: &[u8]) -> Result<(), VoiceTargetError> {
    let Some(object) = manifest.as_object() else {
        return fail("manifest keys are not the voice schema");
    };
    if object.len() != MANIFEST_KEYS.len()
        || !MANIFEST_KEYS.iter().all(|key| object.contains_key(*key))
    {
        return fail("manifest keys are not the voice schema");
    }
    let id = object.get("id").and_then(Value::as_str).unwrap_or("");
    if object.get("schema").and_then(Value::as_str) != Some(SCHEMA)
        || object.get("kind").and_then(Value::as_str) != Some("voice")
        || object.get("provider_id").and_then(Value::as_str) != Some("comfyui-local")
        || !valid_id(id)
        || object.get("policy") != Some(&policy())
    {
        return fail("manifest is not a local voice workflow");
    }
    use sha2::{Digest, Sha256};
    let digest = hex::encode(Sha256::digest(api_bytes));
    if object.get("api_sha256").and_then(Value::as_str) != Some(digest.as_str()) {
        return fail("pinned graph does not match its sha256");
    }
    let voice_from = object.get("voice_from").and_then(Value::as_str);
    let dialect = object.get("cue_dialect").and_then(Value::as_str);
    if !matches!(voice_from, Some("clip" | "description"))
        || dialect.is_none()
        || !cue_table(dialect.unwrap_or("")).is_some()
    {
        return fail("voice source or cue dialect is unknown");
    }
    let reference = object.get("reference").unwrap_or(&Value::Null);
    let description = object.get("description").unwrap_or(&Value::Null);
    if (voice_from == Some("clip")) != !reference.is_null()
        || (voice_from == Some("description")) != !description.is_null()
    {
        return fail("voice source and its pointers disagree");
    }
    for key in ["text", "reference", "description", "words"] {
        let Some(entry) = object.get(key) else {
            return fail("manifest keys are not the voice schema");
        };
        if entry.is_null() {
            continue;
        }
        let Some(pointer) = entry.get("pointer").and_then(Value::as_str) else {
            return fail(format!("{key} pointer must name a text input"));
        };
        if !read_pointer(graph, pointer)?.is_string() {
            return fail(format!("{key} pointer must name a text input"));
        }
    }
    let Some(parameters) = object.get("parameters").and_then(Value::as_object) else {
        return fail("every control needs exactly one pointer");
    };
    let Some(controls) = object.get("controls").and_then(Value::as_array) else {
        return fail("invalid control");
    };
    let mut ids = HashSet::new();
    for control in controls {
        check_control(control, &mut ids)?;
    }
    if parameters.keys().cloned().collect::<HashSet<_>>() != ids {
        return fail("every control needs exactly one pointer");
    }
    for control in controls {
        let Some(ident) = control.get("id").and_then(Value::as_str) else {
            return fail("invalid control");
        };
        let pointer = parameters
            .get(ident)
            .and_then(|value| value.get("pointer"))
            .and_then(Value::as_str)
            .ok_or_else(|| VoiceTargetError::new("every control needs exactly one pointer"))?;
        let value = read_pointer(graph, pointer)?;
        match control.get("kind").and_then(Value::as_str) {
            Some("choice") => {
                if !value.is_string() {
                    return fail(format!("control {ident} points at the wrong input type"));
                }
            }
            Some("boolean") => {
                if !value.is_boolean() {
                    return fail(format!("control {ident} points at the wrong input type"));
                }
            }
            _ => {
                if value.is_boolean() || number(Some(&value)).is_none() {
                    return fail(format!("control {ident} points at the wrong input type"));
                }
            }
        }
    }
    let mut shared: HashMap<String, Vec<String>> = HashMap::new();
    for control in controls {
        let Some(ident) = control.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(pointer) = parameters
            .get(ident)
            .and_then(|value| value.get("pointer"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        shared.entry(pointer.to_string()).or_default().push(
            control
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        );
    }
    if shared
        .values()
        .any(|kinds| kinds.len() > 1 && !kinds.iter().all(|kind| kind.as_str() == "choice"))
    {
        return fail("only choice controls may share one pointer");
    }
    let Some(fixed) = object.get("fixed").and_then(Value::as_object) else {
        return fail("manifest keys are not the voice schema");
    };
    for (pointer, expected) in fixed {
        let value = read_pointer(graph, pointer)?;
        if value != *expected || !same_type(&value, expected) {
            return fail(format!("graph does not hold its fixed value at {pointer}"));
        }
    }
    for (node_id, node) in graph.as_object().into_iter().flatten() {
        let Some(inputs) = node.get("inputs").and_then(Value::as_object) else {
            continue;
        };
        if inputs.contains_key("keep_model_loaded") {
            let pointer = format!("/{node_id}/inputs/keep_model_loaded");
            if inputs.get("keep_model_loaded") != Some(&Value::Bool(false))
                || fixed.get(&pointer) != Some(&Value::Bool(false))
            {
                return fail("keep_model_loaded must be pinned false");
            }
        }
    }
    let classes: BTreeSet<String> = object
        .get("required_classes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(ToString::to_string)
        .collect();
    if classes != required_classes(graph) {
        return fail("required classes do not match the graph");
    }
    let Some(output) = object.get("output").and_then(Value::as_object) else {
        return fail("output must be the graph's SaveAudio (flac)");
    };
    let node_id = output.get("node_id").and_then(Value::as_str).unwrap_or("");
    if graph
        .get(node_id)
        .and_then(|node| node.get("class_type"))
        .and_then(Value::as_str)
        != Some("SaveAudio")
        || output.get("extension").and_then(Value::as_str) != Some(".flac")
    {
        return fail("output must be the graph's SaveAudio (flac)");
    }
    Ok(())
}

pub fn load_target(root: &Path, target_id: &str) -> Result<Target, VoiceTargetError> {
    if !TARGET_IDS.contains(&target_id) {
        return fail("unknown voice target");
    }
    let folder = root.join(target_id);
    let manifest_text = std::fs::read_to_string(folder.join("manifest.json"))
        .map_err(|_| VoiceTargetError::new("voice workflow is unreadable"))?;
    let manifest: Value = serde_json::from_str(&manifest_text)
        .map_err(|_| VoiceTargetError::new("voice workflow is unreadable"))?;
    let api_file = manifest
        .get("api_file")
        .and_then(Value::as_str)
        .ok_or_else(|| VoiceTargetError::new("voice workflow is unreadable"))?;
    let api_bytes = std::fs::read(folder.join(api_file))
        .map_err(|_| VoiceTargetError::new("voice workflow is unreadable"))?;
    let graph: Value = serde_json::from_slice(&api_bytes)
        .map_err(|_| VoiceTargetError::new("voice workflow is unreadable"))?;
    validate(&manifest, &graph, &api_bytes)?;
    if manifest.get("id").and_then(Value::as_str) != Some(target_id) {
        return fail("manifest id does not match its folder");
    }
    Ok(Target { manifest, graph })
}

fn cue_table(dialect: &str) -> Option<HashMap<&'static str, &'static str>> {
    match dialect {
        "omnivoice_bracket" => Some(HashMap::from([("laugh", "[laughter]"), ("sigh", "[sigh]")])),
        "drama3" => Some(HashMap::from([
            ("laugh", "[laughs]"),
            ("sigh", "[sighs]"),
            ("whisper", "[whispers]"),
            ("pause", "[pause]"),
        ])),
        _ => None,
    }
}

/// What the page and the agent see: no pointers, files or graph.
pub fn public_target(manifest: &Value) -> Value {
    let dialect = manifest
        .get("cue_dialect")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut cues: Vec<&str> = cue_table(dialect)
        .unwrap_or_default()
        .keys()
        .copied()
        .collect();
    cues.sort_unstable();
    let words = manifest.get("words").filter(|value| !value.is_null()).map(|words| {
        serde_json::json!({"required": words.get("required").and_then(Value::as_bool).unwrap_or(false)})
    });
    serde_json::json!({
        "id": manifest.get("id"),
        "label": manifest.get("label"),
        "engine": manifest.get("engine"),
        "engine_label": manifest.get("engine_label"),
        "operation": manifest.get("operation"),
        "voice_from": manifest.get("voice_from"),
        "direction": manifest.get("direction"),
        "words": words,
        "cues": cues,
        "sample_rate": manifest.get("sample_rate"),
        "controls": manifest.get("controls").cloned().unwrap_or(Value::Array(Vec::new())),
        "media_label": manifest.get("engine_label")
    })
}

fn engine_label(manifest: &Value) -> String {
    manifest
        .get("engine_label")
        .and_then(Value::as_str)
        .unwrap_or("The voice model")
        .to_string()
}

/// The line as the engine reads it, and warnings for cues it lacks.
pub fn render_text(
    text: &str,
    direction: &str,
    manifest: &Value,
) -> Result<(String, Vec<String>), VoiceTargetError> {
    let dialect = manifest
        .get("cue_dialect")
        .and_then(Value::as_str)
        .unwrap_or("");
    let table = cue_table(dialect).unwrap_or_default();
    let label = engine_label(manifest);
    let mut warnings = Vec::new();
    let cue_re = regex::Regex::new(r"\{cue:([a-z]+)\}").expect("cue regex");
    let mut spoken = String::new();
    let mut last = 0;
    for captures in cue_re.captures_iter(text) {
        let whole = captures.get(0).expect("whole match");
        spoken.push_str(&text[last..whole.start()]);
        let name = captures.get(1).expect("cue name").as_str();
        if let Some(value) = table.get(name) {
            spoken.push_str(value);
        } else {
            warnings.push(format!("{label} has no {name} cue; it was left out"));
        }
        last = whole.end();
    }
    spoken.push_str(&text[last..]);
    let collapse = regex::Regex::new(r"\s{2,}").expect("space regex");
    let spoken = collapse.replace_all(&spoken, " ").trim().to_string();
    let direction = direction.trim();
    let mut spoken = spoken;
    if !direction.is_empty() {
        let inner = direction.trim_matches(['[', ']']);
        if manifest.get("direction").and_then(Value::as_str) == Some("inline") {
            spoken = format!("[{inner}] {spoken}");
        } else {
            warnings.push(format!(
                "{label} does not read directions; [{inner}] was left out"
            ));
        }
    }
    if spoken.is_empty() {
        return fail("The line is empty");
    }
    Ok((spoken, warnings))
}

fn float_value(value: &Value) -> Option<f64> {
    value.as_f64().filter(|value| value.is_finite())
}

fn control_failure(manifest: &Value, control: &Value, message: &str) -> VoiceTargetError {
    let _ = manifest;
    let label = control
        .get("label")
        .and_then(Value::as_str)
        .unwrap_or("This setting");
    VoiceTargetError::new(message.replace("{label}", label))
}

/// The pinned graph with only declared pointers written; fixed values re-checked.
#[allow(clippy::too_many_arguments)]
pub fn compile_graph(
    target: &Target,
    text: &str,
    values: &Map<String, Value>,
    reference: Option<&str>,
    words: Option<&str>,
    description: Option<&str>,
) -> Result<Value, VoiceTargetError> {
    let manifest = &target.manifest;
    let mut graph = target.graph.clone();
    let pointer = |key: &str| -> Result<String, VoiceTargetError> {
        manifest
            .get(key)
            .and_then(|entry| entry.get("pointer"))
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .ok_or_else(|| VoiceTargetError::new("manifest pointer is missing"))
    };
    write_pointer(
        &mut graph,
        &pointer("text")?,
        Value::String(text.to_string()),
    )?;
    if manifest.get("voice_from").and_then(Value::as_str) == Some("clip") {
        let Some(reference) = reference.filter(|value| value.ends_with(" [temp]")) else {
            return fail("This voice needs its clip");
        };
        write_pointer(
            &mut graph,
            &pointer("reference")?,
            Value::String(reference.to_string()),
        )?;
        if let Some(words_entry) = manifest.get("words").filter(|value| !value.is_null()) {
            let words = words.unwrap_or("").trim();
            if words_entry.get("required").and_then(Value::as_bool) == Some(true)
                && words.is_empty()
            {
                return fail(format!(
                    "{} needs the words of the voice clip",
                    engine_label(manifest)
                ));
            }
            write_pointer(
                &mut graph,
                words_entry
                    .get("pointer")
                    .and_then(Value::as_str)
                    .ok_or_else(|| VoiceTargetError::new("manifest pointer is missing"))?,
                Value::String(words.to_string()),
            )?;
        }
    } else {
        let description = description.unwrap_or("").trim();
        if description.is_empty() {
            return fail("This voice needs a description");
        }
        write_pointer(
            &mut graph,
            &pointer("description")?,
            Value::String(description.to_string()),
        )?;
    }
    let Some(parameters) = manifest.get("parameters").and_then(Value::as_object) else {
        return fail("every control needs exactly one pointer");
    };
    let Some(controls) = manifest.get("controls").and_then(Value::as_array) else {
        return fail("invalid control");
    };
    let mut unknown: Vec<&str> = values
        .keys()
        .filter(|key| !parameters.contains_key(*key))
        .map(String::as_str)
        .collect();
    if let Some(first) = {
        unknown.sort_unstable();
        unknown.first().copied()
    } {
        return fail(format!("{} has no setting {first}", engine_label(manifest)));
    }
    let mut words_at: Map<String, Value> = Map::new();
    for control in controls {
        let ident = control
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| VoiceTargetError::new("invalid control"))?;
        let pointer = parameters
            .get(ident)
            .and_then(|value| value.get("pointer"))
            .and_then(Value::as_str)
            .ok_or_else(|| VoiceTargetError::new("every control needs exactly one pointer"))?;
        let kind = control
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("number");
        let value = values
            .get(ident)
            .or_else(|| control.get("default"))
            .cloned()
            .unwrap_or(Value::Null);
        if kind == "choice" {
            let Some(text) = value.as_str() else {
                return fail(format!(
                    "{} has no value {value:?}",
                    control
                        .get("label")
                        .and_then(Value::as_str)
                        .unwrap_or("This setting")
                ));
            };
            let allowed = control
                .get("options")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .any(|option| option == text);
            if !allowed {
                return fail(format!(
                    "{} has no value {text:?}",
                    control
                        .get("label")
                        .and_then(Value::as_str)
                        .unwrap_or("This setting")
                ));
            }
            let entry = words_at
                .entry(pointer.to_string())
                .or_insert_with(|| Value::String(String::new()));
            if !text.is_empty() {
                let existing = entry.as_str().unwrap_or("").to_string();
                let joined = if existing.is_empty() {
                    text.to_string()
                } else {
                    format!("{existing}\u{1f}{text}")
                };
                *entry = Value::String(joined);
            }
            continue;
        }
        if kind == "boolean" {
            if !value.is_boolean() {
                return fail(format!(
                    "{} must be on or off",
                    control
                        .get("label")
                        .and_then(Value::as_str)
                        .unwrap_or("This setting")
                ));
            }
            write_pointer(&mut graph, pointer, value)?;
            continue;
        }
        let Some(number) = float_value(&value) else {
            return fail(control_failure(manifest, control, "{label} must be a number").message);
        };
        if kind == "integer" && number.fract() != 0.0 {
            return fail(
                control_failure(manifest, control, "{label} must be a whole number").message,
            );
        }
        let (minimum, maximum) = (
            control.get("min").and_then(Value::as_f64).unwrap_or(0.0),
            control.get("max").and_then(Value::as_f64).unwrap_or(0.0),
        );
        if !(minimum <= number && number <= maximum) {
            return fail(format!(
                "{} must be {minimum} to {maximum}",
                control
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or("This setting")
            ));
        }
        let value = if kind == "integer" {
            Value::from(number as i64)
        } else {
            Value::from(number)
        };
        write_pointer(&mut graph, pointer, value)?;
    }
    for (pointer, words) in words_at {
        let parts: Vec<&str> = words.as_str().unwrap_or("").split('\u{1f}').collect();
        let dialect = parts.iter().any(|word| word.ends_with('\u{8bdd}'));
        if dialect && parts.iter().any(|word| word.ends_with(" accent")) {
            return fail(
                "Accent and Dialect cannot be combined: an accent is for English speech, a dialect for Chinese",
            );
        }
        let separator = if dialect { "\u{ff0c}" } else { ", " };
        let joined = parts.join(separator);
        write_pointer(&mut graph, &pointer, Value::String(joined))?;
    }
    if let Some(fixed) = manifest.get("fixed").and_then(Value::as_object) {
        for (pointer, expected) in fixed {
            if read_pointer(&graph, pointer)? != *expected {
                return fail("a fixed value changed");
            }
        }
    }
    let placeholder = regex::Regex::new(r"__[A-Z]+__").expect("placeholder regex");
    let encoded = serde_json::to_string(&graph).unwrap_or_default();
    if placeholder.is_match(&encoded) {
        return fail("the graph still holds a placeholder");
    }
    Ok(graph)
}

fn object_info_inputs(info: &Value) -> HashSet<String> {
    let mut out = HashSet::new();
    if let Some(input) = info.get("input").and_then(Value::as_object) {
        for key in ["required", "optional"] {
            if let Some(rows) = input.get(key).and_then(Value::as_object) {
                out.extend(rows.keys().cloned());
            }
        }
    }
    out
}

/// Fail-closed readiness from live `/object_info` and `/models/<folder>` answers.
/// `object_info`: class -> schema (None = ComfyUI unreachable).
/// `model_names`: folder -> names ComfyUI lists (None = folder unreadable).
pub fn health(
    target: &Target,
    object_info: Option<&Map<String, Value>>,
    model_names: &HashMap<String, Option<Vec<String>>>,
) -> Value {
    let Some(object_info) = object_info else {
        return serde_json::json!({
            "ready": false,
            "reasons": ["The local engine is not running"]
        });
    };
    let manifest = &target.manifest;
    let mut reasons = Vec::new();
    for name in manifest
        .get("required_classes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if !object_info.contains_key(name) {
            reasons.push(format!("Node {name} is not installed"));
        }
    }
    if let Some(nodes) = target.graph.as_object() {
        for node in nodes.values() {
            let class = node.get("class_type").and_then(Value::as_str).unwrap_or("");
            let Some(info) = object_info.get(class) else {
                continue;
            };
            let declared = object_info_inputs(info);
            if let Some(inputs) = node.get("inputs").and_then(Value::as_object) {
                for key in inputs.keys() {
                    if !declared.contains(key)
                        && !(key.starts_with("voices.") && declared.contains("voices"))
                    {
                        reasons.push(format!("Node {class} no longer has the input {key}"));
                    }
                }
            }
        }
    }
    for model in manifest
        .get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let folder = model.get("folder").and_then(Value::as_str).unwrap_or("");
        let name = model.get("name").and_then(Value::as_str).unwrap_or("");
        match model_names.get(folder) {
            None | Some(None) => reasons.push(format!("Model folder {folder} could not be read")),
            Some(Some(names)) => {
                let normalized: HashSet<String> =
                    names.iter().map(|name| name.replace('\\', "/")).collect();
                if !normalized.contains(name) {
                    reasons.push(format!("Model file {name} is missing"));
                }
            }
        }
    }
    serde_json::json!({"ready": reasons.is_empty(), "reasons": reasons})
}

pub fn target_root_from_env() -> Option<PathBuf> {
    std::env::var_os("CINEO_WORKFLOWS_DIR").map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workflows() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../core/dashboard/workflows")
    }

    #[test]
    fn every_pinned_voice_target_validates() {
        let root = workflows();
        for target_id in TARGET_IDS {
            let target = load_target(&root, target_id).unwrap();
            assert_eq!(
                target.manifest.get("id").and_then(Value::as_str),
                Some(target_id)
            );
            let public = public_target(&target.manifest);
            assert_eq!(public["id"], target_id);
            assert!(public["controls"].as_array().is_some());
        }
    }

    #[test]
    fn cues_follow_the_dialect_and_unknown_cues_warn() {
        let root = workflows();
        let omni = load_target(&root, "omnivoice-design-v1").unwrap();
        let (text, warnings) =
            render_text("Hello {cue:sigh} {cue:whisper}", "", &omni.manifest).unwrap();
        assert_eq!(text, "Hello [sigh]");
        assert_eq!(
            warnings,
            vec!["OmniVoice has no whisper cue; it was left out".to_string()]
        );
        let drama = load_target(&root, "drama3-clone-v1").unwrap();
        let (text, warnings) = render_text("Hello", "softer, to himself", &drama.manifest).unwrap();
        assert_eq!(text, "[softer, to himself] Hello");
        assert!(warnings.is_empty());
    }

    #[test]
    fn compile_writes_only_the_declared_pointers() {
        let root = workflows();
        let target = load_target(&root, "omnivoice-design-v1").unwrap();
        let mut values = Map::new();
        values.insert("seed".to_string(), serde_json::json!(7));
        let graph = compile_graph(&target, "Hello", &values, None, None, Some("female")).unwrap();
        assert_eq!(
            graph.pointer("/1/inputs/voice_instruct").unwrap(),
            &Value::String("female".to_string())
        );
        assert_eq!(
            graph.pointer("/1/inputs/seed").unwrap(),
            &serde_json::json!(7)
        );
        assert_eq!(
            graph.pointer("/2/class_type").unwrap(),
            &Value::String("SaveAudio".to_string())
        );
    }

    #[test]
    fn health_names_each_missing_reason() {
        let root = workflows();
        let target = load_target(&root, "omnivoice-design-v1").unwrap();
        let health = health(&target, None, &HashMap::new());
        assert_eq!(health["ready"], false);
        assert_eq!(health["reasons"][0], "The local engine is not running");
    }
}
