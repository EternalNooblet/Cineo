//! The sound mix of a cut with sound tracks A1-A3: stems and mix.wav.
//!
//! Ported from `core/dashboard/timeline_export/render_mix.py`: the mix is
//! measured with ebur128 and the film's sound goes through two-pass loudnorm
//! to the requested target (or only under the true-peak ceiling).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::model::{Plan, PlanSound};
use crate::timebase::Rational;
use crate::ExportError;

pub const AUDIO_RATE: i64 = 48000;
pub const TARGET_LUFS: f64 = -14.0;
pub const TARGET_TP: f64 = -1.0;
pub const LOUDNORM_TP: f64 = -1.5; // 0.5 dB under the target for the AAC encode's inter-sample overshoot
pub const CEILING_MARGIN: f64 = 0.5;
pub const LOUDNORM_LRA: f64 = 50.0; // LRA "Off": the widest range keeps the mix's own dynamics (linear)
pub const DEFAULT_LRA: f64 = 11.0;
pub const ROLES: [&str; 3] = ["dialogue", "music", "effects"];

/// Delivery loudness of a film: an optional integrated target, the true-peak
/// ceiling and the loudness range (`None` = loudnorm's Off).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Delivery {
    pub target_lufs: Option<f64>,
    pub ceiling_dbtp: f64,
    pub lra_lu: Option<f64>,
}

impl Default for Delivery {
    /// The mix's own defaults when the request carries no loudness object:
    /// -14 LUFS, -1 dBTP and an 11 LU range.
    fn default() -> Self {
        Self {
            target_lufs: Some(TARGET_LUFS),
            ceiling_dbtp: TARGET_TP,
            lra_lu: Some(DEFAULT_LRA),
        }
    }
}

fn invalid(message: &str) -> ExportError {
    ExportError::new("invalid_request", message)
}

fn request_number(value: &Value, low: f64, high: f64, name: &str) -> Result<f64, ExportError> {
    let number = value
        .as_f64()
        .filter(|number| (low..=high).contains(number))
        .ok_or_else(|| {
            invalid(&format!(
                "loudness.{name} must be a number in {low}..{high}."
            ))
        })?;
    Ok(number)
}

impl Delivery {
    /// Parse and validate a `loudness` request like `render_film._delivery`:
    /// no object requests nothing; a `null` target asks for the ceiling only.
    pub fn from_request(value: Option<&Value>) -> Result<Option<Self>, ExportError> {
        let Some(value) = value else {
            return Ok(None);
        };
        let Some(object) = value.as_object() else {
            return Err(invalid(
                "loudness takes target_lufs, ceiling_dbtp and lra_lu.",
            ));
        };
        if object
            .keys()
            .any(|key| !matches!(key.as_str(), "target_lufs" | "ceiling_dbtp" | "lra_lu"))
        {
            return Err(invalid(
                "loudness takes target_lufs, ceiling_dbtp and lra_lu.",
            ));
        }
        let lra_lu = match object.get("lra_lu") {
            None => Some(DEFAULT_LRA),
            Some(Value::Null) => None,
            Some(value) => Some(request_number(value, 1.0, 20.0, "lra_lu")?),
        };
        let target_lufs = match object.get("target_lufs") {
            None | Some(Value::Null) => None,
            Some(value) => Some(request_number(value, -40.0, -5.0, "target_lufs")?),
        };
        let ceiling_dbtp = match object.get("ceiling_dbtp") {
            None => TARGET_TP,
            Some(value) => request_number(value, -12.0, 0.0, "ceiling_dbtp")?,
        };
        Ok(Some(Self {
            target_lufs,
            ceiling_dbtp,
            lra_lu,
        }))
    }
}

/// The pass-1 `loudnorm` measurement, verbatim as ffmpeg printed it.
#[derive(Clone, Debug, PartialEq)]
pub struct Loudnorm {
    pub input_i: String,
    pub input_tp: String,
    pub input_lra: String,
    pub input_thresh: String,
    pub target_offset: String,
}

impl Loudnorm {
    fn from_json(text: &str) -> Result<Self, ExportError> {
        let start = text.rfind('{').ok_or_else(loudness_failed)?;
        let end = text.rfind('}').ok_or_else(loudness_failed)?;
        if end < start {
            return Err(loudness_failed());
        }
        let values: Value =
            serde_json::from_str(&text[start..=end]).map_err(|_| loudness_failed())?;
        let field = |name: &str| -> Result<String, ExportError> {
            values
                .get(name)
                .and_then(Value::as_str)
                .filter(|value| numeric_text(value))
                .map(str::to_string)
                .ok_or_else(loudness_failed)
        };
        Ok(Self {
            input_i: field("input_i")?,
            input_tp: field("input_tp")?,
            input_lra: field("input_lra")?,
            input_thresh: field("input_thresh")?,
            target_offset: field("target_offset")?,
        })
    }
}

fn loudness_failed() -> ExportError {
    ExportError::new(
        "loudness_failed",
        "The loudness of the mix could not be measured.",
    )
}

/// Python's `-?\\d+(\\.\\d+)?` check on loudnorm's JSON numbers.
fn numeric_text(text: &str) -> bool {
    let rest = text.strip_prefix('-').unwrap_or(text);
    let (whole, fraction) = match rest.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (rest, None),
    };
    !whole.is_empty()
        && whole.bytes().all(|byte| byte.is_ascii_digit())
        && fraction.is_none_or(|fraction| {
            !fraction.is_empty() && fraction.bytes().all(|byte| byte.is_ascii_digit())
        })
}

pub fn samples(frames: i64, rate: Rational) -> i64 {
    Rational::whole(frames)
        .times(Rational::whole(AUDIO_RATE))
        .over(rate)
        .round()
}

pub fn source_samples(length: i64, tempo: Rational) -> i64 {
    Rational::whole(length).times(tempo).ceil()
}

fn tempo_chain(tempo: Rational, length: i64) -> String {
    if tempo == Rational::whole(1) {
        String::new()
    } else {
        format!(
            ",atempo={:.12},apad=whole_len={length},atrim=end_sample={length},asetpts=N/SR/TB",
            tempo.as_f64()
        )
    }
}

#[derive(Clone, Debug)]
pub struct MixSource {
    pub role: String,
    pub path: PathBuf,
    pub start: i64,
    pub length: i64,
    pub delay: i64,
    pub gain_db: f64,
    pub fade_in: i64,
    pub fade_out: i64,
    pub mono: bool,
    pub what: String,
    pub keys: Vec<(i64, f64)>,
    pub source_rate: Option<Rational>,
    pub tempo: Rational,
}

#[derive(Debug)]
pub struct MixResult {
    pub files: Vec<(String, PathBuf)>,
    pub loudness_before: Value,
    pub loudnorm: Option<Loudnorm>,
    pub warnings: Vec<String>,
    pub target_lufs: Option<f64>,
    pub ceiling_dbtp: f64,
    /// No target: the one gain (dB, never above 0) that keeps the mix under the ceiling.
    pub gain_db: f64,
    pub lra_lu: Option<f64>,
}

pub fn sources(plan: &Plan) -> Vec<MixSource> {
    let total = plan.total_frames();
    let solo = plan.sound_solo;
    let mut out = Vec::new();
    if let Some(music) = &plan.music {
        if !solo {
            let length = music.duration.min(total - music.record_start);
            out.push(MixSource {
                role: "music".to_string(),
                path: music.info.path.clone(),
                start: samples(music.source_in, plan.rate),
                length: samples(length, plan.rate),
                delay: samples(music.record_start, plan.rate),
                gain_db: music.gain_db,
                fade_in: 0,
                fade_out: 0,
                mono: music.info.channels == 1,
                what: "song lane".to_string(),
                keys: Vec::new(),
                source_rate: None,
                tempo: Rational::whole(1),
            });
        }
    }
    if !solo {
        for clip in plan.storyline.iter().chain(plan.overlays.iter()) {
            if !(clip.kind == "clip"
                && clip.enabled
                && clip.audio
                && clip.info.is_some()
                && clip.source_rate.is_some())
            {
                continue;
            }
            if plan.overlays.iter().any(|overlay| overlay.id == clip.id) && !plan.overlay_enabled {
                continue;
            }
            let length = clip.duration.min(total - clip.record_start);
            let source_rate = clip.source_rate.expect("source rate");
            let start = Rational::whole(clip.source_in)
                .over(source_rate)
                .times(Rational::whole(AUDIO_RATE))
                .round();
            out.push(MixSource {
                role: "dialogue".to_string(),
                path: clip.info.as_ref().expect("info").path.clone(),
                start,
                length: samples(length, plan.rate),
                delay: samples(clip.record_start, plan.rate),
                gain_db: 0.0,
                fade_in: 0,
                fade_out: 0,
                mono: false,
                what: format!("clip sound {}", clip.id),
                keys: Vec::new(),
                source_rate: clip.source_rate,
                tempo: clip
                    .retime
                    .as_ref()
                    .map(|retime| retime.speed)
                    .unwrap_or(Rational::whole(1)),
            });
        }
    }
    for sound in plan.sounds() {
        if sound.record_start >= total {
            continue;
        }
        let length = sound.duration.min(total - sound.record_start);
        let clip_length = samples(length, plan.rate);
        let fade_in = samples(sound.fade_in, plan.rate).min(clip_length);
        let fade_out_end = samples(sound.duration, plan.rate);
        let fade_out = samples(sound.fade_out, plan.rate);
        let fade_out = if fade_out_end == clip_length {
            (fade_out.min(clip_length - fade_in)).max(0)
        } else {
            0
        };
        let start = Rational::whole(sound.source_in)
            .over(sound.source_rate)
            .times(Rational::whole(AUDIO_RATE))
            .round();
        out.push(MixSource {
            role: sound.role.clone(),
            path: sound.info.path.clone(),
            start,
            length: clip_length,
            delay: samples(sound.record_start, plan.rate),
            gain_db: sound.gain_db,
            fade_in,
            fade_out,
            mono: sound.info.channels == 1,
            what: format!("{} {}", sound.track, sound.id),
            keys: sound.volume_keys.clone(),
            source_rate: Some(sound.source_rate),
            tempo: Rational::whole(1),
        });
    }
    out
}

fn envelope(keys: &[(i64, f64)], source_rate: Rational, start: i64, length: i64) -> Vec<f32> {
    let positions: Vec<f64> = keys
        .iter()
        .map(|(frame, _)| {
            Rational::whole(*frame)
                .over(source_rate)
                .times(Rational::whole(AUDIO_RATE))
                .as_f64()
                - start as f64
        })
        .collect();
    let levels: Vec<f64> = keys.iter().map(|(_, db)| *db).collect();
    let mut out = Vec::with_capacity(length.max(0) as usize);
    for k in 0..length.max(0) {
        let index = k as f64;
        let db = if positions.len() == 1 || index <= positions[0] {
            levels[0]
        } else if index >= positions[positions.len() - 1] {
            levels[levels.len() - 1]
        } else {
            let upper = positions.partition_point(|position| *position <= index);
            let low = upper - 1;
            let high = upper;
            let span = positions[high] - positions[low];
            let ratio = if span == 0.0 {
                0.0
            } else {
                (index - positions[low]) / span
            };
            levels[low] + (levels[high] - levels[low]) * ratio
        };
        out.push(10_f64.powf(db / 20.0) as f32);
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn source_chain(
    index: usize,
    source: &MixSource,
    label: &str,
    envelope_index: Option<usize>,
) -> String {
    let mut chain = vec![
        format!("[{index}:a:0]aresample={AUDIO_RATE}"),
        if source.mono {
            "aformat=sample_fmts=fltp".to_string()
        } else {
            String::new()
        },
        if source.mono {
            "pan=stereo|c0=c0|c1=c0".to_string()
        } else {
            "aformat=sample_fmts=fltp:channel_layouts=stereo".to_string()
        },
        format!(
            "atrim=start_sample={}:end_sample={}",
            source.start,
            source.start + source_samples(source.length, source.tempo)
        ),
        format!(
            "asetpts=N/SR/TB{}",
            tempo_chain(source.tempo, source.length)
        ),
    ];
    if source.gain_db != 0.0 {
        chain.push(format!("volume={}dB", source.gain_db));
    }
    if source.fade_in > 0 {
        chain.push(format!("afade=t=in:ss=0:ns={}:curve=tri", source.fade_in));
    }
    if source.fade_out > 0 {
        chain.push(format!(
            "afade=t=out:ss={}:ns={}:curve=tri",
            source.length - source.fade_out,
            source.fade_out
        ));
    }
    if let Some(envelope_index) = envelope_index {
        let head = format!(
            "{}[{}d]",
            chain
                .iter()
                .filter(|part| !part.is_empty())
                .cloned()
                .collect::<Vec<_>>()
                .join(","),
            label
        );
        let keyed = format!(
            "[{envelope_index}:a:0]aformat=sample_fmts=fltp,pan=stereo|c0=c0|c1=c0[{label}e];[{label}d][{label}e]amultiply,adelay=delays={}S:all=1[{label}]",
            source.delay
        );
        format!("{head};{keyed}")
    } else {
        chain.push(format!("adelay=delays={}S:all=1", source.delay));
        format!(
            "{}[{}]",
            chain
                .iter()
                .filter(|part| !part.is_empty())
                .cloned()
                .collect::<Vec<_>>()
                .join(","),
            label
        )
    }
}

fn quiet_run(
    args: &[String],
    cancel: Option<&dyn Fn() -> bool>,
    what: &str,
) -> Result<(), ExportError> {
    let mut child = Command::new(&args[0])
        .arg("-v")
        .arg("error")
        .arg("-nostats")
        .args(&args[1..])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| {
            ExportError::new(
                "ffmpeg_unavailable",
                "ffmpeg/ffprobe is not available at the configured path.",
            )
        })?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                let output = child.wait_with_output().ok();
                let text = output
                    .as_ref()
                    .map(|output| String::from_utf8_lossy(&output.stderr).to_string())
                    .unwrap_or_default();
                return Err(ExportError::with_details(
                    "render_failed",
                    &format!("{what} could not be written."),
                    json!({"stderr": text.lines().rev().take(4).collect::<Vec<_>>()}),
                ));
            }
            Ok(None) => {}
            Err(_) => {
                return Err(ExportError::new(
                    "render_failed",
                    &format!("{what} could not be written."),
                ))
            }
        }
        if cancel.is_some_and(|should_cancel| should_cancel()) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ExportError::new("cancelled", "The export was cancelled."));
        }
        if started.elapsed() > Duration::from_secs(3600) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ExportError::new(
                "render_failed",
                &format!("{what} took too long."),
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// mix.wav + dialogue/music/effects.wav in `folder` (48 kHz, 24-bit); with
/// `music_dry` the same music without volume automation is added as
/// music-dry.wav, for a re-mix from scratch.
pub fn render_mix(
    plan: &Plan,
    folder: &Path,
    ffmpeg: &Path,
    cancel: Option<&dyn Fn() -> bool>,
    delivery: Delivery,
    music_dry: bool,
) -> Result<MixResult, ExportError> {
    std::fs::create_dir_all(folder).map_err(|_| {
        ExportError::new("render_failed", "The sound mix folder could not be made.")
    })?;
    let total = samples(plan.total_frames(), plan.rate);
    let mut inputs: Vec<String> = Vec::new();
    let mut graph: Vec<String> = Vec::new();
    let mut by_role: std::collections::BTreeMap<String, Vec<String>> = ROLES
        .iter()
        .map(|role| (role.to_string(), Vec::new()))
        .collect();
    let mut warnings = Vec::new();
    let mut count = 0_usize;
    let mut dry: Vec<String> = Vec::new();
    for (index, source) in sources(plan).iter().enumerate() {
        if !source.path.is_file() {
            return Err(ExportError::new(
                "source_offline",
                &format!("The sound file for {} is missing.", source.what),
            ));
        }
        inputs.push("-i".to_string());
        inputs.push(source.path.to_string_lossy().to_string());
        let source_index = count;
        count += 1;
        let label = format!("s{index}");
        let mut envelope_index = None;
        if !source.keys.is_empty() {
            let source_rate = source.source_rate.unwrap_or(plan.rate);
            let values = envelope(&source.keys, source_rate, source.start, source.length);
            let path = folder.join(format!("{index}.f32"));
            let mut bytes = Vec::with_capacity(values.len() * 4);
            for value in values {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
            std::fs::write(&path, bytes).map_err(|_| {
                ExportError::new("render_failed", "A volume envelope could not be written.")
            })?;
            inputs.push("-f".to_string());
            inputs.push("f32le".to_string());
            inputs.push("-ar".to_string());
            inputs.push(AUDIO_RATE.to_string());
            inputs.push("-ac".to_string());
            inputs.push("1".to_string());
            inputs.push("-i".to_string());
            inputs.push(path.to_string_lossy().to_string());
            envelope_index = Some(count);
            count += 1;
        }
        graph.push(source_chain(source_index, source, &label, envelope_index));
        by_role.get_mut(&source.role).expect("role").push(label);
        if music_dry && source.role == "music" {
            // The same music without the automation envelope: a re-mixer's starting point.
            let dry_label = format!("y{index}");
            graph.push(source_chain(source_index, source, &dry_label, None));
            dry.push(dry_label);
        }
    }
    let silent_index = count;
    inputs.push("-f".to_string());
    inputs.push("lavfi".to_string());
    inputs.push("-i".to_string());
    inputs.push(format!("anullsrc=r={AUDIO_RATE}:cl=stereo"));
    let mut empty: Vec<String> = ROLES
        .iter()
        .copied()
        .filter(|role| by_role.get(*role).is_some_and(Vec::is_empty))
        .map(|role| role.to_string())
        .collect();
    if music_dry && dry.is_empty() {
        empty.push("dry".to_string());
    }
    if !empty.is_empty() {
        graph.push(
            format!(
                "[{silent_index}:a:0]atrim=end_sample={total},asetpts=N/SR/TB,asplit={}",
                empty.len()
            ) + &empty
                .iter()
                .map(|role| format!("[z{role}]"))
                .collect::<String>(),
        );
    }
    for role in ROLES {
        let labels = by_role.get(role).expect("role");
        let tail = format!(
            "apad=whole_len={total},atrim=end_sample={total},asetpts=N/SR/TB,aformat=sample_fmts=fltp:channel_layouts=stereo,asplit=2[{role}][m{role}]"
        );
        if labels.is_empty() {
            graph.push(format!("[z{role}]{tail}"));
        } else if labels.len() == 1 {
            graph.push(format!("[{}]{tail}", labels[0]));
        } else {
            graph.push(format!(
                "{}amix=inputs={}:normalize=0:duration=longest,{tail}",
                labels
                    .iter()
                    .map(|label| format!("[{label}]"))
                    .collect::<String>(),
                labels.len()
            ));
        }
    }
    graph.push(format!(
        "{}amix=inputs=3:normalize=0:duration=longest,atrim=end_sample={total},asetpts=N/SR/TB[mix]",
        ROLES
            .iter()
            .map(|role| format!("[m{role}]"))
            .collect::<String>()
    ));
    if music_dry {
        let pad = format!(
            "apad=whole_len={total},atrim=end_sample={total},asetpts=N/SR/TB,aformat=sample_fmts=fltp:channel_layouts=stereo[music-dry]"
        );
        if dry.is_empty() {
            graph.push(format!("[zdry]{pad}"));
        } else if dry.len() == 1 {
            graph.push(format!("[{}]{pad}", dry[0]));
        } else {
            let mixed = dry
                .iter()
                .map(|label| format!("[{label}]"))
                .collect::<String>();
            graph.push(format!(
                "{mixed}amix=inputs={}:normalize=0:duration=longest,{pad}",
                dry.len()
            ));
        }
    }
    let mut names: Vec<&str> = vec!["mix", "dialogue", "music", "effects"];
    if music_dry {
        names.push("music-dry");
    }
    let mut files = Vec::new();
    for name in names {
        files.push((name.to_string(), folder.join(format!("{name}.wav"))));
    }
    let mut command = vec![ffmpeg.to_string_lossy().to_string(), "-y".to_string()];
    command.extend(inputs);
    command.push("-filter_complex".to_string());
    command.push(graph.join(";"));
    for (name, path) in &files {
        command.extend([
            "-map".to_string(),
            format!("[{name}]"),
            "-c:a".to_string(),
            "pcm_s24le".to_string(),
            "-ar".to_string(),
            AUDIO_RATE.to_string(),
            "-ac".to_string(),
            "2".to_string(),
            "-map_metadata".to_string(),
            "-1".to_string(),
            "-fflags".to_string(),
            "+bitexact".to_string(),
            "-flags:a".to_string(),
            "+bitexact".to_string(),
            path.to_string_lossy().to_string(),
        ]);
    }
    quiet_run(&command, cancel, "The sound mix")?;
    for (name, path) in &files {
        let got = count_samples_wav(ffmpeg, path)?;
        if got != total {
            return Err(ExportError::new(
                "render_mismatch",
                &format!("{name}.wav has {got} samples, the film {total}."),
            ));
        }
    }
    let before = measure(ffmpeg, &files[0].1)?;
    if before
        .get("true_peak_dbtp")
        .and_then(Value::as_f64)
        .is_some_and(|peak| peak > 0.0)
    {
        warnings.push(format!(
            "The mix peaks at {:+.1} dBTP and clips in mix.wav; lower a track's gain.",
            before
                .get("true_peak_dbtp")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
        ));
    }
    let mut loudnorm = None;
    let mut gain_db = 0.0;
    if before.get("integrated_lufs").is_none_or(Value::is_null) {
        warnings.push("The mix is silent; film.mp4 is not loudness-normalised.".to_string());
    } else if let Some(target_lufs) = delivery.target_lufs {
        loudnorm = Some(loudnorm_pass1(
            ffmpeg,
            &files[0].1,
            target_lufs,
            delivery.ceiling_dbtp - CEILING_MARGIN,
            delivery.lra_lu,
        )?);
    } else {
        gain_db = ceiling_gain(
            before.get("true_peak_dbtp").and_then(Value::as_f64),
            delivery.ceiling_dbtp,
        );
    }
    Ok(MixResult {
        files,
        loudness_before: before,
        loudnorm,
        warnings,
        target_lufs: delivery.target_lufs,
        ceiling_dbtp: delivery.ceiling_dbtp,
        gain_db,
        lra_lu: delivery.lra_lu,
    })
}

/// The one gain (dB, never above 0) that puts a true peak CEILING_MARGIN under the ceiling.
pub fn ceiling_gain(true_peak: Option<f64>, ceiling_dbtp: f64) -> f64 {
    match true_peak {
        None => 0.0,
        Some(true_peak) => {
            let gain = 0.0_f64.min(ceiling_dbtp - CEILING_MARGIN - true_peak);
            (gain * 100.0).round() / 100.0
        }
    }
}

fn lra_setting(lra_lu: Option<f64>) -> f64 {
    lra_lu.unwrap_or(LOUDNORM_LRA)
}

/// The pass-2 filter: one gain when the true-peak ceiling allows it
/// (`linear=true`), else loudnorm's dynamic mode.
pub fn loudnorm_filter(
    measured: &Loudnorm,
    target_lufs: f64,
    true_peak: f64,
    lra_lu: Option<f64>,
) -> String {
    format!(
        "loudnorm=I={target_lufs}:TP={true_peak}:LRA={}:measured_I={}:measured_TP={}:measured_LRA={}:measured_thresh={}:offset={}:linear=true:print_format=json",
        lra_setting(lra_lu),
        measured.input_i,
        measured.input_tp,
        measured.input_lra,
        measured.input_thresh,
        measured.target_offset
    )
}

/// Pass 1: measure the source with loudnorm's own meter for pass 2.
pub fn loudnorm_pass1(
    ffmpeg: &Path,
    path: &Path,
    target_lufs: f64,
    true_peak: f64,
    lra_lu: Option<f64>,
) -> Result<Loudnorm, ExportError> {
    let chain = format!(
        "loudnorm=I={target_lufs}:TP={true_peak}:LRA={}:print_format=json",
        lra_setting(lra_lu)
    );
    let text = ffmpeg_stderr(ffmpeg, path, &chain)?;
    Loudnorm::from_json(&text)
}

/// A finished film file's audio, normalised to the delivery.
#[derive(Debug)]
pub struct Normalised {
    pub before: Value,
    pub normalization: String,
    pub written: bool,
    pub warning: Option<String>,
}

/// Delivery loudness on a rendered film whose sound is not a sound-track mix:
/// measure its audio, then write `target` with the picture copied and the
/// audio through two-pass loudnorm to the target (or, without a target, the
/// one gain under the ceiling).
#[allow(clippy::too_many_arguments)]
pub fn normalise_file(
    ffmpeg: &Path,
    source: &Path,
    target: &Path,
    delivery: Delivery,
    audio_args: &[String],
    total_samples: i64,
    cancel: Option<&dyn Fn() -> bool>,
) -> Result<Normalised, ExportError> {
    let before = measure(ffmpeg, source)?;
    if before.get("integrated_lufs").is_none_or(Value::is_null) {
        return Ok(Normalised {
            before,
            normalization: "none".to_string(),
            written: false,
            warning: Some("The film's sound is silent; it is not loudness-normalised.".to_string()),
        });
    }
    let (chain, normalization) = match delivery.target_lufs {
        None => {
            let gain = ceiling_gain(
                before.get("true_peak_dbtp").and_then(Value::as_f64),
                delivery.ceiling_dbtp,
            );
            if gain == 0.0 {
                return Ok(Normalised {
                    before,
                    normalization: "none".to_string(),
                    written: false,
                    warning: None,
                });
            }
            (
                format!("volume={gain}dB"),
                format!("gain {gain:+} dB (true-peak ceiling)"),
            )
        }
        Some(target_lufs) => {
            let true_peak = delivery.ceiling_dbtp - CEILING_MARGIN;
            let measured = loudnorm_pass1(ffmpeg, source, target_lufs, true_peak, delivery.lra_lu)?;
            (
                format!(
                    "{},aresample={AUDIO_RATE}",
                    loudnorm_filter(&measured, target_lufs, true_peak, delivery.lra_lu)
                ),
                "loudnorm two-pass".to_string(),
            )
        }
    };
    let mut command = vec![
        ffmpeg.to_string_lossy().to_string(),
        "-y".to_string(),
        "-i".to_string(),
        source.to_string_lossy().to_string(),
        "-map".to_string(),
        "0:v:0".to_string(),
        "-map".to_string(),
        "0:a:0".to_string(),
        "-c:v".to_string(),
        "copy".to_string(),
        "-af".to_string(),
        format!(
            "{chain},apad=whole_len={total_samples},atrim=end_sample={total_samples},asetpts=N/SR/TB"
        ),
    ];
    command.extend(audio_args.iter().cloned());
    command.extend([
        "-ar".to_string(),
        AUDIO_RATE.to_string(),
        "-ac".to_string(),
        "2".to_string(),
        "-movflags".to_string(),
        "+faststart".to_string(),
        "-map_metadata".to_string(),
        "0".to_string(),
        target.to_string_lossy().to_string(),
    ]);
    quiet_run(&command, cancel, "The film's sound")?;
    Ok(Normalised {
        before,
        normalization,
        written: true,
        warning: None,
    })
}

/// The written film's true peak must sit under the requested ceiling.
pub fn check_ceiling(after: &Value, ceiling_dbtp: f64) -> Result<(), ExportError> {
    let Some(peak) = after.get("true_peak_dbtp").and_then(Value::as_f64) else {
        return Ok(());
    };
    if peak <= ceiling_dbtp {
        return Ok(());
    }
    Err(ExportError::with_details(
        "loudness_over_ceiling",
        &format!(
            "The film's true peak is {peak:+.1} dBTP, above the ceiling of {ceiling_dbtp:+.1} dBTP; nothing was exported."
        ),
        json!({
            "true_peak_dbtp": peak,
            "ceiling_dbtp": ceiling_dbtp,
            "integrated_lufs": after.get("integrated_lufs").cloned().unwrap_or(Value::Null)
        }),
    ))
}

fn count_samples_wav(ffmpeg: &Path, path: &Path) -> Result<i64, ExportError> {
    let text = ffmpeg_stderr(
        ffmpeg,
        path,
        "astats=measure_perchannel=none:measure_overall=Number_of_samples",
    )?;
    let found = text
        .lines()
        .rev()
        .filter_map(|line| line.rsplit(':').next())
        .map(str::trim)
        .find(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()));
    found
        .and_then(|value| value.parse::<i64>().ok())
        .ok_or_else(|| ExportError::new("render_mismatch", "The mix samples could not be counted."))
}

fn ffmpeg_stderr(ffmpeg: &Path, path: &Path, chain: &str) -> Result<String, ExportError> {
    let path_text = path.to_string_lossy().to_string();
    let output = Command::new(ffmpeg)
        .args([
            "-hide_banner",
            "-nostats",
            "-i",
            &path_text,
            "-map",
            "0:a:0",
            "-af",
            chain,
            "-f",
            "null",
            "-",
        ])
        .output()
        .map_err(|_| {
            ExportError::new(
                "ffmpeg_unavailable",
                "ffmpeg/ffprobe is not available at the configured path.",
            )
        })?;
    if !output.status.success() {
        return Err(ExportError::new(
            "loudness_failed",
            "ffmpeg could not measure the sound.",
        ));
    }
    Ok(String::from_utf8_lossy(&output.stderr).to_string())
}

fn value(pattern: &str, text: &str) -> Option<f64> {
    let index = text.find(pattern)?;
    let rest = &text[index + pattern.len()..];
    let token = rest.split_whitespace().next()?;
    if token == "-inf" {
        return None;
    }
    token
        .parse::<f64>()
        .ok()
        .map(|value| (value * 10.0).round() / 10.0)
}

/// Ebu R128 of the first audio stream: integrated LUFS, true peak dBTP, LRA.
pub fn measure(ffmpeg: &Path, path: &Path) -> Result<Value, ExportError> {
    let text = ffmpeg_stderr(ffmpeg, path, "ebur128=peak=true:framelog=quiet")?;
    let summary = text
        .rfind("Summary:")
        .map(|index| &text[index..])
        .unwrap_or("");
    let lufs = value("I:", summary);
    let lufs = match lufs {
        Some(value) if value > -70.0 => Some(value),
        _ => None,
    };
    Ok(json!({
        "integrated_lufs": lufs,
        "true_peak_dbtp": value("Peak:", summary),
        "lra_lu": value("LRA:", summary)
    }))
}

pub fn report(result: &MixResult, after: Option<Value>, applied: Option<&str>) -> Value {
    json!({
        "target": {"integrated_lufs": result.target_lufs, "true_peak_dbtp": result.ceiling_dbtp},
        "before": result.loudness_before,
        "after": after,
        "normalization": applied.unwrap_or("none"),
        "lra_target_lu": result.lra_lu,
        "warnings": result.warnings
    })
}

pub fn sound_tracks_manifest(plan: &Plan) -> Value {
    Value::Array(
        plan.sound_tracks
            .iter()
            .map(|track| {
                json!({
                    "id": track.id,
                    "role": track.role,
                    "gain_db": track.gain_db,
                    "audible": track.audible,
                    "clips": track.clips.iter().map(|clip: &PlanSound| json!({
                        "id": clip.id,
                        "record_in": clip.record_start,
                        "record_out": clip.record_end(),
                        "source": clip.source,
                        "source_in": clip.source_in,
                        "source_rate": clip.source_rate.to_value(),
                        "gain_db": clip.clip_gain_db,
                        "fade_in_frames": clip.fade_in,
                        "fade_out_frames": clip.fade_out,
                        "file_name": clip.info.path.file_name().and_then(|name| name.to_str()).unwrap_or(""),
                        "volume_keys": clip.volume_keys.iter().map(|(frame, gain)| json!({"source_frame": frame, "gain_db": gain})).collect::<Vec<_>>()
                    })).collect::<Vec<_>>()
                })
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delivery(value: Value) -> Delivery {
        Delivery::from_request(Some(&value))
            .expect("valid loudness")
            .expect("requested loudness")
    }

    #[test]
    fn delivery_defaults_match_python() {
        assert_eq!(Delivery::from_request(None).unwrap(), None);
        assert_eq!(
            delivery(json!({})),
            Delivery {
                target_lufs: None,
                ceiling_dbtp: -1.0,
                lra_lu: Some(11.0),
            }
        );
        assert_eq!(
            delivery(json!({"target_lufs": -23, "ceiling_dbtp": -2, "lra_lu": null})),
            Delivery {
                target_lufs: Some(-23.0),
                ceiling_dbtp: -2.0,
                lra_lu: None,
            }
        );
        assert_eq!(delivery(json!({"target_lufs": null})).target_lufs, None);
    }

    #[test]
    fn delivery_refuses_out_of_range_values() {
        for value in [
            json!({"target_lufs": -4}),
            json!({"target_lufs": -41}),
            json!({"ceiling_dbtp": 1}),
            json!({"ceiling_dbtp": -13}),
            json!({"lra_lu": 0}),
            json!({"lra_lu": 21}),
            json!({"lra_lu": true}),
            json!({"target_lufs": true}),
            json!({"lra_lu": "11"}),
            json!({"unknown": 1}),
            json!(["target_lufs"]),
        ] {
            let error = Delivery::from_request(Some(&value)).unwrap_err();
            assert_eq!(error.code, "invalid_request", "{value}");
        }
    }

    #[test]
    fn ceiling_gain_is_never_above_zero() {
        assert_eq!(ceiling_gain(None, -1.0), 0.0);
        assert_eq!(ceiling_gain(Some(-10.0), -1.0), 0.0);
        assert_eq!(ceiling_gain(Some(0.0), -1.0), -1.5);
        assert_eq!(ceiling_gain(Some(-6.06), -7.0), -1.44);
    }

    #[test]
    fn loudnorm_filter_carries_the_measured_values() {
        let measured = Loudnorm {
            input_i: "-21.00".to_string(),
            input_tp: "-3.00".to_string(),
            input_lra: "5.00".to_string(),
            input_thresh: "-31.00".to_string(),
            target_offset: "-0.10".to_string(),
        };
        let filtered = loudnorm_filter(&measured, -14.0, -1.5, Some(11.0));
        assert_eq!(
            filtered,
            "loudnorm=I=-14:TP=-1.5:LRA=11:measured_I=-21.00:measured_TP=-3.00:measured_LRA=5.00:measured_thresh=-31.00:offset=-0.10:linear=true:print_format=json"
        );
        assert!(loudnorm_filter(&measured, -23.0, -1.5, None).contains(":LRA=50:"));
    }

    #[test]
    fn above_ceiling_is_refused_with_the_python_facts() {
        let after = json!({"integrated_lufs": -12.3, "true_peak_dbtp": -0.4});
        let error = check_ceiling(&after, -1.0).unwrap_err();
        assert_eq!(error.code, "loudness_over_ceiling");
        assert_eq!(
            error.details.unwrap(),
            json!({"true_peak_dbtp": -0.4, "ceiling_dbtp": -1.0, "integrated_lufs": -12.3})
        );
        check_ceiling(&json!({"true_peak_dbtp": -1.0}), -1.0).unwrap();
        check_ceiling(&json!({"true_peak_dbtp": null}), -1.0).unwrap();
    }
}
