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
async fn control_list_and_use_read_the_index() {
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let folder = projects.path().join("Control film");
    std::fs::create_dir_all(&folder).unwrap();
    let created =
        cineo_store::project::create_project(home.path(), &folder, "Control film").unwrap();
    let project_id = created.project_id;
    let root = folder.join("media/control");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("pose.mp4"), b"pose bytes").unwrap();
    std::fs::write(root.join("camera.json"), b"camera sentence").unwrap();
    let source = "studio:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let pose_id = format!("file:{}", "a".repeat(64));
    let camera_id = format!("file:{}", "b".repeat(64));
    let index = json!({
        "schema": "studio.control-layers/1",
        "items": {
            "ctrl_pose": {
                "key": "ctrl_pose", "item_id": pose_id, "kind": "video", "layer": "pose",
                "derived_from": source, "source_label": "A take", "source_kind": "video",
                "path": root.join("pose.mp4").to_string_lossy(), "created_at": 2.0
            },
            "ctrl_camera": {
                "key": "ctrl_camera", "item_id": camera_id, "kind": "text", "layer": "camera",
                "derived_from": source, "source_label": "A take", "source_kind": "video",
                "path": root.join("camera.json").to_string_lossy(), "sentence": "Pan left slowly.",
                "camera": {"reliable": true}, "created_at": 1.0
            }
        }
    });
    std::fs::write(root.join("index.json"), index.to_string()).unwrap();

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
    let scope = format!("film_owner:{project_id}");

    let response = app
        .clone()
        .oneshot(post(
            "/api/media/control/list",
            json!({"schema": "studio.control-layers/1", "owner_scope": scope}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["schema"], "studio.control-layers/1");
    assert_eq!(value["count"], 2);
    assert_eq!(value["groups"][0]["derived_from"], source);
    assert_eq!(value["groups"][0]["items"].as_array().unwrap().len(), 2);

    let response = app
        .clone()
        .oneshot(post(
            "/api/media/control/use",
            json!({
                "schema": "studio.control-layers/1",
                "owner_scope": scope,
                "item_id": pose_id,
                "use": "motion_guide"
            }),
        ))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["use"]["slot"], "control_video");
    assert_eq!(value["use"]["item_id"], pose_id);
    assert!(value["use"]["approve_root"]
        .as_str()
        .unwrap()
        .ends_with("media/control"));

    let response = app
        .clone()
        .oneshot(post(
            "/api/media/control/use",
            json!({
                "schema": "studio.control-layers/1",
                "owner_scope": scope,
                "item_id": camera_id,
                "use": "camera"
            }),
        ))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["use"]["prompt_part"], "camera");
    assert_eq!(value["use"]["text"], "Pan left slowly.");
    assert_eq!(value["use"]["reliable"], true);

    let response = app
        .clone()
        .oneshot(post(
            "/api/media/control/use",
            json!({
                "schema": "studio.control-layers/1",
                "owner_scope": scope,
                "item_id": pose_id,
                "use": "image_control"
            }),
        ))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["error"]["code"], "wrong_use");

    let response = app
        .oneshot(post(
            "/api/media/control/use",
            json!({
                "schema": "studio.control-layers/1",
                "owner_scope": scope,
                "item_id": format!("file:{}", "c".repeat(64)),
                "use": "motion_guide"
            }),
        ))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["error"]["code"], "control_item_unknown");
}
