use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use cineo_api::{build_app, AppState};
use cineo_store::{Config, Layout};
use http_body_util::BodyExt;
use tower::ServiceExt;

fn state(home: &std::path::Path) -> Arc<AppState> {
    let config = Config::load(Some(home.to_path_buf()));
    config.ensure_file().unwrap();
    let layout = Layout::new(home);
    layout.create().unwrap();
    let mut state = AppState::new(config, layout);
    state.testing = true;
    state.web_dist = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../web/dist");
    Arc::new(state)
}

fn request(method: &str, uri: &str) -> axum::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "127.0.0.1:8765")
}

#[tokio::test]
async fn health_is_public_and_reports_the_contract() {
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path());
    let app = build_app(state);
    let response = app
        .oneshot(request("GET", "/api/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["ok"], true);
    assert_eq!(value["core"]["routes"], 227);
    assert_eq!(value["mcp"]["tools"], 208);
}

#[tokio::test]
async fn static_index_is_served() {
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path());
    let app = build_app(state);
    let response = app
        .oneshot(request("GET", "/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert!(String::from_utf8_lossy(&body).contains("Cineo"));
}

#[tokio::test]
async fn bootstrap_sets_a_session_and_csrf_is_required() {
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path());
    let bootstrap = state.auth.new_bootstrap();
    let app = build_app(state.clone());

    let response = app
        .clone()
        .oneshot(
            request("GET", &format!("/auth/bootstrap?token={bootstrap}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FOUND);
    let cookie = response
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let response = app
        .clone()
        .oneshot(
            request("GET", "/api/capabilities")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/folders")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"path":"/definitely/not/here"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let response = app
        .oneshot(
            request("POST", "/api/folders")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"path":"/definitely/not/here"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn project_recent_open_and_state_read_the_reference_files() {
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let project_dir = projects.path().join("Sample film");
    std::fs::create_dir_all(project_dir.join("state")).unwrap();
    let project_id = "prj_11111111111111111111111111111111";
    std::fs::write(
        project_dir.join("project.json"),
        serde_json::json!({
            "schema": "hermes-film-project/v1",
            "project_id": project_id,
            "name": "Sample film",
            "revision": 3,
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z",
            "approved_roots": []
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        project_dir.join("state/shoot.json"),
        serde_json::json!({
            "schema": "hermes-film-shoot-state/v1",
            "project_id": project_id,
            "revision": 2,
            "updated_at": "2026-01-01T00:00:00Z",
            "state": {"mode": "text_to_video", "prompt": "hello"}
        })
        .to_string(),
    )
    .unwrap();
    std::fs::create_dir_all(project_dir.join("script")).unwrap();
    std::fs::write(
        project_dir.join("script/script.fountain"),
        "INT. ROOM - NIGHT\n\n[[s-11111111]]\n\nHello.\n",
    )
    .unwrap();
    std::fs::write(
        project_dir.join("script/script.json"),
        serde_json::json!({
            "schema": "studio.script/1",
            "project_id": project_id,
            "revision": 5,
            "updated_at": "2026-01-01T00:00:00Z",
            "label": "script",
            "by": "artist",
            "state": {
                "title_page": [],
                "scenes": {"s-11111111": {"text": "INT. ROOM - NIGHT\n\nHello.", "revision": 1}},
                "order": ["s-11111111"],
                "order_revision": 0,
                "numbers_locked": false
            }
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        project_dir.join("state/timeline.json"),
        serde_json::json!({
            "schema": "studio.timeline/1",
            "project_id": project_id,
            "revision": 4,
            "updated_at": "2026-01-01T00:00:00Z",
            "label": "test cut",
            "by": "artist",
            "state": {
                "active": "tl_1",
                "timelines": [{
                    "id": "tl_1", "name": "Cut 1", "rate": {"num": 24, "den": 1},
                    "format": {"width": 1280, "height": 704, "fit": "fit"},
                    "start_tc_frame": 86400,
                    "tracks": [
                        {"id": "V1", "kind": "video", "role": "storyline", "enabled": true, "locked": false, "items": []},
                        {"id": "V2", "kind": "video", "role": "overlay", "enabled": true, "locked": false, "items": []},
                        {"id": "M1", "kind": "music", "enabled": true, "locked": false, "music": null}
                    ],
                    "transitions": [], "markers": []
                }],
                "slots": []
            }
        })
        .to_string(),
    )
    .unwrap();
    let registry_dir = home.path().join("plugin-data/film-suite");
    std::fs::create_dir_all(&registry_dir).unwrap();
    std::fs::write(
        registry_dir.join("recent-projects.json"),
        serde_json::json!([{
            "project_id": project_id,
            "name": "Sample film",
            "directory": project_dir.to_string_lossy(),
            "opened_at": "2026-01-01T00:00:00Z"
        }])
        .to_string(),
    )
    .unwrap();

    let state = state(home.path());
    let bootstrap = state.auth.new_bootstrap();
    let app = build_app(state);
    let response = app
        .clone()
        .oneshot(
            request("GET", &format!("/auth/bootstrap?token={bootstrap}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let cookie = response
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let response = app
        .clone()
        .oneshot(
            request("GET", "/api/projects/recent")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["projects"][0]["project_id"], project_id);
    assert_eq!(value["projects"][0]["available"], true);

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/open-recent")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"project_id": project_id}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["project"]["revision"], 3);
    assert_eq!(value["shoot"]["revision"], 2);

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/state")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id}
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["revision"], 2);
    assert_eq!(value["state"]["prompt"], "hello");

    let response = app
        .clone()
        .oneshot(
            request("PUT", "/api/projects/state")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "expected_revision": 2,
                        "state": {"mode": "text_to_video", "prompt": "written"}
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["revision"], 3);
    assert_eq!(value["state"]["prompt"], "written");

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/timeline/read")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "detail": "full"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["exists"], true);
    assert_eq!(value["revision"], 4);
    assert_eq!(value["label"], "test cut");

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/timeline/apply")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "expected_revision": 4,
                        "ops": [{"op": "add_marker", "frame": 48, "name": "Review"}],
                        "label": "Add marker",
                        "by": "artist"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["revision"], 5);
    assert_eq!(value["created"], serde_json::json!(["m1"]));

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/timeline/read")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "detail": "full"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let timeline_state = value["state"].clone();

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/timeline/write")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "expected_revision": 5,
                        "state": timeline_state,
                        "label": "Save cut",
                        "by": "artist"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["revision"], 6);

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/script/read")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "view": "both"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["revision"], 5);
    assert!(value["fountain"].as_str().unwrap().contains("INT. ROOM"));
    assert!(value["state"]["scenes"].get("s-11111111").is_some());

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/script/write")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "expected_revision": 5,
                        "fountain": "[[s-11111111]]\nINT. ROOM - NIGHT\n\nHello again.\n",
                        "by": "artist"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["saved"], true);
    assert_eq!(value["revision"], 6);
    assert_eq!(
        value["state"]["scenes"]["s-11111111"]["text"],
        "INT. ROOM - NIGHT\n\nHello again."
    );
    assert!(project_dir.join("script/script.json.r6").is_file());

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/script/scene/write")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "expected_revision": 6,
                        "scene": "s-11111111",
                        "text": "INT. ROOM - NIGHT\n\nScene edit."
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["saved"], true);
    assert_eq!(value["revision"], 7);
    assert_eq!(
        value["scene_state"]["text"],
        "INT. ROOM - NIGHT\n\nScene edit."
    );

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/script/revisions")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"project_ref": {"project_id": project_id}}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["revision"], 7);
    assert_eq!(value["revisions"][0]["revision"], 7);

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/script/revisions")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "revision": 7,
                        "view": "both"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["revision"], 7);
    assert!(value["fountain"].as_str().unwrap().contains("Scene edit."));
    assert_eq!(
        value["state"]["scenes"]["s-11111111"]["text"],
        "INT. ROOM - NIGHT\n\nScene edit."
    );

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/script/card/place")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "expected_revision": 7,
                        "scene": "s-11111111",
                        "x": 0.25,
                        "y": 0.5
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["saved"], true);
    assert_eq!(value["scene_state"]["card"]["x"], 0.25);

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/script/restore")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "expected_revision": 8,
                        "revision": 6
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["revision"], 9);
    assert_eq!(value["restored"], 6);

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/script/review")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"project_ref": {"project_id": project_id}}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["revision"], 9);
    assert_eq!(value["hermes_revision"], 0);

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/script/review")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "clear": true,
                        "expected_hermes_revision": 0
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["revision"], 9);
    assert_eq!(value["scenes"], serde_json::json!({}));

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/script/import")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "expected_revision": 9,
                        "format": "fountain",
                        "text": "INT. IMPORTED - DAY\n\nA line.\n"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["revision"], 10);
    assert_eq!(value["imported"]["scenes"], 1);

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/script/export")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "format": "fountain",
                        "name": "test"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["revision"], 10);
    assert!(project_dir.join(value["file"].as_str().unwrap()).is_file());

    let fdx = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><FinalDraft><Content>\
        <Paragraph Type=\"Scene Heading\"><Text>INT. FDX ROOM - DAY</Text></Paragraph>\
        <Paragraph Type=\"Action\"><Text>An imported line.</Text></Paragraph>\
        </Content></FinalDraft>";
    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/script/import")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "expected_revision": 10,
                        "format": "fdx",
                        "text": fdx,
                        "name": "import.fdx"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["revision"], 11);
    assert_eq!(value["imported"]["scenes"], 1);

    for format in ["fdx", "pdf"] {
        let response = app
            .clone()
            .oneshot(
                request("POST", "/api/projects/script/export")
                    .header(header::COOKIE, &cookie)
                    .header("x-cineo-csrf", "1")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({
                            "project_ref": {"project_id": project_id},
                            "format": format,
                            "name": "test"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["revision"], 11);
        assert_eq!(value["format"], format);
        let bytes = std::fs::read(project_dir.join(value["file"].as_str().unwrap())).unwrap();
        assert_eq!(value["bytes"], bytes.len());
        if format == "fdx" {
            assert!(String::from_utf8_lossy(&bytes).contains("<FinalDraft"));
        } else {
            assert!(bytes.starts_with(b"%PDF-1.4"));
        }
    }
}

#[tokio::test]
async fn create_project_writes_manifest_state_and_recents() {
    let home = tempfile::tempdir().unwrap();
    let films = tempfile::tempdir().unwrap();
    let mut config = Config::load(Some(home.path().to_path_buf()));
    config.ensure_file().unwrap();
    let folder = config.add_folder(films.path()).unwrap();
    let layout = Layout::new(home.path());
    layout.create().unwrap();
    let mut state = AppState::new(config, layout);
    state.testing = true;
    state.web_dist = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../web/dist");
    let state = Arc::new(state);
    let bootstrap = state.auth.new_bootstrap();
    let app = build_app(state);
    let response = app
        .clone()
        .oneshot(
            request("GET", &format!("/auth/bootstrap?token={bootstrap}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let cookie = response
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/create")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"name": "New film", "folder_id": folder.id}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(value["project"]["project_id"]
        .as_str()
        .unwrap()
        .starts_with("prj_"));
    assert_eq!(value["shoot"]["revision"], 1);
    assert!(films.path().join("New film/project.json").is_file());
    assert!(films.path().join("New film/state/shoot.json").is_file());

    let response = app
        .oneshot(
            request("GET", "/api/projects/recent")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["projects"][0]["name"], "New film");
}

#[tokio::test]
async fn folders_round_trip_through_the_rust_route() {
    let home = tempfile::tempdir().unwrap();
    let films = tempfile::tempdir().unwrap();
    let state = state(home.path());
    let bootstrap = state.auth.new_bootstrap();
    let app = build_app(state.clone());

    let response = app
        .clone()
        .oneshot(
            request("GET", &format!("/auth/bootstrap?token={bootstrap}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let cookie = response
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let body = serde_json::json!({"path": films.path()}).to_string();
    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/folders")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let folder_id = value["folder"]["id"].as_str().unwrap().to_string();

    let response = app
        .clone()
        .oneshot(
            request("GET", "/api/folders")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["folders"].as_array().unwrap().len(), 1);

    let response = app
        .oneshot(
            request("DELETE", &format!("/api/folders/{folder_id}"))
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn token_file_is_restricted() {
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path());
    let token = state.auth.token(&state.layout).unwrap();
    assert!(!token.is_empty());
    let path = state.layout.token_file();
    assert!(path.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
}

#[tokio::test]
async fn sample_open_builds_a_project_with_script_timeline_and_music() {
    let home = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    let state = state(home.path());
    let bootstrap = state.auth.new_bootstrap();
    let app = build_app(state.clone());

    let response = app
        .clone()
        .oneshot(
            request("GET", &format!("/auth/bootstrap?token={bootstrap}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let cookie = response
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/sample/open")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"parent": parent.path()}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["project"]["name"], "Sample film");
    assert_eq!(value["sample"]["scenes"], 3);
    assert_eq!(value["sample"]["clips"], 6);
    assert_eq!(value["sample"]["music"], 1);
    assert_eq!(value["sample"]["timeline_revision"], 2);
    assert_eq!(value["sample"]["storyboard"], 6);
    let project_id = value["project"]["project_id"].as_str().unwrap();

    let target = parent.path().join("Sample film");
    assert_eq!(std::fs::read_dir(target.join("clips")).unwrap().count(), 6);
    assert!(target.join("sound/harbour-pad.mp3").is_file());
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(target.join("project.json")).unwrap()).unwrap();
    assert_eq!(manifest["approved_roots"], serde_json::json!(["."]));
    let shoot: serde_json::Value =
        serde_json::from_slice(&std::fs::read(target.join("state/shoot.json")).unwrap()).unwrap();
    assert_eq!(shoot["state"]["musicTrack"], "sound/harbour-pad.mp3");
    assert_eq!(
        shoot["state"]["approvedRoots"][0],
        std::fs::canonicalize(&target)
            .unwrap()
            .to_string_lossy()
            .to_string()
    );
    assert_eq!(
        std::fs::read_to_string(target.join("state/sample-landing.json")).unwrap(),
        "{\"page\": \"timeline\"}"
    );

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/script/read")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "view": "both"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let script: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(script["exists"], true);
    assert_eq!(script["revision"], 1);
    assert!(script["fountain"]
        .as_str()
        .unwrap()
        .contains("EXT. HARBOUR"));

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/timeline/read")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "detail": "full"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let timeline: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(timeline["revision"], 2);
    assert_eq!(timeline["label"], "Add 1 sound to A1");
    assert_eq!(timeline["state"]["timelines"][0]["format"]["width"], 1280);
    assert_eq!(timeline["state"]["timelines"][0]["format"]["height"], 720);
    assert_eq!(
        timeline["state"]["timelines"][0]["tracks"][0]["items"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
    assert_eq!(timeline["state"]["timelines"][0]["tracks"][3]["id"], "A1");
    assert_eq!(
        timeline["state"]["timelines"][0]["tracks"][3]["items"][0]["duration_frames"],
        576
    );

    let response = app
        .clone()
        .oneshot(
            request("GET", &format!("/api/projects/{project_id}/media?limit=6"))
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let media: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(media["ok"], true);
    let items = media["data"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 6);
    assert!(items.iter().all(|item| item["kind"] == "image"));
    assert!(items
        .iter()
        .all(|item| item["item_id"].as_str().unwrap().starts_with("imgjob_")));
    let thumb_url = items[0]["thumb_url"].as_str().unwrap();
    let response = app
        .clone()
        .oneshot(
            request("GET", thumb_url)
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(header::CONTENT_TYPE).unwrap(),
        "image/jpeg"
    );
    let thumb = response.into_body().collect().await.unwrap().to_bytes();
    assert!(thumb.starts_with(&[0xff, 0xd8]));
    let stream_url = items[0]["stream_url"].as_str().unwrap();
    let response = app
        .clone()
        .oneshot(
            request("GET", stream_url)
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(header::CONTENT_TYPE).unwrap(),
        "image/png"
    );
    let picture = response.into_body().collect().await.unwrap().to_bytes();
    assert!(picture.starts_with(b"\x89PNG"));
    assert!(!stream_url.contains(parent.path().to_str().unwrap()));
    let response = app
        .clone()
        .oneshot(
            request("HEAD", stream_url)
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response
            .headers()
            .get(header::CONTENT_LENGTH)
            .unwrap()
            .to_str()
            .unwrap()
            .parse::<usize>()
            .unwrap()
            > 0
    );
    let response = app
        .clone()
        .oneshot(
            request(
                "GET",
                "/media/stream?ref=imgjob_00000000000000000000000000000000",
            )
            .header(header::COOKIE, &cookie)
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let imported = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEklEQVR4nGM8IafBwMDAxAAGAA1yARJBWiM1AAAAAElFTkSuQmCC";
    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/image-producer/import")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "schema": "studio.image-import-request/1",
                        "owner_scope": format!("film_owner:{project_id}"),
                        "operation_id": "imgop_0123456789abcdef0123456789abcdef",
                        "data_b64": imported,
                        "file_name": "extra.png"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let imported_value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(imported_value["state"], "published");
    assert_eq!(imported_value["width"], 2);
    assert_eq!(imported_value["height"], 2);
    let job_id = imported_value["image_producer_job_id"].as_str().unwrap();

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/image-producer/picture")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "schema": "studio.image-producer-operation/1",
                        "kind": "image_producer_picture",
                        "owner_scope": format!("film_owner:{project_id}"),
                        "image_producer_job_id": job_id
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let picture_value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(picture_value["mime_type"], "image/png");
    assert!(picture_value["data_base64"]
        .as_str()
        .unwrap()
        .starts_with("iVBORw0KGgo"));
    assert_eq!(picture_value["sha256"].as_str().unwrap().len(), 64);

    let response = app
        .clone()
        .oneshot(
            request("GET", &format!("/api/projects/{project_id}/media?limit=10"))
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let media: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(media["data"]["items"].as_array().unwrap().len(), 7);

    let response = app
        .oneshot(
            request("POST", "/api/projects/sample/open")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"parent": parent.path()}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    println!("SECOND {}", value);
    println!(
        "DIRS {:?}",
        std::fs::read_dir(parent.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>()
    );
    assert_eq!(value["project"]["name"], "Sample film 2");
    assert!(parent.path().join("Sample film 2").is_dir());
}
