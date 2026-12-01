//! File-backed configuration, CINEO_HOME layout, tokens and the single-instance lock.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use fs2::FileExt;
use rand::RngCore;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub const PLUGIN_ID: &str = "film-suite";
pub const LEGACY_ID: &str = "flux3-console";

pub mod naming;
pub mod project;
pub mod references;
pub mod roots;

#[derive(Debug, Clone)]
pub struct Config {
    pub home: PathBuf,
    pub path: PathBuf,
    raw: Value,
}

impl Config {
    pub fn load(home: Option<PathBuf>) -> Self {
        let home = home
            .or_else(|| std::env::var_os("CINEO_HOME").map(PathBuf::from))
            .unwrap_or_else(default_home);
        let path = home.join("config.json");
        let raw = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .filter(Value::is_object)
            .unwrap_or_else(default_config);
        Self { home, path, raw }
    }

    pub fn ensure_file(&self) -> io::Result<()> {
        if self.path.exists() {
            return Ok(());
        }
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        atomic_write(&self.path, pretty_json(&self.raw).as_bytes(), 0o600)
    }

    pub fn save(&self) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        atomic_write(&self.path, pretty_json(&self.raw).as_bytes(), 0o600)
    }

    fn server(&self) -> &Value {
        self.raw.get("server").unwrap_or(&Value::Null)
    }

    pub fn host(&self) -> String {
        self.server()
            .get("host")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .unwrap_or("127.0.0.1")
            .to_string()
    }

    pub fn port(&self) -> u16 {
        self.server()
            .get("port")
            .and_then(Value::as_u64)
            .and_then(|value| u16::try_from(value).ok())
            .filter(|value| *value > 0)
            .unwrap_or(8765)
    }

    pub fn open_browser(&self) -> bool {
        self.server()
            .get("open_browser")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    pub fn set_server(&mut self, host: Option<&str>, port: Option<u16>) {
        let server = self
            .raw
            .as_object_mut()
            .expect("config root is an object")
            .entry("server")
            .or_insert_with(|| json!({}));
        if !server.is_object() {
            *server = json!({});
        }
        let server = server.as_object_mut().expect("server is an object");
        if let Some(host) = host {
            server.insert("host".into(), Value::String(host.to_string()));
        }
        if let Some(port) = port {
            server.insert("port".into(), Value::Number(port.into()));
        }
    }

    pub fn settings(&self) -> &Value {
        self.raw
            .get("plugins")
            .and_then(|value| value.get("entries"))
            .and_then(|value| value.get(PLUGIN_ID))
            .and_then(|value| value.get("settings"))
            .unwrap_or(&Value::Null)
    }

    pub fn setting(&self, key: &str) -> Option<String> {
        self.settings()
            .get(key)
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .filter(|value| !value.is_empty())
    }

    pub fn setting_value(&self, key: &str) -> Option<&Value> {
        self.settings().get(key)
    }

    /// Save one plugin setting under `plugins.entries.film-suite.settings`.
    pub fn set_setting(&mut self, key: &str, value: Value) -> io::Result<()> {
        let root = self.raw.as_object_mut().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "config root is not an object")
        })?;
        let plugins = root.entry("plugins").or_insert_with(|| json!({}));
        if !plugins.is_object() {
            *plugins = json!({});
        }
        let entries = plugins
            .as_object_mut()
            .expect("plugins is an object")
            .entry("entries")
            .or_insert_with(|| json!({}));
        if !entries.is_object() {
            *entries = json!({});
        }
        let plugin = entries
            .as_object_mut()
            .expect("entries is an object")
            .entry(PLUGIN_ID)
            .or_insert_with(|| json!({}));
        if !plugin.is_object() {
            *plugin = json!({});
        }
        let settings = plugin
            .as_object_mut()
            .expect("plugin is an object")
            .entry("settings")
            .or_insert_with(|| json!({}));
        if !settings.is_object() {
            *settings = json!({});
        }
        settings
            .as_object_mut()
            .expect("settings is an object")
            .insert(key.to_string(), value);
        self.save()
    }

    pub fn comfy_url(&self) -> Option<String> {
        std::env::var("FILM_SUITE_COMFY_URL")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| self.setting("comfy_url"))
    }

    pub fn comfy_root(&self) -> Option<PathBuf> {
        std::env::var_os("FILM_SUITE_COMFY_ROOT")
            .map(PathBuf::from)
            .or_else(|| self.setting("comfy_root").map(PathBuf::from))
    }

    pub fn proxy_url(&self) -> Option<String> {
        std::env::var("CINEO_PYTHON_URL")
            .ok()
            .filter(|value| !value.trim().is_empty())
    }

    pub fn web_dist(&self) -> PathBuf {
        std::env::var_os("CINEO_WEB_DIST")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                std::env::current_dir()
                    .unwrap_or_else(|_| self.home.clone())
                    .join("web/dist")
            })
    }

    pub fn sample_dir(&self) -> PathBuf {
        if let Some(path) = std::env::var_os("CINEO_SAMPLE_DIR") {
            return PathBuf::from(path);
        }
        let cwd = std::env::current_dir().unwrap_or_else(|_| self.home.clone());
        let mut candidates = vec![
            cwd.join("core/dashboard/samples/sample_film"),
            cwd.join("dashboard/samples/sample_film"),
            cwd.join("samples/sample_film"),
        ];
        if let Ok(executable) = std::env::current_exe() {
            for ancestor in executable.ancestors().skip(1).take(4) {
                candidates.push(ancestor.join("core/dashboard/samples/sample_film"));
                candidates.push(ancestor.join("dashboard/samples/sample_film"));
                candidates.push(ancestor.join("samples/sample_film"));
            }
        }
        candidates.push(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../core/dashboard/samples/sample_film"),
        );
        candidates
            .into_iter()
            .find(|candidate| candidate.is_dir())
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../core/dashboard/samples/sample_film")
            })
    }

    pub fn workflows_dir(&self) -> PathBuf {
        if let Some(path) = std::env::var_os("CINEO_WORKFLOWS_DIR") {
            return PathBuf::from(path);
        }
        let cwd = std::env::current_dir().unwrap_or_else(|_| self.home.clone());
        let mut candidates = vec![
            cwd.join("core/dashboard/workflows"),
            cwd.join("dashboard/workflows"),
            cwd.join("workflows"),
        ];
        if let Ok(executable) = std::env::current_exe() {
            for ancestor in executable.ancestors().skip(1).take(4) {
                candidates.push(ancestor.join("core/dashboard/workflows"));
                candidates.push(ancestor.join("dashboard/workflows"));
                candidates.push(ancestor.join("workflows"));
            }
        }
        candidates
            .push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../core/dashboard/workflows"));
        candidates
            .into_iter()
            .find(|candidate| candidate.is_dir())
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../core/dashboard/workflows")
            })
    }

    pub fn folders(&self) -> Vec<String> {
        self.raw
            .get("folders")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn add_folder(&mut self, path: &Path) -> Result<FolderRow, FolderError> {
        let resolved = check_folder(&self.home, path)?;
        let text = resolved.to_string_lossy().to_string();
        let root = self
            .raw
            .as_object_mut()
            .expect("config root is an object")
            .entry("folders")
            .or_insert_with(|| json!([]));
        if !root.is_array() {
            *root = json!([]);
        }
        let folders = root.as_array_mut().expect("folders is an array");
        if !folders
            .iter()
            .any(|value| value.as_str() == Some(text.as_str()))
        {
            folders.push(Value::String(text.clone()));
            self.save()
                .map_err(|source| FolderError::Io(text.clone(), source))?;
        }
        Ok(FolderRow {
            id: folder_id(&text),
            name: resolved
                .file_name()
                .map(|value| value.to_string_lossy().to_string())
                .unwrap_or(text),
            available: true,
            path: resolved.display().to_string(),
        })
    }

    pub fn remove_folder(&mut self, id: &str) -> io::Result<bool> {
        let Some(folders) = self.raw.get_mut("folders").and_then(Value::as_array_mut) else {
            return Ok(false);
        };
        let before = folders.len();
        folders.retain(|value| {
            value
                .as_str()
                .map(|text| folder_id(text) != id)
                .unwrap_or(true)
        });
        if folders.len() == before {
            return Ok(false);
        }
        self.save()?;
        Ok(true)
    }

    pub fn folder_path(&self, id: &str) -> Option<PathBuf> {
        self.folders()
            .into_iter()
            .find(|text| folder_id(text) == id)
            .map(PathBuf::from)
    }

    pub fn folder_rows(&self) -> Vec<FolderRow> {
        self.folders()
            .into_iter()
            .map(|text| {
                let path = PathBuf::from(&text);
                FolderRow {
                    id: folder_id(&text),
                    name: path
                        .file_name()
                        .map(|value| value.to_string_lossy().to_string())
                        .unwrap_or_else(|| text.clone()),
                    available: path.is_dir(),
                    path: text.clone(),
                }
            })
            .collect()
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct FolderRow {
    pub id: String,
    pub name: String,
    pub available: bool,
    pub path: String,
}

#[derive(Debug, thiserror::Error)]
pub enum FolderError {
    #[error("A folder path is required")]
    Empty,
    #[error("Use an absolute local folder path")]
    Relative,
    #[error("The folder does not exist")]
    Missing,
    #[error("A folder inside CINEO_HOME cannot hold a project")]
    InsideHome,
    #[error("The folder cannot be resolved: {0}")]
    Io(String, io::Error),
}

fn check_folder(home: &Path, value: &Path) -> Result<PathBuf, FolderError> {
    let text = value.to_string_lossy();
    if text.trim().is_empty() {
        return Err(FolderError::Empty);
    }
    if !value.is_absolute() {
        return Err(FolderError::Relative);
    }
    let resolved = value
        .canonicalize()
        .map_err(|source| FolderError::Io(text.to_string(), source))?;
    if !resolved.is_dir() {
        return Err(FolderError::Missing);
    }
    let home = home.canonicalize().unwrap_or_else(|_| home.to_path_buf());
    if resolved.starts_with(home) {
        return Err(FolderError::InsideHome);
    }
    Ok(resolved)
}

pub fn folder_id(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    hex::encode(&digest[..6])
}

fn default_home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".cineo")
}

fn default_config() -> Value {
    json!({
        "server": {"host": "127.0.0.1", "port": 8765, "open_browser": false},
        "auth": {"token_file": "runtime/token"},
        "folders": [],
        "plugins": {"entries": {PLUGIN_ID: {"settings": {
            "comfy_url": "http://127.0.0.1:8188",
            "comfy_root": "",
            "comfy_models": "",
            "unload_after_minutes": 10
        }}}}
    })
}

pub fn pretty_json(value: &Value) -> String {
    // The Python config writer uses sort_keys=True; serde_json uses insertion
    // order for compatibility with JSON envelopes, so sort a copy for config.
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                let mut out = serde_json::Map::new();
                for key in keys {
                    out.insert(key.clone(), sorted(&map[key]));
                }
                Value::Object(out)
            }
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            _ => value.clone(),
        }
    }
    let mut text =
        serde_json::to_string_pretty(&sorted(value)).unwrap_or_else(|_| "{}".to_string());
    text.push('\n');
    text
}

#[derive(Debug, Clone)]
pub struct Layout {
    pub home: PathBuf,
}

impl Layout {
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self { home: home.into() }
    }

    pub fn runtime(&self) -> PathBuf {
        self.home.join("runtime")
    }

    pub fn runtime_file(&self) -> PathBuf {
        self.home.join("runtime.json")
    }

    pub fn token_file(&self) -> PathBuf {
        self.runtime().join("token")
    }

    pub fn lock_file(&self) -> PathBuf {
        self.runtime().join("instance.lock")
    }

    pub fn logs(&self) -> PathBuf {
        self.home.join("logs")
    }

    pub fn scratch(&self) -> PathBuf {
        self.home.join("scratch")
    }

    pub fn create(&self) -> Result<(), StateError> {
        self.check_conflicts()?;
        fs::create_dir_all(&self.home).map_err(StateError::Io)?;
        restrict(&self.home, 0o700).map_err(StateError::Io)?;
        for folder in [self.runtime(), self.logs(), self.scratch()] {
            fs::create_dir_all(&folder).map_err(StateError::Io)?;
            restrict(&folder, 0o700).map_err(StateError::Io)?;
        }
        for parent in [self.home.join("plugin-data"), self.home.join("hermes")] {
            let old = parent.join(LEGACY_ID);
            let new = parent.join(PLUGIN_ID);
            if old.exists() && !new.exists() {
                continue;
            }
            fs::create_dir_all(&new).map_err(StateError::Io)?;
            restrict(&new, 0o700).map_err(StateError::Io)?;
        }
        Ok(())
    }

    pub fn check_conflicts(&self) -> Result<(), StateError> {
        for parent in [self.home.join("plugin-data"), self.home.join("hermes")] {
            let old = parent.join(LEGACY_ID);
            let new = parent.join(PLUGIN_ID);
            if old.exists() && new.exists() {
                return Err(StateError::Conflict(parent.display().to_string()));
            }
        }
        Ok(())
    }

    pub fn write_runtime(&self, payload: &Value) -> io::Result<()> {
        atomic_write(&self.runtime_file(), pretty_json(payload).as_bytes(), 0o600)
    }

    pub fn read_runtime(&self) -> Option<Value> {
        let text = fs::read_to_string(self.runtime_file()).ok()?;
        serde_json::from_str(&text).ok().filter(Value::is_object)
    }

    pub fn clear_runtime(&self) {
        let _ = fs::remove_file(self.runtime_file());
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StateError {
    #[error("state write failed: {0}")]
    Io(io::Error),
    #[error("both legacy and current state exist under {0}; reconcile them explicitly")]
    Conflict(String),
}

pub struct StateLock {
    file: File,
}

impl StateLock {
    pub fn acquire(layout: &Layout) -> Result<Self, LockError> {
        layout.create().map_err(LockError::State)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(layout.lock_file())
            .map_err(LockError::Io)?;
        file.try_lock_exclusive()
            .map_err(|_| LockError::AlreadyRunning)?;
        file.set_len(0).map_err(LockError::Io)?;
        writeln!(&file, "{}", std::process::id()).map_err(LockError::Io)?;
        Ok(Self { file })
    }

    pub fn pid(&self) -> Option<u32> {
        let mut text = String::new();
        use std::io::Read;
        let mut file = &self.file;
        file.read_to_string(&mut text).ok()?;
        text.trim().parse().ok()
    }
}

impl Drop for StateLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LockError {
    #[error("Cineo is already running for this state root")]
    AlreadyRunning,
    #[error("state error: {0}")]
    State(StateError),
    #[error("lock IO failed: {0}")]
    Io(io::Error),
}

pub fn read_token(layout: &Layout) -> io::Result<Option<String>> {
    if let Ok(value) = std::env::var("CINEO_TOKEN") {
        let value = value.trim().to_string();
        if !value.is_empty() {
            return Ok(Some(value));
        }
    }
    let text = match fs::read_to_string(layout.token_file()) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let value = text.trim().to_string();
    Ok((!value.is_empty()).then_some(value))
}

pub fn ensure_token(layout: &Layout) -> io::Result<String> {
    if let Some(value) = read_token(layout)? {
        restrict(&layout.token_file(), 0o600)?;
        return Ok(value);
    }
    let token = random_token(32);
    fs::create_dir_all(layout.runtime())?;
    atomic_write(&layout.token_file(), format!("{token}\n").as_bytes(), 0o600)?;
    Ok(token)
}

pub fn rotate_token(layout: &Layout) -> io::Result<String> {
    let token = random_token(32);
    fs::create_dir_all(layout.runtime())?;
    atomic_write(&layout.token_file(), format!("{token}\n").as_bytes(), 0o600)?;
    Ok(token)
}

pub fn random_token(bytes: usize) -> String {
    let mut buffer = vec![0_u8; bytes];
    rand::rng().fill_bytes(&mut buffer);
    URL_SAFE_NO_PAD.encode(buffer)
}

pub fn atomic_write(path: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no parent"))?;
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(data)?;
    file.as_file().sync_all()?;
    restrict(file.path(), mode)?;
    file.persist(path).map_err(|error| error.error)?;
    if let Ok(dir) = File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

fn restrict(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
    }
    Ok(())
}
