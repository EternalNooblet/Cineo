//! Take A/B review: one append-only JSON Lines file per project
//! (`core/dashboard/review/decisions.py`).
//!
//! Every line holds one `comparison`, `note` or `decision` record. Lines are
//! written with Python's default separators and sorted keys, and are never
//! rewritten.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use rand::RngCore;
use serde_json::{json, Map, Value};

pub const SCHEMA: &str = "studio.take-review/1";
pub const RECORD_MAX: usize = 20_000;
pub const NOTE_TEXT_MAX: usize = 500;

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct ReviewError {
    pub code: String,
    pub message: String,
}

impl ReviewError {
    fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
        }
    }

    pub fn as_value(&self) -> Value {
        json!({"code": self.code, "message": self.message, "retryable": false})
    }
}

fn token_hex(bytes: usize) -> String {
    let mut buffer = vec![0_u8; bytes];
    rand::rng().fill_bytes(&mut buffer);
    buffer.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn now() -> f64 {
    let value = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs_f64())
        .unwrap_or(0.0);
    (value * 1000.0).round() / 1000.0
}

fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut ordered = std::collections::BTreeMap::new();
            for (key, value) in object {
                ordered.insert(key.clone(), sorted(value));
            }
            let mut out = Map::new();
            for (key, value) in ordered {
                out.insert(key, value);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

/// Python's `json.dumps(value, sort_keys=True, ensure_ascii=False)`.
pub fn python_json(value: &Value) -> String {
    fn write(value: &Value, out: &mut String) {
        match value {
            Value::Object(object) => {
                out.push('{');
                let mut keys: Vec<&String> = object.keys().collect();
                keys.sort();
                for (index, key) in keys.into_iter().enumerate() {
                    if index > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(&serde_json::to_string(key).expect("key"));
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
            other => out.push_str(&serde_json::to_string(other).expect("scalar")),
        }
    }
    let mut out = String::new();
    write(&sorted(value), &mut out);
    out
}

fn canonical_project(project_id: &str) -> bool {
    project_id.len() == 36
        && project_id.starts_with("prj_")
        && project_id[4..].bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub struct ReviewStore {
    root: PathBuf,
}

impl ReviewStore {
    pub fn open(home: &Path) -> Self {
        Self {
            root: review_root(home),
        }
    }

    #[cfg(test)]
    fn at(root: PathBuf) -> Self {
        Self { root }
    }

    fn path(&self, project_id: &str) -> Result<PathBuf, ReviewError> {
        if !canonical_project(project_id) {
            return Err(ReviewError::new(
                "invalid_project",
                "The project id is invalid.",
            ));
        }
        Ok(self.root.join(format!("{project_id}.jsonl")))
    }

    pub fn records(&self, project_id: &str) -> Result<Vec<Value>, ReviewError> {
        let path = self.path(project_id)?;
        let Ok(text) = fs::read_to_string(&path) else {
            return Ok(Vec::new());
        };
        let mut rows = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let Ok(value) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if value
                .get("kind")
                .and_then(Value::as_str)
                .is_some_and(|kind| matches!(kind, "comparison" | "note" | "decision"))
            {
                rows.push(value);
            }
        }
        if rows.len() > RECORD_MAX {
            rows.drain(..rows.len() - RECORD_MAX);
        }
        Ok(rows)
    }

    fn append(&self, project_id: &str, record: &Value) -> Result<Value, ReviewError> {
        let path = self.path(project_id)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|_| {
                ReviewError::new(
                    "review_unavailable",
                    "The review file could not be written.",
                )
            })?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|_| {
                ReviewError::new(
                    "review_unavailable",
                    "The review file could not be written.",
                )
            })?;
        let line = format!("{}\n", python_json(record));
        file.write_all(line.as_bytes())
            .and_then(|_| file.flush())
            .and_then(|_| file.sync_all())
            .map_err(|_| {
                ReviewError::new(
                    "review_unavailable",
                    "The review file could not be written.",
                )
            })?;
        Ok(record.clone())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start(
        &self,
        project_id: &str,
        shot: &str,
        take_a: Value,
        take_b: Value,
        blind: bool,
        by: &str,
    ) -> Result<Value, ReviewError> {
        let same = take_a.get("id") == take_b.get("id");
        if same {
            return Err(ReviewError::new(
                "same_take",
                "Both sides are the same take.",
            ));
        }
        let swapped = blind && rand::random::<bool>();
        let (a, b) = if swapped {
            (take_b.clone(), take_a.clone())
        } else {
            (take_a.clone(), take_b.clone())
        };
        let comparison_id = format!("cmp_{}", token_hex(16));
        let record = json!({
            "schema": SCHEMA,
            "kind": "comparison",
            "comparison_id": comparison_id,
            "shot": shot,
            "blind": blind,
            "by": by,
            "at": now(),
            "a": a,
            "b": b,
            "picked": [take_a.get("id").cloned().unwrap_or(Value::Null), take_b.get("id").cloned().unwrap_or(Value::Null)]
        });
        static LOCK: Mutex<()> = Mutex::new(());
        let _guard = LOCK.lock().expect("review lock");
        self.append(project_id, &record)
    }

    fn comparison(rows: &[Value], comparison_id: &str) -> Result<Value, ReviewError> {
        rows.iter()
            .find(|row| {
                row.get("kind").and_then(Value::as_str) == Some("comparison")
                    && row.get("comparison_id").and_then(Value::as_str) == Some(comparison_id)
            })
            .cloned()
            .ok_or_else(|| {
                ReviewError::new(
                    "comparison_unknown",
                    "That comparison is not in this project.",
                )
            })
    }

    pub fn note(
        &self,
        project_id: &str,
        comparison_id: &str,
        frame: i64,
        text: &str,
        by: &str,
    ) -> Result<Value, ReviewError> {
        let text: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let text: String = text.chars().take(NOTE_TEXT_MAX).collect();
        if text.is_empty() {
            return Err(ReviewError::new("empty_note", "A note needs text."));
        }
        static LOCK: Mutex<()> = Mutex::new(());
        let _guard = LOCK.lock().expect("review lock");
        let rows = self.records(project_id)?;
        let comparison = Self::comparison(&rows, comparison_id)?;
        let record = json!({
            "schema": SCHEMA,
            "kind": "note",
            "note_id": format!("nte_{}", token_hex(8)),
            "comparison_id": comparison_id,
            "shot": comparison["shot"],
            "frame": frame,
            "text": text,
            "by": by,
            "at": now()
        });
        self.append(project_id, &record)
    }

    pub fn decide(
        &self,
        project_id: &str,
        comparison_id: &str,
        chosen: &str,
        by: &str,
    ) -> Result<Value, ReviewError> {
        static LOCK: Mutex<()> = Mutex::new(());
        let _guard = LOCK.lock().expect("review lock");
        let rows = self.records(project_id)?;
        let comparison = Self::comparison(&rows, comparison_id)?;
        let decided = rows.iter().any(|row| {
            row.get("kind").and_then(Value::as_str) == Some("decision")
                && row.get("comparison_id").and_then(Value::as_str) == Some(comparison_id)
        });
        if decided {
            return Err(ReviewError::new(
                "already_decided",
                "This comparison already has a decision.",
            ));
        }
        let notes: Vec<Value> = rows
            .iter()
            .filter(|row| {
                row.get("kind").and_then(Value::as_str) == Some("note")
                    && row.get("comparison_id").and_then(Value::as_str) == Some(comparison_id)
            })
            .map(|row| {
                json!({
                    "frame": row["frame"],
                    "text": row["text"],
                    "by": row["by"]
                })
            })
            .collect();
        let take = &comparison[chosen];
        let record = json!({
            "schema": SCHEMA,
            "kind": "decision",
            "comparison_id": comparison_id,
            "shot": comparison["shot"],
            "take_ids": [comparison["a"]["id"], comparison["b"]["id"]],
            "sha256": [comparison["a"]["sha256"], comparison["b"]["sha256"]],
            "blind": comparison["blind"],
            "chosen_slot": chosen,
            "chosen": take["id"],
            "chosen_sha256": take["sha256"],
            "notes": notes,
            "by": by,
            "at": now()
        });
        self.append(project_id, &record)
    }

    pub fn view(&self, project_id: &str, shot: Option<&str>) -> Result<Value, ReviewError> {
        let mut rows = self.records(project_id)?;
        if let Some(shot) = shot {
            rows.retain(|row| row.get("shot").and_then(Value::as_str) == Some(shot));
        }
        let decisions: std::collections::HashMap<String, Value> = rows
            .iter()
            .filter(|row| row.get("kind").and_then(Value::as_str) == Some("decision"))
            .filter_map(|row| {
                row.get("comparison_id")
                    .and_then(Value::as_str)
                    .map(|id| (id.to_string(), row.clone()))
            })
            .collect();
        let mut notes: std::collections::HashMap<String, Vec<Value>> =
            std::collections::HashMap::new();
        for row in &rows {
            if row.get("kind").and_then(Value::as_str) != Some("note") {
                continue;
            }
            let Some(id) = row.get("comparison_id").and_then(Value::as_str) else {
                continue;
            };
            let mut note = Map::new();
            for key in ["note_id", "frame", "text", "by", "at"] {
                note.insert(
                    key.to_string(),
                    row.get(key).cloned().unwrap_or(Value::Null),
                );
            }
            notes
                .entry(id.to_string())
                .or_default()
                .push(Value::Object(note));
        }
        let mut comparisons = Vec::new();
        for row in rows.iter().rev() {
            if row.get("kind").and_then(Value::as_str) != Some("comparison") {
                continue;
            }
            let id = row
                .get("comparison_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let mut entry = row.as_object().cloned().unwrap_or_default();
            entry.insert(
                "notes".to_string(),
                Value::Array(notes.get(&id).cloned().unwrap_or_default()),
            );
            entry.insert(
                "decision".to_string(),
                decisions.get(&id).cloned().unwrap_or(Value::Null),
            );
            comparisons.push(Value::Object(entry));
        }
        let open: Vec<Value> = comparisons
            .iter()
            .filter(|comparison| comparison.get("decision").is_some_and(Value::is_null))
            .filter_map(|comparison| comparison.get("comparison_id").cloned())
            .collect();
        let decisions: Vec<Value> = rows
            .iter()
            .rev()
            .filter(|row| row.get("kind").and_then(Value::as_str) == Some("decision"))
            .cloned()
            .collect();
        Ok(json!({
            "schema": SCHEMA,
            "project_id": project_id,
            "comparisons": comparisons,
            "open": open,
            "decisions": decisions
        }))
    }
}

fn review_root(home: &Path) -> PathBuf {
    let parent = home.join("hermes");
    let legacy = parent.join("flux3-console").join("review");
    let current = parent.join("film-suite").join("review");
    if legacy.is_dir() && !current.is_dir() {
        legacy
    } else {
        current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROJECT: &str = "prj_0123456789abcdef0123456789abcdef";

    fn take(id: &str) -> Value {
        json!({"id": id, "label": id, "sha256": "a".repeat(64)})
    }

    #[test]
    fn comparison_notes_and_decision_round_trip() {
        let temp = tempfile::tempdir().unwrap();
        let store = ReviewStore::at(temp.path().to_path_buf());
        let comparison = store
            .start(
                PROJECT,
                "1",
                take("take-a"),
                take("take-b"),
                false,
                "artist",
            )
            .unwrap();
        let id = comparison["comparison_id"].as_str().unwrap();
        assert!(id.starts_with("cmp_"));
        assert_eq!(comparison["a"]["id"], "take-a");

        let note = store
            .note(PROJECT, id, 12, "  too   dark ", "artist")
            .unwrap();
        assert_eq!(note["text"], "too dark");
        assert!(note["note_id"].as_str().unwrap().starts_with("nte_"));

        let decision = store.decide(PROJECT, id, "b", "artist").unwrap();
        assert_eq!(decision["chosen"], "take-b");
        assert_eq!(decision["notes"][0]["frame"], 12);
        assert!(store.decide(PROJECT, id, "a", "artist").is_err());

        let view = store.view(PROJECT, None).unwrap();
        assert_eq!(view["comparisons"].as_array().unwrap().len(), 1);
        assert_eq!(view["comparisons"][0]["notes"].as_array().unwrap().len(), 1);
        assert_eq!(view["comparisons"][0]["decision"]["chosen"], "take-b");
        assert_eq!(view["open"].as_array().unwrap().len(), 0);
        assert_eq!(view["decisions"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn lines_use_python_separators_and_sorted_keys() {
        let temp = tempfile::tempdir().unwrap();
        let store = ReviewStore::at(temp.path().to_path_buf());
        store
            .start(PROJECT, "1", take("a"), take("b"), false, "artist")
            .unwrap();
        let raw = fs::read_to_string(temp.path().join(format!("{PROJECT}.jsonl"))).unwrap();
        assert!(raw.starts_with("{\"a\": {\"id\": \"a\", \"label\": \"a\", \"sha256\": "));
        assert!(raw.contains(", \"at\": "));
        assert!(raw.ends_with("}\n"));
    }

    #[test]
    fn errors_match_the_reference() {
        let temp = tempfile::tempdir().unwrap();
        let store = ReviewStore::at(temp.path().to_path_buf());
        assert_eq!(
            store
                .start(PROJECT, "1", take("a"), take("a"), false, "artist")
                .unwrap_err()
                .code,
            "same_take"
        );
        assert_eq!(
            store
                .note(PROJECT, "cmp_x", 1, " ", "artist")
                .unwrap_err()
                .code,
            "empty_note"
        );
        assert_eq!(
            store
                .decide(PROJECT, "cmp_x", "a", "artist")
                .unwrap_err()
                .code,
            "comparison_unknown"
        );
        assert_eq!(store.records("nope").unwrap_err().code, "invalid_project");
    }
}
