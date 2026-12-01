use base64::Engine as _;
use serde::Serialize;
use serde_json::{json, Map, Value};

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct PlanError {
    pub code: String,
    pub message: String,
}

impl PlanError {
    fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
        }
    }
}

const SHOT_PLAN_SCHEMA: &str = "studio.shot-plan/1";
const PREVIZ_SCHEMA: &str = "studio.previz/1";
const DETAIL_KEYS: [&str; 8] = [
    "size",
    "type",
    "angle",
    "move",
    "equipment",
    "lens",
    "dur",
    "notes",
];
const SIZES: [&str; 10] = [
    "ECU", "CU", "MCU", "MCS", "MS", "MWS", "FS", "WS", "EWS", "INSERT",
];
const TYPES: [&str; 7] = [
    "single", "two_shot", "ots", "pov", "insert", "cutaway", "group",
];
const ANGLES: [&str; 6] = ["eye", "high", "low", "overhead", "dutch", "ground"];
const MOVES: [&str; 11] = [
    "static",
    "pan",
    "tilt",
    "dolly_in",
    "dolly_out",
    "truck",
    "pedestal",
    "crane",
    "arc",
    "zoom",
    "handheld",
];
const EQUIPMENT: [&str; 8] = [
    "tripod",
    "dolly",
    "slider",
    "crane",
    "steadicam",
    "gimbal",
    "drone",
    "handheld_rig",
];
const ROLES: [&str; 4] = ["storyboard", "keyframe", "reference", "previz"];
const MAX_PICTURES: usize = 60;
const MAX_SHOT_ELEMENTS: usize = 40;
const MAX_SHOTS: usize = 5000;

fn hex8() -> String {
    format!("{:08x}", rand::random::<u32>())
}

fn valid_shot(value: &str) -> bool {
    value.len() == 11
        && value.starts_with("sh-")
        && value[3..].bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn valid_scene(value: &str) -> bool {
    value.len() == 10
        && value.starts_with("s-")
        && value[2..].bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn valid_item(value: &str) -> bool {
    if value.len() == 39 && value.starts_with("imgjob_") {
        return value[7..].bytes().all(|byte| byte.is_ascii_hexdigit());
    }
    if let Some(hash) = value.strip_prefix("file:") {
        return hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit());
    }
    if let Some(hash) = value.strip_prefix("folder:") {
        return hash.len() == 32 && hash.bytes().all(|byte| byte.is_ascii_hexdigit());
    }
    if let Some((prefix, hash)) = value.split_once('_') {
        return !prefix.is_empty()
            && prefix.len() <= 30
            && hash.len() == 32
            && hash.bytes().all(|byte| byte.is_ascii_hexdigit());
    }
    false
}

fn code_list(key: &str) -> Option<&'static [&'static str]> {
    match key {
        "size" => Some(&SIZES),
        "type" => Some(&TYPES),
        "angle" => Some(&ANGLES),
        "move" => Some(&MOVES),
        "equipment" => Some(&EQUIPMENT),
        _ => None,
    }
}

fn detail(key: &str, value: &Value) -> Result<Value, PlanError> {
    if let Some(codes) = code_list(key) {
        let code = value.as_str().unwrap_or("");
        if !codes.contains(&code) {
            return Err(PlanError::new(
                &format!("{key}_unknown"),
                &format!("{key} is one of {}.", codes.join(", ")),
            ));
        }
        return Ok(Value::String(code.to_string()));
    }
    match key {
        "lens" => {
            let lens = value
                .as_f64()
                .filter(|value| (8.0..=1200.0).contains(value));
            match lens {
                Some(lens) if lens.fract() == 0.0 => Ok(Value::from(lens as i64)),
                Some(lens) => Ok(Value::from((lens * 10.0).round() / 10.0)),
                None => Err(PlanError::new(
                    "lens_out_of_range",
                    "A lens is 8 to 1200 mm.",
                )),
            }
        }
        "dur" => {
            let dur = value
                .as_f64()
                .filter(|value| *value > 0.0 && *value <= 3600.0);
            match dur {
                Some(dur) if dur.fract() == 0.0 => Ok(Value::from(dur as i64)),
                Some(dur) => Ok(Value::from((dur * 1000.0).round() / 1000.0)),
                None => Err(PlanError::new(
                    "dur_out_of_range",
                    "A duration is more than 0 and at most 3600 s.",
                )),
            }
        }
        "notes" => match value.as_str() {
            Some(notes) if notes.chars().count() <= 2000 => Ok(Value::String(notes.to_string())),
            _ => Err(PlanError::new(
                "notes_invalid",
                "Notes are text of at most 2000 characters.",
            )),
        },
        _ => Err(PlanError::new(
            "detail_unknown",
            "That is not a shot detail.",
        )),
    }
}

fn pictures(value: &Value) -> Result<Value, PlanError> {
    let Some(rows) = value.as_array() else {
        return Err(PlanError::new("pictures_invalid", "Pictures are a list."));
    };
    if rows.len() > MAX_PICTURES {
        return Err(PlanError::new(
            "pictures_invalid",
            "A shot holds at most 60 pictures.",
        ));
    }
    let mut out = Vec::new();
    let mut seen = Vec::new();
    for row in rows {
        let Some(object) = row.as_object() else {
            return Err(PlanError::new(
                "picture_invalid",
                "A picture is {item, role?} with a Media item id.",
            ));
        };
        if object.keys().any(|key| key != "item" && key != "role") {
            return Err(PlanError::new(
                "picture_invalid",
                "A picture is {item, role?} with a Media item id.",
            ));
        }
        let Some(item) = object.get("item").and_then(Value::as_str) else {
            return Err(PlanError::new(
                "picture_invalid",
                "A picture is {item, role?} with a Media item id.",
            ));
        };
        if !valid_item(item) {
            return Err(PlanError::new(
                "picture_invalid",
                "A picture is {item, role?} with a Media item id.",
            ));
        }
        let role = object.get("role").and_then(Value::as_str);
        if role.is_some_and(|role| !ROLES.contains(&role)) {
            return Err(PlanError::new(
                "role_unknown",
                "A role is storyboard, keyframe, reference or previz.",
            ));
        }
        if seen.contains(&item.to_string()) {
            continue;
        }
        seen.push(item.to_string());
        out.push(json!({"item": item, "role": role}));
    }
    Ok(Value::Array(out))
}

fn elements(value: &Value) -> Result<Value, PlanError> {
    let Some(rows) = value.as_array() else {
        return Err(PlanError::new("elements_invalid", "Elements are a list."));
    };
    if rows.len() > MAX_SHOT_ELEMENTS {
        return Err(PlanError::new(
            "elements_invalid",
            "A shot names at most 40 elements.",
        ));
    }
    Ok(Value::Array(
        rows.iter().filter(|row| row.is_object()).cloned().collect(),
    ))
}

fn camera(value: &Value) -> Result<Value, PlanError> {
    if value.is_null() {
        return Ok(Value::Null);
    }
    let Some(object) = value.as_object() else {
        return Err(PlanError::new("camera_invalid", "A camera is an object."));
    };
    let lens = object
        .get("lens_mm")
        .and_then(Value::as_f64)
        .unwrap_or(35.0);
    let mut out = object.clone();
    out.entry("lens_mm".to_string())
        .or_insert(Value::from(lens));
    out.entry("sensor_w_mm".to_string())
        .or_insert(Value::from(36));
    out.entry("aspect".to_string())
        .or_insert(Value::String("16:9".to_string()));
    out.entry("roll_deg".to_string()).or_insert(Value::from(0));
    if !out.get("start").is_some_and(Value::is_object) {
        return Err(PlanError::new(
            "camera_invalid",
            "camera.start is {pos, at}.",
        ));
    }
    Ok(Value::Object(out))
}

fn picture_ops(value: &Value) -> Result<Value, PlanError> {
    let Some(rows) = value
        .as_array()
        .filter(|rows| !rows.is_empty() && rows.len() <= MAX_PICTURES)
    else {
        return Err(PlanError::new("op_invalid", "pictures_ops is invalid."));
    };
    let mut out = Vec::new();
    for row in rows {
        let Some(object) = row.as_object() else {
            return Err(PlanError::new("op_invalid", "A picture op is invalid."));
        };
        let Some(op) = object.get("op").and_then(Value::as_str) else {
            return Err(PlanError::new("op_invalid", "A picture op is invalid."));
        };
        if !["add", "remove", "role", "move"].contains(&op) {
            return Err(PlanError::new("op_invalid", "A picture op is invalid."));
        }
        let Some(item) = object.get("item").and_then(Value::as_str) else {
            return Err(PlanError::new("op_invalid", "A picture op is invalid."));
        };
        if !valid_item(item) {
            return Err(PlanError::new(
                "picture_invalid",
                "A picture op names a Media item id.",
            ));
        }
        let role = object.get("role").and_then(Value::as_str);
        if role.is_some_and(|role| !ROLES.contains(&role)) {
            return Err(PlanError::new("role_unknown", "A role is unknown."));
        }
        out.push(json!({"op": op, "item": item, "role": role, "at": object.get("at").cloned().unwrap_or(Value::Null)}));
    }
    Ok(Value::Array(out))
}

fn element_ops(value: &Value) -> Result<Value, PlanError> {
    let Some(rows) = value
        .as_array()
        .filter(|rows| !rows.is_empty() && rows.len() <= MAX_SHOT_ELEMENTS)
    else {
        return Err(PlanError::new("op_invalid", "elements_ops is invalid."));
    };
    let mut out = Vec::new();
    for row in rows {
        let Some(object) = row.as_object() else {
            return Err(PlanError::new("op_invalid", "An element op is invalid."));
        };
        let Some(op) = object.get("op").and_then(Value::as_str) else {
            return Err(PlanError::new("op_invalid", "An element op is invalid."));
        };
        if !["add", "remove", "version"].contains(&op) {
            return Err(PlanError::new("op_invalid", "An element op is invalid."));
        }
        out.push(Value::Object(object.clone()));
    }
    Ok(Value::Array(out))
}

fn run_picture_ops(current: &[Value], ops: &[Value]) -> Vec<Value> {
    let mut rows: Vec<Value> = current.to_vec();
    for op in ops {
        let item = op.get("item").and_then(Value::as_str).unwrap_or("");
        let at = rows
            .iter()
            .position(|row| row.get("item").and_then(Value::as_str) == Some(item));
        match op.get("op").and_then(Value::as_str).unwrap_or("") {
            "add" if at.is_none() => {
                let role = op.get("role").cloned().unwrap_or(Value::Null);
                rows.push(json!({"item": item, "role": role}));
            }
            "remove" => {
                if let Some(at) = at {
                    rows.remove(at);
                }
            }
            "role" => {
                if let Some(at) = at {
                    rows[at]["role"] = op.get("role").cloned().unwrap_or(Value::Null);
                }
            }
            "move" => {
                if let Some(at) = at {
                    let row = rows.remove(at);
                    let target = op
                        .get("at")
                        .and_then(Value::as_u64)
                        .map(|value| value as usize)
                        .unwrap_or(rows.len())
                        .min(rows.len());
                    rows.insert(target, row);
                }
            }
            _ => {}
        }
    }
    rows
}

fn run_element_ops(current: &[Value], ops: &[Value]) -> Vec<Value> {
    let mut rows = current.to_vec();
    for op in ops {
        let handle = op
            .get("id")
            .or_else(|| op.get("key"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let at = rows.iter().position(|row| {
            row.get("id").and_then(Value::as_str) == Some(handle)
                || row.get("key").and_then(Value::as_str) == Some(handle)
        });
        match op.get("op").and_then(Value::as_str).unwrap_or("") {
            "add" if at.is_none() => rows.push(op.clone()),
            "remove" => {
                if let Some(at) = at {
                    rows.remove(at);
                }
            }
            "version" => {
                if let Some(at) = at {
                    rows[at]["version"] = op.get("version").cloned().unwrap_or(Value::Null);
                }
            }
            _ => {}
        }
    }
    rows
}

pub fn empty_shot_plan() -> Value {
    json!({"schema": SHOT_PLAN_SCHEMA, "revision": 0, "shots": {}, "board_order": {}})
}

pub fn apply_shot_plan(
    doc: &mut Value,
    changes: &[Value],
    board: Option<&Value>,
    by: &str,
    at: &str,
) -> Result<Vec<String>, PlanError> {
    let mut staged: Vec<(String, Map<String, Value>)> = Vec::new();
    for change in changes {
        let shot = change.get("shot").and_then(Value::as_str).unwrap_or("");
        if !valid_shot(shot) {
            return Err(PlanError::new("shot_invalid", "A shot id is sh-<8 hex>."));
        }
        let mut patch = Map::new();
        if let Some(details) = change.get("details") {
            let Some(details) = details.as_object() else {
                return Err(PlanError::new("details_invalid", "details is an object."));
            };
            let mut out = Map::new();
            for (key, value) in details {
                if !DETAIL_KEYS.contains(&key.as_str()) {
                    return Err(PlanError::new(
                        "detail_unknown",
                        &format!("{key} is not a shot detail."),
                    ));
                }
                out.insert(
                    key.clone(),
                    if value.is_null() {
                        Value::Null
                    } else {
                        detail(key, value)?
                    },
                );
            }
            patch.insert("details".to_string(), Value::Object(out));
        }
        if let Some(value) = change.get("pictures") {
            patch.insert("pictures".to_string(), pictures(value)?);
        }
        if let Some(value) = change.get("elements") {
            patch.insert("elements".to_string(), elements(value)?);
        }
        if let Some(value) = change.get("pictures_ops") {
            patch.insert("pictures_ops".to_string(), picture_ops(value)?);
        }
        if let Some(value) = change.get("elements_ops") {
            patch.insert("elements_ops".to_string(), element_ops(value)?);
        }
        if let Some(value) = change.get("camera") {
            patch.insert("camera".to_string(), camera(value)?);
        }
        staged.push((shot.to_string(), patch));
    }
    let order = if let Some(board) = board {
        let scene = board.get("scene").and_then(Value::as_str).unwrap_or("");
        let ids = board.get("order").and_then(Value::as_array);
        if !valid_scene(scene) || ids.is_none() {
            return Err(PlanError::new(
                "board_invalid",
                "board is {scene: s-<8 hex>, order: [distinct shot ids]}.",
            ));
        }
        let ids = ids.expect("checked");
        if ids.len() > 500 {
            return Err(PlanError::new("board_invalid", "board order is too long."));
        }
        let mut seen = Vec::new();
        let mut out = Vec::new();
        for id in ids.iter().filter_map(Value::as_str) {
            if !valid_shot(id) || seen.contains(&id.to_string()) {
                return Err(PlanError::new("board_invalid", "board order is invalid."));
            }
            seen.push(id.to_string());
            out.push(Value::String(id.to_string()));
        }
        Some((scene.to_string(), Value::Array(out)))
    } else {
        None
    };
    let shots = doc
        .get_mut("shots")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| PlanError::new("planning_unavailable", "The shot plan is invalid"))?;
    if shots.len() + staged.len() > MAX_SHOTS {
        return Err(PlanError::new(
            "too_many_shots",
            "A project holds at most 5000 shot records.",
        ));
    }
    let mut touched = Vec::new();
    for (shot, patch) in staged {
        let record = shots.entry(shot.clone()).or_insert_with(
            || json!({"details": {}, "camera": null, "pictures": [], "elements": [], "joined": []}),
        );
        if let Some(details) = patch.get("details").and_then(Value::as_object) {
            let record_details = record
                .as_object_mut()
                .expect("record")
                .entry("details".to_string())
                .or_insert_with(|| json!({}));
            if let Some(object) = record_details.as_object_mut() {
                for (key, value) in details {
                    if value.is_null() {
                        object.remove(key);
                    } else {
                        object.insert(key.clone(), value.clone());
                    }
                }
            }
        }
        for key in ["pictures", "elements", "camera"] {
            if let Some(value) = patch.get(key) {
                record[key] = value.clone();
            }
        }
        if let Some(ops) = patch.get("pictures_ops").and_then(Value::as_array) {
            let current = record
                .get("pictures")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            record["pictures"] = Value::Array(run_picture_ops(&current, ops));
        }
        if let Some(ops) = patch.get("elements_ops").and_then(Value::as_array) {
            let current = record
                .get("elements")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            record["elements"] = Value::Array(run_element_ops(&current, ops));
        }
        let lens = record
            .get("camera")
            .and_then(|camera| camera.get("lens_mm"))
            .cloned();
        if let Some(lens) = lens {
            record["details"]["lens"] = lens;
        }
        record["by"] = Value::String(by.to_string());
        record["at"] = Value::String(at.to_string());
        touched.push(shot);
    }
    if let Some((scene, order)) = order {
        if let Some(board_order) = doc.get_mut("board_order").and_then(Value::as_object_mut) {
            board_order.insert(scene, order);
        }
    }
    Ok(touched)
}

fn camera_public(camera: &Value) -> Value {
    let mut out = camera.clone();
    if let Some(height) = camera
        .get("start")
        .and_then(|value| value.get("pos"))
        .and_then(Value::as_array)
        .and_then(|pos| pos.get(1))
        .and_then(Value::as_f64)
    {
        out["height_m"] = json!((height * 10_000.0).round() / 10_000.0);
    }
    out
}

pub fn public_shot_plan(doc: &Value) -> Value {
    let mut shots = Map::new();
    for (shot, record) in doc
        .get("shots")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        shots.insert(
            shot.clone(),
            json!({
                "details": record.get("details").cloned().unwrap_or_else(|| json!({})),
                "camera": record.get("camera").filter(|value| !value.is_null()).map(camera_public),
                "pictures": record.get("pictures").cloned().unwrap_or_else(|| json!([])),
                "elements": record.get("elements").cloned().unwrap_or_else(|| json!([])),
                "by": record.get("by").cloned().unwrap_or(Value::Null),
                "at": record.get("at").cloned().unwrap_or(Value::Null)
            }),
        );
    }
    json!({
        "schema": SHOT_PLAN_SCHEMA,
        "revision": doc.get("revision").and_then(Value::as_u64).unwrap_or(0),
        "shots": shots,
        "board_order": doc.get("board_order").cloned().unwrap_or_else(|| json!({})),
        "vocabulary": vocabulary()
    })
}

pub fn vocabulary() -> Value {
    json!({
        "size": [{"code":"ECU","name":"Extreme Close-up"},{"code":"CU","name":"Close-up"},{"code":"MCU","name":"Medium Close-up"},{"code":"MCS","name":"Medium Close Shot"},{"code":"MS","name":"Medium Shot"},{"code":"MWS","name":"Medium Wide Shot"},{"code":"FS","name":"Full Shot"},{"code":"WS","name":"Wide Shot"},{"code":"EWS","name":"Extreme Wide Shot"},{"code":"INSERT","name":"Insert"}],
        "type": [{"code":"single","name":"Single"},{"code":"two_shot","name":"Two shot"},{"code":"ots","name":"Over the shoulder"},{"code":"pov","name":"POV"},{"code":"insert","name":"Insert"},{"code":"cutaway","name":"Cutaway"},{"code":"group","name":"Group"}],
        "angle": [{"code":"eye","name":"Eye level"},{"code":"high","name":"High"},{"code":"low","name":"Low"},{"code":"overhead","name":"Overhead"},{"code":"dutch","name":"Dutch"},{"code":"ground","name":"Ground"}],
        "move": [{"code":"static","name":"Static"},{"code":"pan","name":"Pan"},{"code":"tilt","name":"Tilt"},{"code":"dolly_in","name":"Dolly in"},{"code":"dolly_out","name":"Dolly out"},{"code":"truck","name":"Truck"},{"code":"pedestal","name":"Pedestal"},{"code":"crane","name":"Crane"},{"code":"arc","name":"Arc"},{"code":"zoom","name":"Zoom"},{"code":"handheld","name":"Handheld"}],
        "equipment": [{"code":"tripod","name":"Tripod"},{"code":"dolly","name":"Dolly"},{"code":"slider","name":"Slider"},{"code":"crane","name":"Crane/Jib"},{"code":"steadicam","name":"Steadicam"},{"code":"gimbal","name":"Gimbal"},{"code":"drone","name":"Drone"},{"code":"handheld_rig","name":"Handheld rig"}],
        "lens": [18,24,35,50,85,135],
        "roles": ROLES
    })
}

pub fn empty_previz() -> Value {
    json!({"schema": PREVIZ_SCHEMA, "revision": 0, "scenes": {}, "proposals": []})
}

pub fn public_previz(doc: &Value, scene: Option<&str>) -> Value {
    let mut scenes = Map::new();
    if let Some(all) = doc.get("scenes").and_then(Value::as_object) {
        for (id, set) in all {
            if scene.is_none_or(|wanted| wanted == id) {
                scenes.insert(id.clone(), set.clone());
            }
        }
    }
    if let Some(scene) = scene {
        scenes.entry(scene.to_string()).or_insert_with(|| {
            json!({"floor": {"w": 8.0, "d": 8.0}, "boxes": [], "figures": [], "overrides": {}, "kept": {}})
        });
    }
    let proposals: Vec<Value> = doc
        .get("proposals")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|proposal| scene.is_none_or(|wanted| proposal.get("scene").and_then(Value::as_str) == Some(wanted)))
        .map(|proposal| {
            json!({
                "id": proposal.get("id"),
                "by": proposal.get("by"),
                "scene": proposal.get("scene"),
                "label": proposal.get("label"),
                "at": proposal.get("at"),
                "state": proposal.get("state"),
                "shots": proposal.get("after").and_then(|value| value.get("cameras")).and_then(Value::as_object).map(|rows| rows.keys().cloned().collect::<Vec<_>>()).unwrap_or_default()
            })
        })
        .collect();
    json!({
        "schema": PREVIZ_SCHEMA,
        "revision": doc.get("revision").and_then(Value::as_u64).unwrap_or(0),
        "scenes": scenes,
        "proposals": proposals,
        "conventions": {"units": "metres", "up": "+y", "handedness": "right", "yaw": "degrees, 0 faces +z"}
    })
}

pub fn cameras_public(plan: &Value) -> Value {
    let mut out = Map::new();
    for (shot, record) in plan
        .get("shots")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        if let Some(camera) = record.get("camera").filter(|value| !value.is_null()) {
            out.insert(shot.clone(), camera_public(camera));
        }
    }
    Value::Object(out)
}

fn scene_text(script: &Value, scene: &str) -> String {
    script
        .get("scenes")
        .and_then(|value| value.get(scene))
        .and_then(|value| value.get("text"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn heading(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .to_string()
}

fn is_shot_line(line: &str) -> bool {
    let upper = line.to_uppercase();
    [
        "WIDE",
        "CLOSE",
        "INSERT",
        "ANGLE",
        "POV",
        "MEDIUM",
        "EXTREME",
        "TWO SHOT",
        "OVER THE SHOULDER",
        "AERIAL",
        "ESTABLISHING",
        "REVERSE",
        "TRACKING",
        "ON THE",
        "ON",
    ]
    .iter()
    .any(|word| upper.starts_with(word))
}

fn is_character_cue(line: &str) -> bool {
    let text = line.trim();
    if text.is_empty()
        || text.starts_with(['=', '#', '[', ' '])
        || text.to_uppercase().starts_with("INT")
        || text.to_uppercase().starts_with("EXT")
        || text.to_uppercase().starts_with("I/E")
        || is_shot_line(text)
        || text.contains(':')
        || text.chars().any(|ch| ch.is_ascii_lowercase())
    {
        return false;
    }
    text.chars().any(|ch| ch.is_ascii_uppercase())
}

fn cue_name(line: &str) -> String {
    line.split('(').next().unwrap_or(line).trim().to_string()
}

fn script_people(script: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for scene in script
        .get("scenes")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        let text = scene.1.get("text").and_then(Value::as_str).unwrap_or("");
        for line in text.lines() {
            if is_character_cue(line) {
                let name = cue_name(line);
                if !name.is_empty() && !out.contains(&name) {
                    out.push(name);
                }
            }
        }
    }
    out
}

fn scene_people(script: &Value, scene: &str, all: &[String]) -> Vec<String> {
    let text = scene_text(script, scene);
    let mut out = Vec::new();
    for name in all {
        if text.to_lowercase().contains(&name.to_lowercase()) && !out.contains(name) {
            out.push(name.clone());
        }
    }
    out
}

fn box_row(name: &str, pos: [f64; 3], size: [f64; 3], yaw: f64) -> Value {
    json!({
        "id": format!("bx-{}", hex8()),
        "name": name,
        "pos": pos,
        "size": size,
        "yaw": yaw
    })
}

fn starting_set(heading: &str) -> (Vec<Value>, Option<Value>) {
    let upper = heading.to_uppercase();
    let interior = upper.starts_with("INT") || upper.starts_with("I/E");
    if interior && (upper.contains("CABIN") || upper.contains("FERRY") || upper.contains("BOAT")) {
        let mut boxes = vec![
            box_row("Cabin", [0.0, 1.2, 0.0], [4.4, 2.4, 3.4], 0.0),
            box_row("Cabin lamp", [-0.45, 1.5, -1.3], [0.26, 0.26, 0.26], 0.0),
            box_row("Console", [-0.7, 0.5, -1.4], [1.5, 1.0, 0.5], 0.0),
            box_row("Bench", [1.85, 0.23, 0.2], [0.45, 0.46, 1.7], 0.0),
            box_row("Table", [1.3, 0.37, -0.9], [0.7, 0.74, 0.6], 0.0),
        ];
        if upper.contains("FERRY") || upper.contains("BOAT") {
            boxes.push(box_row(
                "Ferry hull",
                [0.0, -0.65, 0.6],
                [5.6, 1.3, 13.0],
                0.0,
            ));
            boxes.push(box_row("Water", [0.0, -1.3, 0.0], [100.0, 0.1, 100.0], 0.0));
        }
        return (boxes, Some(json!({"w": 4.4, "d": 3.4})));
    }
    if upper.contains("LIGHTHOUSE") {
        return (
            vec![
                box_row("Water", [0.0, -0.8, -20.0], [100.0, 0.1, 100.0], 0.0),
                box_row("Shore", [0.0, -0.4, -6.0], [16.0, 0.8, 20.0], 0.0),
                box_row("Lighthouse", [-3.5, 7.5, -11.0], [3.2, 15.0, 3.2], 0.0),
                box_row("Rocks", [2.6, 0.35, -1.5], [2.6, 0.7, 2.2], 0.0),
                box_row("Rocks", [-2.2, 0.3, 1.6], [2.0, 0.6, 1.6], 0.0),
            ],
            None,
        );
    }
    let sea = [
        "HARBOUR", "HARBOR", "PIER", "DOCK", "PORT", "QUAY", "JETTY", "MARINA", "WHARF",
    ]
    .iter()
    .any(|word| upper.contains(word));
    if sea || (!interior && (upper.contains("FERRY") || upper.contains("BOAT"))) {
        return (
            vec![
                box_row("Water", [0.0, -1.2, -20.0], [100.0, 0.1, 100.0], 0.0),
                box_row("Pier", [0.0, -0.6, -3.0], [3.2, 1.2, 16.0], 0.0),
                box_row("Ferry", [0.0, 0.6, -14.2], [3.4, 3.6, 10.5], 90.0),
                box_row("Bollard", [1.35, 0.25, -1.2], [0.3, 0.5, 0.3], 0.0),
                box_row("Bollard", [1.35, 0.25, -10.4], [0.3, 0.5, 0.3], 0.0),
                box_row("Crate", [-1.15, 0.35, -4.5], [0.7, 0.7, 0.7], 0.0),
            ],
            None,
        );
    }
    let mut boxes = vec![box_row(
        "Back wall",
        [0.0, 1.4, -3.0],
        [8.0, 2.8, 0.15],
        0.0,
    )];
    if interior {
        boxes.push(box_row("Table", [1.6, 0.37, -1.4], [1.2, 0.74, 0.7], 0.0));
    }
    (boxes, None)
}

fn figure(name: &str, index: usize, total: usize, text: &str) -> Value {
    let span = 3.0_f64.min(1.2 * (total.saturating_sub(1)) as f64);
    let x = if total <= 1 {
        0.0
    } else {
        -span / 2.0 + span * index as f64 / (total - 1) as f64
    };
    let z = -0.3 * x.abs();
    let lower_name = name.to_lowercase();
    let action_lines: Vec<String> = text
        .lines()
        .filter(|line| line.to_lowercase().contains(&lower_name))
        .map(|line| line.to_lowercase())
        .collect();
    let action = action_lines
        .iter()
        .find(|line| {
            [
                "sits", "sitting", "coils", "coiling", "leans", "leaning", "walks", "climbs",
            ]
            .iter()
            .any(|word| line.contains(word))
        })
        .cloned()
        .unwrap_or_default();
    let pose = if action.contains("sits") || action.contains("sitting") {
        "sit"
    } else if action.contains("coils") || action.contains("coiling") {
        "coil"
    } else if action.contains("leans") || action.contains("leaning") {
        "lean"
    } else if action.contains("walks") || action.contains("climbs") {
        "walk"
    } else {
        "stand"
    };
    json!({
        "id": format!("fig-{}", hex8()),
        "name": name,
        "element": null,
        "version": null,
        "pos": [(x * 1000.0).round() / 1000.0, (z * 1000.0).round() / 1000.0],
        "yaw": 0.0,
        "pose": pose
    })
}

fn distance_for(size: &str, lens: f64) -> f64 {
    let distance = match size {
        "ECU" => 0.45,
        "CU" => 0.8,
        "MCU" => 1.15,
        "MCS" => 1.5,
        "MS" => 1.9,
        "MWS" => 2.8,
        "FS" => 3.4,
        "WS" => 5.2,
        "EWS" => 9.0,
        "INSERT" => 0.55,
        _ => 2.5,
    };
    (distance * 35.0 / lens.max(8.0)).max(0.4)
}

fn camera_for(details: &Value, figures: &[Value]) -> Value {
    let size = details.get("size").and_then(Value::as_str).unwrap_or("MS");
    let lens_value = details.get("lens").cloned().unwrap_or(Value::from(35));
    let lens = lens_value.as_f64().unwrap_or(35.0);
    let angle = details
        .get("angle")
        .and_then(Value::as_str)
        .unwrap_or("eye");
    let height = match angle {
        "low" => 1.1,
        "high" => 2.2,
        "overhead" => 3.0,
        "ground" => 0.35,
        _ => 1.6,
    };
    let (x, z) = if figures.is_empty() {
        (0.0, 0.0)
    } else {
        let x = figures
            .iter()
            .filter_map(|figure| figure.get("pos").and_then(Value::as_array))
            .filter_map(|pos| pos.first().and_then(Value::as_f64))
            .sum::<f64>()
            / figures.len() as f64;
        let z = figures
            .iter()
            .filter_map(|figure| figure.get("pos").and_then(Value::as_array))
            .filter_map(|pos| pos.get(1).and_then(Value::as_f64))
            .sum::<f64>()
            / figures.len() as f64;
        (x, z)
    };
    let distance = distance_for(size, lens);
    let aim = if matches!(size, "ECU" | "CU" | "MCU" | "INSERT") {
        1.25
    } else {
        1.0
    };
    json!({
        "lens_mm": lens_value,
        "sensor_w_mm": 36,
        "aspect": "16:9",
        "roll_deg": 0,
        "start": {
            "pos": [((x * 1000.0).round() / 1000.0), height, (((z + distance) * 1000.0).round() / 1000.0)],
            "at": [((x * 1000.0).round() / 1000.0), aim, ((z * 1000.0).round() / 1000.0)]
        }
    })
}

fn block_figure_element(elements: Option<&Value>, name: &str) -> Option<(String, Option<String>)> {
    let rows = elements?.get("elements")?.as_array()?;
    let folded = name.to_lowercase();
    let element = rows.iter().find(|element| {
        element.get("kind").and_then(Value::as_str) == Some("character")
            && (element
                .get("name")
                .and_then(Value::as_str)
                .is_some_and(|value| value.to_lowercase() == folded)
                || element
                    .get("aliases")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .any(|alias| alias == folded))
    })?;
    let id = element.get("id").and_then(Value::as_str)?.to_string();
    let version = element
        .get("versions")
        .and_then(Value::as_array)
        .and_then(|versions| versions.first())
        .and_then(|version| version.get("id"))
        .and_then(Value::as_str)
        .map(ToString::to_string);
    Some((id, version))
}

fn action_prop(text: &str, name: &str) -> Option<(&'static str, [f64; 3], &'static str)> {
    let lower_name = name.to_lowercase();
    let lines: Vec<String> = text
        .lines()
        .filter(|line| line.to_lowercase().contains(&lower_name))
        .map(|line| line.to_lowercase())
        .collect();
    for (key, size, label) in [
        ("suitcase", [0.62, 0.45, 0.26], "Suitcase"),
        ("bench", [1.4, 0.45, 0.42], "Bench"),
        ("crate", [0.6, 0.45, 0.6], "Crate"),
        ("chair", [0.46, 0.46, 0.46], "Chair"),
        ("rope", [0.55, 0.12, 0.55], "Rope"),
    ] {
        if lines.iter().any(|line| line.contains(key)) {
            return Some((key, size, label));
        }
    }
    None
}

fn add_action_props(set: &mut Value, new_figures: &[Value], text: &str) {
    for figure in new_figures {
        let Some(name) = figure.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some((_key, size, label)) = action_prop(text, name) else {
            continue;
        };
        let Some(pos) = figure.get("pos").and_then(Value::as_array) else {
            continue;
        };
        let x = pos.first().and_then(Value::as_f64).unwrap_or(0.0);
        let z = pos.get(1).and_then(Value::as_f64).unwrap_or(0.0);
        let yaw = figure.get("yaw").and_then(Value::as_f64).unwrap_or(0.0);
        let pose = figure
            .get("pose")
            .and_then(Value::as_str)
            .unwrap_or("stand");
        let near = set
            .get("boxes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .any(|box_row| {
                box_row.get("name").and_then(Value::as_str) == Some(label)
                    && box_row
                        .get("pos")
                        .and_then(Value::as_array)
                        .is_some_and(|position| {
                            let bx = position.first().and_then(Value::as_f64).unwrap_or(0.0);
                            let bz = position.get(2).and_then(Value::as_f64).unwrap_or(0.0);
                            ((bx - x).powi(2) + (bz - z).powi(2)).sqrt() < 0.6
                        })
            });
        if near {
            continue;
        }
        let seat = pose == "sit" && label != "Rope";
        let angle = yaw.to_radians();
        let (ox, oz) = if seat { (0.0, -0.08) } else { (0.45, 0.25) };
        let px = x + ox * angle.cos() + oz * angle.sin();
        let pz = z - ox * angle.sin() + oz * angle.cos();
        if let Some(boxes) = set.get_mut("boxes").and_then(Value::as_array_mut) {
            boxes.push(box_row(
                label,
                [
                    (px * 1000.0).round() / 1000.0,
                    (size[1] / 2.0 * 1000.0).round() / 1000.0,
                    (pz * 1000.0).round() / 1000.0,
                ],
                size,
                yaw,
            ));
        }
    }
}

pub fn block_scene(
    previz: &mut Value,
    plan: &mut Value,
    scene: &str,
    script: &Value,
    elements: Option<&Value>,
    by: &str,
    at: &str,
) -> Result<Vec<String>, PlanError> {
    if !valid_scene(scene) {
        return Err(PlanError::new("scene_invalid", "A scene id is s-<8 hex>."));
    }
    let scenes = script
        .get("scenes")
        .and_then(Value::as_object)
        .ok_or_else(|| PlanError::new("script_missing", "The project has no script yet."))?;
    let Some(scene_value) = scenes.get(scene) else {
        return Err(PlanError::new("scene_unknown", "No such scene."));
    };
    let text = scene_value
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("");
    let heading = heading(text);
    let people_all = script_people(script);
    let people = scene_people(script, scene, &people_all);
    let scene_set = previz
        .get("scenes")
        .and_then(Value::as_object)
        .and_then(|scenes| scenes.get(scene))
        .cloned();
    let before_set = scene_set.clone().filter(|value| !value.is_null());
    let mut set = scene_set.unwrap_or_else(|| {
        let (boxes, floor) = starting_set(&heading);
        json!({
            "floor": floor.unwrap_or_else(|| json!({"w": 8.0, "d": 8.0})),
            "boxes": boxes,
            "figures": [],
            "overrides": {},
            "kept": {}
        })
    });
    if set
        .get("boxes")
        .and_then(Value::as_array)
        .is_none_or(Vec::is_empty)
    {
        let (boxes, floor) = starting_set(&heading);
        set["boxes"] = Value::Array(boxes);
        if let Some(floor) = floor {
            set["floor"] = floor;
        }
    }
    let mut figures = set
        .get("figures")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let have: Vec<String> = figures
        .iter()
        .filter_map(|figure| figure.get("name").and_then(Value::as_str))
        .map(|value| value.to_lowercase())
        .collect();
    let new: Vec<String> = people
        .into_iter()
        .filter(|name| !have.contains(&name.to_lowercase()))
        .collect();
    let total = figures.len() + new.len();
    let mut placed = Vec::new();
    for (offset, name) in new.iter().enumerate() {
        let mut row = figure(name, figures.len() + offset, total, text);
        if let Some((element, version)) = block_figure_element(elements, name) {
            row["element"] = Value::String(element);
            row["version"] = version.map(Value::String).unwrap_or(Value::Null);
        }
        placed.push(row.clone());
        figures.push(row);
    }
    add_action_props(&mut set, &placed, text);
    set["figures"] = Value::Array(figures.clone());
    let shots = scene_value
        .get("shots")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut before_cameras = Map::new();
    for shot in shots.iter().filter_map(Value::as_str) {
        let camera = plan
            .get("shots")
            .and_then(Value::as_object)
            .and_then(|shots| shots.get(shot))
            .and_then(|record| record.get("camera"))
            .cloned()
            .unwrap_or(Value::Null);
        before_cameras.insert(shot.to_string(), camera);
    }
    let mut cameras = Vec::new();
    for shot in shots.iter().filter_map(Value::as_str) {
        let record = plan
            .get("shots")
            .and_then(Value::as_object)
            .and_then(|shots| shots.get(shot));
        if record
            .and_then(|record| record.get("camera"))
            .is_some_and(|camera| !camera.is_null())
        {
            continue;
        }
        let details = record
            .and_then(|record| record.get("details"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        let camera = camera_for(&details, &figures);
        let lens = camera.get("lens_mm").cloned().unwrap_or(Value::from(35));
        let shots_object = plan
            .get_mut("shots")
            .and_then(Value::as_object_mut)
            .ok_or_else(|| PlanError::new("planning_unavailable", "The shot plan is invalid"))?;
        let record = shots_object.entry(shot.to_string()).or_insert_with(
            || json!({"details": {}, "camera": null, "pictures": [], "elements": [], "joined": []}),
        );
        record["camera"] = camera;
        record["details"]["lens"] = lens;
        cameras.push(shot.to_string());
    }
    let after_set = set.clone();
    let scenes = previz
        .get_mut("scenes")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| PlanError::new("planning_unavailable", "The previz document is invalid"))?;
    scenes.insert(scene.to_string(), set);
    if !cameras.is_empty() {
        if let Some(revision) = plan.get("revision").and_then(Value::as_u64) {
            plan["revision"] = Value::from(revision + 1);
        }
    }
    let mut after_cameras = Map::new();
    for shot in cameras.iter() {
        let camera = plan
            .get("shots")
            .and_then(Value::as_object)
            .and_then(|shots| shots.get(shot))
            .and_then(|record| record.get("camera"))
            .cloned()
            .unwrap_or(Value::Null);
        after_cameras.insert(shot.clone(), camera);
    }
    if let Some(proposals) = previz.get_mut("proposals").and_then(Value::as_array_mut) {
        for proposal in proposals.iter_mut() {
            if proposal.get("state").and_then(Value::as_str) == Some("open")
                && proposal.get("scene").and_then(Value::as_str) == Some(scene)
            {
                proposal["state"] = Value::String("accepted".to_string());
            }
        }
        let proposal = json!({
            "id": format!("pr-{}", hex8()),
            "by": by,
            "scene": scene,
            "label": format!("blocked scene from the script · {} cameras", cameras.len()),
            "at": at,
            "state": "open",
            "before": {"set": before_set, "cameras": before_cameras},
            "after": {"set": after_set, "cameras": after_cameras}
        });
        proposals.push(proposal);
        if proposals.len() > 20 {
            let overflow = proposals.len() - 20;
            proposals.drain(0..overflow);
        }
    }
    if let Some(revision) = previz.get("revision").and_then(Value::as_u64) {
        previz["revision"] = Value::from(revision + 1);
    }
    Ok(cameras)
}

// --- Elements -----------------------------------------------------------------------------------

const ELEMENTS_SCHEMA: &str = "studio.elements/1";
const KINDS: [&str; 3] = ["character", "place", "prop"];
const MAX_ELEMENTS: usize = 500;
const MAX_VERSIONS: usize = 40;

fn new_version() -> Value {
    json!({"id": format!("v-{}", hex8()), "name": "", "pictures": []})
}

fn key_of(raw: &Value) -> Result<String, PlanError> {
    let text = raw.as_str().unwrap_or("");
    if text.chars().any(|ch| (ch as u32) < 32 || ch as u32 == 127) {
        return Err(PlanError::new(
            "key_invalid",
            "An element key is a one-line name.",
        ));
    }
    let name = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() || name.chars().count() > 60 {
        return Err(PlanError::new(
            "key_invalid",
            "An element key is a name of 1 to 60 characters.",
        ));
    }
    Ok(name.to_lowercase())
}

pub fn empty_elements() -> Value {
    json!({"schema": ELEMENTS_SCHEMA, "revision": 0, "elements": [], "tombstones": []})
}

pub fn public_elements(doc: &Value) -> Value {
    let elements: Vec<Value> = doc
        .get("elements")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|element| {
            json!({
                "id": element.get("id"),
                "key": element.get("key"),
                "aliases": element.get("aliases").cloned().unwrap_or_else(|| json!([])),
                "name": element.get("name"),
                "kind": element.get("kind"),
                "by": element.get("by"),
                "at": element.get("at"),
                "versions": element.get("versions").cloned().unwrap_or_else(|| json!([]))
            })
        })
        .collect();
    json!({
        "schema": ELEMENTS_SCHEMA,
        "revision": doc.get("revision").and_then(Value::as_u64).unwrap_or(0),
        "kinds": KINDS,
        "elements": elements
    })
}

fn migrate_elements(doc: &mut Value) -> bool {
    let mut changed = false;
    if let Some(elements) = doc.get_mut("elements").and_then(Value::as_array_mut) {
        for element in elements {
            if !element.get("id").and_then(Value::as_str).is_some_and(|id| {
                id.len() == 11
                    && id.starts_with("el-")
                    && id[3..].bytes().all(|b| b.is_ascii_hexdigit())
            }) {
                element["id"] = Value::String(format!("el-{}", hex8()));
                changed = true;
            }
            if !element.get("aliases").is_some_and(Value::is_array) {
                let key = element.get("key").cloned().unwrap_or_else(|| json!(""));
                element["aliases"] = json!([key]);
                changed = true;
            }
        }
    }
    if !doc.get("tombstones").is_some_and(Value::is_array) {
        doc["tombstones"] = json!([]);
    }
    changed
}

fn find_element<'a>(doc: &'a Value, key: &str) -> Option<&'a Value> {
    doc.get("elements")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|element| element.get("key").and_then(Value::as_str) == Some(key))
}

fn find_element_mut<'a>(doc: &'a mut Value, key: &str) -> Option<&'a mut Value> {
    doc.get_mut("elements")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .find(|element| element.get("key").and_then(Value::as_str) == Some(key))
}

fn free_element_key(doc: &Value, name: &str, kind: &str) -> String {
    let key = name.to_lowercase();
    if find_element(doc, &key).is_none() {
        return key;
    }
    let base = format!("{name} ({kind})").to_lowercase();
    let mut key = base.clone();
    let mut n = 2;
    while find_element(doc, &key).is_some() {
        key = format!("{name} ({kind} {n})").to_lowercase();
        n += 1;
    }
    key
}

pub fn script_characters(script: &Value) -> Vec<String> {
    script_people(script)
}

pub fn script_places(script: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for scene in script
        .get("scenes")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        let text = scene.1.get("text").and_then(Value::as_str).unwrap_or("");
        let heading = text.lines().next().unwrap_or("").trim();
        let upper = heading.to_uppercase();
        if !(upper.starts_with("INT") || upper.starts_with("EXT") || upper.starts_with("I/E")) {
            continue;
        }
        let rest = heading
            .split_once('.')
            .map(|(_, rest)| rest)
            .unwrap_or(heading)
            .trim();
        let place = rest
            .split(" - ")
            .next()
            .unwrap_or(rest)
            .split(" — ")
            .next()
            .unwrap_or(rest)
            .trim()
            .to_string();
        if !place.is_empty() && !out.contains(&place) {
            out.push(place);
        }
    }
    out
}

pub fn seed_elements(doc: &mut Value, characters: &[String], places: &[String]) -> usize {
    let migrated = migrate_elements(doc);
    let mut count = usize::from(migrated);
    let dead: Vec<(String, String)> = doc
        .get("tombstones")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|tombstone| {
            Some((
                tombstone.get("kind")?.as_str()?.to_string(),
                tombstone.get("name")?.as_str()?.to_lowercase(),
            ))
        })
        .collect();
    for (kind, rows) in [("character", characters), ("place", places)] {
        for name in rows {
            let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
            if name.is_empty()
                || name.chars().count() > 60
                || dead.contains(&(kind.to_string(), name.to_lowercase()))
            {
                continue;
            }
            let exists = doc
                .get("elements")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .any(|element| {
                    element.get("kind").and_then(Value::as_str) == Some(kind)
                        && (element
                            .get("name")
                            .and_then(Value::as_str)
                            .is_some_and(|value| value.to_lowercase() == name.to_lowercase())
                            || element
                                .get("aliases")
                                .and_then(Value::as_array)
                                .into_iter()
                                .flatten()
                                .filter_map(Value::as_str)
                                .any(|alias| alias == name.to_lowercase()))
                });
            if exists {
                continue;
            }
            if doc
                .get("elements")
                .and_then(Value::as_array)
                .is_some_and(|elements| elements.len() >= MAX_ELEMENTS)
            {
                continue;
            }
            let key = free_element_key(doc, &name, kind);
            if let Some(elements) = doc.get_mut("elements").and_then(Value::as_array_mut) {
                elements.push(json!({
                    "id": format!("el-{}", hex8()),
                    "key": key,
                    "aliases": [key],
                    "name": name,
                    "kind": kind,
                    "versions": [new_version()],
                    "joined": [],
                    "by": "script",
                    "at": null
                }));
                count += 1;
            }
        }
    }
    count
}

fn versions(raw: &Value, old: &[Value]) -> Result<Value, PlanError> {
    let Some(rows) = raw.as_array() else {
        return Err(PlanError::new("versions_invalid", "Versions are a list."));
    };
    if rows.is_empty() || rows.len() > MAX_VERSIONS {
        return Err(PlanError::new(
            "versions_invalid",
            "An element keeps 1 to 40 versions.",
        ));
    }
    let known: Vec<String> = old
        .iter()
        .filter_map(|version| {
            version
                .get("id")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        })
        .collect();
    let mut out = Vec::new();
    let mut seen = Vec::new();
    for row in rows {
        let Some(object) = row.as_object() else {
            return Err(PlanError::new("version_invalid", "A version is invalid."));
        };
        let id = object.get("id").and_then(Value::as_str);
        if id.is_some_and(|id| {
            id.len() != 10
                || !id.starts_with("v-")
                || !id[2..].bytes().all(|b| b.is_ascii_hexdigit())
                || !known.iter().any(|old| old == id)
        }) {
            return Err(PlanError::new(
                "version_invalid",
                "A version id is invalid.",
            ));
        }
        let name = object.get("name").and_then(Value::as_str).unwrap_or("");
        if name.chars().count() > 60 || name.chars().any(|ch| (ch as u32) < 32) {
            return Err(PlanError::new(
                "version_name_invalid",
                "A version name is invalid.",
            ));
        }
        let pictures = object.get("pictures").and_then(Value::as_array);
        if pictures.is_none_or(|pictures| {
            pictures.len() > MAX_PICTURES
                || !pictures
                    .iter()
                    .all(|picture| picture.as_str().is_some_and(valid_item))
        }) {
            return Err(PlanError::new(
                "picture_invalid",
                "Pictures are Media item ids.",
            ));
        }
        let id = id
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("v-{}", hex8()));
        if seen.contains(&id) {
            return Err(PlanError::new("version_invalid", "A version appears once."));
        }
        seen.push(id.clone());
        let mut unique = Vec::new();
        for picture in pictures.into_iter().flatten().filter_map(Value::as_str) {
            if !unique
                .iter()
                .any(|row: &Value| row.as_str() == Some(picture))
            {
                unique.push(json!(picture));
            }
        }
        out.push(json!({
            "id": id,
            "name": name.split_whitespace().collect::<Vec<_>>().join(" "),
            "pictures": unique
        }));
    }
    Ok(Value::Array(out))
}

pub fn elements_in_use(plan: &Value) -> std::collections::HashMap<String, Vec<String>> {
    let mut out: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    for record in plan
        .get("shots")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(_, value)| value)
    {
        for element in record
            .get("elements")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(id) = element.get("id").and_then(Value::as_str) else {
                continue;
            };
            let version = element
                .get("version")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            out.entry(id.to_string()).or_default().push(version);
        }
    }
    out
}

pub fn apply_elements(
    doc: &mut Value,
    changes: &[Value],
    remove: &[String],
    in_use: &std::collections::HashMap<String, Vec<String>>,
    by: &str,
    at: &str,
) -> Result<Vec<String>, PlanError> {
    migrate_elements(doc);
    let mut touched = Vec::new();
    for change in changes {
        let Some(object) = change.as_object() else {
            return Err(PlanError::new("change_invalid", "A change is invalid."));
        };
        let id = object.get("id").and_then(Value::as_str);
        let key = match id {
            Some(id) => {
                if id.len() != 11
                    || !id.starts_with("el-")
                    || !id[3..].bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err(PlanError::new(
                        "element_unknown",
                        "An element id is el-<8 hex>.",
                    ));
                }
                doc.get("elements")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .find(|element| element.get("id").and_then(Value::as_str) == Some(id))
                    .and_then(|element| element.get("key").and_then(Value::as_str))
                    .map(ToString::to_string)
                    .ok_or_else(|| PlanError::new("element_unknown", "No element with that id."))?
            }
            None => key_of(object.get("key").unwrap_or(&Value::Null))?,
        };
        let existing = find_element(doc, &key).cloned();
        let kind = object
            .get("kind")
            .and_then(Value::as_str)
            .or_else(|| {
                existing
                    .as_ref()
                    .and_then(|e| e.get("kind"))
                    .and_then(Value::as_str)
            })
            .unwrap_or("");
        if !KINDS.contains(&kind) {
            return Err(PlanError::new(
                "kind_unknown",
                "kind is character, place or prop.",
            ));
        }
        let name = object
            .get("name")
            .and_then(Value::as_str)
            .or_else(|| {
                existing
                    .as_ref()
                    .and_then(|e| e.get("name"))
                    .and_then(Value::as_str)
            })
            .or_else(|| object.get("key").and_then(Value::as_str))
            .unwrap_or("");
        if name.trim().is_empty() || name.chars().count() > 60 {
            return Err(PlanError::new(
                "name_invalid",
                "A name has 1 to 60 characters.",
            ));
        }
        if existing.is_none() {
            if doc
                .get("elements")
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0)
                >= MAX_ELEMENTS
            {
                return Err(PlanError::new("too_many_elements", "Too many elements."));
            }
            if let Some(elements) = doc.get_mut("elements").and_then(Value::as_array_mut) {
                elements.push(json!({
                    "id": format!("el-{}", hex8()),
                    "key": key,
                    "aliases": [key],
                    "name": name.split_whitespace().collect::<Vec<_>>().join(" "),
                    "kind": kind,
                    "versions": [new_version()],
                    "joined": [],
                    "by": by,
                    "at": at
                }));
            }
        }
        if let Some(element) = find_element_mut(doc, &key) {
            let existing_by = element
                .get("by")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if existing_by == "script" && element.get("kind").and_then(Value::as_str) != Some(kind)
            {
                return Err(PlanError::new(
                    "kind_fixed",
                    "A script element keeps its kind.",
                ));
            }
            let new_name = name.split_whitespace().collect::<Vec<_>>().join(" ");
            if element
                .get("name")
                .and_then(Value::as_str)
                .is_some_and(|old| old.to_lowercase() != new_name.to_lowercase())
            {
                if let Some(aliases) = element.get_mut("aliases").and_then(Value::as_array_mut) {
                    if !aliases
                        .iter()
                        .any(|alias| alias.as_str() == Some(&new_name.to_lowercase()))
                    {
                        aliases.push(Value::String(new_name.to_lowercase()));
                    }
                }
            }
            element["name"] = Value::String(new_name);
            element["kind"] = Value::String(kind.to_string());
            if let Some(raw) = object.get("versions") {
                let old = element
                    .get("versions")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let next = versions(raw, &old)?;
                if let Some(used) =
                    in_use.get(element.get("id").and_then(Value::as_str).unwrap_or(""))
                {
                    let kept: Vec<&str> = next
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|version| version.get("id").and_then(Value::as_str))
                        .collect();
                    if used.iter().any(|version| !kept.contains(&version.as_str())) {
                        return Err(PlanError::new(
                            "version_in_use",
                            "Shots still use a version being removed.",
                        ));
                    }
                }
                element["versions"] = next;
            }
            element["by"] = Value::String(if existing_by == "script" {
                "script".to_string()
            } else {
                by.to_string()
            });
            element["at"] = Value::String(at.to_string());
            touched.push(key);
        }
    }
    for raw in remove {
        let target = doc
            .get("elements")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|element| {
                element.get("id").and_then(Value::as_str) == Some(raw)
                    || element.get("key").and_then(Value::as_str) == Some(raw)
                    || element
                        .get("aliases")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .any(|alias| alias.as_str() == Some(raw))
            })
            .cloned();
        let Some(target) = target else {
            continue;
        };
        if in_use
            .get(target.get("id").and_then(Value::as_str).unwrap_or(""))
            .is_some_and(|versions| !versions.is_empty())
        {
            return Err(PlanError::new(
                "element_in_use",
                "Shots still use this element.",
            ));
        }
        let key = target
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if let Some(elements) = doc.get_mut("elements").and_then(Value::as_array_mut) {
            elements.retain(|element| element.get("key").and_then(Value::as_str) != Some(&key));
        }
        if target.get("by").and_then(Value::as_str) == Some("script") {
            if let Some(tombstones) = doc.get_mut("tombstones").and_then(Value::as_array_mut) {
                tombstones.push(json!({
                    "kind": target.get("kind"),
                    "name": target.get("name").and_then(Value::as_str).unwrap_or("").to_lowercase()
                }));
            }
        }
        touched.push(key);
    }
    Ok(touched)
}

// --- Previz set mutations and review -------------------------------------------------------------

pub fn default_previz_set() -> Value {
    json!({"floor": {"w": 8.0, "d": 8.0}, "boxes": [], "figures": [], "overrides": {}, "kept": {}})
}

fn scene_set(previz: &Value, scene: &str) -> Value {
    previz
        .get("scenes")
        .and_then(|value| value.get(scene))
        .cloned()
        .unwrap_or_else(default_previz_set)
}

fn number(value: &Value, lo: f64, hi: f64, where_: &str) -> Result<f64, PlanError> {
    let number = value
        .as_f64()
        .filter(|value| value.is_finite() && *value >= lo && *value <= hi);
    number.ok_or_else(|| {
        PlanError::new(
            "set_invalid",
            &format!("{where_} is a number from {lo} to {hi}."),
        )
    })
}

fn vector(
    value: &Value,
    length: usize,
    lo: f64,
    hi: f64,
    where_: &str,
) -> Result<Value, PlanError> {
    let Some(rows) = value.as_array().filter(|rows| rows.len() == length) else {
        return Err(PlanError::new(
            "set_invalid",
            &format!("{where_} is a list of {length} numbers."),
        ));
    };
    let mut out = Vec::new();
    for row in rows {
        out.push(Value::from(number(row, lo, hi, where_)?));
    }
    Ok(Value::Array(out))
}

fn make_box(raw: &Value) -> Result<Value, PlanError> {
    let Some(object) = raw.as_object() else {
        return Err(PlanError::new("box_invalid", "A box is an object."));
    };
    if object
        .keys()
        .any(|key| !["id", "name", "pos", "size", "yaw"].contains(&key.as_str()))
    {
        return Err(PlanError::new("box_invalid", "A box is invalid."));
    }
    let id = object
        .get("id")
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("bx-{}", hex8()));
    if id.len() != 11 || !id.starts_with("bx-") || !id[3..].bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(PlanError::new("box_invalid", "A box id is bx-<8 hex>."));
    }
    let name = object.get("name").and_then(Value::as_str).unwrap_or("Box");
    if name.chars().count() > 60 || name.chars().any(|ch| (ch as u32) < 32) {
        return Err(PlanError::new("box_invalid", "A box name is invalid."));
    }
    Ok(json!({
        "id": id,
        "name": name.split_whitespace().collect::<Vec<_>>().join(" "),
        "pos": vector(object.get("pos").unwrap_or(&json!([0, 0.5, 0])), 3, -100.0, 100.0, "box.pos")?,
        "size": vector(object.get("size").unwrap_or(&json!([1, 1, 1])), 3, 0.01, 100.0, "box.size")?,
        "yaw": number(object.get("yaw").unwrap_or(&json!(0)), -360.0, 360.0, "box.yaw")?
    }))
}

fn make_figure(raw: &Value, old: Option<&Value>) -> Result<Value, PlanError> {
    let Some(object) = raw.as_object() else {
        return Err(PlanError::new("figure_invalid", "A figure is an object."));
    };
    if object.keys().any(|key| {
        !["id", "name", "element", "version", "pos", "yaw", "pose"].contains(&key.as_str())
    }) {
        return Err(PlanError::new("figure_invalid", "A figure is invalid."));
    }
    let mut figure = old.cloned().unwrap_or_else(|| {
        json!({
            "id": format!("fig-{}", hex8()),
            "name": "",
            "element": null,
            "version": null,
            "pos": [0.0, 0.0],
            "yaw": 0.0,
            "pose": "stand"
        })
    });
    if let Some(id) = object.get("id").and_then(Value::as_str) {
        if id.len() != 12
            || !id.starts_with("fig-")
            || !id[4..].bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(PlanError::new(
                "figure_invalid",
                "A figure id is fig-<8 hex>.",
            ));
        }
        figure["id"] = Value::String(id.to_string());
    }
    if let Some(name) = object.get("name").and_then(Value::as_str) {
        if name.chars().count() > 60 || name.chars().any(|ch| (ch as u32) < 32) {
            return Err(PlanError::new(
                "figure_invalid",
                "A figure name is invalid.",
            ));
        }
        figure["name"] = Value::String(name.split_whitespace().collect::<Vec<_>>().join(" "));
    }
    for (key, prefix) in [("element", "el-"), ("version", "v-")] {
        if let Some(value) = object.get(key) {
            if value.is_null() {
                figure[key] = Value::Null;
            } else if let Some(id) = value.as_str() {
                let expected = prefix.len() + 8;
                if id.len() != expected
                    || !id.starts_with(prefix)
                    || !id[prefix.len()..].bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err(PlanError::new(
                        "figure_invalid",
                        "A figure element/version is invalid.",
                    ));
                }
                figure[key] = Value::String(id.to_string());
            } else {
                return Err(PlanError::new(
                    "figure_invalid",
                    "A figure element/version is invalid.",
                ));
            }
        }
    }
    if let Some(pos) = object.get("pos") {
        figure["pos"] = vector(pos, 2, -100.0, 100.0, "figure.pos")?;
    }
    if let Some(yaw) = object.get("yaw") {
        figure["yaw"] = Value::from(number(yaw, -360.0, 360.0, "figure.yaw")?);
    }
    if let Some(pose) = object.get("pose").and_then(Value::as_str) {
        if !["stand", "sit", "walk", "coil", "lean"].contains(&pose) {
            return Err(PlanError::new("figure_invalid", "figure.pose is invalid."));
        }
        figure["pose"] = Value::String(pose.to_string());
    }
    Ok(figure)
}

fn override_value(raw: &Value) -> Result<Value, PlanError> {
    let Some(object) = raw.as_object() else {
        return Err(PlanError::new(
            "override_invalid",
            "An override is invalid.",
        ));
    };
    if object
        .keys()
        .any(|key| !["pos", "yaw", "pose"].contains(&key.as_str()))
    {
        return Err(PlanError::new(
            "override_invalid",
            "An override is invalid.",
        ));
    }
    let mut out = Map::new();
    if let Some(pos) = object.get("pos") {
        out.insert(
            "pos".to_string(),
            vector(pos, 2, -100.0, 100.0, "override.pos")?,
        );
    }
    if let Some(yaw) = object.get("yaw") {
        out.insert(
            "yaw".to_string(),
            Value::from(number(yaw, -360.0, 360.0, "override.yaw")?),
        );
    }
    if let Some(pose) = object.get("pose").and_then(Value::as_str) {
        if !["stand", "sit", "walk", "coil", "lean"].contains(&pose) {
            return Err(PlanError::new(
                "override_invalid",
                "override.pose is invalid.",
            ));
        }
        out.insert("pose".to_string(), Value::String(pose.to_string()));
    }
    Ok(Value::Object(out))
}

pub fn apply_previz_set(
    previz: &mut Value,
    scene: &str,
    patch: &Value,
) -> Result<Value, PlanError> {
    if !valid_scene(scene) {
        return Err(PlanError::new("scene_invalid", "A scene id is s-<8 hex>."));
    }
    let Some(object) = patch.as_object() else {
        return Err(PlanError::new("set_invalid", "The set patch is an object."));
    };
    if object.keys().any(|key| {
        ["camera", "cameras", "lens", "lens_mm", "start", "end", "at"].contains(&key.as_str())
    }) {
        return Err(PlanError::new(
            "camera_not_here",
            "A set holds no camera; a shot's camera lives in its shot record.",
        ));
    }
    if object.keys().any(|key| {
        ![
            "floor",
            "boxes",
            "figures",
            "overrides",
            "kept",
            "light",
            "matte",
        ]
        .contains(&key.as_str())
    }) {
        return Err(PlanError::new("set_invalid", "The set patch is invalid."));
    }
    let mut set = scene_set(previz, scene);
    if let Some(light) = object.get("light").and_then(Value::as_str) {
        if !["auto", "day", "dawn", "dusk", "night"].contains(&light) {
            return Err(PlanError::new("set_invalid", "light is invalid."));
        }
        set["light"] = Value::String(light.to_string());
    }
    if let Some(matte) = object.get("matte") {
        set["matte"] = Value::from((number(matte, 0.0, 1.0, "matte")? * 1000.0).round() / 1000.0);
    }
    if let Some(floor) = object.get("floor") {
        let Some(floor) = floor.as_object() else {
            return Err(PlanError::new("set_invalid", "floor is {w, d}."));
        };
        set["floor"] = json!({
            "w": number(floor.get("w").unwrap_or(&Value::Null), 1.0, 200.0, "floor.w")?,
            "d": number(floor.get("d").unwrap_or(&Value::Null), 1.0, 200.0, "floor.d")?
        });
    }
    if let Some(boxes) = object.get("boxes") {
        let Some(rows) = boxes.as_array().filter(|rows| rows.len() <= 200) else {
            return Err(PlanError::new(
                "box_invalid",
                "boxes is a list of at most 200.",
            ));
        };
        let mut out = Vec::new();
        for row in rows {
            out.push(make_box(row)?);
        }
        set["boxes"] = Value::Array(out);
    }
    if let Some(figures) = object.get("figures") {
        let Some(rows) = figures.as_array().filter(|rows| rows.len() <= 40) else {
            return Err(PlanError::new(
                "figure_invalid",
                "figures is a list of at most 40.",
            ));
        };
        let old = set
            .get("figures")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut out = Vec::new();
        for row in rows {
            let id = row.get("id").and_then(Value::as_str);
            let previous = id.and_then(|id| {
                old.iter()
                    .find(|figure| figure.get("id").and_then(Value::as_str) == Some(id))
            });
            out.push(make_figure(row, previous)?);
        }
        set["figures"] = Value::Array(out);
    }
    if let Some(overrides) = object.get("overrides") {
        let Some(rows) = overrides.as_object() else {
            return Err(PlanError::new("override_invalid", "overrides is invalid."));
        };
        let mut out = set
            .get("overrides")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for (shot, per) in rows {
            if !valid_shot(shot) {
                return Err(PlanError::new(
                    "override_invalid",
                    "An override names a shot id.",
                ));
            }
            let Some(per) = per.as_object() else {
                return Err(PlanError::new(
                    "override_invalid",
                    "An override is invalid.",
                ));
            };
            let mut slot = out
                .get(shot)
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            for (figure, value) in per {
                let figure_id = format!("fig-{}", figure.strip_prefix("fig-").unwrap_or(""));
                if !figure.starts_with("fig-")
                    || !figure[4..].bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err(PlanError::new(
                        "override_invalid",
                        "An override names a figure id.",
                    ));
                }
                if value.is_null() {
                    slot.remove(figure);
                } else {
                    slot.insert(figure_id, override_value(value)?);
                }
            }
            if slot.is_empty() {
                out.remove(shot);
            } else {
                out.insert(shot.clone(), Value::Object(slot));
            }
        }
        set["overrides"] = Value::Object(out);
    }
    if let Some(kept) = object.get("kept") {
        let Some(rows) = kept.as_object() else {
            return Err(PlanError::new("set_invalid", "kept is invalid."));
        };
        let mut out = set
            .get("kept")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for (shot, value) in rows {
            if !valid_shot(shot) {
                return Err(PlanError::new("set_invalid", "kept names shot ids."));
            }
            if value.is_null() {
                out.remove(shot);
            } else {
                let Some(value) = value.as_object() else {
                    return Err(PlanError::new("set_invalid", "kept is invalid."));
                };
                let item = value.get("item").and_then(Value::as_str).unwrap_or("");
                let sig = value.get("sig").and_then(Value::as_str).unwrap_or("");
                if !valid_item(item)
                    || !(8..=64).contains(&sig.len())
                    || !sig.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err(PlanError::new("set_invalid", "kept is invalid."));
                }
                out.insert(shot.clone(), Value::Object(value.clone()));
            }
        }
        set["kept"] = Value::Object(out);
    }
    let ids: Vec<String> = set
        .get("figures")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .chain(
            set.get("boxes")
                .and_then(Value::as_array)
                .into_iter()
                .flatten(),
        )
        .filter_map(|row| {
            row.get("id")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        })
        .collect();
    if ids.len() != ids.iter().collect::<std::collections::HashSet<_>>().len() {
        return Err(PlanError::new(
            "set_invalid",
            "Every figure and box appears once.",
        ));
    }
    let scenes = previz
        .get_mut("scenes")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| PlanError::new("planning_unavailable", "The previz document is invalid"))?;
    scenes.insert(scene.to_string(), set.clone());
    Ok(set)
}

fn strip_kept(value: &Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut out = object.clone();
            out.remove("kept");
            Value::Object(out)
        }
        other => other.clone(),
    }
}

pub fn previz_review(
    previz: &mut Value,
    plan: &mut Value,
    proposal_id: Option<&str>,
    action: &str,
) -> Result<(String, Vec<String>), PlanError> {
    let mut proposals = previz
        .get("proposals")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let index = proposals
        .iter()
        .enumerate()
        .filter(|(_, proposal)| proposal.get("state").and_then(Value::as_str) == Some("open"))
        .filter(|(_, proposal)| {
            proposal_id.is_none_or(|id| proposal.get("id").and_then(Value::as_str) == Some(id))
        })
        .map(|(index, _)| index)
        .next_back()
        .ok_or_else(|| PlanError::new("proposal_unknown", "No open change with that id."))?;
    let proposal = proposals[index].clone();
    let scene = proposal
        .get("scene")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut restored = Vec::new();
    if action == "undo" {
        let current_set = previz
            .get("scenes")
            .and_then(|value| value.get(&scene))
            .cloned()
            .unwrap_or_else(default_previz_set);
        if let Some(after_set) = proposal
            .get("after")
            .and_then(|value| value.get("set"))
            .filter(|value| !value.is_null())
        {
            if strip_kept(&current_set) != strip_kept(after_set) {
                return Err(PlanError::new(
                    "proposal_conflict",
                    "The set changed since this proposal; nothing was undone.",
                ));
            }
        }
        if let Some(after_cameras) = proposal
            .get("after")
            .and_then(|value| value.get("cameras"))
            .and_then(Value::as_object)
        {
            for (shot, camera) in after_cameras {
                let current = plan
                    .get("shots")
                    .and_then(|value| value.get(shot))
                    .and_then(|record| record.get("camera"))
                    .cloned()
                    .unwrap_or(Value::Null);
                if current != *camera {
                    return Err(PlanError::new(
                        "proposal_conflict",
                        "A camera changed since this proposal; nothing was undone.",
                    ));
                }
            }
        }
        let before = proposal.get("before").cloned().unwrap_or_else(|| json!({}));
        let before_set = before.get("set").filter(|value| !value.is_null()).cloned();
        if let Some(before_set) = before_set {
            let kept = current_set
                .get("kept")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let mut set = before_set;
            set["kept"] = kept;
            if let Some(scenes) = previz.get_mut("scenes").and_then(Value::as_object_mut) {
                scenes.insert(scene.clone(), set);
            }
        } else if let Some(scenes) = previz.get_mut("scenes").and_then(Value::as_object_mut) {
            scenes.remove(&scene);
        }
        if let Some(before_cameras) = before.get("cameras").and_then(Value::as_object) {
            for (shot, camera) in before_cameras {
                if let Some(record) = plan
                    .get_mut("shots")
                    .and_then(Value::as_object_mut)
                    .and_then(|shots| shots.get_mut(shot))
                {
                    record["camera"] = camera.clone();
                    if let Some(lens) = camera.get("lens_mm") {
                        record["details"]["lens"] = lens.clone();
                    }
                }
                restored.push(shot.clone());
            }
        }
        proposals[index]["state"] = Value::String("undone".to_string());
    } else {
        proposals[index]["state"] = Value::String("dismissed".to_string());
    }
    previz["proposals"] = Value::Array(proposals);
    Ok((
        proposal
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        restored,
    ))
}

// --- Previz guide clip --------------------------------------------------------------------------

pub struct PrevizClipRequest {
    pub shot: String,
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub frames: Vec<String>,
    pub sidecar: Value,
}

fn png_size(data: &[u8]) -> Result<(u32, u32), PlanError> {
    if data.len() < 24 || &data[..8] != b"\x89PNG\r\n\x1a\n" || &data[12..16] != b"IHDR" {
        return Err(PlanError::new("frame_invalid", "A frame is a PNG."));
    }
    let width = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
    let height = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
    Ok((width, height))
}

fn ffprobe_for(ffmpeg: &str) -> String {
    let path = std::path::Path::new(ffmpeg);
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("");
    let name = if extension.is_empty() {
        "ffprobe".to_string()
    } else {
        format!("ffprobe.{extension}")
    };
    path.with_file_name(name).to_string_lossy().to_string()
}

fn trim_message(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() <= 300 {
        text.to_string()
    } else {
        text.chars()
            .rev()
            .take(300)
            .collect::<String>()
            .chars()
            .rev()
            .collect()
    }
}

pub fn encode_previz_clip(
    folder: &std::path::Path,
    request: &PrevizClipRequest,
) -> Result<Value, PlanError> {
    if request.shot.len() != 11
        || !request.shot.starts_with("sh-")
        || !request.shot[3..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(PlanError::new("shot_invalid", "A shot id is sh-<8 hex>."));
    }
    if request.frames.is_empty() || request.frames.len() > 1201 {
        return Err(PlanError::new("frames_invalid", "1 to 1201 frames."));
    }
    if !request.width.is_multiple_of(2) || !request.height.is_multiple_of(2) {
        return Err(PlanError::new(
            "size_invalid",
            "Width and height are even numbers.",
        ));
    }
    std::fs::create_dir_all(folder)
        .map_err(|_| PlanError::new("encode_failed", "The previz folder could not be made."))?;
    let name = format!(
        "{}-normal-{}x{}-{}f-{:08x}",
        request.shot,
        request.width,
        request.height,
        request.frames.len(),
        rand::random::<u32>()
    );
    let target = folder.join(format!("{name}.mkv"));
    let temporary = tempfile::tempdir()
        .map_err(|_| PlanError::new("encode_failed", "The frame folder could not be made."))?;
    for (index, raw) in request.frames.iter().enumerate() {
        let raw = raw.strip_prefix("data:image/png;base64,").unwrap_or(raw);
        let data = base64::engine::general_purpose::STANDARD
            .decode(raw)
            .map_err(|_| PlanError::new("frame_invalid", "A frame is base64 PNG data."))?;
        let (width, height) = png_size(&data)?;
        if (width, height) != (request.width, request.height) {
            return Err(PlanError::new(
                "frame_size",
                &format!(
                    "Frame {index} is {width}x{height}, not {}x{}.",
                    request.width, request.height
                ),
            ));
        }
        std::fs::write(temporary.path().join(format!("{index:05}.png")), data)
            .map_err(|_| PlanError::new("encode_failed", "A frame could not be written."))?;
    }
    let ffmpeg = std::env::var("FFMPEG_PATH").unwrap_or_else(|_| "ffmpeg".to_string());
    let rate = format!("{}/{}", request.fps_num, request.fps_den);
    let output = std::process::Command::new(&ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-framerate",
            &rate,
            "-start_number",
            "0",
            "-i",
        ])
        .arg(temporary.path().join("%05d.png"))
        .args([
            "-frames:v",
            &request.frames.len().to_string(),
            "-c:v",
            "ffv1",
            "-level",
            "3",
            "-pix_fmt",
            "rgb24",
            "-r",
            &rate,
        ])
        .arg(&target)
        .output()
        .map_err(|_| PlanError::new("encode_failed", "ffmpeg could not start."))?;
    if !output.status.success() {
        let _ = std::fs::remove_file(&target);
        return Err(PlanError::new(
            "encode_failed",
            &trim_message(&String::from_utf8_lossy(&output.stderr)),
        ));
    }
    let probe_output = std::process::Command::new(ffprobe_for(&ffmpeg))
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-count_frames",
            "-show_entries",
            "stream=width,height,nb_read_frames,r_frame_rate,codec_name,pix_fmt",
            "-of",
            "json",
        ])
        .arg(&target)
        .output()
        .map_err(|_| PlanError::new("encode_failed", "ffprobe could not start."))?;
    let probe: Value = serde_json::from_slice(&probe_output.stdout)
        .map_err(|_| PlanError::new("encode_failed", "The clip could not be verified."))?;
    let stream = probe
        .get("streams")
        .and_then(Value::as_array)
        .and_then(|streams| streams.first())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let width = stream.get("width").and_then(Value::as_u64).unwrap_or(0);
    let height = stream.get("height").and_then(Value::as_u64).unwrap_or(0);
    let frames = stream
        .get("nb_read_frames")
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    if (width, height, frames)
        != (
            u64::from(request.width),
            u64::from(request.height),
            request.frames.len() as u64,
        )
    {
        let _ = std::fs::remove_file(&target);
        return Err(PlanError::new(
            "encode_mismatch",
            &format!("The clip came out {width}x{height}, {frames} frames; nothing kept."),
        ));
    }
    let facts = json!({
        "width": width,
        "height": height,
        "frames": frames,
        "rate": stream.get("r_frame_rate").cloned().unwrap_or(Value::Null),
        "codec": stream.get("codec_name").cloned().unwrap_or(Value::Null),
        "pix_fmt": stream.get("pix_fmt").cloned().unwrap_or(Value::Null)
    });
    let mut meta = json!({
        "schema": "studio.previz-guide/1",
        "kind": "motion_guide",
        "shot": request.shot,
        "width": request.width,
        "height": request.height,
        "fps": {"num": request.fps_num, "den": request.fps_den},
        "frames": request.frames.len(),
        "sampling": "t = i / (frames - 1), end-inclusive",
        "normal_convention": "view-space normals, +x right, +y up, +z toward the camera; rgb = n * 0.5 + 0.5 (three.js MeshNormalMaterial)",
        "file": format!("{name}.mkv")
    });
    if let Some(sidecar) = request.sidecar.as_object() {
        for (key, value) in sidecar {
            if key != "kind" && key != "file" {
                meta[key] = value.clone();
            }
        }
    }
    let mut bytes = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b" ");
    let mut serializer = serde_json::Serializer::with_formatter(&mut bytes, formatter);
    meta.serialize(&mut serializer)
        .map_err(|_| PlanError::new("encode_failed", "The sidecar could not be written."))?;
    std::fs::write(folder.join(format!("{name}.json")), &bytes)
        .map_err(|_| PlanError::new("encode_failed", "The sidecar could not be written."))?;
    Ok(json!({
        "kind": "motion_guide",
        "file": format!("exports/previz/{name}.mkv"),
        "sidecar": format!("exports/previz/{name}.json"),
        "probe": facts
    }))
}
