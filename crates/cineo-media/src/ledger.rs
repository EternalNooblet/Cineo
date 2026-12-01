use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use crate::{Picture, Take};

pub(crate) fn plugin_roots(home: &Path) -> Vec<PathBuf> {
    ["film-suite", "flux3-console"]
        .iter()
        .map(|id| home.join("plugin-data").join(id))
        .filter(|path| path.is_dir())
        .collect()
}

fn first_file(home: &Path, name: &str) -> Option<PathBuf> {
    plugin_roots(home)
        .into_iter()
        .map(|root| root.join(name))
        .find(|path| path.is_file())
}

fn open(path: &Path) -> Option<Connection> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .or_else(|_| Connection::open(path))
    .ok()?;
    let _ = connection.busy_timeout(std::time::Duration::from_secs(5));
    Some(connection)
}

fn owner_scopes(home: &Path) -> HashMap<String, String> {
    let Some(path) = first_file(home, "image-context-owners.sqlite3") else {
        return HashMap::new();
    };
    let Some(connection) = open(&path) else {
        return HashMap::new();
    };
    let Ok(mut statement) =
        connection.prepare("SELECT context_id, owner_scope FROM image_context_owners")
    else {
        return HashMap::new();
    };
    let Ok(rows) = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    }) else {
        return HashMap::new();
    };
    rows.flatten().collect()
}

fn scope_from_request(client_request_id: &str) -> Option<String> {
    let rest = client_request_id.strip_prefix("import:")?;
    let mut parts = rest.split(':');
    let prefix = parts.next()?;
    let project = parts.next()?;
    if prefix != "film_owner" {
        return None;
    }
    Some(format!("film_owner:{project}"))
}

fn material_root(home: &Path) -> Option<PathBuf> {
    plugin_roots(home)
        .into_iter()
        .map(|root| root.join("image-materials"))
        .find(|path| path.is_dir())
}

fn material_path(root: &Path, job: &Value, artifact: &Value) -> Option<PathBuf> {
    let publication = job.get("publication_path").and_then(Value::as_str);
    if let Some(relative) = publication {
        let path = root.join(relative);
        if path.is_file() {
            return Some(path);
        }
    }
    let sha = artifact.get("artifact_sha256").and_then(Value::as_str)?;
    let format = artifact
        .get("format")
        .and_then(Value::as_str)
        .unwrap_or("png");
    let extension = match format {
        "jpeg" | "jpg" => "jpg",
        "webp" => "webp",
        "tiff" => "tiff",
        _ => "png",
    };
    Some(root.join("materials").join(format!("{sha}.{extension}")))
}

fn time_of(path: &Path) -> Option<f64> {
    path.metadata()
        .ok()
        .and_then(|meta| meta.modified().ok())
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|value| value.as_secs_f64())
}

fn prompt_of(snapshot: &Value) -> String {
    snapshot
        .get("artist_input")
        .and_then(|value| value.get("prompt"))
        .and_then(Value::as_str)
        .or_else(|| {
            snapshot
                .get("effective_input")
                .and_then(|value| value.get("imported"))
                .and_then(|value| value.get("file_name"))
                .and_then(Value::as_str)
        })
        .unwrap_or("")
        .to_string()
}

fn picture_from_job(job: &Value, owner_scope: &str, root: &Path) -> Option<Picture> {
    if job.get("state").and_then(Value::as_str) != Some("published") {
        return None;
    }
    let snapshot = job.get("request_snapshot")?;
    if snapshot.get("operation").and_then(Value::as_str) == Some("edit") {
        return None;
    }
    let artifact = job.get("artifact")?;
    let sha = artifact.get("artifact_sha256").and_then(Value::as_str)?;
    let width = artifact.get("width").and_then(Value::as_u64)? as u32;
    let height = artifact.get("height").and_then(Value::as_u64)? as u32;
    let path = material_path(root, job, artifact)?;
    let prompt = prompt_of(snapshot);
    let source_sha256 = snapshot
        .get("effective_input")
        .and_then(|value| value.get("imported"))
        .and_then(|value| value.get("source_sha256"))
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let target_id = job
        .get("provider")
        .and_then(|value| value.get("target_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Some(Picture {
        image_producer_job_id: job
            .get("image_producer_job_id")
            .and_then(Value::as_str)?
            .to_string(),
        owner_scope: owner_scope.to_string(),
        prompt,
        width,
        height,
        imported: target_id == "filmsuite-import-v1",
        target_id,
        source_sha256,
        finished_at: time_of(&path),
        mime_type: artifact
            .get("mime_type")
            .and_then(Value::as_str)
            .unwrap_or("image/png")
            .to_string(),
        sha256: sha.to_string(),
        path,
    })
}

pub(crate) fn images(home: &Path, owner_scope: &str) -> Vec<Picture> {
    let Some(path) = first_file(home, "image-producer-jobs.sqlite3") else {
        return Vec::new();
    };
    let Some(connection) = open(&path) else {
        return Vec::new();
    };
    let Some(root) = material_root(home) else {
        return Vec::new();
    };
    let owners = owner_scopes(home);
    let Ok(mut statement) = connection
        .prepare("SELECT job_json FROM image_producer_jobs ORDER BY rowid DESC LIMIT 2000")
    else {
        return Vec::new();
    };
    let Ok(rows) = statement.query_map([], |row| row.get::<_, String>(0)) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for raw in rows.flatten() {
        let Ok(job) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let context = job
            .get("request_snapshot")
            .and_then(|value| value.get("context_basis"))
            .and_then(|value| value.get("context_id"))
            .and_then(Value::as_str);
        let scope = context
            .and_then(|context| owners.get(context).cloned())
            .or_else(|| {
                job.get("client_request_id")
                    .and_then(Value::as_str)
                    .and_then(scope_from_request)
            });
        if scope.as_deref() != Some(owner_scope) {
            continue;
        }
        if let Some(picture) = picture_from_job(&job, owner_scope, &root) {
            out.push(picture);
        }
    }
    out
}

pub(crate) fn image(home: &Path, job_id: &str) -> Option<Picture> {
    let path = first_file(home, "image-producer-jobs.sqlite3")?;
    let connection = open(&path)?;
    let root = material_root(home)?;
    let owners = owner_scopes(home);
    let mut statement = connection
        .prepare("SELECT job_json FROM image_producer_jobs WHERE image_producer_job_id = ?1")
        .ok()?;
    let raw: String = statement.query_row([job_id], |row| row.get(0)).ok()?;
    let job: Value = serde_json::from_str(&raw).ok()?;
    let context = job
        .get("request_snapshot")
        .and_then(|value| value.get("context_basis"))
        .and_then(|value| value.get("context_id"))
        .and_then(Value::as_str);
    let scope = context
        .and_then(|context| owners.get(context).cloned())
        .or_else(|| {
            job.get("client_request_id")
                .and_then(Value::as_str)
                .and_then(scope_from_request)
        })?;
    picture_from_job(&job, &scope, &root)
}

pub(crate) fn job(home: &Path, job_id: &str) -> Option<Value> {
    let path = first_file(home, "image-producer-jobs.sqlite3")?;
    let connection = open(&path)?;
    let mut statement = connection
        .prepare("SELECT job_json FROM image_producer_jobs WHERE image_producer_job_id = ?1")
        .ok()?;
    let raw: String = statement.query_row([job_id], |row| row.get(0)).ok()?;
    serde_json::from_str::<Value>(&raw).ok()
}

pub(crate) fn set_job_state(
    home: &Path,
    job_id: &str,
    state: &str,
    reason: Option<&str>,
) -> Option<Value> {
    let path = first_file(home, "image-producer-jobs.sqlite3")?;
    let connection = Connection::open(&path).ok()?;
    let raw: String = connection
        .query_row(
            "SELECT job_json FROM image_producer_jobs WHERE image_producer_job_id = ?1",
            [job_id],
            |row| row.get(0),
        )
        .ok()?;
    let mut job: Value = serde_json::from_str(&raw).ok()?;
    job["state"] = Value::String(state.to_string());
    if let Some(reason) = reason {
        job["failure_reason"] = Value::String(reason.to_string());
    }
    let encoded = serde_json::to_string(&job).ok()?;
    connection
        .execute(
            "UPDATE image_producer_jobs SET job_json = ?1, state = ?2 WHERE image_producer_job_id = ?3",
            rusqlite::params![encoded, state, job_id],
        )
        .ok()?;
    Some(job)
}

pub(crate) fn job_owner(home: &Path, job: &Value) -> String {
    let owners = owner_scopes(home);
    let context = job
        .get("request_snapshot")
        .and_then(|value| value.get("context_basis"))
        .and_then(|value| value.get("context_id"))
        .and_then(Value::as_str);
    context
        .and_then(|context| owners.get(context).cloned())
        .or_else(|| {
            job.get("client_request_id")
                .and_then(Value::as_str)
                .and_then(scope_from_request)
        })
        .unwrap_or_else(|| "film_owner:scratch".to_string())
}

fn private_destinations(home: &Path) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for root in plugin_roots(home) {
        let directory = root.join("v4-private").join("records");
        let Ok(entries) = std::fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.path().extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(entry.path()) else {
                continue;
            };
            let Ok(record) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            let Some(job_id) = record.get("studio_job_id").and_then(Value::as_str) else {
                continue;
            };
            let Some(destination) = record.get("destination").and_then(Value::as_str) else {
                continue;
            };
            out.entry(job_id.to_string())
                .or_insert_with(|| destination.to_string());
        }
    }
    out
}

fn audio_suffix(path: &str) -> bool {
    matches!(
        Path::new(path)
            .extension()
            .and_then(|value| value.to_str())
            .map(|value| value.to_ascii_lowercase())
            .as_deref(),
        Some("wav" | "mp3" | "flac" | "opus" | "ogg" | "oga" | "m4a" | "aac")
    )
}

fn label(text: &str) -> String {
    let value = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if value.chars().count() > 120 {
        let mut out: String = value.chars().take(119).collect();
        out.push('\u{2026}');
        out
    } else {
        value
    }
}

fn setting(value: &Value) -> Option<Value> {
    match value {
        Value::Bool(_) => Some(value.clone()),
        Value::Number(number) => {
            if number.as_i64().is_some() {
                Some(value.clone())
            } else {
                number
                    .as_f64()
                    .filter(|value| value.is_finite())
                    .map(Value::from)
            }
        }
        Value::String(text) if text.chars().count() <= 40 && !text.contains(['/', '\\', ':']) => {
            Some(value.clone())
        }
        _ => None,
    }
}

type TakeRow = (
    String,
    Option<String>,
    String,
    String,
    String,
    Option<f64>,
    Option<String>,
    Value,
    Option<String>,
);

fn take_of(row: TakeRow, destinations: &HashMap<String, String>) -> Option<Take> {
    let (
        job_id,
        published_path,
        requested_basename,
        _provider_id,
        target_id,
        completed_at,
        frozen_destination,
        request,
        _project,
    ) = row;
    let args = request
        .get("args")
        .cloned()
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    let prompt = args
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let path_text = published_path
        .filter(|value| !value.is_empty())
        .or_else(|| frozen_destination.filter(|value| !value.is_empty()))
        .or_else(|| destinations.get(&job_id).cloned());
    let path = path_text.map(PathBuf::from);
    let kind_source = path
        .as_ref()
        .and_then(|path| path.to_str())
        .unwrap_or(&requested_basename);
    let kind = if audio_suffix(kind_source) {
        "audio"
    } else {
        "video"
    };
    let mut settings = serde_json::Map::new();
    for key in [
        "duration_seconds",
        "seed",
        "aspect_ratio",
        "resolution",
        "fps",
        "audio",
        "generate_audio",
        "grounding",
        "version",
    ] {
        if let Some(value) = args.get(key).and_then(setting) {
            settings.insert(key.to_string(), value);
        }
    }
    let has_file = path.as_ref().is_some_and(|path| path.is_file());
    let label_text = if prompt.trim().is_empty() {
        requested_basename.as_str()
    } else {
        prompt.as_str()
    };
    Some(Take {
        studio_job_id: job_id,
        kind: kind.to_string(),
        prompt: prompt.clone(),
        label: label(label_text),
        settings: Value::Object(settings),
        target_id: target_id.clone(),
        finished_at: completed_at,
        has_file,
        path: path.filter(|_| has_file),
    })
}

fn row_project(project_id: Option<&str>, request: &Value) -> Option<String> {
    project_id.map(ToString::to_string).or_else(|| {
        request
            .get("project_id")
            .and_then(Value::as_str)
            .map(ToString::to_string)
    })
}

pub(crate) fn takes(home: &Path, project_id: &str) -> Vec<Take> {
    let Some(path) = first_file(home, "generation-jobs.sqlite3") else {
        return Vec::new();
    };
    let Some(connection) = open(&path) else {
        return Vec::new();
    };
    let Ok(mut statement) = connection.prepare(
        "SELECT studio_job_id, project_id, state, target_id, provider_id, requested_basename, \
         published_path, completed_at, request_json, frozen_destination \
         FROM studio_jobs ORDER BY created_at DESC, rowid DESC LIMIT 2000",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, String>(5)?,
            row.get::<_, Option<String>>(6)?,
            row.get::<_, Option<f64>>(7)?,
            row.get::<_, String>(8)?,
            row.get::<_, Option<String>>(9)?,
        ))
    }) else {
        return Vec::new();
    };
    let destinations = private_destinations(home);
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for row in rows.flatten() {
        let (
            job_id,
            project_column,
            state,
            target_id,
            provider_id,
            requested_basename,
            published_path,
            completed_at,
            request_raw,
            frozen_destination,
        ) = row;
        if state != "ready" {
            continue;
        }
        let Ok(request) = serde_json::from_str::<Value>(&request_raw) else {
            continue;
        };
        if row_project(project_column.as_deref(), &request).as_deref() != Some(project_id) {
            continue;
        }
        if !seen.insert(job_id.clone()) {
            continue;
        }
        let Some(take) = take_of(
            (
                job_id,
                published_path,
                requested_basename,
                provider_id,
                target_id,
                completed_at,
                frozen_destination,
                request,
                project_column,
            ),
            &destinations,
        ) else {
            continue;
        };
        out.push(take);
    }
    out
}

pub(crate) fn take(home: &Path, job_id: &str) -> Option<Take> {
    let path = first_file(home, "generation-jobs.sqlite3")?;
    let connection = open(&path)?;
    let destinations = private_destinations(home);
    let mut statement = connection
        .prepare(
            "SELECT studio_job_id, project_id, state, target_id, provider_id, requested_basename, \
             published_path, completed_at, request_json, frozen_destination \
             FROM studio_jobs WHERE studio_job_id = ?1",
        )
        .ok()?;
    let row = statement
        .query_row([job_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, Option<f64>>(7)?,
                row.get::<_, String>(8)?,
                row.get::<_, Option<String>>(9)?,
            ))
        })
        .ok()?;
    let (
        _job_id,
        project_column,
        state,
        target_id,
        provider_id,
        requested_basename,
        published_path,
        completed_at,
        request_raw,
        frozen_destination,
    ) = row;
    if state != "ready" {
        return None;
    }
    let request: Value = serde_json::from_str(&request_raw).ok()?;
    let _ = row_project(project_column.as_deref(), &request);
    take_of(
        (
            job_id.to_string(),
            published_path,
            requested_basename,
            provider_id,
            target_id,
            completed_at,
            frozen_destination,
            request,
            project_column,
        ),
        &destinations,
    )
}
