//! `/api/projects/review/*`: take A/B comparisons, notes and decisions.

use std::sync::Arc;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::{
    json_error, project_error, reference_directory, valid_project_id, AppState,
    ProjectReferenceBody,
};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewStartBody {
    project_ref: ProjectReferenceBody,
    #[serde(default = "shot")]
    shot: String,
    takes: Vec<ReviewTakeBody>,
    #[serde(default)]
    blind: bool,
    #[serde(default = "artist")]
    by: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewTakeBody {
    id: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    path: Option<String>,
}

fn shot() -> String {
    "shot".to_string()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewReadBody {
    project_ref: ProjectReferenceBody,
    #[serde(default)]
    shot: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewNoteBody {
    project_ref: ProjectReferenceBody,
    comparison_id: String,
    frame: i64,
    text: String,
    #[serde(default = "artist")]
    by: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewDecideBody {
    project_ref: ProjectReferenceBody,
    comparison_id: String,
    chosen: String,
    #[serde(default = "artist")]
    by: String,
}

fn artist() -> String {
    "artist".to_string()
}

fn valid_comparison(value: &str) -> bool {
    value
        .strip_prefix("cmp_")
        .is_some_and(|body| body.len() == 32 && body.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

fn review_error(error: cineo_review::ReviewError) -> Response {
    Json(json!({"error": error.as_value()})).into_response()
}

fn invalid_request() -> Response {
    json_error(
        axum::http::StatusCode::UNPROCESSABLE_ENTITY,
        "invalid_request",
        "The review request is invalid",
    )
}

fn project_checked(
    state: &AppState,
    reference: &ProjectReferenceBody,
) -> Result<std::path::PathBuf, Box<Response>> {
    if !valid_project_id(&reference.project_id) {
        return Err(Box::new(project_error(
            "project_invalid",
            "The project identity is invalid",
        )));
    }
    let directory = reference_directory(state, reference).map_err(|response| *response)?;
    cineo_store::project::read_project(&directory, Some(&reference.project_id))
        .map_err(|error| Box::new(project_error(&error.code, &error.message)))?;
    Ok(directory)
}

fn valid_by(value: &str) -> bool {
    matches!(value, "artist" | "hermes")
}

pub async fn read(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ReviewReadBody>,
) -> Response {
    if let Some(shot) = body.shot.as_deref() {
        if shot.is_empty() || shot.chars().count() > 120 {
            return invalid_request();
        }
    }
    if let Err(response) = project_checked(&state, &body.project_ref) {
        return *response;
    }
    let store = cineo_review::ReviewStore::open(&state.layout.home);
    match store.view(&body.project_ref.project_id, body.shot.as_deref()) {
        Ok(value) => Json(value).into_response(),
        Err(error) => review_error(error),
    }
}

pub async fn note(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ReviewNoteBody>,
) -> Response {
    if !valid_comparison(&body.comparison_id)
        || body.frame < 0
        || body.frame > 10_000_000
        || body.text.is_empty()
        || body.text.chars().count() > 500
        || !valid_by(&body.by)
    {
        return invalid_request();
    }
    if let Err(response) = project_checked(&state, &body.project_ref) {
        return *response;
    }
    let store = cineo_review::ReviewStore::open(&state.layout.home);
    match store.note(
        &body.project_ref.project_id,
        &body.comparison_id,
        body.frame,
        &body.text,
        &body.by,
    ) {
        Ok(value) => Json(json!({"note": value})).into_response(),
        Err(error) => review_error(error),
    }
}

fn review_refusal(code: &str, message: &str) -> Response {
    Json(json!({"error": {"code": code, "message": message, "retryable": false}})).into_response()
}

fn hash_file(path: &std::path::Path) -> std::io::Result<String> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 1 << 20];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn review_take(
    state: &AppState,
    project_id: &str,
    directory: &std::path::Path,
    roots: &[String],
    take: &ReviewTakeBody,
) -> Result<serde_json::Value, Box<Response>> {
    if take.id.is_empty()
        || take.id.chars().count() > 120
        || take.label.chars().count() > 60
        || take
            .path
            .as_deref()
            .is_some_and(|path| path.is_empty() || path.chars().count() > 4096)
    {
        return Err(Box::new(invalid_request()));
    }
    let path = match take.path.as_deref() {
        Some(path) => {
            let candidate = std::fs::canonicalize(path)
                .map_err(|_| Box::new(review_refusal("take_missing", "A take file is missing.")))?;
            let inside = std::iter::once(directory.to_path_buf())
                .chain(
                    roots
                        .iter()
                        .filter_map(|root| cineo_store::roots::canonical(root)),
                )
                .any(|root| candidate.starts_with(&root));
            if !inside {
                return Err(Box::new(review_refusal(
                    "take_outside_roots",
                    "A take file is outside the project's approved folders.",
                )));
            }
            candidate
        }
        None => cineo_generation::published_take_path(&state.layout.home, project_id, &take.id)
            .ok_or_else(|| {
                Box::new(review_refusal(
                    "take_unknown",
                    "That take is not a finished take of this project.",
                ))
            })?,
    };
    if !path.is_file() {
        return Err(Box::new(review_refusal(
            "take_missing",
            "A take file is missing.",
        )));
    }
    let sha256 = hash_file(&path).map_err(|_| {
        Box::new(review_refusal(
            "take_unreadable",
            "The take's file cannot be read.",
        ))
    })?;
    Ok(json!({"id": take.id, "label": take.label, "sha256": sha256}))
}

pub async fn start(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ReviewStartBody>,
) -> Response {
    if body.takes.len() != 2
        || body.shot.is_empty()
        || body.shot.chars().count() > 120
        || !valid_by(&body.by)
    {
        return invalid_request();
    }
    if !valid_project_id(&body.project_ref.project_id) {
        return project_error("project_invalid", "The project identity is invalid");
    }
    let directory = match reference_directory(&state, &body.project_ref) {
        Ok(directory) => directory,
        Err(response) => return *response,
    };
    if let Err(error) =
        cineo_store::project::read_project(&directory, Some(&body.project_ref.project_id))
    {
        return project_error(&error.code, &error.message);
    }
    let roots = match cineo_store::project::approved_roots(&directory, &body.project_ref.project_id)
    {
        Ok(roots) => roots,
        Err(error) => return project_error(&error.code, &error.message),
    };
    let mut takes = Vec::new();
    for take in &body.takes {
        match review_take(
            &state,
            &body.project_ref.project_id,
            &directory,
            &roots,
            take,
        ) {
            Ok(value) => takes.push(value),
            Err(response) => return *response,
        }
    }
    let store = cineo_review::ReviewStore::open(&state.layout.home);
    match store.start(
        &body.project_ref.project_id,
        &body.shot,
        takes[0].clone(),
        takes[1].clone(),
        body.blind,
        &body.by,
    ) {
        Ok(record) => {
            let mut comparison = record.as_object().cloned().unwrap_or_default();
            comparison.insert("notes".to_string(), json!([]));
            comparison.insert("decision".to_string(), serde_json::Value::Null);
            Json(json!({"comparison": comparison})).into_response()
        }
        Err(error) => review_error(error),
    }
}

pub async fn decide(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ReviewDecideBody>,
) -> Response {
    if !valid_comparison(&body.comparison_id)
        || !matches!(body.chosen.as_str(), "a" | "b")
        || !valid_by(&body.by)
    {
        return invalid_request();
    }
    if let Err(response) = project_checked(&state, &body.project_ref) {
        return *response;
    }
    let store = cineo_review::ReviewStore::open(&state.layout.home);
    match store.decide(
        &body.project_ref.project_id,
        &body.comparison_id,
        &body.chosen,
        &body.by,
    ) {
        Ok(value) => Json(json!({"decision": value})).into_response(),
        Err(error) => review_error(error),
    }
}
