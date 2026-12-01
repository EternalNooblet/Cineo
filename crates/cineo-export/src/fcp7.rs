//! FCP7 XML (xmeml version 5) for Premiere Pro and Resolve, ported from
//! `core/dashboard/timeline_export/export_fcp7.py`.

use std::collections::HashMap;
use std::path::PathBuf;

use serde_json::Value;

use crate::model::Plan;
use crate::timebase::Rational;

pub const XMEML_VERSION: &str = "5";

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn rate_xml(rate: Rational) -> String {
    format!(
        "<rate><timebase>{}</timebase><ntsc>{}</ntsc></rate>",
        rate.timecode_base(),
        if rate.den != 1 && rate.num % 1000 != 0 {
            "TRUE"
        } else {
            "FALSE"
        }
    )
}

fn file_url(path: &std::path::Path) -> String {
    let mut text = String::from("file://localhost/");
    let path = path.to_string_lossy();
    for ch in path.trim_start_matches('/').chars() {
        match ch {
            ' ' => text.push_str("%20"),
            '#' => text.push_str("%23"),
            ch => text.push(ch),
        }
    }
    text
}

pub fn build_fcp7(plan: &Plan, remuxes: &HashMap<String, PathBuf>, name: &str) -> String {
    let mut files: HashMap<String, (String, PathBuf)> = HashMap::new();
    let mut next_file = 1_usize;
    let mut video_items = String::new();
    let mut audio_items = String::new();
    let mut video_track = String::new();
    let mut audio_track = String::new();
    let mut record = plan.start_tc_frame;
    for clip in &plan.storyline {
        let start = record;
        let end = record + clip.duration;
        record = end;
        if clip.kind == "gap" || clip.info.is_none() {
            continue;
        }
        let info = clip.info.as_ref().expect("info");
        let reference = clip
            .source
            .as_ref()
            .and_then(|source| source.get("ref"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let file_id = if let Some((id, _)) = files.get(reference) {
            id.clone()
        } else {
            let id = format!("file-{next_file}");
            next_file += 1;
            let path = remuxes
                .get(reference)
                .cloned()
                .unwrap_or_else(|| info.path.clone());
            files.insert(reference.to_string(), (id.clone(), path));
            id
        };
        let source_in = if info.is_still() { 0 } else { clip.source_in };
        let duration = if info.is_still() {
            clip.duration
        } else {
            clip.source_frames_used(plan.rate, None)
        };
        let mut item = format!(
            "            <clipitem id=\"clipitem-{}\">\n              <name>{}</name>\n              <enabled>{}</enabled>\n              <duration>{duration}</duration>\n              {}\n              <start>{}</start>\n              <end>{end}</end>\n              <in>{source_in}</in>\n              <out>{}</out>\n              <file id=\"{file_id}\"/>\n",
            escape(&clip.id),
            escape(if clip.label.is_empty() { &clip.id } else { &clip.label }),
            if clip.enabled { "TRUE" } else { "FALSE" },
            rate_xml(plan.rate),
            start,
            source_in + clip.duration
        );
        if let Some(retime) = &clip.retime {
            if retime.freeze() {
                item.push_str("              <filter><effect><name>Time Remap</name><effectid>timeremap</effectid><effectcategory>motion</effectcategory><effecttype>motion</effecttype><mediatype>video</mediatype><parameter><parameterid>speed</parameterid><value>0</value></parameter></effect></filter>\n");
            } else if retime.speed != Rational::whole(1) || retime.reverse {
                let speed = if retime.reverse {
                    -retime.speed.as_f64()
                } else {
                    retime.speed.as_f64()
                };
                item.push_str(&format!(
                    "              <filter><effect><name>Time Remap</name><effectid>timeremap</effectid><effectcategory>motion</effectcategory><effecttype>motion</effecttype><mediatype>video</mediatype><parameter><parameterid>speed</parameterid><value>{speed:.6}</value></parameter></effect></filter>\n"
                ));
            }
        }
        item.push_str("            </clipitem>\n");
        video_items.push_str(&item);
        if clip.audio {
            audio_items.push_str(&format!(
                "            <clipitem id=\"audio-{}\">\n              <name>{}</name>\n              <duration>{}</duration>\n              {}\n              <start>{start}</start>\n              <end>{end}</end>\n              <in>{source_in}</in>\n              <out>{}</out>\n              <file id=\"{file_id}\"/>\n              <sourcetrack><mediatype>audio</mediatype><trackindex>1</trackindex></sourcetrack>\n            </clipitem>\n",
                escape(&clip.id),
                escape(if clip.label.is_empty() { &clip.id } else { &clip.label }),
                clip.duration,
                rate_xml(plan.rate),
                source_in + clip.duration
            ));
        }
    }
    if let Some(music) = &plan.music {
        let reference = format!("file:{}", music.track_sha256);
        let file_id = if let Some((id, _)) = files.get(&reference) {
            id.clone()
        } else {
            let id = format!("file-{next_file}");
            let path = remuxes
                .get(&reference)
                .cloned()
                .unwrap_or_else(|| music.info.path.clone());
            files.insert(reference, (id.clone(), path));
            id
        };
        let start = plan.start_tc_frame + music.record_start;
        audio_items.push_str(&format!(
            "            <clipitem id=\"audio-music\">\n              <name>Song</name>\n              <duration>{}</duration>\n              {}\n              <start>{start}</start>\n              <end>{}</end>\n              <in>{}</in>\n              <out>{}</out>\n              <file id=\"{file_id}\"/>\n              <sourcetrack><mediatype>audio</mediatype><trackindex>1</trackindex></sourcetrack>\n            </clipitem>\n",
            music.duration,
            rate_xml(plan.rate),
            start + music.duration,
            music.source_in,
            music.source_in + music.duration
        ));
    }
    if !video_items.is_empty() {
        video_track = format!("          <track>\n{video_items}          </track>\n");
    }
    if !audio_items.is_empty() {
        audio_track = format!("          <track>\n{audio_items}          </track>\n");
    }
    let file_xml = files
        .values()
        .map(|(id, path)| {
            format!(
                "      <file id=\"{id}\">\n        <name>{}</name>\n        <pathurl>{}</pathurl>\n        <rate><timebase>{}</timebase><ntsc>{}</ntsc></rate>\n        <duration>{}</duration>\n      </file>\n",
                escape(path.file_name().and_then(|name| name.to_str()).unwrap_or("")),
                escape(&file_url(path)),
                plan.rate.timecode_base(),
                if plan.rate.den != 1 && plan.rate.num % 1000 != 0 { "TRUE" } else { "FALSE" },
                plan.total_frames()
            )
        })
        .collect::<String>();
    let start = plan.start_tc_frame;
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE xmeml>\n<xmeml version=\"{XMEML_VERSION}\">\n  <sequence id=\"sequence-1\">\n    <name>{}</name>\n    <duration>{}</duration>\n    {}\n    <timecode><rate>{}</rate><string>00:00:00:00</string><frame>{start}</frame><displayformat>NDF</displayformat></timecode>\n    <media>\n      <video>\n        <format><samplecharacteristics><width>{}</width><height>{}</height>{}</samplecharacteristics></format>\n{video_track}      </video>\n      <audio>\n        <format><samplecharacteristics><depth>24</depth><samplerate>48000</samplerate></samplecharacteristics></format>\n{audio_track}      </audio>\n    </media>\n  </sequence>\n  <files>\n{file_xml}  </files>\n</xmeml>\n",
        escape(name),
        plan.total_frames(),
        rate_xml(plan.rate),
        plan.rate.timecode_base(),
        plan.width,
        plan.height,
        rate_xml(plan.rate),
    )
}
