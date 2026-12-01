use std::path::Path;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use cineo_api::{build_app, AppState};
use cineo_store::{Config, Layout};
use http_body_util::BodyExt;
use serde_json::json;
use tower::ServiceExt;

fn state(home: &Path) -> Arc<AppState> {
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

#[tokio::test]
async fn take_freeze_check_and_lineage_routes() {
    let home = tempfile::tempdir().unwrap();
    let project = "prj_11111111111111111111111111111111";
    let first = "studio:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let second = "studio:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let film = home.path().join("plugin-data/film-suite");
    std::fs::create_dir_all(&film).unwrap();
    let connection = rusqlite::Connection::open(film.join("generation-jobs.sqlite3")).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE studio_jobs (
                studio_job_id TEXT PRIMARY KEY,
                project_id TEXT,
                state TEXT NOT NULL,
                target_id TEXT NOT NULL,
                requested_basename TEXT NOT NULL,
                published_path TEXT,
                request_json TEXT NOT NULL,
                created_at REAL NOT NULL,
                updated_at REAL,
                running_at REAL,
                completed_at REAL,
                reason_code TEXT
            );",
        )
        .unwrap();
    for (index, job) in [first, second].iter().enumerate() {
        connection
            .execute(
                "INSERT INTO studio_jobs (studio_job_id, project_id, state, target_id, requested_basename, request_json, created_at) \
                 VALUES (?1, ?2, 'ready', 'minimax-h3-t2v', 'take.mp4', ?3, ?4)",
                rusqlite::params![
                    job,
                    project,
                    json!({"args": {"prompt": format!("A take {index}")}}).to_string(),
                    index as f64
                ],
            )
            .unwrap();
    }
    drop(connection);
    let facts = film.join("h3-take-facts");
    std::fs::create_dir_all(&facts).unwrap();
    let write_facts = |job: &str, value: serde_json::Value| {
        use sha2::Digest;
        let digest = sha2::Sha256::digest(job.as_bytes());
        std::fs::write(
            facts.join(format!("{}.json", hex::encode(digest))),
            value.to_string(),
        )
        .unwrap();
    };
    write_facts(
        first,
        json!({
            "schema": "studio.h3-take-facts/1",
            "studio_job_id": first,
            "mctx_state": "paired",
            "mctx": {"self_id": "self-1", "parents": [], "relation": "extends"},
            "freeze_check": {"verdict": "frozen", "frozen": true, "act": 2, "hold_end": 12}
        }),
    );
    write_facts(
        second,
        json!({
            "schema": "studio.h3-take-facts/1",
            "studio_job_id": second,
            "mctx_state": "paired",
            "mctx": {"self_id": "self-2", "parents": ["self-1"], "relation": "prepends"}
        }),
    );

    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let post = |uri: &str, job: &str| {
        Request::builder()
            .method("POST")
            .uri(uri)
            .header(header::HOST, "127.0.0.1:8765")
            .header(header::COOKIE, &cookie)
            .header("x-cineo-csrf", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "owner_scope": format!("film_owner:{project}"),
                    "studio_job_id": job
                })
                .to_string(),
            ))
            .unwrap()
    };

    let response = app
        .clone()
        .oneshot(post("/api/generation/take/freeze-check", first))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["measured"], true);
    assert_eq!(value["verdict"], "frozen");

    let response = app
        .clone()
        .oneshot(post("/api/generation/take/lineage", first))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["continuable"], true);
    assert_eq!(value["children"][0]["studio_job_id"], second);
    assert_eq!(value["relation_label"], "continues");

    let response = app
        .clone()
        .oneshot(post(
            "/api/projects/image-producer/session",
            "studio:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["ok"], true);

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/projects/image-producer/catalog")
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "schema": "studio.image-producer-operation/1",
                        "kind": "image_producer_catalog"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["schema"], "studio.krea2-builder-catalog/1");
    assert_eq!(value["sampling"]["batch_max"], 1);
    assert_eq!(
        value["render_spec_v2"]["schema"],
        "studio.krea2-render-spec/2"
    );
    assert_eq!(value["render_spec_v2"]["batch"]["max"], 8);
    assert_eq!(
        value["render_spec_v2"]["files"]["diffusion_model"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        value["render_spec_v2"]["files"]["diffusion_model"][0]["installed"],
        false
    );

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/projects/image-producer/model-files")
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "schema": "studio.image-producer-operation/1",
                        "kind": "image_producer_model_files"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["schema"], "studio.image-model-files/1");
    assert!(matches!(
        value["state"].as_str(),
        Some("ready" | "unreachable")
    ));
    if value["state"] == "unreachable" {
        assert_eq!(value["roles"], serde_json::Value::Null);
        assert_eq!(value["local"].as_object().unwrap().len(), 3);
    }

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/projects/image-producer/loras")
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "schema": "studio.image-producer-operation/1",
                        "kind": "image_producer_loras"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["schema"], "studio.image-loras/1");
    assert!(matches!(
        value["state"].as_str(),
        Some("ready" | "unreachable")
    ));
    assert!(value["loras"].is_array());

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/image/upscale/capabilities")
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["schema"], "studio.image-upscale-capabilities/1");
    assert_eq!(value["factors"], json!([2, 4]));
    assert_eq!(value["tile_size"]["options"][1], 512);
    assert_eq!(value["color_correction"]["default"], "lab");
    if value["available"] == false && value["health"]["state"] == "unreachable" {
        assert_eq!(value["reason"], "The image engine is not running");
    }

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/image/mask-capabilities")
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        response.headers().get(header::CACHE_CONTROL).unwrap(),
        "no-store"
    );
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["schema"], "studio.image-mask-capabilities/1");
    if value["engine"] == "off" {
        assert_eq!(value["kinds"], json!({}));
    }

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/image/export/options")
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["schema"], "studio.image-export-options/1");
    assert_eq!(value["formats"].as_array().unwrap().len(), 4);

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/generation/video-steps")
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["steps"].as_array().unwrap().len(), 2);
    assert_eq!(value["steps"][0]["id"], "minimax-h3-frames-v1");

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/generation/video-step/support")
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "target_id": "minimax-h3-frames-v1",
                        "duration_seconds": 5
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["supported"], true);
    assert_eq!(value["effective"]["effective_frames"], 124);
    assert!(value["effective"]["width"].as_i64().unwrap() > 0);

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/generation/video-step/support")
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "target_id": "minimax-h3-frames-v1",
                        "duration_seconds": 5,
                        "frames": 124
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["supported"], false);
    assert_eq!(
        value["reasons"][0],
        "Length needs exactly one of duration_seconds or frames."
    );

    let response = app
        .oneshot(post(
            "/api/generation/take/lineage",
            "studio:cccccccccccccccccccccccccccccccc",
        ))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["reason_code"], "invalid_request");
    assert_eq!(
        value["error"],
        "That take is not a finished take of this scope"
    );
}
