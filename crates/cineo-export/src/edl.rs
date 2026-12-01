//! CMX3600 EDL fallback for V1, ported from
//! `core/dashboard/timeline_export/export_edl.py`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::model::Plan;
use crate::timebase::{timecode, Rational};

fn reel(stem: &str, used: &mut HashMap<String, String>, reference: &str) -> String {
    let mut base: String = stem
        .to_uppercase()
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect();
    base.truncate(8);
    if base.is_empty() {
        base = "AX".to_string();
    }
    let mut candidate = base.clone();
    let mut number = 1;
    while used.get(&candidate).is_some_and(|entry| entry != reference) {
        number += 1;
        let suffix = number.to_string();
        child_base(&base, &suffix).clone_into(&mut candidate);
    }
    used.insert(candidate.clone(), reference.to_string());
    candidate
}

fn child_base(base: &str, suffix: &str) -> String {
    let keep = 8_usize.saturating_sub(suffix.len());
    format!("{}{suffix}", &base[..base.len().min(keep)])
}

fn stamp(frame: i64, rate: Rational, drop: bool) -> String {
    timecode(frame, rate, drop).unwrap_or_else(|_| "00:00:00:00".to_string())
}

/// One CMX3600 EDL per video track: V1 = the storyline, V2 = the overlays.
pub fn build_edl(
    plan: &Plan,
    remuxes: &HashMap<String, PathBuf>,
    title: &str,
    track: &str,
) -> String {
    let rate = plan.rate;
    let mut lines = vec![
        format!("TITLE: {}", title.chars().take(70).collect::<String>()),
        if plan.drop_frame {
            "FCM: DROP FRAME".to_string()
        } else {
            "FCM: NON-DROP FRAME".to_string()
        },
        String::new(),
    ];
    let mut used: HashMap<String, String> = HashMap::new();
    let clips: Vec<&crate::model::PlanClip> = if track == "V1" {
        plan.storyline.iter().collect()
    } else {
        plan.overlays.iter().collect()
    };
    for (number, clip) in clips.iter().enumerate() {
        let rec_in = plan.start_tc_frame + clip.record_start;
        let rec_out = rec_in + clip.duration;
        if clip.kind == "gap" || clip.info.is_none() {
            lines.push(format!(
                "{:03}  BL       V     C        {} {} {} {}",
                number + 1,
                stamp(0, rate, plan.drop_frame),
                stamp(clip.duration, rate, plan.drop_frame),
                stamp(rec_in, rate, plan.drop_frame),
                stamp(rec_out, rate, plan.drop_frame)
            ));
            lines.push(String::new());
            continue;
        }
        let info = clip.info.as_ref().expect("info");
        let reference = clip
            .source
            .as_ref()
            .and_then(|source| source.get("ref"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let reel = reel(
            info.path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("clip"),
            &mut used,
            reference,
        );
        let (source_in, source_out) = if info.is_still() {
            (0, clip.duration)
        } else {
            let ratio = clip.source_rate.unwrap_or(rate).over(rate);
            let source_in = Rational::whole(clip.source_in).over(ratio).round();
            (source_in, source_in + clip.duration)
        };
        lines.push(format!(
            "{:03}  {reel:<8} V     C        {} {} {} {}",
            number + 1,
            stamp(source_in, rate, plan.drop_frame),
            stamp(source_out, rate, plan.drop_frame),
            stamp(rec_in, rate, plan.drop_frame),
            stamp(rec_out, rate, plan.drop_frame)
        ));
        if let Some(retime) = &clip.retime {
            let speed = if retime.freeze() {
                0.0
            } else {
                let base = rate.timecode_base() as f64;
                let value = (retime
                    .speed
                    .times(clip.source_rate.unwrap_or(rate))
                    .over(rate))
                .as_f64()
                    * base;
                if retime.reverse {
                    -value
                } else {
                    value
                }
            };
            lines.push(format!(
                "M2   {reel:<8}{speed:>9.1}                {}",
                stamp(source_in, rate, plan.drop_frame)
            ));
        }
        let path: &Path = remuxes
            .get(reference)
            .map(PathBuf::as_path)
            .unwrap_or(&info.path);
        lines.push(format!(
            "* FROM CLIP NAME: {}",
            path.file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("")
        ));
        lines.push(format!("* SOURCE FILE: {}", path.display()));
        if !clip.label.is_empty() {
            lines.push(format!(
                "* COMMENT: {}",
                clip.label.chars().take(120).collect::<String>()
            ));
        }
        if !clip.enabled {
            lines.push("* COMMENT: disabled in the timeline".to_string());
        }
        lines.push(String::new());
    }
    if track == "V1" {
        for marker in &plan.markers {
            if marker.frame < plan.total_frames() {
                let name = if marker.name.is_empty() {
                    marker.id.clone()
                } else {
                    marker.name.clone()
                }
                .replace('\n', " ");
                lines.push(format!(
                    "* LOC: {} BLUE    {}",
                    stamp(plan.start_tc_frame + marker.frame, rate, plan.drop_frame),
                    name.chars().take(120).collect::<String>()
                ));
            }
        }
    }
    let mut text = lines.join("\r\n");
    while text.ends_with("\r\n") {
        text.truncate(text.len() - 2);
    }
    format!("{text}\r\n")
}

pub fn build_marker_edl(plan: &Plan, title: &str) -> String {
    let rate = plan.rate;
    let mut lines = vec![
        format!("TITLE: {}", title.chars().take(70).collect::<String>()),
        if plan.drop_frame {
            "FCM: DROP FRAME".to_string()
        } else {
            "FCM: NON-DROP FRAME".to_string()
        },
        String::new(),
    ];
    let mut number = 0;
    for marker in &plan.markers {
        if marker.frame >= plan.total_frames() {
            continue;
        }
        number += 1;
        let at = plan.start_tc_frame + marker.frame;
        let length = marker.duration.max(1);
        let name = if marker.name.is_empty() {
            marker.id.clone()
        } else {
            marker.name.clone()
        }
        .replace('\n', " ")
        .replace('|', "/");
        lines.push(format!(
            "{number:03}  001      V     C        {} {} {} {}  ",
            stamp(at, rate, plan.drop_frame),
            stamp(at + 1, rate, plan.drop_frame),
            stamp(at, rate, plan.drop_frame),
            stamp(at + 1, rate, plan.drop_frame)
        ));
        lines.push(format!(
            " |C:ResolveColorBlue |M:{} |D:{length}",
            name.chars().take(120).collect::<String>()
        ));
        lines.push(String::new());
    }
    let mut text = lines.join("\r\n");
    while text.ends_with("\r\n") {
        text.truncate(text.len() - 2);
    }
    format!("{text}\r\n")
}
