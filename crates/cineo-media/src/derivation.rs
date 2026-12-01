//! Hash-only derivation metadata embedded in trimmed/prepared media,
//! ported from `core/dashboard/routes/generation/lineage_1.py`.

use std::path::Path;
use std::process::Command;

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::probe::{locate, ProbeError};

pub const MAX_CHAIN: usize = 64;
pub const MAX_TIME: f64 = 1_000_000_000.0;
pub const MAX_FRAME: i64 = 9_007_199_254_740_991;
pub const MAX_FPS: f64 = 1_000.0;

fn sha256_file(path: &Path) -> Result<String, ProbeError> {
    let mut file = std::fs::File::open(path)
        .map_err(|_| ProbeError::new("read", "The source file could not be read."))?;
    let mut digest = Sha256::new();
    std::io::copy(&mut file, &mut digest)
        .map_err(|_| ProbeError::new("read", "The source file could not be read."))?;
    Ok(format!("{:x}", digest.finalize()))
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|value| value.is_finite())
}

fn safe_record(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let source = object.get("of")?.as_str()?;
    if source.len() != 64 || !source.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let operation = object.get("op")?.as_str()?;
    if !matches!(operation, "trim" | "prepare" | "remux") {
        return None;
    }
    let params = object.get("params")?.as_object()?;
    let expected: &[&str] = match operation {
        "trim" => &["start", "end", "frame_accurate"],
        "prepare" => &[
            "start",
            "end",
            "in_frame",
            "out_frame",
            "fps",
            "frame_accurate",
        ],
        "remux" => &[],
        _ => return None,
    };
    if params.len() != expected.len() || expected.iter().any(|key| !params.contains_key(*key)) {
        return None;
    }
    if operation == "remux" {
        return Some(json!({"of": source, "op": operation, "params": {}}));
    }
    let start = number(params.get("start")?)?;
    let end = number(params.get("end")?)?;
    let _accurate = params.get("frame_accurate")?.as_bool()?;
    if !(0.0..MAX_TIME).contains(&start) || start >= end || end > MAX_TIME {
        return None;
    }
    if operation == "prepare" {
        let in_frame = params.get("in_frame")?.as_i64()?;
        let out_frame = params.get("out_frame")?.as_i64()?;
        let fps = number(params.get("fps")?)?;
        if !(0..=MAX_FRAME).contains(&in_frame)
            || !(in_frame <= out_frame)
            || out_frame > MAX_FRAME
            || fps <= 0.0
            || fps > MAX_FPS
        {
            return None;
        }
    }
    let mut clean = Map::new();
    clean.insert("of".to_string(), Value::String(source.to_string()));
    clean.insert("op".to_string(), Value::String(operation.to_string()));
    clean.insert("params".to_string(), Value::Object(params.clone()));
    Some(Value::Object(clean))
}

/// Read the Suite recipe from a media file's `comment` metadata tag.
pub fn read_embedded_recipe(path: &Path) -> Option<Value> {
    let output = Command::new(locate("ffprobe"))
        .args([
            "-v",
            "error",
            "-show_entries",
            "format_tags=comment",
            "-of",
            "json",
            &path.to_string_lossy(),
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let payload: Value = serde_json::from_slice(&output.stdout).ok()?;
    let comment = payload
        .get("format")?
        .get("tags")?
        .get("comment")?
        .as_str()?;
    if comment.trim().is_empty() {
        return None;
    }
    let value: Value = serde_json::from_str(comment).ok()?;
    value.is_object().then_some(value)
}

fn portable_alias(value: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(candidate) = value.get(*key) {
            if let Some(text) = candidate.as_str() {
                if !text.is_empty() {
                    return Some(text.to_string());
                }
            }
        }
    }
    None
}

pub fn envelope(source: &Path, operation: &str, params: Value) -> Result<Value, ProbeError> {
    let source_hash = sha256_file(source)?;
    let current = safe_record(&json!({"of": source_hash, "op": operation, "params": params}))
        .ok_or_else(|| ProbeError::new("derivation", "Media derivation parameters are invalid."))?;
    let mut inherited: Vec<Value> = Vec::new();
    let mut root_job_id = None;
    if let Some(recipe) = read_embedded_recipe(source) {
        if recipe.get("schema").and_then(Value::as_str) == Some("studio.derivation/1") {
            if let Some(chain) = recipe.get("derivations") {
                let chain = chain.as_array().ok_or_else(|| {
                    ProbeError::new(
                        "derivation",
                        "Continuation derivation history is invalid or too long.",
                    )
                })?;
                if chain.is_empty() || chain.len() >= MAX_CHAIN {
                    return Err(ProbeError::new(
                        "derivation",
                        "Continuation derivation history is invalid or too long.",
                    ));
                }
                for record in chain {
                    let record = safe_record(record).ok_or_else(|| {
                        ProbeError::new(
                            "derivation",
                            "Continuation derivation history is invalid or too long.",
                        )
                    })?;
                    inherited.push(record);
                }
                let direct = safe_record(&recipe["derivation"]).ok_or_else(|| {
                    ProbeError::new(
                        "derivation",
                        "Continuation derivation history is invalid or too long.",
                    )
                })?;
                if inherited.last() != Some(&direct) {
                    return Err(ProbeError::new(
                        "derivation",
                        "Continuation derivation history is invalid or too long.",
                    ));
                }
            } else {
                let record = safe_record(&recipe["derivation"]).ok_or_else(|| {
                    ProbeError::new(
                        "derivation",
                        "Continuation derivation history is invalid or too long.",
                    )
                })?;
                inherited.push(record);
            }
            root_job_id = portable_alias(&recipe, &["root_job_id", "rootJobId"]);
        } else {
            root_job_id = portable_alias(&recipe, &["job_id", "jobId"]);
        }
    }
    let mut derivations = inherited;
    derivations.push(current.clone());
    let mut envelope = Map::new();
    envelope.insert(
        "schema".to_string(),
        Value::String("studio.derivation/1".to_string()),
    );
    envelope.insert(
        "created_at".to_string(),
        Value::String(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true)),
    );
    envelope.insert("derivation".to_string(), current);
    envelope.insert("derivations".to_string(), Value::Array(derivations));
    envelope.insert("tool".to_string(), json!({"plugin": "film-suite"}));
    if let Some(root_job_id) = root_job_id {
        envelope.insert("root_job_id".to_string(), Value::String(root_job_id));
    }
    Ok(Value::Object(envelope))
}

pub fn response(envelope: &Value, derived: &Path) -> Result<Value, ProbeError> {
    let current = &envelope["derivation"];
    Ok(json!({
        "derivation": current,
        "derivations": envelope["derivations"],
        "root_job_id": envelope.get("root_job_id").cloned().unwrap_or(Value::Null),
        "source_sha256": current["of"],
        "prepared_sha256": sha256_file(derived)?
    }))
}

/// Python's compact `json.dumps(..., ensure_ascii=False, separators=(",", ":"))`.
pub fn comment_json(envelope: &Value) -> String {
    serde_json::to_string(envelope).unwrap_or_default()
}
