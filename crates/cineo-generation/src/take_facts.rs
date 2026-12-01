//! H3 take facts: freeze-check and lineage, read from the video ledger and
//! the write-once `h3-take-facts/<sha256(job)>.json` sidecars.

use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::{first_file, GenerationError, VIDEO_SCHEMA};

pub const TAKE_FACTS_SCHEMA: &str = "studio.h3-take-facts/1";
pub const NOT_CONTINUABLE: &str = "This take was made before continuation existed";

const LINEAGE_LIMIT: usize = 200;
const JOB_LABEL_MAX: usize = 120;

#[derive(Debug, Clone)]
struct TakeRow {
    job_id: String,
    target_id: String,
    request: Value,
}

fn facts_root(home: &Path) -> Option<PathBuf> {
    let ledger = first_file(home, VIDEO_SCHEMA)?;
    Some(ledger.parent()?.join("h3-take-facts"))
}

fn facts_path(root: &Path, job_id: &str) -> PathBuf {
    let digest = Sha256::digest(job_id.as_bytes());
    root.join(format!("{}.json", hex::encode(digest)))
}

pub fn read_take_facts(root: &Path, job_id: &str) -> Option<Value> {
    let raw = std::fs::read_to_string(facts_path(root, job_id)).ok()?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    if value.get("schema").and_then(Value::as_str) != Some(TAKE_FACTS_SCHEMA)
        || value.get("studio_job_id").and_then(Value::as_str) != Some(job_id)
    {
        return None;
    }
    Some(value)
}

/// Write-once merge of take facts: an existing key is never overwritten.
/// The write is atomic and keeps the Python indentation the page reads.
pub fn merge_take_facts(home: &Path, job_id: &str, update: &Value) -> Option<Value> {
    let root = facts_root(home)?;
    std::fs::create_dir_all(&root).ok()?;
    let mut current = read_take_facts(&root, job_id)
        .unwrap_or_else(|| json!({"schema": TAKE_FACTS_SCHEMA, "studio_job_id": job_id}));
    let target = current.as_object_mut()?;
    for (key, value) in update.as_object()? {
        target.entry(key.clone()).or_insert_with(|| value.clone());
    }
    let text = cineo_store::naming::python_indent(&current, 1);
    cineo_store::atomic_write(&facts_path(&root, job_id), text.as_bytes(), 0o600).ok()?;
    Some(current)
}

/// Path-free projection for poll receipts and the jobs list.
pub fn public_take_facts(home: &Path, job_id: &str) -> Option<Value> {
    let root = facts_root(home)?;
    let facts = read_take_facts(&root, job_id)?;
    let mut out = serde_json::Map::new();
    for key in [
        "effective_frames",
        "canvas",
        "media",
        "motion_activity",
        "frozen",
        "motion_state",
        "prompt_sent",
        "runtime",
        "runtime_tested",
        "runtime_check",
        "mctx",
        "mctx_state",
        "continuation",
        "motion_relative",
        "barely_moves",
        "freeze_check",
        "finish",
        "controls",
        "batch",
        "upscale",
    ] {
        if let Some(value) = facts.get(key) {
            out.insert(key.to_string(), value.clone());
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

fn takes(home: &Path, project_id: Option<&str>) -> Result<Vec<TakeRow>, GenerationError> {
    let Some(path) = first_file(home, VIDEO_SCHEMA) else {
        return Ok(Vec::new());
    };
    let connection = Connection::open_with_flags(
        &path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .or_else(|_| Connection::open(&path))
    .map_err(|_| {
        GenerationError::new(
            "private_state_unavailable",
            "Generation private state is unavailable",
        )
    })?;
    let _ = connection.busy_timeout(std::time::Duration::from_secs(5));
    let sql = match project_id {
        Some(_) => {
            "SELECT studio_job_id, target_id, request_json FROM studio_jobs \
             WHERE state = 'ready' AND target_id LIKE 'minimax-h3-%' AND project_id = ?1 \
             ORDER BY created_at DESC, rowid DESC LIMIT 200"
        }
        None => {
            "SELECT studio_job_id, target_id, request_json FROM studio_jobs \
             WHERE state = 'ready' AND target_id LIKE 'minimax-h3-%' \
             ORDER BY created_at DESC, rowid DESC LIMIT 200"
        }
    };
    let mut statement = connection.prepare(sql).map_err(|_| {
        GenerationError::new(
            "private_state_unavailable",
            "Generation private state is unavailable",
        )
    })?;
    let collect = |row: &rusqlite::Row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2).unwrap_or_else(|_| "{}".to_string()),
        ))
    };
    let rows: Vec<(String, String, String)> = match project_id {
        Some(project) => statement
            .query_map([project], |row| collect(row))
            .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
            .map_err(|_| {
                GenerationError::new(
                    "private_state_unavailable",
                    "Generation private state is unavailable",
                )
            })?,
        None => statement
            .query_map([], |row| collect(row))
            .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
            .map_err(|_| {
                GenerationError::new(
                    "private_state_unavailable",
                    "Generation private state is unavailable",
                )
            })?,
    };
    let mut out = Vec::new();
    for (job_id, target_id, request_raw) in rows.into_iter().take(LINEAGE_LIMIT) {
        let request = serde_json::from_str::<Value>(&request_raw).unwrap_or_else(|_| json!({}));
        out.push(TakeRow {
            job_id,
            target_id,
            request,
        });
    }
    Ok(out)
}

fn project_id(owner_scope: &str) -> Option<&str> {
    owner_scope
        .strip_prefix("film_owner:")
        .filter(|value| *value != "scratch")
}

fn prompt(row: &TakeRow) -> Option<&str> {
    row.request
        .get("args")
        .and_then(|args| args.get("prompt"))
        .and_then(Value::as_str)
}

fn job_label(text: &str) -> String {
    let value = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = value.chars().count();
    if count > JOB_LABEL_MAX {
        let mut trimmed: String = value.chars().take(JOB_LABEL_MAX - 1).collect();
        trimmed = trimmed.trim_end().to_string();
        format!("{trimmed}\u{2026}")
    } else {
        value
    }
}

fn not_a_take() -> GenerationError {
    GenerationError::new(
        "invalid_request",
        "That take is not a finished take of this scope",
    )
}

pub fn freeze_check(
    home: &Path,
    owner_scope: &str,
    job_id: &str,
) -> Result<Value, GenerationError> {
    let rows = takes(home, project_id(owner_scope))?;
    let Some(row) = rows.iter().find(|row| row.job_id == job_id) else {
        return Err(not_a_take());
    };
    let facts = facts_root(home)
        .and_then(|root| read_take_facts(&root, &row.job_id))
        .unwrap_or_else(|| json!({}));
    let Some(check) = facts.get("freeze_check").filter(|value| value.is_object()) else {
        return Ok(json!({
            "studio_job_id": row.job_id,
            "verdict": "unmeasured",
            "frozen": null,
            "act": null,
            "hold_end": null,
            "measured": false
        }));
    };
    let verdict = check.get("verdict").and_then(Value::as_str);
    let mut answer = Map::new();
    answer.insert(
        "studio_job_id".to_string(),
        Value::String(row.job_id.clone()),
    );
    answer.insert(
        "measured".to_string(),
        Value::Bool(matches!(verdict, Some("frozen" | "moving"))),
    );
    for key in [
        "verdict",
        "frozen",
        "act",
        "hold_end",
        "act_below",
        "reference",
        "advice",
    ] {
        answer.insert(
            key.to_string(),
            check.get(key).cloned().unwrap_or(Value::Null),
        );
    }
    Ok(Value::Object(answer))
}

fn lineage_entry(row: &TakeRow, facts: &Value) -> Value {
    let mctx = facts.get("mctx").filter(|value| value.is_object());
    json!({
        "studio_job_id": row.job_id,
        "target_id": row.target_id,
        "label": prompt(row).map(job_label).unwrap_or_default(),
        "relation": mctx.and_then(|mctx| mctx.get("relation")).cloned().unwrap_or(Value::Null),
        "self_id": mctx.and_then(|mctx| mctx.get("self_id")).cloned().unwrap_or(Value::Null)
    })
}

pub fn lineage(home: &Path, owner_scope: &str, job_id: &str) -> Result<Value, GenerationError> {
    let rows = takes(home, project_id(owner_scope))?;
    let Some(row) = rows.iter().find(|row| row.job_id == job_id) else {
        return Err(not_a_take());
    };
    let root = facts_root(home);
    let facts = root
        .as_deref()
        .and_then(|root| read_take_facts(root, &row.job_id))
        .unwrap_or_else(|| json!({}));
    let mctx = facts
        .get("mctx_state")
        .and_then(Value::as_str)
        .filter(|state| *state == "paired")
        .and_then(|_| facts.get("mctx"))
        .filter(|value| value.is_object())
        .cloned();
    let mut answer = json!({
        "studio_job_id": row.job_id,
        "continuable": mctx.is_some(),
        "offers": [],
        "reason": null,
        "mctx": mctx,
        "parents": [],
        "children": [],
        "continuation": facts.get("continuation").cloned().unwrap_or(Value::Null)
    });
    let Some(mctx) = mctx else {
        answer["reason"] = Value::String(NOT_CONTINUABLE.to_string());
        return Ok(answer);
    };
    answer["offers"] = json!(["extend", "prepend", "bridge"]);
    let mut sidecars: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    let mut by_self: std::collections::HashMap<String, &TakeRow> = std::collections::HashMap::new();
    for other in &rows {
        let other_facts = root
            .as_deref()
            .and_then(|root| read_take_facts(root, &other.job_id))
            .unwrap_or_else(|| json!({}));
        let paired = other_facts.get("mctx_state").and_then(Value::as_str) == Some("paired");
        if let Some(self_id) = paired
            .then(|| other_facts.get("mctx"))
            .flatten()
            .and_then(|mctx| mctx.get("self_id"))
            .and_then(Value::as_str)
        {
            by_self.insert(self_id.to_string(), other);
            sidecars.insert(other.job_id.clone(), other_facts);
        }
    }
    let mut parents = Vec::new();
    for parent_id in mctx
        .get("parents")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        match by_self.get(parent_id) {
            Some(parent) => parents.push(lineage_entry(
                parent,
                sidecars.get(&parent.job_id).expect("sidecar"),
            )),
            None => parents.push(json!({
                "studio_job_id": null,
                "self_id": parent_id,
                "relation": null,
                "label": null
            })),
        }
    }
    let self_id = mctx.get("self_id").and_then(Value::as_str).unwrap_or("");
    let mut children = Vec::new();
    for other in &rows {
        let other_facts = sidecars.get(&other.job_id);
        let Some(other_facts) = other_facts else {
            continue;
        };
        let is_child = other_facts
            .get("mctx")
            .and_then(|mctx| mctx.get("parents"))
            .and_then(Value::as_array)
            .is_some_and(|parents| {
                parents
                    .iter()
                    .any(|parent| parent.as_str() == Some(self_id))
            });
        if is_child {
            children.push(lineage_entry(other, other_facts));
        }
    }
    answer["parents"] = Value::Array(parents);
    answer["children"] = Value::Array(children);
    answer["relation_label"] = mctx
        .get("relation")
        .and_then(Value::as_str)
        .and_then(|relation| match relation {
            "extends" => Some("continues"),
            "prepends" => Some("leads into"),
            "bridges" => Some("bridges"),
            _ => None,
        })
        .map(|label| Value::String(label.to_string()))
        .unwrap_or(Value::Null);
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROJECT: &str = "prj_11111111111111111111111111111111";

    fn setup(home: &Path) -> (String, String) {
        let film = home.join("plugin-data/film-suite");
        std::fs::create_dir_all(&film).unwrap();
        let connection = Connection::open(film.join(VIDEO_SCHEMA)).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE studio_jobs (
                    studio_job_id TEXT PRIMARY KEY,
                    project_id TEXT,
                    state TEXT NOT NULL,
                    target_id TEXT NOT NULL,
                    requested_basename TEXT NOT NULL,
                    published_path TEXT,
                    request_json TEXT NOT NULL,
                    created_at REAL NOT NULL,
                    updated_at REAL,
                    running_at REAL,
                    completed_at REAL,
                    reason_code TEXT
                );",
            )
            .unwrap();
        let first = "studio:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string();
        let second = "studio:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string();
        for (index, job) in [&first, &second].iter().enumerate() {
            connection
                .execute(
                    "INSERT INTO studio_jobs (studio_job_id, project_id, state, target_id, requested_basename, request_json, created_at) \
                     VALUES (?1, ?2, 'ready', 'minimax-h3-t2v', 'take.mp4', ?3, ?4)",
                    rusqlite::params![
                        job,
                        PROJECT,
                        json!({"args": {"prompt": format!("A take {index}")}}).to_string(),
                        index as f64
                    ],
                )
                .unwrap();
        }
        (first, second)
    }

    fn write_facts(home: &Path, job: &str, value: Value) {
        let root = facts_root(home).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(facts_path(&root, job), serde_json::to_vec(&value).unwrap()).unwrap();
    }

    #[test]
    fn freeze_check_reads_the_sidecar_and_falls_back_to_unmeasured() {
        let home = tempfile::tempdir().unwrap();
        let (first, second) = setup(home.path());
        write_facts(
            home.path(),
            &first,
            json!({
                "schema": TAKE_FACTS_SCHEMA,
                "studio_job_id": first,
                "freeze_check": {
                    "verdict": "frozen", "frozen": true, "act": 2, "hold_end": 12,
                    "act_below": 3, "reference": [1, 2], "advice": "reroll"
                }
            }),
        );
        let value = freeze_check(home.path(), &format!("film_owner:{PROJECT}"), &first).unwrap();
        assert_eq!(value["measured"], true);
        assert_eq!(value["verdict"], "frozen");
        assert_eq!(value["act"], 2);
        assert_eq!(value["hold_end"], 12);

        let value = freeze_check(home.path(), &format!("film_owner:{PROJECT}"), &second).unwrap();
        assert_eq!(value["measured"], false);
        assert_eq!(value["verdict"], "unmeasured");
        assert_eq!(value["frozen"], Value::Null);

        let error = freeze_check(
            home.path(),
            &format!("film_owner:{PROJECT}"),
            "studio:cccccccccccccccccccccccccccccccc",
        )
        .unwrap_err();
        assert_eq!(error.code, "invalid_request");
        assert_eq!(
            error.message,
            "That take is not a finished take of this scope"
        );
    }

    #[test]
    fn lineage_links_parents_and_children() {
        let home = tempfile::tempdir().unwrap();
        let (first, second) = setup(home.path());
        write_facts(
            home.path(),
            &first,
            json!({
                "schema": TAKE_FACTS_SCHEMA,
                "studio_job_id": first,
                "mctx_state": "paired",
                "mctx": {"self_id": "self-1", "parents": [], "relation": "extends"},
                "continuation": {"role": "extend"}
            }),
        );
        write_facts(
            home.path(),
            &second,
            json!({
                "schema": TAKE_FACTS_SCHEMA,
                "studio_job_id": second,
                "mctx_state": "paired",
                "mctx": {"self_id": "self-2", "parents": ["self-1"], "relation": "prepends"}
            }),
        );
        let value = lineage(home.path(), &format!("film_owner:{PROJECT}"), &first).unwrap();
        assert_eq!(value["continuable"], true);
        assert_eq!(value["offers"], json!(["extend", "prepend", "bridge"]));
        assert_eq!(value["children"][0]["studio_job_id"], second);
        assert_eq!(value["children"][0]["relation"], "prepends");
        assert_eq!(value["parents"].as_array().unwrap().len(), 0);
        assert_eq!(value["relation_label"], "continues");

        let value = lineage(home.path(), &format!("film_owner:{PROJECT}"), &second).unwrap();
        assert_eq!(value["parents"][0]["studio_job_id"], first);
        assert_eq!(value["relation_label"], "leads into");
    }

    #[test]
    fn lineage_without_a_sidecar_names_the_plain_reason() {
        let home = tempfile::tempdir().unwrap();
        let (first, _) = setup(home.path());
        let value = lineage(home.path(), &format!("film_owner:{PROJECT}"), &first).unwrap();
        assert_eq!(value["continuable"], false);
        assert_eq!(value["reason"], NOT_CONTINUABLE);
        assert_eq!(value["offers"].as_array().unwrap().len(), 0);
    }
}
