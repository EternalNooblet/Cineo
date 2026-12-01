//! Read-only projection of the generation ledgers for the Jobs panel.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};

pub mod mctx;
pub mod take_facts;

const IMAGE_SCHEMA: &str = "image-producer-jobs.sqlite3";
const VIDEO_SCHEMA: &str = "generation-jobs.sqlite3";
const JOBS_SCHEMA: &str = "studio.jobs-list/1";

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct GenerationError {
    pub code: String,
    pub message: String,
}

impl GenerationError {
    pub fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
        }
    }
}

fn plugin_roots(home: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for base in [
        home.join("plugin-data"),
        home.join("hermes").join("plugin-data"),
    ] {
        for id in ["film-suite", "flux3-console"] {
            let path = base.join(id);
            if path.is_dir() {
                out.push(path);
            }
        }
    }
    out
}

fn first_file(home: &Path, name: &str) -> Option<PathBuf> {
    plugin_roots(home)
        .into_iter()
        .map(|root| root.join(name))
        .find(|path| path.is_file())
}

fn open_write(path: &Path) -> Option<Connection> {
    let connection = Connection::open(path).ok()?;
    let _ = connection.busy_timeout(std::time::Duration::from_secs(5));
    Some(connection)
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

fn owner_from_request(client_request_id: &str) -> Option<String> {
    let rest = client_request_id.strip_prefix("import:")?;
    let mut parts = rest.split(':');
    let kind = parts.next()?;
    let project = parts.next()?;
    (kind == "film_owner").then(|| format!("film_owner:{project}"))
}

fn epoch(row: &rusqlite::Row<'_>, name: &str) -> Option<f64> {
    row.get::<_, Option<f64>>(name).ok().flatten()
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

fn image_state(raw: &str) -> &'static str {
    match raw {
        "accepted" | "submitting" | "queued" => "queued",
        "running" => "running",
        "ready" | "ingested" | "published" => "done",
        "failed" | "quarantined" => "failed",
        "cancelled" => "cancelled",
        _ => "queued",
    }
}

fn image_prompt(snapshot: &Value) -> String {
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

fn list_images(home: &Path, owner_scope: &str) -> Vec<Value> {
    let Some(path) = first_file(home, IMAGE_SCHEMA) else {
        return Vec::new();
    };
    let Some(connection) = open(&path) else {
        return Vec::new();
    };
    let owners = owner_scopes(home);
    let Ok(mut statement) =
        connection.prepare("SELECT * FROM image_producer_jobs ORDER BY rowid DESC LIMIT 2000")
    else {
        return Vec::new();
    };
    let Ok(rows) = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>("image_producer_job_id")?,
            row.get::<_, String>("state")?,
            row.get::<_, String>("request_snapshot_json")?,
            row.get::<_, String>("job_json")?,
            epoch(row, "created_at"),
            epoch(row, "submitted_at"),
            epoch(row, "updated_at"),
        ))
    }) else {
        return Vec::new();
    };
    let mut jobs = Vec::new();
    for row in rows.flatten() {
        let (job_id, state, snapshot_raw, job_raw, created_at, submitted_at, updated_at) = row;
        let Ok(snapshot) = serde_json::from_str::<Value>(&snapshot_raw) else {
            continue;
        };
        let job: Value = serde_json::from_str(&job_raw).unwrap_or_else(|_| json!({}));
        let context = snapshot
            .get("context_basis")
            .and_then(|value| value.get("context_id"))
            .and_then(Value::as_str);
        let scope = context
            .and_then(|context| owners.get(context).cloned())
            .or_else(|| {
                job.get("client_request_id")
                    .and_then(Value::as_str)
                    .and_then(owner_from_request)
            });
        if scope.as_deref() != Some(owner_scope) {
            continue;
        }
        let raw = job
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or(&state)
            .to_string();
        let prompt = image_prompt(&snapshot);
        let run_key = job
            .get("idempotency_key")
            .and_then(Value::as_str)
            .unwrap_or("");
        let target_id = job
            .get("provider")
            .and_then(|value| value.get("target_id"))
            .cloned()
            .unwrap_or(Value::Null);
        let error = job
            .get("failure_reason")
            .or_else(|| job.get("quarantine_reason"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let view = if raw == "quarantined"
            && job.get("quarantine_reason").and_then(Value::as_str) == Some("cancel_unknown")
        {
            "cancelled"
        } else {
            image_state(&raw)
        };
        jobs.push(json!({
            "module": "image",
            "job_id": job_id,
            "state": view,
            "raw_state": raw,
            "label": label(&prompt),
            "result_name": null,
            "target_id": target_id,
            "created_at": created_at,
            "started_at": submitted_at,
            "finished_at": if matches!(view, "done" | "failed" | "cancelled") { updated_at.map(Value::from).unwrap_or(Value::Null) } else { Value::Null },
            "error": error.map(|value| label(&value)),
            "reason_code": null,
            "_run_key": run_key,
            "model_label": null
        }));
    }
    jobs
}

fn fold_runs(mut rows: Vec<Value>) -> Vec<Value> {
    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Vec<(u64, Value)>> = HashMap::new();
    for mut row in rows.drain(..) {
        let key = row
            .get("_run_key")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if let Some(object) = row.as_object_mut() {
            object.remove("_run_key");
        }
        let (base, index) = match key.split_once(":run-") {
            Some((base, index)) if index.parse::<u64>().is_ok() && !index.starts_with('0') => {
                (base.to_string(), index.parse::<u64>().unwrap_or(0))
            }
            _ => (
                if key.is_empty() {
                    row.get("job_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string()
                } else {
                    key.clone()
                },
                0,
            ),
        };
        if !groups.contains_key(&base) {
            order.push(base.clone());
        }
        groups.entry(base).or_default().push((index, row));
    }
    let mut out = Vec::new();
    for base in order {
        let mut members = groups.remove(&base).unwrap_or_default();
        members.sort_by_key(|(index, _)| *index);
        let Some((_, first)) = members.first() else {
            continue;
        };
        let mut head = first.clone();
        if members.len() > 1 {
            let states: Vec<&str> = members
                .iter()
                .filter_map(|(_, row)| row.get("state").and_then(Value::as_str))
                .collect();
            let state = if states.contains(&"running")
                || (states.contains(&"queued")
                    && states
                        .iter()
                        .any(|state| !matches!(*state, "running" | "queued")))
            {
                "running"
            } else if states.contains(&"queued") {
                "queued"
            } else if states.contains(&"failed") {
                "failed"
            } else if states.iter().all(|state| *state == "cancelled") {
                "cancelled"
            } else {
                "done"
            };
            head["state"] = Value::String(state.to_string());
            let settled: Vec<&Value> = members
                .iter()
                .map(|(_, row)| row)
                .filter(|row| {
                    !matches!(
                        row.get("state").and_then(Value::as_str),
                        Some("running" | "queued")
                    )
                })
                .collect();
            if matches!(state, "running" | "queued") {
                head["finished_at"] = Value::Null;
            } else {
                let latest = settled
                    .iter()
                    .filter_map(|row| row.get("finished_at").and_then(Value::as_f64))
                    .fold(None, |max: Option<f64>, value| {
                        Some(max.map_or(value, |max| max.max(value)))
                    });
                head["finished_at"] = latest.map(Value::from).unwrap_or(Value::Null);
            }
            let earliest = members
                .iter()
                .filter_map(|(_, row)| row.get("started_at").and_then(Value::as_f64))
                .fold(None, |min: Option<f64>, value| {
                    Some(min.map_or(value, |min| min.min(value)))
                });
            head["started_at"] = earliest.map(Value::from).unwrap_or(Value::Null);
            if state != "failed" {
                head["error"] = Value::Null;
                head["reason_code"] = Value::Null;
            }
            head["run"] = json!({
                "size": members.len(),
                "settled": settled.len(),
                "failed": settled.iter().filter(|row| row.get("state").and_then(Value::as_str) == Some("failed")).count()
            });
        }
        out.push(head);
    }
    out
}

fn video_state(raw: &str) -> &'static str {
    match raw {
        "submitting" | "queued" => "queued",
        "running" => "running",
        "ready" => "done",
        "failed" | "moderated" => "failed",
        "cancelled" => "cancelled",
        _ => "queued",
    }
}

fn list_videos(home: &Path, project_id: Option<&str>) -> Vec<Value> {
    let Some(path) = first_file(home, VIDEO_SCHEMA) else {
        return Vec::new();
    };
    let Some(connection) = open(&path) else {
        return Vec::new();
    };
    let Ok(mut statement) = connection.prepare(
        "SELECT studio_job_id, project_id, state, target_id, requested_basename, published_path, \
         request_json, created_at, running_at, completed_at, reason_code \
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
            row.get::<_, Option<String>>(5)?,
            row.get::<_, String>(6)?,
            epoch(row, "created_at"),
            epoch(row, "running_at"),
            epoch(row, "completed_at"),
            row.get::<_, Option<String>>(10)?,
        ))
    }) else {
        return Vec::new();
    };
    let mut jobs = Vec::new();
    for row in rows.flatten() {
        let (
            job_id,
            project_column,
            raw_state,
            target_id,
            requested_basename,
            published_path,
            request_raw,
            created_at,
            running_at,
            completed_at,
            reason_code,
        ) = row;
        let request: Value = serde_json::from_str(&request_raw).unwrap_or_else(|_| json!({}));
        let effective = project_column.or_else(|| {
            request
                .get("project_id")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        });
        if effective.as_deref() != project_id {
            continue;
        }
        let mut raw = raw_state;
        let mut reason = reason_code;
        if raw == "ready"
            && published_path
                .as_deref()
                .is_some_and(|path| !path.is_empty() && !Path::new(path).is_file())
        {
            raw = "failed".to_string();
            reason = Some("output_missing".to_string());
        }
        let prompt = request
            .get("args")
            .and_then(|args| args.get("prompt"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let view = video_state(&raw);
        jobs.push(json!({
            "module": "shoot",
            "job_id": job_id,
            "state": view,
            "raw_state": raw,
            "label": label(if prompt.is_empty() { &requested_basename } else { prompt }),
            "result_name": requested_basename,
            "target_id": target_id,
            "created_at": created_at,
            "started_at": running_at,
            "finished_at": completed_at,
            "error": if matches!(view, "failed") { reason.clone().map(Value::String).unwrap_or(Value::Null) } else { Value::Null },
            "reason_code": if matches!(view, "failed") { reason.map(Value::String).unwrap_or(Value::Null) } else { Value::Null }
        }));
    }
    jobs
}

const DISMISSED_SCHEMA: &str = "studio.jobs-dismissed/1";
const DISMISSED_MAX: usize = 500;

fn dismissed_leaf(owner_scope: &str) -> String {
    owner_scope
        .strip_prefix("film_owner:")
        .unwrap_or(owner_scope)
        .to_string()
}

fn cache_only(root: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    entries.flatten().all(|entry| {
        matches!(
            entry.file_name().to_str(),
            Some("lora-library" | "style-thumbs" | "engines")
        ) && entry.path().is_dir()
    })
}

/// `state_root` from `legacy_plugin_migration.py`, for the jobs-dismissed leaf.
fn dismissed_path(home: &Path, owner_scope: &str) -> PathBuf {
    let parent = home.join("hermes");
    let legacy = parent.join("flux3-console");
    let current = parent.join("film-suite");
    let relative = PathBuf::from("jobs-dismissed").join(format!(
        "jobs-dismissed-{}.json",
        dismissed_leaf(owner_scope)
    ));
    let legacy_leaf = legacy.join(&relative);
    let current_leaf = current.join(&relative);
    match (legacy_leaf.is_file(), current_leaf.is_file()) {
        (true, false) => legacy,
        (false, true) => current,
        (true, true) => legacy,
        (false, false) => {
            if legacy.is_dir() && (!current.is_dir() || cache_only(&current)) {
                legacy
            } else {
                current
            }
        }
    }
}

fn dismissed_ids(home: &Path, owner_scope: &str) -> HashSet<String> {
    let path = dismissed_path(home, owner_scope)
        .join("jobs-dismissed")
        .join(format!(
            "jobs-dismissed-{}.json",
            dismissed_leaf(owner_scope)
        ));
    let Ok(raw) = std::fs::read_to_string(path) else {
        return HashSet::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&raw) else {
        return HashSet::new();
    };
    value
        .get("job_ids")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(ToString::to_string)
        .collect()
}

fn valid_job_id(value: &str) -> bool {
    (1..=96).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b':' | b'-'))
}

fn dismissed_document(owner_scope: &str, ids: &[String]) -> Vec<u8> {
    // `json.dump` uses ", " and ": " separators; job ids are safe ASCII.
    let ids = ids
        .iter()
        .map(|id| format!("\"{id}\""))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "{{\"schema\": \"{DISMISSED_SCHEMA}\", \"owner_scope\": \"{owner_scope}\", \"job_ids\": [{ids}]}}"
    )
    .into_bytes()
}

pub fn dismiss_jobs(
    home: &Path,
    owner_scope: &str,
    requested: Option<&[String]>,
    all_failed: bool,
) -> Result<Value, GenerationError> {
    let requested: Vec<String> = requested.map(<[String]>::to_vec).unwrap_or_default();
    if !all_failed && requested.is_empty() {
        return Err(GenerationError::new(
            "invalid_request",
            "Name the jobs to dismiss, or all failed.",
        ));
    }
    if requested.iter().any(|id| !valid_job_id(id)) {
        return Err(GenerationError::new(
            "invalid_request",
            "A job id is not valid.",
        ));
    }
    let project_id = owner_scope
        .strip_prefix("film_owner:")
        .filter(|value| *value != "scratch");
    let mut listed = fold_runs(list_images(home, owner_scope));
    listed.extend(list_videos(home, project_id));
    let dismissable = |state: &str| matches!(state, "failed" | "cancelled" | "refused");
    let wanted: Vec<String> = if all_failed {
        listed
            .iter()
            .filter(|job| {
                job.get("state")
                    .and_then(Value::as_str)
                    .is_some_and(dismissable)
            })
            .filter_map(|job| job.get("job_id").and_then(Value::as_str))
            .map(ToString::to_string)
            .collect()
    } else {
        let mut wanted: Vec<String> = Vec::new();
        for id in &requested {
            if wanted.contains(id) {
                continue;
            }
            let Some(job) = listed
                .iter()
                .find(|job| job.get("job_id").and_then(Value::as_str) == Some(id.as_str()))
            else {
                return Err(GenerationError::new(
                    "job_not_found",
                    "That job is not in this list.",
                ));
            };
            let state = job.get("state").and_then(Value::as_str).unwrap_or("");
            if matches!(state, "running" | "queued") {
                return Err(GenerationError::new(
                    "job_running",
                    "A running job cannot be dismissed. Stop it first.",
                ));
            }
            if !dismissable(state) {
                return Err(GenerationError::new(
                    "job_not_failed",
                    "Only a failed or cancelled job can be dismissed.",
                ));
            }
            wanted.push(id.clone());
        }
        wanted
    };
    let path = dismissed_path(home, owner_scope)
        .join("jobs-dismissed")
        .join(format!(
            "jobs-dismissed-{}.json",
            dismissed_leaf(owner_scope)
        ));
    let mut kept: Vec<String> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|value| value.get("job_ids").and_then(Value::as_array).cloned())
        .into_iter()
        .flatten()
        .filter_map(|value| value.as_str().map(ToString::to_string))
        .collect();
    for id in &wanted {
        if !kept.contains(id) {
            kept.push(id.clone());
        }
    }
    if kept.len() > DISMISSED_MAX {
        kept.drain(..kept.len() - DISMISSED_MAX);
    }
    cineo_store::atomic_write(&path, &dismissed_document(owner_scope, &kept), 0o600).map_err(
        |_| GenerationError::new("jobs_io_failed", "The dismissed jobs could not be saved."),
    )?;
    Ok(json!({
        "ok": true,
        "reason_code": null,
        "message": null,
        "owner_scope": owner_scope,
        "dismissed": wanted
    }))
}

pub fn published_take_path(
    home: &Path,
    project_id: &str,
    job_id: &str,
) -> Option<std::path::PathBuf> {
    let path = first_file(home, VIDEO_SCHEMA)?;
    let connection = open(&path)?;
    let published: Option<String> = connection
        .query_row(
            "SELECT published_path FROM studio_jobs \
             WHERE studio_job_id = ?1 AND project_id = ?2 AND state = 'ready'",
            rusqlite::params![job_id, project_id],
            |row| row.get(0),
        )
        .ok();
    let published = published?;
    if published.is_empty() {
        return None;
    }
    let path = std::path::PathBuf::from(published);
    path.is_file().then_some(path)
}

pub fn reconcile_ready_outputs(home: &Path) -> Vec<String> {
    let Some(path) = first_file(home, VIDEO_SCHEMA) else {
        return Vec::new();
    };
    let Some(connection) = open(&path) else {
        return Vec::new();
    };
    let Ok(mut statement) = connection.prepare(
        "SELECT studio_job_id, published_path FROM studio_jobs          WHERE state = 'ready' AND published_path IS NOT NULL",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    }) else {
        return Vec::new();
    };
    let missing: Vec<String> = rows
        .flatten()
        .filter(|(_, path)| !Path::new(path).is_file())
        .map(|(job_id, _)| job_id)
        .collect();
    drop(statement);
    drop(connection);
    for job_id in &missing {
        let _ = transition_job(home, job_id, "failed", Some("output_missing"));
    }
    missing
}

pub fn jobs_list(
    home: &Path,
    owner_scope: &str,
    limit: usize,
    include_dismissed: bool,
) -> Result<Value, GenerationError> {
    let _ = reconcile_ready_outputs(home);
    if owner_scope.len() < 18 || owner_scope.len() > 47 {
        return Err(GenerationError::new(
            "invalid_request",
            "The owner is invalid.",
        ));
    }
    if !(1..=200).contains(&limit) {
        return Err(GenerationError::new(
            "invalid_request",
            "limit is 1 to 200.",
        ));
    }
    let project_id = owner_scope
        .strip_prefix("film_owner:")
        .filter(|value| *value != "scratch");
    let mut jobs = Vec::new();
    jobs.extend(fold_runs(list_images(home, owner_scope)));
    jobs.extend(list_videos(home, project_id));
    jobs.sort_by(|left, right| {
        right
            .get("created_at")
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .partial_cmp(
                &left
                    .get("created_at")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
            )
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let dismissed = dismissed_ids(home, owner_scope);
    let mut counts = json!({"running": 0, "waiting": 0, "failed": 0});
    for job in &mut jobs {
        let state = job
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let job_id = job
            .get("job_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let gone = matches!(state.as_str(), "failed" | "cancelled") && dismissed.contains(&job_id);
        job["dismissed"] = Value::Bool(gone);
        job.as_object_mut().map(|object| {
            object
                .entry("result_name".to_string())
                .or_insert(Value::Null)
        });
        if state == "running" {
            counts["running"] = Value::from(counts["running"].as_u64().unwrap_or(0) + 1);
        } else if state == "queued" {
            counts["waiting"] = Value::from(counts["waiting"].as_u64().unwrap_or(0) + 1);
        } else if state == "failed" && !gone {
            counts["failed"] = Value::from(counts["failed"].as_u64().unwrap_or(0) + 1);
        }
    }
    if !include_dismissed {
        jobs.retain(|job| job.get("dismissed").and_then(Value::as_bool) != Some(true));
    }
    let jobs: Vec<Value> = jobs.into_iter().take(limit).collect();
    Ok(json!({
        "schema": JOBS_SCHEMA,
        "owner_scope": owner_scope,
        "jobs": jobs,
        "sources": {
            "image": "ok",
            "shoot": "ok",
            "export": if project_id.is_some() { Value::String("unavailable".to_string()) } else { Value::Null }
        },
        "counts": counts,
        "waiting_total": null
    }))
}

// --- ComfyUI submission client and contract-3 ledger writes -------------------------------------

use sha2::{Digest, Sha256};

pub struct ComfyClient {
    origin: String,
    client: reqwest::Client,
}

impl ComfyClient {
    pub fn new(origin: &str) -> Result<Self, GenerationError> {
        let origin = origin.trim().trim_end_matches('/');
        let parsed = reqwest::Url::parse(origin)
            .map_err(|_| GenerationError::new("unreachable", "Invalid ComfyUI address"))?;
        if !matches!(parsed.scheme(), "http" | "https")
            || parsed.host().is_none()
            || (parsed.path() != "/" && !parsed.path().is_empty())
            || parsed.query().is_some()
            || parsed.fragment().is_some()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return Err(GenerationError::new(
                "unreachable",
                "Invalid ComfyUI address",
            ));
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(std::time::Duration::from_secs(2))
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .map_err(|_| GenerationError::new("unreachable", "ComfyUI client unavailable"))?;
        Ok(Self {
            origin: origin.to_string(),
            client,
        })
    }

    async fn json(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, GenerationError> {
        let mut request = self
            .client
            .request(method, format!("{}{}", self.origin, path));
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request
            .send()
            .await
            .map_err(|_| GenerationError::new("unreachable", "ComfyUI is unreachable"))?;
        if !response.status().is_success() {
            return Err(GenerationError::new(
                "unreachable",
                &format!("ComfyUI HTTP {}", response.status().as_u16()),
            ));
        }
        response
            .json::<Value>()
            .await
            .map_err(|_| GenerationError::new("unreachable", "ComfyUI answered invalid JSON"))
    }

    pub async fn submit(&self, graph: &Value, client_id: &str) -> Result<String, GenerationError> {
        self.submit_extra(graph, client_id, json!({})).await
    }

    pub async fn submit_extra(
        &self,
        graph: &Value,
        client_id: &str,
        extra_data: Value,
    ) -> Result<String, GenerationError> {
        let value = self
            .json(
                reqwest::Method::POST,
                "/prompt",
                Some(json!({"prompt": graph, "client_id": client_id, "extra_data": extra_data})),
            )
            .await?;
        if let Some(prompt_id) = value
            .get("prompt_id")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
        {
            return Ok(prompt_id.to_string());
        }
        let node = value
            .get("node_errors")
            .and_then(Value::as_object)
            .and_then(|errors| errors.keys().next())
            .map(|key| format!(" ({key})"))
            .unwrap_or_default();
        Err(GenerationError::new(
            "rejected",
            &format!("ComfyUI refused the prompt{node}"),
        ))
    }

    /// Upload a picture to ComfyUI's temp folder and name it for `LoadImage`.
    pub async fn upload_image(
        &self,
        data: &[u8],
        filename: &str,
    ) -> Result<String, GenerationError> {
        let answer = self
            .upload_file(data, filename, "temp", "", "image/png")
            .await
            .map_err(|error| {
                if error.code == "unreachable" {
                    error
                } else {
                    GenerationError::new("mask_upload_failed", "ComfyUI did not take the picture")
                }
            })?;
        let stored = answer
            .get("name")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                GenerationError::new("mask_upload_failed", "ComfyUI did not take the picture")
            })?;
        let subfolder = answer
            .get("subfolder")
            .and_then(Value::as_str)
            .unwrap_or("");
        Ok(if subfolder.is_empty() {
            format!("{stored} [temp]")
        } else {
            format!("{subfolder}/{stored} [temp]")
        })
    }

    /// Upload one file byte-exact under its own name; the caller checks the answer.
    pub async fn upload_file(
        &self,
        data: &[u8],
        filename: &str,
        kind: &str,
        subfolder: &str,
        content_type: &str,
    ) -> Result<Value, GenerationError> {
        let boundary = format!("----filmsuite{}", uuid::Uuid::new_v4().simple());
        let filename = filename.replace(['"', '\r', '\n'], "_");
        let mut body = Vec::with_capacity(data.len() + 1024);
        for (key, value) in [
            ("type", kind),
            ("subfolder", subfolder),
            ("overwrite", "true"),
        ] {
            body.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{key}\"\r\n\r\n{value}\r\n"
                )
                .as_bytes(),
            );
        }
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"image\"; filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(data);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let response = self
            .client
            .post(format!("{}/upload/image", self.origin))
            .header(
                reqwest::header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .timeout(std::time::Duration::from_secs(300))
            .body(body)
            .send()
            .await
            .map_err(|_| GenerationError::new("unreachable", "ComfyUI is unreachable"))?;
        if !response.status().is_success() {
            return Err(GenerationError::new(
                "unreachable",
                "ComfyUI did not keep the file",
            ));
        }
        response
            .json::<Value>()
            .await
            .map_err(|_| GenerationError::new("unreachable", "ComfyUI did not keep the file"))
    }

    pub async fn history(&self, prompt_id: &str) -> Result<Value, GenerationError> {
        self.json(
            reqwest::Method::GET,
            &format!("/history/{}", urlencoding(prompt_id)),
            None,
        )
        .await
    }

    pub async fn system_stats(&self) -> Result<Value, GenerationError> {
        self.json(reqwest::Method::GET, "/system_stats", None).await
    }

    pub async fn object_info(&self, class_type: &str) -> Result<Value, GenerationError> {
        self.json(
            reqwest::Method::GET,
            &format!("/object_info/{}", urlencoding(class_type)),
            None,
        )
        .await
    }

    /// `/object_info/<class>` where a class the engine does not have is `Ok(None)`.
    pub async fn object_info_optional(
        &self,
        class_type: &str,
    ) -> Result<Option<Value>, GenerationError> {
        let response = self
            .client
            .get(format!(
                "{}/object_info/{}",
                self.origin,
                urlencoding(class_type)
            ))
            .send()
            .await
            .map_err(|_| GenerationError::new("unreachable", "ComfyUI is unreachable"))?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !response.status().is_success() {
            return Err(GenerationError::new(
                "unreachable",
                &format!("ComfyUI HTTP {}", response.status().as_u16()),
            ));
        }
        response
            .json::<Value>()
            .await
            .map(Some)
            .map_err(|_| GenerationError::new("unreachable", "ComfyUI answered invalid JSON"))
    }

    pub async fn features(&self) -> Result<Value, GenerationError> {
        self.json(reqwest::Method::GET, "/features", None).await
    }

    pub async fn queue(&self) -> Result<Value, GenerationError> {
        self.json(reqwest::Method::GET, "/queue", None).await
    }

    /// The model file names ComfyUI lists under one folder (`/models/<folder>`).
    pub async fn models(&self, folder: &str) -> Result<Value, GenerationError> {
        self.json(
            reqwest::Method::GET,
            &format!("/models/{}", urlencoding(folder)),
            None,
        )
        .await
    }

    pub async fn view(&self, output: &Value) -> Result<Vec<u8>, GenerationError> {
        let filename = output
            .get("filename")
            .and_then(Value::as_str)
            .ok_or_else(|| GenerationError::new("output_invalid", "The output has no file."))?;
        let subfolder = output
            .get("subfolder")
            .and_then(Value::as_str)
            .unwrap_or("");
        let kind = output
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("output");
        let response = self
            .client
            .get(format!(
                "{}/view?filename={}&subfolder={}&type={}",
                self.origin,
                urlencoding(filename),
                urlencoding(subfolder),
                urlencoding(kind)
            ))
            .send()
            .await
            .map_err(|_| GenerationError::new("unreachable", "ComfyUI is unreachable"))?;
        if !response.status().is_success() {
            return Err(GenerationError::new(
                "output_invalid",
                "The output could not be downloaded.",
            ));
        }
        response
            .bytes()
            .await
            .map(|bytes| bytes.to_vec())
            .map_err(|_| {
                GenerationError::new("output_invalid", "The output could not be downloaded.")
            })
    }

    pub async fn cancel(&self, prompt_id: &str) -> Result<(), GenerationError> {
        let id = urlencoding(prompt_id);
        if self
            .json(
                reqwest::Method::POST,
                &format!("/api/jobs/{id}/cancel"),
                Some(json!({})),
            )
            .await
            .is_ok()
        {
            return Ok(());
        }
        let _ = self
            .json(
                reqwest::Method::POST,
                "/queue",
                Some(json!({"delete": [prompt_id]})),
            )
            .await;
        let _ = self
            .json(
                reqwest::Method::POST,
                "/interrupt",
                Some(json!({"prompt_id": prompt_id})),
            )
            .await;
        Ok(())
    }
}

fn urlencoding(value: &str) -> String {
    value
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

fn canonical(value: &Value) -> String {
    match value {
        Value::Object(object) => {
            let mut keys: Vec<&String> = object.keys().collect();
            keys.sort();
            let rows: Vec<String> = keys
                .into_iter()
                .map(|key| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(key).unwrap_or_else(|_| "\"\"".to_string()),
                        canonical(&object[key])
                    )
                })
                .collect();
            format!("{{{}}}", rows.join(","))
        }
        Value::Array(rows) => format!(
            "[{}]",
            rows.iter().map(canonical).collect::<Vec<_>>().join(",")
        ),
        other => serde_json::to_string(other).unwrap_or_else(|_| "null".to_string()),
    }
}

fn destination_identity() -> String {
    format!(
        "{:032x}{:032x}",
        rand::random::<u128>(),
        rand::random::<u128>()
    )
}

fn studio_job_id() -> String {
    let body = format!("{:032x}", rand::random::<u128>());
    format!(
        "studio:{}-{}-{}-{}-{}",
        &body[..8],
        &body[8..12],
        &body[12..16],
        &body[16..20],
        &body[20..]
    )
}

fn generation_db(home: &Path, create: bool) -> Result<PathBuf, GenerationError> {
    let root = home.join("plugin-data").join("film-suite");
    let legacy = home.join("plugin-data").join("flux3-console");
    let base = if legacy.join(VIDEO_SCHEMA).is_file() {
        legacy
    } else {
        root
    };
    if create {
        std::fs::create_dir_all(&base).map_err(|_| {
            GenerationError::new("ledger_unavailable", "The job ledger folder is unavailable")
        })?;
    }
    Ok(base.join(VIDEO_SCHEMA))
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_secs_f64())
        .unwrap_or(0.0)
}

pub struct ComfyJobInsert {
    pub project_id: Option<String>,
    pub target_id: String,
    pub client_request_id: String,
    pub requested_basename: String,
    pub destination: PathBuf,
    pub request: Value,
    pub provider_job_id: String,
}

pub fn insert_comfy_job(home: &Path, input: &ComfyJobInsert) -> Result<Value, GenerationError> {
    let path = generation_db(home, true)?;
    let connection = open_write(&path).ok_or_else(|| {
        GenerationError::new("ledger_unavailable", "The job ledger is unavailable")
    })?;
    let request_json = canonical(&input.request);
    let request_hash = hex::encode(Sha256::digest(request_json.as_bytes()));
    if let Ok(mut statement) =
        connection.prepare("SELECT studio_job_id FROM studio_jobs WHERE client_request_id = ?1")
    {
        if let Ok(existing) =
            statement.query_row([&input.client_request_id], |row| row.get::<_, String>(0))
        {
            return read_job(home, &existing)
                .map(|row| receipt(&row))
                .ok_or_else(|| {
                    GenerationError::new("ledger_unavailable", "The job is unavailable")
                });
        }
    }
    let job_id = studio_job_id();
    let timestamp = now();
    let dest_identity = destination_identity();
    connection
        .execute(
            "INSERT INTO studio_jobs (
                studio_job_id, client_request_id, provider_id, target_id,
                provider_job_id, connection_id, request_json, request_hash,
                project_id, row_contract, destination_identity, published_identity,
                frozen_destination, requested_basename, state, created_at,
                updated_at, queued_at, running_at, completed_at
            ) VALUES (?1, ?2, 'comfyui-local', ?3, ?4, 'comfyui-local', ?5, ?6,
                      ?7, 4, ?8, NULL, NULL, ?9, 'queued', ?10, ?10, ?10, NULL, NULL)",
            rusqlite::params![
                job_id,
                input.client_request_id,
                input.target_id,
                input.provider_job_id,
                request_json,
                request_hash,
                input.project_id,
                dest_identity,
                input.requested_basename,
                timestamp
            ],
        )
        .map_err(|_| GenerationError::new("ledger_unavailable", "The job could not be recorded"))?;
    read_job(home, &job_id)
        .map(|row| receipt(&row))
        .ok_or_else(|| GenerationError::new("ledger_unavailable", "The job is unavailable"))
}

/// One request identity value for a fresh Contract-4 row, before any prompt id exists.
pub struct PendingComfyJobInsert {
    pub project_id: Option<String>,
    pub target_id: String,
    pub client_request_id: String,
    pub requested_basename: String,
    pub destination: PathBuf,
    pub request: Value,
}

/// A canonical request hash, the same digest `create_or_get_v4` compares.
pub fn request_hash(request: &Value) -> String {
    hex::encode(Sha256::digest(canonical(request).as_bytes()))
}

/// Insert one Contract-4 row in `submitting` before the engine check and the
/// `/prompt`, so a refused engine leaves the take in the ledger with its cause.
pub fn insert_pending_comfy_job(
    home: &Path,
    input: &PendingComfyJobInsert,
) -> Result<JobRow, GenerationError> {
    ensure_job_ledger(home)?;
    let path = generation_db(home, false)?;
    let connection = open_write(&path).ok_or_else(|| {
        GenerationError::new("ledger_unavailable", "The job ledger is unavailable")
    })?;
    let request_json = canonical(&input.request);
    let request_hash = hex::encode(Sha256::digest(request_json.as_bytes()));
    if let Ok(mut statement) =
        connection.prepare("SELECT studio_job_id FROM studio_jobs WHERE client_request_id = ?1")
    {
        if let Ok(existing) =
            statement.query_row([&input.client_request_id], |row| row.get::<_, String>(0))
        {
            return read_job(home, &existing).ok_or_else(|| {
                GenerationError::new("ledger_unavailable", "The job is unavailable")
            });
        }
    }
    let job_id = studio_job_id();
    let timestamp = now();
    local_destination_text(&input.destination)?;
    let dest_identity = destination_identity();
    connection
        .execute(
            "INSERT INTO studio_jobs (
                studio_job_id, client_request_id, provider_id, target_id,
                provider_job_id, connection_id, request_json, request_hash,
                project_id, row_contract, destination_identity, published_identity,
                frozen_destination, requested_basename, state, created_at,
                updated_at, queued_at, running_at, completed_at
            ) VALUES (?1, ?2, 'comfyui-local', ?3, NULL, 'comfyui-local', ?4, ?5,
                      ?6, 4, ?7, NULL, NULL, ?8, 'submitting', ?9, ?9, NULL, NULL, NULL)",
            rusqlite::params![
                job_id,
                input.client_request_id,
                input.target_id,
                request_json,
                request_hash,
                input.project_id,
                dest_identity,
                local_basename(&input.requested_basename),
                timestamp
            ],
        )
        .map_err(|_| GenerationError::new("ledger_unavailable", "The job could not be recorded"))?;
    read_job(home, &job_id)
        .ok_or_else(|| GenerationError::new("ledger_unavailable", "The job is unavailable"))
}

/// Bind one accepted ComfyUI prompt id to its sending row and mark it queued.
pub fn bind_comfy_job(home: &Path, job_id: &str, provider_job_id: &str) -> Option<JobRow> {
    let path = generation_db(home, false).ok()?;
    let connection = open_write(&path)?;
    let timestamp = now();
    connection
        .execute(
            "UPDATE studio_jobs SET provider_job_id = ?2, state = 'queued', updated_at = ?3, \
             queued_at = COALESCE(queued_at, ?3) WHERE studio_job_id = ?1 \
             AND (provider_job_id IS NULL OR provider_job_id = ?2)",
            rusqlite::params![job_id, provider_job_id, timestamp],
        )
        .ok()?;
    read_job(home, job_id)
}

// --- Contract-3 local take rows (voice recordings, re-cuts and spoken takes) --------------------

/// A frozen destination row (`row_contract` 3): a take that is written by this
/// process under one project folder, like the Python `create_or_get_job` call
/// voice and music use. Contract-4 rows stay the delivery-only image/video shape.
pub struct LocalJobInsert {
    pub provider_id: String,
    pub target_id: String,
    pub client_request_id: String,
    pub requested_basename: String,
    pub destination: PathBuf,
    pub request: Value,
    pub provider_job_id: Option<String>,
    pub connection_id: String,
}

fn ensure_job_ledger(home: &Path) -> Result<(), GenerationError> {
    let path = generation_db(home, true)?;
    let connection = open_write(&path).ok_or_else(|| {
        GenerationError::new("ledger_unavailable", "The job ledger is unavailable")
    })?;
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS studio_jobs (
                studio_job_id TEXT PRIMARY KEY NOT NULL,
                client_request_id TEXT NOT NULL UNIQUE,
                provider_id TEXT NOT NULL,
                target_id TEXT NOT NULL,
                provider_job_id TEXT,
                connection_id TEXT NOT NULL,
                request_json TEXT NOT NULL,
                request_hash TEXT NOT NULL,
                frozen_destination TEXT,
                requested_basename TEXT NOT NULL,
                state TEXT NOT NULL,
                created_at REAL NOT NULL,
                updated_at REAL NOT NULL,
                queued_at REAL,
                running_at REAL,
                completed_at REAL,
                reason_code TEXT,
                provider_output_identity_json TEXT,
                publication_state TEXT NOT NULL DEFAULT 'unpublished',
                publication_lease_owner TEXT,
                publication_lease_token TEXT,
                publication_lease_expires_at REAL,
                published_path TEXT,
                source_media_sha256 TEXT,
                published_file_sha256 TEXT,
                stamp_state TEXT NOT NULL DEFAULT 'not_started',
                stamp_attempt_count INTEGER NOT NULL DEFAULT 0,
                project_id TEXT,
                row_contract INTEGER NOT NULL DEFAULT 3,
                destination_identity TEXT,
                published_identity TEXT
            );",
        )
        .map_err(|_| GenerationError::new("ledger_unavailable", "The job ledger is unavailable"))?;
    Ok(())
}

fn local_basename(value: &str) -> String {
    let name = value
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(value)
        .trim()
        .trim_end_matches(['.', ' '])
        .to_string();
    if name.is_empty() {
        "take.flac".to_string()
    } else {
        name
    }
}

fn local_destination_text(path: &Path) -> Result<String, GenerationError> {
    let text = path.to_string_lossy().to_string();
    if text.is_empty() || text.contains('\0') {
        return Err(GenerationError::new(
            "invalid_request",
            "The generation request is invalid",
        ));
    }
    Ok(text)
}

pub fn insert_local_job(home: &Path, input: &LocalJobInsert) -> Result<JobRow, GenerationError> {
    ensure_job_ledger(home)?;
    let path = generation_db(home, false)?;
    let connection = open_write(&path).ok_or_else(|| {
        GenerationError::new("ledger_unavailable", "The job ledger is unavailable")
    })?;
    let destination = local_destination_text(&input.destination)?;
    let basename = local_basename(&input.requested_basename);
    let request_json = canonical(&input.request);
    let request_hash = hex::encode(Sha256::digest(request_json.as_bytes()));
    if let Ok(mut statement) =
        connection.prepare("SELECT studio_job_id FROM studio_jobs WHERE client_request_id = ?1")
    {
        if let Ok(existing) =
            statement.query_row([&input.client_request_id], |row| row.get::<_, String>(0))
        {
            return read_job(home, &existing).ok_or_else(|| {
                GenerationError::new("ledger_unavailable", "The job is unavailable")
            });
        }
    }
    let job_id = studio_job_id();
    let timestamp = now();
    connection
        .execute(
            "INSERT INTO studio_jobs (
                studio_job_id, client_request_id, provider_id, target_id,
                provider_job_id, connection_id, request_json, request_hash,
                project_id, row_contract, destination_identity, published_identity,
                frozen_destination, requested_basename, state, created_at,
                updated_at, queued_at, running_at, completed_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, 3, NULL, NULL,
                      ?9, ?10, 'queued', ?11, ?11, ?11, NULL, NULL)",
            rusqlite::params![
                job_id,
                input.client_request_id,
                input.provider_id,
                input.target_id,
                input.provider_job_id,
                input.connection_id,
                request_json,
                request_hash,
                destination,
                basename,
                timestamp
            ],
        )
        .map_err(|_| GenerationError::new("ledger_unavailable", "The job could not be recorded"))?;
    read_job(home, &job_id)
        .ok_or_else(|| GenerationError::new("ledger_unavailable", "The job is unavailable"))
}

pub fn set_output_identity(
    home: &Path,
    job_id: &str,
    identity: &Value,
) -> Result<JobRow, GenerationError> {
    let path = generation_db(home, false)
        .map_err(|_| GenerationError::new("ledger_unavailable", "The job ledger is unavailable"))?;
    let connection = open_write(&path).ok_or_else(|| {
        GenerationError::new("ledger_unavailable", "The job ledger is unavailable")
    })?;
    let identity = canonical(identity);
    connection
        .execute(
            "UPDATE studio_jobs SET provider_output_identity_json = ?2 WHERE studio_job_id = ?1",
            rusqlite::params![job_id, identity],
        )
        .map_err(|_| GenerationError::new("ledger_unavailable", "The job could not be updated"))?;
    read_job(home, job_id)
        .ok_or_else(|| GenerationError::new("ledger_unavailable", "The job is unavailable"))
}

/// Publish one finished local take: set its output identity, mark it ready,
/// take the publication lease under `fs-voice` and release it with the file.
/// This is the Contract-3 sequence `routes/audio/takes_1.py` uses.
pub fn publish_local_take(
    home: &Path,
    job_id: &str,
    published_path: &Path,
    sha256: &str,
    identity: &Value,
) -> Result<JobRow, GenerationError> {
    set_output_identity(home, job_id, identity)?;
    transition_job(home, job_id, "ready", None).ok_or_else(|| {
        GenerationError::new("ledger_unavailable", "The job could not be updated")
    })?;
    let path = generation_db(home, false)
        .map_err(|_| GenerationError::new("ledger_unavailable", "The job ledger is unavailable"))?;
    let connection = open_write(&path).ok_or_else(|| {
        GenerationError::new("ledger_unavailable", "The job ledger is unavailable")
    })?;
    let token = format!("{:032x}", rand::random::<u128>());
    let timestamp = now();
    connection
        .execute(
            "UPDATE studio_jobs SET publication_state = 'publishing',              publication_lease_owner = 'fs-voice', publication_lease_token = ?2,              publication_lease_expires_at = ?3 WHERE studio_job_id = ?1",
            rusqlite::params![job_id, token, timestamp + 120.0],
        )
        .map_err(|_| GenerationError::new("ledger_unavailable", "The job could not be updated"))?;
    let published = local_destination_text(published_path)?;
    connection
        .execute(
            "UPDATE studio_jobs SET publication_state = 'published', published_path = ?2,              source_media_sha256 = ?3, published_file_sha256 = ?3 WHERE studio_job_id = ?1",
            rusqlite::params![job_id, published, sha256],
        )
        .map_err(|_| GenerationError::new("ledger_unavailable", "The job could not be updated"))?;
    read_job(home, job_id)
        .ok_or_else(|| GenerationError::new("ledger_unavailable", "The job is unavailable"))
}

#[derive(Debug, Clone)]
pub struct JobRow {
    pub studio_job_id: String,
    pub client_request_id: String,
    pub provider_job_id: Option<String>,
    pub provider_id: String,
    pub target_id: String,
    pub requested_basename: String,
    pub state: String,
    pub reason_code: Option<String>,
    pub created_at: Option<f64>,
    pub queued_at: Option<f64>,
    pub running_at: Option<f64>,
    pub completed_at: Option<f64>,
    pub request_json: Value,
    pub request_hash: Option<String>,
    pub row_contract: Option<i64>,
    pub destination_identity: Option<String>,
    pub frozen_destination: Option<String>,
    pub project_id: Option<String>,
    pub published_path: Option<String>,
}

const JOB_COLUMNS: &str = "studio_job_id, client_request_id, provider_job_id, provider_id, target_id, requested_basename, \
     state, reason_code, created_at, queued_at, running_at, completed_at, request_json, \
     request_hash, row_contract, destination_identity, frozen_destination, project_id, published_path";

fn job_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<JobRow> {
    Ok(JobRow {
        studio_job_id: row.get(0)?,
        client_request_id: row.get(1)?,
        provider_job_id: row.get(2)?,
        provider_id: row.get(3)?,
        target_id: row.get(4)?,
        requested_basename: row.get(5)?,
        state: row.get(6)?,
        reason_code: row.get(7)?,
        created_at: row.get(8)?,
        queued_at: row.get(9)?,
        running_at: row.get(10)?,
        completed_at: row.get(11)?,
        request_json: serde_json::from_str(&row.get::<_, String>(12)?)
            .unwrap_or_else(|_| json!({})),
        request_hash: row.get(13).ok(),
        row_contract: row.get(14).ok(),
        destination_identity: row.get(15).ok(),
        frozen_destination: row.get(16)?,
        project_id: row.get(17)?,
        published_path: row.get(18)?,
    })
}

pub fn read_job(home: &Path, job_id: &str) -> Option<JobRow> {
    let path = generation_db(home, false).ok()?;
    let connection = open(&path)?;
    let mut statement = connection
        .prepare(&format!(
            "SELECT {JOB_COLUMNS} FROM studio_jobs WHERE studio_job_id = ?1"
        ))
        .ok()?;
    statement.query_row([job_id], job_from_row).ok()
}

/// The one row a shoot's `client_request_id` names, if it already landed.
pub fn find_job_by_client_request_id(home: &Path, client_request_id: &str) -> Option<JobRow> {
    let path = generation_db(home, false).ok()?;
    let connection = open(&path)?;
    let mut statement = connection
        .prepare(&format!(
            "SELECT {JOB_COLUMNS} FROM studio_jobs WHERE client_request_id = ?1"
        ))
        .ok()?;
    statement.query_row([client_request_id], job_from_row).ok()
}

pub fn publish_job(
    home: &Path,
    job_id: &str,
    output: &[u8],
    destination: &Path,
) -> Result<JobRow, GenerationError> {
    use sha2::{Digest, Sha256};
    let path = generation_db(home, false)
        .map_err(|_| GenerationError::new("ledger_unavailable", "The job ledger is unavailable"))?;
    let connection = open_write(&path).ok_or_else(|| {
        GenerationError::new("ledger_unavailable", "The job ledger is unavailable")
    })?;
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent).map_err(|_| {
            GenerationError::new("save_failed", "The output folder is unavailable.")
        })?;
    }
    let temporary = destination.with_extension(format!(
        "{}.tmp",
        destination
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("out")
    ));
    std::fs::write(&temporary, output)
        .map_err(|_| GenerationError::new("save_failed", "The output could not be written."))?;
    std::fs::rename(&temporary, destination)
        .map_err(|_| GenerationError::new("save_failed", "The output could not be written."))?;
    let sha = hex::encode(Sha256::digest(output));
    let path_text = destination.to_string_lossy().to_string();
    let published_identity = hex::encode(Sha256::digest(format!("{path_text}|{sha}").as_bytes()));
    let identity = json!({
        "bytes": output.len(),
        "published_identity": published_identity,
        "sha256": sha
    });
    let identity_text = serde_json::to_string(&identity)
        .map_err(|_| GenerationError::new("ledger_unavailable", "The job could not be updated"))?;
    let timestamp = now();
    connection
        .execute(
            "UPDATE studio_jobs SET state = 'ready', updated_at = ?2, completed_at = ?2, \
             publication_state = 'published', published_path = ?3, source_media_sha256 = ?4, \
             published_file_sha256 = ?4, published_identity = ?5, provider_output_identity_json = ?6 \
             WHERE studio_job_id = ?1",
            rusqlite::params![
                job_id,
                timestamp,
                path_text,
                sha,
                published_identity,
                identity_text
            ],
        )
        .map_err(|_| GenerationError::new("ledger_unavailable", "The job could not be updated"))?;
    read_job(home, job_id)
        .ok_or_else(|| GenerationError::new("ledger_unavailable", "The job is unavailable"))
}

pub fn transition_job(
    home: &Path,
    job_id: &str,
    state: &str,
    reason_code: Option<&str>,
) -> Option<JobRow> {
    let path = generation_db(home, false).ok()?;
    let connection = open_write(&path)?;
    let timestamp = now();
    let completed = matches!(state, "ready" | "failed" | "moderated" | "cancelled");
    let running = if state == "running" {
        format!("{timestamp}")
    } else {
        "COALESCE(running_at, NULL)".to_string()
    };
    let sql = format!(
        "UPDATE studio_jobs SET state = ?2, reason_code = ?3, updated_at = ?4, \
         running_at = {running}, completed_at = {} WHERE studio_job_id = ?1",
        if completed {
            format!("COALESCE(completed_at, {timestamp})")
        } else {
            "NULL".to_string()
        }
    );
    connection
        .execute(
            &sql,
            rusqlite::params![job_id, state, reason_code, timestamp],
        )
        .ok()?;
    read_job(home, job_id)
}

pub fn receipt(row: &JobRow) -> Value {
    json!({
        "result": null,
        "details": {
            "id": row.studio_job_id,
            "provider_job_id": row.provider_job_id,
            "provider_id": row.provider_id,
            "target_id": row.target_id,
            "status": row.state,
            "requested_basename": row.requested_basename,
            "queued_at": row.queued_at,
            "running_at": row.running_at,
            "completed_at": row.completed_at,
            "saved_path": row.published_path,
            "saved_bytes": row.published_path.as_ref().and_then(|path| std::fs::metadata(path).ok()).map(|meta| meta.len()),
            "requested": row.request_json.get("args").cloned().unwrap_or_else(|| json!({})),
            "effective": null
        },
        "reason_code": row.reason_code,
        "retry_after": null
    })
}

// --- Image producer ledger: submit and collect ------------------------------------------------

const IMAGE_TARGET: &str = "krea2-turbo-t2i-create";
const IMAGE_CAPABILITY_SHA: &str =
    "16da82babfa04c180d4576a2fe48af09c59def6e201e414b06d6c864d5f53206";
const IMAGE_GRAPH_SHA: &str = "67cafc4d0cf88cf29d3b992d20455e63788307e32d846b581944a4e87892a02a";
const IMAGE_MODEL: &str = "krea2_turbo_int8_convrot.safetensors";
const IMAGE_ENCODER: &str = "qwen3vl_4b_fp8_scaled.safetensors";
const IMAGE_VAE: &str = "qwen_image_vae.safetensors";

fn image_db(home: &Path, create: bool) -> Result<PathBuf, GenerationError> {
    let root = home.join("plugin-data").join("film-suite");
    if create {
        std::fs::create_dir_all(&root).map_err(|_| {
            GenerationError::new(
                "ledger_unavailable",
                "The image ledger folder is unavailable",
            )
        })?;
    }
    Ok(root.join("image-producer-jobs.sqlite3"))
}

fn owners_db(home: &Path, create: bool) -> Result<PathBuf, GenerationError> {
    let root = home.join("plugin-data").join("film-suite");
    if create {
        std::fs::create_dir_all(&root).map_err(|_| {
            GenerationError::new(
                "ledger_unavailable",
                "The image ledger folder is unavailable",
            )
        })?;
    }
    Ok(root.join("image-context-owners.sqlite3"))
}

fn ensure_image_schema(home: &Path) -> Result<(), GenerationError> {
    let path = image_db(home, true)?;
    let connection = open_write(&path).ok_or_else(|| {
        GenerationError::new("ledger_unavailable", "The image ledger is unavailable")
    })?;
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS image_producer_jobs (
                image_producer_job_id TEXT PRIMARY KEY,
                idempotency_key TEXT NOT NULL UNIQUE,
                client_request_id TEXT NOT NULL UNIQUE,
                request_snapshot_json TEXT NOT NULL,
                request_snapshot_sha256 TEXT NOT NULL,
                provider_prompt_id TEXT,
                job_json TEXT NOT NULL,
                state TEXT NOT NULL DEFAULT 'accepted',
                created_at REAL,
                submitted_at REAL,
                updated_at REAL
            );
            CREATE TABLE IF NOT EXISTS image_producer_quarantine (
                record_id TEXT PRIMARY KEY,
                image_producer_job_id TEXT NOT NULL REFERENCES image_producer_jobs(image_producer_job_id),
                ordinal INTEGER NOT NULL DEFAULT 0 CHECK (ordinal >= 0),
                reason TEXT NOT NULL,
                original_state TEXT,
                result_sha256 TEXT,
                evidence_json TEXT,
                payload BLOB,
                recoverable INTEGER NOT NULL CHECK (recoverable = 1),
                created_at REAL NOT NULL,
                UNIQUE (image_producer_job_id, ordinal)
            );",
        )
        .map_err(|_| {
            GenerationError::new("ledger_unavailable", "The image ledger is unavailable")
        })?;
    let owners = owners_db(home, true)?;
    let owner_connection = open_write(&owners).ok_or_else(|| {
        GenerationError::new("ledger_unavailable", "The image ledger is unavailable")
    })?;
    owner_connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS image_context_owners (
                context_id TEXT PRIMARY KEY,
                owner_scope TEXT NOT NULL
            );",
        )
        .map_err(|_| {
            GenerationError::new("ledger_unavailable", "The image ledger is unavailable")
        })?;
    Ok(())
}

fn material_root(home: &Path) -> PathBuf {
    home.join("plugin-data")
        .join("film-suite")
        .join("image-materials")
        .join("materials")
}

fn image_snapshot(
    prompt: &str,
    seed: u64,
    width: u64,
    height: u64,
    basis: &Value,
    policy: &Value,
) -> Value {
    json!({
        "operation": "create",
        "target_id": IMAGE_TARGET,
        "artist_input": {"prompt": prompt, "seed": seed, "width": width, "height": height},
        "effective_input": {
            "model": IMAGE_MODEL,
            "encoder": IMAGE_ENCODER,
            "vae": IMAGE_VAE,
            "steps": 8,
            "cfg": 1,
            "sampler": "euler",
            "scheduler": "simple",
            "denoise": 1,
            "batch": 1
        },
        "context_basis": basis,
        "attach_policy": policy,
        "capability_manifest_sha256": IMAGE_CAPABILITY_SHA,
        "api_graph_sha256": IMAGE_GRAPH_SHA
    })
}

pub struct ImageSubmit {
    pub owner_scope: String,
    pub operation_id: String,
    pub prompt: String,
    pub seed: u64,
    pub width: u64,
    pub height: u64,
    pub provider_prompt_id: String,
}

pub fn submit_image_job(home: &Path, input: &ImageSubmit) -> Result<Value, GenerationError> {
    ensure_image_schema(home)?;
    let path = image_db(home, false)?;
    let connection = open_write(&path).ok_or_else(|| {
        GenerationError::new("ledger_unavailable", "The image ledger is unavailable")
    })?;
    if let Ok(mut statement) =
        connection.prepare("SELECT job_json FROM image_producer_jobs WHERE idempotency_key = ?1")
    {
        if let Ok(raw) = statement.query_row([&input.operation_id], |row| row.get::<_, String>(0)) {
            if let Ok(value) = serde_json::from_str::<Value>(&raw) {
                return Ok(value);
            }
        }
    }
    let basis = json!({
        "context_id": format!("imgctx_{:032x}", rand::random::<u128>()),
        "work_id": format!("imgwork_{:032x}", rand::random::<u128>()),
        "basis_kind": "draft",
        "revision_id": null,
        "draft_generation": 0,
        "basis_content_sha256": format!("{:032x}{:032x}", rand::random::<u128>(), rand::random::<u128>())
    });
    let policy = json!({
        "mode": "current",
        "owner_token": format!("imgown_{:032x}{:032x}", rand::random::<u128>(), rand::random::<u128>()),
        "expected_revision": 1
    });
    let snapshot = image_snapshot(
        &input.prompt,
        input.seed,
        input.width,
        input.height,
        &basis,
        &policy,
    );
    let snapshot_hash = hex::encode(Sha256::digest(canonical(&snapshot).as_bytes()));
    let identity = canonical(&json!({
        "idempotency_key": input.operation_id,
        "request_snapshot": snapshot,
        "capability_manifest_sha256": IMAGE_CAPABILITY_SHA,
        "api_graph_sha256": IMAGE_GRAPH_SHA,
        "context_basis": basis,
        "attach_policy": policy
    }));
    let job_id = format!(
        "imgjob_{}",
        &hex::encode(Sha256::digest(identity.as_bytes()))[..32]
    );
    let job = json!({
        "schema": "studio.image-producer-job/1",
        "image_producer_job_id": job_id,
        "idempotency_key": input.operation_id,
        "client_request_id": input.operation_id,
        "request_snapshot": snapshot,
        "request_snapshot_sha256": snapshot_hash,
        "capability_manifest_sha256": IMAGE_CAPABILITY_SHA,
        "api_graph_sha256": IMAGE_GRAPH_SHA,
        "context_basis": basis,
        "attach_policy": policy,
        "provider": {
            "provider_id": "local-comfyui",
            "target_id": IMAGE_TARGET,
            "client_request_id": input.operation_id,
            "prompt_id": input.provider_prompt_id
        },
        "submit_intent": {
            "attempt": 1,
            "client_request_id": input.operation_id,
            "request_snapshot_sha256": snapshot_hash
        },
        "submit_reconciliation": {
            "status": "bound",
            "attempt": 1,
            "client_request_id": input.operation_id,
            "request_snapshot_sha256": snapshot_hash,
            "provider_prompt_id": input.provider_prompt_id
        },
        "state": "queued",
        "attempt": 1,
        "submission_count": 1,
        "artifact": null,
        "revision_count": 0,
        "retry_keys": [],
        "quarantine_record_ids": []
    });
    let timestamp = now();
    connection
        .execute(
            "INSERT INTO image_producer_jobs (
                image_producer_job_id, idempotency_key, client_request_id,
                request_snapshot_json, request_snapshot_sha256, provider_prompt_id,
                job_json, state, created_at, submitted_at, updated_at
            ) VALUES (?1, ?2, ?2, ?3, ?4, ?5, ?6, 'queued', ?7, ?7, ?7)",
            rusqlite::params![
                job_id,
                input.operation_id,
                canonical(&job["request_snapshot"]),
                snapshot_hash,
                input.provider_prompt_id,
                serde_json::to_string(&job).unwrap_or_default(),
                timestamp
            ],
        )
        .map_err(|_| {
            GenerationError::new("ledger_unavailable", "The image job could not be recorded")
        })?;
    let owners = owners_db(home, false)?;
    if let Some(owner_connection) = open_write(&owners) {
        let context = job["context_basis"]["context_id"].as_str().unwrap_or("");
        let _ = owner_connection.execute(
            "INSERT OR IGNORE INTO image_context_owners (context_id, owner_scope) VALUES (?1, ?2)",
            rusqlite::params![context, input.owner_scope],
        );
    }
    Ok(job)
}

/// The canonical JSON of a request snapshot (the hash the job identity uses).
pub fn canonical_snapshot(value: &Value) -> String {
    canonical(value)
}

/// The engine memory markers Python's `comfy_failure` names `out_of_memory`
/// (lane w24-rest / w28-fix): GPU torch OOM, the CPU allocator, and ComfyUI's
/// dynamic-VRAM host buffer prefetch. Every other execution error stays
/// `execution_failed`; the exception text itself never leaves this function.
const MEMORY_MARKERS: [&str; 9] = [
    "out of memory",
    "outof memory",
    "out ofmemory",
    "outofmemory",
    "not enough memory",
    "failed to allocate",
    "cannot allocate",
    "defaultcpuallocator",
    "hostbuf_file_reader",
];

fn failure_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

/// The finite cause of a failed ComfyUI run from its `/history` entry.
pub fn comfy_failure_reason(entry: &Value) -> &'static str {
    let messages = entry
        .pointer("/status/messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    for message in messages {
        let Some(parts) = message.as_array() else {
            continue;
        };
        if parts.len() < 2 || parts[0].as_str() != Some("execution_error") {
            continue;
        }
        let payload = &parts[1];
        let text = format!(
            "{} {}",
            failure_text(payload.get("exception_type")),
            failure_text(payload.get("exception_message"))
        )
        .to_lowercase();
        if MEMORY_MARKERS.iter().any(|marker| text.contains(marker)) {
            return "out_of_memory";
        }
    }
    "execution_failed"
}

pub struct ImageEditSubmit<'a> {
    pub owner_scope: &'a str,
    pub operation_id: &'a str,
    pub request_snapshot: &'a Value,
    pub provider_prompt_id: &'a str,
    pub target_id: &'a str,
    pub capability_manifest_sha256: &'a str,
    pub api_graph_sha256: &'a str,
}

pub struct ImageUpscaleSubmit<'a> {
    pub owner_scope: &'a str,
    pub idempotency_key: &'a str,
    pub request_snapshot: &'a Value,
    pub provider_prompt_id: &'a str,
    pub target_id: &'a str,
    pub capability_manifest_sha256: &'a str,
    pub api_graph_sha256: &'a str,
}

pub struct ImageComposeSubmit<'a> {
    pub owner_scope: &'a str,
    pub idempotency_key: &'a str,
    pub request_snapshot: &'a Value,
    pub provider_prompt_id: &'a str,
    pub target_id: &'a str,
    pub capability_manifest_sha256: &'a str,
    pub api_graph_sha256: &'a str,
}

fn snapshot_basis_policy(request_snapshot: &Value) -> (Value, Value) {
    (
        request_snapshot
            .get("context_basis")
            .cloned()
            .unwrap_or_else(|| json!({})),
        request_snapshot
            .get("attach_policy")
            .cloned()
            .unwrap_or_else(|| json!({})),
    )
}

/// The ledger identity of one snapshot at one idempotency key. The submit
/// path needs it before it can name the job in ComfyUI's `extra_data`, so it
/// is public and the insert uses the same function.
pub fn image_job_id(
    idempotency_key: &str,
    request_snapshot: &Value,
    capability_manifest_sha256: &str,
    api_graph_sha256: &str,
) -> String {
    let (basis, policy) = snapshot_basis_policy(request_snapshot);
    let identity = canonical(&json!({
        "idempotency_key": idempotency_key,
        "request_snapshot": request_snapshot,
        "capability_manifest_sha256": capability_manifest_sha256,
        "api_graph_sha256": api_graph_sha256,
        "context_basis": basis,
        "attach_policy": policy
    }));
    format!(
        "imgjob_{}",
        &hex::encode(Sha256::digest(identity.as_bytes()))[..32]
    )
}

/// A ledger row created before the provider boundary is crossed. The job is
/// recorded in `submitting` with no prompt id, so a refused or ambiguous
/// submit still leaves the snapshot on the ledger (Python's coordinator
/// accepts the row before calling the adapter; quarantine keeps it).
pub struct ImageJobStart<'a> {
    pub owner_scope: &'a str,
    pub idempotency_key: &'a str,
    pub request_snapshot: &'a Value,
    pub target_id: &'a str,
    pub capability_manifest_sha256: &'a str,
    pub api_graph_sha256: &'a str,
}

#[allow(clippy::too_many_arguments)]
fn create_image_snapshot_job(
    home: &Path,
    owner_scope: &str,
    idempotency_key: &str,
    request_snapshot: &Value,
    provider_prompt_id: Option<&str>,
    target_id: &str,
    capability_manifest_sha256: &str,
    api_graph_sha256: &str,
) -> Result<(Value, bool), GenerationError> {
    ensure_image_schema(home)?;
    let path = image_db(home, false)?;
    let connection = open_write(&path).ok_or_else(|| {
        GenerationError::new("ledger_unavailable", "The image ledger is unavailable")
    })?;
    if let Ok(mut statement) =
        connection.prepare("SELECT job_json FROM image_producer_jobs WHERE idempotency_key = ?1")
    {
        if let Ok(raw) = statement.query_row([idempotency_key], |row| row.get::<_, String>(0)) {
            if let Ok(value) = serde_json::from_str::<Value>(&raw) {
                return Ok((value, false));
            }
        }
    }
    let (basis, policy) = snapshot_basis_policy(request_snapshot);
    let snapshot_hash = hex::encode(Sha256::digest(canonical(request_snapshot).as_bytes()));
    let job_id = image_job_id(
        idempotency_key,
        request_snapshot,
        capability_manifest_sha256,
        api_graph_sha256,
    );
    let mut job = json!({
        "schema": "studio.image-producer-job/1",
        "image_producer_job_id": job_id,
        "idempotency_key": idempotency_key,
        "client_request_id": idempotency_key,
        "request_snapshot": request_snapshot,
        "request_snapshot_sha256": snapshot_hash,
        "capability_manifest_sha256": capability_manifest_sha256,
        "api_graph_sha256": api_graph_sha256,
        "context_basis": basis,
        "attach_policy": policy,
        "provider": {
            "provider_id": "local-comfyui",
            "target_id": target_id,
            "client_request_id": idempotency_key,
            "prompt_id": provider_prompt_id
        },
        "submit_intent": {
            "attempt": 1,
            "client_request_id": idempotency_key,
            "request_snapshot_sha256": snapshot_hash
        },
        "state": if provider_prompt_id.is_some() { "queued" } else { "submitting" },
        "attempt": 1,
        "submission_count": 1,
        "artifact": null,
        "revision_count": 0,
        "retry_keys": [],
        "quarantine_record_ids": []
    });
    if let Some(provider_prompt_id) = provider_prompt_id {
        job["submit_reconciliation"] = json!({
            "status": "bound",
            "attempt": 1,
            "client_request_id": idempotency_key,
            "request_snapshot_sha256": snapshot_hash,
            "provider_prompt_id": provider_prompt_id
        });
    }
    let state = job["state"].as_str().unwrap_or("submitting");
    let timestamp = now();
    // Python stamps `submitted_at` once, when a prompt binds; a row recorded
    // before the provider boundary keeps it NULL.
    let submitted_at = provider_prompt_id.map(|_| timestamp);
    connection
        .execute(
            "INSERT INTO image_producer_jobs (
                image_producer_job_id, idempotency_key, client_request_id,
                request_snapshot_json, request_snapshot_sha256, provider_prompt_id,
                job_json, state, created_at, submitted_at, updated_at
            ) VALUES (?1, ?2, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?8)",
            rusqlite::params![
                job_id,
                idempotency_key,
                canonical(request_snapshot),
                snapshot_hash,
                provider_prompt_id,
                serde_json::to_string(&job).unwrap_or_default(),
                state,
                timestamp,
                submitted_at
            ],
        )
        .map_err(|_| {
            GenerationError::new("ledger_unavailable", "The image job could not be recorded")
        })?;
    let owners = owners_db(home, false)?;
    if let Some(owner_connection) = open_write(&owners) {
        let context = job["context_basis"]["context_id"].as_str().unwrap_or("");
        let _ = owner_connection.execute(
            "INSERT OR IGNORE INTO image_context_owners (context_id, owner_scope) VALUES (?1, ?2)",
            rusqlite::params![context, owner_scope],
        );
    }
    Ok((job, true))
}

#[allow(clippy::too_many_arguments)]
fn insert_image_snapshot_job(
    home: &Path,
    owner_scope: &str,
    idempotency_key: &str,
    request_snapshot: &Value,
    provider_prompt_id: &str,
    target_id: &str,
    capability_manifest_sha256: &str,
    api_graph_sha256: &str,
) -> Result<Value, GenerationError> {
    create_image_snapshot_job(
        home,
        owner_scope,
        idempotency_key,
        request_snapshot,
        Some(provider_prompt_id),
        target_id,
        capability_manifest_sha256,
        api_graph_sha256,
    )
    .map(|(job, _)| job)
}

/// Record an attempt before the engine prompt is submitted. The returned
/// `true` means this call created the row; `false` is the idempotent replay.
pub fn begin_image_job(
    home: &Path,
    input: &ImageJobStart<'_>,
) -> Result<(Value, bool), GenerationError> {
    create_image_snapshot_job(
        home,
        input.owner_scope,
        input.idempotency_key,
        input.request_snapshot,
        None,
        input.target_id,
        input.capability_manifest_sha256,
        input.api_graph_sha256,
    )
}

/// Record one edit variant in the image ledger. The snapshot is the caller's
/// built edit snapshot; its canonical bytes are the job identity.
pub fn submit_image_edit_job(
    home: &Path,
    input: &ImageEditSubmit<'_>,
) -> Result<Value, GenerationError> {
    insert_image_snapshot_job(
        home,
        input.owner_scope,
        input.operation_id,
        input.request_snapshot,
        input.provider_prompt_id,
        input.target_id,
        input.capability_manifest_sha256,
        input.api_graph_sha256,
    )
}

/// Record one upscale run in the image ledger under its derived idempotency key.
pub fn submit_image_upscale_job(
    home: &Path,
    input: &ImageUpscaleSubmit<'_>,
) -> Result<Value, GenerationError> {
    insert_image_snapshot_job(
        home,
        input.owner_scope,
        input.idempotency_key,
        input.request_snapshot,
        input.provider_prompt_id,
        input.target_id,
        input.capability_manifest_sha256,
        input.api_graph_sha256,
    )
}

/// Record one composed-picture passthrough in the image ledger. The compose
/// operation id is its idempotency key, exactly like the Python route.
pub fn submit_image_compose_job(
    home: &Path,
    input: &ImageComposeSubmit<'_>,
) -> Result<Value, GenerationError> {
    insert_image_snapshot_job(
        home,
        input.owner_scope,
        input.idempotency_key,
        input.request_snapshot,
        input.provider_prompt_id,
        input.target_id,
        input.capability_manifest_sha256,
        input.api_graph_sha256,
    )
}

pub fn find_image_job_by_idempotency_key(home: &Path, idempotency_key: &str) -> Option<Value> {
    let path = image_db(home, false).ok()?;
    let connection = open(&path)?;
    let raw: String = connection
        .query_row(
            "SELECT job_json FROM image_producer_jobs WHERE idempotency_key = ?1",
            [idempotency_key],
            |row| row.get(0),
        )
        .ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn read_image_job(home: &Path, job_id: &str) -> Option<Value> {
    let path = image_db(home, false).ok()?;
    let connection = open(&path)?;
    let raw: String = connection
        .query_row(
            "SELECT job_json FROM image_producer_jobs WHERE image_producer_job_id = ?1",
            [job_id],
            |row| row.get(0),
        )
        .ok()?;
    serde_json::from_str(&raw).ok()
}

/// Seconds since the row was last touched, read from the plain timestamp
/// columns (Python's coordinator settles a submit stuck past 120 s).
pub fn image_job_age_seconds(home: &Path, job_id: &str) -> Option<f64> {
    let path = image_db(home, false).ok()?;
    let connection = open(&path)?;
    let stamp: Option<f64> = connection
        .query_row(
            "SELECT COALESCE(updated_at, created_at) FROM image_producer_jobs \
             WHERE image_producer_job_id = ?1",
            [job_id],
            |row| row.get(0),
        )
        .ok()?;
    let age = now() - stamp?;
    age.is_finite().then_some(age.max(0.0))
}

/// The lifecycle the Python image ledger enforces (`LEGAL_TRANSITIONS`).
const IMAGE_TRANSITIONS: [(&str, &[&str]); 10] = [
    ("accepted", &["submitting", "failed", "cancelled"]),
    (
        "submitting",
        &["queued", "failed", "cancelled", "quarantined"],
    ),
    ("queued", &["running", "failed", "cancelled", "quarantined"]),
    ("running", &["ready", "failed", "cancelled", "quarantined"]),
    ("ready", &["ingested", "failed", "quarantined", "cancelled"]),
    ("ingested", &["published", "failed", "quarantined"]),
    ("published", &[]),
    ("failed", &[]),
    ("cancelled", &[]),
    ("quarantined", &[]),
];

fn image_transition_allowed(from: &str, to: &str) -> bool {
    IMAGE_TRANSITIONS
        .iter()
        .find(|(state, _)| *state == from)
        .is_some_and(|(_, next)| next.contains(&to))
}

fn write_image_job(
    connection: &Connection,
    job: &Value,
    provider_prompt_id: Option<&str>,
) -> Option<()> {
    let job_id = job.get("image_producer_job_id")?.as_str()?;
    let state = job.get("state")?.as_str()?;
    let encoded = serde_json::to_string(job).ok()?;
    let updated = connection
        .execute(
            "UPDATE image_producer_jobs SET job_json = ?2, state = ?3, updated_at = ?4 \
             WHERE image_producer_job_id = ?1",
            rusqlite::params![job_id, encoded, state, now()],
        )
        .ok()?;
    if updated == 0 {
        return None;
    }
    if let Some(prompt_id) = provider_prompt_id {
        connection
            .execute(
                "UPDATE image_producer_jobs SET provider_prompt_id = ?2, \
                 submitted_at = COALESCE(submitted_at, ?3) \
                 WHERE image_producer_job_id = ?1",
                rusqlite::params![job_id, prompt_id, now()],
            )
            .ok()?;
    }
    Some(())
}

/// Move one image job along the Python lifecycle. The stored snapshot is
/// never rewritten: only `state` (and `failure_reason` for `failed`) changes.
/// An illegal transition is refused instead of corrupting the row.
pub fn transition_image_job(
    home: &Path,
    job_id: &str,
    new_state: &str,
    reason: Option<&str>,
) -> Option<Value> {
    if new_state == "quarantined" {
        return quarantine_image_job(home, job_id, reason.unwrap_or("explicit-transition"));
    }
    let mut job = read_image_job(home, job_id)?;
    let current = job.get("state")?.as_str()?.to_string();
    if !image_transition_allowed(&current, new_state) {
        return None;
    }
    if new_state == "failed" {
        job["failure_reason"] = Value::String(reason.unwrap_or("provider-failed").to_string());
    }
    job["state"] = Value::String(new_state.to_string());
    let path = image_db(home, false).ok()?;
    let connection = open_write(&path)?;
    write_image_job(&connection, &job, None)?;
    Some(job)
}

pub fn mark_image_job_running(home: &Path, job_id: &str) -> Option<Value> {
    transition_image_job(home, job_id, "running", None)
}

/// Bind the provider prompt the coordinator owns. Only a submitted or
/// reconciliation-quarantined row may be bound, and the prompt id is
/// write-once; a successful bind clears the quarantine reason exactly like
/// Python's `bind_provider_prompt`.
pub fn bind_image_job_prompt(home: &Path, job_id: &str, provider_prompt_id: &str) -> Option<Value> {
    if provider_prompt_id.is_empty() || provider_prompt_id.len() > 256 {
        return None;
    }
    ensure_image_schema(home).ok()?;
    let path = image_db(home, false).ok()?;
    let mut connection = open_write(&path)?;
    let transaction = connection.transaction().ok()?;
    let raw: String = transaction
        .query_row(
            "SELECT job_json FROM image_producer_jobs WHERE image_producer_job_id = ?1",
            [job_id],
            |row| row.get(0),
        )
        .ok()?;
    let mut job: Value = serde_json::from_str(&raw).ok()?;
    let state = job.get("state")?.as_str()?.to_string();
    let current = job
        .pointer("/provider/prompt_id")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    if let Some(existing) = current.as_deref() {
        if existing != provider_prompt_id {
            return None;
        }
        transaction.commit().ok()?;
        return Some(job);
    }
    let owned: Option<String> = transaction
        .query_row(
            "SELECT image_producer_job_id FROM image_producer_jobs \
             WHERE provider_prompt_id = ?1 AND image_producer_job_id != ?2",
            rusqlite::params![provider_prompt_id, job_id],
            |row| row.get(0),
        )
        .ok();
    if owned.is_some() {
        return None;
    }
    let reconciling = state == "quarantined"
        && job.get("quarantine_reason").and_then(Value::as_str)
            == Some("submit-reconciliation-required")
        && job
            .pointer("/submit_reconciliation/status")
            .and_then(Value::as_str)
            == Some("unresolved");
    if !matches!(
        state.as_str(),
        "submitting" | "queued" | "running" | "ready"
    ) && !reconciling
    {
        return None;
    }
    let attempt = job.get("attempt").and_then(Value::as_u64).unwrap_or(1);
    let submission_count = job
        .get("submission_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    job["provider"]["prompt_id"] = Value::String(provider_prompt_id.to_string());
    job["submission_count"] = Value::from(submission_count.max(attempt));
    if matches!(state.as_str(), "submitting" | "quarantined") {
        job["state"] = Value::String("queued".to_string());
    }
    if let Some(object) = job.as_object_mut() {
        object.remove("quarantine_reason");
        object.remove("last_quarantine_record_id");
    }
    job["submit_reconciliation"] = json!({
        "status": "bound",
        "attempt": attempt,
        "client_request_id": job.pointer("/provider/client_request_id"),
        "request_snapshot_sha256": job.get("request_snapshot_sha256"),
        "provider_prompt_id": provider_prompt_id
    });
    write_image_job(&transaction, &job, Some(provider_prompt_id))?;
    transaction.commit().ok()?;
    Some(job)
}

/// Record durable quarantine evidence and move the row to `quarantined`
/// (a published row keeps its state, like Python's `quarantine`). The
/// snapshot and every other envelope field stay byte-for-byte in place.
pub fn quarantine_image_job(home: &Path, job_id: &str, reason: &str) -> Option<Value> {
    if reason.is_empty() || reason.len() > 160 {
        return None;
    }
    ensure_image_schema(home).ok()?;
    let path = image_db(home, false).ok()?;
    let mut connection = open_write(&path)?;
    let transaction = connection.transaction().ok()?;
    let raw: String = transaction
        .query_row(
            "SELECT job_json FROM image_producer_jobs WHERE image_producer_job_id = ?1",
            [job_id],
            |row| row.get(0),
        )
        .ok()?;
    let mut job: Value = serde_json::from_str(&raw).ok()?;
    let original_state = job
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let ordinal: i64 = transaction
        .query_row(
            "SELECT COALESCE(MAX(ordinal), -1) + 1 FROM image_producer_quarantine \
             WHERE image_producer_job_id = ?1",
            [job_id],
            |row| row.get(0),
        )
        .ok()?;
    let record_id = format!(
        "imgq_{}",
        &hex::encode(Sha256::digest(
            canonical(&json!({
                "job_id": job_id,
                "reason": reason,
                "ordinal": ordinal
            }))
            .as_bytes()
        ))[..32]
    );
    transaction
        .execute(
            "INSERT INTO image_producer_quarantine (
                record_id, image_producer_job_id, ordinal, reason, original_state,
                result_sha256, evidence_json, payload, recoverable, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, NULL, NULL, NULL, 1, ?6)",
            rusqlite::params![record_id, job_id, ordinal, reason, original_state, now()],
        )
        .ok()?;
    let record_ids = job
        .get_mut("quarantine_record_ids")
        .and_then(Value::as_array_mut);
    if let Some(record_ids) = record_ids {
        record_ids.push(Value::String(record_id.clone()));
    } else {
        job["quarantine_record_ids"] = json!([record_id.clone()]);
    }
    job["last_quarantine_record_id"] = Value::String(record_id);
    job["quarantine_reason"] = Value::String(reason.to_string());
    if original_state == "ingested" {
        if let Some(object) = job.as_object_mut() {
            object.remove("pending_output");
            object.remove("pending_bytes_sha256");
            object.remove("result_evidence");
        }
    }
    if original_state != "published" {
        job["state"] = Value::String("quarantined".to_string());
    }
    write_image_job(&transaction, &job, None)?;
    transaction.commit().ok()?;
    Some(job)
}

/// Settle a submit whose provider boundary became ambiguous. The row keeps
/// its snapshot and gains Python's `submit_reconciliation` evidence before
/// the durable `submit-reconciliation-required` quarantine record.
pub fn mark_image_job_submit_unresolved(home: &Path, job_id: &str) -> Option<Value> {
    let mut job = read_image_job(home, job_id)?;
    if job.get("state").and_then(Value::as_str) != Some("submitting") {
        return None;
    }
    if job
        .pointer("/provider/prompt_id")
        .is_some_and(|value| !value.is_null())
    {
        return None;
    }
    let intent = job.get("submit_intent")?.clone();
    let attempt = intent.get("attempt")?.as_u64()?;
    let submission_count = job.get("submission_count")?.as_u64()?;
    if submission_count < attempt {
        return None;
    }
    job["submit_reconciliation"] = json!({
        "status": "unresolved",
        "attempt": attempt,
        "client_request_id": intent.get("client_request_id").cloned().unwrap_or(Value::Null),
        "request_snapshot_sha256": intent
            .get("request_snapshot_sha256")
            .cloned()
            .unwrap_or(Value::Null)
    });
    let path = image_db(home, false).ok()?;
    let connection = open_write(&path)?;
    write_image_job(&connection, &job, None)?;
    quarantine_image_job(home, job_id, "submit-reconciliation-required")
}

pub fn mark_image_job_lost(home: &Path, job_id: &str) -> Option<Value> {
    quarantine_image_job(home, job_id, "job_lost")
}

pub fn image_owner(home: &Path, job: &Value) -> Option<String> {
    let context = job
        .get("request_snapshot")?
        .get("context_basis")?
        .get("context_id")?
        .as_str()?;
    let path = owners_db(home, false).ok()?;
    let connection = open(&path)?;
    connection
        .query_row(
            "SELECT owner_scope FROM image_context_owners WHERE context_id = ?1",
            [context],
            |row| row.get(0),
        )
        .ok()
}

pub fn publish_image_job(home: &Path, job_id: &str, png: &[u8]) -> Result<Value, GenerationError> {
    let (width, height) = if png.len() >= 24 && &png[..8] == b"\x89PNG\r\n\x1a\n" {
        (
            u32::from_be_bytes([png[16], png[17], png[18], png[19]]) as u64,
            u32::from_be_bytes([png[20], png[21], png[22], png[23]]) as u64,
        )
    } else {
        return Err(GenerationError::new(
            "output_invalid",
            "ComfyUI did not return a PNG.",
        ));
    };
    let sha = hex::encode(Sha256::digest(png));
    let root = material_root(home);
    std::fs::create_dir_all(&root).map_err(|_| {
        GenerationError::new("save_failed", "The image material folder is unavailable")
    })?;
    std::fs::write(root.join(format!("{sha}.png")), png)
        .map_err(|_| GenerationError::new("save_failed", "The image could not be saved"))?;
    let mut job = read_image_job(home, job_id).ok_or_else(|| {
        GenerationError::new("ledger_unavailable", "The image job is unavailable")
    })?;
    let provider = job.get("provider").cloned().unwrap_or_else(|| json!({}));
    let prompt_id = provider
        .get("prompt_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let target_id = provider
        .get("target_id")
        .and_then(Value::as_str)
        .unwrap_or(IMAGE_TARGET);
    let snapshot_hash = job
        .get("request_snapshot_sha256")
        .and_then(Value::as_str)
        .unwrap_or("");
    let capability_manifest_sha256 = job
        .get("capability_manifest_sha256")
        .and_then(Value::as_str)
        .unwrap_or(IMAGE_CAPABILITY_SHA);
    let api_graph_sha256 = job
        .get("api_graph_sha256")
        .and_then(Value::as_str)
        .unwrap_or(IMAGE_GRAPH_SHA);
    let artifact = json!({
        "material_id": format!("imgmat_{}", &sha[..32]),
        "artifact_sha256": sha,
        "byte_size": png.len(),
        "width": width,
        "height": height,
        "format": "png",
        "mime_type": "image/png",
        "artifact_version": 1
    });
    let pending = json!({
        "format": "png",
        "mime_type": "image/png",
        "byte_size": png.len(),
        "width": width,
        "height": height,
        "pixel_count": width * height,
        "sha256": sha,
        "chunks": 1
    });
    let evidence = json!({
        "provider_id": "local-comfyui",
        "provider_prompt_id": prompt_id,
        "target_id": target_id,
        "capability_manifest_sha256": capability_manifest_sha256,
        "api_graph_sha256": api_graph_sha256,
        "request_snapshot_sha256": snapshot_hash,
        "context_basis": job["context_basis"],
        "result_sha256": sha
    });
    job["state"] = Value::String("published".to_string());
    job["artifact"] = artifact;
    job["pending_bytes_sha256"] = Value::String(sha.clone());
    job["pending_output"] = pending;
    job["result_evidence"] = evidence;
    job["publication_path"] = Value::String(format!("materials/{sha}.png"));
    let timestamp = now();
    let path = image_db(home, false)?;
    let connection = open_write(&path).ok_or_else(|| {
        GenerationError::new("ledger_unavailable", "The image ledger is unavailable")
    })?;
    connection
        .execute(
            "UPDATE image_producer_jobs SET job_json = ?2, state = 'published', updated_at = ?3 \
             WHERE image_producer_job_id = ?1",
            rusqlite::params![
                job_id,
                serde_json::to_string(&job).unwrap_or_default(),
                timestamp
            ],
        )
        .map_err(|_| {
            GenerationError::new("ledger_unavailable", "The image job could not be updated")
        })?;
    Ok(job)
}

pub fn mark_image_job_failed(home: &Path, job_id: &str, reason: &str) -> Option<Value> {
    let mut job = read_image_job(home, job_id)?;
    job["state"] = Value::String("failed".to_string());
    job["failure_reason"] = Value::String(reason.to_string());
    let path = image_db(home, false).ok()?;
    let connection = open_write(&path)?;
    let timestamp = now();
    connection
        .execute(
            "UPDATE image_producer_jobs SET job_json = ?2, state = 'failed', updated_at = ?3 \
             WHERE image_producer_job_id = ?1",
            rusqlite::params![job_id, serde_json::to_string(&job).ok()?, timestamp],
        )
        .ok()?;
    Some(job)
}

#[cfg(test)]
mod image_ledger_tests {
    use super::*;

    fn snapshot(operation: &str) -> Value {
        json!({
            "operation": operation,
            "target_id": "filmsuite-seedvr2-upscale-v1",
            "artist_input": {"prompt": "Upscale 2x", "seed": 42, "width": 64, "height": 64},
            "effective_input": {
                "upscale": {"source_job_id": "imgjob_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"},
                "graph": {"1": {"class_type": "LoadImage"}}
            },
            "context_basis": {
                "context_id": "imgctx_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "work_id": "imgwork_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "basis_kind": "draft",
                "revision_id": null,
                "draft_generation": 0,
                "basis_content_sha256": "a".repeat(64)
            },
            "attach_policy": {
                "mode": "current",
                "owner_token": format!("imgown_{}", "b".repeat(64)),
                "expected_revision": 1
            },
            "capability_manifest_sha256": "c".repeat(64),
            "api_graph_sha256": "d".repeat(64)
        })
    }

    const CAPABILITY: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
    const GRAPH: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";

    fn start<'a>(key: &'a str, request_snapshot: &'a Value) -> ImageJobStart<'a> {
        ImageJobStart {
            owner_scope: "film_owner:scratch",
            idempotency_key: key,
            request_snapshot,
            target_id: "filmsuite-seedvr2-upscale-v1",
            capability_manifest_sha256: CAPABILITY,
            api_graph_sha256: GRAPH,
        }
    }

    #[test]
    fn transitions_preserve_the_snapshot_and_refuse_illegal_steps() {
        let home = tempfile::tempdir().unwrap();
        let request = snapshot("upscale");
        let key = format!("imgop_{}", "1".repeat(32));
        let (job, fresh) = begin_image_job(home.path(), &start(&key, &request)).unwrap();
        assert!(fresh);
        assert_eq!(job["state"], "submitting");
        assert_eq!(job["provider"]["prompt_id"], Value::Null);
        assert_eq!(job["submission_count"], 1);
        assert!(job.get("submit_reconciliation").is_none());
        assert_eq!(job["request_snapshot"], request);

        let (replay, fresh) = begin_image_job(home.path(), &start(&key, &request)).unwrap();
        assert!(!fresh);
        assert_eq!(
            replay["image_producer_job_id"],
            job["image_producer_job_id"]
        );

        let job_id = job["image_producer_job_id"].as_str().unwrap();
        let path = image_db(home.path(), false).unwrap();
        let connection = Connection::open(&path).unwrap();
        let submitted: Option<f64> = connection
            .query_row(
                "SELECT submitted_at FROM image_producer_jobs WHERE image_producer_job_id = ?1",
                [job_id],
                |row| row.get(0),
            )
            .unwrap();
        assert!(submitted.is_none(), "an unbound submit has no submit time");
        drop(connection);
        let bound = bind_image_job_prompt(home.path(), job_id, "prompt-1").unwrap();
        assert_eq!(bound["state"], "queued");
        assert_eq!(bound["provider"]["prompt_id"], "prompt-1");
        assert_eq!(bound["submit_reconciliation"]["status"], "bound");
        assert_eq!(
            bound["submit_reconciliation"]["provider_prompt_id"],
            "prompt-1"
        );
        assert_eq!(bound["request_snapshot"], request);
        let connection = Connection::open(&path).unwrap();
        let submitted: Option<f64> = connection
            .query_row(
                "SELECT submitted_at FROM image_producer_jobs WHERE image_producer_job_id = ?1",
                [job_id],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            submitted.is_some(),
            "binding the prompt stamps the submit time"
        );

        assert!(transition_image_job(home.path(), job_id, "published", None).is_none());
        let running = mark_image_job_running(home.path(), job_id).unwrap();
        assert_eq!(running["state"], "running");
        assert_eq!(running["request_snapshot"], request);
        assert!(transition_image_job(home.path(), job_id, "queued", None).is_none());

        let failed =
            transition_image_job(home.path(), job_id, "failed", Some("execution_failed")).unwrap();
        assert_eq!(failed["state"], "failed");
        assert_eq!(failed["failure_reason"], "execution_failed");
        assert_eq!(failed["request_snapshot"], request);
        assert!(mark_image_job_running(home.path(), job_id).is_none());
    }

    #[test]
    fn an_unresolved_submit_records_python_quarantine_evidence() {
        let home = tempfile::tempdir().unwrap();
        let request = snapshot("compose");
        let key = format!("imgop_{}", "2".repeat(32));
        let (job, fresh) = begin_image_job(home.path(), &start(&key, &request)).unwrap();
        assert!(fresh);
        let job_id = job["image_producer_job_id"].as_str().unwrap().to_string();

        let quarantined = mark_image_job_submit_unresolved(home.path(), &job_id).unwrap();
        assert_eq!(quarantined["state"], "quarantined");
        assert_eq!(
            quarantined["quarantine_reason"],
            "submit-reconciliation-required"
        );
        assert_eq!(quarantined["submit_reconciliation"]["status"], "unresolved");
        assert_eq!(quarantined["submit_reconciliation"]["attempt"], 1);
        assert_eq!(quarantined["request_snapshot"], request);
        let record_ids = quarantined["quarantine_record_ids"].as_array().unwrap();
        assert_eq!(record_ids.len(), 1);
        let record_id = record_ids[0].as_str().unwrap();
        assert!(record_id.starts_with("imgq_"));
        assert_eq!(quarantined["last_quarantine_record_id"], record_id);
        assert!(mark_image_job_submit_unresolved(home.path(), &job_id).is_none());
        assert!(transition_image_job(home.path(), &job_id, "queued", None).is_none());

        struct Evidence {
            reason: String,
            original_state: String,
            recoverable: i64,
            result_sha256: Option<String>,
            evidence: Option<String>,
            payload: Option<Vec<u8>>,
        }
        let path = image_db(home.path(), false).unwrap();
        let connection = Connection::open(path).unwrap();
        let evidence: Evidence = connection
            .query_row(
                "SELECT reason, original_state, recoverable, result_sha256, evidence_json, payload \
                 FROM image_producer_quarantine WHERE record_id = ?1",
                [record_id],
                |row| {
                    Ok(Evidence {
                        reason: row.get(0)?,
                        original_state: row.get(1)?,
                        recoverable: row.get(2)?,
                        result_sha256: row.get(3)?,
                        evidence: row.get(4)?,
                        payload: row.get(5)?,
                    })
                },
            )
            .unwrap();
        assert_eq!(evidence.reason, "submit-reconciliation-required");
        assert_eq!(evidence.original_state, "submitting");
        assert_eq!(evidence.recoverable, 1);
        assert!(evidence.result_sha256.is_none());
        assert!(evidence.evidence.is_none());
        assert!(evidence.payload.is_none());
    }

    #[test]
    fn lost_jobs_keep_the_lifecycle_and_the_snapshot() {
        let home = tempfile::tempdir().unwrap();
        let request = snapshot("upscale");
        let key = format!("imgop_{}", "3".repeat(32));
        let (job, _) = begin_image_job(home.path(), &start(&key, &request)).unwrap();
        let job_id = job["image_producer_job_id"].as_str().unwrap().to_string();
        let bound = bind_image_job_prompt(home.path(), &job_id, "prompt-3").unwrap();
        assert_eq!(bound["state"], "queued");
        let lost = mark_image_job_lost(home.path(), &job_id).unwrap();
        assert_eq!(lost["state"], "quarantined");
        assert_eq!(lost["quarantine_reason"], "job_lost");
        assert_eq!(lost["request_snapshot"], request);
    }

    #[test]
    fn execution_memory_errors_are_named_out_of_memory() {
        let entry = |status: &str, exception_type: &str, message: &str| {
            json!({
                "status": {
                    "status_str": status,
                    "completed": true,
                    "messages": [["execution_error", {
                        "exception_type": exception_type,
                        "exception_message": message
                    }]]
                }
            })
        };
        assert_eq!(
            comfy_failure_reason(&entry(
                "error",
                "torch.OutOfMemoryError",
                "CUDA out of memory: tried to allocate 2.00 GiB"
            )),
            "out_of_memory"
        );
        assert_eq!(
            comfy_failure_reason(&entry(
                "error",
                "RuntimeError",
                "Allocation on device 0 would exceed allowed memory. Not enough memory"
            )),
            "out_of_memory"
        );
        assert_eq!(
            comfy_failure_reason(&entry(
                "error",
                "RuntimeError",
                "hostbuf_file_reader_read failed"
            )),
            "out_of_memory"
        );
        assert_eq!(
            comfy_failure_reason(&entry("error", "RuntimeError", "node exploded")),
            "execution_failed"
        );
        assert_eq!(
            comfy_failure_reason(&json!({"status": {"status_str": "error"}})),
            "execution_failed"
        );
        assert_eq!(
            comfy_failure_reason(&json!({
                "status": {"messages": [["execution_error", {"exception_message": null}]]}
            })),
            "execution_failed"
        );
    }
}
