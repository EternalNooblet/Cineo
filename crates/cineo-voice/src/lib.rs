//! The project's voice document (`studio.voice-project/1`) and its Audio-page
//! history (`studio.voice-history/1`).
//!
//! One document per project, `voice/<project_id>.json` under the plugin's
//! private state root, written whole with `expected_revision` like the project's
//! other documents. The rules mirror `core/dashboard/voice/store.py` and the two
//! history helpers in `core/dashboard/routes/audio/takes_1.py`.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

pub mod asr;
pub mod runner;
pub mod takecut;
pub mod targets;

pub const SCHEMA: &str = "studio.voice-project/1";
pub const HISTORY_SCHEMA: &str = "studio.voice-history/1";
pub const HISTORY_MAX: usize = 500;
pub const MAX_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_VOICES: usize = 200;
pub const MAX_LINES: usize = 2000;
pub const MAX_TAKES: usize = 5000;
const MAX_FACT_BYTES: usize = 32000;
const MAX_PROFILE_BYTES: usize = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceErrorKind {
    /// A store refusal: 422 (409 for a revision conflict).
    Store,
    /// A file could not be read or written: 503 `voice_files_unavailable`.
    Files,
    /// An internal fault: 500 `voice_internal_error`.
    Fault,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceError {
    code: String,
    message: String,
    kind: VoiceErrorKind,
}

impl VoiceError {
    fn store(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
            kind: VoiceErrorKind::Store,
        }
    }

    fn files() -> Self {
        Self {
            code: "voice_files_unavailable".to_string(),
            message: "A voice file of this project could not be read or written".to_string(),
            kind: VoiceErrorKind::Files,
        }
    }

    fn fault(message: impl Into<String>) -> Self {
        Self {
            code: "voice_internal_error".to_string(),
            message: message.into(),
            kind: VoiceErrorKind::Fault,
        }
    }

    pub fn code(&self) -> &str {
        &self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn kind(&self) -> VoiceErrorKind {
        self.kind
    }
}

impl std::fmt::Display for VoiceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for VoiceError {}

fn lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `state_root(Path(records_base()) / "hermes") / "voice"` from the reference:
/// legacy and current roots never merge; a new leaf opens beside the one that
/// already exists.
pub fn state_dir(home: &Path) -> Result<PathBuf, VoiceError> {
    let parent = home.join("hermes");
    let legacy_root = parent.join("flux3-console");
    let current_root = parent.join("film-suite");
    let legacy = legacy_root.join("voice");
    let current = current_root.join("voice");
    let old_exists = legacy.is_dir();
    let new_exists = current.is_dir();
    if old_exists && new_exists {
        return Err(VoiceError::fault(
            "Both voice state trees exist; reconcile them without overwriting",
        ));
    }
    if old_exists {
        return Ok(legacy);
    }
    if new_exists {
        return Ok(current);
    }
    if legacy_root.is_dir() && (!current_root.is_dir() || cache_only(&current_root)) {
        Ok(legacy)
    } else {
        Ok(current)
    }
}

fn cache_only(root: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    entries.flatten().all(|entry| {
        matches!(
            entry.file_name().to_str(),
            Some("lora-library" | "style-thumbs" | "engines")
        ) && entry.path().is_dir()
            && !entry
                .path()
                .symlink_metadata()
                .map(|meta| meta.file_type().is_symlink())
                .unwrap_or(true)
    })
}

fn valid_project_id(value: &str) -> bool {
    value.len() == 36
        && value.starts_with("prj_")
        && value[4..]
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn document_path(root: &Path, project_id: &str) -> Result<PathBuf, VoiceError> {
    if !valid_project_id(project_id) {
        return Err(VoiceError::store(
            "invalid_voice_state",
            "project id must be prj_<32 hex>",
        ));
    }
    Ok(root.join(format!("{project_id}.json")))
}

fn history_path(root: &Path, project_id: &str) -> Result<PathBuf, VoiceError> {
    if !valid_project_id(project_id) {
        return Err(VoiceError::store(
            "invalid_voice_state",
            "project id must be prj_<32 hex>",
        ));
    }
    Ok(root.join(format!("{project_id}.history.json")))
}

pub fn empty_body() -> Map<String, Value> {
    let mut body = Map::new();
    body.insert("voices".to_string(), Value::Array(Vec::new()));
    body.insert("characters".to_string(), Value::Object(Map::new()));
    body.insert("lines".to_string(), Value::Array(Vec::new()));
    body.insert("takes".to_string(), Value::Object(Map::new()));
    body
}

fn empty_read() -> Value {
    let mut out = Map::new();
    out.insert("revision".to_string(), Value::from(0_u64));
    for (key, value) in empty_body() {
        out.insert(key, value);
    }
    Value::Object(out)
}

/// Add the public `schema` member in front of a read/write answer.
pub fn public_state(state: Value) -> Value {
    let mut out = Map::new();
    out.insert("schema".to_string(), Value::String(SCHEMA.to_string()));
    if let Value::Object(state) = state {
        for (key, value) in state {
            out.insert(key, value);
        }
    }
    Value::Object(out)
}

pub fn read(root: &Path, project_id: &str) -> Result<Value, VoiceError> {
    let target = document_path(root, project_id)?;
    if !target.exists() {
        return Ok(empty_read());
    }
    read_document(&target, project_id)
}

fn unavailable() -> VoiceError {
    VoiceError::store(
        "voice_state_unavailable",
        "The voices of this project could not be read",
    )
}

fn read_document(target: &Path, project_id: &str) -> Result<Value, VoiceError> {
    let raw = std::fs::read(target).map_err(|_| unavailable())?;
    if raw.len() > MAX_BYTES {
        return Err(unavailable());
    }
    let value: Value = serde_json::from_slice(&raw).map_err(|_| unavailable())?;
    let Value::Object(object) = value else {
        return Err(unavailable());
    };
    if object.get("schema").and_then(Value::as_str) != Some(SCHEMA)
        || object.get("project_id").and_then(Value::as_str) != Some(project_id)
    {
        return Err(unavailable());
    }
    let revision = object
        .get("revision")
        .and_then(Value::as_u64)
        .ok_or_else(unavailable)?;
    let mut body = Map::new();
    for key in ["voices", "characters", "lines", "takes"] {
        body.insert(
            key.to_string(),
            object.get(key).cloned().ok_or_else(unavailable)?,
        );
    }
    let clean = validate_body(&Value::Object(body)).map_err(|_| unavailable())?;
    let mut out = Map::new();
    out.insert("revision".to_string(), Value::from(revision));
    for (key, value) in clean {
        out.insert(key, value);
    }
    Ok(Value::Object(out))
}

pub fn write(
    root: &Path,
    project_id: &str,
    expected_revision: u64,
    body: &Value,
) -> Result<Value, VoiceError> {
    let clean = validate_body(body)?;
    let target = document_path(root, project_id)?;
    let _guard = lock();
    let current = read(root, project_id)?;
    let current_revision = current.get("revision").and_then(Value::as_u64).unwrap_or(0);
    if current_revision != expected_revision {
        return Err(VoiceError::store(
            "voice_state_conflict",
            format!("The voices changed meanwhile (revision {current_revision})"),
        ));
    }
    let revision = expected_revision.checked_add(1).ok_or_else(|| {
        VoiceError::store("invalid_voice_state", "Too many voices, lines or takes")
    })?;
    let mut document = Map::new();
    document.insert("schema".to_string(), Value::String(SCHEMA.to_string()));
    document.insert(
        "project_id".to_string(),
        Value::String(project_id.to_string()),
    );
    document.insert("revision".to_string(), Value::from(revision));
    for (key, value) in &clean {
        document.insert(key.clone(), value.clone());
    }
    let payload = serde_json::to_vec(&Value::Object(document))
        .map_err(|_| VoiceError::store("invalid_voice_state", "Too many voices, lines or takes"))?;
    if payload.len() > MAX_BYTES {
        return Err(VoiceError::store(
            "invalid_voice_state",
            "Too many voices, lines or takes",
        ));
    }
    atomic_write(&target, &payload).map_err(|_| VoiceError::files())?;
    let mut out = Map::new();
    out.insert("revision".to_string(), Value::from(revision));
    for (key, value) in clean {
        out.insert(key, value);
    }
    Ok(Value::Object(out))
}

pub fn update<F>(root: &Path, project_id: &str, change: F) -> Result<Value, VoiceError>
where
    F: FnOnce(&mut Map<String, Value>) -> Result<(), VoiceError>,
{
    let (revision, body) = {
        let _guard = lock();
        let current = read(root, project_id)?;
        let revision = current.get("revision").and_then(Value::as_u64).unwrap_or(0);
        let mut body = Map::new();
        for key in ["voices", "characters", "lines", "takes"] {
            body.insert(
                key.to_string(),
                current.get(key).cloned().unwrap_or(Value::Null),
            );
        }
        change(&mut body)?;
        (revision, body)
    };
    write(root, project_id, revision, &Value::Object(body))
}

fn bad(message: impl Into<String>) -> VoiceError {
    VoiceError::store("invalid_voice_state", message)
}

fn char_count(value: &str) -> usize {
    value.chars().count()
}

fn has_control(value: &str) -> bool {
    value.chars().any(|ch| {
        matches!(
            ch,
            '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\u{7f}'
        )
    })
}

fn text(
    value: Option<&Value>,
    where_: &str,
    max_len: usize,
    empty: bool,
) -> Result<(), VoiceError> {
    let Some(Value::String(value)) = value else {
        return Err(bad(format!(
            "{where_} must be text of at most {max_len} characters"
        )));
    };
    if char_count(value) > max_len || has_control(value) || (!empty && value.trim().is_empty()) {
        return Err(bad(format!(
            "{where_} must be text of at most {max_len} characters"
        )));
    }
    Ok(())
}

fn seconds(value: Option<&Value>, where_: &str, nullable: bool) -> Result<Option<f64>, VoiceError> {
    let Some(value) = value else {
        return Err(bad(format!("{where_} must be seconds")));
    };
    if value.is_null() {
        if nullable {
            return Ok(None);
        }
        return Err(bad(format!("{where_} must be seconds")));
    }
    let Some(number) = value.as_f64() else {
        return Err(bad(format!("{where_} must be seconds")));
    };
    if !number.is_finite() || !(0.0..=3600.0).contains(&number) {
        return Err(bad(format!("{where_} must be seconds")));
    }
    Ok(Some(number))
}

fn closed<'a>(
    value: &'a Value,
    keys: &[&str],
    where_: &str,
) -> Result<&'a Map<String, Value>, VoiceError> {
    let Some(object) = value.as_object() else {
        return Err(bad(format!(
            "{where_} must have exactly {}",
            sorted_keys(keys)
        )));
    };
    if object.len() != keys.len() || !keys.iter().all(|key| object.contains_key(*key)) {
        return Err(bad(format!(
            "{where_} must have exactly {}",
            sorted_keys(keys)
        )));
    }
    Ok(object)
}

fn sorted_keys(keys: &[&str]) -> String {
    let mut keys = keys.to_vec();
    keys.sort_unstable();
    let quoted: Vec<String> = keys.iter().map(|key| format!("'{key}'")).collect();
    format!("[{}]", quoted.join(", "))
}

fn is_id(value: &str, prefix: &str) -> bool {
    value.len() == prefix.len() + 12
        && value.starts_with(prefix)
        && value[prefix.len()..]
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_take_id(value: &str) -> bool {
    value.len() == 43
        && value.starts_with("studio:")
        && value[7..]
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte) || byte == b'-')
}

fn is_media_ref(value: &str) -> bool {
    value.len() == 69
        && value.starts_with("file:")
        && value[5..]
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn python_json_len(value: &Value) -> usize {
    match value {
        Value::Null => 4,
        Value::Bool(true) => 4,
        Value::Bool(false) => 5,
        Value::Number(number) => number.to_string().len(),
        Value::String(text) => escaped_len(text),
        Value::Array(items) => {
            let inner: usize = items.iter().map(python_json_len).sum();
            2 + inner + 2 * items.len().saturating_sub(1)
        }
        Value::Object(object) => {
            let inner: usize = object
                .iter()
                .map(|(key, value)| escaped_len(key) + 2 + python_json_len(value))
                .sum();
            2 + inner + 2 * object.len().saturating_sub(1)
        }
    }
}

/// The length of `json.dumps`'s `ensure_ascii=True` string form, quotes included.
fn escaped_len(value: &str) -> usize {
    let mut total = 2;
    for ch in value.chars() {
        total += match ch {
            '"' | '\\' => 2,
            '\u{8}' | '\t' | '\n' | '\u{c}' | '\r' => 2,
            ch if (ch as u32) < 0x20 => 6,
            ch if (ch as u32) >= 0x7f => {
                if (ch as u32) <= 0xffff {
                    6
                } else {
                    12
                }
            }
            _ => 1,
        };
    }
    total
}

/// `json.dumps(value, ensure_ascii=False)` with Python's default separators.
fn python_json(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(value) => value.to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_string()),
        Value::Array(items) => {
            let items: Vec<String> = items.iter().map(python_json).collect();
            format!("[{}]", items.join(", "))
        }
        Value::Object(object) => {
            let items: Vec<String> = object
                .iter()
                .map(|(key, value)| {
                    format!(
                        "{}: {}",
                        serde_json::to_string(key).unwrap_or_else(|_| "\"\"".to_string()),
                        python_json(value)
                    )
                })
                .collect();
            format!("{{{}}}", items.join(", "))
        }
    }
}

pub fn validate_body(body: &Value) -> Result<Map<String, Value>, VoiceError> {
    let body = closed(
        body,
        &["voices", "characters", "lines", "takes"],
        "voice state",
    )?
    .clone();
    let voices = body
        .get("voices")
        .and_then(Value::as_array)
        .ok_or_else(|| bad("voices must be a list"))?;
    if voices.len() > MAX_VOICES {
        return Err(bad("voices must be a list"));
    }
    let mut ids: Vec<&str> = Vec::new();
    for (index, voice) in voices.iter().enumerate() {
        let at = format!("voices[{index}]");
        let voice = closed(
            voice,
            &[
                "id",
                "name",
                "source",
                "clip",
                "words",
                "description",
                "seed",
                "profile",
            ],
            &at,
        )?;
        let id = voice.get("id").and_then(Value::as_str).unwrap_or("");
        if !is_id(id, "voice_") {
            return Err(bad(format!(
                "{at}.id must be voice_<12 hex> (a new voice: any 12 lowercase hex digits)"
            )));
        }
        if ids.contains(&id) {
            return Err(bad(format!("{at}.id {} is used twice", one_line(id, 40))));
        }
        ids.push(id);
        text(voice.get("name"), &format!("{at}.name"), 80, false)?;
        let source = voice.get("source").and_then(Value::as_str);
        if !matches!(source, Some("clip" | "description")) {
            return Err(bad(format!("{at}.source must be clip or description")));
        }
        let clip = voice.get("clip").cloned().unwrap_or(Value::Null);
        if !clip.is_null() {
            let clip_at = format!("{at}.clip");
            let clip = closed(&clip, &["ref", "name", "in", "out"], &clip_at)?;
            let reference = clip.get("ref").and_then(Value::as_str).unwrap_or("");
            if !is_media_ref(reference) {
                return Err(bad(format!("{clip_at}.ref must be a Media sound id")));
            }
            text(clip.get("name"), &format!("{clip_at}.name"), 200, false)?;
            let start =
                seconds(clip.get("in"), &format!("{clip_at}.in"), false)?.unwrap_or_default();
            let end = seconds(clip.get("out"), &format!("{clip_at}.out"), true)?;
            if let Some(end) = end {
                if end - start < 1.0 {
                    return Err(bad(format!("{clip_at} OUT must be at least 1 s after IN")));
                }
            }
        }
        if source == Some("clip") && clip.is_null() {
            return Err(bad(format!("{at} speaks from a clip but has none")));
        }
        text(voice.get("words"), &format!("{at}.words"), 4000, true)?;
        text(
            voice.get("description"),
            &format!("{at}.description"),
            400,
            true,
        )?;
        if source == Some("description")
            && voice
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .is_empty()
        {
            return Err(bad(format!("{at} speaks from a description but has none")));
        }
        let seed = voice.get("seed").cloned().unwrap_or(Value::Null);
        if !seed.is_null() {
            let valid = seed.as_u64().is_some_and(|value| value <= 2_147_483_647);
            if !valid || seed.is_boolean() {
                return Err(bad(format!("{at}.seed must be a whole number")));
            }
        }
        let profile = voice.get("profile").cloned().unwrap_or(Value::Null);
        if !profile.is_object() || python_json_len(&profile) > MAX_PROFILE_BYTES {
            return Err(bad(format!("{at}.profile must be a small object")));
        }
    }
    let characters = body
        .get("characters")
        .and_then(Value::as_object)
        .ok_or_else(|| bad("characters must be an object"))?;
    if characters.len() > MAX_VOICES {
        return Err(bad("characters must be an object"));
    }
    for (name, voice_id) in characters {
        text(
            Some(&Value::String(name.clone())),
            "character name",
            80,
            false,
        )?;
        let known = voice_id
            .as_str()
            .is_some_and(|voice_id| ids.contains(&voice_id));
        if !known {
            return Err(bad(format!("character {name} names an unknown voice")));
        }
    }
    let lines = body
        .get("lines")
        .and_then(Value::as_array)
        .ok_or_else(|| bad("lines must be a list"))?;
    if lines.len() > MAX_LINES {
        return Err(bad("lines must be a list"));
    }
    let mut line_ids: Vec<&str> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let at = format!("lines[{index}]");
        let line = closed(line, &["id", "character", "text", "direction"], &at)?;
        let id = line.get("id").and_then(Value::as_str).unwrap_or("");
        if !is_id(id, "line_") {
            return Err(bad(format!(
                "{at}.id must be line_<12 hex> (a new line: any 12 lowercase hex digits)"
            )));
        }
        if line_ids.contains(&id) {
            return Err(bad(format!("{at}.id {} is used twice", one_line(id, 40))));
        }
        line_ids.push(id);
        text(line.get("character"), &format!("{at}.character"), 80, false)?;
        text(line.get("text"), &format!("{at}.text"), 2000, true)?;
        text(line.get("direction"), &format!("{at}.direction"), 200, true)?;
    }
    let takes = body
        .get("takes")
        .and_then(Value::as_object)
        .ok_or_else(|| bad("takes must be an object"))?;
    if takes.len() > MAX_TAKES {
        return Err(bad("takes must be an object"));
    }
    let mut selected: Vec<&str> = Vec::new();
    for (take_id, take) in takes {
        if !is_take_id(take_id) {
            return Err(bad(format!(
                "takes key {} must be a take id studio:<36 hex and hyphens> (continuo_voice_takes studio_job_id)",
                one_line(take_id, 60)
            )));
        }
        let at = format!("takes[{take_id}]");
        let take = closed(take, &["line_id", "selected", "gain_db", "facts"], &at)?;
        let facts = take
            .get("facts")
            .ok_or_else(|| bad("take facts must be a small object"))?;
        if !facts.is_object() || python_json_len(facts) > MAX_FACT_BYTES {
            return Err(bad("take facts must be a small object"));
        }
        let line_id = take.get("line_id").and_then(Value::as_str).unwrap_or("");
        if !line_ids.contains(&line_id) {
            return Err(bad(format!("take {take_id} names an unknown line")));
        }
        match take.get("selected") {
            Some(Value::Bool(true)) => {
                if selected.contains(&line_id) {
                    return Err(bad("one selected take per line"));
                }
                selected.push(line_id);
            }
            Some(Value::Bool(false)) => {}
            _ => return Err(bad("selected must be true or false")),
        }
        let Some(gain) = take.get("gain_db").and_then(Value::as_f64) else {
            return Err(bad("gain_db must be -24 to +24 dB"));
        };
        if !gain.is_finite() || !(-24.0..=24.0).contains(&gain) {
            return Err(bad("gain_db must be -24 to +24 dB"));
        }
    }
    Ok(body)
}

fn one_line(value: &str, limit: usize) -> String {
    let collapsed = value.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(limit).collect()
}

fn round_places(value: f64, places: usize) -> f64 {
    if !value.is_finite() {
        return value;
    }
    let text = format!("{value:.places$}");
    text.parse::<f64>().unwrap_or(value)
}

/// `runner.match_gains`: one gain per measured take so the line sits at one
/// loudness. `target_lufs` None uses the median of the line's measured takes;
/// unmeasured takes keep 0 dB; clamped to +-24 dB, rounded to 0.1 dB.
pub fn match_gains(loudness: &Map<String, Value>, target_lufs: Option<f64>) -> Map<String, Value> {
    let numeric = |value: &Value| -> Option<f64> {
        match value {
            Value::Number(number) => number.as_f64().filter(|value| value.is_finite()),
            Value::Bool(value) => Some(if *value { 1.0 } else { 0.0 }),
            _ => None,
        }
    };
    let mut measured: Vec<f64> = loudness.values().filter_map(numeric).collect();
    if measured.is_empty() {
        return loudness
            .keys()
            .map(|key| (key.clone(), json!(0.0)))
            .collect();
    }
    measured.sort_by(|left, right| left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal));
    let target = target_lufs.unwrap_or_else(|| {
        let middle = measured.len() / 2;
        if measured.len().is_multiple_of(2) {
            (measured[middle - 1] + measured[middle]) / 2.0
        } else {
            measured[middle]
        }
    });
    let mut out = Map::new();
    for (key, value) in loudness {
        let gain = numeric(value)
            .map(|value| round_places((target - value).clamp(-24.0, 24.0), 1))
            .unwrap_or(0.0);
        out.insert(key.clone(), json!(gain));
    }
    out
}

pub fn set_take(
    root: &Path,
    project_id: &str,
    studio_job_id: &str,
    selected: Option<bool>,
    gain_db: Option<f64>,
) -> Result<Value, VoiceError> {
    let mut updated: Option<Map<String, Value>> = None;
    let state = update(root, project_id, |body| {
        let Some(takes) = body.get_mut("takes").and_then(Value::as_object_mut) else {
            return Err(bad("takes must be an object"));
        };
        let Some(take) = takes.get(studio_job_id) else {
            return Err(VoiceError::store(
                "take_not_found",
                "That take is not in this project",
            ));
        };
        let line_id = take
            .get("line_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if let Some(selected) = selected {
            if selected {
                for other in takes.values_mut() {
                    if other.get("line_id").and_then(Value::as_str) == Some(line_id.as_str()) {
                        other["selected"] = Value::Bool(false);
                    }
                }
            }
            takes
                .get_mut(studio_job_id)
                .expect("take is present")
                .as_object_mut()
                .expect("take is an object")
                .insert("selected".to_string(), Value::Bool(selected));
        }
        if let Some(gain_db) = gain_db {
            takes
                .get_mut(studio_job_id)
                .expect("take is present")
                .as_object_mut()
                .expect("take is an object")
                .insert("gain_db".to_string(), json!(round_places(gain_db, 1)));
        }
        updated = takes.get(studio_job_id).and_then(Value::as_object).cloned();
        Ok(())
    })?;
    let mut out = Map::new();
    out.insert(
        "studio_job_id".to_string(),
        Value::String(studio_job_id.to_string()),
    );
    if let Some(updated) = updated {
        for (key, value) in updated {
            out.insert(key, value);
        }
    }
    out.insert(
        "revision".to_string(),
        state.get("revision").cloned().unwrap_or(Value::Null),
    );
    Ok(Value::Object(out))
}

pub fn match_line(
    root: &Path,
    project_id: &str,
    line_id: &str,
    target_lufs: Option<f64>,
    reset: bool,
) -> Result<Value, VoiceError> {
    let mut gains = Map::new();
    let state = update(root, project_id, |body| {
        let mine: Vec<String> = body
            .get("takes")
            .and_then(Value::as_object)
            .map(|takes| {
                takes
                    .iter()
                    .filter(|(_, take)| {
                        take.get("line_id").and_then(Value::as_str) == Some(line_id)
                    })
                    .map(|(job_id, _)| job_id.clone())
                    .collect()
            })
            .unwrap_or_default();
        if reset {
            for job_id in &mine {
                gains.insert(job_id.clone(), json!(0.0));
            }
        } else {
            let takes = body.get("takes").and_then(Value::as_object);
            let mut loudness = Map::new();
            for job_id in &mine {
                let facts = takes
                    .and_then(|takes| takes.get(job_id))
                    .and_then(|take| take.get("facts"));
                if facts
                    .and_then(|facts| facts.get("state"))
                    .and_then(Value::as_str)
                    == Some("ready")
                {
                    let value = facts
                        .and_then(|facts| facts.get("loudness"))
                        .and_then(Value::as_object)
                        .and_then(|loudness| loudness.get("integrated_lufs"))
                        .cloned()
                        .unwrap_or(Value::Null);
                    loudness.insert(job_id.clone(), value);
                }
            }
            gains = match_gains(&loudness, target_lufs);
        }
        if let Some(takes) = body.get_mut("takes").and_then(Value::as_object_mut) {
            for (job_id, gain) in &gains {
                if let Some(take) = takes.get_mut(job_id).and_then(Value::as_object_mut) {
                    take.insert("gain_db".to_string(), gain.clone());
                }
            }
        }
        Ok(())
    })?;
    let mut out = Map::new();
    out.insert("line_id".to_string(), Value::String(line_id.to_string()));
    out.insert("gains".to_string(), Value::Object(gains));
    out.insert(
        "revision".to_string(),
        state.get("revision").cloned().unwrap_or(Value::Null),
    );
    Ok(Value::Object(out))
}

pub fn history_read(root: &Path, project_id: &str) -> Result<Vec<Value>, VoiceError> {
    let path = history_path(root, project_id)?;
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(Vec::new());
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return Ok(Vec::new());
    };
    let rows = value.get("entries").and_then(Value::as_array);
    Ok(rows
        .map(|rows| rows.iter().filter(|row| row.is_object()).cloned().collect())
        .unwrap_or_default())
}

pub fn history_add(
    root: &Path,
    project_id: &str,
    by: &str,
    text: &str,
) -> Result<Value, VoiceError> {
    let path = history_path(root, project_id)?;
    let mut entry = Map::new();
    entry.insert(
        "by".to_string(),
        Value::String(if by == "hermes" { "hermes" } else { "artist" }.to_string()),
    );
    entry.insert(
        "text".to_string(),
        Value::String(
            text.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(200)
                .collect(),
        ),
    );
    entry.insert("at".to_string(), json!(round_places(now_seconds(), 3)));
    let entry = Value::Object(entry);
    let _guard = lock();
    let mut rows = vec![entry.clone()];
    rows.extend(history_read(root, project_id)?);
    rows.truncate(HISTORY_MAX);
    let document = json!({
        "schema": HISTORY_SCHEMA,
        "project_id": project_id,
        "entries": rows,
    });
    let payload = python_json(&document);
    atomic_write(&path, payload.as_bytes()).map_err(|_| VoiceError::files())?;
    Ok(entry)
}

fn now_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

fn atomic_write(path: &Path, data: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no parent"))?;
    std::fs::create_dir_all(parent)?;
    static TEMP: AtomicU64 = AtomicU64::new(0);
    let serial = TEMP.fetch_add(1, Ordering::Relaxed);
    let temporary = parent.join(format!(
        ".voice.{:016x}{:08x}.tmp",
        std::process::id(),
        serial
    ));
    std::fs::write(&temporary, data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600))?;
    }
    match std::fs::rename(&temporary, path) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = std::fs::remove_file(&temporary);
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loudness(rows: &[(&str, Option<f64>)]) -> Map<String, Value> {
        rows.iter()
            .map(|(key, value)| {
                (
                    (*key).to_string(),
                    value.map(Value::from).unwrap_or(Value::Null),
                )
            })
            .collect()
    }

    fn voice(id: &str, source: &str) -> Value {
        json!({
            "id": id,
            "name": "Alice",
            "source": source,
            "clip": null,
            "words": "",
            "description": if source == "description" { "female, young adult" } else { "" },
            "seed": null,
            "profile": {}
        })
    }

    fn line(id: &str) -> Value {
        json!({"id": id, "character": "Alice", "text": "Hello", "direction": ""})
    }

    #[test]
    fn median_of_measured_takes_is_the_target() {
        let gains = match_gains(
            &loudness(&[
                ("studio:a", Some(-20.0)),
                ("studio:b", Some(-14.0)),
                ("studio:c", Some(-10.0)),
            ]),
            None,
        );
        assert_eq!(gains["studio:a"], json!(6.0));
        assert_eq!(gains["studio:b"], json!(0.0));
        assert_eq!(gains["studio:c"], json!(-4.0));
    }

    #[test]
    fn an_even_median_averages_the_middle_and_unmeasured_keeps_zero() {
        let gains = match_gains(
            &loudness(&[
                ("studio:a", Some(-20.0)),
                ("studio:b", Some(-10.0)),
                ("studio:c", None),
            ]),
            None,
        );
        assert_eq!(gains["studio:a"], json!(5.0));
        assert_eq!(gains["studio:b"], json!(-5.0));
        assert_eq!(gains["studio:c"], json!(0.0));
    }

    #[test]
    fn explicit_target_is_clamped_to_24_db() {
        let gains = match_gains(&loudness(&[("studio:a", Some(-40.0))]), Some(-6.0));
        assert_eq!(gains["studio:a"], json!(24.0));
    }

    #[test]
    fn python_rounds_half_to_even() {
        assert_eq!(round_places(2.25, 1), 2.2);
        assert_eq!(round_places(2.35, 1), 2.4);
        assert_eq!(round_places(-0.04, 1), -0.0);
    }

    #[test]
    fn one_selected_take_per_line_is_enforced() {
        let take = json!({
            "line_id": "line_111111111111",
            "selected": true,
            "gain_db": 0.0,
            "facts": {"state": "ready", "loudness": {"integrated_lufs": -16.0}}
        });
        let body = json!({
            "voices": [voice("voice_111111111111", "description")],
            "characters": {"Alice": "voice_111111111111"},
            "lines": [line("line_111111111111")],
            "takes": {
                "studio:11111111-1111-1111-1111-111111111111": take,
                "studio:22222222-2222-2222-2222-222222222222": {
                    "line_id": "line_111111111111",
                    "selected": true,
                    "gain_db": 0.0,
                    "facts": {}
                }
            }
        });
        let error = validate_body(&body).unwrap_err();
        assert_eq!(error.message(), "one selected take per line");
    }

    #[test]
    fn gain_bounds_are_validated() {
        let body = json!({
            "voices": [voice("voice_111111111111", "description")],
            "characters": {},
            "lines": [line("line_111111111111")],
            "takes": {
                "studio:11111111-1111-1111-1111-111111111111": {
                    "line_id": "line_111111111111",
                    "selected": false,
                    "gain_db": 30.0,
                    "facts": {}
                }
            }
        });
        let error = validate_body(&body).unwrap_err();
        assert_eq!(error.message(), "gain_db must be -24 to +24 dB");
    }
}
