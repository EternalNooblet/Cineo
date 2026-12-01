//! LoRA local metadata, preview thumbnails and the on-demand Civitai cache,
//! ported from `core/dashboard/generation/lora_library.py`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use regex::Regex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::AppState;

pub const THUMB_PX: u32 = 320;
const SIDECAR_MAX_BYTES: u64 = 4 * 1024 * 1024;
const PREVIEW_MAX_BYTES: u64 = 16 * 1024 * 1024;
const HEADER_MAX_BYTES: u64 = 8 * 1024 * 1024;
const EXAMPLE_PX: u32 = 640;
const EXAMPLE_MAX: usize = 4;
const TRIGGERS_MAX: usize = 24;
const CIVITAI_API: &str = "https://civitai.com/api/v1/model-versions/by-hash/";
const CIVITAI_MODEL_API: &str = "https://civitai.com/api/v1/models/";
const CIVITAI_MODEL_URL: &str = "https://civitai.com/models/";
const CIVITAI_RECORD_V: i64 = 2;

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct LoraError {
    pub code: String,
    pub message: String,
}

impl LoraError {
    fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
        }
    }
}

pub fn name_ok(name: &str) -> bool {
    let bad = Regex::new(r#"[\\:*?"<>|\x00-\x1f]"#).expect("name regex");
    let len = name.chars().count();
    len > 0
        && len <= 240
        && name.ends_with(".safetensors")
        && !bad.is_match(name)
        && !name.starts_with('/')
        && name
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != ".." && part == part.trim())
}

pub fn lora_file(root: &Path, name: &str) -> Option<PathBuf> {
    if !name_ok(name) {
        return None;
    }
    let path = root.join(name);
    let root = std::fs::canonicalize(root).ok()?;
    let target = std::fs::canonicalize(&path).ok()?;
    if target.starts_with(&root) && target.is_file() {
        Some(target)
    } else {
        None
    }
}

fn read_bounded(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > limit {
        return None;
    }
    std::fs::read(path).ok()
}

fn read_json(path: &Path) -> Option<Value> {
    let data = read_bounded(path, SIDECAR_MAX_BYTES)?;
    serde_json::from_slice(&data).ok()
}

fn plain_text(html: &str, limit: usize) -> String {
    let tag = Regex::new(r"<[^>]+>").expect("tag regex");
    let text = tag.replace_all(html, " ");
    let spaces = Regex::new(r"[ \t]+").expect("space regex");
    let text = spaces.replace_all(&text, " ");
    let breaks = Regex::new(r"\n\s*\n+").expect("break regex");
    breaks
        .replace_all(&text, "\n\n")
        .trim()
        .chars()
        .take(limit)
        .collect()
}

fn words(values: &Value) -> Vec<String> {
    let items: Vec<&str> = match values {
        Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
        Value::String(value) => vec![value.as_str()],
        _ => Vec::new(),
    };
    let mut out = Vec::new();
    for item in &items {
        let parts: Vec<String> = if items.len() == 1 {
            item.split(',').map(ToString::to_string).collect()
        } else {
            vec![item.to_string()]
        };
        for part in parts {
            let word = part.split_whitespace().collect::<Vec<_>>().join(" ");
            let word = word.trim_matches(',').trim();
            if !word.is_empty()
                && word.chars().count() <= 200
                && !out.iter().any(|item| item == word)
            {
                out.push(word.to_string());
            }
        }
    }
    out.truncate(TRIGGERS_MAX);
    out
}

fn metadata_fields(info: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(info) = info.as_object() else {
        return out;
    };
    if let Some(id) = info.get("modelId").and_then(Value::as_i64) {
        out.insert("model_id".to_string(), Value::from(id));
    }
    if let Some(id) = info.get("id").and_then(Value::as_i64) {
        out.insert("version_id".to_string(), Value::from(id));
    }
    if let Some(name) = info
        .get("model")
        .and_then(|model| model.get("name"))
        .and_then(Value::as_str)
    {
        out.insert(
            "model_name".to_string(),
            Value::String(name.chars().take(160).collect()),
        );
    }
    if let Some(name) = info.get("name").and_then(Value::as_str) {
        out.insert(
            "version_name".to_string(),
            Value::String(name.chars().take(120).collect()),
        );
    }
    if let Some(base) = info.get("baseModel").and_then(Value::as_str) {
        out.insert(
            "base_model".to_string(),
            Value::String(base.chars().take(80).collect()),
        );
    }
    let triggers = words(info.get("trainedWords").unwrap_or(&Value::Null));
    if !triggers.is_empty() {
        out.insert("triggers".to_string(), json!(triggers));
    }
    let description = info
        .get("description")
        .or_else(|| info.get("model").and_then(|model| model.get("description")))
        .and_then(Value::as_str)
        .map(|text| plain_text(text, 2000))
        .filter(|text| !text.is_empty());
    if let Some(description) = description {
        out.insert("description".to_string(), Value::String(description));
    }
    out
}

pub fn base_family(value: &str) -> String {
    let text = value.trim();
    if text.is_empty() || matches!(text.to_lowercase().as_str(), "unknown" | "other") {
        return String::new();
    }
    let lower = text.to_lowercase();
    let label = if lower.contains("minimax")
        || lower.contains("mm-h3")
        || lower.contains("mm_h3")
        || (lower
            .split(|ch: char| !ch.is_ascii_alphanumeric())
            .any(|part| part == "h3"))
        || lower.contains("ref2va")
        || lower.contains("fl2va")
    {
        Some("MiniMax H3")
    } else if lower.contains("flux") && lower.contains('3') && lower.contains("klein") {
        Some("FLUX.3 Klein")
    } else if lower.contains("flux") && lower.contains('2') {
        Some("FLUX.2")
    } else if lower.contains("flux") {
        Some("FLUX.1")
    } else if lower.contains("krea") {
        Some("Krea 2")
    } else if lower.contains("anima") {
        Some("Anima")
    } else if lower.contains("qwen-image") || lower.contains("qwen_image") {
        Some("Qwen-Image 2.1")
    } else if lower.contains("ideogram") {
        Some("Ideogram 4")
    } else if lower.contains("wan") && (lower.contains("2.2") || lower.contains("2_2")) {
        Some("Wan 2.2")
    } else if lower.contains("illustrious") {
        Some("Illustrious")
    } else if lower.contains("pony") {
        Some("Pony")
    } else if lower.contains("sdxl")
        || lower.contains("stable-diffusion-xl")
        || lower.contains("sd_xl")
    {
        Some("SDXL")
    } else if lower.contains("sd 1.5")
        || lower.contains("sd15")
        || lower.contains("stable-diffusion-v1")
    {
        Some("SD 1.5")
    } else {
        None
    };
    if let Some(label) = label {
        return label.to_string();
    }
    Regex::new(r"(?i)/lora$")
        .map(|regex| regex.replace(text, "").replace('_', " "))
        .unwrap_or_else(|_| text.to_string())
        .chars()
        .take(80)
        .collect()
}

fn preview_file(path: &Path) -> Option<PathBuf> {
    let stem = path.with_extension("");
    for suffix in [
        ".preview.png",
        ".preview.jpg",
        ".preview.jpeg",
        ".preview.webp",
        ".png",
        ".jpg",
        ".jpeg",
        ".webp",
    ] {
        let candidate = PathBuf::from(format!("{}{suffix}", stem.to_string_lossy()));
        if candidate.is_file() && !candidate.is_symlink() {
            return Some(candidate);
        }
    }
    None
}

fn safetensors_metadata(path: &Path) -> Map<String, Value> {
    let Ok(mut file) = std::fs::File::open(path) else {
        return Map::new();
    };
    use std::io::Read as _;
    let mut head = [0_u8; 8];
    if file.read_exact(&mut head).is_err() {
        return Map::new();
    }
    let length = u64::from_le_bytes(head);
    if !(2..=HEADER_MAX_BYTES).contains(&length) {
        return Map::new();
    }
    let mut raw = vec![0_u8; length as usize];
    if file.read_exact(&mut raw).is_err() {
        return Map::new();
    }
    let Ok(header) = serde_json::from_slice::<Value>(&raw) else {
        return Map::new();
    };
    header
        .get("__metadata__")
        .and_then(Value::as_object)
        .map(|meta| {
            meta.iter()
                .filter(|(_, value)| value.is_string())
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect()
        })
        .unwrap_or_default()
}

fn top_tags(meta: &Map<String, Value>, count: usize) -> Vec<String> {
    let Some(freq) = meta
        .get("ss_tag_frequency")
        .and_then(Value::as_str)
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
    else {
        return Vec::new();
    };
    let mut totals: HashMap<String, i64> = HashMap::new();
    if let Some(buckets) = freq.as_object() {
        for bucket in buckets.values().filter_map(Value::as_object) {
            for (tag, number) in bucket {
                if let Some(number) = number.as_i64() {
                    *totals.entry(tag.trim().to_string()).or_default() += number;
                }
            }
        }
    }
    let mut tags: Vec<(String, i64)> = totals
        .into_iter()
        .filter(|(tag, _)| !tag.is_empty())
        .collect();
    tags.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
    tags.into_iter().take(count).map(|(tag, _)| tag).collect()
}

pub fn local_info(path: &Path) -> Value {
    let mut info = Map::new();
    info.insert("triggers".to_string(), json!([]));
    info.insert("base_model".to_string(), Value::String(String::new()));
    info.insert("sources".to_string(), json!([]));
    let stem = path.with_extension("");
    let sidecars = [
        (
            PathBuf::from(format!("{}.civitai.info", stem.to_string_lossy())),
            "civitai.info",
        ),
        (
            PathBuf::from(format!("{}.metadata.json", stem.to_string_lossy())),
            "metadata.json",
        ),
        (
            PathBuf::from(format!("{}.rgthree-info.json", path.to_string_lossy())),
            "rgthree-info.json",
        ),
        (
            PathBuf::from(format!("{}.json", stem.to_string_lossy())),
            "json",
        ),
    ];
    let values: Vec<Option<Value>> = sidecars.iter().map(|(path, _)| read_json(path)).collect();
    let mut sources: Vec<String> = Vec::new();
    if let Some(civitai) = values[0].as_ref().and_then(Value::as_object) {
        sources.push(sidecars[0].1.to_string());
        for (key, value) in metadata_fields(&Value::Object(civitai.clone())) {
            info.entry(key).or_insert(value);
        }
    }
    if let Some(manager) = values[1].as_ref().and_then(Value::as_object) {
        sources.push(sidecars[1].1.to_string());
        if let Some(nested) = manager.get("civitai").and_then(Value::as_object) {
            let nested = metadata_fields(&Value::Object(nested.clone()));
            for (key, value) in nested {
                if key != "triggers" && !info.contains_key(&key) {
                    info.insert(key, value);
                }
            }
            if info
                .get("triggers")
                .and_then(Value::as_array)
                .is_none_or(|items| items.is_empty())
            {
                if let Some(triggers) = nested_triggers(manager) {
                    info.insert("triggers".to_string(), json!(triggers));
                }
            }
        }
        if info
            .get("base_model")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        {
            if let Some(base) = manager.get("base_model").and_then(Value::as_str) {
                info.insert(
                    "base_model".to_string(),
                    Value::String(base.chars().take(80).collect()),
                );
            }
        }
        if !info.contains_key("model_name") {
            if let Some(name) = manager.get("model_name").and_then(Value::as_str) {
                info.insert(
                    "model_name".to_string(),
                    Value::String(name.chars().take(160).collect()),
                );
            }
        }
    }
    if let Some(rgthree) = values[2].as_ref().and_then(Value::as_object) {
        sources.push(sidecars[2].1.to_string());
        if info
            .get("triggers")
            .and_then(Value::as_array)
            .is_none_or(|items| items.is_empty())
        {
            let words_value: Vec<Value> = rgthree
                .get("trainedWords")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|item| {
                    item.get("word")
                        .filter(|word| word.is_string())
                        .cloned()
                        .unwrap_or_else(|| item.clone())
                })
                .collect();
            let triggers = words(&Value::Array(words_value));
            if !triggers.is_empty() {
                info.insert("triggers".to_string(), json!(triggers));
            }
        }
        if info
            .get("base_model")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        {
            if let Some(base) = rgthree.get("baseModel").and_then(Value::as_str) {
                info.insert(
                    "base_model".to_string(),
                    Value::String(base.chars().take(80).collect()),
                );
            }
        }
        if !info.contains_key("model_name") {
            if let Some(name) = rgthree.get("name").and_then(Value::as_str) {
                info.insert(
                    "model_name".to_string(),
                    Value::String(name.chars().take(160).collect()),
                );
            }
        }
        for (key, source) in [("model_id", "modelId"), ("version_id", "versionId")] {
            if !info.contains_key(key) {
                if let Some(value) = rgthree.get(source).and_then(Value::as_i64) {
                    info.insert(key.to_string(), Value::from(value));
                }
            }
        }
    }
    if let Some(a1111) = values[3].as_ref().and_then(Value::as_object) {
        if a1111.contains_key("activation text")
            || a1111.contains_key("sd version")
            || a1111.contains_key("preferred weight")
        {
            sources.push(sidecars[3].1.to_string());
            if info
                .get("triggers")
                .and_then(Value::as_array)
                .is_none_or(|items| items.is_empty())
            {
                let triggers = words(a1111.get("activation text").unwrap_or(&Value::Null));
                if !triggers.is_empty() {
                    info.insert("triggers".to_string(), json!(triggers));
                }
            }
            if info
                .get("base_model")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
            {
                if let Some(base) = a1111.get("sd version").and_then(Value::as_str) {
                    if !matches!(base, "Unknown" | "") {
                        info.insert(
                            "base_model".to_string(),
                            Value::String(base.chars().take(80).collect()),
                        );
                    }
                }
            }
            if let Some(weight) = a1111.get("preferred weight").and_then(Value::as_f64) {
                if weight > 0.0 && weight <= 2.0 {
                    info.insert("strength".to_string(), json!(weight));
                }
            }
        }
    }
    let meta = safetensors_metadata(path);
    if !meta.is_empty() {
        sources.push("safetensors".to_string());
        if info
            .get("triggers")
            .and_then(Value::as_array)
            .is_none_or(|items| items.is_empty())
        {
            let triggers = words(meta.get("modelspec.trigger_phrase").unwrap_or(&Value::Null));
            if !triggers.is_empty() {
                info.insert("triggers".to_string(), json!(triggers));
            } else {
                let tags = top_tags(&meta, 8);
                if !tags.is_empty() {
                    info.insert("tags".to_string(), json!(tags));
                }
            }
        }
        if info
            .get("base_model")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        {
            for key in [
                "modelspec.architecture",
                "base_model",
                "ss_base_model_version",
                "ss_sd_model_name",
            ] {
                if let Some(value) = meta.get(key).and_then(Value::as_str) {
                    info.insert(
                        "base_model".to_string(),
                        Value::String(value.chars().take(80).collect()),
                    );
                    break;
                }
            }
        }
        if !info.contains_key("model_name") {
            if let Some(title) = meta.get("modelspec.title").and_then(Value::as_str) {
                info.insert(
                    "model_name".to_string(),
                    Value::String(title.chars().take(160).collect()),
                );
            }
        }
    }
    let base = info.get("base_model").and_then(Value::as_str).unwrap_or("");
    let family = base_family(base);
    info.insert(
        "base_model".to_string(),
        Value::String(if family.is_empty() {
            base_family(
                &path
                    .parent()
                    .map(|parent| parent.to_string_lossy().to_string())
                    .unwrap_or_default(),
            )
        } else {
            family
        }),
    );
    if info
        .get("base_model")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
    {
        let text = format!(
            "{} {}",
            path.parent()
                .and_then(|parent| parent.file_name())
                .and_then(|name| name.to_str())
                .unwrap_or(""),
            path.file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("")
        );
        let family = base_family(&text);
        if !family.is_empty() {
            info.insert("base_model".to_string(), Value::String(family));
        }
    }
    info.insert(
        "has_preview".to_string(),
        Value::Bool(preview_file(path).is_some()),
    );
    info.insert("sources".to_string(), json!(sources));
    Value::Object(info)
}

fn nested_triggers(manager: &Map<String, Value>) -> Option<Vec<String>> {
    manager
        .get("civitai")
        .and_then(|civitai| civitai.get("trainedWords"))
        .map(words)
        .filter(|items| !items.is_empty())
        .or_else(|| {
            manager
                .get("trained_words")
                .or_else(|| manager.get("trainedWords"))
                .map(words)
                .filter(|items| !items.is_empty())
        })
}

pub struct LoraLibrary {
    root: Option<PathBuf>,
    cache: Arc<Mutex<HashMap<String, Value>>>,
}

impl LoraLibrary {
    pub fn open(state: &AppState) -> Self {
        let root =
            cineo_store::roots::state_root(&state.layout.home.join("plugin-data"), "lora-library")
                .ok()
                .map(|root| root.join("lora-library"));
        Self {
            root,
            cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn read(&self, name: &str, limit: u64) -> Option<Vec<u8>> {
        read_bounded(&self.root.as_ref()?.join(name), limit)
    }

    fn write(&self, name: &str, data: &[u8]) {
        let Some(root) = &self.root else {
            return;
        };
        if name.contains('/') || name.contains('\\') || name.starts_with('.') {
            return;
        }
        let _ = std::fs::create_dir_all(root);
        let _ = cineo_store::atomic_write(&root.join(name), data, 0o600);
    }

    pub fn local(&self, path: &Path) -> Value {
        let key = path.to_string_lossy().to_string();
        if let Some(value) = self.cache.lock().expect("lora cache").get(&key) {
            return value.clone();
        }
        let value = local_info(path);
        self.cache
            .lock()
            .expect("lora cache")
            .insert(key, value.clone());
        value
    }

    fn hash_table(&self) -> HashMap<String, String> {
        let mut table = HashMap::new();
        if let Some(raw) = self.read("hashes.json", 4 * 1024 * 1024) {
            if let Ok(Value::Array(rows)) = serde_json::from_slice::<Value>(&raw) {
                for row in rows {
                    let Some(row) = row.as_array() else {
                        continue;
                    };
                    if row.len() == 4 {
                        if let (Some(path), Some(digest)) = (row[0].as_str(), row[3].as_str()) {
                            if digest.len() == 64
                                && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
                            {
                                table.insert(path.to_string(), digest.to_string());
                            }
                        }
                    }
                }
            }
        }
        table
    }

    pub fn sha256(&self, path: &Path) -> Option<String> {
        let key = path.to_string_lossy().to_string();
        if let Some(digest) = self.hash_table().get(&key) {
            return Some(digest.clone());
        }
        let mut file = std::fs::File::open(path).ok()?;
        let mut digest = Sha256::new();
        std::io::copy(&mut file, &mut digest).ok()?;
        let value = hex::encode(digest.finalize());
        let mut table = self.hash_table();
        table.insert(key, value.clone());
        let rows: Vec<Value> = table
            .into_iter()
            .map(|(path, digest)| json!([path, 0, 0, digest]))
            .collect();
        if let Ok(bytes) = serde_json::to_vec(&Value::Array(rows)) {
            self.write("hashes.json", &bytes);
        }
        Some(value)
    }

    pub fn civitai_cached(&self, path: &Path) -> Option<Value> {
        let digest = self.sha256(path)?;
        let value: Value =
            serde_json::from_slice(&self.read(&format!("{digest}.json"), 1024 * 1024)?).ok()?;
        if value.get("sha256").and_then(Value::as_str) != Some(digest.as_str()) {
            return None;
        }
        Some(value)
    }

    pub async fn fetch_civitai(&self, path: &Path) -> Result<Value, LoraError> {
        let digest = self
            .sha256(path)
            .ok_or_else(|| LoraError::new("lora_unreadable", "This LoRA file could not be read"))?;
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(12))
            .redirect(reqwest::redirect::Policy::limited(3))
            .build()
            .map_err(|_| LoraError::new("civitai_unavailable", "Civitai is not reachable"))?;
        let response = client
            .get(format!("{CIVITAI_API}{digest}"))
            .header(reqwest::header::USER_AGENT, "film-suite-lora-browser/1")
            .send()
            .await
            .map_err(|_| LoraError::new("civitai_unavailable", "Civitai is not reachable"))?;
        if response.status().as_u16() == 404 {
            let record = json!({"sha256": digest, "found": false, "fetched_at": now()});
            self.write(
                &format!("{digest}.json"),
                &serde_json::to_vec(&record).unwrap_or_default(),
            );
            return Ok(record);
        }
        if !response.status().is_success() {
            return Err(LoraError::new(
                "civitai_unavailable",
                "Civitai did not answer",
            ));
        }
        let body: Value = response.json().await.map_err(|_| {
            LoraError::new("civitai_unavailable", "Civitai sent an unreadable answer")
        })?;
        let mut record = Map::new();
        record.insert("sha256".to_string(), Value::String(digest.clone()));
        record.insert("found".to_string(), Value::Bool(true));
        record.insert("v".to_string(), Value::from(CIVITAI_RECORD_V));
        record.insert("fetched_at".to_string(), Value::from(now()));
        for (key, value) in metadata_fields(&body) {
            record.insert(key, value);
        }
        if let Some(base) = record.get("base_model").and_then(Value::as_str) {
            let family = base_family(base);
            if !family.is_empty() {
                record.insert("base_model".to_string(), Value::String(family));
            }
        }
        if record.get("description").is_none() {
            if let Some(model_id) = record.get("model_id").and_then(Value::as_i64) {
                if let Ok(response) = client
                    .get(format!("{CIVITAI_MODEL_API}{model_id}"))
                    .send()
                    .await
                {
                    if let Ok(model) = response.json::<Value>().await {
                        if let Some(text) = model.get("description").and_then(Value::as_str) {
                            let text = plain_text(text, 2000);
                            if !text.is_empty() {
                                record.insert("description".to_string(), Value::String(text));
                            }
                        }
                    }
                }
            }
        }
        let mut examples = Vec::new();
        let width_regex = Regex::new(r"/(?:width|original)=[^/]+/").expect("width regex");
        if let Some(images) = body.get("images").and_then(Value::as_array) {
            for image in images {
                if examples.len() >= EXAMPLE_MAX {
                    break;
                }
                if image.get("type").and_then(Value::as_str).unwrap_or("image") != "image" {
                    continue;
                }
                let Some(url) = image.get("url").and_then(Value::as_str) else {
                    continue;
                };
                let url = width_regex
                    .replace(url, format!("/width={EXAMPLE_PX}/"))
                    .to_string();
                let Some(bytes) = self.fetch_image(&client, &url).await else {
                    continue;
                };
                let index = examples.len();
                self.write(&format!("{digest}-{index}.img"), &bytes);
                let meta = image.get("meta").unwrap_or(&Value::Null);
                examples.push(json!({
                    "index": index,
                    "prompt": meta.get("prompt").and_then(Value::as_str).unwrap_or("").chars().take(2000).collect::<String>(),
                    "width": image.get("width"),
                    "height": image.get("height")
                }));
            }
        }
        record.insert("examples".to_string(), Value::Array(examples));
        let value = Value::Object(record);
        self.write(
            &format!("{digest}.json"),
            &serde_json::to_vec(&value).unwrap_or_default(),
        );
        Ok(value)
    }

    async fn fetch_image(&self, client: &reqwest::Client, url: &str) -> Option<Vec<u8>> {
        let parsed = reqwest::Url::parse(url).ok()?;
        if parsed.scheme() != "https" {
            return None;
        }
        let host = parsed.host_str()?.to_lowercase();
        if !(host == "civitai.com"
            || host == "image.civitai.com"
            || host == "imagecache.civitai.com"
            || host.ends_with(".civitai.com"))
        {
            return None;
        }
        let response = client.get(parsed).send().await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        let bytes = response.bytes().await.ok()?.to_vec();
        let small = cineo_media::thumbnail_bytes(&bytes, EXAMPLE_PX, 82)?;
        (small.len() <= 512 * 1024).then_some(small)
    }

    pub fn example_data_url(&self, digest: &str, index: usize) -> Option<String> {
        if digest.len() != 64 || index >= EXAMPLE_MAX {
            return None;
        }
        let bytes = self.read(&format!("{digest}-{index}.img"), 512 * 1024)?;
        Some(data_url(&bytes))
    }

    pub fn thumb(&self, path: &Path) -> Option<String> {
        if let Some(preview) = preview_file(path) {
            let bytes = read_bounded(&preview, PREVIEW_MAX_BYTES)?;
            if let Some(small) = cineo_media::thumbnail_bytes(&bytes, THUMB_PX, 82) {
                if small.len() <= 512 * 1024 {
                    return Some(data_url(&small));
                }
            }
        }
        let record = self.civitai_cached(path)?;
        let digest = record.get("sha256").and_then(Value::as_str)?;
        let index = record
            .get("examples")
            .and_then(Value::as_array)
            .and_then(|examples| examples.first())
            .and_then(|example| example.get("index"))
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        self.example_data_url(digest, index)
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn data_url(bytes: &[u8]) -> String {
    let mime = if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        "image/jpeg"
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        "image/webp"
    } else {
        "image/png"
    };
    format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}

pub fn civitai_state(record: Option<&Value>) -> &'static str {
    match record {
        None => "none",
        Some(record) if record.get("found").and_then(Value::as_bool) != Some(true) => "not_found",
        Some(record) if record.get("v").and_then(Value::as_i64) == Some(CIVITAI_RECORD_V) => {
            "found"
        }
        Some(_) => "none",
    }
}

pub fn civitai_link(record: Option<&Value>, local: &Value) -> Option<String> {
    let source = record
        .filter(|record| record.get("found").and_then(Value::as_bool) == Some(true))
        .unwrap_or(local);
    let model_id = source.get("model_id").and_then(Value::as_i64)?;
    let version = source.get("version_id").and_then(Value::as_i64);
    Some(format!(
        "{CIVITAI_MODEL_URL}{model_id}{}",
        version
            .map(|version| format!("?modelVersionId={version}"))
            .unwrap_or_default()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_relative_safetensors() {
        assert!(name_ok("krea2/style.safetensors"));
        assert!(!name_ok("../escape.safetensors"));
        assert!(!name_ok("C:/x.safetensors"));
        assert!(!name_ok("plain.ckpt"));
    }

    #[test]
    fn families_match_the_reference_labels() {
        assert_eq!(base_family("MiniMax-H3/lora"), "MiniMax H3");
        assert_eq!(base_family("krea2/lora"), "Krea 2");
        assert_eq!(base_family("FLUX.2 Klein"), "FLUX.2");
        assert_eq!(base_family("SDXL"), "SDXL");
        assert_eq!(base_family("unknown"), "");
    }

    #[test]
    fn local_metadata_reads_a_safetensors_header() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("style.safetensors");
        let meta = r#"{"__metadata__":{"modelspec.trigger_phrase":"mara","modelspec.architecture":"krea2/lora"}}"#;
        let mut bytes = (meta.len() as u64).to_le_bytes().to_vec();
        bytes.extend_from_slice(meta.as_bytes());
        std::fs::write(&path, bytes).unwrap();
        let info = local_info(&path);
        assert_eq!(info["triggers"][0], "mara");
        assert_eq!(info["base_model"], "Krea 2");
        assert_eq!(info["sources"][0], "safetensors");
        assert_eq!(info["has_preview"], false);
    }
}
