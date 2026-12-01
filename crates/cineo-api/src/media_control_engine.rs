//! The ComfyUI side of the control extractors, ported from
//! `core/dashboard/control/extract.py`: the SDPose/RT-DETR, Depth Anything V2
//! and Canny graphs, the fail-closed node and model checks, the submit/history
//! wait and the TEMP `/view` fetch. Nothing here cancels or reorders the queue.

use std::path::Path;
use std::time::Duration;

use serde_json::{json, Map, Value};

use cineo_generation::ComfyClient;

pub(crate) const POSE_CHECKPOINT: &str = "sdpose_wholebody_fp16.safetensors";
pub(crate) const POSE_DETECTOR: &str = "rt_detr_v4-x-hgnet_fp16.safetensors";
pub(crate) const DEPTH_MODEL: &str = "depth_anything_v2_vitl.pth";
const CLIENT_ID: &str = "film-suite-control";
const HISTORY_TIMEOUT: Duration = Duration::from_secs(1800);
const POLL: Duration = Duration::from_secs(1);

/// A plain refusal: `code` is stable, `message` is the sentence the artist reads.
#[derive(Debug, Clone)]
pub(crate) struct ControlError {
    pub code: String,
    pub message: String,
}

impl ControlError {
    pub(crate) fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
        }
    }

    pub(crate) fn comfy_down() -> Self {
        Self::new("comfy_down", "ComfyUI is not running.")
    }

    pub(crate) fn node_missing(what: &str, names: &[String]) -> Self {
        Self::new(
            "node_missing",
            format!(
                "This install lacks the {what} nodes ({}).",
                names.join(", ")
            ),
        )
    }

    pub(crate) fn model_missing(what: &str, name: &str) -> Self {
        Self::new(
            "model_missing",
            format!("The {what} model is missing ({name})."),
        )
    }

    pub(crate) fn job_failed(what: &str, why: &str) -> Self {
        Self::new(
            "job_failed",
            format!("ComfyUI could not make the {what} layer: {why}"),
        )
    }
}

/// The source facts a graph needs, without the store's bookkeeping.
pub(crate) struct GraphSource<'a> {
    pub kind: &'a str,
    pub path: &'a Path,
    pub fps: f64,
    pub seconds: f64,
}

fn python_round(value: f64) -> i64 {
    value.round_ties_even() as i64
}

fn load_node(source: &GraphSource, range_in: Option<f64>, range_out: Option<f64>) -> Value {
    if source.kind == "image" {
        return json!({
            "class_type": "VHS_LoadImagePath",
            "inputs": {
                "image": source.path.to_string_lossy(),
                "custom_width": 0,
                "custom_height": 0
            }
        });
    }
    let start = range_in.unwrap_or(0.0);
    let end = range_out.unwrap_or(source.seconds);
    json!({
        "class_type": "VHS_LoadVideoPath",
        "inputs": {
            "video": source.path.to_string_lossy(),
            "force_rate": 0,
            "custom_width": 0,
            "custom_height": 0,
            "frame_load_cap": python_round((end - start) * source.fps).max(0),
            "skip_first_frames": python_round(start * source.fps).max(0),
            "select_every_nth": 1
        }
    })
}

fn out_node(source: &GraphSource, images: Value) -> Value {
    if source.kind == "image" {
        return json!({"class_type": "PreviewImage", "inputs": {"images": images}});
    }
    let frame_rate = if source.fps > 0.0 { source.fps } else { 24.0 };
    json!({
        "class_type": "VHS_VideoCombine",
        "inputs": {
            "images": images,
            "frame_rate": frame_rate,
            "loop_count": 0,
            "filename_prefix": "fs-ctrl/layer",
            "format": "video/h264-mp4",
            "pix_fmt": "yuv420p",
            "crf": 14,
            "save_metadata": false,
            "trim_to_audio": false,
            "pingpong": false,
            "save_output": false
        }
    })
}

/// The exact API graph of one engine-backed layer (`pose`, `depth`, `edges`).
pub(crate) fn comfy_graph(
    layer: &str,
    source: &GraphSource,
    range_in: Option<f64>,
    range_out: Option<f64>,
) -> Value {
    let mut graph = Map::new();
    graph.insert("1".to_string(), load_node(source, range_in, range_out));
    match layer {
        "pose" => {
            graph.insert(
                "3".to_string(),
                json!({
                    "class_type": "ResizeImageMaskNode",
                    "inputs": {
                        "input": ["1", 0],
                        "resize_type": "scale longer dimension",
                        "resize_type.longer_size": 1024,
                        "scale_method": "lanczos"
                    }
                }),
            );
            graph.insert(
                "4".to_string(),
                json!({
                    "class_type": "CheckpointLoaderSimple",
                    "inputs": {"ckpt_name": POSE_CHECKPOINT}
                }),
            );
            graph.insert(
                "5".to_string(),
                json!({
                    "class_type": "UNETLoader",
                    "inputs": {"unet_name": POSE_DETECTOR, "weight_dtype": "default"}
                }),
            );
            graph.insert(
                "6".to_string(),
                json!({
                    "class_type": "RTDETR_detect",
                    "inputs": {
                        "model": ["5", 0],
                        "image": ["3", 0],
                        "threshold": 0.5,
                        "class_name": "person",
                        "max_detections": 2
                    }
                }),
            );
            graph.insert(
                "7".to_string(),
                json!({
                    "class_type": "SDPoseKeypointExtractor",
                    "inputs": {
                        "model": ["4", 0],
                        "vae": ["4", 2],
                        "image": ["3", 0],
                        "batch_size": 16,
                        "bboxes": ["6", 0]
                    }
                }),
            );
            graph.insert(
                "2".to_string(),
                json!({
                    "class_type": "SDPoseDrawKeypoints",
                    "inputs": {
                        "keypoints": ["7", 0],
                        "draw_body": true,
                        "draw_hands": true,
                        "draw_face": true,
                        "draw_feet": true,
                        "stick_width": 4,
                        "face_point_size": 2,
                        "score_threshold": 0.51,
                        "draw_head": true
                    }
                }),
            );
            graph.insert(
                "8".to_string(),
                json!({
                    "class_type": "PreviewAny",
                    "inputs": {"source": ["7", 0]}
                }),
            );
        }
        "depth" => {
            let resolution = if source.kind == "video" { 512 } else { 1024 };
            graph.insert(
                "2".to_string(),
                json!({
                    "class_type": "DepthAnythingV2Preprocessor",
                    "inputs": {
                        "image": ["1", 0],
                        "ckpt_name": DEPTH_MODEL,
                        "resolution": resolution
                    }
                }),
            );
        }
        "edges" => {
            let resolution = if source.kind == "video" { 512 } else { 1024 };
            graph.insert(
                "2".to_string(),
                json!({
                    "class_type": "CannyEdgePreprocessor",
                    "inputs": {
                        "image": ["1", 0],
                        "low_threshold": 100,
                        "high_threshold": 200,
                        "resolution": resolution
                    }
                }),
            );
        }
        _ => return Value::Null,
    }
    graph.insert("9".to_string(), out_node(source, json!(["2", 0])));
    Value::Object(graph)
}

fn needed_nodes(layer: &str) -> Vec<&'static str> {
    match layer {
        "pose" => vec![
            "ResizeImageMaskNode",
            "CheckpointLoaderSimple",
            "UNETLoader",
            "RTDETR_detect",
            "SDPoseKeypointExtractor",
            "SDPoseDrawKeypoints",
            "PreviewAny",
        ],
        "depth" => vec!["DepthAnythingV2Preprocessor"],
        "edges" => vec!["CannyEdgePreprocessor"],
        _ => Vec::new(),
    }
}

fn node_words(layer: &str) -> &'static str {
    match layer {
        "pose" => "pose",
        "depth" => "depth",
        "edges" => "edge",
        _ => "control",
    }
}

const LOADER_NODES: [&str; 4] = [
    "VHS_LoadVideoPath",
    "VHS_LoadImagePath",
    "VHS_VideoCombine",
    "PreviewImage",
];

/// The model choices one input lists, in either `/object_info` encoding.
fn options(info: &Map<String, Value>, node: &str, key: &str) -> Vec<String> {
    let Some(input) = info.get(node).and_then(|value| value.get("input")) else {
        return Vec::new();
    };
    let required = input.get("required").and_then(Value::as_object);
    let optional = input.get("optional").and_then(Value::as_object);
    let spec = required
        .and_then(|values| values.get(key))
        .filter(|value| {
            !value.is_null() && value.as_array().is_none_or(|values| !values.is_empty())
        })
        .or_else(|| optional.and_then(|values| values.get(key)))
        .and_then(Value::as_array);
    let Some(spec) = spec else {
        return Vec::new();
    };
    let Some(first) = spec.first() else {
        return Vec::new();
    };
    if let Some(values) = first.as_array() {
        return values
            .iter()
            .filter_map(Value::as_str)
            .map(ToString::to_string)
            .collect();
    }
    if first.as_str() == Some("COMBO") {
        if let Some(values) = spec
            .get(1)
            .and_then(|value| value.get("options"))
            .and_then(Value::as_array)
        {
            return values
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect();
        }
    }
    Vec::new()
}

/// Fail closed before any submit: the nodes and the model files this layer needs.
pub(crate) async fn check_comfy(client: &ComfyClient, layer: &str) -> Result<(), ControlError> {
    let needed = needed_nodes(layer);
    let mut names = needed.clone();
    names.extend(LOADER_NODES);
    let mut missing: Vec<String> = Vec::new();
    let mut infos: Map<String, Value> = Map::new();
    for name in &names {
        match client.object_info(name).await {
            Ok(body) => {
                if let Some(info) = body.get(*name).filter(|value| value.is_object()) {
                    infos.insert((*name).to_string(), info.clone());
                } else {
                    missing.push((*name).to_string());
                }
            }
            Err(_) => return Err(ControlError::comfy_down()),
        }
    }
    if !missing.is_empty() {
        let what = if missing
            .iter()
            .any(|name| needed.iter().any(|needed| needed == name))
        {
            node_words(layer)
        } else {
            "video loader"
        };
        return Err(ControlError::node_missing(what, &missing));
    }
    if layer == "pose" {
        if !options(&infos, "CheckpointLoaderSimple", "ckpt_name")
            .iter()
            .any(|name| name == POSE_CHECKPOINT)
        {
            return Err(ControlError::model_missing("pose", POSE_CHECKPOINT));
        }
        if !options(&infos, "UNETLoader", "unet_name")
            .iter()
            .any(|name| name == POSE_DETECTOR)
        {
            return Err(ControlError::model_missing(
                "person detector",
                POSE_DETECTOR,
            ));
        }
    }
    if layer == "depth"
        && !options(&infos, "DepthAnythingV2Preprocessor", "ckpt_name")
            .iter()
            .any(|name| name == DEPTH_MODEL)
    {
        return Err(ControlError::model_missing("depth", DEPTH_MODEL));
    }
    Ok(())
}

fn short(value: &str) -> String {
    value.chars().take(200).collect()
}

/// Submit one graph (after reading the queue) and wait for its history. Never
/// cancels anything: a Stop lets the running prompt finish.
pub(crate) async fn run_comfy(client: &ComfyClient, graph: &Value) -> Result<Value, ControlError> {
    if client.queue().await.is_err() {
        return Err(ControlError::comfy_down());
    }
    let prompt_id = client.submit(graph, CLIENT_ID).await.map_err(|error| {
        if error.code == "unreachable" {
            ControlError::comfy_down()
        } else {
            ControlError::job_failed("control", &short(&error.message))
        }
    })?;
    let started = tokio::time::Instant::now();
    loop {
        let history = client.history(&prompt_id).await.map_err(|error| {
            if error.code == "unreachable" {
                ControlError::comfy_down()
            } else {
                ControlError::job_failed("control", &short(&error.message))
            }
        })?;
        if let Some(entry) = history.get(&prompt_id) {
            let status = entry.get("status").unwrap_or(&Value::Null);
            let status_str = status.get("status_str").and_then(Value::as_str);
            if status_str.is_some_and(|value| value != "success") {
                let why = status
                    .get("messages")
                    .and_then(Value::as_array)
                    .and_then(|messages| {
                        messages.iter().find_map(|message| {
                            let pair = message.as_array()?;
                            if pair.first()?.as_str()? != "execution_error" {
                                return None;
                            }
                            pair.get(1)?.get("exception_message")?.as_str()
                        })
                    })
                    .unwrap_or("it stopped with an error");
                return Err(ControlError::job_failed("control", &short(why.trim())));
            }
            if status
                .get("completed")
                .and_then(Value::as_bool)
                .unwrap_or(true)
            {
                return Ok(entry.clone());
            }
        }
        if started.elapsed() > HISTORY_TIMEOUT {
            return Err(ControlError::job_failed(
                "control",
                "it did not finish in 30 minutes (still in the ComfyUI queue)",
            ));
        }
        tokio::time::sleep(POLL).await;
    }
}

#[derive(Debug, Clone)]
pub(crate) struct OutputFile {
    pub filename: String,
    pub subfolder: String,
    pub kind: String,
}

impl OutputFile {
    pub(crate) fn reference(&self) -> Value {
        json!({
            "filename": self.filename,
            "subfolder": self.subfolder,
            "type": self.kind
        })
    }
}

/// The files and PreviewAny texts of one history entry.
pub(crate) fn outputs(entry: &Value) -> (Vec<OutputFile>, Vec<String>) {
    let mut files = Vec::new();
    let mut texts = Vec::new();
    let Some(nodes) = entry.get("outputs").and_then(Value::as_object) else {
        return (files, texts);
    };
    for node in nodes.values() {
        for key in ["gifs", "images", "videos"] {
            for reference in node
                .get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let Some(filename) = reference
                    .get("filename")
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty())
                else {
                    continue;
                };
                files.push(OutputFile {
                    filename: filename.to_string(),
                    subfolder: reference
                        .get("subfolder")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    kind: reference
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("temp")
                        .to_string(),
                });
            }
        }
        for text in node
            .get("text")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(text) = text.as_str() {
                texts.push(text.to_string());
            }
        }
    }
    (files, texts)
}

/// OpenPose-frame JSON -> per frame, per person, 18 points (x, y, conf) in 0..1.
pub(crate) type PeopleFrames = Vec<Vec<Vec<[f64; 3]>>>;

pub(crate) fn keypoint_people(value: &Value) -> PeopleFrames {
    let mut frames = Vec::new();
    for frame in value.as_array().into_iter().flatten() {
        let width = frame
            .get("canvas_width")
            .and_then(Value::as_f64)
            .filter(|value| *value != 0.0)
            .unwrap_or(1.0);
        let height = frame
            .get("canvas_height")
            .and_then(Value::as_f64)
            .filter(|value| *value != 0.0)
            .unwrap_or(1.0);
        let mut people = Vec::new();
        for person in frame
            .get("people")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let flat = person
                .get("pose_keypoints_2d")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut marks = Vec::new();
            let mut index = 0;
            while index + 2 < flat.len() {
                let x = flat[index].as_f64().unwrap_or(0.0) / width;
                let y = flat[index + 1].as_f64().unwrap_or(0.0) / height;
                let confidence = flat[index + 2].as_f64().unwrap_or(0.0);
                marks.push([x, y, confidence]);
                index += 3;
            }
            people.push(marks);
        }
        frames.push(people);
    }
    frames
}

pub(crate) fn people_from_keypoints(path: &Path) -> Option<PeopleFrames> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    Some(keypoint_people(&value))
}
