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

fn fake_comfy() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming().take(16) {
            let Ok(mut stream) = stream else {
                continue;
            };
            let mut buffer = [0_u8; 4096];
            let _ = stream.read(&mut buffer);
            let body = json!({
                "LoraLoader": {"input": {"required": {"lora_name": [["style.safetensors"]]}}},
                "LoraLoaderModelOnly": {"input": {"required": {"lora_name": [["style.safetensors"]]}}}
            })
            .to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    origin
}

#[tokio::test]
async fn lora_thumbs_and_info_read_local_metadata() {
    let home = tempfile::tempdir().unwrap();
    let comfy = home.path().join("comfy");
    let models = comfy.join("models");
    let loras = models.join("loras");
    std::fs::create_dir_all(&loras).unwrap();
    let lora = loras.join("style.safetensors");
    let meta = r#"{"__metadata__":{"modelspec.trigger_phrase":"mara","modelspec.architecture":"krea2/lora"}}"#;
    let mut bytes = (meta.len() as u64).to_le_bytes().to_vec();
    bytes.extend_from_slice(meta.as_bytes());
    std::fs::write(&lora, bytes).unwrap();
    let preview = loras.join("style.preview.png");
    let status = std::process::Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=red:size=64x64",
            "-frames:v",
            "1",
            "-y",
            preview.to_str().unwrap(),
        ])
        .status();
    if !status.map(|status| status.success()).unwrap_or(false) {
        return;
    }
    let origin = fake_comfy();
    std::fs::write(
        home.path().join("config.json"),
        json!({
            "plugins": {"entries": {"film-suite": {"settings": {
                "comfy_url": origin,
                "comfy_root": comfy.to_string_lossy()
            }}}}
        })
        .to_string(),
    )
    .unwrap();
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

    let response = app
        .clone()
        .oneshot(post(
            "/api/projects/image-producer/loras",
            json!({
                "schema": "studio.image-producer-operation/1",
                "kind": "image_producer_loras"
            }),
        ))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["state"], "ready");
    assert!(value["loras"]
        .as_array()
        .unwrap()
        .iter()
        .any(|lora| lora["name"] == "style.safetensors" && lora["installed"] == true));

    let response = app
        .clone()
        .oneshot(post(
            "/api/projects/image-producer/lora-thumbs",
            json!({
                "schema": "studio.image-producer-operation/1",
                "kind": "image_producer_lora_thumbs",
                "names": ["style.safetensors"]
            }),
        ))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    println!("THUMBS {value}");
    let thumb = value["thumbs"]["style.safetensors"].as_str().unwrap();
    assert!(thumb.starts_with("data:image/jpeg;base64,"));

    let response = app
        .clone()
        .oneshot(post(
            "/api/projects/image-producer/lora-info",
            json!({
                "schema": "studio.image-producer-operation/1",
                "kind": "image_producer_lora_info",
                "name": "style.safetensors"
            }),
        ))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["schema"], "studio.image-lora-info/1");
    assert_eq!(value["name"], "style.safetensors");
    assert_eq!(value["base_model"], "Krea 2");
    assert_eq!(value["triggers"][0], "mara");
    assert_eq!(value["sources"][0], "safetensors");
    assert!(value["thumb"]
        .as_str()
        .unwrap()
        .starts_with("data:image/jpeg"));

    let response = app
        .oneshot(post(
            "/api/projects/image-producer/lora-info",
            json!({
                "schema": "studio.image-producer-operation/1",
                "kind": "image_producer_lora_info",
                "name": "missing.safetensors"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["error"]["code"], "lora_unknown");
}
