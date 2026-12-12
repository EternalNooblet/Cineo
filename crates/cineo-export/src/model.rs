//! Validate a `studio.timeline/1` document and resolve it into an export plan.
//!
//! Ported from `core/dashboard/timeline_export/model.py` and `export_range.py`.
//! Fails closed: an offline source stops the export, it is never silently
//! dropped.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Map, Value};

use crate::resolver::{MusicInfo, Resolver, SoundInfo, SourceInfo};
use crate::timebase::{seconds, Rational};
use crate::ExportError;

pub const SCHEMA: &str = "studio.timeline/1";
pub const SCHEMA_11: &str = "studio.timeline/1.1";
pub const MAX_ITEMS: usize = 2000;
pub const FITS: [&str; 3] = ["fit", "fill", "stretch"];
pub const TRANSITION_KINDS: [&str; 3] = ["dissolve", "dip_black", "dip_white"];
pub const AUDIO_ROLES: [&str; 3] = ["dialogue", "music", "effects"];

#[derive(Clone, Debug)]
pub struct Retime {
    pub speed: Rational,
    pub reverse: bool,
    pub sampling: String,
}

impl Retime {
    pub fn freeze(&self) -> bool {
        self.speed.num == 0
    }

    pub fn tempo(&self) -> Rational {
        self.speed
    }

    pub fn sound_follows(&self) -> bool {
        !self.reverse
            && !self.freeze()
            && self.speed >= Rational::new(1, 2)
            && self.speed <= Rational::whole(2)
    }
}

#[derive(Clone, Debug)]
pub struct PlanClip {
    pub id: String,
    pub kind: String,
    pub track: String,
    pub record_start: i64,
    pub duration: i64,
    pub source: Option<Value>,
    pub info: Option<SourceInfo>,
    pub source_in: i64,
    pub source_rate: Option<Rational>,
    pub audio: bool,
    pub enabled: bool,
    pub label: String,
    pub retime: Option<Retime>,
    /// The clip's `frame` (lane w46-d); None when it carries no framing.
    pub frame: Option<Value>,
    /// The piece's first record frame's index in the whole move (a cut, transition
    /// handle or split part keeps the whole clip's move: lane w47-p3).
    pub frame_offset: i64,
    /// The whole clip's length in frames of the move; None = this clip's duration.
    pub frame_whole: Option<i64>,
}

impl PlanClip {
    pub fn record_end(&self) -> i64 {
        self.record_start + self.duration
    }

    pub fn is_still(&self) -> bool {
        self.info.as_ref().is_some_and(SourceInfo::is_still)
    }

    pub fn step(&self, rate: Rational) -> Rational {
        let speed = self
            .retime
            .as_ref()
            .map(|retime| retime.speed)
            .unwrap_or(Rational::whole(1));
        self.source_rate.unwrap_or(rate).times(speed).over(rate)
    }

    pub fn source_frames_used(&self, rate: Rational, duration: Option<i64>) -> i64 {
        let Some(source_rate) = self.source_rate else {
            return 0;
        };
        if self.retime.as_ref().is_some_and(Retime::freeze) {
            return 1;
        }
        let speed = self
            .retime
            .as_ref()
            .map(|retime| retime.speed)
            .unwrap_or(Rational::whole(1));
        Rational::whole(duration.unwrap_or(self.duration))
            .times(source_rate)
            .times(speed)
            .over(rate)
            .ceil()
            .max(0)
    }

    /// The source frame shown `offset` record frames into the clip.
    pub fn source_frame_at(&self, offset: i64, rate: Rational) -> i64 {
        if self.retime.as_ref().is_some_and(Retime::freeze) {
            return self.source_in;
        }
        let moved = Rational::whole(offset).times(self.step(rate));
        let index = moved.floor();
        if self.retime.as_ref().is_some_and(|retime| retime.reverse) {
            return self.source_in + self.source_frames_used(rate, None) - 1 - index;
        }
        self.source_in + index
    }
}

#[derive(Clone, Debug)]
pub struct PlanTransition {
    pub id: String,
    pub kind: String,
    pub left: String,
    pub right: String,
    pub cut: i64,
    pub before: i64,
    pub after: i64,
}

impl PlanTransition {
    pub fn duration(&self) -> i64 {
        self.before + self.after
    }
}

#[derive(Clone, Debug)]
pub struct PlanMusic {
    pub record_start: i64,
    pub source_in: i64,
    pub duration: i64,
    pub gain_db: f64,
    pub track_sha256: String,
    pub map_id: String,
    pub info: MusicInfo,
}

#[derive(Clone, Debug)]
pub struct PlanSound {
    pub id: String,
    pub track: String,
    pub role: String,
    pub record_start: i64,
    pub duration: i64,
    pub source: Value,
    pub info: SoundInfo,
    pub source_in: i64,
    pub source_rate: Rational,
    pub gain_db: f64,
    pub clip_gain_db: f64,
    pub fade_in: i64,
    pub fade_out: i64,
    pub label: String,
    pub volume_keys: Vec<(i64, f64)>,
}

impl PlanSound {
    pub fn record_end(&self) -> i64 {
        self.record_start + self.duration
    }
}

#[derive(Clone, Debug)]
pub struct PlanSoundTrack {
    pub id: String,
    pub role: String,
    pub gain_db: f64,
    pub audible: bool,
    pub clips: Vec<PlanSound>,
}

#[derive(Clone, Debug)]
pub struct PlanMarker {
    pub id: String,
    pub frame: i64,
    pub duration: i64,
    pub name: String,
    pub note: String,
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub timeline_id: String,
    pub name: String,
    pub rate: Rational,
    pub width: i64,
    pub height: i64,
    pub fit: String,
    pub start_tc_frame: i64,
    pub storyline: Vec<PlanClip>,
    pub overlays: Vec<PlanClip>,
    pub overlay_enabled: bool,
    pub music: Option<PlanMusic>,
    pub markers: Vec<PlanMarker>,
    pub sound_tracks: Vec<PlanSoundTrack>,
    pub transitions: Vec<PlanTransition>,
    pub sound_solo: bool,
    pub drop_frame: bool,
    pub project_id: String,
    pub revision: Option<i64>,
    pub warnings: Vec<String>,
    /// The names of the nested cuts the exported timeline places (first-seen
    /// order); `nest_ids` maps each nested clip's id to the cut's name so the
    /// interchange writers can group a nest's pieces into one compound clip.
    pub nests: Vec<String>,
    pub nest_ids: std::collections::BTreeMap<String, String>,
}

impl Plan {
    pub fn total_frames(&self) -> i64 {
        self.storyline.iter().map(|item| item.duration).sum()
    }

    pub fn storyline_clips(&self) -> Vec<&PlanClip> {
        self.storyline
            .iter()
            .filter(|item| item.kind == "clip")
            .collect()
    }

    pub fn sounds(&self) -> Vec<&PlanSound> {
        self.sound_tracks
            .iter()
            .filter(|track| track.audible)
            .flat_map(|track| track.clips.iter())
            .collect()
    }
}

fn invalid(message: &str) -> ExportError {
    ExportError::new("invalid_timeline", message)
}

fn frame(value: Option<&Value>, where_: &str, minimum: i64) -> Result<i64, ExportError> {
    match value.and_then(Value::as_i64) {
        Some(value) if value >= minimum => Ok(value),
        _ => Err(invalid(&format!(
            "{where_} must be a whole number >= {minimum}."
        ))),
    }
}

fn text(value: Option<&Value>, limit: usize) -> String {
    value
        .and_then(Value::as_str)
        .map(|value| value.chars().take(limit).collect())
        .unwrap_or_default()
}

const BLACK_TAIL: &str = "black-tail";

/// Return `(envelope, timeline)`; accepts the envelope or its `state`.
pub fn load_timeline(
    document: &Value,
    timeline_id: Option<&str>,
) -> Result<(Value, Value), ExportError> {
    let Some(envelope) = document.as_object() else {
        return Err(invalid("The timeline document must be an object."));
    };
    if let Some(schema) = envelope.get("schema").and_then(Value::as_str) {
        if schema != SCHEMA && schema != SCHEMA_11 {
            return Err(invalid(
                "The timeline document schema must be studio.timeline/1 or studio.timeline/1.1.",
            ));
        }
    }
    let state = envelope.get("state").unwrap_or(document);
    let timelines = state
        .get("timelines")
        .and_then(Value::as_array)
        .filter(|timelines| !timelines.is_empty())
        .ok_or_else(|| invalid("The timeline document has no timelines."))?;
    let wanted = timeline_id.map(ToString::to_string).or_else(|| {
        state
            .get("active")
            .and_then(Value::as_str)
            .map(ToString::to_string)
    });
    for timeline in timelines {
        if timeline.get("id").and_then(Value::as_str) == wanted.as_deref() {
            return Ok((Value::Object(envelope.clone()), timeline.clone()));
        }
    }
    Err(ExportError::new(
        "timeline_not_found",
        "The requested timeline is not in the document.",
    ))
}

/// The one render extent: the end of the last item on any track.
pub fn timeline_end(timeline: &Value) -> i64 {
    let mut end = 0_i64;
    for track in timeline
        .get("tracks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let kind = track.get("kind").and_then(Value::as_str);
        if kind == Some("music") {
            if let Some(music) = track.get("music") {
                if let Some(duration) = music.get("duration_frames").and_then(Value::as_i64) {
                    end = end.max(
                        music
                            .get("record_start_frame")
                            .and_then(Value::as_i64)
                            .unwrap_or(0)
                            + duration,
                    );
                }
            }
            continue;
        }
        if kind == Some("video") && track.get("role").and_then(Value::as_str) == Some("storyline") {
            let length: i64 = track
                .get("items")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|item| {
                    item.get("duration_frames")
                        .and_then(Value::as_i64)
                        .unwrap_or(0)
                })
                .sum();
            end = end.max(length);
            continue;
        }
        for item in track
            .get("items")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if item.get("type").and_then(Value::as_str) == Some("clip") {
                if let (Some(start), Some(length)) = (
                    item.get("record_start_frame").and_then(Value::as_i64),
                    item.get("duration_frames").and_then(Value::as_i64),
                ) {
                    end = end.max(start + length);
                }
            }
        }
    }
    end
}

fn parse_retime(raw: Option<&Value>, item_id: &str) -> Result<Option<Retime>, ExportError> {
    let Some(raw) = raw.filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let speed = raw
        .get("speed")
        .and_then(|speed| {
            let num = speed.get("num").and_then(Value::as_i64)?;
            let den = speed.get("den").and_then(Value::as_i64).unwrap_or(1);
            Some((num, den))
        })
        .ok_or_else(|| {
            invalid(&format!(
                "{item_id}.retime must be {{speed, reverse, sampling}}."
            ))
        })?;
    let (num, den) = speed;
    if num < 0 || den < 1 || num > 100 * den {
        return Err(invalid(&format!(
            "{item_id}.retime.speed must be a ratio of 0 .. 100."
        )));
    }
    let sampling = raw.get("sampling").and_then(Value::as_str).unwrap_or("");
    if !matches!(sampling, "nearest" | "blend" | "flow" | "ai")
        || raw.get("reverse").and_then(Value::as_bool).is_none()
    {
        return Err(invalid(&format!(
            "{item_id}.retime needs reverse true|false and sampling nearest|blend|flow|ai."
        )));
    }
    if raw.get("curve").is_some_and(|curve| !curve.is_null()) {
        return Err(ExportError::new(
            "invalid_timeline",
            &format!("{item_id}.retime.curve: speed ramps are not ported to the Rust export yet."),
        ));
    }
    Ok(Some(Retime {
        speed: Rational::new(num, den),
        reverse: raw.get("reverse").and_then(Value::as_bool).unwrap_or(false) && num > 0,
        sampling: sampling.to_string(),
    }))
}

fn clip(
    raw: &Value,
    track: &str,
    record_start: i64,
    rate: Rational,
    resolver: &dyn Resolver,
    offline: &mut Vec<String>,
    storyline: bool,
) -> Result<PlanClip, ExportError> {
    let item_id = raw
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| invalid(&format!("Track {track} has an item without an id.")))?;
    let duration = frame(
        raw.get("duration_frames"),
        &format!("{item_id}.duration_frames"),
        1,
    )?;
    if raw.get("type").and_then(Value::as_str) == Some("gap") {
        return Ok(PlanClip {
            id: item_id.to_string(),
            kind: "gap".to_string(),
            track: track.to_string(),
            record_start,
            duration,
            source: None,
            info: None,
            source_in: 0,
            source_rate: None,
            audio: false,
            enabled: true,
            label: text(raw.get("label"), 400),
            retime: None,
            frame: None,
            frame_offset: 0,
            frame_whole: None,
        });
    }
    if raw.get("type").and_then(Value::as_str) != Some("clip") {
        return Err(invalid(&format!("{item_id} must be a clip or a gap.")));
    }
    let source = raw
        .get("source")
        .filter(|source| {
            source
                .get("ref")
                .and_then(Value::as_str)
                .is_some_and(|ref_| !ref_.is_empty())
        })
        .cloned()
        .ok_or_else(|| invalid(&format!("{item_id} has no source reference.")))?;
    if !matches!(
        source.get("kind").and_then(Value::as_str),
        Some("take" | "picture" | "media")
    ) {
        return Err(ExportError::new(
            "invalid_timeline",
            &format!("{item_id}.source.kind must be take, picture or media."),
        ));
    }
    let audio = raw.get("audio").and_then(Value::as_str).unwrap_or("off");
    if audio != "on" && audio != "off" {
        return Err(invalid(&format!("{item_id}.audio must be on or off.")));
    }
    let enabled = raw.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    let Some(info) = resolver.resolve(&source) else {
        offline.push(item_id.to_string());
        return Ok(PlanClip {
            id: item_id.to_string(),
            kind: "clip".to_string(),
            track: track.to_string(),
            record_start,
            duration,
            source: Some(source),
            info: None,
            source_in: 0,
            source_rate: None,
            audio: false,
            enabled,
            label: text(raw.get("label"), 400),
            retime: None,
            frame: None,
            frame_offset: 0,
            frame_whole: None,
        });
    };
    let source_in = frame(
        raw.get("source_in_frame"),
        &format!("{item_id}.source_in_frame"),
        0,
    )?;
    let source_rate = if info.is_still() {
        None
    } else {
        let wanted = raw
            .get("source_rate")
            .filter(|value| !value.is_null())
            .cloned()
            .or_else(|| info.rate.map(Rational::to_value))
            .ok_or_else(|| invalid(&format!("{item_id}.source_rate is invalid.")))?;
        let parsed = Rational::rate(&wanted, &format!("{item_id}.source_rate"))?;
        if info.rate.is_some_and(|rate| rate != parsed) {
            return Err(invalid(&format!(
                "{item_id}.source_rate does not match the source file's measured rate."
            )));
        }
        Some(parsed)
    };
    let retime = if source_rate.is_some() {
        parse_retime(raw.get("retime"), item_id)?
    } else {
        None
    };
    let frame = crate::frame_chain::read_frame(raw.get("frame"), &item_id)
        .map_err(|why| invalid(&why))?;
    if frame.is_some() && !storyline {
        return Err(invalid(&format!(
            "{item_id}.frame: framing is for clips on the storyline (V1)."
        )));
    }
    // Lane w47-p3: a split clip shows frames at.. of the original move.
    let part = frame
        .as_ref()
        .and_then(|frame| frame.get("move"))
        .and_then(|move_| move_.get("part"));
    let span = raw
        .get("__frame_span")
        .and_then(Value::as_array)
        .filter(|span| span.len() == 2);
    let (offset, whole) = if let Some(span) = span {
        (
            span[0].as_i64().unwrap_or(0),
            Some(span[1].as_i64().unwrap_or(0)),
        )
    } else if let Some(part) = part {
        (part.get("at").and_then(Value::as_i64).unwrap_or(0), Some(part.get("of").and_then(Value::as_i64).unwrap_or(0)))
    } else {
        (0, None)
    };
    let clip = PlanClip {
        id: item_id.to_string(),
        kind: "clip".to_string(),
        track: track.to_string(),
        record_start,
        duration,
        source: Some(source),
        info: Some(info.clone()),
        source_in: if source_rate.is_some() { source_in } else { 0 },
        source_rate,
        audio: audio == "on" && info.has_audio && retime.as_ref().is_none_or(Retime::sound_follows),
        enabled,
        label: text(raw.get("label"), 400),
        retime,
        frame,
        frame_offset: offset,
        frame_whole: whole,
    };
    if let Some(frames) = info.frames {
        if clip.source_in + clip.source_frames_used(rate, None) > frames {
            return Err(invalid(&format!(
                "{item_id} reads past the end of its source (in {} + {} frames > {frames}).",
                clip.source_in,
                clip.source_frames_used(rate, None)
            )));
        }
    }
    Ok(clip)
}

fn plan_transitions(
    timeline: &Value,
    storyline: &[PlanClip],
    rate: Rational,
) -> Result<Vec<PlanTransition>, ExportError> {
    let raw = timeline
        .get("transitions")
        .cloned()
        .unwrap_or_else(|| json!([]));
    let items = raw
        .as_array()
        .ok_or_else(|| invalid("transitions must be a list."))?;
    let index: BTreeMap<&str, usize> = storyline
        .iter()
        .enumerate()
        .map(|(position, clip)| (clip.id.as_str(), position))
        .collect();
    let mut out = Vec::new();
    for item in items {
        let kind = item.get("kind").and_then(Value::as_str).unwrap_or("");
        if !TRANSITION_KINDS.contains(&kind) {
            return Err(invalid(
                "Every transition needs a kind dissolve | dip_black | dip_white.",
            ));
        }
        let left = item.get("left").and_then(Value::as_str).unwrap_or("");
        let right = item.get("right").and_then(Value::as_str).unwrap_or("");
        let (Some(&left_index), Some(&right_index)) = (index.get(left), index.get(right)) else {
            return Err(invalid(&format!(
                "Transition {} must join two adjacent storyline clips.",
                item.get("id").and_then(Value::as_str).unwrap_or("")
            )));
        };
        if right_index != left_index + 1 {
            return Err(invalid(&format!(
                "Transition {} must join two adjacent storyline clips.",
                item.get("id").and_then(Value::as_str).unwrap_or("")
            )));
        }
        let (a, b) = (&storyline[left_index], &storyline[right_index]);
        if a.kind != "clip" || b.kind != "clip" {
            return Err(invalid(&format!(
                "Transition {} must join two clips.",
                item.get("id").and_then(Value::as_str).unwrap_or("")
            )));
        }
        let duration = frame(
            item.get("duration_frames"),
            &format!(
                "transition {}.duration_frames",
                item.get("id").and_then(Value::as_str).unwrap_or("")
            ),
            1,
        )?;
        let alignment = item
            .get("alignment")
            .and_then(Value::as_str)
            .unwrap_or("center");
        let (before, after) = match alignment {
            "start" => (0, duration),
            "end" => (duration, 0),
            _ => (duration / 2, duration - duration / 2),
        };
        for (clip, frames, side) in [
            (a, after, "after its out point"),
            (b, before, "before its in point"),
        ] {
            if frames == 0
                || clip.is_still()
                || clip.info.as_ref().and_then(|info| info.frames).is_none()
            {
                continue;
            }
            if clip.retime.as_ref().is_some_and(Retime::freeze) {
                continue;
            }
            let first = clip.source_frame_at(
                if std::ptr::eq(clip, b) {
                    -frames
                } else {
                    clip.duration + frames - 1
                },
                rate,
            );
            let frames_in_source = clip.info.as_ref().and_then(|info| info.frames).unwrap_or(0);
            if !(0..frames_in_source).contains(&first) {
                return Err(ExportError::new(
                    "no_handles",
                    &format!(
                        "{} has no media {frames} frames {side}; the transition {} needs it.",
                        if clip.label.is_empty() {
                            &clip.id
                        } else {
                            &clip.label
                        },
                        item.get("id").and_then(Value::as_str).unwrap_or("")
                    ),
                ));
            }
        }
        out.push(PlanTransition {
            id: item
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            kind: kind.to_string(),
            left: left.to_string(),
            right: right.to_string(),
            cut: b.record_start,
            before,
            after,
        });
    }
    Ok(out)
}

pub fn offline_message(picture: &[String], sound: &[String], music: &[String]) -> String {
    let counts = [
        ("picture", picture.len()),
        ("sound", sound.len()),
        ("music", music.len()),
    ];
    let parts: Vec<String> = counts
        .iter()
        .filter(|(_, count)| *count > 0)
        .map(|(kind, count)| {
            if *kind == "music" {
                format!("{count} music")
            } else {
                format!("{count} {kind} clip{}", if *count > 1 { "s" } else { "" })
            }
        })
        .collect();
    format!("Offline: {}.", parts.join(", "))
}

pub fn build_plan(
    document: &Value,
    resolver: &dyn Resolver,
    timeline_id: Option<&str>,
) -> Result<Plan, ExportError> {
    // Lane w23-bins (CUT-180): a nested cut is exported as what it shows
    // (export_nest.py), like Resolve renders it.
    let (mut flattened, nest_warnings) = crate::nest::flatten_document(document, timeline_id)?;
    let (nests, nest_ids) = {
        let mut nests: Vec<String> = Vec::new();
        let mut nest_ids: BTreeMap<String, String> = BTreeMap::new();
        if let Some(map) = flattened.as_object_mut() {
            if let Some(value) = map.remove("__nests").and_then(|value| value.as_array().cloned()) {
                nests = value
                    .into_iter()
                    .filter_map(|value| value.as_str().map(ToString::to_string))
                    .collect();
            }
            if let Some(value) = map.remove("__nest_ids").and_then(|value| value.as_object().cloned()) {
                for (key, value) in value {
                    if let Some(value) = value.as_str() {
                        nest_ids.insert(key.clone(), value.to_string());
                    }
                }
            }
        }
        (nests, nest_ids)
    };
    let (envelope, timeline) = load_timeline(&flattened, timeline_id)?;
    let rate = Rational::rate(timeline.get("rate").unwrap_or(&Value::Null), "rate")?;
    let format = timeline
        .get("format")
        .and_then(Value::as_object)
        .ok_or_else(|| invalid("The timeline has no format."))?;
    let width = frame(format.get("width"), "format.width", 16)?;
    let height = frame(format.get("height"), "format.height", 16)?;
    if width % 2 != 0 || height % 2 != 0 || width > 8192 || height > 8192 {
        return Err(invalid(
            "The timeline format must be even and at most 8192 pixels.",
        ));
    }
    let fit = format.get("fit").and_then(Value::as_str).unwrap_or("fit");
    if !FITS.contains(&fit) {
        return Err(invalid(
            "The timeline format fit must be fit, fill or stretch.",
        ));
    }
    let start_tc = frame(timeline.get("start_tc_frame"), "start_tc_frame", 0)?;
    let tc_format = timeline
        .get("tc_format")
        .and_then(Value::as_str)
        .unwrap_or("DF");
    if tc_format != "DF" && tc_format != "NDF" {
        return Err(invalid("The timeline tc_format must be DF or NDF."));
    }
    let drop_frame = tc_format == "DF" && rate.is_drop_rate();
    let tracks = timeline
        .get("tracks")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("The timeline has no tracks."))?;
    let mut seen_ids: BTreeSet<String> = BTreeSet::new();
    let mut offline: Vec<String> = Vec::new();
    let mut music_offline: Vec<String> = Vec::new();
    let mut storyline: Vec<PlanClip> = Vec::new();
    let mut overlays: Vec<PlanClip> = Vec::new();
    let mut overlay_enabled = true;
    let mut music: Option<PlanMusic> = None;
    let mut storyline_found = false;
    let mut raw_sound_tracks: Vec<&Value> = Vec::new();
    let mut warnings: Vec<String> = nest_warnings;
    for track in tracks {
        let track_id = track
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("Every track needs an id."))?;
        match track.get("kind").and_then(Value::as_str) {
            Some("video") => {
                let items = track
                    .get("items")
                    .and_then(Value::as_array)
                    .filter(|items| items.len() <= MAX_ITEMS)
                    .ok_or_else(|| {
                        invalid(&format!(
                            "Track {track_id} items must be a list of at most {MAX_ITEMS}."
                        ))
                    })?;
                match track.get("role").and_then(Value::as_str) {
                    Some("storyline") => {
                        if storyline_found {
                            return Err(invalid("The timeline has more than one storyline."));
                        }
                        storyline_found = true;
                        if !track
                            .get("enabled")
                            .and_then(Value::as_bool)
                            .unwrap_or(true)
                        {
                            return Err(invalid(
                                "The storyline track cannot be disabled for export.",
                            ));
                        }
                        let mut cursor = 0_i64;
                        for raw in items {
                            let clip =
                                clip(raw, track_id, cursor, rate, resolver, &mut offline, true)?;
                            cursor = clip.record_end();
                            storyline.push(clip);
                        }
                    }
                    Some("overlay") => {
                        if !overlays.is_empty() {
                            return Err(invalid("v1 exports one overlay track."));
                        }
                        overlay_enabled = track
                            .get("enabled")
                            .and_then(Value::as_bool)
                            .unwrap_or(true);
                        for raw in items {
                            if raw.get("type").and_then(Value::as_str) == Some("gap") {
                                return Err(invalid("Gaps on the overlay track stay implicit."));
                            }
                            let start = frame(
                                raw.get("record_start_frame"),
                                "overlay record_start_frame",
                                0,
                            )?;
                            overlays.push(clip(
                                raw,
                                track_id,
                                start,
                                rate,
                                resolver,
                                &mut offline,
                                false,
                            )?);
                        }
                    }
                    _ => {
                        return Err(invalid(&format!(
                            "Track {track_id} role must be storyline or overlay."
                        )))
                    }
                }
            }
            Some("music") => {
                if music.is_some() {
                    return Err(invalid("v1 exports one music lane."));
                }
                let Some(raw) = track.get("music").filter(|value| !value.is_null()) else {
                    continue;
                };
                if !track
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(true)
                {
                    continue;
                }
                let Some(info) = resolver.resolve_music(raw) else {
                    offline.push(track_id.to_string());
                    music_offline.push(track_id.to_string());
                    continue;
                };
                let gain = raw.get("gain_db").and_then(Value::as_f64).unwrap_or(0.0);
                if !(-60.0..=24.0).contains(&gain) {
                    return Err(invalid("Music gain_db must be between -60 and 24."));
                }
                let source_in = frame(raw.get("source_in_frame"), "music.source_in_frame", 0)?;
                let duration = frame(raw.get("duration_frames"), "music.duration_frames", 1)?;
                if seconds(source_in + duration, rate) > info.duration {
                    return Err(invalid(
                        "The music lane reads past the end of the recording.",
                    ));
                }
                music = Some(PlanMusic {
                    record_start: frame(
                        raw.get("record_start_frame"),
                        "music.record_start_frame",
                        0,
                    )?,
                    source_in,
                    duration,
                    gain_db: gain,
                    track_sha256: raw
                        .get("track_sha256")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    map_id: raw
                        .get("map_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    info,
                });
            }
            Some("audio") => raw_sound_tracks.push(track),
            _ => {
                return Err(invalid(&format!(
                    "Track {track_id} kind must be video, music or audio."
                )))
            }
        }
    }
    let offline_before_sound = offline.len();
    let sound_tracks = sound_tracks(&raw_sound_tracks, rate, resolver, &mut offline)?;
    for id in storyline
        .iter()
        .map(|clip| clip.id.clone())
        .chain(overlays.iter().map(|clip| clip.id.clone()))
        .chain(
            sound_tracks
                .iter()
                .flat_map(|track| track.clips.iter().map(|clip| clip.id.clone())),
        )
    {
        if !seen_ids.insert(id.clone()) {
            return Err(invalid(&format!("Item id {id} is not unique.")));
        }
    }
    if !storyline_found || storyline.is_empty() {
        return Err(invalid("The storyline is empty."));
    }
    let transitions = if offline.is_empty() {
        plan_transitions(&timeline, &storyline, rate)?
    } else {
        Vec::new()
    };
    if !offline.is_empty() {
        return Err(ExportError::with_details(
            "source_offline",
            &offline_message(
                &offline[..offline_before_sound],
                &offline[offline_before_sound..],
                &music_offline,
            ),
            json!({"items": offline}),
        ));
    }
    let picture_end: i64 = storyline.iter().map(|clip| clip.duration).sum();
    let end = timeline_end(&timeline);
    if end > picture_end {
        if seen_ids.contains(BLACK_TAIL) {
            return Err(invalid(&format!(
                "Item id {BLACK_TAIL} is reserved for the black tail."
            )));
        }
        storyline.push(PlanClip {
            id: BLACK_TAIL.to_string(),
            kind: "gap".to_string(),
            track: storyline[0].track.clone(),
            record_start: picture_end,
            duration: end - picture_end,
            source: None,
            info: None,
            source_in: 0,
            source_rate: None,
            audio: false,
            enabled: true,
            label: "Black".to_string(),
            retime: None,
            frame: None,
            frame_offset: 0,
            frame_whole: None,
        });
    }
    let total: i64 = storyline.iter().map(|clip| clip.duration).sum();
    let mut ordered_overlays = overlays;
    ordered_overlays.sort_by_key(|clip| clip.record_start);
    for pair in ordered_overlays.windows(2) {
        if pair[1].record_start < pair[0].record_end() {
            return Err(invalid(&format!(
                "Overlay clips {} and {} overlap.",
                pair[0].id, pair[1].id
            )));
        }
    }
    for clip in &ordered_overlays {
        if clip.record_start >= total {
            return Err(invalid(&format!(
                "Overlay clip {} starts after the storyline ends.",
                clip.id
            )));
        }
        if clip.record_end() > total {
            warnings.push(format!(
                "Overlay clip {} runs past the storyline end; the film cuts it at the end.",
                clip.id
            ));
        }
    }
    for track in &sound_tracks {
        for sound in &track.clips {
            if sound.record_start >= total {
                warnings.push(format!(
                    "Sound clip {} on {} starts after the storyline ends and is not in the film.",
                    sound.id, track.id
                ));
            } else if sound.record_end() > total {
                warnings.push(format!(
                    "Sound clip {} on {} runs past the storyline end; the film cuts it at the end.",
                    sound.id, track.id
                ));
            }
        }
    }
    if sound_tracks.iter().any(|track| track.audible)
        && sound_tracks.iter().any(|track| !track.audible)
    {
        let silent = sound_tracks
            .iter()
            .filter(|track| !track.audible)
            .map(|track| track.id.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        warnings.push(format!(
            "Sound tracks {silent} are not in the mix (muted, or another track is solo)."
        ));
    }
    if let Some(music) = &music {
        if music.record_start >= total {
            return Err(invalid("The music lane starts after the storyline ends."));
        }
        if music.record_start + music.duration > total {
            warnings.push(
                "The music lane runs past the storyline end; the film cuts it at the end."
                    .to_string(),
            );
        }
    }
    let mut markers = Vec::new();
    for raw in timeline
        .get("markers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let id = raw
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("Every marker needs an id."))?;
        let marker_frame = frame(raw.get("frame"), &format!("marker {id}.frame"), 0)?;
        if marker_frame >= total {
            warnings.push(format!(
                "Marker {id} lies after the storyline end and is listed only in markers.csv."
            ));
        }
        markers.push(PlanMarker {
            id: id.to_string(),
            frame: marker_frame,
            duration: frame(raw.get("duration_frames"), "marker duration", 0)?,
            name: text(raw.get("name"), 200),
            note: text(raw.get("note"), 2000),
        });
    }
    markers.sort_by_key(|marker| (marker.frame, marker.id.clone()));
    let state = envelope.get("state").unwrap_or(&envelope);
    Ok(Plan {
        timeline_id: timeline
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        name: {
            let name = text(timeline.get("name"), 200);
            if name.is_empty() {
                "Timeline".to_string()
            } else {
                name
            }
        },
        rate,
        width,
        height,
        fit: fit.to_string(),
        start_tc_frame: start_tc,
        storyline,
        overlays: ordered_overlays,
        overlay_enabled,
        music,
        markers,
        sound_tracks,
        transitions,
        sound_solo: raw_sound_tracks
            .iter()
            .any(|track| track.get("solo").and_then(Value::as_bool) == Some(true)),
        drop_frame,
        project_id: {
            let value = envelope
                .get("project_id")
                .and_then(Value::as_str)
                .or_else(|| state.get("project_id").and_then(Value::as_str))
                .unwrap_or("");
            value.to_string()
        },
        revision: envelope.get("revision").and_then(Value::as_i64),
        warnings,
        nests,
        nest_ids,
    })
}

fn gain(value: Option<&Value>, where_: &str) -> Result<f64, ExportError> {
    let Some(value) = value.and_then(Value::as_f64) else {
        return Err(invalid(&format!(
            "{where_} must be a gain between -60 and 24 dB."
        )));
    };
    if !(-60.0..=24.0).contains(&value) {
        return Err(invalid(&format!(
            "{where_} must be a gain between -60 and 24 dB."
        )));
    }
    Ok(value)
}

/// Track and clip gain, read like the reference's `raw.get("gain_db", 0)`: a missing
/// key is 0, but a present-but-invalid value is still refused.
fn gain_field(raw: &Value, key: &str, where_: &str) -> Result<f64, ExportError> {
    let zero = json!(0);
    gain(Some(raw.get(key).unwrap_or(&zero)), where_)
}

fn volume_keys(value: Option<&Value>, item_id: &str) -> Result<Vec<(i64, f64)>, ExportError> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(Vec::new());
    };
    let keys = value
        .as_array()
        .filter(|keys| !keys.is_empty())
        .ok_or_else(|| invalid(&format!("{item_id}.volume_keys must be a non-empty list.")))?;
    let mut out: Vec<(i64, f64)> = Vec::new();
    for key in keys {
        if !key.is_object() {
            return Err(invalid(&format!(
                "{item_id}.volume_keys holds objects only."
            )));
        }
        let frame = frame(
            key.get("source_frame"),
            &format!("{item_id}.volume_keys.source_frame"),
            0,
        )?;
        if out.last().is_some_and(|(last, _)| frame <= *last) {
            return Err(invalid(&format!(
                "{item_id}.volume_keys must rise in source frames."
            )));
        }
        out.push((
            frame,
            gain(
                key.get("gain_db"),
                &format!("{item_id}.volume_keys.gain_db"),
            )?,
        ));
    }
    Ok(out)
}

fn sound_tracks(
    tracks: &[&Value],
    rate: Rational,
    resolver: &dyn Resolver,
    offline: &mut Vec<String>,
) -> Result<Vec<PlanSoundTrack>, ExportError> {
    if tracks.len() > 3 {
        return Err(invalid("A cut exports at most three sound tracks (A1-A3)."));
    }
    let any_solo = tracks
        .iter()
        .any(|track| track.get("solo").and_then(Value::as_bool) == Some(true));
    let mut out = Vec::new();
    for track in tracks {
        let track_id = track
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("Every track needs an id."))?;
        let role = track.get("role").and_then(Value::as_str).unwrap_or("");
        if !AUDIO_ROLES.contains(&role) {
            return Err(invalid(&format!(
                "Sound track {track_id} role must be dialogue, music or effects."
            )));
        }
        let track_gain = gain_field(track, "gain_db", &format!("{track_id}.gain_db"))?;
        let items = track
            .get("items")
            .and_then(Value::as_array)
            .filter(|items| items.len() <= MAX_ITEMS)
            .ok_or_else(|| {
                invalid(&format!(
                    "Track {track_id} items must be a list of at most {MAX_ITEMS}."
                ))
            })?;
        let mut clips = Vec::new();
        for raw in items {
            if raw.get("type").and_then(Value::as_str) != Some("clip")
                || raw.get("id").and_then(Value::as_str).is_none()
            {
                return Err(invalid(&format!(
                    "Sound track {track_id} holds clips only."
                )));
            }
            let item_id = raw.get("id").and_then(Value::as_str).unwrap_or("");
            if !raw.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
                continue;
            }
            let source = raw
                .get("source")
                .filter(|source| {
                    source
                        .get("ref")
                        .and_then(Value::as_str)
                        .is_some_and(|ref_| !ref_.is_empty())
                })
                .cloned()
                .ok_or_else(|| invalid(&format!("{item_id} has no source reference.")))?;
            let duration = frame(
                raw.get("duration_frames"),
                &format!("{item_id}.duration_frames"),
                1,
            )?;
            let start = frame(
                raw.get("record_start_frame"),
                &format!("{item_id}.record_start_frame"),
                0,
            )?;
            let source_in = frame(
                raw.get("source_in_frame"),
                &format!("{item_id}.source_in_frame"),
                0,
            )?;
            let source_rate = Rational::rate(
                raw.get("source_rate")
                    .unwrap_or(&json!({"num": rate.num, "den": rate.den})),
                &format!("{item_id}.source_rate"),
            )?;
            let fade_in = frame(
                raw.get("fade_in_frames"),
                &format!("{item_id}.fade_in_frames"),
                0,
            )?;
            let fade_out = frame(
                raw.get("fade_out_frames"),
                &format!("{item_id}.fade_out_frames"),
                0,
            )?;
            if fade_in + fade_out > duration {
                return Err(invalid(&format!(
                    "{item_id} fades are longer than the clip."
                )));
            }
            let clip_gain = gain_field(raw, "gain_db", &format!("{item_id}.gain_db"))?;
            let Some(info) = resolver.resolve_sound(&source) else {
                offline.push(item_id.to_string());
                continue;
            };
            if let Some(samples) = info.samples {
                let needed = Rational::whole(source_in)
                    .over(source_rate)
                    .plus(Rational::whole(duration).over(rate));
                if needed.times(Rational::whole(info.sample_rate)).as_f64() > samples as f64 {
                    return Err(invalid(&format!(
                        "{item_id} reads past the end of its sound file."
                    )));
                }
            }
            clips.push(PlanSound {
                id: item_id.to_string(),
                track: track_id.to_string(),
                role: role.to_string(),
                record_start: start,
                duration,
                source,
                info,
                source_in,
                source_rate,
                gain_db: clip_gain + track_gain,
                clip_gain_db: clip_gain,
                fade_in,
                fade_out,
                label: text(raw.get("label"), 400),
                volume_keys: volume_keys(raw.get("volume_keys"), item_id)?,
            });
        }
        clips.sort_by_key(|clip| clip.record_start);
        for pair in clips.windows(2) {
            if pair[1].record_start < pair[0].record_end() {
                return Err(invalid(&format!(
                    "Sound clips {} and {} overlap on {track_id}.",
                    pair[0].id, pair[1].id
                )));
            }
        }
        let audible = track.get("mute").and_then(Value::as_bool) != Some(true)
            && (!any_solo || track.get("solo").and_then(Value::as_bool) == Some(true));
        out.push(PlanSoundTrack {
            id: track_id.to_string(),
            role: role.to_string(),
            gain_db: track_gain,
            audible,
            clips,
        });
    }
    Ok(out)
}

// --- the pre-render check -----------------------------------------------------

pub const CHECK_SCHEMA: &str = "studio.timeline-export-check/1";

fn rate_label(rate: Rational) -> String {
    let text = format!("{:.3}", rate.as_f64());
    let text = text.trim_end_matches('0').trim_end_matches('.');
    format!("{text} fps")
}

fn inside(start: i64, duration: i64, range: Option<(i64, i64)>) -> bool {
    range.is_none_or(|(first, last)| start < last && first < start + duration)
}

/// Check one cut the way `build_plan` does, answering every finding at once.
pub fn check_document(
    document: &Value,
    resolver: &dyn Resolver,
    timeline_id: Option<&str>,
    range: Option<(i64, i64)>,
) -> Result<Value, ExportError> {
    let (_envelope, timeline) = load_timeline(document, timeline_id)?;
    let cut_rate = Rational::from_value(timeline.get("rate").unwrap_or(&Value::Null))
        .unwrap_or(Rational::whole(24));
    let mut offline: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    offline.insert("picture", Vec::new());
    offline.insert("sound", Vec::new());
    offline.insert("music", Vec::new());
    let mut outside: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    outside.insert("picture", Vec::new());
    outside.insert("sound", Vec::new());
    let mut by_rate: BTreeMap<Rational, Vec<String>> = BTreeMap::new();
    let mut vfr: BTreeMap<Rational, Vec<String>> = BTreeMap::new();
    for track in timeline
        .get("tracks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let kind = track.get("kind").and_then(Value::as_str).unwrap_or("");
        if kind == "music" {
            if let Some(music) = track.get("music").filter(|value| !value.is_null()) {
                if track
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(true)
                    && resolver.resolve_music(music).is_none()
                {
                    offline.get_mut("music").expect("music").push(
                        track
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                    );
                }
            }
            continue;
        }
        let mut cursor = 0_i64;
        for item in track
            .get("items")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let duration = item
                .get("duration_frames")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let start = if kind == "audio"
                || track.get("role").and_then(Value::as_str) == Some("overlay")
            {
                item.get("record_start_frame")
                    .and_then(Value::as_i64)
                    .unwrap_or(cursor)
            } else {
                cursor
            };
            cursor = start + duration;
            if item.get("type").and_then(Value::as_str) != Some("clip")
                || !item.get("source").is_some_and(Value::is_object)
            {
                continue;
            }
            let ident = item.get("id").map(ToString::to_string).unwrap_or_default();
            let source = item.get("source").expect("source");
            if !inside(start, duration, range) {
                if kind == "audio" {
                    if item.get("enabled").and_then(Value::as_bool).unwrap_or(true)
                        && resolver.resolve_sound(source).is_none()
                    {
                        outside.get_mut("sound").expect("sound").push(ident);
                    }
                } else if resolver.resolve(source).is_none() {
                    outside.get_mut("picture").expect("picture").push(ident);
                }
                continue;
            }
            if kind == "audio" {
                if item.get("enabled").and_then(Value::as_bool).unwrap_or(true)
                    && resolver.resolve_sound(source).is_none()
                {
                    offline.get_mut("sound").expect("sound").push(ident);
                }
                continue;
            }
            let Some(info) = resolver.resolve(source) else {
                offline.get_mut("picture").expect("picture").push(ident);
                continue;
            };
            if info.frames.is_none() {
                continue;
            }
            let source_rate = item
                .get("source_rate")
                .and_then(Rational::from_value)
                .or(info.rate)
                .unwrap_or(cut_rate);
            if source_rate != cut_rate {
                by_rate.entry(source_rate).or_default().push(ident.clone());
            }
            if info.vfr {
                vfr.entry(info.rate.unwrap_or(cut_rate))
                    .or_default()
                    .push(ident);
            }
        }
    }
    let mut items: Vec<Value> = Vec::new();
    let gone: Vec<String> = ["picture", "sound", "music"]
        .iter()
        .flat_map(|kind| offline.get(kind).cloned().unwrap_or_default())
        .collect();
    if !gone.is_empty() {
        let parts: Vec<String> = ["picture", "sound", "music"]
            .iter()
            .filter_map(|kind| {
                let count = offline.get(kind).map(Vec::len).unwrap_or(0);
                if count == 0 {
                    return None;
                }
                Some(if *kind == "music" {
                    format!("{count} {kind}")
                } else {
                    format!("{count} {kind} clip{}", if count > 1 { "s" } else { "" })
                })
            })
            .collect();
        items.push(json!({"code": "offline", "severity": "block", "clips": gone, "fix": "locate",
            "message": format!("Offline: {}.", parts.join(", ")),
            "hint": "The files moved (own footage and sound come back by adding the file again from its new folder); the export refuses offline sources."}));
    }
    let away: Vec<String> = ["picture", "sound"]
        .iter()
        .flat_map(|kind| outside.get(kind).cloned().unwrap_or_default())
        .collect();
    if !away.is_empty() {
        let parts: Vec<String> = ["picture", "sound"]
            .iter()
            .filter_map(|kind| {
                let count = outside.get(kind).map(Vec::len).unwrap_or(0);
                (count > 0)
                    .then(|| format!("{count} {kind} clip{}", if count > 1 { "s" } else { "" }))
            })
            .collect();
        items.push(json!({"code": "offline_outside", "severity": "warn", "clips": away, "fix": "locate",
            "message": format!("Offline: {}, outside the range.", parts.join(", ")),
            "hint": "The range renders without them; the entire timeline is refused until the files are back."}));
    }
    for (rate, clips) in by_rate {
        let speed = rate.over(cut_rate);
        let what = if speed.den == 1 && speed.num > 1 {
            format!("every {speed} source frames show as one")
        } else if speed.as_f64() < 1.0 {
            "frames repeat".to_string()
        } else {
            "frames are picked by nearest time".to_string()
        };
        items.push(json!({"code": "rate_mismatch", "severity": "warn", "clips": clips, "fix": "retime",
            "source_rate": rate.to_value(),
            "message": format!("{} clip{} at {} on a {} cut: plays at speed, {what}.",
                clips.len(), if clips.len() > 1 { "s" } else { "" }, rate_label(rate), rate_label(cut_rate)),
            "hint": format!("For slow motion set the clip's speed to {:.4} % (set_retime); for real time leave it; a cut takes its rate while it is empty (set_format rate).", cut_rate.over(rate).as_f64() * 100.0)}));
    }
    for (rate, clips) in vfr {
        items.push(json!({"code": "variable_rate", "severity": "warn", "clips": clips, "fix": "transcode",
            "message": format!("{} clip{} with a variable frame rate, conformed by frame at {}.",
                clips.len(), if clips.len() > 1 { "s" } else { "" }, rate_label(rate)),
            "hint": "Every recorded frame plays once; for exact sound sync transcode the file to a constant rate and relink it."}));
    }
    if !gone.is_empty() {
        // `offline` blocks; the plan's own refusal adds nothing here.
    } else if let Err(error) = build_plan(document, resolver, timeline_id) {
        if error.code != "source_offline" {
            items.insert(0, json!({"code": "invalid", "severity": "block", "clips": [], "fix": null,
                "message": error.message,
                "hint": "The cut is not exportable as it is (the Cut page or continuo_timeline_apply edits it)."}));
        }
    }
    let end = timeline_end(&timeline);
    if let Some((_, last)) = range {
        if last > end {
            items.insert(0, json!({"code": "range_past_end", "severity": "block", "clips": [], "fix": null,
                "message": format!("The range ends at {last} f, the timeline at {end} f."),
                "hint": "Deliver renders a range inside the timeline only; OUT is past the timeline end."}));
        }
    }
    let blocking = items
        .iter()
        .filter(|item| item.get("severity").and_then(Value::as_str) == Some("block"))
        .count();
    Ok(json!({
        "schema": CHECK_SCHEMA,
        "ok": blocking == 0,
        "blocking": blocking,
        "warnings": items.len() - blocking,
        "rate": cut_rate.to_value(),
        "items": items
    }))
}

// --- the range crop -----------------------------------------------------------

fn source_head(item: &Value, lost: i64, rate: Rational) -> i64 {
    let source_rate = item
        .get("source_rate")
        .and_then(Rational::from_value)
        .unwrap_or(rate);
    Rational::whole(lost).times(source_rate).over(rate).round()
}

fn crop_sound(items: &[Value], in_frame: i64, out_frame: i64, rate: Rational) -> Vec<Value> {
    let mut kept = Vec::new();
    for item in items {
        let Some(start) = item.get("record_start_frame").and_then(Value::as_i64) else {
            continue;
        };
        let end = start
            + item
                .get("duration_frames")
                .and_then(Value::as_i64)
                .unwrap_or(0);
        let a = start.max(in_frame);
        let b = end.min(out_frame);
        if b <= a {
            continue;
        }
        let mut piece = item.clone();
        if let Some(object) = piece.as_object_mut() {
            object.insert("record_start_frame".to_string(), Value::from(a - in_frame));
            object.insert("duration_frames".to_string(), Value::from(b - a));
            if a > start {
                if let Some(source_in) = object.get("source_in_frame").and_then(Value::as_i64) {
                    object.insert(
                        "source_in_frame".to_string(),
                        Value::from(source_in + source_head(item, a - start, rate)),
                    );
                }
            }
            if let Some(fade_in) = object.get("fade_in_frames").and_then(Value::as_i64) {
                object.insert(
                    "fade_in_frames".to_string(),
                    Value::from((fade_in - (a - start)).max(0)),
                );
            }
            if let Some(fade_out) = object.get("fade_out_frames").and_then(Value::as_i64) {
                object.insert(
                    "fade_out_frames".to_string(),
                    Value::from((fade_out - (end - b)).max(0)),
                );
            }
        }
        kept.push(piece);
    }
    kept
}

/// Cut a timeline document to `[in_frame, out_frame)`.
pub fn crop_document(
    document: &Value,
    in_frame: i64,
    out_frame: i64,
    timeline_id: Option<&str>,
) -> Result<Value, ExportError> {
    if in_frame < 0 || out_frame <= in_frame {
        return Err(ExportError::new(
            "invalid_range",
            "The range needs whole frames with in < out.",
        ));
    }
    let mut envelope = document.clone();
    let mut state_value = envelope
        .get("state")
        .cloned()
        .unwrap_or_else(|| envelope.clone());
    let state = state_value
        .as_object_mut()
        .ok_or_else(|| invalid("The timeline document has no timelines."))?;
    let wanted = timeline_id.map(ToString::to_string).or_else(|| {
        state
            .get("active")
            .and_then(Value::as_str)
            .map(ToString::to_string)
    });
    let timelines = state
        .get_mut("timelines")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| invalid("The timeline document has no timelines."))?;
    let Some(timeline) = timelines
        .iter_mut()
        .find(|timeline| timeline.get("id").and_then(Value::as_str) == wanted.as_deref())
    else {
        return Err(ExportError::new(
            "timeline_not_found",
            "The requested timeline is not in the document.",
        ));
    };
    let rate = Rational::from_value(timeline.get("rate").unwrap_or(&Value::Null))
        .unwrap_or(Rational::whole(24));
    let end = timeline_end(timeline);
    if out_frame > end {
        return Err(ExportError::with_details(
            "range_past_end",
            &format!("The range ends at {out_frame} f, the timeline at {end} f."),
            json!({"out_frame": out_frame, "timeline_end": end}),
        ));
    }
    let mut storyline_length = 0_i64;
    let tracks = timeline
        .get_mut("tracks")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| invalid("The timeline has no tracks."))?;
    for track in tracks {
        let kind = track.get("kind").and_then(Value::as_str).unwrap_or("");
        if kind == "video" && track.get("role").and_then(Value::as_str) == Some("storyline") {
            let items = track
                .get("items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut kept = Vec::new();
            let mut at = 0_i64;
            for item in items {
                let length = item
                    .get("duration_frames")
                    .and_then(Value::as_i64)
                    .ok_or_else(|| invalid("Every storyline item needs duration_frames."))?;
                let start = at;
                at += length;
                let a = start.max(in_frame);
                let b = at.min(out_frame);
                if b <= a {
                    continue;
                }
                let mut piece = item.clone();
                let is_clip = piece.get("type").and_then(Value::as_str) == Some("clip");
                if let Some(object) = piece.as_object_mut() {
                    object.insert("duration_frames".to_string(), Value::from(b - a));
                    if a > start && is_clip {
                        if let Some(source_in) =
                            object.get("source_in_frame").and_then(Value::as_i64)
                        {
                            object.insert(
                                "source_in_frame".to_string(),
                                Value::from(source_in + source_head(&item, a - start, rate)),
                            );
                        }
                    }
                }
                kept.push(piece);
            }
            storyline_length = kept
                .iter()
                .map(|item| {
                    item.get("duration_frames")
                        .and_then(Value::as_i64)
                        .unwrap_or(0)
                })
                .sum();
            if storyline_length < out_frame - in_frame {
                kept.push(json!({"id": "range-black", "type": "gap",
                    "duration_frames": out_frame - in_frame - storyline_length, "label": "Black"}));
                storyline_length = out_frame - in_frame;
            }
            track["items"] = Value::Array(kept);
        } else if kind == "video" {
            let items = track
                .get("items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut kept = Vec::new();
            for item in items {
                let Some(start) = item.get("record_start_frame").and_then(Value::as_i64) else {
                    continue;
                };
                let end = start
                    + item
                        .get("duration_frames")
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                let a = start.max(in_frame);
                let b = end.min(out_frame);
                if b <= a {
                    continue;
                }
                let mut piece = item.clone();
                if let Some(object) = piece.as_object_mut() {
                    object.insert("record_start_frame".to_string(), Value::from(a - in_frame));
                    object.insert("duration_frames".to_string(), Value::from(b - a));
                    if a > start {
                        if let Some(source_in) =
                            object.get("source_in_frame").and_then(Value::as_i64)
                        {
                            object.insert(
                                "source_in_frame".to_string(),
                                Value::from(source_in + source_head(&item, a - start, rate)),
                            );
                        }
                    }
                }
                kept.push(piece);
            }
            track["items"] = Value::Array(kept);
        } else if kind == "audio" {
            let items = track
                .get("items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            track["items"] = Value::Array(crop_sound(&items, in_frame, out_frame, rate));
        } else if kind == "music" {
            if let Some(music) = track
                .get("music")
                .filter(|value| value.is_object())
                .cloned()
            {
                let start = music
                    .get("record_start_frame")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let end = start
                    + music
                        .get("duration_frames")
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                let a = start.max(in_frame);
                let b = end.min(out_frame);
                if b <= a {
                    track["music"] = Value::Null;
                } else {
                    let mut music = music;
                    if let Some(object) = music.as_object_mut() {
                        let source_in = object
                            .get("source_in_frame")
                            .and_then(Value::as_i64)
                            .unwrap_or(0);
                        object.insert(
                            "source_in_frame".to_string(),
                            Value::from(source_in + (a - start)),
                        );
                        object.insert("record_start_frame".to_string(), Value::from(a - in_frame));
                        object.insert("duration_frames".to_string(), Value::from(b - a));
                    }
                    track["music"] = music;
                }
            }
        }
    }
    if storyline_length <= 0 {
        return Err(ExportError::new(
            "invalid_range",
            "The range holds no part of the storyline.",
        ));
    }
    if let Some(markers) = timeline.get("markers").and_then(Value::as_array).cloned() {
        timeline["markers"] = Value::Array(
            markers
                .into_iter()
                .filter_map(|marker| {
                    let frame = marker.get("frame").and_then(Value::as_i64)?;
                    (in_frame <= frame && frame < out_frame).then(|| {
                        let mut marker = marker;
                        marker["frame"] = Value::from(frame - in_frame);
                        marker
                    })
                })
                .collect(),
        );
    }
    let start_tc = timeline
        .get("start_tc_frame")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    timeline["start_tc_frame"] = Value::from(start_tc + in_frame);
    if document.get("state").is_some() {
        envelope["state"] = state_value;
    } else {
        envelope = state_value;
    }
    Ok(envelope)
}

/// Raw timeline state (the `state` object of a read) for callers that need it.
pub fn state_of(document: &Value) -> Option<&Map<String, Value>> {
    document.get("state").unwrap_or(document).as_object()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn end_of_timeline_counts_every_track() {
        let timeline = json!({"tracks": [
            {"kind": "video", "role": "storyline", "items": [{"duration_frames": 48}, {"duration_frames": 24}]},
            {"kind": "video", "role": "overlay", "items": [{"type": "clip", "record_start_frame": 60, "duration_frames": 30}]},
            {"kind": "audio", "items": [{"type": "clip", "record_start_frame": 70, "duration_frames": 10}]}
        ]});
        assert_eq!(timeline_end(&timeline), 90);
    }
}
