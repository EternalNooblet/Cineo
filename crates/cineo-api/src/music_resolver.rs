#![allow(dead_code)]
//! Deterministic Effective Music Map resolver
//! (`core/dashboard/music_core/resolver.py`).
//!
//! Evidence and the artist's Interpretation are immutable inputs; the map is a
//! pure projection with content-bound IDs. The DSP analyzer is external, but
//! the timing algebra and its published JSON stay identical.

use std::cmp::Ordering;

use serde_json::{json, Map, Value};

use crate::music_contracts::{self, ContractError};

const RESOLVER: [(&str, &str); 2] = [("id", "studio.music-map-resolver"), ("version", "2")];
const SEMANTIC_LABELS: [&str; 16] = [
    "intro",
    "verse",
    "pre-chorus",
    "pre chorus",
    "chorus",
    "refrain",
    "hook",
    "bridge",
    "outro",
    "ending",
    "breakdown",
    "drop",
    "solo",
    "instrumental",
    "interlude",
    "transition",
];
const BAR_CAPABLE: [&str; 3] = ["fixed", "mixed", "beats_per_bar_only"];
const TIME_TOLERANCE: f64 = 0.000001;

fn resolver_value() -> Value {
    let mut out = Map::new();
    for (key, value) in RESOLVER {
        out.insert(key.to_string(), Value::String(value.to_string()));
    }
    Value::Object(out)
}

fn fail(message: &str) -> ContractError {
    ContractError(message.to_string())
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|value| value.is_finite())
}

fn duration(evidence: &Value) -> f64 {
    evidence["analyzer"]["decoded_audio"]["duration_seconds"]
        .as_f64()
        .unwrap_or(0.0)
}

fn refs(values: &[&str]) -> Vec<Value> {
    let mut unique: Vec<&str> = values
        .iter()
        .copied()
        .filter(|value| !value.is_empty())
        .collect();
    unique.sort_unstable();
    unique.dedup();
    unique
        .into_iter()
        .map(|value| Value::String(value.to_string()))
        .collect()
}

fn confidence(value: &Value) -> f64 {
    number(value).unwrap_or(-1.0)
}

fn candidate_choice(candidates: &[Value], selected_for_grid: bool) -> Option<Value> {
    candidates
        .iter()
        .filter(|row| !selected_for_grid || row["selected_for_grid"].as_bool().unwrap_or(false))
        .min_by(|left, right| {
            confidence(&right["confidence"])
                .partial_cmp(&confidence(&left["confidence"]))
                .unwrap_or(Ordering::Equal)
                .then_with(|| {
                    left["candidate_id"]
                        .as_str()
                        .unwrap_or("")
                        .cmp(right["candidate_id"].as_str().unwrap_or(""))
                })
        })
        .cloned()
}

fn catalog_sourced(catalog: &Value) -> bool {
    catalog["match"].as_str() == Some("sha256")
        && catalog["citations"]
            .as_array()
            .is_some_and(|citations| !citations.is_empty())
}

fn catalog_present(catalog: &Value) -> bool {
    catalog["match"].as_str() == Some("sha256")
}

fn catalog_tempo(catalog: &Value) -> Option<Value> {
    let value = catalog.get("tempo")?.as_object()?;
    let status = value.get("status")?.as_str()?;
    let bpm = value.get("bpm").and_then(Value::as_f64);
    if status == "fixed" {
        let bpm = bpm?;
        let confidence = value
            .get("candidates")
            .and_then(Value::as_array)
            .and_then(|rows| {
                rows.iter()
                    .find(|row| number(&row["bpm"]) == Some(bpm))
                    .and_then(|row| row.get("confidence").cloned())
            })
            .unwrap_or(Value::Null);
        return Some(json!({"status": "fixed", "bpm": bpm, "confidence": confidence}));
    }
    match status {
        "ambiguous" => Some(json!({"status": "ambiguous", "bpm": null, "confidence": null})),
        "none" => Some(json!({"status": "unavailable", "bpm": null, "confidence": null})),
        "variable" => Some(json!({"status": "variable", "bpm": null, "confidence": null})),
        _ => None,
    }
}

fn signal_tempo(evidence: &Value, selected_id: Option<&str>) -> (Option<Value>, bool) {
    let candidates = evidence["families"]["tempo"]["candidates"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if let Some(selected_id) = selected_id {
        if let Some(candidate) = candidates
            .iter()
            .find(|row| row["candidate_id"].as_str() == Some(selected_id))
        {
            return (Some(candidate.clone()), true);
        }
        return (None, false);
    }
    (
        candidate_choice(&candidates, true).or_else(|| candidate_choice(&candidates, false)),
        true,
    )
}

fn effective_grid_source(evidence: &Value, requested: &str, status: &str) -> String {
    if requested == "inherit" && status != "no_pulse" {
        let beats = &evidence["families"]["beats"];
        if beats["status"].as_str() != Some("unavailable")
            && beats["events"]
                .as_array()
                .is_some_and(|rows| !rows.is_empty())
        {
            return "detected_beats".to_string();
        }
    }
    requested.to_string()
}

fn warning(warnings: &mut Vec<Value>, code: &str, source_refs: Vec<Value>) {
    let row = json!({"code": code, "source_refs": source_refs});
    if !warnings.contains(&row) {
        warnings.push(row);
    }
}

fn tempo_claim(
    evidence: &Value,
    body: &Value,
    catalog: &Value,
    warnings: &mut Vec<Value>,
) -> Value {
    let authored = &body["tempo"];
    let mode = authored["mode"].as_str().unwrap_or("inherit");
    let beat_unit = authored["beat_unit"].as_str().unwrap_or("quarter");
    let grid_requested = authored["grid_source"].as_str().unwrap_or("inherit");
    if mode == "fixed" {
        return json!({
            "status": "fixed",
            "bpm": authored["bpm"],
            "beat_unit": beat_unit,
            "grid_source": effective_grid_source(evidence, grid_requested, "fixed"),
            "confidence": 1.0,
            "source_refs": refs(&[
                "interpretation:tempo.bpm",
                "interpretation:tempo.beat_unit",
                "interpretation:tempo.grid_source",
                "interpretation:tempo.mode"
            ])
        });
    }
    if mode == "no_pulse" || mode == "variable" {
        return json!({
            "status": mode,
            "bpm": null,
            "beat_unit": beat_unit,
            "grid_source": grid_requested,
            "confidence": null,
            "source_refs": refs(&[
                "interpretation:tempo.beat_unit",
                "interpretation:tempo.grid_source",
                "interpretation:tempo.mode"
            ])
        });
    }
    let selected_id = authored["selected_candidate_id"].as_str();
    let mut selected = None;
    if let Some(selected_id) = selected_id {
        let (candidate, valid) = signal_tempo(evidence, Some(selected_id));
        if !valid {
            warning(
                warnings,
                "selected_candidate_missing",
                refs(&["interpretation:tempo.selected_candidate_id"]),
            );
        }
        selected = candidate;
    }
    let family = &evidence["families"]["tempo"];
    let catalog_claim = catalog_sourced(catalog)
        .then(|| catalog_tempo(catalog))
        .flatten();
    if let Some(selected) = selected {
        return json!({
            "status": "fixed",
            "bpm": selected["bpm"],
            "beat_unit": beat_unit,
            "grid_source": effective_grid_source(evidence, grid_requested, "fixed"),
            "confidence": selected.get("confidence").cloned().unwrap_or(Value::Null),
            "source_refs": refs(&[
                &format!("evidence:{}", selected["candidate_id"].as_str().unwrap_or("")),
                "interpretation:tempo.selected_candidate_id"
            ])
        });
    }
    if let Some(catalog_claim) = catalog_claim {
        return json!({
            "status": catalog_claim["status"],
            "bpm": catalog_claim["bpm"],
            "beat_unit": beat_unit,
            "grid_source": effective_grid_source(
                evidence,
                grid_requested,
                catalog_claim["status"].as_str().unwrap_or("unavailable")
            ),
            "confidence": catalog_claim["confidence"],
            "source_refs": refs(&["catalog:catalog_snapshot_hash", "catalog:tempo"])
        });
    }
    let (selected, _) = signal_tempo(evidence, None);
    if family["status"].as_str() == Some("ambiguous") {
        let candidates = family["candidates"].as_array().cloned().unwrap_or_default();
        let ambiguous = candidate_choice(&candidates, false);
        let source_refs = ambiguous
            .and_then(|row| {
                row["candidate_id"]
                    .as_str()
                    .map(|id| refs(&[&format!("evidence:{id}")]))
            })
            .unwrap_or_default();
        return json!({
            "status": "ambiguous",
            "bpm": null,
            "beat_unit": beat_unit,
            "grid_source": effective_grid_source(evidence, grid_requested, "ambiguous"),
            "confidence": null,
            "source_refs": source_refs
        });
    }
    match selected {
        None => json!({
            "status": "unavailable",
            "bpm": null,
            "beat_unit": beat_unit,
            "grid_source": effective_grid_source(evidence, grid_requested, "unavailable"),
            "confidence": null,
            "source_refs": []
        }),
        Some(selected) => json!({
            "status": "fixed",
            "bpm": selected["bpm"],
            "beat_unit": beat_unit,
            "grid_source": effective_grid_source(evidence, grid_requested, "fixed"),
            "confidence": selected.get("confidence").cloned().unwrap_or(Value::Null),
            "source_refs": refs(&[&format!("evidence:{}", selected["candidate_id"].as_str().unwrap_or(""))])
        }),
    }
}

fn copy_evidence_events(rows: &[Value], kind: &str, accents: bool) -> Vec<Value> {
    let mut ordered: Vec<(usize, Value)> = rows.iter().cloned().enumerate().collect();
    ordered.sort_by(|left, right| {
        number(&left.1["time_seconds"])
            .unwrap_or(0.0)
            .partial_cmp(&number(&right.1["time_seconds"]).unwrap_or(0.0))
            .unwrap_or(Ordering::Equal)
            .then_with(|| left.0.cmp(&right.0))
    });
    ordered
        .into_iter()
        .enumerate()
        .map(|(index, (_, row))| {
            let mut item = Map::new();
            item.insert(
                "event_id".to_string(),
                Value::String(format!("{kind}.{:06}", index + 1)),
            );
            item.insert("time_seconds".to_string(), row["time_seconds"].clone());
            item.insert(
                "source_refs".to_string(),
                Value::Array(refs(&[&format!(
                    "evidence:{}",
                    row["event_id"].as_str().unwrap_or("")
                )])),
            );
            if accents {
                item.insert("strength".to_string(), row["strength"].clone());
                item.insert("salience".to_string(), row["salience"].clone());
            }
            Value::Object(item)
        })
        .collect()
}

fn event_time(events: &[Value], index: usize) -> f64 {
    events
        .get(index)
        .and_then(|row| number(&row["time_seconds"]))
        .unwrap_or(0.0)
}

fn regular_grid_indices(anchor: f64, duration: f64, bpm: f64) -> (i64, i64) {
    if bpm <= 0.0 {
        return (1, 0);
    }
    let interval = 60.0 / bpm;
    let first = (-anchor / interval).ceil();
    let last = ((duration - anchor) / interval).floor();
    if !first.is_finite() || !last.is_finite() {
        return (1, 0);
    }
    (first as i64, last as i64)
}

fn regular_beats(anchor: f64, duration: f64, bpm: f64, source_refs: &[Value]) -> Vec<Value> {
    let (first, last) = regular_grid_indices(anchor, duration, bpm);
    if last < first {
        return Vec::new();
    }
    let delta = 60.0 / bpm;
    let mut out = Vec::new();
    let mut previous = None;
    for k in first..=last {
        let time = ((anchor + k as f64 * delta) * 1e9).round() / 1e9;
        if previous == Some(time) {
            return Vec::new();
        }
        previous = Some(time);
        out.push(json!({
            "event_id": format!("beat.{:06}", out.len() + 1),
            "time_seconds": time,
            "source_refs": source_refs
        }));
    }
    out
}

fn downbeats(evidence: &Value, authored: &Value, no_pulse: bool) -> Vec<Value> {
    if no_pulse || authored["mode"].as_str() == Some("none") {
        return Vec::new();
    }
    if authored["mode"].as_str() == Some("anchor") {
        return vec![json!({
            "event_id": "downbeat.000001",
            "time_seconds": authored["anchor_seconds"],
            "source_refs": refs(&[
                "interpretation:downbeat.anchor_seconds",
                "interpretation:downbeat.mode"
            ])
        })];
    }
    let family = &evidence["families"]["downbeats"];
    if family["status"].as_str() == Some("unavailable") {
        return Vec::new();
    }
    copy_evidence_events(
        family["events"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[]),
        "downbeat",
        false,
    )
}

fn beats(
    evidence: &Value,
    body: &Value,
    tempo: &Value,
    downbeats: &[Value],
    duration: f64,
    warnings: &mut Vec<Value>,
) -> Vec<Value> {
    if tempo["status"].as_str() == Some("no_pulse") {
        return Vec::new();
    }
    if tempo["grid_source"].as_str() == Some("regular_grid") {
        if tempo["status"].as_str() != Some("fixed") {
            return Vec::new();
        }
        if downbeats.is_empty() {
            warning(
                warnings,
                "regular_grid_anchor_missing",
                refs(&["interpretation:tempo.grid_source"]),
            );
            return Vec::new();
        }
        let anchor = event_time(downbeats, 0);
        let source_refs = if body["downbeat"]["mode"].as_str() == Some("anchor") {
            refs(&["interpretation:downbeat.anchor_seconds", "map:tempo"])
        } else {
            refs(&["map:downbeat.000001", "map:tempo"])
        };
        return regular_beats(
            anchor,
            duration,
            tempo["bpm"].as_f64().unwrap_or(0.0),
            &source_refs,
        );
    }
    let family = &evidence["families"]["beats"];
    if family["status"].as_str() == Some("unavailable") {
        return Vec::new();
    }
    copy_evidence_events(
        family["events"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[]),
        "beat",
        false,
    )
}

fn meter_claim(evidence: &Value, body: &Value, catalog: &Value) -> Value {
    let authored = &body["meter"];
    match authored["mode"].as_str() {
        Some("fixed") => {
            return json!({
                "status": "fixed",
                "beats_per_bar": authored["numerator"],
                "numerator": authored["numerator"],
                "denominator": authored["denominator"],
                "regions": [],
                "confidence": 1.0,
                "source_refs": refs(&[
                    "interpretation:meter.denominator",
                    "interpretation:meter.mode",
                    "interpretation:meter.numerator"
                ])
            })
        }
        Some("none") => {
            return json!({
                "status": "none",
                "beats_per_bar": null,
                "numerator": null,
                "denominator": null,
                "regions": [],
                "confidence": null,
                "source_refs": ["interpretation:meter.mode"]
            })
        }
        Some("mixed") => {
            let mut regions = Vec::new();
            let mut top_refs: Vec<String> = vec!["interpretation:meter.mode".to_string()];
            for row in authored["regions"].as_array().cloned().unwrap_or_default() {
                let reference = format!(
                    "interpretation:meter.region.{}",
                    row["region_id"].as_str().unwrap_or("")
                );
                regions.push(json!({
                    "region_id": row["region_id"],
                    "start_seconds": row["start_seconds"],
                    "end_seconds": row["end_seconds"],
                    "numerator": row["numerator"],
                    "denominator": row["denominator"],
                    "source_refs": [reference.clone()]
                }));
                top_refs.push(reference);
            }
            let refs_owned: Vec<&str> = top_refs.iter().map(String::as_str).collect();
            return json!({
                "status": "mixed",
                "beats_per_bar": null,
                "numerator": null,
                "denominator": null,
                "regions": regions,
                "confidence": 1.0,
                "source_refs": refs(&refs_owned)
            });
        }
        _ => {}
    }
    if catalog_sourced(catalog) {
        if let Some(catalog_meter) = catalog.get("meter").and_then(Value::as_object) {
            match catalog_meter.get("status").and_then(Value::as_str) {
                Some("fixed") => {
                    if let Some(value) = catalog_meter.get("value").and_then(Value::as_i64) {
                        return json!({
                            "status": "beats_per_bar_only",
                            "beats_per_bar": value,
                            "numerator": null,
                            "denominator": null,
                            "regions": [],
                            "confidence": null,
                            "source_refs": refs(&["catalog:catalog_snapshot_hash", "catalog:meter"])
                        });
                    }
                }
                Some(status @ ("mixed" | "ambiguous" | "none")) => {
                    return json!({
                        "status": status,
                        "beats_per_bar": null,
                        "numerator": null,
                        "denominator": null,
                        "regions": [],
                        "confidence": null,
                        "source_refs": refs(&["catalog:catalog_snapshot_hash", "catalog:meter"])
                    })
                }
                _ => {}
            }
        }
    }
    let family = &evidence["families"]["meter"];
    let candidates = family["candidates"].as_array().cloned().unwrap_or_default();
    if family["status"].as_str() == Some("ambiguous") {
        return json!({
            "status": "ambiguous",
            "beats_per_bar": null,
            "numerator": null,
            "denominator": null,
            "regions": [],
            "confidence": null,
            "source_refs": []
        });
    }
    if let Some(candidate) = candidate_choice(&candidates, false) {
        return json!({
            "status": "beats_per_bar_only",
            "beats_per_bar": candidate["beats_per_bar"],
            "numerator": null,
            "denominator": null,
            "regions": [],
            "confidence": candidate.get("confidence").cloned().unwrap_or(Value::Null),
            "source_refs": refs(&[&format!("evidence:{}", candidate["candidate_id"].as_str().unwrap_or(""))])
        });
    }
    json!({
        "status": "unavailable",
        "beats_per_bar": null,
        "numerator": null,
        "denominator": null,
        "regions": [],
        "confidence": null,
        "source_refs": []
    })
}

fn unit_factor(beat_unit: &str) -> f64 {
    match beat_unit {
        "whole" => 4.0,
        "half" => 2.0,
        "eighth" => 0.5,
        "dotted_quarter" => 1.5,
        _ => 1.0,
    }
}

fn bar_pulse_count(numerator: i64, denominator: i64, beat_unit: &str) -> Option<i64> {
    let pulses = (numerator as f64 * 4.0 / denominator as f64) / unit_factor(beat_unit);
    if (pulses - pulses.round()).abs() > 1e-9 || !(1.0..=256.0).contains(&pulses) {
        return None;
    }
    Some(pulses.round() as i64)
}

fn unique_phase_index(events: &[Value], phase: f64) -> Option<usize> {
    let mut found = None;
    let mut count = 0;
    for (index, event) in events.iter().enumerate() {
        if number(&event["time_seconds"]).is_some_and(|time| (time - phase).abs() <= TIME_TOLERANCE)
        {
            found = Some(index);
            count += 1;
        }
    }
    if count == 1 {
        found
    } else {
        None
    }
}

type BarGroup = (usize, Option<String>, i64, i64, Option<f64>);

fn bars(
    beats: &[Value],
    downbeats: &[Value],
    meter: &Value,
    duration: f64,
    beat_unit: &str,
) -> (Vec<Value>, bool) {
    let status = meter["status"].as_str().unwrap_or("unavailable");
    if !BAR_CAPABLE.contains(&status) {
        return (Vec::new(), false);
    }
    if status == "mixed"
        && meter["regions"]
            .as_array()
            .is_none_or(|rows| rows.is_empty())
    {
        return (Vec::new(), false);
    }
    if beats.is_empty() || downbeats.is_empty() {
        return (Vec::new(), BAR_CAPABLE.contains(&status));
    }
    let mut withheld = false;
    let mut groups: Vec<BarGroup> = Vec::new();
    if status == "fixed" || status == "beats_per_bar_only" {
        let Some(phase_index) = unique_phase_index(beats, event_time(downbeats, 0)) else {
            return (Vec::new(), true);
        };
        let pulse_count = if status == "beats_per_bar_only" {
            meter["beats_per_bar"].as_i64()
        } else {
            Some(
                bar_pulse_count(
                    meter["numerator"].as_i64().unwrap_or(0),
                    meter["denominator"].as_i64().unwrap_or(0),
                    beat_unit,
                )
                .unwrap_or(0),
            )
            .filter(|value| *value > 0)
        };
        let Some(pulse_count) = pulse_count else {
            return (Vec::new(), true);
        };
        groups.push((phase_index, None, pulse_count, 1, None));
    } else {
        let anchor_time = event_time(downbeats, 0);
        let regions = meter["regions"].as_array().cloned().unwrap_or_default();
        let Some(anchor_region_index) = regions.iter().position(|region| {
            number(&region["start_seconds"]).is_some_and(|start| start <= anchor_time)
                && number(&region["end_seconds"]).is_some_and(|end| anchor_time < end)
        }) else {
            return (Vec::new(), true);
        };
        let Some(global_phase_index) = unique_phase_index(beats, anchor_time) else {
            return (Vec::new(), true);
        };
        for (index, region) in regions.iter().enumerate() {
            let Some(pulse_count) = bar_pulse_count(
                region["numerator"].as_i64().unwrap_or(0),
                region["denominator"].as_i64().unwrap_or(0),
                beat_unit,
            ) else {
                withheld = true;
                continue;
            };
            if index < anchor_region_index {
                continue;
            }
            let (phase_index, downbeat_ordinal) = if index == anchor_region_index {
                (global_phase_index, 1)
            } else {
                let start = number(&region["start_seconds"]).unwrap_or(0.0);
                let Some(phase_index) = unique_phase_index(beats, start) else {
                    withheld = true;
                    continue;
                };
                (phase_index, 0)
            };
            groups.push((
                phase_index,
                region["region_id"].as_str().map(ToString::to_string),
                pulse_count,
                downbeat_ordinal,
                number(&region["end_seconds"]),
            ));
        }
    }
    let mut output = Vec::new();
    let mut ordinal = 0_i64;
    for (phase_index, region_id, pulse_count, downbeat_ordinal, region_end) in groups {
        let mut bar_start = phase_index;
        while bar_start < beats.len() {
            let start = event_time(beats, bar_start);
            if start >= duration - TIME_TOLERANCE
                || region_end.is_some_and(|end| start >= end - TIME_TOLERANCE)
            {
                break;
            }
            let next_start = bar_start + pulse_count.max(1) as usize;
            let next_time = if next_start >= beats.len() {
                duration
            } else {
                event_time(beats, next_start)
            };
            let mut candidates = vec![next_time, duration];
            if let Some(region_end) = region_end {
                candidates.push(region_end);
            }
            let end = candidates
                .into_iter()
                .min_by(|left, right| left.partial_cmp(right).unwrap_or(Ordering::Equal))
                .unwrap_or(duration);
            let end = if (end - duration).abs() <= TIME_TOLERANCE {
                duration
            } else {
                end
            };
            if end < start - TIME_TOLERANCE {
                break;
            }
            ordinal += 1;
            let mut refs_out: Vec<String> = vec!["map:tempo".to_string(), "map:meter".to_string()];
            match &region_id {
                None => refs_out.push(format!("map:downbeat.{downbeat_ordinal:06}")),
                Some(region_id) => {
                    refs_out.push(format!("interpretation:meter.region.{region_id}"));
                    if downbeat_ordinal > 0 {
                        refs_out.push(format!("map:downbeat.{downbeat_ordinal:06}"));
                    }
                }
            }
            let refs_owned: Vec<&str> = refs_out.iter().map(String::as_str).collect();
            output.push(json!({
                "bar_id": format!("bar.{ordinal:06}"),
                "number": ordinal,
                "start_seconds": start,
                "end_seconds": end,
                "meter_region_id": region_id,
                "source_refs": refs(&refs_owned)
            }));
            bar_start = next_start;
        }
    }
    (output, withheld)
}

fn is_semantic(label: &str) -> bool {
    let label = label.trim().to_lowercase();
    SEMANTIC_LABELS.contains(&label.as_str())
}

fn effective_section(
    start: f64,
    end: f64,
    label: &str,
    confidence: Value,
    source_refs: &[&str],
    source_kind: &str,
) -> Value {
    json!({
        "start_seconds": start,
        "end_seconds": end,
        "label": label,
        "label_kind": if (source_kind == "artist" || source_kind == "catalog") && is_semantic(label) {
            "semantic"
        } else {
            "neutral"
        },
        "confidence": confidence,
        "source_refs": refs(source_refs)
    })
}

fn sections(evidence: &Value, body: &Value, catalog: &Value, duration: f64) -> Vec<Value> {
    let mut rows = Vec::new();
    let authored = body["sections"].as_array().cloned().unwrap_or_default();
    if !authored.is_empty() {
        for row in &authored {
            let reference = format!(
                "interpretation:section.{}",
                row["section_id"].as_str().unwrap_or("")
            );
            rows.push(effective_section(
                number(&row["start_seconds"]).unwrap_or(0.0),
                number(&row["end_seconds"]).unwrap_or(0.0),
                row["label"].as_str().unwrap_or(""),
                row.get("confidence").cloned().unwrap_or(Value::Null),
                &[&reference],
                "artist",
            ));
        }
    } else if catalog_sourced(catalog) {
        if let Some(structure) = catalog.get("structure").and_then(Value::as_object) {
            if let Some(catalog_rows) = structure.get("sections").and_then(Value::as_array) {
                for (index, row) in catalog_rows.iter().enumerate() {
                    let Some(start) = number(&row["start"]) else {
                        continue;
                    };
                    let end = catalog_rows
                        .get(index + 1)
                        .and_then(|next| number(&next["start"]))
                        .unwrap_or(duration);
                    if end < start {
                        continue;
                    }
                    rows.push(effective_section(
                        start,
                        end,
                        row.get("label").and_then(Value::as_str).unwrap_or("A"),
                        Value::Null,
                        &["catalog:catalog_snapshot_hash", "catalog:structure"],
                        "catalog",
                    ));
                }
            }
        }
    } else {
        let family = &evidence["families"]["sections"];
        if family["status"].as_str() != Some("unavailable") {
            for row in family["candidates"].as_array().cloned().unwrap_or_default() {
                let reference = format!("evidence:{}", row["candidate_id"].as_str().unwrap_or(""));
                rows.push(effective_section(
                    number(&row["start_seconds"]).unwrap_or(0.0),
                    number(&row["end_seconds"]).unwrap_or(0.0),
                    row["label"].as_str().unwrap_or(""),
                    row.get("confidence").cloned().unwrap_or(Value::Null),
                    &[&reference],
                    "signal",
                ));
            }
        }
    }
    rows.sort_by(|left, right| {
        number(&left["start_seconds"])
            .unwrap_or(0.0)
            .partial_cmp(&number(&right["start_seconds"]).unwrap_or(0.0))
            .unwrap_or(Ordering::Equal)
            .then_with(|| {
                number(&left["end_seconds"])
                    .unwrap_or(0.0)
                    .partial_cmp(&number(&right["end_seconds"]).unwrap_or(0.0))
                    .unwrap_or(Ordering::Equal)
            })
            .then_with(|| {
                left["label"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(right["label"].as_str().unwrap_or(""))
            })
            .then_with(|| {
                music_contracts::canonical_json(&left["source_refs"])
                    .cmp(&music_contracts::canonical_json(&right["source_refs"]))
            })
    });
    let mut output = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut previous_end: Option<f64> = None;
    for row in rows {
        let start = number(&row["start_seconds"]).unwrap_or(0.0);
        let end = number(&row["end_seconds"]).unwrap_or(0.0);
        if previous_end.is_some_and(|previous| start < previous - TIME_TOLERANCE) {
            continue;
        }
        let identity = music_contracts::canonical_json(&row);
        if !seen.insert(identity.clone()) {
            continue;
        }
        let section = row.as_object().cloned().unwrap_or_else(Map::new);
        let id = format!(
            "section.{}",
            music_contracts::sha256_hex(&music_contracts::canonical_json(&row))
        );
        let mut out = Map::new();
        out.insert("section_id".to_string(), Value::String(id));
        for (key, value) in section {
            out.insert(key, value);
        }
        output.push(Value::Object(out));
        previous_end = Some(end);
    }
    output
}

fn timing(evidence: &Value, body: &Value) -> (Value, Value, Value, Value, Value) {
    let catalog = &evidence["families"]["catalog_facts"];
    let duration = duration(evidence);
    let mut warnings = Vec::new();
    let tempo = tempo_claim(evidence, body, catalog, &mut warnings);
    let no_pulse = tempo["status"].as_str() == Some("no_pulse");
    let downbeats = downbeats(evidence, &body["downbeat"], no_pulse);
    let beats = beats(evidence, body, &tempo, &downbeats, duration, &mut warnings);
    let meter = meter_claim(evidence, body, catalog);
    let (bars, withheld) = bars(
        &beats,
        &downbeats,
        &meter,
        duration,
        tempo["beat_unit"].as_str().unwrap_or("quarter"),
    );
    if withheld {
        warning(
            &mut warnings,
            "bar_math_withheld",
            refs(&["map:tempo", "map:meter"]),
        );
    }
    if evidence["migration"]["loss_flags"]
        .as_array()
        .is_some_and(|flags| !flags.is_empty())
    {
        warning(
            &mut warnings,
            "legacy_evidence_loss",
            refs(&["evidence:migration.loss_flags"]),
        );
    }
    if !catalog_present(catalog) {
        warning(
            &mut warnings,
            "catalog_snapshot_absent",
            refs(&["catalog:catalog_snapshot_hash"]),
        );
    }
    let order = |code: &str| match code {
        "selected_candidate_missing" => 0,
        "regular_grid_anchor_missing" => 1,
        "bar_math_withheld" => 2,
        "legacy_evidence_loss" => 3,
        "catalog_snapshot_absent" => 4,
        _ => 5,
    };
    warnings.sort_by(|left, right| {
        order(left["code"].as_str().unwrap_or(""))
            .cmp(&order(right["code"].as_str().unwrap_or("")))
            .then_with(|| {
                music_contracts::canonical_json(&left["source_refs"])
                    .cmp(&music_contracts::canonical_json(&right["source_refs"]))
            })
    });
    (
        tempo,
        Value::Array(beats),
        meter,
        Value::Array(downbeats),
        json!({"bars": bars, "warnings": warnings}),
    )
}

fn interpretation_body(
    interpretation: &Value,
    duration: f64,
) -> Result<(Value, Value), ContractError> {
    if interpretation.is_null() {
        return Ok((
            music_contracts::default_interpretation_body(),
            json!({"scope": {"kind": "default"}, "revision": 0}),
        ));
    }
    if let Some(text) = interpretation.as_str() {
        if text == "default" || text == "none" {
            return Ok((
                music_contracts::default_interpretation_body(),
                json!({"scope": {"kind": "default"}, "revision": 0}),
            ));
        }
    }
    if let Some(object) = interpretation.as_object() {
        if object.len() == 1
            && object
                .get("kind")
                .is_some_and(|value| value == "default" || value == "none")
        {
            return Ok((
                music_contracts::default_interpretation_body(),
                json!({"scope": {"kind": "default"}, "revision": 0}),
            ));
        }
        if object.len() == 2
            && object.get("revision").and_then(Value::as_i64) == Some(0)
            && object
                .get("scope")
                .and_then(Value::as_object)
                .is_some_and(|scope| scope.get("kind").and_then(Value::as_str) == Some("default"))
        {
            return Ok((
                music_contracts::default_interpretation_body(),
                json!({"scope": {"kind": "default"}, "revision": 0}),
            ));
        }
        let body_keys = ["tempo", "meter", "downbeat", "sections", "lyrics"];
        if object.len() == 5 && body_keys.iter().all(|key| object.contains_key(*key)) {
            let body =
                music_contracts::validate_interpretation_body(interpretation, Some(duration))?;
            return Ok((body, json!({"scope": {"kind": "default"}, "revision": 0})));
        }
    }
    let envelope = music_contracts::validate_interpretation(interpretation, Some(duration))?;
    let mut body = Map::new();
    for key in ["tempo", "meter", "downbeat", "sections", "lyrics"] {
        body.insert(key.to_string(), envelope[key].clone());
    }
    Ok((
        Value::Object(body),
        json!({"scope": envelope["scope"], "revision": envelope["revision"]}),
    ))
}

pub fn preview_music_map(evidence: &Value, interpretation: &Value) -> Result<Value, ContractError> {
    let evidence = music_contracts::validate_evidence(evidence)?;
    let duration = duration(&evidence);
    let (body, _) = interpretation_body(interpretation, duration)?;
    let body = music_contracts::validate_interpretation_against_evidence(
        &body,
        &evidence,
        evidence["track_sha256"].as_str().unwrap_or(""),
    )?;
    let (tempo, beats, meter, downbeats, rest) = timing(&evidence, &body);
    Ok(json!({
        "schema": "studio.music-map-preview/1",
        "track_sha256": evidence["track_sha256"],
        "evidence_id": evidence["evidence_id"],
        "draft_fingerprint": music_contracts::sha256_hex(&music_contracts::canonical_json(&body)),
        "resolver": resolver_value(),
        "duration_seconds": duration,
        "tempo": tempo,
        "beats": beats,
        "meter": meter,
        "downbeats": downbeats,
        "bars": rest["bars"],
        "warnings": rest["warnings"]
    }))
}

pub fn resolve_music_map(evidence: &Value, interpretation: &Value) -> Result<Value, ContractError> {
    let evidence = music_contracts::validate_evidence(evidence)?;
    let duration = duration(&evidence);
    let (body, projection) = interpretation_body(interpretation, duration)?;
    let body = music_contracts::validate_interpretation_against_evidence(
        &body,
        &evidence,
        evidence["track_sha256"].as_str().unwrap_or(""),
    )?;
    let (tempo, beats, meter, downbeats, rest) = timing(&evidence, &body);
    let catalog = &evidence["families"]["catalog_facts"];
    let sections = sections(&evidence, &body, catalog, duration);
    let accents = {
        let family = &evidence["families"]["accents"];
        if family["status"].as_str() == Some("unavailable") {
            Vec::new()
        } else {
            copy_evidence_events(
                family["events"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or(&[]),
                "accent",
                true,
            )
        }
    };
    let energy_family = &evidence["families"]["energy"];
    let energy = json!({
        "requested_sample_rate_hz": energy_family["requested_sample_rate_hz"],
        "hop_samples": energy_family["hop_samples"],
        "estimated_effective_sample_rate_hz": energy_family["estimated_effective_sample_rate_hz"],
        "samples": energy_family["samples"],
        "source_refs": if energy_family["status"].as_str() == Some("available") {
            vec!["evidence:energy"]
        } else {
            Vec::<&str>::new()
        }
    });
    let mut map = json!({
        "schema": "studio.music-map/1",
        "track_sha256": evidence["track_sha256"],
        "map_id": "",
        "evidence_id": evidence["evidence_id"],
        "interpretation": projection,
        "resolver": resolver_value(),
        "duration_seconds": evidence["analyzer"]["decoded_audio"]["duration_seconds"],
        "tempo": tempo,
        "beats": beats,
        "meter": meter,
        "downbeats": downbeats,
        "bars": rest["bars"],
        "sections": sections,
        "accents": accents,
        "energy": energy,
        "lyrics": null,
        "warnings": rest["warnings"]
    });
    let map_id = music_contracts::compute_map_id(&map);
    map["map_id"] = Value::String(map_id);
    Ok(map)
}

pub fn contract_error(error: ContractError) -> ContractError {
    error
}

fn _unused_ref(message: &str) -> ContractError {
    fail(message)
}
