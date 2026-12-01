use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use cineo_api::{build_app, AppState};
use cineo_store::{Config, Layout};
use http_body_util::BodyExt;
use serde_json::{json, Value};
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

fn project(home: &std::path::Path, name: &str) -> (tempfile::TempDir, String, std::path::PathBuf) {
    let projects = tempfile::tempdir().unwrap();
    let folder = projects.path().join(name);
    std::fs::create_dir_all(&folder).unwrap();
    let root = folder.to_string_lossy().to_string();
    let created =
        cineo_store::project::create_project_with_roots(home, &folder, name, &[root]).unwrap();
    (projects, created.project_id, folder)
}

fn sine(path: &std::path::Path, seconds: f64) -> bool {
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
            "44100",
            "-ac",
            "2",
            "-y",
            path.to_str().unwrap(),
        ])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

async fn post_json(
    app: &axum::Router,
    cookie: &str,
    uri: &str,
    body: Value,
) -> (StatusCode, Value) {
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
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

#[tokio::test]
async fn music_peaks_and_open_read_a_sound_file() {
    let home = tempfile::tempdir().unwrap();
    let (_projects, project_id, folder) = project(home.path(), "Music audio film");
    let media = folder.join("media");
    std::fs::create_dir_all(&media).unwrap();
    let song = media.join("song.wav");
    if !sine(&song, 1.0) {
        return;
    }
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let reference = json!({"project_id": project_id});

    let (status, value) = post_json(
        &app,
        &cookie,
        "/api/music/peaks",
        json!({"path": song.to_string_lossy(), "project_ref": reference}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["ok"], true);
    assert_eq!(value["buckets_per_sec"], 200.0);
    assert!(value["peaks"]
        .as_array()
        .is_some_and(|rows| !rows.is_empty()));
    assert_eq!(value["analysed"], false);
    assert_eq!(
        value["track_sha256"]
            .as_str()
            .map(|sha| sha.len())
            .unwrap_or(0),
        64
    );

    let (status, value) = post_json(
        &app,
        &cookie,
        "/api/music/open",
        json!({"path": song.to_string_lossy(), "project_ref": reference}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["ok"], true);
    assert_eq!(value["analysed"], false);
    assert_eq!(value["analysis"], Value::Null);
    assert_eq!(value["default_engine"], "librosa");
    assert_eq!(value["engine"], Value::Null);
    assert!(value["duration"].as_f64().unwrap() > 0.9);

    let (status, value) = post_json(
        &app,
        &cookie,
        "/api/music/analyse/status",
        json!({"job_id": "man_00000000000000000000000000000000"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["ok"], false);
    assert_eq!(value["reason_code"], "music_analysis_job_unknown");
}

#[tokio::test]
async fn music_paths_outside_the_approved_roots_are_refused() {
    let home = tempfile::tempdir().unwrap();
    let (_projects, project_id, folder) = project(home.path(), "Music refusal film");
    let media = folder.join("media");
    std::fs::create_dir_all(&media).unwrap();
    let song = media.join("song.wav");
    if !sine(&song, 0.5) {
        return;
    }
    let outside = tempfile::tempdir().unwrap();
    let other = outside.path().join("other.wav");
    std::fs::copy(&song, &other).unwrap();
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let (status, value) = post_json(
        &app,
        &cookie,
        "/api/music/open",
        json!({
            "path": other.to_string_lossy(),
            "project_ref": {"project_id": project_id}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["ok"], false);
    assert_eq!(value["reason_code"], "folder_not_approved");
}

#[tokio::test]
async fn interpretation_scratch_round_trip_and_revision_conflict() {
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let sha = "b".repeat(64);
    let body = json!({
        "track_sha256": sha,
        "expected_revision": 0,
        "value": {
            "tempo": {"mode": "inherit", "selected_candidate_id": null, "bpm": null, "beat_unit": "quarter", "grid_source": "inherit", "confirmed_by_artist": false},
            "meter": {"mode": "inherit", "numerator": null, "denominator": null, "regions": [], "confirmed_by_artist": false},
            "downbeat": {"mode": "inherit", "anchor_seconds": null, "confirmed_by_artist": false},
            "sections": [],
            "lyrics": null
        }
    });
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/music/interpretation")
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["ok"], true);
    assert_eq!(value["exists"], true);
    assert_eq!(value["revision"], 1);
    assert_eq!(value["interpretation"]["scope"], json!({"kind": "scratch"}));
    let stored = home
        .path()
        .join("film-suite/music/scratch")
        .join(format!("{sha}.json"));
    let raw = std::fs::read_to_string(stored).unwrap();
    assert!(raw.starts_with(&format!(
        "{{\"downbeat\":{{\"anchor_seconds\":null,\"confirmed_by_artist\":false,\"mode\":\"inherit\"}},\"lyrics\":null,\"meter\":{{\"confirmed_by_artist\":false,\"denominator\":null,\"mode\":\"inherit\",\"numerator\":null,\"regions\":[]}},\"revision\":1,\"schema\":\"studio.music-interpretation/1\",\"scope\":{{\"kind\":\"scratch\"}},\"sections\":[],\"tempo\":{{\"beat_unit\":\"quarter\",\"bpm\":null,\"confirmed_by_artist\":false,\"grid_source\":\"inherit\",\"mode\":\"inherit\",\"selected_candidate_id\":null}},\"track_sha256\":\"{sha}\",\"updated_at\":\""
    )));

    let (_, value) = post_json(
        &app,
        &cookie,
        "/api/music/interpretation/read",
        json!({"track_sha256": sha}),
    )
    .await;
    assert_eq!(value["ok"], true);
    assert_eq!(value["exists"], true);
    assert_eq!(value["revision"], 1);

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/music/interpretation")
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["ok"], false);
    assert_eq!(value["reason_code"], "music_conflict");
}

#[tokio::test]
async fn interpretation_write_names_unknown_body_keys() {
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let (status, value) = {
        let request = Request::builder()
            .method("PUT")
            .uri("/api/music/interpretation")
            .header(header::HOST, "127.0.0.1:8765")
            .header(header::COOKIE, &cookie)
            .header("x-cineo-csrf", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "track_sha256": "c".repeat(64),
                    "expected_revision": 0,
                    "value": {"schema": "studio.music-interpretation/1"}
                })
                .to_string(),
            ))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice::<Value>(&bytes).unwrap())
    };
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["ok"], false);
    assert_eq!(value["reason_code"], "invalid_music_interpretation");
    let message = value["message"].as_str().unwrap();
    assert!(message.contains("unknown: schema"));
    assert!(message.contains("missing: tempo, meter, downbeat, sections, lyrics"));
}

#[tokio::test]
async fn interpretation_project_scope_stores_under_state_music() {
    let home = tempfile::tempdir().unwrap();
    let (_projects, project_id, folder) = project(home.path(), "Music interpretation film");
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let sha = "d".repeat(64);
    let body = json!({
        "track_sha256": sha,
        "project_ref": {"project_id": project_id},
        "expected_revision": 0,
        "value": {
            "tempo": {"mode": "fixed", "selected_candidate_id": null, "bpm": 120.0, "beat_unit": "quarter", "grid_source": "regular_grid", "confirmed_by_artist": true},
            "meter": {"mode": "fixed", "numerator": 4, "denominator": 4, "regions": [], "confirmed_by_artist": true},
            "downbeat": {"mode": "anchor", "anchor_seconds": 0.5, "confirmed_by_artist": true},
            "sections": [],
            "lyrics": null
        }
    });
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/music/interpretation")
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["ok"], true);
    assert_eq!(value["interpretation"]["scope"]["kind"], "project");
    assert_eq!(value["interpretation"]["tempo"]["bpm"], 120.0);
    assert!(folder
        .join("state/music")
        .join(format!("{sha}.json"))
        .is_file());

    let (_, value) = post_json(
        &app,
        &cookie,
        "/api/music/interpretation/read",
        json!({"track_sha256": sha, "project_ref": {"project_id": project_id}}),
    )
    .await;
    assert_eq!(value["exists"], true);
    assert_eq!(value["revision"], 1);
    assert_eq!(value["interpretation"]["meter"]["numerator"], 4);

    let (_, value) = post_json(
        &app,
        &cookie,
        "/api/music/interpretation/read",
        json!({"track_sha256": sha}),
    )
    .await;
    assert_eq!(value["exists"], false);
}

fn v6_payload(sha: &str) -> Value {
    json!({
        "schema": "flux3.music/6",
        "source_path": "/tmp/song.wav",
        "source_sha256": sha,
        "duration": 2.0,
        "sample_rate": 44100,
        "analyzed_at": "2026-01-01T00:00:00Z",
        "tempo_curve": [],
        "tempo_curve_raw": [],
        "tempo_curve_status": "normalized",
        "tempo_global": {
            "bpm": 120.0,
            "candidates": [
                {"bpm": 120.0, "relation": "primary", "source": "signal", "confidence": 0.9, "selected_for_grid": true}
            ],
            "confidence": 0.9,
            "status": "fixed",
            "source": "signal"
        },
        "beats": [0.5, 1.0, 1.5],
        "meter": {
            "value": 4,
            "confidence": 0.8,
            "assumed": false,
            "status": "fixed",
            "source": "signal",
            "candidates": [{"value": 4, "label": "4/4"}],
            "regions": []
        },
        "downbeats": [0.5],
        "downbeat_confidence": 0.8,
        "sections": [],
        "accents": [],
        "energy": [],
        "key": "C",
        "mode": "major",
        "key_confidence": 0.7,
        "brightness": {"hz": 2000.0, "normalized": 0.5},
        "peaks": [[-0.5, 0.5]],
        "integer_spans": [],
        "identified_recording": null
    })
}

#[tokio::test]
async fn evidence_import_reads_the_stored_v6_cache() {
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let sha = "e".repeat(64);
    let cache_dir = home.path().join("hermes/film-suite/analysis");
    std::fs::create_dir_all(&cache_dir).unwrap();
    std::fs::write(
        cache_dir.join(format!("{sha}.json")),
        serde_json::to_vec(&v6_payload(&sha)).unwrap(),
    )
    .unwrap();

    let (status, value) = post_json(
        &app,
        &cookie,
        "/api/music/evidence/import-v6",
        json!({"track_sha256": sha}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["ok"], true);
    let evidence_id = value["evidence_id"].as_str().unwrap().to_string();
    let waveform_id = value["waveform_id"].as_str().unwrap().to_string();
    assert_eq!(
        evidence_id,
        "1d7e9049d70e7d96af2673f6f9e370597ec84418d475ab1343c6a57bdac269f2"
    );
    assert_eq!(
        waveform_id,
        "eed76be23e7dddf115bfc8aac93404e883da0d5e9b96bf95eb9710d29b55a45f"
    );
    assert_eq!(
        value["published"],
        json!({"evidence": true, "waveform": true})
    );

    let (_, value) = post_json(
        &app,
        &cookie,
        "/api/music/evidence/read",
        json!({"track_sha256": sha, "evidence_id": evidence_id}),
    )
    .await;
    assert_eq!(value["ok"], true);
    assert_eq!(value["evidence"]["track_sha256"], sha);
    assert_eq!(
        value["evidence"]["families"]["tempo"]["status"],
        "available"
    );

    let (_, value) = post_json(
        &app,
        &cookie,
        "/api/music/waveform",
        json!({"track_sha256": sha, "evidence_id": evidence_id}),
    )
    .await;
    assert_eq!(value["ok"], true);
    assert_eq!(value["waveform"]["waveform_id"], waveform_id);
    assert_eq!(value["waveform"]["bucket_count"], 1);
    assert_eq!(value["waveform"]["buckets"], json!([[-0.5, 0.5]]));

    let (_, value) = post_json(
        &app,
        &cookie,
        "/api/music/evidence/read",
        json!({"track_sha256": "f".repeat(64), "evidence_id": evidence_id}),
    )
    .await;
    assert_eq!(value["ok"], false);
    assert_eq!(value["reason_code"], "invalid_music_evidence");
}

#[tokio::test]
async fn evidence_import_without_a_cache_is_missing() {
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let (_, value) = post_json(
        &app,
        &cookie,
        "/api/music/evidence/import-v6",
        json!({"track_sha256": "1".repeat(64)}),
    )
    .await;
    assert_eq!(value["ok"], false);
    assert_eq!(value["reason_code"], "music_evidence_missing");
}

#[tokio::test]
async fn map_preview_and_resolve_use_imported_evidence() {
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let sha = "2".repeat(64);
    let cache_dir = home.path().join("hermes/film-suite/analysis");
    std::fs::create_dir_all(&cache_dir).unwrap();
    std::fs::write(
        cache_dir.join(format!("{sha}.json")),
        serde_json::to_vec(&v6_payload(&sha)).unwrap(),
    )
    .unwrap();
    let (_, imported) = post_json(
        &app,
        &cookie,
        "/api/music/evidence/import-v6",
        json!({"track_sha256": sha}),
    )
    .await;
    let evidence_id = imported["evidence_id"].as_str().unwrap().to_string();
    let body = json!({
        "tempo": {"mode": "inherit", "selected_candidate_id": null, "bpm": null, "beat_unit": "quarter", "grid_source": "inherit", "confirmed_by_artist": false},
        "meter": {"mode": "inherit", "numerator": null, "denominator": null, "regions": [], "confirmed_by_artist": false},
        "downbeat": {"mode": "inherit", "anchor_seconds": null, "confirmed_by_artist": false},
        "sections": [],
        "lyrics": null
    });

    let (_, value) = post_json(
        &app,
        &cookie,
        "/api/music/map/preview",
        json!({"track_sha256": sha, "evidence_id": evidence_id, "value": body}),
    )
    .await;
    assert_eq!(value["ok"], true);
    let preview = &value["preview"];
    assert_eq!(preview["schema"], "studio.music-map-preview/1");
    assert_eq!(preview["tempo"]["status"], "fixed");
    assert_eq!(preview["tempo"]["bpm"], 120.0);
    assert_eq!(preview["tempo"]["grid_source"], "detected_beats");
    assert_eq!(preview["meter"]["status"], "beats_per_bar_only");
    assert_eq!(preview["beats"].as_array().unwrap().len(), 3);
    assert_eq!(preview["bars"].as_array().unwrap().len(), 1);
    assert_eq!(preview["bars"][0]["end_seconds"], 2.0);

    let (_, value) = post_json(
        &app,
        &cookie,
        "/api/music/map/preview",
        json!({
            "track_sha256": sha,
            "evidence_id": evidence_id,
            "value": {"tempo": {"mode": "fixed", "bpm": 10}}
        }),
    )
    .await;
    assert_eq!(value["ok"], false);
    assert_eq!(value["reason_code"], "invalid_music_interpretation");

    let (_, value) = post_json(
        &app,
        &cookie,
        "/api/music/map/resolve",
        json!({"track_sha256": sha, "evidence_id": evidence_id}),
    )
    .await;
    assert_eq!(value["ok"], true);
    let map = &value["map"];
    assert_eq!(map["schema"], "studio.music-map/1");
    assert_eq!(map["interpretation"]["scope"]["kind"], "default");
    assert_eq!(map["tempo"]["bpm"], 120.0);
    assert_eq!(
        map["map_id"],
        "3237931566789e57e1f2e155d22f8c1ef9973f3557ff0fa696ad56f96cc6da7c"
    );
    let warnings: Vec<&str> = map["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["code"].as_str().unwrap())
        .collect();
    assert_eq!(
        warnings,
        vec!["legacy_evidence_loss", "catalog_snapshot_absent"]
    );
}

fn bridge_state(text: &str) -> Value {
    json!({
        "schema": "studio.music-ui-state/1",
        "context_key": "ctx",
        "context_epoch": "epoch-1",
        "project_id": null,
        "active_tab": "song",
        "surface_visible": true,
        "track": {"selected": false, "name": null, "sha256": null, "duration": null},
        "analysis": {"status": "none", "available": false, "duration": null},
        "selection": null,
        "transport": {"status": "idle", "ready": true, "playing": false, "logical_time": 0.0, "media_duration": null, "error_code": null},
        "notice": {"tone": "info", "text": text}
    })
}

#[tokio::test]
async fn music_bridge_snapshots_actions_and_acks() {
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let window = format!("win_{}", "a".repeat(32));

    let (_, value) = post_json(
        &app,
        &cookie,
        "/api/music/bridge/state",
        json!({"window_id": window, "state": bridge_state("one")}),
    )
    .await;
    assert_eq!(value["ok"], true);
    assert_eq!(value["revision"], 1);
    assert_eq!(value["schema"], "studio.music-ui-state/1");

    let (_, value) = post_json(
        &app,
        &cookie,
        "/api/music/bridge/state",
        json!({"window_id": window, "state": bridge_state("one")}),
    )
    .await;
    assert_eq!(value["revision"], 1);

    let (_, value) = post_json(
        &app,
        &cookie,
        "/api/music/bridge/state",
        json!({"window_id": window, "state": bridge_state("two")}),
    )
    .await;
    assert_eq!(value["revision"], 2);

    let mut invalid = bridge_state("one");
    invalid["active_tab"] = json!("");
    let (_, value) = post_json(
        &app,
        &cookie,
        "/api/music/bridge/state",
        json!({"window_id": window, "state": invalid}),
    )
    .await;
    assert_eq!(value["ok"], false);
    assert_eq!(value["reason_code"], "invalid_music_request");

    let action = format!("act_{}", "b".repeat(32));
    let pending = home
        .path()
        .join("plugins/film-suite/music-bridge/actions")
        .join(&window)
        .join("pending");
    std::fs::create_dir_all(&pending).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    std::fs::write(
        pending.join(format!("{action}.json")),
        serde_json::to_vec(&json!({
            "schema": "studio.music-ui-action/1",
            "action_id": action,
            "window_id": window,
            "action": "play",
            "payload": {},
            "expected_revision": null,
            "context_epoch": "epoch-1",
            "created_at": now,
            "expires_at": now + 10.0
        }))
        .unwrap(),
    )
    .unwrap();

    let (_, value) = post_json(
        &app,
        &cookie,
        "/api/music/bridge/actions",
        json!({"window_id": window, "context_epoch": "epoch-1"}),
    )
    .await;
    assert_eq!(value["ok"], true);
    assert_eq!(value["actions"].as_array().unwrap().len(), 1);
    assert_eq!(value["actions"][0]["action"], "play");

    let (_, value) = post_json(
        &app,
        &cookie,
        "/api/music/bridge/ack",
        json!({
            "window_id": window,
            "action_id": action,
            "ack": {
                "ok": true,
                "reason_code": null,
                "message": null,
                "applied": null,
                "revision": 2,
                "context_epoch": "epoch-1"
            }
        }),
    )
    .await;
    assert_eq!(value["ok"], true);
    assert_eq!(value["schema"], "studio.music-ui-ack/1");
    assert_eq!(value["action_id"], format!("act_{}", "b".repeat(32)));
    assert!(!pending.join(format!("{action}.json")).exists());

    let (_, value) = post_json(
        &app,
        &cookie,
        "/api/music/bridge/actions",
        json!({"window_id": window}),
    )
    .await;
    assert_eq!(value["actions"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn audio_stems_read_start_sound_and_to_media() {
    use sha2::{Digest, Sha256};

    let home = tempfile::tempdir().unwrap();
    let (_projects, project_id, folder) = project(home.path(), "Stems film");
    let media = folder.join("media");
    std::fs::create_dir_all(&media).unwrap();
    let song = media.join("song.wav");
    if !sine(&song, 0.5) {
        return;
    }
    let mut digest = Sha256::new();
    digest.update(std::fs::read(&song).unwrap());
    let sha = hex::encode(digest.finalize());
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let reference = json!({"project_id": project_id});

    let (status, value) = post_json(
        &app,
        &cookie,
        "/api/audio/stems/read",
        json!({"path": song.to_string_lossy(), "project_ref": reference, "split": "four"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["ok"], true);
    assert_eq!(value["result"], Value::Null);
    assert_eq!(value["labels"]["four"], "4 stems");
    assert_eq!(value["models"]["four"], "HDEMUCS");
    assert_eq!(value["splits"]["four"]["ready"], false);

    let (status, value) = post_json(
        &app,
        &cookie,
        "/api/audio/stems/start",
        json!({"path": song.to_string_lossy(), "project_ref": reference, "split": "four"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "stems_not_ready");

    let (status, value) = post_json(
        &app,
        &cookie,
        "/api/audio/stems/status",
        json!({"job_id": "stm_00000000000000000000000000000000"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["reason_code"], "stems_job_unknown");

    let stem_folder = home
        .path()
        .join("hermes/film-suite/stems")
        .join(&sha)
        .join("four");
    std::fs::create_dir_all(&stem_folder).unwrap();
    for id in ["vocals", "drums"] {
        let status = std::process::Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=330:duration=0.5",
                "-ar",
                "44100",
                "-ac",
                "2",
                "-c:a",
                "flac",
                "-y",
                stem_folder.join(format!("{id}.flac")).to_str().unwrap(),
            ])
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        if !status {
            return;
        }
    }
    let result = json!({
        "schema": "studio.audio-stems/1",
        "split": "four",
        "label": "4 stems",
        "model_label": "HDEMUCS",
        "sample_rate": 44100,
        "channels": 2,
        "seconds": 0.5,
        "prompt_id": "p",
        "took_seconds": 1.0,
        "stems": [
            {"id": "vocals", "label": "Vocals", "seconds": 0.5, "peaks": []},
            {"id": "drums", "label": "Drums", "seconds": 0.5, "peaks": []}
        ],
        "measured": {},
        "made_at": 1.0
    });
    std::fs::write(
        stem_folder.join("result.json"),
        serde_json::to_vec(&result).unwrap(),
    )
    .unwrap();

    let (_, value) = post_json(
        &app,
        &cookie,
        "/api/audio/stems/read",
        json!({"path": song.to_string_lossy(), "project_ref": reference, "split": "four"}),
    )
    .await;
    assert_eq!(value["result"]["split"], "four");
    assert_eq!(value["result"]["stems"].as_array().unwrap().len(), 2);

    let (_, value) = post_json(
        &app,
        &cookie,
        "/api/audio/stems/start",
        json!({"path": song.to_string_lossy(), "project_ref": reference, "split": "four"}),
    )
    .await;
    assert_eq!(value["job_id"], Value::Null);
    assert_eq!(value["stage"], "stored");
    assert_eq!(value["status"], "done");

    let (status, value) = post_json(
        &app,
        &cookie,
        "/api/audio/stems/sound",
        json!({
            "path": song.to_string_lossy(),
            "project_ref": reference,
            "split": "four",
            "audible": ["vocals"]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["ok"], true);
    assert_eq!(value["mime"], "audio/flac");
    assert_eq!(value["audible"], json!(["vocals"]));
    assert!(!value["data_b64"].as_str().unwrap().is_empty());

    let (status, value) = post_json(
        &app,
        &cookie,
        "/api/audio/stems/sound",
        json!({
            "path": song.to_string_lossy(),
            "project_ref": reference,
            "split": "four",
            "audible": ["other"]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "stems_all_muted");

    let (status, value) = post_json(
        &app,
        &cookie,
        "/api/audio/stems/to-media",
        json!({"path": song.to_string_lossy(), "project_ref": reference, "split": "four"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["ok"], true);
    assert_eq!(value["folder"], "song");
    assert_eq!(value["added"].as_array().unwrap().len(), 2);
    let vocals = value["added"][0]["name"].as_str().unwrap();
    assert!(vocals.ends_with(" · Vocals.flac"));
    assert!(folder.join("output/Stems/song").join(vocals).is_file());
    assert!(value["added"][0]["item_id"]
        .as_str()
        .unwrap()
        .starts_with("file:"));
}

#[tokio::test]
async fn song_map_read_names_every_track_without_the_engine() {
    let home = tempfile::tempdir().unwrap();
    let (_projects, project_id, folder) = project(home.path(), "Song map film");
    let media = folder.join("media");
    std::fs::create_dir_all(&media).unwrap();
    let song = media.join("song.wav");
    if !sine(&song, 0.5) {
        return;
    }
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let encoded: String =
        url::form_urlencoded::byte_serialize(song.to_string_lossy().as_bytes()).collect();
    let uri = format!("/api/music/song-map?song={encoded}&project_id={project_id}");
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(uri)
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["ok"], true);
    assert_eq!(value["schema"], "studio.song-map/1");
    assert_eq!(value["engine"]["installed"], false);
    assert_eq!(value["job"], Value::Null);
    let tracks = value["map"]["tracks"].as_array().unwrap();
    assert_eq!(tracks.len(), 12);
    assert!(tracks.iter().all(
        |track| track["status"] == "not_installed" && track["status_label"] == "Not installed"
    ));

    let (_, value) = post_json(
        &app,
        &cookie,
        "/api/music/song-map/start",
        json!({"song": song.to_string_lossy(), "project_ref": {"project_id": project_id}}),
    )
    .await;
    assert_eq!(value["ok"], true);
    assert_eq!(value["status"], "running");
    let job_id = value["job_id"].as_str().unwrap().to_string();
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    let uri = format!("/api/music/song-map/status?job_id={job_id}");
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(uri)
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["ok"], true);
    assert_eq!(value["status"], "error");
    assert_eq!(value["error"]["code"], "song_map_failed");

    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/music/song-map/status?job_id=smap_00000000000000000000000000000000")
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["ok"], false);
    assert_eq!(value["reason_code"], "song_map_job_unknown");
}

#[tokio::test]
async fn music_generation_catalog_and_takes_ledger() {
    let home = tempfile::tempdir().unwrap();
    let (_projects, project_id, _folder) = project(home.path(), "Music generation film");
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let reference = json!({"project_id": project_id});

    let (status, value) = post_json(
        &app,
        &cookie,
        "/api/music/gen/targets",
        json!({"project_ref": reference, "check": false}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["schema"], "studio.music-targets/1");
    let targets = value["targets"].as_array().unwrap();
    assert_eq!(targets.len(), 3);
    assert_eq!(targets[0]["id"], "sa3-small-music-v1");
    assert_eq!(targets[0]["engine"], "sa3");
    assert_eq!(targets[0]["headroom_db"], -6);
    assert_eq!(targets[0]["health"]["ready"], Value::Null);
    let foundation = targets
        .iter()
        .find(|target| target["id"] == "foundation1-loop-v1")
        .unwrap();
    let bpm = foundation["controls"]
        .as_array()
        .unwrap()
        .iter()
        .find(|control| control["id"] == "bpm")
        .unwrap();
    assert_eq!(bpm["trained_min"], 100);
    assert_eq!(bpm["trained_max"], 150);

    let (status, value) = post_json(
        &app,
        &cookie,
        "/api/music/gen/takes",
        json!({"project_ref": reference}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["schema"], "studio.music-takes/1");
    assert_eq!(value["takes"], json!([]));

    let (status, value) = post_json(
        &app,
        &cookie,
        "/api/music/gen/generate",
        json!({"project_ref": reference, "target_id": "not-a-target"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "unknown_target");

    let (status, value) = post_json(
        &app,
        &cookie,
        "/api/music/gen/generate",
        json!({
            "project_ref": reference,
            "target_id": "foundation1-loop-v1",
            "values": {"instrument": "felt piano", "keybed": true, "notes": "H9"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "notes_invalid");

    let (status, value) = post_json(
        &app,
        &cookie,
        "/api/music/gen/generate",
        json!({
            "project_ref": reference,
            "target_id": "yue2-song-v1",
            "values": {"prompt": "synthpop", "stages": "song"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "notes_required");

    let request = json!({
        "project_ref": reference,
        "target_id": "sa3-small-music-v1",
        "values": {"prompt": "a warm string loop"},
        "count": 2,
        "seeds": [1, 2],
        "request_id": "music-request-1"
    });
    let (status, first) =
        post_json(&app, &cookie, "/api/music/gen/generate", request.clone()).await;
    assert_eq!(status, StatusCode::OK);
    let (_, replay) = post_json(&app, &cookie, "/api/music/gen/generate", request).await;
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["takes"], first["takes"]);
    let (status, value) = post_json(
        &app,
        &cookie,
        "/api/music/gen/generate",
        json!({
            "project_ref": reference,
            "target_id": "sa3-small-music-v1",
            "values": {"prompt": "another loop"},
            "request_id": "music-request-1"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], "request_id_reused");

    let (status, value) = post_json(
        &app,
        &cookie,
        "/api/music/gen/generate",
        json!({
            "project_ref": reference,
            "target_id": "sa3-small-music-v1",
            "values": {"prompt": "a warm string loop"},
            "count": 2,
            "seeds": [1, 2]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["target_id"], "sa3-small-music-v1");
    assert_eq!(value["stages"], json!(["main"]));
    assert_eq!(value["takes"].as_array().unwrap().len(), 2);
    assert_eq!(value["takes"][0]["state"], "waiting");

    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    let (_, value) = post_json(
        &app,
        &cookie,
        "/api/music/gen/takes",
        json!({"project_ref": reference}),
    )
    .await;
    assert_eq!(value["takes"].as_array().unwrap().len(), 4);
    assert!(value["takes"]
        .as_array()
        .unwrap()
        .iter()
        .all(|take| take["code"] == "take_failed"
            && take["error"] == "The local engine is not running"));
}

#[tokio::test]
async fn open_shows_stored_analysis_and_its_evidence_ids() {
    use sha2::{Digest, Sha256};

    let home = tempfile::tempdir().unwrap();
    let (_projects, project_id, folder) = project(home.path(), "Open analysis film");
    let media = folder.join("media");
    std::fs::create_dir_all(&media).unwrap();
    let song = media.join("song.wav");
    if !sine(&song, 0.5) {
        return;
    }
    let mut digest = Sha256::new();
    digest.update(std::fs::read(&song).unwrap());
    let sha = hex::encode(digest.finalize());
    let cache_dir = home.path().join("hermes/film-suite/analysis");
    std::fs::create_dir_all(&cache_dir).unwrap();
    std::fs::write(
        cache_dir.join(format!("{sha}.json")),
        serde_json::to_vec(&v6_payload(&sha)).unwrap(),
    )
    .unwrap();
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;

    let (status, value) = post_json(
        &app,
        &cookie,
        "/api/music/open",
        json!({"path": song.to_string_lossy(), "project_ref": {"project_id": project_id}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["ok"], true);
    assert_eq!(value["analysed"], true);
    assert_eq!(value["track_sha256"], sha);
    assert_eq!(value["analysis"]["tempo_global"]["bpm"], 120.0);
    assert_eq!(value["evidence_id"].as_str().unwrap().len(), 64);
    assert_eq!(value["map_id"].as_str().unwrap().len(), 64);
    assert!(value["analysis"]["summary"]
        .as_str()
        .unwrap()
        .contains("Key: C major"));

    let (_, value) = post_json(
        &app,
        &cookie,
        "/api/music/analyse/start",
        json!({"track_sha256": sha, "project_ref": {"project_id": project_id}}),
    )
    .await;
    assert_eq!(value["ok"], true);
    let job_id = value["job_id"].as_str().unwrap().to_string();
    assert!(job_id.starts_with("man_"));
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    let (_, value) = post_json(
        &app,
        &cookie,
        "/api/music/analyse/status",
        json!({"job_id": job_id}),
    )
    .await;
    assert_eq!(value["ok"], true);
    assert_eq!(value["status"], "done");
    assert_eq!(value["analysis"]["tempo_global"]["bpm"], 120.0);
}

#[tokio::test]
async fn interpretation_write_validates_against_evidence() {
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let sha = "3".repeat(64);
    let cache_dir = home.path().join("hermes/film-suite/analysis");
    std::fs::create_dir_all(&cache_dir).unwrap();
    std::fs::write(
        cache_dir.join(format!("{sha}.json")),
        serde_json::to_vec(&v6_payload(&sha)).unwrap(),
    )
    .unwrap();
    let (_, imported) = post_json(
        &app,
        &cookie,
        "/api/music/evidence/import-v6",
        json!({"track_sha256": sha}),
    )
    .await;
    let evidence_id = imported["evidence_id"].as_str().unwrap().to_string();
    let (_, read) = post_json(
        &app,
        &cookie,
        "/api/music/evidence/read",
        json!({"track_sha256": sha, "evidence_id": evidence_id}),
    )
    .await;
    let candidate = read["evidence"]["families"]["tempo"]["candidates"][0]["candidate_id"]
        .as_str()
        .unwrap()
        .to_string();
    let body = json!({
        "track_sha256": sha,
        "evidence_id": evidence_id,
        "expected_revision": 0,
        "value": {
            "tempo": {"mode": "inherit", "selected_candidate_id": candidate, "bpm": null, "beat_unit": "quarter", "grid_source": "inherit", "confirmed_by_artist": false},
            "meter": {"mode": "inherit", "numerator": null, "denominator": null, "regions": [], "confirmed_by_artist": false},
            "downbeat": {"mode": "inherit", "anchor_seconds": null, "confirmed_by_artist": false},
            "sections": [],
            "lyrics": null
        }
    });
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/music/interpretation")
                .header(header::HOST, "127.0.0.1:8765")
                .header(header::COOKIE, &cookie)
                .header("x-cineo-csrf", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["ok"], true);
    assert_eq!(
        value["interpretation"]["tempo"]["selected_candidate_id"],
        candidate
    );

    let (_, value) = post_json(
        &app,
        &cookie,
        "/api/music/interpretation/read",
        json!({"track_sha256": sha}),
    )
    .await;
    assert_eq!(value["exists"], true);
    assert_eq!(
        value["interpretation"]["tempo"]["selected_candidate_id"],
        candidate
    );
}

#[tokio::test]
async fn evidence_import_uses_the_owned_recording_catalog() {
    let home = tempfile::tempdir().unwrap();
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let sha = "76f4f2925e2c4cc9c22c829162d8738d3bb523c1a60e01d8c528bc50a77604e6";
    let mut payload = v6_payload(sha);
    payload["duration"] = json!(120.0);
    payload["tempo_global"]["bpm"] = json!(138.0);
    payload["tempo_global"]["candidates"][0]["bpm"] = json!(138.0);
    payload["beats"] = json!([0.5, 1.0]);
    payload["sections"] = json!([{"start": 0.0, "end": 10.0, "label": "intro", "confidence": 0.5}]);
    payload["accents"] = json!([{"time": 1.0, "strength": 0.9, "salience": 2.0}]);
    payload["energy"] = json!([{"time": 0.0, "value": 0.2}]);
    payload["peaks"] = json!([[-0.5, 0.5], [0.0, 0.2]]);
    payload["identified_recording"] = json!({
        "id": "von-dutch-ag-cook-remix",
        "title": "Von dutch a. g. cook remix featuring addison rae",
        "match": {"sha256": sha},
        "evidence": {"from": "catalog"}
    });
    let cache_dir = home.path().join("hermes/film-suite/analysis");
    std::fs::create_dir_all(&cache_dir).unwrap();
    std::fs::write(
        cache_dir.join(format!("{sha}.json")),
        serde_json::to_vec(&payload).unwrap(),
    )
    .unwrap();

    let (_, value) = post_json(
        &app,
        &cookie,
        "/api/music/evidence/import-v6",
        json!({"track_sha256": sha}),
    )
    .await;
    assert_eq!(value["ok"], true);
    assert_eq!(
        value["evidence_id"],
        "e52c71a751a327272d29e22401900644568e532be14a5633308907f9e90a3b85"
    );
    assert_eq!(
        value["waveform_id"],
        "fb701a1c088bd0e810902875d916710f59e231c3101bf76b713f115a4d49107a"
    );
    let (_, read) = post_json(
        &app,
        &cookie,
        "/api/music/evidence/read",
        json!({"track_sha256": sha, "evidence_id": value["evidence_id"]}),
    )
    .await;
    assert_eq!(
        read["evidence"]["families"]["catalog_facts"]["match"],
        "sha256"
    );
    assert_eq!(
        read["evidence"]["families"]["catalog_facts"]["tempo"]["bpm"],
        138.0
    );
}
