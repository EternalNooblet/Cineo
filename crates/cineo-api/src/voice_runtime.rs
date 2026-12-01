#![allow(clippy::result_large_err)]

//! The remaining voice runtime routes: import, generate, targets, transcribe,
//! takes, take import/words/recut/sound and Add to cut.
//!
//! The rules mirror `core/dashboard/routes/voice/voice_1.py` and
//! `core/dashboard/routes/audio/takes_1.py`; the pure helpers live in
//! `cineo_voice::{targets, runner, takecut, asr}`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::{json_error, valid_project_id, valid_take_id, AppState, ProjectReferenceBody};

const VOICE_TAKES_MAX: u64 = 8;
const VOICE_HEALTH_TTL: Duration = Duration::from_secs(20);
const VOICE_IMPORT_MAX: usize = 40;
const VOICE_SOURCE_ROOTS_MAX: usize = 8;
const VOICE_RECORDING_TARGET: &str = "voice-recording-v1";
const VOICE_RECUT_TARGET: &str = "voice-recut-v1";
const VOICE_LOCAL_PROVIDER: &str = "local-voice";
const VOICE_CONNECTION: &str = "local-voice";
const TAKE_INTERRUPTED: &str = "The take was stopped";

// --- errors -------------------------------------------------------------------------------------

fn request_error(message: &str) -> Response {
    json_error(
        axum::http::StatusCode::UNPROCESSABLE_ENTITY,
        "invalid_voice_request",
        message,
    )
}

fn store_error(code: &str, message: &str) -> Response {
    json_error(axum::http::StatusCode::UNPROCESSABLE_ENTITY, code, message)
}

fn conflict_error(code: &str, message: &str) -> Response {
    json_error(axum::http::StatusCode::CONFLICT, code, message)
}

fn project_error(error: cineo_store::project::ProjectError) -> Response {
    let status = if error.code == "project_not_found" {
        axum::http::StatusCode::NOT_FOUND
    } else {
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    };
    json_error(status, &error.code, "The project could not be read")
}

fn voice_error(error: cineo_voice::VoiceError) -> Response {
    match error.kind() {
        cineo_voice::VoiceErrorKind::Store if error.code() == "voice_state_conflict" => {
            conflict_error(error.code(), error.message())
        }
        cineo_voice::VoiceErrorKind::Store => store_error(error.code(), error.message()),
        cineo_voice::VoiceErrorKind::Files => json_error(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            error.code(),
            error.message(),
        ),
        cineo_voice::VoiceErrorKind::Fault => json_error(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "voice_internal_error",
            "Continuo could not finish this voice request",
        ),
    }
}

fn target_error(error: cineo_voice::targets::VoiceTargetError) -> Response {
    store_error("invalid_voice_request", &error.message)
}

fn run_error(error: cineo_voice::runner::VoiceRunError) -> Response {
    store_error("invalid_voice_request", &error.message)
}

fn cut_error(error: cineo_voice::takecut::TakeCutError) -> Response {
    store_error(&error.code, &error.message)
}

fn io_error() -> Response {
    json_error(
        axum::http::StatusCode::SERVICE_UNAVAILABLE,
        "voice_files_unavailable",
        "A voice file of this project could not be read or written",
    )
}

// --- project context and approved paths ---------------------------------------------------------

#[derive(Debug, Clone)]
struct VoiceProject {
    directory: PathBuf,
    project_id: String,
    roots: Vec<String>,
    output: PathBuf,
    name: String,
}

fn load_project(
    state: &AppState,
    reference: &ProjectReferenceBody,
) -> Result<VoiceProject, Response> {
    let project_id = &reference.project_id;
    if !valid_project_id(project_id) || project_id.bytes().any(|byte| byte.is_ascii_uppercase()) {
        return Err(request_error("The project reference is invalid"));
    }
    if let Some(directory) = &reference.directory {
        if directory.is_empty() || directory.chars().count() > 32767 {
            return Err(request_error("The project reference is invalid"));
        }
    }
    let directory = match reference.directory.as_deref() {
        Some(directory) if !directory.is_empty() => PathBuf::from(directory),
        _ => cineo_store::project::find_recent(&state.layout.home, project_id)
            .map_err(project_error)?,
    };
    let snapshot =
        cineo_store::project::read_project(&directory, Some(project_id)).map_err(project_error)?;
    let folders =
        cineo_store::project::project_folders(&directory, project_id).map_err(project_error)?;
    Ok(VoiceProject {
        directory: folders.directory,
        project_id: project_id.clone(),
        roots: folders.approved_roots,
        output: folders.output_folder,
        name: snapshot.name,
    })
}

fn voice_home(roots: &[String], output: Option<&Path>) -> Result<PathBuf, Response> {
    if let Some(output) = output {
        return Ok(output.join("Voice"));
    }
    let Some(root) = roots.first() else {
        return Err(store_error("no_folder", "No project folder"));
    };
    Ok(PathBuf::from(root).join("Voice"))
}

fn import_home(directory: &Path, roots: &[String]) -> Result<PathBuf, Response> {
    if roots.is_empty() {
        Ok(directory.join("media").join("Voice"))
    } else {
        voice_home(roots, None)
    }
}

/// `resolve_approved_path`: a local path inside one of the sent roots.
fn resolve_approved(path: &str, roots: &[String]) -> Result<PathBuf, String> {
    if path.trim().is_empty() {
        return Err("A local path is required.".to_string());
    }
    if path.starts_with('\\') || path.starts_with("//") {
        return Err("UNC paths are not allowed outside an approved local root.".to_string());
    }
    if roots.is_empty() {
        return Err("At least one approved root is required.".to_string());
    }
    let Some(candidate) = cineo_store::roots::canonical(path) else {
        return Err("Path is outside every approved root.".to_string());
    };
    let allowed = roots.iter().any(|root| {
        cineo_store::roots::canonical(root)
            .map(|root| cineo_store::roots::within(&candidate, &root))
            .unwrap_or(false)
    });
    if allowed {
        Ok(candidate)
    } else {
        Err("Path is outside every approved root.".to_string())
    }
}

fn copy_in(source: &Path, folder: &Path) -> Result<(PathBuf, String), Response> {
    let data = std::fs::read(source).map_err(|_| io_error())?;
    let digest = sha256_bytes(&data);
    std::fs::create_dir_all(folder).map_err(|_| io_error())?;
    let name = source
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("voice");
    let mut target = folder.join(name);
    if target.exists() && sha256_file(&target).ok().as_deref() != Some(digest.as_str()) {
        let stem = source
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or("voice");
        let suffix = source
            .extension()
            .and_then(|value| value.to_str())
            .map(|value| format!(".{value}"))
            .unwrap_or_default();
        target = folder.join(format!("{stem}-{}{suffix}", &digest[..8]));
    }
    if !target.exists() {
        let temporary = folder.join(format!(
            ".{}.{}.tmp",
            target
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("voice"),
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::write(&temporary, &data).map_err(|_| io_error())?;
        std::fs::rename(&temporary, &target).map_err(|_| io_error())?;
    }
    Ok((target, digest))
}

fn sha256_bytes(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(bytes))
}

fn sha256_file(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    use sha2::Digest;
    let mut digest = sha2::Sha256::new();
    let mut buffer = vec![0_u8; 4 * 1024 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(hex::encode(digest.finalize()))
}

fn new_id(kind: &str) -> String {
    format!(
        "{kind}_{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    )
}

fn batch_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..12].to_string()
}

fn round_places(value: f64, places: usize) -> f64 {
    if !value.is_finite() {
        return value;
    }
    format!("{value:.places$}").parse::<f64>().unwrap_or(value)
}

// --- the private audio index --------------------------------------------------------------------

#[derive(Debug, Clone)]
struct FootageError {
    code: String,
    message: String,
}

impl FootageError {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
        }
    }
}

fn index_path(home: &Path, project_id: &str) -> Result<PathBuf, Response> {
    let root = cineo_store::roots::state_root(home, "timeline-footage").map_err(|_| io_error())?;
    Ok(root
        .join("timeline-footage")
        .join(format!("{project_id}.json")))
}

fn read_index(path: &Path, project_id: &str) -> Map<String, Value> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Map::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return Map::new();
    };
    if value.get("schema").and_then(Value::as_str) != Some("studio.footage-index/1")
        || value.get("project_id").and_then(Value::as_str) != Some(project_id)
    {
        return Map::new();
    }
    value
        .get("files")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn sorted_json(value: &Value) -> String {
    match value {
        Value::Object(object) => {
            let mut keys: Vec<&String> = object.keys().collect();
            keys.sort_unstable();
            let rows: Vec<String> = keys
                .into_iter()
                .map(|key| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(key).unwrap_or_else(|_| "\"\"".to_string()),
                        sorted_json(&object[key])
                    )
                })
                .collect();
            format!("{{{}}}", rows.join(","))
        }
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(sorted_json).collect::<Vec<_>>().join(",")
        ),
        other => serde_json::to_string(other).unwrap_or_else(|_| "null".to_string()),
    }
}

fn python_default_json(value: &Value) -> String {
    fn write(value: &Value, out: &mut String) {
        match value {
            Value::Object(object) => {
                let mut keys: Vec<&String> = object.keys().collect();
                keys.sort_unstable();
                out.push('{');
                for (index, key) in keys.into_iter().enumerate() {
                    if index > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(
                        &serde_json::to_string(key).unwrap_or_else(|_| "\"\"".to_string()),
                    );
                    out.push_str(": ");
                    write(&object[key], out);
                }
                out.push('}');
            }
            Value::Array(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push_str(", ");
                    }
                    write(item, out);
                }
                out.push(']');
            }
            other => {
                out.push_str(&serde_json::to_string(other).unwrap_or_else(|_| "null".to_string()))
            }
        }
    }
    let mut out = String::new();
    write(value, &mut out);
    out
}

fn write_index(path: &Path, project_id: &str, files: &Map<String, Value>) -> Result<(), Response> {
    let document = json!({
        "schema": "studio.footage-index/1",
        "project_id": project_id,
        "files": files
    });
    let Some(parent) = path.parent() else {
        return Err(io_error());
    };
    std::fs::create_dir_all(parent).map_err(|_| io_error())?;
    let temporary = parent.join(format!(".footage-{}.tmp", uuid::Uuid::new_v4().simple()));
    std::fs::write(&temporary, python_default_json(&document).as_bytes())
        .map_err(|_| io_error())?;
    std::fs::rename(&temporary, path).map_err(|_| io_error())
}

fn audio_facts(path: &Path) -> Result<Value, FootageError> {
    let measured = cineo_voice::runner::measure(
        path,
        &cineo_voice::runner::ffprobe_path(),
        &cineo_voice::runner::ffmpeg_path(),
    )
    .map_err(|_| FootageError::new("unreadable", "The sound could not be read."))?;
    Ok(json!({
        "kind": "audio",
        "frames": null,
        "rate": null,
        "width": null,
        "height": null,
        "has_audio": true,
        "codec": measured.get("codec").cloned().unwrap_or(Value::String(String::new())),
        "vfr": false,
        "samples": measured["samples"],
        "sample_rate": measured["sample_rate"],
        "channels": measured["channels"],
        "loudness": measured["loudness"]
    }))
}

fn index_add(
    home: &Path,
    project_id: &str,
    path: &Path,
) -> Result<(String, Value, Value), FootageError> {
    let target = index_path(home, project_id).map_err(|_| {
        FootageError::new(
            "ledger_unavailable",
            "The project's folders could not be read.",
        )
    })?;
    let stat = std::fs::metadata(path)
        .map_err(|_| FootageError::new("unreadable", "The file could not be read."))?;
    let mtime = stat
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|value| value.as_nanos() as u64)
        .unwrap_or(0);
    let mut files = read_index(&target, project_id);
    let mut sha = files.iter().find_map(|(sha, entry)| {
        (entry.get("path").and_then(Value::as_str) == Some(path.to_string_lossy().as_ref())
            && entry.get("size").and_then(Value::as_u64) == Some(stat.len())
            && entry.get("mtime_ns").and_then(Value::as_u64) == Some(mtime))
        .then(|| sha.clone())
    });
    if sha.is_none() {
        let digest = sha256_file(path)
            .map_err(|_| FootageError::new("unreadable", "The file could not be read."))?;
        let facts = files
            .get(&digest)
            .and_then(|entry| entry.get("facts"))
            .filter(|facts| facts.is_object())
            .cloned()
            .map(Ok)
            .unwrap_or_else(|| audio_facts(path))?;
        if !files.contains_key(&digest) && files.len() >= 5000 {
            return Err(FootageError::new(
                "too_many",
                "A project holds at most 5000 footage files.",
            ));
        }
        files.insert(
            digest.clone(),
            json!({
                "path": path.to_string_lossy(),
                "size": stat.len(),
                "mtime_ns": mtime,
                "name": path.file_name().and_then(|name| name.to_str()).unwrap_or("sound").chars().take(200).collect::<String>(),
                "facts": facts
            }),
        );
        write_index(&target, project_id, &files).map_err(|_| {
            FootageError::new(
                "ledger_unavailable",
                "The footage index could not be saved.",
            )
        })?;
        sha = Some(digest);
    }
    let sha = sha.expect("sha is present");
    let entry = files.get(&sha).cloned().unwrap_or(Value::Null);
    let facts = entry.get("facts").cloned().unwrap_or(Value::Null);
    let name = entry
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("sound")
        .to_string();
    Ok((format!("file:{sha}"), facts, Value::String(name)))
}

fn index_locate(
    home: &Path,
    project_id: &str,
    reference: &str,
    roots: &[String],
) -> Result<(PathBuf, Value), FootageError> {
    if reference.len() != 69
        || !reference.starts_with("file:")
        || !reference[5..].bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(FootageError::new("unknown_ref", "Not a footage id."));
    }
    let path = index_path(home, project_id).map_err(|_| {
        FootageError::new(
            "ledger_unavailable",
            "The project's folders could not be read.",
        )
    })?;
    let files = read_index(&path, project_id);
    let entry = files.get(&reference[5..]);
    let Some(entry) = entry.filter(|entry| entry.get("facts").is_some()) else {
        return Err(FootageError::new(
            "not_found",
            "This footage was never added to this project here.",
        ));
    };
    let file = PathBuf::from(entry.get("path").and_then(Value::as_str).ok_or_else(|| {
        FootageError::new(
            "not_found",
            "This footage was never added to this project here.",
        )
    })?);
    let allowed = roots.iter().any(|root| {
        cineo_store::roots::canonical(root)
            .and_then(|root| {
                cineo_store::roots::canonical(&file.to_string_lossy())
                    .map(|file| cineo_store::roots::within(&file, &root))
            })
            .unwrap_or(false)
    });
    if !allowed {
        return Err(FootageError::new(
            "outside_roots",
            "Its folder is no longer one of the project's folders.",
        ));
    }
    if !file.is_file() {
        return Err(FootageError::new(
            "file_missing",
            "The file was moved or deleted.",
        ));
    }
    let stat = std::fs::metadata(&file)
        .map_err(|_| FootageError::new("file_missing", "The file was moved or deleted."))?;
    if entry.get("size").and_then(Value::as_u64) != Some(stat.len())
        && sha256_file(&file).ok().as_deref() != Some(&reference[5..])
    {
        return Err(FootageError::new(
            "changed",
            "The file at that place now holds other bytes.",
        ));
    }
    Ok((file, entry.get("facts").cloned().unwrap_or(Value::Null)))
}

fn measure_voice(path: &Path) -> Result<Value, cineo_voice::runner::VoiceRunError> {
    cineo_voice::runner::measure(
        path,
        &cineo_voice::runner::ffprobe_path(),
        &cineo_voice::runner::ffmpeg_path(),
    )
}

// --- recipe sidecars and Contract-3 take rows ---------------------------------------------------

fn generation_error(error: cineo_generation::GenerationError) -> Response {
    let _ = error;
    json_error(
        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
        "voice_internal_error",
        "Continuo could not finish this voice request",
    )
}

fn looks_like_local_path(value: &str) -> bool {
    let text = value.trim();
    text.starts_with('/')
        || text.starts_with('\\')
        || text.starts_with("file:")
        || (text.len() >= 2
            && text.as_bytes()[0].is_ascii_alphabetic()
            && text.as_bytes()[1] == b':')
}

fn portable_recipe_value(value: &Value, key: Option<&str>) -> Option<Value> {
    if matches!(
        key,
        Some("saveTo" | "save_to" | "approved_roots" | "project_id")
    ) {
        return None;
    }
    match value {
        Value::Object(object) => {
            let mut out = Map::new();
            for (child, value) in object {
                if let Some(cleaned) = portable_recipe_value(value, Some(child)) {
                    out.insert(child.clone(), cleaned);
                }
            }
            Some(Value::Object(out))
        }
        Value::Array(items) => Some(Value::Array(
            items
                .iter()
                .filter_map(|item| portable_recipe_value(item, key))
                .collect(),
        )),
        Value::String(text) if key != Some("prompt") && looks_like_local_path(text) => None,
        other => Some(other.clone()),
    }
}

fn write_recipe(
    path: &Path,
    job_id: &str,
    entry: &Value,
    roots: &[String],
) -> Result<(), Response> {
    let _ = roots;
    let object = entry.as_object().cloned().unwrap_or_default();
    let args = object
        .get("args")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let save_to = object.get("saveTo").and_then(Value::as_str).unwrap_or("");
    let asset_identity = Path::new(save_to)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
        .to_string();
    let cleaned = portable_recipe_value(entry, None).unwrap_or_else(|| json!({}));
    let provider = object
        .get("providerId")
        .or_else(|| object.get("provider_id"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let target = object
        .get("targetId")
        .or_else(|| object.get("target_id"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let envelope = json!({
        "schema": "studio.recipe/1",
        "created_at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
        "provider_id": provider,
        "target_id": target,
        "entry": cleaned,
        "prompt": args.get("prompt").cloned().unwrap_or_else(|| Value::String(String::new())),
        "duration_seconds": null,
        "effective_frames": null,
        "seed": args.get("seed").cloned().unwrap_or(Value::Null),
        "aspect_ratio": null,
        "megapixels": null,
        "asset_identity": asset_identity,
        "parent": null,
        "tool": {"plugin": "film-suite"},
        "job_id": job_id
    });
    let sidecar = path.with_extension("flux3.json");
    let payload = format!(
        "{}\n",
        serde_json::to_string(&envelope).map_err(|_| io_error())?
    );
    cineo_store::atomic_write(&sidecar, payload.as_bytes(), 0o600).map_err(|_| io_error())
}

#[allow(clippy::too_many_arguments)]
fn local_job(
    home: &Path,
    project_id: &str,
    provider_id: &str,
    target_id: &str,
    client_request_id: &str,
    args: Value,
    save_to: &Path,
    folder: &Path,
    basename: &str,
) -> Result<cineo_generation::JobRow, cineo_generation::GenerationError> {
    let request = json!({
        "schema": "studio.generation-request/1",
        "client_request_id": client_request_id,
        "provider_id": provider_id,
        "target_id": target_id,
        "args": args,
        "save_to": save_to.to_string_lossy(),
        "approved_roots": [folder.to_string_lossy()],
        "project_id": project_id
    });
    cineo_generation::insert_local_job(
        home,
        &cineo_generation::LocalJobInsert {
            provider_id: provider_id.to_string(),
            target_id: target_id.to_string(),
            client_request_id: client_request_id.to_string(),
            requested_basename: basename.to_string(),
            destination: folder.to_path_buf(),
            request,
            provider_job_id: None,
            connection_id: VOICE_CONNECTION.to_string(),
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn publish_take(
    home: &Path,
    project_id: &str,
    line: &Value,
    source: &Path,
    name: &str,
    target_id: &str,
    args: &Value,
    mut facts: Map<String, Value>,
) -> Result<Value, Response> {
    let data = std::fs::read(source).map_err(|_| io_error())?;
    let digest = sha256_bytes(&data);
    let measured = measure_voice(source).map_err(run_error)?;
    let folder = source.parent().unwrap_or_else(|| Path::new("."));
    let client_request_id = format!("voice-{}", uuid::Uuid::new_v4().simple());
    let record = local_job(
        home,
        project_id,
        VOICE_LOCAL_PROVIDER,
        target_id,
        &client_request_id,
        args.clone(),
        source,
        folder,
        name,
    )
    .map_err(generation_error)?;
    cineo_generation::transition_job(home, &record.studio_job_id, "running", None).ok_or_else(
        || {
            generation_error(cineo_generation::GenerationError::new(
                "ledger_unavailable",
                "The job could not be updated",
            ))
        },
    )?;
    let identity = json!({"filename": name, "sha256": digest});
    cineo_generation::publish_local_take(home, &record.studio_job_id, source, &digest, &identity)
        .map_err(generation_error)?;
    write_recipe(
        source,
        &record.studio_job_id,
        &json!({
            "providerId": VOICE_LOCAL_PROVIDER,
            "targetId": target_id,
            "args": args,
            "saveTo": source.to_string_lossy()
        }),
        &[folder.to_string_lossy().to_string()],
    )?;
    facts.insert(
        "target_id".to_string(),
        Value::String(target_id.to_string()),
    );
    facts.insert("state".to_string(), Value::String("ready".to_string()));
    facts.insert("seconds".to_string(), measured["seconds"].clone());
    facts.insert("loudness".to_string(), measured["loudness"].clone());
    facts.insert("sha256".to_string(), Value::String(digest.clone()));
    facts
        .entry("took_seconds".to_string())
        .or_insert_with(|| json!(0.0));
    let job_id = record.studio_job_id.clone();
    let line_id = line
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let facts_value = Value::Object(facts);
    let root = cineo_voice::state_dir(home).map_err(voice_error)?;
    let state = cineo_voice::update(&root, project_id, |body| {
        let takes = body.entry("takes".to_string()).or_insert_with(|| json!({}));
        if !takes.is_object() {
            *takes = json!({});
        }
        takes.as_object_mut().expect("takes object").insert(
            job_id.clone(),
            json!({
                "line_id": line_id,
                "selected": false,
                "gain_db": 0.0,
                "facts": facts_value
            }),
        );
        Ok(())
    })
    .map_err(voice_error)?;
    Ok(json!({
        "studio_job_id": job_id,
        "line_id": line.get("id"),
        "seconds": measured["seconds"],
        "loudness": measured["loudness"],
        "sha256": digest,
        "name": name,
        "revision": state.get("revision").cloned().unwrap_or(Value::Null)
    }))
}

fn state_line<'a>(state: &'a Value, line_id: &str) -> Option<&'a Value> {
    state
        .get("lines")
        .and_then(Value::as_array)
        .and_then(|lines| {
            lines
                .iter()
                .find(|line| line.get("id").and_then(Value::as_str) == Some(line_id))
        })
}

fn take_file(
    home: &Path,
    project_id: &str,
    studio_job_id: &str,
) -> Result<(Value, PathBuf), Response> {
    let root = cineo_voice::state_dir(home).map_err(voice_error)?;
    let state = cineo_voice::read(&root, project_id).map_err(voice_error)?;
    let take = state
        .get("takes")
        .and_then(Value::as_object)
        .and_then(|takes| takes.get(studio_job_id))
        .cloned()
        .ok_or_else(|| store_error("take_not_found", "That take is not in this project"))?;
    let record = cineo_generation::read_job(home, studio_job_id)
        .ok_or_else(|| store_error("take_not_ready", "That take has no sound yet"))?;
    let path = record
        .published_path
        .as_deref()
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .ok_or_else(|| store_error("take_not_ready", "That take has no sound yet"))?;
    if record.state != "ready" {
        return Err(store_error("take_not_ready", "That take has no sound yet"));
    }
    Ok((take, path))
}

// --- requests -----------------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceImportBody {
    project_ref: ProjectReferenceBody,
    paths: Vec<String>,
    source_roots: Vec<String>,
    #[serde(default)]
    transcribe: bool,
    #[serde(default)]
    profiles: Map<String, Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceTranscribeBody {
    project_ref: ProjectReferenceBody,
    voice_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceTargetsBody {
    #[serde(default = "default_true")]
    check: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceGenerateBody {
    project_ref: ProjectReferenceBody,
    line_id: String,
    target_id: String,
    #[serde(default = "default_count")]
    count: u64,
    #[serde(default)]
    values: Map<String, Value>,
    #[serde(default)]
    seeds: Option<Vec<i64>>,
    #[serde(default = "voice_artist")]
    by: String,
    #[serde(default)]
    request_id: Option<String>,
}

fn default_count() -> u64 {
    1
}

fn voice_artist() -> String {
    "artist".to_string()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceTakesBody {
    project_ref: ProjectReferenceBody,
    #[serde(default)]
    line_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceTakeBody {
    project_ref: ProjectReferenceBody,
    studio_job_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceTakeImportBody {
    project_ref: ProjectReferenceBody,
    line_id: String,
    path: String,
    source_roots: Vec<String>,
    #[serde(default = "voice_artist")]
    by: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceTakeWordsBody {
    project_ref: ProjectReferenceBody,
    studio_job_id: String,
    #[serde(default)]
    language: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceTakeRecutBody {
    project_ref: ProjectReferenceBody,
    studio_job_id: String,
    #[serde(default)]
    gaps: Map<String, Value>,
    #[serde(default)]
    max_pause: Option<f64>,
    #[serde(default)]
    end_pause: Option<f64>,
    #[serde(default = "voice_artist")]
    by: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceToCutBody {
    project_ref: ProjectReferenceBody,
    studio_job_id: String,
    expected_revision: u64,
    #[serde(default = "voice_role")]
    role: String,
    #[serde(default)]
    at_frame: u64,
    #[serde(default = "voice_artist")]
    by: String,
}

fn voice_role() -> String {
    "dialogue".to_string()
}

fn validate_author(value: &str) -> bool {
    value == "artist" || value == "hermes"
}

fn valid_line_id(value: &str) -> bool {
    value.len() == 17
        && value.starts_with("line_")
        && value[5..]
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_voice_id(value: &str) -> bool {
    value.len() == 18
        && value.starts_with("voice_")
        && value[6..]
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_request_id(value: &str) -> bool {
    (8..=64).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn valid_take_pattern(value: &str) -> bool {
    valid_take_id(value) && (39..=43).contains(&value.len())
}

// --- targets ------------------------------------------------------------------------------------

fn targets_root(state: &AppState) -> PathBuf {
    if let Some(root) = cineo_voice::targets::target_root_from_env() {
        return root;
    }
    state.config.workflows_dir()
}

static HEALTH_CACHE: OnceLock<Mutex<Option<(Instant, Value)>>> = OnceLock::new();

async fn live_health(
    state: &AppState,
    root: &Path,
    targets: &[(String, cineo_voice::targets::Target)],
) -> Value {
    let cache = HEALTH_CACHE.get_or_init(|| Mutex::new(None));
    if let Some((at, value)) = cache.lock().expect("health cache").clone() {
        if at.elapsed() < VOICE_HEALTH_TTL {
            return value;
        }
    }
    let origin = state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
    let client = cineo_generation::ComfyClient::new(&origin).ok();
    let reachable = match &client {
        Some(client) => client.queue().await.is_ok(),
        None => false,
    };
    let mut object_info: Option<Map<String, Value>> = None;
    let mut model_names: HashMap<String, Option<Vec<String>>> = HashMap::new();
    if reachable {
        if let Some(client) = &client {
            let mut info = Map::new();
            let mut classes: Vec<String> = Vec::new();
            for (_, target) in targets {
                for name in target
                    .manifest
                    .get("required_classes")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    if !classes.iter().any(|value| value == name) {
                        classes.push(name.to_string());
                    }
                }
            }
            for name in classes {
                if let Ok(answer) = client.object_info(&name).await {
                    if let Some(schema) = answer.get(&name) {
                        info.insert(name, schema.clone());
                    }
                }
            }
            object_info = Some(info);
            let mut folders: Vec<String> = Vec::new();
            for (_, target) in targets {
                for model in target
                    .manifest
                    .get("models")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if let Some(folder) = model.get("folder").and_then(Value::as_str) {
                        if !folders.iter().any(|value| value == folder) {
                            folders.push(folder.to_string());
                        }
                    }
                }
            }
            for folder in folders {
                let names = client.models(&folder).await.ok().and_then(|value| {
                    value.as_array().map(|rows| {
                        rows.iter()
                            .filter_map(Value::as_str)
                            .map(ToString::to_string)
                            .collect::<Vec<String>>()
                    })
                });
                model_names.insert(folder, names);
            }
        }
    }
    let mut out = Map::new();
    for (id, target) in targets {
        out.insert(
            id.clone(),
            cineo_voice::targets::health(target, object_info.as_ref(), &model_names),
        );
    }
    let value = Value::Object(out);
    *cache.lock().expect("health cache") = Some((Instant::now(), value.clone()));
    let _ = root;
    value
}

pub async fn targets(
    State(state): State<Arc<AppState>>,
    Json(body): Json<VoiceTargetsBody>,
) -> Response {
    let root = targets_root(&state);
    let mut loaded = Vec::new();
    let mut listed = Vec::new();
    for target_id in cineo_voice::targets::TARGET_IDS {
        match cineo_voice::targets::load_target(&root, target_id) {
            Ok(target) => {
                listed.push(cineo_voice::targets::public_target(&target.manifest));
                loaded.push((target_id.to_string(), target));
            }
            Err(error) => return target_error(error),
        }
    }
    let health = if body.check {
        live_health(&state, &root, &loaded).await
    } else {
        Value::Object(Map::new())
    };
    for target in &mut listed {
        let id = target
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        target["health"] = health
            .get(&id)
            .cloned()
            .unwrap_or_else(|| json!({"ready": null, "reasons": ["Not checked"]}));
    }
    Json(json!({
        "schema": "studio.voice-targets/1",
        "targets": listed
    }))
    .into_response()
}

// --- import and transcribe ----------------------------------------------------------------------

fn voice_import_home(project: &VoiceProject) -> Result<PathBuf, Response> {
    Ok(import_home(&project.directory, &project.roots)?.join("References"))
}

#[allow(clippy::too_many_arguments)]
fn import_blocking(
    home: &Path,
    project: &VoiceProject,
    paths: &[String],
    source_roots: &[String],
    transcribe: bool,
    profiles: &Map<String, Value>,
) -> Result<Value, Response> {
    let folder = voice_import_home(project)?;
    let root = cineo_voice::state_dir(home).map_err(voice_error)?;
    let mut made: Vec<Value> = Vec::new();
    let mut errors: Vec<Value> = Vec::new();
    for (position, raw) in paths.iter().enumerate() {
        let result = (|| -> Result<Value, String> {
            let source = resolve_approved(raw, source_roots)?;
            if !source.is_file() || !cineo_voice::runner::audio_suffix(&source) {
                return Err("Only sound files can be a voice".to_string());
            }
            let (copied, _digest) =
                copy_in(&source, &folder).map_err(|_| "The file could not be read".to_string())?;
            let (reference, facts, _name) =
                index_add(home, &project.project_id, &copied).map_err(|error| error.message)?;
            let seconds = facts
                .get("samples")
                .and_then(Value::as_u64)
                .zip(facts.get("sample_rate").and_then(Value::as_u64))
                .filter(|(_, rate)| *rate > 0)
                .map(|(samples, rate)| round_places(samples as f64 / rate as f64, 3));
            let mut words = String::new();
            if transcribe {
                if let Some(heard) = cineo_voice::asr::transcribe(&copied, false) {
                    words = heard
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_string();
                }
            }
            let stem = source
                .file_stem()
                .and_then(|value| value.to_str())
                .unwrap_or("Voice")
                .replace('_', " ");
            let by_name = profiles
                .get(
                    source
                        .file_name()
                        .and_then(|value| value.to_str())
                        .unwrap_or(""),
                )
                .filter(|value| value.as_object().is_some_and(|object| !object.is_empty()));
            let profile = by_name
                .or_else(|| {
                    profiles
                        .get(
                            source
                                .file_stem()
                                .and_then(|value| value.to_str())
                                .unwrap_or(""),
                        )
                        .filter(|value| value.as_object().is_some_and(|object| !object.is_empty()))
                })
                .cloned()
                .unwrap_or_else(|| json!({}));
            let voice_id = new_id("voice");
            let voice = json!({
                "id": voice_id,
                "name": stem.chars().take(80).collect::<String>(),
                "source": "clip",
                "clip": {
                    "ref": reference,
                    "name": copied.file_name().and_then(|name| name.to_str()).unwrap_or("voice"),
                    "in": 0.0,
                    "out": if seconds.is_some_and(|seconds| seconds > 20.0) { json!(15.0) } else { Value::Null }
                },
                "words": words,
                "description": "",
                "seed": null,
                "profile": profile
            });
            Ok(json!({
                "voice": voice,
                "seconds": seconds,
                "loudness": facts.get("loudness").cloned().unwrap_or_else(|| json!({})),
                "transcribed": !words.is_empty()
            }))
        })();
        match result {
            Ok(value) => made.push(value),
            Err(message) => errors.push(json!({"index": position, "message": message})),
        }
    }
    let state = if made.is_empty() {
        cineo_voice::read(&root, &project.project_id).map_err(voice_error)?
    } else {
        let voices: Vec<Value> = made
            .iter()
            .filter_map(|item| item.get("voice").cloned())
            .collect();
        cineo_voice::update(&root, &project.project_id, |body| {
            let target = body
                .entry("voices".to_string())
                .or_insert_with(|| json!([]));
            if let Some(array) = target.as_array_mut() {
                array.extend(voices);
            }
            Ok(())
        })
        .map_err(voice_error)?
    };
    let public: Vec<Value> = made
        .into_iter()
        .map(|item| {
            let mut voice = item["voice"].as_object().cloned().unwrap_or_default();
            voice.insert("seconds".to_string(), item["seconds"].clone());
            voice.insert("loudness".to_string(), item["loudness"].clone());
            Value::Object(voice)
        })
        .collect();
    Ok(json!({
        "voices": public,
        "errors": errors,
        "revision": state.get("revision").cloned().unwrap_or(Value::Null)
    }))
}

pub async fn import(
    State(state): State<Arc<AppState>>,
    Json(body): Json<VoiceImportBody>,
) -> Response {
    if body.paths.is_empty() || body.paths.len() > VOICE_IMPORT_MAX {
        return request_error("paths must hold 1 to 40 paths");
    }
    if body.source_roots.is_empty() || body.source_roots.len() > VOICE_SOURCE_ROOTS_MAX {
        return request_error("source_roots must hold 1 to 8 folders");
    }
    if body.paths.iter().any(|path| path.is_empty()) {
        return request_error("paths must hold 1 to 40 paths");
    }
    if body.profiles.values().any(|value| !value.is_object()) {
        return request_error("profiles must be small objects");
    }
    let project = match load_project(&state, &body.project_ref) {
        Ok(project) => project,
        Err(response) => return response,
    };
    let home = state.layout.home.clone();
    let paths = body.paths;
    let roots = body.source_roots;
    let profiles = body.profiles;
    let transcribe = body.transcribe;
    match tokio::task::spawn_blocking(move || {
        import_blocking(&home, &project, &paths, &roots, transcribe, &profiles)
    })
    .await
    {
        Ok(result) => match result {
            Ok(value) => Json(value).into_response(),
            Err(response) => response,
        },
        Err(_) => json_error(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "voice_internal_error",
            "Continuo could not finish this voice request",
        ),
    }
}

pub async fn transcribe(
    State(state): State<Arc<AppState>>,
    Json(body): Json<VoiceTranscribeBody>,
) -> Response {
    if !valid_voice_id(&body.voice_id) {
        return request_error("The voice identity is invalid");
    }
    let project = match load_project(&state, &body.project_ref) {
        Ok(project) => project,
        Err(response) => return response,
    };
    let home = state.layout.home.clone();
    let voice_id = body.voice_id.clone();
    match tokio::task::spawn_blocking(move || transcribe_blocking(&home, &project, &voice_id)).await
    {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(response)) => response,
        Err(_) => json_error(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "voice_internal_error",
            "Continuo could not finish this voice request",
        ),
    }
}

fn transcribe_blocking(
    home: &Path,
    project: &VoiceProject,
    voice_id: &str,
) -> Result<Value, Response> {
    let root = cineo_voice::state_dir(home).map_err(voice_error)?;
    let state = cineo_voice::read(&root, &project.project_id).map_err(voice_error)?;
    let voice = state
        .get("voices")
        .and_then(Value::as_array)
        .and_then(|voices| {
            voices
                .iter()
                .find(|voice| voice.get("id").and_then(Value::as_str) == Some(voice_id))
        })
        .cloned()
        .ok_or_else(|| store_error("voice_not_found", "That voice has no clip"))?;
    let Some(clip) = voice.get("clip").filter(|clip| !clip.is_null()).cloned() else {
        return Err(store_error("voice_not_found", "That voice has no clip"));
    };
    let reference = clip
        .get("ref")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let name = clip
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("of this voice");
    let read_roots = cineo_store::roots::resolve_roots(
        home,
        Some((
            &project.project_id,
            Some(project.directory.to_string_lossy().as_ref()),
        )),
        &[],
        &[],
        true,
        cineo_store::roots::Caller::Artist,
    )
    .unwrap_or_else(|_| project.roots.clone());
    let (path, _facts) =
        index_locate(home, &project.project_id, &reference, &read_roots).map_err(|error| {
            let fact = error.message.trim_end_matches('.').to_string();
            let mut chars = fact.chars();
            let message = chars
                .next()
                .map(|first| format!("{}{}", first.to_lowercase(), chars.as_str()))
                .unwrap_or_default();
            store_error(
                &error.code,
                &format!("The voice clip {name} cannot be read: {message}"),
            )
        })?;
    let start = clip.get("in").and_then(Value::as_f64).unwrap_or(0.0);
    let end = clip.get("out").and_then(Value::as_f64);
    let wav = cineo_voice::runner::cut_clip(
        &path,
        start,
        end,
        &cineo_voice::runner::ffmpeg_path(),
        &root.join("scratch"),
    )
    .map_err(run_error)?;
    std::fs::create_dir_all(root.join("scratch")).map_err(|_| io_error())?;
    let scratch = root
        .join("scratch")
        .join(format!("asr-{}.wav", uuid::Uuid::new_v4().simple()));
    std::fs::write(&scratch, &wav).map_err(|_| io_error())?;
    let heard = cineo_voice::asr::transcribe(&scratch, false);
    let _ = std::fs::remove_file(&scratch);
    let Some(heard) = heard.filter(|heard| {
        heard
            .get("text")
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty())
    }) else {
        return Ok(json!({
            "voice_id": voice_id,
            "words": null,
            "message": "No local speech recognition could read this clip",
            "revision": state.get("revision").cloned().unwrap_or(Value::Null)
        }));
    };
    let words = heard
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .chars()
        .take(4000)
        .collect::<String>();
    let written = cineo_voice::update(&root, &project.project_id, |body| {
        if let Some(voices) = body.get_mut("voices").and_then(Value::as_array_mut) {
            for item in voices {
                if item.get("id").and_then(Value::as_str) == Some(voice_id) {
                    item["words"] = Value::String(words.clone());
                }
            }
        }
        Ok(())
    })
    .map_err(voice_error)?;
    Ok(json!({
        "voice_id": voice_id,
        "words": words,
        "language": heard.get("language").cloned().unwrap_or(Value::Null),
        "revision": written.get("revision").cloned().unwrap_or(Value::Null)
    }))
}

// --- takes list ---------------------------------------------------------------------------------

fn finite_epoch(value: Option<f64>) -> Value {
    value
        .filter(|value| value.is_finite() && *value >= 0.0)
        .map(Value::from)
        .unwrap_or(Value::Null)
}

fn mark_value<'a>(marks: &'a Value, job_id: &str) -> &'a Value {
    marks
        .get("items")
        .and_then(Value::as_object)
        .and_then(|items| items.get(job_id))
        .unwrap_or(&Value::Null)
}

fn take_row(
    job_id: &str,
    take: &Value,
    record: Option<&cineo_generation::JobRow>,
    mark: &Value,
) -> Value {
    let facts = take
        .get("facts")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let raw = record
        .map(|record| record.state.as_str())
        .unwrap_or("failed");
    let created = record.and_then(|record| record.created_at);
    let reason = record.and_then(|record| record.reason_code.as_deref());
    let shown = match raw {
        "ready" => "ready",
        "failed" => "failed",
        "running" => "running",
        _ => "waiting",
    };
    let fact_state = facts.get("state").and_then(Value::as_str);
    let shown = if shown == "ready" && fact_state != Some("ready") {
        if fact_state == Some("failed") {
            "failed"
        } else {
            "running"
        }
    } else {
        shown
    };
    let interrupted = raw == "failed" && reason == Some("job_lost") && fact_state != Some("failed");
    let progress = if shown == "running" && raw == "ready" {
        json!(1.0)
    } else {
        Value::Null
    };
    json!({
        "studio_job_id": job_id,
        "line_id": take.get("line_id"),
        "state": shown,
        "code": if interrupted { json!("take_interrupted") } else { Value::Null },
        "progress": progress,
        "selected": take.get("selected").cloned().unwrap_or(Value::Bool(false)),
        "gain_db": take.get("gain_db").cloned().unwrap_or_else(|| json!(0.0)),
        "kept": mark.get("kept").and_then(Value::as_bool).unwrap_or(false),
        "rating": mark.get("rating").and_then(Value::as_i64).unwrap_or(0),
        "target_id": facts.get("target_id").cloned().unwrap_or(Value::Null),
        "seed": facts.get("seed").cloned().unwrap_or(Value::Null),
        "seconds": facts.get("seconds").cloned().unwrap_or(Value::Null),
        "loudness": facts.get("loudness").cloned().unwrap_or_else(|| json!({})),
        "took_seconds": facts.get("took_seconds").cloned().unwrap_or(Value::Null),
        "warnings": facts.get("warnings").cloned().unwrap_or_else(|| json!([])),
        "error": if interrupted {
            Value::String(TAKE_INTERRUPTED.to_string())
        } else {
            facts.get("error").cloned().unwrap_or(Value::Null)
        },
        "created_at": finite_epoch(created),
        "words": facts.get("words").cloned().unwrap_or(Value::Null),
        "source": facts.get("source").cloned().unwrap_or_else(|| json!("engine")),
        "recut_of": facts.get("recut_of").cloned().unwrap_or(Value::Null),
        "pauses": facts.get("pauses").cloned().unwrap_or(Value::Null)
    })
}

fn takes_blocking(
    home: &Path,
    project: &VoiceProject,
    line_id: Option<&str>,
) -> Result<Value, Response> {
    let root = cineo_voice::state_dir(home).map_err(voice_error)?;
    let state = cineo_voice::read(&root, &project.project_id).map_err(voice_error)?;
    let marks = cineo_media::marks::read(
        home,
        &format!("film_owner:{}", project.project_id),
        Some(&project.directory),
    )
    .unwrap_or_else(|_| json!({"items": {}}));
    let mut out = Vec::new();
    if let Some(takes) = state.get("takes").and_then(Value::as_object) {
        for (job_id, take) in takes {
            if line_id.is_some_and(|line| take.get("line_id").and_then(Value::as_str) != Some(line))
            {
                continue;
            }
            let record = cineo_generation::read_job(home, job_id);
            out.push(take_row(
                job_id,
                take,
                record.as_ref(),
                mark_value(&marks, job_id),
            ));
        }
    }
    out.sort_by(|left, right| {
        left["created_at"]
            .as_f64()
            .unwrap_or(0.0)
            .partial_cmp(&right["created_at"].as_f64().unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let queue = voice_queue();
    let guard = queue.lock().expect("voice queue");
    let mut entries: Vec<&QueuedTake> = guard.waiting.iter().collect();
    entries.extend(guard.failed.iter());
    for entry in entries {
        if entry.project_id != project.project_id
            || line_id.is_some_and(|line| entry.line_id != line)
        {
            continue;
        }
        let no_start = entry.state == "failed";
        out.push(json!({
            "studio_job_id": null,
            "request_id": entry.client_request_id,
            "line_id": entry.line_id,
            "state": if no_start { "failed" } else { "waiting" },
            "code": if no_start { json!("take_not_started") } else { Value::Null },
            "progress": null,
            "selected": false,
            "gain_db": 0.0,
            "kept": false,
            "rating": 0,
            "target_id": entry.target_id,
            "seed": entry.seed,
            "seconds": null,
            "loudness": {},
            "took_seconds": null,
            "warnings": [],
            "error": if no_start { entry.error.clone() } else { None },
            "created_at": null,
            "words": null,
            "source": "engine",
            "recut_of": null,
            "pauses": null
        }));
    }
    drop(guard);
    Ok(json!({
        "takes": out,
        "revision": state.get("revision").cloned().unwrap_or(Value::Null)
    }))
}

pub async fn takes(
    State(state): State<Arc<AppState>>,
    Json(body): Json<VoiceTakesBody>,
) -> Response {
    if let Some(line) = &body.line_id {
        if !valid_line_id(line) {
            return request_error("The line identity is invalid");
        }
    }
    let project = match load_project(&state, &body.project_ref) {
        Ok(project) => project,
        Err(response) => return response,
    };
    let home = state.layout.home.clone();
    let line = body.line_id.clone();
    match tokio::task::spawn_blocking(move || takes_blocking(&home, &project, line.as_deref()))
        .await
    {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(response)) => response,
        Err(_) => json_error(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "voice_internal_error",
            "Continuo could not finish this voice request",
        ),
    }
}

// --- take import, words and recut ---------------------------------------------------------------

fn take_import_blocking(
    home: &Path,
    project: &VoiceProject,
    body: &VoiceTakeImportBody,
) -> Result<Value, Response> {
    let root = cineo_voice::state_dir(home).map_err(voice_error)?;
    let state = cineo_voice::read(&root, &project.project_id).map_err(voice_error)?;
    let line = state_line(&state, &body.line_id)
        .cloned()
        .ok_or_else(|| store_error("line_not_found", "That line is not in this project"))?;
    let source = match resolve_approved(&body.path, &body.source_roots) {
        Ok(source) => source,
        Err(_) => {
            return Err(store_error(
                "outside_roots",
                "The recording is outside the chosen folder",
            ))
        }
    };
    if !source.is_file() || !cineo_voice::runner::audio_suffix(&source) {
        return Err(store_error(
            "not_sound",
            "Only a sound file can be a take (wav, mp3, flac, ogg, m4a)",
        ));
    }
    let character = line.get("character").and_then(Value::as_str).unwrap_or("");
    let text = line.get("text").and_then(Value::as_str).unwrap_or("");
    let folder = voice_home(&project.roots, None)?.join(cineo_voice::runner::safe_name(
        &format!("{character} {text}"),
        48,
    ));
    let (copied, _digest) = copy_in(&source, &folder)
        .map_err(|_| store_error("not_sound", "The recording holds no readable sound"))?;
    if measure_voice(&copied).is_err() {
        return Err(store_error(
            "not_sound",
            "The recording holds no readable sound",
        ));
    }
    let source_name = source
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("recording");
    let args = json!({
        "prompt": format!("{character}: {text}"),
        "recording": source_name
    });
    let mut facts = Map::new();
    facts.insert("seed".to_string(), Value::Null);
    facts.insert("warnings".to_string(), json!([]));
    facts.insert("source".to_string(), json!("recording"));
    facts.insert(
        "recording".to_string(),
        Value::String(source_name.to_string()),
    );
    let out = publish_take(
        home,
        &project.project_id,
        &line,
        &copied,
        copied
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("take.flac"),
        VOICE_RECORDING_TARGET,
        &args,
        facts,
    )?;
    cineo_voice::history_add(
        &root,
        &project.project_id,
        &body.by,
        &format!(
            "Recording {} as a take",
            source_name.chars().take(60).collect::<String>()
        ),
    )
    .map_err(voice_error)?;
    Ok(out)
}

pub async fn take_import(
    State(state): State<Arc<AppState>>,
    Json(body): Json<VoiceTakeImportBody>,
) -> Response {
    if !valid_line_id(&body.line_id) {
        return request_error("The line identity is invalid");
    }
    if body.path.is_empty() || body.path.chars().count() > 4096 {
        return request_error("The recording path is invalid");
    }
    if body.source_roots.is_empty() || body.source_roots.len() > VOICE_SOURCE_ROOTS_MAX {
        return request_error("source_roots must hold 1 to 8 folders");
    }
    if !validate_author(&body.by) {
        return request_error("by must be artist or hermes");
    }
    let project = match load_project(&state, &body.project_ref) {
        Ok(project) => project,
        Err(response) => return response,
    };
    let home = state.layout.home.clone();
    match tokio::task::spawn_blocking(move || take_import_blocking(&home, &project, &body)).await {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(response)) => response,
        Err(_) => json_error(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "voice_internal_error",
            "Continuo could not finish this voice request",
        ),
    }
}

fn take_words_blocking(
    home: &Path,
    project: &VoiceProject,
    studio_job_id: &str,
) -> Result<Value, Response> {
    let (_take, path) = take_file(home, &project.project_id, studio_job_id)?;
    let Some(heard) = cineo_voice::asr::transcribe(&path, true) else {
        return Ok(json!({
            "studio_job_id": studio_job_id,
            "words": null,
            "message": "No local speech recognition could read this take"
        }));
    };
    let words = heard.get("words").and_then(Value::as_array).cloned();
    let Some(words) = words.filter(|words| !words.is_empty()) else {
        return Ok(json!({
            "studio_job_id": studio_job_id,
            "words": null,
            "message": "No local speech recognition could read this take"
        }));
    };
    let words: Vec<Value> = cineo_voice::takecut::clean_words(Some(&Value::Array(words)))
        .into_iter()
        .take(400)
        .collect();
    let root = cineo_voice::state_dir(home).map_err(voice_error)?;
    let state = cineo_voice::update(&root, &project.project_id, |body| {
        if let Some(take) = body
            .get_mut("takes")
            .and_then(Value::as_object_mut)
            .and_then(|takes| takes.get_mut(studio_job_id))
            .and_then(Value::as_object_mut)
        {
            let facts = take.entry("facts".to_string()).or_insert_with(|| json!({}));
            if let Some(facts) = facts.as_object_mut() {
                facts.insert("words".to_string(), Value::Array(words.clone()));
            }
        }
        Ok(())
    })
    .map_err(voice_error)?;
    Ok(json!({
        "studio_job_id": studio_job_id,
        "words": words,
        "language": heard.get("language").cloned().unwrap_or(Value::Null),
        "revision": state.get("revision").cloned().unwrap_or(Value::Null)
    }))
}

pub async fn take_words(
    State(state): State<Arc<AppState>>,
    Json(body): Json<VoiceTakeWordsBody>,
) -> Response {
    if !valid_take_pattern(&body.studio_job_id) {
        return request_error("The take identity is invalid");
    }
    if let Some(language) = &body.language {
        if language.len() != 2 || !language.bytes().all(|byte| byte.is_ascii_lowercase()) {
            return request_error("language must be a two-letter code");
        }
    }
    let project = match load_project(&state, &body.project_ref) {
        Ok(project) => project,
        Err(response) => return response,
    };
    let home = state.layout.home.clone();
    let job_id = body.studio_job_id.clone();
    match tokio::task::spawn_blocking(move || take_words_blocking(&home, &project, &job_id)).await {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(response)) => response,
        Err(_) => json_error(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "voice_internal_error",
            "Continuo could not finish this voice request",
        ),
    }
}

fn recut_blocking(
    home: &Path,
    project: &VoiceProject,
    body: &VoiceTakeRecutBody,
) -> Result<Value, Response> {
    let (take, path) = take_file(home, &project.project_id, &body.studio_job_id)?;
    let facts = take
        .get("facts")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let measured = measure_voice(&path).map_err(run_error)?;
    let plan = cineo_voice::takecut::plan(
        facts.get("words"),
        measured
            .get("seconds")
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
        &body.gaps,
        body.max_pause,
        body.end_pause,
    )
    .map_err(cut_error)?;
    let rate = measured
        .get("sample_rate")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    let channels = measured
        .get("channels")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    if rate == 0 || channels == 0 {
        return Err(run_error(cineo_voice::runner::VoiceRunError::new(
            "The take could not be read",
        )));
    }
    let started = Instant::now();
    let decoded = std::process::Command::new(cineo_voice::runner::ffmpeg_path())
        .args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(&path)
        .args(["-f", "s16le", "-acodec", "pcm_s16le", "-ar"])
        .arg(rate.to_string())
        .arg("-ac")
        .arg(channels.to_string())
        .arg("-")
        .output()
        .map_err(|_| {
            run_error(cineo_voice::runner::VoiceRunError::new(
                "The take could not be read",
            ))
        })?;
    if !decoded.status.success() || decoded.stdout.is_empty() {
        return Err(run_error(cineo_voice::runner::VoiceRunError::new(
            "The take could not be read",
        )));
    }
    let pcm = cineo_voice::takecut::splice(&decoded.stdout, rate, channels, &plan.pieces);
    let root = cineo_voice::state_dir(home).map_err(voice_error)?;
    let state = cineo_voice::read(&root, &project.project_id).map_err(voice_error)?;
    let line_id = take.get("line_id").and_then(Value::as_str).unwrap_or("");
    let line = state_line(&state, line_id)
        .cloned()
        .ok_or_else(|| store_error("line_not_found", "That line is not in this project"))?;
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("take")
        .split("-recut-")
        .next()
        .unwrap_or("take");
    let name = format!(
        "{stem}-recut-{}.flac",
        &uuid::Uuid::new_v4().simple().to_string()[..6]
    );
    let target = path.parent().unwrap_or_else(|| Path::new(".")).join(&name);
    let temporary = path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!(
            ".{name}.{}.tmp.flac",
            uuid::Uuid::new_v4().simple()
        ));
    let mut child = std::process::Command::new(cineo_voice::runner::ffmpeg_path())
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "s16le",
            "-ar",
        ])
        .arg(rate.to_string())
        .arg("-ac")
        .arg(channels.to_string())
        .arg("-i")
        .arg("-")
        .arg(&temporary)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|_| {
            run_error(cineo_voice::runner::VoiceRunError::new(
                "The re-cut take could not be written",
            ))
        })?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        stdin.write_all(&pcm).map_err(|_| {
            run_error(cineo_voice::runner::VoiceRunError::new(
                "The re-cut take could not be written",
            ))
        })?;
    }
    let encoded = child.wait_with_output().map_err(|_| {
        run_error(cineo_voice::runner::VoiceRunError::new(
            "The re-cut take could not be written",
        ))
    })?;
    if !encoded.status.success() || !temporary.is_file() {
        let _ = std::fs::remove_file(&temporary);
        return Err(run_error(cineo_voice::runner::VoiceRunError::new(
            "The re-cut take could not be written",
        )));
    }
    std::fs::rename(&temporary, &target).map_err(|_| io_error())?;
    let pauses = json!({
        "before": plan.pauses_before,
        "after": plan.pauses_after,
        "end_before": plan.end_before,
        "end_after": plan.end_after
    });
    let character = line.get("character").and_then(Value::as_str).unwrap_or("");
    let text = line.get("text").and_then(Value::as_str).unwrap_or("");
    let seed = facts.get("seed").cloned().unwrap_or(Value::Null);
    let source_target = facts.get("target_id").cloned().unwrap_or(Value::Null);
    let args = json!({
        "prompt": format!("{character}: {text}"),
        "recut_of": body.studio_job_id,
        "seed": seed,
        "source_target_id": source_target,
        "pauses_after": plan.pauses_after,
        "end_pause": plan.end_after
    });
    let mut new_facts = Map::new();
    new_facts.insert("seed".to_string(), seed);
    new_facts.insert("warnings".to_string(), json!([]));
    new_facts.insert("source".to_string(), json!("recut"));
    new_facts.insert(
        "recut_of".to_string(),
        Value::String(body.studio_job_id.clone()),
    );
    new_facts.insert("source_target_id".to_string(), source_target);
    new_facts.insert("pauses".to_string(), pauses.clone());
    new_facts.insert("words".to_string(), Value::Array(plan.words.clone()));
    new_facts.insert(
        "took_seconds".to_string(),
        json!(round_places(started.elapsed().as_secs_f64(), 2)),
    );
    let out = publish_take(
        home,
        &project.project_id,
        &line,
        &target,
        &name,
        VOICE_RECUT_TARGET,
        &args,
        new_facts,
    )?;
    let shorter = measured
        .get("seconds")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        - out.get("seconds").and_then(Value::as_f64).unwrap_or(0.0);
    cineo_voice::history_add(
        &root,
        &project.project_id,
        &body.by,
        &format!(
            "Re-cut pauses · {:.2} s {}",
            shorter.abs(),
            if shorter >= 0.0 { "shorter" } else { "longer" }
        ),
    )
    .map_err(voice_error)?;
    let mut answer = out;
    answer["recut_of"] = Value::String(body.studio_job_id.clone());
    answer["pauses"] = pauses;
    answer["words"] = Value::Array(plan.words);
    answer["seconds_before"] = measured["seconds"].clone();
    Ok(answer)
}

pub async fn take_recut(
    State(state): State<Arc<AppState>>,
    Json(body): Json<VoiceTakeRecutBody>,
) -> Response {
    if !valid_take_pattern(&body.studio_job_id) {
        return request_error("The take identity is invalid");
    }
    if body.gaps.len() > 400 {
        return request_error("gaps must hold at most 400 pauses");
    }
    for value in body.gaps.values() {
        let valid = value
            .as_f64()
            .is_some_and(|value| value.is_finite() && (0.0..=10.0).contains(&value));
        if !valid || value.is_boolean() {
            return request_error("a pause must be 0 to 10 seconds");
        }
    }
    for value in [body.max_pause, body.end_pause].into_iter().flatten() {
        if !value.is_finite() || !(0.0..=10.0).contains(&value) {
            return request_error("a pause must be 0 to 10 seconds");
        }
    }
    if !validate_author(&body.by) {
        return request_error("by must be artist or hermes");
    }
    let project = match load_project(&state, &body.project_ref) {
        Ok(project) => project,
        Err(response) => return response,
    };
    let home = state.layout.home.clone();
    match tokio::task::spawn_blocking(move || recut_blocking(&home, &project, &body)).await {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(response)) => response,
        Err(_) => json_error(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "voice_internal_error",
            "Continuo could not finish this voice request",
        ),
    }
}

pub async fn take_sound(
    State(state): State<Arc<AppState>>,
    Json(body): Json<VoiceTakeBody>,
) -> Response {
    if !valid_take_pattern(&body.studio_job_id) {
        return request_error("The take identity is invalid");
    }
    let project = match load_project(&state, &body.project_ref) {
        Ok(project) => project,
        Err(response) => return response,
    };
    let home = state.layout.home.clone();
    let job_id = body.studio_job_id.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<Value, Response> {
        let (take, path) = take_file(&home, &project.project_id, &job_id)?;
        let gain = take.get("gain_db").and_then(Value::as_f64).unwrap_or(0.0);
        let data = cineo_voice::runner::apply_gain(
            &path,
            gain,
            &cineo_voice::runner::ffmpeg_path(),
            &cineo_voice::state_dir(&home)
                .map_err(voice_error)?
                .join("scratch"),
        )
        .map_err(run_error)?;
        Ok(json!({
            "studio_job_id": job_id,
            "mime": "audio/flac",
            "gain_db": gain,
            "data_b64": base64::engine::general_purpose::STANDARD.encode(data)
        }))
    })
    .await;
    match result {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(response)) => response,
        Err(_) => json_error(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "voice_internal_error",
            "Continuo could not finish this voice request",
        ),
    }
}

// --- Add to cut ---------------------------------------------------------------------------------

fn to_cut_blocking(
    home: &Path,
    project: &VoiceProject,
    body: &VoiceToCutBody,
) -> Result<Value, Response> {
    let (take, path) = take_file(home, &project.project_id, &body.studio_job_id)?;
    if project.roots.is_empty() {
        return Err(store_error("take_not_ready", "No project folder."));
    }
    let allowed = cineo_store::roots::canonical(&path.to_string_lossy()).is_some_and(|file| {
        project.roots.iter().any(|root| {
            cineo_store::roots::canonical(root)
                .map(|root| cineo_store::roots::within(&file, &root))
                .unwrap_or(false)
        })
    });
    if !allowed {
        return Err(store_error(
            "take_not_ready",
            "The file is outside the project's folders.",
        ));
    }
    if !cineo_voice::runner::audio_suffix(&path) {
        return Err(store_error(
            "take_not_ready",
            "Only sound files (WAV, MP3, FLAC, Opus, Ogg, M4A, AAC) go onto a sound track.",
        ));
    }
    let (reference, facts, name) = index_add(home, &project.project_id, &path)
        .map_err(|error| store_error("take_not_ready", &error.message))?;
    let current = cineo_store::project::read_timeline(
        home,
        &project.project_id,
        Some(project.directory.to_string_lossy().as_ref()),
    )
    .map_err(project_error)?;
    let (revision, before) = if current.get("exists").and_then(Value::as_bool) == Some(true) {
        (
            current.get("revision").and_then(Value::as_u64).unwrap_or(0),
            current
                .get("state")
                .cloned()
                .unwrap_or_else(cineo_timeline::default_state),
        )
    } else {
        (0, cineo_timeline::default_state())
    };
    if body.expected_revision != revision {
        return Err(conflict_error(
            "timeline_conflict",
            &format!("the timeline is at revision {revision}"),
        ));
    }
    let active = before.get("active").and_then(Value::as_str).unwrap_or("");
    let timeline = before
        .get("timelines")
        .and_then(Value::as_array)
        .and_then(|timelines| {
            timelines
                .iter()
                .find(|timeline| timeline.get("id").and_then(Value::as_str) == Some(active))
                .or_else(|| timelines.first())
        })
        .ok_or_else(|| conflict_error("invalid_op", "timelines is missing"))?;
    let num = timeline
        .get("rate")
        .and_then(|rate| rate.get("num"))
        .and_then(Value::as_u64)
        .unwrap_or(24);
    let den = timeline
        .get("rate")
        .and_then(|rate| rate.get("den"))
        .and_then(Value::as_u64)
        .unwrap_or(1);
    let samples = facts.get("samples").and_then(Value::as_u64).unwrap_or(0);
    let sample_rate = facts
        .get("sample_rate")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let channels = facts.get("channels").cloned().unwrap_or(Value::Null);
    let frames = if sample_rate > 0 {
        samples.saturating_mul(num) / (sample_rate.saturating_mul(den))
    } else {
        0
    };
    if frames < 1 {
        return Err(store_error("take_not_ready", "The take could not be read"));
    }
    let state = cineo_voice::read(
        &cineo_voice::state_dir(home).map_err(voice_error)?,
        &project.project_id,
    )
    .map_err(voice_error)?;
    let line_id = take.get("line_id").and_then(Value::as_str).unwrap_or("");
    let label = state_line(&state, line_id)
        .map(|line| {
            format!(
                "{}: {}",
                line.get("character").and_then(Value::as_str).unwrap_or(""),
                line.get("text").and_then(Value::as_str).unwrap_or("")
            )
            .chars()
            .take(200)
            .collect::<String>()
        })
        .unwrap_or_else(|| {
            name.as_str()
                .unwrap_or("")
                .chars()
                .take(200)
                .collect::<String>()
        });
    let gain = take.get("gain_db").and_then(Value::as_f64).unwrap_or(0.0);
    let op = json!({
        "op": "place_audio",
        "at_frame": body.at_frame,
        "role": body.role,
        "clip": {
            "source": {"kind": "media", "ref": reference},
            "source_rate": timeline.get("rate").cloned().unwrap_or_else(|| json!({"num": num, "den": den})),
            "label": label,
            "gain_db": gain,
            "media_info": {"frames": frames, "sample_rate": sample_rate, "channels": channels}
        }
    });
    let (after, results) = cineo_timeline::apply_ops(&before, std::slice::from_ref(&op), false)
        .map_err(|error| conflict_error(&error.code, &error.message))?;
    let track = results
        .first()
        .and_then(|result| result.get("track"))
        .and_then(Value::as_str)
        .unwrap_or("A1")
        .to_string();
    let label = format!(
        "Add {} to {track}",
        label.chars().take(60).collect::<String>()
    );
    let written = cineo_store::project::write_timeline(
        home,
        &project.project_id,
        Some(project.directory.to_string_lossy().as_ref()),
        revision,
        after,
        &label,
        &body.by,
        "",
    )
    .map_err(|error| match error.code.as_str() {
        "timeline_conflict" | "invalid_op" | "overlap" => {
            conflict_error(&error.code, &error.message)
        }
        _ => project_error(error),
    })?;
    Ok(json!({
        "track": track,
        "revision": written.get("revision").cloned().unwrap_or(Value::Null),
        "created": written.get("created").cloned().unwrap_or_else(|| json!([])),
        "ref": reference,
        "gain_db": gain
    }))
}

pub async fn take_to_cut(
    State(state): State<Arc<AppState>>,
    Json(body): Json<VoiceToCutBody>,
) -> Response {
    if !valid_take_pattern(&body.studio_job_id) {
        return request_error("The take identity is invalid");
    }
    if !matches!(body.role.as_str(), "dialogue" | "music" | "effects") {
        return request_error("role must be one of dialogue, music, effects");
    }
    if !validate_author(&body.by) {
        return request_error("by must be artist or hermes");
    }
    let project = match load_project(&state, &body.project_ref) {
        Ok(project) => project,
        Err(response) => return response,
    };
    let home = state.layout.home.clone();
    match tokio::task::spawn_blocking(move || to_cut_blocking(&home, &project, &body)).await {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(response)) => response,
        Err(_) => json_error(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "voice_internal_error",
            "Continuo could not finish this voice request",
        ),
    }
}

// --- generate: plan, replay receipt, FIFO worker ------------------------------------------------

#[derive(Debug, Clone)]
struct QueuedTake {
    project_id: String,
    line_id: String,
    target_id: String,
    seed: i64,
    client_request_id: String,
    home: PathBuf,
    workflow_root: PathBuf,
    origin: String,
    state: String,
    error: Option<String>,
    directory: PathBuf,
    project_name: String,
    output: PathBuf,
    character: String,
    text: String,
    spoken: String,
    warnings: Vec<String>,
    values: Map<String, Value>,
    clip_wav: Option<Vec<u8>>,
    words: String,
    description: String,
    voice_name: String,
}

#[derive(Default)]
struct VoiceQueue {
    waiting: Vec<QueuedTake>,
    failed: Vec<QueuedTake>,
    active: bool,
}

fn voice_queue() -> &'static Mutex<VoiceQueue> {
    static QUEUE: OnceLock<Mutex<VoiceQueue>> = OnceLock::new();
    QUEUE.get_or_init(|| Mutex::new(VoiceQueue::default()))
}

fn requests_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn requests_path(home: &Path, project_id: &str) -> Result<PathBuf, Response> {
    let voice = cineo_voice::state_dir(home).map_err(voice_error)?;
    Ok(voice.join("requests").join(format!("{project_id}.json")))
}

fn requests_read(home: &Path, project_id: &str) -> Result<Map<String, Value>, Response> {
    let path = requests_path(home, project_id)?;
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(Map::new());
    };
    let value: Value = serde_json::from_str(&text).map_err(|_| {
        store_error(
            "voice_state_unreadable",
            "The voice requests could not be read",
        )
    })?;
    if value.get("schema").and_then(Value::as_str) != Some("studio.voice-requests/1")
        || !value.get("requests").is_some_and(Value::is_object)
    {
        return Err(store_error(
            "voice_state_unreadable",
            "The voice requests could not be read",
        ));
    }
    Ok(value
        .get("requests")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default())
}

fn requests_write(
    home: &Path,
    project_id: &str,
    requests: &Map<String, Value>,
) -> Result<(), Response> {
    let path = requests_path(home, project_id)?;
    let Some(parent) = path.parent() else {
        return Err(io_error());
    };
    std::fs::create_dir_all(parent).map_err(|_| io_error())?;
    let mut rows: Vec<(&String, &Value)> = requests.iter().collect();
    rows.sort_by(|left, right| {
        left.1
            .get("at")
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .partial_cmp(&right.1.get("at").and_then(Value::as_f64).unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let kept: Map<String, Value> = rows
        .into_iter()
        .rev()
        .take(64)
        .rev()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    let document = json!({
        "schema": "studio.voice-requests/1",
        "requests": kept
    });
    std::fs::write(&path, python_default_json(&document)).map_err(|_| io_error())
}

fn generate_request_value(body: &VoiceGenerateBody) -> Value {
    let mut project_ref = Map::new();
    project_ref.insert(
        "project_id".to_string(),
        Value::String(body.project_ref.project_id.clone()),
    );
    project_ref.insert(
        "directory".to_string(),
        body.project_ref
            .directory
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    json!({
        "project_ref": project_ref,
        "line_id": body.line_id,
        "target_id": body.target_id,
        "count": body.count,
        "values": body.values,
        "seeds": body.seeds,
        "by": body.by
    })
}

struct GeneratePlan {
    answer: Value,
    queued: Vec<QueuedTake>,
}

enum GenerateReceipt {
    Replay(Value),
    Planned(GeneratePlan),
}

fn seed_control_default(target: &cineo_voice::targets::Target) -> i64 {
    target
        .manifest
        .get("controls")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|control| control.get("id").and_then(Value::as_str) == Some("seed"))
        .and_then(|control| control.get("default"))
        .and_then(Value::as_i64)
        .unwrap_or(1)
}

fn python_int(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value.trunc() as i64)),
        Value::Bool(value) => Some(i64::from(*value)),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn generate_plan(
    home: &Path,
    workflow_root: &Path,
    project: &VoiceProject,
    body: &VoiceGenerateBody,
) -> Result<GeneratePlan, Response> {
    if !cineo_voice::targets::TARGET_IDS.contains(&body.target_id.as_str()) {
        return Err(store_error(
            "invalid_voice_request",
            "That voice model is not in the catalog",
        ));
    }
    let target =
        cineo_voice::targets::load_target(workflow_root, &body.target_id).map_err(target_error)?;
    std::fs::create_dir_all(&project.output).map_err(|_| io_error())?;
    let root = cineo_voice::state_dir(home).map_err(voice_error)?;
    let state = cineo_voice::read(&root, &project.project_id).map_err(voice_error)?;
    let Some(line) = state_line(&state, &body.line_id).cloned() else {
        return Err(store_error(
            "line_not_found",
            "That line is not in this project",
        ));
    };
    let text = line.get("text").and_then(Value::as_str).unwrap_or("");
    if text.trim().is_empty() {
        return Err(store_error("line_empty", "This line has no text yet"));
    }
    let character = line.get("character").and_then(Value::as_str).unwrap_or("");
    let voice_id = state
        .get("characters")
        .and_then(Value::as_object)
        .and_then(|characters| characters.get(character))
        .and_then(Value::as_str);
    let voice = voice_id
        .and_then(|voice_id| {
            state
                .get("voices")
                .and_then(Value::as_array)
                .and_then(|voices| {
                    voices
                        .iter()
                        .find(|voice| voice.get("id").and_then(Value::as_str) == Some(voice_id))
                })
        })
        .cloned();
    let Some(voice) = voice else {
        return Err(store_error(
            "no_voice",
            &format!("{character} has no voice yet"),
        ));
    };
    let manifest = &target.manifest;
    let voice_from = manifest
        .get("voice_from")
        .and_then(Value::as_str)
        .unwrap_or("");
    let source = voice.get("source").and_then(Value::as_str).unwrap_or("");
    if voice_from != source {
        let need = if voice_from == "clip" {
            "a clip"
        } else {
            "a description"
        };
        return Err(store_error(
            "voice_mismatch",
            &format!(
                "{} speaks from {need}; {} has a {source}",
                manifest
                    .get("engine_label")
                    .and_then(Value::as_str)
                    .unwrap_or("The voice model"),
                voice
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("this voice")
            ),
        ));
    }
    let direction = line.get("direction").and_then(Value::as_str).unwrap_or("");
    let (spoken, warnings) =
        cineo_voice::targets::render_text(text, direction, manifest).map_err(target_error)?;
    let mut clip_wav = None;
    if source == "clip" {
        let Some(clip) = voice.get("clip").filter(|clip| !clip.is_null()).cloned() else {
            return Err(store_error("voice_not_found", "That voice has no clip"));
        };
        let reference = clip
            .get("ref")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let name = clip
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("of this voice");
        let read_roots = cineo_store::roots::resolve_roots(
            home,
            Some((
                &project.project_id,
                Some(project.directory.to_string_lossy().as_ref()),
            )),
            &[],
            &[],
            true,
            cineo_store::roots::Caller::Artist,
        )
        .unwrap_or_else(|_| project.roots.clone());
        let (path, _facts) = index_locate(home, &project.project_id, &reference, &read_roots)
            .map_err(|error| {
                let fact = error.message.trim_end_matches('.').to_string();
                let mut chars = fact.chars();
                let message = chars
                    .next()
                    .map(|first| format!("{}{}", first.to_lowercase(), chars.as_str()))
                    .unwrap_or_default();
                store_error(
                    &error.code,
                    &format!("The voice clip {name} cannot be read: {message}"),
                )
            })?;
        let start = clip.get("in").and_then(Value::as_f64).unwrap_or(0.0);
        let end = clip.get("out").and_then(Value::as_f64);
        clip_wav = Some(
            cineo_voice::runner::cut_clip(
                &path,
                start,
                end,
                &cineo_voice::runner::ffmpeg_path(),
                &root.join("scratch"),
            )
            .map_err(run_error)?,
        );
    }
    let base_seed = body
        .values
        .get("seed")
        .and_then(python_int)
        .or_else(|| voice.get("seed").and_then(python_int))
        .unwrap_or_else(|| seed_control_default(&target));
    let seeds: Vec<i64> = body.seeds.clone().unwrap_or_else(|| {
        (0..body.count)
            .map(|offset| base_seed + offset as i64)
            .collect()
    });
    let mut check_values = body.values.clone();
    check_values.insert("seed".to_string(), json!(seeds[0]));
    cineo_voice::targets::compile_graph(
        &target,
        &spoken,
        &check_values,
        clip_wav.as_ref().map(|_| "check.wav [temp]"),
        voice.get("words").and_then(Value::as_str),
        voice.get("description").and_then(Value::as_str),
    )
    .map_err(target_error)?;
    let batch = batch_id();
    let mut planned = Vec::new();
    let mut queued = Vec::new();
    for seed in seeds {
        let client_request_id = format!("voice-{}", uuid::Uuid::new_v4().simple());
        planned.push(json!({
            "seed": seed,
            "request_id": client_request_id
        }));
        queued.push(QueuedTake {
            project_id: project.project_id.clone(),
            line_id: body.line_id.clone(),
            target_id: body.target_id.clone(),
            seed,
            client_request_id,
            home: PathBuf::new(),
            workflow_root: PathBuf::new(),
            origin: String::new(),
            state: "waiting".to_string(),
            error: None,
            directory: project.directory.clone(),
            project_name: project.name.clone(),
            output: project.output.clone(),
            character: character.to_string(),
            text: text.to_string(),
            spoken: spoken.clone(),
            warnings: warnings.clone(),
            values: body.values.clone(),
            clip_wav: clip_wav.clone(),
            words: voice
                .get("words")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            description: voice
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            voice_name: voice
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("Voice")
                .to_string(),
        });
    }
    Ok(GeneratePlan {
        answer: json!({
            "line_id": line.get("id"),
            "target_id": manifest.get("id"),
            "batch": batch,
            "planned": planned,
            "warnings": warnings
        }),
        queued,
    })
}

fn enqueue_takes(home: &Path, workflow_root: &Path, origin: &str, mut queued: Vec<QueuedTake>) {
    for item in &mut queued {
        item.home = home.to_path_buf();
        item.workflow_root = workflow_root.to_path_buf();
        item.origin = origin.to_string();
    }
    {
        let mut queue = voice_queue().lock().expect("voice queue");
        queue.waiting.append(&mut queued);
    }
    wake_worker();
}

fn wake_worker() {
    let should_start = {
        let mut queue = voice_queue().lock().expect("voice queue");
        if queue.active {
            false
        } else {
            queue.active = true;
            true
        }
    };
    if should_start {
        let spawned = std::thread::Builder::new()
            .name("fs-voice-takes".to_string())
            .spawn(|| {
                let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    voice_queue().lock().expect("voice queue").active = false;
                    return;
                };
                runtime.block_on(run_worker());
            });
        if spawned.is_err() {
            voice_queue().lock().expect("voice queue").active = false;
        }
    }
}

async fn run_worker() {
    loop {
        let item = {
            let mut queue = voice_queue().lock().expect("voice queue");
            let Some(position) = queue
                .waiting
                .iter()
                .position(|entry| entry.state == "waiting")
            else {
                queue.active = false;
                return;
            };
            let mut item = queue.waiting.remove(position);
            item.state = "started".to_string();
            item
        };
        let started = item.clone();
        match run_take(item).await {
            Ok(()) => {}
            Err(error) => {
                let mut queue = voice_queue().lock().expect("voice queue");
                let mut failed = started;
                failed.state = "failed".to_string();
                failed.error = Some(error);
                queue.failed.push(failed);
                if queue.failed.len() > 64 {
                    let extra = queue.failed.len() - 64;
                    queue.failed.drain(..extra);
                }
            }
        }
    }
}

fn comfy_origin(state: &AppState) -> String {
    state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string())
}

async fn upload_clip(origin: &str, data: &[u8], filename: &str) -> Result<String, String> {
    let boundary = format!("----fsvoice{}", uuid::Uuid::new_v4().simple());
    let mut body = Vec::new();
    body.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"type\"\r\n\r\ntemp\r\n")
            .as_bytes(),
    );
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"overwrite\"\r\n\r\ntrue\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"image\"; filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|_| "The engine did not keep the voice clip".to_string())?;
    let response = client
        .post(format!("{origin}/upload/image"))
        .header(
            reqwest::header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body)
        .send()
        .await
        .map_err(|_| "The engine did not keep the voice clip".to_string())?;
    let answer: Value = response
        .json()
        .await
        .map_err(|_| "The engine did not keep the voice clip".to_string())?;
    if answer.get("name").and_then(Value::as_str) != Some(filename)
        || answer.get("type").and_then(Value::as_str) != Some("temp")
        || !answer
            .get("subfolder")
            .is_none_or(|value| value.as_str().is_none_or(str::is_empty))
    {
        return Err("The engine did not keep the voice clip".to_string());
    }
    Ok(format!("{filename} [temp]"))
}

fn execution_error(history: &Value, prompt_id: &str) -> Option<String> {
    let status = history.get(prompt_id)?.get("status")?;
    if status.get("status_str").and_then(Value::as_str) != Some("error") {
        return None;
    }
    for message in status
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if message.get(0).and_then(Value::as_str) == Some("execution_error") {
            if let Some(detail) = message
                .get(1)
                .and_then(|detail| detail.get("exception_message"))
                .and_then(Value::as_str)
            {
                if detail.to_lowercase().contains("unsupported instruct") {
                    return Some(cineo_voice::runner::DESCRIPTION_WORDS_REASON.to_string());
                }
                return Some(format!(
                    "The engine stopped: {}",
                    detail
                        .trim()
                        .lines()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(160)
                        .collect::<String>()
                ));
            }
        }
    }
    Some("The engine stopped".to_string())
}

fn update_take_facts(
    home: &Path,
    project_id: &str,
    studio_job_id: &str,
    facts: Map<String, Value>,
) {
    if let Ok(root) = cineo_voice::state_dir(home) {
        let _ = cineo_voice::update(&root, project_id, |body| {
            if let Some(take) = body
                .get_mut("takes")
                .and_then(Value::as_object_mut)
                .and_then(|takes| takes.get_mut(studio_job_id))
                .and_then(Value::as_object_mut)
            {
                take.insert("facts".to_string(), Value::Object(facts));
            }
            Ok(())
        });
    }
}

fn fail_take(home: &Path, project_id: &str, studio_job_id: &str, message: &str) {
    let _ = cineo_generation::transition_job(home, studio_job_id, "failed", Some("unknown"));
    let error = if message.is_empty() {
        "The take failed".to_string()
    } else {
        message.chars().take(600).collect::<String>()
    };
    if let Ok(root) = cineo_voice::state_dir(home) {
        let _ = cineo_voice::update(&root, project_id, |body| {
            if let Some(facts) = body
                .get_mut("takes")
                .and_then(Value::as_object_mut)
                .and_then(|takes| takes.get_mut(studio_job_id))
                .and_then(Value::as_object_mut)
                .and_then(|take| take.get_mut("facts"))
                .and_then(Value::as_object_mut)
            {
                facts.insert("state".to_string(), json!("failed"));
                facts.insert("error".to_string(), Value::String(error.clone()));
            }
            Ok(())
        });
    }
}

async fn run_take(item: QueuedTake) -> Result<(), String> {
    let home = item.home.as_path();
    let origin = item.origin.as_str();
    let target = cineo_voice::targets::load_target(&item.workflow_root, &item.target_id)
        .map_err(|error| error.message)?;
    let folder = item
        .output
        .join("Voice")
        .join(cineo_voice::runner::safe_name(
            &format!("{} {}", item.character, item.text),
            48,
        ));
    std::fs::create_dir_all(&folder).map_err(|_| "The take could not be started".to_string())?;
    let name = cineo_store::naming::name_for(
        &item.directory,
        Some(&folder),
        &item.project_name,
        "audio",
        None,
        None,
        chrono::Local::now(),
        cineo_voice::runner::TAKE_SUFFIX,
    );
    let save_path = folder.join(&name);
    let mut args = Map::new();
    args.insert(
        "prompt".to_string(),
        Value::String(format!("{}: {}", item.character, item.text)),
    );
    args.insert("seed".to_string(), json!(item.seed));
    args.insert("voice".to_string(), Value::String(item.voice_name.clone()));
    for (key, value) in &item.values {
        if key != "seed" {
            args.insert(key.clone(), value.clone());
        }
    }
    let args = Value::Object(args);
    let record = local_job(
        home,
        &item.project_id,
        "comfyui-local",
        &item.target_id,
        &item.client_request_id,
        args.clone(),
        &save_path,
        &folder,
        &name,
    )
    .map_err(|error| error.message)?;
    let job_id = record.studio_job_id.clone();
    let mut running_facts = Map::new();
    running_facts.insert(
        "target_id".to_string(),
        Value::String(item.target_id.clone()),
    );
    running_facts.insert("seed".to_string(), json!(item.seed));
    running_facts.insert("warnings".to_string(), json!(item.warnings));
    running_facts.insert("state".to_string(), json!("running"));
    if let Ok(root) = cineo_voice::state_dir(home) {
        let _ = cineo_voice::update(&root, &item.project_id, |body| {
            let takes = body.entry("takes".to_string()).or_insert_with(|| json!({}));
            if let Some(takes) = takes.as_object_mut() {
                takes.insert(
                    job_id.clone(),
                    json!({
                        "line_id": item.line_id,
                        "selected": false,
                        "gain_db": 0.0,
                        "facts": running_facts
                    }),
                );
            }
            Ok(())
        });
    }
    let client = match cineo_generation::ComfyClient::new(origin) {
        Ok(client) => client,
        Err(error) => {
            fail_take(home, &item.project_id, &job_id, &error.message);
            return Ok(());
        }
    };
    let reference = match &item.clip_wav {
        Some(data) => {
            let filename = format!("{}.wav", sha256_bytes(data));
            match upload_clip(origin, data, &filename).await {
                Ok(reference) => Some(reference),
                Err(error) => {
                    fail_take(home, &item.project_id, &job_id, &error);
                    return Ok(());
                }
            }
        }
        None => None,
    };
    let graph = match cineo_voice::targets::compile_graph(
        &target,
        &item.spoken,
        &item
            .values
            .clone()
            .into_iter()
            .chain([("seed".to_string(), json!(item.seed))])
            .collect(),
        reference.as_deref(),
        Some(&item.words),
        Some(&item.description),
    ) {
        Ok(graph) => graph,
        Err(error) => {
            fail_take(home, &item.project_id, &job_id, &error.message);
            return Ok(());
        }
    };
    if let Err(error) = client.queue().await {
        fail_take(home, &item.project_id, &job_id, &error.message);
        return Ok(());
    }
    let prompt_id = match client.submit(&graph, "fs-voice").await {
        Ok(prompt_id) => prompt_id,
        Err(error) => {
            fail_take(home, &item.project_id, &job_id, &error.message);
            return Ok(());
        }
    };
    let _ = cineo_generation::transition_job(home, &job_id, "running", None);
    let output_node = target
        .manifest
        .get("output")
        .and_then(|output| output.get("node_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let started = Instant::now();
    let entry = loop {
        if let Ok(history) = client.history(&prompt_id).await {
            if let Some(entry) = history.get(&prompt_id) {
                let status = entry.get("status").cloned().unwrap_or_else(|| json!({}));
                let done = status.get("completed").and_then(Value::as_bool) == Some(true)
                    || matches!(
                        status.get("status_str").and_then(Value::as_str),
                        Some("success" | "error")
                    );
                if done {
                    if let Some(error) = execution_error(&history, &prompt_id) {
                        fail_take(home, &item.project_id, &job_id, &error);
                        return Ok(());
                    }
                    break entry.clone();
                }
            }
        }
        if started.elapsed().as_secs_f64() > cineo_voice::runner::TAKE_TIMEOUT_SECONDS {
            fail_take(home, &item.project_id, &job_id, "The take took too long");
            return Ok(());
        }
        tokio::time::sleep(Duration::from_secs_f64(cineo_voice::runner::POLL_SECONDS)).await;
    };
    let output = entry
        .get("outputs")
        .and_then(|outputs| outputs.get(&output_node))
        .and_then(|node| node.get("audio"))
        .and_then(Value::as_array)
        .and_then(|files| files.first())
        .cloned();
    let Some(output) = output else {
        fail_take(home, &item.project_id, &job_id, "The engine made no sound");
        return Ok(());
    };
    let data = match client.view(&output).await {
        Ok(data) => data,
        Err(error) => {
            fail_take(home, &item.project_id, &job_id, &error.message);
            return Ok(());
        }
    };
    std::fs::create_dir_all(&folder).map_err(|_| "The take could not be written".to_string())?;
    if save_path.exists() {
        fail_take(
            home,
            &item.project_id,
            &job_id,
            "A file of that name is already there",
        );
        return Ok(());
    }
    if let Err(error) = cineo_voice::runner::atomic_write(&save_path, &data) {
        fail_take(home, &item.project_id, &job_id, &error.message);
        return Ok(());
    }
    let measured = match measure_voice(&save_path) {
        Ok(measured) => measured,
        Err(error) => {
            fail_take(home, &item.project_id, &job_id, &error.message);
            return Ok(());
        }
    };
    if measured
        .get("seconds")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        <= 0.0
    {
        fail_take(home, &item.project_id, &job_id, "The take is empty");
        return Ok(());
    }
    let digest = sha256_file(&save_path).unwrap_or_default();
    if let Err(error) = cineo_generation::publish_local_take(
        home,
        &job_id,
        &save_path,
        &digest,
        &json!({"filename": name, "prompt_id": prompt_id}),
    ) {
        fail_take(home, &item.project_id, &job_id, &error.message);
        return Ok(());
    }
    let _ = write_recipe(
        &save_path,
        &job_id,
        &json!({
            "providerId": "comfyui-local",
            "targetId": item.target_id,
            "args": args,
            "saveTo": save_path.to_string_lossy()
        }),
        &[folder.to_string_lossy().to_string()],
    );
    let mut facts = Map::new();
    facts.insert("target_id".to_string(), Value::String(item.target_id));
    facts.insert("seed".to_string(), json!(item.seed));
    facts.insert("warnings".to_string(), json!(item.warnings));
    facts.insert("state".to_string(), json!("ready"));
    facts.insert("seconds".to_string(), measured["seconds"].clone());
    facts.insert("loudness".to_string(), measured["loudness"].clone());
    facts.insert(
        "took_seconds".to_string(),
        json!(round_places(started.elapsed().as_secs_f64(), 2)),
    );
    update_take_facts(home, &item.project_id, &job_id, facts);
    Ok(())
}

pub async fn generate(
    State(state): State<Arc<AppState>>,
    Json(body): Json<VoiceGenerateBody>,
) -> Response {
    if !valid_line_id(&body.line_id) {
        return request_error("The line identity is invalid");
    }
    if body.target_id.is_empty() || body.target_id.chars().count() > 64 {
        return request_error("The voice target is invalid");
    }
    if !(1..=VOICE_TAKES_MAX).contains(&body.count) {
        return request_error("count must be 1 to 8");
    }
    if let Some(seeds) = &body.seeds {
        if seeds.is_empty() || seeds.len() > VOICE_TAKES_MAX as usize {
            return request_error("seeds must hold 1 to 8 values");
        }
    }
    if !validate_author(&body.by) {
        return request_error("by must be artist or hermes");
    }
    if let Some(request_id) = &body.request_id {
        if !valid_request_id(request_id) {
            return request_error("The request identity is invalid");
        }
    }
    let project = match load_project(&state, &body.project_ref) {
        Ok(project) => project,
        Err(response) => return response,
    };
    let home = state.layout.home.clone();
    let workflow_root = targets_root(&state);
    if let Some(request_id) = &body.request_id {
        let digest = sha256_bytes(sorted_json(&generate_request_value(&body)).as_bytes());
        let body_for_plan = VoiceGenerateBody {
            project_ref: body.project_ref.clone(),
            line_id: body.line_id.clone(),
            target_id: body.target_id.clone(),
            count: body.count,
            values: body.values.clone(),
            seeds: body.seeds.clone(),
            by: body.by.clone(),
            request_id: None,
        };
        let plan_home = home.clone();
        let plan_root = workflow_root.clone();
        let plan_project = project.clone();
        let request_id = request_id.clone();
        let result = tokio::task::spawn_blocking(move || -> Result<GenerateReceipt, Response> {
            let _guard = requests_lock().lock().expect("voice requests");
            let requests = requests_read(&plan_home, &plan_project.project_id)?;
            if let Some(kept) = requests.get(&request_id) {
                if kept.get("digest").and_then(Value::as_str) != Some(digest.as_str()) {
                    return Err(store_error(
                        "request_id_reused",
                        "This request_id already made another batch",
                    ));
                }
                let mut answer = kept.get("answer").cloned().unwrap_or_else(|| json!({}));
                if let Some(object) = answer.as_object_mut() {
                    object.insert("replayed".to_string(), Value::Bool(true));
                }
                return Ok(GenerateReceipt::Replay(answer));
            }
            let plan = generate_plan(&plan_home, &plan_root, &plan_project, &body_for_plan)?;
            let mut requests = requests;
            requests.insert(
                request_id,
                json!({
                    "digest": digest,
                    "answer": plan.answer,
                    "at": chrono::Utc::now().timestamp_micros() as f64 / 1_000_000.0
                }),
            );
            requests_write(&plan_home, &plan_project.project_id, &requests)?;
            Ok(GenerateReceipt::Planned(plan))
        })
        .await;
        let receipt = match result {
            Ok(Ok(receipt)) => receipt,
            Ok(Err(response)) => return response,
            Err(_) => {
                return json_error(
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    "voice_internal_error",
                    "Continuo could not finish this voice request",
                )
            }
        };
        return match receipt {
            GenerateReceipt::Replay(answer) => Json(answer).into_response(),
            GenerateReceipt::Planned(plan) => {
                enqueue_takes(&home, &workflow_root, &comfy_origin(&state), plan.queued);
                let mut answer = plan.answer;
                if let Some(object) = answer.as_object_mut() {
                    object.insert("replayed".to_string(), Value::Bool(false));
                }
                Json(answer).into_response()
            }
        };
    }
    let plan_home = home.clone();
    let plan_root = workflow_root.clone();
    let plan_project = project.clone();
    match tokio::task::spawn_blocking(move || {
        generate_plan(&plan_home, &plan_root, &plan_project, &body)
    })
    .await
    {
        Ok(Ok(plan)) => {
            enqueue_takes(
                &state.layout.home,
                &workflow_root,
                &comfy_origin(&state),
                plan.queued,
            );
            let mut answer = plan.answer;
            if let Some(object) = answer.as_object_mut() {
                object.insert("replayed".to_string(), Value::Bool(false));
            }
            Json(answer).into_response()
        }
        Ok(Err(response)) => response,
        Err(_) => json_error(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "voice_internal_error",
            "Continuo could not finish this voice request",
        ),
    }
}
