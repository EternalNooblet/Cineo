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

fn with_extra(mut base: serde_json::Value, extra: serde_json::Value) -> serde_json::Value {
    if let (Some(base), Some(extra)) = (base.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            base.insert(key.clone(), value.clone());
        }
    }
    base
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

    let response = post(
        &app,
        &cookie,
        uri,
        json!({
            "owner_scope": owner_scope,
            "picture": {"image_producer_job_id": job.image_producer_job_id}
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let value = body(response).await;
    assert_eq!(value["error"]["code"], "invalid_geometry_request");
}

#[tokio::test]
async fn upscale_and_export_resolve_a_kept_revision() {
    let home = tempfile::tempdir().unwrap();
    let (_folder, owner_scope, job) = setup(home.path());
    closed_engine(home.path());
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let response = post(
        &app,
        &cookie,
        "/api/projects/image-producer/keep",
        json!({
            "schema": "studio.image-producer-operation/1",
            "kind": "image_producer_keep",
            "owner_scope": owner_scope,
            "image_producer_job_id": job.image_producer_job_id,
            "name": "Harbour"
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let kept = body(response).await;
    let revision_id = kept["revision_id"].as_str().unwrap().to_string();

    let response = post(
        &app,
        &cookie,
        "/api/image/upscale",
        json!({
            "schema": "studio.image-upscale-request/1",
            "owner_scope": owner_scope,
            "operation_id": "imgop_dddddddddddddddddddddddddddddddd",
            "source": {"revision_id": revision_id},
            "factor": 2
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let value = body(response).await;
    assert_eq!(value["error"]["code"], "comfyui_unreachable");

    let response = post(
        &app,
        &cookie,
        "/api/image/export",
        json!({
            "schema": "studio.image-export-request/1",
            "owner_scope": owner_scope,
            "source": {"revision_id": revision_id},
            "name": "kept"
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let value = body(response).await;
    assert_eq!(
        value["source"]["image_producer_job_id"],
        job.image_producer_job_id
    );
    assert_eq!(value["recipe"]["revision_id"], revision_id);
}

#[tokio::test]
async fn export_writes_png_with_recipe_and_never_replaces_a_file() {
    let home = tempfile::tempdir().unwrap();
    let (folder, owner_scope, job) = setup(home.path());
    closed_engine(home.path());
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let uri = "/api/image/export";
    let export = |body: serde_json::Value| {
        post(
            &app,
            &cookie,
            uri,
            with_extra(
                json!({
                    "schema": "studio.image-export-request/1",
                    "owner_scope": owner_scope,
                    "source": {"image_producer_job_id": job.image_producer_job_id},
                    "format": "png",
                    "name": "first cut"
                }),
                body,
            ),
        )
    };

    let response = export(json!({})).await;
    assert_eq!(response.status(), StatusCode::OK);
    let value = body(response).await;
    assert_eq!(value["schema"], "studio.image-export-result/1");
    assert_eq!(value["file"], "exports/images/first cut-32x32.png");
    assert_eq!(value["format"], "png");
    assert_eq!(value["bit_depth"], 8);
    assert_eq!(value["width"], 32);
    assert_eq!(value["height"], 32);
    assert_eq!(value["icc"], "sRGB built-in");
    assert_eq!(value["alpha"], true);
    assert_eq!(value["metadata"], true);
    assert_eq!(value["shown"], false);
    assert_eq!(
        value["source"]["image_producer_job_id"],
        job.image_producer_job_id
    );
    assert_eq!(value["source"]["sha256"], job.picture_sha256);
    assert_eq!(value["recipe"]["schema"], "studio.image-recipe/1");
    assert_eq!(value["recipe"]["operation"], "import");
    assert_eq!(value["recipe"]["picture_sha256"], job.picture_sha256);
    assert_eq!(value["recipe"]["parent_sha256"], job.source_sha256);
    assert_eq!(value["recipe"]["export"]["format"], "png");
    let file = folder.join(value["file"].as_str().unwrap());
    let data = std::fs::read(&file).unwrap();
    assert_eq!(value["bytes"], data.len());
    assert_eq!(value["sha256"], hex::encode(sha2::Sha256::digest(&data)));
    assert_eq!(&data[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(data[16..20], 32u32.to_be_bytes());
    assert_eq!(data[20..24], 32u32.to_be_bytes());
    assert!(data
        .windows("studio.image-recipe".len())
        .any(|window| window == b"studio.image-recipe"));
    let decoded = image::load_from_memory_with_format(&data, image::ImageFormat::Png).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (32, 32));

    let response = export(json!({})).await;
    assert_eq!(response.status(), StatusCode::OK);
    let value = body(response).await;
    assert_eq!(value["file"], "exports/images/first cut-32x32-2.png");

    let response = export(json!({"metadata": false})).await;
    assert_eq!(response.status(), StatusCode::OK);
    let value = body(response).await;
    assert_eq!(value["metadata"], false);
    assert_eq!(value["recipe"], serde_json::Value::Null);
    let file = folder.join(value["file"].as_str().unwrap());
    let data = std::fs::read(&file).unwrap();
    assert!(!data
        .windows("studio.image-recipe".len())
        .any(|window| window == b"studio.image-recipe"));

    let response = export(json!({
        "size": {"mode": "long_edge", "value": 64},
        "bit_depth": 16
    }))
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let value = body(response).await;
    assert_eq!(value["width"], 64);
    assert_eq!(value["height"], 64);
    assert_eq!(value["bit_depth"], 16);
    let file = folder.join(value["file"].as_str().unwrap());
    let data = std::fs::read(&file).unwrap();
    assert_eq!(data[24], 16);
    let decoded = image::load_from_memory_with_format(&data, image::ImageFormat::Png).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (64, 64));
}

#[tokio::test]
async fn export_covers_tiff_jpeg_webp_and_refuses_lossy_webp() {
    let home = tempfile::tempdir().unwrap();
    let (folder, owner_scope, job) = setup(home.path());
    closed_engine(home.path());
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let uri = "/api/image/export";
    let export = |format: &str, extra: serde_json::Value| {
        post(
            &app,
            &cookie,
            uri,
            with_extra(
                json!({
                    "schema": "studio.image-export-request/1",
                    "owner_scope": owner_scope,
                    "source": {"image_producer_job_id": job.image_producer_job_id},
                    "format": format,
                    "name": format
                }),
                extra,
            ),
        )
    };

    let response = export("tiff", json!({})).await;
    assert_eq!(response.status(), StatusCode::OK);
    let value = body(response).await;
    assert_eq!(value["format"], "tiff");
    assert_eq!(value["bit_depth"], 16);
    let data = std::fs::read(folder.join(value["file"].as_str().unwrap())).unwrap();
    assert_eq!(&data[..4], b"II*\x00");
    let decoded = image::load_from_memory_with_format(&data, image::ImageFormat::Tiff).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (32, 32));

    let response = export("jpeg", json!({"quality": 90})).await;
    assert_eq!(response.status(), StatusCode::OK);
    let value = body(response).await;
    assert_eq!(value["format"], "jpeg");
    assert_eq!(value["alpha"], false);
    assert_eq!(
        value["warnings"][0],
        "alpha_flattened: JPEG has no transparency; flattened on white"
    );
    let data = std::fs::read(folder.join(value["file"].as_str().unwrap())).unwrap();
    assert_eq!(&data[..3], &[0xFF, 0xD8, 0xFF]);
    let decoded = image::load_from_memory_with_format(&data, image::ImageFormat::Jpeg).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (32, 32));

    let response = export("webp", json!({"lossless": true})).await;
    assert_eq!(response.status(), StatusCode::OK);
    let value = body(response).await;
    assert_eq!(value["format"], "webp");
    let data = std::fs::read(folder.join(value["file"].as_str().unwrap())).unwrap();
    assert_eq!(&data[..4], b"RIFF");
    assert_eq!(&data[8..12], b"WEBP");
    let decoded = image::load_from_memory_with_format(&data, image::ImageFormat::WebP).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (32, 32));

    let response = export("webp", json!({})).await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let value = body(response).await;
    assert_eq!(value["error"]["code"], "export_unavailable");

    let response = export("png", json!({"quality": 90})).await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let value = body(response).await;
    assert_eq!(value["error"]["code"], "invalid_export");
    assert_eq!(value["error"]["message"], "PNG has no quality setting");

    let response = export("png", json!({"color_profile": "display_p3"})).await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let value = body(response).await;
    assert_eq!(value["error"]["code"], "profile_unavailable");
}

#[tokio::test]
async fn exported_pictures_carry_a_readable_recipe() {
    let home = tempfile::tempdir().unwrap();
    let (folder, owner_scope, job) = setup(home.path());
    closed_engine(home.path());
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    for format in ["png", "tiff", "jpeg", "webp"] {
        let mut body_value = json!({
            "schema": "studio.image-export-request/1",
            "owner_scope": owner_scope,
            "source": {"image_producer_job_id": job.image_producer_job_id},
            "format": format,
            "name": format
        });
        if format == "webp" {
            body_value["lossless"] = json!(true);
        }
        let response = post(&app, &cookie, "/api/image/export", body_value).await;
        assert_eq!(response.status(), StatusCode::OK);
        let value = body(response).await;
        let data = std::fs::read(folder.join(value["file"].as_str().unwrap())).unwrap();
        let encoded = base64::engine::general_purpose::STANDARD.encode(&data);
        let response = post(
            &app,
            &cookie,
            "/api/image/recipe/read",
            json!({"schema": "studio.image-recipe-read/1", "data_b64": encoded}),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let read = body(response).await;
        assert_eq!(read["found"], true, "{format}: {read}");
        assert_eq!(read["recipe"]["schema"], "studio.image-recipe/1");
        assert_eq!(read["recipe"]["operation"], "import");
        assert_eq!(read["recipe"]["picture_sha256"], job.picture_sha256);
    }
}

#[tokio::test]
async fn export_refuses_scratch_and_pictures_with_saved_develop() {
    let home = tempfile::tempdir().unwrap();
    let (folder, owner_scope, job) = setup(home.path());
    closed_engine(home.path());
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let uri = "/api/image/export";

    let response = post(
        &app,
        &cookie,
        uri,
        json!({
            "schema": "studio.image-export-request/1",
            "owner_scope": "film_owner:scratch",
            "source": {"image_producer_job_id": job.image_producer_job_id}
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let value = body(response).await;
    assert_eq!(value["error"]["code"], "export_needs_project");

    cineo_media::edits::write(
        home.path(),
        &owner_scope,
        Some(&folder),
        &job.picture_sha256,
        0,
        &json!({"exposure": 0.5}),
        &serde_json::Value::Null,
    )
    .unwrap();

    let response = post(
        &app,
        &cookie,
        uri,
        json!({
            "schema": "studio.image-export-request/1",
            "owner_scope": owner_scope,
            "source": {"image_producer_job_id": job.image_producer_job_id},
            "name": "edited"
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let value = body(response).await;
    assert_eq!(value["error"]["code"], "export_has_edits");

    let response = post(
        &app,
        &cookie,
        uri,
        json!({
            "schema": "studio.image-export-request/1",
            "owner_scope": owner_scope,
            "source": {"image_producer_job_id": job.image_producer_job_id},
            "name": "original",
            "original": true
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let value = body(response).await;
    assert_eq!(value["shown"], false);
    assert!(value["file"]
        .as_str()
        .unwrap()
        .starts_with("exports/images/original-"));
}

#[tokio::test]
async fn export_uses_the_shown_pixels_and_checks_their_fingerprint() {
    let home = tempfile::tempdir().unwrap();
    let (folder, owner_scope, job) = setup(home.path());
    closed_engine(home.path());
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let uri = "/api/image/export";
    let shown = picture(40);
    let encoded = base64::engine::general_purpose::STANDARD.encode(&shown);
    let sha = hex::encode(sha2::Sha256::digest(&shown));

    let response = post(
        &app,
        &cookie,
        uri,
        json!({
            "schema": "studio.image-export-request/1",
            "owner_scope": owner_scope,
            "source": {"image_producer_job_id": job.image_producer_job_id},
            "name": "shown",
            "pixels": {"png_b64": encoded, "sha256": sha, "recipe": {"op": "crop"}}
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let value = body(response).await;
    assert_eq!(value["shown"], true);
    assert_eq!(value["width"], 40);
    assert_eq!(value["height"], 40);
    assert_eq!(value["recipe"]["edit"]["sha256"], sha);
    assert_eq!(value["recipe"]["edit"]["op"], "crop");
    let data = std::fs::read(folder.join(value["file"].as_str().unwrap())).unwrap();
    assert_eq!(data[16..20], 40u32.to_be_bytes());

    let response = post(
        &app,
        &cookie,
        uri,
        json!({
            "schema": "studio.image-export-request/1",
            "owner_scope": owner_scope,
            "source": {"image_producer_job_id": job.image_producer_job_id},
            "pixels": {"png_b64": encoded, "sha256": "0".repeat(64)}
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let value = body(response).await;
    assert_eq!(value["error"]["code"], "invalid_pixels");
    assert_eq!(
        value["error"]["message"],
        "pixels do not match their sha256"
    );
}
