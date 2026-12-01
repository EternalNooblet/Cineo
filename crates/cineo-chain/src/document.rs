//! `studio.shot-chain/1`: the document, its stored envelope, ids, errors and
//! `inputs_sha256`, ported from `core/dashboard/chain/document.py`.
//!
//! The public document is exactly the spec shape (`chain_id`, `project_id`,
//! `shot_id`, `label`, `revision`, `updated_at`, `by`, `guide`, `marks`,
//! `step`, `takes`). The stored envelope adds `bindings` (per mark: the frame,
//! guide and still a refined picture was bound against) and `take_inputs`
//! (per take: the inputs it was shot from). Neither is ever answered.

use std::collections::BTreeSet;

use rand::RngCore;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

pub const SCHEMA: &str = "studio.shot-chain/1";
pub const ENVELOPE_SCHEMA: &str = "studio.shot-chain-file/1";
pub const REQUESTS_SCHEMA: &str = "studio.shot-chain-requests/1";
pub const MAX_BYTES: usize = 4 * 1024 * 1024;
pub const REQUESTS_MAX_BYTES: usize = 4 * 1024 * 1024;
pub const KEEP_REVISIONS: usize = 50;
pub const KEEP_REQUESTS: usize = 200;
pub const MAX_MARKS: usize = 64;
pub const MAX_TAKES: usize = 500;
pub const LABEL_MAX: usize = 120;
pub const REASON_MAX: usize = 200;

#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
pub struct ChainError {
    pub code: String,
    pub message: String,
    pub op_index: Option<usize>,
}

impl ChainError {
    pub fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
            op_index: None,
        }
    }

    pub fn at(code: &str, message: &str, op_index: usize) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
            op_index: Some(op_index),
        }
    }

    pub fn fail(code: &str, message: &str) -> Self {
        Self::new(code, message)
    }
}

/// `(retryable, next)` per error code, exactly as the Python table holds it.
pub fn error_hint(code: &str) -> (bool, &'static str) {
    match code {
        "chain_conflict" => (true, "The chain changed since this revision."),
        "request_id_reused" => (
            false,
            "This request_id already applied other ops; a retry repeats the same ops with the same request_id.",
        ),
        "invalid_chain" => (false, "The named field is invalid; nothing was saved."),
        "invalid_op" => (false, "The named argument of the op is invalid; nothing was saved."),
        "chain_unknown" => (
            false,
            "No chain of the project has this chain_id (continuo_chain_list lists them).",
        ),
        "mark_unknown" => (false, "No mark of the chain has this mark_id."),
        "mark_frame_taken" => (false, "One frame holds one mark; another mark is on this frame."),
        "frame_outside_guide" => (false, "Frame outside the guide (0 to its last frame)."),
        "no_guide" => (false, "No guide clip (set_guide sets one)."),
        "guide_unreadable" => (
            false,
            "Guide not a video inside the approved folders that ffprobe can read.",
        ),
        "still_failed" => (true, "The guide frame could not become a picture."),
        "picture_not_kept" => (
            false,
            "Picture not kept (continuo_image_keep keeps it).",
        ),
        "step_unknown" => (
            false,
            "Step unknown (continuo_video_steps lists the steps).",
        ),
        "invalid_step_args" => (false, "The named step argument is invalid."),
        "not_supported" => (false, "The step cannot make this shot; the reasons name why."),
        "take_unknown" => (false, "No take of this chain has this studio_job_id."),
        "submit_failed" => (
            true,
            "Nothing was recorded; the same client_request_id stays valid.",
        ),
        "measure_unavailable" => (
            false,
            "The camera measure cannot run on this machine; the reason says why.",
        ),
        "chain_unavailable" => (true, "The chain could not be read or saved."),
        _ => (false, "The chain was not changed."),
    }
}

pub fn error_body(code: &str, message: &str, op_index: Option<usize>) -> Value {
    let (retryable, next) = error_hint(code);
    let mut body = json!({
        "code": code,
        "message": message,
        "retryable": retryable,
        "next": next
    });
    if let Some(op_index) = op_index {
        body["op_index"] = Value::from(op_index);
    }
    body
}

fn token_hex(bytes: usize) -> String {
    let mut buffer = vec![0_u8; bytes];
    rand::rng().fill_bytes(&mut buffer);
    hex::encode(buffer)
}

pub fn new_chain_id() -> String {
    format!("ch-{}", token_hex(4))
}

pub fn new_mark_id(taken: &BTreeSet<String>) -> String {
    loop {
        let candidate = format!("mk-{}", token_hex(4));
        if !taken.contains(&candidate) {
            return candidate;
        }
    }
}

/// Python-compatible canonical JSON: sorted keys, compact separators, UTF-8.
pub fn canonical(value: &Value) -> Vec<u8> {
    let sorted = sort_keys(value);
    serde_json::to_vec(&sorted).unwrap_or_default()
}

fn sort_keys(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = Map::new();
            for key in keys {
                out.insert(key.clone(), sort_keys(&map[key]));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(sort_keys).collect()),
        other => other.clone(),
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn ops_sha256(ops: &Value) -> String {
    sha256_hex(&canonical(ops))
}

pub fn new_chain(
    chain_id: &str,
    project_id: &str,
    label: &str,
    shot_id: Option<&str>,
    stamp: &str,
    by: &str,
) -> Value {
    json!({
        "schema": SCHEMA,
        "chain_id": chain_id,
        "project_id": project_id,
        "shot_id": shot_id,
        "label": label,
        "revision": 0,
        "updated_at": stamp,
        "by": by,
        "guide": null,
        "marks": [],
        "step": null,
        "takes": []
    })
}

/// A mark's guide frame on the shot clock: offset, then guide fps -> shot fps
/// (equal fps: the same number).
pub fn shot_frame(
    guide: Option<&Value>,
    guide_frame: i64,
    shot_fps: i64,
    offset_frame: i64,
) -> i64 {
    let fps = guide
        .and_then(|guide| guide.get("fps"))
        .and_then(Value::as_f64)
        .filter(|fps| *fps != 0.0)
        .unwrap_or(shot_fps as f64);
    py_round((guide_frame - offset_frame) as f64 * shot_fps as f64 / fps) as i64
}

fn py_round(value: f64) -> f64 {
    // Python's round() is round-half-even; `f64::round` is half away from zero.
    let floor = value.floor();
    if value - floor == 0.5 {
        if (floor / 2.0).fract() == 0.0 {
            floor
        } else {
            floor + 1.0
        }
    } else {
        value.round()
    }
}

/// What a take is made of: guide sha256, the step and per mark (in frame
/// order) its shot frame and picture.
pub fn inputs_of(chain: &Value, shot_fps: i64) -> Value {
    let guide = chain.get("guide").filter(|value| !value.is_null());
    let mut marks: Vec<&Value> = chain
        .get("marks")
        .and_then(Value::as_array)
        .map(|marks| marks.iter().collect())
        .unwrap_or_default();
    marks.sort_by_key(|mark| mark.get("frame").and_then(Value::as_i64).unwrap_or(0));
    let rows: Vec<Value> = marks
        .iter()
        .map(|mark| {
            json!([
                shot_frame(
                    guide,
                    mark.get("frame").and_then(Value::as_i64).unwrap_or(0),
                    shot_fps,
                    0
                ),
                mark.get("picture")
                    .and_then(|picture| picture.get("sha256"))
                    .cloned()
                    .unwrap_or(Value::Null)
            ])
        })
        .collect();
    json!({
        "guide_sha256": guide.and_then(|guide| guide.get("sha256")).cloned().unwrap_or(Value::Null),
        "step": chain.get("step").cloned().unwrap_or(Value::Null),
        "marks": rows
    })
}

pub fn inputs_sha256(chain: &Value, shot_fps: i64) -> String {
    sha256_hex(&canonical(&inputs_of(chain, shot_fps)))
}

/// The private memory of one take's inputs, readable by status.
pub fn take_record(chain: &Value, _shot_fps: i64) -> Value {
    let marks: Vec<Value> = chain
        .get("marks")
        .and_then(Value::as_array)
        .map(|marks| {
            marks
                .iter()
                .map(|mark| {
                    json!({
                        "mark_id": mark.get("mark_id").cloned().unwrap_or(Value::Null),
                        "label": mark.get("label").cloned().unwrap_or(Value::Null),
                        "frame": mark.get("frame").cloned().unwrap_or(Value::Null),
                        "picture_sha256": mark.get("picture").and_then(|picture| picture.get("sha256")).cloned().unwrap_or(Value::Null),
                        "kind": mark.get("picture").and_then(|picture| picture.get("kind")).cloned().unwrap_or(Value::Null)
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    json!({
        "guide_sha256": chain.get("guide").and_then(|guide| guide.get("sha256")).cloned().unwrap_or(Value::Null),
        "step": chain.get("step").cloned().unwrap_or(Value::Null),
        "marks": marks
    })
}

pub fn envelope(
    project_id: &str,
    chain: Value,
    bindings: Value,
    take_inputs: Value,
    reason: &str,
) -> Value {
    json!({
        "schema": ENVELOPE_SCHEMA,
        "project_id": project_id,
        "chain": chain,
        "bindings": bindings,
        "take_inputs": take_inputs,
        "reason": reason
    })
}

pub fn payload(envelope: &Value) -> Result<Vec<u8>, ChainError> {
    let data = serde_json::to_vec(envelope).unwrap_or_default();
    if data.len() > MAX_BYTES {
        return Err(ChainError::new(
            "invalid_chain",
            "the chain document exceeds 4 MiB",
        ));
    }
    Ok(data)
}

fn text(value: Option<&Value>, field: &str, max_length: usize) -> Result<String, ChainError> {
    let Some(Value::String(value)) = value else {
        return Err(ChainError::new(
            "invalid_chain",
            &format!("{field} must be text of 1 to {max_length} characters"),
        ));
    };
    if value.len() > max_length || value.trim().is_empty() {
        return Err(ChainError::new(
            "invalid_chain",
            &format!("{field} must be text of 1 to {max_length} characters"),
        ));
    }
    Ok(value.clone())
}

fn whole(value: Option<&Value>, field: &str, minimum: i64) -> Result<i64, ChainError> {
    match value {
        Some(Value::Number(number)) if number.as_i64().is_some() => {
            let value = number.as_i64().unwrap_or(minimum);
            if value < minimum {
                return Err(ChainError::new(
                    "invalid_chain",
                    &format!("{field} must be a whole number from {minimum}"),
                ));
            }
            Ok(value)
        }
        _ => Err(ChainError::new(
            "invalid_chain",
            &format!("{field} must be a whole number from {minimum}"),
        )),
    }
}

fn keys(value: &Value) -> Option<BTreeSet<&str>> {
    value
        .as_object()
        .map(|map| map.keys().map(String::as_str).collect())
}

fn closed(value: &Value, wanted: &[&str]) -> bool {
    keys(value).is_some_and(|keys| keys == wanted.iter().copied().collect())
}

fn hex(body: &str, len: usize) -> bool {
    body.len() == len && body.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub fn valid_chain_id(value: &str) -> bool {
    value.strip_prefix("ch-").is_some_and(|body| hex(body, 8))
}

pub fn valid_mark_id(value: &str) -> bool {
    value.strip_prefix("mk-").is_some_and(|body| hex(body, 8))
}

pub fn valid_shot_id(value: &str) -> bool {
    value.strip_prefix("sh-").is_some_and(|body| hex(body, 8))
}

pub fn valid_request_id(value: &str) -> bool {
    (8..=64).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

pub fn valid_image_job_id(value: &str) -> bool {
    value
        .strip_prefix("imgjob_")
        .is_some_and(|body| hex(body, 32))
}

pub fn valid_sha256(value: &str) -> bool {
    hex(value, 64)
}

fn text_field(value: Value, field: &str) -> Result<Value, ChainError> {
    let text = text(Some(&value), field, LABEL_MAX)?;
    Ok(Value::String(text))
}

/// Shape and invariants of a stored/answered document; raises `invalid_chain`.
pub fn check_chain(chain: &Value, project_id: &str) -> Result<(), ChainError> {
    const KEYS: &[&str] = &[
        "schema",
        "chain_id",
        "project_id",
        "shot_id",
        "label",
        "revision",
        "updated_at",
        "by",
        "guide",
        "marks",
        "step",
        "takes",
    ];
    if !closed(chain, KEYS) || chain.get("schema").and_then(Value::as_str) != Some(SCHEMA) {
        return Err(ChainError::new(
            "invalid_chain",
            "not a studio.shot-chain/1 document",
        ));
    }
    let Some(chain_id) = chain.get("chain_id").and_then(Value::as_str) else {
        return Err(ChainError::new(
            "invalid_chain",
            "chain_id must be ch- and 8 hex digits",
        ));
    };
    if !valid_chain_id(chain_id) {
        return Err(ChainError::new(
            "invalid_chain",
            "chain_id must be ch- and 8 hex digits",
        ));
    }
    if chain.get("project_id").and_then(Value::as_str) != Some(project_id) {
        return Err(ChainError::new(
            "invalid_chain",
            "the chain belongs to another project",
        ));
    }
    if let Some(shot_id) = chain.get("shot_id").filter(|value| !value.is_null()) {
        if !shot_id.as_str().is_some_and(valid_shot_id) {
            return Err(ChainError::new(
                "invalid_chain",
                "shot_id must be sh- and 8 hex digits or null",
            ));
        }
    }
    text_field(chain.get("label").cloned().unwrap_or(Value::Null), "label")?;
    whole(chain.get("revision"), "revision", 0)?;
    if !matches!(
        chain.get("by").and_then(Value::as_str),
        Some("artist" | "hermes")
    ) {
        return Err(ChainError::new(
            "invalid_chain",
            "by must be artist or hermes",
        ));
    }
    if let Some(guide) = chain.get("guide").filter(|value| !value.is_null()) {
        if !closed(
            guide,
            &[
                "path", "media_id", "sha256", "fps", "frames", "width", "height", "label",
            ],
        ) {
            return Err(ChainError::new(
                "invalid_chain",
                "guide has the wrong fields",
            ));
        }
        let sha = guide.get("sha256").and_then(Value::as_str).unwrap_or("");
        if !valid_sha256(sha)
            || guide.get("media_id").and_then(Value::as_str) != Some(&format!("file:{sha}"))
        {
            return Err(ChainError::new(
                "invalid_chain",
                "guide sha256 / media_id are wrong",
            ));
        }
        whole(guide.get("frames"), "guide.frames", 1)?;
    }
    let marks = chain
        .get("marks")
        .and_then(Value::as_array)
        .ok_or_else(chain_error_marks)?;
    if marks.len() > MAX_MARKS {
        return Err(chain_error_marks());
    }
    let mut ids = BTreeSet::new();
    let mut frames = BTreeSet::new();
    for mark in marks {
        if !closed(mark, &["mark_id", "frame", "label", "still", "picture"]) {
            return Err(ChainError::new(
                "invalid_chain",
                "a mark has the wrong fields",
            ));
        }
        let mark_id = mark.get("mark_id").and_then(Value::as_str).unwrap_or("");
        if !valid_mark_id(mark_id) || !ids.insert(mark_id.to_string()) {
            return Err(ChainError::new(
                "invalid_chain",
                "mark_id must be unique mk- and 8 hex digits",
            ));
        }
        let frame = whole(mark.get("frame"), "mark frame", 0)?;
        if !frames.insert(frame) {
            return Err(ChainError::new("invalid_chain", "two marks on one frame"));
        }
        text_field(
            mark.get("label").cloned().unwrap_or(Value::Null),
            "mark label",
        )?;
        if let Some(still) = mark.get("still").filter(|value| !value.is_null()) {
            if !closed(
                still,
                &["image_job_id", "path", "sha256", "guide_sha256", "frame"],
            ) {
                return Err(ChainError::new(
                    "invalid_chain",
                    "a still has the wrong fields",
                ));
            }
        }
        if let Some(picture) = mark.get("picture").filter(|value| !value.is_null()) {
            if !closed(picture, &["image_job_id", "path", "sha256", "kind"])
                || !matches!(
                    picture.get("kind").and_then(Value::as_str),
                    Some("still" | "refined")
                )
            {
                return Err(ChainError::new(
                    "invalid_chain",
                    "a picture has the wrong fields",
                ));
            }
        }
    }
    if let Some(step) = chain.get("step").filter(|value| !value.is_null()) {
        if !closed(step, &["target_id", "args"]) || !step.get("args").is_some_and(Value::is_object)
        {
            return Err(ChainError::new(
                "invalid_chain",
                "step must be {target_id, args} or null",
            ));
        }
    }
    let takes = chain
        .get("takes")
        .and_then(Value::as_array)
        .ok_or_else(|| ChainError::new("invalid_chain", "takes must be a list"))?;
    if takes.len() > MAX_TAKES {
        return Err(ChainError::new("invalid_chain", "takes must be a list"));
    }
    for take in takes {
        if !closed(
            take,
            &["studio_job_id", "inputs_sha256", "made_at", "camera"],
        ) {
            return Err(ChainError::new(
                "invalid_chain",
                "a take has the wrong fields",
            ));
        }
    }
    Ok(())
}

fn chain_error_marks() -> ChainError {
    ChainError::new(
        "invalid_chain",
        &format!("marks must be a list of at most {MAX_MARKS}"),
    )
}

pub fn check_envelope(value: &Value, project_id: &str) -> Result<(), ChainError> {
    if value.get("schema").and_then(Value::as_str) != Some(ENVELOPE_SCHEMA)
        || value.get("project_id").and_then(Value::as_str) != Some(project_id)
    {
        return Err(ChainError::new(
            "invalid_chain",
            "not a chain file of this project",
        ));
    }
    if !closed(
        value,
        &[
            "schema",
            "project_id",
            "chain",
            "bindings",
            "take_inputs",
            "reason",
        ],
    ) {
        return Err(ChainError::new(
            "invalid_chain",
            "the chain file has the wrong fields",
        ));
    }
    check_chain(value.get("chain").unwrap_or(&Value::Null), project_id)?;
    if !value.get("bindings").is_some_and(Value::is_object)
        || !value.get("take_inputs").is_some_and(Value::is_object)
    {
        return Err(ChainError::new(
            "invalid_chain",
            "the chain file's bookkeeping is wrong",
        ));
    }
    Ok(())
}

pub fn requests_payload(
    project_id: &str,
    chain_id: &str,
    entries: &[Value],
) -> Result<Vec<u8>, ChainError> {
    let kept: Vec<Value> = entries
        .iter()
        .rev()
        .take(KEEP_REQUESTS)
        .rev()
        .cloned()
        .collect();
    let data = serde_json::to_vec(&json!({
        "schema": REQUESTS_SCHEMA,
        "project_id": project_id,
        "chain_id": chain_id,
        "entries": kept
    }))
    .unwrap_or_default();
    if data.len() > REQUESTS_MAX_BYTES {
        return Err(ChainError::new(
            "chain_unavailable",
            "the kept chain requests exceed their size",
        ));
    }
    Ok(data)
}

pub fn check_requests(
    value: &Value,
    project_id: &str,
    chain_id: &str,
) -> Result<Vec<Value>, ChainError> {
    if value.get("schema").and_then(Value::as_str) != Some(REQUESTS_SCHEMA)
        || value.get("project_id").and_then(Value::as_str) != Some(project_id)
        || value.get("chain_id").and_then(Value::as_str) != Some(chain_id)
    {
        return Err(ChainError::new(
            "invalid_chain",
            "the kept chain requests are unreadable",
        ));
    }
    value
        .get("entries")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| ChainError::new("invalid_chain", "the kept chain requests are unreadable"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_sorts_keys_and_is_compact() {
        let value = json!({"b": 1, "a": [{"z": true, "y": "é"}]});
        let text = String::from_utf8(canonical(&value)).unwrap();
        assert_eq!(text, "{\"a\":[{\"y\":\"é\",\"z\":true}],\"b\":1}");
    }

    #[test]
    fn shot_frame_maps_guide_fps_to_shot_fps() {
        let guide = json!({"fps": 48.0});
        assert_eq!(shot_frame(Some(&guide), 96, 24, 0), 48);
        assert_eq!(shot_frame(Some(&guide), 0, 24, 0), 0);
        assert_eq!(shot_frame(None, 12, 24, 0), 12);
    }

    #[test]
    fn new_chain_has_the_spec_shape() {
        let chain = new_chain(
            "ch-1234abcd",
            "prj_x",
            "Shot",
            None,
            "2026-01-01T00:00:00Z",
            "artist",
        );
        let keys: BTreeSet<&str> = keys(&chain).unwrap();
        assert_eq!(
            keys,
            [
                "schema",
                "chain_id",
                "project_id",
                "shot_id",
                "label",
                "revision",
                "updated_at",
                "by",
                "guide",
                "marks",
                "step",
                "takes"
            ]
            .into_iter()
            .collect()
        );
    }

    #[test]
    fn inputs_hash_is_stable_for_mark_order() {
        let mut chain = new_chain("ch-1234abcd", "prj_x", "Shot", None, "t", "artist");
        chain["marks"] = json!([
            {"mark_id": "mk-00000002", "frame": 48, "label": "b", "still": null, "picture": null},
            {"mark_id": "mk-00000001", "frame": 12, "label": "a", "still": null, "picture": null}
        ]);
        let first = inputs_sha256(&chain, 24);
        let mut reversed = chain.clone();
        reversed["marks"] = json!([chain["marks"][1].clone(), chain["marks"][0].clone()]);
        assert_eq!(first, inputs_sha256(&reversed, 24));
    }
}
