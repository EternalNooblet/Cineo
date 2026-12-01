//! The Continuo frame bridge (`suite_bridge.py`): one file-backed snapshot per
//! window, pending actions and acknowledgements.
//!
//! Every document is compact JSON with sorted keys, exactly like the Python
//! writer (`json.dump(..., ensure_ascii=False, sort_keys=True,
//! separators=(",", ":"))`).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::{json, Map, Value};

pub const STATE_SCHEMA: &str = "studio.suite-ui-state/1";
pub const ACTION_SCHEMA: &str = "studio.suite-ui-action/1";
pub const ACK_SCHEMA: &str = "studio.suite-ui-ack/1";
pub const ACTION_TTL_SECONDS: f64 = 30.0;
pub const STALE_WINDOW_SECONDS: f64 = 3600.0;

pub const PAGES: &[&str] = &[
    "start", "script", "music", "image", "shoot", "timeline", "deliver",
];
pub const MEDIA_BINS: &[&str] = &["all", "kept", "cut", "uncut"];
pub const MEDIA_TYPES: &[&str] = &["image", "video", "audio"];
pub const MEDIA_SORTS: &[&str] = &["newest", "oldest", "rating", "kept", "name"];
pub const SCRIPT_ELEMENTS: &[&str] = &[
    "heading",
    "action",
    "character",
    "parenthetical",
    "dialogue",
    "transition",
    "shot",
];
pub const SCRIPT_VIEWS: &[&str] = &["write", "board", "previz"];

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct BridgeError(pub String);

fn fail(where_: &str) -> BridgeError {
    BridgeError(format!("{where_} is invalid"))
}

fn pattern(value: &str, re: &Regex) -> bool {
    re.is_match(value)
}

fn window_id(value: &Value) -> Result<String, BridgeError> {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^win_[0-9a-f]{32}$").expect("window regex"));
    match value.as_str() {
        Some(value) if pattern(value, re) => Ok(value.to_string()),
        _ => Err(BridgeError("window_id is invalid".to_string())),
    }
}

fn action_id(value: &Value) -> Result<String, BridgeError> {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^act_[0-9a-f]{32}$").expect("action regex"));
    match value.as_str() {
        Some(value) if pattern(value, re) => Ok(value.to_string()),
        _ => Err(BridgeError("action_id is invalid".to_string())),
    }
}

fn keys<'a>(
    value: &'a Value,
    where_: &str,
    required: &[&str],
    optional: &[&str],
) -> Result<&'a Map<String, Value>, BridgeError> {
    let Some(object) = value.as_object() else {
        return Err(fail(where_));
    };
    if required.iter().any(|key| !object.contains_key(*key)) {
        return Err(fail(where_));
    }
    for key in object.keys() {
        if !required.contains(&key.as_str()) && !optional.contains(&key.as_str()) {
            return Err(fail(where_));
        }
    }
    Ok(object)
}

fn text(value: &Value, where_: &str, maximum: usize, empty: bool) -> Result<String, BridgeError> {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r#"(^|[\s"'(=])([A-Za-z]:[\\/]|\\\\[^\\]|/(Users|home|tmp|var|mnt)/)"#)
            .expect("path regex")
    });
    let Some(text) = value.as_str() else {
        return Err(fail(where_));
    };
    if text.chars().count() > maximum || (!empty && text.is_empty()) || re.is_match(text) {
        return Err(fail(where_));
    }
    Ok(text.to_string())
}

fn integer(value: &Value, where_: &str, low: i64, high: i64) -> Result<i64, BridgeError> {
    let Some(number) = value.as_i64() else {
        return Err(fail(where_));
    };
    if number < low || number > high {
        return Err(fail(where_));
    }
    Ok(number)
}

fn media_types(value: &Value, where_: &str) -> Result<(), BridgeError> {
    let Some(items) = value.as_array() else {
        return Err(fail(where_));
    };
    if items.is_empty() || items.len() > MEDIA_TYPES.len() {
        return Err(fail(where_));
    }
    let mut seen = std::collections::HashSet::new();
    for item in items {
        let Some(item) = item.as_str() else {
            return Err(fail(where_));
        };
        if !MEDIA_TYPES.contains(&item) || !seen.insert(item) {
            return Err(fail(where_));
        }
    }
    Ok(())
}

fn validate_media(value: &Value) -> Result<(), BridgeError> {
    let media = keys(
        value,
        "media",
        &[
            "visible",
            "bin",
            "types",
            "query",
            "sort",
            "min_rating",
            "count",
            "total",
            "selected",
        ],
        &[],
    )?;
    if !media["visible"].is_boolean()
        || !media["bin"]
            .as_str()
            .is_some_and(|value| MEDIA_BINS.contains(&value))
        || !media["sort"]
            .as_str()
            .is_some_and(|value| MEDIA_SORTS.contains(&value))
    {
        return Err(fail("media"));
    }
    media_types(&media["types"], "media.types")?;
    text(&media["query"], "media.query", 200, true)?;
    integer(&media["min_rating"], "media.min_rating", 0, 5)?;
    integer(&media["count"], "media.count", 0, 2_147_483_648)?;
    integer(&media["total"], "media.total", 0, 2_147_483_648)?;
    if !media["selected"].is_null() {
        static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
        let re = RE.get_or_init(|| {
            Regex::new(r"^(?:imgjob_[0-9a-f]{32}|folder:[0-9a-f]{32}|studio:(?:[0-9a-f]{32}|[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}))$")
                .expect("media item regex")
        });
        let Some(selected) = media["selected"].as_str() else {
            return Err(fail("media.selected"));
        };
        if !pattern(selected, re) {
            return Err(fail("media.selected"));
        }
    }
    Ok(())
}

fn validate_start(value: &Value) -> Result<(), BridgeError> {
    static PROJECT: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let project_re =
        PROJECT.get_or_init(|| Regex::new(r"^prj_[0-9a-f]{32}$").expect("project regex"));
    let start = keys(value, "start", &["recent", "busy"], &[])?;
    if !matches!(start["busy"].as_str(), Some("" | "restore" | "open")) {
        return Err(fail("start.busy"));
    }
    let Some(recent) = start["recent"].as_array() else {
        return Err(fail("start.recent"));
    };
    if recent.len() > 50 {
        return Err(fail("start.recent"));
    }
    for (index, project) in recent.iter().enumerate() {
        let at = format!("start.recent[{index}]");
        let project = keys(project, &at, &["project_id", "name", "available"], &[])?;
        match project["project_id"].as_str() {
            Some(value) if pattern(value, project_re) => {}
            _ => return Err(fail(&format!("{at}.project_id"))),
        }
        text(&project["name"], &format!("{at}.name"), 200, true)?;
        if !project["available"].is_boolean() {
            return Err(fail(&format!("{at}.available")));
        }
    }
    Ok(())
}

fn validate_cut(value: &Value) -> Result<(), BridgeError> {
    let cut = keys(
        value,
        "cut",
        &["inspector_visible", "inspector_docked"],
        &["clip_count", "sound_count", "song"],
    )?;
    for flag in ["inspector_visible", "inspector_docked", "song"] {
        if let Some(value) = cut.get(flag) {
            if !value.is_boolean() {
                return Err(fail(&format!("cut.{flag}")));
            }
        }
    }
    for count in ["clip_count", "sound_count"] {
        if let Some(value) = cut.get(count) {
            integer(value, &format!("cut.{count}"), 0, 100_000)?;
        }
    }
    Ok(())
}

fn validate_video(value: &Value) -> Result<(), BridgeError> {
    let video = keys(value, "video", &["take"], &[])?;
    if video["take"].is_null() {
        return Ok(());
    }
    let take = keys(
        &video["take"],
        "video.take",
        &["take_id", "barely_moves", "motion_activity"],
        &[],
    )?;
    text(&take["take_id"], "video.take.take_id", 120, false)?;
    if !take["barely_moves"].is_boolean() {
        return Err(fail("video.take.barely_moves"));
    }
    if !take["motion_activity"].is_null() {
        let Some(motion) = take["motion_activity"].as_f64() else {
            return Err(fail("video.take.motion_activity"));
        };
        if !motion.is_finite() || motion.abs() > 1e9 {
            return Err(fail("video.take.motion_activity"));
        }
    }
    Ok(())
}

fn validate_script(value: &Value) -> Result<(), BridgeError> {
    static SCENE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let scene_re = SCENE.get_or_init(|| Regex::new(r"^s-[0-9a-f]{8}$").expect("scene regex"));
    let script = keys(
        value,
        "script",
        &["state", "revision", "scenes"],
        &[
            "title",
            "error",
            "current_scene",
            "element",
            "focus_mode",
            "typewriter",
            "shots",
            "inspector",
            "numbers_locked",
            "hermes_did",
            "view",
            "shot",
        ],
    )?;
    if let Some(current) = script.get("current_scene").filter(|value| !value.is_null()) {
        let Some(current) = current.as_str() else {
            return Err(fail("script.current_scene"));
        };
        if !pattern(current, scene_re) {
            return Err(fail("script.current_scene"));
        }
    }
    if let Some(element) = script.get("element") {
        let valid = element.as_str().is_some_and(|value| {
            SCRIPT_ELEMENTS.contains(&value) || matches!(value, "centered" | "lyric" | "page_break")
        });
        if !valid {
            return Err(fail("script.element"));
        }
    }
    if let Some(view) = script.get("view") {
        if !view
            .as_str()
            .is_some_and(|value| SCRIPT_VIEWS.contains(&value))
        {
            return Err(fail("script.view"));
        }
    }
    if let Some(shot) = script.get("shot").filter(|value| !value.is_null()) {
        static SHOT: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
        let shot_re = SHOT.get_or_init(|| Regex::new(r"^sh-[0-9a-f]{8}$").expect("shot regex"));
        let Some(shot) = shot.as_str() else {
            return Err(fail("script.shot"));
        };
        if !pattern(shot, shot_re) {
            return Err(fail("script.shot"));
        }
    }
    for flag in [
        "focus_mode",
        "typewriter",
        "shots",
        "numbers_locked",
        "inspector",
    ] {
        if let Some(value) = script.get(flag) {
            if !value.is_boolean() {
                return Err(fail(&format!("script.{flag}")));
            }
        }
    }
    if !matches!(
        script["state"].as_str(),
        Some("loading" | "none" | "ready" | "error" | "no_project")
    ) {
        return Err(fail("script.state"));
    }
    integer(
        &script["revision"],
        "script.revision",
        0,
        9_007_199_254_740_991,
    )?;
    if let Some(title) = script.get("title") {
        text(title, "script.title", 400, true)?;
    }
    if let Some(error) = script.get("error") {
        text(error, "script.error", 240, true)?;
    }
    if let Some(did) = script.get("hermes_did").filter(|value| !value.is_null()) {
        let did = keys(
            did,
            "script.hermes_did",
            &["label", "at", "before", "after"],
            &["scene", "current", "changes"],
        )?;
        text(&did["label"], "script.hermes_did.label", 120, true)?;
        text(&did["at"], "script.hermes_did.at", 5, true)?;
        text(&did["before"], "script.hermes_did.before", 80, true)?;
        text(&did["after"], "script.hermes_did.after", 80, true)?;
        if let Some(scene) = did.get("scene").filter(|value| !value.is_null()) {
            let Some(scene) = scene.as_str() else {
                return Err(fail("script.hermes_did.scene"));
            };
            if !pattern(scene, scene_re) {
                return Err(fail("script.hermes_did.scene"));
            }
        }
        if let Some(current) = did.get("current") {
            integer(current, "script.hermes_did.current", 0, 199)?;
        }
        if let Some(changes) = did.get("changes") {
            let Some(changes) = changes.as_array() else {
                return Err(fail("script.hermes_did.changes"));
            };
            if changes.len() > 200 {
                return Err(fail("script.hermes_did.changes"));
            }
            for (index, change) in changes.iter().enumerate() {
                let at = format!("script.hermes_did.changes[{index}]");
                let change = keys(change, &at, &["id", "scene", "before", "after"], &[])?;
                text(&change["id"], &format!("{at}.id"), 24, false)?;
                let Some(scene) = change["scene"].as_str() else {
                    return Err(fail(&format!("{at}.scene")));
                };
                if !pattern(scene, scene_re) {
                    return Err(fail(&format!("{at}.scene")));
                }
                text(&change["before"], &format!("{at}.before"), 200, true)?;
                text(&change["after"], &format!("{at}.after"), 200, true)?;
            }
        }
    }
    let Some(scenes) = script["scenes"].as_array() else {
        return Err(fail("script.scenes"));
    };
    if scenes.len() > 2000 {
        return Err(fail("script.scenes"));
    }
    for (index, scene) in scenes.iter().enumerate() {
        let at = format!("script.scenes[{index}]");
        let scene = keys(
            scene,
            &at,
            &["id", "number", "heading"],
            &["omitted", "act"],
        )?;
        if let Some(act) = scene.get("act") {
            text(act, &format!("{at}.act"), 120, true)?;
        }
        let Some(id) = scene["id"].as_str() else {
            return Err(fail(&format!("{at}.id")));
        };
        if !pattern(id, scene_re) {
            return Err(fail(&format!("{at}.id")));
        }
        text(&scene["number"], &format!("{at}.number"), 16, true)?;
        text(&scene["heading"], &format!("{at}.heading"), 400, true)?;
        if let Some(omitted) = scene.get("omitted") {
            if !omitted.is_boolean() {
                return Err(fail(&format!("{at}.omitted")));
            }
        }
    }
    Ok(())
}

pub fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut ordered = std::collections::BTreeMap::new();
            for (key, value) in object {
                ordered.insert(key.clone(), sorted(value));
            }
            let mut out = Map::new();
            for (key, value) in ordered {
                out.insert(key, value);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

pub fn validate_state(state: &Value) -> Result<Value, BridgeError> {
    static PROJECT: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let project_re =
        PROJECT.get_or_init(|| Regex::new(r"^prj_[0-9a-f]{32}$").expect("project regex"));
    keys(
        state,
        "state",
        &[
            "schema",
            "page",
            "screen",
            "project",
            "surface_visible",
            "script",
        ],
        &["media", "start", "cut", "video"],
    )?;
    let object = state.as_object().expect("state object");
    if object["schema"].as_str() != Some(STATE_SCHEMA) {
        return Err(fail("state schema"));
    }
    if !object["page"]
        .as_str()
        .is_some_and(|value| PAGES.contains(&value))
        || !object["screen"]
            .as_str()
            .is_some_and(|value| matches!(value, "start" | "page" | "media"))
    {
        return Err(fail("page"));
    }
    if !object["surface_visible"].is_boolean() {
        return Err(fail("surface_visible"));
    }
    if !object["project"].is_null() {
        let project = keys(&object["project"], "project", &["project_id", "name"], &[])?;
        let Some(project_id) = project["project_id"].as_str() else {
            return Err(fail("project.project_id"));
        };
        if !pattern(project_id, project_re) {
            return Err(fail("project.project_id"));
        }
        text(&project["name"], "project.name", 200, true)?;
    }
    if !object["script"].is_null() {
        validate_script(&object["script"])?;
    }
    if let Some(media) = object.get("media").filter(|value| !value.is_null()) {
        validate_media(media)?;
    }
    if let Some(start) = object.get("start").filter(|value| !value.is_null()) {
        validate_start(start)?;
    }
    if let Some(cut) = object.get("cut").filter(|value| !value.is_null()) {
        validate_cut(cut)?;
    }
    if let Some(video) = object.get("video").filter(|value| !value.is_null()) {
        validate_video(video)?;
    }
    Ok(sorted(state))
}

fn script_spec(action: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    Some(match action {
        "script_set_element" => (&["type"], &[]),
        "script_toggle_dual"
        | "script_previous_scene"
        | "script_next_scene"
        | "script_find"
        | "script_undo"
        | "script_redo"
        | "script_hermes_dismiss"
        | "script_hermes_accept_all"
        | "script_hermes_undo_all" => (&[], &[]),
        "script_go_to_scene" => (&["scene"], &[]),
        "script_find_next" => (&["query"], &["backwards"]),
        "script_replace" | "script_replace_all" => (&["query", "replacement"], &[]),
        "script_paste_fountain" => (&["text"], &[]),
        "script_focus_mode" => (&[], &["on"]),
        "script_typewriter" | "script_shots" | "script_inspector" => (&[], &["on"]),
        "script_export" => (&["format"], &[]),
        "script_frame" | "script_shot" | "script_previz_keep" => (&["shot"], &[]),
        "script_hermes_undo" | "script_hermes_accept" => (&[], &["change"]),
        "script_view" => (&["view"], &[]),
        _ => return None,
    })
}

fn script_payload(action: &str, payload: &Value) -> Result<Value, BridgeError> {
    let (required, optional) = script_spec(action).expect("script action");
    let payload = keys(payload, "payload", required, optional)?;
    if let Some(kind) = payload.get("type") {
        if !kind
            .as_str()
            .is_some_and(|value| SCRIPT_ELEMENTS.contains(&value))
        {
            return Err(BridgeError("type is invalid".to_string()));
        }
    }
    if let Some(scene) = payload.get("scene") {
        static SCENE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
        let re = SCENE.get_or_init(|| Regex::new(r"^s-[0-9a-f]{8}$").expect("scene regex"));
        let Some(scene) = scene.as_str() else {
            return Err(BridgeError("scene is invalid".to_string()));
        };
        if !pattern(scene, re) {
            return Err(BridgeError("scene is invalid".to_string()));
        }
    }
    if let Some(shot) = payload.get("shot") {
        static SHOT: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
        let re = SHOT.get_or_init(|| Regex::new(r"^sh-[0-9a-f]{8}$").expect("shot regex"));
        let Some(shot) = shot.as_str() else {
            return Err(BridgeError("shot is invalid".to_string()));
        };
        if !pattern(shot, re) {
            return Err(BridgeError("shot is invalid".to_string()));
        }
    }
    if action == "script_view"
        && !payload
            .get("view")
            .and_then(Value::as_str)
            .is_some_and(|value| SCRIPT_VIEWS.contains(&value))
    {
        return Err(BridgeError("view is invalid".to_string()));
    }
    if let Some(format) = payload.get("format") {
        if !format
            .as_str()
            .is_some_and(|value| matches!(value, "pdf" | "fountain" | "fdx"))
        {
            return Err(BridgeError("format is invalid".to_string()));
        }
    }
    for (key, maximum) in [("query", 400), ("replacement", 400), ("text", 65536)] {
        if let Some(value) = payload.get(key) {
            let Some(value) = value.as_str() else {
                return Err(BridgeError(format!("{key} is invalid")));
            };
            if value.chars().count() > maximum || (key == "query" && value.is_empty()) {
                return Err(BridgeError(format!("{key} is invalid")));
            }
        }
    }
    for key in ["on", "backwards"] {
        if let Some(value) = payload.get(key) {
            if !value.is_boolean() {
                return Err(BridgeError(format!("{key} is invalid")));
            }
        }
    }
    Ok(Value::Object(payload.clone()))
}

pub fn validate_action(action: &str, payload: &Value) -> Result<Value, BridgeError> {
    if script_spec(action).is_some() {
        return script_payload(action, payload);
    }
    match action {
        "media_filter" => {
            let payload = keys(payload, "payload", &[], &["bin", "types", "query", "sort"])?;
            if payload.is_empty() {
                return Err(BridgeError("media_filter payload is invalid".to_string()));
            }
            if let Some(bin) = payload.get("bin") {
                if !bin
                    .as_str()
                    .is_some_and(|value| MEDIA_BINS.contains(&value))
                {
                    return Err(BridgeError("bin is invalid".to_string()));
                }
            }
            if let Some(types) = payload.get("types") {
                media_types(types, "types")?;
            }
            if let Some(query) = payload.get("query") {
                text(query, "query", 200, true)?;
            }
            if let Some(sort) = payload.get("sort") {
                if !sort
                    .as_str()
                    .is_some_and(|value| MEDIA_SORTS.contains(&value))
                {
                    return Err(BridgeError("sort is invalid".to_string()));
                }
            }
            Ok(Value::Object(payload.clone()))
        }
        "media_select" => {
            let payload = keys(payload, "payload", &["id"], &[])?;
            static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
            let re = RE.get_or_init(|| {
                Regex::new(r"^(?:imgjob_[0-9a-f]{32}|folder:[0-9a-f]{32}|studio:(?:[0-9a-f]{32}|[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}))$")
                    .expect("media item regex")
            });
            let Some(id) = payload["id"].as_str() else {
                return Err(BridgeError("id is invalid".to_string()));
            };
            if !pattern(id, re) {
                return Err(BridgeError("id is invalid".to_string()));
            }
            Ok(json!({"id": id}))
        }
        "open_project" => {
            let payload = keys(payload, "payload", &["project_id"], &[])?;
            static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
            let re = RE.get_or_init(|| Regex::new(r"^prj_[0-9a-f]{32}$").expect("project regex"));
            let Some(project_id) = payload["project_id"].as_str() else {
                return Err(BridgeError("project_id is invalid".to_string()));
            };
            if !pattern(project_id, re) {
                return Err(BridgeError("project_id is invalid".to_string()));
            }
            Ok(json!({"project_id": project_id}))
        }
        "no_project" => {
            keys(payload, "payload", &[], &[])?;
            Ok(json!({}))
        }
        "cut_inspector" => {
            let payload = keys(payload, "payload", &["visible"], &[])?;
            if !payload["visible"].is_boolean() {
                return Err(BridgeError("visible is invalid".to_string()));
            }
            Ok(json!({"visible": payload["visible"]}))
        }
        "media_toggle" => {
            let payload = keys(payload, "payload", &["visible"], &[])?;
            if !payload["visible"].is_boolean() {
                return Err(BridgeError("visible is invalid".to_string()));
            }
            Ok(json!({"visible": payload["visible"]}))
        }
        "open_page" => {
            let payload = keys(payload, "payload", &["page"], &[])?;
            let Some(page) = payload["page"].as_str() else {
                return Err(BridgeError("page is invalid".to_string()));
            };
            if !PAGES.contains(&page) {
                return Err(BridgeError("page is invalid".to_string()));
            }
            Ok(json!({"page": page}))
        }
        _ => Err(BridgeError("action is unsupported".to_string())),
    }
}

pub fn validate_ack(value: &Value) -> Result<Value, BridgeError> {
    let ack = keys(
        value,
        "ack",
        &["ok", "reason_code", "message", "applied"],
        &[],
    )?;
    if !ack["ok"].is_boolean() {
        return Err(BridgeError("ack.ok is invalid".to_string()));
    }
    if !ack["reason_code"].is_null() {
        static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
        let re = RE.get_or_init(|| Regex::new(r"^[a-z0-9_]{1,64}$").expect("reason regex"));
        let Some(reason) = ack["reason_code"].as_str() else {
            return Err(BridgeError("ack.reason_code is invalid".to_string()));
        };
        if !pattern(reason, re) {
            return Err(BridgeError("ack.reason_code is invalid".to_string()));
        }
    }
    if !ack["message"].is_null() {
        text(&ack["message"], "ack.message", 240, true)?;
    }
    if !ack["applied"].is_null() {
        let Some(applied) = ack["applied"].as_object() else {
            return Err(BridgeError("ack.applied is invalid".to_string()));
        };
        if serde_json::to_string(&Value::Object(applied.clone()))
            .map(|text| text.chars().count() > 2048)
            .unwrap_or(true)
        {
            return Err(BridgeError("ack.applied is invalid".to_string()));
        }
    }
    Ok(sorted(value))
}

fn suite_root(home: &Path) -> PathBuf {
    let parent = home.join("plugins");
    let legacy = parent.join("flux3-console");
    let current = parent.join("film-suite");
    let legacy_leaf = legacy.join("suite-bridge");
    let current_leaf = current.join("suite-bridge");
    if legacy_leaf.is_dir() && !current_leaf.is_dir() {
        legacy
    } else {
        current
    }
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs_f64())
        .unwrap_or(0.0)
}

fn read_json(path: &Path) -> Option<Value> {
    let raw = fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    value.is_object().then_some(value)
}

fn write_json(path: &Path, value: &Value) -> Result<(), BridgeError> {
    let Some(parent) = path.parent() else {
        return Err(BridgeError("bridge storage is unavailable".to_string()));
    };
    fs::create_dir_all(parent)
        .map_err(|_| BridgeError("bridge storage is unavailable".to_string()))?;
    let bytes = serde_json::to_vec(&sorted(value))
        .map_err(|_| BridgeError("bridge storage is unavailable".to_string()))?;
    let temporary = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("bridge"),
        uuid::Uuid::new_v4().simple()
    ));
    fs::write(&temporary, bytes)
        .and_then(|_| fs::rename(&temporary, path))
        .map_err(|_| BridgeError("bridge storage is unavailable".to_string()))?;
    Ok(())
}

pub struct SuiteStore {
    root: PathBuf,
}

impl SuiteStore {
    pub fn open(home: &Path) -> Self {
        Self {
            root: suite_root(home).join("suite-bridge"),
        }
    }

    #[cfg(test)]
    fn at(root: PathBuf) -> Self {
        Self { root }
    }

    fn state_path(&self, window: &str) -> PathBuf {
        self.root.join("states").join(format!("{window}.json"))
    }

    fn pending_dir(&self, window: &str) -> PathBuf {
        self.root.join("actions").join(window).join("pending")
    }

    fn ack_path(&self, window: &str, action: &str) -> PathBuf {
        self.root
            .join("actions")
            .join(window)
            .join("acks")
            .join(format!("{action}.json"))
    }

    pub fn write_snapshot(&self, window: &Value, state: &Value) -> Result<Value, BridgeError> {
        let window = self::window_id(window)?;
        let state = validate_state(state)?;
        let previous = read_json(&self.state_path(&window));
        let mut revision = previous
            .as_ref()
            .and_then(|value| value.get("revision"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if previous.as_ref().and_then(|value| value.get("state")) != Some(&state) {
            revision += 1;
        }
        let record = json!({
            "schema": STATE_SCHEMA,
            "window_id": window,
            "revision": revision,
            "observed_at": now(),
            "state": state
        });
        write_json(&self.state_path(&window), &record)?;
        Ok(record)
    }

    pub fn pending(&self, window: &Value) -> Result<Vec<Value>, BridgeError> {
        let window = self::window_id(window)?;
        let folder = self.pending_dir(&window);
        let mut rows = Vec::new();
        let Ok(entries) = fs::read_dir(&folder) else {
            return Ok(rows);
        };
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("act_") && name.ends_with(".json"))
            })
            .collect();
        paths.sort();
        let now = now();
        for path in paths {
            let Some(record) = read_json(&path) else {
                let _ = fs::remove_file(&path);
                continue;
            };
            let expires = record
                .get("expires_at")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            if record.get("schema").and_then(Value::as_str) != Some(ACTION_SCHEMA) || expires <= now
            {
                let _ = fs::remove_file(&path);
                continue;
            }
            let Some(action) = record.get("action").and_then(Value::as_str) else {
                continue;
            };
            let Some(payload) = record.get("payload") else {
                continue;
            };
            if validate_action(action, payload).is_err() {
                continue;
            }
            rows.push(record);
        }
        rows.sort_by(|left, right| {
            let a = (
                left.get("created_at")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
                left.get("seq").and_then(Value::as_u64).unwrap_or(0),
            );
            let b = (
                right
                    .get("created_at")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
                right.get("seq").and_then(Value::as_u64).unwrap_or(0),
            );
            a.partial_cmp(&b).unwrap_or(std::cmp::Ordering::Equal)
        });
        Ok(rows)
    }

    pub fn ack(&self, window: &Value, action: &Value, ack: &Value) -> Result<Value, BridgeError> {
        let window = self::window_id(window)?;
        let action = self::action_id(action)?;
        let ack = validate_ack(ack)?;
        let mut record = Map::new();
        record.insert("schema".to_string(), Value::String(ACK_SCHEMA.to_string()));
        record.insert("action_id".to_string(), Value::String(action.clone()));
        record.insert("window_id".to_string(), Value::String(window.clone()));
        if let Value::Object(fields) = ack {
            for (key, value) in fields {
                record.insert(key, value);
            }
        }
        let record = Value::Object(record);
        write_json(&self.ack_path(&window, &action), &record)?;
        let _ = fs::remove_file(self.pending_dir(&window).join(format!("{action}.json")));
        Ok(record)
    }

    pub fn enqueue(
        &self,
        window: &Value,
        action: &str,
        payload: &Value,
    ) -> Result<Value, BridgeError> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let window = self::window_id(window)?;
        let payload = validate_action(action, payload)?;
        let created_at = now();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed) + (created_at * 1_000_000_000.0) as u64;
        let record = json!({
            "schema": ACTION_SCHEMA,
            "action_id": format!("act_{}", uuid::Uuid::new_v4().simple()),
            "window_id": window,
            "action": action,
            "payload": payload,
            "created_at": created_at,
            "seq": seq,
            "expires_at": created_at + ACTION_TTL_SECONDS
        });
        let id = record["action_id"].as_str().expect("action id");
        write_json(
            &self.pending_dir(&window).join(format!("{id}.json")),
            &record,
        )?;
        Ok(record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> Value {
        json!({
            "schema": STATE_SCHEMA,
            "page": "script",
            "screen": "page",
            "project": {"project_id": "prj_0123456789abcdef0123456789abcdef", "name": "Film"},
            "surface_visible": true,
            "script": {
                "state": "ready",
                "revision": 3,
                "scenes": [{"id": "s-01234567", "number": "1", "heading": "INT. ROOM - NIGHT"}]
            }
        })
    }

    #[test]
    fn state_is_validated_and_sorted() {
        let value = validate_state(&state()).unwrap();
        let text = serde_json::to_string(&value).unwrap();
        assert!(text.starts_with(r#"{"page":"script","project":{"name":"Film","project_id":"prj_0123456789abcdef0123456789abcdef"},"schema":"studio.suite-ui-state/1","screen":"page","script":{"revision":3,"scenes":[{"heading":"INT. ROOM - NIGHT","id":"s-01234567","number":"1"}],"state":"ready"},"surface_visible":true}"#));
        let mut bad = state();
        bad["surface_visible"] = json!("yes");
        assert!(validate_state(&bad).is_err());
        let mut extra = state();
        extra["unknown"] = json!(1);
        assert!(validate_state(&extra).is_err());
        let mut path = state();
        path["project"]["name"] = json!("/home/artist/film");
        assert!(validate_state(&path).is_err());
    }

    #[test]
    fn snapshot_revision_moves_only_on_change() {
        let temp = tempfile::tempdir().unwrap();
        let store = SuiteStore::at(temp.path().to_path_buf());
        let window = json!("win_0123456789abcdef0123456789abcdef");
        let first = store.write_snapshot(&window, &state()).unwrap();
        assert_eq!(first["revision"], 1);
        let second = store.write_snapshot(&window, &state()).unwrap();
        assert_eq!(second["revision"], 1);
        let mut changed = state();
        changed["page"] = json!("image");
        let third = store.write_snapshot(&window, &changed).unwrap();
        assert_eq!(third["revision"], 2);
        let raw = fs::read_to_string(store.state_path(window.as_str().unwrap())).unwrap();
        assert!(!raw.contains(", "));
    }

    #[test]
    fn actions_round_trip_and_ack_removes_pending() {
        let temp = tempfile::tempdir().unwrap();
        let store = SuiteStore::at(temp.path().to_path_buf());
        let window = json!("win_0123456789abcdef0123456789abcdef");
        let action = store
            .enqueue(&window, "open_page", &json!({"page": "image"}))
            .unwrap();
        assert_eq!(store.pending(&window).unwrap().len(), 1);
        let id = action["action_id"].clone();
        let ack = json!({"ok": true, "reason_code": null, "message": null, "applied": null});
        let record = store.ack(&window, &id, &ack).unwrap();
        assert_eq!(record["schema"], ACK_SCHEMA);
        assert_eq!(record["action_id"], id);
        assert_eq!(store.pending(&window).unwrap().len(), 0);
    }

    #[test]
    fn invalid_actions_are_refused() {
        assert!(validate_action("open_page", &json!({"page": "nope"})).is_err());
        assert!(validate_action("media_select", &json!({"id": "file:abc"})).is_err());
        assert!(validate_action("script_export", &json!({"format": "docx"})).is_err());
        assert_eq!(
            validate_action("media_toggle", &json!({"visible": false})).unwrap(),
            json!({"visible": false})
        );
    }
}
