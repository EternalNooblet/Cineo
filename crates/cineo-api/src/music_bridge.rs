#![allow(dead_code)]
//! The Music renderer bridge (`core/dashboard/music_bridge.py`): one bounded,
//! path-free snapshot per window, pending named actions and acknowledgements.
//! Every document is compact, sorted-key JSON exactly like the Python writer.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::{json, Map, Value};

use crate::music_cache;
use crate::music_contracts;

pub const STATE_SCHEMA: &str = "studio.music-ui-state/1";
pub const ACTION_SCHEMA: &str = "studio.music-ui-action/1";
pub const ACK_SCHEMA: &str = "studio.music-ui-ack/1";

const ALLOWED_ACTIONS: [&str; 30] = [
    "set_selection",
    "seek",
    "play",
    "pause",
    "set_loop",
    "return_to_in",
    "reveal_playhead",
    "set_layers",
    "mark_in",
    "mark_out",
    "fit_selection",
    "clear_range",
    "analyse",
    "stop_analysis",
    "show_engine",
    "play_song",
    "set_snap",
    "set_tempo_factor",
    "nudge_grid",
    "beat_here",
    "add_marker",
    "set_cue",
    "jump_cue",
    "jump_bars",
    "set_bar_one",
    "set_meter",
    "set_audio_mode",
    "stems",
    "set_rows",
    "set_inspector",
];

const MUSIC_KEYS: [&str; 5] = ["key", "accents", "energy", "layers", "timing"];
const MUSIC_OPTIONAL_KEYS: [&str; 5] = ["tempo", "editor", "markers", "inspector", "readout"];
const INSPECTOR_TABS: [&str; 4] = ["song", "history", "marker", "stem"];
const PLAY_MODES: [&str; 2] = ["song", "range"];
const TEMPO_KEYS: [&str; 6] = [
    "word",
    "reason",
    "status",
    "meter_status",
    "engine",
    "decoder",
];
const TRUST_WORDS: [&str; 4] = ["sure", "unsure", "varies", "unknown"];
const ENGINE_IDS: [&str; 2] = ["beat_this", "librosa_v6"];
const LAYER_KEYS: [&str; 2] = ["accents", "energy"];
const TIMING_STATES: [&str; 6] = ["none", "default", "dirty", "saving", "saved", "conflict"];
const KEY_NAMES: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
];

#[derive(Debug, Clone)]
pub struct BridgeError(pub String);

impl std::fmt::Display for BridgeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for BridgeError {}

fn fail(message: &str) -> BridgeError {
    BridgeError(message.to_string())
}

fn window_id(value: &str) -> Result<String, BridgeError> {
    let ok = value.len() == 36
        && value.starts_with("win_")
        && value[4..]
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    if ok {
        Ok(value.to_string())
    } else {
        Err(fail("window_id is invalid"))
    }
}

fn action_id(value: &str) -> Result<String, BridgeError> {
    let ok = value.len() == 36
        && value.starts_with("act_")
        && value[4..]
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    if ok {
        Ok(value.to_string())
    } else {
        Err(fail("action_id is invalid"))
    }
}

fn finite(value: &Value, label: &str, minimum: Option<f64>) -> Result<f64, BridgeError> {
    let Some(number) = value.as_f64() else {
        return Err(fail(&format!("{label} must be a finite number")));
    };
    if !number.is_finite() {
        return Err(fail(&format!("{label} must be a finite number")));
    }
    if let Some(minimum) = minimum {
        if number < minimum {
            return Err(fail(&format!("{label} is out of range")));
        }
    }
    Ok(number)
}

fn optional_text(
    value: &Value,
    label: &str,
    maximum: usize,
) -> Result<Option<String>, BridgeError> {
    if value.is_null() {
        return Ok(None);
    }
    let Some(text) = value.as_str() else {
        return Err(fail(&format!("{label} is invalid")));
    };
    if text.chars().count() > maximum {
        return Err(fail(&format!("{label} is invalid")));
    }
    Ok(Some(text.to_string()))
}

fn keys(
    value: &Value,
    label: &str,
    required: &[&str],
    optional: &[&str],
) -> Result<Map<String, Value>, BridgeError> {
    let Some(object) = value.as_object() else {
        return Err(fail(&format!("{label} fields are invalid")));
    };
    if required.iter().any(|key| !object.contains_key(*key))
        || object
            .keys()
            .any(|key| !required.contains(&key.as_str()) && !optional.contains(&key.as_str()))
    {
        return Err(fail(&format!("{label} fields are invalid")));
    }
    Ok(object.clone())
}

fn exact_keys(
    value: &Value,
    label: &str,
    required: &[&str],
) -> Result<Map<String, Value>, BridgeError> {
    keys(value, label, required, &[])
}

fn validate_timing(value: &Value) -> Result<(), BridgeError> {
    let object = keys(
        value,
        "music.timing",
        &["state", "preview_bpm", "bar_one"],
        &["beats_per_bar", "bars"],
    )?;
    if !object["state"]
        .as_str()
        .is_some_and(|state| TIMING_STATES.contains(&state))
    {
        return Err(fail("music.timing.state is invalid"));
    }
    for name in ["preview_bpm", "bar_one"] {
        if !object[name].is_null() {
            finite(&object[name], &format!("music.timing.{name}"), Some(0.0))?;
        }
    }
    if !object["beats_per_bar"].is_null() {
        let value = object["beats_per_bar"]
            .as_i64()
            .ok_or_else(|| fail("music.timing.beats_per_bar is invalid"))?;
        if !(1..=32).contains(&value) {
            return Err(fail("music.timing.beats_per_bar is invalid"));
        }
    }
    if !object["bars"].is_null() {
        let value = object["bars"]
            .as_i64()
            .ok_or_else(|| fail("music.timing.bars is invalid"))?;
        if value < 1 {
            return Err(fail("music.timing.bars is invalid"));
        }
    }
    Ok(())
}

fn validate_music_block(value: &Value) -> Result<(), BridgeError> {
    let Some(object) = value.as_object() else {
        return Err(fail("music fields are invalid"));
    };
    if !MUSIC_KEYS.iter().all(|key| object.contains_key(*key))
        || object.keys().any(|key| {
            !MUSIC_KEYS.contains(&key.as_str()) && !MUSIC_OPTIONAL_KEYS.contains(&key.as_str())
        })
    {
        return Err(fail("music fields are invalid"));
    }
    if !object["key"].is_null() {
        let key = exact_keys(&object["key"], "music.key", &["name", "mode", "sure"])?;
        let name = key["name"].as_str().unwrap_or("");
        let mode = key["mode"].as_str().unwrap_or("");
        if !KEY_NAMES.contains(&name)
            || !matches!(mode, "major" | "minor")
            || !key["sure"].is_boolean()
        {
            return Err(fail("music.key is invalid"));
        }
    }
    let accents = exact_keys(&object["accents"], "music.accents", &["count", "strongest"])?;
    let count = accents["count"]
        .as_i64()
        .ok_or_else(|| fail("music.accents.count is invalid"))?;
    if !(0..=100_000).contains(&count) {
        return Err(fail("music.accents.count is invalid"));
    }
    let strongest = accents["strongest"]
        .as_array()
        .ok_or_else(|| fail("music.accents.strongest is invalid"))?;
    if strongest.len() > 8 {
        return Err(fail("music.accents.strongest is invalid"));
    }
    for row in strongest {
        let row = exact_keys(row, "music.accents.strongest row", &["time", "level"])?;
        finite(&row["time"], "music.accents.time", Some(0.0))?;
        let level = finite(&row["level"], "music.accents.level", Some(0.0))?;
        if level > 1.0 {
            return Err(fail("music.accents.level is invalid"));
        }
    }
    let energy = exact_keys(&object["energy"], "music.energy", &["points", "peak_time"])?;
    let points = energy["points"]
        .as_i64()
        .ok_or_else(|| fail("music.energy.points is invalid"))?;
    if !(0..=1_000_000).contains(&points) {
        return Err(fail("music.energy.points is invalid"));
    }
    if !energy["peak_time"].is_null() {
        finite(&energy["peak_time"], "music.energy.peak_time", Some(0.0))?;
    }
    let layers = exact_keys(&object["layers"], "music.layers", &LAYER_KEYS)?;
    if !LAYER_KEYS.iter().all(|key| layers[*key].is_boolean()) {
        return Err(fail("music.layers is invalid"));
    }
    validate_timing(&object["timing"])?;
    if let Some(tempo) = object.get("tempo") {
        let tempo = exact_keys(tempo, "music.tempo", &TEMPO_KEYS)?;
        let word = tempo["word"].as_str().unwrap_or("");
        if !TRUST_WORDS.contains(&word) {
            return Err(fail("music.tempo.word is invalid"));
        }
        if !tempo["engine"].is_null()
            && !tempo["engine"]
                .as_str()
                .is_some_and(|engine| ENGINE_IDS.contains(&engine))
        {
            return Err(fail("music.tempo.engine is invalid"));
        }
        for name in ["reason", "status", "meter_status", "decoder"] {
            if !tempo[name].is_null() {
                let ok = tempo[name].as_str().is_some_and(|text| {
                    (1..=24).contains(&text.len())
                        && text
                            .bytes()
                            .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
                });
                if !ok {
                    return Err(fail(&format!("music.tempo.{name} is invalid")));
                }
            }
        }
    }
    if let Some(editor) = object.get("editor") {
        let editor = exact_keys(editor, "music.editor", &["play_mode", "loop", "snap"])?;
        if !editor["play_mode"].is_null()
            && !editor["play_mode"]
                .as_str()
                .is_some_and(|mode| PLAY_MODES.contains(&mode))
        {
            return Err(fail("music.editor.play_mode is invalid"));
        }
        if !editor["loop"].is_boolean() || !editor["snap"].is_boolean() {
            return Err(fail("music.editor flags are invalid"));
        }
    }
    if let Some(markers) = object.get("markers") {
        let markers = markers
            .as_array()
            .ok_or_else(|| fail("music.markers is invalid"))?;
        if markers.len() > 200 {
            return Err(fail("music.markers is invalid"));
        }
        let re =
            Regex::new(r"^music:[0-9a-f]{12}:(?:m[0-9]{1,6}|cue[1-9])$").expect("marker regex");
        for row in markers {
            let row = exact_keys(
                row,
                "music.markers row",
                &["id", "time", "frame", "cue", "by"],
            )?;
            if !row["id"].as_str().is_some_and(|id| re.is_match(id)) {
                return Err(fail("music.markers id is invalid"));
            }
            finite(&row["time"], "music.markers.time", Some(0.0))?;
            let frame = row["frame"]
                .as_i64()
                .ok_or_else(|| fail("music.markers frame is invalid"))?;
            if frame < 0 {
                return Err(fail("music.markers frame is invalid"));
            }
            if !row["cue"].is_null() {
                let cue = row["cue"]
                    .as_i64()
                    .ok_or_else(|| fail("music.markers cue is invalid"))?;
                if !(1..=9).contains(&cue) {
                    return Err(fail("music.markers cue is invalid"));
                }
            }
            if !matches!(row["by"].as_str(), Some("artist" | "hermes")) {
                return Err(fail("music.markers by is invalid"));
            }
        }
    }
    if let Some(readout) = object.get("readout") {
        let readout = keys(
            readout,
            "music.readout",
            &["bar_beat", "level"],
            &["sections", "pickup"],
        )?;
        if !readout["bar_beat"].is_null() {
            let ok = readout["bar_beat"].as_str().is_some_and(|text| {
                text == "–" || {
                    let mut parts = text.split('.');
                    let bar = parts.next().unwrap_or("");
                    let beat = parts.next().unwrap_or("");
                    parts.next().is_none()
                        && (1..=5).contains(&bar.len())
                        && bar.bytes().all(|byte| byte.is_ascii_digit())
                        && (1..=2).contains(&beat.len())
                        && beat.bytes().all(|byte| byte.is_ascii_digit())
                }
            });
            if !ok {
                return Err(fail("music.readout.bar_beat is invalid"));
            }
        }
        if !readout["level"].is_null() {
            let level = finite(&readout["level"], "music.readout.level", Some(0.0))?;
            if level > 100.0 {
                return Err(fail("music.readout.level is invalid"));
            }
        }
        if let Some(pickup) = readout.get("pickup") {
            finite(pickup, "music.readout.pickup", Some(0.0))?;
        }
        if let Some(sections) = readout.get("sections") {
            let sections = sections
                .as_array()
                .ok_or_else(|| fail("music.readout.sections is invalid"))?;
            if sections.len() > 64 {
                return Err(fail("music.readout.sections is invalid"));
            }
            for row in sections {
                let row = exact_keys(row, "music.readout.sections row", &["name", "time", "bar"])?;
                let name = row["name"].as_str().unwrap_or("");
                if name.is_empty() || name.chars().count() > 40 {
                    return Err(fail("music.readout.sections row is invalid"));
                }
                finite(&row["time"], "music.readout.sections.time", Some(0.0))?;
                if !row["bar"].is_null() {
                    let bar = row["bar"]
                        .as_i64()
                        .ok_or_else(|| fail("music.readout.sections.bar is invalid"))?;
                    if bar < 1 {
                        return Err(fail("music.readout.sections.bar is invalid"));
                    }
                }
            }
        }
    }
    if let Some(inspector) = object.get("inspector") {
        let inspector = keys(inspector, "music.inspector", &["open", "tab"], &["markers"])?;
        if !inspector["open"].is_boolean()
            || !inspector["tab"]
                .as_str()
                .is_some_and(|tab| INSPECTOR_TABS.contains(&tab))
        {
            return Err(fail("music.inspector is invalid"));
        }
        if let Some(markers) = inspector.get("markers") {
            let ok = markers
                .as_str()
                .is_some_and(|text| !text.is_empty() && text.chars().count() <= 40);
            if !ok {
                return Err(fail("music.inspector.markers is invalid"));
            }
        }
    }
    Ok(())
}

pub fn validate_state(state: &Value) -> Result<Value, BridgeError> {
    let Some(object) = state.as_object() else {
        return Err(fail("state must be an object"));
    };
    let expected = [
        "schema",
        "context_key",
        "context_epoch",
        "project_id",
        "active_tab",
        "surface_visible",
        "track",
        "analysis",
        "selection",
        "transport",
        "notice",
    ];
    if object
        .keys()
        .any(|key| key != "music" && !expected.contains(&key.as_str()))
        || expected.iter().any(|key| !object.contains_key(*key))
    {
        return Err(fail("state fields are invalid"));
    }
    if let Some(music) = object.get("music") {
        validate_music_block(music)?;
    }
    if object["schema"].as_str() != Some(STATE_SCHEMA) {
        return Err(fail("state schema is invalid"));
    }
    for (key, maximum) in [
        ("context_key", 160),
        ("context_epoch", 160),
        ("active_tab", 32),
    ] {
        let ok = object[key]
            .as_str()
            .is_some_and(|text| !text.is_empty() && text.chars().count() <= maximum);
        if !ok {
            return Err(fail(&format!("{key} is invalid")));
        }
    }
    if !object["project_id"].is_null() {
        let ok = object["project_id"].as_str().is_some_and(|project| {
            project.len() == 36
                && project.starts_with("prj_")
                && project[4..]
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        });
        if !ok {
            return Err(fail("project_id is invalid"));
        }
    }
    if !object["surface_visible"].is_boolean() {
        return Err(fail("surface_visible is invalid"));
    }
    let track = keys(
        &object["track"],
        "track",
        &["selected", "name", "sha256", "duration"],
        &[],
    )?;
    if !track["selected"].is_boolean() {
        return Err(fail("track.selected is invalid"));
    }
    let name = optional_text(&track["name"], "track.name", 260)?;
    if !track["sha256"].is_null() {
        let ok = track["sha256"].as_str().is_some_and(|sha| {
            sha.len() == 64
                && sha
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        });
        if !ok {
            return Err(fail("track.sha256 is invalid"));
        }
    }
    if !track["duration"].is_null() {
        finite(&track["duration"], "track.duration", Some(0.0))?;
    }
    if track["selected"].as_bool().unwrap_or(false) && name.is_none() {
        return Err(fail("selected track needs a name"));
    }
    let analysis = exact_keys(
        &object["analysis"],
        "analysis",
        &["status", "available", "duration"],
    )?;
    if !matches!(
        analysis["status"].as_str(),
        Some("none" | "loading" | "ready" | "error")
    ) || !analysis["available"].is_boolean()
    {
        return Err(fail("analysis status is invalid"));
    }
    if !analysis["duration"].is_null() {
        finite(&analysis["duration"], "analysis.duration", Some(0.0))?;
    }
    if !object["selection"].is_null() {
        let selection = exact_keys(&object["selection"], "selection", &["start", "end"])?;
        let start = finite(&selection["start"], "selection.start", Some(0.0))?;
        let end = finite(&selection["end"], "selection.end", Some(0.0))?;
        if end <= start {
            return Err(fail("selection range is invalid"));
        }
    }
    let transport = exact_keys(
        &object["transport"],
        "transport",
        &[
            "status",
            "ready",
            "playing",
            "logical_time",
            "media_duration",
            "error_code",
        ],
    )?;
    let status = transport["status"].as_str().unwrap_or("");
    if status.chars().count() > 40 {
        return Err(fail("transport.status is invalid"));
    }
    if !transport["ready"].is_boolean() || !transport["playing"].is_boolean() {
        return Err(fail("transport flags are invalid"));
    }
    for key in ["logical_time", "media_duration"] {
        if !transport[key].is_null() {
            finite(&transport[key], &format!("transport.{key}"), Some(0.0))?;
        }
    }
    optional_text(&transport["error_code"], "transport.error_code", 96)?;
    let notice = exact_keys(&object["notice"], "notice", &["tone", "text"])?;
    if !matches!(
        notice["tone"].as_str(),
        Some("info" | "success" | "warning" | "error")
    ) {
        return Err(fail("notice.tone is invalid"));
    }
    let text = notice["text"].as_str().unwrap_or("");
    if text.chars().count() > 240 {
        return Err(fail("notice.text is invalid"));
    }
    Ok(state.clone())
}

fn semantic_state(state: &Value) -> String {
    let mut clone = state.clone();
    if let Some(transport) = clone.get_mut("transport").and_then(Value::as_object_mut) {
        transport.insert("logical_time".to_string(), Value::from(0));
    }
    music_contracts::canonical_json(&clone)
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

pub struct MusicBridgeStore {
    root: PathBuf,
}

impl MusicBridgeStore {
    pub fn new(home: &Path) -> Result<Self, BridgeError> {
        let root = music_cache::bridge_dir(home)
            .ok_or_else(|| fail("Music bridge storage is unavailable"))?;
        Ok(Self { root })
    }

    fn state_path(&self, window_id: &str) -> PathBuf {
        self.root.join("states").join(format!("{window_id}.json"))
    }

    fn action_dir(&self, window_id: &str) -> PathBuf {
        self.root.join("actions").join(window_id)
    }

    fn pending_path(&self, window_id: &str, action_id: &str) -> PathBuf {
        self.action_dir(window_id)
            .join("pending")
            .join(format!("{action_id}.json"))
    }

    fn ack_path(&self, window_id: &str, action_id: &str) -> PathBuf {
        self.action_dir(window_id)
            .join("acks")
            .join(format!("{action_id}.json"))
    }

    fn read_json(path: &Path) -> Option<Value> {
        let text = std::fs::read_to_string(path).ok()?;
        serde_json::from_str::<Value>(&text)
            .ok()
            .filter(Value::is_object)
    }

    fn write_json(path: &Path, value: &Value) -> Result<(), BridgeError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|_| fail("Music bridge storage is unavailable"))?;
        }
        let bytes = music_contracts::canonical_json(value).into_bytes();
        cineo_store::atomic_write(path, &bytes, 0o600)
            .map_err(|_| fail("Music bridge storage is unavailable"))
    }

    pub fn write_snapshot(&self, window: &str, state: &Value) -> Result<Value, BridgeError> {
        let window = window_id(window)?;
        let state = validate_state(state)?;
        let path = self.state_path(&window);
        let previous = Self::read_json(&path);
        let previous_state = previous.as_ref().and_then(|record| record.get("state"));
        let mut revision = previous
            .as_ref()
            .and_then(|record| record.get("revision"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let changed = previous_state
            .map(|previous| semantic_state(previous) != semantic_state(&state))
            .unwrap_or(true);
        if changed {
            revision += 1;
        }
        let record = json!({
            "schema": STATE_SCHEMA,
            "window_id": window,
            "revision": revision,
            "observed_at": now(),
            "state": state
        });
        Self::write_json(&path, &record)?;
        Ok(record)
    }

    pub fn pending_actions(
        &self,
        window: &str,
        since: f64,
        context_epoch: Option<&str>,
    ) -> Result<Vec<Value>, BridgeError> {
        let window = window_id(window)?;
        let pending = self.action_dir(&window).join("pending");
        let Ok(entries) = std::fs::read_dir(&pending) else {
            return Ok(Vec::new());
        };
        let moment = now();
        let mut rows = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(record) = Self::read_json(&path) else {
                continue;
            };
            let Some(found_window) = record.get("window_id").and_then(Value::as_str) else {
                continue;
            };
            let Some(found_action) = record.get("action_id").and_then(Value::as_str) else {
                continue;
            };
            let Some(action) = record.get("action").and_then(Value::as_str) else {
                continue;
            };
            let expires = record
                .get("expires_at")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            if found_window != window || expires <= moment {
                let _ = std::fs::remove_file(&path);
                continue;
            }
            let created = record
                .get("created_at")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            if created < since {
                continue;
            }
            if context_epoch.is_some_and(|epoch| {
                record.get("context_epoch").and_then(Value::as_str) != Some(epoch)
                    && !record["context_epoch"].is_null()
            }) {
                continue;
            }
            if action_id(found_action).is_err()
                || !ALLOWED_ACTIONS.contains(&action)
                || !record.get("payload").is_some_and(Value::is_object)
            {
                continue;
            }
            rows.push(record);
        }
        rows.sort_by(|left, right| {
            let left_time = left
                .get("created_at")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let right_time = right
                .get("created_at")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            left_time
                .partial_cmp(&right_time)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    left.get("action_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .cmp(right.get("action_id").and_then(Value::as_str).unwrap_or(""))
                })
        });
        Ok(rows)
    }

    pub fn ack_action(
        &self,
        window: &str,
        action: &str,
        ack: &Value,
    ) -> Result<Value, BridgeError> {
        let window = window_id(window)?;
        let action = action_id(action)?;
        let ack = exact_keys(
            ack,
            "ack",
            &[
                "ok",
                "reason_code",
                "message",
                "applied",
                "revision",
                "context_epoch",
            ],
        )?;
        if !ack["ok"].is_boolean()
            || (!ack["reason_code"].is_null() && !ack["reason_code"].is_string())
        {
            return Err(fail("ack result is invalid"));
        }
        if !ack["message"].is_null() {
            let text = ack["message"].as_str().unwrap_or("");
            if text.chars().count() > 240 || !ack["message"].is_string() {
                return Err(fail("ack message is invalid"));
            }
        }
        if !ack["applied"].is_null() && !ack["applied"].is_object() {
            return Err(fail("ack applied state is invalid"));
        }
        let revision = ack["revision"]
            .as_i64()
            .ok_or_else(|| fail("ack revision is invalid"))?;
        if revision < 0 {
            return Err(fail("ack revision is invalid"));
        }
        let Some(context_epoch) = ack["context_epoch"].as_str() else {
            return Err(fail("ack context_epoch is invalid"));
        };
        if context_epoch.chars().count() > 160 {
            return Err(fail("ack context_epoch is invalid"));
        }
        let mut record = Map::new();
        record.insert("schema".to_string(), Value::String(ACK_SCHEMA.to_string()));
        record.insert("action_id".to_string(), Value::String(action.clone()));
        record.insert("window_id".to_string(), Value::String(window.clone()));
        for (key, value) in ack {
            record.insert(key, value);
        }
        let record = Value::Object(record);
        Self::write_json(&self.ack_path(&window, &action), &record)?;
        let _ = std::fs::remove_file(self.pending_path(&window, &action));
        Ok(record)
    }
}
