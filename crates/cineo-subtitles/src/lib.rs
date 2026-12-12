//! The pure rules of `studio.subtitles/1`, ported from
//! `core/dashboard/timeline_export/subtitles.py`.
//!
//! One document per project (`state/subtitles.json`): `timelines {<id>:
//! {track, cues}}` and a revision. A cue is `{id st-xxxxxxxx, start, end
//! (record frames of that cut, end exclusive), text ('\n' = a typed line
//! break), words [{w, start, end}] (the text's tokens in order, with record
//! frames), edited, by}`. Frames against the cut's rate, so SRT / WebVTT times
//! are frame-exact by construction (`frame * den / num` to the millisecond).
//!
//! The rasteriser (`raster`) lives here so the viewer routes and the film's
//! burn-in share one picture; the store and the routes live in `cineo-api`.

pub mod raster;

use std::collections::BTreeSet;

use rand::RngCore;
use serde_json::{json, Value};

pub const SCHEMA: &str = "studio.subtitles/1";
pub const MAX_CUES: usize = 5000;
pub const MAX_TEXT: usize = 500;
pub const MAX_WORDS: usize = 200;
pub const TRACK_ID: &str = "ST1";

#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
pub struct SubtitleRefusal {
    pub reason_code: String,
    pub message: String,
    pub index: Option<usize>,
}

impl SubtitleRefusal {
    pub fn new(reason_code: &str, message: &str) -> Self {
        Self {
            reason_code: reason_code.to_string(),
            message: message.to_string(),
            index: None,
        }
    }

    pub fn at(reason_code: &str, message: &str, index: usize) -> Self {
        Self {
            reason_code: reason_code.to_string(),
            message: message.to_string(),
            index: Some(index),
        }
    }
}

pub fn fail(code: &str, message: &str) -> SubtitleRefusal {
    SubtitleRefusal::new(code, message)
}

fn token_hex(bytes: usize) -> String {
    let mut buffer = vec![0_u8; bytes];
    rand::rng().fill_bytes(&mut buffer);
    hex::encode(buffer)
}

// --- document -----------------------------------------------------------------

pub fn empty() -> Value {
    json!({"schema": SCHEMA, "revision": 0, "timelines": {}})
}

fn classic_style() -> Value {
    json!({
        "preset": "classic",
        "font": "sans",
        "size": 5.0,
        "color": "#FFFFFF",
        "highlight": "#FFFFFF",
        "background": "#000000",
        "background_opacity": 0.6,
        "outline": 0.0,
        "outline_color": "#000000",
        "x": 50.0,
        "y": 92.0,
        "uppercase": false,
        "active_word": false
    })
}

fn social_style() -> Value {
    json!({
        "preset": "social",
        "font": "sans_bold",
        "size": 8.0,
        "color": "#FFFFFF",
        "highlight": "#FFD60A",
        "background": "#000000",
        "background_opacity": 0.0,
        "outline": 20.0,
        "outline_color": "#000000",
        "x": 50.0,
        "y": 85.0,
        "uppercase": true,
        "active_word": true
    })
}

fn classic_rules() -> Value {
    json!({
        "max_chars": 42,
        "lines": 2,
        "min_seconds": 1.0,
        "max_seconds": 7.0,
        "cps": 17.0,
        "gap_frames": 2,
        "max_words": 0,
        "pause_seconds": 0.7,
        "linger_seconds": 0.5,
        "chain_seconds": 0.5
    })
}

fn social_rules() -> Value {
    json!({
        "max_chars": 20,
        "lines": 1,
        "min_seconds": 0.4,
        "max_seconds": 3.0,
        "cps": 25.0,
        "gap_frames": 0,
        "max_words": 3,
        "pause_seconds": 0.5,
        "linger_seconds": 0.2,
        "chain_seconds": 0.5
    })
}

pub fn preset(name: &str) -> Option<Value> {
    match name {
        "classic" => Some(json!({"style": classic_style(), "rules": classic_rules()})),
        "social" => Some(json!({"style": social_style(), "rules": social_rules()})),
        _ => None,
    }
}

pub fn default_track(preset_name: &str) -> Value {
    let preset = preset(preset_name).unwrap_or_else(|| preset("classic").expect("classic preset"));
    json!({
        "id": TRACK_ID,
        "enabled": true,
        "style": preset["style"],
        "rules": preset["rules"]
    })
}

fn style_keys() -> BTreeSet<&'static str> {
    [
        "preset",
        "font",
        "size",
        "color",
        "highlight",
        "background",
        "background_opacity",
        "outline",
        "outline_color",
        "x",
        "y",
        "uppercase",
        "active_word",
    ]
    .into_iter()
    .collect()
}

fn rule_keys() -> BTreeSet<&'static str> {
    [
        "max_chars",
        "lines",
        "min_seconds",
        "max_seconds",
        "cps",
        "gap_frames",
        "max_words",
        "pause_seconds",
        "linger_seconds",
        "chain_seconds",
    ]
    .into_iter()
    .collect()
}

fn object_keys(value: &Value) -> Option<BTreeSet<&str>> {
    value
        .as_object()
        .map(|map| map.keys().map(String::as_str).collect())
}

fn color(value: &Value) -> bool {
    value.as_str().is_some_and(|text| {
        text.len() == 7
            && text.starts_with('#')
            && text[1..].bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|value| value.is_finite())
}

fn bounded(value: &Value, low: f64, high: f64) -> bool {
    number(value).is_some_and(|value| low <= value && value <= high)
}

fn whole(value: &Value) -> bool {
    value.as_i64().is_some()
}

fn check_style(style: &Value) -> Option<String> {
    let Some(keys) = object_keys(style) else {
        return Some("style keys".to_string());
    };
    if keys != style_keys() {
        return Some("style keys".to_string());
    }
    let preset_ok = matches!(
        style.get("preset").and_then(Value::as_str),
        Some("classic" | "social")
    );
    let font_ok = matches!(
        style.get("font").and_then(Value::as_str),
        Some("sans" | "sans_bold" | "serif" | "mono")
    );
    if !preset_ok || !font_ok {
        return Some("style preset/font".to_string());
    }
    for key in ["color", "highlight", "background", "outline_color"] {
        if !style.get(key).is_some_and(color) {
            return Some(format!("style {key}"));
        }
    }
    for (key, (low, high)) in [
        ("size", (1.0, 20.0)),
        ("background_opacity", (0.0, 1.0)),
        ("outline", (0.0, 40.0)),
        ("x", (0.0, 100.0)),
        ("y", (0.0, 100.0)),
    ] {
        if !style
            .get(key)
            .is_some_and(|value| bounded(value, low, high))
        {
            return Some(format!("style {key}"));
        }
    }
    if !style.get("uppercase").is_some_and(Value::is_boolean)
        || !style.get("active_word").is_some_and(Value::is_boolean)
    {
        return Some("style flags".to_string());
    }
    None
}

fn check_rules(rules: &Value) -> Option<String> {
    let Some(keys) = object_keys(rules) else {
        return Some("rules keys".to_string());
    };
    if keys != rule_keys() {
        return Some("rules keys".to_string());
    }
    for (key, (low, high)) in [
        ("max_chars", (8.0, 80.0)),
        ("lines", (1.0, 3.0)),
        ("min_seconds", (0.1, 10.0)),
        ("max_seconds", (0.5, 20.0)),
        ("cps", (5.0, 60.0)),
        ("gap_frames", (0.0, 24.0)),
        ("max_words", (0.0, 50.0)),
        ("pause_seconds", (0.1, 5.0)),
        ("linger_seconds", (0.0, 3.0)),
        ("chain_seconds", (0.0, 3.0)),
    ] {
        let Some(value) = rules.get(key) else {
            return Some(format!("rules {key}"));
        };
        if !bounded(value, low, high) {
            return Some(format!("rules {key}"));
        }
        if matches!(key, "max_chars" | "lines" | "gap_frames" | "max_words") && !whole(value) {
            return Some(format!("rules {key}"));
        }
    }
    let min = number(rules.get("min_seconds").unwrap_or(&Value::Null)).unwrap_or(0.0);
    let max = number(rules.get("max_seconds").unwrap_or(&Value::Null)).unwrap_or(0.0);
    if min > max {
        return Some("rules min > max".to_string());
    }
    None
}

fn valid_id(value: &str) -> bool {
    value
        .strip_prefix("st-")
        .is_some_and(|body| body.len() == 8 && body.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

fn check_cue(cue: &Value) -> Option<String> {
    let Some(keys) = object_keys(cue) else {
        return Some("cue keys".to_string());
    };
    let wanted: BTreeSet<&str> = ["id", "start", "end", "text", "words", "edited", "by"]
        .into_iter()
        .collect();
    if keys != wanted {
        return Some("cue keys".to_string());
    }
    if !cue.get("id").and_then(Value::as_str).is_some_and(valid_id) {
        return Some("cue id".to_string());
    }
    for key in ["start", "end"] {
        if !cue
            .get(key)
            .and_then(Value::as_i64)
            .is_some_and(|value| value >= 0)
        {
            return Some("cue frames".to_string());
        }
    }
    if cue.get("end").and_then(Value::as_i64) <= cue.get("start").and_then(Value::as_i64) {
        return Some("cue length".to_string());
    }
    let text = cue.get("text").and_then(Value::as_str).unwrap_or("");
    if text.trim().is_empty() || text.len() > MAX_TEXT {
        return Some("cue text".to_string());
    }
    if !cue.get("edited").is_some_and(Value::is_boolean)
        || !matches!(
            cue.get("by").and_then(Value::as_str),
            Some("artist" | "hermes" | "transcription")
        )
    {
        return Some("cue flags".to_string());
    }
    let Some(words) = cue.get("words").and_then(Value::as_array) else {
        return Some("cue words".to_string());
    };
    if words.len() > MAX_WORDS {
        return Some("cue words".to_string());
    }
    for word in words {
        if object_keys(word) != Some(["w", "start", "end"].into_iter().collect())
            || !word.get("w").is_some_and(Value::is_string)
        {
            return Some("word keys".to_string());
        }
        let start = word.get("start").and_then(Value::as_i64);
        let end = word.get("end").and_then(Value::as_i64);
        let (Some(start), Some(end)) = (start, end) else {
            return Some("word frames".to_string());
        };
        if end < start {
            return Some("word frames".to_string());
        }
    }
    if !words.is_empty() {
        let texts: Vec<&str> = words
            .iter()
            .filter_map(|word| word.get("w").and_then(Value::as_str))
            .collect();
        if texts != tokens(text) {
            return Some("words do not match the text".to_string());
        }
    }
    None
}

pub fn check_document(doc: &Value) -> Option<String> {
    if object_keys(doc) != Some(["schema", "revision", "timelines"].into_iter().collect())
        || doc.get("schema").and_then(Value::as_str) != Some(SCHEMA)
    {
        return Some("document keys".to_string());
    }
    if !doc
        .get("revision")
        .and_then(Value::as_i64)
        .is_some_and(|value| value >= 0)
    {
        return Some("revision".to_string());
    }
    let Some(timelines) = doc.get("timelines").and_then(Value::as_object) else {
        return Some("timelines".to_string());
    };
    if timelines.len() > 200 {
        return Some("timelines".to_string());
    }
    for (timeline_id, entry) in timelines {
        if timeline_id.is_empty()
            || timeline_id.len() > 120
            || object_keys(entry) != Some(["track", "cues"].into_iter().collect())
        {
            return Some("timeline entry".to_string());
        }
        let Some(track) = entry.get("track") else {
            return Some("track".to_string());
        };
        let Some(track_keys) = object_keys(track) else {
            return Some("track".to_string());
        };
        let optional_locked: BTreeSet<&str> = ["id", "enabled", "style", "rules", "locked"]
            .into_iter()
            .collect();
        let without_locked: BTreeSet<&str> =
            ["id", "enabled", "style", "rules"].into_iter().collect();
        if (track_keys != optional_locked && track_keys != without_locked)
            || track.get("id").and_then(Value::as_str) != Some(TRACK_ID)
            || !track.get("enabled").is_some_and(Value::is_boolean)
        {
            return Some("track".to_string());
        }
        if track
            .get("locked")
            .is_some_and(|locked| !locked.is_boolean())
        {
            return Some("track".to_string());
        }
        let Some(style) = track.get("style") else {
            return Some("style keys".to_string());
        };
        let Some(rules) = track.get("rules") else {
            return Some("rules keys".to_string());
        };
        if let Some(problem) = check_style(style).or_else(|| check_rules(rules)) {
            return Some(problem);
        }
        let Some(cues) = entry.get("cues").and_then(Value::as_array) else {
            return Some("cues".to_string());
        };
        if cues.len() > MAX_CUES {
            return Some("cues".to_string());
        }
        let mut ids = BTreeSet::new();
        for (index, cue) in cues.iter().enumerate() {
            if let Some(problem) = check_cue(cue) {
                return Some(format!("cues[{index}]: {problem}"));
            }
            let id = cue.get("id").and_then(Value::as_str).unwrap_or("");
            if !ids.insert(id.to_string()) {
                return Some(format!("cues[{index}]: duplicate id"));
            }
            if index > 0 {
                let previous_end = cues[index - 1].get("end").and_then(Value::as_i64);
                let start = cue.get("start").and_then(Value::as_i64);
                if previous_end > start {
                    return Some(format!("cues[{index}]: overlaps the cue before"));
                }
            }
        }
    }
    None
}

// --- text ---------------------------------------------------------------------

pub fn tokens(text: &str) -> Vec<&str> {
    text.split_whitespace().collect()
}

fn bare(word: &str) -> String {
    word.to_lowercase()
        .chars()
        .filter(|ch| ch.is_alphanumeric() || *ch == '_' || *ch == '\'')
        .collect()
}

fn weak_end(word: &str) -> bool {
    matches!(
        word,
        "a" | "an"
            | "the"
            | "my"
            | "your"
            | "his"
            | "her"
            | "its"
            | "our"
            | "their"
            | "this"
            | "that"
            | "these"
            | "those"
            | "to"
            | "of"
            | "in"
            | "on"
            | "at"
            | "by"
            | "for"
            | "with"
            | "from"
            | "and"
            | "or"
            | "but"
            | "nor"
            | "so"
            | "i"
            | "you"
            | "he"
            | "she"
            | "we"
            | "they"
            | "is"
            | "are"
            | "was"
            | "were"
            | "be"
            | "been"
            | "am"
            | "will"
            | "would"
            | "can"
            | "could"
            | "shall"
            | "should"
            | "may"
            | "might"
            | "must"
            | "do"
            | "does"
            | "did"
            | "has"
            | "have"
            | "had"
            | "not"
            | "mr"
            | "mrs"
            | "ms"
            | "dr"
    )
}

fn good_start(word: &str) -> bool {
    matches!(
        word,
        "and"
            | "or"
            | "but"
            | "nor"
            | "so"
            | "because"
            | "when"
            | "while"
            | "if"
            | "that"
            | "which"
            | "who"
            | "where"
            | "after"
            | "before"
            | "until"
            | "than"
            | "to"
            | "of"
            | "in"
            | "on"
            | "at"
            | "by"
            | "for"
            | "with"
            | "from"
            | "into"
            | "over"
            | "under"
            | "about"
            | "through"
    )
}

fn punctuated(word: &str) -> bool {
    word.chars()
        .last()
        .is_some_and(|ch| matches!(ch, '.' | ',' | ';' | ':' | '!' | '?' | '…'))
}

fn break_score(top: &[&str], bottom: &[&str]) -> f64 {
    let a = top.join(" ").len();
    let b = bottom.join(" ").len();
    let mut score = (a as f64 - b as f64).abs() + if a > b { 4.0 } else { 0.0 };
    let last = top.last().copied().unwrap_or("");
    let first = bottom.first().copied().unwrap_or("");
    if punctuated(last) {
        score -= 30.0;
    } else if weak_end(&bare(last)) {
        score += 25.0;
    }
    if good_start(&bare(first)) {
        score -= 6.0;
    }
    if top.len() == 1 || bottom.len() == 1 {
        score += 8.0;
    }
    score
}

fn wrap(words: &[&str], limit: usize) -> Vec<String> {
    let line = words.join(" ");
    if line.len() <= limit || words.len() == 1 {
        return vec![line];
    }
    let mut best: Option<(f64, usize)> = None;
    for k in 1..words.len() {
        let top = &words[..k];
        let bottom = &words[k..];
        if top.join(" ").len() > limit {
            break;
        }
        if bottom.join(" ").len() > limit {
            continue;
        }
        let score = break_score(top, bottom);
        if best.is_none_or(|(best_score, _)| score < best_score) {
            best = Some((score, k));
        }
    }
    if let Some((_, k)) = best {
        return vec![words[..k].join(" "), words[k..].join(" ")];
    }
    // Too long for two lines: fill greedily (the QC flag 'chars' names it).
    let mut out: Vec<String> = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for word in words {
        let mut trial = current.clone();
        trial.push(word);
        if !current.is_empty() && trial.join(" ").len() > limit {
            out.push(current.join(" "));
            current = Vec::new();
        }
        current.push(word);
    }
    if !current.is_empty() {
        out.push(current.join(" "));
    }
    out
}

/// The cue's lines as shown and exported: typed line breaks kept; an
/// over-long line is broken at the best point.
pub fn layout_lines(text: &str, rules: &Value) -> Vec<String> {
    let limit = rules.get("max_chars").and_then(Value::as_u64).unwrap_or(42) as usize;
    let mut out: Vec<String> = Vec::new();
    for typed in text.split('\n') {
        let words: Vec<&str> = typed.split_whitespace().collect();
        if words.is_empty() {
            continue;
        }
        out.extend(wrap(&words, limit));
    }
    if out.is_empty() {
        vec![text.trim().to_string()]
    } else {
        out
    }
}

pub fn fits(words: &[&str], rules: &Value) -> bool {
    let lines = layout_lines(&words.join(" "), rules);
    let max_lines = rules.get("lines").and_then(Value::as_u64).unwrap_or(2) as usize;
    let max_chars = rules.get("max_chars").and_then(Value::as_u64).unwrap_or(42) as usize;
    lines.len() <= max_lines && lines.iter().all(|line| line.len() <= max_chars)
}

pub fn display_text(text: &str, rules: &Value) -> String {
    layout_lines(text, rules).join("\n")
}

// --- time ---------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Rate {
    pub num: i64,
    pub den: i64,
}

impl Rate {
    pub fn of(rate: &Value) -> Self {
        Self {
            num: rate.get("num").and_then(Value::as_i64).unwrap_or(1),
            den: rate.get("den").and_then(Value::as_i64).unwrap_or(1),
        }
    }
}

fn round_half_even(numerator: i128, denominator: i128) -> i128 {
    if denominator == 0 {
        return 0;
    }
    let (mut quotient, remainder) = (
        numerator.div_euclid(denominator),
        numerator.rem_euclid(denominator),
    );
    let twice = remainder * 2;
    if twice > denominator || (twice == denominator && quotient % 2 != 0) {
        quotient += 1;
    }
    quotient
}

fn ceil_div(numerator: i128, denominator: i128) -> i128 {
    if denominator == 0 {
        return 0;
    }
    let (quotient, remainder) = (
        numerator.div_euclid(denominator),
        numerator.rem_euclid(denominator),
    );
    if remainder > 0 {
        quotient + 1
    } else {
        quotient
    }
}

/// `Fraction(seconds).limit_denominator(100000) * rate`, rounded like Python.
pub fn frames_of(seconds: f64, rate: &Value) -> i64 {
    let rate = Rate::of(rate);
    let scaled = (seconds * 100_000.0).round() as i128;
    round_half_even(scaled * rate.num as i128, 100_000 * rate.den as i128) as i64
}

/// The millisecond of a frame's start, rounded half up.
pub fn ms_of(frame: i64, rate: &Value) -> i64 {
    let rate = Rate::of(rate);
    let numerator = 2 * frame as i128 * 1000 * rate.den as i128 + rate.num as i128;
    (numerator.div_euclid(2 * rate.num as i128)) as i64
}

pub fn frame_of_ms(ms: i64, rate: &Value) -> i64 {
    let rate = Rate::of(rate);
    let numerator = 2 * ms as i128 * rate.num as i128 + 1000 * rate.den as i128;
    (numerator.div_euclid(2000 * rate.den as i128)) as i64
}

fn stamp(ms: i64, sep: char) -> String {
    let (hours, rest) = (ms / 3_600_000, ms % 3_600_000);
    let (minutes, rest) = (rest / 60_000, rest % 60_000);
    let (seconds, millis) = (rest / 1000, rest % 1000);
    format!("{hours:02}:{minutes:02}:{seconds:02}{sep}{millis:03}")
}

/// SubRip: numbered cues, HH:MM:SS,mmm, the lines as shown.
pub fn srt(cues: &[Value], rate: &Value, rules: &Value, style: Option<&Value>) -> String {
    let mut parts: Vec<String> = Vec::new();
    for (number, cue) in cues.iter().enumerate() {
        let mut text = display_text(cue.get("text").and_then(Value::as_str).unwrap_or(""), rules);
        if style
            .and_then(|style| style.get("uppercase"))
            .and_then(Value::as_bool)
            == Some(true)
        {
            text = text.to_uppercase();
        }
        let start = ms_of(cue.get("start").and_then(Value::as_i64).unwrap_or(0), rate);
        let end = ms_of(cue.get("end").and_then(Value::as_i64).unwrap_or(0), rate);
        parts.push(format!(
            "{}\n{} --> {}\n{}\n",
            number + 1,
            stamp(start, ','),
            stamp(end, ','),
            text
        ));
    }
    parts.join("\n")
}

/// WebVTT (W3C): header, cue ids, HH:MM:SS.mmm, line:/position: from the
/// track style; '&', '<', '>' escaped.
pub fn vtt(cues: &[Value], rate: &Value, rules: &Value, style: Option<&Value>) -> String {
    let mut out: Vec<String> = vec!["WEBVTT".to_string(), String::new()];
    let settings = style
        .map(|style| {
            let y = style.get("y").and_then(Value::as_f64).unwrap_or(0.0);
            let x = style.get("x").and_then(Value::as_f64).unwrap_or(0.0);
            format!(
                " line:{}% position:{}% align:center",
                round_half_even((y * 2.0) as i128, 2),
                round_half_even((x * 2.0) as i128, 2)
            )
        })
        .unwrap_or_default();
    for cue in cues {
        let mut text = display_text(cue.get("text").and_then(Value::as_str).unwrap_or(""), rules);
        if style
            .and_then(|style| style.get("uppercase"))
            .and_then(Value::as_bool)
            == Some(true)
        {
            text = text.to_uppercase();
        }
        let text = text
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        let start = ms_of(cue.get("start").and_then(Value::as_i64).unwrap_or(0), rate);
        let end = ms_of(cue.get("end").and_then(Value::as_i64).unwrap_or(0), rate);
        out.push(
            cue.get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        );
        out.push(format!(
            "{} --> {}{}",
            stamp(start, '.'),
            stamp(end, '.'),
            settings
        ));
        out.push(text);
        out.push(String::new());
    }
    out.join("\n")
}

// --- QC -----------------------------------------------------------------------

/// The flags of one cue: `cps`, `chars`, `short`, `long`.
pub fn qc(cue: &Value, rate: &Value, rules: &Value) -> Vec<String> {
    let mut flags = Vec::new();
    let start = cue.get("start").and_then(Value::as_i64).unwrap_or(0);
    let end = cue.get("end").and_then(Value::as_i64).unwrap_or(0);
    let text = cue.get("text").and_then(Value::as_str).unwrap_or("");
    let seconds = (end - start) as f64 / (Rate::of(rate).num as f64 / Rate::of(rate).den as f64);
    let chars = text.replace('\n', " ").trim().chars().count() as f64;
    let cps = rules.get("cps").and_then(Value::as_f64).unwrap_or(0.0);
    if seconds > 0.0 && chars / seconds > cps + 0.01 {
        flags.push("cps".to_string());
    }
    let lines = layout_lines(text, rules);
    let max_lines = rules.get("lines").and_then(Value::as_u64).unwrap_or(2) as usize;
    let max_chars = rules.get("max_chars").and_then(Value::as_u64).unwrap_or(42) as usize;
    if lines.len() > max_lines || lines.iter().any(|line| line.chars().count() > max_chars) {
        flags.push("chars".to_string());
    }
    let min = rules
        .get("min_seconds")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    if end - start < frames_of(min, rate) {
        flags.push("short".to_string());
    }
    let max = rules
        .get("max_seconds")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    if end - start > frames_of(max, rate) {
        flags.push("long".to_string());
    }
    flags
}

// --- building cues from timed words ------------------------------------------

pub fn new_id(taken: &BTreeSet<String>) -> String {
    loop {
        let candidate = format!("st-{}", token_hex(4));
        if !taken.contains(&candidate) {
            return candidate;
        }
    }
}

fn word_start(word: &Value) -> i64 {
    word.get("start").and_then(Value::as_i64).unwrap_or(0)
}

fn word_end(word: &Value) -> i64 {
    word.get("end").and_then(Value::as_i64).unwrap_or(0)
}

fn word_text(word: &Value) -> &str {
    word.get("w").and_then(Value::as_str).unwrap_or("")
}

fn sentence_end(word: &str) -> bool {
    word.chars()
        .last()
        .is_some_and(|ch| matches!(ch, '.' | '!' | '?' | '…'))
}

/// Split record-frame words into cues by the rules, then time each cue.
pub fn build_cues(
    words: &[Value],
    rate: &Value,
    rules: &Value,
    cuts: &[i64],
    limit_end: Option<i64>,
    taken: &[String],
) -> Vec<Value> {
    let mut words: Vec<&Value> = words
        .iter()
        .filter(|word| !word_text(word).trim().is_empty())
        .collect();
    words.sort_by_key(|word| (word_start(word), word_end(word)));
    let mut cuts: Vec<i64> = cuts.to_vec();
    cuts.sort_unstable();
    cuts.dedup();
    let pause = frames_of(
        rules
            .get("pause_seconds")
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
        rate,
    );
    let max_frames = frames_of(
        rules
            .get("max_seconds")
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
        rate,
    );
    let max_words = rules.get("max_words").and_then(Value::as_u64).unwrap_or(0) as usize;
    let max_chars = rules.get("max_chars").and_then(Value::as_u64).unwrap_or(42) as i64;
    let cut_between = |a: i64, b: i64| cuts.iter().any(|cut| a <= *cut && *cut <= b);
    let mut groups: Vec<Vec<&Value>> = Vec::new();
    let mut current: Vec<&Value> = Vec::new();
    for word in words {
        if !current.is_empty() {
            let previous = current[current.len() - 1];
            let mut text_now: Vec<&str> = current.iter().map(|word| word_text(word)).collect();
            let mut trial = text_now.clone();
            trial.push(word_text(word));
            let end_now = word_end(word);
            let first_start = word_start(current[0]);
            let reasons = [
                word_start(word) - word_end(previous) >= pause,
                cut_between(word_end(previous), word_start(word)),
                !fits(&trial, rules),
                end_now - first_start > max_frames,
                max_words > 0 && current.len() >= max_words,
                sentence_end(word_text(previous))
                    && (text_now.join(" ").len() as i64) >= max_chars / 2,
            ];
            if reasons.iter().any(|reason| *reason) {
                groups.push(std::mem::take(&mut current));
            }
            text_now.clear();
        }
        current.push(word);
    }
    if !current.is_empty() {
        groups.push(current);
    }

    let mut taken: BTreeSet<String> = taken.iter().cloned().collect();
    let gap = rules.get("gap_frames").and_then(Value::as_i64).unwrap_or(0);
    let linger = frames_of(
        rules
            .get("linger_seconds")
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
        rate,
    );
    let chain = frames_of(
        rules
            .get("chain_seconds")
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
        rate,
    );
    let min_frames = frames_of(
        rules
            .get("min_seconds")
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
        rate,
    );
    let cps = rules.get("cps").and_then(Value::as_f64).unwrap_or(1.0);
    let rate_value = Rate::of(rate);
    let mut cues: Vec<Value> = Vec::new();
    for group in groups {
        let id = new_id(&taken);
        taken.insert(id.clone());
        let text = display_text(
            &group
                .iter()
                .map(|word| word_text(word))
                .collect::<Vec<_>>()
                .join(" "),
            rules,
        );
        let start = word_start(group[0]);
        let end = word_end(group[group.len() - 1]).max(start + 1);
        let words: Vec<Value> = group
            .iter()
            .map(|word| {
                json!({
                    "w": word_text(word),
                    "start": word_start(word),
                    "end": word_end(word)
                })
            })
            .collect();
        cues.push(json!({
            "id": id,
            "start": start,
            "end": end,
            "text": text,
            "words": words,
            "edited": false,
            "by": "transcription"
        }));
    }
    for index in 0..cues.len() {
        let speech_end = cues[index].get("end").and_then(Value::as_i64).unwrap_or(0);
        let start = cues[index]
            .get("start")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let text = cues[index]
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("");
        let chars = text.replace('\n', " ").chars().count() as i128;
        let reading = ceil_div(
            chars * rate_value.num as i128 * 1000,
            (cps * 1000.0).round() as i128 * rate_value.den as i128,
        );
        let mut target = (speech_end + linger)
            .max(start + min_frames)
            .max(start + reading as i64);
        target = target.min((start + max_frames).max(speech_end));
        let next = cues
            .get(index + 1)
            .map(|cue| cue.get("start").and_then(Value::as_i64).unwrap_or(0));
        if let Some(next) = next {
            target = target.min(next - gap);
            if next - gap - target < chain {
                target = next - gap;
            }
        }
        if let Some(cut) = cuts
            .iter()
            .copied()
            .find(|cut| speech_end <= *cut && *cut < target)
        {
            target = cut;
        }
        if let Some(limit) = limit_end {
            target = target.min(limit);
        }
        let end = target.max(match next {
            None => speech_end,
            Some(next) => speech_end.min(next - gap),
        });
        cues[index]["end"] = Value::from(end.max(start + 1));
    }
    cues
}

/// A new transcription of `[lo, hi)`: unedited cues in that range are
/// replaced; every edited cue stays and new cues that would overlap it are
/// dropped.
pub fn merge_transcription(
    existing: &[Value],
    new: &[Value],
    lo: i64,
    hi: i64,
) -> (Vec<Value>, Value) {
    let mut kept: Vec<Value> = existing
        .iter()
        .filter(|cue| {
            cue.get("edited").and_then(Value::as_bool) == Some(true)
                || cue.get("end").and_then(Value::as_i64).unwrap_or(0) <= lo
                || cue.get("start").and_then(Value::as_i64).unwrap_or(0) >= hi
        })
        .cloned()
        .collect();
    let replaced = existing.len() - kept.len();
    let mut added = 0;
    for cue in new {
        let start = cue.get("start").and_then(Value::as_i64).unwrap_or(0);
        let end = cue.get("end").and_then(Value::as_i64).unwrap_or(0);
        let clashes: Vec<&Value> = kept
            .iter()
            .filter(|other| {
                start < other.get("end").and_then(Value::as_i64).unwrap_or(0)
                    && other.get("start").and_then(Value::as_i64).unwrap_or(0) < end
            })
            .collect();
        if !clashes.is_empty() {
            if clashes
                .iter()
                .all(|other| other.get("edited").and_then(Value::as_bool) != Some(true))
            {
                continue;
            }
            let words: &[Value] = cue
                .get("words")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let inside = words
                .iter()
                .filter(|word| {
                    let mid = (word_start(word) as f64 + word_end(word) as f64) / 2.0;
                    clashes.iter().any(|other| {
                        other.get("start").and_then(Value::as_i64).unwrap_or(0) as f64 <= mid
                            && mid < other.get("end").and_then(Value::as_i64).unwrap_or(0) as f64
                    })
                })
                .count();
            if !words.is_empty() && inside * 2 >= words.len() {
                continue;
            }
            let mut start = start;
            let mut end = end;
            for other in &clashes {
                let other_start = other.get("start").and_then(Value::as_i64).unwrap_or(0);
                let other_end = other.get("end").and_then(Value::as_i64).unwrap_or(0);
                if other_start <= start && start < other_end {
                    start = other_end;
                }
                if other_start < end && end <= other_end {
                    end = other_start;
                }
            }
            let words: Vec<Value> = words
                .iter()
                .filter(|word| word_start(word) >= start && word_end(word) <= end)
                .cloned()
                .collect();
            if end - start < 1
                || words.is_empty()
                || kept.iter().any(|other| {
                    start < other.get("end").and_then(Value::as_i64).unwrap_or(0)
                        && other.get("start").and_then(Value::as_i64).unwrap_or(0) < end
                })
            {
                continue;
            }
            let text = words.iter().map(word_text).collect::<Vec<_>>().join(" ");
            let mut rebuilt = cue.clone();
            rebuilt["start"] = Value::from(start);
            rebuilt["end"] = Value::from(end);
            rebuilt["words"] = Value::Array(words);
            rebuilt["text"] = Value::String(text);
            kept.push(rebuilt);
        } else {
            kept.push(cue.clone());
        }
        added += 1;
    }
    kept.sort_by_key(|cue| cue.get("start").and_then(Value::as_i64).unwrap_or(0));
    let kept_edited = kept
        .iter()
        .filter(|cue| cue.get("edited").and_then(Value::as_bool) == Some(true))
        .count();
    (
        kept,
        json!({"replaced": replaced, "added": added, "kept_edited": kept_edited}),
    )
}

// --- edits (hand = Hermes) ----------------------------------------------------

fn find(cues: &[Value], cue_id: Option<&str>, index: usize) -> Result<usize, SubtitleRefusal> {
    cues.iter()
        .position(|cue| cue.get("id").and_then(Value::as_str) == cue_id)
        .ok_or_else(|| {
            SubtitleRefusal::at(
                "cue_unknown",
                &format!("ops[{index}]: no cue {}", cue_id.unwrap_or("")),
                index,
            )
        })
}

fn int(
    value: Option<&Value>,
    name: &str,
    index: usize,
    low: Option<i64>,
) -> Result<i64, SubtitleRefusal> {
    let Some(Value::Number(number)) = value else {
        return Err(SubtitleRefusal::at(
            "invalid_op",
            &format!(
                "ops[{index}]: {name} must be a whole frame{}",
                low.map(|low| format!(" >= {low}")).unwrap_or_default()
            ),
            index,
        ));
    };
    let Some(value) = number.as_i64() else {
        return Err(SubtitleRefusal::at(
            "invalid_op",
            &format!(
                "ops[{index}]: {name} must be a whole frame{}",
                low.map(|low| format!(" >= {low}")).unwrap_or_default()
            ),
            index,
        ));
    };
    if low.is_some_and(|low| value < low) {
        return Err(SubtitleRefusal::at(
            "invalid_op",
            &format!(
                "ops[{index}]: {name} must be a whole frame{}",
                low.map(|low| format!(" >= {low}")).unwrap_or_default()
            ),
            index,
        ));
    }
    Ok(value)
}

fn op_text(value: Option<&Value>, index: usize) -> Result<String, SubtitleRefusal> {
    let Some(value) = value.and_then(Value::as_str) else {
        return Err(SubtitleRefusal::at(
            "invalid_op",
            &format!("ops[{index}]: text must be a string"),
            index,
        ));
    };
    let text = value
        .replace("\r\n", "\n")
        .split('\n')
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n")
        .trim_matches('\n')
        .to_string();
    if text.trim().is_empty() {
        return Err(SubtitleRefusal::at(
            "text_empty",
            &format!("ops[{index}]: the text is empty (delete the cue instead)"),
            index,
        ));
    }
    if text.len() > MAX_TEXT {
        return Err(SubtitleRefusal::at(
            "text_too_long",
            &format!("ops[{index}]: at most {MAX_TEXT} characters"),
            index,
        ));
    }
    if tokens(&text).len() > MAX_WORDS {
        return Err(SubtitleRefusal::at(
            "text_too_long",
            &format!("ops[{index}]: at most {MAX_WORDS} words"),
            index,
        ));
    }
    Ok(text)
}

/// Python's `difflib.SequenceMatcher(a=..., b=..., autojunk=False).get_matching_blocks()`.
fn matching_blocks(a: &[String], b: &[String]) -> Vec<(usize, usize, usize)> {
    fn longest(
        a: &[String],
        b: &[String],
        alo: usize,
        ahi: usize,
        blo: usize,
        bhi: usize,
    ) -> (usize, usize, usize) {
        let mut best = (alo, blo, 0);
        let mut j2len: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
        #[allow(clippy::needless_range_loop)]
        for i in alo..ahi {
            let mut new_j2len: std::collections::HashMap<usize, usize> =
                std::collections::HashMap::new();
            #[allow(clippy::needless_range_loop)]
            for j in blo..bhi {
                if a[i] == b[j] {
                    let k = if j > 0 {
                        j2len.get(&(j - 1)).copied().unwrap_or(0) + 1
                    } else {
                        1
                    };
                    new_j2len.insert(j, k);
                    if k > best.2 {
                        best = (i + 1 - k, j + 1 - k, k);
                    }
                }
            }
            j2len = new_j2len;
        }
        best
    }

    fn walk(
        a: &[String],
        b: &[String],
        alo: usize,
        ahi: usize,
        blo: usize,
        bhi: usize,
        out: &mut Vec<(usize, usize, usize)>,
    ) {
        let (i, j, size) = longest(a, b, alo, ahi, blo, bhi);
        if size > 0 {
            walk(a, b, alo, i, blo, j, out);
            out.push((i, j, size));
            walk(a, b, i + size, ahi, j + size, bhi, out);
        }
    }

    let mut out = Vec::new();
    walk(a, b, 0, a.len(), 0, b.len(), &mut out);
    out.push((a.len(), b.len(), 0));
    out
}

/// Words of a typed text: a word that matches the old words keeps its time;
/// the others share the time between their timed neighbours by their length.
pub fn retime_words(old: &[Value], text: &str, start: i64, end: i64) -> Vec<Value> {
    let new: Vec<&str> = tokens(text);
    if new.is_empty() {
        return Vec::new();
    }
    if old.len() == new.len() {
        return new
            .iter()
            .zip(old)
            .map(
                |(text, word)| json!({"w": text, "start": word_start(word), "end": word_end(word)}),
            )
            .collect();
    }
    let old_bare: Vec<String> = old.iter().map(|word| bare(word_text(word))).collect();
    let new_bare: Vec<String> = new.iter().map(|word| bare(word)).collect();
    let mut times: Vec<Option<(i64, i64)>> = vec![None; new.len()];
    for (a, b, size) in matching_blocks(&old_bare, &new_bare) {
        for k in 0..size {
            if b + k < times.len() && a + k < old.len() {
                times[b + k] = Some((word_start(&old[a + k]), word_end(&old[a + k])));
            }
        }
    }
    let mut out: Vec<Value> = Vec::new();
    let mut i = 0;
    while i < new.len() {
        if let Some((at, to)) = times[i] {
            out.push(json!({"w": new[i], "start": at, "end": to}));
            i += 1;
            continue;
        }
        let mut j = i;
        while j < new.len() && times[j].is_none() {
            j += 1;
        }
        let lo = out.last().map(word_end).unwrap_or(start);
        let mut hi = times
            .get(j)
            .and_then(|time| *time)
            .map(|(at, _)| at)
            .unwrap_or(end);
        hi = hi.max(lo);
        let span = hi - lo;
        let run = &new[i..j];
        let total: i64 = run.iter().map(|word| word.len() as i64 + 1).sum();
        let mut at = lo;
        let mut acc: i64 = 0;
        for word in run {
            acc += word.len() as i64 + 1;
            let next = lo + (span * acc) / total;
            out.push(json!({"w": word, "start": at, "end": at.max(next)}));
            at = at.max(next);
        }
        i = j;
    }
    out
}

fn sorted_ok(cues: &mut [Value], index: usize) -> Result<(), SubtitleRefusal> {
    cues.sort_by_key(|cue| {
        (
            cue.get("start").and_then(Value::as_i64),
            cue.get("end").and_then(Value::as_i64),
        )
    });
    for pair in cues.windows(2) {
        let first = &pair[0];
        let second = &pair[1];
        if first.get("end").and_then(Value::as_i64).unwrap_or(0)
            > second.get("start").and_then(Value::as_i64).unwrap_or(0)
        {
            return Err(SubtitleRefusal::at(
                "overlap",
                &format!(
                    "ops[{index}]: {} and {} would overlap",
                    first.get("id").and_then(Value::as_str).unwrap_or(""),
                    second.get("id").and_then(Value::as_str).unwrap_or("")
                ),
                index,
            ));
        }
    }
    Ok(())
}

fn clamp_words(cue: &mut Value) {
    let start = cue.get("start").and_then(Value::as_i64).unwrap_or(0);
    let end = cue.get("end").and_then(Value::as_i64).unwrap_or(0);
    if let Some(words) = cue.get_mut("words").and_then(Value::as_array_mut) {
        for word in words {
            let word_start = word_start(word).clamp(start, end);
            let word_end = word_end(word).clamp(word_start, end);
            word["start"] = Value::from(word_start);
            word["end"] = Value::from(word_end);
        }
    }
}

fn track_style(entry: &Value) -> Value {
    entry
        .get("track")
        .and_then(|track| track.get("style"))
        .cloned()
        .unwrap_or(Value::Null)
}

fn track_rules(entry: &Value) -> Value {
    entry
        .get("track")
        .and_then(|track| track.get("rules"))
        .cloned()
        .unwrap_or(Value::Null)
}

/// Apply edit verbs to one cut's subtitle entry, atomically (a refusal leaves
/// the entry as it was).
pub fn apply_ops(
    entry: &Value,
    ops: &[Value],
    by: &str,
    rate: &Value,
    cuts: &[i64],
    total_frames: Option<i64>,
) -> Result<(Value, Vec<Value>), SubtitleRefusal> {
    let mut entry = entry.clone();
    let mut results: Vec<Value> = Vec::new();
    for (index, op) in ops.iter().enumerate() {
        let Some(verb) = op
            .get("op")
            .and_then(Value::as_str)
            .filter(|verb| VERBS.contains(verb))
        else {
            return Err(SubtitleRefusal::at(
                "invalid_op",
                &format!("ops[{index}]: op must be one of {}", VERBS.join(", ")),
                index,
            ));
        };
        let locked = entry
            .get("track")
            .and_then(|track| track.get("locked"))
            .and_then(Value::as_bool)
            == Some(true);
        if locked
            && (verb != "set_track"
                || op.as_object().is_some_and(|object| {
                    object
                        .keys()
                        .any(|key| !matches!(key.as_str(), "op" | "locked" | "enabled"))
                }))
        {
            return Err(SubtitleRefusal::at(
                "locked",
                &format!("ops[{index}]: track {TRACK_ID} is locked"),
                index,
            ));
        }
        if verb == "set_track" {
            if let Some(locked) = op.get("locked") {
                if !locked.is_boolean() {
                    return Err(SubtitleRefusal::at(
                        "invalid_op",
                        &format!("ops[{index}]: locked is true or false"),
                        index,
                    ));
                }
                entry["track"]["locked"] = locked.clone();
            }
            if let Some(preset_name) = op.get("preset") {
                let Some(name) = preset_name.as_str().filter(|name| preset(name).is_some()) else {
                    return Err(SubtitleRefusal::at(
                        "preset_unknown",
                        &format!("ops[{index}]: preset must be classic or social"),
                        index,
                    ));
                };
                let preset = preset(name).expect("checked preset");
                entry["track"]["style"] = preset["style"].clone();
                entry["track"]["rules"] = preset["rules"].clone();
            }
            if let Some(enabled) = op.get("enabled") {
                if !enabled.is_boolean() {
                    return Err(SubtitleRefusal::at(
                        "invalid_op",
                        &format!("ops[{index}]: enabled is true or false"),
                        index,
                    ));
                }
                entry["track"]["enabled"] = enabled.clone();
            }
            for (key, check) in [
                ("style", check_style as fn(&Value) -> Option<String>),
                ("rules", check_rules as fn(&Value) -> Option<String>),
            ] {
                let Some(patch) = op.get(key) else {
                    continue;
                };
                let holder = if key == "style" {
                    track_style(&entry)
                } else {
                    track_rules(&entry)
                };
                let valid_patch = patch.as_object().is_some_and(|object| {
                    object.keys().all(|patch_key| {
                        holder
                            .as_object()
                            .is_some_and(|holder| holder.contains_key(patch_key))
                            && patch_key != "preset"
                    })
                });
                if !valid_patch {
                    return Err(SubtitleRefusal::at(
                        &format!("{key}_invalid"),
                        &format!("ops[{index}]: unknown {key} key"),
                        index,
                    ));
                }
                let mut trial = holder.as_object().cloned().unwrap_or_default();
                for (patch_key, value) in patch.as_object().expect("object") {
                    trial.insert(patch_key.clone(), value.clone());
                }
                let trial = Value::Object(trial);
                if let Some(problem) = check(&trial) {
                    return Err(SubtitleRefusal::at(
                        &format!("{key}_invalid"),
                        &format!("ops[{index}]: {problem}"),
                        index,
                    ));
                }
                entry["track"][key] = trial;
            }
            results.push(json!({"op": verb, "track": entry["track"].clone()}));
            continue;
        }
        let mut cues: Vec<Value> = entry
            .get("cues")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if verb == "add" {
            let start = int(op.get("start"), "start", index, Some(0))?;
            let end = int(op.get("end"), "end", index, Some(1))?;
            if end <= start {
                return Err(SubtitleRefusal::at(
                    "invalid_op",
                    &format!("ops[{index}]: end must be after start"),
                    index,
                ));
            }
            let text = op_text(op.get("text"), index)?;
            let taken: BTreeSet<String> = cues
                .iter()
                .filter_map(|cue| cue.get("id").and_then(Value::as_str))
                .map(ToString::to_string)
                .collect();
            let cue = json!({
                "id": new_id(&taken),
                "start": start,
                "end": end,
                "text": text,
                "words": retime_words(&[], &text, start, end),
                "edited": true,
                "by": by
            });
            cues.push(cue.clone());
            sorted_ok(&mut cues, index)?;
            entry["cues"] = Value::Array(cues);
            results.push(json!({"op": verb, "id": cue["id"].clone()}));
            continue;
        }
        if verb == "resplit" {
            let lo = int(op.get("in_frame"), "in_frame", index, Some(0))?;
            let hi = match op.get("out_frame").filter(|value| !value.is_null()) {
                Some(value) => int(Some(value), "out_frame", index, Some(1))?,
                None => {
                    cues.iter()
                        .map(|cue| cue.get("end").and_then(Value::as_i64).unwrap_or(0))
                        .max()
                        .unwrap_or(0)
                        + 1
                }
            };
            let words: Vec<Value> = cues
                .iter()
                .filter(|cue| {
                    cue.get("edited").and_then(Value::as_bool) != Some(true)
                        && cue.get("start").and_then(Value::as_i64).unwrap_or(0) >= lo
                        && cue.get("end").and_then(Value::as_i64).unwrap_or(0) <= hi
                })
                .flat_map(|cue| {
                    cue.get("words")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                })
                .collect();
            let rules = track_rules(&entry);
            let fresh = build_cues(
                &words,
                rate,
                &rules,
                cuts,
                total_frames,
                &cues
                    .iter()
                    .filter_map(|cue| cue.get("id").and_then(Value::as_str))
                    .map(ToString::to_string)
                    .collect::<Vec<_>>(),
            );
            let (merged, counts) = merge_transcription(&cues, &fresh, lo, hi);
            entry["cues"] = Value::Array(merged);
            let mut result = json!({"op": verb});
            if let Some(counts) = counts.as_object() {
                for (key, value) in counts {
                    result[key] = value.clone();
                }
            }
            results.push(result);
            continue;
        }
        if verb == "merge" {
            let Some(ids) = op.get("ids").and_then(Value::as_array) else {
                return Err(SubtitleRefusal::at(
                    "invalid_op",
                    &format!("ops[{index}]: merge takes ids (two or more cues)"),
                    index,
                ));
            };
            let unique: BTreeSet<String> = ids.iter().map(|id| id.to_string()).collect();
            if ids.len() < 2 || unique.len() != ids.len() {
                return Err(SubtitleRefusal::at(
                    "invalid_op",
                    &format!("ops[{index}]: merge takes ids (two or more cues)"),
                    index,
                ));
            }
            let mut picked: Vec<usize> = Vec::new();
            for id in ids {
                picked.push(find(&cues, id.as_str(), index)?);
            }
            picked.sort_unstable();
            if picked != (picked[0]..picked[0] + picked.len()).collect::<Vec<_>>() {
                return Err(SubtitleRefusal::at(
                    "not_adjacent",
                    &format!("ops[{index}]: the cues to merge are not neighbours"),
                    index,
                ));
            }
            let parts: Vec<Value> = picked
                .iter()
                .map(|position| cues[*position].clone())
                .collect();
            let text = parts
                .iter()
                .map(|part| {
                    part.get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect::<Vec<_>>()
                .join(" ");
            if text.len() > MAX_TEXT {
                return Err(SubtitleRefusal::at(
                    "text_too_long",
                    &format!("ops[{index}]: the merged text is longer than {MAX_TEXT} characters"),
                    index,
                ));
            }
            let words: Vec<Value> = if parts.iter().all(|part| {
                part.get("words")
                    .and_then(Value::as_array)
                    .is_some_and(|words| !words.is_empty())
            }) {
                parts
                    .iter()
                    .flat_map(|part| {
                        part.get("words")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default()
                    })
                    .collect()
            } else {
                retime_words(
                    &[],
                    &text,
                    parts[0].get("start").and_then(Value::as_i64).unwrap_or(0),
                    parts[parts.len() - 1]
                        .get("end")
                        .and_then(Value::as_i64)
                        .unwrap_or(0),
                )
            };
            let merged = json!({
                "id": parts[0]["id"],
                "start": parts[0]["start"],
                "end": parts[parts.len() - 1]["end"],
                "text": text,
                "words": words,
                "edited": true,
                "by": by
            });
            let removed: Vec<Value> = parts[1..].iter().map(|part| part["id"].clone()).collect();
            cues.splice(picked[0]..=picked[picked.len() - 1], [merged.clone()]);
            entry["cues"] = Value::Array(cues);
            results.push(json!({"op": verb, "id": merged["id"], "removed": removed}));
            continue;
        }
        let position = find(&cues, op.get("id").and_then(Value::as_str), index)?;
        let cue_id = cues[position]
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if verb == "delete" {
            cues.remove(position);
            entry["cues"] = Value::Array(cues);
            results.push(json!({"op": verb, "id": cue_id}));
            continue;
        }
        if verb == "set_text" {
            let text = op_text(op.get("text"), index)?;
            let start = cues[position]
                .get("start")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let end = cues[position]
                .get("end")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let words: Vec<Value> = cues[position]
                .get("words")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            cues[position]["words"] = Value::Array(retime_words(&words, &text, start, end));
            cues[position]["text"] = Value::String(text);
        } else if verb == "set_times" {
            let start = match op.get("start").filter(|value| !value.is_null()) {
                Some(value) => int(Some(value), "start", index, Some(0))?,
                None => cues[position]
                    .get("start")
                    .and_then(Value::as_i64)
                    .unwrap_or(0),
            };
            let end = match op.get("end").filter(|value| !value.is_null()) {
                Some(value) => int(Some(value), "end", index, Some(1))?,
                None => cues[position]
                    .get("end")
                    .and_then(Value::as_i64)
                    .unwrap_or(0),
            };
            if end <= start {
                return Err(SubtitleRefusal::at(
                    "invalid_op",
                    &format!("ops[{index}]: end must be after start"),
                    index,
                ));
            }
            cues[position]["start"] = Value::from(start);
            cues[position]["end"] = Value::from(end);
            clamp_words(&mut cues[position]);
        } else if verb == "move" {
            let delta = int(op.get("delta"), "delta", index, None)?;
            let start = cues[position]
                .get("start")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if start + delta < 0 {
                return Err(SubtitleRefusal::at(
                    "invalid_op",
                    &format!("ops[{index}]: the cue would start before the cut"),
                    index,
                ));
            }
            cues[position]["start"] = Value::from(start + delta);
            let end = cues[position]
                .get("end")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            cues[position]["end"] = Value::from(end + delta);
            if let Some(words) = cues[position]
                .get_mut("words")
                .and_then(Value::as_array_mut)
            {
                for word in words {
                    word["start"] = Value::from(word_start(word) + delta);
                    word["end"] = Value::from(word_end(word) + delta);
                }
            }
        } else if verb == "split" {
            let at = int(op.get("at_frame"), "at_frame", index, Some(0))?;
            let start = cues[position]
                .get("start")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let end = cues[position]
                .get("end")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if !(start < at && at < end) {
                return Err(SubtitleRefusal::at(
                    "split_outside",
                    &format!("ops[{index}]: at_frame must lie inside the cue"),
                    index,
                ));
            }
            let existing: Vec<Value> = cues[position]
                .get("words")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let words = if existing.is_empty() {
                retime_words(
                    &[],
                    cues[position]
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                    start,
                    end,
                )
            } else {
                existing
            };
            if words.len() < 2 {
                return Err(SubtitleRefusal::at(
                    "split_one_word",
                    &format!("ops[{index}]: a one-word cue cannot be split"),
                    index,
                ));
            }
            let k = words
                .iter()
                .filter(|word| (word_start(word) as f64 + word_end(word) as f64) / 2.0 < at as f64)
                .count();
            let k = k.clamp(1, words.len() - 1);
            let left_words = words[..k].to_vec();
            let right_words = words[k..].to_vec();
            let left_text = left_words
                .iter()
                .map(word_text)
                .collect::<Vec<_>>()
                .join(" ");
            let right_text = right_words
                .iter()
                .map(word_text)
                .collect::<Vec<_>>()
                .join(" ");
            let taken: BTreeSet<String> = cues
                .iter()
                .filter_map(|cue| cue.get("id").and_then(Value::as_str))
                .map(ToString::to_string)
                .collect();
            let right_id = new_id(&taken);
            let mut left = json!({
                "id": cue_id,
                "start": start,
                "end": at,
                "text": left_text,
                "words": left_words,
                "edited": true,
                "by": by
            });
            let mut right = json!({
                "id": right_id,
                "start": at,
                "end": end,
                "text": right_text,
                "words": right_words,
                "edited": true,
                "by": by
            });
            clamp_words(&mut left);
            clamp_words(&mut right);
            cues.splice(position..=position, [left.clone(), right]);
            sorted_ok(&mut cues, index)?;
            entry["cues"] = Value::Array(cues);
            results.push(json!({"op": verb, "id": left["id"], "created": right_id}));
            continue;
        }
        cues[position]["edited"] = Value::Bool(true);
        cues[position]["by"] = Value::String(by.to_string());
        sorted_ok(&mut cues, index)?;
        entry["cues"] = Value::Array(cues);
        results.push(json!({"op": verb, "id": cue_id}));
    }
    if let Some(problem) =
        check_document(&json!({"schema": SCHEMA, "revision": 0, "timelines": {"t": entry}}))
    {
        return Err(SubtitleRefusal::new(
            "invalid_op",
            &format!("the result would be invalid ({problem})"),
        ));
    }
    Ok((entry, results))
}

pub const VERBS: &[&str] = &[
    "set_text",
    "set_times",
    "move",
    "split",
    "merge",
    "delete",
    "add",
    "set_track",
    "resplit",
];

// --- states (what is on screen when) -----------------------------------------

/// `[{start, end, cue, active}]` covering every cue: Classic = the cue;
/// Social (`active_word`) = one state per word.
pub fn states(entry: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    let active_word = entry
        .get("track")
        .and_then(|track| track.get("style"))
        .and_then(|style| style.get("active_word"))
        .and_then(Value::as_bool)
        == Some(true);
    let cues = entry
        .get("cues")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for cue in cues {
        let cue_id = cue.get("id").cloned().unwrap_or(Value::Null);
        let start = cue.get("start").and_then(Value::as_i64).unwrap_or(0);
        let end = cue.get("end").and_then(Value::as_i64).unwrap_or(0);
        let words = cue
            .get("words")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if !active_word || words.is_empty() {
            out.push(json!({"start": start, "end": end, "cue": cue_id, "active": Value::Null}));
            continue;
        }
        let mut bounds = vec![start];
        for word in words.iter().skip(1) {
            bounds.push(word_start(word).clamp(start, end));
        }
        bounds.push(end);
        for k in 0..words.len() {
            let a = bounds[k];
            let b = bounds[k + 1].max(bounds[k]);
            if b > a {
                out.push(json!({"start": a, "end": b, "cue": cue_id.clone(), "active": k}));
            }
        }
    }
    out
}

/// The cues of record frames `[in, out)` rebased to 0.
pub fn crop(entry: &Value, in_frame: i64, out_frame: i64) -> Value {
    let mut out = entry.clone();
    let mut cues = Vec::new();
    if let Some(existing) = entry.get("cues").and_then(Value::as_array) {
        for cue in existing {
            let start = cue.get("start").and_then(Value::as_i64).unwrap_or(0);
            let end = cue.get("end").and_then(Value::as_i64).unwrap_or(0);
            if end <= in_frame || start >= out_frame {
                continue;
            }
            let mut cue = cue.clone();
            cue["start"] = Value::from(start.max(in_frame) - in_frame);
            cue["end"] = Value::from(end.min(out_frame) - in_frame);
            if let Some(words) = cue.get_mut("words").and_then(Value::as_array_mut) {
                for word in words {
                    word["start"] =
                        Value::from(word_start(word).clamp(in_frame, out_frame) - in_frame);
                    word["end"] = Value::from(word_end(word).clamp(in_frame, out_frame) - in_frame);
                }
            }
            cues.push(cue);
        }
    }
    out["cues"] = Value::Array(cues);
    out
}

/// A cut's subtitles as the page and Hermes read them: track, cues with their
/// shown lines and QC flags.
pub fn public(entry: &Value, rate: &Value) -> Value {
    let rules = track_rules(entry);
    let cues: Vec<Value> = entry
        .get("cues")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|cue| {
            let mut view = cue.clone();
            let text = cue.get("text").and_then(Value::as_str).unwrap_or("");
            view["lines"] = Value::Array(
                layout_lines(text, &rules)
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            );
            view["qc"] = Value::Array(
                qc(cue, rate, &rules)
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            );
            view
        })
        .collect();
    json!({
        "track": entry.get("track").cloned().unwrap_or(Value::Null),
        "cues": cues
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rate() -> Value {
        json!({"num": 24, "den": 1})
    }

    #[test]
    fn presets_and_an_empty_document_are_valid() {
        assert!(check_document(&empty()).is_none());
        assert_eq!(default_track("classic")["rules"]["max_chars"], 42);
        assert_eq!(default_track("social")["rules"]["max_chars"], 20);
        assert_eq!(default_track("social")["style"]["active_word"], true);
    }

    #[test]
    fn layout_breaks_a_long_line_at_its_best_point() {
        let rules = classic_rules();
        let lines = layout_lines(
            "Now is the winter of our discontent made glorious summer by this sun",
            &rules,
        );
        assert!(lines.len() >= 2);
        assert!(lines.iter().all(|line| line.len() <= 42));
    }

    #[test]
    fn srt_times_are_frame_exact() {
        let cues = vec![
            json!({"id": "st-00000001", "start": 24, "end": 72, "text": "Hello",
            "words": [{"w": "Hello", "start": 24, "end": 72}], "edited": false, "by": "transcription"}),
        ];
        let text = srt(&cues, &rate(), &classic_rules(), Some(&classic_style()));
        assert_eq!(text, "1\n00:00:01,000 --> 00:00:03,000\nHello\n");
        assert_eq!(ms_of(24, &rate()), 1000);
        assert_eq!(frame_of_ms(1000, &rate()), 24);
    }

    #[test]
    fn add_and_split_round_trip_through_the_document_check() {
        let mut track = default_track("classic");
        track["rules"]["max_chars"] = json!(80);
        let mut document = json!({"track": track, "cues": []});
        document["cues"] = Value::Array(Vec::new());
        let entry = document;
        let ops = vec![json!({"op": "add", "start": 0, "end": 24, "text": "one two three four"})];
        let (entry, results) = apply_ops(&entry, &ops, "artist", &rate(), &[], None).unwrap();
        assert_eq!(results[0]["op"], "add");
        let id = entry["cues"][0]["id"].as_str().unwrap().to_string();
        let ops = vec![json!({"op": "split", "id": id, "at_frame": 12})];
        let (entry, results) = apply_ops(&entry, &ops, "artist", &rate(), &[], None).unwrap();
        assert_eq!(entry["cues"].as_array().unwrap().len(), 2);
        assert!(results[0]["created"].is_string());
    }

    #[test]
    fn build_cues_splits_at_a_pause() {
        let words = vec![
            json!({"w": "Hello", "start": 0, "end": 8}),
            json!({"w": "there", "start": 8, "end": 16}),
            json!({"w": "Again", "start": 40, "end": 48}),
        ];
        let cues = build_cues(&words, &rate(), &classic_rules(), &[], None, &[]);
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0]["text"], "Hello there");
    }

    #[test]
    fn retime_matches_words_and_shares_the_rest() {
        let old = vec![
            json!({"w": "one", "start": 0, "end": 10}),
            json!({"w": "three", "start": 20, "end": 30}),
        ];
        let words = retime_words(&old, "one two three", 0, 30);
        assert_eq!(words.len(), 3);
        assert_eq!(words[0]["w"], "one");
        assert_eq!(words[0]["start"], 0);
        assert_eq!(words[0]["end"], 10);
        assert_eq!(words[1]["w"], "two");
        assert_eq!(words[2]["w"], "three");
        assert_eq!(words[2]["start"], 20);
    }
}
