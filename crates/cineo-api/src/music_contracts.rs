#![allow(dead_code)]
//! The neutral music artifacts: canonical JSON, Interpretation body validators
//! and the content-addressed IDs (`core/dashboard/music_core/contracts.py`).
//!
//! Only the deterministic parts are ported here: the DSP analyzer stays
//! external, so evidence enters through the strict v6 importer and every
//! persisted artifact is validated and hashed exactly like Python.

use std::collections::HashSet;

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

const MAX_STRING_BYTES: usize = 1024 * 1024;
const TIME_TOLERANCE: f64 = 0.000001;
const INTERPRETATION_BYTES: usize = 4 * 1024 * 1024;
const MAX_LIST: usize = 2_000_000;
const UNIT_FACTORS: [(&str, f64); 5] = [
    ("whole", 4.0),
    ("half", 2.0),
    ("quarter", 1.0),
    ("eighth", 0.5),
    ("dotted_quarter", 1.5),
];

#[derive(Debug, Clone)]
pub struct ContractError(pub String);

impl std::fmt::Display for ContractError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for ContractError {}

fn fail(path: &str, message: &str) -> ContractError {
    ContractError(format!("{path}: {message}"))
}

/// CPython's `repr(float)` thresholds, with the shortest round-trip digits
/// Rust already prints; only the fixed/exponent boundary and exponent padding
/// differ, so normalize those.
pub fn python_float(value: f64) -> String {
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0.0".to_string()
        } else {
            "0.0".to_string()
        };
    }
    let debug = format!("{value:?}");
    if let Some(index) = debug.find(['e', 'E']) {
        let mantissa = &debug[..index];
        let exponent: i32 = debug[index + 1..].parse().unwrap_or(0);
        let absolute = value.abs();
        if (1e-4..1e16).contains(&absolute) {
            let mut fixed = format!("{value}");
            if !fixed.contains('.') {
                fixed.push_str(".0");
            }
            return fixed;
        }
        let sign = if exponent >= 0 { '+' } else { '-' };
        return format!("{mantissa}e{sign}{:02}", exponent.abs());
    }
    if debug.contains('.') {
        debug
    } else {
        format!("{debug}.0")
    }
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(number) => {
            if let Some(integer) = number.as_i64() {
                out.push_str(&integer.to_string());
            } else if let Some(integer) = number.as_u64() {
                out.push_str(&integer.to_string());
            } else if let Some(float) = number.as_f64() {
                out.push_str(&python_float(float));
            } else {
                out.push_str("null");
            }
        }
        Value::String(text) => {
            out.push_str(&serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_string()));
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        Value::Object(object) => {
            let mut keys: Vec<&String> = object.keys().collect();
            keys.sort();
            out.push('{');
            for (index, key) in keys.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key).unwrap_or_else(|_| "\"\"".to_string()));
                out.push(':');
                write_canonical(&object[*key], out);
            }
            out.push('}');
        }
    }
}

pub fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    write_canonical(value, &mut out);
    out
}

pub fn sha256_hex(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

pub fn artifact_id(value: &Value, field: &str) -> String {
    let mut body = value.as_object().cloned().unwrap_or_else(Map::new);
    body.remove(field);
    sha256_hex(&canonical_json(&Value::Object(body)))
}

pub fn compute_evidence_id(value: &Value) -> String {
    artifact_id(value, "evidence_id")
}

pub fn compute_waveform_id(value: &Value) -> String {
    artifact_id(value, "waveform_id")
}

pub fn compute_map_id(value: &Value) -> String {
    artifact_id(value, "map_id")
}

fn object<'a>(
    value: &'a Value,
    path: &str,
    keys: &[&str],
) -> Result<&'a Map<String, Value>, ContractError> {
    let Some(object) = value.as_object() else {
        return Err(fail(path, "expected an object"));
    };
    if let Some(extra) = object.keys().find(|key| !keys.contains(&key.as_str())) {
        return Err(fail(path, &format!("unknown key: {extra}")));
    }
    if let Some(missing) = keys.iter().find(|key| !object.contains_key(**key)) {
        return Err(fail(path, &format!("missing key: {missing}")));
    }
    Ok(object)
}

fn optional_object<'a>(
    value: &'a Value,
    path: &str,
    keys: &[&str],
) -> Result<Option<&'a Map<String, Value>>, ContractError> {
    if value.is_null() {
        return Ok(None);
    }
    object(value, path, keys).map(Some)
}

fn string_value(value: &Value, path: &str, max_bytes: usize) -> Result<String, ContractError> {
    let Some(text) = value.as_str() else {
        return Err(fail(path, "expected a string"));
    };
    if text.len() > max_bytes {
        return Err(fail(
            path,
            &format!("UTF-8 length exceeds {max_bytes} bytes"),
        ));
    }
    Ok(text.to_string())
}

fn num(
    value: &Value,
    path: &str,
    minimum: Option<f64>,
    maximum: Option<f64>,
) -> Result<f64, ContractError> {
    let Some(number) = value.as_f64() else {
        return Err(fail(path, "expected a JSON number"));
    };
    if !number.is_finite() {
        return Err(fail(path, "must be finite"));
    }
    if let Some(minimum) = minimum {
        if number < minimum {
            return Err(fail(path, &format!("must be >= {minimum}")));
        }
    }
    if let Some(maximum) = maximum {
        if number > maximum {
            return Err(fail(path, &format!("must be <= {maximum}")));
        }
    }
    Ok(number)
}

fn integer(
    value: &Value,
    path: &str,
    minimum: Option<i64>,
    maximum: Option<i64>,
) -> Result<i64, ContractError> {
    let Some(number) = value.as_i64() else {
        return Err(fail(path, "expected an integer"));
    };
    if let Some(minimum) = minimum {
        if number < minimum {
            return Err(fail(path, &format!("must be >= {minimum}")));
        }
    }
    if let Some(maximum) = maximum {
        if number > maximum {
            return Err(fail(path, &format!("must be <= {maximum}")));
        }
    }
    Ok(number)
}

fn boolean(value: &Value, path: &str) -> Result<bool, ContractError> {
    value
        .as_bool()
        .ok_or_else(|| fail(path, "expected a JSON boolean"))
}

fn enum_value<'a>(
    value: &'a Value,
    path: &str,
    allowed: &[&'a str],
) -> Result<&'a str, ContractError> {
    let Some(text) = value.as_str() else {
        return Err(fail(path, "expected a string"));
    };
    if !allowed.contains(&text) {
        return Err(fail(
            path,
            &format!("must be one of {}", allowed.join(", ")),
        ));
    }
    Ok(text)
}

fn array<'a>(value: &'a Value, path: &str, maximum: usize) -> Result<&'a [Value], ContractError> {
    let Some(items) = value.as_array() else {
        return Err(fail(path, "expected an array"));
    };
    if items.len() > maximum {
        return Err(fail(path, &format!("array length exceeds {maximum}")));
    }
    Ok(items)
}

fn valid_id(value: &Value, path: &str, prefix: Option<&str>) -> Result<String, ContractError> {
    let text = string_value(value, path, 96)?;
    let Some(first) = text.chars().next() else {
        return Err(fail(path, "has an invalid stable ID"));
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return Err(fail(path, "has an invalid stable ID"));
    }
    if !text.chars().all(|character| {
        character.is_ascii_lowercase() || character.is_ascii_digit() || "._-".contains(character)
    }) {
        return Err(fail(path, "has an invalid stable ID"));
    }
    if text.len() > 96 {
        return Err(fail(path, "has an invalid stable ID"));
    }
    if let Some(prefix) = prefix {
        if !text.starts_with(prefix) {
            return Err(fail(path, &format!("must start with {prefix:?}")));
        }
    }
    Ok(text)
}

pub fn valid_sha(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn sha(value: &Value, path: &str) -> Result<String, ContractError> {
    let text = string_value(value, path, 64)?;
    if !valid_sha(&text) {
        return Err(fail(
            path,
            "must be exactly 64 lowercase hexadecimal characters",
        ));
    }
    Ok(text)
}

fn time(value: &Value, path: &str, duration: Option<f64>) -> Result<f64, ContractError> {
    let number = num(value, path, None, None)?;
    if number < -TIME_TOLERANCE {
        return Err(fail(path, "is before the track start"));
    }
    if let Some(duration) = duration {
        if number > duration + TIME_TOLERANCE {
            return Err(fail(path, "is outside the track duration"));
        }
    }
    Ok(number)
}

fn time_range(
    start: &Value,
    end: &Value,
    path: &str,
    duration: Option<f64>,
) -> Result<(f64, f64), ContractError> {
    let start = time(start, &format!("{path}.start_seconds"), duration)?;
    let end = time(end, &format!("{path}.end_seconds"), duration)?;
    if start > end + TIME_TOLERANCE {
        return Err(fail(path, "start_seconds must be <= end_seconds"));
    }
    Ok((start, end))
}

fn validate_timestamp(value: &Value, path: &str) -> Result<String, ContractError> {
    let text = string_value(value, path, 20)?;
    if text.len() != 20
        || text.as_bytes().get(4) != Some(&b'-')
        || text.as_bytes().get(7) != Some(&b'-')
        || text.as_bytes().get(10) != Some(&b'T')
        || text.as_bytes().get(13) != Some(&b':')
        || text.as_bytes().get(16) != Some(&b':')
        || text.as_bytes().get(19) != Some(&b'Z')
        || chrono::NaiveDateTime::parse_from_str(&text, "%Y-%m-%dT%H:%M:%SZ").is_err()
    {
        return Err(fail(path, "must use UTC YYYY-MM-DDTHH:MM:SSZ"));
    }
    Ok(text)
}

fn validate_scope(value: &Value, path: &str) -> Result<Value, ContractError> {
    let Some(object) = value.as_object() else {
        return Err(fail(path, "expected scope object"));
    };
    match object.get("kind").and_then(Value::as_str) {
        Some("scratch") if object.len() == 1 => Ok(Value::Object(Map::from_iter([(
            "kind".to_string(),
            Value::String("scratch".to_string()),
        )]))),
        Some("project") if object.len() == 2 => {
            let project_id = string_value(
                object.get("project_id").unwrap_or(&Value::Null),
                &format!("{path}.project_id"),
                36,
            )?;
            if project_id.len() != 36
                || !project_id.starts_with("prj_")
                || !project_id[4..]
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            {
                return Err(fail(
                    &format!("{path}.project_id"),
                    "must match prj_<32 lowercase hex>",
                ));
            }
            let mut out = Map::new();
            out.insert("kind".to_string(), Value::String("project".to_string()));
            out.insert("project_id".to_string(), Value::String(project_id));
            Ok(Value::Object(out))
        }
        _ => Err(fail(&format!("{path}.kind"), "must be project or scratch")),
    }
}

fn number_value(value: f64) -> Value {
    if let Some(number) = serde_json::Number::from_f64(value) {
        Value::Number(number)
    } else {
        Value::Null
    }
}

fn validate_tempo_body(value: &Value, path: &str) -> Result<Value, ContractError> {
    let item = object(
        value,
        path,
        &[
            "mode",
            "selected_candidate_id",
            "bpm",
            "beat_unit",
            "grid_source",
            "confirmed_by_artist",
        ],
    )?;
    let mode_text = enum_value_str(
        &item["mode"],
        &format!("{path}.mode"),
        &["inherit", "fixed", "variable", "no_pulse"],
    )?;
    let selected = if item["selected_candidate_id"].is_null() {
        None
    } else {
        Some(valid_id(
            &item["selected_candidate_id"],
            &format!("{path}.selected_candidate_id"),
            Some("tempo."),
        )?)
    };
    let bpm = if item["bpm"].is_null() {
        None
    } else {
        Some(num(
            &item["bpm"],
            &format!("{path}.bpm"),
            Some(20.0),
            Some(400.0),
        )?)
    };
    if mode_text == "fixed" {
        if bpm.is_none() || selected.is_some() {
            return Err(fail(
                path,
                "fixed tempo requires bpm and no selected candidate",
            ));
        }
    } else if bpm.is_some() {
        return Err(fail(
            &format!("{path}.bpm"),
            &format!("must be null for mode {mode_text}"),
        ));
    }
    if mode_text == "no_pulse" && selected.is_some() {
        return Err(fail(
            &format!("{path}.selected_candidate_id"),
            "must be null for no_pulse",
        ));
    }
    let grid_source = enum_value_str(
        &item["grid_source"],
        &format!("{path}.grid_source"),
        &["inherit", "detected_beats", "regular_grid"],
    )?;
    if mode_text == "no_pulse" && grid_source != "inherit" {
        return Err(fail(
            &format!("{path}.grid_source"),
            "no_pulse requires inherit",
        ));
    }
    let beat_unit = enum_value_str(
        &item["beat_unit"],
        &format!("{path}.beat_unit"),
        &["whole", "half", "quarter", "eighth", "dotted_quarter"],
    )?;
    let confirmed = boolean(
        &item["confirmed_by_artist"],
        &format!("{path}.confirmed_by_artist"),
    )?;
    let mut out = Map::new();
    out.insert("mode".to_string(), Value::String(mode_text.to_string()));
    out.insert(
        "selected_candidate_id".to_string(),
        selected.map(Value::String).unwrap_or(Value::Null),
    );
    out.insert(
        "bpm".to_string(),
        bpm.map(number_value).unwrap_or(Value::Null),
    );
    out.insert(
        "beat_unit".to_string(),
        Value::String(beat_unit.to_string()),
    );
    out.insert(
        "grid_source".to_string(),
        Value::String(grid_source.to_string()),
    );
    out.insert("confirmed_by_artist".to_string(), Value::Bool(confirmed));
    Ok(Value::Object(out))
}

fn enum_value_str<'a>(
    value: &'a Value,
    path: &str,
    allowed: &[&'a str],
) -> Result<&'a str, ContractError> {
    let Some(text) = value.as_str() else {
        return Err(fail(path, "expected a string"));
    };
    if !allowed.contains(&text) {
        return Err(fail(
            path,
            &format!("must be one of {}", allowed.join(", ")),
        ));
    }
    Ok(text)
}

fn validate_meter_body(
    value: &Value,
    path: &str,
    duration: Option<f64>,
) -> Result<Value, ContractError> {
    let item = object(
        value,
        path,
        &[
            "mode",
            "numerator",
            "denominator",
            "regions",
            "confirmed_by_artist",
        ],
    )?;
    let mode = enum_value_str(
        &item["mode"],
        &format!("{path}.mode"),
        &["inherit", "fixed", "mixed", "none"],
    )?;
    let numerator = if item["numerator"].is_null() {
        None
    } else {
        Some(integer(
            &item["numerator"],
            &format!("{path}.numerator"),
            Some(1),
            Some(32),
        )?)
    };
    let denominator = if item["denominator"].is_null() {
        None
    } else {
        let value = integer(
            &item["denominator"],
            &format!("{path}.denominator"),
            Some(1),
            Some(16),
        )?;
        if ![1, 2, 4, 8, 16].contains(&value) {
            return Err(fail(
                &format!("{path}.denominator"),
                "must be one of 1, 2, 4, 8, 16",
            ));
        }
        Some(value)
    };
    let regions = array(&item["regions"], &format!("{path}.regions"), 256)?;
    if mode == "fixed" {
        if numerator.is_none() || denominator.is_none() || !regions.is_empty() {
            return Err(fail(
                path,
                "fixed meter requires numerator, denominator, and no regions",
            ));
        }
    } else if mode == "inherit" || mode == "none" {
        if numerator.is_some() || denominator.is_some() || !regions.is_empty() {
            return Err(fail(
                path,
                &format!("{mode} meter requires null numerator/denominator and empty regions"),
            ));
        }
    } else if numerator.is_some() || denominator.is_some() || regions.is_empty() {
        return Err(fail(
            path,
            "mixed meter requires null top-level signature and regions",
        ));
    }
    let mut output_regions = Vec::new();
    let mut seen = HashSet::new();
    let mut previous_end: Option<f64> = None;
    for (index, region) in regions.iter().enumerate() {
        let where_ = format!("{path}.regions[{index}]");
        let row = object(
            region,
            &where_,
            &[
                "region_id",
                "start_seconds",
                "end_seconds",
                "numerator",
                "denominator",
                "confirmed_by_artist",
            ],
        )?;
        let rid = valid_id(&row["region_id"], &format!("{where_}.region_id"), None)?;
        if !seen.insert(rid.clone()) {
            return Err(fail(&format!("{where_}.region_id"), "must be unique"));
        }
        let (start, end) = time_range(
            &row["start_seconds"],
            &row["end_seconds"],
            &where_,
            duration,
        )?;
        if let Some(previous) = previous_end {
            if start < previous - TIME_TOLERANCE {
                return Err(fail(
                    &format!("{path}.regions"),
                    "regions must be ordered and non-overlapping",
                ));
            }
        }
        previous_end = Some(end);
        let rn = integer(
            &row["numerator"],
            &format!("{where_}.numerator"),
            Some(1),
            Some(32),
        )?;
        let rd = integer(
            &row["denominator"],
            &format!("{where_}.denominator"),
            Some(1),
            Some(16),
        )?;
        if ![1, 2, 4, 8, 16].contains(&rd) {
            return Err(fail(
                &format!("{where_}.denominator"),
                "must be one of 1, 2, 4, 8, 16",
            ));
        }
        let confirmed = boolean(
            &row["confirmed_by_artist"],
            &format!("{where_}.confirmed_by_artist"),
        )?;
        let mut out = Map::new();
        out.insert("region_id".to_string(), Value::String(rid));
        out.insert("start_seconds".to_string(), number_value(start));
        out.insert("end_seconds".to_string(), number_value(end));
        out.insert("numerator".to_string(), Value::from(rn));
        out.insert("denominator".to_string(), Value::from(rd));
        out.insert("confirmed_by_artist".to_string(), Value::Bool(confirmed));
        output_regions.push(Value::Object(out));
    }
    let mut out = Map::new();
    out.insert("mode".to_string(), Value::String(mode.to_string()));
    out.insert(
        "numerator".to_string(),
        numerator.map(Value::from).unwrap_or(Value::Null),
    );
    out.insert(
        "denominator".to_string(),
        denominator.map(Value::from).unwrap_or(Value::Null),
    );
    out.insert("regions".to_string(), Value::Array(output_regions));
    out.insert(
        "confirmed_by_artist".to_string(),
        Value::Bool(boolean(
            &item["confirmed_by_artist"],
            &format!("{path}.confirmed_by_artist"),
        )?),
    );
    Ok(Value::Object(out))
}

fn validate_downbeat_body(
    value: &Value,
    path: &str,
    duration: Option<f64>,
) -> Result<Value, ContractError> {
    let item = object(
        value,
        path,
        &["mode", "anchor_seconds", "confirmed_by_artist"],
    )?;
    let mode = enum_value_str(
        &item["mode"],
        &format!("{path}.mode"),
        &["inherit", "anchor", "none"],
    )?;
    let anchor = if item["anchor_seconds"].is_null() {
        None
    } else {
        Some(time(
            &item["anchor_seconds"],
            &format!("{path}.anchor_seconds"),
            duration,
        )?)
    };
    if mode == "anchor" && anchor.is_none() {
        return Err(fail(path, "anchor mode requires anchor_seconds"));
    }
    if mode != "anchor" && anchor.is_some() {
        return Err(fail(
            &format!("{path}.anchor_seconds"),
            &format!("must be null for mode {mode}"),
        ));
    }
    let mut out = Map::new();
    out.insert("mode".to_string(), Value::String(mode.to_string()));
    out.insert(
        "anchor_seconds".to_string(),
        anchor.map(number_value).unwrap_or(Value::Null),
    );
    out.insert(
        "confirmed_by_artist".to_string(),
        Value::Bool(boolean(
            &item["confirmed_by_artist"],
            &format!("{path}.confirmed_by_artist"),
        )?),
    );
    Ok(Value::Object(out))
}

fn validate_section_body(
    value: &Value,
    path: &str,
    duration: Option<f64>,
) -> Result<Value, ContractError> {
    let item = object(
        value,
        path,
        &[
            "section_id",
            "start_seconds",
            "end_seconds",
            "label",
            "status",
        ],
    )?;
    let (start, end) = time_range(&item["start_seconds"], &item["end_seconds"], path, duration)?;
    let section_id = valid_id(&item["section_id"], &format!("{path}.section_id"), None)?;
    let label = string_value(&item["label"], &format!("{path}.label"), 256)?;
    let status = enum_value_str(
        &item["status"],
        &format!("{path}.status"),
        &["artist_draft", "artist_confirmed"],
    )?;
    let mut out = Map::new();
    out.insert("section_id".to_string(), Value::String(section_id));
    out.insert("start_seconds".to_string(), number_value(start));
    out.insert("end_seconds".to_string(), number_value(end));
    out.insert("label".to_string(), Value::String(label));
    out.insert("status".to_string(), Value::String(status.to_string()));
    Ok(Value::Object(out))
}

fn validate_lyrics(value: &Value, path: &str) -> Result<Value, ContractError> {
    if value.is_null() {
        return Ok(Value::Null);
    }
    let item = object(
        value,
        path,
        &[
            "original_text",
            "language",
            "source",
            "text_sha256",
            "lines",
            "words",
        ],
    )?;
    let original = string_value(
        &item["original_text"],
        &format!("{path}.original_text"),
        MAX_STRING_BYTES,
    )?;
    let language = if item["language"].is_null() {
        None
    } else {
        let text = string_value(&item["language"], &format!("{path}.language"), 64)?;
        let mut parts = text.split('-');
        let Some(head) = parts.next() else {
            return Err(fail(
                &format!("{path}.language"),
                "is not a bounded BCP-47-style language tag",
            ));
        };
        let head_ok =
            (2..=8).contains(&head.len()) && head.bytes().all(|byte| byte.is_ascii_alphabetic());
        let tail_ok = parts.all(|part| {
            (1..=8).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_alphanumeric())
        });
        if !head_ok || !tail_ok {
            return Err(fail(
                &format!("{path}.language"),
                "is not a bounded BCP-47-style language tag",
            ));
        }
        Some(text)
    };
    let text_hash = sha(&item["text_sha256"], &format!("{path}.text_sha256"))?;
    if text_hash != sha256_hex(&original) {
        return Err(fail(
            &format!("{path}.text_sha256"),
            "does not match original_text UTF-8 bytes",
        ));
    }
    let lines = array(&item["lines"], &format!("{path}.lines"), 0)?;
    let words = array(&item["words"], &format!("{path}.words"), 0)?;
    let source = enum_value_str(
        &item["source"],
        &format!("{path}.source"),
        &["artist", "transcription_draft"],
    )?;
    let mut out = Map::new();
    out.insert("original_text".to_string(), Value::String(original));
    out.insert(
        "language".to_string(),
        language.map(Value::String).unwrap_or(Value::Null),
    );
    out.insert("source".to_string(), Value::String(source.to_string()));
    out.insert("text_sha256".to_string(), Value::String(text_hash));
    out.insert("lines".to_string(), Value::Array(lines.to_vec()));
    out.insert("words".to_string(), Value::Array(words.to_vec()));
    Ok(Value::Object(out))
}

pub fn validate_interpretation_body(
    value: &Value,
    duration: Option<f64>,
) -> Result<Value, ContractError> {
    let top = object(
        value,
        "$",
        &["tempo", "meter", "downbeat", "sections", "lyrics"],
    )?;
    let sections = array(&top["sections"], "$.sections", 256)?;
    let mut output = Vec::new();
    let mut seen = HashSet::new();
    let mut previous_end: Option<f64> = None;
    for (index, section) in sections.iter().enumerate() {
        let normalized = validate_section_body(section, &format!("$.sections[{index}]"), duration)?;
        let id = normalized["section_id"].as_str().unwrap_or("").to_string();
        if !seen.insert(id.clone()) {
            return Err(fail(
                &format!("$.sections[{index}].section_id"),
                "must be unique",
            ));
        }
        let start = normalized["start_seconds"].as_f64().unwrap_or(0.0);
        let end = normalized["end_seconds"].as_f64().unwrap_or(0.0);
        if let Some(previous) = previous_end {
            if start < previous - TIME_TOLERANCE {
                return Err(fail(
                    "$.sections",
                    "sections must be ordered and non-overlapping",
                ));
            }
        }
        previous_end = Some(end);
        output.push(normalized);
    }
    let mut body = Map::new();
    body.insert(
        "tempo".to_string(),
        validate_tempo_body(&top["tempo"], "$.tempo")?,
    );
    body.insert(
        "meter".to_string(),
        validate_meter_body(&top["meter"], "$.meter", duration)?,
    );
    body.insert(
        "downbeat".to_string(),
        validate_downbeat_body(&top["downbeat"], "$.downbeat", duration)?,
    );
    body.insert("sections".to_string(), Value::Array(output));
    body.insert(
        "lyrics".to_string(),
        validate_lyrics(&top["lyrics"], "$.lyrics")?,
    );
    Ok(Value::Object(body))
}

pub fn default_interpretation_body() -> Value {
    serde_json::json!({
        "tempo": {"mode": "inherit", "selected_candidate_id": null, "bpm": null, "beat_unit": "quarter", "grid_source": "inherit", "confirmed_by_artist": false},
        "meter": {"mode": "inherit", "numerator": null, "denominator": null, "regions": [], "confirmed_by_artist": false},
        "downbeat": {"mode": "inherit", "anchor_seconds": null, "confirmed_by_artist": false},
        "sections": [],
        "lyrics": null
    })
}

pub fn build_interpretation(
    track_sha256: &str,
    scope: &Value,
    revision: i64,
    updated_at: &str,
    body: &Value,
) -> Result<Value, ContractError> {
    if !valid_sha(track_sha256) {
        return Err(fail(
            "track_sha256",
            "must be exactly 64 lowercase hexadecimal characters",
        ));
    }
    if revision < 1 {
        return Err(fail("revision", "must be >= 1"));
    }
    if validate_timestamp(&Value::String(updated_at.to_string()), "updated_at").is_err() {
        return Err(fail("updated_at", "must use UTC YYYY-MM-DDTHH:MM:SSZ"));
    }
    let scope = validate_scope(scope, "scope")?;
    let body = validate_interpretation_body(body, None)?;
    let mut out = Map::new();
    out.insert(
        "schema".to_string(),
        Value::String("studio.music-interpretation/1".to_string()),
    );
    out.insert(
        "track_sha256".to_string(),
        Value::String(track_sha256.to_string()),
    );
    out.insert("scope".to_string(), scope);
    out.insert("revision".to_string(), Value::from(revision));
    out.insert(
        "updated_at".to_string(),
        Value::String(updated_at.to_string()),
    );
    for key in ["tempo", "meter", "downbeat", "sections", "lyrics"] {
        out.insert(key.to_string(), body[key].clone());
    }
    let value = Value::Object(out);
    if canonical_json(&value).len() > INTERPRETATION_BYTES {
        return Err(fail("$", "Interpretation artifact exceeds its byte cap"));
    }
    Ok(value)
}

pub fn validate_interpretation(
    value: &Value,
    duration: Option<f64>,
) -> Result<Value, ContractError> {
    let top = object(
        value,
        "$",
        &[
            "schema",
            "track_sha256",
            "scope",
            "revision",
            "updated_at",
            "tempo",
            "meter",
            "downbeat",
            "sections",
            "lyrics",
        ],
    )?;
    if top["schema"].as_str() != Some("studio.music-interpretation/1") {
        return Err(fail("$.schema", "must equal studio.music-interpretation/1"));
    }
    let track = sha(&top["track_sha256"], "$.track_sha256")?;
    let scope = validate_scope(&top["scope"], "$.scope")?;
    let revision = integer(&top["revision"], "$.revision", Some(1), None)?;
    let updated_at = validate_timestamp(&top["updated_at"], "$.updated_at")?;
    let body = validate_interpretation_body(
        &serde_json::json!({
            "tempo": top["tempo"].clone(),
            "meter": top["meter"].clone(),
            "downbeat": top["downbeat"].clone(),
            "sections": top["sections"].clone(),
            "lyrics": top["lyrics"].clone()
        }),
        duration,
    )?;
    let mut out = Map::new();
    out.insert(
        "schema".to_string(),
        Value::String("studio.music-interpretation/1".to_string()),
    );
    out.insert("track_sha256".to_string(), Value::String(track));
    out.insert("scope".to_string(), scope);
    out.insert("revision".to_string(), Value::from(revision));
    out.insert("updated_at".to_string(), Value::String(updated_at));
    for key in ["tempo", "meter", "downbeat", "sections", "lyrics"] {
        out.insert(key.to_string(), body[key].clone());
    }
    let value = Value::Object(out);
    if canonical_json(&value).len() > INTERPRETATION_BYTES {
        return Err(fail("$", "Interpretation artifact exceeds its byte cap"));
    }
    Ok(value)
}

pub fn validate_integral_pulse_count(numerator: i64, denominator: i64, beat_unit: &str) -> bool {
    let factor = UNIT_FACTORS
        .iter()
        .find(|(name, _)| *name == beat_unit)
        .map(|(_, factor)| *factor)
        .unwrap_or(1.0);
    let pulses = (numerator as f64 * 4.0 / denominator as f64) / factor;
    (pulses - pulses.round()).abs() < f64::EPSILON && (1.0..=256.0).contains(&pulses)
}

pub fn validate_interpretation_against_evidence(
    body: &Value,
    evidence: &Value,
    track_sha256: &str,
) -> Result<Value, ContractError> {
    let track = if valid_sha(track_sha256) {
        track_sha256.to_string()
    } else {
        return Err(fail(
            "track_sha256",
            "must be exactly 64 lowercase hexadecimal characters",
        ));
    };
    let evidence = validate_evidence(evidence)?;
    if evidence["track_sha256"].as_str() != Some(track.as_str()) {
        return Err(fail("track_sha256", "does not match Evidence track_sha256"));
    }
    let duration = evidence["analyzer"]["decoded_audio"]["duration_seconds"]
        .as_f64()
        .unwrap_or(0.0);
    let validated = validate_interpretation_body(body, Some(duration))?;
    let tempo = &validated["tempo"];
    if let Some(selected) = tempo["selected_candidate_id"].as_str() {
        let candidates = evidence["families"]["tempo"]["candidates"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if !candidates
            .iter()
            .any(|row| row["candidate_id"].as_str() == Some(selected))
        {
            return Err(fail(
                "$.tempo.selected_candidate_id",
                "is absent from Evidence.families.tempo.candidates",
            ));
        }
    }
    let grid_source = tempo["grid_source"].as_str().unwrap_or("inherit");
    let mode = tempo["mode"].as_str().unwrap_or("inherit");
    if mode == "fixed" && grid_source == "inherit" {
        return Err(fail(
            "$.tempo.grid_source",
            "fixed tempo requires explicit detected_beats or regular_grid",
        ));
    }
    if mode == "variable" && grid_source == "regular_grid" {
        return Err(fail(
            "$.tempo.grid_source",
            "variable tempo cannot request regular_grid",
        ));
    }
    if grid_source == "detected_beats" {
        let beats = &evidence["families"]["beats"];
        if beats["status"].as_str() == Some("unavailable")
            || beats["events"]
                .as_array()
                .is_none_or(|rows| rows.is_empty())
        {
            return Err(fail(
                "$.tempo.grid_source",
                "detected_beats requires a usable Evidence beats sequence",
            ));
        }
    }
    if grid_source == "regular_grid" {
        let bpm = effective_validation_bpm(&validated, &evidence);
        if bpm.is_none() {
            return Err(fail(
                "$.tempo.grid_source",
                "regular_grid requires effective fixed BPM",
            ));
        }
        let downbeat = &validated["downbeat"];
        let has_anchor = match downbeat["mode"].as_str() {
            Some("anchor") => true,
            Some("inherit") => {
                let family = &evidence["families"]["downbeats"];
                family["status"].as_str() != Some("unavailable")
                    && family["events"]
                        .as_array()
                        .is_some_and(|rows| !rows.is_empty())
            }
            _ => false,
        };
        if !has_anchor {
            return Err(fail(
                "$.downbeat",
                "regular_grid requires a valid Bar-1 anchor",
            ));
        }
        if validated["meter"]["mode"].as_str() == Some("mixed") {
            let anchor = effective_validation_anchor(&validated, &evidence)
                .ok_or_else(|| fail("$.downbeat", "mixed meter requires a global Bar-1 anchor"))?;
            let bpm = bpm.unwrap_or(0.0);
            for (index, region) in validated["meter"]["regions"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                let start = region["start_seconds"].as_f64().unwrap_or(0.0);
                if !regular_grid_match(anchor, start, bpm) {
                    return Err(fail(
                        &format!("$.meter.regions[{index}].start_seconds"),
                        "must lie on the global regular grid",
                    ));
                }
            }
        }
    }
    let mut effective_detected = mode != "no_pulse" && grid_source == "detected_beats";
    if mode != "no_pulse" && grid_source == "inherit" {
        let beats = &evidence["families"]["beats"];
        if beats["status"].as_str() != Some("unavailable")
            && beats["events"]
                .as_array()
                .is_some_and(|rows| !rows.is_empty())
        {
            effective_detected = true;
        }
    }
    if effective_detected {
        let beats = evidence["families"]["beats"]["events"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let anchor = effective_validation_anchor(&validated, &evidence);
        let meter_mode = validated["meter"]["mode"].as_str().unwrap_or("inherit");
        if (meter_mode == "fixed" || meter_mode == "mixed") && anchor.is_none() {
            return Err(fail("$.downbeat", "meter requires a valid Bar-1 anchor"));
        }
        if let Some(anchor) = anchor {
            if !unique_timing_match(&beats, anchor) {
                return Err(fail(
                    "$.downbeat.anchor_seconds",
                    "must match exactly one effective detected beat",
                ));
            }
        }
        if meter_mode == "mixed" {
            for (index, region) in validated["meter"]["regions"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                let start = region["start_seconds"].as_f64().unwrap_or(0.0);
                if !unique_timing_match(&beats, start) {
                    return Err(fail(
                        &format!("$.meter.regions[{index}].start_seconds"),
                        "must match exactly one effective detected beat",
                    ));
                }
            }
        }
    }
    let meter = &validated["meter"];
    let beat_unit = tempo["beat_unit"].as_str().unwrap_or("quarter");
    if mode != "no_pulse" && meter["mode"].as_str() == Some("fixed") {
        let numerator = meter["numerator"].as_i64().unwrap_or(0);
        let denominator = meter["denominator"].as_i64().unwrap_or(0);
        if !validate_integral_pulse_count(numerator, denominator, beat_unit) {
            return Err(fail(
                "$.meter",
                "meter signature does not produce an integral pulse count",
            ));
        }
    } else if mode != "no_pulse" && meter["mode"].as_str() == Some("mixed") {
        for (index, region) in meter["regions"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let numerator = region["numerator"].as_i64().unwrap_or(0);
            let denominator = region["denominator"].as_i64().unwrap_or(0);
            if !validate_integral_pulse_count(numerator, denominator, beat_unit) {
                return Err(fail(
                    &format!("$.meter.regions[{index}]"),
                    "meter signature does not produce an integral pulse count",
                ));
            }
        }
    }
    Ok(validated)
}

fn effective_validation_bpm(body: &Value, evidence: &Value) -> Option<f64> {
    let tempo = &body["tempo"];
    if tempo["mode"].as_str() == Some("fixed") {
        return tempo["bpm"].as_f64();
    }
    let candidates = evidence["families"]["tempo"]["candidates"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if let Some(selected) = tempo["selected_candidate_id"].as_str() {
        return candidates
            .iter()
            .find(|row| row["candidate_id"].as_str() == Some(selected))
            .and_then(|row| row["bpm"].as_f64());
    }
    let catalog = &evidence["families"]["catalog_facts"];
    if catalog["match"].as_str() == Some("sha256")
        && catalog["citations"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty())
    {
        let catalog_tempo = &catalog["tempo"];
        if catalog_tempo.is_object() {
            match catalog_tempo["status"].as_str() {
                Some("fixed") => {
                    if let Some(bpm) = catalog_tempo["bpm"].as_f64() {
                        if (20.0..=400.0).contains(&bpm) {
                            return Some(bpm);
                        }
                    }
                    return None;
                }
                Some("ambiguous" | "variable" | "none") => return None,
                _ => {}
            }
        }
    }
    if evidence["families"]["tempo"]["status"].as_str() == Some("ambiguous")
        || candidates.is_empty()
    {
        return None;
    }
    let selected_for_grid: Vec<&Value> = candidates
        .iter()
        .filter(|row| row["selected_for_grid"].as_bool().unwrap_or(false))
        .collect();
    let pool = if selected_for_grid.is_empty() {
        candidates.iter().collect::<Vec<_>>()
    } else {
        selected_for_grid
    };
    pool.into_iter()
        .min_by(|left, right| {
            let confidence = |row: &Value| row["confidence"].as_f64().unwrap_or(-1.0);
            confidence(right)
                .partial_cmp(&confidence(left))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    left["candidate_id"]
                        .as_str()
                        .unwrap_or("")
                        .cmp(right["candidate_id"].as_str().unwrap_or(""))
                })
        })
        .and_then(|row| row["bpm"].as_f64())
}

fn effective_validation_anchor(body: &Value, evidence: &Value) -> Option<f64> {
    match body["downbeat"]["mode"].as_str() {
        Some("anchor") => body["downbeat"]["anchor_seconds"].as_f64(),
        Some("inherit") => {
            let family = &evidence["families"]["downbeats"];
            family["events"]
                .as_array()
                .and_then(|rows| rows.first())
                .and_then(|row| row["time_seconds"].as_f64())
        }
        _ => None,
    }
}

fn unique_timing_match(events: &[Value], phase: f64) -> bool {
    events
        .iter()
        .filter(|event| {
            event["time_seconds"]
                .as_f64()
                .is_some_and(|time| (time - phase).abs() <= TIME_TOLERANCE)
        })
        .count()
        == 1
}

fn regular_grid_match(phase: f64, target: f64, bpm: f64) -> bool {
    if bpm <= 0.0 {
        return false;
    }
    let interval = 60.0 / bpm;
    let ordinal = ((target - phase) / interval).round();
    let emitted = ((phase + ordinal * interval) * 1e9).round() / 1e9;
    (emitted - target).abs() <= TIME_TOLERANCE
}

// Evidence validators are filled by the evidence slice; these placeholders
// keep the contract module compiling while only interpretation is wired.
pub fn validate_evidence(value: &Value) -> Result<Value, ContractError> {
    let Some(object) = value.as_object() else {
        return Err(fail("$", "expected an object"));
    };
    if object.get("schema").and_then(Value::as_str) != Some("studio.music-evidence/1") {
        return Err(fail("$.schema", "must equal studio.music-evidence/1"));
    }
    let track = object
        .get("track_sha256")
        .and_then(Value::as_str)
        .ok_or_else(|| fail("$.track_sha256", "expected a string"))?;
    if !valid_sha(track) {
        return Err(fail(
            "$.track_sha256",
            "must be exactly 64 lowercase hexadecimal characters",
        ));
    }
    let evidence_id = object
        .get("evidence_id")
        .and_then(Value::as_str)
        .ok_or_else(|| fail("$.evidence_id", "expected a string"))?;
    if evidence_id != compute_evidence_id(value) {
        return Err(fail(
            "$.evidence_id",
            "does not match complete artifact content",
        ));
    }
    for key in [
        "schema",
        "track_sha256",
        "evidence_id",
        "importer",
        "analyzer",
        "waveform",
        "families",
        "migration",
    ] {
        object
            .get(key)
            .ok_or_else(|| fail("$", &format!("missing key(s): {key}")))?;
    }
    let families = object
        .get("families")
        .and_then(Value::as_object)
        .ok_or_else(|| fail("$.families", "expected an object"))?;
    for key in [
        "tempo",
        "beats",
        "meter",
        "downbeats",
        "sections",
        "accents",
        "energy",
        "tonality",
        "brightness",
        "catalog_facts",
        "lyrics_alignment_candidates",
    ] {
        families
            .get(key)
            .ok_or_else(|| fail("$.families", &format!("missing key(s): {key}")))?;
    }
    let analyzer = object
        .get("analyzer")
        .and_then(Value::as_object)
        .ok_or_else(|| fail("$.analyzer", "expected an object"))?;
    let decoded = analyzer
        .get("decoded_audio")
        .and_then(Value::as_object)
        .ok_or_else(|| fail("$.analyzer.decoded_audio", "expected an object"))?;
    if decoded
        .get("duration_seconds")
        .and_then(Value::as_f64)
        .is_none_or(|value| value <= 0.0)
    {
        return Err(fail(
            "$.analyzer.decoded_audio.duration_seconds",
            "must be > 0",
        ));
    }
    Ok(value.clone())
}

pub fn validate_waveform(value: &Value) -> Result<Value, ContractError> {
    let Some(object) = value.as_object() else {
        return Err(fail("$", "expected an object"));
    };
    if object.get("schema").and_then(Value::as_str) != Some("studio.music-waveform/1") {
        return Err(fail("$.schema", "must equal studio.music-waveform/1"));
    }
    let bucket_count = object
        .get("bucket_count")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if bucket_count < 1 {
        return Err(fail("$.bucket_count", "must be >= 1"));
    }
    let buckets = object
        .get("buckets")
        .and_then(Value::as_array)
        .ok_or_else(|| fail("$.buckets", "expected an array"))?;
    if buckets.len() as i64 != bucket_count {
        return Err(fail("$.buckets", "length must equal bucket_count"));
    }
    let waveform_id = object
        .get("waveform_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    if waveform_id != compute_waveform_id(value) {
        return Err(fail(
            "$.waveform_id",
            "does not match complete artifact content",
        ));
    }
    Ok(value.clone())
}
