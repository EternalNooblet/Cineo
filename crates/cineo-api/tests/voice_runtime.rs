use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use axum::Router;
use cineo_api::{build_app, AppState};
use cineo_store::{Config, Layout};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

const LINE: &str = "line_aaaaaaaaaaaa";
const VOICE: &str = "voice_aaaaaaaaaaaa";

fn state(home: &Path) -> Arc<AppState> {
    let config = Config::load(Some(home.to_path_buf()));
    config.ensure_file().unwrap();
    let layout = Layout::new(home);
    layout.create().unwrap();
    let mut state = AppState::new(config, layout);
    state.testing = true;
    Arc::new(state)
}

fn request(method: &str, uri: &str) -> axum::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "127.0.0.1:8765")
}

async fn authenticated(home: &Path) -> (Router, String) {
    let state = state(home);
    let bootstrap = state.auth.new_bootstrap();
    let app = build_app(state);
    let response = app
        .clone()
        .oneshot(
            request("GET", &format!("/auth/bootstrap?token={bootstrap}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FOUND);
    let cookie = response
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    (app, cookie)
}

async fn post(app: &Router, cookie: &str, path: &str, body: &Value) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            request("POST", &format!("/api{path}"))
                .header(header::COOKIE, cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

fn project_ref(project_id: &str) -> Value {
    json!({"project_ref": {"project_id": project_id}})
}

fn workflows() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../core/dashboard/workflows")
}

fn use_repo_workflows() {
    std::env::set_var("CINEO_WORKFLOWS_DIR", workflows());
}

fn seed_project(home: &Path, roots: bool) -> (String, PathBuf) {
    let directory = home.join("projects").join("Voice film");
    std::fs::create_dir_all(&directory).unwrap();
    let approved = if roots {
        vec![directory.to_string_lossy().to_string()]
    } else {
        Vec::new()
    };
    let project_id =
        cineo_store::project::create_project_with_roots(home, &directory, "Voice film", &approved)
            .unwrap()
            .project_id;
    (project_id, directory)
}

fn wave(path: &Path, seconds: f64) -> bool {
    std::process::Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!("sine=frequency=440:duration={seconds}"),
            "-ar",
            "48000",
            "-ac",
            "1",
            "-y",
            path.to_str().unwrap(),
        ])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn voice_document() -> Value {
    json!({
        "voices": [{
            "id": VOICE,
            "name": "Alice",
            "source": "description",
            "clip": null,
            "words": "",
            "description": "female, young adult",
            "seed": null,
            "profile": {}
        }],
        "characters": {"Alice": VOICE},
        "lines": [
            {"id": LINE, "character": "Alice", "text": "Hello", "direction": ""},
            {"id": "line_bbbbbbbbbbbb", "character": "Alice", "text": "", "direction": ""}
        ],
        "takes": {}
    })
}

async fn write_state(app: &Router, cookie: &str, project_id: &str, state: &Value) -> Value {
    let (status, value) = post(
        app,
        cookie,
        "/voice/state/write",
        &json!({
            "project_ref": {"project_id": project_id},
            "expected_revision": 0,
            "state": state
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    value
}

fn state_path(home: &Path, project_id: &str) -> PathBuf {
    home.join("hermes/film-suite/voice")
        .join(format!("{project_id}.json"))
}

#[tokio::test]
async fn targets_lists_the_three_pinned_manifests() {
    use_repo_workflows();
    let home = tempfile::tempdir().unwrap();
    let (app, cookie) = authenticated(home.path()).await;

    let (status, value) = post(&app, &cookie, "/voice/targets", &json!({"check": false})).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["schema"], "studio.voice-targets/1");
    let targets = value["targets"].as_array().unwrap();
    assert_eq!(targets.len(), 3);
    let ids: Vec<&str> = targets
        .iter()
        .map(|target| target["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        vec![
            "omnivoice-clone-v1",
            "omnivoice-design-v1",
            "drama3-clone-v1"
        ]
    );
    assert_eq!(targets[0]["voice_from"], "clip");
    assert_eq!(targets[1]["voice_from"], "description");
    assert!(targets[1]["controls"].as_array().unwrap().len() > 2);
    assert_eq!(targets[1]["health"]["ready"], Value::Null);
    assert_eq!(targets[1]["health"]["reasons"][0], "Not checked");

    let (status, _value) = post(&app, &cookie, "/voice/targets", &json!({"check": "yes"})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn import_copies_into_media_references_and_reports_errors() {
    let home = tempfile::tempdir().unwrap();
    let (app, cookie) = authenticated(home.path()).await;
    let (project_id, directory) = seed_project(home.path(), false);
    let source = tempfile::tempdir().unwrap();
    let wav = source.path().join("line_one.wav");
    if !wave(&wav, 1.0) {
        return;
    }

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/import",
        &json!({
            "project_ref": {"project_id": project_id},
            "paths": [wav.to_string_lossy()],
            "source_roots": [source.path().to_string_lossy()],
            "transcribe": false,
            "profiles": {"line_one": {"accent": "british"}}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["revision"], 1);
    assert_eq!(value["errors"], json!([]));
    let voice = &value["voices"][0];
    assert!(voice["id"].as_str().unwrap().starts_with("voice_"));
    assert_eq!(voice["name"], "line one");
    assert_eq!(voice["source"], "clip");
    assert_eq!(voice["clip"]["in"], 0.0);
    assert_eq!(voice["clip"]["out"], Value::Null);
    assert_eq!(voice["seconds"].as_f64().unwrap(), 1.0);
    assert_eq!(voice["profile"]["accent"], "british");
    assert!(voice["clip"]["ref"].as_str().unwrap().starts_with("file:"));
    assert!(directory
        .join("media/Voice/References/line_one.wav")
        .is_file());

    let outside = tempfile::tempdir().unwrap();
    let (status, value) = post(
        &app,
        &cookie,
        "/voice/import",
        &json!({
            "project_ref": {"project_id": project_id},
            "paths": [outside.path().join("outside.wav").to_string_lossy()],
            "source_roots": [source.path().to_string_lossy()]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["voices"], json!([]));
    assert_eq!(value["errors"][0]["index"], 0);
    assert_eq!(
        value["errors"][0]["message"],
        "Path is outside every approved root."
    );
    assert_eq!(value["revision"], 1);

    let (_, state) = post(
        &app,
        &cookie,
        "/voice/state/read",
        &project_ref(&project_id),
    )
    .await;
    let imported = state["voices"][0]["id"].as_str().unwrap().to_string();
    let response = post(
        &app,
        &cookie,
        "/voice/transcribe",
        &json!({
            "project_ref": {"project_id": project_id},
            "voice_id": imported
        }),
    )
    .await;
    if cineo_voice::asr::python_with_whisper().is_none() {
        assert_eq!(response.0, StatusCode::OK);
        assert_eq!(response.1["words"], Value::Null);
        assert_eq!(
            response.1["message"],
            "No local speech recognition could read this clip"
        );
        assert_eq!(response.1["revision"], 1);
    }

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/transcribe",
        &json!({
            "project_ref": {"project_id": project_id},
            "voice_id": "voice_000000000000"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "voice_not_found");
}

#[tokio::test]
async fn take_import_publishes_measures_lists_recuts_and_adds_to_cut() {
    let home = tempfile::tempdir().unwrap();
    let (app, cookie) = authenticated(home.path()).await;
    let (project_id, directory) = seed_project(home.path(), true);
    let _written = write_state(&app, &cookie, &project_id, &voice_document()).await;

    let source = tempfile::tempdir().unwrap();
    let wav = source.path().join("line_one.wav");
    if !wave(&wav, 2.0) {
        return;
    }
    let (status, take) = post(
        &app,
        &cookie,
        "/voice/take/import",
        &json!({
            "project_ref": {"project_id": project_id},
            "line_id": LINE,
            "path": wav.to_string_lossy(),
            "source_roots": [source.path().to_string_lossy()],
            "by": "artist"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{take}");
    let job_id = take["studio_job_id"].as_str().unwrap().to_string();
    assert!(job_id.starts_with("studio:"));
    assert_eq!(take["line_id"], LINE);
    assert_eq!(take["seconds"].as_f64().unwrap(), 2.0);
    assert_eq!(take["name"], "line_one.wav");
    assert_eq!(take["sha256"].as_str().unwrap().len(), 64);
    assert_eq!(take["revision"], 2);
    assert!(directory.join("Voice/Alice-Hello/line_one.wav").is_file());
    assert!(directory
        .join("Voice/Alice-Hello/line_one.flux3.json")
        .is_file());
    let recipe: Value = serde_json::from_str(
        &std::fs::read_to_string(directory.join("Voice/Alice-Hello/line_one.flux3.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(recipe["schema"], "studio.recipe/1");
    assert_eq!(recipe["provider_id"], "local-voice");
    assert_eq!(recipe["target_id"], "voice-recording-v1");
    assert_eq!(recipe["job_id"], job_id);

    let database = home
        .path()
        .join("plugin-data/film-suite/generation-jobs.sqlite3");
    let connection = rusqlite::Connection::open(&database).unwrap();
    let (provider, target, row_state, publication, published, sha) = connection
        .query_row(
            "SELECT provider_id, target_id, state, publication_state, published_path, \
             published_file_sha256 FROM studio_jobs WHERE studio_job_id = ?1",
            [&job_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(provider, "local-voice");
    assert_eq!(target, "voice-recording-v1");
    assert_eq!(row_state, "ready");
    assert_eq!(publication, "published");
    assert_eq!(
        published,
        directory
            .join("Voice/Alice-Hello/line_one.wav")
            .to_string_lossy()
    );
    assert_eq!(sha, take["sha256"].as_str().unwrap());

    let (status, takes) = post(
        &app,
        &cookie,
        "/voice/takes",
        &json!({
            "project_ref": {"project_id": project_id},
            "line_id": LINE
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{takes}");
    let list = takes["takes"].as_array().unwrap();
    assert_eq!(list.len(), 1);
    let row = &list[0];
    assert_eq!(row["studio_job_id"], job_id);
    assert_eq!(row["line_id"], LINE);
    assert_eq!(row["state"], "ready");
    assert_eq!(row["target_id"], "voice-recording-v1");
    assert_eq!(row["source"], "recording");
    assert_eq!(row["seconds"], 2.0);
    assert_eq!(row["selected"], false);
    assert_eq!(row["gain_db"], 0.0);
    assert_eq!(row["kept"], false);
    assert_eq!(row["rating"], 0);
    assert!(row["created_at"].as_f64().unwrap() > 0.0);
    assert!(row["loudness"]["integrated_lufs"].as_f64().is_some());

    let (status, gain) = post(
        &app,
        &cookie,
        "/voice/take/set",
        &json!({
            "project_ref": {"project_id": project_id},
            "studio_job_id": job_id,
            "gain_db": -6.0
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{gain}");
    assert_eq!(gain["gain_db"], -6.0);

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/take/sound",
        &json!({
            "project_ref": {"project_id": project_id},
            "studio_job_id": job_id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["mime"], "audio/flac");
    assert_eq!(value["gain_db"], -6.0);
    let bytes = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        value["data_b64"].as_str().unwrap(),
    )
    .unwrap();
    assert!(bytes.starts_with(b"fLaC"));

    let words_response = post(
        &app,
        &cookie,
        "/voice/take/words",
        &json!({
            "project_ref": {"project_id": project_id},
            "studio_job_id": job_id
        }),
    )
    .await;
    if cineo_voice::asr::python_with_whisper().is_none() {
        assert_eq!(words_response.0, StatusCode::OK);
        assert_eq!(words_response.1["words"], Value::Null);
        assert_eq!(
            words_response.1["message"],
            "No local speech recognition could read this take"
        );
    }

    let (_, current) = post(
        &app,
        &cookie,
        "/voice/state/read",
        &project_ref(&project_id),
    )
    .await;
    let revision = current["revision"].as_u64().unwrap();
    let mut with_words = current.clone();
    with_words["takes"][job_id.as_str()]["facts"]["words"] = json!([
        {"w": "one", "start": 0.0, "end": 0.5},
        {"w": "two", "start": 1.0, "end": 1.5}
    ]);
    let (status, written) = post(
        &app,
        &cookie,
        "/voice/state/write",
        &json!({
            "project_ref": {"project_id": project_id},
            "expected_revision": revision,
            "state": {
                "voices": with_words["voices"],
                "characters": with_words["characters"],
                "lines": with_words["lines"],
                "takes": with_words["takes"]
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{written}");
    assert_eq!(written["revision"], revision + 1);

    let (status, recut) = post(
        &app,
        &cookie,
        "/voice/take/recut",
        &json!({
            "project_ref": {"project_id": project_id},
            "studio_job_id": job_id,
            "gaps": {"0": 0.2}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{recut}");
    let recut_id = recut["studio_job_id"].as_str().unwrap().to_string();
    assert_ne!(recut_id, job_id);
    assert_eq!(recut["recut_of"], job_id);
    assert_eq!(recut["seconds_before"], 2.0);
    assert_eq!(recut["pauses"]["before"], json!([0.5]));
    assert_eq!(recut["pauses"]["after"], json!([0.2]));
    assert_eq!(recut["words"][1]["start"], 0.7);
    assert!(recut["name"].as_str().unwrap().contains("-recut-"));
    assert_eq!(recut["revision"], revision + 2);

    let (status, takes) = post(
        &app,
        &cookie,
        "/voice/takes",
        &json!({"project_ref": {"project_id": project_id}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{takes}");
    let list = takes["takes"].as_array().unwrap();
    assert_eq!(list.len(), 2);
    assert!(list.iter().any(|row| row["studio_job_id"] == recut_id
        && row["source"] == "recut"
        && row["target_id"] == "voice-recut-v1"
        && row["recut_of"] == job_id));

    let (status, placed) = post(
        &app,
        &cookie,
        "/voice/take/to-cut",
        &json!({
            "project_ref": {"project_id": project_id},
            "studio_job_id": job_id,
            "expected_revision": 0,
            "role": "dialogue",
            "at_frame": 0,
            "by": "artist"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{placed}");
    assert_eq!(placed["track"], "A1");
    assert_eq!(placed["revision"], 1);
    assert_eq!(placed["created"].as_array().unwrap().len(), 1);
    assert!(placed["ref"].as_str().unwrap().starts_with("file:"));
    assert_eq!(placed["gain_db"], -6.0);
    let timeline: Value = serde_json::from_str(
        &std::fs::read_to_string(directory.join("state/timeline.json")).unwrap(),
    )
    .unwrap();
    let track = timeline["state"]["timelines"][0]["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|track| track["id"] == "A1")
        .unwrap();
    assert_eq!(track["role"], "dialogue");
    let item = &track["items"][0];
    assert_eq!(item["record_start_frame"], 0);
    assert_eq!(item["duration_frames"], 48);
    assert_eq!(item["media_info"]["sample_rate"], 48000);
    assert_eq!(item["media_info"]["channels"], 1);
    assert_eq!(item["label"], "Alice: Hello");
    assert_eq!(item["gain_db"], -6);
    assert_eq!(item["source"]["ref"], placed["ref"]);

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/take/to-cut",
        &json!({
            "project_ref": {"project_id": project_id},
            "studio_job_id": job_id,
            "expected_revision": 1,
            "role": "dialogue",
            "at_frame": 0
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(value["error"]["code"], "overlap");
}

#[tokio::test]
async fn take_import_validation_and_missing_take_errors() {
    let home = tempfile::tempdir().unwrap();
    let (app, cookie) = authenticated(home.path()).await;
    let (project_id, _directory) = seed_project(home.path(), true);
    write_state(&app, &cookie, &project_id, &voice_document()).await;
    let source = tempfile::tempdir().unwrap();
    let text = source.path().join("notes.txt");
    std::fs::write(&text, b"not sound").unwrap();

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/take/import",
        &json!({
            "project_ref": {"project_id": project_id},
            "line_id": "line_000000000000",
            "path": text.to_string_lossy(),
            "source_roots": [source.path().to_string_lossy()]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "line_not_found");

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/take/import",
        &json!({
            "project_ref": {"project_id": project_id},
            "line_id": LINE,
            "path": text.to_string_lossy(),
            "source_roots": [source.path().to_string_lossy()]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "not_sound");

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/take/sound",
        &json!({
            "project_ref": {"project_id": project_id},
            "studio_job_id": "studio:11111111-1111-1111-1111-111111111111"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "take_not_found");

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/takes",
        &project_ref("prj_00000000000000000000000000000000"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value["error"]["code"], "project_not_found");
}

#[tokio::test]
async fn generate_checks_the_plan_and_replays_a_request_id() {
    use_repo_workflows();
    let home = tempfile::tempdir().unwrap();
    let (app, cookie) = authenticated(home.path()).await;
    let (project_id, _directory) = seed_project(home.path(), true);
    write_state(&app, &cookie, &project_id, &voice_document()).await;

    let base = |target: &str| {
        json!({
            "project_ref": {"project_id": project_id},
            "line_id": LINE,
            "target_id": target,
            "count": 2,
            "by": "artist"
        })
    };

    let (status, value) = post(&app, &cookie, "/voice/generate", &base("not-a-voice")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        value["error"]["message"],
        "That voice model is not in the catalog"
    );

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/generate",
        &base("omnivoice-clone-v1"),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "voice_mismatch");
    assert_eq!(
        value["error"]["message"],
        "OmniVoice speaks from a clip; Alice has a description"
    );

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/generate",
        &json!({
            "project_ref": {"project_id": project_id},
            "line_id": "line_bbbbbbbbbbbb",
            "target_id": "omnivoice-design-v1"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "line_empty");

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/generate",
        &json!({
            "project_ref": {"project_id": project_id},
            "line_id": LINE,
            "target_id": "omnivoice-design-v1",
            "count": 9
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "invalid_voice_request");

    let body = json!({
        "project_ref": {"project_id": project_id},
        "line_id": LINE,
        "target_id": "omnivoice-design-v1",
        "count": 2,
        "values": {"seed": 7},
        "seeds": [7, 8],
        "by": "artist",
        "request_id": "voice-request-0001"
    });
    let (status, first) = post(&app, &cookie, "/voice/generate", &body).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["replayed"], false);
    assert_eq!(first["line_id"], LINE);
    assert_eq!(first["target_id"], "omnivoice-design-v1");
    assert_eq!(first["warnings"], json!([]));
    let planned = first["planned"].as_array().unwrap();
    assert_eq!(planned.len(), 2);
    assert_eq!(planned[0]["seed"], 7);
    assert_eq!(planned[1]["seed"], 8);
    assert!(planned[0]["request_id"]
        .as_str()
        .unwrap()
        .starts_with("voice-"));

    let (status, second) = post(&app, &cookie, "/voice/generate", &body).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["replayed"], true);
    assert_eq!(second["batch"], first["batch"]);
    assert_eq!(second["planned"], first["planned"]);

    let mut changed = body.clone();
    changed["count"] = json!(1);
    let (status, value) = post(&app, &cookie, "/voice/generate", &changed).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "request_id_reused");

    let (status, state) = post(
        &app,
        &cookie,
        "/voice/state/read",
        &project_ref(&project_id),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(state["revision"].as_u64().unwrap() >= 1);
    assert!(state_path(home.path(), &project_id).is_file());
}

fn flac(path: &Path, seconds: f64) -> bool {
    std::process::Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!("sine=frequency=300:duration={seconds}"),
            "-ar",
            "24000",
            "-ac",
            "1",
            "-y",
            path.to_str().unwrap(),
        ])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

async fn stub_engine(flac: Vec<u8>) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let flac = flac.clone();
            tokio::spawn(async move {
                let mut buffer = vec![0_u8; 64 * 1024];
                let Ok(read) = socket.read(&mut buffer).await else {
                    return;
                };
                let head = String::from_utf8_lossy(&buffer[..read]);
                let path = head
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/");
                let (status, content_type, body): (&str, &str, Vec<u8>) = if path == "/queue" {
                    (
                        "200 OK",
                        "application/json",
                        br#"{"queue_running":[],"queue_pending":[]}"#.to_vec(),
                    )
                } else if path == "/prompt" {
                    (
                        "200 OK",
                        "application/json",
                        br#"{"prompt_id":"prompt-1"}"#.to_vec(),
                    )
                } else if path.starts_with("/history/") {
                    (
                        "200 OK",
                        "application/json",
                        br#"{"prompt-1":{"status":{"completed":true,"status_str":"success"},"outputs":{"2":{"audio":[{"filename":"take.flac","subfolder":"","type":"output"}]}}}}"#.to_vec(),
                    )
                } else if path.starts_with("/view") {
                    ("200 OK", "audio/flac", flac)
                } else {
                    ("404 Not Found", "application/json", b"{}".to_vec())
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.write_all(&body).await;
            });
        }
    });
    origin
}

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

#[tokio::test]
async fn generate_runs_a_take_through_the_local_engine() {
    use_repo_workflows();
    let home = tempfile::tempdir().unwrap();
    let media = tempfile::tempdir().unwrap();
    let flac_path = media.path().join("take.flac");
    if !flac(&flac_path, 1.0) {
        return;
    }
    let flac_bytes = std::fs::read(&flac_path).unwrap();
    let origin = stub_engine(flac_bytes).await;
    write_config(home.path(), &origin);
    let (app, cookie) = authenticated(home.path()).await;
    let (project_id, directory) = seed_project(home.path(), true);
    write_state(&app, &cookie, &project_id, &voice_document()).await;

    let (status, planned) = post(
        &app,
        &cookie,
        "/voice/generate",
        &json!({
            "project_ref": {"project_id": project_id},
            "line_id": LINE,
            "target_id": "omnivoice-design-v1",
            "count": 1,
            "values": {"seed": 11, "speed": 0.9},
            "by": "artist"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{planned}");
    assert_eq!(planned["replayed"], false);
    assert_eq!(planned["planned"].as_array().unwrap().len(), 1);

    let mut ready = Value::Null;
    for _ in 0..200 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let (_, takes) = post(
            &app,
            &cookie,
            "/voice/takes",
            &json!({"project_ref": {"project_id": project_id}}),
        )
        .await;
        let list = takes["takes"].as_array().cloned().unwrap_or_default();
        if let Some(row) = list
            .iter()
            .find(|row| row["state"] == "ready" || row["state"] == "failed")
        {
            ready = row.clone();
            break;
        }
    }
    assert_eq!(ready["state"], "ready", "take did not finish: {ready}");
    assert_eq!(ready["target_id"], "omnivoice-design-v1");
    assert_eq!(ready["seed"], 11);
    assert_eq!(ready["source"], "engine");
    assert!(ready["seconds"].as_f64().unwrap() > 0.9);
    assert!(ready["loudness"]["integrated_lufs"].as_f64().is_some());
    let take_id = ready["studio_job_id"].as_str().unwrap().to_string();
    assert!(directory.join("output/Voice/Alice-Hello").is_dir());
    let output = std::fs::read_dir(directory.join("output/Voice/Alice-Hello"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().and_then(|value| value.to_str()) == Some("flac"))
        .unwrap();
    assert!(output.is_file());
    assert!(output.with_extension("flux3.json").is_file());

    let database = home
        .path()
        .join("plugin-data/film-suite/generation-jobs.sqlite3");
    let connection = rusqlite::Connection::open(&database).unwrap();
    let (provider, state, publication) = connection
        .query_row(
            "SELECT provider_id, state, publication_state FROM studio_jobs WHERE studio_job_id = ?1",
            [&take_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(provider, "comfyui-local");
    assert_eq!(state, "ready");
    assert_eq!(publication, "published");
}
