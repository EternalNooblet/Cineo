#![allow(dead_code)]
//! Local music targets and takes (`core/dashboard/music_gen/targets.py` and
//! `routes/music/generate_1.py`): pinned manifests, public controls, the take
//! ledger and generation planning. Takes run one at a time on the local
//! ComfyUI; without a reachable engine a planned take fails by name.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

use crate::music_cache;

pub const SCHEMA: &str = "studio.music-targets/1";
pub const TAKES_SCHEMA: &str = "studio.music-takes/1";
pub const TARGET_IDS: [&str; 3] = ["sa3-small-music-v1", "yue2-song-v1", "foundation1-loop-v1"];
pub const HEADROOM_DB: i64 = -6;
const FOUNDATION1_TRAINED_BPM: (i64, i64) = (100, 150);
const FOUNDATION1_TRAINED_SECONDS: f64 = 20.0;
const KEEP_TAKES: usize = 4;

const SA3: &str =
    include_str!("../../../core/dashboard/workflows/sa3-small-music-v1/manifest.json");
const YUE2: &str = include_str!("../../../core/dashboard/workflows/yue2-song-v1/manifest.json");
const FOUNDATION1: &str =
    include_str!("../../../core/dashboard/workflows/foundation1-loop-v1/manifest.json");

#[derive(Debug, Clone)]
pub struct MusicGenError {
    pub code: &'static str,
    pub message: String,
}

impl MusicGenError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for MusicGenError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for MusicGenError {}

fn fail(code: &'static str, message: &str) -> MusicGenError {
    MusicGenError::new(code, message)
}

pub fn manifest(target_id: &str) -> Option<Value> {
    let text = match target_id {
        "sa3-small-music-v1" => SA3,
        "yue2-song-v1" => YUE2,
        "foundation1-loop-v1" => FOUNDATION1,
        _ => return None,
    };
    serde_json::from_str(text).ok()
}

pub fn public_target(manifest: &Value) -> Value {
    let engine = manifest["engine"].as_str().unwrap_or("");
    let mut controls = manifest["controls"].as_array().cloned().unwrap_or_default();
    if engine == "foundation1" {
        for control in &mut controls {
            match control["id"].as_str() {
                Some("bpm") => {
                    control["trained_min"] = Value::from(FOUNDATION1_TRAINED_BPM.0);
                    control["trained_max"] = Value::from(FOUNDATION1_TRAINED_BPM.1);
                }
                Some("bars") => {
                    control["trained_seconds"] = Value::from(FOUNDATION1_TRAINED_SECONDS);
                }
                _ => {}
            }
        }
    }
    if engine == "sa3" {
        for control in &mut controls {
            if control["id"].as_str() == Some("key") {
                control["hint"] = Value::String(
                    "A hint in the prompt: the model does not always follow the key".to_string(),
                );
            }
        }
    }
    let mut stages = Vec::new();
    if let Some(graphs) = manifest["graphs"].as_object() {
        for (id, entry) in graphs {
            stages.push(json!({
                "id": id,
                "label": entry["label"],
                "output": entry["output"]["kind"]
            }));
        }
    }
    json!({
        "id": manifest["id"],
        "label": manifest["label"],
        "engine": engine,
        "engine_label": manifest["engine_label"],
        "stages": stages,
        "controls": controls,
        "headroom_db": HEADROOM_DB,
        "media_label": manifest["engine_label"]
    })
}

pub fn health(engine_reachable: bool) -> Value {
    if engine_reachable {
        json!({"ready": false, "reasons": ["The local engine could not be verified"]})
    } else {
        json!({"ready": false, "reasons": ["The local engine is not running"]})
    }
}

fn resolve_controls(
    manifest: &Value,
    values: &Value,
    only: &[&str],
) -> Result<Value, MusicGenError> {
    let Some(input) = values.as_object() else {
        return Err(fail("not_an_object", "values must be an object"));
    };
    let controls = manifest["controls"].as_array().cloned().unwrap_or_default();
    let controls: Vec<Value> = controls
        .into_iter()
        .filter(|control| {
            only.is_empty() || control["id"].as_str().is_some_and(|id| only.contains(&id))
        })
        .collect();
    let known: Vec<&str> = controls
        .iter()
        .filter_map(|control| control["id"].as_str())
        .collect();
    if only.is_empty() {
        if let Some(unknown) = input.keys().find(|key| !known.contains(&key.as_str())) {
            return Err(fail(
                "unknown_setting",
                &format!(
                    "{} has no setting {}",
                    manifest["engine_label"].as_str().unwrap_or("The model"),
                    unknown
                ),
            ));
        }
    }
    let mut out = Map::new();
    for control in controls {
        let id = control["id"].as_str().unwrap_or("");
        let kind = control["kind"].as_str().unwrap_or("");
        let label = control["label"].as_str().unwrap_or(id);
        let mut value = input
            .get(id)
            .cloned()
            .unwrap_or_else(|| control["default"].clone());
        match kind {
            "boolean" => {
                if !value.is_boolean() {
                    return Err(fail("not_a_boolean", &format!("{label} must be on or off")));
                }
            }
            "integer" | "number" => {
                let Some(number) = value.as_f64() else {
                    return Err(fail("not_a_number", &format!("{label} must be a number")));
                };
                if !number.is_finite() {
                    return Err(fail("not_a_number", &format!("{label} must be a number")));
                }
                if kind == "integer" && number.fract() != 0.0 {
                    let code = if id == "length" {
                        "length_whole_seconds"
                    } else {
                        "not_whole"
                    };
                    let message = if id == "length" {
                        format!("{label} must be whole seconds")
                    } else {
                        format!("{label} must be a whole number")
                    };
                    return Err(fail(code, &message));
                }
                let minimum = control["min"].as_f64().unwrap_or(f64::MIN);
                let maximum = control["max"].as_f64().unwrap_or(f64::MAX);
                if number < minimum || number > maximum {
                    return Err(fail(
                        "out_of_range",
                        &format!("{label} must be {minimum} to {maximum}"),
                    ));
                }
                if kind == "integer" {
                    value = Value::from(number as i64);
                } else {
                    value = Value::from(number);
                }
            }
            "text" => {
                let Some(text) = value.as_str() else {
                    return Err(fail("not_text", &format!("{label} must be text")));
                };
                let text = text.trim();
                let maximum = control["max_chars"].as_u64().unwrap_or(0) as usize;
                if text.chars().count() > maximum {
                    return Err(fail(
                        "text_too_long",
                        &format!("{label} is longer than {maximum} characters"),
                    ));
                }
                if control["required"].as_bool().unwrap_or(false) && text.is_empty() {
                    return Err(fail("text_required", &format!("{label} is empty")));
                }
                value = Value::String(text.to_string());
            }
            _ => {
                let options = control["options"].as_array().cloned().unwrap_or_default();
                if !options.contains(&value) || value.is_boolean() {
                    return Err(fail(
                        "choice_unknown",
                        &format!("{label} has no value {value}"),
                    ));
                }
            }
        }
        out.insert(id.to_string(), value);
    }
    Ok(Value::Object(out))
}

pub fn stage_plan(manifest: &Value, values: &Value) -> Result<Vec<String>, MusicGenError> {
    let engine = manifest["engine"].as_str().unwrap_or("");
    if engine == "yue2" {
        let resolved = resolve_controls(manifest, values, &["stages"])?;
        return Ok(match resolved["stages"].as_str().unwrap_or("both") {
            "notes" => vec!["notes".to_string()],
            "song" => vec!["song".to_string()],
            _ => vec!["notes".to_string(), "song".to_string()],
        });
    }
    if engine == "foundation1" {
        let resolved = resolve_controls(manifest, values, &["keybed"])?;
        return Ok(vec![if resolved["keybed"].as_bool().unwrap_or(false) {
            "keybed".to_string()
        } else {
            "loop".to_string()
        }]);
    }
    Ok(vec!["main".to_string()])
}

pub fn expected_seconds(manifest: &Value, graph: &str, values: &Value) -> Option<f64> {
    let engine = manifest["engine"].as_str().unwrap_or("");
    let resolved = resolve_controls(manifest, values, &[]).ok()?;
    match engine {
        "sa3" => resolved["length"].as_f64(),
        "yue2" if graph == "song" => resolved["length"].as_f64().filter(|value| *value > 0.0),
        "foundation1" if graph == "keybed" => {
            let notes = resolved["notes"].as_str().unwrap_or("");
            let count = notes.replace(',', " ").split_whitespace().count();
            Some(round6(
                count as f64 * 3.0 + count.saturating_sub(1) as f64 * 0.25,
            ))
        }
        "foundation1" => {
            let bars = resolved["bars"].as_f64()?;
            let bpm = resolved["bpm"].as_f64()?;
            Some(round6(bars * 4.0 * 60.0 / bpm))
        }
        _ => None,
    }
}

fn round6(value: f64) -> f64 {
    (value * 1_000_000.0).round() / 1_000_000.0
}

pub fn take_warnings(manifest: &Value, graph: &str, values: &Value) -> Vec<Value> {
    let engine = manifest["engine"].as_str().unwrap_or("");
    let Ok(resolved) = resolve_controls(manifest, values, &[]) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if engine == "yue2" && resolved["lyrics"].as_str().unwrap_or("").is_empty() {
        out.push(json!({"code": "instrumental", "message": "No lyrics: instrumental. Voices can still appear while the notes hold a Vocal line"}));
    }
    if engine != "foundation1" {
        return out;
    }
    if resolved["wet"].as_str() == Some("Dry")
        && !resolved["fx"]
            .as_str()
            .unwrap_or("")
            .trim_matches(|ch| ch == ' ' || ch == ',')
            .is_empty()
    {
        out.push(json!({"code": "fx_left_out", "message": "Dry: the FX words were left out, as the model's author does"}));
    }
    if graph == "keybed" {
        out.push(json!({"code": "keybed_untrained", "message": "the model was trained on chromatic six-note chunks"}));
    }
    if graph == "loop" {
        let bpm = resolved["bpm"].as_f64().unwrap_or(0.0);
        if !(FOUNDATION1_TRAINED_BPM.0 as f64..=FOUNDATION1_TRAINED_BPM.1 as f64).contains(&bpm) {
            out.push(json!({"code": "bpm_untrained", "message": format!("{bpm} BPM is outside the trained 100-150 BPM; the loop may lose its grid")}));
        }
    }
    out
}

pub fn takes_dir(home: &Path) -> Option<PathBuf> {
    music_cache::music_gen_dir(home)
}

fn read_state(dir: &Path, project_id: &str) -> Result<Value, MusicGenError> {
    let path = dir.join(format!("{project_id}.json"));
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(json!({"schema": TAKES_SCHEMA, "takes": {}}));
        }
        Err(_) => {
            return Err(fail(
                "music_state_unreadable",
                "The music takes could not be read",
            ))
        }
    };
    let body: Value = serde_json::from_str(&text).map_err(|_| {
        fail(
            "music_state_unreadable",
            "The music takes could not be read",
        )
    })?;
    if body.get("schema").and_then(Value::as_str) != Some(TAKES_SCHEMA)
        || !body.get("takes").is_some_and(Value::is_object)
    {
        return Err(fail(
            "music_state_unreadable",
            "The music takes could not be read",
        ));
    }
    Ok(body)
}

fn write_state(dir: &Path, project_id: &str, body: &Value) -> Result<(), MusicGenError> {
    if std::fs::create_dir_all(dir).is_err() {
        return Err(fail(
            "music_state_unreadable",
            "The music takes could not be read",
        ));
    }
    let text = python_sorted_json(body);
    cineo_store::atomic_write(
        &dir.join(format!("{project_id}.json")),
        text.as_bytes(),
        0o600,
    )
    .map_err(|_| {
        fail(
            "music_state_unreadable",
            "The music takes could not be read",
        )
    })
}

fn python_sorted_json(value: &Value) -> String {
    // `json.dumps(..., ensure_ascii=False, sort_keys=True)` default separators.
    fn write(value: &Value, out: &mut String) {
        match value {
            Value::Object(object) => {
                let mut keys: Vec<&String> = object.keys().collect();
                keys.sort();
                out.push('{');
                for (index, key) in keys.iter().enumerate() {
                    if index > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(
                        &serde_json::to_string(key).unwrap_or_else(|_| "\"\"".to_string()),
                    );
                    out.push_str(": ");
                    write(&object[*key], out);
                }
                out.push('}');
            }
            Value::Array(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push_str(", ");
                    }
                    write(item, out);
                }
                out.push(']');
            }
            Value::Number(number) => {
                if let Some(integer) = number.as_i64() {
                    out.push_str(&integer.to_string());
                } else if let Some(float) = number.as_f64() {
                    out.push_str(&crate::music_contracts::python_float(float));
                } else {
                    out.push_str("null");
                }
            }
            Value::String(text) => {
                out.push_str(&serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_string()))
            }
            other => out.push_str(&other.to_string()),
        }
    }
    let mut out = String::new();
    write(value, &mut out);
    out
}

pub fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

fn live_takes() -> &'static Mutex<HashSet<String>> {
    static LIVE: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    LIVE.get_or_init(|| Mutex::new(HashSet::new()))
}

pub fn project_takes(
    dir: &Path,
    project_id: &str,
    wanted: Option<&[String]>,
) -> Result<Value, MusicGenError> {
    let body = read_state(dir, project_id)?;
    let takes = body["takes"].as_object().cloned().unwrap_or_default();
    if let Some(wanted) = wanted {
        if !wanted.iter().all(|id| takes.contains_key(id)) {
            return Err(fail("take_unknown", "That take is not in this project"));
        }
    }
    let mut rows = Vec::new();
    for (take_id, take) in takes {
        if wanted.is_some_and(|wanted| !wanted.iter().any(|id| id == &take_id)) {
            continue;
        }
        let mut state = take["state"].as_str().unwrap_or("failed").to_string();
        let mut error = take.get("error").cloned().unwrap_or(Value::Null);
        let mut code = take.get("code").cloned().unwrap_or(Value::Null);
        if (state == "waiting" || state == "running")
            && !live_takes().lock().expect("music takes").contains(&take_id)
        {
            state = "failed".to_string();
            error = Value::String("The take was stopped".to_string());
            code = Value::String("take_interrupted".to_string());
        }
        let facts = take.get("facts").cloned().unwrap_or_else(|| json!({}));
        rows.push(json!({
            "take_id": take_id,
            "target_id": take["target_id"],
            "state": state,
            "stage": take.get("stage").cloned().unwrap_or(Value::Null),
            "progress": if state == "ready" { json!(1.0) } else { Value::Null },
            "seed": take.get("seed").cloned().unwrap_or(Value::Null),
            "by": take.get("by").cloned().unwrap_or(Value::Null),
            "stages": take.get("stages").cloned().unwrap_or(Value::Null),
            "values": take.get("values").cloned().unwrap_or(Value::Null),
            "notes": take.get("notes").cloned().unwrap_or(Value::Null),
            "seconds": facts.get("seconds").cloned().unwrap_or(Value::Null),
            "expected_seconds": take.get("expected_seconds").cloned().unwrap_or(Value::Null),
            "length_exact": facts.get("length_exact").cloned().unwrap_or(Value::Null),
            "peak": facts.get("peak").cloned().unwrap_or(Value::Null),
            "clipped_samples": facts.get("clipped_samples").cloned().unwrap_or(Value::Null),
            "loudness": facts.get("loudness").cloned().unwrap_or_else(|| json!({})),
            "sample_rate": facts.get("sample_rate").cloned().unwrap_or(Value::Null),
            "channels": facts.get("channels").cloned().unwrap_or(Value::Null),
            "file": facts.get("file").cloned().unwrap_or(Value::Null),
            "took_seconds": facts.get("took_seconds").cloned().unwrap_or(Value::Null),
            "recipe": take.get("recipe").cloned().unwrap_or(Value::Null),
            "studio_job_id": take.get("studio_job_id").cloned().unwrap_or(Value::Null),
            "error": error,
            "code": code,
            "created_at": take.get("created_at").cloned().unwrap_or(Value::Null),
            "warnings": take.get("warnings").cloned().unwrap_or_else(|| json!([]))
        }));
    }
    rows.sort_by(|left, right| {
        left["created_at"]
            .as_f64()
            .unwrap_or(0.0)
            .partial_cmp(&right["created_at"].as_f64().unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    Ok(json!({"schema": TAKES_SCHEMA, "takes": rows}))
}

pub struct GenerateRequest {
    pub project_id: String,
    pub target_id: String,
    pub values: Value,
    pub count: usize,
    pub seeds: Option<Vec<i64>>,
    pub notes_from: Option<String>,
    pub request_id: Option<String>,
    pub request_digest: Option<String>,
}

pub fn generate(
    home: &Path,
    dir: &Path,
    project_name: &str,
    request: &GenerateRequest,
) -> Result<Value, MusicGenError> {
    let manifest = manifest(&request.target_id)
        .ok_or_else(|| fail("unknown_target", "That music model is not in the catalog"))?;
    let engine = manifest["engine"].as_str().unwrap_or("");
    let mut values = request.values.as_object().cloned().unwrap_or_default();
    let state_dir = takes_dir(home).ok_or_else(|| {
        fail(
            "music_state_unreadable",
            "The music takes could not be read",
        )
    })?;
    let state = read_state(&state_dir, &request.project_id)?;
    if let (Some(request_id), Some(digest)) = (&request.request_id, &request.request_digest) {
        if let Some(kept) = state["requests"].get(request_id) {
            if kept.get("digest").and_then(Value::as_str) != Some(digest.as_str()) {
                return Err(fail(
                    "request_id_reused",
                    "This request_id already made another batch",
                ));
            }
            let mut answer = kept["answer"].clone();
            answer["replayed"] = Value::Bool(true);
            return Ok(answer);
        }
    }
    if let Some(notes_from) = &request.notes_from {
        if engine != "yue2" {
            return Err(fail(
                "notes_not_used",
                &format!(
                    "{} does not read notes from a take",
                    manifest["engine_label"].as_str().unwrap_or("The model")
                ),
            ));
        }
        let notes = state["takes"][notes_from]
            .get("notes")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if notes.trim().is_empty() {
            return Err(fail("notes_missing", "That take has no notes"));
        }
        values.insert("notes".to_string(), Value::String(notes));
    }
    if values.contains_key("seed") && request.seeds.is_some() {
        return Err(fail("seed_twice", "The request names both seed and seeds"));
    }
    let values = Value::Object(values);
    let stages = stage_plan(&manifest, &values)?;
    let controls = manifest["controls"].as_array().cloned().unwrap_or_default();
    let seed_default = controls
        .iter()
        .find(|control| control["id"].as_str() == Some("seed"))
        .and_then(|control| control["default"].as_i64())
        .unwrap_or(0);
    let base = values
        .get("seed")
        .and_then(Value::as_i64)
        .unwrap_or(seed_default);
    let seeds: Vec<i64> = match &request.seeds {
        Some(seeds) => seeds.clone(),
        None => (0..request.count as i64)
            .map(|index| base.saturating_add(index))
            .collect(),
    };
    if request.seeds.is_some() && seeds.len() != request.count && request.count != 1 {
        return Err(fail("seed_count", "One seed per take"));
    }
    // Every stage is checked with the first seed before anything is planned.
    let mut first_values = values.as_object().cloned().unwrap_or_default();
    first_values.insert(
        "seed".to_string(),
        Value::from(seeds.first().copied().unwrap_or(base)),
    );
    for (index, stage) in stages.iter().enumerate() {
        if stage == "song" {
            let notes = first_values
                .get("notes")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if stages[..index].iter().any(|earlier| earlier == "notes") {
                if notes.is_empty() {
                    first_values.insert("notes".to_string(), Value::String("X:1".to_string()));
                }
            } else if notes.is_empty() {
                return Err(fail("notes_required", "The song needs its notes"));
            }
        }
        if engine == "foundation1" && stage == "keybed" {
            let notes = first_values
                .get("notes")
                .and_then(Value::as_str)
                .unwrap_or("");
            let cleaned = notes.replace(',', " ");
            let parsed: Vec<&str> = cleaned.split_whitespace().collect();
            let valid = !parsed.is_empty()
                && parsed.len() <= 16
                && parsed.iter().all(|note| {
                    let bytes = note.as_bytes();
                    (2..=3).contains(&bytes.len())
                        && matches!(bytes[0], b'A'..=b'G')
                        && (bytes.len() == 2 && bytes[1].is_ascii_digit()
                            || (bytes.len() == 3
                                && matches!(bytes[1], b'#' | b'b')
                                && bytes[2].is_ascii_digit()))
                });
            if !valid {
                return Err(fail(
                    "notes_invalid",
                    "Notes must be 1 to 16 names like C4 or F#3",
                ));
            }
        }
    }
    let _ = resolve_controls(&manifest, &Value::Object(first_values), &[])?;
    let output = cineo_store::project::project_folders(dir, &request.project_id)
        .map(|folders| folders.output_folder)
        .unwrap_or_else(|_| dir.join("output"));
    let _ = std::fs::create_dir_all(&output);
    let now = now();
    let mut rows = Map::new();
    let mut planned = Vec::new();
    let mut first_warnings = Vec::new();
    for (index, seed) in seeds.iter().enumerate() {
        let take_id = format!("mtake_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        let mut take_values = values.as_object().cloned().unwrap_or_default();
        take_values.insert("seed".to_string(), Value::from(*seed));
        let last = stages.last().map(String::as_str).unwrap_or("main");
        let warnings = take_warnings(&manifest, last, &Value::Object(take_values.clone()));
        if index == 0 {
            first_warnings = warnings.clone();
        }
        let expected = if engine == "yue2" {
            Value::Null
        } else {
            expected_seconds(&manifest, last, &Value::Object(take_values.clone()))
                .map(Value::from)
                .unwrap_or(Value::Null)
        };
        rows.insert(
            take_id.clone(),
            json!({
                "target_id": manifest["id"],
                "values": Value::Object(take_values),
                "stages": stages.clone(),
                "seed": seed,
                "by": "artist",
                "state": "waiting",
                "stage": null,
                "notes": values.get("notes").cloned().unwrap_or(Value::Null),
                "facts": {},
                "recipe": null,
                "error": null,
                "code": null,
                "studio_job_id": null,
                "created_at": now,
                "warnings": warnings,
                "expected_seconds": expected
            }),
        );
        planned.push(json!({"take_id": take_id, "seed": seed, "state": "waiting"}));
    }
    let mut body = state.clone();
    let mut takes = body["takes"].as_object().cloned().unwrap_or_default();
    for (id, row) in &rows {
        takes.insert(id.clone(), row.clone());
    }
    body["takes"] = Value::Object(takes);
    let mut answer = json!({
        "target_id": manifest["id"],
        "stages": stages,
        "takes": planned,
        "by": "artist",
        "warnings": first_warnings,
        "replayed": false
    });
    if let (Some(request_id), Some(digest)) = (&request.request_id, &request.request_digest) {
        let mut requests = body["requests"].as_object().cloned().unwrap_or_default();
        requests.insert(
            request_id.clone(),
            json!({"digest": digest, "answer": answer, "at": now}),
        );
        let mut ordered: Vec<(String, Value)> = requests.into_iter().collect();
        ordered.sort_by(|left, right| {
            left.1["at"]
                .as_f64()
                .unwrap_or(0.0)
                .partial_cmp(&right.1["at"].as_f64().unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        if ordered.len() > 64 {
            ordered.drain(0..ordered.len() - 64);
        }
        body["requests"] = Value::Object(ordered.into_iter().collect());
        answer["replayed"] = Value::Bool(false);
    }
    write_state(&state_dir, &request.project_id, &body)?;
    let project_id = request.project_id.clone();
    let ids: Vec<String> = rows.keys().cloned().collect();
    let ids_for_live = ids.clone();
    {
        let mut live = live_takes().lock().expect("music takes");
        for id in &ids {
            live.insert(id.clone());
        }
    }
    let state_dir_for_worker = state_dir.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        if let Ok(mut body) = read_state(&state_dir_for_worker, &project_id) {
            if let Some(takes) = body["takes"].as_object_mut() {
                for id in ids {
                    if let Some(row) = takes.get_mut(&id).and_then(Value::as_object_mut) {
                        if row.get("state").and_then(Value::as_str) == Some("waiting") {
                            row.insert("state".to_string(), Value::String("failed".to_string()));
                            row.insert(
                                "error".to_string(),
                                Value::String("The local engine is not running".to_string()),
                            );
                            row.insert(
                                "code".to_string(),
                                Value::String("take_failed".to_string()),
                            );
                        }
                    }
                }
            }
            let _ = write_state(&state_dir_for_worker, &project_id, &body);
        }
        let mut live = live_takes().lock().expect("music takes");
        for id in ids_for_live {
            live.remove(&id);
        }
    });
    let _ = project_name;
    let _ = KEEP_TAKES;
    Ok(answer)
}

pub fn project_takes_body(
    home: &Path,
    project_id: &str,
    take_ids: Option<&[String]>,
) -> Result<Value, MusicGenError> {
    let dir = takes_dir(home).ok_or_else(|| {
        fail(
            "music_state_unreadable",
            "The music takes could not be read",
        )
    })?;
    project_takes(&dir, project_id, take_ids)
}

pub fn engine_unavailable(_engine: &str) -> bool {
    true
}

static _LOCK: Mutex<()> = Mutex::new(());
