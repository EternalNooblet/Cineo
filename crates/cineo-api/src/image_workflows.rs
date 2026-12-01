#![allow(clippy::result_large_err)]

//! Catalog Image workflow targets: descriptors, controls and the finite
//! refusals the Python contract builds for `workflow-health` and
//! `workflow-submit`.

use std::sync::OnceLock;

use serde_json::{json, Map, Value};

pub const REQUEST_SCHEMA: &str = "studio.image-workflow-request/1";
pub const PROVIDER_ID: &str = "comfyui-local";
pub const LORA_MAX: usize = 32;

#[derive(Debug, Clone)]
pub struct Refusal {
    pub code: String,
    pub message: String,
    pub reason: Option<String>,
    pub problem_field: Option<String>,
    pub control: Option<String>,
    pub accepted: Option<Value>,
}

impl Refusal {
    pub fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
            reason: None,
            problem_field: None,
            control: None,
            accepted: None,
        }
    }

    fn contract(reason: String, control: Option<&str>, accepted: Option<Value>) -> Self {
        let field = problem_field(&reason);
        Self {
            code: "invalid_image_request".to_string(),
            message: format!("Refused: {reason}"),
            reason: Some(reason),
            problem_field: field,
            control: control.map(ToString::to_string),
            accepted,
        }
    }

    pub fn body(&self) -> Value {
        let mut body = json!({
            "error": {
                "code": self.code,
                "message": self.message
            }
        });
        if let Some(reason) = &self.reason {
            body["error"]["reason"] = Value::String(reason.clone());
        }
        if let Some(field) = &self.problem_field {
            body["error"]["problem_field"] = Value::String(field.clone());
        }
        if let Some(control) = &self.control {
            if control != "controls" {
                body["error"]["control"] = Value::String(control.clone());
            }
        }
        if let Some(accepted) = &self.accepted {
            body["error"]["accepted"] = accepted.clone();
        }
        body
    }
}

fn problem_field(reason: &str) -> Option<String> {
    let lower = reason.to_lowercase();
    [
        ("control", "controls"),
        ("reference", "references"),
        ("lora", "loras"),
        ("size", "controls"),
        ("prompt", "prompt"),
    ]
    .iter()
    .find(|(word, _)| lower.contains(word))
    .map(|(_, field)| (*field).to_string())
}

pub fn contract() -> &'static Value {
    static CONTRACT: OnceLock<Value> = OnceLock::new();
    CONTRACT.get_or_init(cineo_contracts::image_workflows)
}

pub fn entries() -> Map<String, Value> {
    contract()
        .get("entries")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

pub fn entry(target_id: &str) -> Option<&'static Value> {
    static ENTRIES: OnceLock<Map<String, Value>> = OnceLock::new();
    ENTRIES.get_or_init(entries).get(target_id)
}

pub fn target_exists(target_id: &str) -> bool {
    entry(target_id).is_some()
}

pub fn registered() -> String {
    let mut ids: Vec<String> = entries().keys().cloned().collect();
    ids.sort();
    ids.join(", ")
}

pub fn family(target_id: &str) -> Option<String> {
    entry(target_id)?
        .get("family")
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

pub fn descriptor(target_id: &str) -> Option<&'static Value> {
    entry(target_id)?.get("descriptor")
}

pub fn controls(target_id: &str) -> Vec<Value> {
    descriptor(target_id)
        .and_then(|descriptor| descriptor.get("controls"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

pub fn canonical_controls(target_id: &str, raw: &Map<String, Value>) -> Map<String, Value> {
    let offered = controls(target_id);
    let mut out = Map::new();
    for (name, value) in raw {
        let Some(control) = offered
            .iter()
            .find(|control| control.get("id").and_then(Value::as_str) == Some(name.as_str()))
        else {
            out.insert(name.clone(), value.clone());
            continue;
        };
        out.insert(name.clone(), control_alias(control, value));
    }
    out
}

fn control_alias(control: &Value, value: &Value) -> Value {
    if control.get("kind").and_then(Value::as_str) != Some("select") {
        return value.clone();
    }
    let Some(text) = value.as_str() else {
        return value.clone();
    };
    let options = control
        .get("options")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if options.iter().any(|option| option.as_str() == Some(text)) {
        return value.clone();
    }
    let text = text.trim();
    let hits: Vec<&Value> = options
        .iter()
        .filter(|option| {
            let Some(option) = option.as_str() else {
                return false;
            };
            option.split(" (").next().unwrap_or(option).trim() == text
                || option.eq_ignore_ascii_case(text)
        })
        .collect();
    if hits.len() == 1 {
        hits[0].clone()
    } else {
        value.clone()
    }
}

fn control_valid(control: &Value, value: &Value) -> bool {
    match control.get("kind").and_then(Value::as_str).unwrap_or("") {
        "boolean" => value.is_boolean(),
        "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
        "number" => value.as_f64().is_some_and(|number| number.is_finite()),
        "textarea" => value
            .as_str()
            .is_some_and(|text| text.len() <= 16_384 && !text.contains('\0')),
        "select" => value.as_str().is_some_and(|text| {
            control
                .get("options")
                .and_then(Value::as_array)
                .is_some_and(|options| options.iter().any(|option| option.as_str() == Some(text)))
        }),
        _ => false,
    }
}

fn number(value: &Value) -> Option<f64> {
    if value.is_boolean() {
        return None;
    }
    value.as_f64().filter(|number| number.is_finite())
}

fn accepted(control: &Value) -> Value {
    match control.get("kind").and_then(Value::as_str) {
        Some("select") => control.get("options").cloned().unwrap_or(json!([])),
        Some("number" | "integer") => {
            let mut bounds = Map::new();
            bounds.insert(
                "kind".to_string(),
                control.get("kind").cloned().unwrap_or(Value::Null),
            );
            for key in ["min", "max", "step"] {
                if let Some(value) = control.get(key) {
                    bounds.insert(key.to_string(), value.clone());
                }
            }
            Value::Object(bounds)
        }
        Some(kind) => json!({"kind": kind}),
        None => Value::Null,
    }
}

/// Defaults plus the caller's values, with the same controls validation the
/// pinned adapters run before a snapshot is built.
pub fn effective_controls(
    target_id: &str,
    raw: &Map<String, Value>,
) -> Result<Map<String, Value>, Refusal> {
    let offered = controls(target_id);
    let known: Vec<&str> = offered
        .iter()
        .filter_map(|control| control.get("id").and_then(Value::as_str))
        .collect();
    let unknown: Vec<&String> = raw
        .keys()
        .filter(|name| !known.contains(&name.as_str()))
        .collect();
    if !unknown.is_empty() {
        let shown: Vec<String> = unknown
            .iter()
            .take(8)
            .map(|name| one_line(name, 40))
            .collect();
        let reason = format!(
            "controls not offered: {}{}",
            shown.join(", "),
            if unknown.len() > 8 {
                format!(" and {} more", unknown.len() - 8)
            } else {
                String::new()
            }
        );
        return Err(Refusal::contract(
            reason,
            Some("controls"),
            Some(json!(known)),
        ));
    }
    let mut out = Map::new();
    for control in &offered {
        let Some(id) = control.get("id").and_then(Value::as_str) else {
            continue;
        };
        let value = raw
            .get(id)
            .cloned()
            .or_else(|| control.get("default").cloned())
            .unwrap_or(Value::Null);
        if !control_valid(control, &value) {
            let kind = control.get("kind").and_then(Value::as_str).unwrap_or("");
            let reason = if kind == "select" {
                format!(
                    "invalid control: {id} takes one of {} values",
                    control
                        .get("options")
                        .and_then(Value::as_array)
                        .map(Vec::len)
                        .unwrap_or(0)
                )
            } else if matches!(kind, "number" | "integer") {
                format!(
                    "invalid control: {id} takes a {kind} from {} to {}",
                    display(control.get("min")),
                    display(control.get("max"))
                )
            } else {
                format!("invalid control: {id} takes a {kind}")
            };
            return Err(Refusal::contract(reason, Some(id), Some(accepted(control))));
        }
        if matches!(
            control.get("kind").and_then(Value::as_str),
            Some("number" | "integer")
        ) {
            let value_number = number(&value).unwrap_or(0.0);
            let min = number(control.get("min").unwrap_or(&Value::Null)).unwrap_or(0.0);
            let max = number(control.get("max").unwrap_or(&Value::Null)).unwrap_or(0.0);
            if value_number < min || value_number > max {
                let reason = format!("control out of range: {id} takes {min} to {max}");
                return Err(Refusal::contract(reason, Some(id), Some(accepted(control))));
            }
            if control.get("kind").and_then(Value::as_str) == Some("integer") {
                let step = number(control.get("step").unwrap_or(&Value::from(1))).unwrap_or(1.0);
                let delta = value_number - min;
                if step > 0.0 && (delta / step).fract().abs() > 1e-9 {
                    let reason = format!(
                        "control not on grid: {id} moves in steps of {} from {min}",
                        display(control.get("step"))
                    );
                    return Err(Refusal::contract(reason, Some(id), Some(accepted(control))));
                }
            }
        }
        out.insert(id.to_string(), value);
    }
    Ok(out)
}

fn display(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(value) => value.to_string(),
        None => "?".to_string(),
    }
}

pub fn one_line(text: &str, limit: usize) -> String {
    let clean: String = text
        .chars()
        .map(|ch| {
            if ch.is_control() || ch.is_whitespace() {
                ' '
            } else {
                ch
            }
        })
        .collect();
    clean
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(limit)
        .collect()
}

pub fn validate_prompt(prompt: &str) -> Result<(), Refusal> {
    if prompt.trim().is_empty() || prompt.chars().count() > 16_384 || prompt.contains('\0') {
        return Err(Refusal::contract("prompt invalid".to_string(), None, None));
    }
    Ok(())
}

pub fn lora_support(target_id: &str) -> Value {
    entry(target_id)
        .and_then(|entry| entry.pointer("/run/loras"))
        .cloned()
        .unwrap_or_else(|| json!({"state": "unsupported", "available": false, "family": family(target_id).unwrap_or_default(), "reason": "This model's workflow takes no LoRA"}))
}

pub fn batch_bounds(target_id: &str) -> (u64, u64) {
    let batch = entry(target_id)
        .and_then(|entry| entry.pointer("/run/batch"))
        .cloned()
        .unwrap_or_else(|| json!({"min": 1, "max": 8}));
    (
        batch.get("min").and_then(Value::as_u64).unwrap_or(1),
        batch.get("max").and_then(Value::as_u64).unwrap_or(8),
    )
}

fn lora_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 256
        && name
            .split('/')
            .all(|part| !part.is_empty() && part.trim() == part)
        && !name.contains(['\\', '\0'])
        && !name.starts_with('/')
        && !name.ends_with('/')
}

pub fn normalize_loras(raw: Option<&Value>) -> Result<Vec<Value>, Refusal> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    if raw.is_null() {
        return Ok(Vec::new());
    }
    let Some(items) = raw.as_array() else {
        return Err(Refusal::new(
            "invalid_loras",
            "LoRAs are a list of at most 32",
        ));
    };
    if items.len() > LORA_MAX {
        return Err(Refusal::new(
            "invalid_loras",
            "LoRAs are a list of at most 32",
        ));
    }
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for item in items {
        let Some(item) = item.as_object() else {
            return Err(Refusal::new(
                "invalid_loras",
                "A LoRA is {file, strength, role?}",
            ));
        };
        if item
            .keys()
            .any(|key| !matches!(key.as_str(), "file" | "strength" | "role"))
        {
            return Err(Refusal::new(
                "invalid_loras",
                "A LoRA is {file, strength, role?}",
            ));
        }
        let Some(name) = item.get("file").and_then(Value::as_str) else {
            return Err(Refusal::new(
                "invalid_loras",
                "A LoRA is {file, strength, role?}",
            ));
        };
        if !lora_name_ok(name) || !seen.insert(name.to_string()) {
            return Err(Refusal::new(
                "invalid_loras",
                "A LoRA file name is invalid or listed twice",
            ));
        }
        let strength = item.get("strength").cloned().unwrap_or(Value::from(1.0));
        let Some(value) = number(&strength) else {
            return Err(Refusal::new("invalid_loras", "LoRA strength is 0 to 2"));
        };
        if !(0.0..=2.0).contains(&value) {
            return Err(Refusal::new("invalid_loras", "LoRA strength is 0 to 2"));
        }
        let mut row = Map::new();
        row.insert("file".to_string(), Value::String(name.to_string()));
        row.insert(
            "strength".to_string(),
            Value::from((value * 10_000.0).round() / 10_000.0),
        );
        if let Some(role) = item.get("role") {
            let Some(role) = role.as_str() else {
                return Err(Refusal::new(
                    "invalid_loras",
                    "A LoRA role is style, character, subject, detail or other",
                ));
            };
            if !matches!(role, "style" | "character" | "subject" | "detail" | "other") {
                return Err(Refusal::new(
                    "invalid_loras",
                    "A LoRA role is style, character, subject, detail or other",
                ));
            }
            row.insert("role".to_string(), Value::String(role.to_string()));
        }
        out.push(Value::Object(row));
    }
    Ok(out)
}

pub fn admit_loras(target_id: &str, loras: &[Value]) -> Result<(), Refusal> {
    if loras.is_empty() {
        return Ok(());
    }
    let support = lora_support(target_id);
    if support.get("available").and_then(Value::as_bool) != Some(true) {
        return Err(Refusal::new(
            "loras_unavailable",
            &format!(
                "LoRAs are not available for this model: {}",
                support
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("This model's workflow takes no LoRA")
            ),
        ));
    }
    Ok(())
}

/// `studio.krea2-render-spec/2` defaults for a legacy create job.
pub fn default_render_spec(seed: u64, width: u64, height: u64) -> Value {
    let contract = cineo_contracts::krea2_render_spec_v2();
    let profile = contract
        .pointer("/profiles/turbo")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let values = profile.get("values").cloned().unwrap_or_else(|| json!({}));
    json!({
        "schema": "studio.krea2-render-spec/2",
        "profile": "turbo",
        "steps": values.get("steps").cloned().unwrap_or(Value::from(8)),
        "cfg": values.get("cfg").cloned().unwrap_or(Value::from(1.0)),
        "sampler": values.get("sampler").cloned().unwrap_or(Value::String("euler".to_string())),
        "scheduler": values.get("scheduler").cloned().unwrap_or(Value::String("simple".to_string())),
        "seed": seed,
        "width": width,
        "height": height,
        "batch_size": 1,
        "batch_index": 0,
        "negative": "",
        "loras": [],
        "files": profile.get("files").cloned().unwrap_or_else(|| json!({}))
    })
}
