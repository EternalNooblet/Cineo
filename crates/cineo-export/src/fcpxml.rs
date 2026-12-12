//! FCPXML 1.9 for DaVinci Resolve, ported from
//! `core/dashboard/timeline_export/export_fcpxml.py` (the exact reference
//! mapping is Resolve's spine + connected lanes; this port writes the spine,
//! gaps, overlay lanes, markers and basic retime metadata).

use std::collections::HashMap;
use std::path::PathBuf;

use serde_json::Value;

use cineo_subtitles::display_text;

use crate::model::{Plan, PlanClip};
use crate::timebase::{fcpx_time, Rational};

pub const FCPXML_VERSION: &str = "1.9";

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn format_name(width: i64, height: i64, rate: Rational) -> String {
    let _ = (width, height, rate);
    format!("FFVideoFormat{}x{}", width, height)
}

fn file_url(path: &std::path::Path) -> String {
    let mut text = String::from("file://");
    for ch in path.to_string_lossy().chars() {
        match ch {
            ' ' => text.push_str("%20"),
            '#' => text.push_str("%23"),
            ch => text.push(ch),
        }
    }
    text
}

fn asset_id(index: usize) -> String {
    format!("a{index}")
}

/// One FCPXML 1.9 iTT caption (lane 2, anchored like a connected clip).
fn caption_xml(
    text: &str,
    name: &str,
    offset: &str,
    duration: &str,
    placement: &str,
    style_id: &str,
) -> String {
    format!(
        "          <caption lane=\"2\" offset=\"{offset}\" name=\"{name}\" duration=\"{duration}\" role=\"iTT?captionFormat=ITT.en\">\n            <text placement=\"{placement}\"><text-style ref=\"{style_id}\">{text}</text-style></text>\n            <text-style-def id=\"{style_id}\"><text-style font=\".AppleSystemUIFont\" fontSize=\"13\" fontFace=\"Regular\" fontColor=\"1 1 1 1\" backgroundColor=\"0 0 0 1\"/></text-style-def>\n          </caption>\n"
    )
}

/// The cut's subtitles as captions: each rides the clip that covers its first
/// frame (a local offset, like the reference's covering element); a cue that
/// starts on a gap rides the spine at its absolute offset.
fn captions_xml(
    captions: Option<&Value>,
    plan: &Plan,
) -> (HashMap<String, Vec<String>>, Vec<String>) {
    let mut inside: HashMap<String, Vec<String>> = HashMap::new();
    let mut loose: Vec<String> = Vec::new();
    let Some(entry) = captions else {
        return (inside, loose);
    };
    let total = plan.total_frames();
    let track = entry.get("track").cloned().unwrap_or(Value::Null);
    let rules = track.get("rules").cloned().unwrap_or(Value::Null);
    let style = track.get("style").cloned().unwrap_or(Value::Null);
    let placement = if style.get("y").and_then(Value::as_f64).unwrap_or(0.0) < 50.0 {
        "top"
    } else {
        "bottom"
    };
    let uppercase = style
        .get("uppercase")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let Some(cues) = entry.get("cues").and_then(Value::as_array) else {
        return (inside, loose);
    };
    for (number, cue) in cues.iter().enumerate() {
        let start = cue.get("start").and_then(Value::as_i64).unwrap_or(0);
        let end = cue.get("end").and_then(Value::as_i64).unwrap_or(0);
        if start >= total {
            continue;
        }
        let mut text =
            display_text(cue.get("text").and_then(Value::as_str).unwrap_or(""), &rules);
        if uppercase {
            text = text.to_uppercase();
        }
        let style_id = format!("ts{}", number + 1);
        let duration = fcpx_time((end.min(total) - start).max(1), plan.rate);
        let name: String = text.replace('\n', " ").chars().take(60).collect();
        let covering = plan
            .storyline
            .iter()
            .find(|clip| clip.kind != "gap" && clip.record_start <= start && start < clip.record_end());
        match covering {
            Some(clip) => inside.entry(clip.id.clone()).or_default().push(caption_xml(
                &escape(&text),
                &escape(&name),
                &fcpx_time(start - clip.record_start, plan.rate),
                &duration,
                placement,
                &style_id,
            )),
            None => loose.push(caption_xml(
                &escape(&text),
                &escape(&name),
                &fcpx_time(start, plan.rate),
                &duration,
                placement,
                &style_id,
            )),
        }
    }
    (inside, loose)
}

/// Build one FCPXML document. `remuxes` names the media copy per source ref;
/// `captions` is the cut's subtitle entry (studio.subtitles/1), written as
/// iTT captions (lane w23-subs).
pub fn build_fcpxml(
    plan: &Plan,
    remuxes: &HashMap<String, PathBuf>,
    project_name: &str,
    event_name: &str,
    captions: Option<&Value>,
) -> String {
    let (captions_inside, captions_loose) = captions_xml(captions, plan);
    let mut assets: Vec<(String, String, PathBuf, &PlanClip)> = Vec::new();
    let mut seen: HashMap<String, String> = HashMap::new();
    for clip in plan.storyline.iter().chain(plan.overlays.iter()) {
        let Some(info) = &clip.info else {
            continue;
        };
        let reference = clip
            .source
            .as_ref()
            .and_then(|source| source.get("ref"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if seen.contains_key(reference) {
            continue;
        }
        let id = asset_id(assets.len() + 1);
        let path = remuxes
            .get(reference)
            .cloned()
            .unwrap_or_else(|| info.path.clone());
        assets.push((id.clone(), reference.to_string(), path, clip));
        seen.insert(reference.to_string(), id);
    }
    let mut spine = String::new();
    for clip in &plan.storyline {
        let offset = fcpx_time(clip.record_start, plan.rate);
        let duration = fcpx_time(clip.duration, plan.rate);
        if clip.kind == "gap" || clip.info.is_none() {
            spine.push_str(&format!(
                "        <gap name=\"{}\" offset=\"{offset}\" duration=\"{duration}\" start=\"0s\"/>\n",
                escape(if clip.label.is_empty() { "Gap" } else { &clip.label })
            ));
            continue;
        }
        let reference = clip
            .source
            .as_ref()
            .and_then(|source| source.get("ref"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let id = seen.get(reference).cloned().unwrap_or_default();
        let start = if clip.is_still() {
            "0s".to_string()
        } else {
            fcpx_time(clip.source_in, clip.source_rate.unwrap_or(plan.rate))
        };
        spine.push_str(&format!(
            "        <asset-clip ref=\"{id}\" name=\"{}\" offset=\"{offset}\" duration=\"{duration}\" start=\"{start}\" enabled=\"{}\">\n",
            escape(if clip.label.is_empty() { &clip.id } else { &clip.label }),
            if clip.enabled { "1" } else { "0" }
        ));
        // Captions before markers: anchor items precede marker items in a clip.
        if let Some(items) = captions_inside.get(&clip.id) {
            for caption in items {
                spine.push_str(caption);
            }
        }
        for marker in &plan.markers {
            if marker.frame >= clip.record_start && marker.frame < clip.record_end() {
                spine.push_str(&format!(
                    "          <marker start=\"{}\" duration=\"{}\" value=\"{}\"/>\n",
                    fcpx_time(marker.frame - clip.record_start, plan.rate),
                    fcpx_time(marker.duration.max(1), plan.rate),
                    escape(if marker.name.is_empty() {
                        &marker.id
                    } else {
                        &marker.name
                    })
                ));
            }
        }
        spine.push_str("        </asset-clip>\n");
    }
    for caption in &captions_loose {
        spine.push_str(caption);
    }
    let mut lanes = String::new();
    for (lane, clip) in plan.overlays.iter().enumerate() {
        if clip.record_start >= plan.total_frames() {
            continue;
        }
        let Some(info) = &clip.info else {
            continue;
        };
        let reference = clip
            .source
            .as_ref()
            .and_then(|source| source.get("ref"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let id = seen.get(reference).cloned().unwrap_or_default();
        let start = if clip.is_still() {
            "0s".to_string()
        } else {
            fcpx_time(clip.source_in, clip.source_rate.unwrap_or(plan.rate))
        };
        lanes.push_str(&format!(
            "        <asset-clip ref=\"{id}\" lane=\"{}\" name=\"{}\" offset=\"{}\" duration=\"{}\" start=\"{start}\" enabled=\"{}\"/>\n",
            lane + 1,
            escape(if clip.label.is_empty() { &clip.id } else { &clip.label }),
            fcpx_time(clip.record_start, plan.rate),
            fcpx_time(clip.duration.min(plan.total_frames() - clip.record_start), plan.rate),
            if clip.enabled { "1" } else { "0" }
        ));
        let _ = info;
    }
    let mut resources = String::new();
    resources.push_str(&format!(
        "    <format id=\"r1\" name=\"{}\" frameDuration=\"{}\" width=\"{}\" height=\"{}\"/>\n",
        escape(&format_name(plan.width, plan.height, plan.rate)),
        fcpx_time(1, plan.rate),
        plan.width,
        plan.height
    ));
    for (id, _reference, path, clip) in &assets {
        let info = clip.info.as_ref().expect("asset info");
        let duration = if info.is_still() {
            fcpx_time(plan.total_frames(), plan.rate)
        } else {
            fcpx_time(
                info.frames.unwrap_or(0).max(0),
                info.rate.unwrap_or(plan.rate),
            )
        };
        let clip_name = if clip.label.is_empty() {
            clip.id.clone()
        } else {
            clip.label.clone()
        };
        resources.push_str(&format!(
            "    <asset id=\"{id}\" name=\"{}\" start=\"0s\" duration=\"{duration}\" hasVideo=\"1\" hasAudio=\"{}\" format=\"r1\">\n      <media-rep kind=\"original-media\" src=\"{}\"/>\n    </asset>\n",
            escape(&clip_name),
            if info.has_audio { "1" } else { "0" },
            escape(&file_url(path))
        ));
    }
    let total = fcpx_time(plan.total_frames(), plan.rate);
    let start = fcpx_time(plan.start_tc_frame, plan.rate);
    let tc_format = if plan.drop_frame { "DF" } else { "NDF" };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE fcpxml>\n<fcpxml version=\"{FCPXML_VERSION}\">\n  <resources>\n{resources}  </resources>\n  <library>\n    <event name=\"{}\">\n      <project name=\"{}\">\n        <sequence format=\"r1\" duration=\"{total}\" tcStart=\"{start}\" tcFormat=\"{tc_format}\">\n          <spine>\n{spine}{lanes}          </spine>\n        </sequence>\n      </project>\n    </event>\n  </library>\n</fcpxml>\n",
        escape(event_name),
        escape(project_name)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn plan() -> Plan {
        Plan {
            timeline_id: "tl1".to_string(),
            name: "Cut".to_string(),
            rate: Rational::new(24, 1),
            width: 1920,
            height: 1080,
            fit: "fit".to_string(),
            start_tc_frame: 0,
            storyline: vec![
                PlanClip {
                    id: "c1".to_string(),
                    kind: "clip".to_string(),
                    track: "V1".to_string(),
                    record_start: 0,
                    duration: 48,
                    source: None,
                    info: None,
                    source_in: 0,
                    source_rate: None,
                    audio: false,
                    enabled: true,
                    label: String::new(),
                    retime: None,
                    frame: None,
                    frame_offset: 0,
                    frame_whole: None,
                },
                PlanClip {
                    id: "g1".to_string(),
                    kind: "gap".to_string(),
                    track: "V1".to_string(),
                    record_start: 48,
                    duration: 24,
                    source: None,
                    info: None,
                    source_in: 0,
                    source_rate: None,
                    audio: false,
                    enabled: true,
                    label: String::new(),
                    retime: None,
                    frame: None,
                    frame_offset: 0,
                    frame_whole: None,
                },
            ],
            overlays: Vec::new(),
            overlay_enabled: false,
            music: None,
            markers: Vec::new(),
            sound_tracks: Vec::new(),
            transitions: Vec::new(),
            sound_solo: false,
            drop_frame: false,
            project_id: "pr1".to_string(),
            revision: None,
            warnings: Vec::new(),
            nests: Vec::new(),
            nest_ids: std::collections::BTreeMap::new(),
        }
    }

    fn entry(cues: Vec<Value>, y: f64) -> Value {
        json!({
            "track": {"style": {"preset": "classic", "y": y}},
            "cues": cues
        })
    }

    #[test]
    fn captions_ride_the_covering_clip_with_a_local_offset() {
        let plan = plan();
        let entry = entry(
            vec![json!({"id": "st-1", "start": 10, "end": 30, "text": "Hi"})],
            90.0,
        );
        let (inside, loose) = captions_xml(Some(&entry), &plan);
        assert!(loose.is_empty());
        let captions = inside.get("c1").expect("captions on c1");
        assert_eq!(captions.len(), 1);
        assert!(captions[0].contains("lane=\"2\""));
        assert!(captions[0].contains("role=\"iTT?captionFormat=ITT.en\""));
        // 10 frames at 24 fps, local to the clip; 20 frames of duration.
        assert!(captions[0].contains(&format!("offset=\"{}\"", fcpx_time(10, plan.rate))));
        assert!(captions[0].contains(&format!("duration=\"{}\"", fcpx_time(20, plan.rate))));
        assert!(captions[0].contains("placement=\"bottom\""));
        assert!(captions[0].contains(">Hi</text-style>"));
    }

    #[test]
    fn captions_on_gaps_ride_the_spine_and_cues_past_the_end_drop() {
        let plan = plan();
        let entry = entry(
            vec![
                json!({"id": "st-1", "start": 60, "end": 70, "text": "On the gap"}),
                json!({"id": "st-2", "start": 100, "end": 120, "text": "Past the end"}),
            ],
            10.0,
        );
        let (inside, loose) = captions_xml(Some(&entry), &plan);
        assert!(inside.is_empty());
        assert_eq!(loose.len(), 1);
        assert!(loose[0].contains(&format!("offset=\"{}\"", fcpx_time(60, plan.rate))));
        assert!(loose[0].contains("placement=\"top\""));
    }

    #[test]
    fn no_captions_without_an_entry_or_cues() {
        let plan = plan();
        let (inside, loose) = captions_xml(None, &plan);
        assert!(inside.is_empty() && loose.is_empty());
        let empty = entry(vec![], 90.0);
        let (inside, loose) = captions_xml(Some(&empty), &plan);
        assert!(inside.is_empty() && loose.is_empty());
    }
}
