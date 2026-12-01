#![allow(clippy::result_large_err)]

//! Generic ComfyUI workflow manifest compiler.
//!
//! Cineo has 35 workflow manifests but only two shapes:
//! - legacy manifests with `fixed_assertions`, `models`, `mutable_json_pointers`;
//! - slot manifests with `slots`, `outputs`, `references`.
//!
//! The compiler applies only declared pointers. It never walks or rewrites the
//! graph on its own.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

#[derive(Debug, thiserror::Error)]
pub enum CompileError {
    #[error("workflow file {path} could not be read: {source}")]
    Read {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("workflow file {path} is not valid JSON: {source}")]
    Json {
        path: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("workflow API hash mismatch for {0}")]
    ApiHash(String),
    #[error("manifest assertion failed at {pointer}: expected {expected}, found {actual}")]
    Assertion {
        pointer: String,
        expected: Value,
        actual: Value,
    },
    #[error("unknown control {0}")]
    UnknownControl(String),
    #[error("control {control} has the wrong type")]
    ControlType { control: String },
    #[error("control {control} is outside its declared range")]
    ControlRange { control: String },
    #[error("JSON pointer {0} does not exist")]
    MissingPointer(String),
    #[error("JSON pointer {0} is invalid")]
    InvalidPointer(String),
    #[error("output node {0} is missing")]
    MissingOutput(String),
}

#[derive(Debug, Clone)]
pub struct Workflow {
    pub id: String,
    pub family: Option<String>,
    pub operation: Option<String>,
    pub manifest: Value,
    pub graph: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Compiled {
    pub id: String,
    pub graph: Value,
    pub output_node: String,
    pub output_key: String,
}

pub fn load_workflow(directory: &Path) -> Result<Workflow, CompileError> {
    let manifest_path = directory.join("manifest.json");
    let api_path = directory.join("workflow-api.json");
    let manifest: Value = read_json(&manifest_path)?;
    let graph: Value = read_json(&api_path)?;
    if let Some(expected) = manifest
        .get("workflow")
        .and_then(|value| value.get("api_sha256"))
        .and_then(Value::as_str)
    {
        let digest = hex::encode(Sha256::digest(std::fs::read(&api_path).map_err(
            |source| CompileError::Read {
                path: api_path.display().to_string(),
                source,
            },
        )?));
        if digest != expected {
            return Err(CompileError::ApiHash(api_path.display().to_string()));
        }
    }
    Ok(Workflow {
        id: manifest
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string(),
        family: manifest
            .get("family")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        operation: manifest
            .get("operation")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        manifest,
        graph,
    })
}

impl Workflow {
    /// Compile a graph with only the declared controls. Unknown controls are
    /// refused instead of being silently ignored.
    pub fn compile(&self, values: &Map<String, Value>) -> Result<Compiled, CompileError> {
        let mut graph = self.graph.clone();
        apply_fixed_assertions(&mut graph, &self.manifest)?;
        apply_models(&mut graph, &self.manifest)?;
        apply_legacy_pointers(&mut graph, &self.manifest, values)?;
        apply_slots(&mut graph, &self.manifest, values)?;
        apply_parameters(&mut graph, &self.manifest, values)?;
        let (node, key) = output_of(&self.manifest, &graph)?;
        Ok(Compiled {
            id: self.id.clone(),
            graph,
            output_node: node,
            output_key: key,
        })
    }
}

pub fn apply_fixed_assertions(graph: &mut Value, manifest: &Value) -> Result<(), CompileError> {
    let Some(assertions) = manifest.get("fixed_assertions").and_then(Value::as_object) else {
        return Ok(());
    };
    for (pointer, expected) in assertions {
        let actual = pointer_get(graph, pointer)?;
        if !json_equal(actual, expected) {
            return Err(CompileError::Assertion {
                pointer: pointer.clone(),
                expected: expected.clone(),
                actual: actual.clone(),
            });
        }
    }
    Ok(())
}

fn apply_models(graph: &mut Value, manifest: &Value) -> Result<(), CompileError> {
    let Some(models) = manifest.get("models").and_then(Value::as_object) else {
        return Ok(());
    };
    for model in models.values() {
        let Some(pointer) = model.get("pointer").and_then(Value::as_str) else {
            continue;
        };
        let Some(filename) = model.get("filename").and_then(Value::as_str) else {
            continue;
        };
        pointer_set(graph, pointer, Value::String(filename.to_string()))?;
    }
    Ok(())
}

fn apply_legacy_pointers(
    graph: &mut Value,
    manifest: &Value,
    values: &Map<String, Value>,
) -> Result<(), CompileError> {
    let Some(pointers) = manifest
        .get("mutable_json_pointers")
        .and_then(Value::as_object)
    else {
        return Ok(());
    };
    for (name, value) in values {
        let Some(pointer) = pointers.get(name).and_then(Value::as_str) else {
            return Err(CompileError::UnknownControl(name.clone()));
        };
        pointer_set(graph, pointer, value.clone())?;
    }
    Ok(())
}

fn apply_slots(
    graph: &mut Value,
    manifest: &Value,
    values: &Map<String, Value>,
) -> Result<(), CompileError> {
    let Some(slots) = manifest.get("slots").and_then(Value::as_array) else {
        return Ok(());
    };
    for (name, value) in values {
        let Some(slot) = slots
            .iter()
            .find(|slot| slot.get("id").and_then(Value::as_str) == Some(name.as_str()))
        else {
            return Err(CompileError::UnknownControl(name.clone()));
        };
        validate_slot(name, slot, value)?;
        let pointer = slot
            .get("pointer")
            .and_then(Value::as_str)
            .ok_or_else(|| CompileError::InvalidPointer(name.clone()))?;
        pointer_set(graph, pointer, value.clone())?;
    }
    Ok(())
}

fn apply_parameters(
    graph: &mut Value,
    manifest: &Value,
    values: &Map<String, Value>,
) -> Result<(), CompileError> {
    let Some(parameters) = manifest.get("parameters").and_then(Value::as_object) else {
        return Ok(());
    };
    for (name, value) in values {
        let Some(parameter) = parameters.get(name) else {
            return Err(CompileError::UnknownControl(name.clone()));
        };
        let kind = parameter.get("type").and_then(Value::as_str).unwrap_or("");
        match kind {
            "string" => {
                if !value.is_string() {
                    return Err(CompileError::ControlType {
                        control: name.clone(),
                    });
                }
            }
            "number" | "integer" => {
                let number = value.as_f64().ok_or_else(|| CompileError::ControlType {
                    control: name.clone(),
                })?;
                if kind == "integer" && number.fract() != 0.0 {
                    return Err(CompileError::ControlType {
                        control: name.clone(),
                    });
                }
                if parameter.get("integer_only").and_then(Value::as_bool) == Some(true)
                    && number.fract() != 0.0
                {
                    return Err(CompileError::ControlType {
                        control: name.clone(),
                    });
                }
                if parameter
                    .get("minimum")
                    .and_then(Value::as_f64)
                    .is_some_and(|minimum| number < minimum)
                    || parameter
                        .get("maximum")
                        .and_then(Value::as_f64)
                        .is_some_and(|maximum| number > maximum)
                {
                    return Err(CompileError::ControlRange {
                        control: name.clone(),
                    });
                }
            }
            "boolean" if !value.is_boolean() => {
                return Err(CompileError::ControlType {
                    control: name.clone(),
                });
            }
            _ => {}
        }
        if let Some(options) = parameter.get("enum").and_then(Value::as_array) {
            if !options.iter().any(|option| json_equal(option, value)) {
                return Err(CompileError::ControlRange {
                    control: name.clone(),
                });
            }
        }
        let pointer = parameter
            .get("pointer")
            .and_then(Value::as_str)
            .ok_or_else(|| CompileError::InvalidPointer(name.clone()))?;
        pointer_set(graph, pointer, value.clone())?;
    }
    Ok(())
}

fn validate_slot(name: &str, slot: &Value, value: &Value) -> Result<(), CompileError> {
    let Some(schema) = slot.get("schema").and_then(Value::as_array) else {
        return Ok(());
    };
    let Some(kind) = schema.first() else {
        return Ok(());
    };
    let Some(options) = schema.get(1).and_then(Value::as_object) else {
        return Ok(());
    };
    if let Some(choices) = kind.as_array() {
        if !choices.iter().any(|choice| json_equal(choice, value)) {
            return Err(CompileError::ControlRange {
                control: name.to_string(),
            });
        }
        return Ok(());
    }
    match kind.as_str() {
        Some("INT") => {
            if value.is_boolean() || !value.is_i64() && !value.is_u64() {
                return Err(CompileError::ControlType {
                    control: name.to_string(),
                });
            }
            if let (Some(min), Some(actual)) =
                (options.get("min").and_then(Value::as_i64), value.as_i64())
            {
                if actual < min {
                    return Err(CompileError::ControlRange {
                        control: name.to_string(),
                    });
                }
            }
        }
        Some("FLOAT") => {
            if value.is_boolean() || !value.is_number() {
                return Err(CompileError::ControlType {
                    control: name.to_string(),
                });
            }
        }
        Some("STRING") => {
            if !value.is_string() {
                return Err(CompileError::ControlType {
                    control: name.to_string(),
                });
            }
        }
        Some("BOOLEAN") if !value.is_boolean() => {
            return Err(CompileError::ControlType {
                control: name.to_string(),
            });
        }
        _ => {}
    }
    Ok(())
}

fn output_of(manifest: &Value, graph: &Value) -> Result<(String, String), CompileError> {
    if let Some(outputs) = manifest.get("outputs").and_then(Value::as_object) {
        let output = outputs
            .get("image")
            .or_else(|| outputs.values().next())
            .ok_or_else(|| CompileError::MissingOutput("outputs".into()))?;
        let key = if outputs.contains_key("image") {
            "image".to_string()
        } else {
            outputs
                .keys()
                .next()
                .cloned()
                .unwrap_or_else(|| "image".to_string())
        };
        let node = output
            .get("node_id")
            .map(|value| value.to_string().trim_matches('"').to_string())
            .ok_or_else(|| CompileError::MissingOutput(key.clone()))?;
        if graph.get(&node).is_none() {
            return Err(CompileError::MissingOutput(node));
        }
        return Ok((node, key));
    }
    if let Some(output) = manifest.get("output").and_then(Value::as_object) {
        let node = output
            .get("node_id")
            .map(|value| value.to_string().trim_matches('"').to_string())
            .ok_or_else(|| CompileError::MissingOutput("output".into()))?;
        if graph.get(&node).is_none() {
            return Err(CompileError::MissingOutput(node));
        }
        return Ok((node, "image".to_string()));
    }
    Err(CompileError::MissingOutput("manifest".into()))
}

pub fn pointer_get<'a>(value: &'a Value, pointer: &str) -> Result<&'a Value, CompileError> {
    let parts = parse_pointer(pointer)?;
    let mut current = value;
    for part in parts {
        current = match current {
            Value::Object(map) => map
                .get(&part)
                .ok_or_else(|| CompileError::MissingPointer(pointer.to_string()))?,
            Value::Array(items) => {
                let index = part
                    .parse::<usize>()
                    .map_err(|_| CompileError::InvalidPointer(pointer.to_string()))?;
                items
                    .get(index)
                    .ok_or_else(|| CompileError::MissingPointer(pointer.to_string()))?
            }
            _ => return Err(CompileError::MissingPointer(pointer.to_string())),
        };
    }
    Ok(current)
}

pub fn pointer_set(value: &mut Value, pointer: &str, new_value: Value) -> Result<(), CompileError> {
    let parts = parse_pointer(pointer)?;
    if parts.is_empty() {
        *value = new_value;
        return Ok(());
    }
    let mut current = value;
    for (index, part) in parts.iter().enumerate() {
        let last = index + 1 == parts.len();
        if last {
            match current {
                Value::Object(map) => {
                    map.insert(part.clone(), new_value);
                    return Ok(());
                }
                Value::Array(items) => {
                    let at = part
                        .parse::<usize>()
                        .map_err(|_| CompileError::InvalidPointer(pointer.to_string()))?;
                    let slot = items
                        .get_mut(at)
                        .ok_or_else(|| CompileError::MissingPointer(pointer.to_string()))?;
                    *slot = new_value;
                    return Ok(());
                }
                _ => return Err(CompileError::MissingPointer(pointer.to_string())),
            }
        }
        current = match current {
            Value::Object(map) => map
                .get_mut(part)
                .ok_or_else(|| CompileError::MissingPointer(pointer.to_string()))?,
            Value::Array(items) => {
                let at = part
                    .parse::<usize>()
                    .map_err(|_| CompileError::InvalidPointer(pointer.to_string()))?;
                items
                    .get_mut(at)
                    .ok_or_else(|| CompileError::MissingPointer(pointer.to_string()))?
            }
            _ => return Err(CompileError::MissingPointer(pointer.to_string())),
        };
    }
    Ok(())
}

fn parse_pointer(pointer: &str) -> Result<Vec<String>, CompileError> {
    if pointer.is_empty() {
        return Ok(Vec::new());
    }
    if !pointer.starts_with('/') {
        return Err(CompileError::InvalidPointer(pointer.to_string()));
    }
    pointer
        .split('/')
        .skip(1)
        .map(|part| {
            if part.contains('~') && !part.contains("~0") && !part.contains("~1") {
                return Err(CompileError::InvalidPointer(pointer.to_string()));
            }
            Ok(part.replace("~1", "/").replace("~0", "~"))
        })
        .collect()
}

fn json_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        _ => left == right,
    }
}

fn read_json(path: &Path) -> Result<Value, CompileError> {
    let text = std::fs::read_to_string(path).map_err(|source| CompileError::Read {
        path: path.display().to_string(),
        source,
    })?;
    serde_json::from_str(&text).map_err(|source| CompileError::Json {
        path: path.display().to_string(),
        source,
    })
}

pub fn workflow_dir(root: &Path, id: &str) -> PathBuf {
    root.join("core/dashboard/workflows").join(id)
}
