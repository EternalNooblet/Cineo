#![allow(clippy::too_many_lines, clippy::result_large_err)]
//! `/api/image/bridge/*`: the Image workbench renderer bridge
//! (`core/dashboard/image_bridge.py`). The pane posts path-free snapshots and
//! polls bounded named actions queued by the agent tools, applies them through
//! its own handlers and acknowledges. Nothing here starts work.
//!
//! Storage and validation mirror the Python store: compact sorted-key JSON,
//! per-window files, a ten second action lifetime and the same finite error
//! envelope. Documents are canonical so a repeated snapshot keeps its revision.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use regex::Regex;
use serde_json::{json, Map, Value};

use crate::AppState;

pub const STATE_SCHEMA: &str = "studio.image-ui-state/1";
pub const ACTION_SCHEMA: &str = "studio.image-ui-action/1";
pub const ACK_SCHEMA: &str = "studio.image-ui-ack/1";
pub const VIEW_SCHEMA: &str = "studio.image-ui-view/1";
pub const KEPT_LIMIT: usize = 20;
pub const VARY_MAX_CELLS: usize = 4;
pub const LORA_MAX: usize = 32;
pub const VIEW_MAX_CHARS: usize = 6_000_000;
pub const VIEW_EDGE: i64 = 2048;
const VIEW_PREFIX: &str = "data:image/jpeg;base64,";

const AXES: [&str; 6] = ["character", "shot", "outfit", "scene", "style", "lora"];
const MAX_SEED: i64 = 9_007_199_254_740_991;
const JOB_STATES: [&str; 10] = [
    "queued",
    "submitting",
    "submitted",
    "running",
    "ready",
    "published",
    "failed",
    "cancelled",
    "quarantined",
    "unknown",
];
const CELL_STATES: [&str; 5] = ["queued", "running", "done", "failed", "skipped"];

const SELECTION_OPS: [&str; 8] = [
    "all", "none", "invert", "grow", "shrink", "feather", "border", "smooth",
];
const SELECTION_OPS_W23: [&str; 5] = ["reselect", "quick_mask", "transform", "save", "load"];
const SELECTION_LOAD_MODES: [&str; 4] = ["new", "add", "subtract", "intersect"];
const SELECTION_TOOLS: [&str; 9] = [
    "move", "hand", "rect", "lasso", "object", "brush", "eraser", "box", "wand",
];
const BOX_INTENTS: [&str; 5] = ["add", "change", "move", "keep", "remove"];
const BOX_MAX: usize = 16;
const BOX_LIMITS: [&str; 2] = ["off", "selection"];
const REFINE_OUTPUTS: [&str; 2] = ["selection", "png"];
const EDIT_MODES: [&str; 4] = ["adjust", "masks", "generate", "crop"];
const WB_MODES: [&str; 6] = ["as_shot", "auto", "daylight", "cloudy", "shade", "flash"];
const WB_STATE_MODES: [&str; 7] = [
    "as_shot", "auto", "daylight", "cloudy", "shade", "flash", "custom",
];
const DEVELOP_PRESET_OPS: [&str; 9] = [
    "copy",
    "paste",
    "save",
    "apply",
    "delete",
    "preview",
    "preview_end",
    "export",
    "import",
];
const DEVELOP_PRESET_FILE_CHARS: usize = 524_288;
const DEVELOP_PRESETS_MAX: usize = 60;
const DEVELOP_PRESET_NAME_MAX: usize = 40;
const DEVELOP_GROUP_IDS: [&str; 7] = [
    "light", "color", "mixer", "grading", "curve", "detail", "effects",
];
const SEED_MODES: [&str; 4] = ["fixed", "increment", "decrement", "random"];
const TARGETED_CHANNELS: [&str; 4] = ["master", "red", "green", "blue"];
const TARGETED_PROPERTIES: [&str; 3] = ["hue", "saturation", "luminance"];
const TARGETED_AMOUNT_MAX: f64 = 255.0;
const GENERATIVE_OPERATIONS: [&str; 5] = ["fill", "replace", "remove", "restyle", "relight"];
const EDIT_MODELS: [&str; 4] = ["qwen-image-2.1", "flux3-klein", "flux2-klein", "krea2"];
const BOX_MODELS: [&str; 3] = ["qwen-image-2.1", "flux3-klein", "flux2-klein"];
const LAYER_MASK_FEATHER_MAX: i64 = 250;
const LIGHT_TONES: [&str; 5] = [
    "warm golden",
    "neutral white",
    "cool blue",
    "soft daylight",
    "dim, moody",
];
const LIGHT_FROM: [&str; 6] = [
    "from the left",
    "from the right",
    "from the front",
    "from behind",
    "from above",
    "from below",
];
const LIGHTS_MAX: i64 = 3;
const LIGHT_OWN_CONTROLS: [&str; 2] = ["strength", "softness"];
const LIGHT_STATE_TONES: [&str; 6] = [
    "warm golden",
    "neutral white",
    "cool blue",
    "soft daylight",
    "dim, moody",
    "custom",
];
const LIGHT_KELVIN: (i64, i64) = (1700, 12000);
const LIGHT_SHAPE_STATES: [&str; 4] = ["none", "reading", "ready", "failed"];
const DEVELOP_MASK_MAX: usize = 8;
const DEVELOP_MASK_COMPONENTS_MAX: usize = 8;
const DEVELOP_MASK_OPS: [&str; 3] = ["add", "subtract", "intersect"];
const DEVELOP_MASK_AI: [&str; 5] = ["subject", "background", "sky", "object", "words"];
const DEVELOP_MASK_RANGES: [&str; 3] = ["luminance", "color", "depth"];
const DEVELOP_MASK_STROKES_MAX: usize = 100;
const DEVELOP_MASK_STROKE_POINTS_MAX: usize = 1000;
const DEVELOP_MASK_COLOR_SAMPLES_MAX: usize = 5;
const DEVELOP_MASK_POINTS_MAX: usize = 16;
const DEVELOP_MASK_WORDS_MAX: usize = 120;
const DEVELOP_HISTORY_ROWS: usize = 61;
const DEVELOP_HISTORY_KINDS: [&str; 2] = ["selection", "develop"];
const COMPARE_MODES: [&str; 2] = ["side", "slider"];
const COMPARE_ZOOM_MIN: f64 = 10.0;
const COMPARE_ZOOM_MAX: f64 = 3200.0;
const SURVEY_MIN: usize = 2;
const SURVEY_MAX: usize = 12;
const COMPARE_LABEL_MAX: usize = 400;
const COMMANDS_MAX: usize = 64;
const CANVAS_ZOOM_MIN: f64 = 0.05;
const CANVAS_ZOOM_MAX: f64 = 32.0;
const EXPORT_EDIT_FORMATS: [&str; 6] = ["png8", "png16", "jpeg", "webp", "tiff8", "tiff16"];
const OUTPAINT_SIDES: [&str; 4] = ["left", "top", "right", "bottom"];
const OUTPAINT_JOB_STATES: [&str; 6] = [
    "submitting",
    "queued",
    "running",
    "stopping",
    "loading",
    "failed",
];

#[derive(Debug, Clone)]
pub struct BridgeError {
    pub message: String,
    pub unavailable: bool,
}

impl BridgeError {
    fn validation(message: &str) -> Self {
        Self {
            message: message.to_string(),
            unavailable: false,
        }
    }

    fn unavailable() -> Self {
        Self {
            message: "Image bridge storage is unavailable".to_string(),
            unavailable: true,
        }
    }
}

impl std::fmt::Display for BridgeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for BridgeError {}

fn fail<T>(message: &str) -> Result<T, BridgeError> {
    Err(BridgeError::validation(message))
}

fn re_window() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^win_[0-9a-f]{32}$").expect("window regex"))
}

fn re_action() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^act_[0-9a-f]{32}$").expect("action regex"))
}

fn re_job() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^imgjob_[0-9a-f]{32}$").expect("job regex"))
}

fn re_revision() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^imgrev_[0-9a-f]{32}$").expect("revision regex"))
}

fn re_key() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z0-9_]{1,64}$").expect("key regex"))
}

fn re_token() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z0-9_]{1,48}$").expect("token regex"))
}

fn re_owner_scope() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^film_owner:[A-Za-z0-9_\-]{1,80}$").expect("owner regex"))
}

fn lora_file(value: &Value, label: &str) -> Result<String, BridgeError> {
    let Some(text) = value.as_str() else {
        return fail(&format!("{label} is invalid"));
    };
    let Some(stem) = text.strip_suffix(".safetensors") else {
        return fail(&format!("{label} is invalid"));
    };
    if stem.is_empty()
        || stem.chars().count() > 240
        || stem.starts_with('/')
        || stem.starts_with('.')
        || stem
            .chars()
            .any(|ch| ch == '\\' || ch == ':' || (ch as u32) < 0x20)
        || stem.split('/').any(|part| part == "..")
    {
        return fail(&format!("{label} is invalid"));
    }
    Ok(text.to_string())
}

fn re_vary_variable() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^(seed|steps|cfg|sampler|scheduler|profile|lora:[a-z0-9_]{1,64}|axis:(style|shot|scene|outfit))$")
            .expect("vary variable regex")
    })
}

fn re_box_id() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]{0,31}$").expect("box id regex"))
}

fn re_family() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9.-]{0,47}$").expect("family regex"))
}

fn re_format() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(custom|[0-9]{1,2}:[0-9]{1,2})$").expect("format regex"))
}

fn re_command_id() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z][a-z0-9]*(?:-[a-z0-9]+)*$").expect("command regex"))
}

fn re_reason_code() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z0-9_]{1,64}$").expect("reason regex"))
}

fn re_ref_slot() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z][a-z0-9_]{0,40}$").expect("slot regex"))
}

fn re_model_id() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9_.:\-]{0,120}$").expect("model id regex"))
}

fn re_set_model_id() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9_.-]{0,63}$").expect("set model regex"))
}

fn re_set_model_file() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^[A-Za-z0-9_][A-Za-z0-9_. ()+\[\]-]{0,119}(?:/[A-Za-z0-9_][A-Za-z0-9_. ()+\[\]-]{0,119}){0,3}$")
            .expect("set model file regex")
    })
}

fn re_absolute_path() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(^|[\s\"'(=])([A-Za-z]:[\\/]|\\\\[^\\]|/(Users|home|tmp|var|mnt)/)"#)
            .expect("absolute path regex")
    })
}

fn pattern(value: &Value, label: &str, regex: &Regex) -> Result<String, BridgeError> {
    let Some(text) = value.as_str() else {
        return fail(&format!("{label} is invalid"));
    };
    if !regex.is_match(text) {
        return fail(&format!("{label} is invalid"));
    }
    Ok(text.to_string())
}

fn keys<'a>(
    value: &'a Value,
    label: &str,
    required: &[&str],
    optional: &[&str],
) -> Result<&'a Map<String, Value>, BridgeError> {
    let Some(object) = value.as_object() else {
        return fail(&format!("{label} must be an object"));
    };
    if required.iter().any(|key| !object.contains_key(*key))
        || object
            .keys()
            .any(|key| !required.contains(&key.as_str()) && !optional.contains(&key.as_str()))
    {
        return fail(&format!("{label} fields are invalid"));
    }
    Ok(object)
}

fn exact_keys<'a>(
    value: &'a Value,
    label: &str,
    required: &[&str],
) -> Result<&'a Map<String, Value>, BridgeError> {
    keys(value, label, required, &[])
}

fn number(
    value: &Value,
    label: &str,
    minimum: Option<f64>,
    maximum: Option<f64>,
) -> Result<f64, BridgeError> {
    let Some(number) = value.as_f64() else {
        return fail(&format!("{label} must be a finite number"));
    };
    if !number.is_finite() {
        return fail(&format!("{label} must be a finite number"));
    }
    if minimum.is_some_and(|minimum| number < minimum)
        || maximum.is_some_and(|maximum| number > maximum)
    {
        return fail(&format!("{label} is out of range"));
    }
    Ok(number)
}

fn integer(value: &Value, label: &str, minimum: i64, maximum: i64) -> Result<i64, BridgeError> {
    let Some(number) = value.as_i64() else {
        return fail(&format!("{label} is invalid"));
    };
    if number < minimum || number > maximum {
        return fail(&format!("{label} is invalid"));
    }
    Ok(number)
}

fn boolean(value: &Value, label: &str) -> Result<bool, BridgeError> {
    value
        .as_bool()
        .ok_or_else(|| BridgeError::validation(&format!("{label} is invalid")))
}

fn text(
    value: &Value,
    label: &str,
    maximum: usize,
    allow_empty: bool,
    path_free: bool,
) -> Result<String, BridgeError> {
    let Some(value) = value.as_str() else {
        return fail(&format!("{label} is invalid"));
    };
    if value.chars().count() > maximum || (!allow_empty && value.trim().is_empty()) {
        return fail(&format!("{label} is invalid"));
    }
    if path_free && re_absolute_path().is_match(value) {
        return fail(&format!("{label} must not contain a filesystem path"));
    }
    Ok(value.to_string())
}

fn plain_text(value: &Value, label: &str, maximum: usize) -> Result<String, BridgeError> {
    text(value, label, maximum, true, true)
}

fn optional_text(
    value: &Value,
    label: &str,
    maximum: usize,
) -> Result<Option<String>, BridgeError> {
    if value.is_null() {
        return Ok(None);
    }
    plain_text(value, label, maximum).map(Some)
}

fn mask_id(value: &Value, label: &str, all_ok: bool) -> Result<Value, BridgeError> {
    if all_ok && value.as_str() == Some("all") {
        return Ok(Value::String("all".to_string()));
    }
    let number = match value {
        Value::String(text) => {
            let trimmed = text.trim();
            if !trimmed.is_empty() && trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
                trimmed.parse::<i64>().ok()
            } else {
                None
            }
        }
        Value::Number(number) => number.as_i64(),
        _ => None,
    };
    let Some(number) = number else {
        return fail(&format!("{label} is invalid"));
    };
    if !(1..=2_i64.pow(31)).contains(&number) {
        return fail(&format!("{label} is invalid"));
    }
    Ok(Value::from(number))
}

fn points(value: &Value, label: &str) -> Result<Value, BridgeError> {
    let Some(rows) = value.as_array() else {
        return fail(&format!(
            "{label} must be a list of at most {DEVELOP_MASK_POINTS_MAX} points"
        ));
    };
    if rows.len() > DEVELOP_MASK_POINTS_MAX {
        return fail(&format!(
            "{label} must be a list of at most {DEVELOP_MASK_POINTS_MAX} points"
        ));
    }
    let mut out = Vec::new();
    for (index, point) in rows.iter().enumerate() {
        let Some(point) = point.as_array() else {
            return fail(&format!("{label}[{index}] must be [x, y]"));
        };
        if point.len() != 2 {
            return fail(&format!("{label}[{index}] must be [x, y]"));
        }
        out.push(json!([
            number(
                &point[0],
                &format!("{label}[{index}].x"),
                Some(0.0),
                Some(1.0)
            )?,
            number(
                &point[1],
                &format!("{label}[{index}].y"),
                Some(0.0),
                Some(1.0)
            )?
        ]));
    }
    Ok(Value::Array(out))
}

fn mask_point(value: &Value, label: &str) -> Result<Value, BridgeError> {
    let Some(point) = value.as_array() else {
        return fail(&format!("{label} must be [x, y]"));
    };
    if point.len() != 2 {
        return fail(&format!("{label} must be [x, y]"));
    }
    Ok(json!([
        number(&point[0], &format!("{label}.x"), Some(-1.0), Some(2.0))?,
        number(&point[1], &format!("{label}.y"), Some(-1.0), Some(2.0))?
    ]))
}

fn mask_ai(
    component: &Map<String, Value>,
    category: &str,
    state: bool,
) -> Result<Value, BridgeError> {
    let kind = component
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut required = vec!["kind"];
    let mut optional = vec!["op", "invert", "grow", "edge"];
    if state {
        required.extend(["op", "invert", "grow", "edge", "status"]);
        optional.push("reason");
    }
    if kind == "object" {
        let has_points = component.contains_key("points");
        let has_box = component.contains_key("box");
        if has_points == has_box {
            return fail(&format!("{category} needs points or box"));
        }
        required.push(if has_points { "points" } else { "box" });
    } else if kind == "words" {
        required.push("text");
    }
    let component_value = Value::Object(component.clone());
    let object = keys(&component_value, category, &required, &optional)?;
    let mut shape = Map::new();
    shape.insert("kind".to_string(), Value::String(kind.to_string()));
    if kind == "object" && object.contains_key("points") {
        let Some(rows) = object["points"].as_array() else {
            return fail(&format!(
                "{category}.points must be a list of 1 to {DEVELOP_MASK_POINTS_MAX} points"
            ));
        };
        if rows.is_empty() || rows.len() > DEVELOP_MASK_POINTS_MAX {
            return fail(&format!(
                "{category}.points must be a list of 1 to {DEVELOP_MASK_POINTS_MAX} points"
            ));
        }
        let mut clean = Vec::new();
        for (index, point) in rows.iter().enumerate() {
            let at = format!("{category}.points[{index}]");
            let required = if state {
                vec!["x", "y", "label"]
            } else {
                vec!["x", "y"]
            };
            let optional = if state { vec![] } else { vec!["label"] };
            let point = keys(point, &at, &required, &optional)?;
            let mut row = Map::new();
            row.insert(
                "x".to_string(),
                Value::from(number(
                    &point["x"],
                    &format!("{at}.x"),
                    Some(0.0),
                    Some(1.0),
                )?),
            );
            row.insert(
                "y".to_string(),
                Value::from(number(
                    &point["y"],
                    &format!("{at}.y"),
                    Some(0.0),
                    Some(1.0),
                )?),
            );
            if let Some(label) = point.get("label") {
                row.insert(
                    "label".to_string(),
                    Value::from(integer(label, &format!("{at}.label"), 0, 1)?),
                );
            }
            clean.push(Value::Object(row));
        }
        if !clean
            .iter()
            .any(|point| point.get("label").and_then(Value::as_i64).unwrap_or(1) == 1)
        {
            return fail(&format!("{category}.points needs a point with label 1"));
        }
        shape.insert("points".to_string(), Value::Array(clean));
    } else if kind == "object" {
        let Some(box_) = object["box"].as_array() else {
            return fail(&format!("{category}.box must be [x, y, w, h]"));
        };
        if box_.len() != 4 {
            return fail(&format!("{category}.box must be [x, y, w, h]"));
        }
        let mut bounds = Vec::new();
        for value in box_ {
            bounds.push(number(
                value,
                &format!("{category}.box"),
                Some(0.0),
                Some(1.0),
            )?);
        }
        if bounds[2] <= 0.002
            || bounds[3] <= 0.002
            || bounds[0] + bounds[2] > 1.000001
            || bounds[1] + bounds[3] > 1.000001
        {
            return fail(&format!("{category}.box must lie inside the picture"));
        }
        shape.insert("box".to_string(), json!(bounds));
    } else if kind == "words" {
        let words = text(
            &object["text"],
            &format!("{category}.text"),
            DEVELOP_MASK_WORDS_MAX,
            true,
            false,
        )?;
        if words.trim().is_empty() {
            return fail(&format!("{category}.text must not be empty"));
        }
        shape.insert("text".to_string(), Value::String(words));
    }
    if let Some(grow) = object.get("grow") {
        shape.insert(
            "grow".to_string(),
            Value::from(number(
                grow,
                &format!("{category}.grow"),
                Some(-100.0),
                Some(100.0),
            )?),
        );
    }
    if let Some(edge) = object.get("edge") {
        shape.insert(
            "edge".to_string(),
            Value::from(number(
                edge,
                &format!("{category}.edge"),
                Some(-100.0),
                Some(100.0),
            )?),
        );
    }
    if state {
        let Some(status) = object["status"].as_str() else {
            return fail(&format!(
                "{category}.status must be finding, found or failed"
            ));
        };
        if !matches!(status, "finding" | "found" | "failed") {
            return fail(&format!(
                "{category}.status must be finding, found or failed"
            ));
        }
        shape.insert("status".to_string(), Value::String(status.to_string()));
        if let Some(reason) = object.get("reason") {
            shape.insert(
                "reason".to_string(),
                Value::String(text(
                    reason,
                    &format!("{category}.reason"),
                    200,
                    true,
                    false,
                )?),
            );
        }
    }
    Ok(Value::Object(shape))
}

fn mask_gpu_kind(
    component: &Map<String, Value>,
    category: &str,
    state: bool,
) -> Result<Value, BridgeError> {
    let kind = component
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let own: &[&str] = match kind {
        "brush" => &["strokes"],
        "color" => &["samples", "refine"],
        _ => &["range", "smooth"],
    };
    let mut required = vec!["kind"];
    let mut optional = vec!["op", "invert"];
    if state {
        required.extend(["op", "invert"]);
        required.extend(own);
    } else if kind == "brush" {
        required.push("strokes");
    } else if kind == "color" {
        required.push("samples");
    }
    optional.extend(own);
    if kind == "depth" && state {
        required.push("status");
        optional.push("reason");
    }
    let component_value = Value::Object(component.clone());
    let object = keys(&component_value, category, &required, &optional)?;
    let mut shape = Map::new();
    shape.insert("kind".to_string(), Value::String(kind.to_string()));
    if kind == "brush" {
        let Some(strokes) = object["strokes"].as_array() else {
            return fail(&format!(
                "{category}.strokes must be a list of at most {DEVELOP_MASK_STROKES_MAX} strokes"
            ));
        };
        if strokes.len() > DEVELOP_MASK_STROKES_MAX {
            return fail(&format!(
                "{category}.strokes must be a list of at most {DEVELOP_MASK_STROKES_MAX} strokes"
            ));
        }
        let mut out = Vec::new();
        for (index, stroke) in strokes.iter().enumerate() {
            let at = format!("{category}.strokes[{index}]");
            let required = if state {
                vec!["points", "size", "feather", "flow", "density", "mode"]
            } else {
                vec!["points"]
            };
            let optional = if state {
                vec![]
            } else {
                vec!["size", "feather", "flow", "density", "mode"]
            };
            let stroke = keys(stroke, &at, &required, &optional)?;
            let Some(points) = stroke["points"].as_array() else {
                return fail(&format!(
                    "{at}.points must be a list of 1 to {DEVELOP_MASK_STROKE_POINTS_MAX} points"
                ));
            };
            if points.is_empty() || points.len() > DEVELOP_MASK_STROKE_POINTS_MAX {
                return fail(&format!(
                    "{at}.points must be a list of 1 to {DEVELOP_MASK_STROKE_POINTS_MAX} points"
                ));
            }
            let mut clean = Vec::new();
            for (point_index, point) in points.iter().enumerate() {
                let Some(point) = point.as_array() else {
                    return fail(&format!("{at}.points[{point_index}] must be [x, y]"));
                };
                if point.len() != 2 {
                    return fail(&format!("{at}.points[{point_index}] must be [x, y]"));
                }
                clean.push(json!([
                    number(
                        &point[0],
                        &format!("{at}.points[{point_index}].x"),
                        Some(-0.5),
                        Some(1.5)
                    )?,
                    number(
                        &point[1],
                        &format!("{at}.points[{point_index}].y"),
                        Some(-0.5),
                        Some(1.5)
                    )?
                ]));
            }
            let mut item = Map::new();
            item.insert("points".to_string(), Value::Array(clean));
            for (key, (low, high)) in [
                ("size", (1.0, 100.0)),
                ("feather", (0.0, 100.0)),
                ("flow", (1.0, 100.0)),
                ("density", (1.0, 100.0)),
            ] {
                if let Some(value) = stroke.get(key) {
                    item.insert(
                        key.to_string(),
                        Value::from(number(
                            value,
                            &format!("{at}.{key}"),
                            Some(low),
                            Some(high),
                        )?),
                    );
                }
            }
            if let Some(mode) = stroke.get("mode") {
                let Some(mode) = mode.as_str() else {
                    return fail(&format!("{at}.mode must be add or erase"));
                };
                if !matches!(mode, "add" | "erase") {
                    return fail(&format!("{at}.mode must be add or erase"));
                }
                item.insert("mode".to_string(), Value::String(mode.to_string()));
            }
            out.push(Value::Object(item));
        }
        shape.insert("strokes".to_string(), Value::Array(out));
    } else if kind == "color" {
        let Some(samples) = object["samples"].as_array() else {
            return fail(&format!(
                "{category}.samples must be a list of 1 to {DEVELOP_MASK_COLOR_SAMPLES_MAX} samples"
            ));
        };
        if samples.len() > DEVELOP_MASK_COLOR_SAMPLES_MAX || (!state && samples.is_empty()) {
            return fail(&format!(
                "{category}.samples must be a list of 1 to {DEVELOP_MASK_COLOR_SAMPLES_MAX} samples"
            ));
        }
        let mut out = Vec::new();
        for (index, sample) in samples.iter().enumerate() {
            let at = format!("{category}.samples[{index}]");
            let required = if state {
                vec!["x", "y", "w", "h"]
            } else {
                vec!["x", "y"]
            };
            let optional = if state { vec![] } else { vec!["w", "h"] };
            let sample = keys(sample, &at, &required, &optional)?;
            let mut clean = Map::new();
            for key in ["x", "y", "w", "h"] {
                if let Some(value) = sample.get(key) {
                    clean.insert(
                        key.to_string(),
                        Value::from(number(value, &format!("{at}.{key}"), Some(0.0), Some(1.0))?),
                    );
                }
            }
            let x = clean.get("x").and_then(Value::as_f64).unwrap_or(0.0);
            let y = clean.get("y").and_then(Value::as_f64).unwrap_or(0.0);
            let w = clean.get("w").and_then(Value::as_f64).unwrap_or(0.0);
            let h = clean.get("h").and_then(Value::as_f64).unwrap_or(0.0);
            if x + w > 1.000001 || y + h > 1.000001 {
                return fail(&format!("{at} must lie inside the picture"));
            }
            out.push(Value::Object(clean));
        }
        shape.insert("samples".to_string(), Value::Array(out));
        if let Some(refine) = object.get("refine") {
            shape.insert(
                "refine".to_string(),
                Value::from(number(
                    refine,
                    &format!("{category}.refine"),
                    Some(0.0),
                    Some(100.0),
                )?),
            );
        }
    } else {
        if let Some(range) = object.get("range") {
            let Some(range_) = range.as_array() else {
                return fail(&format!("{category}.range must be [lo, hi]"));
            };
            if range_.len() != 2 {
                return fail(&format!("{category}.range must be [lo, hi]"));
            }
            let low = number(
                &range_[0],
                &format!("{category}.range"),
                Some(0.0),
                Some(1.0),
            )?;
            let high = number(
                &range_[1],
                &format!("{category}.range"),
                Some(0.0),
                Some(1.0),
            )?;
            if low > high {
                return fail(&format!("{category}.range must be [lo, hi] with lo <= hi"));
            }
            shape.insert("range".to_string(), json!([low, high]));
        }
        if let Some(smooth) = object.get("smooth") {
            shape.insert(
                "smooth".to_string(),
                Value::from(number(
                    smooth,
                    &format!("{category}.smooth"),
                    Some(0.0),
                    Some(100.0),
                )?),
            );
        }
        if let Some(status) = object.get("status") {
            let Some(status) = status.as_str() else {
                return fail(&format!(
                    "{category}.status must be reading, ready or failed"
                ));
            };
            if !matches!(status, "reading" | "ready" | "failed") {
                return fail(&format!(
                    "{category}.status must be reading, ready or failed"
                ));
            }
            shape.insert("status".to_string(), Value::String(status.to_string()));
            if let Some(reason) = object.get("reason") {
                shape.insert(
                    "reason".to_string(),
                    Value::String(text(
                        reason,
                        &format!("{category}.reason"),
                        200,
                        true,
                        false,
                    )?),
                );
            }
        }
    }
    Ok(Value::Object(shape))
}

fn mask_overlay(value: &Value, label: &str, state: bool) -> Result<Value, BridgeError> {
    let fields = ["show", "mode", "colour", "opacity"];
    let object = if state {
        keys(value, label, &fields, &[])?
    } else {
        keys(value, label, &[], &fields)?
    };
    if object.is_empty() {
        return fail(&format!("{label} needs show, mode, colour or opacity"));
    }
    let mut out = Map::new();
    if let Some(show) = object.get("show") {
        out.insert(
            "show".to_string(),
            Value::Bool(boolean(show, &format!("{label}.show"))?),
        );
    }
    if let Some(mode) = object.get("mode") {
        let Some(mode) = mode.as_str() else {
            return fail(&format!(
                "{label}.mode must be red, mask, bw, black, white or edge"
            ));
        };
        if !matches!(mode, "red" | "mask" | "bw" | "black" | "white" | "edge") {
            return fail(&format!(
                "{label}.mode must be red, mask, bw, black, white or edge"
            ));
        }
        out.insert("mode".to_string(), Value::String(mode.to_string()));
    }
    if let Some(colour) = object.get("colour") {
        let Some(colour) = colour.as_str() else {
            return fail(&format!(
                "{label}.colour must be red, green, blue, cyan or magenta"
            ));
        };
        if !matches!(colour, "red" | "green" | "blue" | "cyan" | "magenta") {
            return fail(&format!(
                "{label}.colour must be red, green, blue, cyan or magenta"
            ));
        }
        out.insert("colour".to_string(), Value::String(colour.to_string()));
    }
    if let Some(opacity) = object.get("opacity") {
        out.insert(
            "opacity".to_string(),
            Value::from(number(
                opacity,
                &format!("{label}.opacity"),
                Some(0.0),
                Some(100.0),
            )?),
        );
    }
    Ok(Value::Object(out))
}

fn masks(value: &Value, label: &str, state: bool) -> Result<Value, BridgeError> {
    let Some(rows) = value.as_array() else {
        return fail(&format!(
            "{label} must be a list of at most {DEVELOP_MASK_MAX} masks"
        ));
    };
    if rows.len() > DEVELOP_MASK_MAX {
        return fail(&format!(
            "{label} must be a list of at most {DEVELOP_MASK_MAX} masks"
        ));
    }
    let all_fields = [
        "id",
        "name",
        "on",
        "invert",
        "amount",
        "refine",
        "local",
        "components",
    ];
    let mut out = Vec::new();
    let mut seen_ids = HashSet::new();
    for (index, mask) in rows.iter().enumerate() {
        let at = format!("{label}[{index}]");
        let object = if state {
            keys(mask, &at, &all_fields, &[])?
        } else {
            keys(mask, &at, &["components"], &all_fields[..7])?
        };
        let mut item = Map::new();
        if let Some(id) = object.get("id") {
            let id = mask_id(id, &format!("{at}.id"), false)?;
            if let Some(number) = id.as_i64() {
                if !seen_ids.insert(number) {
                    return fail(&format!("{label} ids must be unique"));
                }
            }
            item.insert("id".to_string(), id);
        }
        if let Some(name) = object.get("name") {
            item.insert(
                "name".to_string(),
                Value::String(plain_text(name, &format!("{at}.name"), 40)?),
            );
        }
        for key in ["on", "invert"] {
            if let Some(value) = object.get(key) {
                item.insert(
                    key.to_string(),
                    Value::Bool(boolean(value, &format!("{at}.{key}"))?),
                );
            }
        }
        if let Some(amount) = object.get("amount") {
            item.insert(
                "amount".to_string(),
                Value::from(number(
                    amount,
                    &format!("{at}.amount"),
                    Some(0.0),
                    Some(200.0),
                )?),
            );
        }
        if let Some(refine) = object.get("refine") {
            item.insert(
                "refine".to_string(),
                Value::from(number(
                    refine,
                    &format!("{at}.refine"),
                    Some(0.0),
                    Some(100.0),
                )?),
            );
        }
        if let Some(local) = object.get("local") {
            let local_fields = [
                "temp",
                "tint",
                "contrast",
                "highlights",
                "shadows",
                "whites",
                "blacks",
                "texture",
                "clarity",
                "dehaze",
                "hue",
                "saturation",
                "exposure",
            ];
            let local = if state {
                keys(local, &format!("{at}.local"), &local_fields, &[])?
            } else {
                keys(local, &format!("{at}.local"), &[], &local_fields)?
            };
            let mut clean = Map::new();
            for (key, value) in local {
                let (low, high) = if key == "exposure" {
                    (-4.0, 4.0)
                } else {
                    (-100.0, 100.0)
                };
                clean.insert(
                    key.clone(),
                    Value::from(number(
                        value,
                        &format!("{at}.local.{key}"),
                        Some(low),
                        Some(high),
                    )?),
                );
            }
            item.insert("local".to_string(), Value::Object(clean));
        }
        let Some(components) = object["components"].as_array() else {
            return fail(&format!(
                "{at}.components must be a list of 1 to {DEVELOP_MASK_COMPONENTS_MAX} shapes"
            ));
        };
        if components.is_empty() || components.len() > DEVELOP_MASK_COMPONENTS_MAX {
            return fail(&format!(
                "{at}.components must be a list of 1 to {DEVELOP_MASK_COMPONENTS_MAX} shapes"
            ));
        }
        let mut shapes = Vec::new();
        for (component_index, component) in components.iter().enumerate() {
            let cat = format!("{at}.components[{component_index}]");
            let Some(component) = component.as_object() else {
                return fail(&format!("{cat}.kind is invalid"));
            };
            let kind = component
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !(matches!(kind, "linear" | "radial")
                || DEVELOP_MASK_AI.contains(&kind)
                || kind == "brush"
                || DEVELOP_MASK_RANGES.contains(&kind))
            {
                return fail(&format!(
                    "{cat}.kind must be linear, radial, subject, background, sky, object, words, brush, color, luminance or depth"
                ));
            }
            let mut shape = if kind == "brush" || DEVELOP_MASK_RANGES.contains(&kind) {
                mask_gpu_kind(component, &cat, state)?
            } else if DEVELOP_MASK_AI.contains(&kind) {
                mask_ai(component, &cat, state)?
            } else if kind == "linear" {
                let required = if state {
                    vec!["kind", "op", "invert", "a", "b"]
                } else {
                    vec!["kind", "a", "b"]
                };
                let component_value = Value::Object(component.clone());
                let object = keys(&component_value, &cat, &required, &["op", "invert"])?;
                json!({
                    "kind": "linear",
                    "a": mask_point(&object["a"], &format!("{cat}.a"))?,
                    "b": mask_point(&object["b"], &format!("{cat}.b"))?
                })
            } else {
                let required = if state {
                    vec!["kind", "op", "invert", "c", "rx", "ry", "angle", "feather"]
                } else {
                    vec!["kind", "c", "rx", "ry"]
                };
                let component_value = Value::Object(component.clone());
                let object = keys(
                    &component_value,
                    &cat,
                    &required,
                    &["op", "invert", "angle", "feather"],
                )?;
                let mut shape = Map::new();
                shape.insert("kind".to_string(), Value::String("radial".to_string()));
                shape.insert(
                    "c".to_string(),
                    mask_point(&object["c"], &format!("{cat}.c"))?,
                );
                shape.insert(
                    "rx".to_string(),
                    Value::from(number(
                        &object["rx"],
                        &format!("{cat}.rx"),
                        Some(0.002),
                        Some(2.0),
                    )?),
                );
                shape.insert(
                    "ry".to_string(),
                    Value::from(number(
                        &object["ry"],
                        &format!("{cat}.ry"),
                        Some(0.002),
                        Some(2.0),
                    )?),
                );
                if let Some(angle) = object.get("angle") {
                    shape.insert(
                        "angle".to_string(),
                        Value::from(number(
                            angle,
                            &format!("{cat}.angle"),
                            Some(-180.0),
                            Some(180.0),
                        )?),
                    );
                }
                if let Some(feather) = object.get("feather") {
                    shape.insert(
                        "feather".to_string(),
                        Value::from(number(
                            feather,
                            &format!("{cat}.feather"),
                            Some(0.0),
                            Some(100.0),
                        )?),
                    );
                }
                Value::Object(shape)
            };
            if let Some(op) = component.get("op") {
                let Some(op) = op.as_str() else {
                    return fail(&format!("{cat}.op must be add, subtract or intersect"));
                };
                if !DEVELOP_MASK_OPS.contains(&op) {
                    return fail(&format!("{cat}.op must be add, subtract or intersect"));
                }
                shape["op"] = Value::String(op.to_string());
            }
            if let Some(invert) = component.get("invert") {
                shape["invert"] = Value::Bool(boolean(invert, &format!("{cat}.invert"))?);
            }
            shapes.push(shape);
        }
        item.insert("components".to_string(), Value::Array(shapes));
        out.push(Value::Object(item));
    }
    Ok(Value::Array(out))
}

fn crop(value: &Value, label: &str, state: bool) -> Result<Value, BridgeError> {
    let optional = if state {
        vec!["px", "angle", "rot", "flip"]
    } else {
        vec![]
    };
    let object = keys(value, label, &["x", "y", "w", "h"], &optional)?;
    let mut out = Map::new();
    for key in ["x", "y", "w", "h"] {
        out.insert(
            key.to_string(),
            Value::from(number(
                &object[key],
                &format!("{label}.{key}"),
                Some(0.0),
                Some(1.0),
            )?),
        );
    }
    let w = out["w"].as_f64().unwrap_or(0.0);
    let h = out["h"].as_f64().unwrap_or(0.0);
    let x = out["x"].as_f64().unwrap_or(0.0);
    let y = out["y"].as_f64().unwrap_or(0.0);
    if w < 0.01 || h < 0.01 || x + w > 1.000001 || y + h > 1.000001 {
        return fail(&format!("{label} must lie inside the picture"));
    }
    if state {
        if let Some(angle) = object.get("angle") {
            number(angle, &format!("{label}.angle"), Some(-45.0), Some(45.0))?;
        }
        if let Some(rot) = object.get("rot") {
            integer(rot, &format!("{label}.rot"), 0, 3)?;
        }
        if let Some(flip) = object.get("flip") {
            boolean(flip, &format!("{label}.flip"))?;
        }
        if let Some(px) = object.get("px") {
            let px = exact_keys(px, &format!("{label}.px"), &["x", "y", "w", "h"])?;
            for key in ["x", "y"] {
                integer(&px[key], &format!("{label}.px.{key}"), 0, 2_i64.pow(31))?;
            }
            for key in ["w", "h"] {
                integer(&px[key], &format!("{label}.px.{key}"), 1, 2_i64.pow(31))?;
            }
        }
    }
    Ok(Value::Object(out))
}

fn outpaint_state(value: &Value) -> Result<(), BridgeError> {
    let outpaint = keys(
        value,
        "develop.outpaint",
        &["margins", "job"],
        &["result", "accept_failed"],
    )?;
    let Some(margins) = outpaint["margins"].as_array() else {
        return fail("develop.outpaint.margins is invalid");
    };
    if margins.len() != 4 {
        return fail("develop.outpaint.margins is invalid");
    }
    for (index, margin) in margins.iter().enumerate() {
        integer(
            margin,
            &format!("develop.outpaint.margins[{index}]"),
            0,
            2_i64.pow(31),
        )?;
    }
    if !outpaint["job"].is_null() {
        let job = exact_keys(&outpaint["job"], "develop.outpaint.job", &["state", "text"])?;
        let Some(state) = job["state"].as_str() else {
            return fail("develop.outpaint.job.state is invalid");
        };
        if !OUTPAINT_JOB_STATES.contains(&state) {
            return fail("develop.outpaint.job.state is invalid");
        }
        plain_text(&job["text"], "develop.outpaint.job.text", 240)?;
    }
    if let Some(result) = outpaint.get("result") {
        let result = keys(
            result,
            "develop.outpaint.result",
            &["width", "height", "variants", "variant"],
            &["shown"],
        )?;
        if let Some(shown) = result.get("shown") {
            boolean(shown, "develop.outpaint.result.shown")?;
        }
        integer(&result["width"], "develop.outpaint.result.width", 1, 16_384)?;
        integer(
            &result["height"],
            "develop.outpaint.result.height",
            1,
            16_384,
        )?;
        let Some(variants) = result["variants"].as_array() else {
            return fail("develop.outpaint.result.variants is invalid");
        };
        if variants.is_empty() || variants.len() > 4 {
            return fail("develop.outpaint.result.variants is invalid");
        }
        let mut seen = HashSet::new();
        for (index, variant) in variants.iter().enumerate() {
            let number = integer(
                variant,
                &format!("develop.outpaint.result.variants[{index}]"),
                0,
                3,
            )?;
            if !seen.insert(number) {
                return fail("develop.outpaint.result.variants is invalid");
            }
        }
        let chosen = integer(&result["variant"], "develop.outpaint.result.variant", 0, 3)?;
        if !seen.contains(&chosen) {
            return fail("develop.outpaint.result.variant is invalid");
        }
    }
    if let Some(failed) = outpaint.get("accept_failed") {
        plain_text(failed, "develop.outpaint.accept_failed", 240)?;
    }
    Ok(())
}

fn generative_state(value: &Value) -> Result<(), BridgeError> {
    let generative = keys(
        value,
        "develop.generative",
        &["layers", "job"],
        &[
            "area",
            "model",
            "models",
            "operation",
            "light",
            "strength",
            "warnings",
        ],
    )?;
    if let Some(warnings) = generative.get("warnings") {
        let Some(warnings) = warnings.as_object() else {
            return fail("develop.generative.warnings is invalid");
        };
        if warnings.len() > 16 {
            return fail("develop.generative.warnings is invalid");
        }
        for (family, reason) in warnings {
            pattern(
                &Value::String(family.clone()),
                "develop.generative.warnings key",
                re_family(),
            )?;
            text(
                reason,
                &format!("develop.generative.warnings.{family}"),
                400,
                true,
                false,
            )?;
        }
    }
    if let Some(operation) = generative.get("operation") {
        let Some(operation) = operation.as_str() else {
            return fail("develop.generative.operation is invalid");
        };
        if !GENERATIVE_OPERATIONS.contains(&operation) {
            return fail("develop.generative.operation is invalid");
        }
    }
    if let Some(light) = generative.get("light") {
        let light_required = [
            "tone", "from", "x", "y", "behind", "strength", "softness", "contrast", "fill", "live",
            "shape",
        ];
        let mut light_optional = vec![
            "on",
            "selected",
            "lights",
            "color",
            "kelvin",
            "shadows",
            "background",
        ];
        let light = keys(
            light,
            "develop.generative.light",
            &light_required,
            &light_optional,
        )?;
        let Some(tone) = light["tone"].as_str() else {
            return fail("develop.generative.light tone or from is invalid");
        };
        let Some(from) = light["from"].as_str() else {
            return fail("develop.generative.light tone or from is invalid");
        };
        if !LIGHT_STATE_TONES.contains(&tone) || !LIGHT_FROM.contains(&from) {
            return fail("develop.generative.light tone or from is invalid");
        }
        light_color_state(light, "develop.generative.light")?;
        for key in ["x", "y"] {
            number(
                &light[key],
                &format!("develop.generative.light.{key}"),
                Some(-1.0),
                Some(1.0),
            )?;
        }
        for (key, (low, high)) in light_controls() {
            number(
                &light[key],
                &format!("develop.generative.light.{key}"),
                Some(low),
                Some(high),
            )?;
        }
        boolean(&light["behind"], "develop.generative.light.behind")?;
        boolean(&light["live"], "develop.generative.light.live")?;
        let Some(shape) = light["shape"].as_str() else {
            return fail("develop.generative.light.shape is invalid");
        };
        if !LIGHT_SHAPE_STATES.contains(&shape) {
            return fail("develop.generative.light.shape is invalid");
        }
        for (key, (low, high)) in [("shadows", (0.0, 1.0)), ("background", (0.0, 1.0))] {
            if let Some(value) = light.get(key) {
                number(
                    value,
                    &format!("develop.generative.light.{key}"),
                    Some(low),
                    Some(high),
                )?;
            }
        }
        if let Some(on) = light.get("on") {
            boolean(on, "develop.generative.light.on")?;
        }
        if let Some(lights) = light.get("lights") {
            let Some(rows) = lights.as_array() else {
                return fail("develop.generative.light.lights must list 1 to 3 lights");
            };
            if rows.is_empty() || rows.len() > LIGHTS_MAX as usize {
                return fail("develop.generative.light.lights must list 1 to 3 lights");
            }
            for (index, row) in rows.iter().enumerate() {
                let label = format!("develop.generative.light.lights[{index}]");
                let required = [
                    "tone", "from", "x", "y", "behind", "strength", "softness", "on",
                ];
                let row = keys(row, &label, &required, &["color", "kelvin"])?;
                let Some(tone) = row["tone"].as_str() else {
                    return fail(&format!("{label} tone or from is invalid"));
                };
                let Some(from) = row["from"].as_str() else {
                    return fail(&format!("{label} tone or from is invalid"));
                };
                if !LIGHT_STATE_TONES.contains(&tone) || !LIGHT_FROM.contains(&from) {
                    return fail(&format!("{label} tone or from is invalid"));
                }
                light_color_state(row, &label)?;
                for key in ["x", "y"] {
                    number(&row[key], &format!("{label}.{key}"), Some(-1.0), Some(1.0))?;
                }
                for key in LIGHT_OWN_CONTROLS {
                    let Some((_, (low, high))) =
                        light_controls().into_iter().find(|(name, _)| *name == key)
                    else {
                        continue;
                    };
                    number(&row[key], &format!("{label}.{key}"), Some(low), Some(high))?;
                }
                boolean(&row["behind"], &format!("{label}.behind"))?;
                boolean(&row["on"], &format!("{label}.on"))?;
            }
            if !light.contains_key("selected") {
                return fail("develop.generative.light.selected is missing");
            }
        }
        if let Some(selected) = light.get("selected") {
            let maximum = light
                .get("lights")
                .and_then(Value::as_array)
                .map(|rows| rows.len() as i64)
                .unwrap_or(1)
                .max(1);
            integer(selected, "develop.generative.light.selected", 1, maximum)?;
        }
        light_optional.clear();
    }
    if let Some(model) = generative.get("model") {
        if model.as_str() != Some("") {
            pattern(model, "develop.generative.model", re_family())?;
        }
    }
    if let Some(models) = generative.get("models") {
        let Some(models) = models.as_array() else {
            return fail("develop.generative.models is invalid");
        };
        if models.len() > 16 {
            return fail("develop.generative.models is invalid");
        }
        let mut seen = HashSet::new();
        for (index, family) in models.iter().enumerate() {
            let family = pattern(
                family,
                &format!("develop.generative.models[{index}]"),
                re_family(),
            )?;
            if !seen.insert(family) {
                return fail("develop.generative.models is invalid");
            }
        }
    }
    if let Some(strength) = generative.get("strength") {
        let strength = keys(
            strength,
            "develop.generative.strength",
            &["value", "takes"],
            &["why"],
        )?;
        number(
            &strength["value"],
            "develop.generative.strength.value",
            Some(0.0),
            Some(1.0),
        )?;
        boolean(&strength["takes"], "develop.generative.strength.takes")?;
        if let Some(why) = strength.get("why") {
            text(why, "develop.generative.strength.why", 200, true, false)?;
        }
    }
    if let Some(area) = generative.get("area") {
        if !matches!(area.as_str(), Some("selection" | "all")) {
            integer(area, "develop.generative.area", 1, 2_i64.pow(31))?;
        }
    }
    let Some(layers) = generative["layers"].as_array() else {
        return fail("develop.generative.layers is invalid");
    };
    if layers.len() > 16 {
        return fail("develop.generative.layers is invalid");
    }
    for (index, layer) in layers.iter().enumerate() {
        let label = format!("develop.generative.layers[{index}]");
        let item = keys(
            layer,
            &label,
            &[
                "id",
                "operation",
                "prompt",
                "variants",
                "variant",
                "on",
                "ready",
            ],
            &[
                "target", "area", "model", "mask", "stale", "strength", "sky",
            ],
        )?;
        if let Some(sky) = item.get("sky") {
            let sky = keys(
                sky,
                &format!("{label}.sky"),
                &[],
                &[
                    "shift_edge",
                    "fade_edge",
                    "brightness",
                    "temperature",
                    "lighting_mode",
                    "lighting",
                    "color",
                    "haze",
                    "reflect",
                ],
            )?;
            for (key, value) in sky {
                if key != "lighting_mode" {
                    integer(value, &format!("{label}.sky.{key}"), -100, 100)?;
                }
            }
        }
        if let Some(strength) = item.get("strength") {
            number(strength, &format!("{label}.strength"), Some(0.0), Some(1.0))?;
        }
        let Some(operation) = item["operation"].as_str() else {
            return fail(&format!("{label}.operation is invalid"));
        };
        if operation == "remove_background" {
            let Some(mask) = item.get("mask") else {
                return fail(&format!("{label}.mask fields are invalid"));
            };
            let mask = exact_keys(
                mask,
                &format!("{label}.mask"),
                &["invert", "feather", "density"],
            )?;
            boolean(&mask["invert"], &format!("{label}.mask.invert"))?;
            integer(
                &mask["feather"],
                &format!("{label}.mask.feather"),
                0,
                LAYER_MASK_FEATHER_MAX,
            )?;
            integer(&mask["density"], &format!("{label}.mask.density"), 0, 100)?;
        } else if item.contains_key("mask") {
            return fail(&format!(
                "{label}.mask is for remove_background layers only"
            ));
        }
        if let Some(model) = item.get("model") {
            if model.as_str() != Some("") {
                pattern(model, &format!("{label}.model"), re_family())?;
            }
        }
        if let Some(area) = item.get("area") {
            text(area, &format!("{label}.area"), 60, true, false)?;
        }
        integer(&item["id"], &format!("{label}.id"), 1, 2_i64.pow(31))?;
        if !(GENERATIVE_OPERATIONS.contains(&operation)
            || matches!(operation, "remove_background" | "box"))
        {
            return fail(&format!("{label}.operation is invalid"));
        }
        text(
            &item["prompt"],
            &format!("{label}.prompt"),
            400,
            true,
            false,
        )?;
        if let Some(target) = item.get("target") {
            text(target, &format!("{label}.target"), 200, true, false)?;
        }
        let variants = integer(&item["variants"], &format!("{label}.variants"), 1, 4)?;
        integer(
            &item["variant"],
            &format!("{label}.variant"),
            0,
            variants - 1,
        )?;
        boolean(&item["on"], &format!("{label}.on"))?;
        boolean(&item["ready"], &format!("{label}.ready"))?;
        if let Some(stale) = item.get("stale") {
            boolean(stale, &format!("{label}.stale"))?;
        }
    }
    if !generative["job"].is_null() {
        let job = exact_keys(
            &generative["job"],
            "develop.generative.job",
            &["state", "text"],
        )?;
        let Some(state) = job["state"].as_str() else {
            return fail("develop.generative.job.state is invalid");
        };
        if !matches!(
            state,
            "submitting" | "queued" | "running" | "stopping" | "failed"
        ) {
            return fail("develop.generative.job.state is invalid");
        }
        plain_text(&job["text"], "develop.generative.job.text", 240)?;
    }
    Ok(())
}

fn light_color_state(row: &Map<String, Value>, label: &str) -> Result<(), BridgeError> {
    if let Some(color) = row.get("color") {
        static RE: OnceLock<Regex> = OnceLock::new();
        let re = RE.get_or_init(|| Regex::new(r"^#[0-9a-fA-F]{6}$").expect("light hex regex"));
        pattern(color, &format!("{label}.color"), re)?;
    }
    if let Some(kelvin) = row.get("kelvin") {
        if !kelvin.is_null() {
            integer(
                kelvin,
                &format!("{label}.kelvin"),
                LIGHT_KELVIN.0,
                LIGHT_KELVIN.1,
            )?;
        }
    }
    Ok(())
}

fn light_controls() -> [(&'static str, (f64, f64)); 4] {
    [
        ("strength", (0.0, 2.0)),
        ("softness", (0.0, 1.0)),
        ("contrast", (0.5, 4.0)),
        ("fill", (0.0, 1.0)),
    ]
}

fn box_list(value: &Value) -> Result<&Vec<Value>, BridgeError> {
    let Some(rows) = value.as_array() else {
        return fail(&format!("boxes must be a list of at most {BOX_MAX}"));
    };
    if rows.len() > BOX_MAX {
        return fail(&format!("boxes must be a list of at most {BOX_MAX}"));
    }
    Ok(rows)
}

fn box_rect(value: &Value, label: &str) -> Result<Value, BridgeError> {
    let Some(rect) = value.as_array() else {
        return fail(&format!(
            "{label} must be [x, y, width, height] in picture px"
        ));
    };
    if rect.len() != 4 {
        return fail(&format!(
            "{label} must be [x, y, width, height] in picture px"
        ));
    }
    let mut out = Vec::new();
    for (index, value) in rect.iter().enumerate() {
        out.push(Value::from(integer(
            value,
            label,
            if index < 2 { 0 } else { 2 },
            65_536,
        )?));
    }
    Ok(Value::Array(out))
}

fn box_item(value: &Value, label: &str, state: bool) -> Result<Value, BridgeError> {
    let (required, optional): (Vec<&str>, Vec<&str>) = if state {
        (
            vec!["id", "n", "intent", "bbox", "desc"],
            vec!["target_bbox"],
        )
    } else {
        (vec!["intent", "bbox"], vec!["id", "desc", "target_bbox"])
    };
    let item = keys(value, label, &required, &optional)?;
    let Some(intent) = item["intent"].as_str() else {
        return fail(&format!(
            "{label}.intent must be add, change, move, keep or remove"
        ));
    };
    if !BOX_INTENTS.contains(&intent) {
        return fail(&format!(
            "{label}.intent must be add, change, move, keep or remove"
        ));
    }
    let mut out = Map::new();
    out.insert("intent".to_string(), Value::String(intent.to_string()));
    out.insert(
        "bbox".to_string(),
        box_rect(&item["bbox"], &format!("{label}.bbox"))?,
    );
    if let Some(id) = item.get("id") {
        out.insert(
            "id".to_string(),
            Value::String(pattern(id, &format!("{label}.id"), re_box_id())?),
        );
    }
    if let Some(n) = item.get("n") {
        out.insert(
            "n".to_string(),
            Value::from(integer(n, &format!("{label}.n"), 1, BOX_MAX as i64)?),
        );
    }
    if let Some(desc) = item.get("desc") {
        out.insert(
            "desc".to_string(),
            Value::String(text(desc, &format!("{label}.desc"), 160, true, false)?),
        );
    }
    if let Some(target) = item.get("target_bbox") {
        if intent != "move" {
            return fail(&format!("{label}.target_bbox is for move only"));
        }
        out.insert(
            "target_bbox".to_string(),
            box_rect(target, &format!("{label}.target_bbox"))?,
        );
    }
    Ok(Value::Object(out))
}

fn box_state(value: &Value) -> Result<(), BridgeError> {
    let boxes = keys(
        value,
        "edit.boxes",
        &[
            "on",
            "boxes",
            "selected",
            "intent",
            "intents",
            "prompt",
            "model",
            "models",
            "variants",
            "seed",
            "color_match",
            "run_why",
        ],
        &["find", "limit"],
    )?;
    boolean(&boxes["on"], "edit.boxes.on")?;
    for (index, item) in box_list(&boxes["boxes"])?.iter().enumerate() {
        box_item(item, &format!("edit.boxes.boxes[{index}]"), true)?;
    }
    if !boxes["selected"].is_null() {
        pattern(&boxes["selected"], "edit.boxes.selected", re_box_id())?;
    }
    let Some(intent) = boxes["intent"].as_str() else {
        return fail("edit.boxes.intent is invalid");
    };
    if !BOX_INTENTS.contains(&intent) {
        return fail("edit.boxes.intent is invalid");
    }
    let Some(intents) = boxes["intents"].as_array() else {
        return fail("edit.boxes.intents is invalid");
    };
    if intents.iter().any(|intent| {
        !intent
            .as_str()
            .is_some_and(|value| BOX_INTENTS.contains(&value))
    }) {
        return fail("edit.boxes.intents is invalid");
    }
    text(&boxes["prompt"], "edit.boxes.prompt", 2000, true, false)?;
    if !boxes["model"].is_null() {
        let Some(model) = boxes["model"].as_str() else {
            return fail("edit.boxes.model is invalid");
        };
        if !BOX_MODELS.contains(&model) {
            return fail("edit.boxes.model is invalid");
        }
    }
    let Some(models) = boxes["models"].as_array() else {
        return fail("edit.boxes.models is invalid");
    };
    if models.len() > 8 {
        return fail("edit.boxes.models is invalid");
    }
    for (index, model) in models.iter().enumerate() {
        let model = exact_keys(
            model,
            &format!("edit.boxes.models[{index}]"),
            &["id", "label", "native", "move"],
        )?;
        let Some(id) = model["id"].as_str() else {
            return fail(&format!("edit.boxes.models[{index}].id is invalid"));
        };
        if !BOX_MODELS.contains(&id) {
            return fail(&format!("edit.boxes.models[{index}].id is invalid"));
        }
        text(
            &model["label"],
            &format!("edit.boxes.models[{index}].label"),
            80,
            true,
            false,
        )?;
        boolean(
            &model["native"],
            &format!("edit.boxes.models[{index}].native"),
        )?;
        boolean(&model["move"], &format!("edit.boxes.models[{index}].move"))?;
    }
    integer(&boxes["variants"], "edit.boxes.variants", 1, 4)?;
    integer(&boxes["seed"], "edit.boxes.seed", 0, 2_i64.pow(31) - 1)?;
    boolean(&boxes["color_match"], "edit.boxes.color_match")?;
    if !boxes["run_why"].is_null() {
        text(&boxes["run_why"], "edit.boxes.run_why", 240, true, false)?;
    }
    if let Some(limit) = boxes.get("limit") {
        let Some(limit) = limit.as_str() else {
            return fail("edit.boxes.limit must be off or selection");
        };
        if !BOX_LIMITS.contains(&limit) {
            return fail("edit.boxes.limit must be off or selection");
        }
    }
    if let Some(find) = boxes.get("find") {
        let find = exact_keys(find, "edit.boxes.find", &["state", "query"])?;
        let Some(state) = find["state"].as_str() else {
            return fail("edit.boxes.find.state is invalid");
        };
        if !matches!(state, "running" | "done" | "empty" | "failed") {
            return fail("edit.boxes.find.state is invalid");
        }
        text(&find["query"], "edit.boxes.find.query", 2000, true, false)?;
    }
    Ok(())
}

fn tile(value: &Value, label: &str) -> Result<(), BridgeError> {
    if value.is_null() {
        return Ok(());
    }
    let tile = exact_keys(value, label, &["key", "label"])?;
    pattern(&tile["key"], &format!("{label}.key"), re_key())?;
    text(&tile["label"], &format!("{label}.label"), 120, true, false)?;
    Ok(())
}

fn render_spec(value: &Value, label: &str) -> Result<(), BridgeError> {
    let spec = exact_keys(
        value,
        label,
        &[
            "profile",
            "steps",
            "cfg",
            "sampler",
            "scheduler",
            "negative",
            "seed",
            "width",
            "height",
            "batch_size",
            "loras",
        ],
    )?;
    let Some(profile) = spec["profile"].as_str() else {
        return fail(&format!("{label}.profile is invalid"));
    };
    if !matches!(profile, "turbo" | "raw") {
        return fail(&format!("{label}.profile is invalid"));
    }
    integer(&spec["steps"], &format!("{label}.steps"), 1, 100)?;
    number(&spec["cfg"], &format!("{label}.cfg"), Some(0.1), Some(20.0))?;
    pattern(&spec["sampler"], &format!("{label}.sampler"), re_token())?;
    pattern(
        &spec["scheduler"],
        &format!("{label}.scheduler"),
        re_token(),
    )?;
    plain_text(&spec["negative"], &format!("{label}.negative"), 8192)?;
    integer(&spec["seed"], &format!("{label}.seed"), 0, MAX_SEED)?;
    integer(&spec["width"], &format!("{label}.width"), 16, 4096)?;
    integer(&spec["height"], &format!("{label}.height"), 16, 4096)?;
    integer(&spec["batch_size"], &format!("{label}.batch_size"), 1, 1)?;
    let Some(loras) = spec["loras"].as_array() else {
        return fail(&format!("{label}.loras is invalid"));
    };
    if loras.len() > LORA_MAX {
        return fail(&format!("{label}.loras is invalid"));
    }
    for (index, item) in loras.iter().enumerate() {
        let item = exact_keys(
            item,
            &format!("{label}.loras[{index}]"),
            &["file", "strength"],
        )?;
        lora_file(&item["file"], &format!("{label}.loras[{index}].file"))?;
        number(
            &item["strength"],
            &format!("{label}.loras[{index}].strength"),
            Some(-4.0),
            Some(4.0),
        )?;
    }
    Ok(())
}

fn vary_value(value: &Value, label: &str) -> Result<(), BridgeError> {
    if value.is_string() {
        pattern(value, label, re_key())?;
    } else {
        number(value, label, None, None)?;
    }
    Ok(())
}

fn canvas(value: &Value) -> Result<(), BridgeError> {
    let canvas = exact_keys(value, "canvas", &["mode", "zoom", "viewer", "visible"])?;
    let Some(mode) = canvas["mode"].as_str() else {
        return fail("canvas.mode is invalid");
    };
    if !matches!(mode, "fit" | "fill" | "scale") {
        return fail("canvas.mode is invalid");
    }
    number(
        &canvas["zoom"],
        "canvas.zoom",
        Some(0.001),
        Some(CANVAS_ZOOM_MAX),
    )?;
    boolean(&canvas["viewer"], "canvas.viewer")?;
    let Some(visible) = canvas["visible"].as_array() else {
        return fail("canvas.visible is invalid");
    };
    if visible.len() != 4 {
        return fail("canvas.visible is invalid");
    }
    for (index, value) in visible.iter().enumerate() {
        number(
            value,
            &format!("canvas.visible[{index}]"),
            Some(0.0),
            Some(1.0),
        )?;
    }
    Ok(())
}

fn diff_fields(value: &Value, label: &str) -> Result<(), BridgeError> {
    if value.is_null() {
        return Ok(());
    }
    let Some(fields) = value.as_array() else {
        return fail(&format!("{label} is invalid"));
    };
    if fields.len() > 64 {
        return fail(&format!("{label} is invalid"));
    }
    for (index, field) in fields.iter().enumerate() {
        text(field, &format!("{label}[{index}]"), 120, false, false)?;
    }
    Ok(())
}

fn compare(value: &Value) -> Result<(), BridgeError> {
    let compare = exact_keys(
        value,
        "compare",
        &[
            "a", "b", "mode", "linked", "zoom", "wipe", "differs", "a_label", "b_label", "loading",
        ],
    )?;
    pattern(&compare["a"], "compare.a", re_job())?;
    pattern(&compare["b"], "compare.b", re_job())?;
    let Some(mode) = compare["mode"].as_str() else {
        return fail("compare.mode is invalid");
    };
    if !COMPARE_MODES.contains(&mode) {
        return fail("compare.mode is invalid");
    }
    boolean(&compare["linked"], "compare.linked")?;
    boolean(&compare["loading"], "compare.loading")?;
    number(&compare["zoom"], "compare.zoom", Some(0.0), Some(100_000.0))?;
    number(&compare["wipe"], "compare.wipe", Some(0.0), Some(1.0))?;
    diff_fields(&compare["differs"], "compare.differs")?;
    for key in ["a_label", "b_label"] {
        text(
            &compare[key],
            &format!("compare.{key}"),
            COMPARE_LABEL_MAX,
            false,
            false,
        )?;
    }
    Ok(())
}

fn survey(value: &Value) -> Result<(), BridgeError> {
    let survey = exact_keys(
        value,
        "survey",
        &["ids", "active", "differs", "labels", "loading"],
    )?;
    let Some(ids) = survey["ids"].as_array() else {
        return fail("survey.ids is invalid");
    };
    if ids.len() < SURVEY_MIN || ids.len() > SURVEY_MAX {
        return fail("survey.ids is invalid");
    }
    let mut seen = HashSet::new();
    for (index, job) in ids.iter().enumerate() {
        let job = pattern(job, &format!("survey.ids[{index}]"), re_job())?;
        if !seen.insert(job) {
            return fail("survey.ids must be different");
        }
    }
    let Some(active) = survey["active"].as_str() else {
        return fail("survey.active is invalid");
    };
    if !seen.contains(active) {
        return fail("survey.active is invalid");
    }
    diff_fields(&survey["differs"], "survey.differs")?;
    let Some(labels) = survey["labels"].as_array() else {
        return fail("survey.labels is invalid");
    };
    if labels.len() != ids.len() {
        return fail("survey.labels is invalid");
    }
    for (index, label) in labels.iter().enumerate() {
        text(
            label,
            &format!("survey.labels[{index}]"),
            COMPARE_LABEL_MAX,
            false,
            false,
        )?;
    }
    boolean(&survey["loading"], "survey.loading")?;
    Ok(())
}

fn command_id(value: &Value, label: &str) -> Result<String, BridgeError> {
    let Some(text) = value.as_str() else {
        return fail(&format!("{label} is invalid"));
    };
    if text.chars().count() > 64 {
        return fail(&format!("{label} is invalid"));
    }
    pattern(value, label, re_command_id())
}

fn commands(value: &Value) -> Result<(), BridgeError> {
    let Some(rows) = value.as_array() else {
        return fail("commands is invalid");
    };
    if rows.len() > COMMANDS_MAX {
        return fail("commands is invalid");
    }
    let mut seen = HashSet::new();
    for (index, row) in rows.iter().enumerate() {
        let row = exact_keys(
            row,
            &format!("commands[{index}]"),
            &["id", "label", "enabled", "why"],
        )?;
        let command = command_id(&row["id"], &format!("commands[{index}].id"))?;
        if !seen.insert(command) {
            return fail("commands ids must be different");
        }
        text(
            &row["label"],
            &format!("commands[{index}].label"),
            120,
            false,
            true,
        )?;
        let enabled = boolean(&row["enabled"], &format!("commands[{index}].enabled"))?;
        let why = plain_text(&row["why"], &format!("commands[{index}].why"), 240)?;
        if enabled == !why.trim().is_empty() {
            return fail(&format!(
                "commands[{index}] says why exactly when it is disabled"
            ));
        }
    }
    Ok(())
}

fn preset_name(value: &Value, label: &str) -> Result<String, BridgeError> {
    let name = text(value, label, DEVELOP_PRESET_NAME_MAX, false, false)?;
    if name != name.split_whitespace().collect::<Vec<_>>().join(" ") {
        return fail(&format!("{label} must be trimmed with single spaces"));
    }
    Ok(name)
}

fn develop_group_list(value: &Value, label: &str) -> Result<Value, BridgeError> {
    let Some(groups) = value.as_array() else {
        return fail(&format!("{label} must list develop groups once each"));
    };
    if groups.is_empty() {
        return fail(&format!("{label} must list develop groups once each"));
    }
    let mut seen = HashSet::new();
    for group in groups {
        let Some(group) = group.as_str() else {
            return fail(&format!("{label} must list develop groups once each"));
        };
        if !DEVELOP_GROUP_IDS.contains(&group) || !seen.insert(group) {
            return fail(&format!("{label} must list develop groups once each"));
        }
    }
    Ok(Value::Array(
        DEVELOP_GROUP_IDS
            .iter()
            .filter(|group| seen.contains(**group))
            .map(|group| Value::String((*group).to_string()))
            .collect(),
    ))
}

fn validate_develop(value: &Value) -> Result<(), BridgeError> {
    let develop = keys(
        value,
        "develop",
        &["light", "neutral"],
        &[
            "color",
            "mixer",
            "grading",
            "curve",
            "detail",
            "effects",
            "history",
            "mode",
            "before",
            "histogram",
            "off",
            "clipping",
            "masks",
            "mask_selected",
            "mask_component",
            "mask_pins",
            "mask_overlay",
            "generative",
            "crop",
            "outpaint",
            "white_balance",
            "presets",
        ],
    )?;
    if let Some(mode) = develop.get("mode") {
        let Some(mode) = mode.as_str() else {
            return fail("develop.mode is invalid");
        };
        if !EDIT_MODES.contains(&mode) {
            return fail("develop.mode is invalid");
        }
    }
    boolean(&develop["neutral"], "develop.neutral")?;
    if let Some(before) = develop.get("before") {
        boolean(before, "develop.before")?;
    }
    if let Some(clipping) = develop.get("clipping") {
        let clipping = exact_keys(clipping, "develop.clipping", &["shadows", "highlights"])?;
        boolean(&clipping["shadows"], "develop.clipping.shadows")?;
        boolean(&clipping["highlights"], "develop.clipping.highlights")?;
    }
    if let Some(white_balance) = develop.get("white_balance") {
        let wb = exact_keys(white_balance, "develop.white_balance", &["mode", "picking"])?;
        let Some(mode) = wb["mode"].as_str() else {
            return fail("develop.white_balance.mode is invalid");
        };
        if !WB_STATE_MODES.contains(&mode) {
            return fail("develop.white_balance.mode is invalid");
        }
        boolean(&wb["picking"], "develop.white_balance.picking")?;
    }
    if let Some(presets) = develop.get("presets") {
        let presets = keys(
            presets,
            "develop.presets",
            &["names", "current", "copied"],
            &["clipboard", "preview"],
        )?;
        if let Some(preview) = presets.get("preview") {
            preset_name(preview, "develop.presets.preview")?;
        }
        if let Some(clipboard) = presets.get("clipboard") {
            develop_group_list(clipboard, "develop.presets.clipboard")?;
        }
        let Some(names) = presets["names"].as_array() else {
            return fail("develop.presets.names is invalid");
        };
        if names.len() > DEVELOP_PRESETS_MAX {
            return fail("develop.presets.names is invalid");
        }
        for name in names {
            preset_name(name, "develop.presets.names")?;
        }
        if !presets["current"].is_null() {
            preset_name(&presets["current"], "develop.presets.current")?;
        }
        boolean(&presets["copied"], "develop.presets.copied")?;
    }
    if let Some(value) = develop.get("masks") {
        masks(value, "develop.masks", true)?;
    }
    if let Some(value) = develop.get("generative") {
        generative_state(value)?;
    }
    if let Some(value) = develop.get("crop") {
        crop(value, "develop.crop", true)?;
    }
    if let Some(outpaint) = develop.get("outpaint") {
        outpaint_state(outpaint)?;
    }
    if let Some(selected) = develop.get("mask_selected") {
        if !selected.is_null() {
            integer(selected, "develop.mask_selected", 1, 2_i64.pow(31))?;
        }
    }
    if let Some(component) = develop.get("mask_component") {
        integer(
            component,
            "develop.mask_component",
            0,
            DEVELOP_MASK_COMPONENTS_MAX as i64 - 1,
        )?;
    }
    if let Some(pins) = develop.get("mask_pins") {
        boolean(pins, "develop.mask_pins")?;
    }
    if let Some(overlay) = develop.get("mask_overlay") {
        mask_overlay(overlay, "develop.mask_overlay", true)?;
    }
    if let Some(off) = develop.get("off") {
        let Some(off) = off.as_array() else {
            return fail("develop.off is invalid");
        };
        let mut seen = HashSet::new();
        for group in off {
            let Some(group) = group.as_str() else {
                return fail("develop.off is invalid");
            };
            if !DEVELOP_GROUP_IDS.contains(&group) || !seen.insert(group) {
                return fail("develop.off is invalid");
            }
        }
        let ordered: Vec<&str> = DEVELOP_GROUP_IDS
            .iter()
            .copied()
            .filter(|group| seen.contains(group))
            .collect();
        if ordered.len() != off.len() {
            return fail("develop.off is invalid");
        }
    }
    if let Some(histogram) = develop.get("histogram") {
        let histogram = exact_keys(
            histogram,
            "develop.histogram",
            &["mean", "shadows_clipped", "highlights_clipped"],
        )?;
        number(
            &histogram["mean"],
            "develop.histogram.mean",
            Some(0.0),
            Some(255.0),
        )?;
        number(
            &histogram["shadows_clipped"],
            "develop.histogram.shadows_clipped",
            Some(0.0),
            Some(100.0),
        )?;
        number(
            &histogram["highlights_clipped"],
            "develop.histogram.highlights_clipped",
            Some(0.0),
            Some(100.0),
        )?;
    }
    if let Some(history) = develop.get("history") {
        let history = exact_keys(history, "develop.history", &["at", "first", "steps"])?;
        let Some(steps) = history["steps"].as_array() else {
            return fail("develop.history.steps is invalid");
        };
        if steps.is_empty() || steps.len() > DEVELOP_HISTORY_ROWS {
            return fail("develop.history.steps is invalid");
        }
        let first = integer(&history["first"], "develop.history.first", 0, 2_i64.pow(31))?;
        integer(
            &history["at"],
            "develop.history.at",
            first,
            first + steps.len() as i64 - 1,
        )?;
        for (index, step) in steps.iter().enumerate() {
            let step = exact_keys(
                step,
                &format!("develop.history.steps[{index}]"),
                &["label", "kind"],
            )?;
            text(
                &step["label"],
                &format!("develop.history.steps[{index}].label"),
                80,
                true,
                false,
            )?;
            let Some(kind) = step["kind"].as_str() else {
                return fail(&format!("develop.history.steps[{index}].kind is invalid"));
            };
            if !DEVELOP_HISTORY_KINDS.contains(&kind) {
                return fail(&format!("develop.history.steps[{index}].kind is invalid"));
            }
        }
    }
    for &(group, ref table) in develop_groups() {
        let Some(values) = develop.get(group) else {
            continue;
        };
        let mut required: Vec<&str> = table.iter().map(|(key, _)| *key).collect();
        let points_keys: &[&str] = if group == "curve" { &["master"] } else { &[] };
        let optional: Vec<&str> = points_keys.to_vec();
        required.sort_unstable();
        let values = keys(values, &format!("develop.{group}"), &required, &optional)?;
        for (key, (low, high)) in table.iter() {
            number(
                &values[*key],
                &format!("develop.{group}.{key}"),
                Some(*low),
                Some(*high),
            )?;
        }
        for key in points_keys {
            if let Some(value) = values.get(*key) {
                points(value, &format!("develop.{group}.{key}"))?;
            }
        }
    }
    Ok(())
}

type DevelopGroup = (&'static str, Vec<(&'static str, (f64, f64))>);

fn develop_groups() -> &'static [DevelopGroup] {
    static GROUPS: OnceLock<Vec<DevelopGroup>> = OnceLock::new();
    GROUPS.get_or_init(build_develop_groups).as_slice()
}

fn build_develop_groups() -> Vec<DevelopGroup> {
    let light = vec![
        ("exposure", (-5.0, 5.0)),
        ("contrast", (-100.0, 100.0)),
        ("highlights", (-100.0, 100.0)),
        ("shadows", (-100.0, 100.0)),
        ("whites", (-100.0, 100.0)),
        ("blacks", (-100.0, 100.0)),
    ];
    let color = vec![
        ("temp", (-100.0, 100.0)),
        ("tint", (-100.0, 100.0)),
        ("vibrance", (-100.0, 100.0)),
        ("saturation", (-100.0, 100.0)),
    ];
    let bands = [
        "red", "orange", "yellow", "green", "aqua", "blue", "purple", "magenta",
    ];
    let mut mixer = Vec::new();
    for field in ["Hue", "Sat", "Lum"] {
        for band in bands {
            let key = Box::leak(format!("{band}{field}").into_boxed_str());
            mixer.push((&*key, (-100.0, 100.0)));
        }
    }
    let mut grading = Vec::new();
    for region in ["shadows", "midtones", "highlights", "global"] {
        for (field, bounds) in [
            ("Sat", (0.0, 100.0)),
            ("Hue", (0.0, 360.0)),
            ("Lum", (-100.0, 100.0)),
        ] {
            let key = Box::leak(format!("{region}{field}").into_boxed_str());
            grading.push((&*key, bounds));
        }
    }
    grading.push(("blending", (0.0, 100.0)));
    grading.push(("balance", (-100.0, 100.0)));
    let curve = vec![
        ("highlights", (-100.0, 100.0)),
        ("lights", (-100.0, 100.0)),
        ("darks", (-100.0, 100.0)),
        ("shadows", (-100.0, 100.0)),
        ("splitShadows", (10.0, 70.0)),
        ("splitMid", (20.0, 80.0)),
        ("splitHighlights", (30.0, 90.0)),
        ("refineSaturation", (0.0, 100.0)),
    ];
    let detail = vec![
        ("sharpen", (0.0, 150.0)),
        ("sharpenMasking", (0.0, 100.0)),
        ("nrLuminance", (0.0, 100.0)),
        ("nrDetail", (0.0, 100.0)),
        ("nrColor", (0.0, 100.0)),
        ("nrColorDetail", (0.0, 100.0)),
        ("nrColorSmoothness", (0.0, 100.0)),
    ];
    let effects = vec![
        ("texture", (-100.0, 100.0)),
        ("clarity", (-100.0, 100.0)),
        ("dehaze", (-100.0, 100.0)),
        ("vignette", (-100.0, 100.0)),
        ("vigMidpoint", (0.0, 100.0)),
        ("vigFeather", (0.0, 100.0)),
        ("vigRoundness", (-100.0, 100.0)),
        ("vigHighlights", (0.0, 100.0)),
        ("grain", (0.0, 100.0)),
        ("grainSize", (0.0, 100.0)),
        ("grainRoughness", (0.0, 100.0)),
    ];
    vec![
        ("light", light),
        ("color", color),
        ("mixer", mixer),
        ("grading", grading),
        ("curve", curve),
        ("detail", detail),
        ("effects", effects),
    ]
}

fn validate_model(value: &Value) -> Result<(), BridgeError> {
    let model = exact_keys(
        value,
        "model",
        &[
            "family",
            "label",
            "variant",
            "target_id",
            "uses_render_spec",
            "fields",
        ],
    )?;
    for key in ["family", "variant", "target_id"] {
        pattern(&model[key], &format!("model.{key}"), re_model_id())?;
    }
    plain_text(&model["label"], "model.label", 120)?;
    boolean(&model["uses_render_spec"], "model.uses_render_spec")?;
    let Some(fields) = model["fields"].as_array() else {
        return fail("model.fields is invalid");
    };
    if fields.len() > 32 {
        return fail("model.fields is invalid");
    }
    for (index, field) in fields.iter().enumerate() {
        let field = keys(
            field,
            &format!("model.fields[{index}]"),
            &["id", "label", "kind", "value"],
            &["min", "max", "options"],
        )?;
        pattern(
            &field["id"],
            &format!("model.fields[{index}].id"),
            re_ref_slot(),
        )?;
        plain_text(
            &field["label"],
            &format!("model.fields[{index}].label"),
            120,
        )?;
        let Some(kind) = field["kind"].as_str() else {
            return fail(&format!("model.fields[{index}].kind is invalid"));
        };
        if kind.is_empty() || kind.len() > 16 || !kind.bytes().all(|byte| byte.is_ascii_lowercase())
        {
            return fail(&format!("model.fields[{index}].kind is invalid"));
        }
        let value = &field["value"];
        if value.is_string() {
            text(
                value,
                &format!("model.fields[{index}].value"),
                400,
                true,
                false,
            )?;
        } else if !(value.is_i64() || value.is_u64() || value.is_f64() || value.is_boolean()) {
            return fail(&format!("model.fields[{index}].value is invalid"));
        }
        for key in ["min", "max"] {
            if let Some(value) = field.get(key) {
                if value.is_boolean() || !(value.is_i64() || value.is_u64() || value.is_f64()) {
                    return fail(&format!("model.fields[{index}].{key} is invalid"));
                }
            }
        }
        if let Some(options) = field.get("options") {
            let Some(options) = options.as_array() else {
                return fail(&format!("model.fields[{index}].options is invalid"));
            };
            if options.len() > 64 {
                return fail(&format!("model.fields[{index}].options is invalid"));
            }
            for option in options {
                text(
                    option,
                    &format!("model.fields[{index}].options"),
                    120,
                    true,
                    false,
                )?;
            }
        }
    }
    Ok(())
}

fn validate_references(value: &Value) -> Result<(), BridgeError> {
    let Some(slots) = value.as_array() else {
        return fail("references is invalid");
    };
    if slots.len() > 8 {
        return fail("references is invalid");
    }
    for (index, slot) in slots.iter().enumerate() {
        let slot = exact_keys(
            slot,
            &format!("references[{index}]"),
            &["surface", "slot", "max", "roles", "items"],
        )?;
        let Some(surface) = slot["surface"].as_str() else {
            return fail(&format!("references[{index}].surface is invalid"));
        };
        if !matches!(surface, "create" | "box") {
            return fail(&format!("references[{index}].surface is invalid"));
        }
        pattern(
            &slot["slot"],
            &format!("references[{index}].slot"),
            re_ref_slot(),
        )?;
        let maximum = integer(&slot["max"], &format!("references[{index}].max"), 0, 64)?;
        let Some(roles) = slot["roles"].as_array() else {
            return fail(&format!("references[{index}].roles is invalid"));
        };
        if roles.len() > 16 {
            return fail(&format!("references[{index}].roles is invalid"));
        }
        for role in roles {
            pattern(role, &format!("references[{index}].roles"), re_ref_slot())?;
        }
        let Some(items) = slot["items"].as_array() else {
            return fail(&format!("references[{index}].items is invalid"));
        };
        if items.len() > maximum as usize {
            return fail(&format!("references[{index}].items is invalid"));
        }
        for (item_index, item) in items.iter().enumerate() {
            let item = exact_keys(
                item,
                &format!("references[{index}].items[{item_index}]"),
                &["job_id", "role"],
            )?;
            pattern(
                &item["job_id"],
                &format!("references[{index}].items[{item_index}].job_id"),
                re_job(),
            )?;
            pattern(
                &item["role"],
                &format!("references[{index}].items[{item_index}].role"),
                re_ref_slot(),
            )?;
        }
    }
    Ok(())
}

pub fn validate_state(state: &Value) -> Result<Value, BridgeError> {
    let state = keys(
        state,
        "state",
        &[
            "schema",
            "context_key",
            "owner_scope",
            "surface_visible",
            "catalog_ready",
            "mode",
            "selections",
            "intent",
            "prompt",
            "render_spec",
            "busy",
            "generate_enabled",
            "issue",
            "job",
            "result",
            "vary",
            "kept",
        ],
        &[
            "develop",
            "canvas",
            "panel",
            "edit",
            "compare",
            "survey",
            "commands",
            "references",
            "model",
        ],
    )?;
    if state["schema"].as_str() != Some(STATE_SCHEMA) {
        return fail("state schema is invalid");
    }
    text(&state["context_key"], "context_key", 160, false, true)?;
    pattern(&state["owner_scope"], "owner_scope", re_owner_scope())?;
    for key in [
        "surface_visible",
        "catalog_ready",
        "busy",
        "generate_enabled",
    ] {
        boolean(&state[key], key)?;
    }
    let Some(mode) = state["mode"].as_str() else {
        return fail("mode is invalid");
    };
    if !matches!(mode, "builder" | "manual") {
        return fail("mode is invalid");
    }
    let selections = exact_keys(&state["selections"], "selections", &AXES)?;
    for axis in &AXES[..5] {
        tile(&selections[*axis], &format!("selections.{axis}"))?;
    }
    let Some(loras) = selections["lora"].as_array() else {
        return fail("selections.lora is invalid");
    };
    if loras.len() > LORA_MAX {
        return fail("selections.lora is invalid");
    }
    for (index, item) in loras.iter().enumerate() {
        let item = exact_keys(
            item,
            &format!("selections.lora[{index}]"),
            &["key", "label", "file", "strength", "effective_strength"],
        )?;
        pattern(
            &item["key"],
            &format!("selections.lora[{index}].key"),
            re_key(),
        )?;
        text(
            &item["label"],
            &format!("selections.lora[{index}].label"),
            120,
            true,
            false,
        )?;
        lora_file(&item["file"], &format!("selections.lora[{index}].file"))?;
        number(
            &item["strength"],
            &format!("selections.lora[{index}].strength"),
            Some(0.0),
            Some(2.0),
        )?;
        number(
            &item["effective_strength"],
            &format!("selections.lora[{index}].effective_strength"),
            Some(0.0),
            Some(2.0),
        )?;
    }
    text(&state["intent"], "intent", 4000, true, false)?;
    let prompt = exact_keys(
        &state["prompt"],
        "prompt",
        &["text", "words", "omitted", "warnings", "manual_differs"],
    )?;
    text(&prompt["text"], "prompt.text", 20_000, true, false)?;
    integer(&prompt["words"], "prompt.words", 0, 20_000)?;
    boolean(&prompt["manual_differs"], "prompt.manual_differs")?;
    let Some(omitted) = prompt["omitted"].as_array() else {
        return fail("prompt.omitted is invalid");
    };
    if omitted.len() > 12 {
        return fail("prompt.omitted is invalid");
    }
    for (index, item) in omitted.iter().enumerate() {
        let item = exact_keys(
            item,
            &format!("prompt.omitted[{index}]"),
            &["axis", "option", "reason"],
        )?;
        for key in ["axis", "option", "reason"] {
            plain_text(&item[key], &format!("prompt.omitted[{index}].{key}"), 120)?;
        }
    }
    let Some(warnings) = prompt["warnings"].as_array() else {
        return fail("prompt.warnings is invalid");
    };
    if warnings.len() > 8 {
        return fail("prompt.warnings is invalid");
    }
    for (index, warning) in warnings.iter().enumerate() {
        plain_text(warning, &format!("prompt.warnings[{index}]"), 400)?;
    }
    render_spec(&state["render_spec"], "render_spec")?;
    plain_text(&state["issue"], "issue", 400)?;
    if !state["job"].is_null() {
        let job = exact_keys(
            &state["job"],
            "job",
            &["job_id", "state", "elapsed_seconds", "error"],
        )?;
        if !job["job_id"].is_null() {
            pattern(&job["job_id"], "job.job_id", re_job())?;
        }
        let Some(job_state) = job["state"].as_str() else {
            return fail("job.state is invalid");
        };
        if !JOB_STATES.contains(&job_state) {
            return fail("job.state is invalid");
        }
        if !job["elapsed_seconds"].is_null() {
            number(
                &job["elapsed_seconds"],
                "job.elapsed_seconds",
                Some(0.0),
                None,
            )?;
        }
        optional_text(&job["error"], "job.error", 400)?;
    }
    if !state["result"].is_null() {
        let result = exact_keys(
            &state["result"],
            "result",
            &["job_id", "render_spec", "has_picture", "kept_as"],
        )?;
        pattern(&result["job_id"], "result.job_id", re_job())?;
        if !result["render_spec"].is_null() {
            render_spec(&result["render_spec"], "result.render_spec")?;
        }
        boolean(&result["has_picture"], "result.has_picture")?;
        if !result["kept_as"].is_null() {
            text(&result["kept_as"], "result.kept_as", 120, true, false)?;
        }
    }
    let vary = exact_keys(
        &state["vary"],
        "vary",
        &["running", "stopping", "variable", "values", "cells"],
    )?;
    boolean(&vary["running"], "vary.running")?;
    boolean(&vary["stopping"], "vary.stopping")?;
    if !vary["variable"].is_null() {
        let variable = exact_keys(&vary["variable"], "vary.variable", &["id", "label"])?;
        pattern(&variable["id"], "vary.variable.id", re_vary_variable())?;
        text(&variable["label"], "vary.variable.label", 120, true, false)?;
    }
    let Some(values) = vary["values"].as_array() else {
        return fail("vary.values is invalid");
    };
    if values.len() > 64 {
        return fail("vary.values is invalid");
    }
    for (index, value) in values.iter().enumerate() {
        vary_value(value, &format!("vary.values[{index}]"))?;
    }
    let Some(cells) = vary["cells"].as_array() else {
        return fail("vary.cells is invalid");
    };
    if cells.len() > VARY_MAX_CELLS {
        return fail("vary.cells is invalid");
    }
    for (index, cell) in cells.iter().enumerate() {
        let cell = exact_keys(
            cell,
            &format!("vary.cells[{index}]"),
            &["label", "value", "state", "job_id", "kept_as", "message"],
        )?;
        text(
            &cell["label"],
            &format!("vary.cells[{index}].label"),
            160,
            true,
            false,
        )?;
        vary_value(&cell["value"], &format!("vary.cells[{index}].value"))?;
        let Some(cell_state) = cell["state"].as_str() else {
            return fail(&format!("vary.cells[{index}].state is invalid"));
        };
        if !CELL_STATES.contains(&cell_state) {
            return fail(&format!("vary.cells[{index}].state is invalid"));
        }
        if !cell["job_id"].is_null() {
            pattern(
                &cell["job_id"],
                &format!("vary.cells[{index}].job_id"),
                re_job(),
            )?;
        }
        if !cell["kept_as"].is_null() {
            text(
                &cell["kept_as"],
                &format!("vary.cells[{index}].kept_as"),
                120,
                true,
                false,
            )?;
        }
        optional_text(
            &cell["message"],
            &format!("vary.cells[{index}].message"),
            400,
        )?;
    }
    if let Some(value) = state.get("canvas") {
        if !value.is_null() {
            canvas(value)?;
        }
    }
    if let Some(value) = state.get("compare") {
        if !value.is_null() {
            compare(value)?;
        }
    }
    if let Some(value) = state.get("survey") {
        if !value.is_null() {
            survey(value)?;
        }
    }
    if let Some(value) = state.get("commands") {
        if !value.is_null() {
            commands(value)?;
        }
    }
    if let Some(develop) = state.get("develop") {
        if !develop.is_null() {
            validate_develop(develop)?;
        }
    }
    if let Some(panel) = state.get("panel").filter(|value| !value.is_null()) {
        let panel = keys(panel, "panel", &["seed_mode"], &["size"])?;
        let Some(seed_mode) = panel["seed_mode"].as_str() else {
            return fail("panel.seed_mode is invalid");
        };
        if !SEED_MODES.contains(&seed_mode) {
            return fail("panel.seed_mode is invalid");
        }
        if let Some(size) = panel.get("size") {
            let size = exact_keys(
                size,
                "panel.size",
                &["format", "width", "height", "mp", "batch", "aspect_lock"],
            )?;
            pattern(&size["format"], "panel.size.format", re_format())?;
            for key in ["width", "height"] {
                integer(&size[key], &format!("panel.size.{key}"), 16, 8192)?;
            }
            number(&size["mp"], "panel.size.mp", Some(0.0), Some(64.0))?;
            integer(&size["batch"], "panel.size.batch", 1, 64)?;
            boolean(&size["aspect_lock"], "panel.size.aspect_lock")?;
        }
    }
    if let Some(edit) = state.get("edit").filter(|value| !value.is_null()) {
        let edit = keys(edit, "edit", &["selection"], &["boxes"])?;
        if let Some(boxes) = edit.get("boxes") {
            box_state(boxes)?;
        }
        let selection = keys(
            &edit["selection"],
            "edit.selection",
            &["has", "bounds", "area_px", "feathered", "tool"],
            &["refining", "mask_crc32"],
        )?;
        boolean(&selection["has"], "edit.selection.has")?;
        if !selection["bounds"].is_null() {
            let bounds = exact_keys(
                &selection["bounds"],
                "edit.selection.bounds",
                &["x", "y", "w", "h"],
            )?;
            for key in ["x", "y"] {
                integer(
                    &bounds[key],
                    &format!("edit.selection.bounds.{key}"),
                    0,
                    65_536,
                )?;
            }
            for key in ["w", "h"] {
                integer(
                    &bounds[key],
                    &format!("edit.selection.bounds.{key}"),
                    1,
                    65_536,
                )?;
            }
        }
        integer(
            &selection["area_px"],
            "edit.selection.area_px",
            0,
            2_i64.pow(32),
        )?;
        boolean(&selection["feathered"], "edit.selection.feathered")?;
        let Some(tool) = selection["tool"].as_str() else {
            return fail("edit.selection.tool is invalid");
        };
        if !SELECTION_TOOLS.contains(&tool) {
            return fail("edit.selection.tool is invalid");
        }
        if let Some(refining) = selection.get("refining") {
            boolean(refining, "edit.selection.refining")?;
        }
        if let Some(crc) = selection.get("mask_crc32") {
            if !crc.is_null() {
                integer(crc, "edit.selection.mask_crc32", 0, 2_i64.pow(32) - 1)?;
            }
        }
    }
    let Some(kept) = state["kept"].as_array() else {
        return fail("kept is invalid");
    };
    if kept.len() > KEPT_LIMIT {
        return fail("kept is invalid");
    }
    for (index, row) in kept.iter().enumerate() {
        let row = exact_keys(
            row,
            &format!("kept[{index}]"),
            &["revision_id", "label", "saved_at", "job_id"],
        )?;
        pattern(
            &row["revision_id"],
            &format!("kept[{index}].revision_id"),
            re_revision(),
        )?;
        text(
            &row["label"],
            &format!("kept[{index}].label"),
            120,
            true,
            false,
        )?;
        plain_text(&row["saved_at"], &format!("kept[{index}].saved_at"), 40)?;
        pattern(&row["job_id"], &format!("kept[{index}].job_id"), re_job())?;
    }
    if let Some(references) = state.get("references") {
        validate_references(references)?;
    }
    if let Some(model) = state.get("model") {
        validate_model(model)?;
    }
    Ok(Value::Object(state.clone()))
}

// --- action payloads -------------------------------------------------------

fn payload_table(action: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    const NONE: &[&str] = &[];
    let table: (&'static [&'static str], &'static [&'static str]) = match action {
        "select_tile" => (&["axis", "key"], NONE),
        "clear_axis" => (&["axis"], NONE),
        "set_intent" => (&["text"], NONE),
        "set_manual_prompt" => (&["text"], NONE),
        "set_mode" => (&["mode"], NONE),
        "set_sampling" => (
            NONE,
            &[
                "profile",
                "steps",
                "cfg",
                "sampler",
                "scheduler",
                "negative",
            ],
        ),
        "set_lora_strength" => (&["file", "strength"], NONE),
        "set_seed" => (&["seed"], NONE),
        "set_seed_mode" => (&["mode"], NONE),
        "set_size" => (
            NONE,
            &[
                "format",
                "width",
                "height",
                "mp",
                "batch",
                "swap",
                "aspect_lock",
            ],
        ),
        "keep" => (&["name"], &["job_id"]),
        "vary" => (&["variable", "values"], NONE),
        "restore" => (&["revision_id"], NONE),
        "open_result" => (&["job_id"], NONE),
        "set_canvas" => (NONE, &["zoom", "center", "viewer"]),
        "compare" => (
            NONE,
            &["a", "b", "mode", "swap", "linked", "wipe", "zoom", "close"],
        ),
        "survey" => (NONE, &["ids", "active", "remove", "pick", "close"]),
        "set_develop" => (NONE, &DEVELOP_GROUP_IDS),
        "reset_develop" => (NONE, &["group"]),
        "set_develop_before" => (&["on"], NONE),
        "set_develop_group" => (&["group", "on"], NONE),
        "set_develop_clipping" => (NONE, &["shadows", "highlights"]),
        "set_develop_white_balance" => (NONE, &["mode", "x", "y", "w", "h", "picking"]),
        "set_develop_preset" => (&["op"], &["name", "groups", "names", "file"]),
        "auto_tone" => (NONE, &["sliders"]),
        "set_develop_masks" => (NONE, &["masks", "select", "pins", "overlay"]),
        "generate_edit" => (
            &["operation"],
            &[
                "prompt", "target", "variants", "seed", "mask", "model", "live", "strength",
            ],
        ),
        "set_edit_light" => (
            NONE,
            &[
                "tone",
                "from",
                "x",
                "y",
                "behind",
                "strength",
                "softness",
                "contrast",
                "fill",
                "shadows",
                "background",
                "live",
                "light",
                "add",
                "remove",
                "on",
                "color",
                "kelvin",
            ],
        ),
        "outpaint_edit" => (
            NONE,
            &[
                "left", "top", "right", "bottom", "prompt", "variants", "seed", "model",
            ],
        ),
        "accept_outpaint" => (NONE, &["variant", "name"]),
        "accept_edit" => (NONE, &["name"]),
        "set_edit_layer" => (&["layer"], &["variant", "on", "delete"]),
        "set_layer_mask" => (&["layer"], &["invert", "feather", "density"]),
        "regenerate_layer" => (&["layer"], NONE),
        "set_edit_crop" => (
            NONE,
            &["crop", "angle", "straighten", "rotate", "flip", "size"],
        ),
        "edit_history_jump" => (&["at"], NONE),
        "view_edit" => (NONE, &["edge"]),
        "set_edit_mode" => (&["mode"], NONE),
        "targeted_adjust" => (&["group", "x", "y", "amount"], &["channel", "property"]),
        "set_edit_selection" => (
            &["op"],
            &[
                "px", "on", "scale", "scale_x", "scale_y", "rotate", "dx", "dy", "name", "mode",
            ],
        ),
        "set_edit_tool" => (&["tool"], NONE),
        "refine_edit_selection" => (
            NONE,
            &[
                "radius", "smooth", "feather", "contrast", "shift", "smart", "output", "apply",
                "cancel",
            ],
        ),
        "run_command" => (&["id"], NONE),
        "set_edit_boxes" => (
            NONE,
            &[
                "boxes",
                "prompt",
                "model",
                "color_match",
                "variants",
                "seed",
                "limit",
            ],
        ),
        "find_edit_boxes" => (&["query"], NONE),
        "run_edit_boxes" => (NONE, &["variants", "seed"]),
        "export_edit" => (NONE, &["format", "quality", "size", "metadata"]),
        "add_reference" => (&["job_id"], &["role", "slot", "surface"]),
        "remove_reference" => (&["index"], &["slot", "surface"]),
        "set_model" => (&["family"], &["variant", "file", "surface"]),
        "generate" | "vary_stop" | "start_fresh" | "stop_edit" | "discard_outpaint"
        | "edit_undo" | "edit_redo" | "remove_background" => (NONE, NONE),
        _ => return None,
    };
    Some(table)
}

fn check_payload_keys(action: &str, payload: &Map<String, Value>) -> Result<(), BridgeError> {
    let Some((required, optional)) = payload_table(action) else {
        return fail("action is unsupported");
    };
    if required.iter().any(|key| !payload.contains_key(*key))
        || payload
            .keys()
            .any(|key| !required.contains(&key.as_str()) && !optional.contains(&key.as_str()))
    {
        return fail(&format!("{action} payload is invalid"));
    }
    Ok(())
}

fn bool_field(payload: &Map<String, Value>, key: &str) -> Result<Option<bool>, BridgeError> {
    payload
        .get(key)
        .map(|value| boolean(value, key))
        .transpose()
}

fn number_field(
    payload: &Map<String, Value>,
    key: &str,
    minimum: Option<f64>,
    maximum: Option<f64>,
) -> Result<Option<f64>, BridgeError> {
    payload
        .get(key)
        .map(|value| number(value, key, minimum, maximum))
        .transpose()
}

fn integer_field(
    payload: &Map<String, Value>,
    key: &str,
    minimum: i64,
    maximum: i64,
) -> Result<Option<i64>, BridgeError> {
    payload
        .get(key)
        .map(|value| integer(value, key, minimum, maximum))
        .transpose()
}

pub fn validate_action_payload(action: &str, payload: &Value) -> Result<Value, BridgeError> {
    let Some(payload) = payload.as_object() else {
        return fail("action payload must be an object");
    };
    check_payload_keys(action, payload)?;
    match action {
        "select_tile" => {
            let Some(axis) = payload["axis"].as_str() else {
                return fail("select_tile axis is invalid");
            };
            if !AXES.contains(&axis) {
                return fail("select_tile axis is invalid");
            }
            Ok(json!({
                "axis": axis,
                "key": pattern(&payload["key"], "select_tile key", re_key())?
            }))
        }
        "clear_axis" => {
            let Some(axis) = payload["axis"].as_str() else {
                return fail("clear_axis axis is invalid");
            };
            if !AXES.contains(&axis) {
                return fail("clear_axis axis is invalid");
            }
            Ok(json!({"axis": axis}))
        }
        "set_intent" => Ok(json!({
            "text": text(&payload["text"], "set_intent text", 4000, true, false)?
        })),
        "set_manual_prompt" => Ok(json!({
            "text": text(&payload["text"], "set_manual_prompt text", 20000, false, false)?
        })),
        "set_mode" => {
            let Some(mode) = payload["mode"].as_str() else {
                return fail("set_mode mode is invalid");
            };
            if !matches!(mode, "builder" | "manual") {
                return fail("set_mode mode is invalid");
            }
            Ok(json!({"mode": mode}))
        }
        "set_sampling" => {
            if payload.is_empty() {
                return fail("set_sampling needs at least one field");
            }
            let mut out = Map::new();
            if let Some(profile) = payload.get("profile") {
                let Some(profile) = profile.as_str() else {
                    return fail("set_sampling profile is invalid");
                };
                if !matches!(profile, "turbo" | "raw") {
                    return fail("set_sampling profile is invalid");
                }
                out.insert("profile".to_string(), Value::String(profile.to_string()));
            }
            if let Some(steps) = integer_field(payload, "steps", 1, 100)? {
                out.insert("steps".to_string(), Value::from(steps));
            }
            if let Some(cfg) = number_field(payload, "cfg", Some(0.1), Some(20.0))? {
                out.insert("cfg".to_string(), Value::from(cfg));
            }
            for key in ["sampler", "scheduler"] {
                if let Some(value) = payload.get(key) {
                    out.insert(
                        key.to_string(),
                        Value::String(pattern(value, &format!("set_sampling {key}"), re_token())?),
                    );
                }
            }
            if let Some(negative) = payload.get("negative") {
                out.insert(
                    "negative".to_string(),
                    Value::String(text(negative, "set_sampling negative", 8192, true, false)?),
                );
            }
            Ok(Value::Object(out))
        }
        "set_lora_strength" => Ok(json!({
            "file": lora_file(&payload["file"], "set_lora_strength file")?,
            "strength": number(&payload["strength"], "set_lora_strength strength", Some(0.0), Some(2.0))?
        })),
        "set_seed" => Ok(json!({
            "seed": integer(&payload["seed"], "set_seed seed", 0, 9_007_199_254_740_991)?
        })),
        "set_seed_mode" => {
            let Some(mode) = payload["mode"].as_str() else {
                return fail("set_seed_mode mode is invalid");
            };
            if !SEED_MODES.contains(&mode) {
                return fail("set_seed_mode mode is invalid");
            }
            Ok(json!({"mode": mode}))
        }
        "set_size" => {
            if payload.is_empty() {
                return fail("set_size needs at least one field");
            }
            let mut out = Map::new();
            if let Some(format) = payload.get("format") {
                out.insert(
                    "format".to_string(),
                    Value::String(pattern(format, "set_size format", re_format())?),
                );
            }
            for key in ["width", "height"] {
                if let Some(value) = integer_field(payload, key, 16, 8192)? {
                    out.insert(key.to_string(), Value::from(value));
                }
            }
            if let Some(mp) = number_field(payload, "mp", Some(0.05), Some(16.0))? {
                out.insert("mp".to_string(), Value::from(mp));
            }
            if let Some(batch) = integer_field(payload, "batch", 1, 64)? {
                out.insert("batch".to_string(), Value::from(batch));
            }
            for key in ["swap", "aspect_lock"] {
                if let Some(value) = bool_field(payload, key)? {
                    out.insert(key.to_string(), Value::Bool(value));
                }
            }
            Ok(Value::Object(out))
        }
        "keep" => {
            let name = text(&payload["name"], "keep name", 120, false, false)?
                .trim()
                .to_string();
            let mut out = Map::new();
            out.insert("name".to_string(), Value::String(name));
            if let Some(job) = payload.get("job_id") {
                if !job.is_null() {
                    out.insert(
                        "job_id".to_string(),
                        Value::String(pattern(job, "keep job_id", re_job())?),
                    );
                }
            }
            Ok(Value::Object(out))
        }
        "vary" => {
            let variable = pattern(&payload["variable"], "vary variable", re_vary_variable())?;
            let Some(values) = payload["values"].as_array() else {
                return fail("vary needs 2 to 4 values");
            };
            if values.len() < 2 || values.len() > VARY_MAX_CELLS {
                return fail("vary needs 2 to 4 values");
            }
            let choice = matches!(variable.as_str(), "sampler" | "scheduler" | "profile")
                || variable.starts_with("axis:");
            let mut canonical = Vec::new();
            let mut seen = HashSet::new();
            for (index, value) in values.iter().enumerate() {
                let canonical_value = if choice {
                    Value::String(pattern(value, &format!("vary values[{index}]"), re_key())?)
                } else if variable == "seed" {
                    Value::from(integer(
                        value,
                        &format!("vary values[{index}]"),
                        0,
                        9_007_199_254_740_991,
                    )?)
                } else if variable == "steps" {
                    Value::from(integer(value, &format!("vary values[{index}]"), 1, 100)?)
                } else if variable == "cfg" {
                    Value::from(number(
                        value,
                        &format!("vary values[{index}]"),
                        Some(0.1),
                        Some(20.0),
                    )?)
                } else {
                    Value::from(number(
                        value,
                        &format!("vary values[{index}]"),
                        Some(0.0),
                        Some(2.0),
                    )?)
                };
                let key = canonical_value.to_string();
                if !seen.insert(key) {
                    return fail("vary values must be different");
                }
                canonical.push(canonical_value);
            }
            Ok(json!({"variable": variable, "values": canonical}))
        }
        "restore" => Ok(json!({
            "revision_id": pattern(&payload["revision_id"], "restore revision_id", re_revision())?
        })),
        "set_canvas" => {
            if payload.is_empty() {
                return fail("set_canvas needs zoom, center or viewer");
            }
            let mut out = Map::new();
            if let Some(zoom) = payload.get("zoom") {
                let value = if matches!(zoom.as_str(), Some("fit" | "fill")) {
                    zoom.clone()
                } else {
                    Value::from(number(
                        zoom,
                        "set_canvas zoom",
                        Some(CANVAS_ZOOM_MIN),
                        Some(CANVAS_ZOOM_MAX),
                    )?)
                };
                out.insert("zoom".to_string(), value);
            }
            if let Some(center) = payload.get("center") {
                let Some(center) = center.as_array() else {
                    return fail("set_canvas center must be [x, y]");
                };
                if center.len() != 2 {
                    return fail("set_canvas center must be [x, y]");
                }
                let x = number(&center[0], "set_canvas center[0]", Some(0.0), Some(1.0))?;
                let y = number(&center[1], "set_canvas center[1]", Some(0.0), Some(1.0))?;
                if out
                    .get("zoom")
                    .and_then(Value::as_str)
                    .is_some_and(|zoom| matches!(zoom, "fit" | "fill"))
                {
                    return fail("set_canvas center needs a zoom number, not fit or fill");
                }
                out.insert("center".to_string(), json!([x, y]));
            }
            if let Some(viewer) = bool_field(payload, "viewer")? {
                out.insert("viewer".to_string(), Value::Bool(viewer));
            }
            Ok(Value::Object(out))
        }
        "compare" => {
            if payload.is_empty() {
                return fail("compare needs a and b, or a change to the open Compare");
            }
            if payload.contains_key("close") {
                if payload.len() != 1 || payload["close"].as_bool() != Some(true) {
                    return fail("compare close takes no other field and must be true");
                }
                return Ok(json!({"close": true}));
            }
            if payload.contains_key("a") != payload.contains_key("b") {
                return fail("compare needs both a and b");
            }
            let mut out = Map::new();
            if let Some(a) = payload.get("a") {
                let a = pattern(a, "compare a", re_job())?;
                let b = pattern(&payload["b"], "compare b", re_job())?;
                if a == b {
                    return fail("compare a and b must be different pictures");
                }
                out.insert("a".to_string(), Value::String(a));
                out.insert("b".to_string(), Value::String(b));
            }
            if let Some(mode) = payload.get("mode") {
                let Some(mode) = mode.as_str() else {
                    return fail("compare mode must be side or slider");
                };
                if !COMPARE_MODES.contains(&mode) {
                    return fail("compare mode must be side or slider");
                }
                out.insert("mode".to_string(), Value::String(mode.to_string()));
            }
            for key in ["swap", "linked"] {
                if let Some(value) = bool_field(payload, key)? {
                    out.insert(key.to_string(), Value::Bool(value));
                }
            }
            if let Some(wipe) = number_field(payload, "wipe", Some(0.0), Some(1.0))? {
                out.insert("wipe".to_string(), Value::from(wipe));
            }
            if let Some(zoom) = payload.get("zoom") {
                let value = if zoom.as_str() == Some("fit") {
                    Value::String("fit".to_string())
                } else {
                    Value::from(number(
                        zoom,
                        "compare zoom",
                        Some(COMPARE_ZOOM_MIN),
                        Some(COMPARE_ZOOM_MAX),
                    )?)
                };
                out.insert("zoom".to_string(), value);
            }
            Ok(Value::Object(out))
        }
        "survey" => {
            if payload.len() != 1 {
                return fail("survey takes exactly one of ids, active, remove, pick or close");
            }
            if let Some(close) = payload.get("close") {
                if close.as_bool() != Some(true) {
                    return fail("survey close must be true");
                }
                return Ok(json!({"close": true}));
            }
            if let Some(ids) = payload.get("ids") {
                let Some(ids) = ids.as_array() else {
                    return fail("survey ids must list 2 to 12 pictures");
                };
                if ids.len() < SURVEY_MIN || ids.len() > SURVEY_MAX {
                    return fail("survey ids must list 2 to 12 pictures");
                }
                let mut out = Vec::new();
                let mut seen = HashSet::new();
                for (index, job) in ids.iter().enumerate() {
                    let job = pattern(job, &format!("survey ids[{index}]"), re_job())?;
                    if !seen.insert(job.clone()) {
                        return fail("survey ids must be different");
                    }
                    out.push(Value::String(job));
                }
                return Ok(json!({"ids": out}));
            }
            let key = payload.keys().next().map(String::as_str).unwrap_or("");
            let value = pattern(&payload[key], &format!("survey {key}"), re_job())?;
            Ok(json!({key: value}))
        }
        "open_result" => Ok(json!({
            "job_id": pattern(&payload["job_id"], "open_result job_id", re_job())?
        })),
        "set_develop" => {
            if payload.is_empty() {
                return fail("set_develop needs light, color, mixer, grading, curve, detail or effects values");
            }
            let mut out = Map::new();
            for &(group, ref table) in develop_groups() {
                let Some(values) = payload.get(group) else {
                    continue;
                };
                let Some(values) = values.as_object() else {
                    return fail(&format!("set_develop {group} must be an object"));
                };
                let points_keys: &[&str] = if group == "curve" { &["master"] } else { &[] };
                let required: Vec<&str> = table.iter().map(|(key, _)| *key).collect();
                let values_value = Value::Object(values.clone());
                let object = keys(
                    &values_value,
                    &format!("set_develop {group}"),
                    &[],
                    &required
                        .iter()
                        .copied()
                        .chain(points_keys.iter().copied())
                        .collect::<Vec<_>>(),
                )?;
                if object.is_empty() {
                    return fail(&format!("set_develop needs at least one {group} value"));
                }
                let mut clean = Map::new();
                for (key, value) in object {
                    if points_keys.contains(&key.as_str()) {
                        clean.insert(
                            key.clone(),
                            points(value, &format!("set_develop {group}.{key}"))?,
                        );
                    } else {
                        let Some((low, high)) = table
                            .iter()
                            .find(|(name, _)| name == key)
                            .map(|(_, bounds)| *bounds)
                        else {
                            return fail(&format!("set_develop {group}.{key} is invalid"));
                        };
                        clean.insert(
                            key.clone(),
                            Value::from(number(
                                value,
                                &format!("set_develop {group}.{key}"),
                                Some(low),
                                Some(high),
                            )?),
                        );
                    }
                }
                out.insert(group.to_string(), Value::Object(clean));
            }
            Ok(Value::Object(out))
        }
        "reset_develop" => match payload.get("group") {
            None => Ok(json!({})),
            Some(group) => {
                let Some(group) = group.as_str() else {
                    return fail("reset_develop group must be light, color, mixer, grading, curve, detail or effects");
                };
                if !DEVELOP_GROUP_IDS.contains(&group) {
                    return fail("reset_develop group must be light, color, mixer, grading, curve, detail or effects");
                }
                Ok(json!({"group": group}))
            }
        },
        "set_develop_group" => {
            let Some(group) = payload["group"].as_str() else {
                return fail("set_develop_group group must be light, color, mixer, grading, curve, detail or effects");
            };
            if !DEVELOP_GROUP_IDS.contains(&group) {
                return fail("set_develop_group group must be light, color, mixer, grading, curve, detail or effects");
            }
            Ok(json!({
                "group": group,
                "on": boolean(&payload["on"], "set_develop_group on")?
            }))
        }
        "set_develop_clipping" => {
            if payload.is_empty() {
                return fail("set_develop_clipping needs shadows or highlights");
            }
            let mut out = Map::new();
            for (key, value) in payload {
                out.insert(
                    key.clone(),
                    Value::Bool(boolean(value, &format!("set_develop_clipping {key}"))?),
                );
            }
            Ok(Value::Object(out))
        }
        "set_develop_preset" => {
            let Some(op) = payload["op"].as_str() else {
                return fail("set_develop_preset op must be copy, paste, save, apply, delete, preview, preview_end, export or import");
            };
            if !DEVELOP_PRESET_OPS.contains(&op) {
                return fail("set_develop_preset op must be copy, paste, save, apply, delete, preview, preview_end, export or import");
            }
            if payload.contains_key("names") && op != "export" {
                return fail("set_develop_preset names belong to export, file to import (and import needs file)");
            }
            if payload.contains_key("file") != (op == "import") {
                return fail("set_develop_preset names belong to export, file to import (and import needs file)");
            }
            if op == "export" {
                if payload.contains_key("name") || payload.contains_key("groups") {
                    return fail("set_develop_preset export takes names only");
                }
                let Some(names) = payload.get("names") else {
                    return Ok(json!({"op": op}));
                };
                let Some(names) = names.as_array() else {
                    return fail("set_develop_preset names must list 1-60 different presets");
                };
                if names.is_empty() || names.len() > DEVELOP_PRESETS_MAX {
                    return fail("set_develop_preset names must list 1-60 different presets");
                }
                let mut out = Vec::new();
                let mut seen = HashSet::new();
                for name in names {
                    let name = preset_name(name, "set_develop_preset names")?;
                    if !seen.insert(name.clone()) {
                        return fail("set_develop_preset names must list 1-60 different presets");
                    }
                    out.push(Value::String(name));
                }
                return Ok(json!({"op": op, "names": out}));
            }
            if op == "import" {
                if payload.len() != 2 {
                    return fail("set_develop_preset import takes file only");
                }
                return Ok(json!({
                    "op": op,
                    "file": text(
                        &payload["file"],
                        "set_develop_preset file",
                        DEVELOP_PRESET_FILE_CHARS,
                        false,
                        false
                    )?
                }));
            }
            if payload.contains_key("groups") && op != "copy" {
                return fail("set_develop_preset groups belong to copy");
            }
            if matches!(op, "copy" | "paste" | "preview_end") {
                if payload.contains_key("name") {
                    return fail("set_develop_preset copy, paste and preview_end take no name");
                }
                if let Some(groups) = payload.get("groups") {
                    return Ok(json!({
                        "op": op,
                        "groups": develop_group_list(groups, "set_develop_preset groups")?
                    }));
                }
                return Ok(json!({"op": op}));
            }
            let Some(name) = payload.get("name") else {
                return fail("set_develop_preset save, apply, delete and preview need a name");
            };
            Ok(json!({
                "op": op,
                "name": preset_name(name, "set_develop_preset name")?
            }))
        }
        "set_develop_white_balance" => {
            let keys: HashSet<&str> = payload.keys().map(String::as_str).collect();
            if keys == HashSet::from(["mode"]) {
                let Some(mode) = payload["mode"].as_str() else {
                    return fail("set_develop_white_balance mode must be as_shot, auto, daylight, cloudy, shade or flash");
                };
                if !WB_MODES.contains(&mode) {
                    return fail("set_develop_white_balance mode must be as_shot, auto, daylight, cloudy, shade or flash");
                }
                return Ok(json!({"mode": mode}));
            }
            if keys == HashSet::from(["picking"]) {
                return Ok(json!({
                    "picking": boolean(&payload["picking"], "set_develop_white_balance picking")?
                }));
            }
            if keys == HashSet::from(["x", "y"]) || keys == HashSet::from(["x", "y", "w", "h"]) {
                let mut out = Map::new();
                for key in ["h", "w", "x", "y"] {
                    if let Some(value) = payload.get(key) {
                        out.insert(
                            key.to_string(),
                            Value::from(number(
                                value,
                                &format!("set_develop_white_balance {key}"),
                                Some(0.0),
                                Some(1.0),
                            )?),
                        );
                    }
                }
                if keys.contains("w") {
                    let w = out["w"].as_f64().unwrap_or(0.0);
                    let h = out["h"].as_f64().unwrap_or(0.0);
                    let x = out["x"].as_f64().unwrap_or(0.0);
                    let y = out["y"].as_f64().unwrap_or(0.0);
                    if w <= 0.0 || h <= 0.0 || x + w > 1.0 + 1e-9 || y + h > 1.0 + 1e-9 {
                        return fail("set_develop_white_balance area must have a size and lie inside the picture");
                    }
                }
                return Ok(Value::Object(out));
            }
            fail("set_develop_white_balance needs mode, picking, or x and y (with w and h for an area)")
        }
        "auto_tone" => {
            let Some(sliders) = payload.get("sliders") else {
                return Ok(json!({}));
            };
            let Some(sliders) = sliders.as_array() else {
                return fail("auto_tone sliders must be distinct names of exposure, contrast, highlights, shadows, whites, blacks");
            };
            if sliders.is_empty() {
                return fail("auto_tone sliders must be distinct names of exposure, contrast, highlights, shadows, whites, blacks");
            }
            let mut seen = HashSet::new();
            for slider in sliders {
                let Some(slider) = slider.as_str() else {
                    return fail("auto_tone sliders must be distinct names of exposure, contrast, highlights, shadows, whites, blacks");
                };
                if ![
                    "exposure",
                    "contrast",
                    "highlights",
                    "shadows",
                    "whites",
                    "blacks",
                ]
                .contains(&slider)
                    || !seen.insert(slider.to_string())
                {
                    return fail("auto_tone sliders must be distinct names of exposure, contrast, highlights, shadows, whites, blacks");
                }
            }
            let ordered: Vec<Value> = [
                "exposure",
                "contrast",
                "highlights",
                "shadows",
                "whites",
                "blacks",
            ]
            .iter()
            .filter(|slider| seen.contains(**slider))
            .map(|slider| Value::String((*slider).to_string()))
            .collect();
            Ok(json!({"sliders": ordered}))
        }
        "set_develop_masks" => {
            if payload.is_empty() {
                return fail("set_develop_masks needs masks, select, pins or overlay");
            }
            let mut out = Map::new();
            if let Some(value) = payload.get("masks") {
                out.insert(
                    "masks".to_string(),
                    masks(value, "set_develop_masks masks", false)?,
                );
            }
            if let Some(select) = payload.get("select") {
                let select = keys(select, "set_develop_masks select", &["id"], &["component"])?;
                let mut clean = Map::new();
                clean.insert(
                    "id".to_string(),
                    mask_id(&select["id"], "set_develop_masks select.id", false)?,
                );
                if let Some(component) = select.get("component") {
                    clean.insert(
                        "component".to_string(),
                        Value::from(integer(
                            component,
                            "set_develop_masks select.component",
                            0,
                            DEVELOP_MASK_COMPONENTS_MAX as i64 - 1,
                        )?),
                    );
                }
                out.insert("select".to_string(), Value::Object(clean));
            }
            if let Some(pins) = payload.get("pins") {
                out.insert(
                    "pins".to_string(),
                    Value::Bool(boolean(pins, "set_develop_masks pins")?),
                );
            }
            if let Some(overlay) = payload.get("overlay") {
                out.insert(
                    "overlay".to_string(),
                    mask_overlay(overlay, "set_develop_masks overlay", false)?,
                );
            }
            Ok(Value::Object(out))
        }
        "generate_edit" => {
            let Some(operation) = payload["operation"].as_str() else {
                return fail(
                    "generate_edit operation must be fill, replace, remove, restyle or relight",
                );
            };
            if !GENERATIVE_OPERATIONS.contains(&operation) {
                return fail(
                    "generate_edit operation must be fill, replace, remove, restyle or relight",
                );
            }
            let mut out = Map::new();
            out.insert(
                "operation".to_string(),
                Value::String(operation.to_string()),
            );
            for (key, limit) in [("prompt", 400), ("target", 200)] {
                if let Some(value) = payload.get(key) {
                    out.insert(
                        key.to_string(),
                        Value::String(text(
                            value,
                            &format!("generate_edit {key}"),
                            limit,
                            true,
                            false,
                        )?),
                    );
                }
            }
            let relight_words = operation == "relight" && !payload.contains_key("prompt");
            if operation != "remove"
                && !relight_words
                && out
                    .get("prompt")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .is_empty()
            {
                return fail("generate_edit needs a prompt for fill, replace and restyle (and a non-empty one for relight)");
            }
            if let Some(live) = payload.get("live") {
                if operation != "relight" {
                    return fail("generate_edit live is for relight only");
                }
                out.insert(
                    "live".to_string(),
                    Value::Bool(boolean(live, "generate_edit live")?),
                );
            }
            if let Some(variants) = integer_field(payload, "variants", 1, 4)? {
                out.insert("variants".to_string(), Value::from(variants));
            }
            if let Some(seed) = integer_field(payload, "seed", 0, 2_i64.pow(31) - 1)? {
                out.insert("seed".to_string(), Value::from(seed));
            }
            if let Some(mask) = payload.get("mask") {
                out.insert(
                    "mask".to_string(),
                    mask_id(mask, "generate_edit mask", true)?,
                );
            }
            if let Some(model) = payload.get("model") {
                let Some(model) = model.as_str() else {
                    return fail("generate_edit model must be qwen-image-2.1, flux3-klein, flux2-klein or krea2");
                };
                if !EDIT_MODELS.contains(&model) {
                    return fail("generate_edit model must be qwen-image-2.1, flux3-klein, flux2-klein or krea2");
                }
                out.insert("model".to_string(), Value::String(model.to_string()));
            }
            if let Some(strength) = payload.get("strength") {
                if operation == "relight" {
                    return fail("generate_edit strength is not for relight");
                }
                out.insert(
                    "strength".to_string(),
                    Value::from(number(
                        strength,
                        "generate_edit strength",
                        Some(0.0),
                        Some(1.0),
                    )?),
                );
            }
            if let Some(sky) = payload.get("sky") {
                if operation != "restyle" {
                    return fail("generate_edit sky is for restyle only");
                }
                let sky = keys(
                    sky,
                    "generate_edit sky",
                    &[],
                    &[
                        "shift_edge",
                        "fade_edge",
                        "brightness",
                        "temperature",
                        "lighting_mode",
                        "lighting",
                        "color",
                        "haze",
                        "reflect",
                    ],
                )?;
                for (key, (low, high)) in [
                    ("shift_edge", (-20, 20)),
                    ("fade_edge", (0, 20)),
                    ("brightness", (-100, 100)),
                    ("temperature", (-100, 100)),
                    ("lighting", (0, 100)),
                    ("color", (0, 100)),
                    ("haze", (0, 100)),
                    ("reflect", (0, 100)),
                ] {
                    if let Some(value) = sky.get(key) {
                        integer(value, &format!("generate_edit sky.{key}"), low, high)?;
                    }
                }
                if let Some(mode) = sky.get("lighting_mode") {
                    if !matches!(mode.as_str(), Some("multiply" | "screen")) {
                        return fail("generate_edit sky.lighting_mode must be multiply or screen");
                    }
                }
                out.insert("sky".to_string(), Value::Object(sky.clone()));
            }
            Ok(Value::Object(out))
        }
        "set_edit_light" => {
            if payload.is_empty() {
                return fail("set_edit_light needs at least one field");
            }
            let mut out = Map::new();
            if let Some(light) = payload.get("light") {
                out.insert(
                    "light".to_string(),
                    Value::from(integer(light, "set_edit_light light", 1, LIGHTS_MAX)?),
                );
            }
            for key in ["add", "remove"] {
                if let Some(value) = payload.get(key) {
                    if value.as_bool() != Some(true) {
                        return fail(&format!("set_edit_light {key} must be true"));
                    }
                    out.insert(key.to_string(), Value::Bool(true));
                }
            }
            if out.contains_key("add") && (out.contains_key("remove") || out.contains_key("light"))
            {
                return fail("set_edit_light add takes no light and no remove");
            }
            if out.contains_key("remove")
                && payload
                    .keys()
                    .any(|key| !matches!(key.as_str(), "remove" | "light"))
            {
                return fail("set_edit_light remove takes only light");
            }
            if let Some(tone) = payload.get("tone") {
                let Some(tone) = tone.as_str() else {
                    return fail("set_edit_light tone must be warm golden, neutral white, cool blue, soft daylight or dim, moody");
                };
                if !LIGHT_TONES.contains(&tone) {
                    return fail("set_edit_light tone must be warm golden, neutral white, cool blue, soft daylight or dim, moody");
                }
                out.insert("tone".to_string(), Value::String(tone.to_string()));
            }
            if matches!(
                ["tone", "color", "kelvin"]
                    .iter()
                    .filter(|key| payload.contains_key(**key))
                    .count(),
                2..=usize::MAX
            ) {
                return fail("set_edit_light takes one of tone, color or kelvin");
            }
            if let Some(color) = payload.get("color") {
                static RE: OnceLock<Regex> = OnceLock::new();
                let re = RE.get_or_init(|| Regex::new(r"^#[0-9a-fA-F]{6}$").expect("hex"));
                out.insert(
                    "color".to_string(),
                    Value::String(pattern(color, "set_edit_light color", re)?.to_lowercase()),
                );
            }
            if let Some(kelvin) = payload.get("kelvin") {
                out.insert(
                    "kelvin".to_string(),
                    Value::from(integer(
                        kelvin,
                        "set_edit_light kelvin",
                        LIGHT_KELVIN.0,
                        LIGHT_KELVIN.1,
                    )?),
                );
            }
            if let Some(from) = payload.get("from") {
                let Some(from) = from.as_str() else {
                    return fail("set_edit_light from must be from the left, from the right, from the front, from behind, from above or from below");
                };
                if !LIGHT_FROM.contains(&from) {
                    return fail("set_edit_light from must be from the left, from the right, from the front, from behind, from above or from below");
                }
                out.insert("from".to_string(), Value::String(from.to_string()));
            }
            for key in ["x", "y"] {
                if let Some(value) = payload.get(key) {
                    out.insert(
                        key.to_string(),
                        Value::from(number(
                            value,
                            &format!("set_edit_light {key}"),
                            Some(-1.0),
                            Some(1.0),
                        )?),
                    );
                }
            }
            for (key, (low, high)) in light_controls()
                .into_iter()
                .chain([("shadows", (0.0, 1.0)), ("background", (0.0, 1.0))])
            {
                if let Some(value) = payload.get(key) {
                    out.insert(
                        key.to_string(),
                        Value::from(number(
                            value,
                            &format!("set_edit_light {key}"),
                            Some(low),
                            Some(high),
                        )?),
                    );
                }
            }
            for key in ["behind", "live", "on"] {
                if let Some(value) = payload.get(key) {
                    out.insert(
                        key.to_string(),
                        Value::Bool(boolean(value, &format!("set_edit_light {key}"))?),
                    );
                }
            }
            Ok(Value::Object(out))
        }
        "outpaint_edit" => {
            let mut out = Map::new();
            for side in OUTPAINT_SIDES {
                if let Some(value) = payload.get(side) {
                    out.insert(
                        side.to_string(),
                        Value::from(integer(value, &format!("outpaint_edit {side}"), 0, 32_768)?),
                    );
                }
            }
            if let Some(value) = payload.get("prompt") {
                out.insert(
                    "prompt".to_string(),
                    Value::String(text(value, "outpaint_edit prompt", 400, true, false)?),
                );
            }
            if let Some(variants) = integer_field(payload, "variants", 1, 4)? {
                out.insert("variants".to_string(), Value::from(variants));
            }
            if let Some(seed) = integer_field(payload, "seed", 0, 2_i64.pow(31) - 1)? {
                out.insert("seed".to_string(), Value::from(seed));
            }
            if let Some(model) = payload.get("model") {
                out.insert(
                    "model".to_string(),
                    Value::String(pattern(model, "outpaint_edit model", re_family())?),
                );
            }
            Ok(Value::Object(out))
        }
        "accept_outpaint" => {
            let mut out = Map::new();
            if let Some(variant) = integer_field(payload, "variant", 0, 3)? {
                out.insert("variant".to_string(), Value::from(variant));
            }
            if let Some(name) = payload.get("name") {
                out.insert(
                    "name".to_string(),
                    Value::String(
                        text(name, "accept_outpaint name", 160, false, false)?
                            .trim()
                            .to_string(),
                    ),
                );
            }
            Ok(Value::Object(out))
        }
        "accept_edit" => {
            let mut out = Map::new();
            if let Some(name) = payload.get("name") {
                out.insert(
                    "name".to_string(),
                    Value::String(
                        text(name, "accept_edit name", 160, false, false)?
                            .trim()
                            .to_string(),
                    ),
                );
            }
            Ok(Value::Object(out))
        }
        "set_edit_layer" => {
            let mut out = Map::new();
            out.insert(
                "layer".to_string(),
                Value::from(integer(
                    &payload["layer"],
                    "set_edit_layer layer",
                    1,
                    2_i64.pow(31),
                )?),
            );
            if let Some(variant) = integer_field(payload, "variant", 0, 3)? {
                out.insert("variant".to_string(), Value::from(variant));
            }
            if let Some(on) = bool_field(payload, "on")? {
                out.insert("on".to_string(), Value::Bool(on));
            }
            if let Some(delete) = bool_field(payload, "delete")? {
                out.insert("delete".to_string(), Value::Bool(delete));
            }
            if out.len() == 1 {
                return fail("set_edit_layer needs variant, on or delete");
            }
            Ok(Value::Object(out))
        }
        "set_layer_mask" => {
            let mut out = Map::new();
            out.insert(
                "layer".to_string(),
                Value::from(integer(
                    &payload["layer"],
                    "set_layer_mask layer",
                    1,
                    2_i64.pow(31),
                )?),
            );
            if let Some(invert) = bool_field(payload, "invert")? {
                out.insert("invert".to_string(), Value::Bool(invert));
            }
            if let Some(feather) = integer_field(payload, "feather", 0, LAYER_MASK_FEATHER_MAX)? {
                out.insert("feather".to_string(), Value::from(feather));
            }
            if let Some(density) = integer_field(payload, "density", 0, 100)? {
                out.insert("density".to_string(), Value::from(density));
            }
            if out.len() == 1 {
                return fail("set_layer_mask needs invert, feather or density");
            }
            Ok(Value::Object(out))
        }
        "regenerate_layer" => Ok(json!({
            "layer": integer(&payload["layer"], "regenerate_layer layer", 1, 2_i64.pow(31))?
        })),
        "set_edit_crop" => {
            if payload.is_empty() {
                return fail("set_edit_crop needs crop, angle, straighten, rotate, flip or size");
            }
            let mut out = Map::new();
            if let Some(crop_value) = payload.get("crop") {
                out.insert(
                    "crop".to_string(),
                    if crop_value.is_null() {
                        Value::Null
                    } else {
                        crop(crop_value, "set_edit_crop crop", false)?
                    },
                );
            }
            if let Some(angle) = number_field(payload, "angle", Some(-45.0), Some(45.0))? {
                out.insert("angle".to_string(), Value::from(angle));
            }
            if let Some(straighten) = payload.get("straighten") {
                let line = exact_keys(
                    straighten,
                    "set_edit_crop straighten",
                    &["x0", "y0", "x1", "y1"],
                )?;
                let mut clean = Map::new();
                for key in ["x0", "y0", "x1", "y1"] {
                    clean.insert(
                        key.to_string(),
                        Value::from(number(
                            &line[key],
                            &format!("set_edit_crop straighten.{key}"),
                            Some(0.0),
                            Some(1.0),
                        )?),
                    );
                }
                let dx = (clean["x1"].as_f64().unwrap_or(0.0)
                    - clean["x0"].as_f64().unwrap_or(0.0))
                .abs();
                let dy = (clean["y1"].as_f64().unwrap_or(0.0)
                    - clean["y0"].as_f64().unwrap_or(0.0))
                .abs();
                if dx + dy < 0.01 {
                    return fail("set_edit_crop straighten needs a line, not a point");
                }
                out.insert("straighten".to_string(), Value::Object(clean));
            }
            if let Some(rotate) = payload.get("rotate") {
                let Some(rotate) = rotate.as_str() else {
                    return fail("set_edit_crop rotate must be left or right");
                };
                if !matches!(rotate, "left" | "right") {
                    return fail("set_edit_crop rotate must be left or right");
                }
                out.insert("rotate".to_string(), Value::String(rotate.to_string()));
            }
            if let Some(flip) = payload.get("flip") {
                let Some(flip) = flip.as_str() else {
                    return fail("set_edit_crop flip must be horizontal or vertical");
                };
                if !matches!(flip, "horizontal" | "vertical") {
                    return fail("set_edit_crop flip must be horizontal or vertical");
                }
                out.insert("flip".to_string(), Value::String(flip.to_string()));
            }
            if let Some(size) = payload.get("size") {
                let size = exact_keys(size, "set_edit_crop size", &["w", "h"])?;
                out.insert(
                    "size".to_string(),
                    json!({
                        "w": integer(&size["w"], "set_edit_crop size.w", 1, 65_536)?,
                        "h": integer(&size["h"], "set_edit_crop size.h", 1, 65_536)?
                    }),
                );
            }
            Ok(Value::Object(out))
        }
        "edit_history_jump" => Ok(json!({
            "at": integer(&payload["at"], "edit_history_jump at", 0, 2_i64.pow(31))?
        })),
        "view_edit" => match payload.get("edge") {
            None => Ok(json!({})),
            Some(edge) => Ok(json!({
                "edge": integer(edge, "view_edit edge", 256, VIEW_EDGE)?
            })),
        },
        "set_edit_mode" => {
            let Some(mode) = payload["mode"].as_str() else {
                return fail("set_edit_mode mode must be adjust, masks, generate or crop");
            };
            if !EDIT_MODES.contains(&mode) {
                return fail("set_edit_mode mode must be adjust, masks, generate or crop");
            }
            Ok(json!({"mode": mode}))
        }
        "targeted_adjust" => {
            let Some(group) = payload["group"].as_str() else {
                return fail("targeted_adjust group must be curve or mixer");
            };
            if !matches!(group, "curve" | "mixer") {
                return fail("targeted_adjust group must be curve or mixer");
            }
            if (payload.contains_key("channel") && group != "curve")
                || (payload.contains_key("property") && group != "mixer")
            {
                return fail(
                    "targeted_adjust takes channel only for curve and property only for mixer",
                );
            }
            let mut out = Map::new();
            out.insert("group".to_string(), Value::String(group.to_string()));
            for key in ["x", "y"] {
                out.insert(
                    key.to_string(),
                    Value::from(number(
                        &payload[key],
                        &format!("targeted_adjust {key}"),
                        Some(0.0),
                        Some(1.0),
                    )?),
                );
            }
            out.insert(
                "amount".to_string(),
                Value::from(number(
                    &payload["amount"],
                    "targeted_adjust amount",
                    Some(-TARGETED_AMOUNT_MAX),
                    Some(TARGETED_AMOUNT_MAX),
                )?),
            );
            if let Some(channel) = payload.get("channel") {
                let Some(channel) = channel.as_str() else {
                    return fail("targeted_adjust channel must be master, red, green or blue");
                };
                if !TARGETED_CHANNELS.contains(&channel) {
                    return fail("targeted_adjust channel must be master, red, green or blue");
                }
                out.insert("channel".to_string(), Value::String(channel.to_string()));
            }
            if let Some(property) = payload.get("property") {
                let Some(property) = property.as_str() else {
                    return fail("targeted_adjust property must be hue, saturation or luminance");
                };
                if !TARGETED_PROPERTIES.contains(&property) {
                    return fail("targeted_adjust property must be hue, saturation or luminance");
                }
                out.insert("property".to_string(), Value::String(property.to_string()));
            }
            Ok(Value::Object(out))
        }
        "set_edit_selection" => {
            let Some(op) = payload["op"].as_str() else {
                return fail("set_edit_selection op must be all, none, invert, grow, shrink, feather, border, smooth, reselect, quick_mask, transform, save or load");
            };
            if !SELECTION_OPS.contains(&op) && !SELECTION_OPS_W23.contains(&op) {
                return fail("set_edit_selection op must be all, none, invert, grow, shrink, feather, border, smooth, reselect, quick_mask, transform, save or load");
            }
            let allowed: &[&str] = match op {
                "quick_mask" => &["on"],
                "transform" => &["scale", "scale_x", "scale_y", "rotate", "dx", "dy"],
                "save" => &["name"],
                "load" => &["name", "mode"],
                _ => &[],
            };
            if payload.keys().any(|key| {
                !["op", "px"].contains(&key.as_str()) && !allowed.contains(&key.as_str())
            }) {
                return fail("set_edit_selection takes no other field");
            }
            let mut out = Map::new();
            out.insert("op".to_string(), Value::String(op.to_string()));
            if let Some(px) = payload.get("px") {
                let (low, high) = match op {
                    "grow" | "shrink" => (1, 500),
                    "feather" => (1, 250),
                    "border" => (1, 200),
                    "smooth" => (1, 100),
                    _ => return fail(&format!("set_edit_selection {op} takes no px")),
                };
                out.insert(
                    "px".to_string(),
                    Value::from(integer(
                        px,
                        &format!("set_edit_selection px (1..{high})"),
                        low,
                        high,
                    )?),
                );
            }
            if let Some(on) = bool_field(payload, "on")? {
                out.insert("on".to_string(), Value::Bool(on));
            }
            for key in ["scale", "scale_x", "scale_y"] {
                if let Some(value) = payload.get(key) {
                    out.insert(
                        key.to_string(),
                        Value::from(number(
                            value,
                            &format!("set_edit_selection {key} (%)"),
                            Some(1.0),
                            Some(1000.0),
                        )?),
                    );
                }
            }
            if let Some(rotate) = payload.get("rotate") {
                out.insert(
                    "rotate".to_string(),
                    Value::from(number(
                        rotate,
                        "set_edit_selection rotate (degrees)",
                        Some(-360.0),
                        Some(360.0),
                    )?),
                );
            }
            for key in ["dx", "dy"] {
                if let Some(value) = integer_field(payload, key, -65_536, 65_536)? {
                    out.insert(key.to_string(), Value::from(value));
                }
            }
            if let Some(name) = payload.get("name") {
                out.insert(
                    "name".to_string(),
                    Value::String(text(name, "set_edit_selection name", 60, true, false)?),
                );
            }
            if op == "load" && !payload.contains_key("name") {
                return fail("set_edit_selection load needs the saved selection's name");
            }
            if let Some(mode) = payload.get("mode") {
                let Some(mode) = mode.as_str() else {
                    return fail("set_edit_selection mode must be new, add, subtract or intersect");
                };
                if !SELECTION_LOAD_MODES.contains(&mode) {
                    return fail("set_edit_selection mode must be new, add, subtract or intersect");
                }
                out.insert("mode".to_string(), Value::String(mode.to_string()));
            }
            Ok(Value::Object(out))
        }
        "set_edit_tool" => {
            let Some(tool) = payload["tool"].as_str() else {
                return fail("set_edit_tool tool must be move, hand, rect, lasso, object, brush, eraser, box or wand");
            };
            if !SELECTION_TOOLS.contains(&tool) {
                return fail("set_edit_tool tool must be move, hand, rect, lasso, object, brush, eraser, box or wand");
            }
            Ok(json!({"tool": tool}))
        }
        "refine_edit_selection" => {
            if payload.get("cancel").and_then(Value::as_bool) == Some(true) {
                if payload.len() != 1 {
                    return fail("refine_edit_selection cancel takes no other field");
                }
                return Ok(json!({"cancel": true}));
            }
            let mut out = Map::new();
            for (key, (low, high)) in [
                ("radius", (0, 250)),
                ("smooth", (0, 100)),
                ("feather", (0, 250)),
                ("contrast", (0, 100)),
                ("shift", (-100, 100)),
            ] {
                if let Some(value) = payload.get(key) {
                    out.insert(
                        key.to_string(),
                        Value::from(integer(
                            value,
                            &format!("refine_edit_selection {key} ({low}..{high})"),
                            low,
                            high,
                        )?),
                    );
                }
            }
            if let Some(smart) = bool_field(payload, "smart")? {
                out.insert("smart".to_string(), Value::Bool(smart));
            }
            if let Some(output) = payload.get("output") {
                let Some(output) = output.as_str() else {
                    return fail("refine_edit_selection output must be selection or png");
                };
                if !REFINE_OUTPUTS.contains(&output) {
                    return fail("refine_edit_selection output must be selection or png");
                }
                out.insert("output".to_string(), Value::String(output.to_string()));
            }
            if let Some(apply) = bool_field(payload, "apply")? {
                out.insert("apply".to_string(), Value::Bool(apply));
            }
            if payload.contains_key("cancel") {
                return fail("refine_edit_selection cancel must be true");
            }
            Ok(Value::Object(out))
        }
        "set_edit_boxes" => {
            if payload.is_empty() {
                return fail("set_edit_boxes needs at least one field");
            }
            let mut out = Map::new();
            if let Some(boxes) = payload.get("boxes") {
                let mut clean = Vec::new();
                for (index, item) in box_list(boxes)?.iter().enumerate() {
                    clean.push(box_item(
                        item,
                        &format!("set_edit_boxes boxes[{index}]"),
                        false,
                    )?);
                }
                out.insert("boxes".to_string(), Value::Array(clean));
            }
            if let Some(prompt) = payload.get("prompt") {
                out.insert(
                    "prompt".to_string(),
                    Value::String(text(prompt, "set_edit_boxes prompt", 2000, true, false)?),
                );
            }
            if let Some(model) = payload.get("model") {
                let Some(model) = model.as_str() else {
                    return fail(
                        "set_edit_boxes model must be qwen-image-2.1, flux3-klein or flux2-klein",
                    );
                };
                if !BOX_MODELS.contains(&model) {
                    return fail(
                        "set_edit_boxes model must be qwen-image-2.1, flux3-klein or flux2-klein",
                    );
                }
                out.insert("model".to_string(), Value::String(model.to_string()));
            }
            if let Some(color_match) = bool_field(payload, "color_match")? {
                out.insert("color_match".to_string(), Value::Bool(color_match));
            }
            if let Some(limit) = payload.get("limit") {
                let Some(limit) = limit.as_str() else {
                    return fail("set_edit_boxes limit must be off or selection");
                };
                if !BOX_LIMITS.contains(&limit) {
                    return fail("set_edit_boxes limit must be off or selection");
                }
                out.insert("limit".to_string(), Value::String(limit.to_string()));
            }
            if let Some(variants) = integer_field(payload, "variants", 1, 4)? {
                out.insert("variants".to_string(), Value::from(variants));
            }
            if let Some(seed) = integer_field(payload, "seed", 0, 2_i64.pow(31) - 1)? {
                out.insert("seed".to_string(), Value::from(seed));
            }
            Ok(Value::Object(out))
        }
        "find_edit_boxes" => {
            let query = text(&payload["query"], "find_edit_boxes query", 120, true, false)?;
            if query.trim().is_empty() {
                return fail("find_edit_boxes query must say what to find");
            }
            Ok(json!({"query": query}))
        }
        "run_edit_boxes" => {
            let mut out = Map::new();
            if let Some(variants) = integer_field(payload, "variants", 1, 4)? {
                out.insert("variants".to_string(), Value::from(variants));
            }
            if let Some(seed) = integer_field(payload, "seed", 0, 2_i64.pow(31) - 1)? {
                out.insert("seed".to_string(), Value::from(seed));
            }
            Ok(Value::Object(out))
        }
        "export_edit" => {
            let mut out = Map::new();
            if let Some(format) = payload.get("format") {
                let Some(format) = format.as_str() else {
                    return fail("export_edit format is invalid");
                };
                if !EXPORT_EDIT_FORMATS.contains(&format) {
                    return fail("export_edit format is invalid");
                }
                out.insert("format".to_string(), Value::String(format.to_string()));
            }
            if let Some(quality) = integer_field(payload, "quality", 1, 100)? {
                out.insert("quality".to_string(), Value::from(quality));
            }
            if let Some(size) = payload.get("size") {
                let size = keys(size, "export_edit size", &["mode"], &["value"])?;
                let Some(mode) = size["mode"].as_str() else {
                    return fail("export_edit size is invalid");
                };
                match mode {
                    "original" if !size.contains_key("value") => {
                        out.insert("size".to_string(), json!({"mode": "original"}));
                    }
                    "long_edge" => {
                        out.insert(
                            "size".to_string(),
                            json!({
                                "mode": "long_edge",
                                "value": integer(
                                    size.get("value").unwrap_or(&Value::Null),
                                    "export_edit size value",
                                    16,
                                    16_384
                                )?
                            }),
                        );
                    }
                    "percent" => {
                        out.insert(
                            "size".to_string(),
                            json!({
                                "mode": "percent",
                                "value": integer(
                                    size.get("value").unwrap_or(&Value::Null),
                                    "export_edit size value",
                                    1,
                                    400
                                )?
                            }),
                        );
                    }
                    _ => return fail("export_edit size is invalid"),
                }
            }
            if let Some(metadata) = bool_field(payload, "metadata")? {
                out.insert("metadata".to_string(), Value::Bool(metadata));
            }
            Ok(Value::Object(out))
        }
        "run_command" => Ok(json!({
            "id": command_id(&payload["id"], "run_command id")?
        })),
        "add_reference" => {
            let mut out = Map::new();
            out.insert(
                "job_id".to_string(),
                Value::String(pattern(
                    &payload["job_id"],
                    "add_reference job_id",
                    re_job(),
                )?),
            );
            if let Some(role) = payload.get("role") {
                out.insert(
                    "role".to_string(),
                    Value::String(pattern(role, "add_reference role", re_ref_slot())?),
                );
            }
            if let Some(value) = payload.get("slot") {
                out.insert(
                    "slot".to_string(),
                    Value::String(pattern(value, "add_reference slot", re_ref_slot())?),
                );
            }
            if let Some(surface) = payload.get("surface") {
                let Some(surface) = surface.as_str() else {
                    return fail("add_reference surface is invalid");
                };
                if !matches!(surface, "create" | "box") {
                    return fail("add_reference surface is invalid");
                }
                out.insert("surface".to_string(), Value::String(surface.to_string()));
            }
            Ok(Value::Object(out))
        }
        "remove_reference" => {
            let mut out = Map::new();
            out.insert(
                "index".to_string(),
                Value::from(integer(&payload["index"], "remove_reference index", 1, 64)?),
            );
            if let Some(slot) = payload.get("slot") {
                out.insert(
                    "slot".to_string(),
                    Value::String(pattern(slot, "remove_reference slot", re_ref_slot())?),
                );
            }
            if let Some(surface) = payload.get("surface") {
                let Some(surface) = surface.as_str() else {
                    return fail("remove_reference surface is invalid");
                };
                if !matches!(surface, "create" | "box") {
                    return fail("remove_reference surface is invalid");
                }
                out.insert("surface".to_string(), Value::String(surface.to_string()));
            }
            Ok(Value::Object(out))
        }
        "set_model" => {
            let mut out = Map::new();
            out.insert(
                "family".to_string(),
                Value::String(pattern(
                    &payload["family"],
                    "set_model family",
                    re_set_model_id(),
                )?),
            );
            if let Some(variant) = payload.get("variant") {
                out.insert(
                    "variant".to_string(),
                    Value::String(pattern(variant, "set_model variant", re_set_model_id())?),
                );
            }
            if let Some(file) = payload.get("file") {
                let file = pattern(file, "set_model file", re_set_model_file())?;
                if file.split('/').any(|part| part == "..") {
                    return fail("set_model file is invalid");
                }
                out.insert("file".to_string(), Value::String(file));
            }
            if let Some(surface) = payload.get("surface") {
                let Some(surface) = surface.as_str() else {
                    return fail("set_model surface is invalid");
                };
                if !matches!(surface, "create" | "edit") {
                    return fail("set_model surface is invalid");
                }
                out.insert("surface".to_string(), Value::String(surface.to_string()));
            }
            Ok(Value::Object(out))
        }
        _ => {
            if payload.is_empty() {
                Ok(json!({}))
            } else {
                fail(&format!("{action} does not accept a payload"))
            }
        }
    }
}

fn validate_view(data_url: &Value, width: &Value, height: &Value) -> Result<Value, BridgeError> {
    let Some(data_url) = data_url.as_str() else {
        return fail("view data_url is invalid");
    };
    if data_url.chars().count() > VIEW_MAX_CHARS || !data_url.starts_with(VIEW_PREFIX) {
        return fail("view data_url is invalid");
    }
    let body = &data_url[VIEW_PREFIX.len()..];
    let without_padding = body.trim_end_matches('=');
    let padding = body.len() - without_padding.len();
    if without_padding.is_empty()
        || padding > 2
        || without_padding.contains('=')
        || !body
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'='))
    {
        return fail("view data_url is invalid");
    }
    Ok(json!({
        "data_url": data_url,
        "width": integer(width, "view width", 1, VIEW_EDGE)?,
        "height": integer(height, "view height", 1, VIEW_EDGE)?
    }))
}

fn validate_ack(ack: &Value) -> Result<Value, BridgeError> {
    let ack = exact_keys(
        ack,
        "ack",
        &[
            "ok",
            "reason_code",
            "message",
            "applied",
            "revision",
            "context_key",
        ],
    )?;
    boolean(&ack["ok"], "ack.ok")?;
    if !ack["reason_code"].is_null() {
        pattern(&ack["reason_code"], "ack.reason_code", re_reason_code())?;
    }
    optional_text(&ack["message"], "ack.message", 240)?;
    if !ack["applied"].is_null() {
        if !ack["applied"].is_object() {
            return fail("ack applied state is invalid");
        }
        let canonical = crate::image_state::canonical(&ack["applied"]);
        if canonical.len() > 4096 {
            return fail("ack applied state is invalid");
        }
        if re_absolute_path().is_match(&canonical) {
            return fail("ack applied state must not contain a filesystem path");
        }
    }
    integer(&ack["revision"], "ack.revision", 0, MAX_SEED)?;
    text(&ack["context_key"], "ack.context_key", 160, true, true)?;
    Ok(Value::Object(ack.clone()))
}

// --- store -----------------------------------------------------------------

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

fn canonical(value: &Value) -> String {
    crate::image_state::canonical(value)
}

fn read_json(path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<Value>(&text)
        .ok()
        .filter(Value::is_object)
}

fn write_json(path: &Path, value: &Value) -> Result<(), BridgeError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|_| BridgeError::unavailable())?;
    }
    let bytes = canonical(value).into_bytes();
    cineo_store::atomic_write(path, &bytes, 0o600).map_err(|_| BridgeError::unavailable())
}

fn semantic_state(value: &Value) -> String {
    let mut value = value.clone();
    if let Some(job) = value.get_mut("job").and_then(Value::as_object_mut) {
        job.insert("elapsed_seconds".to_string(), Value::from(0));
    }
    canonical(&value)
}

fn window_id(value: &str) -> Result<String, BridgeError> {
    pattern(&Value::String(value.to_string()), "window_id", re_window())
}

fn action_id(value: &str) -> Result<String, BridgeError> {
    pattern(&Value::String(value.to_string()), "action_id", re_action())
}

pub struct ImageBridgeStore {
    root: PathBuf,
}

impl ImageBridgeStore {
    pub fn new(home: &Path) -> Result<Self, BridgeError> {
        let parent = home.join("plugins");
        let legacy = parent.join(cineo_store::LEGACY_ID).join("image-bridge");
        let current = parent.join(cineo_store::PLUGIN_ID).join("image-bridge");
        let root = match (legacy.exists(), current.exists()) {
            (true, true) => return Err(BridgeError::unavailable()),
            (true, false) => legacy,
            (false, true) => current,
            (false, false) => crate::music_cache::id_root_at(&parent).join("image-bridge"),
        };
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

    fn view_path(&self, window_id: &str, action_id: &str) -> PathBuf {
        self.action_dir(window_id)
            .join("views")
            .join(format!("{action_id}.json"))
    }

    pub fn write_snapshot(&self, window: &str, state: &Value) -> Result<Value, BridgeError> {
        let window = window_id(window)?;
        let state = validate_state(state)?;
        let path = self.state_path(&window);
        let previous = read_json(&path);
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
        write_json(&path, &record)?;
        Ok(record)
    }

    pub fn pending_actions(&self, window: &str, since: f64) -> Result<Vec<Value>, BridgeError> {
        let window = window_id(window)?;
        let pending = self.action_dir(&window).join("pending");
        let Ok(entries) = std::fs::read_dir(&pending) else {
            return Ok(Vec::new());
        };
        let moment = now();
        let mut rows = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(record) = read_json(&path) else {
                continue;
            };
            let Some(found_window) = record.get("window_id").and_then(Value::as_str) else {
                continue;
            };
            let Some(found_action) = record.get("action_id").and_then(Value::as_str) else {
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
            if record.get("schema").and_then(Value::as_str) != Some(ACTION_SCHEMA)
                || action_id(found_action).is_err()
                || validate_action_payload(
                    record.get("action").and_then(Value::as_str).unwrap_or(""),
                    record.get("payload").unwrap_or(&Value::Null),
                )
                .is_err()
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
        let ack = validate_ack(ack)?;
        let mut record = Map::new();
        record.insert("schema".to_string(), Value::String(ACK_SCHEMA.to_string()));
        record.insert("action_id".to_string(), Value::String(action.clone()));
        record.insert("window_id".to_string(), Value::String(window.clone()));
        if let Some(fields) = ack.as_object() {
            for (key, value) in fields {
                record.insert(key.clone(), value.clone());
            }
        }
        let record = Value::Object(record);
        write_json(&self.ack_path(&window, &action), &record)?;
        let _ = std::fs::remove_file(self.pending_path(&window, &action));
        Ok(record)
    }

    pub fn put_view(
        &self,
        window: &str,
        action: &str,
        data_url: &Value,
        width: &Value,
        height: &Value,
    ) -> Result<Value, BridgeError> {
        let window = window_id(window)?;
        let action = action_id(action)?;
        let Some(record) = read_json(&self.pending_path(&window, &action)) else {
            return fail("no pending view_edit action");
        };
        if record.get("action").and_then(Value::as_str) != Some("view_edit") {
            return fail("no pending view_edit action");
        }
        let view = validate_view(data_url, width, height)?;
        let mut record = Map::new();
        record.insert("schema".to_string(), Value::String(VIEW_SCHEMA.to_string()));
        record.insert("action_id".to_string(), Value::String(action.clone()));
        record.insert("window_id".to_string(), Value::String(window.clone()));
        if let Some(fields) = view.as_object() {
            for (key, value) in fields {
                record.insert(key.clone(), value.clone());
            }
        }
        let record = Value::Object(record);
        write_json(&self.view_path(&window, &action), &record)?;
        Ok(record)
    }
}

// --- routes ----------------------------------------------------------------

const INVALID_MESSAGE: &str = "Image bridge request is invalid.";
const UNAVAILABLE_MESSAGE: &str = "Image bridge is unavailable.";

fn refusal(validation: bool) -> Response {
    let (code, message) = if validation {
        ("invalid_image_bridge_request", INVALID_MESSAGE)
    } else {
        ("image_bridge_unavailable", UNAVAILABLE_MESSAGE)
    };
    Json(json!({"ok": false, "reason_code": code, "message": message})).into_response()
}

fn invalid_request() -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({
            "ok": false,
            "reason_code": "invalid_image_bridge_request",
            "message": INVALID_MESSAGE
        })),
    )
        .into_response()
}

fn parse_body(body: &Bytes) -> Option<Value> {
    serde_json::from_slice::<Value>(body)
        .ok()
        .filter(Value::is_object)
}

fn request_window(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|value| re_window().is_match(value))
}

fn request_action(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|value| re_action().is_match(value))
}

fn store_error(error: &BridgeError) -> Response {
    refusal(!error.unavailable)
}

pub async fn state(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let Some(body) = parse_body(&body) else {
        return invalid_request();
    };
    let keys = ["window_id", "state"];
    if body.as_object().is_none_or(|object| {
        object.len() != keys.len() || keys.iter().any(|key| !object.contains_key(*key))
    }) {
        return invalid_request();
    }
    if !request_window(&body["window_id"]) || !body["state"].is_object() {
        return invalid_request();
    }
    let Some(window) = body["window_id"].as_str() else {
        return invalid_request();
    };
    let store = match ImageBridgeStore::new(&state.layout.home) {
        Ok(store) => store,
        Err(error) => return store_error(&error),
    };
    match store.write_snapshot(window, &body["state"]) {
        Ok(record) => Json(json!({
            "ok": true,
            "schema": STATE_SCHEMA,
            "window_id": record["window_id"],
            "revision": record["revision"],
            "observed_at": record["observed_at"]
        }))
        .into_response(),
        Err(error) => store_error(&error),
    }
}

pub async fn actions(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let Some(body) = parse_body(&body) else {
        return invalid_request();
    };
    if body.as_object().is_none_or(|object| {
        object
            .keys()
            .any(|key| !matches!(key.as_str(), "window_id" | "since"))
    }) || !body.get("window_id").is_some_and(request_window)
    {
        return invalid_request();
    }
    let Some(window) = body.get("window_id").and_then(Value::as_str) else {
        return invalid_request();
    };
    let since = match body.get("since") {
        None => 0.0,
        Some(value) => {
            let Some(since) = value.as_f64() else {
                return invalid_request();
            };
            if !since.is_finite() || since < 0.0 {
                return invalid_request();
            }
            since
        }
    };
    let store = match ImageBridgeStore::new(&state.layout.home) {
        Ok(store) => store,
        Err(error) => return store_error(&error),
    };
    match store.pending_actions(window, since) {
        Ok(actions) => Json(json!({"ok": true, "actions": actions})).into_response(),
        Err(error) => store_error(&error),
    }
}

pub async fn ack(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let Some(body) = parse_body(&body) else {
        return invalid_request();
    };
    let keys = ["window_id", "action_id", "ack"];
    if body.as_object().is_none_or(|object| {
        object.len() != keys.len() || keys.iter().any(|key| !object.contains_key(*key))
    }) {
        return invalid_request();
    }
    if !request_window(&body["window_id"])
        || !request_action(&body["action_id"])
        || !body["ack"].is_object()
    {
        return invalid_request();
    }
    let (Some(window), Some(action)) = (body["window_id"].as_str(), body["action_id"].as_str())
    else {
        return invalid_request();
    };
    let store = match ImageBridgeStore::new(&state.layout.home) {
        Ok(store) => store,
        Err(error) => return store_error(&error),
    };
    match store.ack_action(window, action, &body["ack"]) {
        Ok(record) => Json(json!({
            "ok": true,
            "schema": ACK_SCHEMA,
            "action_id": record["action_id"],
            "window_id": record["window_id"]
        }))
        .into_response(),
        Err(error) => store_error(&error),
    }
}

pub async fn view(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let Some(body) = parse_body(&body) else {
        return invalid_request();
    };
    let keys = ["window_id", "action_id", "data_url", "width", "height"];
    if body.as_object().is_none_or(|object| {
        object.len() != keys.len() || keys.iter().any(|key| !object.contains_key(*key))
    }) {
        return invalid_request();
    }
    if !request_window(&body["window_id"])
        || !request_action(&body["action_id"])
        || !body["data_url"]
            .as_str()
            .is_some_and(|value| value.chars().count() <= VIEW_MAX_CHARS)
        || !body["width"].is_i64()
        || !body["height"].is_i64()
    {
        return invalid_request();
    }
    let (Some(window), Some(action)) = (body["window_id"].as_str(), body["action_id"].as_str())
    else {
        return invalid_request();
    };
    let store = match ImageBridgeStore::new(&state.layout.home) {
        Ok(store) => store,
        Err(error) => return store_error(&error),
    };
    match store.put_view(
        window,
        action,
        &body["data_url"],
        &body["width"],
        &body["height"],
    ) {
        Ok(_) => Json(json!({"ok": true})).into_response(),
        Err(error) => store_error(&error),
    }
}
