//! Pinned local operations (MiniMax H3 finish and RelayVSR upscale): the
//! manifest and API bytes must match their pinned SHA-256 before any graph is
//! edited, exactly as `h3_finish.load_profile` and
//! `video_upscale.load_profile` require.

use std::path::Path;

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::AppState;

pub struct PinnedWorkflow {
    pub manifest: Value,
    pub graph: Value,
}

fn sha256(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    Some(hex::encode(Sha256::digest(bytes)))
}

pub fn load(
    state: &AppState,
    target_id: &str,
    manifest_sha: &str,
    api_sha: &str,
) -> Result<PinnedWorkflow, String> {
    let directory = crate::workflow_directory(&state.config.workflows_dir(), target_id)
        .ok_or_else(|| format!("the workflow {target_id} is unavailable"))?;
    let manifest_path = directory.join("manifest.json");
    let api_path = directory.join("workflow-api.json");
    if sha256(&manifest_path).as_deref() != Some(manifest_sha) {
        return Err("workflow manifest bytes do not match the pinned SHA-256".to_string());
    }
    let api_bytes =
        std::fs::read(&api_path).map_err(|_| "the workflow API cannot be read".to_string())?;
    if hex::encode(Sha256::digest(&api_bytes)) != api_sha {
        return Err("workflow API bytes do not match the pinned SHA-256".to_string());
    }
    let manifest: Value = std::fs::read(&manifest_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or_else(|| "the workflow manifest is not readable".to_string())?;
    let graph: Value = serde_json::from_slice(&api_bytes)
        .map_err(|_| "the workflow API is not readable".to_string())?;
    if manifest.get("id").and_then(Value::as_str) != Some(target_id)
        || manifest.get("provider_id").and_then(Value::as_str) != Some("comfyui-local")
    {
        return Err("workflow manifest names another target".to_string());
    }
    if manifest
        .get("workflow")
        .and_then(|workflow| workflow.get("api_sha256"))
        .and_then(Value::as_str)
        != Some(api_sha)
    {
        return Err("workflow manifest declares another graph".to_string());
    }
    if let Some(expected) = manifest
        .get("workflow")
        .and_then(|workflow| workflow.get("node_count"))
        .and_then(Value::as_u64)
    {
        if graph.as_object().map(|nodes| nodes.len() as u64) != Some(expected) {
            return Err("workflow node count differs from the pin".to_string());
        }
    }
    validate(&graph, &manifest)?;
    Ok(PinnedWorkflow { manifest, graph })
}

pub fn is_link(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|rows| rows.len() == 2 && rows[0].is_string() && rows[1].is_i64())
}

fn link(node_id: &str, slot: i64) -> Value {
    Value::Array(vec![Value::String(node_id.to_string()), Value::from(slot)])
}

pub fn resolve<'a>(graph: &'a Value, pointer: &str) -> Option<&'a Value> {
    let mut node = graph;
    for part in pointer.trim_start_matches('/').split('/') {
        node = node.get(part)?;
    }
    Some(node)
}

pub fn validate(graph: &Value, manifest: &Value) -> Result<(), String> {
    if let Some(assertions) = manifest.get("fixed_assertions").and_then(Value::as_object) {
        for (pointer, expected) in assertions {
            let actual = resolve(graph, pointer)
                .ok_or_else(|| format!("graph is missing pointer {pointer}"))?;
            if actual != expected {
                return Err(format!("fixed assertion differs at {pointer}"));
            }
        }
    }
    let mut allowed: Vec<(String, Vec<String>)> = Vec::new();
    let mut add = |pointer: &str, filename: &str| {
        if let Some(row) = allowed.iter_mut().find(|(key, _)| key == pointer) {
            row.1.push(filename.to_string());
        } else {
            allowed.push((pointer.to_string(), vec![filename.to_string()]));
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
    for (pointer, names) in allowed {
        let actual = resolve(graph, &pointer)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("model at {pointer} is not a pinned file"))?;
        if !names.iter().any(|name| name == actual) {
            return Err(format!("model at {pointer} is not a pinned file"));
        }
    }
    if let Some(pointers) = manifest
        .get("mutable_json_pointers")
        .and_then(Value::as_array)
    {
        for pointer in pointers.iter().filter_map(Value::as_str) {
            let value = resolve(graph, pointer)
                .ok_or_else(|| format!("graph is missing pointer {pointer}"))?;
            if is_link(value) {
                return Err(format!("mutable pointer {pointer} names a link"));
            }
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
        return Err("the workflow graph is not an object".to_string());
    };
    for (node_id, node) in nodes {
        let Some(class_type) = node.get("class_type").and_then(Value::as_str) else {
            return Err(format!("node {node_id} has no class"));
        };
        if !required.contains(class_type) {
            return Err(format!("node {node_id} class is not pinned"));
        }
        let Some(inputs) = node.get("inputs").and_then(Value::as_object) else {
            return Err(format!("node {node_id} has no inputs"));
        };
        for value in inputs.values() {
            if is_link(value) {
                let target = value[0].as_str().unwrap_or("");
                if !nodes.contains_key(target) {
                    return Err(format!("node {node_id} links to a missing node"));
                }
            }
        }
    }
    Ok(())
}

/// Clone one node's input object, or fail when the pinned node is absent.
pub fn node_inputs<'a>(
    graph: &'a mut Value,
    node_id: &str,
) -> Result<&'a mut Map<String, Value>, String> {
    graph
        .get_mut(node_id)
        .and_then(|node| node.get_mut("inputs"))
        .and_then(Value::as_object_mut)
        .ok_or_else(|| format!("the pinned graph lacks node {node_id}"))
}

pub fn remove_nodes(graph: &mut Value, node_ids: &[&str]) {
    if let Some(nodes) = graph.as_object_mut() {
        for node_id in node_ids {
            nodes.remove(*node_id);
        }
    }
}

pub fn set_link(
    graph: &mut Value,
    node_id: &str,
    input: &str,
    from: &str,
    slot: i64,
) -> Result<(), String> {
    let inputs = node_inputs(graph, node_id)?;
    inputs.insert(input.to_string(), link(from, slot));
    Ok(())
}

/// Verify the edited graph: every class is pinned, every link resolves and no
/// placeholder survives. Fixed assertions and model pins were checked on the
/// source graph before any node was removed, as the reference compile does.
pub fn check_edited(graph: &Value, manifest: &Value) -> Result<(), String> {
    let required: std::collections::HashSet<&str> = manifest
        .get("required_classes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let Some(nodes) = graph.as_object() else {
        return Err("the workflow graph is not an object".to_string());
    };
    for (node_id, node) in nodes {
        let Some(class_type) = node.get("class_type").and_then(Value::as_str) else {
            return Err(format!("node {node_id} has no class"));
        };
        if !required.contains(class_type) {
            return Err(format!("node {node_id} class is not pinned"));
        }
        let Some(inputs) = node.get("inputs").and_then(Value::as_object) else {
            return Err(format!("node {node_id} has no inputs"));
        };
        for value in inputs.values() {
            if is_link(value) {
                let target = value[0].as_str().unwrap_or("");
                if !nodes.contains_key(target) {
                    return Err(format!("node {node_id} input points at a removed node"));
                }
            }
            if let Some(text) = value.as_str() {
                if text.starts_with("__") {
                    return Err(format!("node {node_id} still carries a placeholder"));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_are_two_value_rows() {
        assert!(is_link(&link("40", 0)));
        assert!(!is_link(&serde_json::json!(["40"])));
        assert!(!is_link(&serde_json::json!([40, 0])));
    }
}
