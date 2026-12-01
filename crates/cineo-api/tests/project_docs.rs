use std::sync::Arc;
use std::time::UNIX_EPOCH;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use cineo_api::{build_app, AppState};
use cineo_store::{Config, Layout};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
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

async fn body(response: axum::response::Response) -> Value {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[tokio::test]
async fn subtitles_read_apply_export_frame_and_transcribe_from_cached_words() {
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let folder = projects.path().join("Subtitle film");
    std::fs::create_dir_all(&folder).unwrap();
    let created = cineo_store::project::create_project_with_roots(
        home.path(),
        &folder,
        "Subtitle film",
        &[folder.to_string_lossy().to_string()],
    )
    .unwrap();
    let project_id = created.project_id.clone();
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let reference = json!({"project_id": project_id});

    let read = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/subtitles/read",
            json!({"project_ref": reference}),
        ))
        .await
        .unwrap();
    assert_eq!(read.status(), StatusCode::OK);
    let value = body(read).await;
    assert_eq!(value["ok"], true);
    assert_eq!(value["revision"], 0);
    assert_eq!(value["timeline_id"], "tl_1");
    assert_eq!(value["rate"], json!({"num": 24, "den": 1}));
    assert_eq!(value["total_frames"], 0);
    assert_eq!(value["track"]["rules"]["max_chars"], 42);
    assert_eq!(value["cues"], json!([]));

    let applied = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/subtitles/apply",
            json!({
                "project_ref": reference,
                "expected_revision": 0,
                "ops": [{"op": "add", "start": 24, "end": 72, "text": "Hello there"}]
            }),
        ))
        .await
        .unwrap();
    let applied = body(applied).await;
    assert_eq!(applied["ok"], true);
    assert_eq!(applied["revision"], 1);
    assert_eq!(applied["cues"].as_array().unwrap().len(), 1);
    assert_eq!(applied["cues"][0]["lines"], json!(["Hello there"]));
    assert_eq!(applied["states"][0]["start"], 24);
    assert_eq!(applied["results"][0]["op"], "add");
    let cue = applied["cues"][0]["id"].as_str().unwrap().to_string();

    let conflicted = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/subtitles/apply",
            json!({
                "project_ref": reference,
                "expected_revision": 0,
                "ops": [{"op": "add", "start": 0, "end": 24, "text": "Stale"}]
            }),
        ))
        .await
        .unwrap();
    let conflicted = body(conflicted).await;
    assert_eq!(conflicted["ok"], false);
    assert_eq!(conflicted["reason_code"], "subtitles_conflict");
    assert_eq!(conflicted["revision"], 1);

    let framed = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/subtitles/frame",
            json!({"project_ref": reference, "cue": cue}),
        ))
        .await
        .unwrap();
    let framed = body(framed).await;
    assert_eq!(framed["ok"], true);
    assert_eq!(framed["width"], 1280);
    assert_eq!(framed["height"], 704);
    assert_eq!(framed["key"].as_str().unwrap().len(), 32);
    let png = base64_image(&framed["png_base64"]);
    assert!(png.starts_with(&[0x89, b'P', b'N', b'G']));
    assert_eq!(&png[16..20], &[0, 0, 5, 0]);

    let exported = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/subtitles/export",
            json!({"project_ref": reference, "format": "srt"}),
        ))
        .await
        .unwrap();
    let exported = body(exported).await;
    assert_eq!(exported["ok"], true);
    assert_eq!(exported["file"], "output/Cut-1.srt");
    assert_eq!(exported["format"], "srt");
    assert_eq!(exported["cues"], 1);
    assert_eq!(exported["revision"], 1);
    assert_eq!(
        exported["text"],
        "1\n00:00:01,000 --> 00:00:03,000\nHello there\n"
    );
    assert!(folder.join("output/Cut-1.srt").is_file());

    let outside = projects.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let refused = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/subtitles/export",
            json!({
                "project_ref": reference,
                "folder": outside.to_string_lossy()
            }),
        ))
        .await
        .unwrap();
    let refused = body(refused).await;
    assert_eq!(refused["ok"], false);
    assert_eq!(refused["reason_code"], "folder_outside_roots");

    let cleared = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/subtitles/apply",
            json!({
                "project_ref": reference,
                "expected_revision": 1,
                "ops": [{"op": "delete", "id": cue}]
            }),
        ))
        .await
        .unwrap();
    let cleared = body(cleared).await;
    assert_eq!(cleared["revision"], 2);
    assert_eq!(cleared["cues"], json!([]));

    // The cut the transcription reads: 120 frames of picture and one sound file.
    let media = folder.join("dialogue.wav");
    std::fs::write(&media, b"not really audio, only its bytes are hashed").unwrap();
    let sha = sha256(&std::fs::read(&media).unwrap());
    let metadata = std::fs::metadata(&media).unwrap();
    let mtime = metadata
        .modified()
        .unwrap()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64;
    let index = home
        .path()
        .join("hermes/film-suite/timeline-footage")
        .join(format!("{project_id}.json"));
    std::fs::create_dir_all(index.parent().unwrap()).unwrap();
    std::fs::write(
        &index,
        serde_json::to_vec(&json!({
            "schema": "studio.footage-index/1",
            "project_id": project_id,
            "files": {
                (sha.clone()): {
                    "path": media.to_string_lossy(),
                    "size": metadata.len(),
                    "mtime_ns": mtime,
                    "name": "dialogue.wav",
                    "facts": {}
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let cache = home
        .path()
        .join("hermes/film-suite/subtitles-asr")
        .join(format!("{sha}.json"));
    std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
    std::fs::write(
        &cache,
        serde_json::to_vec(&json!({
            "language": "en",
            "words": [
                {"w": "Hello", "start": 0.0, "end": 0.5},
                {"w": "world", "start": 0.6, "end": 1.0}
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    let timeline = json!({
        "active": "tl_1",
        "timelines": [{
            "id": "tl_1",
            "name": "Cut 1",
            "rate": {"num": 24, "den": 1},
            "format": {"width": 640, "height": 360, "fit": "fit"},
            "start_tc_frame": 86400,
            "tracks": [
                {"id": "V1", "kind": "video", "role": "storyline", "enabled": true, "locked": false,
                 "items": [{"id": "c1", "type": "clip", "duration_frames": 120}]},
                {"id": "V2", "kind": "video", "role": "overlay", "enabled": true, "locked": false, "items": []},
                {"id": "M1", "kind": "music", "enabled": true, "locked": false, "music": null},
                {"id": "A1", "kind": "audio", "role": "dialogue", "enabled": true, "locked": false, "mute": false,
                 "items": [
                     {"id": "a1", "type": "clip", "source": {"kind": "media", "ref": format!("file:{sha}")},
                      "record_start_frame": 0, "duration_frames": 120, "source_in_frame": 0,
                      "source_rate": {"num": 24, "den": 1}, "enabled": true}
                 ]}
            ],
            "transitions": [],
            "markers": []
        }],
        "slots": []
    });
    cineo_store::project::write_timeline(
        home.path(),
        &project_id,
        Some(folder.to_string_lossy().as_ref()),
        0,
        timeline,
        "Timeline",
        "artist",
        "test",
    )
    .unwrap();

    let transcribed = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/subtitles/transcribe",
            json!({"project_ref": reference, "wait_ms": 10_000}),
        ))
        .await
        .unwrap();
    let transcribed = body(transcribed).await;
    assert_eq!(transcribed["ok"], true, "{transcribed}");
    assert_eq!(transcribed["state"], "done");
    assert_eq!(transcribed["progress"], 1.0);
    assert_eq!(transcribed["result"]["words"], 2);
    assert_eq!(transcribed["result"]["cues"], 1);
    assert_eq!(transcribed["result"]["language"], "en");
    assert_eq!(transcribed["result"]["replaced"], 0);
    assert_eq!(transcribed["result"]["added"], 1);
    assert_eq!(transcribed["result"]["revision"], 3);
    let job_id = transcribed["job_id"].as_str().unwrap().to_string();

    let status = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/subtitles/transcribe/status",
            json!({"job_id": job_id}),
        ))
        .await
        .unwrap();
    let status = body(status).await;
    assert_eq!(status["state"], "done");
    assert_eq!(status["reason_code"], Value::Null);

    let reread = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/subtitles/read",
            json!({"project_ref": reference}),
        ))
        .await
        .unwrap();
    let reread = body(reread).await;
    assert_eq!(reread["revision"], 3);
    assert_eq!(reread["total_frames"], 120);
    assert_eq!(reread["cues"].as_array().unwrap().len(), 1);
    assert_eq!(reread["cues"][0]["text"], "Hello world");
    assert_eq!(reread["cues"][0]["start"], 0);
    assert_eq!(reread["cues"][0]["end"], 36);
    assert_eq!(reread["cues"][0]["by"], "transcription");
    let on_disk: Value =
        serde_json::from_slice(&std::fs::read(folder.join("state/subtitles.json")).unwrap())
            .unwrap();
    assert_eq!(on_disk["schema"], "studio.subtitles/1");
    assert_eq!(on_disk["revision"], 3);
}

fn base64_image(value: &Value) -> Vec<u8> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(value.as_str().unwrap())
        .unwrap()
}

#[tokio::test]
async fn chain_create_guide_marks_plan_read_and_refusals() {
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let folder = projects.path().join("Chain film");
    std::fs::create_dir_all(&folder).unwrap();
    let created = cineo_store::project::create_project_with_roots(
        home.path(),
        &folder,
        "Chain film",
        &[folder.to_string_lossy().to_string()],
    )
    .unwrap();
    let project_id = created.project_id.clone();
    let clip = folder.join("guide.mp4");
    if !std::process::Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=320x240:rate=24:duration=2",
            "-pix_fmt",
            "yuv420p",
            "-y",
            clip.to_str().unwrap(),
        ])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
    {
        return;
    }
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let reference = json!({"project_id": project_id});
    let step_args = json!({
        "prompt": "A lighthouse in fog",
        "duration_seconds": 4,
        "seed": 42,
        "aspect_ratio": "16:9 (Widescreen)",
        "megapixels": 0.4,
        "steps": 8,
        "sampler_name": "euler",
        "scheduler": "simple"
    });
    let create_ops = json!([
        {"op": "create", "label": "Harbour"},
        {"op": "set_guide", "path": clip.to_string_lossy(), "approved_roots": [folder.to_string_lossy()]},
        {"op": "add_mark", "frame": 12, "label": "Opening"},
        {"op": "set_step", "target_id": "minimax-h3-frames-v1", "args": step_args}
    ]);
    let applied = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/chain/apply",
            json!({
                "project_ref": reference,
                "expected_revision": 0,
                "ops": create_ops,
                "by": "artist",
                "request_id": "request-0001",
                "reason": "first plan"
            }),
        ))
        .await
        .unwrap();
    let applied = body(applied).await;
    assert_eq!(applied["revision"], 1, "{applied}");
    assert_eq!(applied["chain"]["label"], "Harbour");
    assert_eq!(applied["chain"]["marks"].as_array().unwrap().len(), 1);
    assert_eq!(applied["chain"]["marks"][0]["frame"], 12);
    assert_eq!(applied["chain"]["marks"][0]["picture"]["kind"], "still");
    assert_eq!(applied["status"]["ready"], true, "{applied}");
    assert_eq!(applied["replayed"], false);
    let chain_id = applied["chain"]["chain_id"].as_str().unwrap().to_string();
    assert!(chain_id.starts_with("ch-"));

    let replay = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/chain/apply",
            json!({
                "project_ref": reference,
                "expected_revision": 0,
                "ops": create_ops,
                "by": "artist",
                "request_id": "request-0001"
            }),
        ))
        .await
        .unwrap();
    let replay = body(replay).await;
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["revision"], 1);

    let reused = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/chain/apply",
            json!({
                "project_ref": reference,
                "expected_revision": 1,
                "ops": [{"op": "clear_guide"}],
                "request_id": "request-0001"
            }),
        ))
        .await
        .unwrap();
    let reused = body(reused).await;
    assert_eq!(reused["error"]["code"], "request_id_reused");

    let stale = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/chain/apply",
            json!({
                "project_ref": reference,
                "chain_id": chain_id,
                "expected_revision": 0,
                "ops": [{"op": "clear_guide"}]
            }),
        ))
        .await
        .unwrap();
    let stale = body(stale).await;
    assert_eq!(stale["error"]["code"], "chain_conflict");
    assert_eq!(stale["error"]["retryable"], true);

    let read = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/chain/read",
            json!({"project_ref": reference, "chain_id": chain_id}),
        ))
        .await
        .unwrap();
    let read = body(read).await;
    assert_eq!(read["chain_id"], chain_id);
    assert_eq!(read["status"]["ready"], true);
    assert_eq!(read["status"]["stale"], json!([]));

    let list = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/chain/list",
            json!({"project_ref": reference}),
        ))
        .await
        .unwrap();
    let list = body(list).await;
    assert_eq!(list["chains"].as_array().unwrap().len(), 1);
    assert_eq!(list["chains"][0]["chain_id"], chain_id);
    assert_eq!(list["chains"][0]["marks"], 1);
    assert_eq!(list["chains"][0]["takes"], 0);
    assert_eq!(list["chains"][0]["stale"], false);

    let plan = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/chain/plan",
            json!({"project_ref": reference, "chain_id": chain_id}),
        ))
        .await
        .unwrap();
    let plan = body(plan).await;
    assert_eq!(plan["support"]["supported"], true, "{plan}");
    assert_eq!(plan["submit_args"]["target_id"], "minimax-h3-frames-v1");
    assert_eq!(
        plan["submit_args"]["client_request_id"],
        format!("chain-{chain_id}-r1")
    );
    assert_eq!(plan["submit_args"]["args"]["keyframes"][0]["frame"], 12);
    assert_eq!(
        plan["submit_args"]["args"]["keyframes"][0]["source"],
        applied["chain"]["marks"][0]["picture"]["path"]
    );
    assert_eq!(plan["submit_args"]["provider_id"], "comfyui-local");
    assert_eq!(plan["inputs_sha256"].as_str().unwrap().len(), 64);

    let unknown_take = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/chain/measure",
            json!({
                "project_ref": reference,
                "chain_id": chain_id,
                "studio_job_id": "studio:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            }),
        ))
        .await
        .unwrap();
    let unknown_take = body(unknown_take).await;
    assert_eq!(unknown_take["error"]["code"], "take_unknown");

    let shoot = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/chain/shoot",
            json!({
                "project_ref": reference,
                "chain_id": chain_id,
                "expected_revision": 1,
                "client_request_id": "shoot-0001"
            }),
        ))
        .await
        .unwrap();
    let shoot = body(shoot).await;
    if shoot.get("error").is_some() {
        assert_eq!(shoot["error"]["code"], "submit_failed");
        assert!(shoot["error"]["retryable"].is_boolean());
    } else {
        assert!(shoot["studio_job_id"].is_string());
    }
}

#[tokio::test]
async fn film_image_preview_prepare_execute_inspect_and_status() {
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let folder = projects.path().join("Film image film");
    std::fs::create_dir_all(&folder).unwrap();
    let created = cineo_store::project::create_project_with_roots(
        home.path(),
        &folder,
        "Film image film",
        &[folder.to_string_lossy().to_string()],
    )
    .unwrap();
    let project_id = created.project_id.clone();
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let context = format!("imgctx_{}", "1".repeat(32));
    let work = format!("imgwork_{}", "2".repeat(32));
    let revision = format!("imgrev_{}", "3".repeat(32));
    let material = format!("imgmat_{}", "4".repeat(32));
    let preview_body = json!({
        "schema": "studio.image-operation/2",
        "kind": "film_image_preview_new_reference",
        "branch_version": "new_reference/1",
        "expected_revision": 0,
        "target_scope": {
            "scope_kind": "film_binding_new_reference",
            "project_id": project_id,
            "binding_id": null,
            "film_reference_id": null
        },
        "label": "Harbour still",
        "source_context_id": context,
        "source_work_id": work,
        "source_revision_id": revision
    });

    // First call enrolls the profile key and reports the missing image source.
    let first = body(
        app.clone()
            .oneshot(post(
                &cookie,
                "/api/projects/film-image/preview",
                preview_body.clone(),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(first["reason_code"], "image_source_unavailable");
    let enrollment_path = home
        .path()
        .join("hermes/film-suite/receipt-key/enrollment-v1.json");
    let enrollment: Value =
        serde_json::from_slice(&std::fs::read(&enrollment_path).unwrap()).unwrap();
    let enrollment_id = enrollment["enrollment_id"].as_str().unwrap().to_string();
    let fingerprint = enrollment["receipt_key_fingerprint"]
        .as_str()
        .unwrap()
        .to_string();
    std::fs::create_dir_all(
        home.path()
            .join("hermes/film-suite/image-contexts")
            .join(
                context
                    .strip_prefix("imgctx_")
                    .map(|_| context.clone())
                    .unwrap(),
            )
            .join("state"),
    )
    .unwrap();
    let image_state = json!({
        "schema": "studio.image-state/2",
        "context_id": context,
        "revision": 1,
        "updated_at": "2026-01-01T00:00:00Z",
        "receipt_key_enrollment_id": enrollment_id,
        "receipt_key_fingerprint": fingerprint,
        "state": {
            "works": [{
                "work_id": work,
                "name": "Harbour",
                "draft": {"draft_generation": 0, "references": [], "alternatives": [], "intent": ""},
                "saved_revisions": [{
                    "revision_id": revision,
                    "work_id": work,
                    "parent_revision_id": null,
                    "saved_at": "2026-01-01T00:00:00Z",
                    "content": {
                        "references": [],
                        "alternatives": [{"material_id": material}],
                        "intent": "Harbour still"
                    },
                    "selected_artifact": material,
                    "material_ids": [material]
                }]
            }],
            "materials": [{
                "material_id": material,
                "sha256": "a".repeat(64),
                "media_type": "image",
                "label": "Harbour still",
                "availability": "available"
            }],
            "receipts": [],
            "receipt_floor_at": "2026-01-01T00:00:00Z"
        }
    });
    let image_file = home
        .path()
        .join("hermes/film-suite/image-contexts")
        .join(context.clone())
        .join("state")
        .join(format!("r{:020}-imgop_{}.json", 1, "5".repeat(32)));
    std::fs::write(&image_file, serde_json::to_vec(&image_state).unwrap()).unwrap();

    let previewed = body(
        app.clone()
            .oneshot(post(
                &cookie,
                "/api/projects/film-image/preview",
                preview_body,
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        previewed["kind"], "film_image_preview_new_reference_ready",
        "{previewed}"
    );
    assert_eq!(previewed["preview_token"].as_str().unwrap().len(), 43);
    assert_eq!(previewed["target_scope"]["project_id"], project_id);
    assert_eq!(
        previewed["snapshot"]["materials"][0]["availability"],
        "available"
    );
    let target_scope = previewed["target_scope"].clone();
    let intent = previewed["operation_intent"].clone();
    let token = previewed["preview_token"].as_str().unwrap().to_string();
    let binding_id = target_scope["binding_id"].as_str().unwrap().to_string();
    let film_reference = target_scope["film_reference_id"]
        .as_str()
        .unwrap()
        .to_string();

    let prepare_body = json!({
        "schema": "studio.image-operation/2",
        "kind": "image_prepare_operation",
        "branch_version": "new_reference/1",
        "owner_scope": format!("film_owner:{project_id}"),
        "context_id": context,
        "target_kind": "film_image_adopt_new_reference",
        "expected_revision": 0,
        "target_scope": target_scope,
        "operation_intent": intent,
        "payload": {"preview_token": token}
    });
    let prepared = body(
        app.clone()
            .oneshot(post(
                &cookie,
                "/api/projects/film-image/prepare",
                prepare_body.clone(),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(prepared["kind"], "image_operation_prepared", "{prepared}");
    assert_eq!(prepared["operation_id"].as_str().unwrap().len(), 38);
    assert_eq!(prepared["expected_revision"], 0);

    let execute_body = json!({
        "schema": "studio.image-operation/2",
        "kind": "film_image_adopt_new_reference",
        "branch_version": "new_reference/1",
        "owner_scope": format!("film_owner:{project_id}"),
        "context_id": context,
        "operation_id": prepared["operation_id"],
        "issued_at": prepared["issued_at"],
        "expected_revision": 0,
        "target_scope": target_scope,
        "operation_intent": intent,
        "payload": {"preview_token": token}
    });
    let executed = body(
        app.clone()
            .oneshot(post(
                &cookie,
                "/api/projects/film-image/execute",
                execute_body.clone(),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(executed["kind"], "image_operation_receipt", "{executed}");
    assert_eq!(executed["status"], "committed");
    assert_eq!(executed["committed_revision"], 1);
    assert_eq!(executed["result"]["binding_id"], binding_id);
    let operation_id = executed["operation_id"].as_str().unwrap().to_string();
    let binding_file = folder
        .join("state/image-bindings")
        .join(format!("r{:020}-append-{operation_id}.json", 1));
    assert!(binding_file.is_file());
    let binding_state: Value =
        serde_json::from_slice(&std::fs::read(&binding_file).unwrap()).unwrap();
    assert_eq!(binding_state["schema"], "studio.image-bindings/2");
    assert_eq!(binding_state["revision"], 1);
    assert_eq!(
        binding_state["state"]["bindings"][0]["binding_id"],
        binding_id
    );

    let replay = body(
        app.clone()
            .oneshot(post(
                &cookie,
                "/api/projects/film-image/execute",
                execute_body,
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(replay["status"], "committed");
    assert_eq!(replay["operation_id"], operation_id);

    let inspected = body(
        app.clone()
            .oneshot(post(
                &cookie,
                "/api/projects/film-image/inspect",
                json!({
                    "schema": "studio.image-operation/1",
                    "kind": "film_image_inspect",
                    "project_id": project_id,
                    "film_reference_id": film_reference
                }),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        inspected["schema"], "studio.image-binding-inspect/1",
        "{inspected}"
    );
    assert_eq!(inspected["availability"], "available");
    assert_eq!(inspected["use_allowed"], true);
    assert_eq!(inspected["binding"]["binding_id"], binding_id);

    let status = body(
        app.clone()
            .oneshot(post(
                &cookie,
                "/api/projects/film-image/status",
                json!({
                    "schema": "studio.image-operation/2",
                    "kind": "image_operation_status",
                    "branch_version": "new_reference/1",
                    "owner_scope": format!("film_owner:{project_id}"),
                    "operation_id": operation_id,
                    "operation_kind": "film_image_adopt_new_reference"
                }),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status["kind"], "image_operation_status_result");
    assert_eq!(status["status"], "committed");

    // A new preview at the current revision can be cancelled without a write.
    let second = body(
        app.clone()
            .oneshot(post(
                &cookie,
                "/api/projects/film-image/preview",
                json!({
                    "schema": "studio.image-operation/2",
                    "kind": "film_image_preview_new_reference",
                    "branch_version": "new_reference/1",
                    "expected_revision": 1,
                    "target_scope": {
                        "scope_kind": "film_binding_new_reference",
                        "project_id": project_id,
                        "binding_id": null,
                        "film_reference_id": null
                    },
                    "label": "Another still",
                    "source_context_id": context,
                    "source_work_id": work,
                    "source_revision_id": revision
                }),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        second["kind"], "film_image_preview_new_reference_ready",
        "{second}"
    );
    let cancelled = body(
        app.clone()
            .oneshot(post(
                &cookie,
                "/api/projects/film-image/preview/cancel",
                json!({
                    "schema": "studio.image-operation/2",
                    "kind": "film_image_preview_cancel",
                    "branch_version": "new_reference/1",
                    "owner_scope": format!("film_owner:{project_id}"),
                    "expected_revision": 1,
                    "target_scope": second["target_scope"],
                    "operation_intent": second["operation_intent"],
                    "preview_token": second["preview_token"]
                }),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(cancelled["kind"], "film_image_preview_cancelled");
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(cancelled["writes"], false);

    let unknown = body(
        app.clone()
            .oneshot(post(
                &cookie,
                "/api/projects/film-image/status",
                json!({
                    "schema": "studio.image-operation/2",
                    "kind": "image_operation_status",
                    "branch_version": "new_reference/1",
                    "owner_scope": format!("film_owner:{project_id}"),
                    "operation_id": format!("imgop_{}{}", "0".repeat(16), "f".repeat(16)),
                    "operation_kind": "film_image_adopt_new_reference"
                }),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(unknown["kind"], "image_operation_status_result");
    assert!(matches!(
        unknown["status"].as_str(),
        Some("unknown" | "expired")
    ));
}
