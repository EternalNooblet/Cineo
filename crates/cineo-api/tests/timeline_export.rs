use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use cineo_api::{build_app, AppState};
use cineo_store::{Config, Layout};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

fn state(home: &Path) -> Arc<AppState> {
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

fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn ffmpeg(args: &[&str]) {
    assert!(
        Command::new("ffmpeg")
            .args(args)
            .status()
            .map(|status| status.success())
            .unwrap_or(false),
        "ffmpeg {args:?} failed"
    );
}

async fn post(app: &axum::Router, cookie: &str, uri: &str, body: Value) -> (StatusCode, Value) {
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
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({"_raw": String::from_utf8_lossy(&bytes)}));
    (status, value)
}

fn project_state(project_id: &str, video_ref: &str, audio_ref: &str, video_frames: i64) -> Value {
    json!({
        "schema": "studio.timeline/1",
        "project_id": project_id,
        "revision": 1,
        "state": {
            "active": "tl_1",
            "timelines": [{
                "id": "tl_1",
                "name": "Cut 1",
                "rate": {"num": 24, "den": 1},
                "format": {"width": 64, "height": 48, "fit": "fit"},
                "start_tc_frame": 0,
                "tracks": [
                    {"id": "V1", "kind": "video", "role": "storyline", "enabled": true, "locked": false,
                     "items": [{
                        "id": "c1", "type": "clip", "duration_frames": 24,
                        "source": {"kind": "media", "ref": video_ref},
                        "source_in_frame": 0, "source_rate": {"num": 10, "den": 1},
                        "media_info": {"frames": video_frames, "width": 64, "height": 48, "has_audio": false},
                        "record_start_frame": 0, "gain_db": 0, "fade_in_frames": 0, "fade_out_frames": 0,
                        "enabled": true, "audio": "off", "label": "Clip"
                     }]},
                    {"id": "A1", "kind": "audio", "role": "dialogue", "gain_db": 0, "mute": false,
                     "solo": false, "locked": false, "items": [{
                        "id": "a1", "type": "clip", "duration_frames": 24,
                        "source": {"kind": "media", "ref": audio_ref},
                        "source_in_frame": 0, "source_rate": {"num": 24, "den": 1},
                        "media_info": {"frames": 24, "sample_rate": 48000, "channels": 1},
                        "record_start_frame": 0, "gain_db": 0, "fade_in_frames": 0, "fade_out_frames": 0,
                        "enabled": true, "label": "Tone"
                     }]}
                ],
                "transitions": [],
                "markers": [{"id": "m1", "frame": 12, "duration_frames": 1, "name": "Beat", "note": ""}]
            }],
            "slots": []
        }
    })
}

#[tokio::test]
async fn timeline_export_routes_over_generated_media() {
    if !ffmpeg_available() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let folder = projects.path().join("Timeline film");
    std::fs::create_dir_all(&folder).unwrap();
    let created =
        cineo_store::project::create_project(home.path(), &folder, "Timeline film").unwrap();
    let project_id = created.project_id.clone();
    let media = folder.join("media");
    std::fs::create_dir_all(&media).unwrap();
    let video = media.join("clip.mp4");
    let sound = media.join("tone.wav");
    let still = media.join("still.png");
    let outside = projects.path().join("outside.wav");
    ffmpeg(&[
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "testsrc=size=64x48:rate=10:duration=1",
        "-pix_fmt",
        "yuv420p",
        "-y",
        video.to_str().unwrap(),
    ]);
    ffmpeg(&[
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:duration=1",
        "-ar",
        "48000",
        "-ac",
        "1",
        "-y",
        sound.to_str().unwrap(),
    ]);
    ffmpeg(&[
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "color=c=red:size=64x48",
        "-frames:v",
        "1",
        "-y",
        still.to_str().unwrap(),
    ]);
    std::fs::write(&outside, b"not media").unwrap();

    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let project_ref = json!({"project_id": project_id, "directory": folder.to_string_lossy()});

    // Footage registration: one video, one still, one refused outside path.
    let (status, footage) = post(
        &app,
        &cookie,
        "/api/projects/timeline/footage/add",
        json!({
            "project_ref": project_ref,
            "paths": [video.to_string_lossy(), still.to_string_lossy(), outside.to_string_lossy()]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let added = footage["footage"].as_array().unwrap();
    assert_eq!(added.len(), 2, "{footage}");
    assert_eq!(added[0]["kind"], "video");
    assert_eq!(added[1]["kind"], "still");
    let video_ref = added[0]["ref"].as_str().unwrap().to_string();
    assert!(video_ref.starts_with("file:"));
    assert_eq!(footage["errors"][0]["code"], "outside_roots", "{footage}");

    // Sound registration (no placement yet) and peaks.
    let (status, audio) = post(
        &app,
        &cookie,
        "/api/projects/timeline/audio/add",
        json!({"project_ref": project_ref, "paths": [sound.to_string_lossy()]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(audio["audio"][0]["kind"], "audio");
    let audio_ref = audio["audio"][0]["ref"].as_str().unwrap().to_string();
    assert_eq!(audio["audio"][0]["sample_rate"], 48000);
    assert_eq!(audio["audio"][0]["channels"], 1);

    let (status, peaks) = post(
        &app,
        &cookie,
        "/api/projects/timeline/peaks",
        json!({"project_ref": project_ref, "ref": audio_ref, "buckets_per_second": 10, "sound": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{peaks}");
    assert_eq!(peaks["sample_rate"], 48000);
    assert_eq!(peaks["channels"], 1);
    assert_eq!(peaks["buckets_per_second"], 10);
    assert!(peaks["peaks"].as_array().unwrap().len() >= 9, "{peaks}");
    assert!(peaks["samples"].as_i64().unwrap() >= 47000);
    assert_eq!(peaks["sound"]["mime"], "audio/flac");
    assert!(!peaks
        .to_string()
        .contains(&folder.to_string_lossy().to_string()));
    let (_, missing) = post(
        &app,
        &cookie,
        "/api/projects/timeline/peaks",
        json!({"project_ref": project_ref, "ref": "file:0000000000000000000000000000000000000000000000000000000000000000"}),
    )
    .await;
    assert_eq!(missing["error"]["code"], "source_offline");

    // Use in Cut with a path places the whole sound on the music track at frame 0.
    let (status, used) = post(
        &app,
        &cookie,
        "/api/projects/timeline/use-in-cut",
        json!({"project_ref": project_ref, "path": sound.to_string_lossy()}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{used}");
    assert_eq!(used["use"], "file");
    assert_eq!(used["placed"]["track"], "A1");
    assert!(used["placed"]["revision"].as_u64().unwrap() >= 1);

    // Audio add with place creates the next free sound track (A2) and lands in one revision.
    let (status, placed_audio) = post(
        &app,
        &cookie,
        "/api/projects/timeline/audio/add",
        json!({
            "project_ref": project_ref,
            "paths": [sound.to_string_lossy()],
            "place": {
                "expected_revision": used["placed"]["revision"],
                "role": "effects",
                "at_frame": 0,
                "by": "artist"
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{placed_audio}");
    assert_eq!(placed_audio["placed"]["track"], "A2", "{placed_audio}");
    assert!(
        placed_audio["placed"]["revision"].as_u64().unwrap()
            > used["placed"]["revision"].as_u64().unwrap()
    );
    let revision_after_audio = placed_audio["placed"]["revision"].clone();

    // Write a cut with the registered video and sound, then check and render it.
    let (status, written) = post(
        &app,
        &cookie,
        "/api/projects/timeline/write",
        json!({
            "project_ref": project_ref,
            "expected_revision": revision_after_audio,
            "state": project_state(&project_id, &video_ref, &audio_ref, 10)["state"],
            "label": "Cut 1"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{written}");
    let revision = written["revision"].as_u64().unwrap();
    let document = json!({
        "schema": "studio.timeline/1",
        "project_id": project_id,
        "revision": revision,
        "state": project_state(&project_id, &video_ref, &audio_ref, 10)["state"]
    });

    let (status, check) = post(
        &app,
        &cookie,
        "/api/projects/timeline/export/check",
        json!({"project_ref": project_ref, "document": document}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{check}");
    assert_eq!(check["schema"], "studio.timeline-export-check/1");
    assert_eq!(check["ok"], true, "{check}");
    assert!(check["package_name"].is_string(), "{check}");

    // An offline source blocks the check.
    let mut offline_document = document.clone();
    offline_document["state"]["timelines"][0]["tracks"][0]["items"][0]["source"]["ref"] =
        json!("file:1111111111111111111111111111111111111111111111111111111111111111");
    let (_, offline) = post(
        &app,
        &cookie,
        "/api/projects/timeline/export/check",
        json!({"project_ref": project_ref, "document": offline_document}),
    )
    .await;
    assert_eq!(offline["ok"], false, "{offline}");
    assert_eq!(offline["items"][0]["code"], "offline");

    let (status, exported) = post(
        &app,
        &cookie,
        "/api/projects/timeline/export",
        json!({
            "schema": "studio.timeline-export-request/1",
            "project_ref": project_ref,
            "kind": "film",
            "document": document,
            "wait_ms": 20000
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{exported}");
    assert_eq!(exported["schema"], "studio.timeline-export-job/1");
    assert_eq!(exported["state"], "done", "{exported}");
    let job_id = exported["job_id"].as_str().unwrap().to_string();
    let result = &exported["result"];
    let package = result["folder"].as_str().unwrap();
    let film = result["files"]["film"].as_str().unwrap();
    assert_eq!(result["total_frames"], 24, "{result}");
    let package_path = if Path::new(package).is_absolute() {
        std::path::PathBuf::from(package)
    } else {
        folder.join(package)
    };
    let film_path = package_path.join(film);
    assert!(film_path.is_file(), "{}", film_path.display());

    // Status, queue and QC read the same job.
    let (status, job) = post(
        &app,
        &cookie,
        "/api/projects/timeline/export/status",
        json!({"job_id": job_id}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{job}");
    assert_eq!(job["state"], "done");
    let (status, queue) = post(
        &app,
        &cookie,
        "/api/projects/timeline/export/queue",
        json!({"project_ref": project_ref}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{queue}");
    assert_eq!(queue["schema"], "studio.timeline-export-queue/1");
    assert!(queue["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["job_id"] == job_id));

    let (status, qc) = post(
        &app,
        &cookie,
        "/api/projects/timeline/qc",
        json!({"project_ref": project_ref, "job_id": job_id}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{qc}");
    assert_eq!(qc["schema"], "studio.file-qc/1", "{qc}");
    assert!(qc["findings"].is_array());
    let (_, outside_qc) = post(
        &app,
        &cookie,
        "/api/projects/timeline/qc",
        json!({"project_ref": project_ref, "path": outside.to_string_lossy()}),
    )
    .await;
    assert_eq!(outside_qc["error"]["code"], "file_outside_roots");

    // A non-film package reports a verification note rather than claiming the Python verifier.
    let (status, fcpxml) = post(
        &app,
        &cookie,
        "/api/projects/timeline/export",
        json!({
            "schema": "studio.timeline-export-request/1",
            "project_ref": project_ref,
            "kind": "fcpxml",
            "document": document,
            "wait_ms": 20000
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{fcpxml}");
    assert_eq!(fcpxml["state"], "done", "{fcpxml}");
    assert!(fcpxml["result"]["files"]["fcpxml"].is_string(), "{fcpxml}");
    assert!(
        fcpxml["result"]["verification"]["ok"].as_bool().unwrap(),
        "{fcpxml}"
    );

    // A range export renders only [in, out) and answers the range.
    let (status, ranged) = post(
        &app,
        &cookie,
        "/api/projects/timeline/export",
        json!({
            "schema": "studio.timeline-export-request/1",
            "project_ref": project_ref,
            "kind": "film",
            "document": document,
            "range": {"in_frame": 6, "out_frame": 18},
            "wait_ms": 20000
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ranged}");
    assert_eq!(ranged["state"], "done", "{ranged}");
    assert_eq!(ranged["result"]["total_frames"], 12, "{ranged}");
    assert_eq!(ranged["result"]["range"]["in_frame"], 6, "{ranged}");

    // A done job cannot be removed from the queue; clearing finished jobs drops it.
    let (status, not_waiting) = post(
        &app,
        &cookie,
        "/api/projects/timeline/export/queue",
        json!({"project_ref": project_ref, "action": "remove", "job_id": job_id}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{not_waiting}");
    assert_eq!(not_waiting["error"]["code"], "not_waiting", "{not_waiting}");

    // Unknown jobs are 404s; cancel of a finished job answers its state.
    let (status, unknown) = post(
        &app,
        &cookie,
        "/api/projects/timeline/export/status",
        json!({"job_id": "tlexp_00000000000000000000000000000000"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{unknown}");
    assert_eq!(unknown["error"]["code"], "job_unknown");
    let (status, cancelled) = post(
        &app,
        &cookie,
        "/api/projects/timeline/export/cancel",
        json!({"job_id": job_id}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    assert_eq!(cancelled["state"], "done");

    let (status, cleared) = post(
        &app,
        &cookie,
        "/api/projects/timeline/export/queue",
        json!({"project_ref": project_ref, "action": "clear_finished"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    assert!(
        cleared["cleared"]
            .as_array()
            .unwrap()
            .iter()
            .any(|id| id == &job_id),
        "{cleared}"
    );
}

fn loudness_document(project_id: &str) -> Value {
    json!({
        "schema": "studio.timeline/1",
        "project_id": project_id,
        "revision": 0,
        "state": {
            "active": "tl_loud",
            "timelines": [{
                "id": "tl_loud",
                "name": "Loud cut",
                "rate": {"num": 24, "den": 1},
                "format": {"width": 64, "height": 48, "fit": "fit"},
                "start_tc_frame": 0,
                "tracks": [
                    {"id": "V1", "kind": "video", "role": "storyline", "enabled": true, "locked": false,
                     "items": [{
                        "id": "c1", "type": "clip", "duration_frames": 24,
                        "source": {"kind": "media", "ref": "file:loud-video"},
                        "source_in_frame": 0, "source_rate": {"num": 10, "den": 1},
                        "media_info": {"frames": 10, "width": 64, "height": 48, "has_audio": false},
                        "record_start_frame": 0, "gain_db": 0, "fade_in_frames": 0, "fade_out_frames": 0,
                        "enabled": true, "audio": "off", "label": "Picture"
                     }]},
                    {"id": "A1", "kind": "audio", "role": "dialogue", "gain_db": 0, "mute": false,
                     "solo": false, "locked": false, "items": [{
                        "id": "a1", "type": "clip", "duration_frames": 24,
                        "source": {"kind": "media", "ref": "file:loud-tone"},
                        "source_in_frame": 0, "source_rate": {"num": 24, "den": 1},
                        "media_info": {"frames": 24, "sample_rate": 48000, "channels": 1},
                        "record_start_frame": 0, "gain_db": 0, "fade_in_frames": 0, "fade_out_frames": 0,
                        "enabled": true, "label": "Tone"
                     }]}
                ],
                "transitions": [],
                "markers": []
            }],
            "slots": []
        }
    })
}

fn film_path(exported: &Value, folder: &Path) -> std::path::PathBuf {
    let package = exported["result"]["folder"].as_str().unwrap();
    let package_path = if Path::new(package).is_absolute() {
        std::path::PathBuf::from(package)
    } else {
        folder.join(package)
    };
    package_path.join(exported["result"]["files"]["film"].as_str().unwrap())
}

fn film_sound_document(project_id: &str) -> Value {
    json!({
        "schema": "studio.timeline/1",
        "project_id": project_id,
        "revision": 0,
        "state": {
            "active": "tl_sound",
            "timelines": [{
                "id": "tl_sound",
                "name": "Film sound",
                "rate": {"num": 24, "den": 1},
                "format": {"width": 64, "height": 48, "fit": "fit"},
                "start_tc_frame": 0,
                "tracks": [{
                    "id": "V1", "kind": "video", "role": "storyline", "enabled": true, "locked": false,
                    "items": [{
                        "id": "c1", "type": "clip", "duration_frames": 24,
                        "source": {"kind": "media", "ref": "file:loud-av"},
                        "source_in_frame": 0, "source_rate": {"num": 10, "den": 1},
                        "media_info": {"frames": 10, "width": 64, "height": 48, "has_audio": true},
                        "record_start_frame": 0, "gain_db": 0, "fade_in_frames": 0, "fade_out_frames": 0,
                        "enabled": true, "audio": "on", "label": "Picture with sound"
                    }]
                }],
                "transitions": [],
                "markers": []
            }],
            "slots": []
        }
    })
}

#[tokio::test]
async fn timeline_export_applies_delivery_loudness() {
    if !ffmpeg_available() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let folder = projects.path().join("Loudness film");
    std::fs::create_dir_all(&folder).unwrap();
    let created =
        cineo_store::project::create_project(home.path(), &folder, "Loudness film").unwrap();
    let project_id = created.project_id.clone();
    let media = folder.join("media");
    std::fs::create_dir_all(&media).unwrap();
    let video = media.join("clip.mp4");
    let tone = media.join("tone.wav");
    ffmpeg(&[
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "testsrc=size=64x48:rate=10:duration=1",
        "-pix_fmt",
        "yuv420p",
        "-y",
        video.to_str().unwrap(),
    ]);
    // A 440 Hz tone 12 dB up its default level: -9.8 LUFS and a -6.1 dBTP peak, so a
    // -1 dBTP ceiling alone changes nothing and a -7 dBTP ceiling needs a gain.
    ffmpeg(&[
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:duration=1:sample_rate=48000",
        "-af",
        "volume=12dB",
        "-ar",
        "48000",
        "-ac",
        "1",
        "-y",
        tone.to_str().unwrap(),
    ]);
    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let project_ref = json!({"project_id": project_id, "directory": folder.to_string_lossy()});
    let document = loudness_document(&project_id);
    let sources = json!({
        "file:loud-video": video.to_string_lossy(),
        "file:loud-tone": tone.to_string_lossy()
    });
    let export = |loudness: Value| {
        let app = app.clone();
        let cookie = cookie.clone();
        let project_ref = project_ref.clone();
        let document = document.clone();
        let sources = sources.clone();
        async move {
            post(
                &app,
                &cookie,
                "/api/projects/timeline/export",
                json!({
                    "schema": "studio.timeline-export-request/1",
                    "project_ref": project_ref,
                    "kind": "film",
                    "document": document,
                    "sources": sources,
                    "loudness": loudness,
                    "wait_ms": 20000
                }),
            )
            .await
        }
    };

    // Out-of-range delivery values are refused before a job starts.
    let (status, refused) = export(json!({"target_lufs": -4.0})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");

    // A target is applied by two-pass loudnorm; the written film is measured after.
    let (status, targeted) = export(json!({"target_lufs": -14.0})).await;
    assert_eq!(status, StatusCode::OK, "{targeted}");
    assert_eq!(targeted["state"], "done", "{targeted}");
    let loudness = &targeted["result"]["audio"]["loudness"];
    assert_eq!(loudness["target"]["integrated_lufs"], -14.0, "{loudness}");
    assert_eq!(loudness["target"]["true_peak_dbtp"], -1.0, "{loudness}");
    assert_eq!(loudness["lra_target_lu"], 11.0, "{loudness}");
    assert_eq!(loudness["normalization"], "loudnorm two-pass", "{loudness}");
    let after = loudness["after"]["integrated_lufs"].as_f64().unwrap();
    assert!((after + 14.0).abs() <= 1.5, "{loudness}");
    let peak = loudness["after"]["true_peak_dbtp"].as_f64().unwrap();
    assert!(peak <= -1.0, "{loudness}");
    let written = film_path(&targeted, &folder);
    let measured = cineo_export::mix::measure(Path::new("ffmpeg"), &written).unwrap();
    let measured_lufs = measured["integrated_lufs"].as_f64().unwrap();
    assert!((measured_lufs + 14.0).abs() <= 1.5, "{measured}");

    // No target under the ceiling: the sound is left as it was (no gain, no loudnorm).
    let (status, unchanged) = export(json!({"target_lufs": null, "ceiling_dbtp": -1.0})).await;
    assert_eq!(status, StatusCode::OK, "{unchanged}");
    assert_eq!(unchanged["state"], "done", "{unchanged}");
    let loudness = &unchanged["result"]["audio"]["loudness"];
    assert!(
        loudness["target"]["integrated_lufs"].is_null(),
        "{loudness}"
    );
    assert_eq!(loudness["normalization"], "none", "{loudness}");
    assert_eq!(loudness["lra_target_lu"], 11.0, "{loudness}");
    let before = loudness["before"]["integrated_lufs"].as_f64().unwrap();
    let after = loudness["after"]["integrated_lufs"].as_f64().unwrap();
    assert!((after - before).abs() <= 0.5, "{loudness}");

    // No target and a ceiling the sound is above: one gain, never louder, with LRA Off.
    let (status, gained) =
        export(json!({"target_lufs": null, "ceiling_dbtp": -7.0, "lra_lu": null})).await;
    assert_eq!(status, StatusCode::OK, "{gained}");
    assert_eq!(gained["state"], "done", "{gained}");
    let loudness = &gained["result"]["audio"]["loudness"];
    assert!(
        loudness["target"]["integrated_lufs"].is_null(),
        "{loudness}"
    );
    assert!(loudness["lra_target_lu"].is_null(), "{loudness}");
    assert!(
        loudness["normalization"].as_str().is_some_and(
            |value| value.starts_with("gain ") && value.ends_with("(true-peak ceiling)")
        ),
        "{loudness}"
    );
    let peak = loudness["after"]["true_peak_dbtp"].as_f64().unwrap();
    assert!(peak <= -7.0, "{loudness}");

    // A cut without sound tracks carries its own clip sound through the film's
    // audio chain; delivery loudness is applied to that written sound.
    let av = media.join("clip-with-sound.mp4");
    ffmpeg(&[
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "testsrc=size=64x48:rate=10:duration=1",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:duration=1:sample_rate=48000",
        "-af",
        "volume=12dB",
        "-c:v",
        "libx264",
        "-pix_fmt",
        "yuv420p",
        "-c:a",
        "aac",
        "-b:a",
        "192k",
        "-shortest",
        "-y",
        av.to_str().unwrap(),
    ]);
    let (status, film_sound) = post(
        &app,
        &cookie,
        "/api/projects/timeline/export",
        json!({
            "schema": "studio.timeline-export-request/1",
            "project_ref": project_ref,
            "kind": "film",
            "document": film_sound_document(&project_id),
            "sources": {"file:loud-av": av.to_string_lossy()},
            "loudness": {"target_lufs": -14.0},
            "wait_ms": 20000
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{film_sound}");
    assert_eq!(film_sound["state"], "done", "{film_sound}");
    let loudness = &film_sound["result"]["audio"]["loudness"];
    assert_eq!(loudness["normalization"], "loudnorm two-pass", "{loudness}");
    let after = loudness["after"]["integrated_lufs"].as_f64().unwrap();
    assert!((after + 14.0).abs() <= 1.5, "{loudness}");
    let peak = loudness["after"]["true_peak_dbtp"].as_f64().unwrap();
    assert!(peak <= -1.0, "{loudness}");

    // music_dry: the same music without its automation lands as audio:music-dry,
    // beside the mix and its stems.
    let (status, dry) = post(
        &app,
        &cookie,
        "/api/projects/timeline/export",
        json!({
            "schema": "studio.timeline-export-request/1",
            "project_ref": project_ref,
            "kind": "film",
            "document": loudness_document(&project_id),
            "sources": {"file:loud-video": video.to_string_lossy(), "file:loud-tone": tone.to_string_lossy()},
            "music_dry": true,
            "wait_ms": 20000
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{dry}");
    assert_eq!(dry["state"], "done", "{dry}");
    let files = dry["result"]["files"].as_object().expect("files");
    for key in ["audio:mix", "audio:dialogue", "audio:music", "audio:effects", "audio:music-dry"] {
        assert!(files.contains_key(key), "{dry}");
    }
    let package = film_path(&dry, &folder).parent().unwrap().to_path_buf();
    let dry_file = package.join(files["audio:music-dry"].as_str().unwrap());
    assert!(dry_file.is_file(), "{}", dry_file.display());
    // Without music_dry the same export carries no music-dry file.
    let (status, wet) = post(
        &app,
        &cookie,
        "/api/projects/timeline/export",
        json!({
            "schema": "studio.timeline-export-request/1",
            "project_ref": project_ref,
            "kind": "film",
            "document": loudness_document(&project_id),
            "sources": {"file:loud-video": video.to_string_lossy(), "file:loud-tone": tone.to_string_lossy()},
            "wait_ms": 20000
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{wet}");
    assert!(
        wet["result"]["files"]
            .get("audio:music-dry")
            .is_none_or(Value::is_null),
        "{wet}"
    );
}

#[tokio::test]
async fn timeline_export_cancels_a_waiting_job() {
    if !ffmpeg_available() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let folder = projects.path().join("Cancel film");
    std::fs::create_dir_all(&folder).unwrap();
    let created =
        cineo_store::project::create_project(home.path(), &folder, "Cancel film").unwrap();
    let project_id = created.project_id.clone();
    let media = folder.join("media");
    std::fs::create_dir_all(&media).unwrap();
    let video = media.join("clip.mp4");
    ffmpeg(&[
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "testsrc=size=64x48:rate=10:duration=1",
        "-pix_fmt",
        "yuv420p",
        "-y",
        video.to_str().unwrap(),
    ]);

    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let project_ref = json!({"project_id": project_id, "directory": folder.to_string_lossy()});
    let (status, footage) = post(
        &app,
        &cookie,
        "/api/projects/timeline/footage/add",
        json!({"project_ref": project_ref, "paths": [video.to_string_lossy()]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{footage}");
    let video_ref = footage["footage"][0]["ref"].as_str().unwrap().to_string();

    let items: Vec<Value> = (0..10)
        .map(|index| {
            json!({
                "id": format!("c{index}"),
                "type": "clip",
                "duration_frames": 24,
                "source": {"kind": "media", "ref": video_ref},
                "source_in_frame": 0,
                "source_rate": {"num": 10, "den": 1},
                "media_info": {"frames": 10, "width": 64, "height": 48, "has_audio": false},
                "record_start_frame": index * 24,
                "gain_db": 0,
                "fade_in_frames": 0,
                "fade_out_frames": 0,
                "enabled": true,
                "audio": "off",
                "label": format!("Clip {index}")
            })
        })
        .collect();
    let document = json!({
        "schema": "studio.timeline/1",
        "project_id": project_id,
        "revision": 0,
        "state": {
            "active": "tl_1",
            "timelines": [{
                "id": "tl_1",
                "name": "Long cut",
                "rate": {"num": 24, "den": 1},
                "format": {"width": 64, "height": 48, "fit": "fit"},
                "start_tc_frame": 0,
                "tracks": [{
                    "id": "V1", "kind": "video", "role": "storyline",
                    "enabled": true, "locked": false, "items": items
                }],
                "transitions": [],
                "markers": []
            }],
            "slots": []
        }
    });
    let request = |name: &str| {
        json!({
            "schema": "studio.timeline-export-request/1",
            "project_ref": project_ref,
            "kind": "film",
            "document": document,
            "name": name,
            "wait_ms": 0
        })
    };
    let (status, blocker) = post(
        &app,
        &cookie,
        "/api/projects/timeline/export",
        request("blocker"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{blocker}");
    let blocker_id = blocker["job_id"].as_str().unwrap().to_string();
    let (status, victim) = post(
        &app,
        &cookie,
        "/api/projects/timeline/export",
        request("victim"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{victim}");
    let victim_id = victim["job_id"].as_str().unwrap().to_string();
    let (status, cancelled) = post(
        &app,
        &cookie,
        "/api/projects/timeline/export/cancel",
        json!({"job_id": victim_id}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    assert!(
        matches!(
            cancelled["state"].as_str(),
            Some("waiting" | "running" | "cancelled")
        ),
        "{cancelled}"
    );
    let mut final_state = Value::Null;
    for _ in 0..200 {
        let (_, status) = post(
            &app,
            &cookie,
            "/api/projects/timeline/export/status",
            json!({"job_id": victim_id}),
        )
        .await;
        final_state = status;
        if !matches!(final_state["state"].as_str(), Some("waiting" | "running")) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(final_state["state"], "cancelled", "{final_state}");
    let (_, blocker_cancelled) = post(
        &app,
        &cookie,
        "/api/projects/timeline/export/cancel",
        json!({"job_id": blocker_id}),
    )
    .await;
    assert!(blocker_cancelled["state"].is_string());
}

#[tokio::test]
async fn timeline_export_persists_the_queue_store() {
    if !ffmpeg_available() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let folder = projects.path().join("Store film");
    std::fs::create_dir_all(&folder).unwrap();
    let created = cineo_store::project::create_project(home.path(), &folder, "Store film").unwrap();
    let project_id = created.project_id.clone();
    let media = folder.join("media");
    std::fs::create_dir_all(&media).unwrap();
    let video = media.join("clip.mp4");
    ffmpeg(&[
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "testsrc=size=64x48:rate=10:duration=1",
        "-pix_fmt",
        "yuv420p",
        "-y",
        video.to_str().unwrap(),
    ]);

    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let project_ref = json!({"project_id": project_id, "directory": folder.to_string_lossy()});
    let (status, footage) = post(
        &app,
        &cookie,
        "/api/projects/timeline/footage/add",
        json!({"project_ref": project_ref, "paths": [video.to_string_lossy()]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{footage}");
    let video_ref = footage["footage"][0]["ref"].as_str().unwrap().to_string();
    let document = json!({
        "schema": "studio.timeline/1",
        "project_id": project_id,
        "revision": 0,
        "state": {
            "active": "tl_1",
            "timelines": [{
                "id": "tl_1",
                "name": "Stored cut",
                "rate": {"num": 24, "den": 1},
                "format": {"width": 64, "height": 48, "fit": "fit"},
                "start_tc_frame": 0,
                "tracks": [{
                    "id": "V1", "kind": "video", "role": "storyline",
                    "enabled": true, "locked": false,
                    "items": [{
                        "id": "c1", "type": "clip", "duration_frames": 24,
                        "source": {"kind": "media", "ref": video_ref},
                        "source_in_frame": 0, "source_rate": {"num": 10, "den": 1},
                        "media_info": {"frames": 10, "width": 64, "height": 48, "has_audio": false},
                        "record_start_frame": 0, "gain_db": 0, "fade_in_frames": 0, "fade_out_frames": 0,
                        "enabled": true, "audio": "off", "label": "Clip"
                    }]
                }],
                "transitions": [],
                "markers": []
            }],
            "slots": []
        }
    });
    let store_path = folder.join("state").join("export-queue.json");

    // One film export: the queue is written to the project's store, every row
    // naming its owner, with the request and the settings (Render again).
    let request = json!({
        "schema": "studio.timeline-export-request/1",
        "project_ref": project_ref,
        "kind": "film",
        "document": document,
        "name": "First",
        "wait_ms": 20000
    });
    let (status, exported) = post(&app, &cookie, "/api/projects/timeline/export", request.clone()).await;
    assert_eq!(status, StatusCode::OK, "{exported}");
    assert_eq!(exported["state"], "done", "{exported}");
    assert_eq!(exported["number"], 1, "{exported}");
    let job_id = exported["job_id"].as_str().unwrap().to_string();
    assert!(store_path.is_file(), "the queue was not written to the project");
    let store: Value = serde_json::from_str(&std::fs::read_to_string(&store_path).unwrap()).unwrap();
    assert_eq!(store["schema"], "studio.timeline-export-queue-store/1", "{store}");
    assert_eq!(store["last_number"], 1, "{store}");
    let rows = store["jobs"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{store}");
    let row = &rows[0];
    assert_eq!(row["job_id"], job_id);
    assert_eq!(row["state"], "done");
    assert_eq!(row["number"], 1);
    assert!(
        row["owner"].as_str().unwrap().starts_with(&format!("{}:", std::process::id())),
        "{row}"
    );
    assert!(row["request"].is_object(), "{row}");
    assert!(row["settings"].is_object(), "{row}");
    assert!(row["started_at"].as_f64().unwrap() > 0.0, "{row}");
    assert_eq!(row["cancel_requested"], false, "{row}");

    // A row another process (or a restart) left running: its owner is gone, so
    // it comes back failed / app_closed — and status finds it through the store.
    let ghost_id = "tlexp_a1b2c3d4e5f60718293a4b5c6d7e8f90";
    let wall = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let ghost = json!({
        "job_id": ghost_id,
        "key": "ghost-key",
        "kind": "film",
        "state": "running",
        "number": 2,
        "label": "Ghost",
        "progress": 0.5,
        "stage": "rendering",
        "result": null,
        "error": null,
        "request": request,
        "settings": {"kind": "film"},
        "owner": "99999999:deadbeefdead",
        "started_at": wall - 5.0,
        "cancel_requested": false
    });
    let mut store = store.clone();
    store["jobs"] = json!([rows[0].clone(), ghost]);
    store["last_number"] = json!(2);
    std::fs::write(&store_path, serde_json::to_string(&store).unwrap()).unwrap();

    let (status, ghost_status) = post(
        &app,
        &cookie,
        "/api/projects/timeline/export/status",
        json!({"job_id": ghost_id}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ghost_status}");
    assert_eq!(ghost_status["schema"], "studio.timeline-export-job/1", "{ghost_status}");
    assert_eq!(ghost_status["state"], "failed", "{ghost_status}");
    assert_eq!(ghost_status["error"]["code"], "app_closed", "{ghost_status}");
    assert_eq!(ghost_status["number"], 2, "{ghost_status}");
    assert!(ghost_status["elapsed_ms"].as_u64().unwrap() >= 5000, "{ghost_status}");
    // The normalised row is written back to the store.
    let store: Value = serde_json::from_str(&std::fs::read_to_string(&store_path).unwrap()).unwrap();
    let ghost_row = store["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["job_id"] == ghost_id)
        .expect("the ghost row stays in the store");
    assert_eq!(ghost_row["state"], "failed", "{ghost_row}");
    assert_eq!(ghost_row["error"]["code"], "app_closed", "{ghost_row}");

    // The queue lists the project's whole queue — every process's jobs.
    let (status, queue) = post(
        &app,
        &cookie,
        "/api/projects/timeline/export/queue",
        json!({"project_ref": project_ref}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{queue}");
    let jobs = queue["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 2, "{queue}");
    assert!(
        jobs.iter().any(|row| row["job_id"] == ghost_id && row["state"] == "failed"),
        "{queue}"
    );
    assert!(
        jobs.iter().any(|row| row["job_id"] == job_id && row["state"] == "done"),
        "{queue}"
    );

    // Numbers come from the store: the next export is job 3.
    let second_request = json!({
        "schema": "studio.timeline-export-request/1",
        "project_ref": project_ref,
        "kind": "film",
        "document": document,
        "name": "Second",
        "wait_ms": 20000
    });
    let (status, second) = post(&app, &cookie, "/api/projects/timeline/export", second_request).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["state"], "done", "{second}");
    assert_eq!(second["number"], 3, "{second}");
    let second_id = second["job_id"].as_str().unwrap().to_string();

    // Render again from the stored row: the ghost exists only in the store.
    let (status, again) = post(
        &app,
        &cookie,
        "/api/projects/timeline/export/queue",
        json!({"project_ref": project_ref, "action": "again", "job_id": ghost_id}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    let again_id = again["again"].as_str().unwrap().to_string();
    assert_ne!(again_id, ghost_id, "{again}");
    let mut final_state = Value::Null;
    for _ in 0..200 {
        let (_, status) = post(
            &app,
            &cookie,
            "/api/projects/timeline/export/status",
            json!({"job_id": again_id}),
        )
        .await;
        final_state = status;
        if !matches!(final_state["state"].as_str(), Some("waiting") | Some("running")) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(final_state["state"], "done", "{final_state}");

    // Clear finished drops done / failed jobs from this process and the store.
    let (status, cleared) = post(
        &app,
        &cookie,
        "/api/projects/timeline/export/queue",
        json!({"project_ref": project_ref, "action": "clear_finished"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    let cleared = cleared["cleared"].as_array().unwrap();
    for id in [
        job_id.as_str(),
        ghost_id,
        second_id.as_str(),
        again_id.as_str(),
    ] {
        assert!(
            cleared.iter().any(|row| row.as_str() == Some(id)),
            "{cleared:?}"
        );
    }
    let store: Value = serde_json::from_str(&std::fs::read_to_string(&store_path).unwrap()).unwrap();
    assert_eq!(store["jobs"].as_array().unwrap().len(), 0, "{store}");
}

fn subtitles_document() -> Value {
    json!({
        "schema": "studio.subtitles/1",
        "revision": 1,
        "timelines": {
            "tl_1": {
                "track": cineo_subtitles::default_track("classic"),
                "cues": [{
                    "id": "st-aabbccdd", "start": 2, "end": 8, "text": "Hello there",
                    "words": [], "edited": false, "by": "artist"
                }]
            }
        }
    })
}

fn picture_document(project_id: &str, video_ref: &str, video_frames: i64) -> Value {
    json!({
        "schema": "studio.timeline/1",
        "project_id": project_id,
        "revision": 1,
        "state": {
            "active": "tl_1",
            "timelines": [{
                "id": "tl_1",
                "name": "Subtitled cut",
                "rate": {"num": 24, "den": 1},
                "format": {"width": 64, "height": 48, "fit": "fit"},
                "start_tc_frame": 0,
                "tracks": [{
                    "id": "V1", "kind": "video", "role": "storyline", "enabled": true, "locked": false,
                    "items": [{
                        "id": "c1", "type": "clip", "duration_frames": 24,
                        "source": {"kind": "media", "ref": video_ref},
                        "source_in_frame": 0, "source_rate": {"num": 10, "den": 1},
                        "media_info": {"frames": video_frames, "width": 64, "height": 48, "has_audio": false},
                        "record_start_frame": 0, "gain_db": 0, "fade_in_frames": 0, "fade_out_frames": 0,
                        "enabled": true, "audio": "off", "label": "Clip"
                    }]
                }],
                "transitions": [],
                "markers": []
            }],
            "slots": []
        }
    })
}

#[tokio::test]
async fn timeline_export_writes_the_stored_subtitles() {
    if !ffmpeg_available() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let folder = projects.path().join("Subtitle film");
    std::fs::create_dir_all(&folder).unwrap();
    let created = cineo_store::project::create_project(home.path(), &folder, "Subtitle film").unwrap();
    let project_id = created.project_id.clone();
    let media = folder.join("media");
    std::fs::create_dir_all(&media).unwrap();
    let video = media.join("clip.mp4");
    ffmpeg(&[
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "testsrc=size=64x48:rate=10:duration=1",
        "-pix_fmt",
        "yuv420p",
        "-y",
        video.to_str().unwrap(),
    ]);
    // The cut's stored subtitle entry, as the subtitles routes would have written it.
    std::fs::create_dir_all(folder.join("state")).unwrap();
    std::fs::write(
        folder.join("state").join("subtitles.json"),
        serde_json::to_vec(&subtitles_document()).unwrap(),
    )
    .unwrap();

    let state = state(home.path());
    let app = build_app(state.clone());
    let cookie = cookie(&app, &state).await;
    let project_ref = json!({"project_id": project_id, "directory": folder.to_string_lossy()});
    let (status, footage) = post(
        &app,
        &cookie,
        "/api/projects/timeline/footage/add",
        json!({"project_ref": project_ref, "paths": [video.to_string_lossy()]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{footage}");
    let video_ref = footage["footage"][0]["ref"].as_str().unwrap().to_string();
    let document = picture_document(&project_id, &video_ref, 10);

    let export = |kind: String, subtitles: Option<String>| {
        let app = app.clone();
        let cookie = cookie.clone();
        let project_ref = project_ref.clone();
        let document = document.clone();
        async move {
            post(
                &app,
                &cookie,
                "/api/projects/timeline/export",
                json!({
                    "schema": "studio.timeline-export-request/1",
                    "project_ref": project_ref,
                    "kind": kind,
                    "document": document,
                    "subtitles": subtitles,
                    "wait_ms": 20000
                }),
            )
            .await
        }
    };

    let package_of = |result: &Value| -> std::path::PathBuf {
        let package = result["folder"].as_str().unwrap();
        let package_path = if Path::new(package).is_absolute() {
            std::path::PathBuf::from(package)
        } else {
            folder.join(package)
        };
        let manifest: Value =
            serde_json::from_str(&std::fs::read_to_string(package_path.join("manifest.json")).unwrap())
                .unwrap();
        let present = result["files"]["fcpxml"]
            .as_str()
            .is_some_and(|name| package_path.join(name).is_file())
            || result["files"]["film"]
                .as_str()
                .is_some_and(|name| package_path.join(name).is_file());
        assert!(present, "{result}");
        package_path
    };

    // FCPXML: the entry rides the document as iTT captions; the package also
    // carries <base>.srt and <base>.vtt and the manifest's subtitle facts.
    let (status, fcpxml) = export("fcpxml".to_string(), None).await;
    assert_eq!(status, StatusCode::OK, "{fcpxml}");
    assert_eq!(fcpxml["state"], "done", "{fcpxml}");
    assert!(fcpxml["result"]["files"]["subtitles_srt"].is_string(), "{fcpxml}");
    assert!(fcpxml["result"]["files"]["subtitles_vtt"].is_string(), "{fcpxml}");
    let package = package_of(&fcpxml["result"]);
    let srt = std::fs::read_to_string(
        package.join(fcpxml["result"]["files"]["subtitles_srt"].as_str().unwrap()),
    )
    .unwrap();
    assert!(srt.contains("1\n00:00:00,083 --> 00:00:00,333\nHello there"), "{srt}");
    let vtt = std::fs::read_to_string(
        package.join(fcpxml["result"]["files"]["subtitles_vtt"].as_str().unwrap()),
    )
    .unwrap();
    assert!(vtt.contains("WEBVTT") && vtt.contains("00:00:00.083 --> 00:00:00.333"), "{vtt}");
    let xml = std::fs::read_to_string(
        package.join(fcpxml["result"]["files"]["fcpxml"].as_str().unwrap()),
    )
    .unwrap();
    assert!(xml.contains("<caption lane=\"2\""), "{xml}");
    assert!(xml.contains("role=\"iTT?captionFormat=ITT.en\""), "{xml}");
    assert!(xml.contains("Hello there"), "{xml}");
    let manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(package.join("manifest.json")).unwrap())
            .unwrap();
    assert_eq!(
        manifest["subtitles"],
        json!({"cues": 1, "burned_in": false, "fcpxml_captions": true, "preset": "classic"}),
        "{manifest}"
    );

    // Film with "burn": the package renders with the subtitles laid in, and
    // still carries the srt/vtt files.
    let (status, burned) = export("film".to_string(), Some("burn".to_string())).await;
    assert_eq!(status, StatusCode::OK, "{burned}");
    assert_eq!(burned["state"], "done", "{burned}");
    assert!(burned["result"]["files"]["film"].is_string(), "{burned}");
    assert!(burned["result"]["files"]["subtitles_srt"].is_string(), "{burned}");
    let package = package_of(&burned["result"]);
    let film = package.join(burned["result"]["files"]["film"].as_str().unwrap());
    assert!(film.is_file(), "{}", film.display());
    let manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(package.join("manifest.json")).unwrap())
            .unwrap();
    assert_eq!(
        manifest["subtitles"],
        json!({"cues": 1, "burned_in": true, "fcpxml_captions": false, "preset": "classic"}),
        "{manifest}"
    );

    // "off": no subtitle files and no facts, and the picture is untouched —
    // frame 4 (inside the cue) differs from the burned film's frame 4.
    let (status, off) = export("film".to_string(), Some("off".to_string())).await;
    assert_eq!(status, StatusCode::OK, "{off}");
    assert_eq!(off["state"], "done", "{off}");
    assert!(off["result"]["files"]["subtitles_srt"].is_null(), "{off}");
    let package = package_of(&off["result"]);
    let manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(package.join("manifest.json")).unwrap())
            .unwrap();
    assert!(manifest["subtitles"].is_null(), "{manifest}");
    let frame = |film: &Path, out: &Path| {
        let status = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-i",
                &film.to_string_lossy(),
                "-vf",
                "select=eq(n\\,4)",
                "-frames:v",
                "1",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgb24",
                "-y",
                &out.to_string_lossy(),
            ])
            .status()
            .unwrap();
        assert!(status.success());
        std::fs::read(out).unwrap()
    };
    let burned_film = package_of(&burned["result"])
        .join(burned["result"]["files"]["film"].as_str().unwrap());
    let clean_film = package.join(off["result"]["files"]["film"].as_str().unwrap());
    let out = home.path().join("frame4.raw");
    let burned_frame = frame(&burned_film, &out);
    let clean_frame = frame(&clean_film, &out);
    assert_eq!(burned_frame.len(), clean_frame.len());
    assert_ne!(burned_frame, clean_frame, "the burn-in changed no pixels");
}
