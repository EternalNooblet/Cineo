use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use cineo_api::{build_app, AppState};
use cineo_store::{Config, Layout};
use http_body_util::BodyExt;
use tower::ServiceExt;

fn state(home: &Path) -> Arc<AppState> {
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

async fn cookie(app: &axum::Router, state: &AppState) -> String {
    let bootstrap = state.auth.new_bootstrap();
    let response = app
        .clone()
        .oneshot(
            request("GET", &format!("/auth/bootstrap?token={bootstrap}"))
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

async fn json_body(response: axum::response::Response) -> serde_json::Value {
    let body = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap()
}

fn suite_state() -> serde_json::Value {
    serde_json::json!({
        "schema": "studio.suite-ui-state/1",
        "page": "script",
        "screen": "page",
        "project": {"project_id": "prj_0123456789abcdef0123456789abcdef", "name": "Film"},
        "surface_visible": true,
        "script": {
            "state": "ready",
            "revision": 3,
            "scenes": [{"id": "s-01234567", "number": "1", "heading": "INT. ROOM - NIGHT"}]
        }
    })
}

#[tokio::test]
async fn project_settings_rename_metadata_and_state_extras() {
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let folder = projects.path().join("Settings film");
    std::fs::create_dir_all(&folder).unwrap();
    let created =
        cineo_store::project::create_project(home.path(), &folder, "Settings film").unwrap();
    let project_id = created.project_id.clone();
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let csrf = |builder: axum::http::request::Builder| {
        builder
            .header(header::COOKIE, cookie.clone())
            .header("x-cineo-csrf", "1")
            .header(header::CONTENT_TYPE, "application/json")
    };

    let response = app
        .clone()
        .oneshot(
            csrf(request("PUT", "/api/projects/settings/naming"))
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "template": "{project}_{take}"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert_eq!(value["ok"], true);
    assert_eq!(value["name_template"], "{project}_{take}");
    assert_eq!(value["name_template_default"], false);
    let naming = std::fs::read_to_string(folder.join("naming.json")).unwrap();
    assert_eq!(naming, "{\n \"template\": \"{project}_{take}\"\n}");

    let response = app
        .clone()
        .oneshot(
            csrf(request("PUT", "/api/projects/settings/naming"))
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "template": "{project}_{scene}"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let value = json_body(response).await;
    assert_eq!(value["ok"], false);
    assert_eq!(value["reason_code"], "name_template_not_unique");

    let response = app
        .clone()
        .oneshot(
            csrf(request("POST", "/api/projects/rename"))
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "name": "Renamed film"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert_eq!(value["ok"], true);
    assert_eq!(value["name"], "Renamed film");
    assert_eq!(value["folder_renamed"], false);
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(folder.join("project.json")).unwrap()).unwrap();
    assert_eq!(manifest["name"], "Renamed film");
    assert_eq!(manifest["revision"], 2);

    let approved = tempfile::tempdir().unwrap();
    let response = app
        .clone()
        .oneshot(
            csrf(request("PUT", "/api/projects/metadata"))
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "expected_revision": 2,
                        "name": "Renamed film",
                        "approved_roots": [approved.path().to_string_lossy()]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert_eq!(value["revision"], 3);
    assert_eq!(value["name"], "Renamed film");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(folder.join("project.json")).unwrap()).unwrap();
    assert_eq!(
        manifest["approved_roots"][0],
        approved.path().to_string_lossy().as_ref()
    );

    let response = app
        .clone()
        .oneshot(
            csrf(request("POST", "/api/projects/state"))
                .body(Body::from(
                    serde_json::json!({"project_ref": {"project_id": project_id}}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert_eq!(value["project_folder"], folder.to_string_lossy().as_ref());
    assert_eq!(
        value["output_folder"],
        folder.join("output").to_string_lossy().as_ref()
    );
    assert_eq!(value["output_folder_default"], true);
    assert_eq!(value["name_template"], "{project}_{take}");
    let roots = value["approved_roots"].as_array().unwrap();
    assert!(roots
        .iter()
        .any(|root| root == approved.path().to_string_lossy().as_ref()));

    let output = tempfile::tempdir().unwrap();
    let response = app
        .clone()
        .oneshot(
            csrf(request("PUT", "/api/projects/settings/output"))
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "output_folder": output.path().to_string_lossy()
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let value = json_body(response).await;
    assert_eq!(value["ok"], true);
    assert_eq!(
        value["output_folder"],
        output.path().to_string_lossy().as_ref()
    );
    assert_eq!(value["output_folder_default"], false);
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(folder.join("project.json")).unwrap()).unwrap();
    assert_eq!(
        manifest["output_folder"],
        output.path().to_string_lossy().as_ref()
    );
    let consents = std::fs::read_to_string(
        home.path()
            .join("hermes/film-suite/output-folder-consents.json"),
    )
    .unwrap();
    assert!(consents.contains(&project_id));

    let response = app
        .oneshot(
            csrf(request("PUT", "/api/projects/settings/output"))
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "output_folder": null
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let value = json_body(response).await;
    assert_eq!(value["ok"], true);
    assert_eq!(value["output_folder_default"], true);
}

#[tokio::test]
async fn small_host_reads_answer() {
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let get = |uri: &str| {
        request("GET", uri)
            .header(header::COOKIE, &cookie)
            .body(Body::empty())
            .unwrap()
    };

    let response = app.clone().oneshot(get("/api/health/core")).await.unwrap();
    let value = json_body(response).await;
    assert_eq!(value["available"], false);

    let response = app.clone().oneshot(get("/api/dependencies")).await.unwrap();
    let value = json_body(response).await;
    assert_eq!(value["ready"], true);
    assert_eq!(value["state"], "ready");
    assert!(value["tools"]["ffmpeg"].is_boolean());
    assert!(value["engine"].is_object());

    let response = app
        .oneshot(
            request("POST", "/api/events/ping")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let value = json_body(response).await;
    assert_eq!(value["ok"], true);
    assert_eq!(value["v"], 1);
    assert_eq!(value["events"].as_array().unwrap().len(), 9);
}

#[tokio::test]
async fn loose_folders_and_folder_grants_round_trip() {
    let home = tempfile::tempdir().unwrap();
    let loose = tempfile::tempdir().unwrap();
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let put = |uri: &str, body: serde_json::Value| {
        request("PUT", uri)
            .header(header::COOKIE, &cookie)
            .header("x-cineo-csrf", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };

    let response = app
        .clone()
        .oneshot(put(
            "/api/projects/loose/folders",
            serde_json::json!({
                "expected_revision": null,
                "approved_roots": [loose.path().to_string_lossy()]
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert_eq!(value["revision"], 1);
    assert_eq!(
        value["approved_roots"][0],
        loose.path().to_string_lossy().as_ref()
    );
    let raw = std::fs::read_to_string(
        home.path()
            .join("hermes/film-suite/loose-work-folders.json"),
    )
    .unwrap();
    assert!(raw.starts_with("{\n  \"schema\": \"studio.loose-folders/1\",\n  \"revision\": 1,"));

    let response = app
        .clone()
        .oneshot(put(
            "/api/projects/loose/folders",
            serde_json::json!({
                "expected_revision": 0,
                "approved_roots": []
            }),
        ))
        .await
        .unwrap();
    let value = json_body(response).await;
    assert_eq!(value["error"]["code"], "project_conflict");
    assert_eq!(value["revision"], 1);

    let response = app
        .clone()
        .oneshot(put(
            "/api/projects/folder-grants",
            serde_json::json!({"granted": [loose.path().to_string_lossy()]}),
        ))
        .await
        .unwrap();
    let value = json_body(response).await;
    assert_eq!(value["granted"].as_array().unwrap().len(), 1);
    assert_eq!(value["revoked"].as_array().unwrap().len(), 0);

    let response = app
        .oneshot(put(
            "/api/projects/folder-grants",
            serde_json::json!({"granted": []}),
        ))
        .await
        .unwrap();
    let value = json_body(response).await;
    assert_eq!(value["granted"].as_array().unwrap().len(), 0);
    assert_eq!(value["revoked"][0], loose.path().to_string_lossy().as_ref());
}

#[tokio::test]
async fn timeline_revisions_route_lists_and_reads() {
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let folder = projects.path().join("Timeline film");
    std::fs::create_dir_all(&folder).unwrap();
    let created =
        cineo_store::project::create_project(home.path(), &folder, "Timeline film").unwrap();
    let project_id = created.project_id.clone();
    let envelope = |revision: u64, label: &str| {
        serde_json::json!({
            "schema": "studio.timeline/1",
            "project_id": project_id,
            "revision": revision,
            "updated_at": "2026-01-01T00:00:00Z",
            "label": label,
            "by": "artist",
            "state": {
                "active": "tl_1",
                "timelines": [{
                    "id": "tl_1",
                    "tracks": [{"id": "V1", "items": [{
                        "type": "clip",
                        "source": {"kind": "image", "ref": "imgjob_0123456789abcdef0123456789abcdef"}
                    }]}],
                    "markers": [],
                    "transitions": []
                }]
            }
        })
    };
    std::fs::write(
        folder.join("state/timeline.json"),
        envelope(2, "current").to_string(),
    )
    .unwrap();
    std::fs::write(
        folder.join("state/timeline.json.r1"),
        envelope(1, "first").to_string(),
    )
    .unwrap();

    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/timeline/revisions")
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
    let value = json_body(response).await;
    assert_eq!(value["revision"], 2);
    assert_eq!(value["revisions"][0]["revision"], 1);
    assert_eq!(value["revisions"][0]["label"], "first");

    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/projects/timeline/revisions")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "project_ref": {"project_id": project_id},
                        "revision": 1
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let value = json_body(response).await;
    assert_eq!(value["exists"], true);
    assert_eq!(value["revision"], 1);
    assert_eq!(value["state"]["active"], "tl_1");

    let response = app
        .oneshot(
            request("POST", "/api/projects/timeline/refs")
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
    let value = json_body(response).await;
    assert_eq!(value["revision"], 2);
    assert_eq!(
        value["refs"][0]["ref"],
        "imgjob_0123456789abcdef0123456789abcdef"
    );
    assert_eq!(value["refs"][0]["kind"], "image");
    assert_eq!(value["refs"][0]["clips"], 1);
    assert_eq!(value["refs"][0]["timelines"][0], "tl_1");
}

#[tokio::test]
async fn suite_bridge_state_actions_and_ack() {
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let window = "win_0123456789abcdef0123456789abcdef";
    let post = |uri: &str, body: serde_json::Value| {
        request("POST", uri)
            .header(header::COOKIE, &cookie)
            .header("x-cineo-csrf", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };

    let response = app
        .clone()
        .oneshot(post(
            "/api/suite/bridge/state",
            serde_json::json!({"window_id": window, "state": suite_state()}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert_eq!(value["ok"], true);
    assert_eq!(value["schema"], "studio.suite-ui-state/1");
    assert_eq!(value["window_id"], window);
    assert_eq!(value["revision"], 1);

    let response = app
        .clone()
        .oneshot(post(
            "/api/suite/bridge/state",
            serde_json::json!({"window_id": window, "state": suite_state()}),
        ))
        .await
        .unwrap();
    let value = json_body(response).await;
    assert_eq!(value["revision"], 1);

    let response = app
        .clone()
        .oneshot(post(
            "/api/suite/bridge/actions",
            serde_json::json!({"window_id": window}),
        ))
        .await
        .unwrap();
    let value = json_body(response).await;
    assert_eq!(value["ok"], true);
    assert_eq!(value["actions"].as_array().unwrap().len(), 0);

    let action = "act_0123456789abcdef0123456789abcdef";
    let pending = home
        .path()
        .join("plugins/film-suite/suite-bridge/actions")
        .join(window)
        .join("pending");
    std::fs::create_dir_all(&pending).unwrap();
    std::fs::write(
        pending.join(format!("{action}.json")),
        serde_json::json!({
            "schema": "studio.suite-ui-action/1",
            "action_id": action,
            "window_id": window,
            "action": "open_page",
            "payload": {"page": "image"},
            "created_at": 1000.0,
            "seq": 1,
            "expires_at": 9999999999.0
        })
        .to_string(),
    )
    .unwrap();
    let response = app
        .clone()
        .oneshot(post(
            "/api/suite/bridge/actions",
            serde_json::json!({"window_id": window}),
        ))
        .await
        .unwrap();
    let value = json_body(response).await;
    assert_eq!(value["actions"][0]["action"], "open_page");

    let response = app
        .clone()
        .oneshot(post(
            "/api/suite/bridge/ack",
            serde_json::json!({
                "window_id": window,
                "action_id": action,
                "ack": {"ok": true, "reason_code": null, "message": null, "applied": null}
            }),
        ))
        .await
        .unwrap();
    let value = json_body(response).await;
    assert_eq!(value["ok"], true);
    assert_eq!(value["schema"], "studio.suite-ui-ack/1");
    assert_eq!(value["action_id"], action);
    assert!(!pending.join(format!("{action}.json")).exists());

    let response = app
        .clone()
        .oneshot(post(
            "/api/suite/bridge/state",
            serde_json::json!({"window_id": window, "state": suite_state(), "extra": true}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let value = json_body(response).await;
    assert_eq!(value["ok"], false);
    assert_eq!(value["reason_code"], "invalid_suite_bridge_request");

    let response = app
        .oneshot(
            request("GET", "/api/generation/catalog")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let value = json_body(response).await;
    assert_eq!(value["schema"], "studio.generation-catalog/1");
    assert_eq!(
        value["providers"][0]["targets"].as_array().unwrap().len(),
        7
    );
}
