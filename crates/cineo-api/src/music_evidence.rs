#![allow(dead_code)]
//! Immutable Evidence/Waveform storage and the strict `flux3.music/6` importer
//! (`core/dashboard/music_core/evidence_store.py`, `import_v6.py`).

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::music_cache;
use crate::music_contracts::{self, ContractError};

const V6_SCHEMA: &str = "flux3.music/6";
const V6_KEYS: [&str; 24] = [
    "schema",
    "source_path",
    "source_sha256",
    "duration",
    "sample_rate",
    "analyzed_at",
    "tempo_curve",
    "tempo_curve_raw",
    "tempo_curve_status",
    "tempo_global",
    "beats",
    "meter",
    "downbeats",
    "downbeat_confidence",
    "sections",
    "accents",
    "energy",
    "key",
    "mode",
    "key_confidence",
    "brightness",
    "peaks",
    "integer_spans",
    "identified_recording",
];
const CATALOG: &str = include_str!("../../../core/dashboard/known-recordings.v1.json");

#[derive(Debug)]
pub struct EvidenceError(pub &'static str);

impl std::fmt::Display for EvidenceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.0)
    }
}

impl std::error::Error for EvidenceError {}

fn store_error(code: &'static str) -> EvidenceError {
    EvidenceError(code)
}

pub struct EvidenceStore {
    root: PathBuf,
}

impl EvidenceStore {
    pub fn new(home: &Path) -> Option<Self> {
        Some(Self {
            root: music_cache::music_root(home)?,
        })
    }

    fn path(&self, kind: &str, id: &str) -> PathBuf {
        self.root.join(kind).join(format!("{id}.json"))
    }

    fn read(&self, kind: &str, id: &str) -> Result<Value, EvidenceError> {
        if !music_contracts::valid_sha(id) {
            return Err(store_error("invalid_artifact"));
        }
        let path = self.path(kind, id);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(store_error("artifact_not_found"));
            }
            Err(_) => return Err(store_error("private_node_invalid")),
        };
        let text = String::from_utf8(bytes.clone()).map_err(|_| store_error("artifact_corrupt"))?;
        let value: Value =
            serde_json::from_str(&text).map_err(|_| store_error("artifact_corrupt"))?;
        let normalized = match kind {
            "evidence" => music_contracts::validate_evidence(&value),
            "waveform" => music_contracts::validate_waveform(&value),
            _ => return Err(store_error("private_store_unavailable")),
        }
        .map_err(|_| store_error("artifact_corrupt"))?;
        let field = if kind == "evidence" {
            "evidence_id"
        } else {
            "waveform_id"
        };
        if normalized.get(field).and_then(Value::as_str) != Some(id)
            || music_contracts::canonical_json(&normalized).as_bytes() != bytes.as_slice()
        {
            return Err(store_error("artifact_corrupt"));
        }
        Ok(normalized)
    }

    pub fn read_evidence(&self, id: &str) -> Result<Value, EvidenceError> {
        self.read("evidence", id)
    }

    pub fn read_waveform(&self, id: &str) -> Result<Value, EvidenceError> {
        self.read("waveform", id)
    }

    fn write(&self, kind: &str, value: &Value, id: &str) -> Result<(), EvidenceError> {
        let path = self.path(kind, id);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|_| store_error("private_store_unavailable"))?;
        }
        let bytes = music_contracts::canonical_json(value).into_bytes();
        if path.is_file() {
            let existing = std::fs::read(&path).map_err(|_| store_error("private_node_invalid"))?;
            if existing == bytes {
                return Ok(());
            }
            return Err(store_error("artifact_collision"));
        }
        cineo_store::atomic_write(&path, &bytes, 0o600)
            .map_err(|_| store_error("publication_failed"))
    }

    pub fn publish_pair(
        &self,
        evidence: &Value,
        waveform: &Value,
    ) -> Result<(String, String), EvidenceError> {
        let evidence = music_contracts::validate_evidence(evidence)
            .map_err(|_| store_error("invalid_artifact"))?;
        let waveform = music_contracts::validate_waveform(waveform)
            .map_err(|_| store_error("invalid_artifact"))?;
        check_relation(&evidence, &waveform)?;
        let evidence_id = evidence["evidence_id"]
            .as_str()
            .ok_or_else(|| store_error("invalid_artifact"))?
            .to_string();
        let waveform_id = waveform["waveform_id"]
            .as_str()
            .ok_or_else(|| store_error("invalid_artifact"))?
            .to_string();
        self.write("evidence", &evidence, &evidence_id)?;
        self.write("waveform", &waveform, &waveform_id)?;
        Ok((evidence_id, waveform_id))
    }
}

fn check_relation(evidence: &Value, waveform: &Value) -> Result<(), EvidenceError> {
    if evidence.get("track_sha256") != waveform.get("track_sha256")
        || evidence["waveform"]["waveform_id"] != waveform["waveform_id"]
    {
        return Err(store_error("relation_mismatch"));
    }
    Ok(())
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|value| value.is_finite())
}

fn int(value: &Value) -> Option<i64> {
    value.as_i64()
}

fn curve(value: &Value) -> Result<Vec<Value>, EvidenceError> {
    let rows = value
        .as_array()
        .ok_or_else(|| store_error("invalid_artifact"))?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let time = number(row.get("time").unwrap_or(&Value::Null))
            .ok_or_else(|| store_error("invalid_artifact"))?;
        let bpm = number(row.get("bpm").unwrap_or(&Value::Null))
            .ok_or_else(|| store_error("invalid_artifact"))?;
        out.push(json!({"time_seconds": time, "bpm": bpm}));
    }
    Ok(out)
}

fn event_times(value: &Value) -> Result<Vec<f64>, EvidenceError> {
    value
        .as_array()
        .ok_or_else(|| store_error("invalid_artifact"))?
        .iter()
        .map(|item| number(item).ok_or_else(|| store_error("invalid_artifact")))
        .collect()
}

fn candidate(family: &str, body: &Map<String, Value>) -> Value {
    let value = Value::Object(body.clone());
    let mut out = body.clone();
    out.insert(
        "candidate_id".to_string(),
        Value::String(format!(
            "{family}.{}",
            music_contracts::sha256_hex(&music_contracts::canonical_json(&value))
        )),
    );
    Value::Object(out)
}

fn legacy_source(source: &str) -> &'static str {
    if source == "recording_catalog" {
        "legacy_hybrid"
    } else {
        "signal"
    }
}

fn engine_methods(payload: &Value) -> (&'static str, &'static str, &'static str, &'static str) {
    let beat_this = payload
        .get("engine")
        .and_then(Value::as_object)
        .and_then(|engine| engine.get("id"))
        .and_then(Value::as_str)
        == Some("beat_this");
    if beat_this {
        (
            "beat_this_final0_median_ibi",
            "beat_this_final0_minimal",
            "beat_this_final0_minimal",
            "beat_this_downbeat_fold",
        )
    } else {
        (
            "legacy_v6_global_tempo",
            "legacy_v6_beat_track",
            "legacy_v6_downbeat",
            "legacy_v6_meter",
        )
    }
}

fn validate_v6(payload: &Value) -> Result<(), EvidenceError> {
    let object = payload
        .as_object()
        .ok_or_else(|| store_error("invalid_artifact"))?;
    for key in V6_KEYS {
        if !object.contains_key(key) {
            return Err(store_error("invalid_artifact"));
        }
    }
    if let Some(extra) = object
        .keys()
        .find(|key| !V6_KEYS.contains(&key.as_str()) && key.as_str() != "engine")
    {
        let _ = extra;
        return Err(store_error("invalid_artifact"));
    }
    if object.get("schema").and_then(Value::as_str) != Some(V6_SCHEMA) {
        return Err(store_error("invalid_artifact"));
    }
    let track = object
        .get("source_sha256")
        .and_then(Value::as_str)
        .ok_or_else(|| store_error("invalid_artifact"))?;
    if !music_contracts::valid_sha(track) {
        return Err(store_error("invalid_artifact"));
    }
    if number(object.get("duration").unwrap_or(&Value::Null)).is_none_or(|value| value <= 0.0) {
        return Err(store_error("invalid_artifact"));
    }
    if int(object.get("sample_rate").unwrap_or(&Value::Null)).is_none() {
        return Err(store_error("invalid_artifact"));
    }
    if !matches!(
        object.get("tempo_curve_status").and_then(Value::as_str),
        Some("normalized" | "unavailable" | "suppressed_no_stable_pulse")
    ) {
        return Err(store_error("invalid_artifact"));
    }
    let tempo = object
        .get("tempo_global")
        .and_then(Value::as_object)
        .ok_or_else(|| store_error("invalid_artifact"))?;
    if tempo.get("candidates").and_then(Value::as_array).is_none() {
        return Err(store_error("invalid_artifact"));
    }
    let meter = object
        .get("meter")
        .and_then(Value::as_object)
        .ok_or_else(|| store_error("invalid_artifact"))?;
    if meter.get("candidates").and_then(Value::as_array).is_none() {
        return Err(store_error("invalid_artifact"));
    }
    if object.get("beats").and_then(Value::as_array).is_none()
        || object.get("downbeats").and_then(Value::as_array).is_none()
        || object.get("sections").and_then(Value::as_array).is_none()
        || object.get("accents").and_then(Value::as_array).is_none()
        || object.get("energy").and_then(Value::as_array).is_none()
        || object.get("peaks").and_then(Value::as_array).is_none()
        || object
            .get("tempo_curve")
            .and_then(Value::as_array)
            .is_none()
        || object
            .get("tempo_curve_raw")
            .and_then(Value::as_array)
            .is_none()
    {
        return Err(store_error("invalid_artifact"));
    }
    Ok(())
}

fn catalog_row(track: &str) -> Option<Value> {
    let catalog: Value = serde_json::from_str(CATALOG).ok()?;
    catalog
        .get("recordings")
        .and_then(Value::as_object)
        .and_then(|recordings| recordings.get(track))
        .cloned()
}

fn catalog_facts(row: Option<&Value>) -> Value {
    let mut facts = Map::new();
    facts.insert("match".to_string(), Value::Null);
    facts.insert("recording_id".to_string(), Value::Null);
    facts.insert("title".to_string(), Value::Null);
    facts.insert(
        "catalog_snapshot_hash".to_string(),
        Value::String(String::new()),
    );
    facts.insert("tempo".to_string(), Value::Null);
    facts.insert("meter".to_string(), Value::Null);
    facts.insert("structure".to_string(), Value::Null);
    facts.insert("citations".to_string(), Value::Array(Vec::new()));
    if let Some(row) = row {
        let (Some(id), Some(title)) = (
            row.get("id").and_then(Value::as_str),
            row.get("title").and_then(Value::as_str),
        ) else {
            return Value::Object(facts);
        };
        facts.insert("match".to_string(), Value::String("sha256".to_string()));
        facts.insert("recording_id".to_string(), Value::String(id.to_string()));
        facts.insert("title".to_string(), Value::String(title.to_string()));
        facts.insert(
            "tempo".to_string(),
            row.get("tempo").cloned().unwrap_or(Value::Null),
        );
        facts.insert(
            "meter".to_string(),
            row.get("meter").cloned().unwrap_or(Value::Null),
        );
        facts.insert(
            "structure".to_string(),
            row.get("structure").cloned().unwrap_or(Value::Null),
        );
        facts.insert(
            "citations".to_string(),
            row.get("evidence")
                .cloned()
                .unwrap_or_else(|| Value::Array(Vec::new())),
        );
    }
    let mut projection = facts.clone();
    projection.remove("catalog_snapshot_hash");
    let hash =
        music_contracts::sha256_hex(&music_contracts::canonical_json(&Value::Object(projection)));
    facts.insert("catalog_snapshot_hash".to_string(), Value::String(hash));
    Value::Object(facts)
}

fn events(
    times: &[f64],
    kind: &str,
    source: &str,
    method: &str,
    confidence: Option<f64>,
) -> Vec<Value> {
    times
        .iter()
        .enumerate()
        .map(|(index, time)| {
            json!({
                "event_id": format!("{kind}.{:06}", index + 1),
                "time_seconds": time,
                "source": source,
                "method": method,
                "confidence": confidence
            })
        })
        .collect()
}

pub fn import_v6(payload: &Value) -> Result<(Value, Value), EvidenceError> {
    validate_v6(payload)?;
    let item = payload;
    let raw_payload_sha256 = music_contracts::sha256_hex(&music_contracts::canonical_json(item));
    let mut normalized = item.as_object().cloned().unwrap_or_else(Map::new);
    for field in ["source_path", "analyzed_at", "peaks", "integer_spans"] {
        normalized.remove(field);
    }
    let normalized_source_sha256 =
        music_contracts::sha256_hex(&music_contracts::canonical_json(&Value::Object(normalized)));

    let track = item["source_sha256"].as_str().unwrap_or("").to_string();
    let row = catalog_row(&track);
    let catalog_match = row.is_some();

    let sections = item["sections"].as_array().cloned().unwrap_or_default();
    let sections_overridden = sections.iter().any(|row| {
        row.as_object()
            .is_some_and(|row| row.contains_key("source"))
    });
    let mixed = item["tempo_global"]["source"].as_str() == Some("recording_catalog")
        || item["meter"]["source"].as_str() == Some("recording_catalog")
        || sections_overridden;
    let mut loss_flags: Vec<&str> = vec![
        "source_path_removed",
        "analyzed_at_removed",
        "duration_rounded_to_milliseconds",
        "legacy_runtime_unrecorded",
        "legacy_stream_unpinned",
        "application_projection_removed",
    ];
    if sections_overridden {
        loss_flags.push("raw_signal_sections_lost_by_v6_override");
    }
    if item["identified_recording"].is_object() && !catalog_match {
        loss_flags.push("catalog_details_absent_from_v6");
    }
    if catalog_match {
        loss_flags.push("catalog_snapshot_not_bound_to_v6_analysis");
    }
    if mixed {
        loss_flags.push("legacy_selected_claims_mixed");
    }
    loss_flags.sort_unstable();
    let loss_flags: Vec<Value> = loss_flags
        .into_iter()
        .map(|flag| Value::String(flag.to_string()))
        .collect();

    let duration = number(&item["duration"]).unwrap_or(0.0);
    let sample_rate = int(&item["sample_rate"]).unwrap_or(0);
    let peaks = item["peaks"].as_array().cloned().unwrap_or_default();
    let bucket_count = peaks.len();
    let mut waveform = json!({
        "schema": "studio.music-waveform/1",
        "track_sha256": track,
        "waveform_id": "",
        "requested_bucket_rate_hz": 200,
        "estimated_effective_bucket_rate_hz": round6(bucket_count as f64 / duration),
        "estimated_bucket_span_seconds": round6(duration / bucket_count.max(1) as f64),
        "bucket_count": bucket_count,
        "duration_seconds": item["duration"],
        "buckets": peaks
    });
    let waveform_id = music_contracts::compute_waveform_id(&waveform);
    waveform["waveform_id"] = Value::String(waveform_id.clone());
    let waveform = music_contracts::validate_waveform(&waveform)
        .map_err(|_| store_error("invalid_artifact"))?;

    let (tempo_method, beat_method, downbeat_method, meter_method) = engine_methods(item);
    let tempo_global = &item["tempo_global"];
    let tempo_status = match tempo_global["status"].as_str() {
        Some("none") => "unavailable",
        Some("ambiguous" | "variable") => "ambiguous",
        _ => "available",
    };
    let mut tempo_candidates = Vec::new();
    for source_row in tempo_global["candidates"]
        .as_array()
        .cloned()
        .unwrap_or_default()
    {
        let mut body = Map::new();
        body.insert("bpm".to_string(), source_row["bpm"].clone());
        body.insert("relation".to_string(), source_row["relation"].clone());
        body.insert(
            "source".to_string(),
            Value::String(
                legacy_source(source_row["source"].as_str().unwrap_or("signal")).to_string(),
            ),
        );
        body.insert(
            "method".to_string(),
            Value::String(tempo_method.to_string()),
        );
        body.insert("confidence".to_string(), source_row["confidence"].clone());
        body.insert(
            "selected_for_grid".to_string(),
            source_row["selected_for_grid"].clone(),
        );
        tempo_candidates.push(candidate("tempo", &body));
    }
    let tempo = json!({
        "status": tempo_status,
        "raw_curve": curve(&item["tempo_curve_raw"])?,
        "candidates": tempo_candidates,
        "legacy_selected": {
            "bpm": tempo_global["bpm"],
            "status": tempo_global["status"],
            "source": tempo_global["source"],
            "confidence": tempo_global["confidence"]
        },
        "legacy_curve_status": item["tempo_curve_status"],
        "legacy_normalized_curve_source": "legacy_hybrid",
        "legacy_normalized_curve": curve(&item["tempo_curve"])?,
        "legacy_diagnostics": {
            "triplet_bpm": tempo_global.get("triplet_bpm").cloned().unwrap_or(Value::Null),
            "octave_margin": tempo_global.get("octave_margin").cloned().unwrap_or(Value::Null),
            "octave_ambiguous": tempo_global.get("octave_ambiguous").cloned().unwrap_or(Value::Null),
            "alt_bpm": tempo_global.get("alt_bpm").cloned().unwrap_or(Value::Null)
        }
    });

    let meter = &item["meter"];
    let meter_status = match meter["status"].as_str() {
        Some("none") => "unavailable",
        Some("ambiguous" | "mixed") => "ambiguous",
        _ => "available",
    };
    let mut meter_candidates = Vec::new();
    for source_row in meter["candidates"].as_array().cloned().unwrap_or_default() {
        let mut body = Map::new();
        body.insert("beats_per_bar".to_string(), source_row["value"].clone());
        body.insert("label".to_string(), source_row["label"].clone());
        body.insert(
            "source".to_string(),
            Value::String(legacy_source(meter["source"].as_str().unwrap_or("signal")).to_string()),
        );
        body.insert(
            "method".to_string(),
            Value::String(meter_method.to_string()),
        );
        body.insert("confidence".to_string(), meter["confidence"].clone());
        meter_candidates.push(candidate("meter", &body));
    }
    let meter_family = json!({
        "status": meter_status,
        "candidates": meter_candidates,
        "legacy_selected": {
            "beats_per_bar": meter["value"],
            "status": meter["status"],
            "assumed": meter["assumed"],
            "source": meter["source"],
            "confidence": meter["confidence"]
        },
        "regions": []
    });

    let downbeat_source = if meter["source"].as_str() == Some("recording_catalog") {
        "legacy_hybrid"
    } else {
        "signal"
    };
    let mut dependencies = vec!["beats"];
    if downbeat_source == "legacy_hybrid" {
        dependencies.push("catalog_facts:meter");
    }
    dependencies.sort_unstable();
    let downbeats = json!({
        "status": if event_times(&item["downbeats"])?.is_empty() { "unavailable" } else { "available" },
        "events": events(
            &event_times(&item["downbeats"])?,
            "downbeat",
            downbeat_source,
            downbeat_method,
            number(&item["downbeat_confidence"])
        ),
        "family_confidence": item["downbeat_confidence"],
        "dependencies": dependencies
    });
    let beats = json!({
        "status": if event_times(&item["beats"])?.is_empty() { "unavailable" } else { "available" },
        "events": events(&event_times(&item["beats"])?, "beat", "signal", beat_method, None)
    });

    let energy_hop = (sample_rate as f64 / 20.0).round() as i64;
    let mut energy_samples = Vec::new();
    for row in item["energy"].as_array().cloned().unwrap_or_default() {
        energy_samples.push(json!({"time_seconds": row["time"], "value": row["value"]}));
    }
    let energy = json!({
        "status": if energy_samples.is_empty() { "unavailable" } else { "available" },
        "samples": energy_samples,
        "requested_sample_rate_hz": 20,
        "hop_samples": energy_hop,
        "estimated_effective_sample_rate_hz": round6(sample_rate as f64 / energy_hop.max(1) as f64),
        "source": "signal",
        "method": "legacy_v6_energy"
    });

    let tonality_available = !item["key"].is_null() && !item["mode"].is_null();
    let mut tonality = json!({
        "status": if tonality_available { "available" } else { "unavailable" },
        "candidates": []
    });
    if tonality_available {
        let mut body = Map::new();
        body.insert("key".to_string(), item["key"].clone());
        body.insert("mode".to_string(), item["mode"].clone());
        body.insert("confidence".to_string(), item["key_confidence"].clone());
        body.insert("source".to_string(), Value::String("signal".to_string()));
        body.insert(
            "method".to_string(),
            Value::String("legacy_v6_key_mode".to_string()),
        );
        body.insert("planning_constraint".to_string(), Value::Bool(false));
        tonality["candidates"] = Value::Array(vec![candidate("tonality", &body)]);
    }
    let brightness = json!({
        "status": "available",
        "hz": item["brightness"]["hz"],
        "normalized": item["brightness"]["normalized"],
        "source": "signal",
        "method": "legacy_v6_brightness"
    });

    let mut sections_family = json!({"status": "unavailable", "candidates": []});
    if !sections_overridden {
        let mut candidates = Vec::new();
        for row in &sections {
            let mut body = Map::new();
            body.insert("start_seconds".to_string(), row["start"].clone());
            body.insert("end_seconds".to_string(), row["end"].clone());
            body.insert("label".to_string(), row["label"].clone());
            body.insert("source".to_string(), Value::String("signal".to_string()));
            body.insert(
                "method".to_string(),
                Value::String("legacy_v6_sections".to_string()),
            );
            body.insert("confidence".to_string(), row["confidence"].clone());
            candidates.push(candidate("section", &body));
        }
        sections_family = json!({
            "status": if candidates.is_empty() { "unavailable" } else { "available" },
            "candidates": candidates
        });
    }

    let accents = item["accents"].as_array().cloned().unwrap_or_default();
    let scale = accents
        .iter()
        .filter_map(|row| number(&row["salience"]))
        .fold(1.0_f64, f64::max);
    let mut accent_rows = Vec::new();
    for (index, row) in accents.iter().enumerate() {
        let salience = number(&row["salience"]).unwrap_or(0.0);
        accent_rows.push(json!({
            "event_id": format!("accent.{:06}", index + 1),
            "time_seconds": row["time"],
            "strength": row["strength"],
            "salience": if scale > 1.0 { salience / scale } else { row["salience"].clone().as_f64().unwrap_or(salience) },
            "source": "signal",
            "method": "legacy_v6_accents",
            "confidence": null
        }));
    }
    let accents_family = json!({
        "status": if accent_rows.is_empty() { "unavailable" } else { "available" },
        "events": accent_rows
    });

    let mut evidence = json!({
        "schema": "studio.music-evidence/1",
        "track_sha256": track,
        "evidence_id": "",
        "importer": {"id": "studio.music-v6-import", "version": "1"},
        "analyzer": {
            "id": "legacy-music-v6",
            "version": "unrecorded",
            "parameter_hash": parameter_hash(),
            "parameters": parameters(),
            "runtime": {"status": "unrecorded_legacy"},
            "decoded_audio": {
                "duration_seconds": item["duration"],
                "sample_rate_hz": sample_rate,
                "channels": 1,
                "stream_selector": "legacy_default_audio_stream"
            }
        },
        "waveform": {
            "waveform_id": waveform_id,
            "requested_bucket_rate_hz": 200,
            "estimated_effective_bucket_rate_hz": waveform["estimated_effective_bucket_rate_hz"],
            "estimated_bucket_span_seconds": waveform["estimated_bucket_span_seconds"],
            "bucket_count": bucket_count,
            "encoding": "minmax-f32-json/1"
        },
        "families": {
            "tempo": tempo,
            "beats": beats,
            "meter": meter_family,
            "downbeats": downbeats,
            "sections": sections_family,
            "accents": accents_family,
            "energy": energy,
            "tonality": tonality,
            "brightness": brightness,
            "catalog_facts": catalog_facts(row.as_ref()),
            "lyrics_alignment_candidates": []
        },
        "migration": {
            "source_schema": V6_SCHEMA,
            "normalized_source_sha256": normalized_source_sha256,
            "legacy_identified_recording": item["identified_recording"],
            "loss_flags": loss_flags
        }
    });
    let _ = raw_payload_sha256;
    let evidence_id = music_contracts::compute_evidence_id(&evidence);
    evidence["evidence_id"] = Value::String(evidence_id);
    let evidence = music_contracts::validate_evidence(&evidence)
        .map_err(|_| store_error("invalid_artifact"))?;
    Ok((evidence, waveform))
}

fn parameters() -> Value {
    json!({
        "target_sample_rate_hz": 22050,
        "main_hop_samples": 512,
        "tempo_refinement_hop_samples": 128,
        "waveform_requested_bucket_rate_hz": 200,
        "minimum_probe_seconds": 3.0
    })
}

fn parameter_hash() -> String {
    music_contracts::sha256_hex(&music_contracts::canonical_json(&parameters()))
}

fn round6(value: f64) -> f64 {
    (value * 1_000_000.0).round() / 1_000_000.0
}

/// `_music_legacy_cache_file` + import: the stored v6 analysis of this content.
pub fn import_from_cache(
    home: &Path,
    track_sha256: &str,
    engine: Option<&str>,
) -> Result<(Value, Value), EvidenceError> {
    if !music_contracts::valid_sha(track_sha256) {
        return Err(store_error("invalid_artifact"));
    }
    let Some(directory) = music_cache::analysis_dir(home) else {
        return Err(store_error("artifact_not_found"));
    };
    let named = engine
        .filter(|engine| music_cache::ENGINE_CHOICES.contains(engine))
        .map(|engine| directory.join(format!("{track_sha256}.{engine}.json")));
    let target = match named {
        Some(path) if path.is_file() => path,
        _ => directory.join(format!("{track_sha256}.json")),
    };
    let text = std::fs::read_to_string(&target).map_err(|_| store_error("artifact_not_found"))?;
    let payload: Value =
        serde_json::from_str(&text).map_err(|_| store_error("invalid_artifact"))?;
    if payload.get("source_sha256").and_then(Value::as_str) != Some(track_sha256) {
        return Err(store_error("invalid_artifact"));
    }
    import_v6(&payload)
}

pub fn contract_code(error: &ContractError) -> &'static str {
    let _ = error;
    "invalid_artifact"
}
