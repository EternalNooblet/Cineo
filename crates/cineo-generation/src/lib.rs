//! Read-only projection of the generation ledgers for the Jobs panel.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};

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
    fn new(code: &str, message: &str) -> Self {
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

fn dismissed_ids(home: &Path, owner_scope: &str) -> HashSet<String> {
    let leaf = owner_scope
        .strip_prefix("film_owner:")
        .unwrap_or(owner_scope);
    let mut candidates = Vec::new();
    for base in [
        home.join("hermes"),
        home.join("plugin-data"),
        home.to_path_buf(),
    ] {
        for id in ["film-suite", "flux3-console"] {
            candidates.push(
                base.join(id)
                    .join("jobs-dismissed")
                    .join(format!("jobs-dismissed-{leaf}.json")),
            );
        }
    }
    for path in candidates {
        let Ok(raw) = std::fs::read_to_string(path) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let ids: HashSet<String> = value
            .get("job_ids")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(ToString::to_string)
            .collect();
        if !ids.is_empty() {
            return ids;
        }
    }
    HashSet::new()
}

pub fn jobs_list(
    home: &Path,
    owner_scope: &str,
    limit: usize,
    include_dismissed: bool,
) -> Result<Value, GenerationError> {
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
