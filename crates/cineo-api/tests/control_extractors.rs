use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use cineo_api::{build_app, AppState};
use cineo_store::{Config, Layout};
use http_body_util::BodyExt;
use serde_json::{json, Map, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt;

const POSE_CHECKPOINT: &str = "sdpose_wholebody_fp16.safetensors";
const POSE_DETECTOR: &str = "rt_detr_v4-x-hgnet_fp16.safetensors";
const DEPTH_MODEL: &str = "depth_anything_v2_vitl.pth";

#[derive(Clone, Copy, PartialEq)]
enum OutputKind {
    Image,
    Video,
}

#[derive(Clone, Copy, PartialEq)]
enum HistoryMode {
    Success,
    Error,
}

#[derive(Clone)]
struct Scenario {
    missing: Vec<String>,
    missing_models: Vec<String>,
    history: HistoryMode,
    output: Vec<u8>,
    output_name: String,
    output_kind: OutputKind,
    text: Option<String>,
    history_delay: Duration,
}

impl Scenario {
    fn image(bytes: Vec<u8>) -> Self {
        Self {
            missing: Vec::new(),
            missing_models: Vec::new(),
            history: HistoryMode::Success,
            output: bytes,
            output_name: "layer.png".to_string(),
            output_kind: OutputKind::Image,
            text: None,
            history_delay: Duration::ZERO,
        }
    }

    fn video(bytes: Vec<u8>) -> Self {
        Self {
            output_kind: OutputKind::Video,
            output_name: "layer.mp4".to_string(),
            ..Self::image(bytes)
        }
    }
}

#[derive(Default)]
struct Captured {
    prompts: Vec<Value>,
    history_calls: usize,
    view_calls: usize,
    queue_calls: usize,
}

struct MockEngine {
    origin: String,
    captured: Arc<Mutex<Captured>>,
}

fn model_list(values: &[&str], missing: &[String]) -> Value {
    let kept: Vec<Value> = values
        .iter()
        .filter(|name| !missing.iter().any(|omitted| omitted == *name))
        .map(|name| json!(name))
        .collect();
    json!([kept])
}

fn class_info(scenario: &Scenario, class: &str) -> Value {
    let input = match class {
        "CheckpointLoaderSimple" => json!({
            "required": {"ckpt_name": model_list(&[POSE_CHECKPOINT], &scenario.missing_models)}
        }),
        "UNETLoader" => json!({
            "required": {"unet_name": model_list(&[POSE_DETECTOR], &scenario.missing_models)}
        }),
        "DepthAnythingV2Preprocessor" => json!({
            "required": {
                "image": ["IMAGE"],
                "ckpt_name": model_list(&[DEPTH_MODEL], &scenario.missing_models),
                "resolution": ["INT", {"default": 512}]
            }
        }),
        "CannyEdgePreprocessor" => json!({
            "required": {
                "image": ["IMAGE"],
                "low_threshold": ["INT", {"default": 100}],
                "high_threshold": ["INT", {"default": 200}],
                "resolution": ["INT", {"default": 512}]
            }
        }),
        "ResizeImageMaskNode" => json!({
            "required": {"input": ["IMAGE"], "resize_type": ["STRING"]}
        }),
        "RTDETR_detect" => json!({
            "required": {"model": ["MODEL"], "image": ["IMAGE"]}
        }),
        "SDPoseKeypointExtractor" => json!({
            "required": {"model": ["MODEL"], "vae": ["VAE"], "image": ["IMAGE"]}
        }),
        "SDPoseDrawKeypoints" => json!({
            "required": {"keypoints": ["KEYPOINTS"]}
        }),
        "VHS_VideoCombine" => json!({
            "required": {"images": ["IMAGE"], "frame_rate": ["FLOAT"]}
        }),
        _ => json!({"required": {}}),
    };
    json!({class: {"input": input, "output": []}})
}

fn history_entry(scenario: &Scenario, prompt_id: &str) -> Value {
    let mut outputs = Map::new();
    let reference = json!({
        "filename": scenario.output_name,
        "subfolder": "",
        "type": "temp"
    });
    if scenario.output_kind == OutputKind::Video {
        outputs.insert("9".to_string(), json!({"gifs": [reference]}));
    } else {
        outputs.insert("9".to_string(), json!({"images": [reference]}));
    }
    if let Some(text) = &scenario.text {
        outputs.insert("8".to_string(), json!({"text": [text]}));
    }
    let status = match scenario.history {
        HistoryMode::Success => json!({"status_str": "success", "completed": true}),
        HistoryMode::Error => json!({
            "status_str": "error",
            "completed": true,
            "messages": [["execution_error", {
                "exception_type": "RuntimeError",
                "exception_message": "out of memory"
            }]]
        }),
    };
    json!({prompt_id: {"status": status, "outputs": outputs}})
}

fn header_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
}

async fn start(scenario: Scenario) -> MockEngine {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let captured = Arc::new(Mutex::new(Captured::default()));
    let server_captured = captured.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let scenario = scenario.clone();
            let captured = server_captured.clone();
            tokio::spawn(async move {
                let mut buffer = Vec::new();
                let mut chunk = [0_u8; 8192];
                let mut end = None;
                loop {
                    let read = socket.read(&mut chunk).await.unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                    if end.is_none() {
                        end = header_end(&buffer);
                    }
                    let Some(header) = end else {
                        continue;
                    };
                    let head = String::from_utf8_lossy(&buffer[..header]);
                    let length = head
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            (name.eq_ignore_ascii_case("content-length"))
                                .then(|| value.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if buffer.len() >= header + length {
                        break;
                    }
                }
                let Some(header) = end else {
                    return;
                };
                let head = String::from_utf8_lossy(&buffer[..header]).to_string();
                let body = buffer[header..].to_vec();
                let mut request = head.lines().next().unwrap_or("").split_whitespace();
                let _method = request.next().unwrap_or("GET");
                let path = request.next().unwrap_or("/");
                let path = path.split('?').next().unwrap_or("/").to_string();
                let mut status = "200 OK";
                let mut content_type = "application/json";
                let mut payload: Vec<u8>;
                if let Some(class) = path.strip_prefix("/object_info/") {
                    if scenario.missing.iter().any(|name| name == class) {
                        payload = json!({}).to_string().into_bytes();
                    } else {
                        payload = class_info(&scenario, class).to_string().into_bytes();
                    }
                } else if path == "/queue" {
                    captured.lock().unwrap().queue_calls += 1;
                    payload = json!({"queue_running": [], "queue_pending": []})
                        .to_string()
                        .into_bytes();
                } else if path == "/prompt" {
                    let prompt: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    captured.lock().unwrap().prompts.push(prompt);
                    payload = json!({"prompt_id": "prompt-control-1"})
                        .to_string()
                        .into_bytes();
                } else if let Some(prompt_id) = path.strip_prefix("/history/") {
                    captured.lock().unwrap().history_calls += 1;
                    if !scenario.history_delay.is_zero() {
                        tokio::time::sleep(scenario.history_delay).await;
                    }
                    payload = history_entry(&scenario, prompt_id).to_string().into_bytes();
                } else if path == "/view" {
                    captured.lock().unwrap().view_calls += 1;
                    content_type = "application/octet-stream";
                    payload = scenario.output.clone();
                } else if path == "/upload/image" {
                    // The graphs read the approved source path directly, so an
                    // upload here is a regression the tests would notice.
                    payload = json!({"name": "unexpected.png"}).to_string().into_bytes();
                } else {
                    status = "404 Not Found";
                    payload = json!({"error": "not found"}).to_string().into_bytes();
                }
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                let mut bytes = response.into_bytes();
                bytes.append(&mut payload);
                let _ = socket.write_all(&bytes).await;
            });
        }
    });
    MockEngine {
        origin: format!("http://{address}"),
        captured,
    }
}

fn state(home: &Path, comfy: &str) -> Arc<AppState> {
    let mut config = Config::load(Some(home.to_path_buf()));
    config
        .set_setting("comfy_url", Value::String(comfy.to_string()))
        .unwrap();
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

async fn post(app: &axum::Router, cookie: &str, uri: &str, body: Value) -> Value {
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
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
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

fn encode_png(width: u32, height: u32) -> Vec<u8> {
    let picture = image::RgbImage::from_fn(width, height, |x, y| {
        image::Rgb([
            (x * 255 / width.max(1)) as u8,
            (y * 255 / height.max(1)) as u8,
            90,
        ])
    });
    let mut bytes = Vec::new();
    picture
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    bytes
}

fn write_picture(fixture: &Fixture, name: &str) -> PathBuf {
    let media = fixture.folder.join("media");
    std::fs::create_dir_all(&media).unwrap();
    let path = media.join(name);
    std::fs::write(&path, encode_png(32, 24)).unwrap();
    path
}

fn ffmpeg(args: &[&str]) -> bool {
    std::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error"])
        .args(args)
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn tiny_source(path: &Path) -> bool {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc=size=64x48:rate=10:duration=0.5",
        "-pix_fmt",
        "yuv420p",
        "-y",
        path.to_str().unwrap(),
    ])
}

fn tiny_depth(path: &Path) -> bool {
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=64x48:rate=10:duration=0.5,format=gray",
        "-c:v",
        "libx264",
        "-crf",
        "18",
        "-pix_fmt",
        "yuv420p",
        "-y",
        path.to_str().unwrap(),
    ])
}

fn extract_body(fixture: &Fixture, path: &Path, layers: Value) -> Value {
    json!({
        "schema": "studio.control-layers/1",
        "owner_scope": format!("film_owner:{}", fixture.project_id),
        "path": path.to_string_lossy(),
        "project_ref": {"project_id": fixture.project_id},
        "layers": layers,
        "wait_ms": 20_000
    })
}

fn prompt(scenario: &MockEngine) -> Value {
    scenario.captured.lock().unwrap().prompts[0].clone()
}

#[tokio::test]
async fn edges_image_matches_the_canny_graph_and_answers_from_the_cache() {
    let fixture = project_fixture("Control edges film");
    let source = write_picture(&fixture, "still.png");
    let engine = start(Scenario::image(encode_png(48, 32))).await;
    let app_state = state(fixture.home.path(), &engine.origin);
    let app = build_app(app_state.clone());
    let cookie = cookie(&app, &app_state).await;

    let value = post(
        &app,
        &cookie,
        "/api/media/control/extract",
        extract_body(&fixture, &source, json!(["edges"])),
    )
    .await;
    assert_eq!(value["state"], "done", "{value}");
    assert_eq!(value["done"][0], "edges");
    let item = &value["items"][0];
    assert_eq!(item["layer"], "edges");
    assert_eq!(item["extractor"], "canny-aux-100-200/1");
    assert_eq!(item["kind"], "image");
    assert_eq!(item["width"], 48);
    assert_eq!(item["height"], 32);
    assert_eq!(item["range_in"], Value::Null);
    assert_eq!(item["source_path"], source.to_string_lossy().as_ref());
    assert!(item["item_id"].as_str().unwrap().starts_with("file:"));
    assert!(Path::new(item["path"].as_str().unwrap()).is_file());
    assert_eq!(engine.captured.lock().unwrap().view_calls, 1);
    assert_eq!(engine.captured.lock().unwrap().queue_calls, 1);

    let body = prompt(&engine);
    let graph = &body["prompt"];
    assert_eq!(graph["1"]["class_type"], "VHS_LoadImagePath");
    assert_eq!(
        graph["1"]["inputs"]["image"],
        source.to_string_lossy().as_ref()
    );
    assert_eq!(graph["2"]["class_type"], "CannyEdgePreprocessor");
    assert_eq!(graph["2"]["inputs"]["low_threshold"], 100);
    assert_eq!(graph["2"]["inputs"]["high_threshold"], 200);
    assert_eq!(graph["2"]["inputs"]["resolution"], 1024);
    assert_eq!(graph["9"]["class_type"], "PreviewImage");

    let again = post(
        &app,
        &cookie,
        "/api/media/control/extract",
        extract_body(&fixture, &source, json!(["edges"])),
    )
    .await;
    assert_eq!(again["state"], "done");
    assert_eq!(again["items"][0]["item_id"], item["item_id"]);
    assert_eq!(engine.captured.lock().unwrap().prompts.len(), 1);
    assert_eq!(engine.captured.lock().unwrap().view_calls, 1);
}

#[tokio::test]
async fn depth_image_uses_da2_at_1024_without_levelling() {
    let fixture = project_fixture("Control depth image film");
    let source = write_picture(&fixture, "still.png");
    let engine = start(Scenario::image(encode_png(32, 24))).await;
    let state = state(fixture.home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let value = post(
        &app,
        &cookie,
        "/api/media/control/extract",
        extract_body(&fixture, &source, json!(["depth"])),
    )
    .await;
    assert_eq!(value["state"], "done", "{value}");
    let item = &value["items"][0];
    assert_eq!(item["extractor"], "da2-vitl-levelled/2");
    assert_eq!(item["kind"], "image");
    assert!(item.get("levelled").is_none());
    let graph = prompt(&engine)["prompt"].clone();
    assert_eq!(graph["1"]["class_type"], "VHS_LoadImagePath");
    assert_eq!(graph["2"]["class_type"], "DepthAnythingV2Preprocessor");
    assert_eq!(graph["2"]["inputs"]["ckpt_name"], DEPTH_MODEL);
    assert_eq!(graph["2"]["inputs"]["resolution"], 1024);
    assert_eq!(graph["9"]["class_type"], "PreviewImage");
}

#[tokio::test]
async fn depth_reports_a_missing_model_before_submitting() {
    let fixture = project_fixture("Control depth model film");
    let source = write_picture(&fixture, "still.png");
    let mut scenario = Scenario::image(encode_png(32, 24));
    scenario.missing_models.push(DEPTH_MODEL.to_string());
    let engine = start(scenario).await;
    let state = state(fixture.home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let value = post(
        &app,
        &cookie,
        "/api/media/control/extract",
        extract_body(&fixture, &source, json!(["depth"])),
    )
    .await;
    assert_eq!(value["state"], "failed", "{value}");
    assert_eq!(value["problems"][0]["code"], "model_missing");
    assert_eq!(
        value["problems"][0]["message"],
        format!("The depth model is missing ({DEPTH_MODEL}).")
    );
    assert!(engine.captured.lock().unwrap().prompts.is_empty());
    assert_eq!(engine.captured.lock().unwrap().queue_calls, 0);
}

#[tokio::test]
async fn pose_image_writes_keypoints_and_keeps_them_out_of_the_public_item() {
    let fixture = project_fixture("Control pose film");
    let source = write_picture(&fixture, "still.png");
    let keypoints = json!([{
        "canvas_width": 32,
        "canvas_height": 24,
        "people": [{
            "pose_keypoints_2d": [
                16, 12, 0.9,
                8, 8, 0.8,
                24, 16, 0.7
            ]
        }]
    }]);
    let mut scenario = Scenario::image(encode_png(32, 24));
    scenario.text = Some(keypoints.to_string());
    let engine = start(scenario).await;
    let state = state(fixture.home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let value = post(
        &app,
        &cookie,
        "/api/media/control/extract",
        extract_body(&fixture, &source, json!(["pose"])),
    )
    .await;
    assert_eq!(value["state"], "done", "{value}");
    let item = &value["items"][0];
    assert_eq!(item["extractor"], "sdpose-rtdetr/1");
    assert_eq!(item["people_frames"], 1);
    assert_eq!(item["kind"], "image");
    assert!(item.get("keypoints").is_none());
    let keypoints_path = value["items"][0]
        .get("keypoints_path")
        .and_then(Value::as_str);
    // The path is private bookkeeping; recover it from the store on disk.
    assert!(keypoints_path.is_none());

    let graph = prompt(&engine)["prompt"].clone();
    assert_eq!(graph["1"]["class_type"], "VHS_LoadImagePath");
    assert_eq!(graph["3"]["class_type"], "ResizeImageMaskNode");
    assert_eq!(graph["4"]["class_type"], "CheckpointLoaderSimple");
    assert_eq!(graph["4"]["inputs"]["ckpt_name"], POSE_CHECKPOINT);
    assert_eq!(graph["5"]["class_type"], "UNETLoader");
    assert_eq!(graph["5"]["inputs"]["unet_name"], POSE_DETECTOR);
    assert_eq!(graph["6"]["class_type"], "RTDETR_detect");
    assert_eq!(graph["6"]["inputs"]["class_name"], "person");
    assert_eq!(graph["7"]["class_type"], "SDPoseKeypointExtractor");
    assert_eq!(graph["2"]["class_type"], "SDPoseDrawKeypoints");
    assert_eq!(graph["2"]["inputs"]["score_threshold"], 0.51);
    assert_eq!(graph["8"]["class_type"], "PreviewAny");
    assert_eq!(graph["9"]["class_type"], "PreviewImage");

    let control_root = fixture.folder.join("media/control");
    let stored = std::fs::read_dir(&control_root)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.to_string_lossy().ends_with(".keypoints.json"))
        .expect("keypoints file");
    let written: Value = serde_json::from_str(&std::fs::read_to_string(stored).unwrap()).unwrap();
    assert_eq!(written[0]["people"][0]["pose_keypoints_2d"][2], 0.9);

    let listed = post(
        &app,
        &cookie,
        "/api/media/control/list",
        json!({
            "schema": "studio.control-layers/1",
            "owner_scope": format!("film_owner:{}", fixture.project_id)
        }),
    )
    .await;
    assert_eq!(listed["count"], 1);
    assert!(listed["groups"][0]["items"][0].get("keypoints").is_none());
}

#[tokio::test]
async fn pose_without_people_is_a_no_person_problem() {
    let fixture = project_fixture("Control no person film");
    let source = write_picture(&fixture, "still.png");
    let engine = start(Scenario::image(encode_png(32, 24))).await;
    let state = state(fixture.home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let value = post(
        &app,
        &cookie,
        "/api/media/control/extract",
        extract_body(&fixture, &source, json!(["pose"])),
    )
    .await;
    assert_eq!(value["state"], "failed", "{value}");
    assert_eq!(value["problems"][0]["code"], "no_person");
    assert_eq!(
        value["problems"][0]["message"],
        "No person was found in this picture."
    );
    // The reference downloads the drawn frame before it reads the keypoints.
    assert_eq!(engine.captured.lock().unwrap().view_calls, 1);
}

#[tokio::test]
async fn nodes_are_checked_fail_closed_and_a_down_engine_is_reported() {
    let fixture = project_fixture("Control missing film");
    let source = write_picture(&fixture, "still.png");
    let mut scenario = Scenario::image(encode_png(32, 24));
    scenario.missing.push("SDPoseKeypointExtractor".to_string());
    let engine = start(scenario).await;
    let app_state = state(fixture.home.path(), &engine.origin);
    let app = build_app(app_state.clone());
    let session = cookie(&app, &app_state).await;

    let value = post(
        &app,
        &session,
        "/api/media/control/extract",
        extract_body(&fixture, &source, json!(["pose"])),
    )
    .await;
    assert_eq!(value["state"], "failed", "{value}");
    assert_eq!(value["problems"][0]["code"], "node_missing");
    assert!(value["problems"][0]["message"]
        .as_str()
        .unwrap()
        .contains("SDPoseKeypointExtractor"));
    assert!(engine.captured.lock().unwrap().prompts.is_empty());

    let dead = state(fixture.home.path(), "http://127.0.0.1:1");
    let dead_app = build_app(dead.clone());
    let dead_cookie = cookie(&dead_app, &dead).await;
    let value = post(
        &dead_app,
        &dead_cookie,
        "/api/media/control/extract",
        extract_body(&fixture, &source, json!(["edges"])),
    )
    .await;
    assert_eq!(value["state"], "failed", "{value}");
    assert_eq!(value["problems"][0]["code"], "comfy_down");
    assert_eq!(value["problems"][0]["message"], "ComfyUI is not running.");
}

#[tokio::test]
async fn depth_video_is_levelled_through_the_engine_graph() {
    let fixture = project_fixture("Control depth video film");
    let source = fixture.folder.join("media/clip.mp4");
    let depth = fixture.folder.join("engine-depth.mp4");
    if !tiny_source(&source) || !tiny_depth(&depth) {
        return;
    }
    let bytes = std::fs::read(&depth).unwrap();
    let engine = start(Scenario::video(bytes)).await;
    let state = state(fixture.home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let mut body = extract_body(&fixture, &source, json!(["depth"]));
    body["range_in"] = json!(0.1);
    body["range_out"] = json!(0.4);
    let value = post(&app, &cookie, "/api/media/control/extract", body.clone()).await;
    assert_eq!(value["state"], "done", "{value}");
    let item = &value["items"][0];
    assert_eq!(item["kind"], "video");
    assert_eq!(item["levelled"], true);
    assert_eq!(item["extractor"], "da2-vitl-levelled/2");
    assert_eq!(item["range_in"], 0.1);
    assert_eq!(item["range_out"], 0.4);
    assert_eq!(item["fps"], 10.0);
    assert!(item["frames"].as_i64().unwrap() > 0);
    assert!(Path::new(item["path"].as_str().unwrap()).is_file());

    let graph = prompt(&engine)["prompt"].clone();
    assert_eq!(graph["1"]["class_type"], "VHS_LoadVideoPath");
    assert_eq!(graph["1"]["inputs"]["skip_first_frames"], 1);
    assert_eq!(graph["1"]["inputs"]["frame_load_cap"], 3);
    assert_eq!(graph["2"]["class_type"], "DepthAnythingV2Preprocessor");
    assert_eq!(graph["2"]["inputs"]["ckpt_name"], DEPTH_MODEL);
    assert_eq!(graph["2"]["inputs"]["resolution"], 512);
    assert_eq!(graph["9"]["class_type"], "VHS_VideoCombine");
    assert_eq!(graph["9"]["inputs"]["format"], "video/h264-mp4");
    assert_eq!(graph["9"]["inputs"]["frame_rate"], 10.0);

    let again = post(&app, &cookie, "/api/media/control/extract", body).await;
    assert_eq!(again["state"], "done");
    assert_eq!(again["items"][0]["item_id"], item["item_id"]);
    assert_eq!(engine.captured.lock().unwrap().prompts.len(), 1);
}

#[tokio::test]
async fn camera_video_writes_the_sentence_and_its_evidence() {
    let fixture = project_fixture("Control camera film");
    let source = fixture.folder.join("media/clip.mp4");
    if !tiny_source(&source) {
        return;
    }
    let engine = start(Scenario::image(encode_png(32, 24))).await;
    let state = state(fixture.home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let value = post(
        &app,
        &cookie,
        "/api/media/control/extract",
        extract_body(&fixture, &source, json!(["camera"])),
    )
    .await;
    assert_eq!(value["state"], "done", "{value}");
    let item = &value["items"][0];
    assert_eq!(item["kind"], "text");
    assert_eq!(item["extractor"], "subject-masked-solve/3");
    assert_eq!(item["source_kind"], "video");
    assert!(item["sentence"].as_str().unwrap().len() > 10);
    assert!(item["camera"]["moves"].is_array());
    assert!(item["camera"]["confidence"].is_number());
    assert!(item["camera"]["reliable"].is_boolean());
    assert!(item["camera"]["shake"].is_number());
    assert_eq!(item["camera"]["subject_masked"], false);
    let path = Path::new(item["path"].as_str().unwrap());
    assert!(path.is_file());
    let facts: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(facts["sentence"], item["sentence"]);
    assert!(facts["samples"].as_i64().unwrap() >= 2);
    assert!(facts["summary"]["panPixels"].is_number());

    let again = post(
        &app,
        &cookie,
        "/api/media/control/extract",
        extract_body(&fixture, &source, json!(["camera"])),
    )
    .await;
    assert_eq!(again["state"], "done");
    assert_eq!(again["items"][0]["item_id"], item["item_id"]);
}

#[tokio::test]
async fn an_execution_error_is_a_job_failure_with_the_engine_sentence() {
    let fixture = project_fixture("Control error film");
    let source = write_picture(&fixture, "still.png");
    let mut scenario = Scenario::image(encode_png(32, 24));
    scenario.history = HistoryMode::Error;
    let engine = start(scenario).await;
    let state = state(fixture.home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let value = post(
        &app,
        &cookie,
        "/api/media/control/extract",
        extract_body(&fixture, &source, json!(["edges"])),
    )
    .await;
    assert_eq!(value["state"], "failed", "{value}");
    assert_eq!(value["problems"][0]["code"], "job_failed");
    assert_eq!(
        value["problems"][0]["message"],
        "ComfyUI could not make the control layer: out of memory"
    );
    assert_eq!(engine.captured.lock().unwrap().view_calls, 0);
}

#[tokio::test]
async fn stop_finishes_the_running_layer_and_makes_none_after_it() {
    let fixture = project_fixture("Control stop film");
    let source = write_picture(&fixture, "still.png");
    let mut scenario = Scenario::image(encode_png(32, 24));
    scenario.history_delay = Duration::from_millis(400);
    let engine = start(scenario).await;
    let state = state(fixture.home.path(), &engine.origin);
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let scope = format!("film_owner:{}", fixture.project_id);

    let mut body = extract_body(&fixture, &source, json!(["edges", "depth"]));
    body["wait_ms"] = json!(0);
    let started = post(&app, &cookie, "/api/media/control/extract", body).await;
    let job_id = started["job_id"].as_str().unwrap().to_string();
    for _ in 0..60 {
        let value = post(
            &app,
            &cookie,
            "/api/media/control/status",
            json!({
                "schema": "studio.control-layers/1",
                "owner_scope": scope,
                "job_id": job_id,
                "wait_ms": 0
            }),
        )
        .await;
        if value["state"] == "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let stopped = post(
        &app,
        &cookie,
        "/api/media/control/stop",
        json!({
            "schema": "studio.control-layers/1",
            "owner_scope": scope,
            "job_id": job_id
        }),
    )
    .await;
    assert_eq!(stopped["state"], "running", "{stopped}");
    let final_value = post(
        &app,
        &cookie,
        "/api/media/control/status",
        json!({
            "schema": "studio.control-layers/1",
            "owner_scope": scope,
            "job_id": job_id,
            "wait_ms": 5_000
        }),
    )
    .await;
    assert_eq!(final_value["state"], "stopped", "{final_value}");
    assert_eq!(final_value["done"], json!(["depth"]));
    assert_eq!(final_value["items"].as_array().unwrap().len(), 1);
    assert_eq!(engine.captured.lock().unwrap().prompts.len(), 1);
}
