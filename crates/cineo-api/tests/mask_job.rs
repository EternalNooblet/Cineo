use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use cineo_api::{build_app, AppState};
use cineo_store::{Config, Layout};
use http_body_util::BodyExt;
use serde_json::json;
use tower::ServiceExt;

// A 2 x 2 grayscale PNG (pixel 1,1 is white, the rest black).
const PICTURE: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 2, 0, 0, 0, 2, 8, 0, 0,
    0, 0, 87, 221, 82, 248, 0, 0, 0, 14, 73, 68, 65, 84, 120, 156, 99, 96, 96, 96, 96, 248, 15, 0,
    1, 5, 1, 0, 139, 21, 203, 143, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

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

#[tokio::test]
async fn mask_job_answers_unknown_invalid_and_unreachable() {
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let folder = projects.path().join("Mask film");
    std::fs::create_dir_all(&folder).unwrap();
    let created = cineo_store::project::create_project(home.path(), &folder, "Mask film").unwrap();
    let owner_scope = format!("film_owner:{}", created.project_id);
    let (job, _) = cineo_media::import_image(
        home.path(),
        &owner_scope,
        "imgop_0123456789abcdef0123456789abcdef",
        PICTURE,
        "picture.png",
    )
    .unwrap();
    std::fs::write(
        home.path().join("config.json"),
        json!({
            "plugins": {"entries": {"film-suite": {"settings": {"comfy_url": "http://127.0.0.1:1"}}}}
        })
        .to_string(),
    )
    .unwrap();

    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let post = |body: serde_json::Value| {
        Request::builder()
            .method("POST")
            .uri("/api/image/mask-job")
            .header(header::HOST, "127.0.0.1:8765")
            .header(header::COOKIE, &cookie)
            .header("x-cineo-csrf", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };

    let response = app
        .clone()
        .oneshot(post(json!({
            "schema": "studio.image-mask-job/1",
            "owner_scope": owner_scope,
            "picture": {"image_producer_job_id": "imgjob_00000000000000000000000000000000"},
            "mode": "background"
        })))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let value = body(response).await;
    assert_eq!(value["error"]["code"], "job_unknown");
    assert_eq!(value["error"]["message"], "Generation job is unknown");

    let response = app
        .clone()
        .oneshot(post(json!({
            "schema": "studio.image-mask-job/1",
            "owner_scope": owner_scope,
            "picture": {"image_producer_job_id": job.image_producer_job_id},
            "mode": "points",
            "points": [{"x": 2, "y": 0, "label": 1}]
        })))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let value = body(response).await;
    assert_eq!(value["error"]["code"], "invalid_mask_request");
    assert_eq!(
        value["error"]["message"],
        "Mask points[0] takes whole-pixel x 0-1, y 0-1 and label 0 or 1"
    );

    let response = app
        .clone()
        .oneshot(post(json!({
            "schema": "studio.image-mask-job/1",
            "owner_scope": owner_scope,
            "picture": {"image_producer_job_id": job.image_producer_job_id},
            "mode": "background",
            "profile": "ignored",
            "wait_ms": 5000
        })))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = body(response).await;
    assert_eq!(value["schema"], "studio.image-mask-job/1");
    assert_eq!(value["owner_scope"], owner_scope);
    assert_eq!(value["image_producer_job_id"], job.image_producer_job_id);
    assert_eq!(value["picture"]["sha256"], job.picture_sha256);
    assert_eq!(value["picture"]["width"], 2);
    assert_eq!(value["picture"]["height"], 2);
    assert_eq!(value["request"], json!({"mode": "background"}));
    assert_eq!(value["state"], "failed");
    assert_eq!(value["prompt_id"], serde_json::Value::Null);
    assert_eq!(value["error"]["code"], "comfyui_unreachable");
    assert_eq!(value["error"]["message"], "ComfyUI is not running.");

    let response = app
        .oneshot(post(json!({
            "owner_scope": owner_scope,
            "picture": {"image_producer_job_id": job.image_producer_job_id},
            "mode": "text",
            "text": "  wide   sky  "
        })))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = body(response).await;
    assert_eq!(value["request"]["text"], "wide sky");
    assert_eq!(value["request"]["threshold"], 0.5);
    assert_eq!(value["request"]["refine_iterations"], 2);
}
