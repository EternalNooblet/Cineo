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
const MAX_ELEMENTS: usize = 40;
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
    if rows.len() > MAX_ELEMENTS {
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
        .filter(|rows| !rows.is_empty() && rows.len() <= MAX_ELEMENTS)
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

pub fn block_scene(
    previz: &mut Value,
    plan: &mut Value,
    scene: &str,
    script: &Value,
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
    for (offset, name) in new.iter().enumerate() {
        figures.push(figure(name, figures.len() + offset, total, text));
    }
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
