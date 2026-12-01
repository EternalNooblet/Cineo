//! `/api/projects/settings/output`: the project's one output folder.

use std::sync::Arc;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{project_error, reference_directory, valid_project_id, AppState, ProjectReferenceBody};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectOutputBody {
    project_ref: ProjectReferenceBody,
    #[serde(default)]
    output_folder: Option<String>,
}

fn consent_path(state: &AppState) -> Option<std::path::PathBuf> {
    cineo_store::roots::state_root(&state.layout.home, "output-folder-consents.json")
        .ok()
        .map(|root| root.join("output-folder-consents.json"))
}

fn record_consent(state: &AppState, project_id: &str, directory: &std::path::Path, folder: &str) {
    let Some(path) = consent_path(state) else {
        return;
    };
    let Some(project) = cineo_store::roots::canonical(&directory.to_string_lossy()) else {
        return;
    };
    let Some(folder) = cineo_store::roots::canonical(folder) else {
        return;
    };
    let mut rows: Vec<Value> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.get("entries").and_then(Value::as_array).cloned())
        .unwrap_or_default();
    rows.retain(|row| {
        !(row.get("project_id").and_then(Value::as_str) == Some(project_id)
            && row.get("project").and_then(Value::as_str)
                == Some(project.to_string_lossy().as_ref())
            && row.get("folder").and_then(Value::as_str) == Some(folder.to_string_lossy().as_ref()))
    });
    if rows.len() >= 512 {
        rows.drain(..rows.len() - 511);
    }
    rows.push(json!({
        "project_id": project_id,
        "project": project.to_string_lossy(),
        "folder": folder.to_string_lossy()
    }));
    let document = json!({
        "schema": "studio.output-folder-consents/1",
        "entries": rows
    });
    let text = cineo_store::naming::python_indent(&document, 1);
    let _ = cineo_store::atomic_write(&path, text.as_bytes(), 0o600);
}

pub async fn write(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ProjectOutputBody>,
) -> Response {
    if !valid_project_id(&body.project_ref.project_id) {
        return project_error("project_invalid", "The project identity is invalid");
    }
    if let Some(folder) = body.output_folder.as_deref() {
        if folder.trim().is_empty() || !std::path::Path::new(folder.trim()).is_dir() {
            return Json(json!({
                "ok": false,
                "reason_code": "folder_missing",
                "message": "That folder does not exist."
            }))
            .into_response();
        }
    }
    let directory = match reference_directory(&state, &body.project_ref) {
        Ok(directory) => directory,
        Err(response) => return *response,
    };
    if let Err(error) =
        cineo_store::project::read_project(&directory, Some(&body.project_ref.project_id))
    {
        return Json(json!({
            "ok": false,
            "error": {"code": error.code, "message": error.message}
        }))
        .into_response();
    }
    match cineo_store::project::write_output_folder(
        &directory,
        &body.project_ref.project_id,
        body.output_folder.as_deref(),
    ) {
        Ok(_) => {
            if let Some(folder) = body.output_folder.as_deref() {
                record_consent(
                    &state,
                    &body.project_ref.project_id,
                    &directory,
                    folder.trim(),
                );
            }
            match cineo_store::project::project_state_extras(
                &directory,
                &body.project_ref.project_id,
            ) {
                Ok(extras) => Json(json!({
                    "ok": true,
                    "reason_code": null,
                    "message": null,
                    "output_folder": extras["output_folder"],
                    "output_folder_default": extras["output_folder_default"]
                }))
                .into_response(),
                Err(error) => Json(json!({
                    "ok": false,
                    "error": {"code": error.code, "message": error.message}
                }))
                .into_response(),
            }
        }
        Err(error) => Json(json!({
            "ok": false,
            "error": {"code": error.code, "message": error.message}
        }))
        .into_response(),
    }
}
