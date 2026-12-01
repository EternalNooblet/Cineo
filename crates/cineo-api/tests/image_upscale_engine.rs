use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use cineo_api::{build_app, AppState};
use cineo_store::{Config, Layout};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt;

#[derive(Clone, Copy, PartialEq)]
enum HistoryMode {
    Success,
    ExecutionError,
    OutOfMemory,
    Missing,
}

#[derive(Clone, Copy, PartialEq)]
enum QueueMode {
    Running,
    Pending,
    Missing,
}

#[derive(Clone)]
struct Scenario {
    missing_classes: Vec<&'static str>,
    prompt_node_error: bool,
    upload_ok: bool,
    history: HistoryMode,
    queue: QueueMode,
    output_png: Vec<u8>,
}

impl Default for Scenario {
    fn default() -> Self {
        Self {
            missing_classes: Vec::new(),
            prompt_node_error: false,
            upload_ok: true,
            history: HistoryMode::Success,
            queue: QueueMode::Missing,
            output_png: picture(64),
        }
    }
}

#[derive(Default)]
struct Captured {
    prompts: Vec<Value>,
    uploads: Vec<String>,
    object_info_calls: usize,
    history_calls: usize,
    queue_calls: usize,
    view_calls: usize,
}

struct MockEngine {
    origin: String,
    captured: Arc<Mutex<Captured>>,
    views: Arc<AtomicUsize>,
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

fn class_info(class_type: &str, missing: &[&str]) -> Value {
    if missing.contains(&class_type) {
        return json!({});
    }
    match class_type {
        "UNETLoader" => json!({
            "UNETLoader": {"input": {"required": {
                "unet_name": [["seedvr2_7b_int8_convrot.safetensors", "other.safetensors"]]
            }}}
        }),
        "VAELoader" => json!({
            "VAELoader": {"input": {"required": {
                "vae_name": [["seedvr2_ema_vae_fp16.safetensors", "other.safetensors"]]
            }}}
        }),
        other => json!({other: {"input": {"required": {}}}}),
    }
}

async fn start(scenario: Scenario) -> MockEngine {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let captured = Arc::new(Mutex::new(Captured::default()));
    let views = Arc::new(AtomicUsize::new(0));
    let server_captured = captured.clone();
    let server_views = views.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let scenario = scenario.clone();
            let captured = server_captured.clone();
            let views = server_views.clone();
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
                        header_end = buffer
                            .windows(4)
                            .position(|window| window == b"\r\n\r\n")
                            .map(|index| index + 4);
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
                let mut request = head.lines().next().unwrap_or("").split_whitespace();
                let _method = request.next().unwrap_or("GET");
                let path = request.next().unwrap_or("/").to_string();
                let path = path.split('?').next().unwrap_or("/").to_string();
                let mut status = "200 OK".to_string();
                let mut payload: Vec<u8>;
                let mut content_type = "application/json".to_string();
                if let Some(class_type) = path.strip_prefix("/object_info/") {
                    captured.lock().unwrap().object_info_calls += 1;
                    payload = class_info(class_type, &scenario.missing_classes)
                        .to_string()
                        .into_bytes();
                } else if path == "/upload/image" {
                    let filename = multipart_filename(&body).unwrap_or_default();
                    let field = multipart_field(&body, "type").unwrap_or_default();
                    if !scenario.upload_ok {
                        payload = json!({
                            "name": "not-the-picture.png",
                            "subfolder": "",
                            "type": "temp"
                        })
                        .to_string()
                        .into_bytes();
                    } else if field == "temp" {
                        captured.lock().unwrap().uploads.push(filename.clone());
                        payload = json!({
                            "name": filename,
                            "subfolder": multipart_field(&body, "subfolder").unwrap_or_default(),
                            "type": "temp"
                        })
                        .to_string()
                        .into_bytes();
                    } else {
                        status = "500 Internal Server Error".to_string();
                        payload = json!({"error": "upload failed"}).to_string().into_bytes();
                    }
                } else if path == "/prompt" {
                    let prompt: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    captured.lock().unwrap().prompts.push(prompt);
                    if scenario.prompt_node_error {
                        payload = json!({"node_errors": {"8": {"errors": []}}})
                            .to_string()
                            .into_bytes();
                    } else {
                        payload = json!({"prompt_id": "prompt-upscale-1"})
                            .to_string()
                            .into_bytes();
                    }
                } else if path.starts_with("/history/") {
                    captured.lock().unwrap().history_calls += 1;
                    let prompt_id = path.strip_prefix("/history/").unwrap_or_default();
                    let entry = match scenario.history {
                        HistoryMode::Success => Some(json!({
                            "status": {"status_str": "success", "completed": true},
                            "outputs": {"11": {"images": [
                                {"filename": "upscaled.png", "subfolder": "", "type": "temp"}
                            ]}}
                        })),
                        HistoryMode::ExecutionError => Some(json!({
                            "status": {
                                "status_str": "error",
                                "completed": true,
                                "messages": [["execution_error", {
                                    "exception_type": "RuntimeError",
                                    "exception_message": "node exploded"
                                }]]
                            }
                        })),
                        HistoryMode::OutOfMemory => Some(json!({
                            "status": {
                                "status_str": "error",
                                "completed": true,
                                "messages": [["execution_error", {
                                    "exception_type": "torch.OutOfMemoryError",
                                    "exception_message": "CUDA out of memory"
                                }]]
                            }
                        })),
                        HistoryMode::Missing => None,
                    };
                    payload = match entry {
                        Some(entry) => json!({prompt_id: entry}).to_string().into_bytes(),
                        None => json!({}).to_string().into_bytes(),
                    };
                } else if path == "/queue" {
                    captured.lock().unwrap().queue_calls += 1;
                    let (running, pending) = match scenario.queue {
                        QueueMode::Running => {
                            (json!([[0, "prompt-upscale-1", {}, {}, []]]), json!([]))
                        }
                        QueueMode::Pending => {
                            (json!([]), json!([[0, "prompt-upscale-1", {}, {}, []]]))
                        }
                        QueueMode::Missing => (json!([]), json!([])),
                    };
                    payload = json!({
                        "queue_running": running,
                        "queue_pending": pending
                    })
                    .to_string()
                    .into_bytes();
                } else if path == "/view" {
                    captured.lock().unwrap().view_calls += 1;
                    views.fetch_add(1, Ordering::SeqCst);
                    content_type = "image/png".to_string();
                    payload = scenario.output_png.clone();
                } else {
                    status = "404 Not Found".to_string();
                    payload = json!({"error": "not found"}).to_string().into_bytes();
                }
                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                let mut response = header.into_bytes();
                response.append(&mut payload);
                let _ = socket.write_all(&response).await;
            });
        }
    });
    MockEngine {
        origin: format!("http://{address}"),
        captured,
        views,
    }
}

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

async fn post(app: &axum::Router, cookie: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::HOST, "127.0.0.1:8765")
        .header(header::COOKIE, cookie)
        .header("x-cineo-csrf", "1")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

async fn get(app: &axum::Router, cookie: &str, uri: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("GET")
        .uri(uri)
        .header(header::HOST, "127.0.0.1:8765")
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

fn setup(home: &std::path::Path) -> (String, String, String) {
    let projects = tempfile::tempdir().unwrap().keep();
    let folder = projects.join("Upscale jobs");
    std::fs::create_dir_all(&folder).unwrap();
    let created = cineo_store::project::create_project(home, &folder, "Upscale jobs").unwrap();
    let owner_scope = format!("film_owner:{}", created.project_id);
    let (job, _) = cineo_media::import_image(
        home,
        &owner_scope,
        "imgop_0123456789abcdef0123456789abcdef",
        &picture(32),
        "picture.png",
    )
    .unwrap();
    (owner_scope, job.image_producer_job_id, job.picture_sha256)
}

fn upscale_body(owner_scope: &str, operation_id: &str, source_job_id: &str, extra: Value) -> Value {
    let mut body = json!({
        "schema": "studio.image-upscale-request/1",
        "owner_scope": owner_scope,
        "operation_id": operation_id,
        "source": {"image_producer_job_id": source_job_id}
    });
    if let Some(object) = extra.as_object() {
        for (key, value) in object {
            body[key] = value.clone();
        }
    }
    body
}

fn key_for(owner_scope: &str, operation_id: &str) -> String {
    format!(
        "imgop_{}",
        &hex::encode(Sha256::digest(
            format!("upscale:{owner_scope}:{operation_id}").as_bytes()
        ))[..32]
    )
}

async fn status(
    app: &axum::Router,
    cookie: &str,
    owner_scope: &str,
    job_id: &str,
) -> (StatusCode, Value) {
    post(
        app,
        cookie,
        "/api/projects/image-producer/status",
        json!({
            "schema": "studio.image-producer-operation/1",
            "kind": "image_producer_status",
            "owner_scope": owner_scope,
            "image_producer_job_id": job_id
        }),
    )
    .await
}

#[tokio::test]
async fn upscale_submits_the_seedvr2_graph_publishes_and_replays() {
    let engine = start(Scenario::default()).await;
    let home = tempfile::tempdir().unwrap();
    let (owner_scope, source_job_id, source_sha) = setup(home.path());
    let state = state(home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let operation_id = "imgop_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let body = upscale_body(
        &owner_scope,
        operation_id,
        &source_job_id,
        json!({"factor": 2}),
    );

    let (status_code, answer) = post(&app, &cookie, "/api/image/upscale", body.clone()).await;
    assert_eq!(status_code, StatusCode::OK, "{answer}");
    assert_eq!(answer["schema"], "studio.image-upscale-operation/1");
    assert_eq!(answer["kind"], "image_upscale_status");
    assert_eq!(answer["owner_scope"], owner_scope);
    assert_eq!(answer["operation_id"], operation_id);
    assert_eq!(answer["state"], "queued");
    assert_eq!(answer["replayed"], false);
    assert_eq!(answer["source"]["image_producer_job_id"], source_job_id);
    assert_eq!(answer["source"]["sha256"], source_sha);
    assert_eq!(answer["width"], 64);
    assert_eq!(answer["height"], 64);
    assert_eq!(answer["upscale"]["operation"], "upscale");
    assert_eq!(answer["upscale"]["model"], "SeedVR2 7B");
    assert_eq!(
        answer["upscale"]["model_file"],
        "seedvr2_7b_int8_convrot.safetensors"
    );
    assert_eq!(
        answer["upscale"]["vae_file"],
        "seedvr2_ema_vae_fp16.safetensors"
    );
    assert_eq!(answer["upscale"]["label"], "Upscale 2x");
    assert_eq!(answer["upscale"]["mode"], "factor");
    assert_eq!(answer["upscale"]["factor"], 2);
    assert_eq!(answer["upscale"]["long_edge"], Value::Null);
    assert_eq!(answer["upscale"]["tile_size"], 512);
    assert_eq!(answer["upscale"]["tile_overlap"], 128);
    assert_eq!(answer["upscale"]["color_correction"], "lab");
    assert_eq!(answer["upscale"]["seed"], 42);
    assert_eq!(answer["upscale"]["parent_sha256"], source_sha);
    assert_eq!(answer["upscale"]["parent_job_id"], source_job_id);
    assert_eq!(answer["upscale"]["source_size"], json!([32, 32]));
    assert_eq!(answer["history"]["label"], "Upscale 2x · SeedVR2 7B");
    assert_eq!(answer["history"]["kind"], "upscale");
    assert_eq!(answer["history"]["parent_sha256"], source_sha);
    assert_eq!(
        answer["poll"],
        json!({"route": "/projects/image-producer/status", "job_key": "image_producer_job_id"})
    );
    let job_id = answer["image_producer_job_id"]
        .as_str()
        .unwrap()
        .to_string();
    let key = key_for(&owner_scope, operation_id);
    assert_eq!(
        answer["upscale"]["label"], "Upscale 2x",
        "the history row carries the recipe label"
    );

    let prompt = {
        let captured = engine.captured.lock().unwrap();
        assert_eq!(captured.prompts.len(), 1);
        assert_eq!(captured.uploads.len(), 1);
        captured.prompts[0].clone()
    };
    assert_eq!(prompt["client_id"], key);
    assert_eq!(
        prompt["extra_data"]["studio"]["provider_id"],
        "local-comfyui"
    );
    assert_eq!(
        prompt["extra_data"]["studio"]["image_producer_job_id"],
        job_id
    );
    assert_eq!(prompt["extra_data"]["studio"]["client_request_id"], key);
    assert_eq!(
        prompt["extra_data"]["studio"]["target_id"],
        "filmsuite-seedvr2-upscale-v1"
    );
    assert_eq!(
        prompt["extra_data"]["studio"]["capability_manifest_sha256"],
        "fcdc407a4b006c1be38cb322da08c33b0ccbd7315b24ecad41c0870184d0c250"
    );
    assert_eq!(
        prompt["extra_data"]["studio"]["api_graph_sha256"],
        "05f4c87de9cb012b2f9ec694e88b2590dfe07aecd114016ffcd28b88d2e45e4b"
    );
    let graph = &prompt["prompt"];
    assert_eq!(
        graph["1"]["inputs"]["image"],
        format!("filmsuite-upscale-{}.png [temp]", &source_sha[..32])
    );
    assert_eq!(graph["2"]["inputs"]["resize_type"], "scale by multiplier");
    assert_eq!(graph["2"]["inputs"]["resize_type.multiplier"], 2.0);
    assert_eq!(graph["2"]["inputs"]["scale_method"], "lanczos");
    assert_eq!(
        graph["4"]["inputs"]["unet_name"],
        "seedvr2_7b_int8_convrot.safetensors"
    );
    assert_eq!(
        graph["5"]["inputs"]["vae_name"],
        "seedvr2_ema_vae_fp16.safetensors"
    );
    assert_eq!(graph["8"]["inputs"]["seed"], 42);
    assert_eq!(graph["8"]["inputs"]["steps"], 1);
    assert_eq!(graph["8"]["inputs"]["sampler_name"], "euler");
    assert_eq!(graph["10"]["inputs"]["color_correction_method"], "lab");
    assert_eq!(graph["11"]["class_type"], "PreviewImage");

    let row = cineo_generation::read_image_job(home.path(), &job_id).unwrap();
    assert_eq!(row["state"], "queued");
    assert_eq!(row["idempotency_key"], key);
    assert_eq!(row["client_request_id"], key);
    assert_eq!(row["provider"]["target_id"], "filmsuite-seedvr2-upscale-v1");
    assert_eq!(row["request_snapshot"]["operation"], "upscale");
    assert_eq!(
        row["request_snapshot"]["effective_input"]["upscale"]["factor"],
        2
    );
    assert_eq!(
        row["request_snapshot"]["effective_input"]["upscale"]["source_job_id"],
        source_job_id
    );
    assert_eq!(
        row["request_snapshot"]["context_basis"]["basis_kind"],
        "draft"
    );
    assert_eq!(
        row["request_snapshot"]["context_basis"]["basis_content_sha256"]
            .as_str()
            .unwrap()
            .len(),
        64
    );
    assert_eq!(row["attach_policy"]["mode"], "current");
    assert_eq!(engine.captured.lock().unwrap().object_info_calls, 11);
    let (status_code, capabilities) = get(&app, &cookie, "/api/image/upscale/capabilities").await;
    assert_eq!(status_code, StatusCode::OK, "{capabilities}");
    assert_eq!(capabilities["available"], true);
    assert_eq!(capabilities["health"]["state"], "ready_static");
    let (status_code, capabilities) = get(&app, &cookie, "/api/image/upscale/capabilities").await;
    assert_eq!(status_code, StatusCode::OK, "{capabilities}");
    assert_eq!(
        engine.captured.lock().unwrap().object_info_calls,
        11,
        "the 120 s ready probe answers the capabilities route too"
    );

    let (status_code, answer) = status(&app, &cookie, &owner_scope, &job_id).await;
    assert_eq!(status_code, StatusCode::OK, "{answer}");
    assert_eq!(answer["state"], "published");
    assert_eq!(answer["picture"], "available");
    assert_eq!(engine.views.load(Ordering::SeqCst), 1);
    let row = cineo_generation::read_image_job(home.path(), &job_id).unwrap();
    let output_sha = hex::encode(Sha256::digest(&Scenario::default().output_png));
    assert_eq!(row["state"], "published");
    assert_eq!(row["artifact"]["artifact_sha256"], output_sha);
    assert_eq!(row["artifact"]["width"], 64);
    assert_eq!(row["artifact"]["height"], 64);
    assert_eq!(
        row["publication_path"],
        format!("materials/{output_sha}.png")
    );
    assert_eq!(
        row["result_evidence"]["capability_manifest_sha256"],
        "fcdc407a4b006c1be38cb322da08c33b0ccbd7315b24ecad41c0870184d0c250"
    );
    assert_eq!(
        row["result_evidence"]["api_graph_sha256"],
        "05f4c87de9cb012b2f9ec694e88b2590dfe07aecd114016ffcd28b88d2e45e4b"
    );
    assert_eq!(
        cineo_media::read_picture(home.path(), &job_id).unwrap(),
        Scenario::default().output_png
    );

    let (status_code, replay) = post(&app, &cookie, "/api/image/upscale", body).await;
    assert_eq!(status_code, StatusCode::OK, "{replay}");
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["state"], "published");
    assert_eq!(replay["image_producer_job_id"], job_id);
    assert_eq!(replay["history"]["label"], "Upscale 2x · SeedVR2 7B");
    assert_eq!(engine.captured.lock().unwrap().prompts.len(), 1);
    assert_eq!(engine.captured.lock().unwrap().uploads.len(), 1);

    let (status_code, conflict) = post(
        &app,
        &cookie,
        "/api/image/upscale",
        upscale_body(
            &owner_scope,
            operation_id,
            &source_job_id,
            json!({"factor": 4}),
        ),
    )
    .await;
    assert_eq!(status_code, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(conflict["error"]["code"], "idempotency_conflict");
    assert_eq!(
        conflict["error"]["message"],
        "This operation id was already used for another upscale"
    );
    assert_eq!(engine.captured.lock().unwrap().prompts.len(), 1);
}

#[tokio::test]
async fn upscale_factor_four_and_long_edge_submit_the_pinned_modes() {
    let engine = start(Scenario::default()).await;
    let home = tempfile::tempdir().unwrap();
    let (owner_scope, source_job_id, _) = setup(home.path());
    let state = state(home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let (status_code, answer) = post(
        &app,
        &cookie,
        "/api/image/upscale",
        upscale_body(
            &owner_scope,
            "imgop_eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
            &source_job_id,
            json!({"factor": 4}),
        ),
    )
    .await;
    assert_eq!(status_code, StatusCode::OK, "{answer}");
    assert_eq!(answer["width"], 128);
    assert_eq!(answer["height"], 128);
    assert_eq!(answer["upscale"]["factor"], 4);
    assert_eq!(answer["upscale"]["label"], "Upscale 4x");
    let factor_job = answer["image_producer_job_id"].as_str().unwrap();
    let row = cineo_generation::read_image_job(home.path(), factor_job).unwrap();
    assert_eq!(
        row["api_graph_sha256"],
        "05f4c87de9cb012b2f9ec694e88b2590dfe07aecd114016ffcd28b88d2e45e4b"
    );

    let (status_code, answer) = post(
        &app,
        &cookie,
        "/api/image/upscale",
        upscale_body(
            &owner_scope,
            "imgop_ffffffffffffffffffffffffffffffff",
            &source_job_id,
            json!({"long_edge": 512}),
        ),
    )
    .await;
    assert_eq!(status_code, StatusCode::OK, "{answer}");
    assert_eq!(answer["width"], 512);
    assert_eq!(answer["height"], 512);
    assert_eq!(answer["upscale"]["mode"], "long_edge");
    assert_eq!(answer["upscale"]["factor"], Value::Null);
    assert_eq!(answer["upscale"]["long_edge"], 512);
    assert_eq!(answer["upscale"]["label"], "Upscale to 512 px");
    assert_eq!(answer["history"]["label"], "Upscale to 512 px · SeedVR2 7B");
    let long_edge_job = answer["image_producer_job_id"].as_str().unwrap();
    let row = cineo_generation::read_image_job(home.path(), long_edge_job).unwrap();
    assert_eq!(
        row["api_graph_sha256"],
        "fa1a46f0f613dd2ad60ceb13fb7e16536aef4039de6bfb0f0434036e4f065456"
    );

    let captured = engine.captured.lock().unwrap();
    assert_eq!(captured.prompts.len(), 2);
    assert_eq!(
        captured.prompts[0]["prompt"]["2"]["inputs"]["resize_type.multiplier"],
        4.0
    );
    assert_eq!(
        captured.prompts[1]["prompt"]["2"]["inputs"]["resize_type"],
        "scale longer dimension"
    );
    assert_eq!(
        captured.prompts[1]["prompt"]["2"]["inputs"]["resize_type.longer_size"],
        512
    );
}

#[tokio::test]
async fn upscale_of_a_kept_revision_claims_the_saved_revision_basis() {
    let engine = start(Scenario::default()).await;
    let home = tempfile::tempdir().unwrap();
    let (owner_scope, source_job_id, source_sha) = setup(home.path());
    let state = state(home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let (status_code, kept) = post(
        &app,
        &cookie,
        "/api/projects/image-producer/keep",
        json!({
            "schema": "studio.image-producer-operation/1",
            "kind": "image_producer_keep",
            "owner_scope": owner_scope,
            "image_producer_job_id": source_job_id,
            "name": "Harbour"
        }),
    )
    .await;
    assert_eq!(status_code, StatusCode::OK, "{kept}");
    let revision_id = kept["revision_id"].as_str().unwrap().to_string();

    let (status_code, answer) = post(
        &app,
        &cookie,
        "/api/image/upscale",
        json!({
            "schema": "studio.image-upscale-request/1",
            "owner_scope": owner_scope,
            "operation_id": "imgop_abababababababababababababababab",
            "source": {"revision_id": revision_id},
            "factor": 2
        }),
    )
    .await;
    assert_eq!(status_code, StatusCode::OK, "{answer}");
    assert_eq!(answer["replayed"], false);
    assert_eq!(answer["source"]["image_producer_job_id"], source_job_id);
    assert_eq!(answer["source"]["sha256"], source_sha);
    assert_eq!(answer["width"], 64);
    assert_eq!(answer["height"], 64);
    assert_eq!(answer["upscale"]["parent_job_id"], source_job_id);

    let job_id = answer["image_producer_job_id"].as_str().unwrap();
    let row = cineo_generation::read_image_job(home.path(), job_id).unwrap();
    assert_eq!(
        row["request_snapshot"]["context_basis"]["basis_kind"],
        "saved_revision"
    );
    assert_eq!(
        row["request_snapshot"]["context_basis"]["revision_id"],
        revision_id
    );
    assert_eq!(
        row["request_snapshot"]["context_basis"]["draft_generation"],
        Value::Null
    );
    assert_eq!(row["attach_policy"]["mode"], "specified");
    assert_eq!(
        row["attach_policy"]["context_id"],
        row["context_basis"]["context_id"]
    );
    assert_eq!(
        row["attach_policy"]["work_id"],
        row["context_basis"]["work_id"]
    );
    assert_eq!(row["attach_policy"]["revision_id"], revision_id);
    assert_eq!(row["attach_policy"]["expected_revision"], 2);
    let token = row["attach_policy"]["owner_token"].as_str().unwrap();
    assert!(token.starts_with("imgown_"));
    assert_eq!(token.len(), 71);
}

#[tokio::test]
async fn upscale_answers_missing_seedvr2_classes_before_any_upload() {
    let engine = start(Scenario {
        missing_classes: vec!["SeedVR2Conditioning"],
        ..Scenario::default()
    })
    .await;
    let home = tempfile::tempdir().unwrap();
    let (owner_scope, source_job_id, _) = setup(home.path());
    let state = state(home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let (status_code, answer) = post(
        &app,
        &cookie,
        "/api/image/upscale",
        upscale_body(
            &owner_scope,
            "imgop_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            &source_job_id,
            json!({"factor": 2}),
        ),
    )
    .await;
    assert_eq!(status_code, StatusCode::SERVICE_UNAVAILABLE, "{answer}");
    assert_eq!(answer["error"]["code"], "upscale_not_ready");
    assert_eq!(
        answer["error"]["message"],
        "The image engine cannot upscale: missing SeedVR2Conditioning"
    );
    assert!(engine.captured.lock().unwrap().prompts.is_empty());
    assert!(engine.captured.lock().unwrap().uploads.is_empty());
    assert_eq!(engine.captured.lock().unwrap().object_info_calls, 11);
    let (status_code, capabilities) = get(&app, &cookie, "/api/image/upscale/capabilities").await;
    assert_eq!(status_code, StatusCode::OK, "{capabilities}");
    assert_eq!(capabilities["available"], false);
    assert_eq!(capabilities["health"]["state"], "missing");
    assert_eq!(capabilities["reason"], "Missing SeedVR2Conditioning");
    assert_eq!(
        engine.captured.lock().unwrap().object_info_calls,
        11,
        "the 10 s not-ready probe answers the capabilities route too"
    );
}

#[tokio::test]
async fn upscale_execution_memory_error_finishes_the_ledger_row_as_out_of_memory() {
    let engine = start(Scenario {
        history: HistoryMode::OutOfMemory,
        ..Scenario::default()
    })
    .await;
    let home = tempfile::tempdir().unwrap();
    let (owner_scope, source_job_id, _) = setup(home.path());
    let state = state(home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let (status_code, answer) = post(
        &app,
        &cookie,
        "/api/image/upscale",
        upscale_body(
            &owner_scope,
            "imgop_cccccccccccccccccccccccccccccccc",
            &source_job_id,
            json!({"factor": 2}),
        ),
    )
    .await;
    assert_eq!(status_code, StatusCode::OK, "{answer}");
    assert_eq!(answer["state"], "queued");
    let job_id = answer["image_producer_job_id"]
        .as_str()
        .unwrap()
        .to_string();

    let (status_code, answer) = status(&app, &cookie, &owner_scope, &job_id).await;
    assert_eq!(status_code, StatusCode::OK, "{answer}");
    assert_eq!(answer["state"], "failed");
    assert_eq!(answer["failure_reason"], "out_of_memory");
    assert_eq!(engine.views.load(Ordering::SeqCst), 0);
    let row = cineo_generation::read_image_job(home.path(), &job_id).unwrap();
    assert_eq!(row["state"], "failed");
    assert_eq!(row["failure_reason"], "out_of_memory");
}

#[tokio::test]
async fn upscale_execution_error_stays_execution_failed() {
    let engine = start(Scenario {
        history: HistoryMode::ExecutionError,
        ..Scenario::default()
    })
    .await;
    let home = tempfile::tempdir().unwrap();
    let (owner_scope, source_job_id, _) = setup(home.path());
    let state = state(home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let (_, answer) = post(
        &app,
        &cookie,
        "/api/image/upscale",
        upscale_body(
            &owner_scope,
            "imgop_cccccccccccccccccccccccccccccccd",
            &source_job_id,
            json!({"factor": 2}),
        ),
    )
    .await;
    let job_id = answer["image_producer_job_id"].as_str().unwrap();
    let (status_code, answer) = status(&app, &cookie, &owner_scope, job_id).await;
    assert_eq!(status_code, StatusCode::OK, "{answer}");
    assert_eq!(answer["state"], "failed");
    assert_eq!(answer["failure_reason"], "execution_failed");
}

#[tokio::test]
async fn upscale_upload_failure_is_a_finite_answer() {
    let engine = start(Scenario {
        upload_ok: false,
        ..Scenario::default()
    })
    .await;
    let home = tempfile::tempdir().unwrap();
    let (owner_scope, source_job_id, _) = setup(home.path());
    let state = state(home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let (status_code, answer) = post(
        &app,
        &cookie,
        "/api/image/upscale",
        upscale_body(
            &owner_scope,
            "imgop_acacacacacacacacacacacacacacacac",
            &source_job_id,
            json!({"factor": 2}),
        ),
    )
    .await;
    assert_eq!(status_code, StatusCode::BAD_GATEWAY, "{answer}");
    assert_eq!(answer["error"]["code"], "edit_upload_failed");
    assert_eq!(
        answer["error"]["message"],
        "The image engine did not take the picture"
    );
    assert!(engine.captured.lock().unwrap().prompts.is_empty());
    assert!(cineo_generation::find_image_job_by_idempotency_key(
        home.path(),
        &key_for(&owner_scope, "imgop_acacacacacacacacacacacacacacacac")
    )
    .is_none());
}

#[tokio::test]
async fn upscale_prompt_rejection_records_a_quarantined_submit_row() {
    let engine = start(Scenario {
        prompt_node_error: true,
        ..Scenario::default()
    })
    .await;
    let home = tempfile::tempdir().unwrap();
    let (owner_scope, source_job_id, _) = setup(home.path());
    let state = state(home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let operation_id = "imgop_dddddddddddddddddddddddddddddddd";
    let body = upscale_body(
        &owner_scope,
        operation_id,
        &source_job_id,
        json!({"factor": 2}),
    );

    let (status_code, answer) = post(&app, &cookie, "/api/image/upscale", body.clone()).await;
    assert_eq!(status_code, StatusCode::OK, "{answer}");
    assert_eq!(answer["schema"], "studio.image-upscale-operation/1");
    assert_eq!(answer["kind"], "image_upscale_status");
    assert_eq!(answer["state"], "quarantined");
    assert_eq!(
        answer["quarantine_reason"],
        "submit-reconciliation-required"
    );
    assert_eq!(answer["replayed"], false);
    assert_eq!(answer["upscale"]["label"], "Upscale 2x");
    let job_id = answer["image_producer_job_id"]
        .as_str()
        .unwrap()
        .to_string();

    let key = key_for(&owner_scope, operation_id);
    let row = cineo_generation::read_image_job(home.path(), &job_id).unwrap();
    assert_eq!(row["state"], "quarantined");
    assert_eq!(row["quarantine_reason"], "submit-reconciliation-required");
    assert_eq!(row["provider"]["prompt_id"], Value::Null);
    assert_eq!(row["submit_reconciliation"]["status"], "unresolved");
    assert_eq!(row["request_snapshot"]["operation"], "upscale");
    assert_eq!(
        row["request_snapshot"]["effective_input"]["upscale"]["source_job_id"],
        source_job_id
    );
    let record_ids = row["quarantine_record_ids"].as_array().unwrap();
    assert_eq!(record_ids.len(), 1);
    assert_eq!(row["last_quarantine_record_id"], record_ids[0]);
    assert!(record_ids[0].as_str().unwrap().starts_with("imgq_"));

    let ledger = home
        .path()
        .join("plugin-data")
        .join("film-suite")
        .join("image-producer-jobs.sqlite3");
    let connection = rusqlite::Connection::open(ledger).unwrap();
    let (reason, original_state, recoverable): (String, String, i64) = connection
        .query_row(
            "SELECT reason, original_state, recoverable FROM image_producer_quarantine \
             WHERE record_id = ?1",
            [row["last_quarantine_record_id"].as_str().unwrap()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(reason, "submit-reconciliation-required");
    assert_eq!(original_state, "submitting");
    assert_eq!(recoverable, 1);

    // The same operation replays the quarantined row; it never submits twice.
    let (status_code, replay) = post(&app, &cookie, "/api/image/upscale", body).await;
    assert_eq!(status_code, StatusCode::OK, "{replay}");
    assert_eq!(replay["state"], "quarantined");
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["image_producer_job_id"], job_id);
    assert_eq!(
        replay["quarantine_reason"],
        "submit-reconciliation-required"
    );
    assert_eq!(engine.captured.lock().unwrap().prompts.len(), 1);
    assert_eq!(engine.captured.lock().unwrap().uploads.len(), 1);
    assert_eq!(
        cineo_generation::find_image_job_by_idempotency_key(home.path(), &key).unwrap()
            ["image_producer_job_id"],
        job_id
    );
}

#[tokio::test]
async fn upscale_long_poll_transitions_queued_to_running() {
    let engine = start(Scenario {
        history: HistoryMode::Missing,
        queue: QueueMode::Running,
        ..Scenario::default()
    })
    .await;
    let home = tempfile::tempdir().unwrap();
    let (owner_scope, source_job_id, _) = setup(home.path());
    let state = state(home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let (_, answer) = post(
        &app,
        &cookie,
        "/api/image/upscale",
        upscale_body(
            &owner_scope,
            "imgop_11111111111111111111111111111111",
            &source_job_id,
            json!({"factor": 2}),
        ),
    )
    .await;
    assert_eq!(answer["state"], "queued");
    let job_id = answer["image_producer_job_id"].as_str().unwrap();

    let (status_code, answer) = status(&app, &cookie, &owner_scope, job_id).await;
    assert_eq!(status_code, StatusCode::OK, "{answer}");
    assert_eq!(answer["state"], "running");
    let row = cineo_generation::read_image_job(home.path(), job_id).unwrap();
    assert_eq!(row["state"], "running");
    assert_eq!(row["request_snapshot"]["operation"], "upscale");
    assert_eq!(engine.captured.lock().unwrap().queue_calls, 1);
}

#[tokio::test]
async fn upscale_long_poll_keeps_a_pending_prompt_queued() {
    let engine = start(Scenario {
        history: HistoryMode::Missing,
        queue: QueueMode::Pending,
        ..Scenario::default()
    })
    .await;
    let home = tempfile::tempdir().unwrap();
    let (owner_scope, source_job_id, _) = setup(home.path());
    let state = state(home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let (_, answer) = post(
        &app,
        &cookie,
        "/api/image/upscale",
        upscale_body(
            &owner_scope,
            "imgop_33333333333333333333333333333333",
            &source_job_id,
            json!({"factor": 2}),
        ),
    )
    .await;
    let job_id = answer["image_producer_job_id"].as_str().unwrap();

    let (status_code, answer) = status(&app, &cookie, &owner_scope, job_id).await;
    assert_eq!(status_code, StatusCode::OK, "{answer}");
    assert_eq!(answer["state"], "queued");
    let row = cineo_generation::read_image_job(home.path(), job_id).unwrap();
    assert_eq!(row["state"], "queued");
    assert_eq!(engine.captured.lock().unwrap().queue_calls, 1);
}

#[tokio::test]
async fn upscale_status_settles_a_stuck_submitting_row() {
    let home = tempfile::tempdir().unwrap();
    let (owner_scope, _, _) = setup(home.path());
    let state = state(home.path(), "http://127.0.0.1:9");
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let capability = "c".repeat(64);
    let graph = "d".repeat(64);
    let snapshot = json!({
        "operation": "upscale",
        "target_id": "filmsuite-seedvr2-upscale-v1",
        "artist_input": {"prompt": "Upscale 2x", "seed": 42, "width": 64, "height": 64},
        "effective_input": {"upscale": {}, "graph": {}},
        "context_basis": {
            "context_id": format!("imgctx_{}", "a".repeat(32)),
            "work_id": format!("imgwork_{}", "a".repeat(32)),
            "basis_kind": "draft",
            "revision_id": null,
            "draft_generation": 0,
            "basis_content_sha256": "a".repeat(64)
        },
        "attach_policy": {
            "mode": "current",
            "owner_token": format!("imgown_{}", "b".repeat(64)),
            "expected_revision": 1
        },
        "capability_manifest_sha256": capability.clone(),
        "api_graph_sha256": graph.clone()
    });
    let (job, fresh) = cineo_generation::begin_image_job(
        home.path(),
        &cineo_generation::ImageJobStart {
            owner_scope: &owner_scope,
            idempotency_key: "imgop_55555555555555555555555555555555",
            request_snapshot: &snapshot,
            target_id: "filmsuite-seedvr2-upscale-v1",
            capability_manifest_sha256: &capability,
            api_graph_sha256: &graph,
        },
    )
    .unwrap();
    assert!(fresh);
    assert_eq!(job["state"], "submitting");
    let job_id = job["image_producer_job_id"].as_str().unwrap();
    let ledger = home
        .path()
        .join("plugin-data")
        .join("film-suite")
        .join("image-producer-jobs.sqlite3");
    let connection = rusqlite::Connection::open(ledger).unwrap();
    connection
        .execute(
            "UPDATE image_producer_jobs SET updated_at = 0, created_at = 0 \
             WHERE image_producer_job_id = ?1",
            [job_id],
        )
        .unwrap();
    drop(connection);

    let (status_code, answer) = status(&app, &cookie, &owner_scope, job_id).await;
    assert_eq!(status_code, StatusCode::OK, "{answer}");
    assert_eq!(answer["state"], "quarantined");
    assert_eq!(
        answer["quarantine_reason"],
        "submit-reconciliation-required"
    );
    let row = cineo_generation::read_image_job(home.path(), job_id).unwrap();
    assert_eq!(row["state"], "quarantined");
    assert_eq!(row["quarantine_reason"], "submit-reconciliation-required");
    assert_eq!(row["submit_reconciliation"]["status"], "unresolved");
    assert_eq!(row["provider"]["prompt_id"], Value::Null);
    assert_eq!(row["request_snapshot"], snapshot);
}

#[tokio::test]
async fn upscale_long_poll_marks_a_missing_prompt_job_lost() {
    let engine = start(Scenario {
        history: HistoryMode::Missing,
        queue: QueueMode::Missing,
        ..Scenario::default()
    })
    .await;
    let home = tempfile::tempdir().unwrap();
    let (owner_scope, source_job_id, _) = setup(home.path());
    let state = state(home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let (_, answer) = post(
        &app,
        &cookie,
        "/api/image/upscale",
        upscale_body(
            &owner_scope,
            "imgop_22222222222222222222222222222222",
            &source_job_id,
            json!({"factor": 2}),
        ),
    )
    .await;
    let job_id = answer["image_producer_job_id"].as_str().unwrap();

    let (status_code, answer) = status(&app, &cookie, &owner_scope, job_id).await;
    assert_eq!(status_code, StatusCode::OK, "{answer}");
    assert_eq!(answer["state"], "quarantined");
    assert_eq!(answer["quarantine_reason"], "job_lost");
    let row = cineo_generation::read_image_job(home.path(), job_id).unwrap();
    assert_eq!(row["state"], "quarantined");
    assert_eq!(row["quarantine_reason"], "job_lost");
    assert_eq!(row["provider"]["prompt_id"], "prompt-upscale-1");
    assert_eq!(row["request_snapshot"]["operation"], "upscale");
    assert_eq!(row["quarantine_record_ids"].as_array().unwrap().len(), 1);
    assert_eq!(
        engine.captured.lock().unwrap().history_calls,
        2,
        "the coordinator asks once more before calling the prompt lost"
    );
    assert_eq!(engine.captured.lock().unwrap().queue_calls, 2);
}
