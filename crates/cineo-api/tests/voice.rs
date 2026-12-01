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

const TAKE_A: &str = "studio:11111111-1111-1111-1111-111111111111";
const TAKE_B: &str = "studio:22222222-2222-2222-2222-222222222222";
const TAKE_C: &str = "studio:33333333-3333-3333-3333-333333333333";
const TAKE_D: &str = "studio:44444444-4444-4444-4444-444444444444";
const TAKE_E: &str = "studio:55555555-5555-5555-5555-555555555555";

fn state(home: &Path) -> Arc<AppState> {
    let config = Config::load(Some(home.to_path_buf()));
    config.ensure_file().unwrap();
    let layout = Layout::new(home);
    layout.create().unwrap();
    let mut state = AppState::new(config, layout);
    state.testing = true;
    state.web_dist = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../web/dist");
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

fn seed_project(home: &Path) -> String {
    let directory = home.join("projects").join("Voice film");
    std::fs::create_dir_all(&directory).unwrap();
    cineo_store::project::create_project(home, &directory, "Voice film")
        .unwrap()
        .project_id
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

fn voice_document() -> Value {
    json!({
        "voices": [{
            "id": "voice_aaaaaaaaaaaa",
            "name": "Alice",
            "source": "description",
            "clip": null,
            "words": "",
            "description": "female, young adult",
            "seed": null,
            "profile": {"accent": "british"}
        }],
        "characters": {"Alice": "voice_aaaaaaaaaaaa"},
        "lines": [
            {"id": "line_aaaaaaaaaaaa", "character": "Alice", "text": "Hello", "direction": ""},
            {"id": "line_bbbbbbbbbbbb", "character": "Alice", "text": "Bye", "direction": "[softer]"}
        ],
        "takes": {}
    })
}

fn take(line_id: &str, selected: bool, gain_db: f64, facts: Value) -> Value {
    json!({
        "line_id": line_id,
        "selected": selected,
        "gain_db": gain_db,
        "facts": facts
    })
}

fn ready_take(line_id: &str, integrated_lufs: f64) -> Value {
    take(
        line_id,
        false,
        0.0,
        json!({"state": "ready", "loudness": {"integrated_lufs": integrated_lufs}}),
    )
}

fn state_path(home: &Path, project_id: &str) -> PathBuf {
    home.join("hermes")
        .join("film-suite")
        .join("voice")
        .join(format!("{project_id}.json"))
}

fn history_path(home: &Path, project_id: &str) -> PathBuf {
    home.join("hermes")
        .join("film-suite")
        .join("voice")
        .join(format!("{project_id}.history.json"))
}

#[tokio::test]
async fn state_round_trip_revision_conflict_and_python_bytes() {
    let home = tempfile::tempdir().unwrap();
    let (app, cookie) = authenticated(home.path()).await;
    let project_id = seed_project(home.path());

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/state/read",
        &project_ref(&project_id),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["schema"], "studio.voice-project/1");
    assert_eq!(value["revision"], 0);
    assert_eq!(value["voices"], json!([]));
    assert_eq!(value["characters"], json!({}));
    assert_eq!(value["lines"], json!([]));
    assert_eq!(value["takes"], json!({}));

    let document = voice_document();
    let (status, written) = post(
        &app,
        &cookie,
        "/voice/state/write",
        &json!({
            "project_ref": {"project_id": project_id},
            "expected_revision": 0,
            "state": document
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{written}");
    assert_eq!(written["schema"], "studio.voice-project/1");
    assert_eq!(written["revision"], 1);
    assert_eq!(written["voices"][0]["name"], "Alice");
    assert_eq!(written["characters"]["Alice"], "voice_aaaaaaaaaaaa");

    let raw = std::fs::read_to_string(state_path(home.path(), &project_id)).unwrap();
    assert!(
        raw.starts_with(&format!(
            r#"{{"schema":"studio.voice-project/1","project_id":"{project_id}","revision":1,"voices""#
        )),
        "unexpected document bytes: {raw}"
    );
    let stored: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(stored["revision"], 1);
    assert_eq!(stored["takes"], json!({}));

    let (status, read) = post(
        &app,
        &cookie,
        "/voice/state/read",
        &project_ref(&project_id),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(read["revision"], 1);
    assert_eq!(read["lines"][1]["direction"], "[softer]");

    let (status, conflict) = post(
        &app,
        &cookie,
        "/voice/state/write",
        &json!({
            "project_ref": {"project_id": project_id},
            "expected_revision": 0,
            "state": voice_document()
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(conflict["error"]["code"], "voice_state_conflict");
    assert_eq!(
        conflict["error"]["message"],
        "The voices changed meanwhile (revision 1)"
    );

    let mut renamed = voice_document();
    renamed["voices"][0]["name"] = json!("Alicia");
    let (status, written) = post(
        &app,
        &cookie,
        "/voice/state/write",
        &json!({
            "project_ref": {"project_id": project_id},
            "expected_revision": 1,
            "state": renamed
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{written}");
    assert_eq!(written["revision"], 2);

    let (_, read) = post(
        &app,
        &cookie,
        "/voice/state/read",
        &project_ref(&project_id),
    )
    .await;
    assert_eq!(read["voices"][0]["name"], "Alicia");
    assert_eq!(read["revision"], 2);
}

#[tokio::test]
async fn take_selection_and_gain_rules() {
    let home = tempfile::tempdir().unwrap();
    let (app, cookie) = authenticated(home.path()).await;
    let project_id = seed_project(home.path());

    let mut document = voice_document();
    document["takes"] = json!({
        TAKE_A: ready_take("line_aaaaaaaaaaaa", -20.0),
        TAKE_B: ready_take("line_aaaaaaaaaaaa", -14.0),
        TAKE_C: ready_take("line_bbbbbbbbbbbb", -10.0)
    });
    let (status, _) = post(
        &app,
        &cookie,
        "/voice/state/write",
        &json!({
            "project_ref": {"project_id": project_id},
            "expected_revision": 0,
            "state": document
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let body = |take_id: &str, selected: Option<bool>, gain: Option<f64>| {
        let mut value = json!({
            "project_ref": {"project_id": project_id},
            "studio_job_id": take_id
        });
        if let Some(selected) = selected {
            value["selected"] = json!(selected);
        }
        if let Some(gain) = gain {
            value["gain_db"] = json!(gain);
        }
        value
    };

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/take/set",
        &body(TAKE_A, Some(true), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["studio_job_id"], TAKE_A);
    assert_eq!(value["line_id"], "line_aaaaaaaaaaaa");
    assert_eq!(value["selected"], true);
    assert_eq!(value["gain_db"], 0.0);
    assert_eq!(value["revision"], 2);

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/take/set",
        &body(TAKE_B, Some(true), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["selected"], true);

    let (_, state) = post(
        &app,
        &cookie,
        "/voice/state/read",
        &project_ref(&project_id),
    )
    .await;
    assert_eq!(state["takes"][TAKE_A]["selected"], false);
    assert_eq!(state["takes"][TAKE_B]["selected"], true);

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/take/set",
        &body(TAKE_B, None, Some(3.46)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["gain_db"], 3.5);
    assert_eq!(value["selected"], true);

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/take/set",
        &body(TAKE_C, None, Some(-24.0)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["gain_db"], -24.0);

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/take/set",
        &body(TAKE_A, Some(false), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["selected"], false);

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/take/set",
        &body(
            "studio:99999999-9999-9999-9999-999999999999",
            Some(true),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "take_not_found");

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/take/set",
        &body(TAKE_A, None, Some(24.1)),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "invalid_voice_request");

    let (status, _) = post(
        &app,
        &cookie,
        "/voice/take/set",
        &body("studio:not-a-take", Some(true), None),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let (_, state) = post(
        &app,
        &cookie,
        "/voice/state/read",
        &project_ref(&project_id),
    )
    .await;
    let revision = state["revision"].as_u64().unwrap();
    let mut both_selected = state;
    both_selected["takes"][TAKE_A]["selected"] = json!(true);
    both_selected["takes"][TAKE_B]["selected"] = json!(true);
    let (status, value) = post(
        &app,
        &cookie,
        "/voice/state/write",
        &json!({
            "project_ref": {"project_id": project_id},
            "expected_revision": revision,
            "state": {
                "voices": both_selected["voices"],
                "characters": both_selected["characters"],
                "lines": both_selected["lines"],
                "takes": both_selected["takes"]
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "invalid_voice_state");
    assert_eq!(value["error"]["message"], "one selected take per line");
}

#[tokio::test]
async fn match_gains_median_explicit_target_and_reset() {
    let home = tempfile::tempdir().unwrap();
    let (app, cookie) = authenticated(home.path()).await;
    let project_id = seed_project(home.path());

    let mut document = voice_document();
    document["takes"] = json!({
        TAKE_A: ready_take("line_aaaaaaaaaaaa", -20.0),
        TAKE_B: ready_take("line_aaaaaaaaaaaa", -14.0),
        TAKE_C: ready_take("line_aaaaaaaaaaaa", -10.0),
        TAKE_D: take("line_aaaaaaaaaaaa", false, 0.0, json!({"state": "running"})),
        TAKE_E: ready_take("line_bbbbbbbbbbbb", -12.0)
    });
    let (status, _) = post(
        &app,
        &cookie,
        "/voice/state/write",
        &json!({
            "project_ref": {"project_id": project_id},
            "expected_revision": 0,
            "state": document
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/match",
        &json!({
            "project_ref": {"project_id": project_id},
            "line_id": "line_aaaaaaaaaaaa"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["line_id"], "line_aaaaaaaaaaaa");
    assert_eq!(
        value["gains"],
        json!({TAKE_A: 6.0, TAKE_B: 0.0, TAKE_C: -4.0})
    );
    assert_eq!(value["revision"], 2);

    let (_, state) = post(
        &app,
        &cookie,
        "/voice/state/read",
        &project_ref(&project_id),
    )
    .await;
    assert_eq!(state["takes"][TAKE_A]["gain_db"], 6.0);
    assert_eq!(state["takes"][TAKE_B]["gain_db"], 0.0);
    assert_eq!(state["takes"][TAKE_C]["gain_db"], -4.0);
    assert_eq!(state["takes"][TAKE_D]["gain_db"], 0.0);
    assert_eq!(state["takes"][TAKE_E]["gain_db"], 0.0);

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/match",
        &json!({
            "project_ref": {"project_id": project_id},
            "line_id": "line_aaaaaaaaaaaa",
            "target_lufs": -16.0
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        value["gains"],
        json!({TAKE_A: 4.0, TAKE_B: -2.0, TAKE_C: -6.0})
    );

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/match",
        &json!({
            "project_ref": {"project_id": project_id},
            "line_id": "line_aaaaaaaaaaaa",
            "reset": true
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        value["gains"],
        json!({TAKE_A: 0.0, TAKE_B: 0.0, TAKE_C: 0.0, TAKE_D: 0.0})
    );

    let (_, state) = post(
        &app,
        &cookie,
        "/voice/state/read",
        &project_ref(&project_id),
    )
    .await;
    assert_eq!(state["takes"][TAKE_A]["gain_db"], 0.0);
    assert_eq!(state["takes"][TAKE_B]["gain_db"], 0.0);
    assert_eq!(state["takes"][TAKE_C]["gain_db"], 0.0);
    assert_eq!(state["takes"][TAKE_D]["gain_db"], 0.0);
    assert_eq!(state["takes"][TAKE_E]["gain_db"], 0.0);

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/match",
        &json!({
            "project_ref": {"project_id": project_id},
            "line_id": "line_aaaaaaaaaaaa",
            "target_lufs": -5.0
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "invalid_voice_request");

    let (status, _) = post(
        &app,
        &cookie,
        "/voice/match",
        &json!({
            "project_ref": {"project_id": project_id},
            "line_id": "line_nothex"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn history_add_read_and_cap() {
    let home = tempfile::tempdir().unwrap();
    let (app, cookie) = authenticated(home.path()).await;
    let project_id = seed_project(home.path());

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/history/add",
        &json!({
            "project_ref": {"project_id": project_id},
            "text": "  Hello   there\nagain  ",
            "by": "hermes"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["entry"]["by"], "hermes");
    assert_eq!(value["entry"]["text"], "Hello there again");
    assert!(value["entry"]["at"].as_f64().unwrap() > 0.0);

    let raw = std::fs::read_to_string(history_path(home.path(), &project_id)).unwrap();
    assert!(
        raw.starts_with(&format!(
            r#"{{"schema": "studio.voice-history/1", "project_id": "{project_id}", "entries": [{{"by": "hermes", "text": "Hello there again", "at": "#
        )),
        "unexpected history bytes: {raw}"
    );

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/history/read",
        &project_ref(&project_id),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["entries"].as_array().unwrap().len(), 1);
    assert_eq!(value["entries"][0]["text"], "Hello there again");

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/history/add",
        &json!({
            "project_ref": {"project_id": project_id},
            "text": "default author"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["entry"]["by"], "artist");

    let seeds: Vec<Value> = (0..500)
        .map(|index| json!({"by": "artist", "text": format!("seed {index}"), "at": index}))
        .collect();
    std::fs::write(
        history_path(home.path(), &project_id),
        json!({
            "schema": "studio.voice-history/1",
            "project_id": project_id,
            "entries": seeds
        })
        .to_string(),
    )
    .unwrap();

    let (status, _) = post(
        &app,
        &cookie,
        "/voice/history/add",
        &json!({
            "project_ref": {"project_id": project_id},
            "text": "newest",
            "by": "artist"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let raw = std::fs::read_to_string(history_path(home.path(), &project_id)).unwrap();
    let stored: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(stored["entries"].as_array().unwrap().len(), 500);
    assert_eq!(stored["entries"][0]["text"], "newest");
    assert_eq!(stored["entries"][1]["text"], "seed 0");
    assert_eq!(stored["entries"][499]["text"], "seed 498");

    let (_, value) = post(
        &app,
        &cookie,
        "/voice/history/read",
        &project_ref(&project_id),
    )
    .await;
    assert_eq!(value["entries"].as_array().unwrap().len(), 500);

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/history/add",
        &json!({
            "project_ref": {"project_id": project_id},
            "text": ""
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "invalid_voice_request");

    let (status, _) = post(
        &app,
        &cookie,
        "/voice/history/add",
        &json!({
            "project_ref": {"project_id": project_id},
            "text": "x".repeat(201)
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let (status, _) = post(
        &app,
        &cookie,
        "/voice/history/add",
        &json!({
            "project_ref": {"project_id": project_id},
            "text": "hello",
            "by": "robot"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    std::fs::write(history_path(home.path(), &project_id), "not json").unwrap();
    let (status, value) = post(
        &app,
        &cookie,
        "/voice/history/read",
        &project_ref(&project_id),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["entries"], json!([]));
}

#[tokio::test]
async fn unknown_project_and_invalid_requests() {
    let home = tempfile::tempdir().unwrap();
    let (app, cookie) = authenticated(home.path()).await;
    let project_id = seed_project(home.path());
    let unknown = "prj_00000000000000000000000000000000";

    let (status, value) = post(&app, &cookie, "/voice/state/read", &project_ref(unknown)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value["error"]["code"], "project_not_found");
    assert_eq!(value["error"]["message"], "The project could not be read");

    let (status, _) = post(&app, &cookie, "/voice/history/read", &project_ref(unknown)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/state/read",
        &json!({"project_ref": {"project_id": "prj_FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF"}}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "invalid_voice_request");

    let (status, _) = post(
        &app,
        &cookie,
        "/voice/state/read",
        &json!({
            "project_ref": {"project_id": project_id},
            "unexpected": true
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let (status, _) = post(&app, &cookie, "/voice/state/read", &json!({})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let (status, _) = post(
        &app,
        &cookie,
        "/voice/state/write",
        &json!({
            "project_ref": {"project_id": project_id},
            "expected_revision": -1,
            "state": voice_document()
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let (status, value) = post(
        &app,
        &cookie,
        "/voice/state/write",
        &json!({
            "project_ref": {"project_id": project_id},
            "expected_revision": 0,
            "state": []
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "invalid_voice_state");

    let mut invalid = voice_document();
    invalid["voices"][0]["id"] = json!("voice_NOTHEX");
    let (status, value) = post(
        &app,
        &cookie,
        "/voice/state/write",
        &json!({
            "project_ref": {"project_id": project_id},
            "expected_revision": 0,
            "state": invalid
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "invalid_voice_state");

    let (status, _) = post(
        &app,
        &cookie,
        "/voice/take/set",
        &json!({
            "project_ref": {"project_id": project_id},
            "studio_job_id": TAKE_A,
            "selected": "yes"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let (status, _) = post(
        &app,
        &cookie,
        "/voice/history/add",
        &json!({
            "project_ref": {"project_id": project_id},
            "text": "hello",
            "extra": true
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}
