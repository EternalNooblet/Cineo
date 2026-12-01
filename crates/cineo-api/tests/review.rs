use std::path::Path;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use cineo_api::{build_app, AppState};
use cineo_store::{Config, Layout};
use http_body_util::BodyExt;
use serde_json::json;
use tower::ServiceExt;

fn state(home: &Path) -> Arc<AppState> {
    let config = Config::load(Some(home.to_path_buf()));
    config.ensure_file().unwrap();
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

#[tokio::test]
async fn review_read_note_and_decide_routes() {
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let folder = projects.path().join("Review film");
    std::fs::create_dir_all(&folder).unwrap();
    let created =
        cineo_store::project::create_project(home.path(), &folder, "Review film").unwrap();
    let project_id = created.project_id.clone();
    let media = folder.join("media");
    std::fs::create_dir_all(&media).unwrap();
    let take_a = media.join("take-a.mov");
    let take_b = media.join("take-b.mov");
    std::fs::write(&take_a, b"take a bytes").unwrap();
    std::fs::write(&take_b, b"take b bytes").unwrap();

    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let post = |uri: &str, body: serde_json::Value| {
        Request::builder()
            .method("POST")
            .uri(uri)
            .header(header::HOST, "127.0.0.1:8765")
            .header(header::COOKIE, &cookie)
            .header("x-cineo-csrf", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };

    let response = app
        .clone()
        .oneshot(post(
            "/api/projects/review/start",
            json!({
                "project_ref": {"project_id": project_id},
                "shot": "1",
                "takes": [
                    {"id": "take-a", "label": "A", "path": take_a.to_string_lossy()},
                    {"id": "take-b", "label": "B", "path": take_b.to_string_lossy()}
                ]
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let started: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let comparison_id = started["comparison"]["comparison_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(comparison_id.starts_with("cmp_"));
    assert_eq!(started["comparison"]["a"]["id"], "take-a");
    assert_eq!(
        started["comparison"]["a"]["sha256"].as_str().unwrap().len(),
        64
    );
    assert_eq!(started["comparison"]["notes"].as_array().unwrap().len(), 0);

    let response = app
        .clone()
        .oneshot(post(
            "/api/projects/review/read",
            json!({"project_ref": {"project_id": project_id}}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        value["comparisons"][0]["comparison_id"],
        comparison_id.as_str()
    );
    assert_eq!(value["open"][0], comparison_id.as_str());

    let response = app
        .clone()
        .oneshot(post(
            "/api/projects/review/note",
            json!({
                "project_ref": {"project_id": project_id},
                "comparison_id": comparison_id.as_str(),
                "frame": 24,
                "text": "too dark"
            }),
        ))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["note"]["frame"], 24);
    assert_eq!(value["note"]["text"], "too dark");

    let response = app
        .clone()
        .oneshot(post(
            "/api/projects/review/decide",
            json!({
                "project_ref": {"project_id": project_id},
                "comparison_id": comparison_id.as_str(),
                "chosen": "b"
            }),
        ))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["decision"]["chosen"], "take-b");
    assert_eq!(value["decision"]["notes"][0]["frame"], 24);

    let response = app
        .clone()
        .oneshot(post(
            "/api/projects/review/read",
            json!({"project_ref": {"project_id": project_id}}),
        ))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["open"].as_array().unwrap().len(), 0);
    assert_eq!(value["comparisons"][0]["decision"]["chosen"], "take-b");

    let response = app
        .oneshot(post(
            "/api/projects/review/note",
            json!({
                "project_ref": {"project_id": project_id},
                "comparison_id": "cmp_ffffffffffffffffffffffffffffffff",
                "frame": 1,
                "text": "x"
            }),
        ))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["error"]["code"], "comparison_unknown");
}
