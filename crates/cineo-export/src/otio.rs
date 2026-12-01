//! OpenTimelineIO Timeline.1 JSON, ported from
//! `core/dashboard/timeline_export/export_otio.py`.

use std::collections::HashMap;
use std::path::PathBuf;

use serde_json::{json, Value};

use crate::model::{Plan, PlanClip};
use crate::timebase::Rational;

fn rate_json(rate: Rational) -> Value {
    json!({"num": rate.num, "den": rate.den})
}

fn source_range(clip: &PlanClip, plan: &Plan) -> Value {
    if clip.is_still() {
        return json!({"OTIO_SCHEMA": "TimeRange.1", "duration": {"OTIO_SCHEMA": "RationalTime.1", "rate": plan.rate.as_f64(), "value": clip.duration as f64}, "start_time": {"OTIO_SCHEMA": "RationalTime.1", "rate": plan.rate.as_f64(), "value": 0.0}});
    }
    let rate = clip.source_rate.unwrap_or(plan.rate);
    json!({
        "OTIO_SCHEMA": "TimeRange.1",
        "duration": {"OTIO_SCHEMA": "RationalTime.1", "rate": rate.as_f64(), "value": clip.source_frames_used(plan.rate, None) as f64},
        "start_time": {"OTIO_SCHEMA": "RationalTime.1", "rate": rate.as_f64(), "value": clip.source_in as f64}
    })
}

fn media_reference(path: &std::path::Path) -> Value {
    json!({
        "OTIO_SCHEMA": "ExternalReference.1",
        "target_url": format!("file://{}", path.to_string_lossy()),
        "available_range": null,
        "metadata": {}
    })
}

/// The Timeline.1 document for one plan.
pub fn build_otio(plan: &Plan, remuxes: &HashMap<String, PathBuf>, name: &str) -> Value {
    let mut children: Vec<Value> = Vec::new();
    let mut time = 0_i64;
    for clip in &plan.storyline {
        let range = clip.duration;
        if clip.kind == "gap" {
            children.push(json!({
                "OTIO_SCHEMA": "Gap.1",
                "name": clip.label,
                "source_range": {"OTIO_SCHEMA": "TimeRange.1", "duration": {"OTIO_SCHEMA": "RationalTime.1", "rate": plan.rate.as_f64(), "value": range as f64}, "start_time": {"OTIO_SCHEMA": "RationalTime.1", "rate": plan.rate.as_f64(), "value": 0.0}},
                "effects": [], "markers": [], "metadata": {}
            }));
            time += range;
            continue;
        }
        let Some(info) = &clip.info else {
            time += range;
            continue;
        };
        let reference = clip
            .source
            .as_ref()
            .and_then(|source| source.get("ref"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let path = remuxes
            .get(reference)
            .cloned()
            .unwrap_or_else(|| info.path.clone());
        let mut effects = Vec::new();
        if let Some(retime) = &clip.retime {
            if retime.freeze() {
                effects.push(
                    json!({"OTIO_SCHEMA": "FreezeFrame.1", "time_scalar": 0.0, "metadata": {}}),
                );
            } else if retime.speed != Rational::whole(1) || retime.reverse {
                let scalar = if retime.reverse {
                    -retime.speed.as_f64()
                } else {
                    retime.speed.as_f64()
                };
                effects.push(json!({"OTIO_SCHEMA": "LinearTimeWarp.1", "name": "Speed", "time_scalar": scalar, "metadata": {}}));
            }
        }
        children.push(json!({
            "OTIO_SCHEMA": "Clip.2",
            "name": if clip.label.is_empty() { clip.id.clone() } else { clip.label.clone() },
            "source_range": source_range(clip, plan),
            "media_references": {"DEFAULT_MEDIA": media_reference(&path)},
            "active_media_reference_key": "DEFAULT_MEDIA",
            "effects": effects,
            "markers": [],
            "metadata": {
                "film_suite": {
                    "id": clip.id,
                    "track": clip.track,
                    "record_start": clip.record_start,
                    "duration": clip.duration,
                    "source": clip.source,
                    "source_rate": clip.source_rate.map(rate_json),
                    "retime": clip.retime.as_ref().map(|retime| json!({
                        "speed": retime.speed.to_value(),
                        "reverse": retime.reverse,
                        "sampling": retime.sampling,
                        "freeze": retime.freeze()
                    }))
                }
            }
        }));
        time += range;
    }
    let mut overlay_children = Vec::new();
    for clip in &plan.overlays {
        if clip.record_start >= time {
            continue;
        }
        if let Some(info) = &clip.info {
            let reference = clip
                .source
                .as_ref()
                .and_then(|source| source.get("ref"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let path = remuxes
                .get(reference)
                .cloned()
                .unwrap_or_else(|| info.path.clone());
            overlay_children.push(json!({
                "OTIO_SCHEMA": "Clip.2",
                "name": if clip.label.is_empty() { clip.id.clone() } else { clip.label.clone() },
                "source_range": source_range(clip, plan),
                "media_references": {"DEFAULT_MEDIA": media_reference(&path)},
                "active_media_reference_key": "DEFAULT_MEDIA",
                "effects": [], "markers": [],
                "metadata": {"film_suite": {"id": clip.id, "track": clip.track, "record_start": clip.record_start, "duration": clip.duration}}
            }));
        }
    }
    let mut tracks = vec![json!({
        "OTIO_SCHEMA": "Track.1",
        "name": "V1",
        "kind": "Video",
        "children": children,
        "markers": plan.markers.iter().filter(|marker| marker.frame < time).map(|marker| json!({
            "OTIO_SCHEMA": "Marker.1",
            "name": if marker.name.is_empty() { marker.id.clone() } else { marker.name.clone() },
            "marked_range": {"OTIO_SCHEMA": "TimeRange.1", "duration": {"OTIO_SCHEMA": "RationalTime.1", "rate": plan.rate.as_f64(), "value": marker.duration.max(0) as f64}, "start_time": {"OTIO_SCHEMA": "RationalTime.1", "rate": plan.rate.as_f64(), "value": marker.frame as f64}},
            "metadata": {"film_suite": {"note": marker.note}}
        })).collect::<Vec<_>>(),
        "metadata": {}
    })];
    if !overlay_children.is_empty() {
        tracks.push(json!({
            "OTIO_SCHEMA": "Track.1",
            "name": "V2",
            "kind": "Video",
            "children": overlay_children,
            "markers": [],
            "metadata": {}
        }));
    }
    json!({
        "OTIO_SCHEMA": "Timeline.1",
        "name": name,
        "global_start_time": {"OTIO_SCHEMA": "RationalTime.1", "rate": plan.rate.as_f64(), "value": plan.start_tc_frame as f64},
        "tracks": {"OTIO_SCHEMA": "Stack.1", "name": "tracks", "children": tracks, "effects": [], "markers": [], "metadata": {}},
        "metadata": {
            "film_suite": {
                "timeline_id": plan.timeline_id,
                "revision": plan.revision,
                "rate": rate_json(plan.rate),
                "format": {"width": plan.width, "height": plan.height, "fit": plan.fit},
                "start_tc_frame": plan.start_tc_frame,
                "total_frames": plan.total_frames(),
                "warnings": plan.warnings
            }
        }
    })
}

pub fn dumps(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".to_string()) + "\n"
}
