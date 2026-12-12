//! Native source resolution for timeline reads: ``source.ref`` -> media facts.
//!
//! The Python reference (core/dashboard/timeline/resolver.py) turns the ids a
//! cut names into the facts the timeline and the export lane need: frame
//! count, rational rate, size, audio and the backend-private file path. A
//! clip names its media by id, never by path. This module reads through the
//! same lookups -- the generation ledger, the image index, the project's
//! footage index and the Music analysis cache -- and answers the same facts:
//! online with a private path, or offline with its reason. An offline clip is
//! reported, never dropped.
//!
//! The public projection of a fact drops ``path``; online moving sources
//! (take, footage video or music) gain the desktop shell's ``stream_url``.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::{music_cache, timeline_refs, AppState};

// The desktop shell's hermes-media://stream/ door (apps/desktop/electron/
// media-protocol.ts) serves only these suffixes, with Range support; anything
// else would answer 415.
const STREAMABLE_SUFFIXES: [&str; 11] = [
    ".avi", ".flac", ".m4a", ".mkv", ".mov", ".mp3", ".mp4", ".ogg", ".opus", ".wav", ".webm",
];
const PROJECT_TAKE_RECIPE_MAX: u64 = 1 << 20;
const RECIPE_SCAN_MAX: usize = 500;
const FOOTAGE_NAME_MAX: usize = 200;

// --- ref shapes -----------------------------------------------------------------

fn lower_hex(text: &str, length: usize) -> bool {
    text.len() == length
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The ledger's one take-id definition (generation/take_ids.py): ``studio:``
/// plus a UUID in either spelling the ledger mints -- the 32-hex form or the
/// dashed form -- lowercase and nothing else.
fn is_take_ref(reference: &str) -> bool {
    let Some(body) = reference.strip_prefix("studio:") else {
        return false;
    };
    if lower_hex(body, 32) {
        return true;
    }
    let bytes = body.as_bytes();
    bytes.len() == 36
        && bytes[8] == b'-'
        && bytes[13] == b'-'
        && bytes[18] == b'-'
        && bytes[23] == b'-'
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte) || *byte == b'-')
}

fn is_picture_ref(reference: &str) -> bool {
    reference
        .strip_prefix("imgjob_")
        .is_some_and(|body| lower_hex(body, 32))
}

fn is_file_ref(reference: &str) -> bool {
    reference
        .strip_prefix("file:")
        .is_some_and(|body| lower_hex(body, 64))
}

fn offline(reference: &str, kind: Option<&str>, reason: &str) -> Value {
    json!({
        "ref": reference,
        "kind": kind,
        "status": "offline",
        "reason": reason,
        "media_info": null,
        "source_rate": null,
        "path": null,
    })
}

// --- takes ------------------------------------------------------------------------

struct TakeRecord {
    project_id: Option<String>,
    request_project: Option<String>,
    state: String,
    published_path: Option<String>,
}

fn ready_take(project_id: &str, path: PathBuf) -> TakeRecord {
    TakeRecord {
        project_id: Some(project_id.to_string()),
        request_project: Some(project_id.to_string()),
        state: "ready".to_string(),
        published_path: Some(path.to_string_lossy().into_owned()),
    }
}

/// One Shoot take by id with its finished file (the media feed's
/// ``_shoot_take``): the generation ledger first, then the project's own saved
/// takes. Nothing found answers ``None``: the take reads like an unknown one.
fn shoot_take(
    app: &AppState,
    project_id: &str,
    directory: &Path,
    reference: &str,
) -> Option<TakeRecord> {
    if let Some(row) = cineo_generation::read_job(&app.layout.home, reference) {
        return Some(TakeRecord {
            project_id: row.project_id,
            request_project: row
                .request_json
                .get("project_id")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            state: row.state,
            published_path: row.published_path,
        });
    }
    project_take(project_id, directory, reference)
}

/// The project's own takes (p8-cut/b, CUT-104/VID-106): the Video state's
/// ready row whose saved file carries a recipe naming the id, or a stamped
/// recipe in the project's folders naming the id and the file's sha256.
fn project_take(project_id: &str, directory: &Path, reference: &str) -> Option<TakeRecord> {
    let directory = std::fs::canonicalize(directory).ok()?;
    let approved = cineo_store::project::approved_roots(&directory, project_id).ok()?;
    let mut roots: Vec<PathBuf> = vec![directory.clone()];
    for root in approved {
        let Ok(root) = std::fs::canonicalize(&root) else {
            continue;
        };
        if root.is_dir() {
            roots.push(root);
        }
    }
    let text = std::fs::read_to_string(directory.join("state/shoot.json")).ok()?;
    let envelope: Value = serde_json::from_str(&text).ok()?;
    let state = envelope.get("state").filter(|value| value.is_object())?;
    let row = state
        .get("jobs")
        .and_then(Value::as_array)
        .and_then(|jobs| {
            jobs.iter()
                .find(|job| job.get("id").and_then(Value::as_str) == Some(reference))
        });
    let Some(row) = row else {
        return recipe_take(project_id, &roots, reference);
    };
    let saved = row.get("savedPath").and_then(Value::as_str)?;
    let path = std::fs::canonicalize(saved).ok()?;
    if row.get("status").and_then(Value::as_str) != Some("ready")
        || !Path::new(saved).is_absolute()
        || !path.is_file()
        || !roots.iter().any(|root| path.starts_with(root))
    {
        return None;
    }
    let recipe = path.with_file_name(format!(
        "{}.flux3.json",
        path.file_stem()?.to_string_lossy()
    ));
    let recipe_metadata = std::fs::metadata(&recipe).ok()?;
    if !recipe_metadata.is_file() || recipe_metadata.len() > PROJECT_TAKE_RECIPE_MAX {
        return None;
    }
    let named: Value = serde_json::from_str(&std::fs::read_to_string(&recipe).ok()?).ok()?;
    if named.get("job_id").and_then(Value::as_str) != Some(reference) || sidecar_ok(&path)? {
        return None;
    }
    Some(ready_take(project_id, path))
}

/// A recipe in ``output/`` or an approved folder (depth 1, at most 500 names,
/// size cap) naming the take id and the published file's sha256.
fn recipe_take(project_id: &str, roots: &[PathBuf], reference: &str) -> Option<TakeRecord> {
    let mut scan: Vec<PathBuf> = Vec::new();
    let output = roots[0].join("output");
    if output.is_dir()
        && std::fs::canonicalize(&output)
            .is_ok_and(|resolved| resolved.starts_with(&roots[0]))
    {
        scan.push(output);
    }
    scan.extend(roots.iter().skip(1).cloned());
    let mut names: Vec<(PathBuf, String)> = Vec::new();
    for root in &scan {
        let entries = std::fs::read_dir(root).ok()?;
        let mut local: Vec<String> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".flux3.json"))
            .collect();
        local.sort();
        names.extend(local.into_iter().map(|name| (root.clone(), name)));
    }
    for (root, name) in names.into_iter().take(RECIPE_SCAN_MAX) {
        let stem = name.trim_end_matches(".flux3.json");
        let Ok(recipe) = std::fs::canonicalize(root.join(&name)) else {
            continue;
        };
        let Ok(path) = std::fs::canonicalize(root.join(format!("{stem}.mp4"))) else {
            continue;
        };
        if recipe.parent() != Some(root.as_path()) || path.parent() != Some(root.as_path()) {
            continue;
        }
        let Ok(recipe_metadata) = std::fs::metadata(&recipe) else {
            continue;
        };
        if !recipe_metadata.is_file() || recipe_metadata.len() > PROJECT_TAKE_RECIPE_MAX {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&recipe) else {
            continue;
        };
        let Ok(named) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        if named.get("job_id").and_then(Value::as_str) != Some(reference) {
            continue;
        }
        let mut shas: BTreeSet<String> = BTreeSet::new();
        collect_published_shas(&named, &mut shas);
        if shas.len() != 1 {
            continue;
        }
        let Some(sha) = cineo_generation::mctx::sha256_file(&path) else {
            continue;
        };
        if !shas.contains(&sha) {
            continue;
        }
        if sidecar_ok(&path) == Some(true) {
            return Some(ready_take(project_id, path));
        }
    }
    None
}

/// Every ``published_file_sha256`` the recipe document names, at any depth.
fn collect_published_shas(value: &Value, found: &mut BTreeSet<String>) {
    match value {
        Value::Object(map) => {
            if let Some(sha) = map.get("published_file_sha256").and_then(Value::as_str) {
                found.insert(sha.to_string());
            }
            for child in map.values() {
                collect_published_shas(child, found);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_published_shas(item, found);
            }
        }
        _ => {}
    }
}

/// The mctx sidecar pairs with its mp4 (``self_id`` == the file's sha256); no
/// sidecar is fine. ``None``: the sidecar or the hash is unreadable.
fn sidecar_ok(path: &Path) -> Option<bool> {
    let sidecar = cineo_generation::mctx::sidecar_path(path);
    if !sidecar.exists() {
        return Some(true);
    }
    let header = cineo_generation::mctx::read_header(&sidecar).ok()?;
    let self_id = header.get("self_id").and_then(Value::as_str)?;
    Some(self_id == cineo_generation::mctx::sha256_file(path)?)
}

fn resolve_take(app: &AppState, project_id: &str, directory: &Path, reference: &str) -> Value {
    let Some(record) = shoot_take(app, project_id, directory, reference) else {
        return offline(reference, Some("take"), "not_found");
    };
    let owner = record.project_id.or(record.request_project);
    if owner.as_deref() != Some(project_id) {
        // Another project's take reads like an unknown one.
        return offline(reference, Some("take"), "not_found");
    }
    if record.state != "ready" {
        return offline(reference, Some("take"), "not_ready");
    }
    let Some(published) = record.published_path.filter(|path| !path.is_empty()) else {
        return offline(reference, Some("take"), "not_ready");
    };
    let path = PathBuf::from(&published);
    if !path.is_file() {
        return offline(reference, Some("take"), "file_missing");
    }
    match cineo_media::probe::probe_video_facts(&path) {
        Err(_) => offline(reference, Some("take"), "unreadable"),
        Ok(facts) => json!({
            "ref": reference,
            "kind": "take",
            "status": "online",
            "reason": null,
            "path": published,
            "source_rate": facts.get("rate"),
            "media_info": {
                "frames": facts.get("frames"),
                "width": zero_to_null(facts.get("width")),
                "height": zero_to_null(facts.get("height")),
                "has_audio": facts.get("has_audio").and_then(Value::as_bool).unwrap_or(false),
            },
        }),
    }
}

fn zero_to_null(value: Option<&Value>) -> Value {
    match value.and_then(Value::as_i64) {
        None | Some(0) => Value::Null,
        Some(number) => json!(number),
    }
}

// --- pictures -----------------------------------------------------------------------

fn resolve_picture(app: &AppState, project_id: &str, reference: &str) -> Value {
    let Some(picture) = cineo_media::picture(&app.layout.home, reference) else {
        return offline(reference, Some("picture"), "not_found");
    };
    if picture.owner_scope != format!("film_owner:{project_id}") {
        return offline(reference, Some("picture"), "not_found");
    }
    if !picture.path.is_file() {
        return offline(reference, Some("picture"), "file_missing");
    }
    json!({
        "ref": reference,
        "kind": "picture",
        "status": "online",
        "reason": null,
        "path": picture.path.to_string_lossy(),
        "source_rate": null,
        "media_info": {
            "frames": null,
            "width": picture.width,
            "height": picture.height,
            "has_audio": false,
        },
    })
}

// --- the artist's footage and the Music cache ----------------------------------------

/// The pinned song's playback file: the Music analysis cache's WAV proxy,
/// named by the recording's sha256 (routes/music/cache_1.py). The engine
/// itself is not loaded.
fn music_file(app: &AppState, digest: &str) -> Option<PathBuf> {
    let (_, wav) = music_cache::cache_paths(&app.layout.home, digest)?;
    let metadata = std::fs::metadata(&wav).ok()?;
    if !metadata.is_file() || metadata.len() < 44 {
        return None;
    }
    Some(wav)
}

/// A song Music analysed (placed with place_music, lane w11-cut M-99) resolves
/// to the analysis cache's playback WAV of that very recording, named "Song".
fn song_fallback(app: &AppState, reference: &str) -> Option<(PathBuf, Value)> {
    let sha = reference.strip_prefix("file:")?;
    let wav = music_file(app, sha)?;
    let ffprobe = cineo_media::probe::locate("ffprobe");
    let mut facts = cineo_media::footage::probe_audio(&wav, &ffprobe).ok()?;
    facts
        .as_object_mut()
        .expect("probe answers an object")
        .insert("name".to_string(), json!("Song"));
    Some((wav, facts))
}

fn resolve_footage(app: &AppState, project_id: &str, directory: &Path, reference: &str) -> Value {
    let roots = match cineo_store::project::approved_roots(directory, project_id) {
        Ok(roots) => roots,
        Err(_) => return offline(reference, Some("media"), "ledger_unavailable"),
    };
    let index = match crate::timeline_export::footage_index_path(app, project_id) {
        Ok(index) => index,
        Err(_) => return offline(reference, Some("media"), "ledger_unavailable"),
    };
    let located = match cineo_media::footage::locate(reference, &roots, &index, project_id) {
        Ok(located) => located,
        Err(error) => {
            let Some(fact) = song_fallback(app, reference) else {
                let reason = match error.code.as_str() {
                    "not_found" | "outside_roots" | "file_missing" | "changed" | "ledger_unavailable" => {
                        error.code.as_str()
                    }
                    _ => "not_found",
                };
                return offline(reference, Some("media"), reason);
            };
            fact
        }
    };
    let (path, facts) = located;
    footage_online(reference, &path, &facts)
}

fn integer_only(value: Option<&Value>) -> Value {
    match value {
        Some(value) if value.is_i64() => value.clone(),
        _ => Value::Null,
    }
}

fn footage_online(reference: &str, path: &Path, facts: &Value) -> Value {
    let name = facts
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .or_else(|| path.file_name().and_then(|name| name.to_str()))
        .unwrap_or("")
        .chars()
        .take(FOOTAGE_NAME_MAX)
        .collect::<String>();
    let codec = facts.get("codec").and_then(Value::as_str).unwrap_or("");
    if facts.get("kind").and_then(Value::as_str) == Some("audio") {
        // A sound file: no picture facts; the clip's frames follow from
        // samples at the timeline rate.
        return json!({
            "ref": reference,
            "kind": "media",
            "status": "online",
            "reason": null,
            "path": path.to_string_lossy(),
            "source_rate": null,
            "media_info": null,
            "audio": {
                "samples": facts.get("samples"),
                "sample_rate": facts.get("sample_rate"),
                "channels": facts.get("channels"),
                "codec": facts.get("codec"),
                "loudness": facts.get("loudness"),
            },
            "footage": {"name": name, "codec": codec, "vfr": false},
        });
    }
    let frames = facts.get("frames");
    let still = facts.get("kind").and_then(Value::as_str) == Some("still") || frames.is_none();
    json!({
        "ref": reference,
        "kind": "media",
        "status": "online",
        "reason": null,
        "path": path.to_string_lossy(),
        "source_rate": if still {
            Value::Null
        } else {
            facts.get("rate").cloned().unwrap_or(Value::Null)
        },
        "media_info": {
            "frames": if still {
                Value::Null
            } else {
                frames.cloned().unwrap_or(Value::Null)
            },
            "width": integer_only(facts.get("width")),
            "height": integer_only(facts.get("height")),
            "has_audio": facts.get("has_audio").and_then(Value::as_bool).unwrap_or(false) && !still,
        },
        "footage": {
            "name": name,
            "codec": codec,
            "vfr": facts.get("vfr").and_then(Value::as_bool).unwrap_or(false),
        },
    })
}

fn resolve_music(app: &AppState, reference: &str) -> Value {
    if !lower_hex(reference, 64) {
        return offline(reference, Some("music"), "unknown_ref");
    }
    let Some(path) = music_file(app, reference) else {
        return offline(reference, Some("music"), "file_missing");
    };
    json!({
        "ref": reference,
        "kind": "music",
        "status": "online",
        "reason": null,
        "path": path.to_string_lossy(),
        "source_rate": null,
        "media_info": null,
    })
}

fn resolve_ref(app: &AppState, directory: &Path, project_id: &str, reference: &str) -> Value {
    if is_take_ref(reference) {
        resolve_take(app, project_id, directory, reference)
    } else if is_picture_ref(reference) {
        resolve_picture(app, project_id, reference)
    } else if is_file_ref(reference) {
        resolve_footage(app, project_id, directory, reference)
    } else {
        offline(reference, None, "unknown_ref")
    }
}

/// One ref with its private path (the reference's `resolver.resolve_ref`):
/// the enrich step of an apply names sources and needs the file behind them.
pub fn resolve(app: &AppState, directory: &Path, project_id: &str, reference: &str) -> Value {
    resolve_ref(app, directory, project_id, reference)
}

/// The music lane's pinned recordings (``track_sha256``), in first-seen order.
fn music_refs(state: &Value) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let Some(timelines) = state.get("timelines").and_then(Value::as_array) else {
        return found;
    };
    for timeline in timelines {
        let Some(tracks) = timeline.get("tracks").and_then(Value::as_array) else {
            continue;
        };
        for track in tracks {
            if track.get("kind").and_then(Value::as_str) != Some("music") {
                continue;
            }
            let Some(music) = track.get("music").filter(|value| value.is_object()) else {
                continue;
            };
            let Some(sha) = music.get("track_sha256").and_then(Value::as_str) else {
                continue;
            };
            if !found.iter().any(|seen| seen == sha) {
                found.push(sha.to_string());
            }
        }
    }
    found
}

// --- the public projection ------------------------------------------------------------

fn stream_url(fact: &Value) -> Option<String> {
    if fact.get("status").and_then(Value::as_str) != Some("online") {
        return None;
    }
    let kind = fact.get("kind").and_then(Value::as_str)?;
    if !matches!(kind, "take" | "music" | "media") {
        return None;
    }
    let path = fact.get("path").and_then(Value::as_str)?;
    if kind == "media" {
        let frames = fact
            .get("media_info")
            .and_then(|info| info.get("frames"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let audio = fact.get("audio").filter(|value| !value.is_null());
        if frames <= 0 && audio.is_none() {
            return None;
        }
    }
    let path = Path::new(path);
    let suffix = path
        .extension()
        .map(|extension| format!(".{}", extension.to_string_lossy().to_lowercase()))?;
    if !STREAMABLE_SUFFIXES.contains(&suffix.as_str()) {
        return None;
    }
    Some(format!("hermes-media://stream/{}", quote(path)))
}

/// urllib.parse.quote with the shell's safe set: everything but unreserved
/// characters plus ``!~*'()`` is percent-encoded (uppercase hex, UTF-8).  The
/// default ``/`` safe is replaced, not added to, so separators encode too.
fn quote(path: &Path) -> String {
    let mut out = String::with_capacity(path.as_os_str().len());
    for byte in path.to_string_lossy().as_bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'_' | b'.' | b'-' | b'~' | b'!' | b'*' | b'\'' | b'(' | b')'
            )
        {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The projection a route may return: no ``path`` field; online moving
/// sources gain ``stream_url``.
fn public(fact: &Value) -> Value {
    let Value::Object(map) = fact else {
        return fact.clone();
    };
    let mut out = map.clone();
    out.remove("path");
    if let Some(url) = stream_url(fact) {
        out.insert("stream_url".to_string(), Value::String(url));
    }
    Value::Object(out)
}

/// Every source of the timeline state, resolved once in first-seen order: the
/// clip refs, then the music lane's pinned recordings (an already-resolved
/// clip wins, as ``setdefault`` does). The public projection of each fact.
pub fn sources(app: &AppState, directory: &Path, project_id: &str, state: &Value) -> Vec<Value> {
    let mut resolved: Vec<Value> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for entry in timeline_refs::refs_of(state) {
        let Some(reference) = entry.get("ref").and_then(Value::as_str) else {
            continue;
        };
        if seen.iter().any(|reference_seen| reference_seen == reference) {
            continue;
        }
        seen.push(reference.to_string());
        resolved.push(resolve_ref(app, directory, project_id, reference));
    }
    for sha in music_refs(state) {
        if seen.iter().any(|reference_seen| reference_seen == &sha) {
            continue;
        }
        seen.push(sha.clone());
        resolved.push(resolve_music(app, &sha));
    }
    resolved.iter().map(public).collect()
}