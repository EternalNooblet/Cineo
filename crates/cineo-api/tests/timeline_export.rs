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
