//! On-disk edit records, write-once masks and built results.
//!
//! Ported from `core/dashboard/generation/image_edit_service.py` (`EditStore`):
//! `<plugin state>/image-edits/<edit_id>.json`, `masks/<sha256>.png` and
//! `results/<sha256(key)>.json`. Every path is derived from validated ids, so a
//! record or a caller can never name a file outside the folder.

use std::path::{Path, PathBuf};

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::image_edit_contract::{self, EditRequestError};
use crate::image_state;

fn hex_digest(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn root(home: &Path) -> PathBuf {
    image_state::edits_root(home)
}

fn ensure_dir(path: &Path) -> Result<(), EditRequestError> {
    std::fs::create_dir_all(path).map_err(|_| {
        EditRequestError::new(
            "image_state_unavailable",
            "The edit record folder is unavailable",
        )
    })
}

fn write_atomic(path: &Path, data: &[u8]) -> Result<(), EditRequestError> {
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }
    cineo_store::atomic_write(path, data, 0o600).map_err(|_| {
        EditRequestError::new(
            "image_state_unavailable",
            "The edit record could not be saved",
        )
    })
}

pub fn save_mask(home: &Path, data: &[u8]) -> Result<String, EditRequestError> {
    let digest = hex_digest(data);
    let folder = root(home).join("masks");
    ensure_dir(&folder)?;
    let path = folder.join(format!("{digest}.png"));
    if !path.is_file() {
        write_atomic(&path, data)?;
    }
    Ok(digest)
}

pub fn mask(home: &Path, digest: &str) -> Option<Vec<u8>> {
    if !image_edit_contract::valid_mask_sha(digest) {
        return None;
    }
    let path = root(home).join("masks").join(format!("{digest}.png"));
    let data = std::fs::read(path).ok()?;
    (hex_digest(&data) == digest).then_some(data)
}

pub fn put(home: &Path, record: &Value) -> Result<(), EditRequestError> {
    let Some(edit_id) = record.get("edit_id").and_then(Value::as_str) else {
        return Err(EditRequestError::new(
            "invalid_edit_request",
            "The edit record is invalid",
        ));
    };
    if !image_edit_contract::valid_edit_id(edit_id) {
        return Err(EditRequestError::new(
            "invalid_edit_request",
            "The edit record is invalid",
        ));
    }
    let folder = root(home);
    ensure_dir(&folder)?;
    let body = serde_json::to_vec(record).map_err(|_| {
        EditRequestError::new(
            "image_state_unavailable",
            "The edit record could not be saved",
        )
    })?;
    write_atomic(&folder.join(format!("{edit_id}.json")), &body)
}

pub fn get(home: &Path, edit_id: &str) -> Option<Value> {
    if !image_edit_contract::valid_edit_id(edit_id) {
        return None;
    }
    let path = root(home).join(format!("{edit_id}.json"));
    let text = std::fs::read_to_string(path).ok()?;
    let record: Value = serde_json::from_str(&text).ok()?;
    (record.get("edit_id").and_then(Value::as_str) == Some(edit_id)).then_some(record)
}

fn result_path(home: &Path, key: &str) -> Result<PathBuf, EditRequestError> {
    let folder = root(home).join("results");
    ensure_dir(&folder)?;
    Ok(folder.join(format!("{}.json", hex_digest(key.as_bytes()))))
}

pub fn put_result(home: &Path, key: &str, body: &Value) -> Result<(), EditRequestError> {
    let path = result_path(home, key)?;
    let body =
        serde_json::to_vec(&serde_json::json!({"key": key, "body": body})).map_err(|_| {
            EditRequestError::new(
                "image_state_unavailable",
                "The edit result could not be saved",
            )
        })?;
    write_atomic(&path, &body)
}

pub fn result(home: &Path, key: &str) -> Option<Value> {
    let path = result_path(home, key).ok()?;
    let text = std::fs::read_to_string(path).ok()?;
    let kept: Value = serde_json::from_str(&text).ok()?;
    if kept.get("key").and_then(Value::as_str) != Some(key) {
        return None;
    }
    kept.get("body").cloned()
}
