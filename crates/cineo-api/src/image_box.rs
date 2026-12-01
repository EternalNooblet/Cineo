//! `/api/image/box/prompt` and `/api/image/box/find`: the compiled box
//! prompt (never a run) and the local SAM3 detector.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::image_state;
use crate::AppState;

const INTENTS: [&str; 5] = ["add", "change", "move", "keep", "remove"];
const MAX_BOXES: usize = 16;
const MAX_DESC: usize = 160;
const ID_MAX: usize = 32;
const REGION_GROW_FRACTION: f64 = 0.04;
const FEATHER_FRACTION: f64 = 0.006;
const MIN_CROP_SIDE: u64 = 512;
const KEEP_ALL: &str = "Keep everything else in the image exactly unchanged.";

#[derive(Debug, Clone)]
pub struct BoxError {
    pub code: String,
    pub message: String,
    pub hint: Option<String>,
}

impl BoxError {
    fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
            hint: None,
        }
    }

    fn with_hint(code: &str, message: &str, hint: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
            hint: Some(hint.to_string()),
        }
    }

    pub fn body(&self) -> Value {
        let mut error = json!({"code": self.code, "message": self.message});
        if let Some(hint) = &self.hint {
            error["hint"] = Value::String(hint.clone());
        }
        json!({"error": error})
    }
}

#[derive(Debug, Clone)]
pub struct BoxSpec {
    id: String,
    intent: String,
    desc: String,
    bbox: [i64; 4],
    target_bbox: Option<[i64; 4]>,
}

#[derive(Debug, Clone)]
pub struct MaskFacts {
    pub bbox: [i64; 4],
    pub coverage_pct: f64,
    pub feather_px: f64,
}

fn id_ok(value: &str) -> bool {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && value.len() <= ID_MAX
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn rect(value: Option<&Value>, name: &str, size: Option<(u64, u64)>) -> Result<[i64; 4], BoxError> {
    let Some(items) = value.and_then(Value::as_array) else {
        return Err(BoxError::new(
            "invalid_box",
            &format!("{name} must be [x, y, width, height] in whole pixels"),
        ));
    };
    if items.len() != 4 || items.iter().any(|item| !item.is_i64() && !item.is_u64()) {
        return Err(BoxError::new(
            "invalid_box",
            &format!("{name} must be [x, y, width, height] in whole pixels"),
        ));
    }
    let mut out = [0i64; 4];
    for (index, item) in items.iter().enumerate() {
        out[index] = if let Some(value) = item.as_i64() {
            value
        } else {
            item.as_u64().unwrap_or(0) as i64
        };
    }
    let [x, y, w, h] = out;
    if x < 0 || y < 0 || w < 2 || h < 2 {
        return Err(BoxError::new(
            "invalid_box",
            &format!("{name} must lie on the picture and be at least 2 x 2 pixels"),
        ));
    }
    if let Some((width, height)) = size {
        if x as u64 + w as u64 > width || y as u64 + h as u64 > height {
            return Err(BoxError::new(
                "box_outside_picture",
                &format!("{name} reaches outside the {width} x {height} picture"),
            ));
        }
    }
    Ok(out)
}

pub fn normalize_boxes(raw: &[Value], size: Option<(u64, u64)>) -> Result<Vec<BoxSpec>, BoxError> {
    if raw.is_empty() || raw.len() > MAX_BOXES {
        return Err(BoxError::new(
            "invalid_box",
            &format!("Boxes must be a list of 1 to {MAX_BOXES}"),
        ));
    }
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (index, item) in raw.iter().enumerate() {
        let number = index + 1;
        let Some(item) = item.as_object() else {
            return Err(BoxError::with_hint(
                "invalid_box",
                &format!("Box {number} is not readable"),
                &format!(
                    "boxes[{}] is an object {{id, intent, desc, bbox, target_bbox?}}",
                    index
                ),
            ));
        };
        let id = item.get("id").and_then(Value::as_str).unwrap_or("");
        if !id_ok(id) {
            return Err(BoxError::new(
                "invalid_box",
                &format!(
                    "Box {number}: the id must be letters, digits and underscores (up to {ID_MAX}), not starting with a digit"
                ),
            ));
        }
        if !seen.insert(id.to_string()) {
            return Err(BoxError::new(
                "invalid_box",
                &format!("Box id {id} is used twice"),
            ));
        }
        let intent = item.get("intent").and_then(Value::as_str).unwrap_or("");
        if !INTENTS.contains(&intent) {
            return Err(BoxError::new(
                "invalid_box",
                &format!("{id}: the intent must be add, change, move, keep or remove"),
            ));
        }
        let desc = item.get("desc").and_then(Value::as_str).unwrap_or("");
        if desc.len() > MAX_DESC || desc.chars().any(|ch| ch.is_control()) {
            return Err(BoxError::new(
                "invalid_box",
                &format!(
                    "{id}: the description is invalid (one short line, up to {MAX_DESC} characters)"
                ),
            ));
        }
        let desc = desc.split_whitespace().collect::<Vec<_>>().join(" ");
        if matches!(intent, "add" | "change") && desc.is_empty() {
            return Err(BoxError::new(
                "invalid_box",
                &format!("{id}: {intent} needs a description of what goes there"),
            ));
        }
        let bbox = rect(item.get("bbox"), &format!("{id}: the box"), size)?;
        let target_bbox = item.get("target_bbox");
        let target_bbox = if intent == "move" {
            if target_bbox.is_none() {
                return Err(BoxError::new(
                    "invalid_box",
                    &format!("{id}: Move needs a target box"),
                ));
            }
            Some(rect(target_bbox, &format!("{id}: the target box"), size)?)
        } else {
            if target_bbox.is_some() {
                return Err(BoxError::new(
                    "invalid_box",
                    &format!("{id}: only Move takes a target box"),
                ));
            }
            None
        };
        out.push(BoxSpec {
            id: id.to_string(),
            intent: intent.to_string(),
            desc,
            bbox,
            target_bbox,
        });
    }
    Ok(out)
}

fn python_round(value: f64) -> i64 {
    value.round_ties_even() as i64
}

fn to_grid(bbox: [i64; 4], frame: [i64; 4]) -> Result<[i64; 4], BoxError> {
    let [fx, fy, fw, fh] = frame;
    let fw = fw.max(1) as f64;
    let fh = fh.max(1) as f64;
    let x1 = (bbox[0] - fx) as f64;
    let y1 = (bbox[1] - fy) as f64;
    let x2 = x1 + bbox[2] as f64;
    let y2 = y1 + bbox[3] as f64;
    let top = python_round(y1.max(0.0) / fh * 1000.0);
    let left = python_round(x1.max(0.0) / fw * 1000.0);
    let bottom = python_round(y2.min(fh) / fh * 1000.0);
    let right = python_round(x2.min(fw) / fw * 1000.0);
    let out = [top, left, bottom, right];
    if out[2] - out[0] < 1 || out[3] - out[1] < 1 {
        return Err(BoxError::new(
            "box_outside_picture",
            "A box lies outside the edited area",
        ));
    }
    Ok(out)
}

fn python_json(value: &Value) -> String {
    match value {
        Value::Object(object) => {
            let pairs: Vec<String> = object
                .iter()
                .map(|(key, value)| {
                    format!(
                        "{}: {}",
                        serde_json::to_string(key).unwrap_or_default(),
                        python_json(value)
                    )
                })
                .collect();
            format!("{{{}}}", pairs.join(", "))
        }
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(python_json).collect::<Vec<_>>().join(", ")
        ),
        other => serde_json::to_string(other).unwrap_or_else(|_| "null".to_string()),
    }
}

fn bfl_rows(boxes: &[BoxSpec], frame: [i64; 4]) -> Result<Vec<Value>, BoxError> {
    let mut rows = Vec::new();
    for item in boxes {
        let grid = to_grid(item.bbox, frame)?;
        let mut row = Map::new();
        row.insert("id".to_string(), Value::String(item.id.clone()));
        match item.intent.as_str() {
            "add" | "change" => {
                row.insert("from".to_string(), Value::Null);
                row.insert("src_bbox".to_string(), Value::Null);
                row.insert("tgt_bbox".to_string(), json!(grid));
            }
            "remove" => {
                row.insert("from".to_string(), Value::String("ref_image_0".to_string()));
                row.insert("src_bbox".to_string(), json!(grid));
                row.insert("tgt_bbox".to_string(), Value::Null);
            }
            "keep" => {
                row.insert("from".to_string(), Value::String("ref_image_0".to_string()));
                row.insert("src_bbox".to_string(), json!(grid));
                row.insert("tgt_bbox".to_string(), json!(grid));
            }
            _ => {
                let target = item.target_bbox.unwrap_or(item.bbox);
                row.insert("from".to_string(), Value::String("ref_image_0".to_string()));
                row.insert("src_bbox".to_string(), json!(grid));
                row.insert("tgt_bbox".to_string(), json!(to_grid(target, frame)?));
            }
        }
        row.insert("desc".to_string(), Value::String(item.desc.clone()));
        rows.push(Value::Object(row));
    }
    Ok(rows)
}

fn sentence(item: &BoxSpec) -> String {
    let what = if item.desc.is_empty() {
        format!("<{}>", item.id)
    } else {
        format!("the {} <{}>", item.desc, item.id)
    };
    match item.intent.as_str() {
        "add" | "change" => {
            if item.desc.is_empty() {
                format!("<{}>.", item.id)
            } else {
                format!("{} <{}>.", item.desc.trim_end_matches('.'), item.id)
            }
        }
        "remove" => {
            format!("Remove {what} completely and fill its place with the surrounding background.")
        }
        "keep" => format!("Keep {what} unchanged."),
        _ => format!("Move {what} from <ref_image_0>."),
    }
}

pub fn compile_prompt(prompt: &str, boxes: &[BoxSpec], frame: [i64; 4]) -> Result<Value, BoxError> {
    let caption = prompt.trim_end();
    let rows = bfl_rows(boxes, frame)?;
    let mut missing: Vec<String> = boxes
        .iter()
        .filter(|item| !caption.contains(&format!("<{}>", item.id)))
        .map(sentence)
        .collect();
    if !missing.is_empty() {
        if !caption.contains("<ref_image_") {
            let first = &missing[0];
            let mut chars = first.chars();
            let lowered = match chars.next() {
                Some(ch) => ch.to_lowercase().chain(chars).collect::<String>(),
                None => String::new(),
            };
            missing[0] = format!("In <ref_image_0>, {lowered}");
        }
        if !caption.to_lowercase().contains("everything else") {
            missing.push(KEEP_ALL.to_string());
        }
    }
    let text = std::iter::once(caption.to_string())
        .chain(missing.clone())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let rows_text = python_json(&Value::Array(rows.clone()));
    Ok(json!({
        "prompt": format!("{} {}", text, rows_text).trim(),
        "sentences": missing,
        "rows": rows
    }))
}

fn cover(boxes: &[BoxSpec]) -> [i64; 4] {
    let mut rects: Vec<[i64; 4]> = boxes.iter().map(|item| item.bbox).collect();
    rects.extend(boxes.iter().filter_map(|item| item.target_bbox));
    [
        rects.iter().map(|rect| rect[0]).min().unwrap_or(0),
        rects.iter().map(|rect| rect[1]).min().unwrap_or(0),
        rects
            .iter()
            .map(|rect| rect[0] + rect[2])
            .max()
            .unwrap_or(0),
        rects
            .iter()
            .map(|rect| rect[1] + rect[3])
            .max()
            .unwrap_or(0),
    ]
}

fn union(rects: &[[i64; 4]]) -> Option<[i64; 4]> {
    let first = rects.first()?;
    let mut out = *first;
    for rect in rects.iter().skip(1) {
        let x0 = out[0].min(rect[0]);
        let y0 = out[1].min(rect[1]);
        let x1 = (out[0] + out[2]).max(rect[0] + rect[2]);
        let y1 = (out[1] + out[3]).max(rect[1] + rect[3]);
        out = [x0, y0, x1 - x0, y1 - y0];
    }
    Some(out)
}

fn clipped_grown(rect: [i64; 4], grow: i64, size: (u64, u64)) -> [i64; 4] {
    let x0 = (rect[0] - grow).max(0);
    let y0 = (rect[1] - grow).max(0);
    let x1 = (rect[0] + rect[2] + grow).min(size.0 as i64);
    let y1 = (rect[1] + rect[3] + grow).min(size.1 as i64);
    [x0, y0, (x1 - x0).max(0), (y1 - y0).max(0)]
}

fn coverage(rects: &[[i64; 4]], size: (u64, u64)) -> f64 {
    // Boxes may overlap; sum each pixel once by sampling the union rectangle.
    let Some(bounds) = union(rects) else {
        return 0.0;
    };
    let mut area = 0i64;
    for y in bounds[1].max(0)..(bounds[1] + bounds[3]).min(size.1 as i64) {
        for x in bounds[0].max(0)..(bounds[0] + bounds[2]).min(size.0 as i64) {
            if rects.iter().any(|rect| {
                x >= rect[0] && x < rect[0] + rect[2] && y >= rect[1] && y < rect[1] + rect[3]
            }) {
                area += 1;
            }
        }
    }
    (area as f64) * 100.0 / (size.0 as f64 * size.1 as f64)
}

pub fn box_mask_facts(boxes: &[BoxSpec], size: (u64, u64)) -> Result<MaskFacts, BoxError> {
    if boxes.iter().any(|item| item.intent == "move") {
        return Err(BoxError::new(
            "box_move_unavailable",
            "Move cannot be made into a mask",
        ));
    }
    let changing: Vec<[i64; 4]> = boxes
        .iter()
        .filter(|item| item.intent != "keep")
        .map(|item| item.bbox)
        .collect();
    let Some(bbox) = union(&changing) else {
        return Err(BoxError::new(
            "empty_mask",
            "The boxes leave nothing to change",
        ));
    };
    let feather = (size.0.max(size.1) as f64 * FEATHER_FRACTION).max(1.0);
    Ok(MaskFacts {
        bbox,
        coverage_pct: (coverage(&changing, size) * 1000.0).round() / 1000.0,
        feather_px: (feather * 100.0).round() / 100.0,
    })
}

pub fn region_mask_facts(boxes: &[BoxSpec], size: (u64, u64)) -> Result<MaskFacts, BoxError> {
    let changing: Vec<[i64; 4]> = boxes
        .iter()
        .filter(|item| item.intent != "keep")
        .collect::<Vec<_>>()
        .iter()
        .flat_map(|item| {
            let mut rects = vec![item.bbox];
            if let Some(target) = item.target_bbox {
                rects.push(target);
            }
            rects
        })
        .collect();
    if changing.is_empty() {
        return Err(BoxError::new(
            "invalid_box",
            "Keep boxes alone change nothing: no Add, Change, Move or Remove box",
        ));
    }
    let grow = ((size.0.max(size.1) as f64 * REGION_GROW_FRACTION).round() as i64).max(2);
    let grown: Vec<[i64; 4]> = changing
        .iter()
        .map(|rect| clipped_grown(*rect, grow, size))
        .collect();
    let bbox = union(&grown).unwrap_or([0, 0, 0, 0]);
    Ok(MaskFacts {
        bbox,
        coverage_pct: (coverage(&grown, size) * 1000.0).round() / 1000.0,
        feather_px: grow as f64 / 2.0,
    })
}

pub fn mask_bbox(facts: &MaskFacts) -> [i64; 4] {
    facts.bbox
}

fn crop_box(
    bbox: [i64; 4],
    size: (u64, u64),
    factor: f64,
    min_side: u64,
    multiple: i64,
) -> [i64; 4] {
    let (width, height) = (size.0 as i64, size.1 as i64);
    let (x0, y0, x1, y1) = (bbox[0], bbox[1], bbox[2], bbox[3]);
    let side = |lo: i64, hi: i64, limit: i64| -> (i64, i64) {
        let length = hi - lo;
        let mut want = ((length as f64 * factor).ceil() as i64)
            .max(min_side as i64)
            .max(length);
        want = ((want as f64 / multiple as f64).ceil() as i64) * multiple;
        want = want.min(limit);
        let mut start = ((lo + hi) as f64 / 2.0 - want as f64 / 2.0).floor() as i64;
        start = start.min(lo);
        start = start.max(hi - want);
        start = start.max(0).min(limit - want);
        (start, want)
    };
    let (x, w) = side(x0, x1, width);
    let (y, h) = side(y0, y1, height);
    [x, y, w, h]
}

fn where_phrase(mask_bbox: [i64; 4], crop: [i64; 4]) -> String {
    let (x0, y0, x1, y1) = (
        mask_bbox[0],
        mask_bbox[1],
        mask_bbox[0] + mask_bbox[2],
        mask_bbox[1] + mask_bbox[3],
    );
    let (cx, cy, cw, ch) = (crop[0], crop[1], crop[2], crop[3]);
    if ((x1 - x0) * (y1 - y0)) as f64 >= 0.6 * cw as f64 * ch as f64 {
        return String::new();
    }
    let fx = ((x0 + x1) as f64 / 2.0 - cx as f64) / cw as f64;
    let fy = ((y0 + y1) as f64 / 2.0 - cy as f64) / ch as f64;
    let col = if fx < 1.0 / 3.0 {
        "left"
    } else if fx > 2.0 / 3.0 {
        "right"
    } else {
        ""
    };
    let row = if fy < 1.0 / 3.0 {
        "top"
    } else if fy > 2.0 / 3.0 {
        "bottom"
    } else {
        ""
    };
    if col.is_empty() && row.is_empty() {
        return "in the center of the picture".to_string();
    }
    format!(
        "at the {} of the picture",
        [row, col]
            .iter()
            .filter(|part| !part.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join(" ")
    )
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn instruction(operation: &str, prompt: &str, where_text: &str, target_id: &str) -> String {
    let at = if where_text.is_empty() {
        String::new()
    } else {
        format!(" {where_text}")
    };
    match operation {
        "fill" => {
            if target_id == "flux3-klein-sd-edit-v1" {
                format!("Fill the grey area with {prompt}, the whole of it small enough to fit inside the area, with the surrounding scene continuing all around it. Keep everything else in the picture exactly the same.")
            } else {
                format!("Fill the grey area with {prompt}. Keep everything else in the picture exactly the same.")
            }
        }
        "replace" => {
            let target = if where_text.is_empty() {
                "the main object".to_string()
            } else {
                format!("the object{at}")
            };
            format!("Replace {target} completely with {prompt}, so that nothing of {target} remains, lit like the rest of the picture: the same direction, colour and softness of light, with matching shadows and reflections. Keep everything else in the picture exactly the same.")
        }
        "remove" => "Fill the grey area with only the background that continues around it: the same ground, floor, table, wall, plants or sky, matching texture, colour, perspective and lighting. Do not add any object, person, figure or item there. Keep everything else in the picture exactly the same.".to_string(),
        _ => prompt.to_string(),
    }
}

fn mask_plan(boxes: &[BoxSpec], prompt: &str) -> Result<(String, String), BoxError> {
    if boxes.iter().any(|item| item.intent == "move") {
        return Err(BoxError::new(
            "box_move_unavailable",
            "Move is not available for this model: it edits through a mask, which cannot carry a thing to a new place (FLUX.3 Klein can)",
        ));
    }
    let changing: Vec<&BoxSpec> = boxes.iter().filter(|item| item.intent != "keep").collect();
    if changing.is_empty() {
        return Err(BoxError::new(
            "invalid_box",
            "Keep boxes alone change nothing: no Add, Change or Remove box",
        ));
    }
    let intents: std::collections::HashSet<&str> =
        changing.iter().map(|item| item.intent.as_str()).collect();
    if intents.len() > 1 {
        return Err(BoxError::new(
            "box_mixed_intents",
            "This model makes one kind of edit at a time through a mask: one of Add, Change or Remove (plus Keep); FLUX.3 Klein takes mixed boxes",
        ));
    }
    let intent = *intents.iter().next().unwrap_or(&"add");
    let operation = match intent {
        "remove" => "remove",
        "change" => "replace",
        _ => "fill",
    };
    let mut text = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() && intent != "remove" {
        let mut seen = std::collections::HashSet::new();
        text = changing
            .iter()
            .filter_map(|item| {
                if item.desc.is_empty() || !seen.insert(item.desc.clone()) {
                    None
                } else {
                    Some(item.desc.clone())
                }
            })
            .collect::<Vec<_>>()
            .join(" and ");
    }
    if text.is_empty() && intent == "remove" {
        let mut seen = std::collections::HashSet::new();
        text = changing
            .iter()
            .filter_map(|item| {
                if item.desc.is_empty() || !seen.insert(item.desc.clone()) {
                    None
                } else {
                    Some(item.desc.clone())
                }
            })
            .collect::<Vec<_>>()
            .join(" and ");
    }
    Ok((operation.to_string(), text))
}

#[derive(Debug, Clone)]
struct TargetModel {
    family: String,
    variant: String,
    target_id: String,
    native: bool,
    grid: i64,
    intents: &'static [&'static str],
}

fn model_target(model: Option<&Value>) -> Result<TargetModel, BoxError> {
    let family = model
        .and_then(|value| value.get("family"))
        .and_then(Value::as_str)
        .unwrap_or("flux3-klein");
    let variant = model
        .and_then(|value| value.get("variant"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let (target_id, native, variant_default, grid, intents): (
        &str,
        bool,
        &str,
        i64,
        &'static [&'static str],
    ) = match family {
        "flux3-klein" => (
            "flux3-klein-box-edit-v1",
            true,
            "edit-distilled",
            16,
            &["add", "change", "move", "keep", "remove"],
        ),
        "flux2-klein" => (
            "flux2-klein-9b-kv-edit-v1",
            false,
            "edit-9b-kv",
            16,
            &["add", "keep"],
        ),
        "p-h3-image" => (
            "p-h3-image-lora-crop-edit-v1",
            false,
            "lora-edit",
            32,
            &["add", "keep"],
        ),
        "krea2" => (
            "krea2-edit-kroma-v1",
            false,
            "general-edit-v2",
            16,
            &["add", "keep"],
        ),
        _ => {
            return Err(BoxError::new(
                "edit_not_available",
                &format!("Box is not available for {family}"),
            ))
        }
    };
    Ok(TargetModel {
        family: family.to_string(),
        variant: if variant.is_empty() {
            variant_default.to_string()
        } else {
            variant.to_string()
        },
        target_id: target_id.to_string(),
        native,
        grid,
        intents,
    })
}

#[derive(Debug, Deserialize)]
pub struct BoxPromptBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    #[serde(default)]
    width: Option<u64>,
    #[serde(default)]
    height: Option<u64>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    boxes: Option<Vec<Value>>,
    #[serde(default)]
    model: Option<Value>,
    #[serde(default)]
    context_factor: Option<f64>,
}

fn invalid_project() -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(
            json!({"error": {"code": "invalid_project", "message": "Project request is invalid"}}),
        ),
    )
        .into_response()
}

pub async fn prompt(Json(body): Json<BoxPromptBody>) -> Response {
    if body.schema.as_deref() != Some("studio.image-box-prompt/1") {
        return invalid_project();
    }
    let Some(width) = body.width.filter(|width| (1..=16_384).contains(width)) else {
        return invalid_project();
    };
    let Some(height) = body.height.filter(|height| (1..=16_384).contains(height)) else {
        return invalid_project();
    };
    let prompt = body.prompt.unwrap_or_default();
    if prompt.chars().count() > 2000 {
        return invalid_project();
    }
    let factor = body.context_factor.unwrap_or(1.2);
    if !(1.0..=4.0).contains(&factor) {
        return invalid_project();
    }
    let size = (width, height);
    let target = match model_target(body.model.as_ref()) {
        Ok(target) => target,
        Err(error) => {
            return (StatusCode::UNPROCESSABLE_ENTITY, Json(error.body())).into_response()
        }
    };
    let Some(boxes_raw) = body.boxes else {
        return invalid_project();
    };
    if boxes_raw.is_empty() || boxes_raw.len() > MAX_BOXES {
        return invalid_project();
    }
    if body.model.as_ref().is_some_and(|model| !model.is_object()) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(
                BoxError::new(
                    "invalid_edit_request",
                    "The edit model choice is not readable",
                )
                .body(),
            ),
        )
            .into_response();
    }
    let boxes = match normalize_boxes(&boxes_raw, Some(size)) {
        Ok(boxes) => boxes,
        Err(error) => {
            return (StatusCode::UNPROCESSABLE_ENTITY, Json(error.body())).into_response()
        }
    };
    if !target.native && boxes.iter().any(|item| item.intent == "move") {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(
                BoxError::new(
                    "box_move_unavailable",
                    &format!(
                        "Move is not available for {} yet: it edits through a mask, which cannot carry a thing to a new place (FLUX.3 Klein can)",
                        target.family
                    ),
                )
                .body(),
            ),
        )
            .into_response();
    }
    if let Some(item) = boxes
        .iter()
        .find(|item| !target.intents.contains(&item.intent.as_str()))
    {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(
                BoxError::new(
                    "box_intent_unavailable",
                    &format!(
                        "{} in a box is not available for {}: it offers {} (and Keep); FLUX.3 Klein offers every intent",
                        capitalize(&item.intent),
                        target.family,
                        target
                            .intents
                            .iter()
                            .filter(|intent| **intent != "keep")
                            .map(|intent| capitalize(intent))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                )
                .body(),
            ),
        )
            .into_response();
    }
    let mut operation = "box".to_string();
    let mut final_prompt = prompt.clone();
    let instructions = if target.native {
        match compile_prompt(&prompt, &boxes, [0, 0, width as i64, height as i64]) {
            Ok(compiled) => compiled,
            Err(error) => {
                return (StatusCode::UNPROCESSABLE_ENTITY, Json(error.body())).into_response()
            }
        }
    } else {
        let (plan_operation, plan_prompt) = match mask_plan(&boxes, &prompt) {
            Ok(plan) => plan,
            Err(error) => {
                return (StatusCode::UNPROCESSABLE_ENTITY, Json(error.body())).into_response()
            }
        };
        operation = plan_operation.clone();
        if plan_operation == "replace" {
            final_prompt = format!(
                "{}. Keep everything else in the picture exactly the same.",
                plan_prompt.trim_end_matches('.')
            );
        } else {
            final_prompt = plan_prompt.clone();
        }
        Value::Null
    };
    let (mask_facts, crop_bbox) = if target.native {
        match region_mask_facts(&boxes, size) {
            Ok(facts) => (None, mask_bbox(&facts)),
            Err(error) => {
                return (StatusCode::UNPROCESSABLE_ENTITY, Json(error.body())).into_response()
            }
        }
    } else {
        let facts = match box_mask_facts(&boxes, size) {
            Ok(facts) => facts,
            Err(error) => {
                return (StatusCode::UNPROCESSABLE_ENTITY, Json(error.body())).into_response()
            }
        };
        (Some(facts.clone()), mask_bbox(&facts))
    };
    let cover_rect = cover(&boxes);
    let around = [
        crop_bbox[0].min(cover_rect[0]),
        crop_bbox[1].min(cover_rect[1]),
        (crop_bbox[0] + crop_bbox[2]).max(cover_rect[2]),
        (crop_bbox[1] + crop_bbox[3]).max(cover_rect[3]),
    ];
    let crop = crop_box(around, size, factor, MIN_CROP_SIDE, target.grid);
    let mut body = json!({
        "schema": "studio.image-box-prompt/1",
        "box_mode": if target.native { "native" } else { "mask" },
        "operation": operation,
        "model": {
            "family": target.family,
            "variant": target.variant,
            "target_id": target.target_id
        },
        "boxes": boxes.iter().map(|item| {
            let mut value = json!({
                "id": item.id,
                "intent": item.intent,
                "desc": item.desc,
                "bbox": item.bbox
            });
            if let Some(target) = item.target_bbox {
                value["target_bbox"] = json!(target);
            }
            value
        }).collect::<Vec<_>>(),
        "crop": crop
    });
    if target.native {
        let compiled = instructions;
        body["final_prompt"] = compiled["prompt"].clone();
        body["sentences"] = compiled["sentences"].clone();
        body["rows"] = compiled["rows"].clone();
    } else {
        let Some(facts) = mask_facts else {
            return invalid_project();
        };
        let where_text = where_phrase(mask_bbox(&facts), crop);
        let text = final_prompt.clone();
        body["prompt"] = Value::String(text.clone());
        let compiled = if operation == "replace" {
            text.clone()
        } else {
            instruction(&operation, &text, &where_text, "")
        };
        body["instruction"] = Value::String(compiled);
        body["mask"] = json!({
            "bbox": facts.bbox,
            "coverage_pct": facts.coverage_pct,
            "feather_px": facts.feather_px
        });
    }
    Json(body).into_response()
}

#[derive(Debug, Clone, Deserialize)]
struct BoxSource {
    #[serde(default)]
    image_producer_job_id: Option<String>,
    #[serde(default)]
    revision_id: Option<String>,
    #[serde(default, rename = "sha256")]
    _sha256: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct BoxFindBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    owner_scope: Option<String>,
    source: Option<BoxSource>,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    threshold: Option<f64>,
    #[serde(default)]
    max_boxes: Option<u64>,
    #[serde(default)]
    wait_ms: Option<u64>,
}

fn find_error(code: &str, message: &str) -> Value {
    json!({"error": {"code": code, "message": message}})
}

fn valid_job_id(value: &str) -> bool {
    value.len() == 39
        && value.starts_with("imgjob_")
        && value[7..]
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_revision_id(value: &str) -> bool {
    value.len() == 39
        && value.starts_with("imgrev_")
        && value[7..]
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn source_job_id(state: &AppState, owner_scope: &str, source: &BoxSource) -> Option<String> {
    if let Some(job_id) = source.image_producer_job_id.as_deref() {
        if valid_job_id(job_id) {
            return Some(job_id.to_string());
        }
        return None;
    }
    let revision_id = source
        .revision_id
        .as_deref()
        .filter(|value| valid_revision_id(value))?;
    for context in image_state::contexts(&state.layout.home, owner_scope).ok()? {
        for work in context
            .pointer("/state/works")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            for revision in work
                .get("saved_revisions")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if revision.get("revision_id").and_then(Value::as_str) != Some(revision_id) {
                    continue;
                }
                let job = revision
                    .pointer("/content/alternatives")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .find(|item| {
                        item.get("origin").and_then(Value::as_str) == Some("generated")
                            && item.get("material_id") == revision.get("selected_artifact")
                    })
                    .and_then(|item| item.get("producer_job_id").and_then(Value::as_str))
                    .and_then(|job_id| cineo_media::job(&state.layout.home, job_id));
                let summary = image_state::revision_summary(revision, job.as_ref());
                return summary
                    .get("image_producer_job_id")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
            }
        }
    }
    None
}

async fn detector_error(state: &AppState) -> Option<Value> {
    let origin = state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
    let client = cineo_generation::ComfyClient::new(&origin).ok()?;
    for class_name in [
        "LoadImage",
        "CheckpointLoaderSimple",
        "CLIPTextEncode",
        "SAM3_Detect",
        "PreviewAny",
    ] {
        let body = match client.object_info(class_name).await {
            Ok(body) => body,
            Err(error) if error.code == "unreachable" => {
                return Some(find_error("comfyui_unreachable", "ComfyUI is not running."))
            }
            Err(_) => {
                return Some(find_error("find_failed", "The find job failed"));
            }
        };
        if !body.get(class_name).is_some_and(Value::is_object) {
            return Some(find_error(
                "find_node_missing",
                &format!("ComfyUI has no {class_name} node"),
            ));
        }
    }
    let loader = client.object_info("CheckpointLoaderSimple").await.ok()?;
    let options = loader
        .pointer("/CheckpointLoaderSimple/input/required/ckpt_name")
        .and_then(|value| {
            value.as_array().and_then(|items| {
                items.first().and_then(Value::as_array).or_else(|| {
                    items
                        .get(1)
                        .and_then(|item| item.get("options"))
                        .and_then(Value::as_array)
                        .or_else(|| items.first().and_then(Value::as_array))
                })
            })
        })
        .cloned()
        .unwrap_or_default();
    if !options
        .iter()
        .any(|option| option.as_str() == Some("sam3.1_multiplex_fp16.safetensors"))
    {
        return Some(find_error(
            "find_model_missing",
            "ComfyUI has no sam3.1_multiplex_fp16.safetensors",
        ));
    }
    None
}

pub async fn find(State(state): State<Arc<AppState>>, Json(body): Json<BoxFindBody>) -> Response {
    if body.schema.as_deref() != Some("studio.image-box-find/1") {
        return invalid_project();
    }
    let Some(owner_scope) = body
        .owner_scope
        .filter(|scope| crate::valid_owner_scope(scope))
    else {
        return invalid_project();
    };
    let Some(source) = body.source else {
        return invalid_project();
    };
    if source
        .image_producer_job_id
        .as_deref()
        .is_some_and(|job_id| !valid_job_id(job_id))
        || source
            .revision_id
            .as_deref()
            .is_some_and(|revision| !valid_revision_id(revision))
        || source._sha256.as_deref().is_some_and(|sha| {
            sha.len() != 64
                || !sha
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
    {
        return invalid_project();
    }
    let Some(query) = body.query else {
        return invalid_project();
    };
    if query.trim().is_empty()
        || query.chars().count() > 120
        || query.chars().any(|ch| ch.is_control())
    {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(find_error(
                "invalid_find_request",
                "Find needs words for what to look for (up to 120 characters)",
            )),
        )
            .into_response();
    }
    let threshold = body.threshold.unwrap_or(0.4);
    if !(0.05..=0.95).contains(&threshold) || !threshold.is_finite() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(find_error(
                "invalid_find_request",
                "The threshold must be between 0.05 and 0.95",
            )),
        )
            .into_response();
    }
    let max_boxes = body.max_boxes.unwrap_or(8);
    if !(1..=16).contains(&max_boxes) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(find_error(
                "invalid_find_request",
                "Find answers 1 to 16 boxes",
            )),
        )
            .into_response();
    }
    let wait_ms = body.wait_ms.unwrap_or(0);
    if wait_ms > 20_000 {
        return invalid_project();
    }
    let Some(job_id) = source_job_id(&state, &owner_scope, &source) else {
        return (
            StatusCode::NOT_FOUND,
            Json(find_error("picture_unknown", "The picture is unknown")),
        )
            .into_response();
    };
    let Some(job) = cineo_media::job(&state.layout.home, &job_id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(find_error("picture_unknown", "The picture is unknown")),
        )
            .into_response();
    };
    if cineo_media::job_owner(&state.layout.home, &job).as_deref() != Some(owner_scope.as_str()) {
        return (
            StatusCode::NOT_FOUND,
            Json(find_error("picture_unknown", "The picture is unknown")),
        )
            .into_response();
    }
    if job.get("state").and_then(Value::as_str) != Some("published") {
        return (
            StatusCode::CONFLICT,
            Json(find_error(
                "picture_not_ready",
                "The picture is not ready yet",
            )),
        )
            .into_response();
    }
    let picture = cineo_media::picture(&state.layout.home, &job_id);
    let (sha256, width, height) = picture
        .map(|picture| (picture.sha256, picture.width, picture.height))
        .unwrap_or_else(|| (String::new(), 0, 0));
    let spec = json!({
        "query": query.split_whitespace().collect::<Vec<_>>().join(" "),
        "threshold": (threshold * 1000.0).round() / 1000.0,
        "max_boxes": max_boxes
    });
    let mut answer = json!({
        "schema": "studio.image-box-find/1",
        "owner_scope": owner_scope,
        "image_producer_job_id": job_id,
        "picture": {"sha256": sha256, "width": width, "height": height},
        "request": spec
    });
    if wait_ms == 0 {
        answer["state"] = Value::String("running".to_string());
        answer["elapsed_ms"] = Value::from(0);
        return Json(answer).into_response();
    }
    match detector_error(&state).await {
        Some(error) => {
            answer["state"] = Value::String("failed".to_string());
            answer["prompt_id"] = Value::Null;
            answer["error"] = error["error"].clone();
        }
        None => {
            answer["state"] = Value::String("failed".to_string());
            answer["prompt_id"] = Value::Null;
            answer["error"] = json!({"code": "find_failed", "message": "The find job failed"});
        }
    }
    Json(answer).into_response()
}
