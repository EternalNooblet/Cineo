#![allow(clippy::result_large_err)]

//! `/api/image/export`: an owned picture (or a kept revision) becomes a file
//! in `<project>/exports/images/`. Ported from
//! `core/dashboard/generation/image_export.py` and
//! `core/dashboard/routes/image/export_1.py`: PNG 8/16, JPEG, WebP and TIFF
//! 8/16, the sRGB profile and the `studio.image-recipe/1` in the file when
//! metadata is on. Lossy WebP is not available in this build (the bundled
//! encoder is lossless only) and answers a finite refusal.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine as _;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use image::imageops::FilterType;
use image::{ImageEncoder, RgbImage, RgbaImage};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::AppState;

use crate::image_edit_source::{self, ImageEditSource};

const RECIPE_SCHEMA: &str = "studio.image-recipe/1";
const PNG_KEY: &str = "studio.image-recipe";
const XMP_NS: &str = "https://hermes-agent.nousresearch.com/ns/film-suite/1.0/";
const P3_REASON: &str = "Display P3 needs a P3 profile and a colour conversion; Pillow's colour engine here builds sRGB only";
const MAX_SIDE: u32 = 16_384;
const MAX_PIXELS: u64 = 16_384 * 8_192;
const RECIPE_MAX_BYTES: usize = 60_000;
const EXPORT_NAME_RE: &str = r"[^A-Za-z0-9._ -]+";
const NEEDS_PROJECT: &str = "No project open: exports go into a project's exports folder.";
const HAS_EDITS: &str = "The picture has edits that are not in the published picture. Export it from Edit (continuo_image_action export_edit writes it as shown), or send original=true for the unedited picture.";
const SRGB_ICC: &[u8] = &[
    0, 0, 2, 76, 108, 99, 109, 115, 4, 64, 0, 0, 109, 110, 116, 114, 82, 71, 66, 32, 88, 89, 90,
    32, 7, 234, 0, 12, 0, 1, 0, 16, 0, 39, 0, 43, 97, 99, 115, 112, 65, 80, 80, 76, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 246, 214, 0, 1, 0, 0, 0, 0, 211,
    45, 108, 99, 109, 115, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 11, 100, 101, 115, 99, 0, 0,
    1, 8, 0, 0, 0, 54, 99, 112, 114, 116, 0, 0, 1, 64, 0, 0, 0, 76, 119, 116, 112, 116, 0, 0, 1,
    140, 0, 0, 0, 20, 99, 104, 97, 100, 0, 0, 1, 160, 0, 0, 0, 44, 114, 88, 89, 90, 0, 0, 1, 204,
    0, 0, 0, 20, 98, 88, 89, 90, 0, 0, 1, 224, 0, 0, 0, 20, 103, 88, 89, 90, 0, 0, 1, 244, 0, 0, 0,
    20, 114, 84, 82, 67, 0, 0, 2, 8, 0, 0, 0, 32, 103, 84, 82, 67, 0, 0, 2, 8, 0, 0, 0, 32, 98, 84,
    82, 67, 0, 0, 2, 8, 0, 0, 0, 32, 99, 104, 114, 109, 0, 0, 2, 40, 0, 0, 0, 36, 109, 108, 117,
    99, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 12, 101, 110, 85, 83, 0, 0, 0, 26, 0, 0, 0, 28, 0, 115, 0,
    82, 0, 71, 0, 66, 0, 32, 0, 98, 0, 117, 0, 105, 0, 108, 0, 116, 0, 45, 0, 105, 0, 110, 0, 0,
    109, 108, 117, 99, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 12, 101, 110, 85, 83, 0, 0, 0, 48, 0, 0, 0,
    28, 0, 78, 0, 111, 0, 32, 0, 99, 0, 111, 0, 112, 0, 121, 0, 114, 0, 105, 0, 103, 0, 104, 0,
    116, 0, 44, 0, 32, 0, 117, 0, 115, 0, 101, 0, 32, 0, 102, 0, 114, 0, 101, 0, 101, 0, 108, 0,
    121, 88, 89, 90, 32, 0, 0, 0, 0, 0, 0, 246, 214, 0, 1, 0, 0, 0, 0, 211, 45, 115, 102, 51, 50,
    0, 0, 0, 0, 0, 1, 12, 66, 0, 0, 5, 222, 255, 255, 243, 37, 0, 0, 7, 147, 0, 0, 253, 144, 255,
    255, 251, 161, 255, 255, 253, 162, 0, 0, 3, 220, 0, 0, 192, 110, 88, 89, 90, 32, 0, 0, 0, 0, 0,
    0, 111, 160, 0, 0, 56, 245, 0, 0, 3, 144, 88, 89, 90, 32, 0, 0, 0, 0, 0, 0, 36, 159, 0, 0, 15,
    132, 0, 0, 182, 195, 88, 89, 90, 32, 0, 0, 0, 0, 0, 0, 98, 151, 0, 0, 183, 135, 0, 0, 24, 217,
    112, 97, 114, 97, 0, 0, 0, 0, 0, 3, 0, 0, 0, 2, 102, 102, 0, 0, 242, 167, 0, 0, 13, 89, 0, 0,
    19, 208, 0, 0, 10, 91, 99, 104, 114, 109, 0, 0, 0, 0, 0, 3, 0, 0, 0, 0, 163, 215, 0, 0, 84,
    123, 0, 0, 76, 205, 0, 0, 153, 154, 0, 0, 38, 102, 0, 0, 15, 92,
];

#[derive(Debug, Deserialize)]
pub struct ExportSizeBody {
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    value: Option<Value>,
}

#[derive(Debug, Deserialize)]
pub struct ExportPixelsBody {
    png_b64: String,
    sha256: String,
    #[serde(default)]
    recipe: Option<Value>,
}

#[derive(Debug, Deserialize)]
pub struct ExportBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    owner_scope: String,
    source: ImageEditSource,
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    bit_depth: Option<Value>,
    #[serde(default)]
    quality: Option<Value>,
    #[serde(default)]
    lossless: bool,
    #[serde(default)]
    size: Option<ExportSizeBody>,
    #[serde(default)]
    color_profile: Option<String>,
    #[serde(default)]
    metadata: Option<Value>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    pixels: Option<ExportPixelsBody>,
    #[serde(default)]
    original: bool,
}

struct Settings {
    format: String,
    bit_depth: u8,
    quality: Option<u8>,
    lossless: bool,
    color_profile: String,
    metadata: bool,
    size_mode: String,
    size_value: Value,
    width: u32,
    height: u32,
}

struct ExportError {
    code: &'static str,
    message: String,
}

fn export_error(code: &'static str, message: impl Into<String>) -> ExportError {
    ExportError {
        code,
        message: message.into(),
    }
}

fn format_spec(format: &str) -> Option<(&'static str, &'static [u8], bool, u8)> {
    match format {
        "png" => Some(("png", &[8, 16], false, 8)),
        "jpeg" => Some(("jpg", &[8], true, 8)),
        "webp" => Some(("webp", &[8], true, 8)),
        "tiff" => Some(("tif", &[8, 16], false, 16)),
        _ => None,
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(rows) => !rows.is_empty(),
        Value::Object(object) => !object.is_empty(),
    }
}

fn depth_message(format: &str, depths: &[u8]) -> String {
    format!(
        "{} is written at {} bit",
        format.to_uppercase(),
        depths
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" or ")
    )
}

fn normalize(body: &ExportBody, source_size: (u32, u32)) -> Result<Settings, ExportError> {
    let format = body.format.clone().unwrap_or_else(|| "png".to_string());
    let Some((_, depths, supports_quality, default_depth)) = format_spec(&format) else {
        return Err(export_error(
            "invalid_export",
            "The format is png, jpeg, webp or tiff",
        ));
    };
    let depth = match body.bit_depth.as_ref() {
        None => default_depth,
        Some(value) => {
            let Some(depth) = value.as_u64().filter(|depth| *depth <= 255) else {
                return Err(export_error(
                    "invalid_export",
                    depth_message(&format, depths),
                ));
            };
            if !depths.contains(&(depth as u8)) {
                return Err(export_error(
                    "invalid_export",
                    depth_message(&format, depths),
                ));
            }
            depth as u8
        }
    };
    let quality = if supports_quality {
        Some(match body.quality.as_ref() {
            None => 92,
            Some(value) => match value.as_u64().filter(|quality| (1..=100).contains(quality)) {
                Some(quality) => quality as u8,
                None => return Err(export_error("invalid_export", "Quality is 1 to 100")),
            },
        })
    } else {
        if body.quality.is_some() {
            return Err(export_error(
                "invalid_export",
                format!("{} has no quality setting", format.to_uppercase()),
            ));
        }
        None
    };
    if body.lossless && format != "webp" {
        return Err(export_error("invalid_export", "Lossless is a WebP choice"));
    }
    let profile = body
        .color_profile
        .clone()
        .unwrap_or_else(|| "srgb".to_string());
    if profile != "srgb" && profile != "display_p3" {
        return Err(export_error(
            "invalid_export",
            "The colour profile is srgb or display_p3",
        ));
    }
    if profile == "display_p3" {
        return Err(export_error("profile_unavailable", P3_REASON));
    }
    let metadata = match body.metadata.as_ref() {
        None => true,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err(export_error("invalid_export", "Metadata is on or off")),
    };
    let size_mode = body
        .size
        .as_ref()
        .and_then(|size| size.mode.clone())
        .unwrap_or_else(|| "original".to_string());
    let size_value = body
        .size
        .as_ref()
        .and_then(|size| size.value.clone())
        .unwrap_or(Value::Null);
    let (source_w, source_h) = (u64::from(source_size.0), u64::from(source_size.1));
    let (width, height) = match size_mode.as_str() {
        "original" => {
            if !size_value.is_null() {
                return Err(export_error(
                    "invalid_export",
                    "The original size takes no value",
                ));
            }
            (source_w, source_h)
        }
        "long_edge" => {
            let Some(value) = size_value.as_u64() else {
                return Err(export_error(
                    "invalid_export",
                    format!("The long edge is 16 to {MAX_SIDE} pixels"),
                ));
            };
            if !(16..=u64::from(MAX_SIDE)).contains(&value) {
                return Err(export_error(
                    "invalid_export",
                    format!("The long edge is 16 to {MAX_SIDE} pixels"),
                ));
            }
            let scale = value as f64 / source_w.max(source_h) as f64;
            if source_w >= source_h {
                (
                    value,
                    (source_h as f64 * scale).round_ties_even().max(1.0) as u64,
                )
            } else {
                (
                    (source_w as f64 * scale).round_ties_even().max(1.0) as u64,
                    value,
                )
            }
        }
        "percent" => {
            let Some(value) = size_value.as_f64() else {
                return Err(export_error("invalid_export", "The percent is 1 to 400"));
            };
            if !(1.0..=400.0).contains(&value) {
                return Err(export_error("invalid_export", "The percent is 1 to 400"));
            }
            (
                ((source_w as f64 * value / 100.0).round_ties_even() as u64).max(1),
                ((source_h as f64 * value / 100.0).round_ties_even() as u64).max(1),
            )
        }
        _ => {
            return Err(export_error(
                "invalid_export",
                "The size is original, long_edge or percent",
            ))
        }
    };
    if width > u64::from(MAX_SIDE) || height > u64::from(MAX_SIDE) || width * height > MAX_PIXELS {
        return Err(export_error(
            "export_too_large",
            format!("The exported picture would be {width} x {height}"),
        ));
    }
    if format == "webp" && !body.lossless {
        return Err(export_error(
            "export_unavailable",
            "Lossy WebP export is not available in this build; choose lossless",
        ));
    }
    Ok(Settings {
        format,
        bit_depth: depth,
        quality: if supports_quality && !body.lossless {
            quality
        } else {
            None
        },
        lossless: body.lossless,
        color_profile: profile,
        metadata,
        size_mode,
        size_value,
        width: width as u32,
        height: height as u32,
    })
}

fn value_or_null(value: Option<&Value>) -> Value {
    value.cloned().unwrap_or(Value::Null)
}

fn exported_parent(home: &Path, job: &Value) -> Option<String> {
    let effective = job
        .get("request_snapshot")
        .and_then(|snapshot| snapshot.get("effective_input"));
    for key in ["upscale", "compose"] {
        if let Some(source) = effective
            .and_then(|effective| effective.get(key))
            .and_then(|value| value.get("source_job_id"))
            .and_then(Value::as_str)
        {
            return cineo_media::job(home, source)
                .and_then(|source| source.get("artifact").cloned())
                .and_then(|artifact| artifact.get("artifact_sha256").cloned())
                .and_then(|sha| sha.as_str().map(ToString::to_string));
        }
    }
    effective
        .and_then(|effective| effective.get("edit"))
        .and_then(|edit| edit.get("source_sha256"))
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

fn recipe_for(job: &Value, parent_sha256: Option<&str>) -> Value {
    let snapshot = job
        .get("request_snapshot")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let artist = snapshot
        .get("artist_input")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let effective = snapshot
        .get("effective_input")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let operation = snapshot
        .get("operation")
        .and_then(Value::as_str)
        .unwrap_or("create");
    let artifact = job.get("artifact").cloned().unwrap_or_else(|| json!({}));
    let mut out = json!({
        "schema": RECIPE_SCHEMA,
        "suite": "Continuo",
        "operation": operation,
        "target_id": value_or_null(snapshot.get("target_id")),
        "prompt": value_or_null(artist.get("prompt")),
        "seed": value_or_null(artist.get("seed")),
        "width": value_or_null(artist.get("width")),
        "height": value_or_null(artist.get("height")),
        "picture_sha256": value_or_null(artifact.get("artifact_sha256")),
        "parent_sha256": parent_sha256,
        "model": Value::Null,
        "settings": {}
    });
    match operation {
        "workflow_create" | "workflow_edit" => {
            let workflow = effective
                .get("workflow")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let references: Vec<Value> = effective
                .get("owned_references")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|reference| {
                    json!({
                        "role": value_or_null(reference.get("role")),
                        "sha256": value_or_null(reference.get("sha256"))
                    })
                })
                .collect();
            out["settings"] = json!({
                "controls": value_or_null(workflow.get("controls")),
                "references": references
            });
            if let Some(sent_prompt) = job.get("sent_prompt") {
                out["settings"]["sent_prompt"] = sent_prompt.clone();
            }
            out["apply"] = json!({
                "route": "/projects/image-producer/workflow-submit",
                "target_id": value_or_null(snapshot.get("target_id")),
                "prompt": value_or_null(workflow.get("prompt")),
                "controls": value_or_null(workflow.get("controls"))
            });
        }
        "create" => {
            let spec = effective.get("render_spec").cloned();
            let files = spec
                .as_ref()
                .and_then(|spec| spec.get("files"))
                .cloned()
                .unwrap_or_else(|| {
                    json!({
                        "diffusion_model": value_or_null(effective.get("model")),
                        "text_encoder": value_or_null(effective.get("encoder")),
                        "vae": value_or_null(effective.get("vae"))
                    })
                });
            out["settings"] = json!({
                "render_spec": spec,
                "files": files,
                "steps": value_or_null(effective.get("steps")),
                "cfg": value_or_null(effective.get("cfg")),
                "sampler": value_or_null(effective.get("sampler")),
                "scheduler": value_or_null(effective.get("scheduler"))
            });
            out["model"] = files.get("diffusion_model").cloned().unwrap_or(Value::Null);
            out["apply"] = json!({
                "route": "/projects/image-producer/submit",
                "prompt": value_or_null(artist.get("prompt")),
                "render_spec": out["settings"]["render_spec"].clone()
            });
        }
        "edit" => {
            let edit = effective.get("edit").cloned().unwrap_or_else(|| json!({}));
            out["settings"] = json!({
                "operation": value_or_null(edit.get("operation")),
                "prompt": value_or_null(edit.get("prompt")),
                "target": value_or_null(edit.get("target")),
                "instruction_mode": value_or_null(edit.get("instruction_mode")),
                "prompt_enhancer": value_or_null(edit.get("prompt_enhancer")),
                "color_match": value_or_null(edit.get("color_match")),
                "context_factor": value_or_null(edit.get("context_factor")),
                "crop_box": value_or_null(edit.get("crop_box")),
                "mask_sha256": value_or_null(edit.get("mask_sha256")),
                "steps": value_or_null(effective.get("steps")),
                "cfg": value_or_null(effective.get("cfg")),
                "sampler": value_or_null(effective.get("sampler"))
            });
            out["model"] = value_or_null(effective.get("model"));
            out["parent_sha256"] = parent_sha256
                .map(ToString::to_string)
                .or_else(|| {
                    edit.get("source_sha256")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                })
                .map(Value::String)
                .unwrap_or(Value::Null);
        }
        "upscale" => {
            let up = effective
                .get("upscale")
                .cloned()
                .unwrap_or_else(|| json!({}));
            out["settings"] = json!({
                "mode": value_or_null(up.get("mode")),
                "factor": value_or_null(up.get("factor")),
                "long_edge": value_or_null(up.get("long_edge")),
                "tile_size": value_or_null(up.get("tile_size")),
                "tile_overlap": value_or_null(up.get("tile_overlap")),
                "color_correction": value_or_null(up.get("color_correction"))
            });
            out["model"] = up.get("model").cloned().unwrap_or(Value::Null);
            out["parent_sha256"] = parent_sha256
                .map(ToString::to_string)
                .or_else(|| {
                    up.get("source_sha256")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                })
                .map(Value::String)
                .unwrap_or(Value::Null);
        }
        "compose" => {
            let comp = effective
                .get("compose")
                .cloned()
                .unwrap_or_else(|| json!({}));
            out["settings"] = json!({
                "kind": value_or_null(comp.get("kind")),
                "recipe": value_or_null(comp.get("recipe"))
            });
        }
        "import" => {
            let imported = effective
                .get("imported")
                .cloned()
                .unwrap_or_else(|| json!({}));
            out["settings"] = json!({
                "file_name": value_or_null(imported.get("file_name")),
                "source_format": value_or_null(imported.get("source_format")),
                "bit_depth": value_or_null(imported.get("bit_depth")),
                "icc": value_or_null(imported.get("icc"))
            });
            out["parent_sha256"] = parent_sha256
                .map(ToString::to_string)
                .or_else(|| {
                    imported
                        .get("source_sha256")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                })
                .map(Value::String)
                .unwrap_or(Value::Null);
            out["prompt"] = Value::Null;
        }
        _ => {}
    }
    out
}

fn check_pixels(pixels: &ExportPixelsBody) -> Result<Vec<u8>, String> {
    let data = base64::engine::general_purpose::STANDARD
        .decode(pixels.png_b64.as_bytes())
        .map_err(|_| "pixels are not base64".to_string())?;
    if hex::encode(Sha256::digest(&data)) != pixels.sha256 {
        return Err("pixels do not match their sha256".to_string());
    }
    if !data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err("pixels are not a PNG".to_string());
    }
    Ok(data)
}

fn png_size(data: &[u8]) -> Option<(u32, u32)> {
    if data.len() < 24 || &data[12..16] != b"IHDR" {
        return None;
    }
    Some((
        u32::from_be_bytes([data[16], data[17], data[18], data[19]]),
        u32::from_be_bytes([data[20], data[21], data[22], data[23]]),
    ))
}

enum PixelData {
    Eight(Vec<u8>),
    Sixteen(Vec<u16>),
}

struct PixelImage {
    data: PixelData,
    width: u32,
    height: u32,
    channels: usize,
    alpha: bool,
}

fn load_pixels(data: &[u8], width: u32, height: u32, depth: u8) -> Option<PixelImage> {
    let decoded = image::load_from_memory_with_format(data, image::ImageFormat::Png).ok()?;
    let alpha = decoded.color().has_alpha();
    if depth == 8 {
        if alpha {
            let mut image = decoded.to_rgba8();
            if image.dimensions() != (width, height) {
                image = image::imageops::resize(&image, width, height, FilterType::Lanczos3);
            }
            return Some(PixelImage {
                data: PixelData::Eight(image.into_raw()),
                width,
                height,
                channels: 4,
                alpha: true,
            });
        }
        let mut image = decoded.to_rgb8();
        if image.dimensions() != (width, height) {
            image = image::imageops::resize(&image, width, height, FilterType::Lanczos3);
        }
        return Some(PixelImage {
            data: PixelData::Eight(image.into_raw()),
            width,
            height,
            channels: 3,
            alpha: false,
        });
    }
    let (original_w, original_h) = (decoded.width(), decoded.height());
    let (raw, channels) = if alpha {
        let image = decoded.to_rgba8();
        (image.into_raw(), 4)
    } else {
        let image = decoded.to_rgb8();
        (image.into_raw(), 3)
    };
    let samples: Vec<u16> = if (original_w, original_h) == (width, height) {
        raw.iter().map(|value| u16::from(*value) * 257).collect()
    } else if channels == 4 {
        let float = image::ImageBuffer::<image::Rgba<f32>, Vec<f32>>::from_fn(
            original_w,
            original_h,
            |x, y| {
                let index = ((y * original_w + x) * 4) as usize;
                image::Rgba([
                    f32::from(raw[index]),
                    f32::from(raw[index + 1]),
                    f32::from(raw[index + 2]),
                    f32::from(raw[index + 3]),
                ])
            },
        );
        let resized = image::imageops::resize(&float, width, height, FilterType::Lanczos3);
        resized
            .pixels()
            .flat_map(|pixel| {
                pixel.0.map(|value| {
                    (f64::from(value) * 257.0)
                        .round_ties_even()
                        .clamp(0.0, 65535.0) as u16
                })
            })
            .collect()
    } else {
        let float = image::ImageBuffer::<image::Rgb<f32>, Vec<f32>>::from_fn(
            original_w,
            original_h,
            |x, y| {
                let index = ((y * original_w + x) * 3) as usize;
                image::Rgb([
                    f32::from(raw[index]),
                    f32::from(raw[index + 1]),
                    f32::from(raw[index + 2]),
                ])
            },
        );
        let resized = image::imageops::resize(&float, width, height, FilterType::Lanczos3);
        resized
            .pixels()
            .flat_map(|pixel| {
                pixel.0.map(|value| {
                    (f64::from(value) * 257.0)
                        .round_ties_even()
                        .clamp(0.0, 65535.0) as u16
                })
            })
            .collect()
    };
    Some(PixelImage {
        data: PixelData::Sixteen(samples),
        width,
        height,
        channels,
        alpha,
    })
}

fn zlib(data: &[u8], level: u32) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::new(level));
    if encoder.write_all(data).is_err() {
        return Vec::new();
    }
    encoder.finish().unwrap_or_default()
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    let mut crc_input = Vec::with_capacity(4 + body.len());
    crc_input.extend_from_slice(kind);
    crc_input.extend_from_slice(body);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
}

fn encode_png(pixels: &PixelImage, recipe: Option<&str>) -> Vec<u8> {
    let row_len = pixels.width as usize * pixels.channels;
    let mut raw = Vec::new();
    match &pixels.data {
        PixelData::Eight(bytes) => {
            for row in 0..pixels.height as usize {
                raw.push(0);
                raw.extend_from_slice(&bytes[row * row_len..(row + 1) * row_len]);
            }
        }
        PixelData::Sixteen(samples) => {
            for row in 0..pixels.height as usize {
                raw.push(0);
                for sample in &samples[row * row_len..(row + 1) * row_len] {
                    raw.extend_from_slice(&sample.to_be_bytes());
                }
            }
        }
    }
    let depth = match pixels.data {
        PixelData::Eight(_) => 8u8,
        PixelData::Sixteen(_) => 16u8,
    };
    let mut out = Vec::new();
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&pixels.width.to_be_bytes());
    ihdr.extend_from_slice(&pixels.height.to_be_bytes());
    ihdr.extend_from_slice(&[depth, if pixels.alpha { 6 } else { 2 }, 0, 0, 0]);
    png_chunk(&mut out, b"IHDR", &ihdr);
    let mut iccp = b"sRGB\x00\x00".to_vec();
    iccp.extend_from_slice(&zlib(SRGB_ICC, 9));
    png_chunk(&mut out, b"iCCP", &iccp);
    if let Some(recipe) = recipe {
        let mut itxt = PNG_KEY.as_bytes().to_vec();
        itxt.extend_from_slice(b"\x00\x01\x00\x00\x00");
        itxt.extend_from_slice(&zlib(recipe.as_bytes(), 9));
        png_chunk(&mut out, b"iTXt", &itxt);
    }
    png_chunk(&mut out, b"IDAT", &zlib(&raw, 6));
    png_chunk(&mut out, b"IEND", &[]);
    out
}

fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn xmp_packet(recipe: &str) -> Vec<u8> {
    format!(
        "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\
         <x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
         <rdf:Description rdf:about=\"\" xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" xmlns:filmsuite=\"{XMP_NS}\" \
         xmp:CreatorTool=\"Continuo\"><filmsuite:recipe>{}</filmsuite:recipe></rdf:Description></rdf:RDF>\
         </x:xmpmeta><?xpacket end=\"w\"?>",
        html_escape(recipe)
    )
    .into_bytes()
}

fn push_jpeg_segment(out: &mut Vec<u8>, marker: u8, payload: &[u8]) {
    out.push(0xFF);
    out.push(marker);
    out.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(payload);
}

fn encode_jpeg(pixels: &PixelImage, quality: u8, xmp: Option<&[u8]>) -> Option<Vec<u8>> {
    let PixelData::Eight(data) = &pixels.data else {
        return None;
    };
    let image = if pixels.alpha {
        flatten_on_white(data, pixels.width, pixels.height)?
    } else {
        RgbImage::from_raw(pixels.width, pixels.height, data.clone())?
    };
    let mut encoded = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut encoded, quality)
        .write_image(
            image.as_raw(),
            pixels.width,
            pixels.height,
            image::ExtendedColorType::Rgb8,
        )
        .ok()?;
    if encoded.len() < 2 || encoded[..2] != [0xFF, 0xD8] {
        return None;
    }
    let mut payload = b"ICC_PROFILE\x00\x01\x01".to_vec();
    payload.extend_from_slice(SRGB_ICC);
    let mut out = encoded[..2].to_vec();
    push_jpeg_segment(&mut out, 0xE2, &payload);
    if let Some(xmp) = xmp {
        let mut payload = b"http://ns.adobe.com/xap/1.0/\x00".to_vec();
        payload.extend_from_slice(xmp);
        if payload.len() + 2 <= u16::MAX as usize {
            push_jpeg_segment(&mut out, 0xE1, &payload);
        }
    }
    out.extend_from_slice(&encoded[2..]);
    Some(out)
}

fn flatten_on_white(data: &[u8], width: u32, height: u32) -> Option<RgbImage> {
    let source = RgbaImage::from_raw(width, height, data.to_vec())?;
    let mut out = RgbImage::new(width, height);
    for (x, y, pixel) in source.enumerate_pixels() {
        let alpha = u16::from(pixel[3]);
        let blend = |channel: u8| -> u8 {
            ((u16::from(channel) * alpha + 255 * (255 - alpha) + 127) / 255) as u8
        };
        out.put_pixel(
            x,
            y,
            image::Rgb([blend(pixel[0]), blend(pixel[1]), blend(pixel[2])]),
        );
    }
    Some(out)
}

fn push_riff_chunk(out: &mut Vec<u8>, fourcc: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(fourcc);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    if payload.len() % 2 == 1 {
        out.push(0);
    }
}

fn encode_webp_lossless(pixels: &PixelImage, xmp: Option<&[u8]>) -> Option<Vec<u8>> {
    let PixelData::Eight(data) = &pixels.data else {
        return None;
    };
    let mut encoded = Vec::new();
    let color = if pixels.alpha {
        image::ExtendedColorType::Rgba8
    } else {
        image::ExtendedColorType::Rgb8
    };
    image::codecs::webp::WebPEncoder::new_lossless(&mut encoded)
        .write_image(data, pixels.width, pixels.height, color)
        .ok()?;
    if encoded.len() < 12 || &encoded[..4] != b"RIFF" || &encoded[8..12] != b"WEBP" {
        return None;
    }
    let mut out = encoded[..12].to_vec();
    out.extend_from_slice(&encoded[12..]);
    push_riff_chunk(&mut out, b"ICCP", SRGB_ICC);
    if let Some(xmp) = xmp {
        push_riff_chunk(&mut out, b"XMP ", xmp);
    }
    let size = (out.len() - 8) as u32;
    out[4..8].copy_from_slice(&size.to_le_bytes());
    Some(out)
}

enum TagValue {
    Short(u16),
    Long(u32),
    Bytes(Vec<u8>),
    Strip,
}

struct Tag {
    tag: u16,
    kind: u16,
    count: u32,
    value: TagValue,
}

fn le16(value: u16) -> [u8; 2] {
    value.to_le_bytes()
}

fn le32(value: u32) -> [u8; 4] {
    value.to_le_bytes()
}

fn tiff_bytes(pixels: &PixelImage) -> Vec<u8> {
    match &pixels.data {
        PixelData::Eight(data) => data.clone(),
        PixelData::Sixteen(samples) => samples
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect(),
    }
}

fn encode_tiff(pixels: &PixelImage, xmp: Option<&[u8]>) -> Vec<u8> {
    let (height, width) = (pixels.height, pixels.width);
    let channels = pixels.channels as u16;
    let depth = match pixels.data {
        PixelData::Eight(_) => 8u16,
        PixelData::Sixteen(_) => 16u16,
    };
    let strip = zlib(&tiff_bytes(pixels), 6);
    let software = b"Continuo\x00";
    let bits: Vec<u8> = (0..channels).flat_map(|_| le16(depth)).collect();
    let sample_format: Vec<u8> = (0..channels).flat_map(|_| le16(1)).collect();
    let mut entries = vec![
        Tag {
            tag: 256,
            kind: 4,
            count: 1,
            value: TagValue::Long(width),
        },
        Tag {
            tag: 257,
            kind: 4,
            count: 1,
            value: TagValue::Long(height),
        },
        Tag {
            tag: 258,
            kind: 3,
            count: u32::from(channels),
            value: TagValue::Bytes(bits),
        },
        Tag {
            tag: 259,
            kind: 3,
            count: 1,
            value: TagValue::Short(8),
        },
        Tag {
            tag: 262,
            kind: 3,
            count: 1,
            value: TagValue::Short(2),
        },
        Tag {
            tag: 273,
            kind: 4,
            count: 1,
            value: TagValue::Strip,
        },
        Tag {
            tag: 274,
            kind: 3,
            count: 1,
            value: TagValue::Short(1),
        },
        Tag {
            tag: 277,
            kind: 3,
            count: 1,
            value: TagValue::Short(channels),
        },
        Tag {
            tag: 278,
            kind: 4,
            count: 1,
            value: TagValue::Long(height),
        },
        Tag {
            tag: 279,
            kind: 4,
            count: 1,
            value: TagValue::Long(strip.len() as u32),
        },
        Tag {
            tag: 282,
            kind: 5,
            count: 1,
            value: TagValue::Bytes([72u32.to_le_bytes(), 1u32.to_le_bytes()].concat()),
        },
        Tag {
            tag: 283,
            kind: 5,
            count: 1,
            value: TagValue::Bytes([72u32.to_le_bytes(), 1u32.to_le_bytes()].concat()),
        },
        Tag {
            tag: 284,
            kind: 3,
            count: 1,
            value: TagValue::Short(1),
        },
        Tag {
            tag: 296,
            kind: 3,
            count: 1,
            value: TagValue::Short(2),
        },
        Tag {
            tag: 305,
            kind: 2,
            count: software.len() as u32,
            value: TagValue::Bytes(software.to_vec()),
        },
        Tag {
            tag: 339,
            kind: 3,
            count: u32::from(channels),
            value: TagValue::Bytes(sample_format),
        },
    ];
    if pixels.alpha {
        entries.push(Tag {
            tag: 338,
            kind: 3,
            count: 1,
            value: TagValue::Short(2),
        });
    }
    if let Some(xmp) = xmp {
        entries.push(Tag {
            tag: 700,
            kind: 1,
            count: xmp.len() as u32,
            value: TagValue::Bytes(xmp.to_vec()),
        });
    }
    entries.push(Tag {
        tag: 34675,
        kind: 7,
        count: SRGB_ICC.len() as u32,
        value: TagValue::Bytes(SRGB_ICC.to_vec()),
    });
    entries.sort_by_key(|entry| entry.tag);
    let ifd_size = 2 + 12 * entries.len() as u32 + 4;
    let data_at = 8 + ifd_size;
    let mut blobs: Vec<u8> = Vec::new();
    let mut packed: Vec<(u16, u16, u32, [u8; 4], bool)> = Vec::new();
    for entry in &entries {
        let (field, strip) = match &entry.value {
            TagValue::Short(value) => {
                let mut field = [0u8; 4];
                field[..2].copy_from_slice(&le16(*value));
                (field, false)
            }
            TagValue::Long(value) => (le32(*value), false),
            TagValue::Strip => ([0u8; 4], true),
            TagValue::Bytes(bytes) if bytes.len() <= 4 => {
                let mut field = [0u8; 4];
                field[..bytes.len()].copy_from_slice(bytes);
                (field, false)
            }
            TagValue::Bytes(bytes) => {
                let offset = data_at + blobs.len() as u32;
                blobs.extend_from_slice(bytes);
                if blobs.len() % 2 == 1 {
                    blobs.push(0);
                }
                (le32(offset), false)
            }
        };
        packed.push((entry.tag, entry.kind, entry.count, field, strip));
    }
    let strip_at = data_at + blobs.len() as u32;
    let mut ifd = Vec::new();
    ifd.extend_from_slice(&le16(entries.len() as u16));
    for (tag, kind, count, mut field, strip) in packed {
        if strip {
            field = le32(strip_at);
        }
        ifd.extend_from_slice(&le16(tag));
        ifd.extend_from_slice(&le16(kind));
        ifd.extend_from_slice(&le32(count));
        ifd.extend_from_slice(&field);
    }
    ifd.extend_from_slice(&le32(0));
    let mut out = b"II*\x00".to_vec();
    out.extend_from_slice(&le32(8));
    out.extend_from_slice(&ifd);
    out.extend_from_slice(&blobs);
    out.extend_from_slice(&strip);
    out
}

struct Made {
    data: Vec<u8>,
    width: u32,
    height: u32,
    alpha: bool,
    bit_depth: u8,
    metadata: bool,
    warnings: Vec<String>,
}

fn encode(
    source_png: &[u8],
    settings: &Settings,
    recipe: Option<&Value>,
) -> Result<Made, ExportError> {
    let pixels = load_pixels(
        source_png,
        settings.width,
        settings.height,
        settings.bit_depth,
    )
    .ok_or_else(|| export_error("invalid_picture", "The picture is not a PNG"))?;
    let text = if settings.metadata {
        recipe.map(image_edit_source::canonical)
    } else {
        None
    };
    if let Some(text) = text.as_ref() {
        if text.len() > RECIPE_MAX_BYTES {
            return Err(export_error(
                "recipe_too_large",
                "The recipe is too large to embed; export with metadata off",
            ));
        }
    }
    let mut warnings = Vec::new();
    let data = match settings.format.as_str() {
        "png" => encode_png(&pixels, text.as_deref()),
        "tiff" => encode_tiff(&pixels, text.as_deref().map(xmp_packet).as_deref()),
        "jpeg" => {
            if pixels.alpha {
                warnings.push(
                    "alpha_flattened: JPEG has no transparency; flattened on white".to_string(),
                );
            }
            encode_jpeg(
                &pixels,
                settings.quality.unwrap_or(92),
                text.as_deref().map(xmp_packet).as_deref(),
            )
            .ok_or_else(|| export_error("invalid_export", "The picture could not be encoded"))?
        }
        "webp" => encode_webp_lossless(&pixels, text.as_deref().map(xmp_packet).as_deref())
            .ok_or_else(|| export_error("invalid_export", "The picture could not be encoded"))?,
        _ => return Err(export_error("invalid_export", "The format is unknown")),
    };
    Ok(Made {
        data,
        width: settings.width,
        height: settings.height,
        alpha: pixels.alpha && settings.format != "jpeg",
        bit_depth: settings.bit_depth,
        metadata: text.is_some(),
        warnings,
    })
}

fn project_directory(state: &AppState, owner_scope: &str) -> Result<PathBuf, Response> {
    let Some(project_id) = owner_scope.strip_prefix("film_owner:") else {
        return Err(export_failure(
            StatusCode::CONFLICT,
            "export_needs_project",
            NEEDS_PROJECT,
        ));
    };
    if project_id == "scratch" {
        return Err(export_failure(
            StatusCode::CONFLICT,
            "export_needs_project",
            NEEDS_PROJECT,
        ));
    }
    let directory =
        cineo_store::project::find_recent(&state.layout.home, project_id).map_err(|error| {
            export_failure(
                StatusCode::NOT_FOUND,
                if error.code == "project_not_found" {
                    "project_not_found"
                } else {
                    "project_unavailable"
                },
                &error.message,
            )
        })?;
    cineo_store::project::read_project(&directory, Some(project_id)).map_err(|error| {
        export_failure(
            StatusCode::CONFLICT,
            if error.code == "project_invalid" {
                "project_scope_mismatch"
            } else {
                "project_unavailable"
            },
            &error.message,
        )
    })?;
    std::fs::canonicalize(&directory).map_err(|_| {
        export_failure(
            StatusCode::NOT_FOUND,
            "project_not_found",
            "Project not found",
        )
    })
}

fn export_failure(status: StatusCode, code: &str, message: &str) -> Response {
    image_edit_source::failure(status, code, message)
}

fn export_write(directory: &Path, file_name: &str, data: &[u8]) -> Result<String, Response> {
    let mut folder = directory.to_path_buf();
    for part in ["exports", "images"] {
        folder = folder.join(part);
        match std::fs::symlink_metadata(&folder) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.is_dir() {
                    return Err(export_failure(
                        StatusCode::CONFLICT,
                        "export_unavailable",
                        &format!("{part} is not a plain folder"),
                    ));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&folder).map_err(|_| {
                    export_failure(
                        StatusCode::CONFLICT,
                        "export_unavailable",
                        "The export folder could not be created",
                    )
                })?;
                let metadata = std::fs::symlink_metadata(&folder).map_err(|_| {
                    export_failure(
                        StatusCode::CONFLICT,
                        "export_unavailable",
                        "The export folder is unavailable",
                    )
                })?;
                if metadata.file_type().is_symlink() || !metadata.is_dir() {
                    return Err(export_failure(
                        StatusCode::CONFLICT,
                        "export_unavailable",
                        &format!("{part} is not a plain folder"),
                    ));
                }
            }
            Err(_) => {
                return Err(export_failure(
                    StatusCode::CONFLICT,
                    "export_unavailable",
                    "The export folder is unavailable",
                ))
            }
        }
    }
    let (stem, extension) = match file_name.rfind('.') {
        Some(index) => (&file_name[..index], &file_name[index + 1..]),
        None => (file_name, ""),
    };
    for number in 1..1000 {
        let name = if number == 1 {
            file_name.to_string()
        } else if extension.is_empty() {
            format!("{stem}-{number}")
        } else {
            format!("{stem}-{number}.{extension}")
        };
        let target = folder.join(&name);
        if std::fs::symlink_metadata(&target).is_ok() {
            continue;
        }
        let temporary = folder.join(format!(".cineo-export-{}-{number}.tmp", std::process::id()));
        if std::fs::write(&temporary, data).is_err() {
            return Err(export_failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "export_unavailable",
                "The picture could not be written",
            ));
        }
        let linked = std::fs::hard_link(&temporary, &target);
        let _ = std::fs::remove_file(&temporary);
        match linked {
            Ok(()) => return Ok(format!("exports/images/{name}")),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => {
                return Err(export_failure(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "export_unavailable",
                    "The picture could not be written",
                ))
            }
        }
    }
    Err(export_failure(
        StatusCode::CONFLICT,
        "export_unavailable",
        "no free file name",
    ))
}

fn saved_develop(state: &AppState, owner_scope: &str, sha256: &str) -> bool {
    let Ok(directory) = project_directory(state, owner_scope) else {
        return false;
    };
    let Ok(value) = cineo_media::edits::read(
        &state.layout.home,
        owner_scope,
        Some(&directory),
        Some(&[sha256.to_string()]),
    ) else {
        return false;
    };
    value
        .pointer(&format!("/pictures/{sha256}/develop"))
        .is_some_and(truthy)
}

fn safe_name(raw: &str) -> String {
    let pattern = regex::Regex::new(EXPORT_NAME_RE).expect("export name pattern");
    let cleaned = pattern.replace_all(raw, "-");
    let trimmed = cleaned.trim_matches(|ch| ch == ' ' || ch == '.' || ch == '-');
    trimmed.chars().take(80).collect()
}

pub async fn export(State(state): State<Arc<AppState>>, Json(body): Json<ExportBody>) -> Response {
    if body.schema.as_deref() != Some("studio.image-export-request/1")
        || !crate::valid_owner_scope(&body.owner_scope)
        || body
            .source
            .image_producer_job_id
            .as_deref()
            .is_some_and(|id| !image_edit_source::valid_job_id(id))
        || body
            .source
            .revision_id
            .as_deref()
            .is_some_and(|id| !image_edit_source::valid_revision_id(id))
        || body
            .source
            .sha256
            .as_deref()
            .is_some_and(|sha| !image_edit_source::valid_sha256(sha))
        || body
            .name
            .as_deref()
            .is_some_and(|name| name.chars().count() > 100)
        || body.pixels.as_ref().is_some_and(|pixels| {
            pixels.png_b64.len() < 8
                || pixels.png_b64.len() > 96 * 1024 * 1024
                || !image_edit_source::valid_sha256(&pixels.sha256)
                || pixels
                    .recipe
                    .as_ref()
                    .is_some_and(|recipe| !recipe.is_object())
        })
    {
        return export_failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_export",
            "The export request is invalid",
        );
    }
    let Some(project_id) = body.owner_scope.strip_prefix("film_owner:") else {
        return export_failure(StatusCode::CONFLICT, "export_needs_project", NEEDS_PROJECT);
    };
    if project_id == "scratch" {
        return export_failure(StatusCode::CONFLICT, "export_needs_project", NEEDS_PROJECT);
    }
    let source =
        match image_edit_source::resolve(&state.layout.home, &body.owner_scope, &body.source) {
            Ok(source) => source,
            Err(error) => return image_edit_source::source_response(error),
        };
    let Some(artifact_sha) = source
        .artifact
        .get("artifact_sha256")
        .and_then(Value::as_str)
        .map(ToString::to_string)
    else {
        return export_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "image_state_unavailable",
            "Image state is unavailable",
        );
    };
    let Some(artifact_width) = source.artifact.get("width").and_then(Value::as_u64) else {
        return export_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "image_state_unavailable",
            "Image state is unavailable",
        );
    };
    let Some(artifact_height) = source.artifact.get("height").and_then(Value::as_u64) else {
        return export_failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "image_state_unavailable",
            "Image state is unavailable",
        );
    };
    let mut settings = match normalize(&body, (artifact_width as u32, artifact_height as u32)) {
        Ok(settings) => settings,
        Err(error) => {
            return export_failure(StatusCode::UNPROCESSABLE_ENTITY, error.code, &error.message)
        }
    };
    let mut recipe = recipe_for(
        &source.job,
        exported_parent(&state.layout.home, &source.job).as_deref(),
    );
    if let Some(revision_id) = body.source.revision_id.as_deref() {
        recipe["revision_id"] = Value::String(revision_id.to_string());
    }
    let mut shown_png = None;
    if let Some(pixels) = body.pixels.as_ref().filter(|_| !body.original) {
        let data = match check_pixels(pixels) {
            Ok(data) => data,
            Err(message) => {
                return export_failure(StatusCode::UNPROCESSABLE_ENTITY, "invalid_pixels", &message)
            }
        };
        let shown_size = png_size(&data).unwrap_or((settings.width, settings.height));
        if shown_size != (settings.width, settings.height) {
            settings = match normalize(&body, shown_size) {
                Ok(settings) => settings,
                Err(error) => {
                    return export_failure(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        error.code,
                        &error.message,
                    )
                }
            };
        }
        let mut edit = json!({"sha256": pixels.sha256});
        if let Some(recipe_object) = pixels.recipe.as_ref().and_then(Value::as_object) {
            for (key, value) in recipe_object {
                if key != "sha256" {
                    edit[key] = value.clone();
                }
            }
        }
        recipe["edit"] = edit;
        shown_png = Some(data);
    } else if !body.original && saved_develop(&state, &body.owner_scope, &artifact_sha) {
        return export_failure(StatusCode::CONFLICT, "export_has_edits", HAS_EDITS);
    }
    recipe["export"] = json!({
        "format": settings.format,
        "bit_depth": settings.bit_depth,
        "quality": settings.quality,
        "lossless": settings.lossless,
        "color_profile": settings.color_profile,
        "size": {"mode": settings.size_mode, "value": settings.size_value},
        "width": settings.width,
        "height": settings.height
    });
    let shown = shown_png.is_some();
    let source_png = match shown_png {
        Some(data) => data,
        None => match cineo_media::read_picture(&state.layout.home, &source.job_id) {
            Some(data) => data,
            None => {
                return export_failure(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "image_state_unavailable",
                    "Image state is unavailable",
                )
            }
        },
    };
    let made = match encode(
        &source_png,
        &settings,
        if settings.metadata {
            Some(&recipe)
        } else {
            None
        },
    ) {
        Ok(made) => made,
        Err(error) => {
            return export_failure(StatusCode::UNPROCESSABLE_ENTITY, error.code, &error.message)
        }
    };
    let stem = safe_name(body.name.as_deref().unwrap_or(""));
    let stem = if stem.is_empty() {
        format!("picture-{}", &artifact_sha[..8.min(artifact_sha.len())])
    } else {
        stem
    };
    let extension = format_spec(&settings.format)
        .map(|(extension, _, _, _)| extension)
        .unwrap_or("png");
    let file_name = format!("{stem}-{}x{}.{extension}", settings.width, settings.height);
    let Some(project_id) = body.owner_scope.strip_prefix("film_owner:") else {
        return export_failure(StatusCode::CONFLICT, "export_needs_project", NEEDS_PROJECT);
    };
    let directory = match project_directory(&state, &body.owner_scope) {
        Ok(directory) => directory,
        Err(response) => return response,
    };
    if cineo_store::project::read_project(&directory, Some(project_id)).is_err() {
        return export_failure(
            StatusCode::CONFLICT,
            "project_scope_mismatch",
            "the picture belongs to another project",
        );
    }
    let relative = match export_write(&directory, &file_name, &made.data) {
        Ok(relative) => relative,
        Err(response) => return response,
    };
    let result_sha = hex::encode(Sha256::digest(&made.data));
    Json(json!({
        "schema": "studio.image-export-result/1",
        "owner_scope": body.owner_scope,
        "file": relative,
        "bytes": made.data.len(),
        "sha256": result_sha,
        "format": settings.format,
        "bit_depth": made.bit_depth,
        "width": made.width,
        "height": made.height,
        "icc": "sRGB built-in",
        "alpha": made.alpha,
        "metadata": made.metadata,
        "recipe": if made.metadata { recipe } else { Value::Null },
        "warnings": made.warnings,
        "source": {"image_producer_job_id": source.job_id, "sha256": artifact_sha},
        "shown": shown
    }))
    .into_response()
}
