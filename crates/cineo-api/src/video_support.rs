//! `/api/generation/video-step/support`: whether one concrete request fits a
//! chain-capable video target.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::State;
use axum::Json;
use serde_json::{json, Map, Value};

use crate::AppState;

const IMAGE_SUFFIXES: &[&str] = &["png", "jpg", "jpeg", "webp", "tif", "tiff"];
const VIDEO_SUFFIXES: &[&str] = &["mp4", "mov", "webm", "mkv", "avi", "m4v"];
const MIN_CLIP_FRAMES: i64 = 5;

fn py_round(value: f64) -> f64 {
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

fn effective_frames(seconds: i64, fps: i64, modulus: i64, remainder: i64) -> i64 {
    let base = (seconds * fps).max(5);
    base + ((remainder - base).rem_euclid(modulus.max(1)))
}

fn suffix(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn confined(source: &str, roots: &[String], prepared: Option<&Path>) -> Result<PathBuf, String> {
    let path = std::fs::canonicalize(source).map_err(|_| "missing".to_string())?;
    let prepared = prepared.and_then(|path| std::fs::canonicalize(path).ok());
    let allowed = roots.iter().any(|root| {
        cineo_store::roots::canonical(root)
            .map(|root| path.starts_with(root))
            .unwrap_or(false)
    }) || prepared.as_ref().is_some_and(|root| path.starts_with(root));
    if !allowed {
        return Err("outside".to_string());
    }
    if !path.is_file() {
        return Err("missing".to_string());
    }
    Ok(path)
}

fn file_reasons(
    what: &str,
    value: Option<&Value>,
    suffixes: &[&str],
    roots: &[String],
    prepared: Option<&Path>,
) -> Vec<String> {
    let Some(value) = value
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
    else {
        return vec![format!("{what} needs a source file.")];
    };
    let name = Path::new(value)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(value);
    if !suffixes.contains(&suffix(value).as_str()) {
        return vec![format!(
            "{what}: {name} is not one of {}.",
            suffixes.join(", ")
        )];
    }
    if roots.is_empty() {
        return vec![format!(
            "{what}: no approved folders were given, so {name} cannot be read."
        )];
    }
    match confined(value, roots, prepared) {
        Ok(_) => Vec::new(),
        Err(kind) if kind == "missing" => vec![format!("{what}: {name} is missing.")],
        Err(_) => vec![format!("{what}: {name} is outside the approved folders.")],
    }
}

fn control_default(target: &Value, id: &str) -> Option<Value> {
    target
        .get("controls")
        .and_then(Value::as_array)
        .and_then(|controls| {
            controls
                .iter()
                .find(|control| control.get("id").and_then(Value::as_str) == Some(id))
        })
        .and_then(|control| control.get("default"))
        .cloned()
}

fn canvas(aspect: &str, megapixels: f64) -> Option<(i64, i64)> {
    let (width_text, height_text) = aspect.split_once(':')?;
    let ratio = width_text.trim().parse::<f64>().ok()?
        / height_text.split_whitespace().next()?.parse::<f64>().ok()?;
    if !ratio.is_finite() || ratio <= 0.0 {
        return None;
    }
    let short_edge = if megapixels >= 0.98 {
        768.0
    } else {
        768.0 * (0.4_f64 / 0.98).sqrt()
    };
    let (mut width, mut height) = if ratio >= 1.0 {
        (short_edge * ratio, short_edge)
    } else {
        (short_edge, short_edge / ratio)
    };
    let cap = (768.0 * 1344.0) * (short_edge / 768.0).powi(2);
    if width * height > cap {
        let scale = (cap / (width * height)).sqrt();
        width *= scale;
        height *= scale;
    }
    Some((
        (py_round(width / 32.0) * 32.0).max(32.0) as i64,
        (py_round(height / 32.0) * 32.0).max(32.0) as i64,
    ))
}

fn finite_number(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite())
}

fn integer(value: Option<&Value>) -> Option<i64> {
    value.and_then(Value::as_i64)
}

pub async fn support(
    State(state): State<Arc<AppState>>,
    Json(request): Json<Value>,
) -> Json<Value> {
    let prepared = cineo_store::roots::state_root(&state.layout.home, "prepared")
        .ok()
        .map(|root| root.join("prepared"));
    Json(support_body(&request, prepared.as_deref()))
}

/// The same answer for a caller that already holds the request body (the
/// shot-chain plan and shoot routes).
pub(crate) fn support_body(request: &Value, prepared: Option<&Path>) -> Value {
    let mut reasons: Vec<String> = Vec::new();
    let mut effective = Map::new();
    effective.insert("effective_frames".to_string(), Value::Null);
    effective.insert("fps".to_string(), Value::Null);
    effective.insert("width".to_string(), Value::Null);
    effective.insert("height".to_string(), Value::Null);
    effective.insert("keyframes".to_string(), json!([]));
    effective.insert("motion_guide".to_string(), Value::Null);

    let target_id = request
        .get("target_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let steps = cineo_contracts::video_steps();
    let Some(step) = steps.as_array().and_then(|steps| {
        steps
            .iter()
            .find(|step| step.get("id").and_then(Value::as_str) == Some(target_id))
    }) else {
        return json!({
            "supported": false,
            "reasons": [format!("The video step {target_id:?} is unknown or cannot run a shot chain.")],
            "effective": effective
        });
    };
    let grid = step.get("frame_grid").cloned().unwrap_or_else(|| json!({}));
    let fps = grid.get("fps").and_then(Value::as_i64).unwrap_or(24);
    let min_seconds = grid.get("min_seconds").and_then(Value::as_i64).unwrap_or(4);
    let max_seconds = grid
        .get("max_seconds")
        .and_then(Value::as_i64)
        .unwrap_or(15);
    let modulus = grid.get("modulus").and_then(Value::as_i64).unwrap_or(1);
    let remainder = grid.get("remainder").and_then(Value::as_i64).unwrap_or(0);
    effective.insert("fps".to_string(), json!(fps));

    let catalog = cineo_contracts::generation_catalog();
    let target = catalog
        .get("providers")
        .and_then(Value::as_array)
        .and_then(|providers| providers.first())
        .and_then(|provider| provider.get("targets"))
        .and_then(Value::as_array)
        .and_then(|targets| {
            targets
                .iter()
                .find(|target| target.get("id").and_then(Value::as_str) == Some(target_id))
        });
    if let Some(target) = target {
        let aspect = control_default(target, "aspect_ratio")
            .and_then(|value| value.as_str().map(ToString::to_string));
        let megapixels = control_default(target, "megapixels")
            .and_then(|value| value.as_f64())
            .unwrap_or(1.0);
        if let Some(aspect) = aspect {
            if let Some((width, height)) = canvas(&aspect, megapixels) {
                effective.insert("width".to_string(), json!(width));
                effective.insert("height".to_string(), json!(height));
            }
        }
    }

    let roots: Vec<String> = request
        .get("approved_roots")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(ToString::to_string)
        .collect();

    let duration = request
        .get("duration_seconds")
        .filter(|value| !value.is_null());
    let wanted_frames = request.get("frames").filter(|value| !value.is_null());
    let mut frames: Option<i64> = None;
    if duration.is_some() == wanted_frames.is_some() {
        reasons.push("Length needs exactly one of duration_seconds or frames.".to_string());
    } else if let Some(seconds) = integer(duration) {
        if seconds < min_seconds || seconds > max_seconds {
            reasons.push(format!(
                "duration_seconds must be a whole number from {min_seconds} to {max_seconds}."
            ));
        } else {
            frames = Some(effective_frames(seconds, fps, modulus, remainder));
        }
    } else if duration.is_some() {
        reasons.push(format!(
            "duration_seconds must be a whole number from {min_seconds} to {max_seconds}."
        ));
    } else if let Some(wanted) = integer(wanted_frames) {
        let allowed: Vec<i64> = (min_seconds..=max_seconds)
            .map(|seconds| effective_frames(seconds, fps, modulus, remainder))
            .collect();
        if !allowed.contains(&wanted) {
            let listed = allowed
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            reasons.push(format!(
                "frames {wanted} is not on this step's frame grid; it renders one of {listed} frames."
            ));
        } else {
            frames = Some(wanted);
        }
    } else if wanted_frames.is_some() {
        reasons.push(
            "frames is not on this step's frame grid; pick one from the video-steps manifest."
                .to_string(),
        );
    }
    effective.insert(
        "effective_frames".to_string(),
        frames.map(Value::from).unwrap_or(Value::Null),
    );

    let max_keyframes = step
        .get("keyframes")
        .and_then(|keyframes| keyframes.get("max"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let keyframes = request
        .get("keyframes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if keyframes.len() as i64 > max_keyframes {
        reasons.push(format!(
            "This step takes at most {max_keyframes} keyframes; {} were given.",
            keyframes.len()
        ));
    }
    let mut seen: std::collections::HashMap<i64, usize> = std::collections::HashMap::new();
    let mut effective_keyframes = Vec::new();
    for (index, entry) in keyframes.iter().enumerate() {
        let number = index + 1;
        let Some(entry) = entry.as_object() else {
            reasons.push(format!(
                "Keyframe {number} must be an object with frame or seconds and source."
            ));
            continue;
        };
        let frame_value = entry.get("frame").filter(|value| !value.is_null());
        let seconds_value = entry.get("seconds").filter(|value| !value.is_null());
        let mut requested = Map::new();
        let mut resolved = None;
        if frame_value.is_some() == seconds_value.is_some() {
            reasons.push(format!(
                "Keyframe {number}: needs exactly one of frame or seconds."
            ));
            for key in ["frame", "seconds"] {
                if let Some(value) = entry.get(key).filter(|value| !value.is_null()) {
                    requested.insert(key.to_string(), value.clone());
                }
            }
        } else if let Some(frame) = frame_value {
            requested.insert("frame".to_string(), frame.clone());
            if let Some(frame) = frame.as_i64() {
                resolved = Some(frame);
            } else {
                reasons.push(format!("Keyframe {number}: frame must be a whole number."));
            }
        } else if let Some(seconds) = seconds_value {
            requested.insert("seconds".to_string(), seconds.clone());
            match finite_number(Some(seconds)) {
                Some(seconds) if seconds >= 0.0 => {
                    let exact = seconds * fps as f64;
                    if (exact - py_round(exact)).abs() > 1e-6 {
                        reasons.push(format!(
                            "Keyframe {number}: {seconds} s lies between two frames at {fps} fps (frames {} and {}).",
                            exact.floor() as i64,
                            exact.ceil() as i64
                        ));
                    } else {
                        resolved = Some(py_round(exact) as i64);
                    }
                }
                _ => reasons.push(format!(
                    "Keyframe {number}: seconds must be a number from 0."
                )),
            }
        }
        if let (Some(resolved), Some(frames)) = (resolved, frames) {
            if resolved < 0 || resolved > frames - 1 {
                reasons.push(format!(
                    "Keyframe {number}: frame {resolved} is outside the shot; this shot has frames 0 to {}.",
                    frames - 1
                ));
            }
        }
        if let Some(resolved) = resolved {
            if let Some(first) = seen.get(&resolved) {
                reasons.push(format!(
                    "Keyframes {} and {number}: two keyframes on frame {resolved}; one frame takes one picture.",
                    first + 1
                ));
            } else {
                seen.insert(resolved, index);
            }
        }
        reasons.extend(file_reasons(
            &format!("Keyframe {number}"),
            entry.get("source"),
            IMAGE_SUFFIXES,
            &roots,
            prepared,
        ));
        effective_keyframes.push(json!({
            "requested": requested,
            "resolved_frame": resolved
        }));
    }
    effective.insert("keyframes".to_string(), Value::Array(effective_keyframes));

    if let Some(guide) = request.get("motion_guide").filter(|value| !value.is_null()) {
        if !guide.is_object() {
            reasons.push(
                "motion_guide must be an object with source and offset_frame, or null.".to_string(),
            );
        } else if step.get("motion_guide").is_none_or(Value::is_null) {
            reasons.push(format!(
                "{} takes no motion guide.",
                step.get("label")
                    .and_then(Value::as_str)
                    .unwrap_or("This step")
            ));
        } else {
            let offset = guide
                .get("offset_frame")
                .cloned()
                .unwrap_or_else(|| json!(0));
            match offset.as_i64() {
                Some(0) => {}
                Some(offset) if offset > 0 => reasons.push(format!(
                    "This step reads the guide from its first frame; offset_frame {offset} is not possible; the shot starts at the guide's frame 0."
                )),
                _ => reasons.push(
                    "The guide's offset_frame must be a whole number from 0.".to_string(),
                ),
            }
            let problems = file_reasons(
                "The guide",
                guide.get("source"),
                VIDEO_SUFFIXES,
                &roots,
                prepared,
            );
            reasons.extend(problems.clone());
            if problems.is_empty() {
                let source = guide.get("source").and_then(Value::as_str).unwrap_or("");
                if let Ok(path) = confined(source, &roots, prepared) {
                    match cineo_media::probe::probe_video(&path) {
                        Ok(facts) => {
                            let frames_in = facts
                                .get("frame_count")
                                .and_then(Value::as_u64)
                                .unwrap_or(0) as i64;
                            let fps_in = facts.get("fps").and_then(Value::as_f64).unwrap_or(0.0);
                            if fps_in <= 0.0 {
                                reasons
                                    .push("The guide clip cannot be read as a video.".to_string());
                            } else {
                                let available =
                                    (frames_in as f64 * fps as f64 / fps_in + 1e-9).floor() as i64;
                                let mut action = if (fps_in - fps as f64).abs() > 1e-3 {
                                    "resample"
                                } else {
                                    "exact"
                                };
                                if let Some(frames) = frames {
                                    if available < frames {
                                        reasons.push(format!(
                                            "The guide has {frames_in} frames at {} fps ({available} shot frames); the shot needs {frames}.", fps_in
                                        ));
                                    } else if action == "exact" && frames_in > frames {
                                        action = "cut";
                                    }
                                    if frames_in < MIN_CLIP_FRAMES {
                                        reasons.push(format!(
                                            "The guide must have at least {MIN_CLIP_FRAMES} frames."
                                        ));
                                    }
                                }
                                effective.insert(
                                    "motion_guide".to_string(),
                                    json!({
                                        "frames_in": frames_in,
                                        "fps_in": (fps_in * 1000.0).round() / 1000.0,
                                        "frames_used": frames,
                                        "action": action
                                    }),
                                );
                            }
                        }
                        Err(_) => {
                            reasons.push("The guide clip cannot be read as a video.".to_string())
                        }
                    }
                }
            }
        }
    }
    json!({
        "supported": reasons.is_empty(),
        "reasons": reasons,
        "effective": effective
    })
}
