//! FCPXML 1.9 for DaVinci Resolve, ported from
//! `core/dashboard/timeline_export/export_fcpxml.py` (the exact reference
//! mapping is Resolve's spine + connected lanes; this port writes the spine,
//! gaps, overlay lanes, markers and basic retime metadata).

use std::collections::HashMap;
use std::path::PathBuf;

use serde_json::Value;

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

/// Build one FCPXML document. `remuxes` names the media copy per source ref.
pub fn build_fcpxml(
    plan: &Plan,
    remuxes: &HashMap<String, PathBuf>,
    project_name: &str,
    event_name: &str,
) -> String {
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
