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
async fn upscale_settings_remember_and_plan_a_take() {
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let folder = projects.path().join("Upscale film");
    std::fs::create_dir_all(&folder).unwrap();
    let created =
        cineo_store::project::create_project(home.path(), &folder, "Upscale film").unwrap();
    let project_id = created.project_id.clone();
    let media = folder.join("media");
    std::fs::create_dir_all(&media).unwrap();
    let clip = media.join("clip.mp4");
    if !std::process::Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=64x48:rate=10:duration=0.5",
            "-pix_fmt",
            "yuv420p",
            "-y",
            clip.to_str().unwrap(),
        ])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
    {
        return;
    }
    let job_id = "studio:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let film = home.path().join("plugin-data/film-suite");
    std::fs::create_dir_all(&film).unwrap();
    let connection = rusqlite::Connection::open(film.join("generation-jobs.sqlite3")).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE studio_jobs (
                studio_job_id TEXT PRIMARY KEY,
                project_id TEXT,
                state TEXT NOT NULL,
                target_id TEXT NOT NULL,
                requested_basename TEXT NOT NULL,
                published_path TEXT,
                request_json TEXT NOT NULL,
                created_at REAL NOT NULL,
                updated_at REAL,
                running_at REAL,
                completed_at REAL,
                reason_code TEXT
            );",
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO studio_jobs (studio_job_id, project_id, state, target_id, requested_basename, published_path, request_json, created_at) \
             VALUES (?1, ?2, 'ready', 'minimax-h3-t2v', 'clip.mp4', ?3, '{}', 1.0)",
            rusqlite::params![job_id, project_id, clip.to_string_lossy()],
        )
        .unwrap();
    drop(connection);

    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let post = |body: serde_json::Value| {
        Request::builder()
            .method("POST")
            .uri("/api/generation/take/upscale/settings")
            .header(header::HOST, "127.0.0.1:8765")
            .header(header::COOKIE, &cookie)
            .header("x-cineo-csrf", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };

    let response = app
        .clone()
        .oneshot(post(json!({
            "settings": {"model": "x4", "detail": 0.7},
            "remember": false,
            "project_ref": {"project_id": project_id}
        })))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["target_id"], "relayvsr-video-upscale-v1");
    assert_eq!(value["settings"]["model"], "x4");
    assert_eq!(value["settings"]["detail"], 0.7);
    assert_eq!(value["options"]["seed"]["max"], 4_294_967_295u64);

    let response = app
        .clone()
        .oneshot(post(json!({
            "settings": {"model": "x4", "detail": 0.7},
            "remember": true,
            "project_ref": {"project_id": project_id}
        })))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["remembered"]["model"], "x4");
    let raw = std::fs::read_to_string(folder.join("state/video-upscale.json")).unwrap();
    assert!(raw.contains("\"schema\": \"studio.video-upscale-settings/1\""));

    let response = app
        .clone()
        .oneshot(post(json!({
            "settings": {},
            "project_ref": {"project_id": project_id}
        })))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["settings"]["model"], "x4");
    assert_eq!(value["remembered"]["detail"], 0.7);

    let response = app
        .clone()
        .oneshot(post(json!({
            "studio_job_id": job_id,
            "settings": {"model": "x4", "detail": 0.7},
            "project_id": project_id
        })))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["source"]["width"], 64);
    assert_eq!(value["source"]["height"], 48);
    assert_eq!(value["source"]["frames"], 5);
    assert_eq!(value["plan"]["model"], "x4");
    assert_eq!(value["plan"]["native"]["width"], 256);
    assert_eq!(value["plan"]["canvas"]["height"], 1080);
    assert_eq!(value["plan"]["frames"], 5);
    assert!(value["plan"]["memory_bytes"].as_i64().unwrap() > 0);

    let response = app
        .oneshot(post(json!({
            "settings": {"size": "custom", "width": 65, "height": 100},
            "project_ref": {"project_id": project_id}
        })))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["reason_code"], "invalid_request");
}
