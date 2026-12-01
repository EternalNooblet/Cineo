//! The one ComfyUI address and folder rules, ported from
//! `core/dashboard/generation/comfy_endpoint.py`, `comfy_root.py` and
//! `engine_idle.py`. The settings routes, the model reads and the scene
//! engine all ask here.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};
use url::Url;

use crate::AppState;

pub const URL_ENV: &str = "FILM_SUITE_COMFY_URL";
pub const ROOT_ENV: &str = "FILM_SUITE_COMFY_ROOT";
pub const MODELS_ENV: &str = "FILM_SUITE_COMFY_MODELS";
pub const NO_PROBE_ENV: &str = "FILM_SUITE_COMFY_NO_PROBE";
pub const ROOT_SETTING: &str = "comfy_root";
pub const MODELS_SETTING: &str = "comfy_models";
pub const SETTING_KEY: &str = "comfy_url";
pub const DEFAULT_ORIGIN: &str = "http://127.0.0.1:8188";
pub const DESKTOP_ORIGIN: &str = "http://127.0.0.1:8000";
pub const LOCAL_CANDIDATES: [&str; 2] = [DEFAULT_ORIGIN, DESKTOP_ORIGIN];
pub const PROBE_TIMEOUT: Duration = Duration::from_millis(600);
pub const TEST_TIMEOUT: Duration = Duration::from_secs(3);
pub const DEFAULT_MINUTES: i64 = 10;
pub const MAX_MINUTES: i64 = 1440;

pub const FOLDER_KINDS: &[(&str, &[&str])] = &[
    ("diffusion_models", &["diffusion_models", "unet"]),
    ("text_encoders", &["text_encoders", "clip"]),
    ("vae", &["vae"]),
    ("loras", &["loras"]),
    ("model_patches", &["model_patches"]),
    ("latent_upscale_models", &["latent_upscale_models"]),
    ("frame_interpolation", &["frame_interpolation"]),
    ("omnivoice", &["omnivoice"]),
    ("audio_encoders", &["audio_encoders"]),
];

const MODEL_SUBFOLDERS: &[&str] = &[
    "checkpoints",
    "diffusion_models",
    "unet",
    "text_encoders",
    "clip",
    "vae",
    "loras",
    "controlnet",
    "clip_vision",
    "upscale_models",
    "embeddings",
    "model_patches",
    "latent_upscale_models",
    "frame_interpolation",
    "omnivoice",
    "audio_encoders",
];

#[derive(Debug, Clone)]
pub struct FolderError {
    pub key: String,
    pub message: String,
}

impl FolderError {
    fn new(key: &str, message: impl Into<String>) -> Self {
        Self {
            key: key.to_string(),
            message: message.into(),
        }
    }
}

/// `local_path.remote_path_reason`: refused on its text, before any filesystem call.
pub fn remote_path_reason(value: &str) -> Option<&'static str> {
    let text = value.trim();
    if text.contains('\0') {
        return Some("path contains forbidden characters");
    }
    let unified = text.replace('/', "\\");
    if unified.starts_with("\\\\") || unified.starts_with("\\??\\") {
        return Some("network (UNC) and device paths are not local paths");
    }
    // A drive prefix that is not one letter is a device or namespace path.
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && !bytes[0].is_ascii_alphabetic() {
        return Some("network (UNC) and device paths are not local paths");
    }
    if bytes.len() == 2 && bytes[1] == b':' {
        return None;
    }
    if text.contains(':') && bytes.len() > 2 && bytes[1] == b':' && !bytes[0].is_ascii_alphabetic()
    {
        return Some("network (UNC) and device paths are not local paths");
    }
    None
}

fn no_probe() -> Option<String> {
    std::env::var(NO_PROBE_ENV)
        .ok()
        .filter(|value| !value.is_empty())
}

/// The saved plugin setting, or `None` without Hermes or in a test session
/// that asked not to read the artist's config.
pub fn setting_value(config: &cineo_store::Config, key: &str) -> Option<Value> {
    match no_probe().as_deref() {
        None | Some("settings") => config.setting_value(key).cloned(),
        Some(_) => None,
    }
}

/// The saved setting as text (`""` = not set, `"\0"` = saved as something
/// that is not text).
pub fn setting_text(config: &cineo_store::Config, key: &str) -> Option<String> {
    match setting_value(config, key) {
        None => Some(String::new()),
        Some(Value::String(value)) => Some(value.trim().to_string()),
        Some(_) => Some("\0".to_string()),
    }
}

pub fn origin_source(config: &cineo_store::Config) -> &'static str {
    if std::env::var(URL_ENV)
        .ok()
        .is_some_and(|value| !value.is_empty())
    {
        return "variable";
    }
    if setting_text(config, SETTING_KEY).is_some_and(|value| !value.is_empty()) {
        return "setting";
    }
    "local"
}

pub fn configured_origin(config: &cineo_store::Config) -> Result<Option<String>, String> {
    let variable = std::env::var(URL_ENV).unwrap_or_default();
    if !variable.is_empty() {
        return normalize(&variable).map(Some);
    }
    let saved = setting_text(config, SETTING_KEY).unwrap_or_default();
    if saved.is_empty() {
        return Ok(None);
    }
    normalize(&saved)
        .map(Some)
        .map_err(|_| "The ComfyUI address setting is not a valid address".to_string())
}

pub fn invalid_reason() -> &'static str {
    if std::env::var(URL_ENV)
        .ok()
        .is_some_and(|value| !value.is_empty())
    {
        "FILM_SUITE_COMFY_URL is not a valid address"
    } else {
        "The ComfyUI address setting is not a valid address"
    }
}

/// `scheme://host:port` only: no credentials, path, query or fragment.
pub fn normalize(value: &str) -> Result<String, String> {
    if value != value.trim() || value.chars().any(|character| (character as u32) < 33) {
        return Err("Invalid ComfyUI address".to_string());
    }
    let parsed = Url::parse(value).map_err(|_| "Invalid ComfyUI address".to_string())?;
    let scheme = match parsed.scheme() {
        "http" | "https" => parsed.scheme(),
        "ws" => "http",
        "wss" => "https",
        _ => return Err("Invalid ComfyUI address".to_string()),
    };
    if parsed.host().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || !matches!(parsed.path(), "" | "/")
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || value.contains('\\')
    {
        return Err("Invalid ComfyUI address".to_string());
    }
    let port = parsed
        .port()
        .filter(|port| *port != 0)
        .ok_or_else(|| "Invalid ComfyUI port".to_string())?;
    let host = match parsed
        .host()
        .ok_or_else(|| "Invalid ComfyUI address".to_string())?
    {
        url::Host::Domain(domain) => domain.to_ascii_lowercase(),
        url::Host::Ipv4(address) => address.to_string(),
        url::Host::Ipv6(address) => format!("[{address}]"),
    };
    Ok(format!("{scheme}://{host}:{port}"))
}

pub fn is_loopback_host(host: Option<&str>) -> bool {
    let Some(host) = host else {
        return false;
    };
    host.parse::<std::net::IpAddr>()
        .map(|address| address.is_loopback())
        .unwrap_or_else(|_| host.eq_ignore_ascii_case("localhost"))
}

pub fn label_of(origin: &str) -> Result<String, String> {
    let normalized = normalize(origin)?;
    let parsed = Url::parse(&normalized).map_err(|_| "Invalid ComfyUI address".to_string())?;
    let host = parsed
        .host_str()
        .ok_or_else(|| "Invalid ComfyUI address".to_string())?;
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    Ok(format!(
        "{}:{}",
        host,
        parsed
            .port()
            .ok_or_else(|| "Invalid ComfyUI port".to_string())?
    ))
}

fn blocked(origin: &str) -> bool {
    no_probe().is_some() && LOCAL_CANDIDATES.contains(&origin)
}

fn client() -> Result<reqwest::Client, ()> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| ())
}

fn format_seconds(timeout: Duration) -> String {
    let seconds = timeout.as_secs_f64();
    if seconds.fract() == 0.0 {
        format!("{}", seconds as u64)
    } else {
        format!("{seconds}")
    }
}

/// `GET <origin>/system_stats`, answering `{ok, address, version, reason}`.
pub async fn ask(origin: &str, timeout: Duration) -> Value {
    let Ok(normalized) = normalize(origin) else {
        return json!({
            "ok": false,
            "address": null,
            "version": null,
            "reason": "Not a valid address (scheme://host:port)"
        });
    };
    let label = label_of(&normalized).unwrap_or_default();
    let answer = |reason: Value| {
        json!({
            "ok": false,
            "address": label,
            "version": null,
            "reason": reason
        })
    };
    if blocked(&normalized) {
        return answer(json!(format!("No ComfyUI answers at {label}")));
    }
    let Ok(client) = client() else {
        return answer(json!(format!("No ComfyUI answers at {label}")));
    };
    let response = match client
        .get(format!("{normalized}/system_stats"))
        .timeout(timeout)
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) if error.is_timeout() => {
            return json!({
                "ok": false,
                "address": label,
                "version": null,
                "reason": format!("No answer from {label} within {} s", format_seconds(timeout))
            })
        }
        Err(_) => return answer(json!(format!("No ComfyUI answers at {label}"))),
    };
    let status = response.status();
    if status.is_redirection() {
        return answer(json!(format!(
            "{label} answers with a redirect; redirects are not followed"
        )));
    }
    if !status.is_success() {
        return answer(json!(format!(
            "{label} answers HTTP {}, not ComfyUI",
            status.as_u16()
        )));
    }
    let Ok(bytes) = response.bytes().await else {
        return answer(json!(format!("No ComfyUI answers at {label}")));
    };
    if bytes.len() > 1024 * 1024 {
        return answer(json!(format!("No ComfyUI answers at {label}")));
    }
    let Ok(data) = serde_json::from_slice::<Value>(&bytes) else {
        return answer(json!(format!("No ComfyUI answers at {label}")));
    };
    let Some(system) = data.get("system").filter(|value| value.is_object()) else {
        return answer(json!(format!("{label} answers, but not as ComfyUI")));
    };
    let version = system
        .get("comfyui_version")
        .and_then(Value::as_str)
        .filter(|value| value.chars().count() <= 64);
    json!({"ok": true, "address": label, "version": version, "reason": null})
}

pub async fn reachable(origin: &str, timeout: Duration) -> bool {
    ask(origin, timeout).await["ok"].as_bool().unwrap_or(false)
}

pub async fn comfy_origin(config: &cineo_store::Config) -> Result<String, String> {
    if let Some(configured) = configured_origin(config)? {
        return Ok(configured);
    }
    if no_probe().is_some() {
        return Ok(DEFAULT_ORIGIN.to_string());
    }
    for candidate in LOCAL_CANDIDATES {
        if reachable(candidate, PROBE_TIMEOUT).await {
            return Ok(candidate.to_string());
        }
    }
    Ok(DEFAULT_ORIGIN.to_string())
}

pub fn tried_labels(config: &cineo_store::Config) -> Result<Vec<String>, String> {
    if let Some(configured) = configured_origin(config)? {
        return Ok(vec![label_of(&configured)?]);
    }
    LOCAL_CANDIDATES
        .iter()
        .map(|origin| label_of(origin))
        .collect()
}

pub fn unreachable_reason(config: &cineo_store::Config) -> String {
    match tried_labels(config) {
        Ok(labels) => format!("No ComfyUI answers at {}", labels.join(" or ")),
        Err(_) => invalid_reason().to_string(),
    }
}

#[allow(dead_code)]
pub async fn engine_state(config: &cineo_store::Config, answered: Option<bool>) -> Value {
    let origin = match comfy_origin(config).await {
        Ok(origin) => origin,
        Err(reason) => {
            return json!({
                "reachable": false,
                "address": null,
                "tried": [],
                "reason": reason
            })
        }
    };
    let ok = match answered {
        Some(answered) => answered,
        None => reachable(&origin, PROBE_TIMEOUT).await,
    };
    let address = label_of(&origin).ok();
    let tried = tried_labels(config).unwrap_or_default();
    json!({
        "reachable": ok,
        "address": address,
        "tried": tried,
        "reason": if ok { Value::Null } else { Value::String(unreachable_reason(config)) }
    })
}

pub fn folder_reason(key: &str, text: &str) -> Option<String> {
    let label = if key == ROOT_SETTING {
        "ComfyUI folder"
    } else {
        "models folder"
    };
    if remote_path_reason(text).is_some() {
        return Some(format!(
            "The {label} setting is a network (UNC) or device path"
        ));
    }
    let path = Path::new(text);
    if !path.is_absolute() {
        return Some(format!("The {label} setting is not an absolute path"));
    }
    if path.is_dir() {
        None
    } else {
        Some(format!(
            "The {label} setting names a folder that does not exist"
        ))
    }
}

fn saved_folder(config: &cineo_store::Config, key: &str) -> Result<Option<PathBuf>, FolderError> {
    let text = setting_text(config, key).unwrap_or_default();
    if text.is_empty() {
        return Ok(None);
    }
    if let Some(reason) = folder_reason(key, &text) {
        return Err(FolderError::new(key, reason));
    }
    Ok(Some(PathBuf::from(text)))
}

fn desktop_app_base_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let config = home
        .join("Library")
        .join("Application Support")
        .join("ComfyUI")
        .join("config.json");
    let value: Value = serde_json::from_str(&std::fs::read_to_string(config).ok()?).ok()?;
    let base = value.get("basePath").and_then(Value::as_str)?.trim();
    let path = PathBuf::from(base);
    path.is_absolute().then_some(path)
}

pub fn default_comfy_root() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let easy_install = home
        .join("Documents")
        .join("ComfyUI-Easy-Install")
        .join("ComfyUI");
    if cfg!(windows) || easy_install.is_dir() {
        return easy_install;
    }
    let candidates = [
        desktop_app_base_path(),
        Some(home.join("Documents").join("ComfyUI")),
        Some(home.join("ComfyUI")),
        Some(home.join("comfy").join("ComfyUI")),
    ];
    for candidate in candidates.into_iter().flatten() {
        if candidate.join("models").is_dir() {
            return candidate;
        }
    }
    easy_install
}

pub fn comfy_root(config: &cineo_store::Config) -> Result<PathBuf, FolderError> {
    let configured = std::env::var(ROOT_ENV).unwrap_or_default();
    let configured = configured.trim();
    if !configured.is_empty() {
        return Ok(PathBuf::from(configured));
    }
    if let Some(saved) = saved_folder(config, ROOT_SETTING)? {
        return Ok(saved);
    }
    Ok(default_comfy_root())
}

pub fn comfy_models(config: &cineo_store::Config) -> Result<Option<PathBuf>, FolderError> {
    if let Some(configured) = std::env::var_os(MODELS_ENV) {
        if !configured.is_empty() {
            return Ok(Some(PathBuf::from(configured)));
        }
    }
    saved_folder(config, MODELS_SETTING)
}

pub fn folder_source(config: &cineo_store::Config, key: &str) -> Option<&'static str> {
    let variable = std::env::var(if key == ROOT_SETTING {
        ROOT_ENV
    } else {
        MODELS_ENV
    })
    .unwrap_or_default();
    if !variable.trim().is_empty() {
        return Some("variable");
    }
    if setting_text(config, key).is_some_and(|value| !value.is_empty()) {
        return Some("setting");
    }
    None
}

fn raw_setting_text(config: &cineo_store::Config, key: &str) -> String {
    match setting_value(config, key) {
        None => String::new(),
        Some(Value::String(value)) => value,
        Some(value) => value.to_string(),
    }
}

/// `extra_model_paths.yaml`: sections, `key: value`, `key: |` blocks. Anything
/// else is ignored; a broken file adds no folders.
pub type ModelPathsSection = Vec<(String, Vec<String>)>;

pub fn extra_model_paths(comfy_root: &Path) -> Vec<(PathBuf, ModelPathsSection)> {
    const MAX_BYTES: u64 = 64 * 1024;
    let config = comfy_root.join("extra_model_paths.yaml");
    let Ok(metadata) = std::fs::metadata(&config) else {
        return Vec::new();
    };
    if !metadata.is_file() || metadata.len() > MAX_BYTES {
        return Vec::new();
    }
    let Ok(text) = std::fs::read_to_string(&config) else {
        return Vec::new();
    };
    let mut sections: Vec<ModelPathsSection> = Vec::new();
    let mut current: Option<usize> = None;
    let mut block: Option<(usize, String, usize)> = None;
    for raw in text.lines() {
        let text = if raw.trim_start().starts_with('#') {
            String::new()
        } else {
            raw.split(" #").next().unwrap_or("").trim_end().to_string()
        };
        if text.trim().is_empty() {
            continue;
        }
        let indent = text.chars().take_while(|c| *c == ' ' || *c == '\t').count();
        if let Some((section, key, block_indent)) = block.as_mut() {
            if indent > *block_indent {
                if let Some(entries) = sections.get_mut(*section) {
                    if let Some((_, values)) = entries.iter_mut().find(|(name, _)| name == key) {
                        values.push(text.trim().to_string());
                    }
                }
                continue;
            }
        }
        block = None;
        if indent == 0 {
            if !text.ends_with(':') {
                current = None;
                continue;
            }
            sections.push(Vec::new());
            current = Some(sections.len() - 1);
            continue;
        }
        let Some(index) = current else {
            continue;
        };
        let Some((key, value)) = text.trim().split_once(':') else {
            continue;
        };
        let key = key.trim().to_string();
        let value = value.trim().trim_matches(['\'', '"']);
        let values = if matches!(value, "|" | "|-" | "|+" | ">" | ">-") {
            block = Some((index, key.clone(), indent));
            Vec::new()
        } else if value.is_empty() {
            continue;
        } else {
            vec![value.to_string()]
        };
        sections[index].push((key, values));
    }
    let mut out = Vec::new();
    for section in sections.into_iter().take(16) {
        let Some(base_value) = section
            .iter()
            .find(|(key, _)| key == "base_path")
            .and_then(|(_, values)| values.first())
        else {
            continue;
        };
        let expanded = expand_vars(base_value);
        let mut base = PathBuf::from(expanded);
        if !base.is_absolute() {
            base = comfy_root.join(base);
        }
        out.push((base, section));
    }
    out
}

fn expand_vars(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '$' {
            if chars.peek() == Some(&'{') {
                chars.next();
                let mut name = String::new();
                for next in chars.by_ref() {
                    if next == '}' {
                        break;
                    }
                    name.push(next);
                }
                out.push_str(&std::env::var(&name).unwrap_or_default());
            } else {
                let mut name = String::new();
                while let Some(next) = chars.peek() {
                    if next.is_ascii_alphanumeric() || *next == '_' {
                        name.push(*next);
                        chars.next();
                    } else {
                        break;
                    }
                }
                out.push_str(&std::env::var(&name).unwrap_or_default());
            }
        } else if character == '~' && out.is_empty() {
            out.push_str(&std::env::var("HOME").unwrap_or_default());
        } else {
            out.push(character);
        }
    }
    out
}

/// Folder roots per model kind: ComfyUI's defaults, then every
/// `extra_model_paths.yaml` section in file order.
pub fn model_roots(comfy_root: &Path) -> Vec<(&'static str, Vec<PathBuf>)> {
    let mut roots: Vec<(&'static str, Vec<PathBuf>)> = FOLDER_KINDS
        .iter()
        .map(|(kind, subs)| {
            (
                *kind,
                subs.iter()
                    .map(|sub| comfy_root.join("models").join(sub))
                    .collect(),
            )
        })
        .collect();
    for (base, section) in extra_model_paths(comfy_root) {
        for (kind, paths) in roots.iter_mut() {
            let Some((_, values)) = section.iter().find(|(key, _)| key == kind) else {
                continue;
            };
            for line in values.iter().take(8) {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let candidate = base.join(line);
                if !paths.contains(&candidate) {
                    paths.push(candidate);
                }
            }
        }
    }
    roots
}

pub fn model_folders(
    config: &cineo_store::Config,
    models: Option<&Path>,
    root: &Path,
) -> Vec<Value> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    let all_kinds: Vec<String> = FOLDER_KINDS
        .iter()
        .map(|(kind, _)| (*kind).to_string())
        .collect();
    if let Some(models) = models {
        out.push((models.to_string_lossy().to_string(), all_kinds.clone()));
    }
    for (kind, paths) in model_roots(root) {
        for path in paths {
            let parent = path
                .parent()
                .map(|path| path.to_string_lossy().to_string())
                .unwrap_or_default();
            let index = match out.iter().position(|(existing, _)| *existing == parent) {
                Some(index) => index,
                None => {
                    out.push((parent, Vec::new()));
                    out.len() - 1
                }
            };
            if !out[index].1.iter().any(|existing| existing == kind) {
                out[index].1.push(kind.to_string());
            }
        }
    }
    let _ = config;
    out.into_iter()
        .take(64)
        .map(|(path, kinds)| json!({"path": path, "kinds": kinds}))
        .collect()
}

/// One folder as the settings page shows it.
pub fn describe(config: &cineo_store::Config, key: &str) -> Value {
    let label = if key == ROOT_SETTING {
        "ComfyUI folder"
    } else {
        "models folder"
    };
    let raw = raw_setting_text(config, key);
    let variable = std::env::var(if key == ROOT_SETTING {
        ROOT_ENV
    } else {
        MODELS_ENV
    })
    .unwrap_or_default();
    let mut field = json!({
        "key": key,
        "value": raw,
        "variable": if key == ROOT_SETTING { ROOT_ENV } else { MODELS_ENV },
        "variable_set": !variable.trim().is_empty(),
        "variable_value": if variable.trim().is_empty() { Value::Null } else { Value::String(variable.clone()) },
        "source": "default",
        "folder": null,
        "exists": false,
        "looks_like": false,
        "reason": null
    });
    if key == MODELS_SETTING {
        field["folders"] = json!([]);
    }
    let folder = if key == ROOT_SETTING {
        comfy_root(config)
    } else {
        comfy_models(config).map(|value| value.unwrap_or_default())
    };
    let folder = match folder {
        Ok(folder) => folder,
        Err(error) => {
            let own = error.key == key;
            field["source"] = json!(if own { "setting" } else { "default" });
            field["folder"] = if own { json!(raw.trim()) } else { Value::Null };
            field["reason"] = json!(error.message);
            return field;
        }
    };
    let source = folder_source(config, key).unwrap_or("default");
    if key == MODELS_SETTING {
        let models = if folder.as_os_str().is_empty() {
            None
        } else {
            Some(folder.as_path())
        };
        if let Ok(root) = comfy_root(config) {
            field["folders"] = Value::Array(model_folders(config, models, &root));
        } else if let Some(models) = models {
            field["folders"] = json!([{"path": models.to_string_lossy(), "kinds": []}]);
        }
    }
    let mut folder = folder;
    if folder.as_os_str().is_empty() {
        match comfy_root(config) {
            Ok(root) => folder = root.join("models"),
            Err(error) => {
                field["reason"] = json!(error.message);
                return field;
            }
        }
    }
    let text = folder.to_string_lossy().to_string();
    let source = if key == MODELS_SETTING && folder_source(config, key).is_none() {
        "default"
    } else {
        source
    };
    if remote_path_reason(&text).is_some() {
        let where_text = if source == "variable" {
            format!(
                "{} is",
                if key == ROOT_SETTING {
                    ROOT_ENV
                } else {
                    MODELS_ENV
                }
            )
        } else {
            format!("The {label} in use is")
        };
        field["source"] = json!(source);
        field["folder"] = json!(text);
        field["reason"] = json!(format!("{where_text} a network (UNC) or device path"));
        return field;
    }
    let exists = folder.is_dir();
    let (looks, missing) = if key == ROOT_SETTING {
        (
            exists && folder.join("models").is_dir(),
            "The ComfyUI folder holds no models folder",
        )
    } else {
        (
            exists
                && MODEL_SUBFOLDERS
                    .iter()
                    .any(|sub| folder.join(sub).is_dir()),
            "The models folder holds none of ComfyUI's model folders (checkpoints, diffusion_models, loras, vae, ...)",
        )
    };
    field["source"] = json!(source);
    field["folder"] = json!(text);
    field["exists"] = json!(exists);
    field["looks_like"] = json!(looks);
    field["reason"] = if looks {
        Value::Null
    } else if exists {
        json!(missing)
    } else {
        json!(format!("No folder at {text}"))
    };
    field
}

pub fn valid_minutes(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .filter(|minutes| (0..=MAX_MINUTES).contains(minutes))
}

pub fn minutes_setting(config: &cineo_store::Config) -> Option<i64> {
    match setting_value(config, "unload_after_minutes") {
        None => Some(DEFAULT_MINUTES),
        Some(value) => valid_minutes(&value),
    }
}

pub async fn reload(state: &AppState) -> cineo_store::Config {
    cineo_store::Config::load(Some(state.layout.home.clone()))
}
