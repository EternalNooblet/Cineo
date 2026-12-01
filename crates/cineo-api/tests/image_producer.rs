use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use base64::Engine as _;
use cineo_api::{build_app, AppState};
use cineo_store::{Config, Layout};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

const PNG_B64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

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

fn post(
    app: &axum::Router,
    cookie: &str,
    path: &str,
    body: Value,
) -> impl std::future::Future<Output = (StatusCode, Value)> {
    let request = Request::builder()
        .method("POST")
        .uri(path)
        .header(header::HOST, "127.0.0.1:8765")
        .header(header::COOKIE, cookie)
        .header("x-cineo-csrf", "1")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let app = app.clone();
    async move {
        let response = app.oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value)
    }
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

async fn import_picture(app: &axum::Router, cookie: &str, scope: &str, operation: &str) -> String {
    let (status, value) = post(
        app,
        cookie,
        "/api/projects/image-producer/import",
        json!({
            "schema": "studio.image-import-request/1",
            "owner_scope": scope,
            "operation_id": operation,
            "data_b64": PNG_B64,
            "file_name": "harbour.png"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["state"], "published");
    value["image_producer_job_id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn workflow_routes_are_deterministic_engine_down() {
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path(), &closed_origin());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let target = "qwen-image-2.1-create-pe-v3-v2";
    let health = json!({
        "schema": "studio.image-workflow-request/1",
        "target_id": target,
        "prompt": "A lighthouse on a cliff",
        "controls": {"aspect_ratio": "16:9", "megapixels": 1.0},
        "references": []
    });

    let (status, value) = post(
        &app,
        &cookie,
        "/api/projects/image-producer/workflow-health",
        health.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["schema"], "studio.image-target-readiness/1");
    assert_eq!(value["target_id"], target);
    assert_eq!(value["state"], "unreachable");
    assert_eq!(value["ready"], false);
    assert_eq!(value["engine"]["reachable"], false);
    assert!(value["reason"]
        .as_str()
        .unwrap()
        .contains("No ComfyUI answers at"));

    let (status, value) = post(
        &app,
        &cookie,
        "/api/projects/image-producer/workflow-submit",
        json!({
            "schema": "studio.image-workflow-request/1",
            "owner_scope": "film_owner:scratch",
            "operation_id": "imgop_00000000000000000000000000000001",
            "target_id": target,
            "prompt": "A lighthouse on a cliff",
            "controls": {"aspect_ratio": "16:9", "megapixels": 1.0},
            "references": []
        }),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(value["error"]["code"], "comfyui_unreachable");
    assert!(value["error"]["message"]
        .as_str()
        .unwrap()
        .contains("No ComfyUI answers at"));

    let (status, value) = post(
        &app,
        &cookie,
        "/api/projects/image-producer/workflow-health",
        json!({
            "schema": "studio.image-workflow-request/1",
            "target_id": target,
            "prompt": "A lighthouse",
            "controls": {"steps": 0},
            "references": []
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "invalid_image_request");
    assert_eq!(value["error"]["control"], "steps");
    assert_eq!(value["error"]["accepted"]["kind"], "integer");

    let (status, value) = post(
        &app,
        &cookie,
        "/api/projects/image-producer/workflow-health",
        json!({
            "schema": "studio.image-workflow-request/1",
            "target_id": "not-a-target",
            "prompt": "A lighthouse",
            "controls": {},
            "references": []
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "target_unavailable");
    assert!(value["error"]["message"]
        .as_str()
        .unwrap()
        .contains("not-a-target"));
}

#[tokio::test]
async fn imported_picture_keeps_into_a_context_and_catalogs() {
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path(), &closed_origin());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let scope = "film_owner:scratch";
    let job_id = import_picture(
        &app,
        &cookie,
        scope,
        "imgop_00000000000000000000000000000002",
    )
    .await;

    let (status, value) = post(
        &app,
        &cookie,
        "/api/projects/image-producer/contexts",
        json!({
            "schema": "studio.image-producer-operation/1",
            "kind": "image_producer_contexts",
            "owner_scope": scope
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["contexts"].as_array().unwrap().len(), 1);
    assert_eq!(
        value["contexts"][0]["works"][0]["saved_revisions"],
        json!([])
    );

    let (status, value) = post(
        &app,
        &cookie,
        "/api/projects/image-producer/keep",
        json!({
            "schema": "studio.image-producer-operation/1",
            "kind": "image_producer_keep",
            "owner_scope": scope,
            "image_producer_job_id": job_id,
            "name": "Harbour"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["kind"], "image_producer_keep_result");
    assert_eq!(value["name"], "Harbour");
    assert_eq!(value["context_id"].as_str().unwrap().len(), 39);
    assert_eq!(value["revision_id"].as_str().unwrap().len(), 39);
    assert!(value["file_name"].is_null());
    let revision_id = value["revision_id"].as_str().unwrap().to_string();

    let (status, value) = post(
        &app,
        &cookie,
        "/api/projects/image-producer/contexts",
        json!({
            "schema": "studio.image-producer-operation/1",
            "kind": "image_producer_contexts",
            "owner_scope": scope
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["kind"], "image_producer_contexts_result");
    let contexts = value["contexts"].as_array().unwrap();
    assert_eq!(contexts.len(), 1);
    let work = contexts[0]["works"]
        .as_array()
        .unwrap()
        .iter()
        .find(|work| work["title"] == "Harbour")
        .expect("the kept work");
    let revisions = work["saved_revisions"].as_array().unwrap();
    assert_eq!(revisions.len(), 1);
    assert_eq!(revisions[0]["revision_id"], revision_id);
    assert_eq!(revisions[0]["image_producer_job_id"], job_id);
    assert_eq!(revisions[0]["width"], 1);
    assert_eq!(revisions[0]["height"], 1);
    assert_eq!(revisions[0]["prompt"], "harbour.png");

    let (status, value) = post(
        &app,
        &cookie,
        "/api/image/sources/catalog",
        json!({
            "schema": "studio.image-source-catalog-request/1",
            "kind": "image_source_catalog"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["schema"], "studio.image-source-catalog/1");
    let entries = value["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["revision_id"], revision_id);
    assert_eq!(entries[0]["origin"], "generated");
    assert_eq!(entries[0]["allowed_action"], "select");
    assert_eq!(entries[0]["material"]["availability"], "available");

    let (status, value) = post(
        &app,
        &cookie,
        "/api/projects/image-producer/stage-opening-frame",
        json!({
            "schema": "studio.image-producer-operation/1",
            "kind": "image_producer_stage_opening_frame",
            "owner_scope": scope,
            "image_producer_job_id": job_id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    let staged = value["path"].as_str().unwrap().to_string();
    assert!(std::path::Path::new(&staged).is_file());
    assert_eq!(value["sha256"].as_str().unwrap().len(), 64);
    assert!(value["sha256"]
        .as_str()
        .unwrap()
        .bytes()
        .all(|byte| byte.is_ascii_hexdigit()));
    let (status, value) = post(
        &app,
        &cookie,
        "/api/projects/image-producer/stage-opening-frame",
        json!({
            "schema": "studio.image-producer-operation/1",
            "kind": "image_producer_stage_opening_frame",
            "owner_scope": scope,
            "image_producer_job_id": job_id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["path"], staged);

    let (status, value) = post(
        &app,
        &cookie,
        "/api/projects/image-producer/cancel",
        json!({
            "schema": "studio.image-producer-operation/1",
            "kind": "image_producer_cancel",
            "owner_scope": scope,
            "image_producer_job_id": job_id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["state"], "published");

    let (status, value) = get(
        &app,
        &cookie,
        &format!("/api/image/steps?job={job_id}&scope={scope}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["source"], "none");
    assert_eq!(value["frames"], json!([]));
}

fn png_with_recipe(recipe: &str) -> Vec<u8> {
    fn chunk(kind: &[u8], body: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out.extend_from_slice(&[0, 0, 0, 0]);
        out
    }
    let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
    data.extend(chunk(b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0]));
    let mut text = b"studio.image-recipe\0\0\0\0\0".to_vec();
    text.extend_from_slice(recipe.as_bytes());
    data.extend(chunk(b"iTXt", &text));
    data.extend(chunk(b"IEND", &[]));
    data
}

#[tokio::test]
async fn recipe_read_finds_png_itxt_and_explains_no_recipe() {
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path(), &closed_origin());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let recipe = json!({
        "schema": "studio.image-recipe/1",
        "suite": "Continuo",
        "prompt": "A lighthouse"
    });
    let data = png_with_recipe(&recipe.to_string());
    let encoded = base64::engine::general_purpose::STANDARD.encode(&data);
    let (status, value) = post(
        &app,
        &cookie,
        "/api/image/recipe/read",
        json!({
            "schema": "studio.image-recipe-read/1",
            "data_b64": encoded
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["schema"], "studio.image-recipe-read-result/1");
    assert_eq!(value["found"], true);
    assert_eq!(value["format"], "png");
    assert_eq!(value["where"], "png-itxt");
    assert_eq!(value["recipe"]["prompt"], "A lighthouse");

    let (status, value) = post(
        &app,
        &cookie,
        "/api/image/recipe/read",
        json!({
            "schema": "studio.image-recipe-read/1",
            "data_b64": PNG_B64
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["found"], false);
    assert_eq!(value["reason"], "no_recipe");

    let (status, value) = post(
        &app,
        &cookie,
        "/api/image/recipe/read",
        json!({
            "schema": "studio.image-recipe-read/1",
            "data_b64": "not a picture"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "not_a_picture");
}

#[tokio::test]
async fn box_prompt_compiles_the_native_flux3_prompt() {
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path(), &closed_origin());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let (status, value) = post(
        &app,
        &cookie,
        "/api/image/box/prompt",
        json!({
            "schema": "studio.image-box-prompt/1",
            "width": 1024,
            "height": 1024,
            "prompt": "A lighthouse",
            "boxes": [
                {"id": "boat", "intent": "add", "desc": "a red boat", "bbox": [100, 100, 200, 300]}
            ],
            "model": {"family": "flux3-klein"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["schema"], "studio.image-box-prompt/1");
    assert_eq!(value["box_mode"], "native");
    assert_eq!(value["operation"], "box");
    assert_eq!(value["model"]["target_id"], "flux3-klein-box-edit-v1");
    assert_eq!(value["boxes"][0]["id"], "boat");
    assert_eq!(value["crop"], json!([0, 0, 512, 512]));
    assert_eq!(
        value["final_prompt"],
        "A lighthouse In <ref_image_0>, a red boat <boat>. Keep everything else in the image exactly unchanged. [{\"id\": \"boat\", \"from\": null, \"src_bbox\": null, \"tgt_bbox\": [98, 98, 391, 293], \"desc\": \"a red boat\"}]"
    );
    assert_eq!(value["rows"][0]["tgt_bbox"], json!([98, 98, 391, 293]));

    let (status, value) = post(
        &app,
        &cookie,
        "/api/image/box/prompt",
        json!({
            "schema": "studio.image-box-prompt/1",
            "width": 1024,
            "height": 1024,
            "boxes": [
                {"id": "lighthouse", "intent": "add", "desc": "a lighthouse", "bbox": [100, 100, 200, 300]}
            ],
            "model": {"family": "flux2-klein"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["box_mode"], "mask");
    assert_eq!(value["operation"], "fill");
    assert_eq!(value["model"]["target_id"], "flux2-klein-9b-kv-edit-v1");
    assert_eq!(value["crop"], json!([0, 0, 512, 512]));
    assert_eq!(value["mask"]["bbox"], json!([100, 100, 200, 300]));
    assert_eq!(value["mask"]["feather_px"], 6.14);
    assert_eq!(
        value["instruction"],
        "Fill the grey area with a lighthouse. Keep everything else in the picture exactly the same."
    );

    let (status, value) = post(
        &app,
        &cookie,
        "/api/image/box/prompt",
        json!({
            "schema": "studio.image-box-prompt/1",
            "width": 1024,
            "height": 1024,
            "boxes": [
                {"id": "boat", "intent": "add", "desc": "a boat", "bbox": [2000, 100, 20, 20]}
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "box_outside_picture");
}

#[tokio::test]
async fn project_keep_writes_the_output_file_and_claims_the_context() {
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let folder = projects.path().join("Harbour film");
    std::fs::create_dir_all(&folder).unwrap();
    let created =
        cineo_store::project::create_project(home.path(), &folder, "Harbour film").unwrap();
    let scope = format!("film_owner:{}", created.project_id);
    let state = state(home.path(), &closed_origin());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let job_id = import_picture(
        &app,
        &cookie,
        &scope,
        "imgop_00000000000000000000000000000004",
    )
    .await;

    let (status, value) = post(
        &app,
        &cookie,
        "/api/projects/image-producer/keep",
        json!({
            "schema": "studio.image-producer-operation/1",
            "kind": "image_producer_keep",
            "owner_scope": scope,
            "image_producer_job_id": job_id,
            "name": "Harbour light"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    let file_name = value["file_name"].as_str().expect("an output file name");
    assert!(file_name.ends_with(".png"));
    let output = folder.join("output").join(file_name);
    assert!(output.is_file());
    let original = cineo_media::read_picture(home.path(), &job_id).unwrap();
    assert_eq!(std::fs::read(output).unwrap(), original);

    let (status, value) = post(
        &app,
        &cookie,
        "/api/projects/image-producer/contexts",
        json!({
            "schema": "studio.image-producer-operation/1",
            "kind": "image_producer_contexts",
            "owner_scope": scope
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["contexts"].as_array().unwrap().len(), 1);

    let (status, value) = post(
        &app,
        &cookie,
        "/api/projects/image-producer/keep",
        json!({
            "schema": "studio.image-producer-operation/1",
            "kind": "image_producer_keep",
            "owner_scope": "film_owner:scratch",
            "image_producer_job_id": job_id,
            "name": "Harbour light"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value["error"]["code"], "job_not_found");
}

#[tokio::test]
async fn box_find_is_deterministic_engine_down() {
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path(), &closed_origin());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let scope = "film_owner:scratch";
    let job_id = import_picture(
        &app,
        &cookie,
        scope,
        "imgop_00000000000000000000000000000003",
    )
    .await;

    let (status, value) = post(
        &app,
        &cookie,
        "/api/image/box/find",
        json!({
            "schema": "studio.image-box-find/1",
            "owner_scope": scope,
            "source": {"image_producer_job_id": job_id},
            "query": "lighthouse",
            "wait_ms": 0
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["state"], "running");
    assert_eq!(value["request"]["query"], "lighthouse");
    assert_eq!(value["picture"]["width"], 1);

    let (status, value) = post(
        &app,
        &cookie,
        "/api/image/box/find",
        json!({
            "schema": "studio.image-box-find/1",
            "owner_scope": scope,
            "source": {"image_producer_job_id": job_id},
            "query": "lighthouse",
            "wait_ms": 1000
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["state"], "failed");
    assert_eq!(value["error"]["code"], "comfyui_unreachable");

    let (status, value) = post(
        &app,
        &cookie,
        "/api/image/box/find",
        json!({
            "schema": "studio.image-box-find/1",
            "owner_scope": scope,
            "source": {"image_producer_job_id": "imgjob_00000000000000000000000000000000"},
            "query": "lighthouse"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value["error"]["code"], "picture_unknown");
}
