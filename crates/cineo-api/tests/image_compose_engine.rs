use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use base64::Engine as _;
use cineo_api::{build_app, AppState};
use cineo_store::{Config, Layout};
use http_body_util::BodyExt;
use image::ImageEncoder;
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
    AfterRunning,
}

#[derive(Clone, Copy, PartialEq)]
enum QueueMode {
    Running,
    Missing,
}

#[derive(Clone)]
struct Scenario {
    prompt_node_error: bool,
    upload_ok: bool,
    history: HistoryMode,
    queue: QueueMode,
    output_png: Vec<u8>,
}

impl Default for Scenario {
    fn default() -> Self {
        Self {
            prompt_node_error: false,
            upload_ok: true,
            history: HistoryMode::Success,
            queue: QueueMode::Missing,
            output_png: Vec::new(),
        }
    }
}

#[derive(Default)]
struct Captured {
    prompts: Vec<Value>,
    uploads: Vec<String>,
    history_calls: usize,
    queue_calls: usize,
    view_calls: usize,
}

struct MockEngine {
    origin: String,
    captured: Arc<Mutex<Captured>>,
    views: Arc<AtomicUsize>,
}

fn encode_rgba(image: &image::RgbaImage) -> Vec<u8> {
    let mut bytes = Vec::new();
    image
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    bytes
}

fn encode_rgb(image: &image::RgbImage) -> Vec<u8> {
    let mut bytes = Vec::new();
    image
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    bytes
}

fn reencode(image: &image::RgbaImage) -> Vec<u8> {
    let mut bytes = Vec::new();
    image::codecs::png::PngEncoder::new_with_quality(
        &mut std::io::Cursor::new(&mut bytes),
        image::codecs::png::CompressionType::Fast,
        image::codecs::png::FilterType::NoFilter,
    )
    .write_image(
        image.as_raw(),
        image.width(),
        image.height(),
        image::ExtendedColorType::Rgba8,
    )
    .unwrap();
    bytes
}

fn alpha_picture(width: u32, height: u32) -> image::RgbaImage {
    image::RgbaImage::from_fn(width, height, |x, y| {
        image::Rgba([
            (x * 255 / width.max(1)) as u8,
            (y * 255 / height.max(1)) as u8,
            90,
            (40 + (x * 180 / width.max(1))).min(255) as u8,
        ])
    })
}

fn opaque_picture(width: u32, height: u32) -> image::RgbImage {
    image::RgbImage::from_fn(width, height, |x, y| {
        image::Rgb([
            (x * 255 / width.max(1)) as u8,
            (y * 255 / height.max(1)) as u8,
            140,
        ])
    })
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
                if path == "/upload/image" {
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
                        payload = json!({"node_errors": {"2": {"errors": []}}})
                            .to_string()
                            .into_bytes();
                    } else {
                        payload = json!({"prompt_id": "prompt-compose-1"})
                            .to_string()
                            .into_bytes();
                    }
                } else if path.starts_with("/history/") {
                    captured.lock().unwrap().history_calls += 1;
                    let history_calls = captured.lock().unwrap().history_calls;
                    let prompt_id = path.strip_prefix("/history/").unwrap_or_default();
                    let submitted = captured
                        .lock()
                        .unwrap()
                        .prompts
                        .last()
                        .cloned()
                        .unwrap_or(Value::Null);
                    let prompt = json!([
                        0,
                        prompt_id,
                        submitted.get("prompt").cloned().unwrap_or(Value::Null),
                        submitted.get("extra_data").cloned().unwrap_or(Value::Null),
                        []
                    ]);
                    let success = |prompt: &Value| {
                        json!({
                            "prompt": prompt,
                            "status": {"status_str": "success", "completed": true},
                            "outputs": {"2": {"images": [
                                {"filename": "composed.png", "subfolder": "", "type": "temp"}
                            ]}}
                        })
                    };
                    let entry = match scenario.history {
                        HistoryMode::Success => Some(success(&prompt)),
                        HistoryMode::AfterRunning => (history_calls > 1).then(|| success(&prompt)),
                        HistoryMode::ExecutionError => Some(json!({
                            "prompt": prompt,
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
                            "prompt": prompt,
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
                            (json!([[0, "prompt-compose-1", {}, {}, []]]), json!([]))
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

fn setup(home: &std::path::Path) -> (String, String) {
    let projects = tempfile::tempdir().unwrap().keep();
    let folder = projects.join("Compose jobs");
    std::fs::create_dir_all(&folder).unwrap();
    let created = cineo_store::project::create_project(home, &folder, "Compose jobs").unwrap();
    let owner_scope = format!("film_owner:{}", created.project_id);
    let (job, _) = cineo_media::import_image(
        home,
        &owner_scope,
        "imgop_0123456789abcdef0123456789abcdef",
        &encode_rgb(&opaque_picture(32, 32)),
        "picture.png",
    )
    .unwrap();
    (owner_scope, job.image_producer_job_id)
}

fn compose_body(
    owner_scope: &str,
    operation_id: &str,
    source_job_id: &str,
    kind: &str,
    png: &[u8],
    recipe: Value,
) -> Value {
    json!({
        "schema": "studio.image-compose-request/1",
        "owner_scope": owner_scope,
        "operation_id": operation_id,
        "source": {"image_producer_job_id": source_job_id},
        "kind": kind,
        "png_b64": base64::engine::general_purpose::STANDARD.encode(png),
        "sha256": hex::encode(Sha256::digest(png)),
        "recipe": recipe
    })
}

fn sha(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

#[tokio::test]
async fn compose_publishes_an_alpha_picture_and_replays() {
    let sent = encode_rgba(&alpha_picture(32, 24));
    let engine = start(Scenario {
        output_png: sent.clone(),
        ..Scenario::default()
    })
    .await;
    let home = tempfile::tempdir().unwrap();
    let (owner_scope, source_job_id) = setup(home.path());
    let state = state(home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let operation_id = "imgop_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let body = compose_body(
        &owner_scope,
        operation_id,
        &source_job_id,
        "accept",
        &sent,
        json!({"layers": 2, "label": "Poster"}),
    );

    let (status_code, answer) = post(&app, &cookie, "/api/image/compose", body.clone()).await;
    assert_eq!(status_code, StatusCode::OK, "{answer}");
    assert_eq!(answer["schema"], "studio.image-compose-operation/1");
    assert_eq!(answer["kind"], "image_compose_status");
    assert_eq!(answer["owner_scope"], owner_scope);
    assert_eq!(answer["operation_id"], operation_id);
    assert_eq!(answer["state"], "published");
    assert_eq!(
        answer["source"],
        json!({"image_producer_job_id": source_job_id})
    );
    assert_eq!(answer["compose_kind"], "accept");
    assert_eq!(answer["width"], 32);
    assert_eq!(answer["height"], 24);
    assert_eq!(answer["picture_sha256"], sha(&sent));
    assert_eq!(answer["error"], Value::Null);
    let job_id = answer["image_producer_job_id"]
        .as_str()
        .unwrap()
        .to_string();

    let prompt = {
        let captured = engine.captured.lock().unwrap();
        assert_eq!(captured.uploads.len(), 1);
        assert_eq!(captured.prompts.len(), 1);
        assert_eq!(captured.history_calls, 1);
        assert_eq!(captured.view_calls, 1);
        captured.prompts[0].clone()
    };
    assert_eq!(prompt["client_id"], operation_id);
    assert_eq!(
        prompt["extra_data"]["studio"]["provider_id"],
        "local-comfyui"
    );
    assert_eq!(
        prompt["extra_data"]["studio"]["image_producer_job_id"],
        job_id
    );
    assert_eq!(
        prompt["extra_data"]["studio"]["client_request_id"],
        operation_id
    );
    assert_eq!(
        prompt["extra_data"]["studio"]["target_id"],
        "filmsuite-compose-v1"
    );
    assert_eq!(
        prompt["extra_data"]["studio"]["capability_manifest_sha256"],
        "d69b72dda3682c907630f5965dbd01a330c728e890f3b672736461f9bc6a38e2"
    );
    assert_eq!(
        prompt["extra_data"]["studio"]["api_graph_sha256"],
        "76ce20447cf7a9c03c69c82fa38be1fbb15454c5a1fe912cb860356d0c9ea924"
    );
    let graph = &prompt["prompt"];
    assert_eq!(
        graph["1"]["inputs"]["image"],
        format!("filmsuite-compose-{}.png [temp]", &sha(&sent)[..32])
    );
    assert_eq!(graph["1"]["class_type"], "LoadImage");
    assert_eq!(graph["3"]["class_type"], "SolidMask");
    assert_eq!(graph["3"]["inputs"]["value"], 0.002);
    assert_eq!(graph["3"]["inputs"]["width"], 32);
    assert_eq!(graph["3"]["inputs"]["height"], 24);
    assert_eq!(graph["4"]["class_type"], "MaskComposite");
    assert_eq!(graph["4"]["inputs"]["destination"], json!(["1", 1]));
    assert_eq!(graph["4"]["inputs"]["source"], json!(["3", 0]));
    assert_eq!(graph["4"]["inputs"]["operation"], "subtract");
    assert_eq!(graph["5"]["class_type"], "JoinImageWithAlpha");
    assert_eq!(graph["5"]["inputs"]["image"], json!(["1", 0]));
    assert_eq!(graph["5"]["inputs"]["alpha"], json!(["4", 0]));
    assert_eq!(graph["2"]["class_type"], "PreviewImage");
    assert_eq!(graph["2"]["inputs"]["images"], json!(["5", 0]));
    assert_eq!(graph.as_object().unwrap().len(), 5);

    let row = cineo_generation::read_image_job(home.path(), &job_id).unwrap();
    assert_eq!(row["state"], "published");
    assert_eq!(row["idempotency_key"], operation_id);
    assert_eq!(row["client_request_id"], operation_id);
    assert_eq!(row["provider"]["target_id"], "filmsuite-compose-v1");
    assert_eq!(row["request_snapshot"]["operation"], "compose");
    assert_eq!(row["request_snapshot"]["target_id"], "filmsuite-compose-v1");
    let compose = &row["request_snapshot"]["effective_input"]["compose"];
    assert_eq!(compose["schema"], "studio.image-compose/1");
    assert_eq!(compose["kind"], "accept");
    assert_eq!(compose["alpha"], true);
    assert_eq!(compose["source_job_id"], source_job_id);
    assert_eq!(compose["picture_sha256"], sha(&sent));
    assert_eq!(
        compose["image"],
        format!("filmsuite-compose-{}.png [temp]", &sha(&sent)[..32])
    );
    assert_eq!(compose["recipe"], json!({"layers": 2, "label": "Poster"}));
    assert_eq!(
        row["request_snapshot"]["artist_input"],
        json!({"prompt": "Accepted edit", "seed": 0, "width": 32, "height": 24})
    );
    assert_eq!(
        row["request_snapshot"]["context_basis"]["basis_kind"],
        "draft"
    );
    assert_eq!(row["attach_policy"]["mode"], "current");
    assert_eq!(
        row["request_snapshot"]["capability_manifest_sha256"],
        "d69b72dda3682c907630f5965dbd01a330c728e890f3b672736461f9bc6a38e2"
    );
    assert_eq!(
        row["request_snapshot"]["api_graph_sha256"],
        "76ce20447cf7a9c03c69c82fa38be1fbb15454c5a1fe912cb860356d0c9ea924"
    );
    assert_eq!(row["artifact"]["artifact_sha256"], sha(&sent));
    assert_eq!(row["artifact"]["width"], 32);
    assert_eq!(row["artifact"]["height"], 24);
    assert_eq!(
        row["publication_path"],
        format!("materials/{}.png", sha(&sent))
    );
    assert_eq!(
        row["result_evidence"]["capability_manifest_sha256"],
        "d69b72dda3682c907630f5965dbd01a330c728e890f3b672736461f9bc6a38e2"
    );
    assert_eq!(
        row["result_evidence"]["api_graph_sha256"],
        "76ce20447cf7a9c03c69c82fa38be1fbb15454c5a1fe912cb860356d0c9ea924"
    );
    assert_eq!(
        cineo_media::read_picture(home.path(), &job_id).unwrap(),
        sent,
        "the published picture keeps every alpha level"
    );

    let (status_code, replay) = post(&app, &cookie, "/api/image/compose", body).await;
    assert_eq!(status_code, StatusCode::OK, "{replay}");
    assert_eq!(replay["state"], "published");
    assert_eq!(replay["image_producer_job_id"], job_id);
    assert_eq!(replay["picture_sha256"], sha(&sent));
    assert_eq!(replay["error"], Value::Null);
    assert_eq!(engine.captured.lock().unwrap().prompts.len(), 1);
    assert_eq!(engine.captured.lock().unwrap().uploads.len(), 1);

    let (status_code, conflict) = post(
        &app,
        &cookie,
        "/api/image/compose",
        compose_body(
            &owner_scope,
            operation_id,
            &source_job_id,
            "expand",
            &sent,
            json!({"layers": 2, "label": "Poster"}),
        ),
    )
    .await;
    assert_eq!(status_code, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(conflict["error"]["code"], "idempotency_conflict");
    assert_eq!(
        conflict["error"]["message"],
        "This operation id was already used for another compose"
    );
    assert_eq!(engine.captured.lock().unwrap().prompts.len(), 1);
}

#[tokio::test]
async fn compose_expand_sends_the_plain_graph_and_accepts_reencoding() {
    let sent = encode_rgb(&opaque_picture(20, 40));
    let output = reencode(&image::RgbaImage::from_fn(20, 40, |x, y| {
        image::Rgba([(x * 255 / 20) as u8, (y * 255 / 40) as u8, 140, 255])
    }));
    assert_ne!(sent, output);
    let engine = start(Scenario {
        output_png: output.clone(),
        ..Scenario::default()
    })
    .await;
    let home = tempfile::tempdir().unwrap();
    let (owner_scope, source_job_id) = setup(home.path());
    let state = state(home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let operation_id = "imgop_eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
    let body = compose_body(
        &owner_scope,
        operation_id,
        &source_job_id,
        "expand",
        &sent,
        json!({"canvas": "40x80"}),
    );

    let (status_code, answer) = post(&app, &cookie, "/api/image/compose", body).await;
    assert_eq!(status_code, StatusCode::OK, "{answer}");
    assert_eq!(answer["state"], "published");
    assert_eq!(answer["compose_kind"], "expand");
    assert_eq!(answer["width"], 20);
    assert_eq!(answer["height"], 40);
    assert_eq!(answer["picture_sha256"], sha(&sent));
    assert_eq!(answer["error"], Value::Null);
    let job_id = answer["image_producer_job_id"].as_str().unwrap();

    let prompt = engine.captured.lock().unwrap().prompts[0].clone();
    let graph = &prompt["prompt"];
    assert_eq!(graph["2"]["inputs"]["images"], json!(["1", 0]));
    assert!(graph.get("3").is_none());
    assert!(graph.get("4").is_none());
    assert!(graph.get("5").is_none());
    assert_eq!(
        prompt["extra_data"]["studio"]["api_graph_sha256"],
        "830a649eb28042b9f5de6bb3a9c633a13ecbbf427ef41b90b5525ec303e1adc7"
    );
    let row = cineo_generation::read_image_job(home.path(), job_id).unwrap();
    assert!(
        row["request_snapshot"]["effective_input"]["compose"]
            .get("alpha")
            .is_none(),
        "an opaque picture keeps the older snapshot shape"
    );
    assert_eq!(
        row["request_snapshot"]["api_graph_sha256"],
        "830a649eb28042b9f5de6bb3a9c633a13ecbbf427ef41b90b5525ec303e1adc7"
    );
    assert_eq!(row["artifact"]["artifact_sha256"], sha(&output));
    assert_ne!(row["artifact"]["artifact_sha256"], sha(&sent));
    assert_eq!(
        row["request_snapshot"]["artist_input"]["prompt"],
        "Expanded picture"
    );
    assert_eq!(
        cineo_media::read_picture(home.path(), job_id).unwrap(),
        output
    );
}

#[tokio::test]
async fn compose_mismatch_refuses_a_flattened_alpha() {
    let sent_image = alpha_picture(16, 16);
    let sent = encode_rgba(&sent_image);
    let flattened = image::RgbaImage::from_fn(16, 16, |x, y| {
        let pixel = sent_image.get_pixel(x, y);
        image::Rgba([pixel[0], pixel[1], pixel[2], 255])
    });
    let output = encode_rgba(&flattened);
    let engine = start(Scenario {
        output_png: output.clone(),
        ..Scenario::default()
    })
    .await;
    let home = tempfile::tempdir().unwrap();
    let (owner_scope, source_job_id) = setup(home.path());
    let state = state(home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let operation_id = "imgop_acacacacacacacacacacacacacacacac";
    let body = compose_body(
        &owner_scope,
        operation_id,
        &source_job_id,
        "accept",
        &sent,
        json!({}),
    );

    let (status_code, answer) = post(&app, &cookie, "/api/image/compose", body).await;
    assert_eq!(status_code, StatusCode::BAD_GATEWAY, "{answer}");
    assert_eq!(answer["error"]["code"], "compose_mismatch");
    assert_eq!(
        answer["error"]["message"],
        "The image engine changed the picture"
    );
    assert_eq!(engine.views.load(Ordering::SeqCst), 1);
    let row = cineo_generation::find_image_job_by_idempotency_key(home.path(), operation_id)
        .expect("the passthrough run is still on the ledger");
    assert_eq!(row["state"], "published");
    assert_eq!(row["artifact"]["artifact_sha256"], sha(&output));
}

#[tokio::test]
async fn compose_answers_unreachable_when_no_engine_answers() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let home = tempfile::tempdir().unwrap();
    let (owner_scope, source_job_id) = setup(home.path());
    let state = state(home.path(), &format!("http://{address}"));
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let operation_id = "imgop_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let body = compose_body(
        &owner_scope,
        operation_id,
        &source_job_id,
        "accept",
        &encode_rgba(&alpha_picture(16, 16)),
        json!({}),
    );

    let (status_code, answer) = post(&app, &cookie, "/api/image/compose", body).await;
    assert_eq!(status_code, StatusCode::SERVICE_UNAVAILABLE, "{answer}");
    assert_eq!(answer["error"]["code"], "comfyui_unreachable");
    assert!(answer["error"]["message"]
        .as_str()
        .unwrap()
        .contains("No ComfyUI answers"));
    assert!(
        cineo_generation::find_image_job_by_idempotency_key(home.path(), operation_id).is_none()
    );
}

#[tokio::test]
async fn compose_upload_failure_is_a_finite_answer() {
    let engine = start(Scenario {
        upload_ok: false,
        ..Scenario::default()
    })
    .await;
    let home = tempfile::tempdir().unwrap();
    let (owner_scope, source_job_id) = setup(home.path());
    let state = state(home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let operation_id = "imgop_dddddddddddddddddddddddddddddddd";
    let body = compose_body(
        &owner_scope,
        operation_id,
        &source_job_id,
        "accept",
        &encode_rgba(&alpha_picture(16, 16)),
        json!({}),
    );

    let (status_code, answer) = post(&app, &cookie, "/api/image/compose", body).await;
    assert_eq!(status_code, StatusCode::BAD_GATEWAY, "{answer}");
    assert_eq!(answer["error"]["code"], "edit_upload_failed");
    assert_eq!(
        answer["error"]["message"],
        "The image engine did not take the crop"
    );
    assert!(engine.captured.lock().unwrap().prompts.is_empty());
    assert!(
        cineo_generation::find_image_job_by_idempotency_key(home.path(), operation_id).is_none()
    );
}

#[tokio::test]
async fn compose_prompt_rejection_records_a_quarantined_submit_row() {
    let engine = start(Scenario {
        prompt_node_error: true,
        ..Scenario::default()
    })
    .await;
    let home = tempfile::tempdir().unwrap();
    let (owner_scope, source_job_id) = setup(home.path());
    let state = state(home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let operation_id = "imgop_abababababababababababababababab";
    let body = compose_body(
        &owner_scope,
        operation_id,
        &source_job_id,
        "accept",
        &encode_rgba(&alpha_picture(16, 16)),
        json!({}),
    );

    let (status_code, answer) = post(&app, &cookie, "/api/image/compose", body.clone()).await;
    assert_eq!(status_code, StatusCode::OK, "{answer}");
    assert_eq!(answer["state"], "quarantined");
    assert_eq!(
        answer["error"],
        "The image engine did not take the edit. Is ComfyUI running?"
    );
    let job_id = answer["image_producer_job_id"]
        .as_str()
        .unwrap()
        .to_string();
    let row = cineo_generation::read_image_job(home.path(), &job_id).unwrap();
    assert_eq!(row["state"], "quarantined");
    assert_eq!(row["quarantine_reason"], "submit-reconciliation-required");
    assert_eq!(row["provider"]["prompt_id"], Value::Null);
    assert_eq!(row["submit_reconciliation"]["status"], "unresolved");
    assert_eq!(row["request_snapshot"]["operation"], "compose");
    assert_eq!(
        row["request_snapshot"]["effective_input"]["compose"]["source_job_id"],
        source_job_id
    );
    let record_ids = row["quarantine_record_ids"].as_array().unwrap();
    assert_eq!(record_ids.len(), 1);
    assert_eq!(row["last_quarantine_record_id"], record_ids[0]);
    assert!(record_ids[0].as_str().unwrap().starts_with("imgq_"));
    assert_eq!(engine.captured.lock().unwrap().prompts.len(), 1);
    assert_eq!(engine.views.load(Ordering::SeqCst), 0);

    let (status_code, replay) = post(&app, &cookie, "/api/image/compose", body).await;
    assert_eq!(status_code, StatusCode::OK, "{replay}");
    assert_eq!(replay["state"], "quarantined");
    assert_eq!(replay["image_producer_job_id"], job_id);
    assert_eq!(engine.captured.lock().unwrap().prompts.len(), 1);
}

#[tokio::test]
async fn compose_execution_memory_error_finishes_the_row_as_out_of_memory() {
    let engine = start(Scenario {
        history: HistoryMode::OutOfMemory,
        ..Scenario::default()
    })
    .await;
    let home = tempfile::tempdir().unwrap();
    let (owner_scope, source_job_id) = setup(home.path());
    let state = state(home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let operation_id = "imgop_ffffffffffffffffffffffffffffffff";
    let body = compose_body(
        &owner_scope,
        operation_id,
        &source_job_id,
        "accept",
        &encode_rgba(&alpha_picture(16, 16)),
        json!({}),
    );

    let (status_code, answer) = post(&app, &cookie, "/api/image/compose", body).await;
    assert_eq!(status_code, StatusCode::OK, "{answer}");
    assert_eq!(answer["state"], "failed");
    assert_eq!(answer["error"], "The image engine could not make this edit");
    let job_id = answer["image_producer_job_id"].as_str().unwrap();
    let row = cineo_generation::read_image_job(home.path(), job_id).unwrap();
    assert_eq!(row["state"], "failed");
    assert_eq!(row["failure_reason"], "out_of_memory");
    assert_eq!(engine.views.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn compose_execution_error_stays_execution_failed() {
    let engine = start(Scenario {
        history: HistoryMode::ExecutionError,
        ..Scenario::default()
    })
    .await;
    let home = tempfile::tempdir().unwrap();
    let (owner_scope, source_job_id) = setup(home.path());
    let state = state(home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let operation_id = "imgop_fffffffffffffffffffffffffffffffe";
    let body = compose_body(
        &owner_scope,
        operation_id,
        &source_job_id,
        "accept",
        &encode_rgba(&alpha_picture(16, 16)),
        json!({}),
    );

    let (status_code, answer) = post(&app, &cookie, "/api/image/compose", body).await;
    assert_eq!(status_code, StatusCode::OK, "{answer}");
    assert_eq!(answer["state"], "failed");
    assert_eq!(
        answer["error"],
        "The image engine stopped with an error on this edit"
    );
    let job_id = answer["image_producer_job_id"].as_str().unwrap();
    let row = cineo_generation::read_image_job(home.path(), job_id).unwrap();
    assert_eq!(row["failure_reason"], "execution_failed");
    assert_eq!(engine.views.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn compose_long_poll_reaches_terminal_through_running() {
    let sent = encode_rgba(&alpha_picture(16, 16));
    let engine = start(Scenario {
        history: HistoryMode::AfterRunning,
        queue: QueueMode::Running,
        output_png: sent.clone(),
        ..Scenario::default()
    })
    .await;
    let home = tempfile::tempdir().unwrap();
    let (owner_scope, source_job_id) = setup(home.path());
    let state = state(home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let operation_id = "imgop_33333333333333333333333333333333";
    let body = compose_body(
        &owner_scope,
        operation_id,
        &source_job_id,
        "accept",
        &sent,
        json!({}),
    );

    let (status_code, answer) = post(&app, &cookie, "/api/image/compose", body).await;
    assert_eq!(status_code, StatusCode::OK, "{answer}");
    assert_eq!(answer["state"], "published");
    assert_eq!(answer["error"], Value::Null);
    let job_id = answer["image_producer_job_id"].as_str().unwrap();
    let row = cineo_generation::read_image_job(home.path(), job_id).unwrap();
    assert_eq!(row["state"], "published");
    assert_eq!(row["request_snapshot"]["operation"], "compose");
    let captured = engine.captured.lock().unwrap();
    assert!(
        captured.history_calls >= 2,
        "the first poll was queued, the second reached the output"
    );
    assert_eq!(captured.queue_calls, 1);
    assert_eq!(captured.view_calls, 1);
}

#[tokio::test]
async fn compose_long_poll_marks_a_missing_prompt_job_lost() {
    let engine = start(Scenario {
        history: HistoryMode::Missing,
        queue: QueueMode::Missing,
        ..Scenario::default()
    })
    .await;
    let home = tempfile::tempdir().unwrap();
    let (owner_scope, source_job_id) = setup(home.path());
    let state = state(home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let operation_id = "imgop_44444444444444444444444444444444";
    let body = compose_body(
        &owner_scope,
        operation_id,
        &source_job_id,
        "accept",
        &encode_rgba(&alpha_picture(16, 16)),
        json!({}),
    );

    let (status_code, answer) = post(&app, &cookie, "/api/image/compose", body).await;
    assert_eq!(status_code, StatusCode::OK, "{answer}");
    assert_eq!(answer["state"], "quarantined");
    assert_eq!(
        answer["error"],
        "The image engine lost this edit. Was it restarted?"
    );
    let job_id = answer["image_producer_job_id"].as_str().unwrap();
    let row = cineo_generation::read_image_job(home.path(), job_id).unwrap();
    assert_eq!(row["state"], "quarantined");
    assert_eq!(row["quarantine_reason"], "job_lost");
    assert_eq!(row["provider"]["prompt_id"], "prompt-compose-1");
    assert_eq!(row["request_snapshot"]["operation"], "compose");
    assert_eq!(
        engine.captured.lock().unwrap().history_calls,
        2,
        "the coordinator asks once more before calling the prompt lost"
    );
    assert_eq!(engine.captured.lock().unwrap().queue_calls, 2);
    assert_eq!(engine.views.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn compose_of_a_kept_revision_claims_the_saved_revision_basis() {
    let sent = encode_rgba(&alpha_picture(16, 16));
    let engine = start(Scenario {
        output_png: sent.clone(),
        ..Scenario::default()
    })
    .await;
    let home = tempfile::tempdir().unwrap();
    let (owner_scope, source_job_id) = setup(home.path());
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
    let operation_id = "imgop_12341234123412341234123412341234";

    let (status_code, answer) = post(
        &app,
        &cookie,
        "/api/image/compose",
        json!({
            "schema": "studio.image-compose-request/1",
            "owner_scope": owner_scope,
            "operation_id": operation_id,
            "source": {"revision_id": revision_id},
            "kind": "accept",
            "png_b64": base64::engine::general_purpose::STANDARD.encode(&sent),
            "recipe": {}
        }),
    )
    .await;
    assert_eq!(status_code, StatusCode::OK, "{answer}");
    assert_eq!(answer["state"], "published");
    assert_eq!(
        answer["source"],
        json!({"image_producer_job_id": source_job_id})
    );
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
        row["request_snapshot"]["context_basis"]["context_id"]
    );
    assert_eq!(
        row["attach_policy"]["work_id"],
        row["request_snapshot"]["context_basis"]["work_id"]
    );
    assert_eq!(row["attach_policy"]["revision_id"], revision_id);
    assert_eq!(row["attach_policy"]["expected_revision"], 2);
    let token = row["attach_policy"]["owner_token"].as_str().unwrap();
    assert!(token.starts_with("imgown_"));
    assert_eq!(token.len(), 71);
}
