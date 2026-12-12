//! Nested-cut conformance: the Python reference (`export_nest.py` + `model.build_plan`)
//! is the ground truth. `rust/fixtures/nest-cases.json` stages, for each case, the
//! input document and the reference's `flatten_document` state (+ warnings) and
//! `build_plan` summary. This test re-runs the Rust port over the same documents
//! with a fixed fact resolver and requires byte-exact agreement (error codes and
//! messages included).

use std::path::PathBuf;

use cineo_export::model::{
    build_plan, Plan, PlanClip, PlanMarker, PlanMusic, PlanSound, PlanSoundTrack, PlanTransition, Retime,
};
use cineo_export::nest::flatten_document;
use cineo_export::resolver::{MusicInfo, Resolver, SourceInfo, SoundInfo};
use cineo_export::timebase::Rational;
use serde_json::{json, Value};

/// Fixed facts keyed by `source.ref` / `music.track_sha256`, mirroring the Python
/// `MappingResolver` used to stage the fixture.
struct FixedResolver;

impl Resolver for FixedResolver {
    fn resolve(&self, source: &Value) -> Option<SourceInfo> {
        match source.get("ref").and_then(Value::as_str)? {
            "clip_a" => Some(SourceInfo {
                path: PathBuf::from("/media/clip_a.mp4"),
                frames: Some(240),
                rate: Some(Rational::new(24, 1)),
                width: 1920,
                height: 1080,
                has_audio: true,
                vfr: false,
            }),
            "clip_b" => Some(SourceInfo {
                path: PathBuf::from("/media/clip_b.mp4"),
                frames: Some(120),
                rate: Some(Rational::new(24, 1)),
                width: 1920,
                height: 1080,
                has_audio: false,
                vfr: false,
            }),
            "snd_1" => Some(SourceInfo {
                path: PathBuf::from("/media/snd_1.wav"),
                frames: Some(480),
                rate: Some(Rational::new(24, 1)),
                width: 1920,
                height: 1080,
                has_audio: true,
                vfr: false,
            }),
            _ => None,
        }
    }

    fn resolve_music(&self, music: &Value) -> Option<MusicInfo> {
        if music.get("track_sha256").and_then(Value::as_str)? == "song1" {
            Some(MusicInfo {
                path: PathBuf::from("/media/song1.wav"),
                duration: Rational::new(60, 1),
                sample_rate: 48000,
                channels: 2,
                link: None,
            })
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------- serialization

fn rat(value: &Rational) -> Value {
    json!({"num": value.num, "den": value.den})
}

fn opt_rat(value: &Option<Rational>) -> Value {
    match value {
        Some(value) => rat(value),
        None => Value::Null,
    }
}

fn path_of(path: &Option<PathBuf>) -> Value {
    match path {
        Some(path) => json!(path.display().to_string()),
        None => Value::Null,
    }
}

fn src_info(info: &Option<SourceInfo>) -> Value {
    match info {
        Some(info) => json!({
            "path": info.path.display().to_string(),
            "frames": info.frames,
            "rate": opt_rat(&info.rate),
            "width": info.width,
            "height": info.height,
            "has_audio": info.has_audio,
            "vfr": info.vfr,
        }),
        None => Value::Null,
    }
}

fn snd_info(info: &SoundInfo) -> Value {
    json!({
        "path": info.path.display().to_string(),
        "sample_rate": info.sample_rate,
        "channels": info.channels,
        "samples": info.samples,
        "link": path_of(&info.link),
    })
}

fn mus_info(info: &MusicInfo) -> Value {
    json!({
        "path": info.path.display().to_string(),
        "duration": rat(&info.duration),
        "sample_rate": info.sample_rate,
        "channels": info.channels,
        "link": path_of(&info.link),
    })
}

fn retime_json(retime: &Option<Retime>) -> Value {
    match retime {
        Some(retime) => json!({
            "speed": rat(&retime.speed),
            "reverse": retime.reverse,
            "sampling": retime.sampling,
        }),
        None => Value::Null,
    }
}

fn clip_json(clip: &PlanClip) -> Value {
    json!({
        "id": clip.id,
        "kind": clip.kind,
        "track": clip.track,
        "record_start": clip.record_start,
        "duration": clip.duration,
        "source": clip.source.clone(),
        "info": src_info(&clip.info),
        "source_in": clip.source_in,
        "source_rate": opt_rat(&clip.source_rate),
        "audio": clip.audio,
        "enabled": clip.enabled,
        "label": clip.label,
        "retime": retime_json(&clip.retime),
    })
}

fn sound_clip_json(sound: &PlanSound) -> Value {
    json!({
        "id": sound.id,
        "track": sound.track,
        "role": sound.role,
        "record_start": sound.record_start,
        "duration": sound.duration,
        "source": sound.source.clone(),
        "info": snd_info(&sound.info),
        "source_in": sound.source_in,
        "source_rate": rat(&sound.source_rate),
        "gain_db": sound.gain_db,
        "clip_gain_db": sound.clip_gain_db,
        "fade_in": sound.fade_in,
        "fade_out": sound.fade_out,
        "label": sound.label,
        "volume_keys": sound
            .volume_keys
            .iter()
            .map(|(frame, gain)| json!([frame, gain]))
            .collect::<Vec<_>>(),
    })
}

fn sound_track_json(track: &PlanSoundTrack) -> Value {
    json!({
        "id": track.id,
        "role": track.role,
        "gain_db": track.gain_db,
        "audible": track.audible,
        "clips": track.clips.iter().map(sound_clip_json).collect::<Vec<_>>(),
    })
}

fn marker_json(marker: &PlanMarker) -> Value {
    json!({
        "id": marker.id,
        "frame": marker.frame,
        "duration": marker.duration,
        "name": marker.name,
        "note": marker.note,
    })
}

fn transition_json(transition: &PlanTransition) -> Value {
    json!({
        "id": transition.id,
        "kind": transition.kind,
        "left": transition.left,
        "right": transition.right,
        "cut": transition.cut,
        "before": transition.before,
        "after": transition.after,
    })
}

fn music_json(music: &PlanMusic) -> Value {
    json!({
        "record_start": music.record_start,
        "source_in": music.source_in,
        "duration": music.duration,
        "gain_db": music.gain_db,
        "track_sha256": music.track_sha256,
        "map_id": music.map_id,
        "info": mus_info(&music.info),
    })
}

fn plan_json(plan: &Plan) -> Value {
    json!({
        "timeline_id": plan.timeline_id,
        "name": plan.name,
        "rate": rat(&plan.rate),
        "width": plan.width,
        "height": plan.height,
        "fit": plan.fit,
        "start_tc_frame": plan.start_tc_frame,
        "overlay_enabled": plan.overlay_enabled,
        "sound_solo": plan.sound_solo,
        "drop_frame": plan.drop_frame,
        "project_id": plan.project_id,
        "revision": plan.revision,
        "storyline": plan.storyline.iter().map(clip_json).collect::<Vec<_>>(),
        "overlays": plan.overlays.iter().map(clip_json).collect::<Vec<_>>(),
        "music": plan.music.as_ref().map(music_json),
        "markers": plan.markers.iter().map(marker_json).collect::<Vec<_>>(),
        "sound_tracks": plan.sound_tracks.iter().map(sound_track_json).collect::<Vec<_>>(),
        "transitions": plan.transitions.iter().map(transition_json).collect::<Vec<_>>(),
        "warnings": plan.warnings,
        "nests": plan.nests,
        "nest_ids": plan.nest_ids,
    })
}

// ---------------------------------------------------------------- test

fn error_of(value: &Value) -> Option<&Value> {
    value.get("error")
}

#[test]
fn nested_cuts_match_the_python_reference() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../rust/fixtures/nest-cases.json");
    let raw = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let cases: Vec<Value> = serde_json::from_str(&raw).expect("fixture parses");
    assert_eq!(cases.len(), 18, "fixture has 18 cases");
    let resolver = FixedResolver;

    for case in &cases {
        let name = case["name"].as_str().unwrap_or("?");
        let document = &case["document"];
        let timeline_id = case["timeline_id"].as_str();

        // flatten_document: state + warnings, or the refusal.
        let expected = &case["flatten"];
        match error_of(expected) {
            Some(expected_error) => {
                let error = flatten_document(document, timeline_id)
                    .err()
                    .unwrap_or_else(|| panic!("{name}: expected a flatten refusal"));
                assert_eq!(error.code, expected_error["code"].as_str().unwrap(), "{name}: flatten code");
                assert_eq!(error.message, expected_error["message"].as_str().unwrap(), "{name}: flatten message");
                assert_eq!(error.details, expected_error.get("details").cloned(), "{name}: flatten details");
            }
            None => {
                let (flat, warnings) = flatten_document(document, timeline_id)
                    .unwrap_or_else(|error| panic!("{name}: expected flatten ok, got {}: {}", error.code, error.message));
                assert_eq!(&flat, &expected["ok"], "{name}: flatten state");
                assert_eq!(&warnings, expected["warnings"].as_array().unwrap(), "{name}: flatten warnings");
            }
        }

        // build_plan: the plan summary, or the refusal.
        if let Some(expected_plan) = case.get("plan") {
            match error_of(expected_plan) {
                Some(expected_error) => {
                    let error = build_plan(document, &resolver, timeline_id)
                        .err()
                        .unwrap_or_else(|| panic!("{name}: expected a plan refusal"));
                    assert_eq!(error.code, expected_error["code"].as_str().unwrap(), "{name}: plan code");
                    assert_eq!(error.message, expected_error["message"].as_str().unwrap(), "{name}: plan message");
                    assert_eq!(error.details, expected_error.get("details").cloned(), "{name}: plan details");
                }
                None => {
                    let plan = build_plan(document, &resolver, timeline_id)
                        .unwrap_or_else(|error| panic!("{name}: expected plan ok, got {}: {}", error.code, error.message));
                    assert_eq!(plan_json(&plan), expected_plan["ok"], "{name}: plan");
                }
            }
        }
    }
}