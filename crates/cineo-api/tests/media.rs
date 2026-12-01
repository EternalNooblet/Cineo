use std::path::Path;
use std::process::Command;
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

fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

#[tokio::test]
async fn media_probe_and_frame_routes_over_generated_media() {
    if !ffmpeg_available() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let folder = projects.path().join("Media film");
    std::fs::create_dir_all(&folder).unwrap();
    let created = cineo_store::project::create_project(home.path(), &folder, "Media film").unwrap();
    let project_id = created.project_id.clone();
    let media = folder.join("media");
    std::fs::create_dir_all(&media).unwrap();
    let sound = media.join("tone.wav");
    let video = media.join("clip.mp4");
    assert!(Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=0.5",
            "-ar",
            "48000",
            "-ac",
            "1",
            "-y",
            sound.to_str().unwrap(),
        ])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("ffmpeg")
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
            video.to_str().unwrap(),
        ])
        .status()
        .unwrap()
        .success());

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

    let still = media.join("still.png");
    assert!(Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=red:size=64x48",
            "-frames:v",
            "1",
            "-y",
            still.to_str().unwrap(),
        ])
        .status()
        .unwrap()
        .success());
    std::fs::create_dir_all(media.join("sub")).unwrap();
    std::fs::write(media.join("sub/picture.png"), b"not really a png").unwrap();
    std::fs::create_dir_all(media.join(".hidden")).unwrap();
    std::fs::write(media.join(".hidden/skip.png"), b"hidden").unwrap();

    let take_id = "studio:dddddddddddddddddddddddddddddddd";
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
            rusqlite::params![take_id, project_id, video.to_string_lossy()],
        )
        .unwrap();
    drop(connection);

    let response = app
        .clone()
        .oneshot(post(
            "/api/media/feed/poster",
            json!({
                "schema": "studio.media-feed/1",
                "kind": "media_feed_poster",
                "owner_scope": format!("film_owner:{project_id}"),
                "studio_job_id": take_id
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["mime_type"], "image/jpeg");
    assert!(value["data_base64"].as_str().unwrap().starts_with("/9j/"));

    let response = app
        .clone()
        .oneshot(post(
            "/api/media/list",
            json!({"project_ref": {"project_id": project_id}}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let assets = value["assets"].as_array().unwrap();
    assert!(assets.iter().any(|asset| asset["name"] == "clip.mp4"));
    assert!(assets.iter().any(|asset| asset["name"] == "tone.wav"));
    assert!(assets.iter().any(|asset| asset["name"] == "picture.png"));
    assert!(!assets.iter().any(|asset| asset["name"] == "skip.png"));
    let video_asset = assets
        .iter()
        .find(|asset| asset["name"] == "clip.mp4")
        .unwrap();
    assert!(video_asset["ref"].as_str().unwrap().starts_with("folder:"));
    let picture = assets
        .iter()
        .find(|asset| asset["name"] == "picture.png")
        .unwrap();
    assert_eq!(picture["sha256"].as_str().unwrap().len(), 64);
    assert_eq!(value["summary"]["max_depth"], 2);
    assert_eq!(value["summary"]["truncated"], false);

    let response = app
        .clone()
        .oneshot(post(
            "/api/media/probe",
            json!({
                "path": sound.to_string_lossy(),
                "project_ref": {"project_id": project_id}
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["kind"], "audio");
    assert_eq!(value["sample_rate"], 48000);
    assert_eq!(value["channels"], 1);
    assert!(value["item_id"].as_str().unwrap().starts_with("file:"));

    let response = app
        .clone()
        .oneshot(post(
            "/api/media/peaks",
            json!({
                "path": sound.to_string_lossy(),
                "buckets": 96,
                "project_ref": {"project_id": project_id}
            }),
        ))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["sample_rate"], 48000);
    assert_eq!(value["channels"], 1);
    assert_eq!(value["samples"], 24000);
    assert_eq!(value["buckets"], 96);
    assert_eq!(value["peaks"].as_array().unwrap().len(), 96);
    assert!(value["peaks"][0][0].as_f64().unwrap() >= -1.0);
    assert!(value["peaks"][0][1].as_f64().unwrap() <= 1.0);

    let cut = media.join("cut.mp4");
    let response = app
        .clone()
        .oneshot(post(
            "/api/media/trim",
            json!({
                "src": video.to_string_lossy(),
                "start": 0.1,
                "end": 0.4,
                "dest": cut.to_string_lossy(),
                "frame_accurate": true,
                "project_ref": {"project_id": project_id}
            }),
        ))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["trimmed"], true);
    assert_eq!(value["frame_accurate"], true);
    assert!(value["duration"].as_f64().unwrap() > 0.2);
    assert_eq!(value["source_sha256"].as_str().unwrap().len(), 64);
    assert!(cut.is_file());
    let comment = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format_tags=comment",
            "-of",
            "default=nw=1",
            cut.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    let comment = String::from_utf8_lossy(&comment.stdout);
    assert!(comment.contains("studio.derivation/1"));

    let response = app
        .clone()
        .oneshot(post(
            "/api/media/thumb",
            json!({
                "path": still.to_string_lossy(),
                "size": 32,
                "format": "data_url",
                "project_ref": {"project_id": project_id}
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(value["data_url"]
        .as_str()
        .unwrap()
        .starts_with("data:image/jpeg;base64,"));

    let response = app
        .clone()
        .oneshot(post(
            "/api/media/thumb",
            json!({
                "path": video.to_string_lossy(),
                "size": 32,
                "format": "data_url",
                "project_ref": {"project_id": project_id}
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(value["data_url"]
        .as_str()
        .unwrap()
        .starts_with("data:image/jpeg;base64,"));

    let response = app
        .clone()
        .oneshot(post(
            "/api/media/thumb",
            json!({
                "path": sound.to_string_lossy(),
                "size": 32,
                "project_ref": {"project_id": project_id}
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    std::fs::write(
        media.join("clip.flux3.json"),
        json!({
            "schema": "studio.recipe/1",
            "provider_id": "comfyui-local",
            "target_id": "krea2-turbo-t2i-create",
            "entry": {"providerId": "comfyui-local", "targetId": "krea2-turbo-t2i-create"}
        })
        .to_string(),
    )
    .unwrap();
    let response = app
        .clone()
        .oneshot(post(
            "/api/media/prepare",
            json!({
                "src": video.to_string_lossy(),
                "start": 0.1,
                "end": 0.4,
                "in_frame": 1,
                "out_frame": 3,
                "project_ref": {"project_id": project_id}
            }),
        ))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["prepared"], true);
    assert_eq!(value["cached"], false);
    assert_eq!(value["in_frame"], 1);
    assert_eq!(value["out_frame"], 3);
    assert_eq!(value["frame_accurate"], true);
    let prepared_path = value["prepared_path"].as_str().unwrap().to_string();
    assert!(std::path::Path::new(&prepared_path).is_file());
    assert_eq!(value["source_sha256"].as_str().unwrap().len(), 64);

    let response = app
        .clone()
        .oneshot(post(
            "/api/media/prepare",
            json!({
                "src": video.to_string_lossy(),
                "start": 0.1,
                "end": 0.4,
                "in_frame": 1,
                "out_frame": 3,
                "project_ref": {"project_id": project_id}
            }),
        ))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["prepared"], true);
    assert_eq!(value["cached"], true);
    assert_eq!(value["prepared_path"], prepared_path);

    let response = app
        .clone()
        .oneshot(post(
            "/api/recipe/read",
            json!({
                "path": video.to_string_lossy(),
                "project_ref": {"project_id": project_id}
            }),
        ))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["recipe"]["schema"], "studio.recipe/1");
    assert_eq!(value["normalized_recipe"]["schema"], "studio.recipe-view/1");
    assert_eq!(value["normalized_recipe"]["provider_id"], "comfyui-local");
    assert_eq!(
        value["normalized_recipe"]["target_id"],
        "krea2-turbo-t2i-create"
    );

    let response = app
        .clone()
        .oneshot(post(
            "/api/media/probe",
            json!({
                "path": video.to_string_lossy(),
                "project_ref": {"project_id": project_id}
            }),
        ))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["fps"], 10.0);
    assert_eq!(value["frame_count"], 5);
    assert_eq!(value["duration"], 0.5);

    let response = app
        .clone()
        .oneshot(post(
            "/api/media/frame",
            json!({
                "path": video.to_string_lossy(),
                "frame": 2,
                "fps": 10.0,
                "width": 32,
                "project_ref": {"project_id": project_id}
            }),
        ))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["frame"], 2);
    assert_eq!(value["width"], 32);
    assert!(value["data_url"]
        .as_str()
        .unwrap()
        .starts_with("data:image/jpeg;base64,"));

    let response = app
        .clone()
        .oneshot(post(
            "/api/media/frame",
            json!({
                "path": video.to_string_lossy(),
                "frame": 50,
                "fps": 10.0,
                "project_ref": {"project_id": project_id}
            }),
        ))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(value["error"]
        .as_str()
        .unwrap()
        .contains("outside the clip"));

    let outside = tempfile::tempdir().unwrap();
    std::fs::copy(&video, outside.path().join("outside.mp4")).unwrap();
    let response = app
        .oneshot(post(
            "/api/media/probe",
            json!({
                "path": outside.path().join("outside.mp4").to_string_lossy(),
                "project_ref": {"project_id": project_id}
            }),
        ))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["reason_code"], "folder_not_approved");
}
