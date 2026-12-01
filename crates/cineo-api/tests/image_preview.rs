use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use cineo_api::{build_app, AppState};
use cineo_store::{Config, Layout};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

const PNG_B64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

fn state(home: &std::path::Path, comfy: &str) -> Arc<AppState> {
    let config = Config::load(Some(home.to_path_buf()));
    config.ensure_file().unwrap();
    let path = home.join("config.json");
    let mut raw: Value = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| json!({}));
    raw["plugins"]["entries"]["film-suite"]["settings"]["comfy_url"] =
        Value::String(comfy.to_string());
    std::fs::write(&path, serde_json::to_string_pretty(&raw).unwrap()).unwrap();
    let config = Config::load(Some(home.to_path_buf()));
    let layout = Layout::new(home);
    layout.create().unwrap();
    let mut state = AppState::new(config, layout);
    state.testing = true;
    Arc::new(state)
}

async fn cookie(app: &axum::Router, state: &AppState) -> String {
    let bootstrap = state.auth.new_bootstrap();
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/auth/bootstrap?token={bootstrap}"))
                .header(header::HOST, "127.0.0.1:8765")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    response
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

fn closed_origin() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    format!("http://127.0.0.1:{port}")
}

async fn post(app: &axum::Router, cookie: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn get(
    app: &axum::Router,
    cookie: &str,
    path: &str,
    extra: Option<(&str, &str)>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut builder = Request::builder()
        .method("GET")
        .uri(path)
        .header(header::HOST, "127.0.0.1:8765")
        .header(header::COOKIE, cookie);
    if let Some((name, value)) = extra {
        builder = builder.header(name, value);
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        headers,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn import_picture(app: &axum::Router, cookie: &str, scope: &str, operation: &str) -> String {
    let (status, value) = post(
        app,
        cookie,
        "/api/projects/image-producer/import",
        json!({
            "schema": "studio.image-import-request/1",
            "owner_scope": scope,
            "operation_id": operation,
            "data_b64": PNG_B64,
            "file_name": "harbour.png"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["state"], "published");
    value["image_producer_job_id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn imported_picture_preview_and_live_are_ledger_only() {
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path(), &closed_origin());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let scope = "film_owner:scratch";
    let job_id = import_picture(
        &app,
        &cookie,
        scope,
        "imgop_00000000000000000000000000000011",
    )
    .await;

    let (status, value) = post(
        &app,
        &cookie,
        "/api/image/preview",
        json!({
            "schema": "studio.image-producer-operation/1",
            "kind": "image_producer_preview",
            "owner_scope": scope,
            "image_producer_job_id": job_id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["schema"], "studio.image-producer-operation/1");
    assert_eq!(value["kind"], "image_producer_preview_result");
    assert_eq!(value["owner_scope"], scope);
    assert_eq!(value["image_producer_job_id"], job_id);
    assert_eq!(value["state"], "done");
    assert!(value["step"].is_null());
    assert!(value["steps"].is_null());
    assert!(value["data_url"].is_null());
    assert!(value["updated_at"].is_null());

    let path = format!("/api/image/preview/live?job={job_id}&scope={scope}");
    let (status, headers, value) = get(&app, &cookie, &path, None).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["schema"], "studio.image-preview-live/1");
    assert_eq!(value["image_producer_job_id"], job_id);
    assert_eq!(value["owner_scope"], scope);
    assert_eq!(value["state"], "done");
    assert_eq!(value["preview"], "unavailable");
    assert_eq!(value["rev"], 5);
    assert_eq!(value["unchanged"], false);
    assert!(value["image_b64"].is_null());
    assert_eq!(value["sigmas"], json!([]));
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(headers[header::ETAG], format!("W/\"{}-5\"", &job_id[7..15]));

    let (status, _, value) = get(&app, &cookie, &format!("{path}&since=5"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["unchanged"], true);
    assert!(value["image_b64"].is_null());

    let etag = format!("W/\"{}-5\"", &job_id[7..15]);
    let (status, _, value) = get(
        &app,
        &cookie,
        &format!("{path}&profile=desktop"),
        Some(("if-none-match", &etag)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["unchanged"], true);
}

#[tokio::test]
async fn queued_ledger_job_answers_without_an_engine() {
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path(), &closed_origin());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let scope = "film_owner:scratch";
    // The import claims the scope's working context, which the ledger row uses.
    import_picture(
        &app,
        &cookie,
        scope,
        "imgop_00000000000000000000000000000013",
    )
    .await;
    let owners = rusqlite::Connection::open(
        home.path()
            .join("plugin-data/film-suite/image-context-owners.sqlite3"),
    )
    .unwrap();
    let context_id: String = owners
        .query_row(
            "SELECT context_id FROM image_context_owners LIMIT 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let job_id = "imgjob_22222222222222222222222222222222";
    let job = json!({
        "schema": "studio.image-producer-job/1",
        "image_producer_job_id": job_id,
        "request_snapshot": {
            "operation": "generate",
            "artist_input": {"prompt": "A queued still", "width": 2, "height": 2, "seed": 1},
            "effective_input": {},
            "context_basis": {"context_id": context_id}
        },
        "provider": {"prompt_id": "prompt-queued"},
        "state": "queued",
        "artifact": null
    });
    let path = home
        .path()
        .join("plugin-data/film-suite/image-producer-jobs.sqlite3");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE image_producer_jobs (
            image_producer_job_id TEXT PRIMARY KEY,
            job_json TEXT NOT NULL,
            state TEXT NOT NULL,
            request_snapshot_json TEXT NOT NULL,
            created_at REAL,
            submitted_at REAL,
            updated_at REAL
        );",
    )
    .unwrap();
    db.execute(
        "INSERT INTO image_producer_jobs (image_producer_job_id, job_json, state, request_snapshot_json, created_at, submitted_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![
            job_id,
            job.to_string(),
            "queued",
            job["request_snapshot"].to_string(),
            1000.0_f64,
            rusqlite::types::Null,
            1000.0_f64
        ],
    )
    .unwrap();

    let (status, value) = post(
        &app,
        &cookie,
        "/api/image/preview",
        json!({
            "schema": "studio.image-producer-operation/1",
            "kind": "image_producer_preview",
            "owner_scope": scope,
            "image_producer_job_id": job_id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["state"], "queued");
    assert!(value["data_url"].is_null());

    let (status, _, value) = get(
        &app,
        &cookie,
        &format!("/api/image/preview/live?job={job_id}&scope={scope}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["state"], "queued");
    assert_eq!(value["preview"], "unavailable");
    assert_eq!(value["rev"], 1);
    assert_eq!(value["unchanged"], false);
}

#[tokio::test]
async fn preview_rejects_unknown_foreign_and_invalid_requests() {
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path(), &closed_origin());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let scope = "film_owner:scratch";
    let job_id = import_picture(
        &app,
        &cookie,
        scope,
        "imgop_00000000000000000000000000000012",
    )
    .await;

    let unknown = "imgjob_00000000000000000000000000000000";
    let (status, value) = post(
        &app,
        &cookie,
        "/api/image/preview",
        json!({
            "schema": "studio.image-producer-operation/1",
            "kind": "image_producer_preview",
            "owner_scope": scope,
            "image_producer_job_id": unknown
        }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value["error"]["code"], "job_unknown");

    let foreign = "film_owner:prj_00000000000000000000000000000000";
    let (status, value) = post(
        &app,
        &cookie,
        "/api/image/preview",
        json!({
            "schema": "studio.image-producer-operation/1",
            "kind": "image_producer_preview",
            "owner_scope": foreign,
            "image_producer_job_id": job_id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value["error"]["code"], "job_unknown");

    let (status, value) = post(
        &app,
        &cookie,
        "/api/image/preview",
        json!({
            "schema": "studio.image-producer-operation/1",
            "kind": "image_producer_preview",
            "owner_scope": scope,
            "image_producer_job_id": job_id,
            "extra": true
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "invalid_project");

    let (status, _, value) = get(
        &app,
        &cookie,
        &format!("/api/image/preview/live?job={job_id}&scope={scope}&since=no"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "invalid_preview_request");

    let (status, _, value) = get(
        &app,
        &cookie,
        &format!("/api/image/preview/live?job={unknown}&scope={scope}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value["error"]["code"], "job_unknown");
}
