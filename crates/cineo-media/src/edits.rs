use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{json, Value};

use crate::MediaError;

const SCHEMA: &str = "studio.image-edits/1";
const HISTORY_SCHEMA: &str = "studio.image-history/1";
const PICTURE_MAX_BYTES: u64 = 512 * 1024;
const PICTURES_MAX: usize = 5000;
const SCOPE_MAX_BYTES: u64 = 256 * 1024 * 1024;
const READ_MAX: usize = 16;

fn lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn valid_sha(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn scratch_folder(home: &Path, create: bool) -> Result<PathBuf, MediaError> {
    let root = home.join("plugin-data").join("film-suite");
    let legacy = home.join("plugin-data").join("flux3-console");
    let base = if legacy.join("image-edit-catalog").is_dir() {
        legacy
    } else {
        root
    };
    let folder = base.join("image-edit-catalog").join("no-project");
    if create {
        std::fs::create_dir_all(&folder).map_err(|_| {
            MediaError::new(
                "image_edits_unavailable",
                "The edits folder could not be created.",
            )
        })?;
    }
    Ok(folder)
}

fn folder_for(
    home: &Path,
    owner_scope: &str,
    project_dir: Option<&Path>,
    create: bool,
) -> Result<Option<PathBuf>, MediaError> {
    let Some(project_id) = owner_scope.strip_prefix("film_owner:") else {
        return Err(MediaError::new(
            "image_edits_unavailable",
            "The edits scope is invalid.",
        ));
    };
    if project_id == "scratch" {
        return scratch_folder(home, create).map(Some);
    }
    let Some(directory) = project_dir else {
        return Err(MediaError::new("project_not_found", "Project not found"));
    };
    let _ = project_id;
    let folder = directory.join("state").join("image-edits");
    if create {
        std::fs::create_dir_all(&folder).map_err(|_| {
            MediaError::new(
                "image_edits_unavailable",
                "The edits folder could not be created.",
            )
        })?;
    }
    if folder.exists() {
        Ok(Some(folder))
    } else {
        Ok(None)
    }
}

fn depth_ok(value: &Value, depth: usize) -> bool {
    if depth > 32 {
        return false;
    }
    match value {
        Value::Object(object) => object
            .iter()
            .all(|(key, value)| key.len() <= 4096 && depth_ok(value, depth + 1)),
        Value::Array(rows) => rows.iter().all(|row| depth_ok(row, depth + 1)),
        Value::Number(number) => number.as_f64().is_none_or(|value| value.is_finite()),
        _ => true,
    }
}

fn validate_item(sha256: &str, develop: &Value, history: &Value) -> Result<(), MediaError> {
    if !valid_sha(sha256) {
        return Err(MediaError::new(
            "invalid_image_edits",
            "The picture key must be the sha256 of the Original.",
        ));
    }
    if !develop.is_null() && !develop.is_object() {
        return Err(MediaError::new(
            "invalid_image_edits",
            "Develop values must be an object or null.",
        ));
    }
    if !history.is_null() {
        let Some(object) = history.as_object() else {
            return Err(MediaError::new(
                "invalid_image_edits",
                "The History must be a studio.image-history/1 entry of this picture.",
            ));
        };
        let rows = object.get("rows").and_then(Value::as_array);
        let at = object.get("at").and_then(Value::as_i64);
        let devs = object.get("devs").and_then(Value::as_array);
        let masks = object.get("masks").and_then(Value::as_array);
        if object.get("schema").and_then(Value::as_str) != Some(HISTORY_SCHEMA)
            || object.get("sha").and_then(Value::as_str) != Some(sha256)
            || rows.is_none_or(|rows| rows.is_empty() || rows.len() > 61)
            || at.is_none_or(|at| at < 0 || at as usize >= rows.unwrap_or(&Vec::new()).len())
            || devs.is_none()
            || masks.is_none()
        {
            return Err(MediaError::new(
                "invalid_image_edits",
                "The History rows or position are invalid.",
            ));
        }
    }
    if !depth_ok(develop, 0) || !depth_ok(history, 0) {
        return Err(MediaError::new(
            "invalid_image_edits",
            "The edits are nested too deeply or hold an invalid number.",
        ));
    }
    Ok(())
}

fn parse(raw: &str, scope: &str, sha256: &str) -> Result<Value, MediaError> {
    let value: Value = serde_json::from_str(raw).map_err(|_| {
        MediaError::new(
            "image_edits_damaged",
            "The edits of this picture are damaged.",
        )
    })?;
    let valid = value.as_object().is_some_and(|object| {
        object.len() == 7
            && object.get("schema").and_then(Value::as_str) == Some(SCHEMA)
            && object.get("scope").and_then(Value::as_str) == Some(scope)
            && object.get("sha256").and_then(Value::as_str) == Some(sha256)
            && object
                .get("revision")
                .and_then(Value::as_u64)
                .is_some_and(|revision| revision >= 1)
    });
    if !valid {
        return Err(MediaError::new(
            "image_edits_damaged",
            "The edits of this picture are damaged.",
        ));
    }
    let develop = value.get("develop").cloned().unwrap_or(Value::Null);
    let history = value.get("history").cloned().unwrap_or(Value::Null);
    validate_item(sha256, &develop, &history).map_err(|_| {
        MediaError::new(
            "image_edits_damaged",
            "The edits of this picture are damaged.",
        )
    })?;
    Ok(value)
}

fn read_one(folder: Option<&Path>, scope: &str, sha256: &str) -> Result<Option<Value>, MediaError> {
    let Some(folder) = folder else {
        return Ok(None);
    };
    let path = folder.join(format!("{sha256}.json"));
    let Ok(metadata) = std::fs::metadata(&path) else {
        return Ok(None);
    };
    if !metadata.is_file() {
        return Err(MediaError::new(
            "image_edits_damaged",
            "The edits of this picture are damaged.",
        ));
    }
    if metadata.len() > PICTURE_MAX_BYTES {
        return Err(MediaError::new(
            "image_edits_damaged",
            "The edits of this picture are damaged.",
        ));
    }
    let raw = std::fs::read_to_string(&path)
        .map_err(|_| MediaError::new("image_edits_unavailable", "The edits could not be read."))?;
    parse(&raw, scope, sha256).map(Some)
}

fn index(folder: Option<&Path>) -> Result<(Vec<(String, u64)>, u64), MediaError> {
    let mut pictures = Vec::new();
    let mut total = 0_u64;
    if let Some(folder) = folder {
        let Ok(entries) = std::fs::read_dir(folder) else {
            return Ok((pictures, total));
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let Some(sha) = name.strip_suffix(".json") else {
                continue;
            };
            if !valid_sha(sha) || !entry.path().is_file() {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            pictures.push((sha.to_string(), metadata.len()));
            total += metadata.len();
            if pictures.len() > PICTURES_MAX + 1 {
                break;
            }
        }
    }
    Ok((pictures, total))
}

pub fn read(
    home: &Path,
    owner_scope: &str,
    project_dir: Option<&Path>,
    sha256s: Option<&[String]>,
) -> Result<Value, MediaError> {
    let folder = folder_for(home, owner_scope, project_dir, false)?;
    let (pictures, bytes) = index(folder.as_deref())?;
    let mut result = json!({
        "count": pictures.len(),
        "bytes": bytes,
        "limits": {
            "picture_bytes": PICTURE_MAX_BYTES,
            "pictures": PICTURES_MAX,
            "scope_bytes": SCOPE_MAX_BYTES
        }
    });
    if let Some(shas) = sha256s {
        if shas.len() > READ_MAX || shas.iter().any(|sha| !valid_sha(sha)) {
            return Err(MediaError::new(
                "invalid_image_edits",
                "Each sha256 is 64 lowercase hex characters, once.",
            ));
        }
        let mut values = serde_json::Map::new();
        let mut missing = Vec::new();
        for sha in shas {
            match read_one(folder.as_deref(), owner_scope, sha)? {
                Some(record) => {
                    values.insert(
                        sha.clone(),
                        json!({
                            "revision": record["revision"],
                            "updated_at": record["updated_at"],
                            "develop": record["develop"],
                            "history": record["history"]
                        }),
                    );
                }
                None => missing.push(Value::String(sha.clone())),
            }
        }
        result["pictures"] = Value::Object(values);
        result["missing"] = Value::Array(missing);
    } else {
        let mut list: Vec<Value> = pictures
            .into_iter()
            .map(|(sha, _)| Value::String(sha))
            .collect();
        list.sort_by(|left, right| left.as_str().cmp(&right.as_str()));
        result["index"] = Value::Array(list);
    }
    Ok(result)
}

pub fn write(
    home: &Path,
    owner_scope: &str,
    project_dir: Option<&Path>,
    sha256: &str,
    expected_revision: u64,
    develop: &Value,
    history: &Value,
) -> Result<Value, MediaError> {
    validate_item(sha256, develop, history)?;
    let _guard = lock();
    let folder = folder_for(home, owner_scope, project_dir, true)?.ok_or_else(|| {
        MediaError::new("image_edits_unavailable", "The edits folder is missing.")
    })?;
    let current = read_one(Some(&folder), owner_scope, sha256)?;
    let revision = current
        .as_ref()
        .and_then(|record| record.get("revision"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if revision != expected_revision {
        return Err(MediaError::new(
            "image_edits_conflict",
            &format!("The edits of this picture changed meanwhile. revision={revision}"),
        ));
    }
    let updated_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let document = json!({
        "schema": SCHEMA,
        "scope": owner_scope,
        "sha256": sha256,
        "revision": revision + 1,
        "updated_at": updated_at,
        "develop": develop,
        "history": history
    });
    let payload = serde_json::to_vec(&document).map_err(|_| {
        MediaError::new(
            "invalid_image_edits",
            "The edits hold a value that is not JSON.",
        )
    })?;
    if payload.len() as u64 > PICTURE_MAX_BYTES {
        return Err(MediaError::new(
            "image_edits_too_large",
            "The edits of this picture are larger than 512 KB; nothing was changed.",
        ));
    }
    let (pictures, bytes) = index(Some(&folder))?;
    let old_size = pictures
        .iter()
        .find(|(sha, _)| sha == sha256)
        .map(|(_, size)| *size)
        .unwrap_or(0);
    if current.is_none() && pictures.len() >= PICTURES_MAX {
        return Err(MediaError::new(
            "image_edits_full",
            "This scope keeps edits of 5000 pictures already; nothing was removed.",
        ));
    }
    let next_bytes = bytes - old_size + payload.len() as u64;
    if next_bytes > SCOPE_MAX_BYTES {
        return Err(MediaError::new(
            "image_edits_full",
            "The edits of this scope reached 256 MB; nothing was removed.",
        ));
    }
    let target = folder.join(format!("{sha256}.json"));
    let temporary = folder.join(format!(".{sha256}.{:032x}.tmp", rand::random::<u128>()));
    std::fs::write(&temporary, &payload)
        .map_err(|_| MediaError::new("image_edits_unavailable", "The edits could not be saved."))?;
    if std::fs::rename(&temporary, &target).is_err() {
        let _ = std::fs::remove_file(&temporary);
        return Err(MediaError::new(
            "image_edits_unavailable",
            "The edits could not be saved.",
        ));
    }
    Ok(json!({
        "revision": revision + 1,
        "updated_at": updated_at,
        "bytes": payload.len(),
        "scope_pictures": pictures.len() + usize::from(current.is_none()),
        "scope_bytes": next_bytes
    }))
}
