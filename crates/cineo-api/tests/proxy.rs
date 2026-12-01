use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, HeaderMap, Request, StatusCode, Uri};
use axum::routing::get;
use axum::{Json, Router};
use cineo_api::{build_app, AppState, Proxy};
use cineo_store::{Config, Layout};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

async fn echo(uri: Uri, headers: HeaderMap) -> Json<Value> {
    Json(json!({
        "path": uri.path(),
        "query": uri.query(),
        "authorization": headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()),
        "cookie": headers.get(header::COOKIE).and_then(|v| v.to_str().ok()),
    }))
}

#[tokio::test]
async fn proxy_forwards_paths_and_replaces_auth_with_the_service_token() {
    let upstream = Router::new().route("/api/echo", get(echo));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, upstream).await.unwrap();
    });

    let home = tempfile::tempdir().unwrap();
    let config = Config::load(Some(home.path().to_path_buf()));
    config.ensure_file().unwrap();
    let layout = Layout::new(home.path());
    layout.create().unwrap();
    let mut state = AppState::new(config, layout);
    state.testing = true;
    state.proxy = Some(Proxy::new(&format!("http://{address}")).unwrap());
    let state = Arc::new(state);
    let token = state.auth.token(&state.layout).unwrap();

    let app = build_app(state.clone());
    let bootstrap = state.auth.new_bootstrap();
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/auth/bootstrap?token={bootstrap}"))
                .header(header::HOST, "127.0.0.1:8765")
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
            Request::builder()
                .uri("/api/echo?x=1")
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["path"], "/api/echo");
    assert_eq!(value["query"], "x=1");
    assert_eq!(value["authorization"], format!("Bearer {token}"));
    handle.abort();
}
