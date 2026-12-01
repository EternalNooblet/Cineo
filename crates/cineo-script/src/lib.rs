#![allow(clippy::result_large_err)]

//! A Rust port of the `studio.script/1` Fountain round trip.
//!
//! The writer matches the Python Fountain shape: title page, ID notes, act
//! breaks, scene synopsis, omitted scenes and the aside boneyard. The parser
//! reads that shape back so a whole-script save can preserve scene IDs.

use std::sync::OnceLock;

use rand::RngCore;
use regex::Regex;
use serde_json::{json, Map, Value};

const TWO_SPACES: &str = "  ";

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct ScriptError {
    pub code: String,
    pub message: String,
}

impl ScriptError {
    fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleEntry {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone)]
pub struct ParsedScene {
    pub id: Option<String>,
    pub text: String,
    pub synopsis: String,
    pub number: Option<String>,
    pub omitted: bool,
}

#[derive(Debug, Clone)]
pub struct ParsedBreak {
    pub id: Option<String>,
    pub title: String,
    pub level: Option<u8>,
}

#[derive(Debug, Clone)]
pub enum ParsedItem {
    Scene(ParsedScene),
    Break(ParsedBreak),
}

#[derive(Debug, Clone)]
pub struct Parsed {
    pub title_page: Vec<TitleEntry>,
    pub items: Vec<ParsedItem>,
    pub aside: Vec<ParsedScene>,
}

fn heading_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?i:int|ext|est|int\.?/ext|i/e)[. ]").expect("heading regex"))
}

fn id_line_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\s*\[\[\s*((?:s|a)-[0-9a-f]{8})\s*\]\]\s*$").expect("id regex"))
}

fn title_key_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^([A-Za-z][A-Za-z0-9 _-]{0,39}):(.*)$").expect("title regex"))
}

fn omitted_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\.?OMITTED(?:\s+#([^#\s]+)#)?\s*$").expect("omitted regex"))
}

fn shot_note_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\s*\[\[\s*shot\s+(sh-[0-9a-f]{8})\s*\]\]\s*$").expect("shot note")
    })
}

fn shot_prefix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?:ANGLE ON|ANGLE|CLOSE ON|CLOSE UP|CLOSE-UP|CLOSEUP|EXTREME CLOSE|ECU|CU|INSERT|POV|WIDE ON|WIDE SHOT|WIDE|MEDIUM SHOT|MEDIUM|TWO SHOT|ESTABLISHING|AERIAL|BACK TO|REVERSE ON|REVERSE|TRACKING|OVER THE SHOULDER|OTS|SERIES OF SHOTS|MONTAGE|ON )\b").expect("shot prefix"))
}

fn section_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(#+)\s*(.*?)\s*$").expect("section regex"))
}

fn number_in_heading_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s+#([^#\s]+)#\s*$").expect("number in heading"))
}

pub fn is_heading_line(line: &str) -> bool {
    let stripped = line.trim();
    if stripped.starts_with('.') && !stripped.starts_with("..") && stripped.len() > 1 {
        return true;
    }
    heading_re().is_match(stripped)
}

pub fn is_kept_blank(line: &str) -> bool {
    line.len() >= 2 && line.chars().all(|ch| ch == ' ') && !line.contains('\t')
}

fn normalize(text: &str) -> String {
    text.trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n")
}

fn split_boneyard(lines: &[String]) -> (Vec<String>, Vec<Vec<String>>) {
    let mut main = Vec::new();
    let mut bones = Vec::new();
    let mut current: Option<Vec<String>> = None;
    for line in lines {
        if let Some(bone) = current.as_mut() {
            if let Some(end) = line.find("*/") {
                bone.push(line[..end].to_string());
                bones.push(current.take().unwrap_or_default());
            } else {
                bone.push(line.clone());
            }
            continue;
        }
        if let Some(at) = line.find("/*") {
            let before = &line[..at];
            if !before.trim().is_empty() {
                main.push(before.to_string());
            }
            let rest = &line[at + 2..];
            if rest.find("*/").is_some() {
                // An inline boneyard is a dropped comment, not an aside.
                continue;
            }
            current = Some(vec![rest.to_string()]);
            continue;
        }
        main.push(line.clone());
    }
    if let Some(bone) = current {
        bones.push(bone);
    }
    (main, bones)
}

fn title_page(lines: &[String]) -> (Vec<TitleEntry>, usize) {
    let mut start = 0;
    while start < lines.len() && lines[start].trim().is_empty() {
        start += 1;
    }
    if start >= lines.len() {
        return (Vec::new(), 0);
    }
    let first = lines[start].as_str();
    if title_key_re().captures(first).is_none() {
        return (Vec::new(), 0);
    }
    if is_heading_line(first) {
        return (Vec::new(), 0);
    }
    let mut entries: Vec<TitleEntry> = Vec::new();
    let mut index = start;
    while index < lines.len() && !lines[index].trim().is_empty() {
        let line = &lines[index];
        if let Some(captures) = title_key_re().captures(line) {
            if !line.starts_with([' ', '\t']) {
                let key = captures
                    .get(1)
                    .map(|m| m.as_str().trim().to_string())
                    .unwrap_or_default();
                let value = captures
                    .get(2)
                    .map(|m| m.as_str().trim().to_string())
                    .unwrap_or_default();
                entries.push(TitleEntry { key, value });
            } else if let Some(last) = entries.last_mut() {
                if !last.value.is_empty() {
                    last.value.push('\n');
                }
                last.value.push_str(line.trim());
            } else {
                return (Vec::new(), 0);
            }
        } else if line.starts_with([' ', '\t']) {
            if let Some(last) = entries.last_mut() {
                if !last.value.is_empty() {
                    last.value.push('\n');
                }
                last.value.push_str(line.trim());
            } else {
                return (Vec::new(), 0);
            }
        } else {
            return (Vec::new(), 0);
        }
        index += 1;
    }
    (entries, index)
}

fn sync_scene(items: &mut [ParsedItem], current: &mut Option<ParsedScene>) {
    if let Some(scene) = current.take() {
        if let Some(ParsedItem::Scene(last)) = items.last_mut() {
            *last = scene;
        }
    }
}

fn validate_scene_id(scene: &mut ParsedScene) {
    if let Some(id) = &scene.id {
        let valid = id.len() == 10
            && (id.starts_with("s-") || id.starts_with("a-"))
            && id[2..].chars().all(|ch| ch.is_ascii_hexdigit());
        if !valid {
            scene.id = None;
        }
    }
}

fn scenes(lines: &[String], allow_breaks: bool) -> Vec<ParsedItem> {
    let mut items: Vec<ParsedItem> = Vec::new();
    let mut current: Option<ParsedScene> = None;
    let mut pending_id: Option<String> = None;
    let mut pending_synopsis: Vec<String> = Vec::new();
    let mut previous_blank = true;

    for raw in lines {
        let line = if is_kept_blank(raw) && current.is_some() {
            TWO_SPACES.to_string()
        } else {
            raw.trim_end().to_string()
        };
        let stripped = line.trim().to_string();
        if let Some(captures) = id_line_re().captures(&line) {
            sync_scene(&mut items, &mut current);
            pending_id = captures.get(1).map(|m| m.as_str().to_string());
            previous_blank = true;
            continue;
        }
        if stripped.starts_with('#') && !is_heading_line(&stripped) {
            sync_scene(&mut items, &mut current);
            if let Some(captures) = section_re().captures(&stripped) {
                let level = captures.get(1).map(|m| m.as_str().len()).unwrap_or(1) as u8;
                let title = captures
                    .get(2)
                    .map(|m| m.as_str().to_string())
                    .unwrap_or_default();
                if allow_breaks && !title.is_empty() {
                    items.push(ParsedItem::Break(ParsedBreak {
                        id: pending_id.take(),
                        title: title.chars().take(120).collect(),
                        level: (level > 1).then_some(level.min(6)),
                    }));
                }
                previous_blank = true;
                continue;
            }
        }
        if stripped.starts_with('=') && !stripped.starts_with("===") {
            let text = stripped[1..].trim().to_string();
            if let Some(scene) = current.as_mut() {
                if !scene.omitted && scene.text.lines().skip(1).all(|l| l.trim().is_empty()) {
                    if let Some(first) = scene.text.lines().next() {
                        scene.text = first.to_string();
                    }
                    scene.synopsis = if scene.synopsis.is_empty() {
                        text
                    } else {
                        format!("{}\n{}", scene.synopsis, text)
                    };
                    continue;
                }
            }
            pending_synopsis.push(text);
            continue;
        }
        if previous_blank {
            if let Some(captures) = omitted_re().captures(&stripped) {
                sync_scene(&mut items, &mut current);
                let scene = ParsedScene {
                    id: pending_id.take(),
                    text: String::new(),
                    synopsis: pending_synopsis.join("\n").trim_matches('\n').to_string(),
                    number: captures.get(1).map(|m| m.as_str().to_string()),
                    omitted: true,
                };
                pending_synopsis.clear();
                items.push(ParsedItem::Scene(scene.clone()));
                current = Some(scene);
                previous_blank = false;
                continue;
            }
            if !stripped.is_empty() && is_heading_line(&stripped) {
                sync_scene(&mut items, &mut current);
                let mut heading = stripped.clone();
                let mut number = None;
                if let Some(captures) = number_in_heading_re().captures(&heading) {
                    number = captures.get(1).map(|m| m.as_str().to_string());
                    heading = number_in_heading_re().replace(&heading, "").to_string();
                }
                let scene = ParsedScene {
                    id: pending_id.take(),
                    text: heading.trim_end().to_string(),
                    synopsis: pending_synopsis.join("\n").trim_matches('\n').to_string(),
                    number,
                    omitted: false,
                };
                pending_synopsis.clear();
                items.push(ParsedItem::Scene(scene.clone()));
                current = Some(scene);
                previous_blank = false;
                continue;
            }
        }
        if current.is_none() {
            if stripped.is_empty() {
                previous_blank = true;
                continue;
            }
            sync_scene(&mut items, &mut current);
            let scene = ParsedScene {
                id: pending_id.take(),
                text: String::new(),
                synopsis: pending_synopsis.join("\n").trim_matches('\n').to_string(),
                number: None,
                omitted: false,
            };
            pending_synopsis.clear();
            items.push(ParsedItem::Scene(scene.clone()));
            current = Some(scene);
        }
        if let Some(scene) = current.as_mut() {
            if !scene.text.is_empty() {
                scene.text.push('\n');
            }
            scene.text.push_str(&line);
        }
        previous_blank = stripped.is_empty() && line != TWO_SPACES;
    }

    sync_scene(&mut items, &mut current);
    for item in &mut items {
        if let ParsedItem::Scene(scene) = item {
            let lines: Vec<&str> = scene.text.lines().collect();
            let start = lines
                .iter()
                .position(|line| !line.trim().is_empty())
                .unwrap_or(0);
            let end = lines
                .iter()
                .rposition(|line| !line.trim().is_empty())
                .map(|i| i + 1)
                .unwrap_or(0);
            scene.text = if start < end {
                lines[start..end].join("\n")
            } else {
                String::new()
            };
            scene.synopsis = scene.synopsis.trim_matches('\n').to_string();
            if let Some(number) = &scene.number {
                if number.len() > 8
                    || !number
                        .chars()
                        .all(|ch| ch.is_ascii_digit() || ch.is_ascii_uppercase())
                {
                    scene.number = None;
                }
            }
        }
    }
    items
}

pub fn parse(text: &str) -> Parsed {
    let normalized = normalize(text);
    let lines: Vec<String> = normalized.split('\n').map(ToString::to_string).collect();
    let (title_page, after) = title_page(&lines);
    let (main, bones) = split_boneyard(&lines[after..]);
    let items = scenes(&main, true);
    let mut aside = Vec::new();
    for bone in bones {
        for item in scenes(&bone, false) {
            if let ParsedItem::Scene(scene) = item {
                if !scene.text.is_empty() || !scene.synopsis.is_empty() || scene.omitted {
                    aside.push(scene);
                }
            }
        }
    }
    let mut parsed = Parsed {
        title_page,
        items,
        aside,
    };
    for item in &mut parsed.items {
        if let ParsedItem::Scene(scene) = item {
            validate_scene_id(scene);
        }
    }
    for scene in &mut parsed.aside {
        validate_scene_id(scene);
    }

    parsed
}

pub fn write_fountain(state: &Value, ids: bool) -> String {
    let scenes = state
        .get("scenes")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let order = state
        .get("order")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut parts: Vec<Vec<String>> = Vec::new();
    if let Some(title) = state.get("title_page").and_then(Value::as_array) {
        let mut lines = Vec::new();
        for entry in title {
            let key = entry.get("key").and_then(Value::as_str).unwrap_or("");
            let value = entry.get("value").and_then(Value::as_str).unwrap_or("");
            if value.contains('\n') {
                lines.push(format!("{key}:"));
                lines.extend(value.split('\n').map(|part| format!("   {part}")));
            } else {
                lines.push(format!("{key}: {value}"));
            }
        }
        parts.push(lines);
    }
    for item in &order {
        if let Some(id) = item.as_str() {
            let Some(scene) = scenes.get(id).and_then(Value::as_object) else {
                continue;
            };
            let mut lines = Vec::new();
            if ids {
                lines.push(format!("[[{id}]]"));
            }
            let omitted = scene
                .get("omitted")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if omitted {
                lines.push(".OMITTED".to_string());
            } else {
                let text = scene.get("text").and_then(Value::as_str).unwrap_or("");
                let synopsis = scene.get("synopsis").and_then(Value::as_str).unwrap_or("");
                let number = scene.get("number").and_then(Value::as_str);
                let show_number = ids
                    || state
                        .get("numbers_locked")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                let mut text_lines: Vec<String> = text.lines().map(ToString::to_string).collect();
                let shots: Vec<String> = scene
                    .get("shots")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(Value::as_str)
                            .map(ToString::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                if !shots.is_empty() {
                    for (index, id) in shot_line_indices(text).into_iter().zip(shots.iter()) {
                        if let Some(line) = text_lines.get_mut(index) {
                            line.push_str(&format!(" [[shot {id}]]"));
                        }
                    }
                }
                if let (Some(number), true, Some(first)) =
                    (number, show_number, text_lines.first_mut())
                {
                    if is_heading_line(first) {
                        first.push_str(&format!(" #{number}#"));
                    }
                }
                if !synopsis.is_empty() {
                    let syn: Vec<String> = synopsis
                        .lines()
                        .map(|line| {
                            if line.is_empty() {
                                "=".to_string()
                            } else {
                                format!("= {line}")
                            }
                        })
                        .collect();
                    let heading = text_lines
                        .first()
                        .map(|line| is_heading_line(line))
                        .unwrap_or(false);
                    if heading {
                        text_lines.splice(1..1, std::iter::once(String::new()).chain(syn));
                    } else {
                        text_lines = syn
                            .into_iter()
                            .chain(std::iter::once(String::new()))
                            .chain(text_lines)
                            .collect();
                    }
                }
                lines.extend(text_lines);
            }
            parts.push(lines);
        } else if let Some(entry) = item.as_object() {
            let mut lines = Vec::new();
            if ids {
                if let Some(id) = entry.get("id").and_then(Value::as_str) {
                    lines.push(format!("[[{id}]]"));
                }
            }
            let level = entry
                .get("level")
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .clamp(1, 6);
            lines.push(format!(
                "{} {}",
                "#".repeat(level as usize),
                entry.get("title").and_then(Value::as_str).unwrap_or("")
            ));
            parts.push(lines);
        }
    }
    let mut aside_ids: Vec<String> = scenes
        .keys()
        .filter(|id| !order.iter().any(|item| item.as_str() == Some(id.as_str())))
        .cloned()
        .collect();
    aside_ids.sort();
    if !aside_ids.is_empty() {
        let mut bone = vec!["/*".to_string()];
        for id in aside_ids {
            let Some(scene) = scenes.get(&id).and_then(Value::as_object) else {
                continue;
            };
            if ids {
                bone.push(format!("[[{id}]]"));
            }
            let text = scene.get("text").and_then(Value::as_str).unwrap_or("");
            bone.extend(text.lines().map(ToString::to_string));
            bone.push(String::new());
        }
        if bone.last().is_some_and(String::is_empty) {
            bone.pop();
            bone.push("*/".to_string());
        }
        parts.push(bone);
    }
    parts
        .into_iter()
        .map(|part| part.join("\n"))
        .collect::<Vec<_>>()
        .join("\n\n")
        + "\n"
}

fn random_id(prefix: &str, taken: &mut std::collections::HashSet<String>) -> String {
    loop {
        let mut bytes = [0_u8; 4];
        rand::rng().fill_bytes(&mut bytes);
        let value = format!(
            "{prefix}-{}",
            bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        );
        if taken.insert(value.clone()) {
            return value;
        }
    }
}

fn normalize_scene_text(text: &str) -> String {
    let mut lines: Vec<String> = text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .lines()
        .map(|line| {
            if is_kept_blank(line) {
                TWO_SPACES.to_string()
            } else {
                line.trim_end().to_string()
            }
        })
        .collect();
    while lines.first().is_some_and(|line| line.is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

pub fn strip_shot_notes(text: &str) -> (String, Vec<String>) {
    let mut clean = Vec::new();
    let mut notes = Vec::new();
    for line in text.replace("\r\n", "\n").replace('\r', "\n").split('\n') {
        if let Some(captures) = shot_note_re().captures(line) {
            if let Some(id) = captures.get(1) {
                notes.push(id.as_str().to_string());
            }
            clean.push(shot_note_re().replace(line, "").trim_end().to_string());
        } else {
            clean.push(line.to_string());
        }
    }
    (clean.join("\n"), notes)
}

pub fn shot_line_indices(text: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut seen_heading = false;
    for (index, line) in text.lines().enumerate() {
        let stripped = line.trim();
        if stripped.is_empty() {
            continue;
        }
        if !seen_heading && is_heading_line(stripped) {
            seen_heading = true;
            continue;
        }
        seen_heading = true;
        if stripped.chars().any(|ch| ch.is_ascii_lowercase()) {
            continue;
        }
        if stripped.starts_with(['!', '.', '>', '~', '=', '#', '@']) || stripped.ends_with("TO:") {
            continue;
        }
        let words: Vec<&str> = stripped.split_whitespace().collect();
        if shot_prefix_re().is_match(stripped)
            || (words.len() > 3 && !stripped.ends_with(['.', '!', '?']))
        {
            out.push(index);
        }
    }
    out
}

fn shot_ids_for(text: &str, given: &[String], old_text: &str, old: Option<&Value>) -> Vec<String> {
    let lines = shot_line_indices(text);
    if !given.is_empty() && given.len() == lines.len() {
        return given.to_vec();
    }
    let old_ids: Vec<String> = old
        .and_then(|scene| scene.get("shots"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    let old_lines = shot_line_indices(old_text);
    let mut used = std::collections::HashSet::new();
    let mut result = Vec::new();
    for (index, _line) in lines.iter().enumerate() {
        let candidate = old_lines
            .iter()
            .position(|old_index| *old_index == *lines.get(index).unwrap_or(&usize::MAX))
            .and_then(|position| old_ids.get(position))
            .cloned();
        let id = candidate.unwrap_or_else(|| random_id("sh", &mut used));
        used.insert(id.clone());
        result.push(id);
    }
    result
}

fn scene_value(text: &str, synopsis: &str, revision: u64, by: &str, shots: Vec<String>) -> Value {
    let mut map = Map::new();
    map.insert("text".into(), Value::String(normalize_scene_text(text)));
    map.insert(
        "synopsis".into(),
        Value::String(synopsis.trim_matches('\n').to_string()),
    );
    map.insert("card".into(), Value::Null);
    map.insert("number".into(), Value::Null);
    map.insert("numbered".into(), Value::Bool(false));
    map.insert("omitted".into(), Value::Bool(false));
    map.insert("revision".into(), Value::Number(revision.into()));
    map.insert("by".into(), Value::String(by.to_string()));
    map.insert(
        "shots".into(),
        Value::Array(shots.into_iter().map(Value::String).collect()),
    );
    Value::Object(map)
}

pub fn apply_write(
    current: &Value,
    expected_revision: u64,
    revision: u64,
    by: &str,
    parsed: &Parsed,
) -> Result<(Value, Value), ScriptError> {
    let mut state = current.clone();
    let mut scenes = state
        .get("scenes")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut order = state
        .get("order")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut new_order: Vec<Value> = Vec::new();
    let mut created = Vec::new();
    let mut changed = Vec::new();
    let mut set_aside = Vec::new();
    let mut taken: std::collections::HashSet<String> = scenes.keys().cloned().collect();
    let mut seen = std::collections::HashSet::new();

    for item in &parsed.items {
        match item {
            ParsedItem::Break(act) => {
                let id = act
                    .id
                    .clone()
                    .filter(|id| id.starts_with("a-"))
                    .unwrap_or_else(|| random_id("a", &mut taken));
                let mut entry = Map::new();
                entry.insert("break".into(), Value::String("act".into()));
                entry.insert("id".into(), Value::String(id.clone()));
                entry.insert("title".into(), Value::String(act.title.clone()));
                if let Some(level) = act.level {
                    entry.insert("level".into(), Value::Number(level.into()));
                }
                new_order.push(Value::Object(entry));
                seen.insert(id);
            }
            ParsedItem::Scene(scene) => {
                let (clean_text, given_shots) = strip_shot_notes(&scene.text);
                let id = match &scene.id {
                    Some(id) if scenes.contains_key(id) => id.clone(),
                    Some(id) => {
                        let new_id = random_id("s", &mut taken);
                        let _ = id;
                        new_id
                    }
                    None => random_id("s", &mut taken),
                };
                if !scenes.contains_key(&id) {
                    let shots = shot_ids_for(&clean_text, &given_shots, "", None);
                    let mut value = scene_value(&clean_text, &scene.synopsis, revision, by, shots);
                    if scene.omitted {
                        value["omitted"] = Value::Bool(true);
                    }
                    scenes.insert(id.clone(), value);
                    created.push(Value::String(id.clone()));
                } else {
                    let old = scenes.get(&id).cloned().unwrap_or(Value::Null);
                    let old_text = old
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let old_omitted = old.get("omitted").and_then(Value::as_bool).unwrap_or(false);
                    let proposed_text = normalize_scene_text(&clean_text);
                    let proposed_synopsis = scene.synopsis.trim_matches('\n').to_string();
                    let changed_scene = old_omitted != scene.omitted
                        || (!scene.omitted
                            && (old_text != proposed_text
                                || old.get("synopsis").and_then(Value::as_str).unwrap_or("")
                                    != proposed_synopsis));
                    if changed_scene {
                        let old_revision = old.get("revision").and_then(Value::as_u64).unwrap_or(1);
                        if old_revision > expected_revision {
                            return Err(ScriptError::new(
                                "scene_conflict",
                                &format!("scene {id} changed after revision {expected_revision}"),
                            ));
                        }
                        let entry = scenes.get_mut(&id).and_then(Value::as_object_mut).unwrap();
                        entry.insert("omitted".into(), Value::Bool(scene.omitted));
                        if !scene.omitted {
                            entry.insert("text".into(), Value::String(proposed_text.clone()));
                            entry.insert("synopsis".into(), Value::String(proposed_synopsis));
                        }
                        entry.insert("revision".into(), Value::Number(revision.into()));
                        entry.insert("by".into(), Value::String(by.to_string()));
                        let shots =
                            shot_ids_for(&proposed_text, &given_shots, &old_text, Some(&old));
                        entry.insert(
                            "shots".into(),
                            Value::Array(shots.into_iter().map(Value::String).collect()),
                        );
                        changed.push(Value::String(id.clone()));
                    }
                }
                new_order.push(Value::String(id.clone()));
                seen.insert(id);
            }
        }
    }
    for scene in &parsed.aside {
        let (clean_text, given_shots) = strip_shot_notes(&scene.text);
        let id = match &scene.id {
            Some(id) if scenes.contains_key(id) => id.clone(),
            _ => random_id("s", &mut taken),
        };
        if !scenes.contains_key(&id) {
            let shots = shot_ids_for(&clean_text, &given_shots, "", None);
            let mut value = scene_value(&clean_text, &scene.synopsis, revision, by, shots);
            if scene.omitted {
                value["omitted"] = Value::Bool(true);
            }
            scenes.insert(id.clone(), value);
            created.push(Value::String(id.clone()));
        }
        seen.insert(id);
    }
    for id in scenes.keys() {
        if !seen.contains(id) {
            set_aside.push(Value::String(id.clone()));
        }
    }
    let structure_changed = new_order != order
        || parsed
            .title_page
            .iter()
            .map(|entry| json!({"key": entry.key, "value": entry.value}))
            .collect::<Vec<_>>()
            != state
                .get("title_page")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
    if structure_changed {
        order = new_order;
    }
    state["scenes"] = Value::Object(scenes);
    state["order"] = Value::Array(order);
    if structure_changed {
        state["order_revision"] = Value::Number(revision.into());
        state["title_page"] = Value::Array(
            parsed
                .title_page
                .iter()
                .map(|entry| json!({"key": entry.key, "value": entry.value}))
                .collect(),
        );
    }
    let unchanged = created.is_empty() && changed.is_empty() && !structure_changed;
    let report = json!({
        "created": created,
        "changed": changed,
        "unknown_ids": [],
        "set_aside": set_aside,
        "dropped": {"sections": [], "numbers": [], "comments": []},
        "structure_changed": structure_changed,
        "unchanged": unchanged
    });
    Ok((state, report))
}

fn new_id(prefix: &str, taken: &mut std::collections::HashSet<String>) -> String {
    random_id(prefix, taken)
}

fn scene_map_mut(state: &mut Value) -> &mut Map<String, Value> {
    state["scenes"].as_object_mut().expect("scenes object")
}

fn order_mut(state: &mut Value) -> &mut Vec<Value> {
    state["order"].as_array_mut().expect("order array")
}

fn scene_by_id<'a>(state: &'a Value, id: &str) -> Result<&'a Value, ScriptError> {
    state
        .get("scenes")
        .and_then(Value::as_object)
        .and_then(|scenes| scenes.get(id))
        .ok_or_else(|| ScriptError::new("not_found", &format!("scene {id} is not in this script")))
}

fn check_scene_fresh(state: &Value, id: &str, expected: u64) -> Result<(), ScriptError> {
    let revision = scene_by_id(state, id)?
        .get("revision")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if revision > expected {
        return Err(ScriptError::new(
            "scene_conflict",
            &format!("scene {id} changed after revision {expected}"),
        ));
    }
    Ok(())
}

fn check_order_fresh(state: &Value, expected: u64) -> Result<(), ScriptError> {
    let revision = state
        .get("order_revision")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if revision > expected {
        return Err(ScriptError::new(
            "order_conflict",
            &format!("the order changed after revision {expected}"),
        ));
    }
    Ok(())
}

fn insert_items(order: &mut Vec<Value>, items: Vec<Value>, at: &Value) -> Result<(), ScriptError> {
    let index = if at.is_null() {
        order.len()
    } else if let Some(index) = at.get("index").and_then(Value::as_u64) {
        usize::try_from(index)
            .unwrap_or(usize::MAX)
            .min(order.len())
    } else if let Some(before) = at.get("before").and_then(Value::as_str) {
        order
            .iter()
            .position(|item| item.as_str() == Some(before))
            .ok_or_else(|| {
                ScriptError::new("not_found", &format!("{before} is not in the order"))
            })?
    } else if let Some(after) = at.get("after").and_then(Value::as_str) {
        order
            .iter()
            .position(|item| item.as_str() == Some(after))
            .map(|index| index + 1)
            .ok_or_else(|| ScriptError::new("not_found", &format!("{after} is not in the order")))?
    } else {
        return Err(ScriptError::new(
            "invalid_op",
            "at: must be {index}, {before} or {after}",
        ));
    };
    order.splice(index..index, items);
    Ok(())
}

fn id_of(item: &Value) -> Option<&str> {
    item.as_str()
        .or_else(|| item.get("id").and_then(Value::as_str))
}

fn is_numbered_scene(scene: &Value) -> bool {
    scene
        .get("omitted")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || scene
            .get("text")
            .and_then(Value::as_str)
            .is_some_and(|text| {
                text.lines()
                    .find(|line| !line.trim().is_empty())
                    .is_some_and(is_heading_line)
            })
}

pub fn scene_numbers(state: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(order) = state.get("order").and_then(Value::as_array) else {
        return out;
    };
    let Some(scenes) = state.get("scenes").and_then(Value::as_object) else {
        return out;
    };
    let locked = state
        .get("numbers_locked")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut number = 0_u64;
    for item in order {
        let Some(id) = item.as_str() else {
            continue;
        };
        let Some(scene) = scenes.get(id) else {
            continue;
        };
        let value = if locked {
            scene
                .get("number")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        } else if is_numbered_scene(scene) {
            number += 1;
            Some(number.to_string())
        } else {
            None
        };
        if let Some(value) = value {
            out.insert(id.to_string(), Value::String(value));
        }
    }
    out
}

fn assign_numbers(state: &mut Value) {
    let locked = state
        .get("numbers_locked")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !locked {
        return;
    }
    let order = state
        .get("order")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut next = 0_u64;
    let scenes = state
        .get_mut("scenes")
        .and_then(Value::as_object_mut)
        .expect("scenes");
    for item in order {
        let Some(id) = item.as_str() else {
            continue;
        };
        let Some(scene) = scenes.get_mut(id).and_then(Value::as_object_mut) else {
            continue;
        };
        if scene.get("number").and_then(Value::as_str).is_some() {
            continue;
        }
        if !is_numbered_scene(&Value::Object(scene.clone())) {
            continue;
        }
        next += 1;
        scene.insert("number".into(), Value::String(next.to_string()));
        scene.insert("numbered".into(), Value::Bool(true));
    }
}

pub fn apply_operation(
    current: &Value,
    operation: &str,
    args: &Value,
    expected_revision: u64,
    revision: u64,
    by: &str,
) -> Result<(Value, Value), ScriptError> {
    let mut state = current.clone();
    let result: Value = match operation {
        "scene_add" => {
            if !args.get("aside").and_then(Value::as_bool).unwrap_or(false) {
                check_order_fresh(current, expected_revision)?;
            }
            let (clean, notes) =
                strip_shot_notes(args.get("text").and_then(Value::as_str).unwrap_or(""));
            let synopsis = args
                .get("synopsis")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let mut taken: std::collections::HashSet<String> = state["scenes"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect();
            let id = new_id("s", &mut taken);
            let shots = given_shots(args.get("shots"), &notes, &clean);
            let value = scene_value(&clean, &synopsis, revision, by, shots);
            scene_map_mut(&mut state).insert(id.clone(), value);
            if !args.get("aside").and_then(Value::as_bool).unwrap_or(false) {
                insert_items(
                    order_mut(&mut state),
                    vec![Value::String(id.clone())],
                    args.get("at").unwrap_or(&Value::Null),
                )?;
                state["order_revision"] = Value::Number(revision.into());
            }
            json!({"scene": id})
        }
        "scene_write" => {
            let id = args
                .get("scene")
                .and_then(Value::as_str)
                .ok_or_else(|| ScriptError::new("invalid_op", "scene is required"))?;
            let old = scene_by_id(current, id)?.clone();
            let (clean, notes) = if let Some(text) = args.get("text").and_then(Value::as_str) {
                strip_shot_notes(text)
            } else {
                (String::new(), Vec::new())
            };
            let proposed_text = if args.get("text").is_some() {
                normalize_scene_text(&clean)
            } else {
                old.get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()
            };
            let proposed_synopsis = if args.get("synopsis").is_some() {
                args.get("synopsis")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()
            } else {
                old.get("synopsis")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()
            };
            if old.get("text").and_then(Value::as_str) == Some(proposed_text.as_str())
                && old.get("synopsis").and_then(Value::as_str) == Some(proposed_synopsis.as_str())
            {
                json!({"scene": id, "unchanged": true})
            } else {
                check_scene_fresh(current, id, expected_revision)?;
                let entry = scene_map_mut(&mut state)
                    .get_mut(id)
                    .and_then(Value::as_object_mut)
                    .expect("scene");
                entry.insert("text".into(), Value::String(proposed_text.clone()));
                entry.insert("synopsis".into(), Value::String(proposed_synopsis));
                entry.insert("revision".into(), Value::Number(revision.into()));
                entry.insert("by".into(), Value::String(by.to_string()));
                let shots = given_shots(args.get("shots"), &notes, &proposed_text);
                entry.insert(
                    "shots".into(),
                    Value::Array(shots.into_iter().map(Value::String).collect()),
                );
                json!({"scene": id})
            }
        }
        "scene_omit" => {
            let id = args
                .get("scene")
                .and_then(Value::as_str)
                .ok_or_else(|| ScriptError::new("invalid_op", "scene is required"))?;
            let omitted = args.get("omitted").and_then(Value::as_bool).unwrap_or(true);
            let current_scene = scene_by_id(current, id)?;
            if current_scene
                .get("omitted")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                == omitted
            {
                json!({"scene": id, "unchanged": true})
            } else {
                check_scene_fresh(current, id, expected_revision)?;
                let entry = scene_map_mut(&mut state)
                    .get_mut(id)
                    .and_then(Value::as_object_mut)
                    .expect("scene");
                entry.insert("omitted".into(), Value::Bool(omitted));
                entry.insert("revision".into(), Value::Number(revision.into()));
                entry.insert("by".into(), Value::String(by.to_string()));
                let numbers = scene_numbers(&state);
                json!({"scene": id, "number": numbers.get(id).cloned().unwrap_or(Value::Null)})
            }
        }
        "scene_delete" => {
            let id = args
                .get("scene")
                .and_then(Value::as_str)
                .ok_or_else(|| ScriptError::new("invalid_op", "scene is required"))?;
            let current_scene = scene_by_id(current, id)?;
            if current_scene
                .get("numbered")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                && !args.get("force").and_then(Value::as_bool).unwrap_or(false)
            {
                return Err(ScriptError::new(
                    "scene_numbered",
                    "scene has a locked number; force: true is required",
                ));
            }
            check_scene_fresh(current, id, expected_revision)?;
            let mut order = order_mut(&mut state).clone();
            let was_placed = order.iter().any(|item| item.as_str() == Some(id));
            order.retain(|item| item.as_str() != Some(id));
            *order_mut(&mut state) = order;
            if was_placed {
                check_order_fresh(current, expected_revision)?;
                state["order_revision"] = Value::Number(revision.into());
            }
            scene_map_mut(&mut state).remove(id);
            json!({"scene": id, "deleted": true})
        }
        "move" => {
            check_order_fresh(current, expected_revision)?;
            let ids = args
                .get("items")
                .and_then(Value::as_array)
                .ok_or_else(|| ScriptError::new("invalid_op", "items is required"))?;
            let wanted: std::collections::HashSet<&str> =
                ids.iter().filter_map(Value::as_str).collect();
            let mut order = order_mut(&mut state).clone();
            let taken: Vec<Value> = order
                .iter()
                .filter(|item| id_of(item).is_some_and(|id| wanted.contains(id)))
                .cloned()
                .collect();
            order.retain(|item| !id_of(item).is_some_and(|id| wanted.contains(id)));
            insert_items(
                &mut order,
                taken.clone(),
                args.get("at").unwrap_or(&Value::Null),
            )?;
            let unchanged = order == *order_mut(&mut state);
            *order_mut(&mut state) = order;
            if !unchanged {
                state["order_revision"] = Value::Number(revision.into());
                assign_numbers(&mut state);
            }
            json!({"items": taken.iter().filter_map(id_of).collect::<Vec<_>>()})
        }
        "aside" => {
            check_order_fresh(current, expected_revision)?;
            let ids = args
                .get("scenes")
                .and_then(Value::as_array)
                .ok_or_else(|| ScriptError::new("invalid_op", "scenes is required"))?;
            let put_aside = args.get("aside").and_then(Value::as_bool).unwrap_or(true);
            let mut order = order_mut(&mut state).clone();
            if put_aside {
                for id in ids.iter().filter_map(Value::as_str) {
                    scene_by_id(current, id)?;
                }
                order.retain(|item| !ids.iter().any(|id| id.as_str() == item.as_str()));
            } else {
                let mut back = Vec::new();
                for id in ids.iter().filter_map(Value::as_str) {
                    scene_by_id(current, id)?;
                    back.push(Value::String(id.to_string()));
                }
                insert_items(&mut order, back, args.get("at").unwrap_or(&Value::Null))?;
            }
            *order_mut(&mut state) = order;
            state["order_revision"] = Value::Number(revision.into());
            assign_numbers(&mut state);
            json!({"scenes": ids, "aside": aside_ids(&state)})
        }
        "break_add" => {
            check_order_fresh(current, expected_revision)?;
            let title = args
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let mut taken: std::collections::HashSet<String> = order_mut(&mut state)
                .iter()
                .filter_map(|item| {
                    item.get("id")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                })
                .collect();
            let id = new_id("a", &mut taken);
            insert_items(
                order_mut(&mut state),
                vec![json!({"break": "act", "id": id, "title": title})],
                args.get("at").unwrap_or(&Value::Null),
            )?;
            state["order_revision"] = Value::Number(revision.into());
            json!({"break": id})
        }
        "break_rename" => {
            let id = args
                .get("break")
                .and_then(Value::as_str)
                .ok_or_else(|| ScriptError::new("invalid_op", "break is required"))?;
            let title = args
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            check_order_fresh(current, expected_revision)?;
            let order = order_mut(&mut state);
            let entry = order
                .iter_mut()
                .find(|item| item.get("id").and_then(Value::as_str) == Some(id))
                .ok_or_else(|| ScriptError::new("not_found", "act break is not in the order"))?;
            let unchanged = entry.get("title").and_then(Value::as_str) == Some(title.as_str());
            entry["title"] = Value::String(title);
            if !unchanged {
                state["order_revision"] = Value::Number(revision.into());
            }
            json!({"break": id, "unchanged": unchanged})
        }
        "break_remove" => {
            let id = args
                .get("break")
                .and_then(Value::as_str)
                .ok_or_else(|| ScriptError::new("invalid_op", "break is required"))?;
            check_order_fresh(current, expected_revision)?;
            let order = order_mut(&mut state);
            let before = order.len();
            order.retain(|item| item.get("id").and_then(Value::as_str) != Some(id));
            if order.len() == before {
                return Err(ScriptError::new(
                    "not_found",
                    "act break is not in the order",
                ));
            }
            state["order_revision"] = Value::Number(revision.into());
            json!({"break": id, "removed": true})
        }
        "card_place" => {
            let id = args
                .get("scene")
                .and_then(Value::as_str)
                .ok_or_else(|| ScriptError::new("invalid_op", "scene is required"))?;
            let current_scene = scene_by_id(current, id)?;
            let card = if args.get("clear").and_then(Value::as_bool).unwrap_or(false)
                || args.get("card").is_some_and(Value::is_null)
            {
                None
            } else {
                let x = args
                    .get("x")
                    .and_then(Value::as_f64)
                    .ok_or_else(|| ScriptError::new("invalid_op", "x: a finite number"))?;
                let y = args
                    .get("y")
                    .and_then(Value::as_f64)
                    .ok_or_else(|| ScriptError::new("invalid_op", "y: a finite number"))?;
                if !x.is_finite()
                    || !y.is_finite()
                    || x.abs() > 1_000_000.0
                    || y.abs() > 1_000_000.0
                {
                    return Err(ScriptError::new(
                        "invalid_op",
                        "card: a finite number within +-1000000",
                    ));
                }
                Some((x, y))
            };
            let current_card = current_scene.get("card").and_then(Value::as_object);
            let same = match (current_card, card) {
                (None, None) => true,
                (Some(existing), Some((x, y))) => {
                    existing.get("x").and_then(Value::as_f64) == Some(x)
                        && existing.get("y").and_then(Value::as_f64) == Some(y)
                }
                _ => false,
            };
            if same {
                json!({"scene": id, "unchanged": true})
            } else {
                if let Some(existing) = current_card {
                    if existing
                        .get("revision")
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                        > expected_revision
                    {
                        return Err(ScriptError::new(
                            "card_conflict",
                            "the card moved after this revision",
                        ));
                    }
                }
                let entry = scene_map_mut(&mut state)
                    .get_mut(id)
                    .and_then(Value::as_object_mut)
                    .expect("scene");
                entry.insert(
                    "card".into(),
                    match card {
                        Some((x, y)) => json!({"x": x, "y": y, "revision": revision}),
                        None => Value::Null,
                    },
                );
                json!({"scene": id, "card": entry.get("card").cloned().unwrap_or(Value::Null)})
            }
        }
        "numbers_lock" => {
            let locked = args
                .get("locked")
                .and_then(Value::as_bool)
                .ok_or_else(|| ScriptError::new("invalid_op", "locked is required"))?;
            if state.get("numbers_locked").and_then(Value::as_bool) == Some(locked) {
                json!({"locked": locked, "unchanged": true})
            } else {
                check_order_fresh(current, expected_revision)?;
                state["numbers_locked"] = Value::Bool(locked);
                if locked {
                    assign_numbers(&mut state);
                } else {
                    for scene in scene_map_mut(&mut state)
                        .values_mut()
                        .filter_map(Value::as_object_mut)
                    {
                        scene.insert("number".into(), Value::Null);
                    }
                }
                state["order_revision"] = Value::Number(revision.into());
                json!({"locked": locked, "numbers": scene_numbers(&state)})
            }
        }
        "title_page" => {
            let entries = args
                .get("entries")
                .cloned()
                .unwrap_or(Value::Array(Vec::new()));
            if state.get("title_page") == Some(&entries) {
                json!({"unchanged": true})
            } else {
                check_order_fresh(current, expected_revision)?;
                state["title_page"] = entries.clone();
                state["order_revision"] = Value::Number(revision.into());
                json!({"title_page": entries})
            }
        }
        "page_size" => {
            let size = args.get("size").and_then(Value::as_str).unwrap_or("");
            if size != "letter" && size != "a4" {
                return Err(ScriptError::new("invalid_op", "size: letter or a4"));
            }
            if state
                .get("page_size")
                .and_then(Value::as_str)
                .unwrap_or("letter")
                == size
            {
                json!({"page_size": size, "unchanged": true})
            } else {
                check_order_fresh(current, expected_revision)?;
                if size == "letter" {
                    state.as_object_mut().expect("state").remove("page_size");
                } else {
                    state["page_size"] = Value::String(size.to_string());
                }
                state["order_revision"] = Value::Number(revision.into());
                json!({"page_size": size})
            }
        }
        _ => return Err(ScriptError::new("unknown_op", "unknown script operation")),
    };
    Ok((state, result))
}

pub fn import_fountain(text: &str, revision: u64, by: &str) -> (Value, Value) {
    let parsed = parse(text);
    let mut state = json!({
        "title_page": parsed.title_page.iter().map(|entry| json!({"key": entry.key, "value": entry.value})).collect::<Vec<_>>(),
        "scenes": {},
        "order": [],
        "order_revision": revision,
        "numbers_locked": false
    });
    let mut report = json!({"scenes": 0, "breaks": 0, "aside": 0, "omitted": 0, "numbers_dropped": [], "dropped": {"sections": [], "numbers": [], "comments": []}});
    let mut taken = std::collections::HashSet::new();
    let any_number = parsed
        .items
        .iter()
        .any(|item| matches!(item, ParsedItem::Scene(scene) if scene.number.is_some()));
    state["numbers_locked"] = Value::Bool(any_number);
    for item in &parsed.items {
        match item {
            ParsedItem::Break(act) => {
                let id = act
                    .id
                    .clone()
                    .filter(|id| id.starts_with("a-"))
                    .unwrap_or_else(|| new_id("a", &mut taken));
                let mut entry = json!({"break": "act", "id": id, "title": act.title});
                if let Some(level) = act.level {
                    entry["level"] = Value::Number(level.into());
                }
                state["order"].as_array_mut().expect("order").push(entry);
                report["breaks"] =
                    Value::Number((report["breaks"].as_u64().unwrap_or(0) + 1).into());
            }
            ParsedItem::Scene(scene) => {
                let id = new_id("s", &mut taken);
                let (clean, notes) = strip_shot_notes(&scene.text);
                let shots = given_shots(None, &notes, &clean);
                let mut value = scene_value(&clean, &scene.synopsis, revision, by, shots);
                if scene.omitted {
                    value["omitted"] = Value::Bool(true);
                    report["omitted"] =
                        Value::Number((report["omitted"].as_u64().unwrap_or(0) + 1).into());
                }
                if any_number {
                    if let Some(number) = &scene.number {
                        value["number"] = Value::String(number.clone());
                        value["numbered"] = Value::Bool(true);
                    }
                }
                state["scenes"]
                    .as_object_mut()
                    .expect("scenes")
                    .insert(id.clone(), value);
                state["order"]
                    .as_array_mut()
                    .expect("order")
                    .push(Value::String(id));
                report["scenes"] =
                    Value::Number((report["scenes"].as_u64().unwrap_or(0) + 1).into());
            }
        }
    }
    for scene in &parsed.aside {
        let id = new_id("s", &mut taken);
        let (clean, notes) = strip_shot_notes(&scene.text);
        let shots = given_shots(None, &notes, &clean);
        let mut value = scene_value(&clean, &scene.synopsis, revision, by, shots);
        if scene.omitted {
            value["omitted"] = Value::Bool(true);
        }
        state["scenes"]
            .as_object_mut()
            .expect("scenes")
            .insert(id, value);
        report["aside"] = Value::Number((report["aside"].as_u64().unwrap_or(0) + 1).into());
    }
    (state, report)
}

fn given_shots(given: Option<&Value>, notes: &[String], text: &str) -> Vec<String> {
    if let Some(items) = given.and_then(Value::as_array) {
        let values: Vec<String> = items
            .iter()
            .filter_map(Value::as_str)
            .map(ToString::to_string)
            .collect();
        if values.len() == shot_line_indices(text).len() {
            return values;
        }
    }
    if notes.len() == shot_line_indices(text).len() {
        return notes.to_vec();
    }
    let mut used = std::collections::HashSet::new();
    shot_line_indices(text)
        .into_iter()
        .map(|_| random_id("sh", &mut used))
        .collect()
}

pub fn aside_ids(state: &Value) -> Vec<String> {
    let placed: std::collections::HashSet<&str> = state
        .get("order")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    state
        .get("scenes")
        .and_then(Value::as_object)
        .map(|scenes| {
            scenes
                .keys()
                .filter(|id| !placed.contains(id.as_str()))
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

pub fn import_fdx(text: &str, revision: u64, by: &str) -> Result<(Value, Value), ScriptError> {
    use quick_xml::events::Event;
    use quick_xml::Reader;
    let mut reader = Reader::from_str(text);
    reader.config_mut().trim_text(false);
    let mut state = json!({
        "title_page": [],
        "scenes": {},
        "order": [],
        "order_revision": revision,
        "numbers_locked": false
    });
    let mut report = json!({"scenes": 0, "breaks": 0, "aside": 0, "omitted": 0, "numbers_dropped": [], "dropped": {"sections": [], "numbers": [], "comments": []}});
    let mut taken = std::collections::HashSet::new();
    let mut current: Option<String> = None;
    let mut pending: Option<(String, Option<String>, bool, String)> = None;
    let mut in_text = false;
    let mut aside_scene = false;
    loop {
        let event = reader
            .read_event()
            .map_err(|_| ScriptError::new("invalid_import", "Not a Final Draft file"))?;
        match event {
            Event::Start(element) => match element.name().as_ref() {
                "Paragraph" => {
                    let mut kind = String::new();
                    let mut number = None;
                    let mut aside = false;
                    for attr in element.attributes().flatten() {
                        let value = attr
                            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                            .unwrap_or_default()
                            .to_string();
                        match attr.key.as_ref() {
                            "Type" => kind = value,
                            "Number" => number = Some(value),
                            "ContinuoAside" => aside = value == "Yes",
                            _ => {}
                        }
                    }
                    pending = Some((kind, number, aside, String::new()));
                    in_text = false;
                }
                "Text" => in_text = true,
                _ => {}
            },
            Event::Text(value) => {
                if in_text {
                    if let Some((_kind, _number, _aside, text)) = pending.as_mut() {
                        text.push_str(
                            &quick_xml::escape::unescape(value.as_ref()).unwrap_or_default(),
                        );
                    }
                }
            }
            Event::End(element) => {
                if element.name().as_ref() == "Text" {
                    in_text = false;
                } else if element.name().as_ref() == "Paragraph" {
                    if let Some((kind, number, aside, text)) = pending.take() {
                        let text = text.trim().to_string();
                        match kind.as_str() {
                            "Title Page" => {
                                if !text.is_empty() {
                                    state["title_page"]
                                        .as_array_mut()
                                        .expect("title")
                                        .push(json!({"key": "Notes", "value": text}));
                                }
                            }
                            "Scene Heading" => {
                                let emitted = text.clone();
                                let id = new_id("s", &mut taken);
                                let omitted = text.eq_ignore_ascii_case("OMITTED");
                                let mut value = scene_value(
                                    if omitted { "" } else { &emitted },
                                    "",
                                    revision,
                                    by,
                                    Vec::new(),
                                );
                                value["omitted"] = Value::Bool(omitted);
                                if let Some(number) = number {
                                    value["number"] = Value::String(number);
                                    value["numbered"] = Value::Bool(true);
                                    state["numbers_locked"] = Value::Bool(true);
                                }
                                state["scenes"]
                                    .as_object_mut()
                                    .expect("scenes")
                                    .insert(id.clone(), value);
                                if aside {
                                    aside_scene = true;
                                    report["aside"] = Value::Number(
                                        (report["aside"].as_u64().unwrap_or(0) + 1).into(),
                                    );
                                } else {
                                    aside_scene = false;
                                    state["order"]
                                        .as_array_mut()
                                        .expect("order")
                                        .push(Value::String(id.clone()));
                                    report["scenes"] = Value::Number(
                                        (report["scenes"].as_u64().unwrap_or(0) + 1).into(),
                                    );
                                }
                                if omitted {
                                    report["omitted"] = Value::Number(
                                        (report["omitted"].as_u64().unwrap_or(0) + 1).into(),
                                    );
                                }
                                current = Some(id);
                            }
                            "New Act" => {
                                let id = new_id("a", &mut taken);
                                state["order"]
                                    .as_array_mut()
                                    .expect("order")
                                    .push(json!({"break": "act", "id": id, "title": text}));
                                report["breaks"] = Value::Number(
                                    (report["breaks"].as_u64().unwrap_or(0) + 1).into(),
                                );
                            }
                            "End of Act" => {}
                            _ if !text.is_empty() => {
                                if let Some(id) = &current {
                                    if let Some(scene) = state["scenes"]
                                        .as_object_mut()
                                        .and_then(|scenes| scenes.get_mut(id))
                                        .and_then(Value::as_object_mut)
                                    {
                                        let existing = scene
                                            .get("text")
                                            .and_then(Value::as_str)
                                            .unwrap_or("")
                                            .to_string();
                                        let line = match kind.as_str() {
                                            "Character" => text.to_string(),
                                            "Dialogue" | "Parenthetical" | "Transition"
                                            | "Lyrics" => text.clone(),
                                            _ => text.clone(),
                                        };
                                        let next = if existing.is_empty() {
                                            line
                                        } else {
                                            format!("{existing}\n\n{line}")
                                        };
                                        scene.insert("text".into(), Value::String(next));
                                    }
                                }
                            }
                            _ => {}
                        }
                        let _ = aside_scene;
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok((state, report))
}

pub fn write_fdx(state: &Value) -> String {
    fn esc(text: &str) -> String {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    }
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"no\"?>\n<FinalDraft DocumentType=\"Script\" Template=\"No\" Version=\"1\">\n<Content>\n");
    if let Some(entries) = state.get("title_page").and_then(Value::as_array) {
        for entry in entries {
            let key = entry.get("key").and_then(Value::as_str).unwrap_or("");
            let value = entry.get("value").and_then(Value::as_str).unwrap_or("");
            out.push_str(&format!(
                "<Paragraph Type=\"Title Page\" ContinuoKey=\"{}\"><Text>{}</Text></Paragraph>\n",
                esc(key),
                esc(value)
            ));
        }
    }
    let scenes = state.get("scenes").and_then(Value::as_object);
    let order = state
        .get("order")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut emitted = std::collections::HashSet::new();
    let write_scene = |id: &str, aside: bool, out: &mut String| {
        let Some(scene) = scenes.and_then(|scenes| scenes.get(id)) else {
            return;
        };
        let omitted = scene
            .get("omitted")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let attr = if aside { " ContinuoAside=\"Yes\"" } else { "" };
        if omitted {
            out.push_str(&format!(
                "<Paragraph Type=\"Action\"{attr}><Text>OMITTED</Text></Paragraph>\n"
            ));
            return;
        }
        let text = scene.get("text").and_then(Value::as_str).unwrap_or("");
        for (index, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let kind = if index == 0 && is_heading_line(trimmed) {
                "Scene Heading"
            } else if trimmed.chars().all(|ch| {
                ch.is_ascii_uppercase()
                    || ch.is_ascii_digit()
                    || ch == ' '
                    || ch == '\''
                    || ch == '-'
            }) && !trimmed.ends_with('.')
                && trimmed.split_whitespace().count() < 6
            {
                "Character"
            } else if trimmed.starts_with('(') && trimmed.ends_with(')') {
                "Parenthetical"
            } else {
                "Action"
            };
            out.push_str(&format!(
                "<Paragraph Type=\"{kind}\"{attr}><Text>{}</Text></Paragraph>\n",
                esc(trimmed)
            ));
        }
    };
    for item in &order {
        if let Some(id) = item.as_str() {
            write_scene(id, false, &mut out);
            emitted.insert(id.to_string());
        } else if let Some(entry) = item.as_object() {
            let title = entry.get("title").and_then(Value::as_str).unwrap_or("");
            out.push_str(&format!(
                "<Paragraph Type=\"New Act\"><Text>{}</Text></Paragraph>\n",
                esc(title)
            ));
        }
    }
    if let Some(scenes) = scenes {
        for id in scenes.keys() {
            if !emitted.contains(id) {
                write_scene(id, true, &mut out);
            }
        }
    }
    out.push_str("</Content>\n</FinalDraft>\n");
    out
}

pub fn write_pdf(state: &Value) -> Vec<u8> {
    let text = write_fountain(state, false);
    let lines: Vec<String> = text
        .lines()
        .map(|line| {
            line.chars()
                .map(|ch| if ch.is_ascii() { ch } else { '?' })
                .collect()
        })
        .collect();
    let per_page = 55usize;
    let pages: Vec<&[String]> = lines.chunks(per_page).collect();
    let page_count = pages.len().max(1);
    let mut objects: Vec<String> = Vec::new();
    objects.push("<< /Type /Catalog /Pages 2 0 R >>".to_string());
    let kids: Vec<String> = (0..page_count)
        .map(|index| format!("{} 0 R", 5 + index * 2))
        .collect();
    objects.push(format!(
        "<< /Type /Pages /Kids [{}] /Count {page_count} >>",
        kids.join(" ")
    ));
    objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string());
    for (index, page) in pages.iter().enumerate() {
        let content_id = 6 + index * 2;
        objects.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {content_id} 0 R >>"));
        let mut stream = String::from("BT /F1 10 Tf 50 750 Td 12 TL\n");
        for line in *page {
            let escaped = line
                .replace('\\', "\\\\")
                .replace('(', "\\(")
                .replace(')', "\\)");
            stream.push_str(&format!("({escaped}) Tj T*\n"));
        }
        stream.push_str("ET");
        objects.push(format!(
            "<< /Length {} >>\nstream\n{}\nendstream",
            stream.len(),
            stream
        ));
    }
    let mut pdf = String::from("%PDF-1.4\n");
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.push_str(&format!("{} 0 obj\n{}\nendobj\n", index + 1, object));
    }
    let xref = pdf.len();
    pdf.push_str(&format!(
        "xref\n0 {}\n0000000000 65535 f \n",
        objects.len() + 1
    ));
    for offset in offsets {
        pdf.push_str(&format!("{offset:010} 00000 n \n"));
    }
    pdf.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1
    ));
    pdf.into_bytes()
}
