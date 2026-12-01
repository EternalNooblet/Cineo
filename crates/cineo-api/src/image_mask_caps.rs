//! `/api/image/mask-capabilities`: which AI mask families the engine can run
//! now, from ComfyUI's class and model lists.

use std::sync::Arc;

use axum::extract::State;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Map, Value};

use crate::AppState;

const SCHEMA: &str = "studio.image-mask-capabilities/1";
const SAM3_FILE: &str = "sam3.1_multiplex_fp16.safetensors";
const BIREFNET_FILE: &str = "birefnet.safetensors";

fn required_classes(mode: &str) -> Vec<&'static str> {
    if mode == "background" {
        return vec![
            "LoadImage",
            "LoadBackgroundRemovalModel",
            "RemoveBackground",
            "MaskToImage",
            "PreviewImage",
        ];
    }
    let mut classes = vec![
        "LoadImage",
        "CheckpointLoaderSimple",
        "SAM3_Detect",
        "MaskToImage",
        "PreviewImage",
    ];
    match mode {
        "points" => classes.push("PrimitiveString"),
        "box" => classes.push("PrimitiveBoundingBox"),
        _ => classes.push("CLIPTextEncode"),
    }
    classes
}

fn options(info: &Value, class_name: &str, field: &str) -> Vec<String> {
    let Some(spec) = info
        .get(class_name)
        .and_then(|value| value.get("input"))
        .and_then(|input| input.get("required"))
        .and_then(|required| required.get(field))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    if let Some(first) = spec.first().and_then(Value::as_array) {
        return first
            .iter()
            .filter_map(Value::as_str)
            .map(ToString::to_string)
            .collect();
    }
    spec.get(1)
        .and_then(|value| value.get("options"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(ToString::to_string)
        .collect()
}

struct Family {
    ok: bool,
    missing: Option<String>,
}

async fn check_family(
    client: &cineo_generation::ComfyClient,
    info: &mut Map<String, Value>,
    mode: &str,
) -> Family {
    for class_name in required_classes(mode) {
        if !info.contains_key(class_name) {
            match client.object_info(class_name).await {
                Ok(body) => {
                    if let Some(value) = body.get(class_name) {
                        info.insert(class_name.to_string(), value.clone());
                    } else {
                        return Family {
                            ok: false,
                            missing: Some(class_name.to_string()),
                        };
                    }
                }
                Err(_) => {
                    return Family {
                        ok: false,
                        missing: Some(class_name.to_string()),
                    }
                }
            }
        }
    }
    let (loader, field, wanted) = if mode == "background" {
        (
            "LoadBackgroundRemovalModel",
            "bg_removal_name",
            BIREFNET_FILE,
        )
    } else {
        ("CheckpointLoaderSimple", "ckpt_name", SAM3_FILE)
    };
    let value = Value::Object(info.clone());
    if options(&value, loader, field)
        .iter()
        .any(|name| name == wanted)
    {
        Family {
            ok: true,
            missing: None,
        }
    } else {
        Family {
            ok: false,
            missing: Some(wanted.to_string()),
        }
    }
}

fn family_value(family: &Family) -> Value {
    if family.ok {
        json!({"ok": true})
    } else {
        json!({"ok": false, "missing": family.missing})
    }
}

pub async fn capabilities(State(state): State<Arc<AppState>>) -> Response {
    let comfy = crate::comfy_status(&state).await;
    if comfy.get("reachable").and_then(Value::as_bool) != Some(true) {
        return (
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"schema": SCHEMA, "engine": "off", "kinds": {}})),
        )
            .into_response();
    }
    let origin = state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
    let Ok(client) = cineo_generation::ComfyClient::new(&origin) else {
        return (
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"schema": SCHEMA, "engine": "off", "kinds": {}})),
        )
            .into_response();
    };
    let mut info = Map::new();
    let birefnet = check_family(&client, &mut info, "background").await;
    let points = check_family(&client, &mut info, "points").await;
    let box_family = check_family(&client, &mut info, "box").await;
    let text = check_family(&client, &mut info, "text").await;
    let object = if !points.ok {
        &points
    } else if !box_family.ok {
        &box_family
    } else {
        &points
    };
    let kinds = json!({
        "subject": family_value(&birefnet),
        "background": family_value(&birefnet),
        "object": family_value(object),
        "words": family_value(&text),
        "sky": family_value(&text)
    });
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"schema": SCHEMA, "engine": "on", "kinds": kinds})),
    )
        .into_response()
}
