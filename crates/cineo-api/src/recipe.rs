//! `/api/recipe/read`: the Suite recipe a media file carries.

use std::sync::Arc;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::{AppState, ProjectReferenceBody};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecipeReadBody {
    path: String,
    #[serde(default)]
    approved_roots: Vec<String>,
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
}

fn folder_refusal(error: cineo_store::roots::RootsError) -> Response {
    Json(json!({
        "recipe": null,
        "normalized_recipe": null,
        "ok": false,
        "error": "Folder not approved.",
        "reason_code": error.code(),
        "folder": error.folder()
    }))
    .into_response()
}

fn valid_recipe(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    let schema = object.get("schema").and_then(Value::as_str);
    matches!(
        schema,
        Some("studio.derivation/1" | "studio.recipe/1" | "flux3.recipe/2")
    ) || object.get("entry").is_some_and(Value::is_object)
}

fn normalized(recipe: &Value) -> Value {
    let Some(entry) = recipe.get("entry").filter(|entry| entry.is_object()) else {
        return Value::Null;
    };
    let provider = recipe
        .get("provider_id")
        .or_else(|| entry.get("providerId"))
        .and_then(Value::as_str)
        .unwrap_or("flux3-managed");
    let target = recipe
        .get("target_id")
        .or_else(|| entry.get("targetId"))
        .and_then(Value::as_str)
        .unwrap_or("text-to-video");
    let mut view = Map::new();
    view.insert(
        "schema".to_string(),
        Value::String("studio.recipe-view/1".to_string()),
    );
    view.insert(
        "provider_id".to_string(),
        Value::String(provider.to_string()),
    );
    view.insert("target_id".to_string(), Value::String(target.to_string()));
    view.insert("entry".to_string(), entry.clone());
    view.insert(
        "source_schema".to_string(),
        Value::String(
            recipe
                .get("schema")
                .and_then(Value::as_str)
                .unwrap_or("flux3.recipe/2")
                .to_string(),
        ),
    );
    Value::Object(view)
}

pub async fn read(
    State(state): State<Arc<AppState>>,
    Json(body): Json<RecipeReadBody>,
) -> Response {
    if body.path.trim().is_empty() || body.path.chars().count() > 4096 {
        return Json(json!({
            "recipe": null,
            "normalized_recipe": null,
            "error": "Stored recipe metadata is invalid: the path is invalid"
        }))
        .into_response();
    }
    let reference = body.project_ref.as_ref().map(|reference| {
        (
            reference.project_id.as_str(),
            reference.directory.as_deref(),
        )
    });
    let roots = match cineo_store::roots::resolve_roots(
        &state.layout.home,
        reference,
        &body.approved_roots,
        std::slice::from_ref(&body.path),
        false,
        cineo_store::roots::Caller::Artist,
    ) {
        Ok(roots) => roots,
        Err(error) => return folder_refusal(error),
    };
    let Ok(path) = std::fs::canonicalize(&body.path) else {
        return Json(json!({
            "recipe": null,
            "normalized_recipe": null,
            "error": "Stored recipe metadata is invalid: the file does not exist"
        }))
        .into_response();
    };
    let inside = roots.iter().any(|root| {
        cineo_store::roots::canonical(root)
            .map(|root| path.starts_with(root))
            .unwrap_or(false)
    });
    if !inside || !path.is_file() {
        return Json(json!({
            "recipe": null,
            "normalized_recipe": null,
            "error": "Stored recipe metadata is invalid: the file is outside the approved folders"
        }))
        .into_response();
    }
    let mut recipe = cineo_media::derivation::read_embedded_recipe(&path);
    if recipe.as_ref().is_none_or(|value| !valid_recipe(value)) {
        let sidecar = path.with_extension("flux3.json");
        recipe = std::fs::read_to_string(sidecar)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .filter(valid_recipe);
    }
    let Some(recipe) = recipe else {
        return Json(json!({"recipe": null, "normalized_recipe": null})).into_response();
    };
    if !valid_recipe(&recipe) {
        return Json(json!({
            "recipe": null,
            "normalized_recipe": null,
            "error": "Stored recipe metadata is invalid"
        }))
        .into_response();
    }
    Json(json!({
        "recipe": recipe,
        "normalized_recipe": normalized(&recipe)
    }))
    .into_response()
}
