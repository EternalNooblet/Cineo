//! `/api/generation/sound/check`: H3 sound lengths and the part of each file
//! a submit would use. Read-only; files are confined to the approved roots.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use axum::extract::State;
use axum::Json;
use serde_json::{json, Value};

use crate::{valid_project_id, AppState, ProjectReferenceBody};

const AUDIO_SUFFIXES: [&str; 6] = ["wav", "mp3", "flac", "m4a", "ogg", "opus"];
const AUDIO_MIN: f64 = 2.0;
const AUDIO_MAX: f64 = 15.0;
const AUDIO_TOTAL: f64 = 15.0;
const MAX_SUBJECT: i64 = 9;
const SOUND_KEYS: [&str; 6] = [
    "duration_seconds",
    "reference_images",
    "reference_videos",
    "reference_audios",
    "reference_video_sound",
    "sound_track",
];

fn audio_suffix(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .is_some_and(|suffix| AUDIO_SUFFIXES.contains(&suffix.as_str()))
}

fn confine(path: &str, roots: &[String]) -> Option<PathBuf> {
    let canonical = std::fs::canonicalize(path).ok()?;
    let allowed = roots.iter().any(|root| {
        cineo_store::roots::canonical(root)
            .map(|root| canonical.starts_with(root))
            .unwrap_or(false)
    });
    if allowed && canonical.is_file() {
        Some(canonical)
    } else {
        None
    }
}

fn audio_seconds(path: &Path) -> Option<f64> {
    let facts = cineo_media::probe::probe_sound(path).ok()?;
    facts
        .get("duration")
        .and_then(Value::as_f64)
        .filter(|duration| *duration > 0.0)
}

fn audio_streams(path: &Path) -> i64 {
    let output = Command::new(cineo_media::probe::locate("ffprobe"))
        .args([
            "-v",
            "error",
            "-select_streams",
            "a",
            "-show_entries",
            "stream=index",
            "-of",
            "csv=p=0",
            &path.to_string_lossy(),
        ])
        .output();
    match output {
        Ok(output) => String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| !line.trim().is_empty())
            .count() as i64,
        Err(_) => 0,
    }
}

fn effective_frames(duration: i64) -> i64 {
    let base = (duration * 24).max(5);
    base + ((5 - base).rem_euclid(17))
}

fn number(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite())
}

fn integer(value: Option<&Value>) -> Option<i64> {
    value.and_then(Value::as_i64)
}

fn problem(message: &str) -> Value {
    json!({
        "limit_seconds": AUDIO_TOTAL,
        "min_seconds": AUDIO_MIN,
        "max_seconds": AUDIO_MAX,
        "items": [],
        "total_seconds": 0.0,
        "problem": message
    })
}

fn resolve_source(value: &Value, roots: &[String]) -> Option<PathBuf> {
    confine(value.as_str()?, roots)
}

fn audio_entry(
    entry: &Value,
    index: usize,
    roots: &[String],
    labels: &mut Vec<Value>,
    spans: &mut Vec<f64>,
) -> Result<(Value, f64), String> {
    let object = entry
        .as_object()
        .ok_or_else(|| "Voice and music need a reference picture or clip".to_string())?;
    let source = object
        .get("source")
        .and_then(Value::as_str)
        .ok_or_else(|| "Sound file not WAV, MP3, FLAC, M4A, OGG or Opus".to_string())?;
    let path = Path::new(source);
    if !audio_suffix(path) {
        return Err("Sound file not WAV, MP3, FLAC, M4A, OGG or Opus".to_string());
    }
    let path = resolve_source(&Value::String(source.to_string()), roots)
        .ok_or_else(|| "A sound file is outside your folders or cannot be read".to_string())?;
    let seconds = audio_seconds(&path)
        .ok_or_else(|| "A sound file is outside your folders or cannot be read".to_string())?;
    let start = number(object.get("start")).unwrap_or(0.0).max(0.0);
    let end = number(object.get("end"))
        .map(|end| end.min(seconds))
        .unwrap_or(seconds);
    if end <= start {
        return Err("The chosen part of the sound file is empty".to_string());
    }
    let role = object
        .get("role")
        .and_then(Value::as_str)
        .ok_or_else(|| "Voice and music need a reference picture or clip".to_string())?;
    if !matches!(role, "voice_of" | "music_bed") {
        return Err("Voice and music need a reference picture or clip".to_string());
    }
    if role == "voice_of" {
        if let Some(subject) = integer(object.get("subject")) {
            if !(1..=MAX_SUBJECT).contains(&subject) {
                return Err("Voice and music need a reference picture or clip".to_string());
            }
        } else {
            return Err("Voice and music need a reference picture or clip".to_string());
        }
    }
    let used = end - start;
    labels.push(json!({
        "key": format!("reference_audios/{index}"),
        "label": format!("<Audio {}>", labels.len() + 1)
    }));
    spans.push(used);
    Ok((
        json!({
            "key": format!("reference_audios/{index}"),
            "label": format!("<Audio {}>", index + 1),
            "seconds": (seconds * 1000.0).round() / 1000.0,
            "used_seconds": (used * 1000.0).round() / 1000.0,
            "start": start,
            "role": role
        }),
        used,
    ))
}

pub async fn check(State(state): State<Arc<AppState>>, Json(request): Json<Value>) -> Json<Value> {
    let Some(object) = request.as_object() else {
        return Json(json!({"error": "invalid_request", "reason_code": "invalid_request"}));
    };
    let target_id = object
        .get("target_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !target_id.starts_with("minimax-h3-") {
        return Json(json!({"error": "invalid_request", "reason_code": "invalid_request"}));
    }
    let project_ref = object.get("project_ref").and_then(|reference| {
        Some(ProjectReferenceBody {
            project_id: reference.get("project_id")?.as_str()?.to_string(),
            directory: reference
                .get("directory")
                .and_then(Value::as_str)
                .map(ToString::to_string),
        })
    });
    if let Some(reference) = &project_ref {
        if !valid_project_id(&reference.project_id) {
            return Json(json!({"error": "invalid_request", "reason_code": "invalid_request"}));
        }
    }
    let requested: Vec<String> = object
        .get("approved_roots")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(ToString::to_string)
        .collect();
    let reference = project_ref.as_ref().map(|reference| {
        (
            reference.project_id.as_str(),
            reference.directory.as_deref(),
        )
    });
    let roots = match cineo_store::roots::resolve_roots(
        &state.layout.home,
        reference,
        &requested,
        &[],
        false,
        cineo_store::roots::Caller::Artist,
    ) {
        Ok(roots) => roots,
        Err(error) => {
            return Json(json!({
                "ok": false,
                "error": "Folder not approved.",
                "reason_code": error.code()
            }))
        }
    };
    let args = object
        .get("args")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if args.keys().any(|key| !SOUND_KEYS.contains(&key.as_str())) {
        return Json(json!({
            "error": "Only the sound fields and duration_seconds are read here",
            "reason_code": "invalid_request"
        }));
    }
    let duration = integer(args.get("duration_seconds")).unwrap_or(5);
    if !(4..=15).contains(&duration) {
        let mut answer = problem("Duration must be a whole number from 4 to 15 s");
        answer["problem_field"] = Value::String("duration_seconds".to_string());
        answer["duration_range"] = json!({"min": 4, "max": 15});
        return Json(answer);
    }
    let mut answer = problem("");
    answer["problem"] = Value::Null;
    answer["shot_seconds"] =
        json!((effective_frames(duration) as f64 / 24.0 * 1000.0).round() / 1000.0);
    let shot_seconds = effective_frames(duration) as f64 / 24.0;
    let mut item_values = Vec::new();
    let mut labels = Vec::new();
    let mut spans = Vec::new();
    let mut first_problem: Option<String> = None;
    let audios = args
        .get("reference_audios")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if audios.len() > 3 {
        first_problem = Some("At most 3 voice or music files".to_string());
    }
    if !audios.is_empty()
        && args
            .get("reference_images")
            .and_then(Value::as_array)
            .is_none_or(|items| items.is_empty())
        && args
            .get("reference_videos")
            .and_then(Value::as_array)
            .is_none_or(|items| items.is_empty())
    {
        first_problem = Some("Voice and music need a reference picture or clip".to_string());
    }
    for (index, entry) in audios.iter().enumerate() {
        match audio_entry(entry, index, &roots, &mut labels, &mut spans) {
            Ok((item, _)) => item_values.push(item),
            Err(message) => {
                first_problem.get_or_insert(message);
                break;
            }
        }
    }
    let videos = args
        .get("reference_videos")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let sound_indices: Vec<i64> = args
        .get("reference_video_sound")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_i64)
        .collect();
    for index in &sound_indices {
        if *index < 0 || *index as usize >= videos.len() {
            first_problem.get_or_insert("The clip's sound cannot be used".to_string());
            continue;
        }
        let Some(source) = videos
            .get(*index as usize)
            .and_then(|video| video.get("source"))
            .and_then(Value::as_str)
        else {
            first_problem.get_or_insert("The clip's sound cannot be used".to_string());
            continue;
        };
        let Some(path) = confine(source, &roots) else {
            first_problem.get_or_insert(
                "A sound file is outside your folders or cannot be read".to_string(),
            );
            continue;
        };
        let streams = audio_streams(&path);
        item_values.push(json!({
            "key": format!("reference_videos/{index}"),
            "role": "clip_sound",
            "has_sound": streams > 0
        }));
        if streams == 0 {
            first_problem.get_or_insert("A reference clip has no sound to use".to_string());
        }
    }
    if let Some(track) = args.get("sound_track").filter(|value| !value.is_null()) {
        if let Some(object) = track.as_object() {
            if let Some(source) = object.get("source").and_then(Value::as_str) {
                if let Some(path) = confine(source, &roots) {
                    if let Some(seconds) = audio_seconds(&path) {
                        let start = number(object.get("start")).unwrap_or(0.0).max(0.0);
                        let end = number(object.get("end"))
                            .map(|end| end.min(seconds).min(start + shot_seconds))
                            .unwrap_or(seconds.min(start + shot_seconds));
                        if end > start {
                            item_values.push(json!({
                                "key": "sound_track",
                                "seconds": (seconds * 1000.0).round() / 1000.0,
                                "used_seconds": ((end - start) * 1000.0).round() / 1000.0,
                                "start": start,
                                "role": "track"
                            }));
                        } else {
                            first_problem.get_or_insert(
                                "The chosen part of the sound file is empty".to_string(),
                            );
                        }
                    } else {
                        first_problem.get_or_insert(
                            "A sound file is outside your folders or cannot be read".to_string(),
                        );
                    }
                } else {
                    first_problem.get_or_insert(
                        "A sound file is outside your folders or cannot be read".to_string(),
                    );
                }
            }
        }
    }
    let total: f64 = spans.iter().sum();
    if spans
        .iter()
        .any(|seconds| *seconds < AUDIO_MIN - 0.01 || *seconds > AUDIO_MAX + 0.01)
    {
        first_problem.get_or_insert("Each voice or music file must last 2 to 15 s".to_string());
    }
    if total > AUDIO_TOTAL + 0.01 {
        first_problem.get_or_insert("Voice and music may last at most 15 s together".to_string());
    }
    answer["items"] = Value::Array(item_values);
    answer["total_seconds"] = json!((total * 1000.0).round() / 1000.0);
    if let Some(problem) = first_problem {
        answer["problem"] = Value::String(problem);
    }
    Json(answer)
}
