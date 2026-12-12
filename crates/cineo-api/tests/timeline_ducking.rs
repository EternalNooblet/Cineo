#![recursion_limit = "256"]
//! Route tests for the volume lane's ducking (lane fs-duck + p12-cutb):
//! the read's `ducking` member, the apply route's speech enrichment, the
//! re-duck after a dialogue edit, and the named notices. The speech engine
//! is forced absent (FILM_SUITE_SPEECH_ENGINE_DIR points nowhere), which is
//! the parity target on a machine without the detector installed.

use std::path::Path;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use cineo_api::{build_app, AppState};
use cineo_store::{Config, Layout};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

const NOTICE_ENGINE: &str = "Speech detector not installed · ducking is off";

/// The engine location is a process-wide env var: every test holds this lock
/// for its whole body, so one test's engine never leaks into another's apply.
fn env_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn force_engine_absent() {
    std::env::set_var("FILM_SUITE_SPEECH_ENGINE_DIR", "/nonexistent/silero-vad");
}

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

/// A 16 kHz mono 16-bit silent WAV: ffmpeg decodes it, ffprobe reads it.
fn write_silent_wav(path: &Path, seconds: u32) {
    let sample_rate: u32 = 16000;
    let samples = sample_rate * seconds;
    let data_len = samples * 2;
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVE");
    bytes.extend_from_slice(b"fmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
    bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    bytes.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    bytes.extend(std::iter::repeat_n(0u8, data_len as usize));
    std::fs::write(path, bytes).unwrap();
}

/// The fixture: a dialogue clip under a music clip, both real sound files in
/// the project's footage index, the speech engine forced nowhere.
struct Fixture {
    project_id: String,
    dial_ref: String,
}

fn fixture(home: &std::path::Path, folder: &Path, project_id: &str) -> Fixture {
    let sound_dir = folder.join("sound");
    std::fs::create_dir_all(&sound_dir).unwrap();
    std::fs::create_dir_all(folder.join("state")).unwrap();
    let dial = sound_dir.join("dial.wav");
    let song = sound_dir.join("song.wav");
    write_silent_wav(&dial, 10);
    write_silent_wav(&song, 20);
    let root = cineo_store::roots::state_root(home, "timeline-footage").unwrap();
    let index = cineo_media::footage::index_path(&root, project_id);
    let ffprobe = cineo_media::probe::locate("ffprobe");
    let dial_ref =
        cineo_media::footage::add(&dial, project_id, &index, &ffprobe, true)
            .unwrap()["ref"]
            .as_str()
            .unwrap()
            .to_string();
    let song_ref =
        cineo_media::footage::add(&song, project_id, &index, &ffprobe, true)
            .unwrap()["ref"]
            .as_str()
            .unwrap()
            .to_string();
    // The cut: A1 dialogue 0-240 frames under A2 music 0-480 frames, 24 fps.
    std::fs::write(
        folder.join("state/timeline.json"),
        serde_json::json!({
            "schema": "studio.timeline/1",
            "project_id": project_id,
            "revision": 1,
            "updated_at": "2026-01-01T00:00:00Z",
            "label": "duck fixture",
            "by": "artist",
            "state": {
                "active": "tl_1",
                "timelines": [{
                    "id": "tl_1", "name": "Cut 1", "rate": {"num": 24, "den": 1},
                    "format": {"width": 1280, "height": 704, "fit": "fit"},
                    "start_tc_frame": 86400,
                    "tracks": [
                        {"id": "V1", "kind": "video", "role": "storyline", "enabled": true, "locked": false, "items": []},
                        {"id": "V2", "kind": "video", "role": "overlay", "enabled": true, "locked": false, "items": []},
                        {"id": "M1", "kind": "music", "enabled": true, "locked": false, "music": null},
                        {"id": "A1", "kind": "audio", "role": "dialogue", "gain_db": 0, "mute": false, "solo": false, "locked": false, "items": [
                            {"id": "a1", "type": "clip", "duration_frames": 240,
                             "source": {"kind": "media", "ref": dial_ref}, "source_in_frame": 0,
                             "source_rate": {"num": 24, "den": 1},
                             "media_info": {"frames": 240, "sample_rate": 16000, "channels": 1},
                             "record_start_frame": 0, "gain_db": 0, "fade_in_frames": 0,
                             "fade_out_frames": 0, "enabled": true, "label": "Dialogue", "note": ""}
                        ]},
                        {"id": "A2", "kind": "audio", "role": "music", "gain_db": 0, "mute": false, "solo": false, "locked": false, "items": [
                            {"id": "a2", "type": "clip", "duration_frames": 480,
                             "source": {"kind": "media", "ref": song_ref}, "source_in_frame": 0,
                             "source_rate": {"num": 24, "den": 1},
                             "media_info": {"frames": 480, "sample_rate": 16000, "channels": 1},
                             "record_start_frame": 0, "gain_db": 0, "fade_in_frames": 0,
                             "fade_out_frames": 0, "enabled": true, "label": "Song", "note": ""}
                        ]}
                    ],
                    "transitions": [], "markers": []
                }],
                "slots": []
            }
        })
        .to_string(),
    )
    .unwrap();
    Fixture {
        project_id: project_id.to_string(),
        dial_ref,
    }
}

fn clip(state: &Value, id: &str) -> Value {
    for timeline in state["timelines"].as_array().unwrap() {
        for track in timeline["tracks"].as_array().unwrap() {
            for item in track["items"].as_array().into_iter().flatten() {
                if item["id"] == id {
                    return item.clone();
                }
            }
        }
    }
    panic!("no clip {id}")
}

fn track(state: &Value, id: &str) -> Value {
    for timeline in state["timelines"].as_array().unwrap() {
        for entry in timeline["tracks"].as_array().unwrap() {
            if entry["id"] == id {
                return entry.clone();
            }
        }
    }
    panic!("no track {id}")
}

#[allow(clippy::await_holding_lock)] // the env lock spans the whole test by design
#[tokio::test]
async fn read_names_every_music_switch_and_the_standing_notice() {
    let _guard = env_lock();
    force_engine_absent();
    let (_home, _projects, app, cookie, fixture) = setup_async().await;
    let read = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/timeline/read",
            json!({"project_ref": {"project_id": fixture.project_id}, "detail": "full"}),
        ))
        .await
        .unwrap();
    assert_eq!(read.status(), StatusCode::OK);
    let value = body(read).await;
    assert_eq!(value["exists"], true);
    // The music track's ducking switch is on by default; the dialogue track
    // is not a music track, so it is not named.
    assert_eq!(value["ducking"]["tracks"]["A2"], json!({"on": true}));
    assert!(value["ducking"]["tracks"].get("A1").is_none());
    // The dialogue sits under the duck-on music and no clip carries automatic
    // keys: with the detector nowhere, the standing notice names it.
    assert_eq!(value["ducking"]["notice"], NOTICE_ENGINE);
}

async fn setup_async() -> (
    tempfile::TempDir,
    tempfile::TempDir,
    axum::Router,
    String,
    Fixture,
) {
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let folder = projects.path().join("Duck film");
    std::fs::create_dir_all(&folder).unwrap();
    let created = cineo_store::project::create_project_with_roots(
        home.path(),
        &folder,
        "Duck film",
        &[folder.to_string_lossy().to_string()],
    )
    .unwrap();
    let fixture = fixture(home.path(), &folder, &created.project_id);
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    (home, projects, app, cookie, fixture)
}

#[allow(clippy::await_holding_lock)] // the env lock spans the whole test by design
#[tokio::test]
async fn auto_duck_with_explicit_speech_writes_the_envelope_in_one_revision() {
    let _guard = env_lock();
    force_engine_absent();
    let (_home, _projects, app, cookie, fixture) = setup_async().await;
    let applied = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/timeline/apply",
            json!({
                "project_ref": {"project_id": fixture.project_id},
                "expected_revision": 1,
                "ops": [{"op": "auto_duck", "speech": {fixture.dial_ref: [[0, 5000]]}}],
                "label": "Duck under dialogue",
                "by": "artist"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(applied.status(), StatusCode::OK);
    let value = body(applied).await;
    assert!(value.get("error").is_none(), "{value}");
    assert_eq!(value["revision"], 2);
    // The batch ran auto_duck itself: no re-duck member, no notice.
    assert!(value.get("ducking").is_none(), "{value}");
    assert_eq!(value["results"][0]["auto_keys"], 3);
    assert_eq!(value["results"][0]["changed"], json!(["a2"]));
    assert_eq!(
        value["results"][0]["params"],
        json!({"depth_db": 12, "attack_ms": 250, "release_ms": 600, "lookahead_ms": 250, "hold_ms": 500})
    );

    let read = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/timeline/read",
            json!({"project_ref": {"project_id": fixture.project_id}, "detail": "full"}),
        ))
        .await
        .unwrap();
    let value = body(read).await;
    assert_eq!(value["revision"], 2);
    let state = &value["state"];
    // 24 fps: speech 0-5000 ms -> frames 0-120; the default duck sits at
    // -12 dB from frame 0 and back up by frame 146.
    assert_eq!(
        clip(state, "a2")["volume_keys"],
        json!([
            {"source_frame": 0, "gain_db": -12, "auto": true},
            {"source_frame": 132, "gain_db": -12, "auto": true},
            {"source_frame": 146, "gain_db": 0, "auto": true}
        ])
    );
    assert_eq!(
        track(state, "A2")["duck"],
        json!({"key_role": "dialogue", "depth_db": 12, "attack_ms": 250, "release_ms": 600, "lookahead_ms": 250, "hold_ms": 500})
    );
    assert!(clip(state, "a1").get("volume_keys").is_none());
    // The duck landed: the notice is gone and the read names only the switch.
    assert!(value["ducking"]["notice"].is_null(), "{value}");
    assert_eq!(value["ducking"]["tracks"]["A2"], json!({"on": true}));
}

#[allow(clippy::await_holding_lock)] // the env lock spans the whole test by design
#[tokio::test]
async fn auto_duck_without_speech_refuses_when_the_detector_is_nowhere() {
    let _guard = env_lock();
    force_engine_absent();
    let (_home, _projects, app, cookie, fixture) = setup_async().await;
    let applied = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/timeline/apply",
            json!({
                "project_ref": {"project_id": fixture.project_id},
                "expected_revision": 1,
                "ops": [{"op": "auto_duck"}],
                "by": "artist"
            }),
        ))
        .await
        .unwrap();
    let value = body(applied).await;
    // The enrichment could not reach the detector: the refusal is the
    // timeline's one unavailable answer, carrying the op's position.
    assert_eq!(
        value["error"],
        json!({
            "code": "timeline_unavailable",
            "message": "Timeline is unavailable",
            "retryable": true,
            "next": "The project folder could not be read or written.",
            "op_index": 0
        })
    );

    let read = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/timeline/read",
            json!({"project_ref": {"project_id": fixture.project_id}, "detail": "full"}),
        ))
        .await
        .unwrap();
    let value = body(read).await;
    // Nothing was written.
    assert_eq!(value["revision"], 1);
    assert!(clip(&value["state"], "a2").get("volume_keys").is_none());
}

#[allow(clippy::await_holding_lock)] // the env lock spans the whole test by design
#[tokio::test]
async fn auto_duck_fills_speech_from_the_installed_detector() {
    // The engine + runtime this machine provides (CINEO_TEST_SPEECH_ENGINE_DIR
    // + CINEO_TEST_SPEECH_PYTHON); without both, the engine-absent refusal
    // above already answers and this skips.
    let engine = match std::env::var_os("CINEO_TEST_SPEECH_ENGINE_DIR") {
        Some(engine) if Path::new(&engine).join("silero_vad.onnx").is_file() => engine,
        _ => return,
    };
    let python = match std::env::var_os("CINEO_TEST_SPEECH_PYTHON") {
        Some(python) => python,
        None => return,
    };
    let runtime = std::process::Command::new(&python)
        .args(["-I", "-c", "import onnxruntime, numpy"])
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false);
    if !runtime {
        return;
    }
    let _guard = env_lock();
    std::env::set_var("FILM_SUITE_SPEECH_ENGINE_DIR", &engine);
    std::env::set_var("CINEO_SPEECH_PYTHON", &python);
    let (_home, _projects, app, cookie, fixture) = setup_async().await;
    // The fixture's dialogue file is silent: the detector answers no regions
    // and the duck lands empty — but the enrichment reached it, which is the
    // answer the engine-absent machine cannot give.
    let applied = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/timeline/apply",
            json!({
                "project_ref": {"project_id": fixture.project_id},
                "expected_revision": 1,
                "ops": [{"op": "auto_duck"}],
                "by": "artist"
            }),
        ))
        .await
        .unwrap();
    let value = body(applied).await;
    assert!(value.get("error").is_none(), "{value}");
    assert_eq!(value["revision"], 2);
    assert_eq!(value["results"][0]["regions"], 0);
    assert_eq!(value["results"][0]["auto_keys"], 0);
    let read = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/timeline/read",
            json!({"project_ref": {"project_id": fixture.project_id}, "detail": "full"}),
        ))
        .await
        .unwrap();
    let value = body(read).await;
    // The track's duck record is written; no keys over silence; no notice.
    assert_eq!(track(&value["state"], "A2")["duck"]["key_role"], "dialogue");
    assert!(clip(&value["state"], "a2").get("volume_keys").is_none());
    assert!(value["ducking"]["notice"].is_null());
}

#[allow(clippy::await_holding_lock)] // the env lock spans the whole test by design
#[tokio::test]
async fn a_dialogue_edit_reducks_and_names_the_notice_until_one_lands() {
    let _guard = env_lock();
    force_engine_absent();
    let (_home, _projects, app, cookie, fixture) = setup_async().await;
    // Trimming the dialogue changes the duck inputs: the re-duck runs and
    // reaches for the detector, which is nowhere -> the named notice, and the
    // edit itself still lands in the same revision.
    let applied = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/timeline/apply",
            json!({
                "project_ref": {"project_id": fixture.project_id},
                "expected_revision": 1,
                "ops": [{"op": "trim", "clip": "a1", "edge": "out", "delta": -24}],
                "label": "Trim the dialogue",
                "by": "artist"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(applied.status(), StatusCode::OK);
    let value = body(applied).await;
    assert!(value.get("error").is_none(), "{value}");
    assert_eq!(value["revision"], 2);
    assert_eq!(value["ducking"], json!({"notice": NOTICE_ENGINE}));

    let read = app
        .clone()
        .oneshot(post(
            &cookie,
            "/api/projects/timeline/read",
            json!({"project_ref": {"project_id": fixture.project_id}, "detail": "full"}),
        ))
        .await
        .unwrap();
    let value = body(read).await;
    assert_eq!(clip(&value["state"], "a1")["duration_frames"], 216);
    // No key landed, and the notice survives on the read until a duck does.
    assert!(clip(&value["state"], "a2").get("volume_keys").is_none());
    assert_eq!(value["ducking"]["notice"], NOTICE_ENGINE);
    assert_eq!(value["ducking"]["tracks"]["A2"], json!({"on": true}));
}