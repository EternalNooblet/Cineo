//! The profile Image state (`studio.image-state/2`) and its owner index.
//!
//! The Python composition root keeps image contexts beside the plugin state
//! root (`<home>/film-suite/image-contexts`) and context ownership in the job
//! ledger's folder. This module reads the append-only revision files and
//! publishes one new revision for Keep, without rewriting an earlier file.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use hmac::{Hmac, Mac};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

pub const STATE_SCHEMA: &str = "studio.image-state/2";
pub const SCRATCH_OWNER: &str = "film_owner:scratch";

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct StateError {
    pub code: String,
    pub message: String,
}

impl StateError {
    pub fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
        }
    }
}

fn hex_digest(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

pub fn short_digest(prefix: &str, data: &[u8]) -> String {
    format!("{prefix}{}", &hex_digest(data)[..32])
}

fn plugin_leaf(parent: &Path, leaf: &str) -> PathBuf {
    let legacy = parent.join("flux3-console").join(leaf);
    let current = parent.join("film-suite").join(leaf);
    match (legacy.exists(), current.exists()) {
        (true, false) => legacy,
        (false, true) => current,
        (true, true) => {
            if legacy.is_dir() && current.is_dir() {
                current
            } else {
                legacy
            }
        }
        (false, false) => {
            let legacy_root = parent.join("flux3-console");
            let current_root = parent.join("film-suite");
            if legacy_root.is_dir() && !current_root.is_dir() {
                legacy
            } else {
                current
            }
        }
    }
}

pub fn contexts_root(home: &Path) -> PathBuf {
    plugin_leaf(home, "image-contexts")
}

fn state_data_root(home: &Path) -> PathBuf {
    plugin_leaf(&home.join("plugin-data"), "")
}

pub fn owner_index_path(home: &Path) -> PathBuf {
    state_data_root(home).join("image-context-owners.sqlite3")
}

pub fn step_history_root(home: &Path) -> PathBuf {
    state_data_root(home).join("image-step-history")
}

/// The private edit records, masks and built results.
pub fn edits_root(home: &Path) -> PathBuf {
    state_data_root(home).join("image-edits")
}

pub fn prepared_root(home: &Path) -> PathBuf {
    // Python: prepared_cache_dir() = state_root(<base>/hermes) / "prepared".
    let legacy = home.join("hermes").join("flux3-console").join("prepared");
    let current = home.join("hermes").join("film-suite").join("prepared");
    match (legacy.exists(), current.exists()) {
        (true, false) => legacy,
        (false, true) => current,
        (true, true) => current,
        (false, false) => {
            if home.join("hermes").join("flux3-console").is_dir()
                && !home.join("hermes").join("film-suite").is_dir()
            {
                legacy
            } else {
                current
            }
        }
    }
}

pub fn recipes_root(home: &Path) -> PathBuf {
    prepared_root(home)
        .parent()
        .map(|root| root.join("image-recipes"))
        .unwrap_or_else(|| home.join("hermes/film-suite/image-recipes"))
}

pub fn owner_map(home: &Path) -> Result<HashMap<String, String>, StateError> {
    let path = owner_index_path(home);
    let mut out = HashMap::new();
    if !path.is_file() {
        return Ok(out);
    }
    let connection = rusqlite::Connection::open_with_flags(
        &path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| StateError::new("image_state_unavailable", "Image state is unavailable"))?;
    let Ok(mut statement) =
        connection.prepare("SELECT context_id, owner_scope FROM image_context_owners")
    else {
        return Ok(out);
    };
    let Ok(rows) = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    }) else {
        return Ok(out);
    };
    for row in rows.flatten() {
        out.insert(row.0, row.1);
    }
    Ok(out)
}

/// The owner of a context: an unclaimed context predates owners and is scratch's.
pub fn owner_of(home: &Path, context_id: &str) -> String {
    owner_map(home)
        .ok()
        .and_then(|owners| owners.get(context_id).cloned())
        .unwrap_or_else(|| SCRATCH_OWNER.to_string())
}

pub fn require_owned(home: &Path, context_id: &str, owner_scope: &str) -> Result<(), StateError> {
    if owner_of(home, context_id) != owner_scope {
        return Err(StateError::new(
            "image_context_not_owned",
            "This image belongs to another project",
        ));
    }
    Ok(())
}

fn revision_file_name(name: &str) -> Option<u64> {
    let rest = name.strip_prefix('r')?;
    let (revision, operation) = rest.split_once('-')?;
    if revision.len() != 20 || !revision.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if !operation.starts_with("imgop_") || !operation.ends_with(".json") {
        return None;
    }
    let id = operation.strip_prefix("imgop_")?.strip_suffix(".json")?;
    if id.len() != 32
        || !id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    revision.parse::<u64>().ok()
}

fn latest_state(context: &Path) -> Option<Value> {
    let state_dir = context.join("state");
    let mut best: Option<(u64, PathBuf)> = None;
    for entry in std::fs::read_dir(state_dir).ok()?.flatten() {
        let name = entry.file_name();
        let name = name.to_str()?;
        let Some(revision) = revision_file_name(name) else {
            continue;
        };
        if best.as_ref().is_none_or(|(best, _)| revision > *best) {
            best = Some((revision, entry.path()));
        }
    }
    let (_, path) = best?;
    let text = std::fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    (value.get("schema").and_then(Value::as_str) == Some(STATE_SCHEMA)).then_some(value)
}

/// Every published context, in the context-id order the Python catalog uses.
pub fn contexts(home: &Path, owner_scope: &str) -> Result<Vec<Value>, StateError> {
    let root = contexts_root(home);
    let owners = owner_map(home)?;
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => {
            return Err(StateError::new(
                "image_state_unavailable",
                "Image state is unavailable",
            ))
        }
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str().map(ToString::to_string))
        .filter(|name| {
            name.starts_with("imgctx_")
                && name.len() == 39
                && name[7..]
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
        .collect();
    names.sort();
    let mut out = Vec::new();
    for name in names {
        let scope = owners
            .get(&name)
            .cloned()
            .unwrap_or_else(|| SCRATCH_OWNER.to_string());
        if scope != owner_scope {
            continue;
        }
        if let Some(state) = latest_state(&root.join(&name)) {
            out.push(state);
        }
    }
    Ok(out)
}

pub fn context(home: &Path, context_id: &str) -> Result<Value, StateError> {
    latest_state(&contexts_root(home).join(context_id))
        .ok_or_else(|| StateError::new("image_state_unavailable", "Image state is unavailable"))
}

pub fn utc_second() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

pub fn canonical_bytes(value: &Value) -> Vec<u8> {
    canonical(value).into_bytes()
}

pub fn canonical(value: &Value) -> String {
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

fn revision_name(revision: u64, operation_id: &str) -> String {
    format!("r{revision:020}-{operation_id}.json")
}

fn write_state(context_dir: &Path, state: &Value, operation_id: &str) -> Result<(), StateError> {
    let state_dir = context_dir.join("state");
    std::fs::create_dir_all(&state_dir)
        .map_err(|_| StateError::new("image_state_unavailable", "Image state is unavailable"))?;
    let revision = state
        .get("revision")
        .and_then(Value::as_u64)
        .ok_or_else(|| StateError::new("image_state_unavailable", "Image state is unavailable"))?;
    let path = state_dir.join(revision_name(revision, operation_id));
    let bytes = canonical_bytes(state);
    if path.is_file() {
        let existing = std::fs::read(&path).unwrap_or_default();
        if existing == bytes {
            return Ok(());
        }
        return Err(StateError::new(
            "image_state_unavailable",
            "Image state is unavailable",
        ));
    }
    let temporary = state_dir.join(format!(
        ".image-state-stage-{operation_id}-{}.json",
        std::process::id()
    ));
    std::fs::write(&temporary, &bytes)
        .map_err(|_| StateError::new("image_state_unavailable", "Image state is unavailable"))?;
    match std::fs::hard_link(&temporary, &path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => {
            let _ = std::fs::remove_file(&temporary);
            return Err(StateError::new(
                "image_state_unavailable",
                "Image state is unavailable",
            ));
        }
    }
    let _ = std::fs::remove_file(&temporary);
    Ok(())
}

fn working_state(context_id: &str, work_id: &str, now: &str) -> Value {
    json!({
        "schema": STATE_SCHEMA,
        "context_id": context_id,
        "revision": 1,
        "updated_at": now,
        "receipt_key_fingerprint": hex_digest(b"cineo-rust-image-owner"),
        "receipt_key_enrollment_id": short_digest("imgkey_", b"cineo-rust-image-enrollment"),
        "state": {
            "works": [{
                "work_id": work_id,
                "name": "Untitled",
                "draft": {
                    "intent": "",
                    "intent_sha256": hex_digest(b""),
                    "notes": "",
                    "references": [],
                    "alternatives": [],
                    "based_on_revision_id": None::<String>,
                    "draft_generation": 0
                },
                "saved_revisions": []
            }],
            "materials": [],
            "receipts": [],
            "receipt_floor_at": now
        }
    })
}

/// Open, or find, the one working context a scope uses before naming anything.
pub fn ensure_working_context(
    home: &Path,
    owner_scope: &str,
    operation_id: &str,
) -> Result<Value, StateError> {
    let mut contexts = contexts(home, owner_scope)?;
    if let Some(state) = contexts.first_mut() {
        let works = state
            .pointer("/state/works")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if let Some(work) = works.first() {
            return Ok(json!({
                "context_id": state.get("context_id").cloned().unwrap_or(Value::Null),
                "work_id": work.get("work_id").cloned().unwrap_or(Value::Null),
                "draft_generation": work.pointer("/draft/draft_generation").cloned().unwrap_or(Value::from(0))
            }));
        }
    }
    let context_id = short_digest(
        "imgctx_",
        format!("working-context:{owner_scope}").as_bytes(),
    );
    let work_id = short_digest("imgwork_", format!("working-work:{owner_scope}").as_bytes());
    let now = utc_second();
    let state = working_state(&context_id, &work_id, &now);
    let context_dir = contexts_root(home).join(&context_id);
    let op = if operation_id.starts_with("imgop_") && operation_id.len() == 38 {
        operation_id
    } else {
        "imgop_00000000000000000000000000000000"
    };
    write_state(&context_dir, &state, op)?;
    // A newly created context is claimed by its owner before it can be found.
    claim_owner(home, &context_id, owner_scope)?;
    Ok(json!({
        "context_id": context_id,
        "work_id": work_id,
        "draft_generation": 0
    }))
}

pub fn claim_owner(home: &Path, context_id: &str, owner_scope: &str) -> Result<(), StateError> {
    let path = owner_index_path(home);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|_| {
            StateError::new("image_state_unavailable", "Image state is unavailable")
        })?;
    }
    let connection = rusqlite::Connection::open(&path)
        .map_err(|_| StateError::new("image_state_unavailable", "Image state is unavailable"))?;
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS image_context_owners (
                context_id TEXT PRIMARY KEY,
                owner_scope TEXT NOT NULL
            );",
        )
        .map_err(|_| StateError::new("image_state_unavailable", "Image state is unavailable"))?;
    let existing: Option<String> = connection
        .query_row(
            "SELECT owner_scope FROM image_context_owners WHERE context_id = ?1",
            [context_id],
            |row| row.get(0),
        )
        .ok();
    match existing {
        Some(scope) if scope == owner_scope => Ok(()),
        Some(_) => Err(StateError::new(
            "image_context_not_owned",
            "This image belongs to another project",
        )),
        None => {
            connection
                .execute(
                    "INSERT INTO image_context_owners (context_id, owner_scope) VALUES (?1, ?2)",
                    rusqlite::params![context_id, owner_scope],
                )
                .map_err(|_| {
                    StateError::new("image_state_unavailable", "Image state is unavailable")
                })?;
            Ok(())
        }
    }
}

fn valid_context_id(value: &str) -> bool {
    value.len() == 39
        && value.starts_with("imgctx_")
        && value[7..]
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_work_id(value: &str) -> bool {
    value.len() == 40
        && value.starts_with("imgwork_")
        && value[8..]
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_revision_id(value: &str) -> bool {
    value.len() == 39
        && value.starts_with("imgrev_")
        && value[7..]
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Context and work of one kept revision (an upscale of that revision
/// continues its work, so the claim names the revision's home).
pub fn revision_home(
    home: &Path,
    owner_scope: &str,
    revision_id: &str,
) -> Option<(String, String)> {
    for context in contexts(home, owner_scope).ok()? {
        for work in context
            .pointer("/state/works")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if work
                .get("saved_revisions")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .any(|revision| {
                    revision.get("revision_id").and_then(Value::as_str) == Some(revision_id)
                })
            {
                return Some((
                    context.get("context_id")?.as_str()?.to_string(),
                    work.get("work_id")?.as_str()?.to_string(),
                ));
            }
        }
    }
    None
}

fn owner_token(owner_scope: &str, claim: &Value) -> Result<String, StateError> {
    let mut mac = Hmac::<Sha256>::new_from_slice(owner_scope.as_bytes())
        .map_err(|_| StateError::new("image_state_unavailable", "Image state is unavailable"))?;
    mac.update(canonical(claim).as_bytes());
    Ok(format!(
        "imgown_{}",
        hex::encode(mac.finalize().into_bytes())
    ))
}

/// The current owner claim of a context/work (`studio.image-owner-claim/1`).
///
/// The ids and the basis come from the append-only state the producer already
/// writes; the basis content hash and `expected_revision` are the current
/// ones, so a snapshot built from this claim attaches to exactly this state.
pub fn load_current_owner(
    home: &Path,
    owner_scope: &str,
    context_id: &str,
    work_id: &str,
    basis_kind: &str,
    revision_id: Option<&str>,
) -> Result<Value, StateError> {
    if !valid_context_id(context_id) {
        return Err(StateError::new(
            "image_state_unavailable",
            "Image state is unavailable",
        ));
    }
    if !valid_work_id(work_id) {
        return Err(StateError::new(
            "image_state_unavailable",
            "Image state is unavailable",
        ));
    }
    if revision_id.is_some_and(|id| !valid_revision_id(id)) {
        return Err(StateError::new(
            "image_state_unavailable",
            "Image state is unavailable",
        ));
    }
    if !matches!(basis_kind, "draft" | "saved_revision") {
        return Err(StateError::new(
            "image_state_unavailable",
            "Image state is unavailable",
        ));
    }
    if (basis_kind == "saved_revision") != revision_id.is_some() {
        return Err(StateError::new(
            "image_state_unavailable",
            "Image state is unavailable",
        ));
    }
    let state = context(home, context_id)?;
    let works = state
        .pointer("/state/works")
        .and_then(Value::as_array)
        .ok_or_else(|| StateError::new("image_state_unavailable", "Image state is unavailable"))?;
    let matching: Vec<&Value> = works
        .iter()
        .filter(|work| work.get("work_id").and_then(Value::as_str) == Some(work_id))
        .collect();
    if matching.len() != 1 {
        return Err(StateError::new(
            "image_state_unavailable",
            "Image state is unavailable",
        ));
    }
    let work = matching[0];
    let (content, draft_generation) = if basis_kind == "saved_revision" {
        let revision_id = revision_id.unwrap_or_default();
        let revisions = work
            .get("saved_revisions")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                StateError::new("image_state_unavailable", "Image state is unavailable")
            })?;
        let matching: Vec<&Value> = revisions
            .iter()
            .filter(|revision| {
                revision.get("revision_id").and_then(Value::as_str) == Some(revision_id)
            })
            .collect();
        if matching.len() != 1
            || matching[0].get("work_id").and_then(Value::as_str) != Some(work_id)
        {
            return Err(StateError::new(
                "image_state_unavailable",
                "Image state is unavailable",
            ));
        }
        let content = matching[0]
            .get("content")
            .filter(|content| content.is_object())
            .ok_or_else(|| {
                StateError::new("image_state_unavailable", "Image state is unavailable")
            })?;
        (content, None)
    } else {
        let content = work
            .get("draft")
            .filter(|draft| draft.is_object())
            .ok_or_else(|| {
                StateError::new("image_state_unavailable", "Image state is unavailable")
            })?;
        let generation = content
            .get("draft_generation")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                StateError::new("image_state_unavailable", "Image state is unavailable")
            })?;
        (content, Some(generation))
    };
    let expected_revision = state
        .get("revision")
        .and_then(Value::as_u64)
        .filter(|revision| *revision > 0)
        .ok_or_else(|| StateError::new("image_state_unavailable", "Image state is unavailable"))?;
    let mut claim = json!({
        "schema": "studio.image-owner-claim/1",
        "context_id": context_id,
        "work_id": work_id,
        "basis_kind": basis_kind,
        "revision_id": revision_id,
        "draft_generation": draft_generation,
        "basis_content_sha256": hex_digest(canonical(content).as_bytes()),
        "expected_revision": expected_revision
    });
    claim["owner_token"] = Value::String(owner_token(owner_scope, &claim)?);
    Ok(claim)
}

fn validate_name(name: &str) -> Result<String, StateError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 160 {
        return Err(StateError::new(
            "work-name-invalid",
            "The work name is invalid",
        ));
    }
    Ok(name.to_string())
}

fn derived_revision(job_id: &str, label: &str) -> String {
    short_digest("imgrev_", format!("{label}:{job_id}").as_bytes())
}

fn derived_work(job_id: &str, label: &str) -> String {
    short_digest("imgwork_", format!("{label}:{job_id}").as_bytes())
}

fn derived_operation(job_id: &str, label: &str) -> String {
    short_digest("imgop_", format!("{label}:{job_id}").as_bytes())
}

/// Keep one finished run's picture as the next saved revision of its basis.
pub fn keep_generated(
    home: &Path,
    owner_scope: &str,
    context_id: &str,
    basis: &Value,
    name: &str,
    artifact: &Value,
    intent: &str,
) -> Result<Value, StateError> {
    let name = validate_name(name)?;
    let job_id = artifact
        .get("producer_job_id")
        .and_then(Value::as_str)
        .ok_or_else(|| StateError::new("artifact-invalid", "The picture is invalid"))?;
    let revision_id = derived_revision(job_id, "kept-revision");
    let publication = derived_operation(job_id, "kept-publication");
    require_owned(home, context_id, owner_scope)?;
    let mut state = match context(home, context_id) {
        Ok(state) => state,
        Err(_) => {
            let work_id = basis.get("work_id").and_then(Value::as_str).unwrap_or("");
            let now = utc_second();
            let state = working_state(context_id, work_id, &now);
            write_state(&contexts_root(home).join(context_id), &state, &publication)?;
            state
        }
    };
    let works = state
        .pointer_mut("/state/works")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| StateError::new("image_state_unavailable", "Image state is unavailable"))?;
    for work in works.iter() {
        if let Some(revisions) = work.get("saved_revisions").and_then(Value::as_array) {
            if revisions.iter().any(|revision| {
                revision.get("revision_id").and_then(Value::as_str) == Some(&revision_id)
            }) {
                return Ok(json!({
                    "context_id": context_id,
                    "work_id": work.get("work_id").cloned().unwrap_or(Value::Null),
                    "revision_id": revision_id,
                    "name": work.get("name").cloned().unwrap_or(Value::String(name)),
                    "replayed": true
                }));
            }
        }
    }
    let basis_kind = basis
        .get("basis_kind")
        .and_then(Value::as_str)
        .unwrap_or("draft");
    let source_work_id = basis.get("work_id").and_then(Value::as_str).unwrap_or("");
    let (work_index, parent) = if basis_kind == "saved_revision" {
        let parent = basis
            .get("revision_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let index = works
            .iter()
            .position(|work| {
                work.get("work_id").and_then(Value::as_str) == Some(source_work_id)
                    && work
                        .get("saved_revisions")
                        .and_then(Value::as_array)
                        .is_some_and(|revisions| {
                            revisions.iter().any(|revision| {
                                revision.get("revision_id").and_then(Value::as_str)
                                    == Some(parent.as_str())
                            })
                        })
            })
            .ok_or_else(|| StateError::new("work-missing", "The work is missing"))?;
        (index, Some(parent))
    } else {
        let exists = works
            .iter()
            .any(|work| work.get("work_id").and_then(Value::as_str) == Some(source_work_id));
        if !exists {
            return Err(StateError::new("work-missing", "The work is missing"));
        }
        let work_id = derived_work(job_id, "kept-work");
        let index = works.len();
        works.push(json!({
            "work_id": work_id,
            "name": name,
            "draft": Value::Null,
            "saved_revisions": []
        }));
        (index, None)
    };
    let intent_sha = hex_digest(intent.as_bytes());
    let artifact_material = artifact
        .get("material_id")
        .and_then(Value::as_str)
        .ok_or_else(|| StateError::new("artifact-invalid", "The picture is invalid"))?;
    let content = json!({
        "intent": intent,
        "intent_sha256": intent_sha,
        "notes": "",
        "references": [],
        "alternatives": [artifact.clone()]
    });
    let saved_at = utc_second();
    let work = &mut works[work_index];
    if basis_kind == "saved_revision" {
        work["name"] = Value::String(name.clone());
    }
    let work_id = work
        .get("work_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    work["saved_revisions"]
        .as_array_mut()
        .ok_or_else(|| StateError::new("image_state_unavailable", "Image state is unavailable"))?
        .push(json!({
            "revision_id": revision_id,
            "work_id": work_id,
            "parent_revision_id": parent,
            "saved_at": saved_at,
            "content": content,
            "selected_artifact": artifact_material,
            "material_ids": [artifact_material]
        }));
    let previous_draft_generation = work
        .pointer("/draft/draft_generation")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let draft_generation =
        previous_draft_generation + u64::from(work.get("draft").is_some_and(Value::is_object));
    work["draft"] = json!({
        "intent": intent,
        "intent_sha256": hex_digest(intent.as_bytes()),
        "notes": "",
        "references": [],
        "alternatives": [],
        "based_on_revision_id": revision_id,
        "draft_generation": draft_generation
    });
    let material = json!({
        "material_id": artifact_material,
        "sha256": artifact.get("artifact_sha256").cloned().unwrap_or(Value::Null),
        "media_type": "image",
        "label": "generated.png",
        "availability": "available"
    });
    let materials = state
        .pointer_mut("/state/materials")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| StateError::new("image_state_unavailable", "Image state is unavailable"))?;
    if !materials
        .iter()
        .any(|item| item.get("material_id").and_then(Value::as_str) == Some(artifact_material))
    {
        materials.push(material);
    }
    let current_revision = state.get("revision").and_then(Value::as_u64).unwrap_or(1);
    state["revision"] = Value::from(current_revision + 1);
    state["updated_at"] = Value::String(utc_second());
    write_state(&contexts_root(home).join(context_id), &state, &publication)?;
    Ok(json!({
        "context_id": context_id,
        "work_id": work_id,
        "revision_id": revision_id,
        "name": name,
        "replayed": false
    }))
}

/// A working context created before any state existed (imported pictures of
/// this Rust build carry no Python context yet).
pub fn ensure_imported_context(
    home: &Path,
    owner_scope: &str,
    context_id: &str,
    work_id: &str,
) -> Result<(), StateError> {
    let path = contexts_root(home).join(context_id);
    if latest_state(&path).is_some() {
        return Ok(());
    }
    let state = working_state(context_id, work_id, &utc_second());
    write_state(&path, &state, "imgop_00000000000000000000000000000000")?;
    claim_owner(home, context_id, owner_scope)
}

pub fn revision_summary(revision: &Value, job: Option<&Value>) -> Value {
    let mut summary = Map::new();
    summary.insert(
        "revision_id".to_string(),
        revision.get("revision_id").cloned().unwrap_or(Value::Null),
    );
    summary.insert(
        "parent_revision_id".to_string(),
        revision
            .get("parent_revision_id")
            .cloned()
            .unwrap_or(Value::Null),
    );
    summary.insert(
        "saved_at".to_string(),
        revision.get("saved_at").cloned().unwrap_or(Value::Null),
    );
    let selected = revision.get("selected_artifact").and_then(Value::as_str);
    let generated = revision
        .pointer("/content/alternatives")
        .and_then(Value::as_array)
        .and_then(|alternatives| {
            alternatives.iter().find(|item| {
                item.get("origin").and_then(Value::as_str) == Some("generated")
                    && item.get("material_id").and_then(Value::as_str) == selected
            })
        });
    let Some(artifact) = generated else {
        return Value::Object(summary);
    };
    let Some(job) = job else {
        return Value::Object(summary);
    };
    summary.insert(
        "image_producer_job_id".to_string(),
        artifact
            .get("producer_job_id")
            .cloned()
            .unwrap_or(Value::Null),
    );
    summary.insert(
        "width".to_string(),
        artifact.get("width").cloned().unwrap_or(Value::Null),
    );
    summary.insert(
        "height".to_string(),
        artifact.get("height").cloned().unwrap_or(Value::Null),
    );
    summary.insert(
        "prompt".to_string(),
        revision
            .pointer("/content/intent")
            .cloned()
            .unwrap_or_else(|| Value::String(String::new())),
    );
    summary.insert("render_spec".to_string(), job_render_spec(job));
    let snapshot = job.get("request_snapshot").cloned().unwrap_or(Value::Null);
    let operation = snapshot.get("operation").and_then(Value::as_str);
    if matches!(operation, Some("workflow_create" | "workflow_edit")) {
        summary.insert(
            "sent_prompt".to_string(),
            job.get("sent_prompt").cloned().unwrap_or(Value::Null),
        );
    }
    if let Some(seed) = snapshot
        .pointer("/artist_input/seed")
        .filter(|value| value.as_u64().is_some())
    {
        summary.insert("seed".to_string(), seed.clone());
    }
    Value::Object(summary)
}

/// The render spec the Image pane may show for a ledger job.
pub fn job_render_spec(job: &Value) -> Value {
    let snapshot = job.get("request_snapshot").cloned().unwrap_or(Value::Null);
    let operation = snapshot
        .get("operation")
        .and_then(Value::as_str)
        .unwrap_or("");
    if matches!(operation, "workflow_create" | "workflow_edit") {
        return json!({
            "schema": "studio.image-workflow-settings/1",
            "target_id": snapshot.get("target_id").cloned().unwrap_or(Value::Null),
            "controls": snapshot.pointer("/effective_input/workflow/controls").cloned().unwrap_or(Value::Null),
            "width": snapshot.pointer("/artist_input/width").cloned().unwrap_or(Value::Null),
            "height": snapshot.pointer("/artist_input/height").cloned().unwrap_or(Value::Null)
        });
    }
    if matches!(operation, "edit" | "compose" | "upscale" | "import") {
        return Value::Null;
    }
    if let Some(spec) = snapshot.pointer("/effective_input/render_spec") {
        if spec.is_object() {
            return spec.clone();
        }
    }
    if let (Some(seed), Some(width), Some(height)) = (
        snapshot
            .pointer("/artist_input/seed")
            .and_then(Value::as_u64),
        snapshot
            .pointer("/artist_input/width")
            .and_then(Value::as_u64),
        snapshot
            .pointer("/artist_input/height")
            .and_then(Value::as_u64),
    ) {
        return crate::image_workflows::default_render_spec(seed, width, height);
    }
    Value::Null
}
