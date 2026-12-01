use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use base64::Engine as _;
use cineo_api::{build_app, AppState};
use cineo_store::{Config, Layout};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

fn state(home: &std::path::Path, comfy: &str) -> Arc<AppState> {
    let config = Config::load(Some(home.to_path_buf()));
    config.ensure_file().unwrap();
    let path = home.join("config.json");
    let mut raw: Value = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| json!({}));
    raw["plugins"]["entries"]["film-suite"]["settings"]["comfy_url"] =
        Value::String(comfy.to_string());
    std::fs::write(&path, serde_json::to_string_pretty(&raw).unwrap()).unwrap();
    let config = Config::load(Some(home.to_path_buf()));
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

fn closed_origin() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    format!("http://127.0.0.1:{port}")
}

fn label(origin: &str) -> String {
    origin.trim_start_matches("http://").to_string()
}

fn png(width: u32, height: u32, color: [u8; 3]) -> Vec<u8> {
    let image = image::RgbImage::from_pixel(width, height, image::Rgb(color));
    let mut out = std::io::Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

fn mask_png(width: u32, height: u32) -> Vec<u8> {
    let mut image = image::GrayImage::from_pixel(width, height, image::Luma([0]));
    for y in 8..24 {
        for x in 8..24 {
            image.put_pixel(x, y, image::Luma([255]));
        }
    }
    let mut out = std::io::Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

fn digest(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn edit_id(scope: &str, operation: &str) -> String {
    format!(
        "imgedit_{}",
        &digest(format!("{scope}|{operation}").as_bytes())[..32]
    )
}

async fn post(app: &axum::Router, cookie: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

async fn get(app: &axum::Router, cookie: &str, path: &str) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(path)
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

async fn import_picture(
    app: &axum::Router,
    cookie: &str,
    scope: &str,
    operation: &str,
    data: &[u8],
) -> String {
    let (status, value) = post(
        app,
        cookie,
        "/api/projects/image-producer/import",
        json!({
            "schema": "studio.image-import-request/1",
            "owner_scope": scope,
            "operation_id": operation,
            "data_b64": base64::engine::general_purpose::STANDARD.encode(data),
            "file_name": "picture.png"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["state"], "published");
    value["image_producer_job_id"].as_str().unwrap().to_string()
}

fn edit_body(
    scope: &str,
    operation: &str,
    source_job: &str,
    mask_b64: Option<String>,
    operation_id: &str,
) -> Value {
    let mut body = json!({
        "schema": "studio.image-edit-request/1",
        "owner_scope": scope,
        "operation_id": operation_id,
        "source": {"image_producer_job_id": source_job},
        "operation": operation,
        "prompt": "a red boat",
        "variants": 1,
        "seed": 0
    });
    if operation == "outpaint" {
        body["options"] = json!({"canvas": {"left": 8, "top": 0, "right": 0, "bottom": 0}});
    }
    if let Some(mask) = mask_b64 {
        body["mask"] = json!({"png_b64": mask});
    }
    body
}

fn seed_record(
    home: &std::path::Path,
    scope: &str,
    operation_id: &str,
    source_job: &str,
    variant_job: &str,
    mask: &[u8],
    with_mask: bool,
) -> (String, String) {
    let source = cineo_media::job(home, source_job).unwrap();
    let source_sha = source
        .pointer("/artifact/artifact_sha256")
        .and_then(Value::as_str)
        .unwrap()
        .to_string();
    let mask_sha = digest(mask);
    let root = home.join("plugin-data/film-suite/image-edits");
    std::fs::create_dir_all(root.join("masks")).unwrap();
    if with_mask {
        std::fs::write(root.join("masks").join(format!("{mask_sha}.png")), mask).unwrap();
    }
    let id = edit_id(scope, operation_id);
    let record = json!({
        "schema": "studio.image-edit-record/1",
        "edit_id": id,
        "owner_scope": scope,
        "operation_id": operation_id,
        "fingerprint": "0".repeat(64),
        "created_ms": 1,
        "intent": {
            "operation": "fill",
            "prompt": "a red boat",
            "negative": "",
            "variants": 1,
            "seed": 0,
            "target_id": "qwen-image-2.1-edit-pe-v3",
            "family": "qwen-image-2.1",
            "variant": "edit-pe-v3",
            "references": [],
            "prompt_enhancer": false,
            "color_match": false,
            "instruction_mode": "template",
            "context_factor": 1.2,
            "target": "",
            "warnings": []
        },
        "target_id": "qwen-image-2.1-edit-pe-v3",
        "family": "qwen-image-2.1",
        "variant": "edit-pe-v3",
        "source": {
            "image_producer_job_id": source_job,
            "sha256": source_sha,
            "width": 64,
            "height": 48
        },
        "mask": {"sha256": mask_sha, "bbox": [8, 8, 24, 24], "coverage_pct": 4.167},
        "crop": {
            "box": [0, 0, 64, 48],
            "work_size": [64, 48],
            "sha256": "1".repeat(64),
            "upload": "filmsuite-edit-11111111111111111111111111111111.png [temp]",
            "neutral": "fill"
        },
        "variants": [{
            "variant_index": 0,
            "seed": 0,
            "image_producer_job_id": variant_job,
            "instruction": "Fill the grey area with a red boat. Keep everything else in the picture exactly the same."
        }]
    });
    std::fs::write(
        root.join(format!("{id}.json")),
        serde_json::to_string_pretty(&record).unwrap(),
    )
    .unwrap();
    (id, mask_sha)
}

#[tokio::test]
async fn edit_submit_validates_then_answers_engine_down() {
    let home = tempfile::tempdir().unwrap();
    let origin = closed_origin();
    let state = state(home.path(), &origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let scope = "film_owner:scratch";
    let source = png(64, 48, [20, 40, 60]);
    let source_job = import_picture(
        &app,
        &cookie,
        scope,
        "imgop_00000000000000000000000000000001",
        &source,
    )
    .await;
    let mask = mask_png(64, 48);
    let mask_b64 = base64::engine::general_purpose::STANDARD.encode(&mask);

    let (status, value) = post(
        &app,
        &cookie,
        "/api/image/edit",
        edit_body(
            scope,
            "fill",
            "imgjob_00000000000000000000000000000000",
            Some(mask_b64.clone()),
            "imgop_00000000000000000000000000000010",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value["error"]["code"], "picture_unknown");
    assert_eq!(value["error"]["message"], "The picture is unknown");

    let (status, value) = post(
        &app,
        &cookie,
        "/api/image/edit",
        edit_body(
            scope,
            "fill",
            &source_job,
            Some(mask_b64.clone()),
            "imgop_00000000000000000000000000000011",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{value}");
    assert_eq!(value["error"]["code"], "comfyui_unreachable");
    assert_eq!(
        value["error"]["message"],
        format!("No ComfyUI answers at {}", label(&origin))
    );

    let (status, value) = post(
        &app,
        &cookie,
        "/api/image/edit",
        edit_body(
            scope,
            "fill",
            &source_job,
            None,
            "imgop_00000000000000000000000000000012",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "invalid_edit_request");
    assert_eq!(
        value["error"]["message"],
        "Outpaint takes no selection; every other edit needs one"
    );

    let (status, value) = post(
        &app,
        &cookie,
        "/api/image/edit",
        edit_body(
            scope,
            "outpaint",
            &source_job,
            Some(mask_b64.clone()),
            "imgop_00000000000000000000000000000013",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        value["error"]["message"],
        "Outpaint takes no selection; every other edit needs one"
    );

    let mut box_body = edit_body(
        scope,
        "box",
        &source_job,
        None,
        "imgop_0000000000000000000000000000001b",
    );
    box_body["boxes"] =
        json!([{"id": "a", "intent": "add", "desc": "a boat", "bbox": [8, 8, 16, 16]}]);
    let (status, value) = post(&app, &cookie, "/api/image/edit", box_body.clone()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{value}");
    assert_eq!(value["error"]["code"], "edit_not_available");
    assert!(value["error"]["message"]
        .as_str()
        .unwrap()
        .starts_with("Box is not available for Qwen-Image 2.1 Edit"));

    box_body["model"] = json!({"family": "flux3-klein", "variant": "edit-distilled"});
    let (status, value) = post(&app, &cookie, "/api/image/edit", box_body.clone()).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{value}");
    assert_eq!(value["error"]["code"], "comfyui_unreachable");

    box_body["boxes"] = json!([{"id": "a", "intent": "add", "desc": "a boat", "bbox": [1]}]);
    let (status, value) = post(&app, &cookie, "/api/image/edit", box_body).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "invalid_box");

    let mut bad_operation = edit_body(
        scope,
        "fill",
        &source_job,
        Some(mask_b64.clone()),
        "imgop_00000000000000000000000000000014",
    );
    bad_operation["operation"] = Value::String("dance".to_string());
    let (status, value) = post(&app, &cookie, "/api/image/edit", bad_operation).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "invalid_edit_request");
    assert_eq!(value["error"]["message"], "The edit operation is unknown");

    let mut bad_mask = edit_body(
        scope,
        "fill",
        &source_job,
        Some("not base64!".to_string()),
        "imgop_00000000000000000000000000000015",
    );
    let (status, value) = post(&app, &cookie, "/api/image/edit", bad_mask.clone()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "invalid_mask");

    bad_mask["mask"] = json!({
        "png_b64": mask_b64,
        "sha256": "0".repeat(64)
    });
    let (status, value) = post(&app, &cookie, "/api/image/edit", bad_mask.clone()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "mask_hash_mismatch");

    let mut wrong_size = edit_body(
        scope,
        "fill",
        &source_job,
        Some(base64::engine::general_purpose::STANDARD.encode(mask_png(32, 32))),
        "imgop_00000000000000000000000000000016",
    );
    let (status, value) = post(&app, &cookie, "/api/image/edit", wrong_size.clone()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "mask_size_mismatch");

    wrong_size["mask"] = json!({"png_b64": mask_b64});
    wrong_size["source"]["sha256"] = Value::String("0".repeat(64));
    let (status, value) = post(&app, &cookie, "/api/image/edit", wrong_size.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(value["error"]["code"], "source_changed");

    let mut no_schema = edit_body(
        scope,
        "fill",
        &source_job,
        Some(mask_b64.clone()),
        "imgop_00000000000000000000000000000017",
    );
    no_schema.as_object_mut().unwrap().remove("schema");
    let (status, value) = post(&app, &cookie, "/api/image/edit", no_schema).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "invalid_project");

    let mut bad_scope = edit_body(
        scope,
        "fill",
        &source_job,
        Some(mask_b64.clone()),
        "imgop_00000000000000000000000000000018",
    );
    bad_scope["owner_scope"] = Value::String("film_owner:mars".to_string());
    let (status, value) = post(&app, &cookie, "/api/image/edit", bad_scope).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "invalid_project");

    let mut bad_base = edit_body(
        scope,
        "fill",
        &source_job,
        Some(mask_b64.clone()),
        "imgop_00000000000000000000000000000019",
    );
    bad_base["base"] = json!({"png_b64": "not base64!"});
    let (status, value) = post(&app, &cookie, "/api/image/edit", bad_base).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "invalid_base");

    let (status, value) = post(
        &app,
        &cookie,
        "/api/image/edit",
        edit_body(
            scope,
            "outpaint",
            &source_job,
            None,
            "imgop_0000000000000000000000000000001a",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{value}");
    assert_eq!(value["error"]["code"], "comfyui_unreachable");

    let mut nulls = edit_body(
        scope,
        "fill",
        &source_job,
        Some(mask_b64.clone()),
        "imgop_0000000000000000000000000000001c",
    );
    nulls["model"] = Value::Null;
    nulls["references"] = Value::Null;
    nulls["options"] = Value::Null;
    nulls["source"]["sha256"] = Value::Null;
    nulls["mask"]["sha256"] = Value::Null;
    let (status, value) = post(&app, &cookie, "/api/image/edit", nulls).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{value}");
    assert_eq!(value["error"]["code"], "comfyui_unreachable");

    let mut null_mask = edit_body(
        scope,
        "fill",
        &source_job,
        Some(mask_b64.clone()),
        "imgop_0000000000000000000000000000001d",
    );
    null_mask["mask"] = Value::Null;
    let (status, value) = post(&app, &cookie, "/api/image/edit", null_mask).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        value["error"]["message"],
        "Outpaint takes no selection; every other edit needs one"
    );

    let empty = image::GrayImage::from_pixel(64, 48, image::Luma([0]));
    let mut empty_png = std::io::Cursor::new(Vec::new());
    empty
        .write_to(&mut empty_png, image::ImageFormat::Png)
        .unwrap();
    let (status, value) = post(
        &app,
        &cookie,
        "/api/image/edit",
        edit_body(
            scope,
            "fill",
            &source_job,
            Some(base64::engine::general_purpose::STANDARD.encode(empty_png.into_inner())),
            "imgop_0000000000000000000000000000001e",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "empty_mask");
}

#[tokio::test]
async fn edit_capabilities_report_the_family_operations_and_engine_down() {
    let home = tempfile::tempdir().unwrap();
    let origin = closed_origin();
    let state = state(home.path(), &origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let (status, value) = get(&app, &cookie, "/api/image/edit/capabilities").await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["schema"], "studio.image-edit-capabilities/1");
    assert_eq!(value["request_schema"], "studio.image-edit-request/1");
    assert_eq!(value["result_schema"], "studio.image-edit-result/1");
    assert!(value["wired_operations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|operation| operation == "box"));
    assert_eq!(value["engine"]["reachable"], false);
    assert_eq!(value["engine"]["address"], label(&origin));
    let families = value["families"].as_array().unwrap();
    assert!(families
        .iter()
        .any(|family| family["family"] == "qwen-image-2.1"));
    let qwen = families
        .iter()
        .find(|family| family["family"] == "qwen-image-2.1")
        .unwrap();
    assert_eq!(qwen["operations"]["fill"]["available"], true);
    assert_eq!(
        qwen["operations"]["fill"]["readiness"]["state"],
        "unreachable"
    );
    assert_eq!(qwen["operations"]["fill"]["readiness"]["ready"], false);
    assert_eq!(
        qwen["operations"]["fill"]["readiness"]["reason"],
        format!("No ComfyUI answers at {}", label(&origin))
    );
}

#[tokio::test]
async fn edit_status_and_result_read_records_and_cache() {
    let home = tempfile::tempdir().unwrap();
    let origin = closed_origin();
    let state = state(home.path(), &origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let scope = "film_owner:scratch";
    let source_job = import_picture(
        &app,
        &cookie,
        scope,
        "imgop_00000000000000000000000000000021",
        &png(64, 48, [20, 40, 60]),
    )
    .await;
    let variant_job = import_picture(
        &app,
        &cookie,
        scope,
        "imgop_00000000000000000000000000000022",
        &png(64, 48, [120, 30, 10]),
    )
    .await;
    let mask = mask_png(64, 48);
    let (id, _mask_sha) = seed_record(
        home.path(),
        scope,
        "imgop_00000000000000000000000000000023",
        &source_job,
        &variant_job,
        &mask,
        true,
    );

    let query = format!("?edit={id}&scope={scope}");
    let (status, value) = get(&app, &cookie, &format!("/api/image/edit/status{query}")).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["schema"], "studio.image-edit-operation/1");
    assert_eq!(value["kind"], "image_edit_status");
    assert_eq!(value["edit_id"], id);
    assert_eq!(value["state"], "done");
    assert_eq!(value["variants"][0]["state"], "done");
    assert_eq!(value["variants"][0]["raw_state"], "published");
    assert_eq!(value["variants"][0]["result"], "available");
    assert_eq!(value["model"]["target_id"], "qwen-image-2.1-edit-pe-v3");
    assert_eq!(
        value["crop"],
        json!({"x": 0, "y": 0, "w": 64, "h": 48, "work_w": 64, "work_h": 48})
    );
    assert_eq!(value["warnings"], json!([]));

    let (status, value) = get(&app, &cookie, &format!("/api/image/edit/result{query}")).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["schema"], "studio.image-edit-result/1");
    assert_eq!(value["variant_index"], 0);
    assert_eq!(value["patch"]["mime"], "image/png");
    assert_eq!(value["patch"]["width"], 64);
    assert_eq!(value["patch"]["height"], 48);
    assert_eq!(value["patch"]["alpha"], "soft_mask");
    let patch = base64::engine::general_purpose::STANDARD
        .decode(value["patch"]["png_b64"].as_str().unwrap())
        .unwrap();
    assert_eq!(digest(&patch), value["patch"]["sha256"].as_str().unwrap());
    let decoded = image::load_from_memory(&patch).unwrap().to_rgba8();
    assert_eq!(decoded.dimensions(), (64, 48));
    assert_eq!(decoded.get_pixel(0, 0)[3], 0);
    assert_eq!(decoded.get_pixel(12, 12)[3], 255);
    assert_eq!(value["proof"]["changed_outside_mask"], 0);
    assert_eq!(value["proof"]["unmasked_identical"], true);
    assert_eq!(
        value["placement"],
        json!({"x": 0, "y": 0, "w": 64, "h": 48})
    );

    let result_root = home
        .path()
        .join("plugin-data/film-suite/image-edits/results");
    let key = format!("{variant_job}|0");
    let cache_path = result_root.join(format!("{}.json", digest(key.as_bytes())));
    assert!(cache_path.is_file(), "the built result is kept on disk");

    // A seeded disk answer is served without rebuilding.
    let seeded_key = format!("{variant_job}|1");
    std::fs::write(
        result_root.join(format!("{}.json", digest(seeded_key.as_bytes()))),
        json!({"key": seeded_key, "body": {"schema": "studio.image-edit-result/1", "cached": true}})
            .to_string(),
    )
    .unwrap();
    let (status, value) = get(
        &app,
        &cookie,
        &format!("/api/image/edit/result{query}&composite=1"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["cached"], true);

    let (status, value) = get(
        &app,
        &cookie,
        &format!("/api/image/edit/status?edit={id}&scope=film_owner:prj_00000000000000000000000000000000"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value["error"]["code"], "edit_unknown");

    let (status, value) = get(&app, &cookie, "/api/image/edit/status?edit=bad").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "invalid_edit_request");

    let (status, value) = get(
        &app,
        &cookie,
        &format!("/api/image/edit/result{query}&variant=9"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value["error"]["code"], "edit_unknown");

    let (status, value) = get(
        &app,
        &cookie,
        &format!("/api/image/edit/result{query}&variant=10"),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "invalid_edit_request");
}

#[tokio::test]
async fn edit_result_reports_a_gone_mask_and_idempotency_conflict() {
    let home = tempfile::tempdir().unwrap();
    let origin = closed_origin();
    let state = state(home.path(), &origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let scope = "film_owner:scratch";
    let source_job = import_picture(
        &app,
        &cookie,
        scope,
        "imgop_00000000000000000000000000000031",
        &png(64, 48, [20, 40, 60]),
    )
    .await;
    let variant_job = import_picture(
        &app,
        &cookie,
        scope,
        "imgop_00000000000000000000000000000032",
        &png(64, 48, [120, 30, 10]),
    )
    .await;
    let mask = mask_png(64, 48);
    let operation = "imgop_00000000000000000000000000000033";
    let (id, _) = seed_record(
        home.path(),
        scope,
        operation,
        &source_job,
        &variant_job,
        &mask,
        false,
    );

    let (status, value) = get(
        &app,
        &cookie,
        &format!("/api/image/edit/result?edit={id}&scope={scope}"),
    )
    .await;
    assert_eq!(status, StatusCode::GONE);
    assert_eq!(value["error"]["code"], "edit_mask_gone");

    let mask_b64 = base64::engine::general_purpose::STANDARD.encode(&mask);
    let (status, value) = post(
        &app,
        &cookie,
        "/api/image/edit",
        edit_body(scope, "fill", &source_job, Some(mask_b64), operation),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{value}");
    assert_eq!(value["error"]["code"], "idempotency_conflict");
}
