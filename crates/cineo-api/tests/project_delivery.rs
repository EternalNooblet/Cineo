use std::io::Cursor;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use cineo_api::{build_app, AppState};
use cineo_store::{Config, Layout};
use http_body_util::BodyExt;
use image::{ImageFormat, Rgba, RgbaImage};
use serde_json::{json, Value};
use tower::ServiceExt;

fn state(home: &std::path::Path) -> Arc<AppState> {
    let mut config = Config::load(Some(home.to_path_buf()));
    config.ensure_file().unwrap();
    // Wan submits talk to ComfyUI; a closed port makes the failure immediate
    // and keeps a developer's running engine out of the test.
    let _ = config.set_setting("comfy_url", json!("http://127.0.0.1:9"));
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

fn get(cookie: &str, uri: &str) -> Request<Body> {
    Request::builder()
        .method("GET")
        .uri(uri)
        .header(header::HOST, "127.0.0.1:8765")
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap()
}

fn post(cookie: &str, uri: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::HOST, "127.0.0.1:8765")
        .header(header::COOKIE, cookie)
        .header("x-cineo-csrf", "1")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

const BOUNDARY: &str = "----cineo-delivery-test";

fn multipart(filename: &str, bytes: &[u8], kind: Option<&str>) -> (String, Vec<u8>) {
    let mut body = Vec::new();
    if let Some(kind) = kind {
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"kind\"\r\n\r\n{kind}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={BOUNDARY}"), body)
}

fn upload_request(cookie: &str, project_id: &str, filename: &str, bytes: &[u8]) -> Request<Body> {
    let (content_type, body) = multipart(filename, bytes, None);
    Request::builder()
        .method("POST")
        .uri(format!("/api/projects/{project_id}/upload"))
        .header(header::HOST, "127.0.0.1:8765")
        .header(header::COOKIE, cookie)
        .header("x-cineo-csrf", "1")
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(body))
        .unwrap()
}

async fn body(response: axum::response::Response) -> Value {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

fn png_bytes() -> Vec<u8> {
    let image = RgbaImage::from_pixel(8, 8, Rgba([200, 20, 30, 255]));
    let mut out = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .unwrap();
    out
}

fn now_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

fn project(
    home: &std::path::Path,
    root: &std::path::Path,
    name: &str,
) -> (std::path::PathBuf, String) {
    let folder = root.join(name);
    std::fs::create_dir_all(&folder).unwrap();
    let created = cineo_store::project::create_project_with_roots(
        home,
        &folder,
        name,
        &[folder.to_string_lossy().to_string()],
    )
    .unwrap();
    (folder, created.project_id)
}

#[tokio::test]
async fn upload_saves_pictures_lists_them_and_streams_them() {
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let (folder, project_id) = project(home.path(), projects.path(), "Delivery film");
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let png = png_bytes();

    let uploaded = app
        .clone()
        .oneshot(upload_request(&cookie, &project_id, "Still.png", &png))
        .await
        .unwrap();
    assert_eq!(uploaded.status(), StatusCode::OK);
    let value = body(uploaded).await;
    assert_eq!(value["ok"], true);
    assert_eq!(value["kind"], "image");
    assert_eq!(value["name"], "Still.png");
    assert_eq!(value["size"], png.len());
    assert_eq!(value["result"]["ok"], true);
    assert_eq!(value["result"]["data"]["state"], "published");
    let stored = folder.join("media").join("uploads").join("Still.png");
    assert_eq!(std::fs::read(&stored).unwrap(), png);

    let second = app
        .clone()
        .oneshot(upload_request(&cookie, &project_id, "Still.png", &png))
        .await
        .unwrap();
    let second = body(second).await;
    assert_eq!(second["name"], "Still-1.png");

    let listed = app
        .clone()
        .oneshot(get(&cookie, &format!("/api/projects/{project_id}/uploads")))
        .await
        .unwrap();
    assert_eq!(listed.status(), StatusCode::OK);
    let listed = body(listed).await;
    assert_eq!(listed["ok"], true);
    let items = listed["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    let item = items
        .iter()
        .find(|item| item["name"] == "Still.png")
        .unwrap()
        .clone();
    assert_eq!(item["kind"], "image");
    assert_eq!(item["size"], png.len());
    let stream_url = item["stream_url"].as_str().unwrap().to_string();
    let thumb_url = item["thumb_url"].as_str().unwrap().to_string();

    let streamed = app
        .clone()
        .oneshot(get(&cookie, &stream_url))
        .await
        .unwrap();
    assert_eq!(streamed.status(), StatusCode::OK);
    assert_eq!(
        streamed.headers().get(header::CONTENT_TYPE).unwrap(),
        "image/png"
    );
    let bytes = streamed.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(bytes.as_ref(), png.as_slice());

    let thumb = app.clone().oneshot(get(&cookie, &thumb_url)).await.unwrap();
    assert_eq!(thumb.status(), StatusCode::OK);
    assert_eq!(
        thumb.headers().get(header::CONTENT_TYPE).unwrap(),
        "image/jpeg"
    );

    let refused = app
        .clone()
        .oneshot(upload_request(
            &cookie,
            &project_id,
            "notes.txt",
            b"not media",
        ))
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(body(refused).await["error"]["code"], "unsupported_upload");
    assert!(!folder.join("media/uploads/notes.txt").exists());

    let empty = app
        .clone()
        .oneshot(upload_request(&cookie, &project_id, "Empty.png", b""))
        .await
        .unwrap();
    assert_eq!(empty.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body(empty).await["error"]["code"], "empty_upload");
    assert!(!folder.join("media/uploads/Empty.png").exists());

    let invalid = app
        .clone()
        .oneshot(upload_request(
            &cookie,
            "prj_not-a-project",
            "Still.png",
            &png,
        ))
        .await
        .unwrap();
    assert_eq!(invalid.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn export_queue_lists_packages_and_streams_a_named_file() {
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let (folder, project_id) = project(home.path(), projects.path(), "Delivery film");
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let package = folder.join("exports/timeline/Delivery-film-film-1");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(package.join("film.mp4"), b"fake film bytes").unwrap();
    std::fs::write(package.join("cut.edl"), b"TITLE: Cut\n").unwrap();
    std::fs::write(package.join("making of.mp4"), b"bonus").unwrap();
    let job_id = format!("tlexp_{}", "a".repeat(32));
    std::fs::create_dir_all(folder.join("state")).unwrap();
    std::fs::write(
        folder.join("state/export-queue.json"),
        serde_json::to_string(&json!({
            "schema": "studio.timeline-export-queue-store/1",
            "last_number": 1,
            "jobs": [{
                "job_id": job_id,
                "kind": "film",
                "state": "done",
                "number": 1,
                "label": "Delivery film · film",
                "progress": 1.0,
                "stage": "",
                "result": {
                    "folder": "exports/timeline/Delivery-film-film-1",
                    "files": {
                        "film": "film.mp4",
                        "edl": "cut.edl",
                        "notes": "making of.mp4"
                    }
                },
                "error": null,
                "owner": "1:test",
                "started_at": now_seconds() - 5.0
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    let listed = app
        .clone()
        .oneshot(get(&cookie, &format!("/api/projects/{project_id}/exports")))
        .await
        .unwrap();
    assert_eq!(listed.status(), StatusCode::OK);
    let listed = body(listed).await;
    assert_eq!(listed["ok"], true);
    let jobs = listed["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0]["job_id"], job_id);
    assert_eq!(jobs[0]["kind"], "film");
    assert_eq!(jobs[0]["state"], "done");
    assert_eq!(jobs[0]["number"], 1);
    assert!(jobs[0]["elapsed_ms"].as_i64().unwrap() >= 4000);
    let files = jobs[0]["files"].as_array().unwrap();
    assert_eq!(files.len(), 3);
    let film = files.iter().find(|file| file["key"] == "film").unwrap();
    assert_eq!(film["name"], "film.mp4");
    assert_eq!(
        film["url"],
        format!("/api/projects/{project_id}/exports/{job_id}/file/film")
    );

    let downloaded = app
        .clone()
        .oneshot(get(&cookie, film["url"].as_str().unwrap()))
        .await
        .unwrap();
    assert_eq!(downloaded.status(), StatusCode::OK);
    assert_eq!(
        downloaded
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .unwrap(),
        "attachment; filename=\"film.mp4\""
    );
    let bytes = downloaded.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(bytes.as_ref(), b"fake film bytes");

    let spaced = app
        .clone()
        .oneshot(get(
            &cookie,
            &format!("/api/projects/{project_id}/exports/{job_id}/file/notes"),
        ))
        .await
        .unwrap();
    assert_eq!(spaced.status(), StatusCode::OK);
    assert_eq!(
        spaced.headers().get(header::CONTENT_DISPOSITION).unwrap(),
        "attachment; filename*=utf-8''making%20of.mp4"
    );

    let missing = app
        .clone()
        .oneshot(get(
            &cookie,
            &format!("/api/projects/{project_id}/exports/{job_id}/file/missing"),
        ))
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert_eq!(body(missing).await["error"]["code"], "export_not_found");

    let unknown = app
        .clone()
        .oneshot(get(
            &cookie,
            &format!(
                "/api/projects/{project_id}/exports/tlexp_{}/file/film",
                "b".repeat(32)
            ),
        ))
        .await
        .unwrap();
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
    assert_eq!(body(unknown).await["error"]["code"], "export_not_found");

    let invalid = app
        .clone()
        .oneshot(get(
            &cookie,
            &format!("/api/projects/{project_id}/exports/nope/file/film"),
        ))
        .await
        .unwrap();
    assert_eq!(invalid.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body(invalid).await["error"]["code"], "invalid_export");

    let invalid_project = app
        .clone()
        .oneshot(get(&cookie, "/api/projects/prj_bad/exports"))
        .await
        .unwrap();
    assert_eq!(invalid_project.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn wan_submit_lists_and_reads_the_job() {
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let (_folder, project_id) = project(home.path(), projects.path(), "Wan film");
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let submitted = app
        .clone()
        .oneshot(post(
            &cookie,
            &format!("/api/projects/{project_id}/wan"),
            json!({
                "prompt": "  A   red kite ",
                "width": 400,
                "height": 300,
                "frames": 20,
                "steps": 12,
                "cfg": 7.5,
                "seed": 7
            }),
        ))
        .await
        .unwrap();
    assert_eq!(submitted.status(), StatusCode::OK);
    let submitted = body(submitted).await;
    assert_eq!(submitted["ok"], true);
    let job_id = submitted["job_id"].as_str().unwrap().to_string();
    assert!(job_id.starts_with("wan_") && job_id.len() == 36);
    let job = &submitted["job"];
    assert_eq!(job["id"], job_id);
    assert_eq!(job["prompt"], "A red kite");
    assert_eq!(job["width"], 400);
    assert_eq!(job["height"], 288);
    assert_eq!(job["frames"], 17);
    assert_eq!(job["steps"], 12);
    assert_eq!(job["cfg"], 7.5);
    assert_eq!(job["seed"], 7);
    assert_eq!(job["kind"], "video");
    assert_eq!(job["module"], "wan");
    assert_eq!(job["label"], "A red kite");

    let stored: Value =
        serde_json::from_str(&std::fs::read_to_string(home.path().join("wan-jobs.json")).unwrap())
            .unwrap();
    assert_eq!(stored["jobs"][&job_id]["project_id"], project_id);

    let listed = app
        .clone()
        .oneshot(get(
            &cookie,
            &format!("/api/projects/{project_id}/wan/jobs"),
        ))
        .await
        .unwrap();
    assert_eq!(listed.status(), StatusCode::OK);
    let listed = body(listed).await;
    assert_eq!(listed["ok"], true);
    let jobs = listed["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0]["id"], job_id);
    let counts = &listed["counts"];
    let total = counts["running"].as_i64().unwrap()
        + counts["waiting"].as_i64().unwrap()
        + counts["failed"].as_i64().unwrap();
    assert_eq!(total, 1);

    let read = app
        .clone()
        .oneshot(get(
            &cookie,
            &format!("/api/projects/{project_id}/wan/{job_id}"),
        ))
        .await
        .unwrap();
    assert_eq!(read.status(), StatusCode::OK);
    let read = body(read).await;
    assert_eq!(read["ok"], true);
    assert_eq!(read["job"]["id"], job_id);

    let unknown = app
        .clone()
        .oneshot(get(
            &cookie,
            &format!("/api/projects/{project_id}/wan/wan_{}", "0".repeat(32)),
        ))
        .await
        .unwrap();
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
    assert_eq!(body(unknown).await["error"]["code"], "job_not_found");

    let invalid = app
        .clone()
        .oneshot(get(
            &cookie,
            &format!("/api/projects/{project_id}/wan/nope"),
        ))
        .await
        .unwrap();
    assert_eq!(invalid.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body(invalid).await["error"]["code"], "invalid_job");

    let refused = app
        .clone()
        .oneshot(post(
            &cookie,
            &format!("/api/projects/{project_id}/wan"),
            json!({"prompt": "A red kite", "width": 100}),
        ))
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body(refused).await["error"]["code"], "invalid_request");
}

#[tokio::test]
async fn export_start_validates_the_project_and_the_request() {
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let (_folder, project_id) = project(home.path(), projects.path(), "Export film");
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let invalid_project = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/prj_bad/export",
            json!({"kind": "film"}),
        ))
        .await
        .unwrap();
    assert_eq!(invalid_project.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body(invalid_project).await["error"]["code"],
        "invalid_project"
    );

    let invalid_wait = app
        .clone()
        .oneshot(post(
            &cookie,
            &format!("/api/projects/{project_id}/export"),
            json!({"kind": "film", "wait_ms": 60_001}),
        ))
        .await
        .unwrap();
    assert_eq!(invalid_wait.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body(invalid_wait).await["error"]["code"], "invalid_request");
}
