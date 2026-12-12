//! The model-agnostic image edit contract (`studio.image-edit-request/1`).
//!
//! Ported from `core/dashboard/generation/image_edit_contract.py`: the
//! operations and per-family pins, request normalisation, crop/work math,
//! instruction templates, ids and the capability declarations. Pure: no
//! engine and no image decoding.

use std::sync::OnceLock;

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

pub const REQUEST_SCHEMA: &str = "studio.image-edit-request/1";
pub const RESULT_SCHEMA: &str = "studio.image-edit-result/1";
pub const OPERATION_SCHEMA: &str = "studio.image-edit-operation/1";
pub const CAPABILITIES_SCHEMA: &str = "studio.image-edit-capabilities/1";
pub const SNAPSHOT_EDIT_SCHEMA: &str = "studio.image-edit-snapshot/1";

pub const OPERATIONS_WIRED: [&str; 7] = [
    "fill", "replace", "remove", "restyle", "outpaint", "relight", "box",
];
pub const OPERATIONS_DECLARED: [&str; 5] = [
    "control",
    "upscale",
    "move",
    "replace_character",
    "remove_background",
];
pub const MAX_VARIANTS: u64 = 4;
pub const MAX_PROMPT: usize = 2000;
pub const MAX_REFERENCES: usize = 9;
pub const CONTEXT_FACTOR_DEFAULT: f64 = 1.2;
pub const CONTEXT_FACTOR_MIN: f64 = 1.0;
pub const CONTEXT_FACTOR_MAX: f64 = 4.0;
pub const MIN_CROP_SIDE: i64 = 512;
pub const SEED_MAX: u64 = 18_446_744_073_709_551_615 - MAX_VARIANTS;
pub const OUTPAINT_MARGIN_FACTOR: i64 = 2;
pub const OUTPAINT_CANVAS_MAX_SIDE: i64 = 16_384;
pub const OUTPAINT_CANVAS_MAX_PIXELS: i64 = 67_108_864;
pub const OUTPAINT_CONTEXT_FACTOR: f64 = 2.0;
pub const OUTPAINT_BAND_FRACTION: f64 = 0.02;
pub const SEAM_OPERATIONS: [&str; 3] = ["fill", "replace", "remove"];
pub const MATTE_OPERATIONS: [&str; 1] = ["restyle"];
pub const REFERENCE_ROLES: [&str; 10] = [
    "identity",
    "outfit",
    "object",
    "style",
    "location",
    "pose",
    "depth",
    "lineart",
    "subject",
    "reference",
];
pub const OUTPAINT_COLOR_MATCH_TARGETS: [&str; 1] = ["flux3-klein-sd-edit-v1"];
pub const FILL_INSIDE_TARGETS: [&str; 1] = ["flux3-klein-sd-edit-v1"];
pub const KREA_LOOK_TARGET_ID: &str = "krea2-edit-turbo-v1";

pub const LIGHT_MATCH: &str = "lit like the rest of the picture: the same direction, colour and softness of light, with matching shadows and reflections";
pub const LIGHT_BACKLIT: &str = "with the light source directly behind it like everything else in the picture: it is a dark, almost black silhouette against the bright background, its sides facing us in deep shadow as dark as the other silhouettes in the picture, its own colours only faintly visible, a thin warm rim of light along its top edges, and a long dark reflection of it on the water below, broken into the same horizontal ripples as the other reflections on the water";
pub const FILL_INSIDE: &str = "the whole of it small enough to fit inside the area, with the surrounding scene continuing all around it";
pub const REMOVE_BACKGROUND_INSTRUCTION: &str = "The background continues seamlessly: the same ground, water, sky, walls and buildings, with the same light, colour, texture and perspective; nothing else is there.";
pub const SKY_DEFAULTS: [(&str, i64); 8] = [
    ("shift_edge", 2),
    ("fade_edge", 1),
    ("brightness", 0),
    ("temperature", 0),
    ("lighting", 50),
    ("color", 50),
    ("haze", 40),
    ("reflect", 70),
];

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct EditRequestError {
    pub code: String,
    pub message: String,
    pub hint: Option<String>,
}

impl EditRequestError {
    pub fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
            hint: None,
        }
    }

    pub fn with_hint(code: &str, message: &str, hint: &str) -> Self {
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

pub struct Sampling {
    pub steps: u64,
    pub cfg: f64,
    pub sampler: &'static str,
    pub scheduler: &'static str,
    pub denoise: f64,
    pub lora_strength: f64,
}

pub struct Files {
    pub diffusion_model: &'static str,
    pub text_encoder: &'static str,
    pub vae: &'static str,
    pub lora: Option<&'static str>,
    pub prompt_enhancer: Option<&'static str>,
}

pub struct Target {
    pub id: &'static str,
    pub family: &'static str,
    pub variant: &'static str,
    pub grid: i64,
    pub work_resolution: i64,
    pub fill_remove_on: Option<&'static str>,
    pub capability_sha: &'static str,
    pub graph_sha: &'static str,
    pub sampling: Sampling,
    pub files: Files,
}

const QWEN_SAMPLING: Sampling = Sampling {
    steps: 12,
    cfg: 1.5,
    sampler: "er_sde",
    scheduler: "beta",
    denoise: 1.0,
    lora_strength: 1.0,
};
const FLUX3_SAMPLING: Sampling = Sampling {
    steps: 16,
    cfg: 1.0,
    sampler: "euler",
    scheduler: "simple",
    denoise: 1.0,
    lora_strength: 0.0,
};
const FLUX2_SAMPLING: Sampling = Sampling {
    steps: 4,
    cfg: 1.0,
    sampler: "euler",
    scheduler: "flux2",
    denoise: 1.0,
    lora_strength: 0.0,
};
const PH3_SAMPLING: Sampling = Sampling {
    steps: 8,
    cfg: 1.0,
    sampler: "euler",
    scheduler: "manual_sigmas",
    denoise: 1.0,
    lora_strength: 1.0,
};
const KREA_SAMPLING: Sampling = Sampling {
    steps: 8,
    cfg: 1.0,
    sampler: "euler",
    scheduler: "simple",
    denoise: 1.0,
    lora_strength: 1.0,
};

pub const TARGETS: [Target; 7] = [
    Target {
        id: "qwen-image-2.1-edit-pe-v3",
        family: "qwen-image-2.1",
        variant: "edit-pe-v3",
        grid: 32,
        work_resolution: 1024,
        fill_remove_on: None,
        capability_sha: "632c313962fb25100064975a7595059d2ea0832dede0f18c4462186404c67dd0",
        graph_sha: "bdb7cf1acd5cef4c10c13ade7958bacbd42adcbf035354bfdd5633fdbaf982f1",
        sampling: QWEN_SAMPLING,
        files: Files {
            diffusion_model: "qwen_image_2.1_int8_convrot.safetensors",
            text_encoder: "qwen3vl_8b_int8_convrot.safetensors",
            vae: "qwen_image_2.1_vae_bf16.safetensors",
            lora: Some("p_qwen_image_2.1_8step_v0.1.safetensors"),
            prompt_enhancer: Some("qwen3.5_9b_qwen_image_2.1_pe_i2i.int8_convrot.safetensors"),
        },
    },
    Target {
        id: "flux3-klein-sd-edit-v1",
        family: "flux3-klein",
        variant: "edit-distilled",
        grid: 16,
        work_resolution: 1024,
        fill_remove_on: None,
        capability_sha: "8b27a9d8d72eab2d0f569399a6a4193b574b7532436f5b373f625353de9fac72",
        graph_sha: "67d4d505fb9ebf37c886ebe851dc6f55c080a7cf4f7b512f30810fe57e66e9b9",
        sampling: FLUX3_SAMPLING,
        files: Files {
            diffusion_model: "flux3_image_klein_sd_int8_convrot.safetensors",
            text_encoder: "qwen3vl_4b_int8_convrot.safetensors",
            vae: "flux2-vae.safetensors",
            lora: None,
            prompt_enhancer: Some("qwen3.5_9b_flux3_prompt_upsampler_int8_convrot.safetensors"),
        },
    },
    Target {
        id: "flux2-klein-9b-kv-edit-v1",
        family: "flux2-klein",
        variant: "edit-9b-kv",
        grid: 16,
        work_resolution: 1024,
        fill_remove_on: Some("original"),
        capability_sha: "8a401f8d37d51f66ce00241040e9f6a7ea7e5778b80c67d72415587f2b9560f5",
        graph_sha: "7f2ab1757c7cc36378b01a65f266d78d8015f99d095b62f5cb96e2034231b245",
        sampling: FLUX2_SAMPLING,
        files: Files {
            diffusion_model: "flux-2-klein-9b-kv-fp8.safetensors",
            text_encoder: "qwen_3_8b_fp8mixed.safetensors",
            vae: "flux2-vae.safetensors",
            lora: None,
            prompt_enhancer: None,
        },
    },
    Target {
        id: "flux3-klein-box-edit-v1",
        family: "flux3-klein",
        variant: "edit-distilled",
        grid: 16,
        work_resolution: 1024,
        fill_remove_on: None,
        capability_sha: "220ace0e90353862cb43297838a2cd7dd3116a9f6c48c78d5ebdb8f31111ad86",
        graph_sha: "66da2ca8109a145ef1c5996d6e927e51d929dd583a9cc20c34666b6bdb18aee6",
        sampling: FLUX3_SAMPLING,
        files: Files {
            diffusion_model: "flux3_image_klein_sd_int8_convrot.safetensors",
            text_encoder: "qwen3vl_4b_int8_convrot.safetensors",
            vae: "flux2-vae.safetensors",
            lora: None,
            prompt_enhancer: None,
        },
    },
    Target {
        id: "p-h3-image-lora-crop-edit-v1",
        family: "p-h3-image",
        variant: "lora-edit",
        grid: 32,
        work_resolution: 2048,
        fill_remove_on: Some("original"),
        capability_sha: "e764e5fa7897842d09dc994f71a9db38960a15387c61bbbda392c6678f52bec9",
        graph_sha: "6753056a8d63ac6b249e1001a883ab462b2c8f8aa842d62d1ecc93fc730446d8",
        sampling: PH3_SAMPLING,
        files: Files {
            diffusion_model: "minimax_h3_fl2va_pruned_int8_convrot.safetensors",
            text_encoder: "p-h3-image_text_encoder_int8_convrot.safetensors",
            vae: "p-h3-image_vae_int8_convrot.safetensors",
            lora: Some("p-h3-image_lora_bf16.safetensors"),
            prompt_enhancer: None,
        },
    },
    Target {
        id: "krea2-edit-kroma-v1",
        family: "krea2",
        variant: "general-edit-v2",
        grid: 16,
        work_resolution: 1024,
        fill_remove_on: None,
        capability_sha: "900c3691a1bef4ec4c48a3c013685ab5eb6ad57def2712c2b77220791f23a644",
        graph_sha: "b240bd96ff434341354f8b702a17b538d031fb7509a474657a2343a4b1f195c6",
        sampling: KREA_SAMPLING,
        files: Files {
            diffusion_model: "kroma-v0.3.1-turbo-opd-int8-convrot.safetensors",
            text_encoder: "qwen3vl_4b_fp8_scaled.safetensors",
            vae: "qwen_image_vae.safetensors",
            lora: Some("krea2\\krea2_general_edit_v2.safetensors"),
            prompt_enhancer: None,
        },
    },
    Target {
        id: "krea2-edit-turbo-v1",
        family: "krea2",
        variant: "general-edit-v2",
        grid: 16,
        work_resolution: 1024,
        fill_remove_on: None,
        capability_sha: "360d4e412eecc74218e8269c9e550c0de5f0c9622db0a89eee6fd56d936f68bd",
        graph_sha: "68c9e62705b0b3018d7dfd9e91ebc09013df24cb8fa7044a99012bf8cbe6ffe3",
        sampling: KREA_SAMPLING,
        files: Files {
            diffusion_model: "krea2_turbo_int8_convrot.safetensors",
            text_encoder: "qwen3vl_4b_fp8_scaled.safetensors",
            vae: "qwen_image_vae.safetensors",
            lora: Some("krea2\\krea2_general_edit_v2.safetensors"),
            prompt_enhancer: None,
        },
    },
];

pub fn target(target_id: &str) -> Option<&'static Target> {
    TARGETS.iter().find(|target| target.id == target_id)
}

pub fn target_exists(target_id: &str) -> bool {
    target(target_id).is_some()
}

fn hex_digest(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

pub fn valid_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn valid_edit_id(value: &str) -> bool {
    value.starts_with("imgedit_") && valid_hex(&value[8..], 32)
}

pub fn valid_mask_sha(value: &str) -> bool {
    valid_hex(value, 64)
}

pub fn edit_id_for(owner_scope: &str, operation_id: &str) -> String {
    format!(
        "imgedit_{}",
        &hex_digest(format!("{owner_scope}|{operation_id}").as_bytes())[..32]
    )
}

pub fn variant_key(operation_id: &str, index: u64) -> String {
    if index == 0 {
        operation_id.to_string()
    } else {
        format!("{operation_id}:var-{index}")
    }
}

pub fn upload_name(crop_sha256: &str) -> String {
    format!(
        "filmsuite-edit-{} [temp]",
        &crop_sha256[..crop_sha256.len().min(32)]
    )
}

pub fn text_hash(data: &[u8]) -> String {
    hex_digest(data)
}

/// Python `json.dumps(..., sort_keys=True)`: the on-disk request identity.
pub fn python_json(value: &Value) -> String {
    let mut out = String::new();
    write_python_json(value, &mut out);
    out
}

fn write_python_json(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => {
            if let Some(value) = number.as_i64() {
                out.push_str(&value.to_string());
            } else if let Some(value) = number.as_u64() {
                out.push_str(&value.to_string());
            } else if let Some(value) = number.as_f64() {
                out.push_str(&format_float(value));
            }
        }
        Value::String(text) => write_python_string(text, out),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_python_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_python_string(key, out);
                out.push_str(": ");
                write_python_json(&map[key], out);
            }
            out.push('}');
        }
    }
}

fn format_float(value: f64) -> String {
    if value == value.trunc() && value.abs() < 1e16 {
        format!("{value:.1}")
    } else {
        format!("{value}")
    }
}

fn write_python_string(value: &str, out: &mut String) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            ch if (ch as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch if (ch as u32) < 0x7f => out.push(ch),
            ch => {
                let code = ch as u32;
                if code > 0xffff {
                    let value = code - 0x10000;
                    let high = 0xd800 + (value >> 10);
                    let low = 0xdc00 + (value & 0x3ff);
                    out.push_str(&format!("\\u{high:04x}\\u{low:04x}"));
                } else {
                    out.push_str(&format!("\\u{code:04x}"));
                }
            }
        }
    }
    out.push('"');
}

pub fn fingerprint(intent: &Value, source_job: &str, mask_sha: &str) -> String {
    let mut body = intent.as_object().cloned().unwrap_or_default();
    body.remove("warnings");
    hex_digest(
        python_json(&json!({
            "intent": Value::Object(body),
            "source": source_job,
            "mask": mask_sha
        }))
        .as_bytes(),
    )
}

// --- capabilities -----------------------------------------------------------

fn apply_evidence(value: &mut Value) {
    let evidence = cineo_contracts::model_evidence_v1();
    let Some(targets) = evidence.get("edit_targets").and_then(Value::as_object) else {
        return;
    };
    let Some(families) = value.get_mut("families").and_then(Value::as_array_mut) else {
        return;
    };
    for family in families {
        let Some(operations) = family.get_mut("operations").and_then(Value::as_object_mut) else {
            continue;
        };
        for (operation, declared) in operations.iter_mut() {
            let Some(declared) = declared.as_object_mut() else {
                continue;
            };
            if declared.get("available").and_then(Value::as_bool) != Some(true) {
                continue;
            }
            let Some(target_id) = declared.get("target_id").and_then(Value::as_str) else {
                continue;
            };
            let Some(entry) = targets.get(target_id) else {
                declared.insert(
                    "unrendered".to_string(),
                    Value::String("No render through the Suite on record".to_string()),
                );
                continue;
            };
            if entry.get("state").and_then(Value::as_str) != Some("rendered") {
                declared.insert(
                    "unrendered".to_string(),
                    Value::String("No render through the Suite on record".to_string()),
                );
                continue;
            }
            let status = entry
                .get("operations")
                .and_then(Value::as_object)
                .and_then(|operations| operations.get(operation))
                .and_then(Value::as_str);
            if status == Some("failed") && declared.get("warning").is_some() {
                declared.insert(
                    "verified".to_string(),
                    entry.get("date").cloned().unwrap_or(Value::Null),
                );
            } else if status == Some("failed") {
                declared.insert("available".to_string(), Value::Bool(false));
                declared.insert(
                    "reason".to_string(),
                    Value::String(format!(
                        "Fails in the image engine ({}): the grey area comes back unchanged",
                        entry.get("date").and_then(Value::as_str).unwrap_or("")
                    )),
                );
            } else {
                declared.insert(
                    "verified".to_string(),
                    entry.get("date").cloned().unwrap_or(Value::Null),
                );
            }
        }
    }
}

pub fn load_capabilities() -> Value {
    static CAPABILITIES: OnceLock<Value> = OnceLock::new();
    CAPABILITIES
        .get_or_init(|| {
            let mut value = cineo_contracts::image_edit_capabilities();
            if value.get("schema").and_then(Value::as_str) != Some(CAPABILITIES_SCHEMA) {
                return json!({"schema": CAPABILITIES_SCHEMA, "families": []});
            }
            apply_evidence(&mut value);
            value
        })
        .clone()
}

fn family_entry(family: &str, variant: Option<&str>) -> Option<Value> {
    load_capabilities()
        .get("families")
        .and_then(Value::as_array)
        .and_then(|families| {
            families.iter().find(|entry| {
                entry.get("family").and_then(Value::as_str) == Some(family)
                    && variant.is_none_or(|variant| {
                        entry.get("variant").and_then(Value::as_str) == Some(variant)
                    })
            })
        })
        .cloned()
}

pub fn operation_capability(family: &str, variant: Option<&str>, operation: &str) -> Value {
    let Some(entry) = family_entry(family, variant) else {
        return json!({"available": false, "reason": "This model is not known to the editor."});
    };
    let label = entry.get("label").and_then(Value::as_str).unwrap_or(family);
    let Some(declared) = entry
        .get("operations")
        .and_then(Value::as_object)
        .and_then(|operations| operations.get(operation))
        .filter(|value| value.is_object())
    else {
        return json!({"available": false, "reason": format!("{label} cannot do this operation.")});
    };
    let mut out = declared.as_object().cloned().unwrap_or_default();
    out.entry("available".to_string())
        .or_insert(Value::Bool(false));
    if out.get("available").and_then(Value::as_bool) != Some(true) {
        out.entry("reason".to_string())
            .or_insert(Value::String(format!("{label}: not available yet.")));
    }
    Value::Object(out)
}

fn capitalize_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn operation_label(operation: &str) -> String {
    capitalize_first(&operation.replace('_', " "))
}

fn normalized_text(
    value: Option<&Value>,
    name: &str,
    required: bool,
    limit: usize,
) -> Result<String, EditRequestError> {
    let value = value.cloned().unwrap_or(Value::String(String::new()));
    let Some(text) = value.as_str() else {
        return Err(EditRequestError::new(
            "invalid_edit_request",
            &format!(
                "The {name} must be text of at most {limit} characters without control characters"
            ),
        ));
    };
    if text.chars().count() > limit
        || text
            .chars()
            .any(|ch| (ch as u32) < 32 && ch != '\n' && ch != '\t')
    {
        return Err(EditRequestError::new(
            "invalid_edit_request",
            &format!(
                "The {name} must be text of at most {limit} characters without control characters"
            ),
        ));
    }
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if required && text.is_empty() {
        return Err(EditRequestError::new(
            "invalid_edit_request",
            &format!("The {name} is empty"),
        ));
    }
    Ok(text)
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|number| number.is_finite())
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

fn sky_settings(value: Option<&Value>, operation: &str) -> Result<Option<Value>, EditRequestError> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    if operation != "restyle" {
        return Err(EditRequestError::new(
            "invalid_edit_request",
            "Sky settings go with Restyle",
        ));
    }
    let Some(map) = value.as_object() else {
        return Err(EditRequestError::new(
            "invalid_edit_request",
            "Sky settings are invalid: shift_edge, fade_edge, brightness, temperature, lighting_mode, lighting, color, haze, reflect",
        ));
    };
    let known = SKY_DEFAULTS
        .iter()
        .map(|(key, _)| *key)
        .chain(["lighting_mode"])
        .collect::<Vec<_>>();
    if map.keys().any(|key| !known.contains(&key.as_str())) {
        return Err(EditRequestError::new(
            "invalid_edit_request",
            "Sky settings are invalid: shift_edge, fade_edge, brightness, temperature, lighting_mode, lighting, color, haze, reflect",
        ));
    }
    let mut out = Map::new();
    for (key, default) in SKY_DEFAULTS {
        let value = map.get(key).cloned().unwrap_or(Value::from(default));
        let Some(number) = value.as_i64() else {
            return Err(EditRequestError::new(
                "invalid_edit_request",
                &format!("Sky {key} must be a whole number"),
            ));
        };
        let (low, high) = match key {
            "shift_edge" => (-20, 20),
            "fade_edge" => (0, 20),
            "brightness" | "temperature" => (-100, 100),
            _ => (0, 100),
        };
        if !(low..=high).contains(&number) {
            return Err(EditRequestError::new(
                "invalid_edit_request",
                &format!("Sky {key} must be a whole number from {low} to {high}"),
            ));
        }
        out.insert(key.to_string(), Value::from(number));
    }
    let mode = map
        .get("lighting_mode")
        .cloned()
        .unwrap_or_else(|| Value::String("multiply".to_string()));
    if !matches!(mode.as_str(), Some("multiply" | "screen")) {
        return Err(EditRequestError::new(
            "invalid_edit_request",
            "Sky lighting_mode must be multiply or screen",
        ));
    }
    out.insert("lighting_mode".to_string(), mode);
    Ok(Some(Value::Object(out)))
}

/// How the result route pastes one edit (`image_edit_service::stitch`): the
/// area edits joined by the membrane; Restyle through its matte (w24-edit),
/// except a Restyle recorded with colour match on (before w24-edit): its old
/// paste. A Restyle with Sky settings (w24-edit2) is composited like
/// Photoshop's Sky Replacement with exactly those. Returns
/// `(seam, matte, sky)`.
pub fn paste_for(intent: &Value) -> (bool, bool, Option<Value>) {
    let operation = intent.get("operation").and_then(Value::as_str).unwrap_or("");
    if MATTE_OPERATIONS.contains(&operation) {
        let sky = intent
            .get("sky")
            .filter(|value| !value.is_null())
            .cloned();
        let color_match = intent
            .get("color_match")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if sky.is_some() && !color_match {
            return (false, true, sky);
        }
        return (color_match, !color_match, None);
    }
    (SEAM_OPERATIONS.contains(&operation), false, None)
}

pub fn normalize_request(raw: &Map<String, Value>) -> Result<Value, EditRequestError> {
    let Some(operation) = raw.get("operation").and_then(Value::as_str) else {
        return Err(EditRequestError::new(
            "invalid_edit_request",
            "The edit operation is unknown",
        ));
    };
    let all_operations: Vec<&str> = OPERATIONS_WIRED
        .iter()
        .chain(OPERATIONS_DECLARED.iter())
        .copied()
        .collect();
    if !all_operations.contains(&operation) {
        return Err(EditRequestError::new(
            "invalid_edit_request",
            "The edit operation is unknown",
        ));
    }
    let model = raw
        .get("model")
        .filter(|value| !value.is_null())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let Some(model) = model.as_object() else {
        return Err(EditRequestError::with_hint(
            "invalid_edit_request",
            "The edit model choice is not readable",
            "model is an object {family, variant?, files?}; family and variant from continuo_image_edit_capabilities",
        ));
    };
    let family = match model.get("family") {
        None => "qwen-image-2.1",
        Some(value) => {
            let Some(family) = value.as_str() else {
                return Err(EditRequestError::with_hint(
                    "invalid_edit_request",
                    "The edit model choice is not readable",
                    "model {family, variant?, files?}: family and variant are text",
                ));
            };
            family
        }
    };
    let variant = model.get("variant");
    if variant.is_some_and(|value| !value.is_string()) {
        return Err(EditRequestError::with_hint(
            "invalid_edit_request",
            "The edit model choice is not readable",
            "model {family, variant?, files?}: family and variant are text",
        ));
    }
    let variant = variant.and_then(Value::as_str);
    let capability = operation_capability(family, variant, operation);
    let label = family_entry(family, variant)
        .and_then(|entry| {
            entry
                .get("label")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        })
        .unwrap_or_else(|| family.to_string());
    if capability.get("available").and_then(Value::as_bool) != Some(true) {
        return Err(EditRequestError::new(
            "edit_not_available",
            &format!(
                "{} is not available for {}: {}",
                operation_label(operation),
                label,
                capability
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("not available yet")
            ),
        ));
    }
    let mut warnings: Vec<String> = Vec::new();
    if let Some(warning) = capability.get("warning").and_then(Value::as_str) {
        warnings.push(format!("model_warning: {label}: {warning}"));
    }
    if let Some(note) = capability.get("unrendered").and_then(Value::as_str) {
        warnings.push(format!("model_note: {label}: {note}"));
    }
    let prompt_in = raw.get("prompt").cloned();
    let mut boxes_json: Option<Value> = None;
    let mut box_mode: Option<&str> = None;
    if raw.get("boxes").is_some_and(|value| !value.is_null()) && operation != "box" {
        return Err(EditRequestError::new(
            "invalid_edit_request",
            "Boxes go with the box operation",
        ));
    }
    if operation == "box" {
        let Some(raw_boxes) = raw.get("boxes").and_then(Value::as_array) else {
            return Err(EditRequestError::new(
                "invalid_box",
                "Boxes must be a list of 1 to 16",
            ));
        };
        crate::image_box::normalize_boxes(raw_boxes, None).map_err(|error| EditRequestError {
            code: error.code,
            message: error.message,
            hint: error.hint,
        })?;
        box_mode = Some(
            if capability.get("method").and_then(Value::as_str) == Some("native_boxes") {
                "native"
            } else {
                "mask"
            },
        );
        boxes_json = Some(Value::Array(raw_boxes.clone()));
    }
    let Some(target_id) = capability.get("target_id").and_then(Value::as_str) else {
        return Err(EditRequestError::new(
            "edit_not_available",
            "This model has no wired edit workflow yet",
        ));
    };
    let Some(target) = target(target_id) else {
        return Err(EditRequestError::new(
            "edit_not_available",
            "This model has no wired edit workflow yet",
        ));
    };
    if let Some(files) = model.get("files").filter(|value| !value.is_null()) {
        let Some(files) = files.as_object() else {
            return Err(EditRequestError::with_hint(
                "invalid_edit_request",
                "The edit model files are not readable",
                "model.files is an object {role: file name}",
            ));
        };
        for (role, name) in files {
            let Some(name) = name.as_str() else {
                return Err(EditRequestError::with_hint(
                    "invalid_edit_request",
                    "The edit model files are not readable",
                    "model.files is an object {role: file name}",
                ));
            };
            let expected = match role.as_str() {
                "diffusion_model" => Some(target.files.diffusion_model),
                "text_encoder" => Some(target.files.text_encoder),
                "vae" => Some(target.files.vae),
                "lora" => target.files.lora,
                "prompt_enhancer" => target.files.prompt_enhancer,
                _ => None,
            };
            if expected != Some(name) {
                return Err(EditRequestError::new(
                    "edit_file_not_offered",
                    &format!("{name} is not offered for {role} in this edit workflow"),
                ));
            }
        }
    }
    let prompt = normalized_text(
        prompt_in.as_ref(),
        "prompt",
        matches!(operation, "fill" | "replace" | "restyle" | "relight"),
        MAX_PROMPT,
    )?;
    let negative = normalized_text(raw.get("negative"), "negative prompt", false, MAX_PROMPT)?;
    let variants = raw.get("variants").cloned().unwrap_or(Value::from(1));
    let Some(variants) = variants
        .as_u64()
        .filter(|value| (1..=MAX_VARIANTS).contains(value))
    else {
        return Err(EditRequestError::new(
            "invalid_edit_request",
            "Variants must be 1 to 4",
        ));
    };
    let seed = raw.get("seed").cloned().unwrap_or(Value::from(0));
    let Some(seed) = seed.as_u64().filter(|value| *value <= SEED_MAX) else {
        return Err(EditRequestError::new(
            "invalid_edit_request",
            &format!("The seed must be a whole number from 0 to {SEED_MAX}"),
        ));
    };
    let mut strength: Option<f64> = None;
    if let Some(value) = raw.get("strength").filter(|value| !value.is_null()) {
        let Some(number) = number(value) else {
            return Err(EditRequestError::new(
                "invalid_edit_request",
                "Strength must be between 0 and 1",
            ));
        };
        if !(0.0..=1.0).contains(&number) {
            return Err(EditRequestError::new(
                "invalid_edit_request",
                "Strength must be between 0 and 1",
            ));
        }
        if number < 1.0 {
            if capability.get("strength").and_then(Value::as_bool) == Some(true) {
                strength = Some(round3(number));
            } else {
                warnings.push(format!(
                    "strength_ignored: {label} always replaces the area"
                ));
            }
        }
    }
    let references_raw = raw
        .get("references")
        .filter(|value| !value.is_null())
        .cloned()
        .unwrap_or_else(|| json!([]));
    let Some(references_raw) = references_raw.as_array() else {
        return Err(EditRequestError::new(
            "invalid_edit_request",
            &format!("An edit takes at most {MAX_REFERENCES} reference pictures"),
        ));
    };
    if references_raw.len() > MAX_REFERENCES {
        return Err(EditRequestError::new(
            "invalid_edit_request",
            &format!("An edit takes at most {MAX_REFERENCES} reference pictures"),
        ));
    }
    let mut references = Vec::new();
    for item in references_raw {
        let Some(item) = item.as_object() else {
            return Err(EditRequestError::with_hint(
                "invalid_edit_request",
                "A reference picture is not readable",
                "references[] item is an object {ref (1-128 characters), role?, strength?}",
            ));
        };
        let Some(reference) = item.get("ref").and_then(Value::as_str) else {
            return Err(EditRequestError::with_hint(
                "invalid_edit_request",
                "A reference picture is not readable",
                "references[] item is an object {ref (1-128 characters), role?, strength?}",
            ));
        };
        if reference.is_empty() || reference.chars().count() > 128 {
            return Err(EditRequestError::with_hint(
                "invalid_edit_request",
                "A reference picture is not readable",
                "references[] item is an object {ref (1-128 characters), role?, strength?}",
            ));
        }
        let role = match item.get("role") {
            None => "reference",
            Some(value) => {
                let Some(role) = value.as_str() else {
                    return Err(EditRequestError::with_hint(
                        "invalid_edit_request",
                        "A reference picture has an unknown role or a strength outside 0 to 2",
                        &format!(
                            "references[] role is one of {}; strength 0 to 2",
                            REFERENCE_ROLES.join(", ")
                        ),
                    ));
                };
                role
            }
        };
        let reference_strength = match item.get("strength") {
            None => 1.0,
            Some(value) => {
                let Some(number) = number(value) else {
                    return Err(EditRequestError::with_hint(
                        "invalid_edit_request",
                        "A reference picture has an unknown role or a strength outside 0 to 2",
                        &format!(
                            "references[] role is one of {}; strength 0 to 2",
                            REFERENCE_ROLES.join(", ")
                        ),
                    ));
                };
                number
            }
        };
        if !REFERENCE_ROLES.contains(&role) || !(0.0..=2.0).contains(&reference_strength) {
            return Err(EditRequestError::with_hint(
                "invalid_edit_request",
                "A reference picture has an unknown role or a strength outside 0 to 2",
                &format!(
                    "references[] role is one of {}; strength 0 to 2",
                    REFERENCE_ROLES.join(", ")
                ),
            ));
        }
        references.push(json!({
            "ref": reference,
            "role": role,
            "strength": round3(reference_strength)
        }));
    }
    if !references.is_empty()
        && capability
            .get("refs_max")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            == 0
    {
        warnings.push(
            "references_ignored: this model's edit workflow does not take references yet"
                .to_string(),
        );
    }
    let options = raw
        .get("options")
        .filter(|value| !value.is_null())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let Some(options) = options.as_object() else {
        return Err(EditRequestError::with_hint(
            "invalid_edit_request",
            "The edit settings are not readable",
            "options is an object",
        ));
    };
    let mut enhancer = match options.get("prompt_enhancer") {
        None => false,
        Some(value) => {
            let Some(value) = value.as_bool() else {
                return Err(EditRequestError::with_hint(
                    "invalid_edit_request",
                    "An edit setting is outside what the edit takes",
                    &format!(
                        "options: prompt_enhancer and color_match true or false, instruction_mode template or raw, context_factor {CONTEXT_FACTOR_MIN} to {CONTEXT_FACTOR_MAX}"
                    ),
                ));
            };
            value
        }
    };
    let box_native = false;
    let color_match = match options.get("color_match") {
        None => {
            box_native
                || SEAM_OPERATIONS.contains(&operation)
                || (operation == "outpaint" && OUTPAINT_COLOR_MATCH_TARGETS.contains(&target_id))
        }
        Some(value) => {
            let Some(value) = value.as_bool() else {
                return Err(EditRequestError::with_hint(
                    "invalid_edit_request",
                    "An edit setting is outside what the edit takes",
                    &format!(
                        "options: prompt_enhancer and color_match true or false, instruction_mode template or raw, context_factor {CONTEXT_FACTOR_MIN} to {CONTEXT_FACTOR_MAX}"
                    ),
                ));
            };
            value
        }
    };
    let mode = match options.get("instruction_mode") {
        None => "template",
        Some(value) => {
            let Some(mode) = value.as_str() else {
                return Err(EditRequestError::with_hint(
                    "invalid_edit_request",
                    "An edit setting is outside what the edit takes",
                    &format!(
                        "options: prompt_enhancer and color_match true or false, instruction_mode template or raw, context_factor {CONTEXT_FACTOR_MIN} to {CONTEXT_FACTOR_MAX}"
                    ),
                ));
            };
            mode
        }
    };
    let factor = match options.get("context_factor") {
        None => {
            if operation == "outpaint" {
                OUTPAINT_CONTEXT_FACTOR
            } else {
                CONTEXT_FACTOR_DEFAULT
            }
        }
        Some(value) => {
            let Some(factor) = number(value) else {
                return Err(EditRequestError::with_hint(
                    "invalid_edit_request",
                    "An edit setting is outside what the edit takes",
                    &format!(
                        "options: prompt_enhancer and color_match true or false, instruction_mode template or raw, context_factor {CONTEXT_FACTOR_MIN} to {CONTEXT_FACTOR_MAX}"
                    ),
                ));
            };
            factor
        }
    };
    let target_hint = normalized_text(options.get("target"), "target", false, 200)?;
    if options.contains_key("reflection") {
        return Err(EditRequestError::new(
            "invalid_edit_request",
            "Replace edits exactly the selection; there is no reflection option",
        ));
    }
    let sky = sky_settings(options.get("sky"), operation)?;
    if operation == "outpaint" {
        let canvas = raw
            .get("options")
            .and_then(Value::as_object)
            .and_then(|options| options.get("canvas"))
            .cloned();
        let canvas = outpaint_margins(canvas.as_ref())?;
        // keep it below with the intent
        if operation == "relight" {
            enhancer = false;
        }
        if mode != "template" && mode != "raw"
            || !(CONTEXT_FACTOR_MIN..=CONTEXT_FACTOR_MAX).contains(&factor)
        {
            return Err(EditRequestError::with_hint(
                "invalid_edit_request",
                "An edit setting is outside what the edit takes",
                &format!(
                    "options: prompt_enhancer and color_match true or false, instruction_mode template or raw, context_factor {CONTEXT_FACTOR_MIN} to {CONTEXT_FACTOR_MAX}"
                ),
            ));
        }
        if mode == "raw" && prompt.is_empty() {
            return Err(EditRequestError::new(
                "invalid_edit_request",
                "A raw instruction needs a prompt",
            ));
        }
        let mut intent = json!({
            "operation": operation,
            "prompt": prompt,
            "negative": negative,
            "variants": variants,
            "seed": seed,
            "target_id": target_id,
            "family": target.family,
            "variant": target.variant,
            "references": references,
            "prompt_enhancer": enhancer,
            "color_match": color_match,
            "instruction_mode": mode,
            "context_factor": round3(factor),
            "target": target_hint,
            "warnings": warnings,
            "canvas": canvas,
        });
        if let Some(strength) = strength {
            intent["strength"] = Value::from(strength);
        }
        if let Some(sky) = sky {
            intent["sky"] = sky;
        }
        return Ok(intent);
    }
    if operation == "relight" {
        enhancer = false;
    }
    if mode != "template" && mode != "raw"
        || !(CONTEXT_FACTOR_MIN..=CONTEXT_FACTOR_MAX).contains(&factor)
    {
        return Err(EditRequestError::with_hint(
            "invalid_edit_request",
            "An edit setting is outside what the edit takes",
            &format!(
                "options: prompt_enhancer and color_match true or false, instruction_mode template or raw, context_factor {CONTEXT_FACTOR_MIN} to {CONTEXT_FACTOR_MAX}"
            ),
        ));
    }
    if mode == "raw" && prompt.is_empty() {
        return Err(EditRequestError::new(
            "invalid_edit_request",
            "A raw instruction needs a prompt",
        ));
    }
    let mut intent = json!({
        "operation": operation,
        "prompt": prompt,
        "negative": negative,
        "variants": variants,
        "seed": seed,
        "target_id": target_id,
        "family": target.family,
        "variant": target.variant,
        "references": references,
        "prompt_enhancer": enhancer,
        "color_match": color_match,
        "instruction_mode": mode,
        "context_factor": round3(factor),
        "target": target_hint,
        "warnings": warnings,
    });
    if let Some(strength) = strength {
        intent["strength"] = Value::from(strength);
    }
    if let Some(sky) = sky {
        intent["sky"] = sky;
    }
    if let Some(boxes) = boxes_json {
        intent["boxes"] = boxes;
        intent["box_mode"] = Value::String(box_mode.unwrap_or("mask").to_string());
        intent["box_pending"] = Value::Bool(true);
    }
    Ok(intent)
}

pub fn outpaint_margins(value: Option<&Value>) -> Result<Vec<i64>, EditRequestError> {
    let Some(value) = value.and_then(Value::as_object) else {
        return Err(EditRequestError::new(
            "invalid_edit_request",
            "Outpaint needs left, top, right and bottom in pixels",
        ));
    };
    let expected = ["left", "top", "right", "bottom"];
    if value.len() != expected.len() || expected.iter().any(|key| !value.contains_key(*key)) {
        return Err(EditRequestError::new(
            "invalid_edit_request",
            "Outpaint needs left, top, right and bottom in pixels",
        ));
    }
    let mut out = Vec::new();
    for key in expected {
        let Some(number) = value.get(key).and_then(Value::as_i64) else {
            return Err(EditRequestError::new(
                "invalid_edit_request",
                "Outpaint margins must be whole pixels from 0",
            ));
        };
        if !(0..=OUTPAINT_CANVAS_MAX_SIDE).contains(&number) {
            return Err(EditRequestError::new(
                "invalid_edit_request",
                "Outpaint margins must be whole pixels from 0",
            ));
        }
        out.push(number);
    }
    if out.iter().all(|margin| *margin == 0) {
        return Err(EditRequestError::new(
            "invalid_edit_request",
            "Outpaint needs at least one side to extend",
        ));
    }
    Ok(out)
}

pub fn outpaint_canvas_size(
    width: i64,
    height: i64,
    margins: &[i64],
) -> Result<(i64, i64), EditRequestError> {
    let [left, top, right, bottom] = margins else {
        return Err(EditRequestError::new(
            "invalid_edit_request",
            "Outpaint needs left, top, right and bottom in pixels",
        ));
    };
    if *left.max(right) > OUTPAINT_MARGIN_FACTOR * width
        || *top.max(bottom) > OUTPAINT_MARGIN_FACTOR * height
    {
        return Err(EditRequestError::new(
            "outpaint_too_large",
            &format!("Outpaint adds at most {OUTPAINT_MARGIN_FACTOR} times the picture side"),
        ));
    }
    let canvas_width = width + left + right;
    let canvas_height = height + top + bottom;
    if canvas_width > OUTPAINT_CANVAS_MAX_SIDE
        || canvas_height > OUTPAINT_CANVAS_MAX_SIDE
        || canvas_width * canvas_height > OUTPAINT_CANVAS_MAX_PIXELS
    {
        return Err(EditRequestError::new(
            "outpaint_too_large",
            "The outpainted picture would be too large",
        ));
    }
    Ok((canvas_width, canvas_height))
}

pub fn crop_box(
    bbox: [i64; 4],
    width: i64,
    height: i64,
    factor: f64,
    min_side: i64,
    multiple: i64,
) -> Result<[i64; 4], EditRequestError> {
    let [x0, y0, x1, y1] = bbox;
    if !(0 <= x0 && x0 < x1 && x1 <= width && 0 <= y0 && y0 < y1 && y1 <= height) {
        return Err(EditRequestError::new(
            "empty_mask",
            "The selection is empty",
        ));
    }
    let side = |lo: i64, hi: i64, limit: i64| -> (i64, i64) {
        let length = hi - lo;
        let mut want = ((length as f64 * factor).ceil() as i64)
            .max(min_side)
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
    Ok([x, y, w, h])
}

pub fn work_size(crop_w: i64, crop_h: i64, resolution: i64, grid: i64) -> [i64; 2] {
    let ratio = crop_w as f64 / crop_h as f64;
    let mut width = ((resolution as f64 * resolution as f64 * ratio).sqrt() / grid as f64).round()
        as i64
        * grid;
    let mut height = ((resolution as f64 * resolution as f64 / ratio).sqrt() / grid as f64).round()
        as i64
        * grid;
    width = width.max(grid);
    height = height.max(grid);
    for _ in 0..8 {
        let ratio = width as f64 / height as f64;
        let next_width = ((resolution as f64 * resolution as f64 * ratio).sqrt() / grid as f64)
            .round() as i64
            * grid;
        let next_height = ((resolution as f64 * resolution as f64 / ratio).sqrt() / grid as f64)
            .round() as i64
            * grid;
        let next_width = next_width.max(grid);
        let next_height = next_height.max(grid);
        if (next_width, next_height) == (width, height) {
            break;
        }
        width = next_width;
        height = next_height;
    }
    [width, height]
}

pub fn where_phrase(mask_bbox: [i64; 4], crop: [i64; 4]) -> String {
    let [x0, y0, x1, y1] = mask_bbox;
    let [cx, cy, cw, ch] = crop;
    if (x1 - x0) * (y1 - y0) >= (0.6 * cw as f64 * ch as f64) as i64 {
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

pub fn instruction(intent: &Value, where_text: &str, target_id: &str) -> String {
    let prompt = intent.get("prompt").and_then(Value::as_str).unwrap_or("");
    let operation = intent
        .get("operation")
        .and_then(Value::as_str)
        .unwrap_or("");
    if intent.get("instruction_mode").and_then(Value::as_str) == Some("raw") {
        return prompt.to_string();
    }
    if operation == "remove"
        && intent
            .get("latent_mask")
            .and_then(|value| value.get("prefill"))
            .is_some()
    {
        return REMOVE_BACKGROUND_INSTRUCTION.to_string();
    }
    let at = if where_text.is_empty() {
        String::new()
    } else {
        format!(" {where_text}")
    };
    let original_crop =
        target(target_id).and_then(|target| target.fill_remove_on) == Some("original");
    if matches!(operation, "fill" | "remove") && (original_crop || intent.get("strength").is_some())
    {
        if operation == "fill" {
            return format!(
                "Add {prompt}{at}. Keep everything else in the picture exactly the same."
            );
        }
        let what = if prompt.is_empty() {
            intent
                .get("target")
                .and_then(Value::as_str)
                .unwrap_or("the object")
        } else {
            prompt
        };
        return format!(
            "Remove {what}{at} and fill that area with the surrounding background, matching its texture, colour and lighting. Keep everything else in the picture exactly the same."
        );
    }
    match operation {
        "fill" => {
            if FILL_INSIDE_TARGETS.contains(&target_id) {
                format!(
                    "Fill the grey area with {prompt}, {FILL_INSIDE}. Keep everything else in the picture exactly the same."
                )
            } else {
                format!(
                    "Fill the grey area with {prompt}. Keep everything else in the picture exactly the same."
                )
            }
        }
        "replace" => {
            let target = intent
                .get("target")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .map(|text| format!("{text}{at}"))
                .unwrap_or_else(|| {
                    if at.is_empty() {
                        "the main object".to_string()
                    } else {
                        format!("the object{at}")
                    }
                });
            let light = if intent.get("scene_light").and_then(Value::as_str) == Some("backlit") {
                LIGHT_BACKLIT
            } else {
                LIGHT_MATCH
            };
            format!(
                "Replace {target} completely with {prompt}, so that nothing of {target} remains, {light}. Keep everything else in the picture exactly the same."
            )
        }
        "remove" => "Fill the grey area with only the background that continues around it: the same ground, floor, table, wall, plants or sky, matching texture, colour, perspective and lighting. Do not add any object, person, figure or item there. Keep everything else in the picture exactly the same.".to_string(),
        "outpaint" => format!(
            "Extend the picture into the grey area: continue the same scene, ground, background, light and perspective seamlessly{}. Do not add a frame or border. Keep everything else in the picture exactly the same.",
            if prompt.is_empty() {
                String::new()
            } else {
                format!(", with {prompt}")
            }
        ),
        "restyle" => format!(
            "Redraw the whole picture as {prompt}. Keep the same composition, every subject and the whole background; change only the rendering style. Keep every light source where it is and add none."
        ),
        "relight" if target_id == KREA_LOOK_TARGET_ID => {
            format!("Change the lighting to {prompt}. Keep everything else in the picture exactly the same.")
        }
        "relight" => format!(
            "Relight the photo with {prompt}. Make the shadows, highlights and the colour of the light match it. Change only the lighting; keep the composition, every subject, their pose, face and clothes and the whole background exactly the same."
        ),
        _ => String::new(),
    }
}

pub fn effective_denoise(strength: f64, curve: Option<&str>) -> f64 {
    match curve {
        None => strength,
        Some("pow_0.2") => (strength.powf(0.2) * 1000.0).round() / 1000.0,
        Some(_) => strength,
    }
}

pub fn strength_fields(intent: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(strength) = intent.get("strength").and_then(Value::as_f64) else {
        return out;
    };
    out.insert("strength".to_string(), Value::from(strength));
    if intent.get("target_id").and_then(Value::as_str) == Some("qwen-image-2.1-edit-pe-v3") {
        out.insert(
            "strength_curve".to_string(),
            Value::String("pow_0.2".to_string()),
        );
    }
    out
}

pub fn build_edit_snapshot(
    edit: &Value,
    target_id: &str,
    basis: &Value,
    attach_policy: &Value,
    seed: u64,
) -> Result<Value, EditRequestError> {
    let Some(target) = target(target_id) else {
        return Err(EditRequestError::new(
            "edit_not_available",
            "This model has no wired edit workflow yet",
        ));
    };
    let Some(edit_object) = edit.as_object() else {
        return Err(EditRequestError::new("invalid_edit_snapshot", "edit-shape"));
    };
    let operation = edit_object
        .get("operation")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !OPERATIONS_WIRED.contains(&operation) {
        return Err(EditRequestError::new(
            "invalid_edit_snapshot",
            "edit-identity",
        ));
    }
    let mask_bbox = edit_object
        .get("mask_bbox")
        .and_then(Value::as_array)
        .and_then(|values| {
            let out: Vec<i64> = values.iter().filter_map(Value::as_i64).collect();
            <[i64; 4]>::try_from(out).ok()
        })
        .unwrap_or([0, 0, 0, 0]);
    let crop = edit_object
        .get("crop_box")
        .and_then(Value::as_array)
        .and_then(|values| {
            let out: Vec<i64> = values.iter().filter_map(Value::as_i64).collect();
            <[i64; 4]>::try_from(out).ok()
        })
        .unwrap_or([0, 0, 0, 0]);
    let text = instruction(edit, &where_phrase(mask_bbox, crop), target_id);
    if text.is_empty() || text.chars().count() > 16_384 {
        return Err(EditRequestError::new(
            "invalid_edit_snapshot",
            "edit-instruction",
        ));
    }
    let work_size = edit_object
        .get("work_size")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let denoise = if let Some(strength) = edit_object.get("strength").and_then(Value::as_f64) {
        effective_denoise(
            strength,
            edit_object.get("strength_curve").and_then(Value::as_str),
        )
    } else {
        edit_object
            .get("latent_mask")
            .and_then(|value| value.get("denoise"))
            .and_then(Value::as_f64)
            .unwrap_or(target.sampling.denoise)
    };
    Ok(json!({
        "operation": "edit",
        "target_id": target_id,
        "artist_input": {"prompt": text, "seed": seed, "width": work_size.first().cloned().unwrap_or(Value::Null), "height": work_size.get(1).cloned().unwrap_or(Value::Null)},
        "effective_input": {
            "edit": edit,
            "model": target.files.diffusion_model,
            "encoder": target.files.text_encoder,
            "vae": target.files.vae,
            "lora": target.files.lora,
            "lora_strength": target.sampling.lora_strength,
            "prompt_enhancer_model": target.files.prompt_enhancer,
            "steps": target.sampling.steps,
            "cfg": target.sampling.cfg,
            "sampler": target.sampling.sampler,
            "scheduler": target.sampling.scheduler,
            "denoise": denoise,
            "batch": 1
        },
        "context_basis": basis,
        "attach_policy": attach_policy,
        "capability_manifest_sha256": target.capability_sha,
        "api_graph_sha256": target.graph_sha
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_matches_python_json_dumps() {
        let intent = json!({
            "operation": "fill",
            "prompt": "a red boat on the water",
            "negative": "",
            "variants": 2,
            "seed": 7,
            "target_id": "qwen-image-2.1-edit-pe-v3",
            "family": "qwen-image-2.1",
            "variant": "edit-pe-v3",
            "references": [{"ref": "imgref_01", "role": "reference", "strength": 1.0}],
            "prompt_enhancer": false,
            "color_match": true,
            "instruction_mode": "template",
            "context_factor": 1.2,
            "target": "the harbour",
            "warnings": ["model_warning: x: y"],
            "strength": 0.7,
            "sky": {"shift_edge": 2, "fade_edge": 1, "brightness": 0, "temperature": 0, "lighting": 50, "color": 50, "haze": 40, "reflect": 70, "lighting_mode": "multiply"}
        });
        assert_eq!(
            fingerprint(
                &intent,
                "imgjob_0123456789abcdef0123456789abcdef",
                &"a".repeat(64)
            ),
            "37c3ba7ac40055e5e50925e6180a3b4c832a24683fbfd65dafd39cb6ed86a76f"
        );
        assert_eq!(
            edit_id_for(
                "film_owner:scratch",
                "imgop_00000000000000000000000000000001"
            )
            .len(),
            40
        );
        assert_eq!(work_size(64, 48, 1024, 32), [1184, 896]);
        assert_eq!(
            crop_box([8, 8, 24, 24], 64, 48, 1.2, 512, 32).unwrap(),
            [0, 0, 64, 48]
        );
    }
}
