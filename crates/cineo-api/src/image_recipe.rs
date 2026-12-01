#![allow(clippy::result_large_err)]

//! `/api/image/recipe/read`: the `studio.image-recipe/1` a dropped picture
//! carries (PNG iTXt or XMP), never the caller's file list.

use std::io::Read;
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{AppState, ProjectReferenceBody};

const RECIPE_SCHEMA: &str = "studio.image-recipe/1";
const RESULT_SCHEMA: &str = "studio.image-recipe-read-result/1";
const PNG_KEY: &str = "studio.image-recipe";
const RECIPE_MAX_BYTES: usize = 60_000;
const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecipeReadBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    #[serde(default)]
    data_b64: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    approved_roots: Vec<String>,
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
}

fn refuse(code: &str, message: &str) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({"error": {"code": code, "message": message}})),
    )
        .into_response()
}

fn not_a_picture() -> &'static str {
    "The file is not a picture Continuo can open (PNG, JPEG, WebP or TIFF)"
}

fn outside_roots() -> &'static str {
    "The file is outside the folders Continuo may read"
}

fn png_texts(data: &[u8]) -> Option<String> {
    let mut pos = 8usize;
    while pos + 12 <= data.len() {
        let length = u32::from_be_bytes(data[pos..pos + 4].try_into().ok()?) as usize;
        let kind = &data[pos + 4..pos + 8];
        let start = pos + 8;
        let end = start.checked_add(length)?;
        if end + 4 > data.len() {
            break;
        }
        let body = &data[start..end];
        pos = end + 4;
        match kind {
            b"tEXt" => {
                if let Some(index) = body.iter().position(|byte| *byte == 0) {
                    let key = String::from_utf8_lossy(&body[..index]);
                    if key == PNG_KEY {
                        return Some(String::from_utf8_lossy(&body[index + 1..]).to_string());
                    }
                }
            }
            b"zTXt" => {
                if let Some(index) = body.iter().position(|byte| *byte == 0) {
                    let key = String::from_utf8_lossy(&body[..index]);
                    if key == PNG_KEY {
                        let decoder = flate2::read::ZlibDecoder::new(&body[index + 2..]);
                        let mut out = Vec::new();
                        decoder
                            .take((RECIPE_MAX_BYTES * 4) as u64)
                            .read_to_end(&mut out)
                            .ok()?;
                        return Some(String::from_utf8_lossy(&out).to_string());
                    }
                }
            }
            b"iTXt" => {
                let Some(key_end) = body.iter().position(|byte| *byte == 0) else {
                    continue;
                };
                let key = String::from_utf8_lossy(&body[..key_end]);
                if key != PNG_KEY {
                    continue;
                }
                let mut rest = &body[key_end + 1..];
                if rest.len() < 2 {
                    continue;
                }
                let flag = rest[0];
                rest = &rest[2..];
                let Some(language_end) = rest.iter().position(|byte| *byte == 0) else {
                    continue;
                };
                rest = &rest[language_end + 1..];
                let Some(translated_end) = rest.iter().position(|byte| *byte == 0) else {
                    continue;
                };
                let value = &rest[translated_end + 1..];
                if flag == 1 {
                    let decoder = flate2::read::ZlibDecoder::new(value);
                    let mut out = Vec::new();
                    decoder
                        .take((RECIPE_MAX_BYTES * 4) as u64)
                        .read_to_end(&mut out)
                        .ok()?;
                    return Some(String::from_utf8_lossy(&out).to_string());
                }
                return Some(String::from_utf8_lossy(value).to_string());
            }
            b"IDAT" => break,
            _ => {}
        }
    }
    None
}

fn html_unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        if ch != '&' {
            out.push(ch);
            continue;
        }
        let rest = &text[index + 1..];
        let Some(end) = rest.find(';') else {
            out.push(ch);
            continue;
        };
        let entity = &rest[..end];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| {
                    entity
                        .strip_prefix('#')
                        .and_then(|decimal| decimal.parse::<u32>().ok())
                })
                .and_then(char::from_u32),
        };
        if let Some(decoded) = decoded {
            out.push(decoded);
            for _ in 0..=end {
                chars.next();
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn from_xmp(data: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(data);
    let start = text.find("<filmsuite:recipe>")? + "<filmsuite:recipe>".len();
    let end = text[start..].find("</filmsuite:recipe>")? + start;
    Some(html_unescape(&text[start..end]))
}

fn read_recipe(data: &[u8]) -> Value {
    let (format, found, where_) = if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        ("png", png_texts(data), "png-itxt")
    } else if data.starts_with(&[0xff, 0xd8, 0xff]) {
        ("jpeg", from_xmp(data), "xmp")
    } else if data.len() > 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        ("webp", from_xmp(data), "xmp")
    } else if data.starts_with(b"II*\0") || data.starts_with(b"MM\0*") {
        ("tiff", from_xmp(data), "xmp")
    } else {
        return json!({"found": false, "format": Value::Null, "reason": "not_a_picture"});
    };
    let Some(found) = found else {
        return json!({"found": false, "format": format, "reason": "no_recipe"});
    };
    let Ok(recipe) = serde_json::from_str::<Value>(&found) else {
        return json!({"found": false, "format": format, "reason": "recipe_unreadable"});
    };
    if recipe.get("schema").and_then(Value::as_str) != Some(RECIPE_SCHEMA) {
        return json!({"found": false, "format": format, "reason": "not_a_suite_recipe"});
    }
    json!({"found": true, "format": format, "where": where_, "recipe": recipe})
}

fn folder_refusal(error: cineo_store::roots::RootsError) -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({
            "ok": false,
            "error": "Folder not approved.",
            "reason_code": error.code(),
            "folder": error.folder()
        })),
    )
        .into_response()
}

fn read_path(state: &AppState, body: &RecipeReadBody, path: &str) -> Result<Vec<u8>, Response> {
    if body.approved_roots.is_empty() {
        return Err(refuse("path_refused", outside_roots()));
    }
    let reference = body.project_ref.as_ref().map(|reference| {
        (
            reference.project_id.as_str(),
            reference.directory.as_deref(),
        )
    });
    let roots = cineo_store::roots::resolve_roots(
        &state.layout.home,
        reference,
        &body.approved_roots,
        std::slice::from_ref(&path.to_string()),
        false,
        cineo_store::roots::Caller::Artist,
    )
    .map_err(folder_refusal)?;
    let canonical = std::fs::canonicalize(path)
        .map_err(|_| refuse("file_missing", "The file does not exist"))?;
    let inside = roots.iter().any(|root| {
        cineo_store::roots::canonical(root)
            .map(|root| canonical.starts_with(root))
            .unwrap_or(false)
    });
    if !inside || !canonical.is_file() {
        return Err(refuse("path_refused", outside_roots()));
    }
    if canonical
        .metadata()
        .map(|metadata| metadata.len())
        .unwrap_or(0)
        > MAX_SOURCE_BYTES
    {
        return Err(refuse(
            "picture_too_large",
            "The file is too large to import (over 64 MB)",
        ));
    }
    std::fs::read(canonical).map_err(|_| refuse("file_missing", "The file does not exist"))
}

pub async fn read(
    State(state): State<Arc<AppState>>,
    Json(body): Json<RecipeReadBody>,
) -> Response {
    if body.schema.as_deref() != Some("studio.image-recipe-read/1") {
        return refuse("invalid_project", "Project request is invalid");
    }
    if body.path.is_some() == body.data_b64.is_some() {
        return refuse(
            "invalid_recipe_read",
            "Needs exactly one of a file path or picture bytes",
        );
    }
    if body
        .path
        .as_deref()
        .is_some_and(|path| path.is_empty() || path.chars().count() > 4096)
        || body
            .data_b64
            .as_deref()
            .is_some_and(|data| data.len() < 8 || data.len() > 89_478_488)
        || body.approved_roots.len() > 64
    {
        return refuse("invalid_project", "Project request is invalid");
    }
    let data = if let Some(path) = body.path.as_deref() {
        match read_path(&state, &body, path) {
            Ok(data) => data,
            Err(response) => return response,
        }
    } else {
        let encoded = body.data_b64.as_deref().unwrap_or("");
        match base64::engine::general_purpose::STANDARD.decode(encoded) {
            Ok(data) => data,
            Err(_) => return refuse("not_a_picture", not_a_picture()),
        }
    };
    let found = read_recipe(&data);
    let mut answer = json!({"schema": RESULT_SCHEMA});
    if let Some(object) = answer.as_object_mut() {
        if let Some(found) = found.as_object() {
            for (key, value) in found {
                object.insert(key.clone(), value.clone());
            }
        }
    }
    Json(answer).into_response()
}
