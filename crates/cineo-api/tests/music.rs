use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use cineo_api::{build_app, AppState};
use cineo_store::{Config, Layout};
use http_body_util::BodyExt;
use serde_json::json;
use tower::ServiceExt;

fn state(home: &std::path::Path) -> Arc<AppState> {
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
async fn music_ranges_round_trip_and_refuse_an_inverted_span() {
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let folder = projects.path().join("Music film");
    std::fs::create_dir_all(&folder).unwrap();
    let created = cineo_store::project::create_project(home.path(), &folder, "Music film").unwrap();
    let project_id = created.project_id;
    let sha = "a".repeat(64);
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
            "/api/music/range",
            json!({
                "project_ref": {"project_id": project_id},
                "track_sha256": sha,
                "start": 1.5,
                "end": 4.25
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["ok"], true);
    assert_eq!(value["range"]["start"], 1.5);
    assert_eq!(value["range"]["end"], 4.25);
    let raw = std::fs::read_to_string(folder.join("state/music-ranges.json")).unwrap();
    assert!(raw.starts_with(&format!(
        "{{\"schema\": \"studio.music-ranges/1\", \"ranges\": {{\"{sha}\": {{\"start\": 1.5, \"end\": 4.25, \"by\": \"artist\"}}}}}}"
    )));

    let response = app
        .clone()
        .oneshot(post(
            "/api/music/range/read",
            json!({
                "project_ref": {"project_id": project_id},
                "track_sha256": sha
            }),
        ))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["range"]["start"], 1.5);
    assert_eq!(value["by"], "artist");

    let response = app
        .clone()
        .oneshot(post(
            "/api/music/range",
            json!({
                "project_ref": {"project_id": project_id},
                "track_sha256": sha,
                "start": 5.0,
                "end": 2.0
            }),
        ))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["ok"], false);
    assert_eq!(value["reason_code"], "music_range_invalid");

    let response = app
        .oneshot(post(
            "/api/music/range",
            json!({
                "project_ref": {"project_id": project_id},
                "track_sha256": sha,
                "start": null,
                "end": null
            }),
        ))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["range"], serde_json::Value::Null);
}
