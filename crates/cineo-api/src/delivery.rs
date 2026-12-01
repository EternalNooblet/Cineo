//! `/api/projects/{project_id}/upload` and `/uploads`, plus the bounded media
//! references `/media/stream` and `/media/thumb` read. Mirrors
//! `local/cineo/app.py` (`project_upload`, `project_uploads`) and
//! `local/cineo/media.py` (`MediaRefs`).

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use axum::extract::{Multipart, Path as AxumPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::{json_error, mcp, valid_project_id, AppState, AuthKind};

pub const UPLOAD_LIMIT: usize = 2 * 1024 * 1024 * 1024;
const MEDIA_REF_LIMIT: usize = 5000;

#[derive(Debug, Clone)]
pub struct MediaRef {
    pub path: PathBuf,
    pub media_kind: String,
    pub roots: Vec<String>,
}

struct RefStore {
    order: VecDeque<String>,
    items: HashMap<String, MediaRef>,
}

/// The in-memory file references `/media/stream` and `/media/thumb` read.
/// Matching `local/cineo/media.py` `MediaRefs`: bounded, ephemeral and
/// random, so an upload's URL never names the file on disk.
pub struct MediaRefs {
    store: Mutex<RefStore>,
}

impl MediaRefs {
    pub fn new() -> Self {
        Self {
            store: Mutex::new(RefStore {
                order: VecDeque::new(),
                items: HashMap::new(),
            }),
        }
    }

    pub fn put(&self, entry: MediaRef) -> String {
        let token = cineo_store::random_token(18);
        let mut store = self.store.lock().expect("media refs lock");
        if store.items.len() >= MEDIA_REF_LIMIT {
            let drop = (MEDIA_REF_LIMIT / 10).max(1);
            for _ in 0..drop {
                if let Some(old) = store.order.pop_front() {
                    store.items.remove(&old);
                }
            }
        }
        store.order.push_back(token.clone());
        store.items.insert(token.clone(), entry);
        token
    }

    pub fn get(&self, reference: &str) -> Option<MediaRef> {
        if reference.is_empty() {
            return None;
        }
        self.store
            .lock()
            .expect("media refs lock")
            .items
            .get(reference)
            .cloned()
    }
}

impl Default for MediaRefs {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) fn project_folder(state: &AppState, project_id: &str) -> Result<PathBuf, Box<Response>> {
    let directory = cineo_store::project::find_recent(&state.layout.home, project_id)
        .map_err(|_| Box::new(project_unavailable()))?;
    if !directory.is_dir()
        || cineo_store::project::read_project(&directory, Some(project_id)).is_err()
    {
        return Err(Box::new(project_unavailable()));
    }
    Ok(directory)
}

fn project_unavailable() -> Response {
    json_error(
        StatusCode::NOT_FOUND,
        "project_unavailable",
        "The project folder is unavailable",
    )
}

fn invalid_project() -> Response {
    json_error(
        StatusCode::UNPROCESSABLE_ENTITY,
        "invalid_project",
        "Invalid project ID",
    )
}

fn safe_stem(stem: &str) -> String {
    let replaced: String = stem
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | ' ' | '-') {
                character
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = replaced.trim_matches(|character| matches!(character, ' ' | '.' | '_' | '-'));
    let truncated: String = trimmed.chars().take(100).collect();
    if truncated.is_empty() {
        "upload".to_string()
    } else {
        truncated
    }
}

fn suffix_of(name: &str) -> String {
    Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| format!(".{}", extension.to_ascii_lowercase()))
        .unwrap_or_default()
}

fn upload_kind(suffix: &str) -> Option<&'static str> {
    match suffix {
        ".png" | ".jpg" | ".jpeg" | ".webp" | ".gif" | ".tif" | ".tiff" => Some("image"),
        ".mp4" | ".mov" | ".webm" | ".mkv" | ".m4v" | ".avi" => Some("video"),
        ".wav" | ".mp3" | ".flac" | ".opus" | ".ogg" | ".m4a" | ".aac" => Some("audio"),
        _ => None,
    }
}

fn target_name(directory: &Path, stem: &str, suffix: &str) -> PathBuf {
    let mut target = directory.join(format!("{stem}{suffix}"));
    let mut counter = 1_u32;
    while target.exists() {
        target = directory.join(format!("{stem}-{counter}{suffix}"));
        counter += 1;
    }
    target
}

pub async fn upload(
    State(state): State<Arc<AppState>>,
    axum::Extension(auth): axum::Extension<AuthKind>,
    AxumPath(project_id): AxumPath<String>,
    mut multipart: Multipart,
) -> Response {
    if auth != AuthKind::Cookie {
        return json_error(
            StatusCode::FORBIDDEN,
            "artist_only",
            "Uploads are a browser action",
        );
    }
    if !valid_project_id(&project_id) {
        return invalid_project();
    }
    let folder = match project_folder(&state, &project_id) {
        Ok(folder) => folder,
        Err(response) => return *response,
    };
    let target_dir = folder.join("media").join("uploads");
    if tokio::fs::create_dir_all(&target_dir).await.is_err() {
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "upload_failed",
            "The upload could not be saved",
        );
    }

    let mut kind_value = "auto".to_string();
    let mut saved: Option<(PathBuf, u64, String)> = None;
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(_) => {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_upload",
                    "The upload form is invalid",
                )
            }
        };
        let name = field.name().map(ToString::to_string);
        let file_name = field.file_name().map(ToString::to_string);
        if file_name.is_none() {
            if name.as_deref() == Some("kind") {
                if let Ok(value) = field.text().await {
                    kind_value = value;
                }
            }
            continue;
        }
        let mut field = field;
        let original = file_name.unwrap_or_else(|| "upload".to_string());
        let suffix = suffix_of(&original);
        let stem = Path::new(&original)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(safe_stem)
            .unwrap_or_else(|| "upload".to_string());
        if saved.is_some() {
            // FastAPI keeps one UploadFile; a second file field is drained.
            while matches!(field.chunk().await, Ok(Some(_))) {}
            continue;
        }
        let target = target_name(&target_dir, &stem, &suffix);
        let mut file = match tokio::fs::File::create(&target).await {
            Ok(file) => file,
            Err(_) => {
                return json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "upload_failed",
                    "The upload could not be saved",
                )
            }
        };
        let mut total: u64 = 0;
        loop {
            let chunk = match field.chunk().await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                Err(_) => {
                    let _ = tokio::fs::remove_file(&target).await;
                    return json_error(
                        StatusCode::BAD_REQUEST,
                        "invalid_upload",
                        "The upload form is invalid",
                    );
                }
            };
            total += chunk.len() as u64;
            if total > UPLOAD_LIMIT as u64 {
                drop(file);
                let _ = tokio::fs::remove_file(&target).await;
                return json_error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "upload_too_large",
                    "Uploads are limited to 2 GB",
                );
            }
            use tokio::io::AsyncWriteExt as _;
            if file.write_all(&chunk).await.is_err() {
                let _ = tokio::fs::remove_file(&target).await;
                return json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "upload_failed",
                    "The upload could not be saved",
                );
            }
        }
        use tokio::io::AsyncWriteExt as _;
        let _ = file.flush().await;
        saved = Some((target, total, original));
    }

    let Some((target, total, _original)) = saved else {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_upload",
            "The upload is missing a file",
        );
    };
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    let suffix = suffix_of(&name);
    let kind = if kind_value == "auto" {
        match upload_kind(&suffix) {
            Some(kind) => kind.to_string(),
            None => {
                let _ = tokio::fs::remove_file(&target).await;
                return json_error(
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    "unsupported_upload",
                    "Use a picture, clip or sound file",
                );
            }
        }
    } else if matches!(kind_value.as_str(), "image" | "video" | "audio") {
        kind_value
    } else {
        let _ = tokio::fs::remove_file(&target).await;
        return json_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported_upload",
            "kind must be image, video or audio",
        );
    };
    if total == 0 {
        let _ = tokio::fs::remove_file(&target).await;
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "empty_upload",
            "The file is empty",
        );
    }
    let folder_text = folder.to_string_lossy().to_string();
    if kind == "image" {
        let data = match tokio::fs::read(&target).await {
            Ok(data) => data,
            Err(_) => {
                return json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "upload_failed",
                    "The upload could not be read",
                )
            }
        };
        let operation_id = format!("imgop_{}", Uuid::new_v4().simple());
        let result = match crate::import_picture(
            &state.layout.home,
            &format!("film_owner:{project_id}"),
            &operation_id,
            &data,
            &name,
        ) {
            Ok(value) => json!({"ok": true, "http_status": 200, "data": value}),
            Err(error) => json!({
                "ok": false,
                "http_status": 422,
                "data": {"error": {"code": error.code, "message": error.message}}
            }),
        };
        let ok = result.get("ok").and_then(Value::as_bool) == Some(true);
        return Json(json!({
            "ok": ok,
            "kind": kind,
            "name": name,
            "size": total,
            "result": result
        }))
        .into_response();
    }
    let upstream = if kind == "video" {
        "continuo_timeline_footage_add"
    } else {
        "continuo_timeline_audio_add"
    };
    let target_text = target.to_string_lossy().to_string();
    let result = mcp::call_upstream(
        &state,
        upstream,
        &json!({"project_ref": {"project_id": project_id}, "paths": [target_text]}),
    )
    .await;
    let ok = result.get("ok").and_then(Value::as_bool) == Some(true);
    let reference = state.media_refs.put(MediaRef {
        path: target.clone(),
        media_kind: kind.clone(),
        roots: vec![folder_text],
    });
    Json(json!({
        "ok": ok,
        "kind": kind,
        "name": name,
        "size": total,
        "stream_url": format!("/media/stream?ref={reference}"),
        "thumb_url": format!("/media/thumb?ref={reference}"),
        "result": result
    }))
    .into_response()
}

fn modified_seconds(metadata: &std::fs::Metadata) -> f64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

pub async fn uploads(
    State(state): State<Arc<AppState>>,
    AxumPath(project_id): AxumPath<String>,
) -> Response {
    if !valid_project_id(&project_id) {
        return invalid_project();
    }
    let folder = match project_folder(&state, &project_id) {
        Ok(folder) => folder,
        Err(response) => return *response,
    };
    let root = folder.join("media").join("uploads");
    let folder_text = folder.to_string_lossy().to_string();
    let mut rows: Vec<(f64, String, String, u64, PathBuf)> = Vec::new();
    if let Ok(mut entries) = tokio::fs::read_dir(&root).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            let Ok(metadata) = entry.metadata().await else {
                continue;
            };
            if !metadata.is_file() {
                continue;
            }
            let suffix = suffix_of(&path.to_string_lossy());
            let Some(kind) = upload_kind(&suffix) else {
                continue;
            };
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default();
            rows.push((
                modified_seconds(&metadata),
                name,
                kind.to_string(),
                metadata.len(),
                path,
            ));
        }
    }
    rows.sort_by(|left, right| {
        right
            .0
            .partial_cmp(&left.0)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut items = Vec::new();
    for (_, name, kind, size, path) in rows {
        let reference = state.media_refs.put(MediaRef {
            path,
            media_kind: kind.clone(),
            roots: vec![folder_text.clone()],
        });
        items.push(json!({
            "name": name,
            "kind": kind,
            "size": size,
            "stream_url": format!("/media/stream?ref={reference}"),
            "thumb_url": format!("/media/thumb?ref={reference}")
        }));
    }
    Json(json!({"ok": true, "items": items})).into_response()
}
