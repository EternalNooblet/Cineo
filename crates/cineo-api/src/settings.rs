//! `/api/settings`: the machine-wide engine values declared by the plugin
//! (ComfyUI address, ComfyUI folder, models folder, idle unload minutes),
//! ported from `core/dashboard/routes/shared/settings_1.py`.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::comfy;
use crate::{AppState, AuthKind};

const SETTINGS_MESSAGES: &[(&str, &str)] = &[
    (
        "settings_invalid",
        "Not a valid address (scheme://host:port)",
    ),
    (
        "settings_other_host",
        "An address on another machine is the artist's own setting: that machine receives the prompts and pictures",
    ),
    (
        "settings_overridden",
        "FILM_SUITE_COMFY_URL is set and overrides this setting",
    ),
    (
        "settings_managed",
        "Plugin settings are managed by the administrator",
    ),
    (
        "settings_unavailable",
        "Hermes' settings writer is not available in this process (the plugin is not registered here)",
    ),
    (
        "settings_folder_artist",
        "A folder is the artist's own setting: Continuo reads the models and custom nodes there",
    ),
    (
        "settings_minutes",
        "Minutes from 0 to 1440 (0 = never)",
    ),
];

fn refusal(code: &str, status: StatusCode) -> Response {
    let message = SETTINGS_MESSAGES
        .iter()
        .find(|(name, _)| *name == code)
        .map(|(_, message)| *message)
        .unwrap_or("");
    (
        status,
        Json(json!({"error": {"code": code, "message": message}})),
    )
        .into_response()
}

fn fact(code: &str, message: &str, status: StatusCode) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": message}})),
    )
        .into_response()
}

async fn comfy_url_read(config: &cineo_store::Config) -> Value {
    let saved = comfy::setting_value(config, comfy::SETTING_KEY);
    let value = match saved {
        Some(Value::String(text)) => text,
        Some(other) => other.to_string(),
        None => String::new(),
    };
    let variable = std::env::var(comfy::URL_ENV).unwrap_or_default();
    let variable_value = if variable.is_empty() {
        Value::Null
    } else {
        comfy::label_of(&variable)
            .map(Value::String)
            .unwrap_or(Value::Null)
    };
    let field = json!({
        "key": "comfy_url",
        "value": value,
        "variable": comfy::URL_ENV,
        "variable_set": !variable.is_empty(),
        "variable_value": variable_value
    });
    let configured = comfy::comfy_origin(config).await;
    let origin = match configured {
        Ok(origin) => origin,
        Err(_) => {
            return json!({
                "key": "comfy_url",
                "value": field["value"],
                "variable": comfy::URL_ENV,
                "variable_set": !variable.is_empty(),
                "variable_value": field["variable_value"],
                "source": comfy::origin_source(config),
                "address": null,
                "reachable": false,
                "version": null,
                "tried": [],
                "reason": comfy::invalid_reason()
            })
        }
    };
    // The probe runs on the caller's thread: the read is already async.
    let answer = comfy::ask(&origin, comfy::PROBE_TIMEOUT).await;
    let mut source = comfy::origin_source(config);
    if source == "local" {
        source = if answer["ok"].as_bool().unwrap_or(false) {
            "local"
        } else {
            "none"
        };
    }
    let reason = if answer["ok"].as_bool().unwrap_or(false) {
        Value::Null
    } else if source == "none" {
        Value::String(comfy::unreachable_reason(config))
    } else {
        answer["reason"].clone()
    };
    json!({
        "key": "comfy_url",
        "value": field["value"],
        "variable": comfy::URL_ENV,
        "variable_set": !variable.is_empty(),
        "variable_value": field["variable_value"],
        "source": source,
        "address": answer["address"],
        "reachable": answer["ok"],
        "version": answer["version"],
        "tried": comfy::tried_labels(config).unwrap_or_default(),
        "reason": reason
    })
}

fn minutes_read(config: &cineo_store::Config) -> Value {
    let value = comfy::minutes_setting(config);
    json!({
        "key": "unload_after_minutes",
        "value": value,
        "default": comfy::DEFAULT_MINUTES,
        "reason": if value.is_some() {
            Value::Null
        } else {
            Value::String("The saved minutes are not a whole number from 0 to 1440".to_string())
        }
    })
}

async fn read_sync(config: &cineo_store::Config) -> Value {
    json!({
        "plugin": "film-suite",
        "settings": {
            "comfy_url": comfy_url_read(config).await,
            "comfy_root": comfy::describe(config, comfy::ROOT_SETTING),
            "comfy_models": comfy::describe(config, comfy::MODELS_SETTING),
            "unload_after_minutes": minutes_read(config)
        }
    })
}

pub async fn read(State(state): State<Arc<AppState>>) -> Response {
    let config = comfy::reload(&state).await;
    Json(read_sync(&config).await).into_response()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsWriteBody {
    #[serde(default)]
    comfy_url: Option<String>,
    #[serde(default)]
    comfy_root: Option<String>,
    #[serde(default)]
    comfy_models: Option<String>,
    #[serde(default)]
    unload_after_minutes: Option<Value>,
}

pub async fn write(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthKind>,
    Json(body): Json<SettingsWriteBody>,
) -> Response {
    let mut config = comfy::reload(&state).await;
    let hermes = auth == AuthKind::Bearer;
    let mut values: Vec<(String, Value)> = Vec::new();
    if let Some(url) = body.comfy_url.as_deref() {
        let value = url.trim();
        if !value.is_empty() {
            let Ok(normalized) = comfy::normalize(value) else {
                return refusal("settings_invalid", StatusCode::UNPROCESSABLE_ENTITY);
            };
            if hermes {
                let host = url::Url::parse(&normalized)
                    .ok()
                    .and_then(|url| url.host_str().map(ToString::to_string));
                if !comfy::is_loopback_host(host.as_deref()) {
                    return refusal("settings_other_host", StatusCode::FORBIDDEN);
                }
            }
            if std::env::var(comfy::URL_ENV).is_ok_and(|value| !value.is_empty()) {
                return refusal("settings_overridden", StatusCode::CONFLICT);
            }
            values.push(("comfy_url".to_string(), Value::String(normalized)));
        } else {
            if std::env::var(comfy::URL_ENV).is_ok_and(|value| !value.is_empty()) {
                return refusal("settings_overridden", StatusCode::CONFLICT);
            }
            values.push(("comfy_url".to_string(), Value::String(String::new())));
        }
    }
    for (key, folder) in [
        (comfy::ROOT_SETTING, body.comfy_root),
        (comfy::MODELS_SETTING, body.comfy_models),
    ] {
        let Some(folder) = folder else {
            continue;
        };
        if hermes {
            return refusal("settings_folder_artist", StatusCode::FORBIDDEN);
        }
        let folder = folder.trim();
        if !folder.is_empty() {
            if let Some(reason) = comfy::folder_reason(key, folder) {
                return fact(
                    "settings_invalid",
                    &reason,
                    StatusCode::UNPROCESSABLE_ENTITY,
                );
            }
        }
        let variable = if key == comfy::ROOT_SETTING {
            comfy::ROOT_ENV
        } else {
            comfy::MODELS_ENV
        };
        if std::env::var(variable).is_ok_and(|value| !value.trim().is_empty()) {
            return fact(
                "settings_overridden",
                &format!("{variable} is set and overrides this setting"),
                StatusCode::CONFLICT,
            );
        }
        values.push((key.to_string(), Value::String(folder.to_string())));
    }
    if let Some(minutes) = body.unload_after_minutes.as_ref() {
        let Some(minutes) = comfy::valid_minutes(minutes) else {
            return refusal("settings_minutes", StatusCode::UNPROCESSABLE_ENTITY);
        };
        values.push(("unload_after_minutes".to_string(), Value::from(minutes)));
    }
    let mut written = Vec::new();
    for (key, value) in values {
        if config.set_setting(&key, value).is_err() {
            return refusal("settings_unavailable", StatusCode::SERVICE_UNAVAILABLE);
        }
        written.push(key);
    }
    let config = comfy::reload(&state).await;
    let mut out = read_sync(&config).await;
    out["written"] = json!(written);
    Json(out).into_response()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsTestBody {
    comfy_url: String,
}

pub async fn test(
    State(_state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthKind>,
    Json(body): Json<SettingsTestBody>,
) -> Response {
    let value = body.comfy_url.trim();
    if value.is_empty() {
        return refusal("settings_invalid", StatusCode::UNPROCESSABLE_ENTITY);
    }
    let Ok(normalized) = comfy::normalize(value) else {
        return refusal("settings_invalid", StatusCode::UNPROCESSABLE_ENTITY);
    };
    if auth == AuthKind::Bearer {
        let host = url::Url::parse(&normalized)
            .ok()
            .and_then(|url| url.host_str().map(ToString::to_string));
        if !comfy::is_loopback_host(host.as_deref()) {
            return refusal("settings_other_host", StatusCode::FORBIDDEN);
        }
    }
    Json(comfy::ask(&normalized, comfy::TEST_TIMEOUT).await).into_response()
}
