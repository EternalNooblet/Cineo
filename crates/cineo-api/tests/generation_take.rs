use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use cineo_api::{build_app, AppState};
use cineo_store::{Config, Layout};
use http_body_util::BodyExt;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt;

fn write_config(home: &Path, comfy_url: &str) {
    std::fs::create_dir_all(home).unwrap();
    std::fs::write(
        home.join("config.json"),
        json!({
            "server": {"host": "127.0.0.1", "port": 8765, "open_browser": false},
            "auth": {"token_file": "runtime/token"},
            "folders": [],
            "plugins": {"entries": {"film-suite": {"settings": {
                "comfy_url": comfy_url,
                "comfy_root": "",
                "comfy_models": "",
                "unload_after_minutes": 10
            }}}}
        })
        .to_string(),
    )
    .unwrap();
}

fn state(home: &Path, comfy: &str) -> Arc<AppState> {
    write_config(home, comfy);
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

async fn post_json(app: &axum::Router, cookie: &str, uri: &str, body: Value) -> Value {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap()
}

struct Fixture {
    home: tempfile::TempDir,
    _projects: tempfile::TempDir,
    folder: PathBuf,
    project_id: String,
}

fn project_fixture(name: &str) -> Fixture {
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let folder = projects.path().join(name);
    std::fs::create_dir_all(&folder).unwrap();
    let created = cineo_store::project::create_project(home.path(), &folder, name).unwrap();
    Fixture {
        home,
        _projects: projects,
        folder,
        project_id: created.project_id,
    }
}

/// One ready Contract-4 row whose published file is `bytes`; returns its id and path.
fn publish_take(fixture: &Fixture, target_id: &str, bytes: &[u8]) -> (String, PathBuf) {
    let media = fixture.folder.join("media");
    std::fs::create_dir_all(&media).unwrap();
    let slug = uuid::Uuid::new_v4().simple().to_string();
    let destination = media.join(format!("take-{slug}.mp4"));
    let client_request_id = format!("seed:{slug}");
    let request = json!({
        "schema": "studio.generation-request/1",
        "client_request_id": client_request_id,
        "provider_id": "comfyui-local",
        "target_id": target_id,
        "args": {"prompt": "a take"},
        "project_id": fixture.project_id
    });
    let insert = cineo_generation::PendingComfyJobInsert {
        project_id: Some(fixture.project_id.clone()),
        target_id: target_id.to_string(),
        client_request_id: client_request_id.clone(),
        requested_basename: "take.mp4".to_string(),
        destination: destination.clone(),
        request,
    };
    let row = cineo_generation::insert_pending_comfy_job(fixture.home.path(), &insert).unwrap();
    cineo_generation::bind_comfy_job(fixture.home.path(), &row.studio_job_id, "prompt-seed")
        .unwrap();
    cineo_generation::publish_job(fixture.home.path(), &row.studio_job_id, bytes, &destination)
        .unwrap();
    (row.studio_job_id, destination)
}

fn write_sidecar(video: &Path, facts: Value) {
    let mut metadata = serde_json::Map::new();
    metadata.insert("format".to_string(), json!("mctx_v1"));
    for (key, value) in facts.as_object().unwrap() {
        metadata.insert(key.clone(), value.clone());
    }
    let header = json!({"__metadata__": metadata}).to_string();
    let mut bytes = (header.len() as u64).to_le_bytes().to_vec();
    bytes.extend(header.as_bytes());
    let sidecar = cineo_generation::mctx::sidecar_path(video);
    std::fs::write(sidecar, bytes).unwrap();
}

fn sidecar_facts(video: &Path) -> Value {
    let bytes = std::fs::read(video).unwrap();
    json!({
        "self_id": hex::encode(Sha256::digest(bytes)),
        "width": "960",
        "height": "544",
        "delivered_frames": "107",
        "pinned_head_frames": "0",
        "pinned_tail_frames": "0",
        "raw_frames": "107",
        "relation": "root"
    })
}

fn tiny_video(path: &Path) -> bool {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::process::Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=96x64:rate=12:duration=0.5",
            "-pix_fmt",
            "yuv420p",
            "-y",
            path.to_str().unwrap(),
        ])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[tokio::test]
async fn h3_controls_answer_the_descriptor_and_the_curve_with_a_closed_engine() {
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path(), "http://127.0.0.1:1");
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let value = post_json(&app, &cookie, "/api/generation/h3/controls", json!({})).await;
    let expected: Value = serde_json::from_str(include_str!("fixtures/h3-controls.json")).unwrap();
    assert_eq!(value, expected);
    assert_eq!(value["schema"], "studio.h3-controls/1");
    assert_eq!(value["engine"], "unchecked");
    assert_eq!(
        value["targets"],
        json!(["minimax-h3-frames-v1", "minimax-h3-references-v1"])
    );
    let controls = value["controls"].as_array().unwrap();
    assert_eq!(controls.len(), 13);
    assert_eq!(controls[0]["id"], "turbo");
    assert_eq!(controls[0]["state"], "unchecked");
    assert_eq!(controls[0]["proof"], "rendered");
    assert_eq!(controls[2]["id"], "recipe");
    assert_eq!(controls[2]["options"][1]["evidence"]["state"], "rendered");
    assert_eq!(
        controls[2]["options"][1]["evidence"]["prompt_id"],
        "9c43db86-7078-40cc-9e3e-209c2bc92039"
    );
    assert_eq!(value["count"]["proof"], "rendered");
    assert_eq!(value["count"]["max"], 8);

    let value = post_json(
        &app,
        &cookie,
        "/api/generation/h3/controls",
        json!({"steps": 8, "scheduler": "simple"}),
    )
    .await;
    assert_eq!(
        value["curve"]["sigmas"],
        json!([1.0, 0.988235, 0.972973, 0.952381, 0.923077, 0.878049, 0.8, 0.631579, 0.0])
    );
    assert_eq!(value["curve"]["sigma_shift_video"], 12.0);

    let value = post_json(
        &app,
        &cookie,
        "/api/generation/h3/controls",
        json!({"steps": 8}),
    )
    .await;
    assert_eq!(value["reason_code"], "invalid_request");

    let value = post_json(
        &app,
        &cookie,
        "/api/generation/h3/controls",
        json!({"target_id": "minimax-h3-t2v"}),
    )
    .await;
    assert_eq!(value["reason_code"], "invalid_request");
}

#[tokio::test]
async fn generation_health_is_finite_with_a_closed_engine() {
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path(), "http://127.0.0.1:1");
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let value = post_json(
        &app,
        &cookie,
        "/api/generation/health",
        json!({"provider_id": "comfyui-local", "target_id": "minimax-h3-t2v"}),
    )
    .await;
    assert_eq!(value["state"], "unreachable");
    assert_eq!(value["reason_code"], "unreachable");
    assert_eq!(value["inference_tested"], false);
    assert_eq!(value["checks"]["reachable"], false);
    assert_eq!(value["checks"]["workflow_integrity"], false);
    assert_eq!(value["engine"]["reachable"], false);
    assert_eq!(value["engine"]["address"], "127.0.0.1:1");
    assert_eq!(value["reason"], "No ComfyUI answers at 127.0.0.1:1");

    for target in ["minimax-h3-finish-v1", "relayvsr-video-upscale-v1"] {
        let value = post_json(
            &app,
            &cookie,
            "/api/generation/health",
            json!({"provider_id": "comfyui-local", "target_id": target}),
        )
        .await;
        assert_eq!(value["state"], "unreachable", "{target}");
        assert_eq!(value["target_id"], target);
    }

    let value = post_json(
        &app,
        &cookie,
        "/api/generation/health",
        json!({"provider_id": "comfyui-local", "target_id": "not-a-target"}),
    )
    .await;
    assert_eq!(
        value["error"],
        "invalid_request: Generation request is invalid"
    );

    let value = post_json(
        &app,
        &cookie,
        "/api/generation/health",
        json!({"provider_id": "gmi-cloud", "target_id": "wan-3.0"}),
    )
    .await;
    assert_eq!(value["reason_code"], "paid_target_not_offered");
    assert_eq!(value["error"], "Paid models are not offered.");

    let value = post_json(
        &app,
        &cookie,
        "/api/generation/health",
        json!({"provider_id": "comfyui-local", "target_id": "anima-turbo-create-v1"}),
    )
    .await;
    assert_eq!(value["schema"], "studio.image-target-readiness/1");
    assert_eq!(value["state"], "unreachable");
    assert_eq!(value["ready"], false);
}

#[tokio::test]
async fn take_finish_refuses_foreign_takes_and_fails_finite_when_the_engine_is_down() {
    let fixture = project_fixture("Finish film");
    let other = project_fixture("Other film");
    let (take, path) = publish_take(&fixture, "minimax-h3-t2v", b"video bytes");
    write_sidecar(&path, sidecar_facts(&path));
    let (foreign_take, foreign_path) = publish_take(&other, "minimax-h3-t2v", b"other video");
    write_sidecar(&foreign_path, sidecar_facts(&foreign_path));

    let state = state(fixture.home.path(), "http://127.0.0.1:1");
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let body = json!({
        "client_request_id": "finish-1",
        "studio_job_id": take,
        "upscale": true,
        "rife": false,
        "project_id": fixture.project_id,
        "project_ref": {"project_id": fixture.project_id, "directory": fixture.folder.to_string_lossy()}
    });

    let value = post_json(&app, &cookie, "/api/generation/take/finish", body.clone()).await;
    assert_eq!(value["reason_code"], "unreachable");
    assert_eq!(value["reason_text"], "Provider unavailable");
    assert_eq!(value["details"]["status"], "failed");
    assert!(value["details"]["id"]
        .as_str()
        .unwrap()
        .starts_with("studio:"));
    let job_id = value["details"]["id"].as_str().unwrap().to_string();

    let retried = post_json(&app, &cookie, "/api/generation/take/finish", body).await;
    assert_eq!(retried["details"]["id"], job_id);
    assert_eq!(retried["details"]["status"], "failed");

    let value = post_json(
        &app,
        &cookie,
        "/api/generation/take/finish",
        json!({
            "client_request_id": "finish-off",
            "studio_job_id": take,
            "upscale": false,
            "rife": false,
            "project_id": fixture.project_id,
            "project_ref": {"project_id": fixture.project_id, "directory": fixture.folder.to_string_lossy()}
        }),
    )
    .await;
    assert_eq!(value["reason_code"], "invalid_request");
    assert_eq!(
        value["error"],
        "Generation submission failed: Generation request is invalid"
    );

    let value = post_json(
        &app,
        &cookie,
        "/api/generation/take/finish",
        json!({
            "client_request_id": "finish-foreign",
            "studio_job_id": foreign_take,
            "upscale": true,
            "rife": false,
            "project_id": fixture.project_id,
            "project_ref": {"project_id": fixture.project_id, "directory": fixture.folder.to_string_lossy()}
        }),
    )
    .await;
    assert_eq!(value["reason_code"], "invalid_request");
    assert_eq!(
        value["error"],
        "Generation submission failed: Generation request is invalid"
    );

    let (missing_sidecar, _) = publish_take(&fixture, "minimax-h3-t2v", b"no sidecar");
    let value = post_json(
        &app,
        &cookie,
        "/api/generation/take/finish",
        json!({
            "client_request_id": "finish-noside",
            "studio_job_id": missing_sidecar,
            "upscale": true,
            "rife": false,
            "project_id": fixture.project_id,
            "project_ref": {"project_id": fixture.project_id, "directory": fixture.folder.to_string_lossy()}
        }),
    )
    .await;
    assert_eq!(value["reason_code"], "payload_invalid");
    assert_eq!(
        value["error"],
        "Generation submission failed: Some settings are missing or not valid"
    );
}

#[tokio::test]
async fn take_upscale_validates_and_fails_finite_when_the_engine_is_down() {
    let fixture = project_fixture("Upscale film");
    let other = project_fixture("Other upscale film");
    let probe = fixture.folder.join("probe.mp4");
    if !tiny_video(&probe) {
        return;
    }
    let bytes = std::fs::read(&probe).unwrap();
    let (take, _) = publish_take(&fixture, "minimax-h3-t2v", &bytes);
    let (other_take, _) = publish_take(&other, "minimax-h3-t2v", &bytes);

    let state = state(fixture.home.path(), "http://127.0.0.1:1");
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let project_ref = json!({
        "project_id": fixture.project_id,
        "directory": fixture.folder.to_string_lossy()
    });

    let value = post_json(
        &app,
        &cookie,
        "/api/generation/take/upscale",
        json!({
            "client_request_id": "upscale-1",
            "studio_job_id": take,
            "model": "x2",
            "project_id": fixture.project_id,
            "project_ref": project_ref
        }),
    )
    .await;
    assert_eq!(value["reason_code"], "unreachable");
    assert_eq!(value["reason_text"], "Provider unavailable");
    assert_eq!(value["details"]["status"], "failed");
    assert_eq!(value["details"]["target_id"], "relayvsr-video-upscale-v1");

    let value = post_json(
        &app,
        &cookie,
        "/api/generation/take/upscale",
        json!({
            "client_request_id": "upscale-bad",
            "studio_job_id": take,
            "size": "custom",
            "project_id": fixture.project_id,
            "project_ref": project_ref
        }),
    )
    .await;
    assert_eq!(value["reason_code"], "invalid_request");
    assert_eq!(
        value["error"],
        "Generation submission failed: a custom size needs width and height"
    );

    let value = post_json(
        &app,
        &cookie,
        "/api/generation/take/upscale",
        json!({
            "client_request_id": "upscale-foreign",
            "studio_job_id": other_take,
            "project_id": fixture.project_id,
            "project_ref": project_ref
        }),
    )
    .await;
    assert_eq!(value["reason_code"], "invalid_request");
    assert_eq!(
        value["error"],
        "Generation submission failed: That take is not a finished take of this project on this machine"
    );
}

// --- a tiny ComfyUI that answers the pinned static checks ---------------------------------------

fn synth_spec(entry: &Value) -> Value {
    let kind = entry
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("STRING");
    let options = entry.get("options").and_then(Value::as_array).cloned();
    if let Some(options) = options {
        return if kind == "COMFY_DYNAMICCOMBO_V3" {
            json!([kind, {"options": options}])
        } else {
            json!(["COMBO", {"options": options}])
        };
    }
    if let Some(covers) = entry.get("covers").and_then(Value::as_array) {
        return json!([kind, {"min": covers[0], "max": covers[1]}]);
    }
    json!([kind])
}

fn class_info(manifest: &Value, class_type: &str) -> Value {
    let mut required = Map::new();
    if let Some(record) = manifest["schema_fingerprint"]["nodes"].get(class_type) {
        for (name, entry) in record.as_object().unwrap() {
            if entry.get("ignored").and_then(Value::as_bool) == Some(true)
                || entry.get("within").is_some()
            {
                continue;
            }
            required.insert(name.clone(), synth_spec(entry));
        }
    }
    json!({class_type: {"input": {"required": required}, "output": []}})
}

fn model_files(manifest: &Value, folder: &str) -> Vec<String> {
    manifest["models"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, model)| model.get("folder").and_then(Value::as_str) == Some(folder))
        .filter_map(|(_, model)| model.get("filename").and_then(Value::as_str))
        .map(ToString::to_string)
        .collect()
}

fn multipart_field(body: &[u8], name: &str) -> Option<String> {
    let text = String::from_utf8_lossy(body);
    let marker = format!("name=\"{name}\"");
    let start = text.find(&marker)? + marker.len();
    let rest = &text[start..];
    let start = rest.find("\r\n\r\n")? + 4;
    let rest = &rest[start..];
    let end = rest.find("\r\n").unwrap_or(rest.len());
    Some(rest[..end].to_string())
}

fn multipart_filename(body: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(body);
    let start = text.find("filename=\"")? + 10;
    let rest = &text[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

async fn mock_engine(manifest: Value) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let manifest = manifest.clone();
            tokio::spawn(async move {
                let mut buffer = Vec::new();
                let mut chunk = [0_u8; 8192];
                let mut header_end = None;
                loop {
                    let read = socket.read(&mut chunk).await.unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                    if header_end.is_none() {
                        if let Some(index) =
                            buffer.windows(4).position(|window| window == b"\r\n\r\n")
                        {
                            header_end = Some(index + 4);
                        }
                    }
                    let Some(end) = header_end else {
                        continue;
                    };
                    let head = String::from_utf8_lossy(&buffer[..end]);
                    let length = head
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            (name.eq_ignore_ascii_case("content-length"))
                                .then(|| value.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if buffer.len() >= end + length {
                        break;
                    }
                }
                let end = header_end.unwrap_or(0);
                let head = String::from_utf8_lossy(&buffer[..end]).to_string();
                let body = buffer[end..].to_vec();
                let path = head
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (status, answer) = if path == "/system_stats" {
                    let compatibility = manifest["runtime_compatibility"].clone();
                    let listed = |key: &str| {
                        compatibility
                            .get(key)
                            .and_then(Value::as_array)
                            .and_then(|values| values.first())
                            .cloned()
                            .unwrap_or_else(|| json!("1.0.0"))
                    };
                    (
                        "200 OK",
                        json!({"system": {
                            "comfyui_version": listed("comfyui_versions"),
                            "required_frontend_version": listed("frontend_versions"),
                            "installed_templates_version": listed("workflow_templates_versions"),
                            "required_templates_version": listed("workflow_templates_versions"),
                            "ram_free": 64_i64 * 1024 * 1024 * 1024
                        }}),
                    )
                } else if let Some(class_type) = path.strip_prefix("/object_info/") {
                    ("200 OK", class_info(&manifest, class_type))
                } else if let Some(folder) = path.strip_prefix("/models/") {
                    ("200 OK", json!(model_files(&manifest, folder)))
                } else if path == "/upload/image" {
                    (
                        "200 OK",
                        json!({
                            "name": multipart_filename(&body).unwrap_or_default(),
                            "subfolder": multipart_field(&body, "subfolder").unwrap_or_default(),
                            "type": multipart_field(&body, "type").unwrap_or_default()
                        }),
                    )
                } else if path == "/prompt" {
                    ("200 OK", json!({"prompt_id": "prompt-1"}))
                } else {
                    ("404 Not Found", json!({"error": "not found"}))
                };
                let payload = answer.to_string();
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            });
        }
    });
    format!("http://{address}")
}

fn repo_manifest(target: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../core/dashboard/workflows")
        .join(target)
        .join("manifest.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[tokio::test]
async fn take_finish_and_upscale_submit_through_a_mock_engine() {
    let fixture = project_fixture("Engine film");
    let (take, path) = publish_take(&fixture, "minimax-h3-t2v", b"video bytes");
    write_sidecar(&path, sidecar_facts(&path));
    let probe = fixture.folder.join("probe.mp4");
    if !tiny_video(&probe) {
        return;
    }
    let bytes = std::fs::read(&probe).unwrap();
    let (upscale_take, _) = publish_take(&fixture, "minimax-h3-t2v", &bytes);

    let finish_origin = mock_engine(repo_manifest("minimax-h3-finish-v1")).await;
    let upscale_origin = mock_engine(repo_manifest("relayvsr-video-upscale-v1")).await;

    write_config(fixture.home.path(), &finish_origin);
    let finish_state = state(fixture.home.path(), &finish_origin);
    let finish_app = build_app(finish_state.clone());
    let finish_cookie = cookie(&finish_app, &finish_state).await;
    let value = post_json(
        &finish_app,
        &finish_cookie,
        "/api/generation/take/finish",
        json!({
            "client_request_id": "finish-engine",
            "studio_job_id": take,
            "upscale": true,
            "rife": true,
            "project_id": fixture.project_id,
            "project_ref": {"project_id": fixture.project_id, "directory": fixture.folder.to_string_lossy()}
        }),
    )
    .await;
    assert_eq!(value["details"]["status"], "queued", "{value}");
    assert_eq!(value["details"]["provider_job_id"], "prompt-1");
    assert_eq!(value["details"]["target_id"], "minimax-h3-finish-v1");
    assert_eq!(value["details"]["finish"]["relation"], "finishes");
    assert_eq!(value["details"]["finish"]["fps"], 48.0);
    assert_eq!(value["details"]["finish"]["source_frames"], 107);
    assert_eq!(value["details"]["effective_frames"], 213);
    let facts = cineo_generation::take_facts::public_take_facts(
        fixture.home.path(),
        value["details"]["id"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(facts["finish"]["relation"], "finishes");
    assert_eq!(facts["finish"]["source_job"], take);

    write_config(fixture.home.path(), &upscale_origin);
    let upscale_state = state(fixture.home.path(), &upscale_origin);
    let upscale_app = build_app(upscale_state.clone());
    let upscale_cookie = cookie(&upscale_app, &upscale_state).await;
    let value = post_json(
        &upscale_app,
        &upscale_cookie,
        "/api/generation/take/upscale",
        json!({
            "client_request_id": "upscale-engine",
            "studio_job_id": upscale_take,
            "model": "x2",
            "size": "native",
            "project_id": fixture.project_id,
            "project_ref": {"project_id": fixture.project_id, "directory": fixture.folder.to_string_lossy()}
        }),
    )
    .await;
    assert_eq!(value["details"]["status"], "queued", "{value}");
    assert_eq!(value["details"]["provider_job_id"], "prompt-1");
    assert_eq!(value["details"]["upscale"]["relation"], "upscales");
    assert_eq!(value["details"]["upscale"]["source_job"], upscale_take);
    assert_eq!(
        value["details"]["upscale"]["canvas"],
        json!({"width": 192, "height": 128})
    );
    let remembered =
        std::fs::read_to_string(fixture.folder.join("state/video-upscale.json")).unwrap();
    assert!(remembered.contains("\"model\": \"x2\""));
}
