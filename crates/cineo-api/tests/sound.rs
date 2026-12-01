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

fn wave(path: &std::path::Path, seconds: f64) -> bool {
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
            "48000",
            "-ac",
            "1",
            "-y",
            path.to_str().unwrap(),
        ])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[tokio::test]
async fn sound_check_measures_and_limits_reference_audio() {
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let folder = projects.path().join("Sound film");
    std::fs::create_dir_all(&folder).unwrap();
    let created = cineo_store::project::create_project(home.path(), &folder, "Sound film").unwrap();
    let project_id = created.project_id;
    let media = folder.join("media");
    std::fs::create_dir_all(&media).unwrap();
    let short = media.join("short.wav");
    let long_a = media.join("long-a.wav");
    let long_b = media.join("long-b.wav");
    if !(wave(&short, 3.0) && wave(&long_a, 10.0) && wave(&long_b, 10.0)) {
        return;
    }
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let post = |body: serde_json::Value| {
        Request::builder()
            .method("POST")
            .uri("/api/generation/sound/check")
            .header(header::HOST, "127.0.0.1:8765")
            .header(header::COOKIE, &cookie)
            .header("x-cineo-csrf", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let reference = json!({"project_id": project_id});

    let response = app
        .clone()
        .oneshot(post(json!({
            "target_id": "minimax-h3-references-v1",
            "project_ref": reference,
            "args": {
                "duration_seconds": 5,
                "reference_images": [{}],
                "reference_audios": [
                    {"source": short.to_string_lossy(), "role": "music_bed"}
                ]
            }
        })))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["limit_seconds"], 15.0);
    assert_eq!(value["total_seconds"], 3.0);
    assert_eq!(value["items"][0]["seconds"], 3.0);
    assert_eq!(value["items"][0]["role"], "music_bed");
    assert_eq!(value["problem"], serde_json::Value::Null);
    assert!(value["shot_seconds"].as_f64().unwrap() > 5.0);

    let response = app
        .clone()
        .oneshot(post(json!({
            "target_id": "minimax-h3-references-v1",
            "project_ref": reference,
            "args": {
                "duration_seconds": 5,
                "reference_images": [{}],
                "reference_audios": [
                    {"source": long_a.to_string_lossy(), "role": "music_bed"},
                    {"source": long_b.to_string_lossy(), "role": "music_bed"}
                ]
            }
        })))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["total_seconds"], 20.0);
    assert_eq!(
        value["problem"],
        "Voice and music may last at most 15 s together"
    );

    let response = app
        .clone()
        .oneshot(post(json!({
            "target_id": "minimax-h3-frames-v1",
            "project_ref": reference,
            "args": {"duration_seconds": 2}
        })))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["problem_field"], "duration_seconds");
    assert_eq!(value["duration_range"]["min"], 4);
    assert_eq!(value["duration_range"]["max"], 15);

    let response = app
        .oneshot(post(json!({
            "target_id": "minimax-h3-references-v1",
            "project_ref": {"project_id": project_id},
            "args": {
                "reference_audios": [
                    {"source": short.to_string_lossy(), "role": "music_bed"}
                ]
            }
        })))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        value["problem"],
        "Voice and music need a reference picture or clip"
    );
}
