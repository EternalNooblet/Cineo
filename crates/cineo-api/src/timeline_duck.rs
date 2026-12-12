//! Timeline ducking (lane fs-duck + p12-cutb): the apply route's speech
//! enrichment, the re-duck after an edit that moves dialogue or music, and the
//! read's `ducking` member. Ports
//! `routes/projects/timeline_duck_1.py` and the enrich step of
//! `routes/projects/timeline_1.py`.
//!
//! `continuo_timeline_apply` / the artist's "Duck under dialogue" send
//! auto_duck without ``speech``; ``enrich`` asks the speech detector to fill
//! it: every audible key-role source of the cut as it stands at that op
//! (earlier ops of the batch applied) is resolved and run through the local
//! speech detector, cached per file content sha256. Answers never carry a
//! path.
//!
//! After every applied batch that changes where dialogue sound is or where
//! music clips are, every unlocked music-role track whose ducking is on (no
//! record = on with the defaults) is re-keyed with its stored parameters in
//! the SAME document the edit writes: one revision, one Undo. A batch that
//! itself runs auto_duck or clear_volume_keys is the artist's own ducking step
//! and is left as it is. Without the speech detector (or when it fails) no key
//! is touched and the answer and the next read carry ONE named notice.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde_json::{json, Value};

use cineo_timeline::{duck_inputs, duck_on, key_sources, reduck, TimelineError};

use crate::{music_cache, speech, timeline_resolve, AppState};

// --- the notices --------------------------------------------------------------------------

const NOTICE_ENGINE: &str = "Speech detector not installed · ducking is off";
const NOTICE_FAILED: &str = "Speech detection failed · ducking is off";
const NOTICE_OFFLINE: &str = "Dialogue offline · ducking is off";

/// `_TIMELINE_DUCK_NOTICES`: the code -> the one named notice.
fn notice_for(code: &str) -> &'static str {
    match code {
        "speech_engine_missing" | "speech_engine_mismatch" => NOTICE_ENGINE,
        "speech_failed" => NOTICE_FAILED,
        "source_offline" => NOTICE_OFFLINE,
        _ => NOTICE_FAILED,
    }
}

/// `_TIMELINE_DUCK_NOTICE`: project id -> the last edit's notice (the read
/// shows it until a duck lands). Process memory only; the standing notice
/// keeps naming the cause after a restart.
fn notice_map() -> &'static Mutex<HashMap<String, String>> {
    static NOTICE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    NOTICE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn notice_of(project_id: &str) -> Option<String> {
    notice_map()
        .lock()
        .ok()
        .and_then(|notices| notices.get(project_id).cloned())
}

fn set_notice(project_id: &str, notice: &str) {
    if let Ok(mut notices) = notice_map().lock() {
        notices.insert(project_id.to_string(), notice.to_string());
    }
}

fn pop_notice(project_id: &str) {
    if let Ok(mut notices) = notice_map().lock() {
        notices.remove(project_id);
    }
}

// --- the speech cache location ---------------------------------------------------------------

/// `_timeline_speech_cache_dir()`: the speech leaf beside the music analysis
/// cache, under the Hermes home's id root.
fn speech_cache_dir(app: &AppState) -> PathBuf {
    music_cache::id_root_at(&app.layout.home.join("hermes")).join("speech")
}

// --- enrich ---------------------------------------------------------------------------------

/// `_timeline_rate_of`: the rate of the timeline the op names.
fn rate_of(state: Option<&Value>, op: &Value) -> Value {
    let wanted = op
        .get("timeline")
        .or_else(|| state.and_then(|state| state.get("active")));
    if let Some(timelines) = state.and_then(|state| state.get("timelines")).and_then(Value::as_array) {
        for timeline in timelines {
            if timeline.get("id").and_then(Value::as_str) == wanted.and_then(Value::as_str) {
                if let Some(rate) = timeline.get("rate") {
                    return rate.clone();
                }
            }
        }
    }
    json!({"num": 24, "den": 1})
}

/// `_timeline_sound_info`: (media_info, source_rate) of a sound clip from a
/// resolved source: a sound file is read at the timeline rate (whole frames of
/// its samples); a take or a video with sound at its own rate.
fn sound_info(
    fact: &Value,
    rate: &Value,
    index: usize,
    reference: &str,
) -> Result<(Value, Value), TimelineError> {
    let rate_num = rate.get("num").and_then(Value::as_i64).unwrap_or(24);
    let rate_den = rate.get("den").and_then(Value::as_i64).unwrap_or(1);
    if let Some(audio) = fact.get("audio").filter(|value| !value.is_null()) {
        let samples = audio.get("samples").and_then(Value::as_i64).unwrap_or(0);
        let sample_rate = audio.get("sample_rate").and_then(Value::as_i64).unwrap_or(0);
        let frames = if sample_rate != 0 {
            (samples * rate_num) / (sample_rate * rate_den)
        } else {
            0
        };
        return Ok((
            json!({
                "frames": frames,
                "sample_rate": audio.get("sample_rate").cloned().unwrap_or(Value::Null),
                "channels": audio.get("channels").cloned().unwrap_or(Value::Null)
            }),
            rate.clone(),
        ));
    }
    let info = fact.get("media_info").cloned().unwrap_or_else(|| json!({}));
    let frames = info.get("frames").and_then(Value::as_i64).unwrap_or(0);
    let has_audio = info.get("has_audio").and_then(Value::as_bool) == Some(true);
    let source_rate = fact.get("source_rate").cloned().unwrap_or(Value::Null);
    if frames == 0 || !has_audio || source_rate.is_null() {
        return Err(TimelineError {
            code: "no_sound".to_string(),
            message: format!("ops[{index}]: {reference} has no sound"),
            op_index: Some(index),
        });
    }
    Ok((
        json!({"frames": frames, "sample_rate": Value::Null, "channels": Value::Null}),
        source_rate,
    ))
}

/// `_timeline_duck_speech`: fill an auto_duck op's `speech` from the detector:
/// every audible key-role source of the cut as it stands, resolved and run
/// through the local speech detector.
fn duck_speech(
    app: &AppState,
    directory: &Path,
    project_id: &str,
    op: &Value,
    index: usize,
    state: &Value,
) -> Result<Value, TimelineError> {
    let key_role = op
        .get("key_role")
        .and_then(Value::as_str)
        .unwrap_or("dialogue")
        .to_string();
    if !matches!(key_role.as_str(), "dialogue" | "music" | "effects") {
        return Ok(op.clone()); // the algebra refuses it with its own message
    }
    // The timeline the op names, as it stands.
    let wanted = op.get("timeline").cloned().unwrap_or_else(|| {
        state
            .get("active")
            .cloned()
            .unwrap_or(Value::String(String::new()))
    });
    let timeline = state
        .get("timelines")
        .and_then(Value::as_array)
        .and_then(|timelines| {
            timelines.iter().find(|timeline| {
                timeline.get("id").and_then(Value::as_str) == wanted.as_str()
            })
        })
        .cloned()
        .unwrap_or(Value::Null);
    let mut out: BTreeMap<String, Vec<[i64; 2]>> = BTreeMap::new();
    let mut seen: Vec<String> = Vec::new();
    for source in key_sources(&timeline, &key_role) {
        if seen.iter().any(|reference| reference == &source.reference) {
            continue;
        }
        seen.push(source.reference.clone());
        let fact = timeline_resolve::resolve(app, directory, project_id, &source.reference);
        if fact.get("status").and_then(Value::as_str) != Some("online")
            || fact.get("path").and_then(Value::as_str).unwrap_or("").is_empty()
        {
            let reason = fact.get("reason").and_then(Value::as_str).unwrap_or("");
            return Err(TimelineError {
                code: "source_offline".to_string(),
                message: format!(
                    "ops[{index}]: {} is offline ({reason})",
                    source.reference
                ),
                op_index: Some(index),
            });
        }
        let found = speech::regions_ms(
            Path::new(fact["path"].as_str().unwrap_or("")),
            &cineo_voice::runner::ffmpeg_path(),
            Some(&speech_cache_dir(app)),
            None,
        )
        .map_err(|error| TimelineError {
            code: "timeline_unavailable".to_string(),
            message: format!("ops[{index}]: {error}"),
            op_index: Some(index),
        })?;
        let regions = found
            .get("regions")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let parsed: Vec<[i64; 2]> = regions
            .iter()
            .filter_map(|region| {
                let pair = region.as_array()?;
                Some([pair.first()?.as_i64()?, pair.get(1)?.as_i64()?])
            })
            .collect();
        out.insert(source.reference.clone(), parsed);
    }
    let mut answer = op.clone();
    answer["speech"] = json!(out);
    Ok(answer)
}

/// `_timeline_enrich` for the verbs this port has: an auto_duck without
/// `speech` gets it from the detector; a place_audio clip without media_info
/// gets it from the resolver; offline refuses. `state` is the document as it
/// stands before the batch (the per-op `current` applies earlier ops to it).
pub fn enrich(
    app: &AppState,
    directory: &Path,
    project_id: &str,
    ops: &[Value],
    state: Option<&Value>,
) -> Result<Vec<Value>, TimelineError> {
    let mut out: Vec<Value> = Vec::new();
    for (index, op) in ops.iter().enumerate() {
        let mut op = op.clone();
        let name = op.get("op").and_then(Value::as_str).unwrap_or("");
        if name == "auto_duck" && op.get("speech").is_none() {
            if let Some(state) = state {
                // The cut as it stands at this op (lane fs-duck).
                let current = if out.is_empty() {
                    state.clone()
                } else {
                    cineo_timeline::apply_ops(state, &out, false)
                        .map(|(current, _)| current)?
                };
                op = duck_speech(app, directory, project_id, &op, index, &current)?;
            }
            out.push(op);
            continue;
        }
        if name == "place_audio" {
            let sound = op.get("clip").cloned();
            if let Some(mut sound) = sound {
                if sound.is_object() && sound.get("media_info").is_none() {
                    let reference = sound
                        .get("source")
                        .and_then(|source| source.get("ref"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let fact = timeline_resolve::resolve(app, directory, project_id, &reference);
                    if fact.get("status").and_then(Value::as_str) != Some("online") {
                        let reason = fact
                            .get("reason")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        return Err(TimelineError {
                            code: "source_offline".to_string(),
                            message: format!("ops[{index}]: {reference} is offline ({reason})"),
                            op_index: Some(index),
                        });
                    }
                    let rate = rate_of(state, &op);
                    let (info, source_rate) = sound_info(&fact, &rate, index, &reference)?;
                    sound["media_info"] = info;
                    if sound.get("source_rate").is_none() {
                        sound["source_rate"] = source_rate;
                    }
                    if sound.get("label").and_then(Value::as_str).unwrap_or("").is_empty() {
                        if let Some(name) = fact
                            .get("footage")
                            .and_then(|footage| footage.get("name"))
                            .and_then(Value::as_str)
                        {
                            sound["label"] = json!(name);
                        }
                    }
                    op["clip"] = sound;
                    out.push(op);
                    continue;
                }
            }
        }
        // Lane w23-bins (CUT-180): a nested cut's facts come from the document
        // as it stands at this op; any other clip without media_info gets its
        // facts from the resolver, and offline refuses.
        if matches!(name, "append" | "insert" | "overwrite") {
            let target = op.get("clip").cloned();
            if let Some(mut target) = target.filter(|target| target.is_object()) {
                let is_cut = target
                    .get("source")
                    .and_then(|source| source.get("kind"))
                    .and_then(Value::as_str)
                    == Some("cut");
                if target.get("media_info").is_none() && is_cut {
                    if let Some(state) = state {
                        let current = if out.is_empty() {
                            state.clone()
                        } else {
                            cineo_timeline::apply_ops(state, &out, false)
                                .map(|(current, _)| current)?
                        };
                        let wanted = op.get("timeline").cloned().unwrap_or_else(|| {
                            current
                                .get("active")
                                .cloned()
                                .unwrap_or(Value::String(String::new()))
                        });
                        let outer = current
                            .get("timelines")
                            .and_then(Value::as_array)
                            .and_then(|timelines| {
                                timelines.iter().find(|timeline| {
                                    timeline.get("id").and_then(Value::as_str) == wanted.as_str()
                                })
                            })
                            .cloned();
                        let reference = target
                            .get("source")
                            .and_then(|source| source.get("ref"))
                            .cloned()
                            .unwrap_or(Value::Null);
                        let (info, source_rate) =
                            cineo_timeline::nest_media_info(&current, &reference, outer.as_ref())
                                .map_err(|mut error| {
                                    error.op_index = Some(index);
                                    error
                                })?;
                        target["media_info"] = info;
                        if target.get("source_rate").is_none() {
                            target["source_rate"] = source_rate;
                        }
                        op["clip"] = target;
                        out.push(op);
                        continue;
                    }
                }
                if target.get("media_info").is_none() {
                    let reference = target
                        .get("source")
                        .and_then(|source| source.get("ref"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let fact = timeline_resolve::resolve(app, directory, project_id, &reference);
                    if fact.get("status").and_then(Value::as_str) != Some("online") {
                        let reason = fact
                            .get("reason")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        return Err(TimelineError {
                            code: "source_offline".to_string(),
                            message: format!("ops[{index}]: {reference} is offline ({reason})"),
                            op_index: Some(index),
                        });
                    }
                    target["media_info"] = fact
                        .get("media_info")
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    if fact
                        .get("source_rate")
                        .is_some_and(|rate| !rate.is_null())
                        && target.get("source_rate").is_none()
                    {
                        target["source_rate"] = fact
                            .get("source_rate")
                            .cloned()
                            .unwrap_or(Value::Null);
                    }
                    op["clip"] = target;
                    out.push(op);
                    continue;
                }
            }
        }
        out.push(op);
    }
    Ok(out)
}

// --- the re-duck ----------------------------------------------------------------------------

/// `_timeline_reduck`: re-key the music of every timeline whose duck inputs
/// this batch changed (`after` is changed in place). Answers `None` (nothing
/// to do), `{"tracks": [...], "changed": [...]}` or `{"notice": text}`.
pub fn reduck_batch(
    app: &AppState,
    directory: &Path,
    project_id: &str,
    before: &Value,
    after: &mut Value,
    ops: &[Value],
) -> Result<Option<Value>, TimelineError> {
    if ops.iter().any(|op| {
        matches!(
            op.get("op").and_then(Value::as_str),
            Some("auto_duck") | Some("clear_volume_keys")
        )
    }) {
        pop_notice(project_id);
        return Ok(None);
    }
    let old: HashMap<String, Value> = before
        .get("timelines")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|timeline| {
            timeline
                .get("id")
                .and_then(Value::as_str)
                .map(|id| (id.to_string(), timeline.clone()))
        })
        .collect();
    let mut tracks: Vec<String> = Vec::new();
    let mut changed: Vec<String> = Vec::new();
    let Some(timelines) = after.get_mut("timelines").and_then(Value::as_array_mut) else {
        return Ok(None);
    };
    for timeline in timelines.iter_mut() {
        let on: Vec<String> = timeline
            .get("tracks")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|track| {
                track.get("kind").and_then(Value::as_str) == Some("audio")
                    && track.get("role").and_then(Value::as_str) == Some("music")
                    && track.get("locked").and_then(Value::as_bool) != Some(true)
                    && duck_on(track)
            })
            .filter_map(|track| track.get("id").and_then(Value::as_str).map(str::to_string))
            .collect();
        if on.is_empty() {
            continue;
        }
        let timeline_id = timeline.get("id").and_then(Value::as_str).unwrap_or("");
        if let Some(previous) = old.get(timeline_id) {
            if duck_inputs(previous) == duck_inputs(timeline) {
                continue;
            }
        }
        let mut regions: BTreeMap<String, Vec<[i64; 2]>> = BTreeMap::new();
        let mut seen: Vec<String> = Vec::new();
        for source in key_sources(timeline, "dialogue") {
            if seen.iter().any(|reference| reference == &source.reference) {
                continue;
            }
            seen.push(source.reference.clone());
            let fact = timeline_resolve::resolve(app, directory, project_id, &source.reference);
            if fact.get("status").and_then(Value::as_str) != Some("online")
                || fact.get("path").and_then(Value::as_str).unwrap_or("").is_empty()
            {
                set_notice(project_id, NOTICE_OFFLINE);
                return Ok(Some(json!({"notice": NOTICE_OFFLINE})));
            }
            match speech::regions_ms(
                Path::new(fact["path"].as_str().unwrap_or("")),
                &cineo_voice::runner::ffmpeg_path(),
                Some(&speech_cache_dir(app)),
                None,
            ) {
                Ok(found) => {
                    let parsed: Vec<[i64; 2]> = found
                        .get("regions")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                        .iter()
                        .filter_map(|region| {
                            let pair = region.as_array()?;
                            Some([pair.first()?.as_i64()?, pair.get(1)?.as_i64()?])
                        })
                        .collect();
                    regions.insert(source.reference.clone(), parsed);
                }
                Err(error) => {
                    let notice = notice_for(&error.code);
                    set_notice(project_id, notice);
                    return Ok(Some(json!({"notice": notice})));
                }
            }
        }
        let speech_map: BTreeMap<String, Vec<(i64, i64)>> = regions
            .into_iter()
            .map(|(reference, regions)| {
                (
                    reference,
                    regions
                        .into_iter()
                        .map(|[start, end]| (start, end))
                        .collect(),
                )
            })
            .collect();
        changed.extend(reduck(timeline, &speech_map)?);
        tracks.extend(on);
    }
    if tracks.is_empty() {
        return Ok(None);
    }
    pop_notice(project_id);
    Ok(Some(json!({"tracks": tracks, "changed": changed})))
}

// --- the read's ducking member ---------------------------------------------------------------

/// `_timeline_ducking_state`: the read's `ducking`: every music-role sound
/// track's switch + the last edit's notice; None without music.
pub fn ducking_state(state: &Value, project_id: &str) -> Option<Value> {
    let timelines = state.get("timelines").and_then(Value::as_array)?;
    let wanted = state.get("active").and_then(Value::as_str);
    let timeline = timelines
        .iter()
        .find(|timeline| timeline.get("id").and_then(Value::as_str) == wanted)
        .or_else(|| timelines.first())?;
    let mut tracks = serde_json::Map::new();
    if let Some(entries) = timeline.get("tracks").and_then(Value::as_array) {
        for track in entries {
            if track.get("kind").and_then(Value::as_str) == Some("audio")
                && track.get("role").and_then(Value::as_str) == Some("music")
            {
                if let Some(id) = track.get("id").and_then(Value::as_str) {
                    tracks.insert(
                        id.to_string(),
                        json!({"on": duck_on(track)}),
                    );
                }
            }
        }
    }
    let notice = notice_of(project_id).or_else(|| standing_notice(timeline).map(str::to_string));
    if tracks.is_empty() && notice.is_none() {
        return None;
    }
    let mut answer = json!({"tracks": tracks});
    if let Some(notice) = notice {
        answer["notice"] = json!(notice);
    }
    Some(answer)
}

/// `_timeline_duck_standing_notice`: the notice survives a restart while its
/// cause holds — a duck-on music track has dialogue or effects sound under its
/// clips, none of its clips carry automatic keys, and the detector is
/// unavailable (no inference, cached per process).
fn standing_notice(timeline: &Value) -> Option<&'static str> {
    let mut under: Vec<cineo_timeline::KeySource> =
        key_sources(timeline, "dialogue").into_iter().collect();
    under.extend(key_sources(timeline, "effects"));
    if under.is_empty() {
        return None;
    }
    let tracks = timeline.get("tracks").and_then(Value::as_array)?;
    for track in tracks {
        if track.get("kind").and_then(Value::as_str) != Some("audio")
            || track.get("role").and_then(Value::as_str) != Some("music")
            || !duck_on(track)
        {
            continue;
        }
        let items = track.get("items").and_then(Value::as_array);
        let has_auto = items
            .into_iter()
            .flatten()
            .any(|item| {
                item.get("volume_keys")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .any(|key| key.get("auto").and_then(Value::as_bool) == Some(true))
            });
        if has_auto {
            continue;
        }
        let spans: Vec<(i64, i64)> = items
            .into_iter()
            .flatten()
            .map(|item| {
                let start = item
                    .get("record_start_frame")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let duration = item
                    .get("duration_frames")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                (start, start + duration)
            })
            .collect();
        let overlaps = spans.iter().any(|&(start, end)| {
            under.iter().any(|source| {
                start < source.record_start + source.duration
                    && source.record_start < end
            })
        });
        if !overlaps {
            continue;
        }
        if !speech::available() {
            return Some(NOTICE_ENGINE);
        }
        return None;
    }
    None
}