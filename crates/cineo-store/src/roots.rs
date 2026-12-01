//! Approved-root resolution, ported from `core/dashboard/studio_core/approved_roots.py`
//! and `core/dashboard/routes/shared/paths_1.py`.
//!
//! The server decides which folders a request may use. A request's own roots can
//! only narrow that list; for Hermes a root outside it refuses the request. Every
//! folder is canonicalized (real path plus symlink resolution) before comparison,
//! so `..`, sibling prefixes and symlink escapes never pass.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::{LEGACY_ID, PLUGIN_ID};

const LOOSE_FILE_NAME: &str = "loose-work-folders.json";
const GRANTS_FILE_NAME: &str = "folder-grants.json";
const REMOTE_PATH_MESSAGE: &str = "network (UNC) and device paths are not local paths";

/// Who sent the request. Hermes may narrow but never widen the approved list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    Artist,
    Hermes,
}

#[derive(Debug, thiserror::Error)]
pub enum RootsError {
    #[error("Folder not approved.")]
    FolderNotApproved { folder: Option<String> },
    #[error("Both plugin state trees exist; reconcile them without overwriting")]
    StateConflict,
}

impl RootsError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::FolderNotApproved { .. } => "folder_not_approved",
            Self::StateConflict => "state_conflict",
        }
    }

    pub fn folder(&self) -> Option<&str> {
        match self {
            Self::FolderNotApproved { folder } => folder.as_deref(),
            Self::StateConflict => None,
        }
    }

    fn named(folder: &str) -> Self {
        Self::FolderNotApproved {
            folder: Some(folder.trim())
                .filter(|value| !value.is_empty())
                .map(str::to_string),
        }
    }

    fn refused(path: &str) -> Self {
        Self::FolderNotApproved {
            folder: refused_folder(path),
        }
    }
}

/// The comparable form of one local folder path, or `None` for anything that
/// is not one. Remote/device spellings are refused on their text before any
/// filesystem call; a missing path is resolved through its nearest existing
/// ancestor so offline approved roots stay comparable.
pub fn canonical(root: &str) -> Option<PathBuf> {
    let text = root.trim();
    if text.is_empty() || remote_path_reason(text).is_some() {
        return None;
    }
    let expanded = expand_user(text);
    let absolute = std::path::absolute(expanded).ok()?;
    realpath_lenient(&absolute)
}

/// True when canonical `child` is `parent` or inside it. Component-wise, so
/// `/a/bc` is not inside `/a/b`.
pub fn within(child: &Path, parent: &Path) -> bool {
    child.starts_with(parent)
}

/// The roots a request may use, read from the server now and never cached.
///
/// With a project the server list is the manifest's approved roots plus its
/// existing output and media folders. Without one it is the Loose-work list.
/// A sent list only narrows; Hermes naming a root outside the server list is
/// refused with `folder_not_approved`, the artist's outside roots are dropped.
pub fn resolve_roots(
    home: &Path,
    project: Option<(&str, Option<&str>)>,
    requested: &[String],
    paths: &[String],
    server_list: bool,
    caller: Caller,
) -> Result<Vec<String>, RootsError> {
    let prepared = plugin_state_root(home, "prepared")?.join("prepared");
    let owned = vec![prepared];
    let revoked = grants_revoked(home)?;

    let project_server = project.map(|reference| project_server(home, reference));
    let mut requested: Vec<String> = requested.to_vec();
    if let Some(server) = &project_server {
        if !requested.is_empty() {
            let offline: HashSet<String> =
                server.offline.iter().map(|root| normpath(root)).collect();
            requested.retain(|root| !offline.contains(&normpath(root)));
        }
    }

    let server = match &project_server {
        Some(server) => server.roots.clone(),
        None => loose_server(home)?,
    };
    let server = unique_roots(without_revoked(&server, &revoked));

    let (kept, dropped) = narrow(&requested, &server, &owned);
    if caller == Caller::Hermes {
        if let Some(folder) = dropped.first() {
            return Err(RootsError::named(folder));
        }
    }

    if !revoked.is_empty() {
        let mut held = server.clone();
        held.extend(owned.iter().map(|path| path.to_string_lossy().to_string()));
        if let Some(path) = paths
            .iter()
            .find(|path| !path.trim().is_empty() && in_revoked(path, &revoked, &held))
        {
            return Err(RootsError::refused(path));
        }
    }

    if !server_list {
        if !dropped.is_empty() {
            if let Some(path) = paths
                .iter()
                .find(|path| !path.trim().is_empty() && path_refused(path, &kept, &dropped, &owned))
            {
                return Err(RootsError::refused(path));
            }
        }
        let mut roots = kept;
        if let Some(server) = &project_server {
            roots = with_extras(roots, &server.extras);
        }
        return Ok(unique_roots(roots));
    }

    let mut roots = if kept.is_empty() {
        server.clone()
    } else {
        let mut roots = kept;
        if let Some(server) = &project_server {
            roots = with_extras(roots, &server.extras);
        }
        unique_roots(roots)
    };
    let allowed: Vec<PathBuf> = roots
        .iter()
        .filter_map(|root| canonical(root))
        .chain(owned.iter().filter_map(|path| canonical_os(path)))
        .collect();
    // The page's media request names its project; a file of the same project in
    // another server folder is served from that folder (CUT-177). Hermes' sent
    // folders stay a deliberate narrowing.
    let held: Vec<String> = if project.is_some() && caller == Caller::Artist {
        server
            .iter()
            .filter(|root| !roots.iter().any(|kept| same_root(kept, root)))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    for path in paths {
        if path.trim().is_empty() {
            continue;
        }
        let Some(target) = canonical(path) else {
            continue;
        };
        if allowed.iter().any(|parent| within(&target, parent)) {
            continue;
        }
        let holders: Vec<String> = held
            .iter()
            .filter(|root| {
                canonical(root)
                    .map(|key| within(&target, &key))
                    .unwrap_or(false)
            })
            .cloned()
            .collect();
        if holders.is_empty() {
            return Err(RootsError::refused(path));
        }
        for holder in holders {
            if !roots.iter().any(|root| same_root(root, &holder)) {
                roots.push(holder);
            }
        }
    }
    Ok(unique_roots(roots))
}

struct ProjectServer {
    /// Manifest roots (offline roots kept) plus existing output and media.
    roots: Vec<String>,
    /// Manifest roots that are not directories now.
    offline: Vec<String>,
    /// Existing output and media folders only.
    extras: Vec<String>,
}

fn project_server(home: &Path, reference: (&str, Option<&str>)) -> ProjectServer {
    let (project_id, directory) = reference;
    let directory = match directory.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => PathBuf::from(value),
        None => match crate::project::find_recent(home, project_id) {
            Ok(directory) => directory,
            Err(_) => {
                return ProjectServer {
                    roots: Vec::new(),
                    offline: Vec::new(),
                    extras: Vec::new(),
                }
            }
        },
    };
    let folders = match crate::project::project_folders(&directory, project_id) {
        Ok(folders) => folders,
        Err(_) => {
            return ProjectServer {
                roots: Vec::new(),
                offline: Vec::new(),
                extras: Vec::new(),
            }
        }
    };
    let project_real = canonical_os(&folders.directory);
    let manifest_keys: Vec<Option<PathBuf>> = folders
        .approved_roots
        .iter()
        .map(|root| canonical(root))
        .collect();
    let mut extras = Vec::new();
    if folders.output_folder.is_dir() {
        if let Some(output) = canonical_os(&folders.output_folder) {
            let inside_project = project_real
                .as_ref()
                .map(|project| within(&output, project))
                .unwrap_or(false);
            let inside_root = manifest_keys
                .iter()
                .flatten()
                .any(|root| within(&output, root));
            // BCK-226: a manifest output folder from another machine is no
            // grant. Machine-local consents are not read yet; without one the
            // folder must lie inside the project or an approved folder.
            if inside_project || inside_root {
                extras.push(folders.output_folder.to_string_lossy().to_string());
            }
        }
    }
    if folders.media_folder.is_dir() {
        if let Some(media) = canonical_os(&folders.media_folder) {
            if project_real
                .as_ref()
                .map(|project| within(&media, project))
                .unwrap_or(false)
            {
                extras.push(folders.media_folder.to_string_lossy().to_string());
            }
        }
    }
    let extras = unique_roots(extras);
    let offline: Vec<String> = folders
        .approved_roots
        .iter()
        .filter(|root| canonical(root).map(|key| !key.is_dir()).unwrap_or(false))
        .cloned()
        .collect();
    let mut roots = folders.approved_roots;
    roots.extend(extras.iter().cloned());
    ProjectServer {
        roots: unique_roots(roots),
        offline,
        extras,
    }
}

fn loose_server(home: &Path) -> Result<Vec<String>, RootsError> {
    let path = plugin_state_root(home, LOOSE_FILE_NAME)?.join(LOOSE_FILE_NAME);
    let roots = read_loose(&path);
    Ok(roots
        .into_iter()
        .filter(|root| canonical(root).map(|key| key.is_dir()).unwrap_or(false))
        .collect())
}

fn read_loose(path: &Path) -> Vec<String> {
    let Some(raw) = read_json(path) else {
        return Vec::new();
    };
    let Some(roots) = raw.get("approved_roots").and_then(Value::as_array) else {
        return Vec::new();
    };
    let revision_ok = raw.get("revision").and_then(Value::as_i64).is_some();
    if !revision_ok || !roots.iter().all(Value::is_string) {
        return Vec::new();
    }
    roots
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

fn grants_revoked(home: &Path) -> Result<Vec<String>, RootsError> {
    let path = plugin_state_root(home, GRANTS_FILE_NAME)?.join(GRANTS_FILE_NAME);
    let Some(raw) = read_json(&path) else {
        return Ok(Vec::new());
    };
    let granted = raw.get("granted").and_then(Value::as_array);
    let revoked = raw.get("revoked").and_then(Value::as_array);
    match (granted, revoked) {
        (Some(_), Some(revoked)) => Ok(revoked
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()),
        _ => Ok(Vec::new()),
    }
}

fn read_json(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// `state_root` from `legacy_plugin_migration.py`: per leaf, an existing legacy
/// file wins over a missing current one; both existing is a conflict.
/// The legacy/current plugin state directory that owns `leaf`.
pub fn state_root(home: &Path, leaf: &str) -> Result<PathBuf, RootsError> {
    plugin_state_root(home, leaf)
}

fn plugin_state_root(home: &Path, leaf: &str) -> Result<PathBuf, RootsError> {
    let parent = home.join("hermes");
    let legacy_root = parent.join(LEGACY_ID);
    let current_root = parent.join(PLUGIN_ID);
    let legacy_leaf = legacy_root.join(leaf);
    let current_leaf = current_root.join(leaf);
    match (legacy_leaf.exists(), current_leaf.exists()) {
        (true, false) => Ok(legacy_root),
        (false, true) => Ok(current_root),
        (true, true) => Err(RootsError::StateConflict),
        (false, false) => {
            if legacy_root.is_dir() && (!current_root.is_dir() || cache_only(&current_root)) {
                Ok(legacy_root)
            } else {
                Ok(current_root)
            }
        }
    }
}

fn cache_only(root: &Path) -> bool {
    let Ok(entries) = fs::read_dir(root) else {
        return false;
    };
    entries.flatten().all(|entry| {
        matches!(
            entry.file_name().to_str(),
            Some("lora-library" | "style-thumbs" | "engines")
        ) && entry.path().is_dir()
            && !entry
                .path()
                .symlink_metadata()
                .map(|meta| meta.file_type().is_symlink())
                .unwrap_or(true)
    })
}

fn narrow(
    requested: &[String],
    server: &[String],
    owned: &[PathBuf],
) -> (Vec<String>, Vec<String>) {
    let allowed: Vec<PathBuf> = server
        .iter()
        .filter_map(|root| canonical(root))
        .chain(owned.iter().filter_map(|path| canonical_os(path)))
        .collect();
    let mut kept = Vec::new();
    let mut dropped = Vec::new();
    let mut seen = HashSet::new();
    for root in requested {
        match canonical(root) {
            Some(key) if allowed.iter().any(|parent| within(&key, parent)) => {
                if seen.insert(key) {
                    kept.push(root.trim().to_string());
                }
            }
            _ => dropped.push(root.clone()),
        }
    }
    (kept, dropped)
}

fn without_revoked(roots: &[String], revoked: &[String]) -> Vec<String> {
    let gone: Vec<PathBuf> = revoked.iter().filter_map(|root| canonical(root)).collect();
    if gone.is_empty() {
        return roots.to_vec();
    }
    roots
        .iter()
        .filter(|root| match canonical(root) {
            Some(key) => !gone.iter().any(|revoked| within(&key, revoked)),
            None => true,
        })
        .cloned()
        .collect()
}

fn in_revoked(path: &str, revoked: &[String], held: &[String]) -> bool {
    let Some(target) = canonical(path) else {
        return false;
    };
    if held
        .iter()
        .filter_map(|root| canonical(root))
        .any(|root| within(&target, &root))
    {
        return false;
    }
    revoked
        .iter()
        .filter_map(|root| canonical(root))
        .any(|root| within(&target, &root))
}

fn path_refused(path: &str, kept: &[String], dropped: &[String], owned: &[PathBuf]) -> bool {
    let Some(target) = canonical(path) else {
        return false;
    };
    if kept
        .iter()
        .filter_map(|root| canonical(root))
        .chain(owned.iter().filter_map(|path| canonical_os(path)))
        .any(|root| within(&target, &root))
    {
        return false;
    }
    dropped
        .iter()
        .filter_map(|root| canonical(root))
        .any(|root| within(&target, &root))
}

fn unique_roots(roots: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for root in roots {
        let Some(key) = canonical(&root) else {
            continue;
        };
        if seen.insert(key) {
            out.push(root.trim().to_string());
        }
    }
    out
}

fn with_extras(mut roots: Vec<String>, extras: &[String]) -> Vec<String> {
    let mut seen: HashSet<PathBuf> = roots.iter().filter_map(|root| canonical(root)).collect();
    for folder in extras {
        if let Some(key) = canonical(folder) {
            if seen.insert(key) {
                roots.push(folder.clone());
            }
        }
    }
    roots
}

fn same_root(left: &str, right: &str) -> bool {
    match (canonical(left), canonical(right)) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

fn refused_folder(path: &str) -> Option<String> {
    let text = path.trim();
    if text.is_empty() {
        return None;
    }
    if remote_path_reason(text).is_none() && Path::new(text).is_dir() {
        return Some(text.to_string());
    }
    Path::new(text)
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(|parent| parent.to_string_lossy().to_string())
        .or_else(|| Some(text.to_string()))
}

fn canonical_os(path: &Path) -> Option<PathBuf> {
    let absolute = std::path::absolute(path).ok()?;
    realpath_lenient(&absolute)
}

/// `os.path.realpath` without requiring the path to exist: existing components
/// are canonicalized (symlinks resolved), missing tail components are kept
/// lexically with `.`/`..` folded. An existing path that cannot be resolved is
/// refused rather than trusted.
fn realpath_lenient(path: &Path) -> Option<PathBuf> {
    let mut resolved = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => resolved.push(prefix.as_os_str()),
            Component::RootDir => resolved.push(Path::new(std::path::MAIN_SEPARATOR_STR)),
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(name) => {
                let candidate = resolved.join(name);
                match fs::symlink_metadata(&candidate) {
                    Ok(_) => resolved = fs::canonicalize(&candidate).ok()?,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        resolved = candidate;
                    }
                    Err(_) => return None,
                }
            }
        }
    }
    if resolved.as_os_str().is_empty() {
        return None;
    }
    Some(resolved)
}

fn expand_user(text: &str) -> PathBuf {
    if text == "~" {
        return home_dir();
    }
    if let Some(rest) = text.strip_prefix("~/") {
        return home_dir().join(rest);
    }
    PathBuf::from(text)
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

pub fn remote_path_reason(value: &str) -> Option<&'static str> {
    let text = value.trim();
    if text.contains('\0') {
        return Some("path contains forbidden characters");
    }
    let unified = text.replace('/', "\\");
    if unified.starts_with("\\\\") || unified.starts_with("\\??\\") {
        return Some(REMOTE_PATH_MESSAGE);
    }
    if let Some(drive) = nt_drive(text) {
        if drive.len() != 2
            || !drive.as_bytes()[0].is_ascii_alphabetic()
            || drive.as_bytes()[1] != b':'
        {
            return Some(REMOTE_PATH_MESSAGE);
        }
    }
    None
}

fn nt_drive(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        Some(&text[..2])
    } else {
        None
    }
}

/// `posixpath.normpath` for the offline-root spelling comparison.
fn normpath(text: &str) -> String {
    let absolute = text.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in text.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|last| *last != "..") {
                    parts.pop();
                } else if !absolute {
                    parts.push(part);
                }
            }
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    if absolute {
        format!("/{joined}")
    } else if joined.is_empty() {
        ".".to_string()
    } else {
        joined
    }
}
