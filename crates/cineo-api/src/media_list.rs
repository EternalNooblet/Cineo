//! `/api/media/list`: one bounded walk of the approved roots.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::{json_error, AppState, ProjectReferenceBody};

const MAX_FILES: usize = 500;
const MAX_DEPTH: usize = 2;
const TIME_BUDGET: Duration = Duration::from_secs(3);
const SCAN_BUDGET: usize = 20_000;
const SOUND_PROBE_BUDGET: Duration = Duration::from_millis(1500);
const SOUND_PROBE_MAX: usize = 64;
const PICTURE_HASH_MAX: u64 = 64 * 1024 * 1024;

const SKIP_DIRS: &[&str] = &[
    "node_modules",
    ".git",
    "__pycache__",
    "$recycle.bin",
    "system volume information",
    "appdata",
];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MediaListBody {
    #[serde(default)]
    approved_roots: Vec<String>,
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
}

fn folder_refusal(error: cineo_store::roots::RootsError) -> Response {
    let mut body = json!({
        "ok": false,
        "error": "Folder not approved.",
        "reason_code": error.code()
    });
    if let Some(folder) = error.folder() {
        body["folder"] = Value::String(folder.to_string());
    }
    Json(body).into_response()
}

fn kind(suffix: &str) -> Option<&'static str> {
    match suffix {
        "png" | "jpg" | "jpeg" | "webp" => Some("image"),
        "mp4" | "mov" | "webm" | "mkv" | "avi" | "m4v" => Some("video"),
        "wav" | "mp3" | "flac" | "opus" | "ogg" | "oga" | "m4a" | "aac" => Some("audio"),
        _ => None,
    }
}

fn modified_seconds(metadata: &std::fs::Metadata) -> f64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

fn folder_ref(path: &Path, size: u64, mtime_ns: u128) -> String {
    let digest = Sha256::digest(format!("{}|{size}|{mtime_ns}", path.to_string_lossy()).as_bytes());
    format!("folder:{}", &hex::encode(digest)[..32])
}

fn export_package(directory: &Path) -> bool {
    let Ok(bytes) = std::fs::read(directory.join("manifest.json")) else {
        return false;
    };
    let head = &bytes[..bytes.len().min(512)];
    String::from_utf8_lossy(head).contains("studio.timeline-export/1")
}

fn skipped_dir(name: &str, path: &Path) -> bool {
    name.starts_with('.')
        || SKIP_DIRS.contains(&name.to_ascii_lowercase().as_str())
        || path
            .symlink_metadata()
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
}

fn take_id(path: &Path) -> Option<String> {
    let recipe = path.with_file_name(format!(
        "{}.flux3.json",
        path.file_stem()?.to_string_lossy()
    ));
    let metadata = std::fs::metadata(&recipe).ok()?;
    if metadata.len() > 512 * 1024 {
        return None;
    }
    let value: Value = serde_json::from_str(&std::fs::read_to_string(&recipe).ok()?).ok()?;
    let job_id = value.get("job_id")?.as_str()?;
    let body = job_id.strip_prefix("studio:")?;
    let valid = (body.len() == 32
        || (body.len() == 36
            && body.as_bytes().get(8) == Some(&b'-')
            && body.as_bytes().get(13) == Some(&b'-')
            && body.as_bytes().get(18) == Some(&b'-')
            && body.as_bytes().get(23) == Some(&b'-')))
        && body
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b'-');
    valid.then(|| job_id.to_string())
}

fn picture_sha(path: &Path, size: u64) -> Option<String> {
    if size > PICTURE_HASH_MAX {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut digest = Sha256::new();
    std::io::copy(&mut file, &mut digest).ok()?;
    Some(hex::encode(digest.finalize()))
}

struct Found {
    value: Value,
    path: PathBuf,
    kind: &'static str,
    modified: f64,
    size: u64,
}

fn scan(roots: &[String]) -> Value {
    let started = Instant::now();
    let mut errors: Vec<String> = Vec::new();
    let mut per_root: Vec<Value> = Vec::new();
    let mut found: Vec<Found> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut scanned = 0_usize;
    let mut stop_reason: Option<&'static str> = None;

    for raw_root in roots {
        let root = match cineo_store::roots::canonical(raw_root) {
            Some(root) if root.is_dir() => root,
            _ => {
                if errors.len() < 20 {
                    errors.push("An approved media root is not a folder.".to_string());
                }
                continue;
            }
        };
        let root_key = root.to_string_lossy().to_string();
        per_root.push(json!({
            "root": root_key,
            "files_found": 0,
            "dirs_skipped": 0
        }));
        if stop_reason.is_some() {
            continue;
        }
        let mut queue: VecDeque<(PathBuf, usize)> = VecDeque::new();
        queue.push_back((root, 0));
        while let Some((directory, depth)) = queue.pop_front() {
            if started.elapsed() >= TIME_BUDGET {
                stop_reason = Some("time_budget");
                break;
            }
            let package = export_package(&directory);
            let Ok(entries) = std::fs::read_dir(&directory) else {
                if errors.len() < 20 {
                    errors.push(if depth == 0 {
                        "Could not read the approved media root.".to_string()
                    } else {
                        format!(
                            "{}: Could not read this folder.",
                            directory.to_string_lossy()
                        )
                    });
                }
                continue;
            };
            for entry in entries.flatten() {
                scanned += 1;
                if scanned > SCAN_BUDGET {
                    stop_reason = Some("scan_budget");
                    break;
                }
                if scanned.is_multiple_of(256) && started.elapsed() >= TIME_BUDGET {
                    stop_reason = Some("time_budget");
                    break;
                }
                let name = entry.file_name();
                let name_text = name.to_string_lossy().to_string();
                let path = entry.path();
                let Ok(metadata) = entry.metadata() else {
                    if errors.len() < 20 {
                        errors.push(format!(
                            "{}: Could not inspect this media asset.",
                            path.to_string_lossy()
                        ));
                    }
                    continue;
                };
                if metadata.is_dir() {
                    let root_index = per_root.len() - 1;
                    if package || skipped_dir(&name_text, &path) {
                        if let Some(stats) = per_root.get_mut(root_index) {
                            stats["dirs_skipped"] =
                                Value::from(stats["dirs_skipped"].as_u64().unwrap_or(0) + 1);
                        }
                    } else if depth < MAX_DEPTH {
                        queue.push_back((path, depth + 1));
                    }
                    continue;
                }
                if !metadata.is_file()
                    || path
                        .symlink_metadata()
                        .map(|m| m.file_type().is_symlink())
                        .unwrap_or(false)
                {
                    continue;
                }
                let Some(suffix) = path
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .map(str::to_ascii_lowercase)
                else {
                    continue;
                };
                let Some(kind) = kind(&suffix) else {
                    continue;
                };
                if package && kind != "video" {
                    continue;
                }
                let key = path.to_string_lossy().to_string();
                if !seen.insert(key.clone()) {
                    continue;
                }
                if let Some(stats) = per_root.last_mut() {
                    stats["files_found"] =
                        Value::from(stats["files_found"].as_u64().unwrap_or(0) + 1);
                }
                let size = metadata.len();
                let mtime_ns = metadata
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .map(|duration| duration.as_nanos())
                    .unwrap_or(0);
                let modified = modified_seconds(&metadata);
                found.push(Found {
                    value: json!({
                        "path": key,
                        "name": name_text,
                        "kind": kind,
                        "bytes": size,
                        "modified": modified,
                        "ref": folder_ref(&path, size, mtime_ns)
                    }),
                    path,
                    kind,
                    modified,
                    size,
                });
            }
            if stop_reason.is_some() {
                break;
            }
        }
    }

    let files_found = found.len();
    found.sort_by(|left, right| {
        right
            .modified
            .partial_cmp(&left.modified)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                left.path
                    .to_string_lossy()
                    .to_lowercase()
                    .cmp(&right.path.to_string_lossy().to_lowercase())
            })
    });
    found.truncate(MAX_FILES);
    let truncated_reason = stop_reason
        .map(str::to_string)
        .or_else(|| (files_found > found.len()).then(|| "file_cap".to_string()));

    let mut assets = Vec::new();
    let mut sounds = Vec::new();
    for item in found {
        let mut value = item.value;
        match item.kind {
            "video" => {
                if let Some(take) = take_id(&item.path) {
                    value["take_id"] = Value::String(take);
                }
            }
            "audio" => sounds.push((value.clone(), item.path)),
            "image" => {
                if let Some(digest) = picture_sha(&item.path, item.size) {
                    value["sha256"] = Value::String(digest);
                }
            }
            _ => {}
        }
        assets.push(value);
    }
    let started_sounds = Instant::now();
    let mut sounds_unread = 0_usize;
    let mut probes = 0_usize;
    for (value, path) in sounds.iter_mut() {
        if probes >= SOUND_PROBE_MAX || started_sounds.elapsed() >= SOUND_PROBE_BUDGET {
            sounds_unread += 1;
            continue;
        }
        probes += 1;
        match cineo_media::probe::probe_sound(path) {
            Ok(facts) => {
                if let (Some(target), Some(source)) = (value.as_object_mut(), facts.as_object()) {
                    for (key, fact) in source {
                        if key != "path" && key != "bytes" && key != "kind" {
                            target.insert(key.clone(), fact.clone());
                        }
                    }
                }
            }
            Err(error) => {
                value["probe_error"] = Value::String(error.message);
            }
        }
    }
    assets.sort_by(|left, right| {
        let key = |value: &Value| {
            (
                value["kind"].as_str().unwrap_or("").to_string(),
                value["name"].as_str().unwrap_or("").to_lowercase(),
                value["path"].as_str().unwrap_or("").to_lowercase(),
            )
        };
        key(left).cmp(&key(right))
    });
    json!({
        "assets": assets,
        "errors": errors,
        "summary": {
            "files_found": files_found,
            "files_returned": assets.len(),
            "truncated": truncated_reason.is_some(),
            "truncated_reason": truncated_reason,
            "max_depth": MAX_DEPTH,
            "per_root": per_root,
            "sounds_unread": sounds_unread
        }
    })
}

pub async fn list(State(state): State<Arc<AppState>>, Json(body): Json<MediaListBody>) -> Response {
    let reference = body.project_ref.as_ref().map(|reference| {
        (
            reference.project_id.as_str(),
            reference.directory.as_deref(),
        )
    });
    let roots = match cineo_store::roots::resolve_roots(
        &state.layout.home,
        reference,
        &body.approved_roots,
        &[],
        true,
        cineo_store::roots::Caller::Artist,
    ) {
        Ok(roots) => roots,
        Err(error) => return folder_refusal(error),
    };
    let result = tokio::task::spawn_blocking(move || scan(&roots)).await;
    match result {
        Ok(value) => Json(value).into_response(),
        Err(_) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "media_list_unavailable",
            "The media list could not be read",
        ),
    }
}
