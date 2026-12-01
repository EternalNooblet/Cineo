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
