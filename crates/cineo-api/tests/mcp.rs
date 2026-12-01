use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use cineo_api::{build_app, AppState};
use cineo_store::{Config, Layout};
use serde_json::json;
use tower::ServiceExt;

fn state(home: &std::path::Path, port: u16) -> Arc<AppState> {
    let mut config = Config::load(Some(home.to_path_buf()));
    config.ensure_file().unwrap();
    config.set_server(Some("127.0.0.1"), Some(port));
    let layout = Layout::new(home);
    layout.create().unwrap();
    let mut state = AppState::new(config, layout);
    state.testing = true;
    Arc::new(state)
}

async fn bootstrap_cookie(app: &axum::Router, state: &AppState) -> String {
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
async fn mcp_lists_tools_and_dispatches_a_route_tool() {
    let home = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let state = state(home.path(), port);
    let token = state.auth.token(&state.layout).unwrap();
    let app = build_app(state.clone());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // The auth shell still serves the browser routes.
    let app = build_app(state.clone());
    let _ = bootstrap_cookie(&app, &state).await;

    let client = reqwest::Client::new();
    let url = format!("http://127.0.0.1:{port}/mcp");
    let initialize = client
        .post(&url)
        .header(header::AUTHORIZATION.as_str(), format!("Bearer {token}"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(initialize.status(), StatusCode::OK);
    let value: serde_json::Value = initialize.json().await.unwrap();
    assert_eq!(value["result"]["serverInfo"]["name"], "cineo");
    assert_eq!(
        value["result"]["capabilities"]["tools"]["listChanged"],
        false
    );

    let listed = client
        .post(&url)
        .header(header::AUTHORIZATION.as_str(), format!("Bearer {token}"))
        .json(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}))
        .send()
        .await
        .unwrap();
    let value: serde_json::Value = listed.json().await.unwrap();
    let tools = value["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 208);
    assert!(tools.iter().any(|tool| tool["name"] == "projects_list"));
    assert!(tools.iter().any(|tool| tool["name"] == "brief"));
    let export = tools.iter().find(|tool| tool["name"] == "export").unwrap();
    assert_eq!(
        export["inputSchema"]["properties"]["kind"]["enum"],
        json!(["film", "fcpxml", "fcp7", "edl", "otio"])
    );
    assert!(export["inputSchema"]["properties"]["document"].is_object());
    assert!(export["inputSchema"]["properties"]["sources"].is_object());
    assert!(export["inputSchema"]["properties"]["music"].is_object());
    assert_eq!(
        export["inputSchema"]["properties"]["subtitles"]["enum"],
        json!(["files", "burn", "off"])
    );
    let artifact = tools
        .iter()
        .find(|tool| tool["name"] == "artifact_path")
        .unwrap();
    assert_eq!(
        artifact["inputSchema"]["properties"]["project_id"]["pattern"],
        "^prj_[0-9a-f]{32}$"
    );
    let projects = tools
        .iter()
        .find(|tool| tool["name"] == "projects_list")
        .unwrap();
    assert_eq!(
        projects["_meta"]["cineo"]["opencode_name"],
        "cineo_projects_list"
    );

    let called = client
        .post(&url)
        .header(header::AUTHORIZATION.as_str(), format!("Bearer {token}"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {"name": "projects_list", "arguments": {}}
        }))
        .send()
        .await
        .unwrap();
    let value: serde_json::Value = called.json().await.unwrap();
    assert_eq!(value["result"]["isError"], false);
    let text = value["result"]["content"][0]["text"].as_str().unwrap();
    let answer: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(answer["ok"], true);
    assert_eq!(answer["http_status"], 200);
    assert!(answer["data"]["projects"].is_array());

    let help = client
        .post(&url)
        .header(header::AUTHORIZATION.as_str(), format!("Bearer {token}"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {"name": "help", "arguments": {}}
        }))
        .send()
        .await
        .unwrap();
    let value: serde_json::Value = help.json().await.unwrap();
    assert_eq!(value["result"]["isError"], false);
    let text = value["result"]["content"][0]["text"].as_str().unwrap();
    let answer: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(answer["ok"], true);
    assert_eq!(answer["tools"].as_array().unwrap().len(), 201);

    let resource = client
        .post(&url)
        .header(header::AUTHORIZATION.as_str(), format!("Bearer {token}"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "resources/read",
            "params": {"uri": "cineo://capabilities"}
        }))
        .send()
        .await
        .unwrap();
    let value: serde_json::Value = resource.json().await.unwrap();
    assert_eq!(
        value["result"]["contents"][0]["mimeType"],
        "application/json"
    );

    let artifact = client
        .post(&url)
        .header(header::AUTHORIZATION.as_str(), format!("Bearer {token}"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {"name": "artifact_path", "arguments": {}}
        }))
        .send()
        .await
        .unwrap();
    let value: serde_json::Value = artifact.json().await.unwrap();
    assert_eq!(value["result"]["isError"], true);
    let text = value["result"]["content"][0]["text"].as_str().unwrap();
    let answer: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(answer["ok"], false);
    assert_eq!(answer["error"]["code"], "artifact_path_unavailable");

    let export = client
        .post(&url)
        .header(header::AUTHORIZATION.as_str(), format!("Bearer {token}"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {"name": "export", "arguments": {}}
        }))
        .send()
        .await
        .unwrap();
    let value: serde_json::Value = export.json().await.unwrap();
    assert_eq!(value["result"]["isError"], true);
    let text = value["result"]["content"][0]["text"].as_str().unwrap();
    let answer: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(answer["ok"], false);
    assert_eq!(answer["error"]["code"], "invalid_arguments");

    server.abort();
}
