//! `/api/image/sources/catalog`: the profile Image source projection.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::image_state;
use crate::AppState;

const CATALOG_SCHEMA: &str = "studio.image-source-catalog/1";
const MAX_INTENT_UTF8_BYTES: usize = 240;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceCatalogBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    #[serde(default)]
    kind: Option<String>,
}

fn refusal(message: &str) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({"error": {"code": "invalid_image_catalog_request", "message": message}})),
    )
        .into_response()
}

fn timestamp(value: &Value) -> Option<String> {
    let text = value.as_str()?;
    let bytes = text.as_bytes();
    if bytes.len() != 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
        || bytes[19] != b'Z'
    {
        return None;
    }
    if !bytes
        .iter()
        .enumerate()
        .all(|(index, byte)| matches!(index, 4 | 7 | 10 | 13 | 16 | 19) || byte.is_ascii_digit())
    {
        return None;
    }
    Some(text.to_string())
}

fn id(value: &Value, prefix: &str) -> Option<String> {
    let text = value.as_str()?;
    if text.len() != prefix.len() + 32
        || !text.starts_with(prefix)
        || !text[prefix.len()..]
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    Some(text.to_string())
}

fn intent_projection(intent: &Value) -> Option<(String, bool)> {
    let text = intent.as_str()?;
    if text.len() <= MAX_INTENT_UTF8_BYTES {
        return Some((text.to_string(), false));
    }
    let mut out = String::new();
    let mut used = 0;
    for character in text.chars() {
        let length = character.len_utf8();
        if used + length > MAX_INTENT_UTF8_BYTES {
            break;
        }
        out.push(character);
        used += length;
    }
    Some((out, true))
}

fn material_projection(state: &Value, revision: &Value) -> Option<(Option<Value>, Option<String>)> {
    let selected = revision.get("selected_artifact").and_then(Value::as_str);
    let Some(selected) = selected else {
        return Some((None, None));
    };
    let alternatives = revision
        .pointer("/content/alternatives")
        .and_then(Value::as_array)?;
    let matching: Vec<&Value> = alternatives
        .iter()
        .filter(|item| item.get("material_id").and_then(Value::as_str) == Some(selected))
        .collect();
    if matching.len() != 1 {
        return None;
    }
    let origin = matching[0].get("origin").and_then(Value::as_str)?;
    if !matches!(origin, "generated" | "imported") {
        return None;
    }
    let materials = state
        .pointer("/state/materials")
        .and_then(Value::as_array)?;
    let material = materials
        .iter()
        .find(|item| item.get("material_id").and_then(Value::as_str) == Some(selected));
    let Some(material) = material else {
        return Some((None, Some(origin.to_string())));
    };
    let available = material.get("availability").and_then(Value::as_str) == Some("available");
    if !available {
        return Some((None, Some(origin.to_string())));
    }
    if material.get("media_type").and_then(Value::as_str) != Some("image") {
        return None;
    }
    let sha = material.get("sha256").and_then(Value::as_str)?;
    if sha.len() != 64
        || !sha
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    let label = material.get("label").and_then(Value::as_str)?;
    Some((
        Some(json!({
            "material_id": selected,
            "label": label,
            "sha256": sha,
            "media_type": "image",
            "availability": "available"
        })),
        Some(origin.to_string()),
    ))
}

fn entry(state: &Value, work: &Value, revision: &Value) -> Option<Value> {
    let context_id = id(state.get("context_id")?, "imgctx_")?;
    let work_id = id(work.get("work_id")?, "imgwork_")?;
    let revision_id = id(revision.get("revision_id")?, "imgrev_")?;
    if revision.get("work_id").and_then(Value::as_str) != Some(work_id.as_str()) {
        return None;
    }
    let context_revision = state.get("revision")?.as_u64()?;
    let updated_at = timestamp(state.get("updated_at")?)?;
    let saved_at = timestamp(revision.get("saved_at")?)?;
    let (material, origin) = material_projection(state, revision)?;
    let (intent_summary, intent_truncated) =
        intent_projection(revision.pointer("/content/intent")?)?;
    let selected = revision
        .get("selected_artifact")
        .cloned()
        .unwrap_or(Value::Null);
    let allowed = if material.is_some() {
        "select"
    } else {
        "unavailable"
    };
    Some(json!({
        "context_id": context_id,
        "context_revision": context_revision,
        "updated_at": updated_at,
        "work_id": work_id,
        "work_name": work.get("name").cloned().unwrap_or(Value::Null),
        "revision_id": revision_id,
        "saved_at": saved_at,
        "intent_summary": intent_summary,
        "intent_truncated": intent_truncated,
        "selected_artifact": selected,
        "material": material,
        "origin": origin,
        "allowed_action": allowed
    }))
}

pub async fn catalog(
    State(state): State<Arc<AppState>>,
    Json(body): Json<SourceCatalogBody>,
) -> Response {
    if body.schema.as_deref() != Some("studio.image-source-catalog-request/1")
        || body.kind.as_deref() != Some("image_source_catalog")
    {
        return refusal("Image catalog request is invalid");
    }
    let mut entries = Vec::new();
    let contexts = match image_state::contexts(&state.layout.home, image_state::SCRATCH_OWNER) {
        Ok(contexts) => contexts,
        Err(_) => return refusal("Image source catalog state is unavailable"),
    };
    // The catalog is profile-global: every context the owner map names, plus
    // the unclaimed ones (scratch), is projected.
    let mut all = contexts;
    if let Ok(owners) = image_state::owner_map(&state.layout.home) {
        for owner in owners.values() {
            if let Ok(mut owned) = image_state::contexts(&state.layout.home, owner) {
                for context in owned.drain(..) {
                    if !all
                        .iter()
                        .any(|item| item.get("context_id") == context.get("context_id"))
                    {
                        all.push(context);
                    }
                }
            }
        }
    }
    for context in &all {
        let Some(works) = context.pointer("/state/works").and_then(Value::as_array) else {
            continue;
        };
        for work in works {
            let Some(revisions) = work.get("saved_revisions").and_then(Value::as_array) else {
                continue;
            };
            for revision in revisions {
                let Some(projected) = entry(context, work, revision) else {
                    return refusal("Image source catalog state is unavailable");
                };
                entries.push(projected);
            }
        }
    }
    entries.sort_by(|left, right| {
        let key = |value: &Value, field: &str| {
            value
                .get(field)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        key(left, "context_id")
            .cmp(&key(right, "context_id"))
            .then_with(|| key(left, "work_id").cmp(&key(right, "work_id")))
            .then_with(|| key(left, "revision_id").cmp(&key(right, "revision_id")))
    });
    entries.sort_by(|left, right| {
        let saved = |value: &Value| {
            value
                .get("saved_at")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        saved(right).cmp(&saved(left))
    });
    Json(json!({"schema": CATALOG_SCHEMA, "entries": entries})).into_response()
}
