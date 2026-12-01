use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use cineo_api::{build_app, AppState};
use cineo_store::{Config, Layout};
use http_body_util::BodyExt;
use serde_json::{json, Value};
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

fn project(home: &std::path::Path, name: &str) -> (tempfile::TempDir, String, std::path::PathBuf) {
    let projects = tempfile::tempdir().unwrap();
    let folder = projects.path().join(name);
    std::fs::create_dir_all(&folder).unwrap();
    let root = folder.to_string_lossy().to_string();
    let created =
        cineo_store::project::create_project_with_roots(home, &folder, name, &[root]).unwrap();
    (projects, created.project_id, folder)
}

fn sine(path: &std::path::Path, seconds: f64) -> bool {
    std::process::Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!("sine=frequency=440:duration={seconds}"),
            "-ar",
            "44100",
            "-ac",
            "2",
            "-y",
            path.to_str().unwrap(),
        ])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

async fn post_json(
    app: &axum::Router,
    cookie: &str,
    uri: &str,
    body: Value,
) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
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
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

#[tokio::test]
async fn music_peaks_and_open_read_a_sound_file() {
    let home = tempfile::tempdir().unwrap();
    let (_projects, project_id, folder) = project(home.path(), "Music audio film");
    let media = folder.join("media");
    std::fs::create_dir_all(&media).unwrap();
    let song = media.join("song.wav");
    if !sine(&song, 1.0) {
        return;
    }
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let reference = json!({"project_id": project_id});

    let (status, value) = post_json(
        &app,
        &cookie,
        "/api/music/peaks",
        json!({"path": song.to_string_lossy(), "project_ref": reference}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["ok"], true);
    assert_eq!(value["buckets_per_sec"], 200.0);
    assert!(value["peaks"].as_array().is_some_and(|rows| !rows.is_empty()));
    assert_eq!(value["analysed"], false);
    assert_eq!(
        value["track_sha256"]
            .as_str()
            .map(|sha| sha.len())
            .unwrap_or(0),
        64
    );

    let (status, value) = post_json(
        &app,
        &cookie,
        "/api/music/open",
        json!({"path": song.to_string_lossy(), "project_ref": reference}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["ok"], true);
    assert_eq!(value["analysed"], false);
    assert_eq!(value["analysis"], Value::Null);
    assert_eq!(value["default_engine"], "librosa");
    assert_eq!(value["engine"], Value::Null);
    assert!(value["duration"].as_f64().unwrap() > 0.9);

    let (status, value) = post_json(
        &app,
        &cookie,
        "/api/music/analyse/status",
        json!({"job_id": "man_00000000000000000000000000000000"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["ok"], false);
    assert_eq!(value["reason_code"], "music_analysis_job_unknown");
}

#[tokio::test]
async fn music_paths_outside_the_approved_roots_are_refused() {
    let home = tempfile::tempdir().unwrap();
    let (_projects, project_id, folder) = project(home.path(), "Music refusal film");
    let media = folder.join("media");
    std::fs::create_dir_all(&media).unwrap();
    let song = media.join("song.wav");
    if !sine(&song, 0.5) {
        return;
    }
    let outside = tempfile::tempdir().unwrap();
    let other = outside.path().join("other.wav");
    std::fs::copy(&song, &other).unwrap();
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let (status, value) = post_json(
        &app,
        &cookie,
        "/api/music/open",
        json!({
            "path": other.to_string_lossy(),
            "project_ref": {"project_id": project_id}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["ok"], false);
    assert_eq!(value["reason_code"], "folder_not_approved");
}
