//! The sound mix of a cut with sound tracks A1-A3: stems and mix.wav.
//!
//! Ported from `core/dashboard/timeline_export/render_mix.py`, without the
//! two-pass loudnorm stage (reported as an engine gap by the route).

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
pub const CEILING_MARGIN: f64 = 0.5;
pub const DEFAULT_LRA: f64 = 11.0;
pub const ROLES: [&str; 3] = ["dialogue", "music", "effects"];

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
    pub warnings: Vec<String>,
    pub target_lufs: Option<f64>,
    pub ceiling_dbtp: f64,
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

fn quiet_run(args: &[String], cancel: Option<&dyn Fn() -> bool>) -> Result<(), ExportError> {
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
                    "The sound mix could not be written.",
                    json!({"stderr": text.lines().rev().take(4).collect::<Vec<_>>()}),
                ));
            }
            Ok(None) => {}
            Err(_) => {
                return Err(ExportError::new(
                    "render_failed",
                    "The sound mix could not be written.",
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
                "The sound mix took too long.",
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// mix.wav + dialogue/music/effects.wav in `folder` (48 kHz, 24-bit).
pub fn render_mix(
    plan: &Plan,
    folder: &Path,
    ffmpeg: &Path,
    cancel: Option<&dyn Fn() -> bool>,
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
    }
    let silent_index = count;
    inputs.push("-f".to_string());
    inputs.push("lavfi".to_string());
    inputs.push("-i".to_string());
    inputs.push(format!("anullsrc=r={AUDIO_RATE}:cl=stereo"));
    let empty: Vec<&str> = ROLES
        .iter()
        .copied()
        .filter(|role| by_role.get(*role).is_some_and(Vec::is_empty))
        .collect();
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
    let names = ["mix", "dialogue", "music", "effects"];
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
    quiet_run(&command, cancel)?;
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
    Ok(MixResult {
        files,
        loudness_before: before,
        warnings,
        target_lufs: Some(TARGET_LUFS),
        ceiling_dbtp: TARGET_TP,
    })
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
        "lra_target_lu": DEFAULT_LRA,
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
