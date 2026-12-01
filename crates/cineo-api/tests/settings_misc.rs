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
