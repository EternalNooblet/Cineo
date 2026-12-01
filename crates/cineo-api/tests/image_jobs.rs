use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use base64::Engine as _;
use cineo_api::{build_app, AppState};
use cineo_store::{Config, Layout};
use http_body_util::BodyExt;
use serde_json::json;
use sha2::Digest;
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

async fn body(response: axum::response::Response) -> serde_json::Value {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

fn picture(size: u32) -> Vec<u8> {
    let image = image::RgbaImage::from_fn(size, size, |x, y| {
        image::Rgba([
            (x * 255 / size.max(1)) as u8,
            (y * 255 / size.max(1)) as u8,
            128,
            255,
        ])
    });
    let mut bytes = Vec::new();
    image
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    bytes
}

fn closed_engine(home: &std::path::Path) {
    std::fs::write(
        home.join("config.json"),
        json!({
            "plugins": {"entries": {"film-suite": {"settings": {"comfy_url": "http://127.0.0.1:1"}}}}
        })
        .to_string(),
    )
    .unwrap();
}

fn setup(home: &std::path::Path) -> (std::path::PathBuf, String, cineo_media::ImageJob) {
    let projects = tempfile::tempdir().unwrap().keep();
    let folder = projects.join("Image jobs");
    std::fs::create_dir_all(&folder).unwrap();
    let created = cineo_store::project::create_project(home, &folder, "Image jobs").unwrap();
    let owner_scope = format!("film_owner:{}", created.project_id);
    let (job, _) = cineo_media::import_image(
        home,
        &owner_scope,
        "imgop_0123456789abcdef0123456789abcdef",
        &picture(32),
        "picture.png",
    )
    .unwrap();
    (folder, owner_scope, job)
}

async fn post(
    app: &axum::Router,
    cookie: &str,
    uri: &str,
    body: serde_json::Value,
) -> axum::response::Response {
    let request = Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::HOST, "127.0.0.1:8765")
        .header(header::COOKIE, cookie)
        .header("x-cineo-csrf", "1")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    app.clone().oneshot(request).await.unwrap()
}

#[tokio::test]
async fn upscale_validates_the_picture_and_answers_a_closed_engine() {
    let home = tempfile::tempdir().unwrap();
    let (folder, owner_scope, job) = setup(home.path());
    closed_engine(home.path());
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let uri = "/api/image/upscale";

    let response = post(
        &app,
        &cookie,
        uri,
        json!({
            "schema": "studio.image-upscale-request/1",
            "owner_scope": owner_scope,
            "operation_id": "imgop_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "source": {"image_producer_job_id": "imgjob_00000000000000000000000000000000"},
            "factor": 2
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let value = body(response).await;
    assert_eq!(value["error"]["code"], "picture_unknown");
    assert_eq!(value["error"]["message"], "The picture is unknown");

    let response = post(
        &app,
        &cookie,
        uri,
        json!({
            "schema": "studio.image-upscale-request/1",
            "owner_scope": owner_scope,
            "operation_id": "imgop_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "source": {"image_producer_job_id": job.image_producer_job_id},
            "factor": 3
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let value = body(response).await;
    assert_eq!(value["error"]["code"], "invalid_upscale");
    assert_eq!(value["error"]["message"], "The factor is 2 or 4");

    let response = post(
        &app,
        &cookie,
        uri,
        json!({
            "schema": "studio.image-upscale-request/1",
            "owner_scope": owner_scope,
            "operation_id": "imgop_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "source": {"image_producer_job_id": job.image_producer_job_id},
            "factor": 2,
            "profile": "ignored"
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let value = body(response).await;
    assert_eq!(value["error"]["code"], "comfyui_unreachable");
    assert_eq!(
        value["error"]["message"],
        "No ComfyUI answers at 127.0.0.1:1"
    );

    let response = post(
        &app,
        &cookie,
        uri,
        json!({
            "schema": "studio.image-upscale-request/1",
            "owner_scope": owner_scope,
            "operation_id": "imgop_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "source": {
                "image_producer_job_id": job.image_producer_job_id,
                "sha256": "0".repeat(64)
            },
            "factor": 2
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let value = body(response).await;
    assert_eq!(value["error"]["code"], "source_changed");

    let response = post(
        &app,
        &cookie,
        uri,
        json!({
            "owner_scope": owner_scope,
            "operation_id": "imgop_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "source": {"image_producer_job_id": job.image_producer_job_id},
            "factor": 2
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let value = body(response).await;
    assert_eq!(value["error"]["code"], "invalid_upscale");
    assert_eq!(value["error"]["message"], "The upscale request is invalid");

    let response = post(
        &app,
        &cookie,
        uri,
        json!({
            "schema": "studio.image-upscale-request/1",
            "owner_scope": owner_scope,
            "operation_id": "imgop_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "source": {"image_producer_job_id": job.image_producer_job_id},
            "long_edge": 64
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let value = body(response).await;
    assert_eq!(
        value["error"]["message"],
        "The long edge is an even number from 512 to 8192"
    );

    let queued = cineo_generation::submit_image_job(
        home.path(),
        &cineo_generation::ImageSubmit {
            owner_scope: owner_scope.clone(),
            operation_id: "imgop_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string(),
            prompt: "queued".to_string(),
            seed: 1,
            width: 32,
            height: 32,
            provider_prompt_id: "prompt-queued".to_string(),
        },
    )
    .unwrap();
    let response = post(
        &app,
        &cookie,
        uri,
        json!({
            "schema": "studio.image-upscale-request/1",
            "owner_scope": owner_scope,
            "operation_id": "imgop_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "source": {"image_producer_job_id": queued["image_producer_job_id"]},
            "factor": 2
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let value = body(response).await;
    assert_eq!(value["error"]["code"], "picture_not_ready");

    let other_folder = folder.parent().unwrap().join("Other");
    std::fs::create_dir_all(&other_folder).unwrap();
    let other = cineo_store::project::create_project(home.path(), &other_folder, "Other").unwrap();
    let response = post(
        &app,
        &cookie,
        uri,
        json!({
            "schema": "studio.image-upscale-request/1",
            "owner_scope": format!("film_owner:{}", other.project_id),
            "operation_id": "imgop_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "source": {"image_producer_job_id": job.image_producer_job_id},
            "factor": 2
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let value = body(response).await;
    assert_eq!(value["error"]["code"], "picture_unknown");
}

#[tokio::test]
async fn compose_validates_the_png_hash_and_source_before_the_engine() {
    let home = tempfile::tempdir().unwrap();
    let (_folder, owner_scope, job) = setup(home.path());
    closed_engine(home.path());
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let uri = "/api/image/compose";
    let png = picture(32);
    let encoded = base64::engine::general_purpose::STANDARD.encode(&png);
    let sha = hex::encode(sha2::Sha256::digest(&png));

    let response = post(
        &app,
        &cookie,
        uri,
        json!({
            "schema": "studio.image-compose-request/1",
            "owner_scope": owner_scope,
            "operation_id": "imgop_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "source": {"image_producer_job_id": "imgjob_00000000000000000000000000000000"},
            "kind": "accept",
            "png_b64": encoded
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let value = body(response).await;
    assert_eq!(value["error"]["code"], "picture_unknown");

    let response = post(
        &app,
        &cookie,
        uri,
        json!({
            "schema": "studio.image-compose-request/1",
            "owner_scope": owner_scope,
            "operation_id": "imgop_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "source": {"image_producer_job_id": job.image_producer_job_id},
            "kind": "accept",
            "png_b64": "!!!!!!!!"
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let value = body(response).await;
    assert_eq!(value["error"]["code"], "invalid_picture");
    assert_eq!(value["error"]["message"], "The picture is not valid base64");

    let response = post(
        &app,
        &cookie,
        uri,
        json!({
            "schema": "studio.image-compose-request/1",
            "owner_scope": owner_scope,
            "operation_id": "imgop_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "source": {"image_producer_job_id": job.image_producer_job_id},
            "kind": "accept",
            "png_b64": encoded,
            "sha256": "0".repeat(64)
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let value = body(response).await;
    assert_eq!(value["error"]["code"], "picture_hash_mismatch");
    assert_eq!(
        value["error"]["message"],
        "The picture does not match its fingerprint"
    );

    let not_png = base64::engine::general_purpose::STANDARD.encode(b"not a png at all");
    let response = post(
        &app,
        &cookie,
        uri,
        json!({
            "schema": "studio.image-compose-request/1",
            "owner_scope": owner_scope,
            "operation_id": "imgop_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "source": {"image_producer_job_id": job.image_producer_job_id},
            "kind": "accept",
            "png_b64": not_png
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let value = body(response).await;
    assert_eq!(value["error"]["message"], "The picture is not a PNG");

    let response = post(
        &app,
        &cookie,
        uri,
        json!({
            "schema": "studio.image-compose-request/1",
            "owner_scope": owner_scope,
            "operation_id": "imgop_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "source": {"image_producer_job_id": job.image_producer_job_id},
            "kind": "accept",
            "png_b64": encoded,
            "sha256": sha
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let value = body(response).await;
    assert_eq!(value["error"]["code"], "comfyui_unreachable");
    assert_eq!(
        value["error"]["message"],
        "No ComfyUI answers at 127.0.0.1:1"
    );

    let response = post(
        &app,
        &cookie,
        uri,
        json!({
            "schema": "studio.image-compose-request/1",
            "owner_scope": owner_scope,
            "operation_id": "imgop_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "source": {"image_producer_job_id": job.image_producer_job_id},
            "kind": "expand",
            "png_b64": encoded,
            "recipe": {"note": "x".repeat(5000)}
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let value = body(response).await;
    assert_eq!(value["error"]["code"], "invalid_compose");
    assert_eq!(
        value["error"]["message"],
        "The composed picture request is invalid"
    );
}

#[tokio::test]
async fn geometry_job_answers_unknown_not_ready_and_engine_down() {
    let home = tempfile::tempdir().unwrap();
    let (_folder, owner_scope, job) = setup(home.path());
    closed_engine(home.path());
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let uri = "/api/image/geometry-job";

    let response = post(
        &app,
        &cookie,
        uri,
        json!({
            "schema": "studio.image-geometry-job/1",
            "owner_scope": owner_scope,
            "picture": {"image_producer_job_id": "imgjob_00000000000000000000000000000000"}
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let value = body(response).await;
    assert_eq!(value["error"]["code"], "job_unknown");

    let response = post(
        &app,
        &cookie,
        uri,
        json!({
            "schema": "studio.image-geometry-job/1",
            "owner_scope": owner_scope,
            "picture": {"image_producer_job_id": job.image_producer_job_id},
            "wait_ms": 5000,
            "profile": "ignored"
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let value = body(response).await;
    assert_eq!(value["schema"], "studio.image-geometry-job/1");
    assert_eq!(value["owner_scope"], owner_scope);
    assert_eq!(value["image_producer_job_id"], job.image_producer_job_id);
    assert_eq!(value["picture"]["sha256"], job.picture_sha256);
    assert_eq!(value["picture"]["width"], 32);
    assert_eq!(value["picture"]["height"], 32);
    assert_eq!(value["state"], "failed");
    assert_eq!(value["prompt_id"], serde_json::Value::Null);
    assert_eq!(value["error"]["code"], "comfyui_unreachable");
    assert_eq!(value["error"]["message"], "ComfyUI is not running.");

    let queued = cineo_generation::submit_image_job(
        home.path(),
        &cineo_generation::ImageSubmit {
            owner_scope: owner_scope.clone(),
            operation_id: "imgop_cccccccccccccccccccccccccccccccc".to_string(),
            prompt: "queued".to_string(),
            seed: 1,
            width: 32,
            height: 32,
            provider_prompt_id: "prompt-queued".to_string(),
        },
    )
    .unwrap();
    let response = post(
        &app,
        &cookie,
        uri,
        json!({
            "schema": "studio.image-geometry-job/1",
            "owner_scope": owner_scope,
            "picture": {"image_producer_job_id": queued["image_producer_job_id"]}
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let value = body(response).await;
    assert_eq!(value["error"]["code"], "picture_not_ready");
    assert_eq!(value["error"]["message"], "The picture is not ready yet");

    let response = post(
        &app,
        &cookie,
        uri,
        json!({
            "schema": "studio.image-geometry-job/1",
            "owner_scope": owner_scope,
            "picture": {"image_producer_job_id": job.image_producer_job_id},
            "wait_ms": 20_001
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let value = body(response).await;
    assert_eq!(value["error"]["code"], "invalid_geometry_request");
}
