use std::path::PathBuf;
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
    // The renderer's 33-field state: a write is only accepted in full.
    let full_state = |prompt: &str| {
        serde_json::json!({
            "mode": "text_to_video",
            "aspectRatio": "", "durationText": "", "audio": true, "grounding": true,
            "outputFolder": "", "filename": "", "prompt": prompt, "seed": "", "version": "",
            "image": "", "video": "", "parent": null, "approvedRoots": [],
            "mediaAudit": [], "musicTrack": "", "musicSelection": null,
            "keyframes": [{"id": "k1", "source": "", "frame": 0, "fit": "original"}],
            "jobs": [], "pending": [], "outgoing": null, "lastSubmitAt": 0, "sequence": 1,
            "selectedProviderId": "comfyui-local", "selectedTargetId": "minimax-h3-t2v",
            "heldQueue": [], "queueSchemaVersion": 2, "drafts": {},
            "h3Prompt": "", "h3Duration": 5, "h3Seed": "", "h3Aspect": "", "h3Megapixels": ""
        })
    };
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
            "state": full_state("hello")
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
                        "state": full_state("written")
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
async fn create_project_copies_state_and_resets_the_queue() {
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
    let films_path = std::fs::canonicalize(films.path()).unwrap();
    let identity = json!({"providerId": "comfyui-local", "targetId": "minimax-h3-t2v"});
    // A full v2.0 state with a busy queue: the copy keeps the content and the
    // new project owns its roots, queues, outgoing job and submit marker.
    // (The reference takes the new project's approved folders from
    // `copy_state.approvedRoots` and overwrites the copied list with them.)
    let copy_state = json!({
        "mode": "text_to_video",
        "aspectRatio": "16:9", "durationText": "5s", "audio": true, "grounding": true,
        "outputFolder": "", "filename": "clip", "prompt": "copied prompt", "seed": "42",
        "version": "v1", "image": "", "video": "", "parent": null,
        "approvedRoots": [films_path.to_string_lossy()],
        "mediaAudit": [{"at": "2026-01-01T00:00:00Z", "action": "added", "root": "/old/root"}],
        "musicTrack": "", "musicSelection": {"start": 1, "end": 2},
        "keyframes": [{"id": "k1", "source": "clip.mp4", "frame": 3, "fit": "fill"}],
        "jobs": [identity], "pending": [identity], "outgoing": identity, "lastSubmitAt": 99,
        "sequence": 4,
        "selectedProviderId": "comfyui-local", "selectedTargetId": "minimax-h3-t2v",
        "heldQueue": [identity], "queueSchemaVersion": 2, "drafts": {},
        "h3Prompt": "", "h3Duration": 5, "h3Seed": "", "h3Aspect": "", "h3Megapixels": ""
    });
    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/create")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "name": "Copied film",
                        "folder_id": folder.id,
                        "copy_state": copy_state
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(value.get("error").is_none(), "{value}");
    assert_eq!(value["shoot"]["revision"], 1);
    let copied = &value["shoot"]["state"];
    assert_eq!(copied["prompt"], "copied prompt");
    assert_eq!(copied["seed"], "42");
    assert_eq!(copied["jobs"], json!([]));
    assert_eq!(copied["pending"], json!([]));
    assert_eq!(copied["heldQueue"], json!([]));
    assert!(copied["outgoing"].is_null());
    assert_eq!(copied["lastSubmitAt"], 0);
    assert_eq!(copied["approvedRoots"], json!([films_path.to_string_lossy()]));
    // The manifest approves the same folder; the stored state file matches.
    let manifest: serde_json::Value = serde_json::from_slice(
        &std::fs::read(films.path().join("Copied film/project.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        manifest["approved_roots"],
        json!([films_path.to_string_lossy().to_string()])
    );
    let stored: serde_json::Value = serde_json::from_slice(
        &std::fs::read(films.path().join("Copied film/state/shoot.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(stored["state"]["prompt"], "copied prompt");
    assert_eq!(stored["state"]["jobs"], json!([]));

    // A copy that is not a full v2.0 state is refused, not stored half-way.
    let response = app
        .oneshot(
            request("POST", "/api/projects/create")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "name": "Bad copy",
                        "folder_id": folder.id,
                        "copy_state": {"mode": "text_to_video", "prompt": "partial"}
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["error"]["code"], "invalid_project");
    assert_eq!(value["error"]["message"], "Project request is invalid");
    assert!(!films.path().join("Bad copy/state/shoot.json").is_file());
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
    assert_eq!(value["sample"]["shots"], 6);
    assert_eq!(value["sample"]["previz_cameras"], 6);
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

#[tokio::test]
async fn media_feed_lists_generated_images_and_take_ledgers() {
    use base64::Engine as _;
    use sha2::{Digest, Sha256};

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
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let project_id = value["project"]["project_id"].as_str().unwrap();

    let film = home.path().join("plugin-data/film-suite");
    std::fs::create_dir_all(film.join("image-materials/materials")).unwrap();
    let png = base64::engine::general_purpose::STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEklEQVR4nGM8IafBwMDAxAAGAA1yARJBWiM1AAAAAElFTkSuQmCC")
        .unwrap();
    let sha = hex::encode(Sha256::digest(&png));
    std::fs::write(
        film.join("image-materials/materials")
            .join(format!("{sha}.png")),
        &png,
    )
    .unwrap();
    let generated_job = serde_json::json!({
        "image_producer_job_id": "imgjob_11111111111111111111111111111111",
        "state": "published",
        "client_request_id": format!("generate:film_owner:{project_id}:one"),
        "request_snapshot": {
            "operation": "generate",
            "artist_input": {"prompt": "A generated still", "width": 2, "height": 2, "seed": 1},
            "effective_input": {},
            "context_basis": {"context_id": "imgctx_test"}
        },
        "artifact": {
            "artifact_sha256": sha,
            "width": 2,
            "height": 2,
            "format": "png",
            "mime_type": "image/png"
        },
        "provider": {"target_id": "qwen-image-2.1"},
        "publication_path": format!("materials/{sha}.png")
    });
    let image_db = rusqlite::Connection::open(film.join("image-producer-jobs.sqlite3")).unwrap();
    image_db
        .execute_batch(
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
    image_db
        .execute(
            "INSERT INTO image_producer_jobs (image_producer_job_id, job_json, state, request_snapshot_json, created_at, submitted_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![
                "imgjob_11111111111111111111111111111111",
                generated_job.to_string(),
                "published",
                generated_job["request_snapshot"].to_string(),
                1000.0_f64,
                1001.0_f64,
                1002.0_f64
            ],
        )
        .unwrap();
    let owners_db = rusqlite::Connection::open(film.join("image-context-owners.sqlite3")).unwrap();
    owners_db
        .execute_batch(
            "CREATE TABLE image_context_owners (context_id TEXT PRIMARY KEY, owner_scope TEXT NOT NULL);",
        )
        .unwrap();
    owners_db
        .execute(
            "INSERT INTO image_context_owners (context_id, owner_scope) VALUES (?1, ?2)",
            rusqlite::params!["imgctx_test", format!("film_owner:{project_id}")],
        )
        .unwrap();

    let video = parent.path().join("take.mp4");
    std::fs::write(&video, b"0123456789").unwrap();
    let audio = parent.path().join("take.mp3");
    std::fs::write(&audio, b"abcdefghij").unwrap();
    let v4_video = parent.path().join("v4.mp4");
    std::fs::write(&v4_video, b"V4TAKE").unwrap();
    let v4_records = film.join("v4-private/records");
    std::fs::create_dir_all(&v4_records).unwrap();
    std::fs::write(
        v4_records.join("record.json"),
        serde_json::json!({
            "studio_job_id": "studio:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "destination": v4_video,
            "phase": "ready"
        })
        .to_string(),
    )
    .unwrap();
    let jobs_db = rusqlite::Connection::open(film.join("generation-jobs.sqlite3")).unwrap();
    jobs_db
        .execute_batch(
            "CREATE TABLE studio_jobs (
                studio_job_id TEXT PRIMARY KEY,
                project_id TEXT,
                state TEXT,
                target_id TEXT,
                provider_id TEXT,
                requested_basename TEXT,
                published_path TEXT,
                completed_at REAL,
                request_json TEXT,
                created_at REAL,
                running_at REAL,
                frozen_destination TEXT,
                reason_code TEXT
            );",
        )
        .unwrap();
    for (job_id, basename, prompt, created, published) in [
        (
            "studio:0123456789abcdef0123456789abcdef",
            "take.mp4",
            "A ferry leaves",
            1.0_f64,
            Some(&video),
        ),
        (
            "studio:fedcba9876543210fedcba9876543210",
            "take.mp3",
            "A harbour pad",
            2.0_f64,
            Some(&audio),
        ),
        (
            "studio:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "v4.mp4",
            "A V4 take",
            0.5_f64,
            None,
        ),
    ] {
        jobs_db
            .execute(
                "INSERT INTO studio_jobs (studio_job_id, project_id, state, target_id, provider_id, \
                 requested_basename, published_path, completed_at, request_json, created_at) \
                 VALUES (?1, ?2, 'ready', 'wan-2.2-ti2v-5b', 'wan-local', ?3, ?4, 1234.5, ?5, ?6)",
                rusqlite::params![
                    job_id,
                    project_id,
                    basename,
                    published.map(|path| path.to_string_lossy().to_string()),
                    serde_json::json!({"args": {"prompt": prompt, "duration_seconds": 4, "seed": 7, "fps": 24}})
                        .to_string(),
                    created
                ],
            )
            .unwrap();
    }

    let response = app
        .clone()
        .oneshot(
            request("GET", &format!("/api/projects/{project_id}/media?limit=20"))
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let media: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(media["data"]["counts"]["image"], 7);
    assert_eq!(media["data"]["counts"]["video"], 2);
    assert_eq!(media["data"]["counts"]["audio"], 1);
    let items = media["data"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 10);
    let generated = items
        .iter()
        .find(|item| item["item_id"] == "imgjob_11111111111111111111111111111111")
        .unwrap();
    assert_eq!(generated["label"], "A generated still");
    assert_eq!(generated["width"], 2);
    let response = app
        .clone()
        .oneshot(
            request("GET", generated["stream_url"].as_str().unwrap())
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

    let video_item = items.iter().find(|item| item["kind"] == "video").unwrap();
    assert_eq!(
        video_item["item_id"],
        "studio:0123456789abcdef0123456789abcdef"
    );
    assert_eq!(video_item["has_file"], true);
    let response = app
        .clone()
        .oneshot(
            request("GET", video_item["stream_url"].as_str().unwrap())
                .header(header::COOKIE, &cookie)
                .header(header::RANGE, "bytes=2-5")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        response.headers().get(header::CONTENT_RANGE).unwrap(),
        "bytes 2-5/10"
    );
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], b"2345");

    let v4_item = items
        .iter()
        .find(|item| item["item_id"] == "studio:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        .unwrap();
    assert_eq!(v4_item["has_file"], true);
    let response = app
        .clone()
        .oneshot(
            request("GET", v4_item["stream_url"].as_str().unwrap())
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], b"V4TAKE");

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/media/feed")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "schema": "studio.media-feed/1",
                        "owner_scope": format!("film_owner:{project_id}"),
                        "limit": 20
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let feed: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(feed["total"], 10);
    assert_eq!(feed["counts"]["image"], 7);
    assert_eq!(feed["counts"]["video"], 2);
    assert_eq!(feed["counts"]["audio"], 1);

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/media/feed")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "schema": "studio.media-feed/1",
                        "owner_scope": format!("film_owner:{project_id}"),
                        "limit": 4
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let first: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(first["items"].as_array().unwrap().len(), 4);
    assert_eq!(first["has_more"], true);
    let next = first["next_before"].as_str().unwrap();

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/media/feed")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "schema": "studio.media-feed/1",
                        "owner_scope": format!("film_owner:{project_id}"),
                        "limit": 4,
                        "before": next
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let second: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let first_ids: Vec<&str> = first["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["item_id"].as_str())
        .collect();
    let second_ids: Vec<&str> = second["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["item_id"].as_str())
        .collect();
    assert_eq!(second_ids.len(), 4);
    assert!(second_ids.iter().all(|id| !first_ids.contains(id)));

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/jobs/list")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "schema": "studio.jobs-list/1",
                        "owner_scope": format!("film_owner:{project_id}"),
                        "limit": 40
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let jobs: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(jobs["schema"], "studio.jobs-list/1");
    assert_eq!(jobs["sources"]["image"], "ok");
    assert_eq!(jobs["sources"]["shoot"], "ok");
    assert_eq!(jobs["jobs"].as_array().unwrap().len(), 4);
    let image_job = jobs["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|job| job["job_id"] == "imgjob_11111111111111111111111111111111")
        .unwrap();
    assert_eq!(image_job["module"], "image");
    assert_eq!(image_job["state"], "done");
    assert_eq!(image_job["label"], "A generated still");
    let video_job = jobs["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|job| job["job_id"] == "studio:0123456789abcdef0123456789abcdef")
        .unwrap();
    assert_eq!(video_job["module"], "shoot");
    assert_eq!(video_job["state"], "done");
    assert_eq!(video_job["label"], "A ferry leaves");
    assert_eq!(video_job["result_name"], "take.mp4");
    assert_eq!(
        jobs["counts"],
        serde_json::json!({"running": 0, "waiting": 0, "failed": 0})
    );

    let marks = serde_json::json!({
        "schema": "studio.media-marks/1",
        "owner_scope": format!("film_owner:{project_id}"),
        "expected_revision": 0,
        "changes": [
            {"item_id": "studio:0123456789abcdef0123456789abcdef", "rating": 5, "kept": true, "tags": ["favourite", "Ferry"]},
            {"item_id": "studio:fedcba9876543210fedcba9876543210", "rejected": true},
            {"item_id": "imgjob_11111111111111111111111111111111", "rating": 3, "tags": ["still"]}
        ]
    });
    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/media/marks/write")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(marks.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let marked: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(marked["revision"], 1);
    assert_eq!(marked["schema"], "studio.media-marks/1");
    assert_eq!(
        marked["items"]["studio:0123456789abcdef0123456789abcdef"]["rating"],
        5
    );
    assert_eq!(
        marked["items"]["studio:0123456789abcdef0123456789abcdef"]["kept"],
        true
    );
    assert!(marked["items"]["studio:0123456789abcdef0123456789abcdef"]["kept_at"].is_number());
    assert_eq!(
        marked["items"]["studio:fedcba9876543210fedcba9876543210"]["rejected"],
        true
    );
    assert_eq!(
        marked["items"]["imgjob_11111111111111111111111111111111"]["tags"][0],
        "still"
    );

    let response = app
        .clone()
        .oneshot(
            request("GET", &format!("/api/projects/{project_id}/media?limit=20"))
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let media: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let items = media["data"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 9);
    assert_eq!(media["data"]["counts"]["all"], 9);
    assert_eq!(media["data"]["counts"]["audio"], 0);
    assert_eq!(media["data"]["counts"]["mark_kept"], 1);
    assert_eq!(media["data"]["counts"]["mark_rejected"], 1);
    assert_eq!(media["data"]["bin_counts"]["rejected"], 1);
    let kept = items
        .iter()
        .find(|item| item["item_id"] == "studio:0123456789abcdef0123456789abcdef")
        .unwrap();
    assert_eq!(kept["kept"], true);
    assert_eq!(kept["rating"], 5);
    assert_eq!(kept["tags"], serde_json::json!(["favourite", "Ferry"]));
    let still = items
        .iter()
        .find(|item| item["item_id"] == "imgjob_11111111111111111111111111111111")
        .unwrap();
    assert_eq!(still["rating"], 3);
    assert_eq!(still["tags"], serde_json::json!(["still"]));

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/media/feed")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "schema": "studio.media-feed/1",
                        "owner_scope": format!("film_owner:{project_id}"),
                        "mark": "kept",
                        "limit": 20
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let kept_feed: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(kept_feed["total"], 1);
    assert_eq!(
        kept_feed["items"][0]["item_id"],
        "studio:0123456789abcdef0123456789abcdef"
    );
    assert_eq!(kept_feed["counts"]["mark_kept"], 1);

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/media/feed")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "schema": "studio.media-feed/1",
                        "owner_scope": format!("film_owner:{project_id}"),
                        "mark": "rejected",
                        "limit": 20
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let rejected_feed: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(rejected_feed["total"], 1);
    assert_eq!(rejected_feed["items"][0]["kind"], "audio");

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/media/marks/read")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "schema": "studio.media-marks/1",
                        "owner_scope": format!("film_owner:{project_id}")
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let read: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(read["revision"], 1);
    assert_eq!(
        read["items"]["studio:fedcba9876543210fedcba9876543210"]["rejected"],
        true
    );

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/media/marks/write")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "schema": "studio.media-marks/1",
                        "owner_scope": format!("film_owner:{project_id}"),
                        "expected_revision": 0,
                        "changes": [{"item_id": "studio:0123456789abcdef0123456789abcdef", "rating": 2}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/media/marks/write")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "schema": "studio.media-marks/1",
                        "owner_scope": format!("film_owner:{project_id}"),
                        "expected_revision": 1,
                        "changes": [{"item_id": "imgjob_11111111111111111111111111111111", "kept": true}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let error: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(error["error"]["code"], "picture_keep_is_image");

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/media/marks/write")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "schema": "studio.media-marks/1",
                        "owner_scope": "film_owner:scratch",
                        "expected_revision": 0,
                        "changes": [{"item_id": format!("file:{}", "a".repeat(64)), "rating": 4, "tags": ["  harbour   light "] }]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let scratch: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(scratch["revision"], 1);
    assert_eq!(
        scratch["items"][format!("file:{}", "a".repeat(64))]["tags"][0],
        "harbour light"
    );
}

#[tokio::test]
async fn shot_plan_and_previz_block_round_trip() {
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
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let sample: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let project_id = sample["project"]["project_id"].as_str().unwrap();

    let script = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/script/read")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "view": "structured"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = script.into_body().collect().await.unwrap().to_bytes();
    let script: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let scene_id = script["state"]["order"][0].as_str().unwrap().to_string();
    let scene_shots: Vec<String> = script["state"]["scenes"][&scene_id]["shots"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|value| value.as_str().map(ToString::to_string))
        .collect();
    let first_shot = scene_shots[0].clone();

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/shot-plan/read")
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
    let plan: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(plan["ok"], true);
    assert_eq!(plan["revision"], 4);
    assert_eq!(plan["shots"].as_object().unwrap().len(), 6);
    assert_eq!(plan["shots"][&first_shot]["details"]["size"], "EWS");
    assert!(plan["shots"][&first_shot]["camera"].is_object());
    assert!(plan["vocabulary"]["size"].as_array().unwrap().len() >= 10);

    let picture = plan["shots"][&first_shot]["pictures"][0].clone();
    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/shot-plan/write")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "expected_revision": 4,
                        "changes": [{
                            "shot": first_shot,
                            "details": {"notes": "A note"},
                            "pictures": [picture]
                        }],
                        "board": {"scene": scene_id, "order": [first_shot]}
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let written: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(written["ok"], true);
    assert_eq!(written["revision"], 5);
    assert_eq!(written["touched"], serde_json::json!([first_shot]));
    assert_eq!(written["shots"][&first_shot]["details"]["notes"], "A note");
    assert_eq!(
        written["board_order"][&scene_id],
        serde_json::json!([first_shot])
    );

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/shot-plan/write")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "expected_revision": 4,
                        "changes": [{"shot": first_shot, "details": {"notes": "stale"}}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let stale: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(stale["ok"], false);
    assert_eq!(stale["reason_code"], "plan_conflict");
    assert_eq!(stale["revision"], 5);

    let clear: Vec<serde_json::Value> = scene_shots
        .iter()
        .map(|shot| serde_json::json!({"shot": shot, "camera": null}))
        .collect();
    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/shot-plan/write")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "expected_revision": 5,
                        "changes": clear
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let cleared: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(cleared["ok"], true);
    assert_eq!(cleared["revision"], 6);
    for shot in &scene_shots {
        assert!(cleared["shots"][shot]["camera"].is_null());
    }

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/previz/block")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "scene": scene_id
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let blocked: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(blocked["ok"], true);
    assert_eq!(
        blocked["cameras_added"].as_array().unwrap().len(),
        scene_shots.len()
    );
    assert_eq!(blocked["shot_plan_revision"], 7);
    let figures = blocked["scenes"][&scene_id]["figures"].as_array().unwrap();
    assert!(figures.iter().any(|figure| figure["name"] == "INES"));
    assert!(figures.iter().any(|figure| figure["name"] == "FERRYMAN"));
    assert!(figures
        .iter()
        .all(|figure| !figure["name"].as_str().unwrap().starts_with("ON THE")));
    let ines = figures
        .iter()
        .find(|figure| figure["name"] == "INES")
        .unwrap();
    assert_eq!(ines["pose"], "sit");
    let ferryman = figures
        .iter()
        .find(|figure| figure["name"] == "FERRYMAN")
        .unwrap();
    assert_eq!(ferryman["pose"], "coil");
    assert!(blocked["cameras"][&first_shot].is_object());
    assert!(blocked["cameras"][&first_shot]["height_m"].is_number());

    let response = app
        .oneshot(
            request("POST", "/api/projects/previz/read")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "scene": scene_id
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let read: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(read["ok"], true);
    assert_eq!(read["scenes"].as_object().unwrap().len(), 1);
    assert_eq!(read["shot_plan_revision"], 7);
    assert!(read["cameras"][&first_shot].is_object());
}

#[tokio::test]
async fn elements_and_previz_mutations_round_trip() {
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
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let sample: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let project_id = sample["project"]["project_id"].as_str().unwrap();

    let script = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/script/read")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "view": "structured"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = script.into_body().collect().await.unwrap().to_bytes();
    let script: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let scene_id = script["state"]["order"][0].as_str().unwrap().to_string();
    let scene_shots = script["state"]["scenes"][&scene_id]["shots"]
        .as_array()
        .unwrap()
        .clone();
    let scene_shots_len = scene_shots.len();
    let first_shot = scene_shots[0].as_str().unwrap().to_string();

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/elements/read")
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
    let elements: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(elements["ok"], true);
    assert_eq!(elements["revision"], 1);
    assert!(elements["elements"].as_array().unwrap().len() >= 5);
    let ines = elements["elements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|element| element["key"] == "ines")
        .unwrap();
    let ines_id = ines["id"].as_str().unwrap().to_string();
    let ines_version = ines["versions"][0]["id"].as_str().unwrap().to_string();

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/elements/write")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "expected_revision": 1,
                        "changes": [
                            {"id": ines_id, "versions": [{"id": ines_version, "name": "Default", "pictures": []}]},
                            {"key": "lantern", "name": "Lantern", "kind": "prop"}
                        ]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let written: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(written["ok"], true);
    assert_eq!(written["revision"], 2);
    assert!(written["touched"]
        .as_array()
        .unwrap()
        .iter()
        .any(|value| value == "lantern"));
    let lantern = written["elements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|element| element["key"] == "lantern")
        .unwrap();
    assert_eq!(lantern["kind"], "prop");
    assert_eq!(lantern["versions"][0]["name"], "");

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/elements/write")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "expected_revision": 1,
                        "changes": [{"key": "lantern", "name": "Stale"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let stale: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(stale["ok"], false);
    assert_eq!(stale["reason_code"], "elements_conflict");

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/previz/read")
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
    let previz: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(previz["revision"], 4);

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/previz/write")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "expected_revision": 4,
                        "scene": scene_id,
                        "set": {"floor": {"w": 6, "d": 5}, "light": "night"}
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let set_written: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(set_written["ok"], true);
    assert_eq!(set_written["revision"], 5);
    assert_eq!(set_written["scenes"][&scene_id]["floor"]["w"], 6.0);
    assert_eq!(set_written["scenes"][&scene_id]["light"], "night");

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/previz/figure")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "scene": scene_id,
                        "figure": {"name": "MARA", "pos": [1, 1], "yaw": 0, "pose": "sit"}
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let figure_written: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(figure_written["revision"], 6);
    let mara = figure_written["scenes"][&scene_id]["figures"]
        .as_array()
        .unwrap()
        .iter()
        .find(|figure| figure["name"] == "MARA")
        .unwrap();
    assert_eq!(mara["pose"], "sit");

    let plan = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/shot-plan/read")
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
    let body = plan.into_body().collect().await.unwrap().to_bytes();
    let plan: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(plan["revision"], 4);

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/shot-plan/write")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "expected_revision": 4,
                        "changes": [{"shot": first_shot, "camera": null}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let cleared: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(cleared["revision"], 5);

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/previz/camera")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "shot": first_shot,
                        "expected_revision": 5,
                        "camera": {"lens_mm": 50, "sensor_w_mm": 36, "aspect": "16:9", "roll_deg": 0,
                                   "start": {"pos": [1, 1.6, 5], "at": [0, 1, 0]}}
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let camera: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(camera["ok"], true);
    assert_eq!(camera["shot_plan_revision"], 6);
    assert_eq!(camera["cameras"][&first_shot]["lens_mm"], 50);

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/previz/camera")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "shot": first_shot,
                        "expected_revision": 5,
                        "camera": null
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let stale: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(stale["ok"], false);
    assert_eq!(stale["reason_code"], "previz_conflict");

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/shot-plan/write")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "expected_revision": 6,
                        "changes": [{"shot": first_shot, "camera": null}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/previz/block")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "scene": scene_id
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let blocked: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(blocked["ok"], true);
    assert_eq!(blocked["cameras_added"], serde_json::json!([first_shot]));
    let proposal = blocked["proposal"].as_str().unwrap().to_string();

    let response = app
        .oneshot(
            request("POST", "/api/projects/previz/review")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "action": "undo",
                        "proposal": proposal
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let reviewed: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(reviewed["ok"], true);
    assert_eq!(reviewed["state"], "undone");
    let restored = reviewed["restored"].as_array().unwrap();
    assert_eq!(restored.len(), scene_shots_len);
    assert!(restored.iter().any(|value| value == &first_shot));
    assert!(reviewed["cameras"][&first_shot].is_null());
    assert_eq!(reviewed["shot_plan_revision"], 9);
}

#[tokio::test]
async fn previz_clip_encodes_and_verifies_a_guide() {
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
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let sample: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let project_id = sample["project"]["project_id"].as_str().unwrap();
    let target = parent.path().join("Sample film");
    let script: serde_json::Value =
        serde_json::from_slice(&std::fs::read(target.join("script/script.json")).unwrap()).unwrap();
    let scene = script["state"]["order"][0].as_str().unwrap();
    let shot = script["state"]["scenes"][scene]["shots"][0]
        .as_str()
        .unwrap();
    let frame = "iVBORw0KGgoAAAANSUhEUgAAABAAAAAQCAIAAACQkWg2AAAAI0lEQVR4nGPUCKhgIAUwkaSaYVQDcYCJSHVwMKqBGEByKAEAEQ0BECSnpt8AAAAASUVORK5CYII=";

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/previz/clip")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "shot": shot,
                        "width": 16,
                        "height": 16,
                        "fps_num": 24,
                        "fps_den": 1,
                        "frames": [frame, frame],
                        "sidecar": {"test": true}
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let clip: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(clip["ok"], true);
    assert_eq!(clip["kind"], "motion_guide");
    assert_eq!(clip["probe"]["width"], 16);
    assert_eq!(clip["probe"]["height"], 16);
    assert_eq!(clip["probe"]["frames"], 2);
    assert_eq!(clip["probe"]["codec"], "ffv1");
    let file = target.join(clip["file"].as_str().unwrap());
    assert!(file.is_file());
    let bytes = std::fs::read(&file).unwrap();
    assert!(bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]));
    let sidecar: serde_json::Value = serde_json::from_slice(
        &std::fs::read(target.join(clip["sidecar"].as_str().unwrap())).unwrap(),
    )
    .unwrap();
    assert_eq!(sidecar["kind"], "motion_guide");
    assert_eq!(sidecar["test"], true);
    assert_eq!(sidecar["previz_revision"], 4);
    assert_eq!(sidecar["shot_plan_revision"], 4);
    assert_eq!(sidecar["frames"], 2);

    let small = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEklEQVR4nGM8IafBwMDAxAAGAA1yARJBWiM1AAAAAElFTkSuQmCC";
    let response = app
        .oneshot(
            request("POST", "/api/projects/previz/clip")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "shot": shot,
                        "width": 16,
                        "height": 16,
                        "fps_num": 24,
                        "fps_den": 1,
                        "frames": [small]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let refused: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(refused["ok"], false);
    assert_eq!(refused["reason_code"], "frame_size");
}

#[allow(clippy::while_let_loop)]
fn fake_comfy() -> String {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                continue;
            };
            let mut buffer = Vec::new();
            let mut chunk = [0_u8; 4096];
            let mut content_length = 0_usize;
            loop {
                let Ok(read) = stream.read(&mut chunk) else {
                    break;
                };
                if read == 0 {
                    break;
                }
                buffer.extend_from_slice(&chunk[..read]);
                if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
                    let text = String::from_utf8_lossy(&buffer);
                    for line in text.lines() {
                        if let Some(value) = line
                            .strip_prefix("Content-Length:")
                            .or_else(|| line.strip_prefix("content-length:"))
                        {
                            content_length = value.trim().parse().unwrap_or(0);
                        }
                    }
                    let header_end = buffer
                        .windows(4)
                        .position(|window| window == b"\r\n\r\n")
                        .map(|position| position + 4)
                        .unwrap_or(buffer.len());
                    if buffer.len() >= header_end + content_length {
                        break;
                    }
                }
            }
            let request = String::from_utf8_lossy(&buffer);
            let path = request
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or("/");
            let (status, content_type, body): (&str, &str, Vec<u8>) = if request
                .starts_with("POST /prompt ")
            {
                (
                    "200 OK",
                    "application/json",
                    br#"{"prompt_id":"prompt-1"}"#.to_vec(),
                )
            } else if path.starts_with("/view") {
                ("200 OK", "video/mp4", b"FAKE-MP4-OUTPUT".to_vec())
            } else if path.starts_with("/history/prompt-1") {
                (
                        "200 OK",
                        "application/json",
                        br#"{"prompt-1":{"status":{"completed":true,"status_str":"success"},"outputs":{"93":{"images":[{"filename":"take.mp4","subfolder":"studio-h3","type":"output"}]}}}}"#.to_vec(),
                    )
            } else if path.starts_with("/api/jobs/") {
                ("200 OK", "application/json", b"{}".to_vec())
            } else if path.starts_with("/queue") {
                (
                    "200 OK",
                    "application/json",
                    br#"{"queue_running":[],"queue_pending":[]}"#.to_vec(),
                )
            } else if path.starts_with("/history") {
                ("200 OK", "application/json", b"{}".to_vec())
            } else {
                ("404 Not Found", "application/json", b"{}".to_vec())
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    origin
}

#[tokio::test]
async fn comfy_submit_poll_and_cancel_write_the_job_ledger() {
    let home = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    let origin = fake_comfy();
    std::fs::write(
        home.path().join("config.json"),
        serde_json::json!({
            "server": {},
            "plugins": {"entries": {"film-suite": {"settings": {"comfy_url": origin}}}}
        })
        .to_string(),
    )
    .unwrap();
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
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let sample: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let project_id = sample["project"]["project_id"].as_str().unwrap();
    let database = home
        .path()
        .join("plugin-data/film-suite/generation-jobs.sqlite3");
    let connection = rusqlite::Connection::open(&database).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE studio_jobs (
                studio_job_id TEXT PRIMARY KEY,
                client_request_id TEXT NOT NULL UNIQUE,
                provider_id TEXT NOT NULL,
                target_id TEXT NOT NULL,
                provider_job_id TEXT,
                connection_id TEXT NOT NULL,
                request_json TEXT NOT NULL,
                request_hash TEXT NOT NULL,
                project_id TEXT,
                row_contract INTEGER NOT NULL,
                destination_identity TEXT,
                published_identity TEXT,
                frozen_destination TEXT,
                requested_basename TEXT NOT NULL,
                state TEXT NOT NULL,
                created_at REAL NOT NULL,
                updated_at REAL NOT NULL,
                queued_at REAL,
                running_at REAL,
                completed_at REAL,
                reason_code TEXT,
                published_path TEXT,
                publication_state TEXT DEFAULT 'unpublished',
                source_media_sha256 TEXT,
                published_file_sha256 TEXT,
                provider_output_identity_json TEXT
            );",
        )
        .unwrap();
    drop(connection);

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/submit")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "schema": "studio.generation-request/1",
                        "provider_id": "comfyui-local",
                        "target_id": "minimax-h3-t2v",
                        "client_request_id": "req_test_1",
                        "requested_basename": "harbour.mp4",
                        "project_ref": {"project_id": project_id},
                        "args": {
                            "prompt": "A ferry leaves the harbour.",
                            "duration_seconds": 4,
                            "seed": 1,
                            "aspect_ratio": "16:9 (Widescreen)",
                            "megapixels": 1.0
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let receipt: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(receipt["details"]["status"], "queued");
    assert_eq!(receipt["details"]["provider_job_id"], "prompt-1");
    assert_eq!(receipt["details"]["target_id"], "minimax-h3-t2v");
    let job_id = receipt["details"]["id"].as_str().unwrap().to_string();

    let connection = rusqlite::Connection::open(&database).unwrap();
    let row: (String, String, i64, String) = connection
        .query_row(
            "SELECT provider_job_id, state, row_contract, request_json FROM studio_jobs WHERE studio_job_id = ?1",
            [&job_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(row.0, "prompt-1");
    assert_eq!(row.1, "queued");
    assert_eq!(row.2, 4);
    let request_value: serde_json::Value = serde_json::from_str(&row.3).unwrap();
    assert_eq!(request_value["provider_id"], "comfyui-local");
    assert_eq!(request_value["target_id"], "minimax-h3-t2v");
    assert_eq!(
        request_value["args"]["prompt"],
        "A ferry leaves the harbour."
    );
    drop(connection);

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/poll")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::json!({"id": job_id}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let polled: serde_json::Value = serde_json::from_slice(&body).unwrap();
    println!("POLLED {}", polled);
    assert_eq!(polled["details"]["status"], "ready");
    assert!(polled["details"]["completed_at"].is_number());
    assert_eq!(polled["details"]["saved_bytes"], 15);
    let saved = PathBuf::from(polled["details"]["saved_path"].as_str().unwrap());
    assert!(saved.is_file());
    assert_eq!(std::fs::read(&saved).unwrap(), b"FAKE-MP4-OUTPUT");
    assert!(saved.to_string_lossy().ends_with("harbour.mp4"));
    let connection = rusqlite::Connection::open(&database).unwrap();
    let published: (String, String, String, String) = connection
        .query_row(
            "SELECT state, publication_state, published_path, published_file_sha256 FROM studio_jobs WHERE studio_job_id = ?1",
            [&job_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(published.0, "ready");
    assert_eq!(published.1, "published");
    assert_eq!(PathBuf::from(published.2), saved);
    assert_eq!(published.3.len(), 64);
    drop(connection);

    let response = app
        .clone()
        .oneshot(
            request("GET", &format!("/api/projects/{project_id}/media?limit=20"))
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let media: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let video = media["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["item_id"] == job_id)
        .unwrap();
    assert_eq!(video["has_file"], true);
    let response = app
        .clone()
        .oneshot(
            request("GET", video["stream_url"].as_str().unwrap())
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], b"FAKE-MP4-OUTPUT");

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/submit")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "schema": "studio.generation-request/1",
                        "provider_id": "comfyui-local",
                        "target_id": "minimax-h3-t2v",
                        "client_request_id": "req_test_2",
                        "requested_basename": "cancel.mp4",
                        "project_ref": {"project_id": project_id},
                        "args": {
                            "prompt": "A second take.",
                            "duration_seconds": 4,
                            "seed": 2,
                            "aspect_ratio": "16:9 (Widescreen)",
                            "megapixels": 1.0
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let second: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let second_id = second["details"]["id"].as_str().unwrap().to_string();

    let response = app
        .oneshot(
            request("POST", "/api/cancel")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::json!({"id": second_id}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let cancelled: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(cancelled["details"]["status"], "cancelled");
    assert_eq!(cancelled["reason_code"], "cancelled");
}

#[tokio::test]
async fn jobs_list_reconciles_a_missing_ready_output() {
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
    let film = home.path().join("plugin-data/film-suite");
    std::fs::create_dir_all(&film).unwrap();
    let database = film.join("generation-jobs.sqlite3");
    let connection = rusqlite::Connection::open(&database).unwrap();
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
    let project_id = "prj_11111111111111111111111111111111";
    connection
        .execute(
            "INSERT INTO studio_jobs (studio_job_id, project_id, state, target_id, requested_basename, published_path, request_json, created_at) \
             VALUES (?1, ?2, 'ready', 'minimax-h3-t2v', 'gone.mp4', ?3, ?4, 10.0)",
            rusqlite::params![
                "studio:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                project_id,
                home.path().join("missing/gone.mp4").to_string_lossy().to_string(),
                serde_json::json!({"args": {"prompt": "A gone take"}}).to_string()
            ],
        )
        .unwrap();
    drop(connection);

    let response = app
        .oneshot(
            request("POST", "/api/jobs/list")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "schema": "studio.jobs-list/1",
                        "owner_scope": format!("film_owner:{project_id}"),
                        "limit": 40
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let jobs: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let job = &jobs["jobs"][0];
    assert_eq!(job["state"], "failed");
    assert_eq!(job["raw_state"], "failed");
    assert_eq!(job["reason_code"], "output_missing");
    assert_eq!(jobs["counts"]["failed"], 1);

    let connection = rusqlite::Connection::open(&database).unwrap();
    let (state, reason): (String, Option<String>) = connection
        .query_row(
            "SELECT state, reason_code FROM studio_jobs WHERE studio_job_id = 'studio:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(state, "failed");
    assert_eq!(reason.as_deref(), Some("output_missing"));
}

#[tokio::test]
async fn jobs_dismiss_marks_only_failed_rows_and_lists_no_failure() {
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
    let film = home.path().join("plugin-data/film-suite");
    std::fs::create_dir_all(&film).unwrap();
    let database = film.join("generation-jobs.sqlite3");
    let connection = rusqlite::Connection::open(&database).unwrap();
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
    let project_id = "prj_11111111111111111111111111111111";
    let job_id = "studio:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    connection
        .execute(
            "INSERT INTO studio_jobs (studio_job_id, project_id, state, target_id, requested_basename, request_json, created_at, reason_code) \
             VALUES (?1, ?2, 'failed', 'minimax-h3-t2v', 'bad.mp4', ?3, 10.0, 'render_failed')",
            rusqlite::params![
                job_id,
                project_id,
                serde_json::json!({"args": {"prompt": "A failed take"}}).to_string()
            ],
        )
        .unwrap();
    drop(connection);

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/jobs/dismiss")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "owner_scope": format!("film_owner:{project_id}"),
                        "job_ids": [job_id]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["ok"], true);
    assert_eq!(value["dismissed"][0], job_id);

    let path = home
        .path()
        .join("hermes/film-suite/jobs-dismissed")
        .join(format!("jobs-dismissed-{project_id}.json"));
    let raw = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        raw,
        format!(
            "{{\"schema\": \"studio.jobs-dismissed/1\", \"owner_scope\": \"film_owner:{project_id}\", \"job_ids\": [\"{job_id}\"]}}"
        )
    );

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/jobs/list")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "schema": "studio.jobs-list/1",
                        "owner_scope": format!("film_owner:{project_id}"),
                        "limit": 40,
                        "include_dismissed": true
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let jobs: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(jobs["jobs"][0]["dismissed"], true);
    assert_eq!(jobs["counts"]["failed"], 0);

    let response = app
        .oneshot(
            request("POST", "/api/jobs/dismiss")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "owner_scope": format!("film_owner:{project_id}"),
                        "job_ids": ["studio:cccccccccccccccccccccccccccccccc"]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["ok"], false);
    assert_eq!(value["reason_code"], "job_not_found");
}

#[allow(clippy::while_let_loop)]
fn fake_comfy_image(png: Vec<u8>) -> String {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                continue;
            };
            let mut buffer = Vec::new();
            let mut chunk = [0_u8; 4096];
            let mut content_length = 0_usize;
            loop {
                let Ok(read) = stream.read(&mut chunk) else {
                    break;
                };
                if read == 0 {
                    break;
                }
                buffer.extend_from_slice(&chunk[..read]);
                if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
                    let text = String::from_utf8_lossy(&buffer);
                    for line in text.lines() {
                        if let Some(value) = line
                            .strip_prefix("Content-Length:")
                            .or_else(|| line.strip_prefix("content-length:"))
                        {
                            content_length = value.trim().parse().unwrap_or(0);
                        }
                    }
                    let header_end = buffer
                        .windows(4)
                        .position(|window| window == b"\r\n\r\n")
                        .map(|position| position + 4)
                        .unwrap_or(buffer.len());
                    if buffer.len() >= header_end + content_length {
                        break;
                    }
                }
            }
            let request = String::from_utf8_lossy(&buffer);
            let path = request
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or("/");
            let (status, content_type, body): (&str, &str, Vec<u8>) = if request
                .starts_with("POST /prompt ")
            {
                (
                    "200 OK",
                    "application/json",
                    br#"{"prompt_id":"prompt-image-1"}"#.to_vec(),
                )
            } else if path.starts_with("/view") {
                ("200 OK", "image/png", png.clone())
            } else if path.starts_with("/history/prompt-image-1") {
                (
                        "200 OK",
                        "application/json",
                        br#"{"prompt-image-1":{"status":{"completed":true,"status_str":"success"},"outputs":{"167":{"images":[{"filename":"image.png","subfolder":"","type":"temp"}]}}}}"#.to_vec(),
                    )
            } else if path.starts_with("/queue") {
                (
                    "200 OK",
                    "application/json",
                    br#"{"queue_running":[],"queue_pending":[]}"#.to_vec(),
                )
            } else {
                ("200 OK", "application/json", b"{}".to_vec())
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    origin
}

#[tokio::test]
async fn image_submit_status_publishes_a_picture() {
    use base64::Engine as _;
    use sha2::Digest as _;
    let home = tempfile::tempdir().unwrap();
    let png = base64::engine::general_purpose::STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAABAAAAAQCAIAAACQkWg2AAAAI0lEQVR4nGPUCKhgIAUwkaSaYVQDcYCJSHVwMKqBGEByKAEAEQ0BECSnpt8AAAAASUVORK5CYII=")
        .unwrap();
    let origin = fake_comfy_image(png.clone());
    std::fs::write(
        home.path().join("config.json"),
        serde_json::json!({
            "server": {},
            "plugins": {"entries": {"film-suite": {"settings": {"comfy_url": origin}}}}
        })
        .to_string(),
    )
    .unwrap();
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
    let owner_scope = "film_owner:prj_11111111111111111111111111111111";
    let operation_id = "imgop_0123456789abcdef0123456789abcdef";

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/image-producer/submit")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "schema": "studio.image-producer-operation/1",
                        "kind": "image_producer_submit",
                        "owner_scope": owner_scope,
                        "operation_id": operation_id,
                        "prompt": "A harbour at dusk",
                        "seed": 7,
                        "width": 16,
                        "height": 16
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let submitted: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(submitted["kind"], "image_producer_submit_result");
    assert_eq!(submitted["state"], "queued");
    let job_id = submitted["image_producer_job_id"]
        .as_str()
        .unwrap()
        .to_string();

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/image-producer/status")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "schema": "studio.image-producer-operation/1",
                        "kind": "image_producer_status",
                        "owner_scope": owner_scope,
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
    let status: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(status["state"], "published");
    assert_eq!(status["picture"], "available");

    let material = home
        .path()
        .join("plugin-data/film-suite/image-materials/materials")
        .join(format!("{}.png", hex::encode(sha2::Sha256::digest(&png))));
    assert!(material.is_file());
    assert_eq!(std::fs::read(&material).unwrap(), png);

    let response = app
        .oneshot(
            request("POST", "/api/projects/image-producer/picture")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "schema": "studio.image-producer-operation/1",
                        "kind": "image_producer_picture",
                        "owner_scope": owner_scope,
                        "image_producer_job_id": job_id
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let picture: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(picture["width"], 16);
    assert_eq!(picture["height"], 16);
    assert!(picture["data_base64"]
        .as_str()
        .unwrap()
        .starts_with("iVBORw0KGgo"));
}

#[tokio::test]
async fn image_edits_round_trip_scratch() {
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
    let sha = "a".repeat(64);
    let history = serde_json::json!({
        "schema": "studio.image-history/1",
        "sha": sha,
        "rows": [{}],
        "at": 0,
        "devs": [],
        "masks": []
    });
    let owner_scope = "film_owner:scratch";

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/image/edits/write")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "schema": "studio.image-edits/1",
                        "owner_scope": owner_scope,
                        "sha256": sha,
                        "expected_revision": 0,
                        "develop": {"exposure": 0.5},
                        "history": history
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let written: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(written["revision"], 1);
    assert_eq!(written["schema"], "studio.image-edits/1");
    assert_eq!(written["scope_pictures"], 1);

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/image/edits/read")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "schema": "studio.image-edits/1",
                        "owner_scope": owner_scope
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let index: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(index["count"], 1);
    assert_eq!(index["index"], serde_json::json!([sha]));

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/image/edits/read")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "schema": "studio.image-edits/1",
                        "owner_scope": owner_scope,
                        "sha256s": [sha]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let read: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(read["pictures"][&sha]["revision"], 1);
    assert_eq!(read["pictures"][&sha]["develop"]["exposure"], 0.5);

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/image/edits/write")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "schema": "studio.image-edits/1",
                        "owner_scope": owner_scope,
                        "sha256": sha,
                        "expected_revision": 0,
                        "develop": {"exposure": 0.9},
                        "history": null
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let conflict: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(conflict["error"]["code"], "image_edits_conflict");
    assert_eq!(conflict["revision"], 1);

    let path = home
        .path()
        .join("plugin-data/film-suite/image-edit-catalog/no-project")
        .join(format!("{sha}.json"));
    assert!(path.is_file());
    let stored: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(stored["schema"], "studio.image-edits/1");
    assert_eq!(stored["revision"], 1);
    assert_eq!(stored["scope"], owner_scope);
}

#[tokio::test]
async fn wan_catalog_answers_the_static_target() {
    let home = tempfile::tempdir().unwrap();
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
        .oneshot(
            request("GET", "/api/wan/catalog")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["ok"], true);
    assert_eq!(value["providers"][0]["id"], "wan-local");
    let target = &value["providers"][0]["targets"][0];
    assert_eq!(target["id"], "wan-2.2-ti2v-5b");
    assert_eq!(target["controls"][0]["default"], 640);
    assert_eq!(target["controls"][5]["default"], 42);
    assert!(matches!(
        target["health"]["state"].as_str(),
        Some("ready" | "offline")
    ));
}

#[tokio::test]
async fn system_gpu_answers_the_finite_shape() {
    let home = tempfile::tempdir().unwrap();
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
        .oneshot(
            request("GET", "/api/system/gpu")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["schema"], "studio.gpu-status/1");
    assert!(value["available"].is_boolean());
    assert!(value["gpus"].is_array());
    assert_eq!(value["source"], "nvidia-smi");
    assert_eq!(value["cached_seconds"], 2.0);
}

#[tokio::test]
async fn project_references_round_trip_in_python_bytes() {
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let project_dir = projects.path().join("Reference film");
    std::fs::create_dir_all(&project_dir).unwrap();
    let created =
        cineo_store::project::create_project(home.path(), &project_dir, "Reference film").unwrap();
    let project_id = created.project_id.clone();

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
            request("POST", "/api/projects/references/read")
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
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["ok"], true);
    assert_eq!(value["schema"], "studio.references/1");
    assert_eq!(value["revision"], 0);
    assert_eq!(value["references"].as_array().unwrap().len(), 0);

    let item_id = "imgjob_0123456789abcdef0123456789abcdef";
    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/references/use")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "name": "  MARA   Kane ",
                        "item": {"id": item_id, "kind": "image", "label": " Mara "}
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["ok"], true);
    assert_eq!(value["created"], true);
    assert_eq!(value["added"], true);
    assert_eq!(value["revision"], 1);
    assert_eq!(value["reference"]["name"], "MARA Kane");
    assert_eq!(value["reference"]["key"], "mara kane");
    assert_eq!(value["reference"]["items"][0]["label"], "Mara");
    assert_eq!(value["reference"]["items"][0]["by"], "artist");

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/references/use")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "name": "mara kane",
                        "item": {"id": item_id, "kind": "image", "label": "Mara"}
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["created"], false);
    assert_eq!(value["added"], false);
    assert_eq!(value["revision"], 1);
    assert_eq!(value["reference"]["items"].as_array().unwrap().len(), 1);

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/references/use")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "name": "MARA KANE",
                        "item": {"id": "studio:0123456789abcdef0123456789abcdef", "kind": "video", "label": "Take 2"}
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["created"], false);
    assert_eq!(value["added"], true);
    assert_eq!(value["revision"], 2);
    assert_eq!(value["reference"]["items"].as_array().unwrap().len(), 2);

    let response = app
        .oneshot(
            request("POST", "/api/projects/references/read")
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
    assert_eq!(value["revision"], 2);
    assert_eq!(value["references"][0]["items"].as_array().unwrap().len(), 2);

    let raw = std::fs::read_to_string(project_dir.join("state/references.json")).unwrap();
    assert!(!raw.contains('\n'));
    assert!(!raw.contains(", "));
    assert!(raw.starts_with(
        "{\"schema\":\"studio.references/1\",\"revision\":2,\"references\":[{\"name\":\"MARA Kane\",\"key\":\"mara kane\",\"items\":["
    ));
    let stored: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let at = stored["references"][0]["items"][0]["at"].as_str().unwrap();
    assert_eq!(at.len(), 20);
    assert!(at.ends_with('Z'));
}
