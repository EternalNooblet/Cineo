//! The one file-naming rule of a project (`studio_core/naming.py`).
//!
//! The template and the per-page take counters live in `<project>/naming.json`
//! (indent 1, like Python's `json.dumps(..., indent=1)`), so they travel with
//! the folder.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::Local;
use regex::Regex;
use serde_json::{json, Value};

pub const DEFAULT_TEMPLATE: &str = "{project}_{page}_{scene}_{take}_{date}";
pub const TOKENS: &[&str] = &["project", "page", "scene", "take", "date"];
pub const STATE_FILE: &str = "naming.json";
pub const TEMPLATE_MAX: usize = 200;
pub const JOB_NAMES_KEEP: usize = 500;

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct NamingError {
    pub reason_code: String,
    pub message: String,
}

impl NamingError {
    fn new(code: &str, message: &str) -> Self {
        Self {
            reason_code: code.to_string(),
            message: message.to_string(),
        }
    }
}

static LOCK: Mutex<()> = Mutex::new(());

fn unsafe_run() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"[<>:"/\\|?*\x00-\x1f]+"#).expect("unsafe run regex"))
}

fn token_re() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\{([^{}]*)\}").expect("token regex"))
}

fn clean(text: &str) -> String {
    let value = unsafe_run().replace_all(text, "-");
    value.trim().trim_matches('.').trim().to_string()
}

fn token_value(text: &str, fallback: &str) -> String {
    let value = clean(text);
    let value = Regex::new(r"\s+")
        .expect("space regex")
        .replace_all(&value, "-");
    if value.is_empty() {
        fallback.to_string()
    } else {
        value.chars().take(60).collect()
    }
}

pub fn validate_template(template: &str) -> Result<String, NamingError> {
    let template = template.trim();
    if template.is_empty() || template.chars().count() > TEMPLATE_MAX {
        return Err(NamingError::new(
            "name_template_invalid",
            "The file name template is empty or too long.",
        ));
    }
    let stripped = token_re().replace_all(template, "");
    if stripped.chars().any(|ch| {
        matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || (ch as u32) < 32
    }) {
        return Err(NamingError::new(
            "name_template_invalid",
            "The file name template has a character a file name cannot hold.",
        ));
    }
    for token in token_re().captures_iter(template) {
        if !TOKENS.iter().any(|value| *value == &token[1]) {
            return Err(NamingError::new(
                "name_template_invalid",
                &format!("Unknown token {{{}}}.", &token[1]),
            ));
        }
    }
    if !template.contains("{take}") && !template.contains("{date}") {
        return Err(NamingError::new(
            "name_template_not_unique",
            "The template needs {take} or {date} to keep names unique.",
        ));
    }
    Ok(template.to_string())
}

fn reserved(stem: &str) -> bool {
    let upper = stem.to_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    let bytes = upper.as_bytes();
    bytes.len() == 4
        && (upper.starts_with("COM") || upper.starts_with("LPT"))
        && bytes[3].is_ascii_digit()
        && bytes[3] != b'0'
}

pub fn result_name(
    template: &str,
    project: &str,
    page: &str,
    scene: Option<&str>,
    take_counter: u64,
    now: chrono::DateTime<Local>,
    suffix: &str,
) -> Result<String, NamingError> {
    let template = validate_template(template)?;
    let scene = match scene {
        Some(scene) if !scene.is_empty() => token_value(scene, "free"),
        _ => "free".to_string(),
    };
    let mut stem = token_re()
        .replace_all(&template, |captures: &regex::Captures| match &captures[1] {
            "project" => token_value(project, "Project"),
            "page" => token_value(page, "result"),
            "scene" => scene.clone(),
            "take" => take_counter.to_string(),
            "date" => now.format("%Y%m%d-%H%M%S").to_string(),
            _ => String::new(),
        })
        .to_string();
    stem = clean(&stem);
    stem = stem.chars().take(200).collect();
    if stem.is_empty() {
        stem = "result".to_string();
    }
    if reserved(&stem) {
        stem = format!("{stem}-1");
    }
    Ok(format!("{stem}{suffix}"))
}

pub fn typed_name(typed: &str, suffix: &str) -> String {
    let mut stem = clean(typed);
    if !suffix.is_empty() && stem.to_lowercase().ends_with(&suffix.to_lowercase()) {
        stem = clean(&stem[..stem.len() - suffix.len()]);
    }
    let mut stem: String = stem.chars().take(200).collect();
    if stem.is_empty() {
        stem = "result".to_string();
    }
    if reserved(&stem) {
        stem = format!("{stem}-1");
    }
    format!("{stem}{suffix}")
}

fn state_path(project_dir: &Path) -> PathBuf {
    project_dir.join(STATE_FILE)
}

fn read_state(project_dir: &Path) -> Value {
    let path = state_path(project_dir);
    let Ok(metadata) = fs::metadata(&path) else {
        return json!({});
    };
    if !metadata.is_file() || metadata.len() > 256 * 1024 {
        return json!({});
    }
    let Ok(text) = fs::read_to_string(&path) else {
        return json!({});
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return json!({});
    };
    value
}

/// Python's `json.dumps(value, ensure_ascii=False, indent=N)`.
pub fn python_indent(value: &Value, spaces: usize) -> String {
    fn write(value: &Value, depth: usize, spaces: usize, out: &mut String) {
        match value {
            Value::Object(object) => {
                if object.is_empty() {
                    out.push_str("{}");
                    return;
                }
                out.push('{');
                let mut first = true;
                for (key, item) in object {
                    if !first {
                        out.push(',');
                    }
                    first = false;
                    out.push('\n');
                    for _ in 0..(depth + 1) * spaces {
                        out.push(' ');
                    }
                    out.push_str(&serde_json::to_string(key).expect("key"));
                    out.push_str(": ");
                    write(item, depth + 1, spaces, out);
                }
                out.push('\n');
                for _ in 0..depth * spaces {
                    out.push(' ');
                }
                out.push('}');
            }
            Value::Array(items) => {
                if items.is_empty() {
                    out.push_str("[]");
                    return;
                }
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    out.push('\n');
                    for _ in 0..(depth + 1) * spaces {
                        out.push(' ');
                    }
                    write(item, depth + 1, spaces, out);
                }
                out.push('\n');
                for _ in 0..depth * spaces {
                    out.push(' ');
                }
                out.push(']');
            }
            other => out.push_str(&serde_json::to_string(other).expect("scalar")),
        }
    }
    let mut out = String::new();
    write(value, 0, spaces, &mut out);
    out
}

/// Python's `json.dumps(value, ensure_ascii=False, indent=1)`.
pub fn python_indent_one(value: &Value) -> String {
    python_indent(value, 1)
}

fn write_state(project_dir: &Path, state: &Value) -> std::io::Result<()> {
    let path = state_path(project_dir);
    let bytes = python_indent_one(state);
    crate::atomic_write(&path, bytes.as_bytes(), 0o600)
}

pub fn read_template(project_dir: &Path) -> String {
    let state = read_state(project_dir);
    let template = state.get("template").and_then(Value::as_str);
    match template {
        Some(template) if !template.is_empty() => {
            validate_template(template).unwrap_or_else(|_| DEFAULT_TEMPLATE.to_string())
        }
        _ => DEFAULT_TEMPLATE.to_string(),
    }
}

pub fn write_template(project_dir: &Path, template: Option<&str>) -> Result<String, NamingError> {
    let clean = match template {
        None => DEFAULT_TEMPLATE.to_string(),
        Some(template) => validate_template(template)?,
    };
    let _guard = LOCK.lock().expect("naming lock");
    let mut state = read_state(project_dir);
    let object = state.as_object_mut().expect("state object");
    if clean == DEFAULT_TEMPLATE {
        object.remove("template");
    } else {
        object.insert("template".to_string(), Value::String(clean.clone()));
    }
    write_state(project_dir, &state).map_err(|_| {
        NamingError::new(
            "name_template_invalid",
            "The file name template could not be saved.",
        )
    })?;
    Ok(clean)
}

fn existing_takes(folder: Option<&Path>, template: &str, project: &str, page: &str) -> u64 {
    let Some(folder) = folder else {
        return 0;
    };
    if !template.contains("{take}") {
        return 0;
    }
    let project = regex::escape(&token_value(project, "Project"));
    let page = regex::escape(&token_value(page, "result"));
    let mut pattern = String::from("^");
    let mut seen_take = false;
    for piece in Regex::new(r"(\{[a-z]+\})")
        .expect("piece regex")
        .split(template)
    {
        let token = piece
            .strip_prefix('{')
            .and_then(|piece| piece.strip_suffix('}'));
        match token {
            Some("take") => {
                if seen_take {
                    pattern.push_str(r"\d+");
                } else {
                    pattern.push_str(r"(?P<take>\d+)");
                    seen_take = true;
                }
            }
            Some("project") => pattern.push_str(&project),
            Some("page") => pattern.push_str(&page),
            Some("scene") | Some("date") => pattern.push_str(".+?"),
            Some(_) => pattern.push_str(&regex::escape(&clean(piece))),
            None => pattern.push_str(&regex::escape(&clean(piece))),
        }
    }
    pattern.push_str(r"(?: \(\d+\))?(?:\.[A-Za-z0-9]+)?$");
    let Ok(re) = Regex::new(&pattern) else {
        return 0;
    };
    let Ok(entries) = fs::read_dir(folder) else {
        return 0;
    };
    let mut best = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if let Some(captures) = re.captures(name) {
            if let Some(take) = captures.name("take") {
                if let Ok(value) = take.as_str().parse::<u64>() {
                    best = best.max(value);
                }
            }
        }
    }
    best
}

fn next_take(
    folder: Option<&Path>,
    project: &str,
    page: &str,
    template: &str,
    state: &Value,
) -> u64 {
    let stored = state
        .get("takes")
        .and_then(Value::as_object)
        .and_then(|takes| takes.get(page))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    stored.max(existing_takes(folder, template, project, page)) + 1
}

fn free_name(folder: Option<&Path>, name: &str, suffix: &str) -> String {
    let Some(folder) = folder else {
        return name.to_string();
    };
    if !folder.join(name).exists() {
        return name.to_string();
    }
    let stem = if !suffix.is_empty() && name.ends_with(suffix) {
        &name[..name.len() - suffix.len()]
    } else {
        name
    };
    let mut counter = 2;
    loop {
        let candidate = format!("{stem} ({counter}){suffix}");
        if !folder.join(&candidate).exists() {
            return candidate;
        }
        counter += 1;
    }
}

#[allow(clippy::too_many_arguments)]
pub fn name_for(
    project_dir: &Path,
    folder: Option<&Path>,
    project: &str,
    page: &str,
    scene: Option<&str>,
    typed: Option<&str>,
    now: chrono::DateTime<Local>,
    suffix: &str,
) -> String {
    if let Some(typed) = typed.filter(|value| !value.trim().is_empty()) {
        return free_name(folder, &typed_name(typed, suffix), suffix);
    }
    let _guard = LOCK.lock().expect("naming lock");
    let mut state = read_state(project_dir);
    let template = read_template(project_dir);
    let take = next_take(folder, project, page, &template, &state);
    if !state.is_object() {
        state = json!({});
    }
    let object = state.as_object_mut().expect("state object");
    let takes = object.entry("takes").or_insert_with(|| json!({}));
    if !takes.is_object() {
        *takes = json!({});
    }
    takes
        .as_object_mut()
        .expect("takes object")
        .insert(page.to_string(), Value::from(take));
    let _ = write_state(project_dir, &state);
    let name = result_name(&template, project, page, scene, take, now, suffix)
        .unwrap_or_else(|_| format!("result{take}{suffix}"));
    free_name(folder, &name, suffix)
}

#[allow(clippy::too_many_arguments)]
pub fn preview(
    project_dir: &Path,
    folder: Option<&Path>,
    project: &str,
    page: &str,
    scene: Option<&str>,
    now: chrono::DateTime<Local>,
    suffix: &str,
    template: Option<&str>,
) -> String {
    let state = read_state(project_dir);
    let template = match template {
        Some(template) => {
            validate_template(template).unwrap_or_else(|_| DEFAULT_TEMPLATE.to_string())
        }
        None => read_template(project_dir),
    };
    let take = next_take(folder, project, page, &template, &state);
    let name = result_name(&template, project, page, scene, take, now, suffix)
        .unwrap_or_else(|_| format!("result{take}{suffix}"));
    free_name(folder, &name, suffix)
}

pub fn record_job(project_dir: &Path, job_id: &str, name: &str) {
    let _guard = LOCK.lock().expect("naming lock");
    let mut state = read_state(project_dir);
    if !state.is_object() {
        state = json!({});
    }
    let object = state.as_object_mut().expect("state object");
    let jobs = object.entry("jobs").or_insert_with(|| json!({}));
    if !jobs.is_object() {
        *jobs = json!({});
    }
    let jobs = jobs.as_object_mut().expect("jobs object");
    jobs.remove(job_id);
    jobs.insert(job_id.to_string(), Value::String(name.to_string()));
    while jobs.len() > JOB_NAMES_KEEP {
        let first = jobs.keys().next().cloned();
        if let Some(first) = first {
            jobs.remove(&first);
        } else {
            break;
        }
    }
    let _ = write_state(project_dir, &state);
}

pub fn job_names(project_dir: &Path) -> serde_json::Map<String, Value> {
    let state = read_state(project_dir);
    state
        .get("jobs")
        .and_then(Value::as_object)
        .map(|jobs| {
            jobs.iter()
                .filter(|(key, value)| value.is_string() && !key.is_empty())
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect()
        })
        .unwrap_or_default()
}

pub fn public(project_dir: &Path, folder: Option<&Path>, project: &str) -> Value {
    let template = read_template(project_dir);
    let now = Local::now();
    let take = next_take(
        folder,
        project,
        "image",
        &template,
        &read_state(project_dir),
    );
    json!({
        "name_template": template,
        "name_template_default": template == DEFAULT_TEMPLATE,
        "name_example": preview(project_dir, folder, project, "image", None, now, ".png", None),
        "name_tokens": {
            "project": token_value(project, "Project"),
            "page": "image",
            "scene": "free",
            "take": take.to_string(),
            "date": now.format("%Y%m%d-%H%M%S").to_string()
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_follow_the_python_rules() {
        assert_eq!(
            validate_template("{project}_{page}_{scene}_{take}_{date}").unwrap(),
            DEFAULT_TEMPLATE
        );
        assert_eq!(
            validate_template("{project}_{scene}")
                .unwrap_err()
                .reason_code,
            "name_template_not_unique"
        );
        assert_eq!(
            validate_template("{project}_{nope}_{take}")
                .unwrap_err()
                .reason_code,
            "name_template_invalid"
        );
        assert_eq!(
            validate_template("{project}_{take}/x")
                .unwrap_err()
                .reason_code,
            "name_template_invalid"
        );
    }

    #[test]
    fn names_match_the_python_examples() {
        let now = chrono::Local::now();
        let name = result_name(DEFAULT_TEMPLATE, "My Film", "image", None, 3, now, ".png").unwrap();
        assert!(name.starts_with("My-Film_image_free_3_"));
        assert!(name.ends_with(".png"));
        assert_eq!(typed_name("  CON ", ".png"), "CON-1.png");
        assert_eq!(typed_name("My Picture.png", ".png"), "My Picture.png");
    }

    #[test]
    fn template_and_jobs_round_trip_in_indent_one_bytes() {
        let temp = tempfile::tempdir().unwrap();
        write_template(temp.path(), Some("{project}_{take}")).unwrap();
        assert_eq!(read_template(temp.path()), "{project}_{take}");
        let raw = fs::read_to_string(temp.path().join(STATE_FILE)).unwrap();
        assert_eq!(raw, "{\n \"template\": \"{project}_{take}\"\n}");
        record_job(temp.path(), "imgjob_1", "one.png");
        let raw = fs::read_to_string(temp.path().join(STATE_FILE)).unwrap();
        assert!(raw.contains("\n \"jobs\": {\n  \"imgjob_1\": \"one.png\"\n }"));
        assert_eq!(job_names(temp.path())["imgjob_1"], "one.png");
        write_template(temp.path(), None).unwrap();
        assert_eq!(read_template(temp.path()), DEFAULT_TEMPLATE);
    }
}
