use std::io::{Read, Write};
use std::net::TcpListener;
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

fn write_request(cookie: &str, body: &serde_json::Value) -> Request<Body> {
    Request::builder()
        .method("PUT")
        .uri("/api/settings")
        .header(header::HOST, "127.0.0.1:8765")
        .header(header::COOKIE, cookie)
        .header("x-cineo-csrf", "1")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

async fn json_body(response: axum::response::Response) -> serde_json::Value {
    let body = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap()
}

#[tokio::test]
async fn settings_read_write_and_validation() {
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/settings")
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert_eq!(value["plugin"], "film-suite");
    assert_eq!(
        value["settings"]["unload_after_minutes"]["key"],
        "unload_after_minutes"
    );
    assert_eq!(value["settings"]["unload_after_minutes"]["default"], 10);
    assert_eq!(value["settings"]["comfy_root"]["key"], "comfy_root");
    assert!(value["settings"]["comfy_models"]["folders"].is_array());

    let response = app
        .clone()
        .oneshot(write_request(&cookie, &json!({"unload_after_minutes": 5})))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert_eq!(value["written"], json!(["unload_after_minutes"]));
    assert_eq!(value["settings"]["unload_after_minutes"]["value"], 5);
    let config = Config::load(Some(home.path().to_path_buf()));
    assert_eq!(
        config.setting_value("unload_after_minutes"),
        Some(&json!(5))
    );

    let response = app
        .clone()
        .oneshot(write_request(
            &cookie,
            &json!({"comfy_url": "http://127.0.0.1:8188/"}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert_eq!(
        value["settings"]["comfy_url"]["value"],
        "http://127.0.0.1:8188"
    );
    let config = Config::load(Some(home.path().to_path_buf()));
    assert_eq!(
        config.setting("comfy_url").as_deref(),
        Some("http://127.0.0.1:8188")
    );

    let response = app
        .clone()
        .oneshot(write_request(
            &cookie,
            &json!({"comfy_url": "not an address"}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let value = json_body(response).await;
    assert_eq!(value["error"]["code"], "settings_invalid");

    let missing = home.path().join("no-such-folder");
    let response = app
        .clone()
        .oneshot(write_request(
            &cookie,
            &json!({"comfy_root": missing.to_string_lossy()}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let value = json_body(response).await;
    assert_eq!(value["error"]["code"], "settings_invalid");
    assert!(value["error"]["message"]
        .as_str()
        .unwrap()
        .contains("does not exist"));

    let response = app
        .clone()
        .oneshot(write_request(
            &cookie,
            &json!({"unload_after_minutes": 1441}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let value = json_body(response).await;
    assert_eq!(value["error"]["code"], "settings_minutes");
}

#[tokio::test]
async fn settings_test_asks_a_comfyui_and_reports_the_version() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buffer = [0u8; 2048];
            let _ = stream.read(&mut buffer);
            let body = r#"{"system":{"comfyui_version":"0.3.55"}}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let url = format!("http://127.0.0.1:{port}");
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/settings/test")
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"comfy_url": url}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert_eq!(value["ok"], true);
    assert_eq!(value["version"], "0.3.55");
    assert_eq!(value["address"], format!("127.0.0.1:{port}"));
    server.join().unwrap();

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/settings/test")
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"comfy_url": "ftp://x:1"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let value = json_body(response).await;
    assert_eq!(value["error"]["code"], "settings_invalid");
}

fn post_request(cookie: &str, uri: &str, body: &serde_json::Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::HOST, "127.0.0.1:8765")
        .header(header::COOKIE, cookie)
        .header("x-cineo-csrf", "1")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

#[tokio::test]
async fn style_search_detail_and_cached_thumbnails() {
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let response = app
        .clone()
        .oneshot(post_request(&cookie, "/api/styles/search", &json!({})))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert_eq!(value["query"], "");
    assert!(value["total"].as_u64().unwrap() > 3000);
    assert_eq!(value["total"], value["catalog_total"]);
    let first = value["items"][0].clone();
    let id = first["id"].as_str().unwrap().to_string();

    let response = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/styles/search",
            &json!({"query": "noir", "limit": 5}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert!(value["items"].as_array().unwrap().len() <= 5);

    let response = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/styles/detail",
            &json!({"id": id}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert_eq!(value["id"], id);
    assert!(value["style"].as_str().unwrap().contains("Style keywords:"));

    let response = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/styles/detail",
            &json!({"id": "00000000-0000-0000-0000-000000000000"}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let value = json_body(response).await;
    assert_eq!(value["error"]["code"], "style_unknown");

    let cache = home
        .path()
        .join("plugin-data/hermes/film-suite/style-thumbs");
    std::fs::create_dir_all(&cache).unwrap();
    let image = b"\x89PNG\r\n\x1a\ncached-preview";
    std::fs::write(cache.join(format!("{id}-256.img")), image).unwrap();

    let response = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/styles/thumbs",
            &json!({"ids": [id, "00000000-0000-0000-0000-000000000000"], "cached_only": true}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert!(value["thumbs"][&id]
        .as_str()
        .unwrap()
        .starts_with("data:image/png;base64,"));
    assert!(value["thumbs"]
        .get("00000000-0000-0000-0000-000000000000")
        .is_none());

    let response = app
        .oneshot(post_request(
            &cookie,
            "/api/styles/thumbs",
            &json!({"ids": ["not-a-board"], "cached_only": true}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let value = json_body(response).await;
    assert_eq!(value["error"]["code"], "invalid_style_request");
}

#[tokio::test]
async fn style_categories_round_trip_and_conflicts() {
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let response = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/styles/categories/read",
            &json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert_eq!(value["revision"], 0);
    assert_eq!(value["categories"][0]["id"], "cat_000000000000");
    assert_eq!(value["categories"][0]["name"], "Favourites");

    let search = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/styles/search",
            &json!({"limit": 1}),
        ))
        .await
        .unwrap();
    let search = json_body(search).await;
    let board = search["items"][0]["id"].as_str().unwrap().to_string();

    let response = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/styles/categories/write",
            &json!({
                "expected_revision": 0,
                "categories": [{"name": "Mood", "boards": [board]}]
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert_eq!(value["revision"], 1);
    assert_eq!(value["categories"].as_array().unwrap().len(), 2);
    assert_eq!(value["categories"][1]["name"], "Mood");

    let response = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/styles/categories/read",
            &json!({}),
        ))
        .await
        .unwrap();
    let value = json_body(response).await;
    assert_eq!(value["revision"], 1);
    assert_eq!(value["categories"][1]["boards"][0], board);

    let response = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/styles/categories/write",
            &json!({"expected_revision": 0, "categories": []}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let value = json_body(response).await;
    assert_eq!(value["error"]["code"], "style_categories_conflict");

    let response = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/styles/categories/write",
            &json!({
                "expected_revision": 1,
                "categories": [{"name": "Mood", "boards": []}, {"name": "mood", "boards": []}]
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let value = json_body(response).await;
    assert_eq!(value["error"]["code"], "style_category_exists");

    let response = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/styles/categories/write",
            &json!({
                "expected_revision": 1,
                "categories": [{"name": "Unknown board", "boards": ["00000000-0000-0000-0000-000000000000"]}]
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let value = json_body(response).await;
    assert_eq!(value["error"]["code"], "style_unknown");
}

fn state_with_models(home: &std::path::Path, models: &std::path::Path) -> Arc<AppState> {
    let mut config = Config::load(Some(home.to_path_buf()));
    config.ensure_file().unwrap();
    config
        .set_setting("comfy_models", json!(models.to_string_lossy()))
        .unwrap();
    config
        .set_setting("comfy_url", json!("http://127.0.0.1:1"))
        .unwrap();
    if let Some(root) = models.parent() {
        config
            .set_setting("comfy_root", json!(root.to_string_lossy()))
            .unwrap();
    }
    let layout = Layout::new(home);
    layout.create().unwrap();
    let mut state = AppState::new(Config::load(Some(home.to_path_buf())), layout);
    state.testing = true;
    Arc::new(state)
}

#[tokio::test]
async fn model_catalog_lists_the_families_and_local_files() {
    let home = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let models = root.path().join("models");
    let folder = models.join("diffusion_models");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("krea2_turbo_int8_convrot.safetensors"),
        b"local",
    )
    .unwrap();
    std::fs::create_dir_all(models.join("text_encoders")).unwrap();
    std::fs::write(
        models.join("text_encoders/qwen3vl_4b_fp8_scaled.safetensors"),
        b"local",
    )
    .unwrap();
    std::fs::create_dir_all(models.join("vae")).unwrap();
    std::fs::write(models.join("vae/qwen_image_vae.safetensors"), b"local").unwrap();
    let state = state_with_models(home.path(), &models);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let response = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/models/catalog",
            &json!({"check_classes": false}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert_eq!(value["schema"], "studio.model-catalog/1");
    assert!(value.get("engine").is_none());
    let families = value["families"].as_array().unwrap();
    assert!(families
        .iter()
        .any(|family| family["id"] == "qwen_image_2_1"));
    assert!(!families.iter().any(|family| family["kind"] == "voice"));
    let krea2 = families
        .iter()
        .find(|family| family["id"] == "krea2")
        .unwrap();
    let turbo = krea2["variants"]
        .as_array()
        .unwrap()
        .iter()
        .find(|variant| variant["id"] == "turbo")
        .unwrap();
    assert_eq!(turbo["files"]["diffusion_model"][0]["present"], true);
    assert_eq!(turbo["files"]["text_encoder"][0]["present"], true);
    assert_eq!(turbo["health"]["state"], "unchecked");
    assert_eq!(
        turbo["submit"]["tool"], "continuo_image_submit",
        "Krea 2 rows carry a whole render spec"
    );
    assert_eq!(turbo["submit"]["render_spec"]["profile"], "turbo");
    let qwen = families
        .iter()
        .find(|family| family["id"] == "qwen_image_2_1")
        .unwrap();
    let qwen_create = &qwen["variants"][0];
    assert_eq!(qwen_create["workflow"]["run"]["batch"]["max"], 8);
    assert_eq!(
        qwen_create["submit"]["tool"],
        "continuo_image_workflow_submit"
    );

    let response = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/models/catalog",
            &json!({"check_classes": true}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let checked = json_body(response).await;
    assert_eq!(checked["engine"]["reachable"], false);
    let checked_krea2 = checked["families"]
        .as_array()
        .unwrap()
        .iter()
        .find(|family| family["id"] == "krea2")
        .unwrap();
    let checked_turbo = checked_krea2["variants"]
        .as_array()
        .unwrap()
        .iter()
        .find(|variant| variant["id"] == "turbo")
        .unwrap();
    assert_eq!(checked_turbo["suite_targets"], json!([]));
    assert_eq!(checked_turbo["evidence"]["availability"], "unavailable");
    assert!(checked_turbo["evidence"]["reason"]
        .as_str()
        .unwrap()
        .contains("No ComfyUI answers at 127.0.0.1:1"));

    let response = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/models/catalog",
            &json!({"check_classes": false, "kinds": ["voice"]}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    let families = value["families"].as_array().unwrap();
    assert!(!families.is_empty());
    assert!(families.iter().all(|family| family["kind"] == "voice"));

    let response = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/models/catalog",
            &json!({"check_classes": false, "kinds": []}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let value = json_body(response).await;
    assert_eq!(value["error"]["code"], "invalid_model_catalog_request");

    let response = app
        .oneshot(post_request(
            &cookie,
            "/api/models/catalog",
            &json!({"check_classes": false, "extra": true}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let value = json_body(response).await;
    assert_eq!(value["error"]["code"], "invalid_model_catalog_request");
}

#[tokio::test]
async fn models_missing_reports_absent_and_wrong_hash_files() {
    let home = tempfile::tempdir().unwrap();
    let models = tempfile::tempdir().unwrap();
    let folder = models.path().join("frame_interpolation");
    std::fs::create_dir_all(&folder).unwrap();
    let rife = folder.join("rife_v4.26.safetensors");
    let file = std::fs::File::create(&rife).unwrap();
    file.set_len(22_674_688).unwrap();
    drop(file);
    let state = state_with_models(home.path(), models.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/models/missing?workflow=minimax-h3-finish-v1")
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert_eq!(value["schema"], "studio.models-missing/1");
    let rows = value["workflows"]["minimax-h3-finish-v1"]["missing"]
        .as_array()
        .unwrap();
    let rife_row = rows
        .iter()
        .find(|row| row["name"] == "rife_v4.26.safetensors")
        .unwrap();
    assert_eq!(rife_row["state"], "wrong_hash");
    assert_eq!(rife_row["folder"], "frame_interpolation");
    assert!(value["engine"]["reachable"].is_boolean());

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/models/missing?workflow=minimax-h3-frames-v1")
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    let rows = value["workflows"]["minimax-h3-frames-v1"]["missing"]
        .as_array()
        .unwrap();
    assert!(!rows.is_empty());
    assert!(rows.iter().all(|row| row["state"] == "absent"));

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/models/missing?workflow=no-such-workflow")
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let value = json_body(response).await;
    assert_eq!(value["error"]["code"], "unknown_workflow");

    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/models/missing?workflow=Not-An-Id")
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let value = json_body(response).await;
    assert_eq!(value["error"]["code"], "invalid_request");
}

fn file_sha(path: &std::path::Path) -> String {
    use sha2::{Digest, Sha256};
    let mut file = std::fs::File::open(path).unwrap();
    let mut digest = Sha256::new();
    std::io::copy(&mut file, &mut digest).unwrap();
    hex::encode(digest.finalize())
}

#[tokio::test]
async fn scene_analyse_map_and_camera_without_the_engine() {
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let folder = projects.path().join("Scene film");
    std::fs::create_dir_all(&folder).unwrap();
    let created = cineo_store::project::create_project_with_roots(
        home.path(),
        &folder,
        "Scene film",
        &[folder.to_string_lossy().to_string()],
    )
    .unwrap();
    let project_id = created.project_id.clone();
    let clip = folder.join("clip.mp4");
    std::fs::write(&clip, b"not really a video").unwrap();
    let sha = file_sha(&clip);
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let response = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/scene/analyse",
            &json!({
                "project_ref": {"project_id": project_id},
                "path": clip.to_string_lossy(),
                "media_id": format!("file:{sha}")
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert_eq!(value["state"], "done");
    assert_eq!(value["job_id"], json!(null));
    assert_eq!(value["map"]["engine"]["state"], "not_installed");
    assert_eq!(value["map"]["engine"]["label"], "Not installed");
    assert_eq!(value["map"]["source"]["media_id"], format!("file:{sha}"));
    assert_eq!(value["map"]["clock"], json!(null));

    let response = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/scene/analyse",
            &json!({"project_ref": {"project_id": project_id}}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert_eq!(value["error"]["code"], "invalid_request");

    let response = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/scene/analyse",
            &json!({
                "project_ref": {"project_id": project_id},
                "path": clip.to_string_lossy(),
                "media_id": "not-a-media-id"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let value = json_body(response).await;
    assert_eq!(value["error"]["code"], "invalid_request");

    let response = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/scene/analyse",
            &json!({
                "project_ref": {"project_id": project_id},
                "path": clip.to_string_lossy(),
                "media_id": format!("file:{}", "0".repeat(64))
            }),
        ))
        .await
        .unwrap();
    let value = json_body(response).await;
    assert_eq!(value["error"]["code"], "media_mismatch");

    let outside = projects.path().join("outside.mp4");
    std::fs::write(&outside, b"outside").unwrap();
    let response = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/scene/analyse",
            &json!({
                "project_ref": {"project_id": project_id},
                "path": outside.to_string_lossy()
            }),
        ))
        .await
        .unwrap();
    let value = json_body(response).await;
    assert_eq!(value["error"]["code"], "file_outside_roots");

    let response = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/scene/map",
            &json!({
                "project_ref": {"project_id": project_id},
                "path": clip.to_string_lossy()
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert_eq!(value["state"], "done");
    assert_eq!(value["map"]["engine"]["state"], "not_installed");

    let response = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/scene/map",
            &json!({"job_id": format!("scn_{}", "0".repeat(32))}),
        ))
        .await
        .unwrap();
    let value = json_body(response).await;
    assert_eq!(value["error"]["code"], "job_unknown");

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/scene/map")
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let value = json_body(response).await;
    assert_eq!(value["error"]["code"], "invalid_request");

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/scene/map?job_id=not-a-job")
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let value = json_body(response).await;
    assert_eq!(value["error"]["code"], "invalid_request");

    let response = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/scene/camera",
            &json!({"path": clip.to_string_lossy(), "project_ref": {"project_id": project_id}, "approved_roots": [folder.to_string_lossy()]}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert_eq!(value["error"]["code"], "engine_missing");

    let response = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/scene/camera",
            &json!({"path": clip.to_string_lossy(), "take_id": "studio:abc"}),
        ))
        .await
        .unwrap();
    let value = json_body(response).await;
    assert_eq!(value["error"]["code"], "invalid_request");

    let response = app
        .oneshot(post_request(
            &cookie,
            "/api/scene/camera",
            &json!({"path": outside.to_string_lossy(), "project_ref": {"project_id": project_id}, "approved_roots": [folder.to_string_lossy()]}),
        ))
        .await
        .unwrap();
    let value = json_body(response).await;
    assert_eq!(value["error"]["code"], "file_outside_roots");
}

fn make_clip(path: &std::path::Path, seconds: &str) -> bool {
    std::process::Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!("testsrc=size=64x48:rate=10:duration={seconds}"),
            "-pix_fmt",
            "yuv420p",
            "-y",
        ])
        .arg(path)
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[tokio::test]
async fn recipe_stamp_writes_the_sidecar_and_backfill_skips() {
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let folder = projects.path().join("Recipe film");
    std::fs::create_dir_all(&folder).unwrap();
    let created = cineo_store::project::create_project_with_roots(
        home.path(),
        &folder,
        "Recipe film",
        &[folder.to_string_lossy().to_string()],
    )
    .unwrap();
    let project_id = created.project_id.clone();
    let clip = folder.join("clip.mp4");
    if !make_clip(&clip, "0.5") {
        return;
    }
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let body = json!({
        "path": clip.to_string_lossy(),
        "recipe": {
            "providerId": "flux3-managed",
            "targetId": "text-to-video",
            "args": {"prompt": "A lighthouse at dusk", "seed": 7},
            "filename": "clip.mp4"
        },
        "project_ref": {"project_id": project_id},
        "approved_roots": [folder.to_string_lossy()],
        "job_id": "legacy-1",
        "shot": "sh-12345678",
        "take": 2
    });
    let response = app
        .clone()
        .oneshot(post_request(&cookie, "/api/recipe/stamp", &body))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert_eq!(value["stamped"], true);
    let sidecar = std::path::PathBuf::from(value["sidecar"].as_str().unwrap());
    assert!(sidecar.is_file());
    let document: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&sidecar).unwrap()).unwrap();
    assert_eq!(document["schema"], "flux3.recipe/2");
    assert_eq!(document["job_id"], "legacy-1");
    assert_eq!(document["provider_job_id"], "legacy-1");
    assert_eq!(document["shot"], "sh-12345678");
    assert_eq!(document["take"], 2);
    assert_eq!(document["entry"]["args"]["prompt"], "A lighthouse at dusk");
    assert_eq!(document["entry"]["args"]["seed"], 7);
    assert_eq!(
        document["published_file_sha256"].as_str().unwrap().len(),
        64
    );
    let embedded = cineo_media::derivation::read_embedded_recipe(&clip).unwrap();
    assert_eq!(embedded["schema"], "flux3.recipe/2");
    assert_eq!(embedded["job_id"], "legacy-1");

    let response = app
        .clone()
        .oneshot(post_request(&cookie, "/api/recipe/stamp", &body))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert_eq!(value["stamped"], true, "the same stamp is idempotent");

    let read = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/recipe/read",
            &json!({"path": clip.to_string_lossy(), "project_ref": {"project_id": project_id}, "approved_roots": [folder.to_string_lossy()]}),
        ))
        .await
        .unwrap();
    assert_eq!(read.status(), StatusCode::OK);
    let value = json_body(read).await;
    assert_eq!(value["recipe"]["job_id"], "legacy-1");
    assert_eq!(value["normalized_recipe"]["provider_id"], "flux3-managed");

    let outside = projects.path().join("outside.mp4");
    std::fs::write(&outside, b"outside").unwrap();
    let response = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/recipe/stamp",
            &json!({
                "path": outside.to_string_lossy(),
                "recipe": {"providerId": "flux3-managed", "args": {"prompt": "x"}},
                "project_ref": {"project_id": project_id},
                "approved_roots": [folder.to_string_lossy()]
            }),
        ))
        .await
        .unwrap();
    let value = json_body(response).await;
    assert!(value["error"]
        .as_str()
        .unwrap()
        .contains("outside every approved root"));

    let studio = folder.join("studio.mp4");
    if !make_clip(&studio, "0.4") {
        return;
    }
    let response = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/recipe/stamp",
            &json!({
                "path": studio.to_string_lossy(),
                "recipe": {
                    "providerId": "comfyui-local",
                    "targetId": "minimax-h3-t2v",
                    "args": {"prompt": "Studio take", "seed": 3, "duration_seconds": 5},
                    "saveTo": folder.join("studio.mp4").to_string_lossy(),
                    "filename": "studio.mp4"
                },
                "project_ref": {"project_id": project_id},
                "approved_roots": [folder.to_string_lossy()],
                "job_id": "studio:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert_eq!(value["stamped"], true);
    let studio_sidecar = std::path::PathBuf::from(value["sidecar"].as_str().unwrap());
    let document: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&studio_sidecar).unwrap()).unwrap();
    assert_eq!(document["schema"], "studio.recipe/1");
    assert_eq!(document["provider_id"], "comfyui-local");
    assert_eq!(document["target_id"], "minimax-h3-t2v");
    assert_eq!(document["prompt"], "Studio take");
    assert_eq!(document["seed"], 3);
    assert_eq!(document["asset_identity"], "studio.mp4");
    assert_eq!(document["entry"].get("saveTo"), None);
    assert!(document.get("provider_job_id").is_none());

    let second = folder.join("second.mp4");
    if !make_clip(&second, "0.4") {
        return;
    }
    let backfill = json!({
        "jobs": [
            {
                "id": "legacy-2",
                "savedPath": second.to_string_lossy(),
                "entry": {"providerId": "flux3-managed", "targetId": "text-to-video", "args": {"prompt": "Second"}},
                "shot": "sh-87654321"
            },
            {"id": "no-file"}
        ],
        "project_ref": {"project_id": project_id},
        "approved_roots": [folder.to_string_lossy()]
    });
    let response = app
        .clone()
        .oneshot(post_request(&cookie, "/api/recipe/backfill", &backfill))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert_eq!(value["stamped"], 1);
    assert_eq!(value["skipped"], 1);
    assert_eq!(value["failed"], 0);
    assert!(value["errors"].as_array().unwrap().is_empty());

    let response = app
        .oneshot(post_request(&cookie, "/api/recipe/backfill", &backfill))
        .await
        .unwrap();
    let value = json_body(response).await;
    assert_eq!(value["stamped"], 0);
    assert_eq!(value["skipped"], 2);
}

#[tokio::test]
async fn scene_engine_job_builds_the_map_and_camera_measure() {
    let python = std::process::Command::new("python3")
        .args(["-c", "import sys;print(sys.executable)"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|path| !path.is_empty());
    let Some(python) = python else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let folder = projects.path().join("Engine film");
    std::fs::create_dir_all(&folder).unwrap();
    let created = cineo_store::project::create_project_with_roots(
        home.path(),
        &folder,
        "Engine film",
        &[folder.to_string_lossy().to_string()],
    )
    .unwrap();
    let project_id = created.project_id.clone();
    let clip = folder.join("clip.mp4");
    std::fs::write(&clip, b"fake media").unwrap();
    let engine = home
        .path()
        .join("plugin-data/hermes/film-suite/engines/scene-analysis");
    std::fs::create_dir_all(&engine).unwrap();
    let runner = engine.join("runner.py");
    std::fs::write(
        &runner,
        r#"import json, sys
print(json.dumps({
  "schema": "studio.scene-runner-result/1",
  "ok": True,
  "device": "cpu",
  "parts": {
    "cuts": {"fps": 24.0, "n_frames": 48, "events": [{"kind": "hard", "start_frame": 12}]},
    "speakers": {"count": 2, "turns": [{"speaker": "A", "start_s": 0.5, "end_s": 1.0}]},
    "sync": {"available": True, "offset_frames": 2, "offset_only": False, "frozen": []},
    "motion": {"fps": 24.0, "energy": [0.1, 0.2]}
  },
  "errors": {},
  "versions": {"torch": "test"},
  "job": {"device": "cpu"}
}))"#,
    )
    .unwrap();
    let camera = engine.join("camera_flow.py");
    std::fs::write(
        &camera,
        r#"import json, sys
print(json.dumps({"ok": True, "camera": {"zoom": 1.2, "tx": 0.03, "ty": -0.01, "rot_deg": 0.5, "inliers": 0.87, "frames": 10}}))"#,
    )
    .unwrap();
    let record = json!({
        "schema": "studio.scene-engine/1",
        "python": python,
        "runner": runner.to_string_lossy(),
        "weights": {},
        "weights_sha256": {},
        "versions": {"engine": "test"}
    });
    std::fs::write(
        engine.join("engine.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let response = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/scene/analyse",
            &json!({
                "project_ref": {"project_id": project_id},
                "path": clip.to_string_lossy()
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert_eq!(value["state"], "running");
    let job_id = value["job_id"].as_str().unwrap().to_string();
    assert!(job_id.starts_with("scn_"));

    let mut done = None;
    for _ in 0..100 {
        let response = app
            .clone()
            .oneshot(post_request(
                &cookie,
                "/api/scene/map",
                &json!({"job_id": job_id}),
            ))
            .await
            .unwrap();
        let value = json_body(response).await;
        if value["state"] == "done" {
            done = Some(value);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let done = done.expect("the fake engine job finishes");
    let map = &done["map"];
    assert_eq!(map["schema"], "studio.scene-map/1");
    assert_eq!(map["clock"]["fps"], 24.0);
    assert_eq!(map["clock"]["frames"], 48);
    assert_eq!(map["clock"]["seconds"], 2.0);
    assert_eq!(map["cuts"][0]["kind"], "hard");
    assert_eq!(map["cuts"][0]["at_frame"], 12);
    assert_eq!(map["cuts"][0]["at_s"], 0.5);
    assert_eq!(map["speakers"]["count"], 2);
    assert_eq!(map["sync"]["offset_frames"], 2);
    assert_eq!(map["sync"]["offset_ms"], 83);
    assert_eq!(map["sync"]["text"], "+2 f · 83 ms");
    assert_eq!(map["motion"]["per_frame"], json!([0.1, 0.2]));
    assert_eq!(map["engine"]["state"], "ok");
    assert_eq!(map["engine"]["versions"]["torch"], "test");

    let response = app
        .clone()
        .oneshot(post_request(
            &cookie,
            "/api/scene/analyse",
            &json!({
                "project_ref": {"project_id": project_id},
                "path": clip.to_string_lossy()
            }),
        ))
        .await
        .unwrap();
    let value = json_body(response).await;
    assert_eq!(value["state"], "done");
    assert_eq!(value["job_id"], json!(null));
    assert_eq!(value["map"]["clock"]["frames"], 48);

    let response = app
        .oneshot(post_request(
            &cookie,
            "/api/scene/camera",
            &json!({
                "path": clip.to_string_lossy(),
                "project_ref": {"project_id": project_id},
                "approved_roots": [folder.to_string_lossy()]
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = json_body(response).await;
    assert_eq!(value["zoom"], 1.2);
    assert_eq!(value["tx"], 0.03);
    assert_eq!(value["ty"], -0.01);
    assert_eq!(value["rot_deg"], 0.5);
    assert_eq!(value["inliers"], 0.87);
}
