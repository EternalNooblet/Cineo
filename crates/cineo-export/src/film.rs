//! Exact reference movie: one H.264/AAC MP4 from a resolved plan.
//!
//! Ported from `core/dashboard/timeline_export/render_film.py`. Frames and
//! source seeks are integer/rational; every segment is frame-counted and the
//! film fails closed when the decoded count differs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use image::{Rgba, RgbaImage};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::mix::{self, AUDIO_RATE};
use crate::model::{Plan, PlanClip, PlanTransition};
use crate::resolver::count_frames;
use crate::timebase::{ffmpeg_rate, ffmpeg_seconds, seconds, Rational};
use crate::ExportError;

pub const AUDIO_RATE_I: i64 = AUDIO_RATE;
const SEGMENT_CODEC: [&str; 8] = [
    "-c:v",
    "libx264",
    "-preset",
    "ultrafast",
    "-qp",
    "0",
    "-pix_fmt",
    "yuv420p",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quality {
    Review,
    Lossless,
    ProResProxy,
    ProResLt,
    ProRes422,
    ProRes422Hq,
    ProRes4444,
    ProRes4444Xq,
    DnxHrHqx,
}

impl Quality {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "review" => Self::Review,
            "lossless" => Self::Lossless,
            "prores_proxy" => Self::ProResProxy,
            "prores_lt" => Self::ProResLt,
            "prores_422" => Self::ProRes422,
            "prores_422hq" => Self::ProRes422Hq,
            "prores_4444" => Self::ProRes4444,
            "prores_4444xq" => Self::ProRes4444Xq,
            "dnxhr_hqx" => Self::DnxHrHqx,
            _ => return None,
        })
    }

    pub fn is_master(self) -> bool {
        !matches!(self, Self::Review | Self::Lossless)
    }

    pub fn suffix(self) -> &'static str {
        if self.is_master() {
            ".mov"
        } else {
            ".mp4"
        }
    }

    fn video_args(self) -> Vec<String> {
        let parts: Vec<&str> = match self {
            Self::Review => vec![
                "-c:v",
                "libx264",
                "-preset",
                "medium",
                "-crf",
                "18",
                "-pix_fmt",
                "yuv420p",
                "-profile:v",
                "high",
            ],
            Self::Lossless => vec![
                "-c:v", "libx264", "-preset", "veryfast", "-qp", "0", "-pix_fmt", "yuv420p",
            ],
            Self::ProResProxy => vec![
                "-c:v",
                "prores_ks",
                "-profile:v",
                "0",
                "-vendor",
                "apl0",
                "-pix_fmt",
                "yuv422p10le",
            ],
            Self::ProResLt => vec![
                "-c:v",
                "prores_ks",
                "-profile:v",
                "1",
                "-vendor",
                "apl0",
                "-pix_fmt",
                "yuv422p10le",
            ],
            Self::ProRes422 => vec![
                "-c:v",
                "prores_ks",
                "-profile:v",
                "2",
                "-vendor",
                "apl0",
                "-pix_fmt",
                "yuv422p10le",
            ],
            Self::ProRes422Hq => vec![
                "-c:v",
                "prores_ks",
                "-profile:v",
                "3",
                "-vendor",
                "apl0",
                "-pix_fmt",
                "yuv422p10le",
            ],
            Self::ProRes4444 => vec![
                "-c:v",
                "prores_ks",
                "-profile:v",
                "4",
                "-vendor",
                "apl0",
                "-pix_fmt",
                "yuv444p10le",
            ],
            Self::ProRes4444Xq => vec![
                "-c:v",
                "prores_ks",
                "-profile:v",
                "5",
                "-vendor",
                "apl0",
                "-pix_fmt",
                "yuv444p10le",
            ],
            Self::DnxHrHqx => vec![
                "-c:v",
                "dnxhd",
                "-profile:v",
                "dnxhr_hqx",
                "-pix_fmt",
                "yuv422p10le",
            ],
        };
        parts.into_iter().map(str::to_string).collect()
    }

    fn audio_args(self) -> Vec<String> {
        if self.is_master() {
            ["-c:a", "pcm_s24le"]
                .iter()
                .map(|v| v.to_string())
                .collect()
        } else {
            ["-c:a", "aac", "-b:a", "256k"]
                .iter()
                .map(|v| v.to_string())
                .collect()
        }
    }
}

#[derive(Debug)]
pub struct RenderResult {
    pub path: PathBuf,
    pub frames: i64,
    pub rate: Rational,
    pub width: i64,
    pub height: i64,
    pub sha256: String,
    pub bytes: u64,
    pub loudness: Option<Value>,
    pub master: Option<Value>,
}

fn fit_chain(width: i64, height: i64, pad: bool, fit: &str) -> String {
    match fit {
        "stretch" => format!("scale={width}:{height}:flags=lanczos:out_range=tv,setsar=1,format=yuv420p"),
        "fill" => format!(
            "scale={width}:{height}:force_original_aspect_ratio=increase:flags=lanczos:out_range=tv,crop={width}:{height}:(iw-ow)/2:(ih-oh)/2,setsar=1,format=yuv420p"
        ),
        _ => {
            let scale = format!(
                "scale={width}:{height}:force_original_aspect_ratio=decrease:force_divisible_by=2:flags=lanczos:out_range=tv"
            );
            let tail = if pad {
                format!(",pad={width}:{height}:(ow-iw)/2:(oh-ih)/2:color=black")
            } else {
                String::new()
            };
            format!("{scale}{tail},setsar=1,format=yuv420p")
        }
    }
}

/// `_picture_chain`: the fit chain of one clip: the cut's fit, or the clip's own frame
/// (lane w46-d, frame_chain.py) whose move is counted from record offset `first` of this
/// piece. A clip without `frame` gets exactly the cut-wide chain.
fn picture_chain(plan: &Plan, clip: &PlanClip, pad: bool, first: i64) -> String {
    let Some(frame) = clip.frame.as_ref() else {
        return fit_chain(plan.width, plan.height, pad, &plan.fit);
    };
    if !crate::frame_chain::moves(Some(frame)) {
        return fit_chain(
            plan.width,
            plan.height,
            pad,
            &crate::frame_chain::clip_fit(Some(frame), &plan.fit),
        );
    }
    let info = clip.info.as_ref().expect("framed clip has info");
    crate::frame_chain::chain_for(
        plan.width,
        plan.height,
        info.width,
        info.height,
        frame,
        &plan.fit,
        clip.frame_offset + first,
        clip.frame_whole.unwrap_or(clip.duration),
    )
}

fn clip_input(clip: &PlanClip, rate: Rational) -> Vec<String> {
    let info = clip.info.as_ref().expect("info");
    if info.is_still() {
        return vec![
            "-loop".to_string(),
            "1".to_string(),
            "-framerate".to_string(),
            ffmpeg_rate(rate),
            "-i".to_string(),
            info.path.to_string_lossy().to_string(),
        ];
    }
    let source_rate = clip.source_rate.expect("source rate");
    if info.vfr {
        return vec!["-i".to_string(), info.path.to_string_lossy().to_string()];
    }
    let seek = Rational::whole(clip.source_in)
        .minus(Rational::new(1, 2))
        .over(source_rate);
    let seek = if seek.num < 0 {
        Rational::whole(0)
    } else {
        seek
    };
    vec![
        "-ss".to_string(),
        ffmpeg_seconds(seek),
        "-i".to_string(),
        info.path.to_string_lossy().to_string(),
    ]
}

fn conform(clip: &PlanClip) -> String {
    let info = clip.info.as_ref().expect("info");
    if info.is_still() || !info.vfr || clip.source_rate.is_none() {
        return "setpts=PTS-STARTPTS".to_string();
    }
    format!(
        "select=gte(n\\,{}),setpts=N/({})/TB",
        clip.source_in,
        ffmpeg_rate(clip.source_rate.expect("rate"))
    )
}

fn segment_command(
    ffmpeg: &Path,
    clip: &PlanClip,
    plan: &Plan,
    out: &Path,
    pad: bool,
) -> Vec<String> {
    let rate = ffmpeg_rate(plan.rate);
    if clip.kind == "gap" || clip.info.is_none() || !clip.enabled {
        let mut command = vec![
            ffmpeg.to_string_lossy().to_string(),
            "-y".to_string(),
            "-f".to_string(),
            "lavfi".to_string(),
            "-i".to_string(),
            format!("color=black:s={}x{}:r={rate}", plan.width, plan.height),
            "-frames:v".to_string(),
            clip.duration.to_string(),
            "-vf".to_string(),
            "setsar=1,format=yuv420p".to_string(),
        ];
        command.extend(SEGMENT_CODEC.iter().map(|value| value.to_string()));
        command.extend(["-an".to_string(), out.to_string_lossy().to_string()]);
        return command;
    }
    if let Some(retime) = &clip.retime {
        if retime.freeze() {
            return freeze_command(ffmpeg, clip, plan, out, pad);
        }
        if retime.speed != Rational::whole(1) || retime.reverse {
            return retimed_command(ffmpeg, clip, plan, out, pad, 0, clip.duration);
        }
    }
    let mut chain = format!(
        "{},fps={rate},{}",
        conform(clip),
        picture_chain(plan, clip, pad, 0)
    );
    if !clip.source_rate.is_some_and(|rate| rate == plan.rate) && !clip.is_still() {
        chain.push_str(",setpts=PTS-STARTPTS");
    }
    let mut command = vec![ffmpeg.to_string_lossy().to_string(), "-y".to_string()];
    command.extend(clip_input(clip, plan.rate));
    command.extend([
        "-map".to_string(),
        "0:v:0".to_string(),
        "-vf".to_string(),
        chain,
        "-frames:v".to_string(),
        clip.duration.to_string(),
        "-fps_mode".to_string(),
        "cfr".to_string(),
        "-r".to_string(),
        rate,
    ]);
    command.extend(SEGMENT_CODEC.iter().map(|value| value.to_string()));
    command.extend(["-an".to_string(), out.to_string_lossy().to_string()]);
    command
}

fn freeze_command(
    ffmpeg: &Path,
    clip: &PlanClip,
    plan: &Plan,
    out: &Path,
    pad: bool,
) -> Vec<String> {
    let rate = ffmpeg_rate(plan.rate);
    let chain = format!(
        "trim=start_frame={}:end_frame={},setpts=PTS-STARTPTS,loop=loop={}:size=1:start=0,settb=expr={}/{},setpts=N,fps={rate},{}",
        clip.source_in,
        clip.source_in + 1,
        clip.duration.saturating_sub(1),
        plan.rate.den,
        plan.rate.num,
        picture_chain(plan, clip, pad, 0)
    );
    let info = clip.info.as_ref().expect("info");
    vec![
        ffmpeg.to_string_lossy().to_string(),
        "-y".to_string(),
        "-i".to_string(),
        info.path.to_string_lossy().to_string(),
        "-map".to_string(),
        "0:v:0".to_string(),
        "-vf".to_string(),
        chain,
        "-frames:v".to_string(),
        clip.duration.to_string(),
        "-fps_mode".to_string(),
        "cfr".to_string(),
        "-r".to_string(),
        rate,
        "-c:v".to_string(),
        "libx264".to_string(),
        "-preset".to_string(),
        "ultrafast".to_string(),
        "-qp".to_string(),
        "0".to_string(),
        "-pix_fmt".to_string(),
        "yuv420p".to_string(),
        "-an".to_string(),
        out.to_string_lossy().to_string(),
    ]
}

fn retimed_command(
    ffmpeg: &Path,
    clip: &PlanClip,
    plan: &Plan,
    out: &Path,
    pad: bool,
    first: i64,
    count: i64,
) -> Vec<String> {
    let rate = plan.rate;
    let retime = clip.retime.as_ref().expect("retime");
    let info = clip.info.as_ref().expect("info");
    let source_rate = clip.source_rate.expect("source rate");
    let frames = [
        clip.source_frame_at(first, rate),
        clip.source_frame_at(first + count - 1, rate),
    ];
    let (lo, hi) = (frames[0].min(frames[1]), frames[0].max(frames[1]));
    let seek = Rational::whole(lo)
        .minus(Rational::new(1, 2))
        .over(source_rate);
    let seek = if seek.num < 0 {
        Rational::whole(0)
    } else {
        seek
    };
    let fit = picture_chain(plan, clip, pad, first);
    let r = ffmpeg_rate(rate);
    let q = clip.step(rate);
    let (n, d) = (q.num, q.den);
    let base = Rational::whole(first).times(q).floor();
    let head = format!(
        "trim=end_frame={},setpts=PTS-STARTPTS,{}",
        hi - lo + 1,
        if retime.reverse { "reverse," } else { "" }
    );
    let chain = format!(
        "{head}settb=expr={}/{},setpts='max(0\\,floor(((N+{base})*{d}+{n}-1)/{n})-{first})',select='eq(floor(max({first}\\,floor(((n+{base})*{d}+{n}-1)/{n}))*{n}/{d})\\,n+{base})',fps={r},tpad=stop_mode=clone:stop={count}",
        rate.den, rate.num
    );
    vec![
        ffmpeg.to_string_lossy().to_string(),
        "-y".to_string(),
        "-ss".to_string(),
        ffmpeg_seconds(seek),
        "-i".to_string(),
        info.path.to_string_lossy().to_string(),
        "-map".to_string(),
        "0:v:0".to_string(),
        "-vf".to_string(),
        format!("{chain},{fit}"),
        "-frames:v".to_string(),
        count.to_string(),
        "-fps_mode".to_string(),
        "cfr".to_string(),
        "-r".to_string(),
        r,
        "-c:v".to_string(),
        "libx264".to_string(),
        "-preset".to_string(),
        "ultrafast".to_string(),
        "-qp".to_string(),
        "0".to_string(),
        "-pix_fmt".to_string(),
        "yuv420p".to_string(),
        "-an".to_string(),
        out.to_string_lossy().to_string(),
    ]
}

fn range_command(
    ffmpeg: &Path,
    clip: &PlanClip,
    plan: &Plan,
    out: &Path,
    first: i64,
    count: i64,
) -> Vec<String> {
    if first == 0 && count == clip.duration {
        return segment_command(ffmpeg, clip, plan, out, true);
    }
    // A piece keeps the whole clip's move (lane w46-d): its first frame is offset
    // `first` of the clip.
    if clip.kind == "gap" || clip.info.is_none() || !clip.enabled || clip.is_still() {
        let mut piece = clip.clone();
        piece.duration = count;
        piece.frame_offset = clip.frame_offset + first;
        piece.frame_whole = Some(clip.frame_whole.unwrap_or(clip.duration));
        return segment_command(ffmpeg, &piece, plan, out, true);
    }
    if let Some(retime) = &clip.retime {
        if retime.freeze() {
            let mut piece = clip.clone();
            piece.duration = count;
            piece.frame_offset = clip.frame_offset + first;
            piece.frame_whole = Some(clip.frame_whole.unwrap_or(clip.duration));
            return freeze_command(ffmpeg, &piece, plan, out, true);
        }
        if retime.speed != Rational::whole(1) || retime.reverse {
            return retimed_command(ffmpeg, clip, plan, out, true, first, count);
        }
    }
    let mut piece = clip.clone();
    piece.source_in = clip.source_frame_at(first, plan.rate);
    piece.duration = count;
    piece.frame_offset = clip.frame_offset + first;
    piece.frame_whole = Some(clip.frame_whole.unwrap_or(clip.duration));
    segment_command(ffmpeg, &piece, plan, out, true)
}

fn transition_command(
    ffmpeg: &Path,
    kind: &str,
    a: &Path,
    b: &Path,
    duration: i64,
    rate: Rational,
    out: &Path,
) -> Vec<String> {
    let weight = format!("((round(T*{}/{})+1)/{})", rate.num, rate.den, duration + 1);
    let blend = if kind == "dissolve" {
        format!("blend=all_expr='A*(1-{weight})+B*{weight}'")
    } else {
        let colour = if kind == "dip_white" {
            [235, 128, 128]
        } else {
            [16, 128, 128]
        };
        format!(
            "blend=c0_expr='if(lte({weight}\\,0.5)\\,A*(1-2*{weight})+{}*2*{weight}\\,{}*(2-2*{weight})+B*(2*{weight}-1))':c1_expr='if(lte({weight}\\,0.5)\\,A*(1-2*{weight})+128*2*{weight}\\,128*(2-2*{weight})+B*(2*{weight}-1))':c2_expr='if(lte({weight}\\,0.5)\\,A*(1-2*{weight})+128*2*{weight}\\,128*(2-2*{weight})+B*(2*{weight}-1))'",
            colour[0], colour[0]
        )
    };
    vec![
        ffmpeg.to_string_lossy().to_string(),
        "-y".to_string(),
        "-i".to_string(),
        a.to_string_lossy().to_string(),
        "-i".to_string(),
        b.to_string_lossy().to_string(),
        "-filter_complex".to_string(),
        format!("[0:v:0]setpts=PTS-STARTPTS[a];[1:v:0]setpts=PTS-STARTPTS[b];[a][b]{blend},format=yuv420p[v]"),
        "-map".to_string(),
        "[v]".to_string(),
        "-frames:v".to_string(),
        duration.to_string(),
        "-fps_mode".to_string(),
        "cfr".to_string(),
        "-r".to_string(),
        ffmpeg_rate(rate),
        "-c:v".to_string(),
        "libx264".to_string(),
        "-preset".to_string(),
        "ultrafast".to_string(),
        "-qp".to_string(),
        "0".to_string(),
        "-pix_fmt".to_string(),
        "yuv420p".to_string(),
        "-an".to_string(),
        out.to_string_lossy().to_string(),
    ]
}

fn record_window(start: i64, length: i64, rate: Rational) -> String {
    let lo = Rational::new(2 * start - 1, 2).over(rate);
    let hi = Rational::new(2 * (start + length) - 1, 2).over(rate);
    format!("gte(t,{})*lt(t,{})", ffmpeg_seconds(lo), ffmpeg_seconds(hi))
}

fn audio_chain(
    index: usize,
    start: i64,
    length: i64,
    delay: i64,
    gain_db: f64,
    label: &str,
    tempo: Rational,
) -> String {
    let gain = if gain_db == 0.0 {
        String::new()
    } else {
        format!(",volume={gain_db}dB")
    };
    let tempo = if tempo == Rational::whole(1) {
        String::new()
    } else {
        format!(
            ",atempo={:.12},apad=whole_len={length},atrim=end_sample={length},asetpts=N/SR/TB",
            tempo.as_f64()
        )
    };
    format!(
        "[{index}:a:0]aresample={AUDIO_RATE},aformat=sample_fmts=fltp:channel_layouts=stereo,atrim=start_sample={start}:end_sample={}{tempo}{gain},adelay=delays={delay}S:all=1[{label}]",
        start + mix::source_samples(length, Rational::whole(1))
    )
}

pub fn run_ffmpeg(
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
        if started.elapsed() > Duration::from_secs(6 * 3600) {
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

fn total_samples(frames: i64, rate: Rational) -> i64 {
    mix::samples(frames, rate)
}

fn frame_count(
    ffprobe: &Path,
    path: &Path,
    cancel: Option<&dyn Fn() -> bool>,
) -> Result<i64, ExportError> {
    count_frames(ffprobe, path, cancel)
}

/// ffmpeg inputs for one RGBA picture stream of the whole film: a concat
/// list with ONE entry per film frame (the state's PNG, or a transparent PNG
/// where no subtitle shows) and no durations, so frame n of the stream is
/// entry n; the input rate `-r` stamps entry n at n / rate where it is read
/// (a frame counter inside the filter graph restarts when ffmpeg
/// re-initialises it, and the cues would land on wrong frames). `None` when
/// the cut has no subtitle state. Ported from `subtitle_raster.burn_inputs`.
fn burn_inputs(
    entry: &Value,
    width: i64,
    height: i64,
    total: i64,
    rate: Rational,
    folder: &Path,
) -> Result<Option<Vec<String>>, ExportError> {
    let track = entry.get("track").cloned().unwrap_or(Value::Null);
    let cues: Vec<Value> = entry
        .get("cues")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let by_id: HashMap<&str, &Value> = cues
        .iter()
        .filter_map(|cue| {
            cue.get("id")
                .and_then(Value::as_str)
                .map(|id| (id, cue))
        })
        .collect();
    let all_states = cineo_subtitles::states(entry);
    let states: Vec<&Value> = all_states
        .iter()
        .filter(|state| {
            state
                .get("start")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                < total
        })
        .collect();
    if states.is_empty() {
        return Ok(None);
    }
    std::fs::create_dir_all(folder)
        .map_err(|_| ExportError::new("render_failed", "The subtitle folder could not be made."))?;
    let blank = folder.join("blank.png");
    if !blank.is_file() {
        let image = RgbaImage::from_pixel(
            width.max(1) as u32,
            height.max(1) as u32,
            Rgba([0, 0, 0, 0]),
        );
        let mut cursor = std::io::Cursor::new(Vec::new());
        let _ = image.write_to(&mut cursor, image::ImageFormat::Png);
        std::fs::write(&blank, cursor.into_inner())
            .map_err(|_| ExportError::new("render_failed", "A subtitle picture could not be written."))?;
    }
    let mut shown: Vec<String> = vec!["blank.png".to_string(); total.max(0) as usize];
    for (number, state) in states.iter().enumerate() {
        let start = state.get("start").and_then(Value::as_i64).unwrap_or(0).max(0);
        let end = state.get("end").and_then(Value::as_i64).unwrap_or(0);
        let cue_id = state.get("cue").and_then(Value::as_str).unwrap_or("");
        let Some(cue) = by_id.get(cue_id) else {
            continue;
        };
        let active = state
            .get("active")
            .and_then(Value::as_i64);
        let png = cineo_subtitles::raster::png(
            &track,
            cue,
            active,
            width.max(1) as u32,
            height.max(1) as u32,
        );
        let name = format!("st{number}.png");
        std::fs::write(folder.join(&name), png).map_err(|_| {
            ExportError::new("render_failed", "A subtitle picture could not be written.")
        })?;
        for frame in start..end.min(total).max(start) {
            if (frame as usize) < shown.len() {
                shown[frame as usize] = name.clone();
            }
        }
    }
    let mut lines = vec!["ffconcat version 1.0".to_string()];
    lines.extend(shown.iter().map(|name| format!("file '{name}'")));
    let listing = folder.join("burn.ffconcat");
    std::fs::write(&listing, lines.join("\n") + "\n").map_err(|_| {
        ExportError::new("render_failed", "The subtitle frame list could not be written.")
    })?;
    Ok(Some(vec![
        "-r".to_string(),
        ffmpeg_rate(rate),
        "-f".to_string(),
        "concat".to_string(),
        "-safe".to_string(),
        "0".to_string(),
        "-i".to_string(),
        listing.to_string_lossy().to_string(),
    ]))
}

/// The burn stream as one picture per film frame in a time base of exactly
/// one frame, converted to the film's own 4:2:0. Ported from
/// `subtitle_raster.burn_filter` + `to_film_yuv`.
fn burn_filter(index: usize, rate: Rational) -> String {
    format!(
        "[{index}:v:0]format=rgba,scale=out_color_matrix=bt709:out_range=tv:flags=bilinear+accurate_rnd+full_chroma_int,format=yuva420p,settb={}/{},setpts=round(PTS),fps={}/{}[subs]",
        rate.den,
        rate.num,
        rate.num,
        rate.den
    )
}

#[allow(clippy::too_many_arguments)]
pub fn render_film(
    plan: &Plan,
    out_path: &Path,
    ffmpeg: &Path,
    ffprobe: &Path,
    quality: Quality,
    work_dir: &Path,
    cancel: Option<&dyn Fn() -> bool>,
    delivery: Option<mix::Delivery>,
    audio_dir: Option<&Path>,
    subtitles: Option<&Value>,
    music_dry: bool,
) -> Result<RenderResult, ExportError> {
    std::fs::create_dir_all(work_dir).map_err(|_| {
        ExportError::new("render_failed", "The render work folder could not be made.")
    })?;
    let total = plan.total_frames();
    if total <= 0 {
        return Err(ExportError::new(
            "invalid_timeline",
            "The storyline is empty.",
        ));
    }
    let mut segments: Vec<PathBuf> = Vec::new();
    let clips: std::collections::BTreeMap<&str, &PlanClip> = plan
        .storyline
        .iter()
        .map(|clip| (clip.id.as_str(), clip))
        .collect();
    let by_left: std::collections::BTreeMap<&str, &PlanTransition> = plan
        .transitions
        .iter()
        .map(|transition| (transition.left.as_str(), transition))
        .collect();
    let by_right: std::collections::BTreeMap<&str, &PlanTransition> = plan
        .transitions
        .iter()
        .map(|transition| (transition.right.as_str(), transition))
        .collect();
    let mut index = 0_usize;
    for clip in &plan.storyline {
        let first = by_right
            .get(clip.id.as_str())
            .map_or(0, |transition| transition.after);
        let last = clip.duration
            - by_left
                .get(clip.id.as_str())
                .map_or(0, |transition| transition.before);
        if last > first {
            let segment = work_dir.join(format!("s{index:04}.mkv"));
            run_ffmpeg(
                &range_command(ffmpeg, clip, plan, &segment, first, last - first),
                cancel,
                &format!("Segment {}", clip.id),
            )?;
            let got = frame_count(ffprobe, &segment, cancel)?;
            if got != last - first {
                return Err(ExportError::new(
                    "render_mismatch",
                    &format!(
                        "Segment {} has {got} frames, expected {}.",
                        clip.id,
                        last - first
                    ),
                ));
            }
            segments.push(segment);
            index += 1;
        }
        if let Some(transition) = by_left.get(clip.id.as_str()) {
            let left = clips[transition.left.as_str()];
            let right = clips[transition.right.as_str()];
            let a = work_dir.join(format!("s{index:04}a.mkv"));
            let b = work_dir.join(format!("s{index:04}b.mkv"));
            let segment = work_dir.join(format!("s{index:04}.mkv"));
            run_ffmpeg(
                &range_command(
                    ffmpeg,
                    left,
                    plan,
                    &a,
                    left.duration - transition.before,
                    transition.duration(),
                ),
                cancel,
                &format!("Transition {} out of {}", transition.id, left.id),
            )?;
            run_ffmpeg(
                &range_command(
                    ffmpeg,
                    right,
                    plan,
                    &b,
                    -transition.before,
                    transition.duration(),
                ),
                cancel,
                &format!("Transition {} into {}", transition.id, right.id),
            )?;
            run_ffmpeg(
                &transition_command(
                    ffmpeg,
                    &transition.kind,
                    &a,
                    &b,
                    transition.duration(),
                    plan.rate,
                    &segment,
                ),
                cancel,
                &format!("Transition {}", transition.id),
            )?;
            let got = frame_count(ffprobe, &segment, cancel)?;
            if got != transition.duration() {
                return Err(ExportError::new(
                    "render_mismatch",
                    &format!(
                        "Transition {} has {got} frames, expected {}.",
                        transition.id,
                        transition.duration()
                    ),
                ));
            }
            segments.push(segment);
            index += 1;
        }
    }
    let mut overlay_files: Vec<(&PlanClip, PathBuf, i64)> = Vec::new();
    if plan.overlay_enabled {
        for (number, clip) in plan.overlays.iter().enumerate() {
            if !clip.enabled || clip.record_start >= total {
                continue;
            }
            let length = clip.duration.min(total - clip.record_start);
            let mut command =
                segment_command(ffmpeg, clip, plan, &work_dir.join("overlay.mkv"), false);
            if let Some(position) = command.iter().position(|part| part == "-frames:v") {
                command[position + 1] = length.to_string();
            }
            let segment = work_dir.join(format!("o{number:04}.mkv"));
            let last = command.pop().expect("output");
            command.push(segment.to_string_lossy().to_string());
            let _ = last;
            run_ffmpeg(&command, cancel, &format!("Overlay {}", clip.id))?;
            overlay_files.push((clip, segment, length));
        }
    }
    let concat = work_dir.join("concat.txt");
    let text = segments
        .iter()
        .map(|segment| {
            format!(
                "file '{}'\n",
                segment
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_default()
            )
        })
        .collect::<String>();
    std::fs::write(&concat, text)
        .map_err(|_| ExportError::new("render_failed", "The segment list could not be written."))?;
    let mut inputs: Vec<String> = vec![
        "-f".to_string(),
        "concat".to_string(),
        "-safe".to_string(),
        "0".to_string(),
        "-i".to_string(),
        concat.to_string_lossy().to_string(),
    ];
    let mut graph: Vec<String> = Vec::new();
    let mut video = "0:v:0".to_string();
    let mut next_index = 1_usize;
    for (number, (clip, segment, length)) in overlay_files.iter().enumerate() {
        inputs.push("-i".to_string());
        inputs.push(segment.to_string_lossy().to_string());
        let offset = ffmpeg_seconds(seconds(clip.record_start, plan.rate));
        graph.push(format!(
            "[{next_index}:v:0]setpts=PTS+{offset}/TB[ov{number}]"
        ));
        let out_label = format!("v{number}");
        graph.push(format!(
            "[{video}][ov{number}]overlay=x=(W-w)/2:y=(H-h)/2:eof_action=repeat:format=yuv420,enable='{}'[{out_label}]",
            record_window(clip.record_start, *length, plan.rate)
        ));
        video = out_label;
        next_index += 1;
    }
    if let Some(entry) = subtitles {
        // Lane w23-subs (CUT-011, Resolve "Burn into video"): one RGBA stream
        // of the subtitle states, each held for its exact frames, laid over the
        // picture before the colour tag; frames without a subtitle stay
        // bit-identical.
        if let Some(burn) = burn_inputs(
            entry,
            plan.width,
            plan.height,
            total,
            plan.rate,
            &work_dir.join("subtitles"),
        )? {
            let index = next_index;
            next_index += 1;
            inputs.extend(burn);
            graph.push(burn_filter(index, plan.rate));
            graph.push(format!(
                "[{video}][subs]overlay=x=0:y=0:eof_action=pass:format=yuv420[vsubs]"
            ));
            video = "vsubs".to_string();
        }
    }
    let total_samples = total_samples(total, plan.rate);
    let mut mixed = None;
    let mut loudness = None;
    if !plan.sound_tracks.is_empty() {
        let work_audio = work_dir.join("audio");
        let mix_folder = audio_dir.unwrap_or(&work_audio);
        let result = mix::render_mix(
            plan,
            mix_folder,
            ffmpeg,
            cancel,
            delivery.unwrap_or_default(),
            music_dry,
        )?;
        let mix_path = result.files[0].1.clone();
        inputs.push("-i".to_string());
        inputs.push(mix_path.to_string_lossy().to_string());
        let mut chain = format!("[{next_index}:a:0]asetpts=N/SR/TB");
        if let Some(measured) = &result.loudnorm {
            let target_lufs = result.target_lufs.unwrap_or(mix::TARGET_LUFS);
            let true_peak = result.ceiling_dbtp - mix::CEILING_MARGIN;
            chain.push_str(&format!(
                ",{},aresample={AUDIO_RATE}",
                mix::loudnorm_filter(measured, target_lufs, true_peak, result.lra_lu)
            ));
        } else if result.gain_db != 0.0 {
            chain.push_str(&format!(",volume={}dB", result.gain_db));
        }
        graph.push(format!(
            "{chain},apad=whole_len={total_samples},atrim=end_sample={total_samples},asetpts=N/SR/TB[aout]"
        ));
        next_index += 1;
        mixed = Some(result);
    } else {
        let mut audio_labels: Vec<String> = Vec::new();
        if let Some(music) = &plan.music {
            let length = music.duration.min(total - music.record_start);
            inputs.push("-i".to_string());
            inputs.push(music.info.path.to_string_lossy().to_string());
            graph.push(audio_chain(
                next_index,
                mix::samples(music.source_in, plan.rate),
                mix::samples(length, plan.rate),
                mix::samples(music.record_start, plan.rate),
                music.gain_db,
                "music",
                Rational::whole(1),
            ));
            audio_labels.push("music".to_string());
            next_index += 1;
        }
        for clip in plan.storyline.iter().chain(plan.overlays.iter()) {
            if !(clip.kind == "clip"
                && clip.enabled
                && clip.audio
                && clip.info.is_some()
                && clip.source_rate.is_some())
            {
                continue;
            }
            let length = clip.duration.min(total - clip.record_start);
            let start = Rational::whole(clip.source_in)
                .over(clip.source_rate.expect("rate"))
                .times(Rational::whole(AUDIO_RATE))
                .round();
            inputs.push("-i".to_string());
            inputs.push(
                clip.info
                    .as_ref()
                    .expect("info")
                    .path
                    .to_string_lossy()
                    .to_string(),
            );
            let label = format!("ca{}", audio_labels.len());
            graph.push(audio_chain(
                next_index,
                start,
                mix::samples(length, plan.rate),
                mix::samples(clip.record_start, plan.rate),
                0.0,
                &label,
                clip.retime
                    .as_ref()
                    .map(|retime| retime.speed)
                    .unwrap_or(Rational::whole(1)),
            ));
            audio_labels.push(label);
            next_index += 1;
        }
        if audio_labels.is_empty() {
            inputs.push("-f".to_string());
            inputs.push("lavfi".to_string());
            inputs.push("-i".to_string());
            inputs.push(format!("anullsrc=r={AUDIO_RATE}:cl=stereo"));
            graph.push(format!(
                "[{next_index}:a:0]atrim=end_sample={total_samples},asetpts=N/SR/TB[aout]"
            ));
        } else {
            graph.push(format!(
                "{}amix=inputs={}:normalize=0:duration=longest,apad=whole_len={total_samples},atrim=end_sample={total_samples},asetpts=N/SR/TB[aout]",
                audio_labels
                    .iter()
                    .map(|label| format!("[{label}]"))
                    .collect::<String>(),
                audio_labels.len()
            ));
        }
    }
    graph.push(format!("[{video}]format=yuv420p[vout]"));
    let _ = next_index;
    let temp = out_path.with_file_name(format!(
        ".{}.{}{}",
        out_path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("film"),
        uuid::Uuid::new_v4().simple(),
        quality.suffix()
    ));
    let mut command = vec![ffmpeg.to_string_lossy().to_string(), "-y".to_string()];
    command.extend(inputs);
    command.push("-filter_complex".to_string());
    command.push(graph.join(";"));
    command.extend([
        "-map".to_string(),
        "[vout]".to_string(),
        "-map".to_string(),
        "[aout]".to_string(),
        "-frames:v".to_string(),
        total.to_string(),
    ]);
    command.extend(quality.video_args());
    command.extend(["-r".to_string(), ffmpeg_rate(plan.rate)]);
    command.extend(quality.audio_args());
    command.extend([
        "-ar".to_string(),
        AUDIO_RATE.to_string(),
        "-ac".to_string(),
        "2".to_string(),
        "-movflags".to_string(),
        "+faststart".to_string(),
        "-map_metadata".to_string(),
        "-1".to_string(),
        "-metadata".to_string(),
        format!("title={}", plan.name),
        "-metadata".to_string(),
        "comment=studio.timeline-render/1".to_string(),
        temp.to_string_lossy().to_string(),
    ]);
    run_ffmpeg(&command, cancel, "Film")?;
    let measured = frame_count(ffprobe, &temp, cancel)?;
    if measured != total {
        let _ = std::fs::remove_file(&temp);
        return Err(ExportError::new(
            "render_mismatch",
            &format!("The film has {measured} frames, the storyline {total}."),
        ));
    }
    let normalised = temp.with_file_name(format!(
        ".{}.loud{}",
        temp.file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("film"),
        quality.suffix()
    ));
    let mut published = temp.clone();
    if let Some(result) = &mixed {
        let applied = if result.loudnorm.is_some() {
            Some("loudnorm two-pass".to_string())
        } else if result.gain_db != 0.0 {
            Some(format!("gain {:+} dB (true-peak ceiling)", result.gain_db))
        } else {
            None
        };
        let after = if result.loudnorm.is_some() || delivery.is_some() {
            Some(mix::measure(ffmpeg, &temp)?)
        } else {
            None
        };
        if let Some(after) = &after {
            mix::check_ceiling(after, result.ceiling_dbtp)?;
        }
        loudness = Some(mix::report(result, after, applied.as_deref()));
        if let Some(object) = loudness.as_mut().and_then(Value::as_object_mut) {
            // The stems travel with the loudness report so the package can
            // publish them as `audio:<name>` files (the mix's own files).
            object.insert(
                "stems".to_string(),
                Value::Array(
                    result
                        .files
                        .iter()
                        .map(|(name, path)| json!([name, path.to_string_lossy()]))
                        .collect(),
                ),
            );
        }
    } else if let Some(settings) = delivery {
        let outcome = mix::normalise_file(
            ffmpeg,
            &temp,
            &normalised,
            settings,
            &quality.audio_args(),
            total_samples,
            cancel,
        )?;
        if outcome.written {
            published = normalised.clone();
        }
        let after = mix::measure(ffmpeg, &published)?;
        if let Err(error) = mix::check_ceiling(&after, settings.ceiling_dbtp) {
            let _ = std::fs::remove_file(&temp);
            let _ = std::fs::remove_file(&normalised);
            return Err(error);
        }
        loudness = Some(json!({
            "target": {"integrated_lufs": settings.target_lufs, "true_peak_dbtp": settings.ceiling_dbtp},
            "before": outcome.before,
            "after": after,
            "normalization": outcome.normalization,
            "lra_target_lu": settings.lra_lu,
            "warnings": outcome.warning.into_iter().collect::<Vec<_>>()
        }));
    }
    std::fs::rename(&published, out_path).map_err(|_| {
        let _ = std::fs::remove_file(&temp);
        let _ = std::fs::remove_file(&normalised);
        ExportError::new("render_failed", "The film could not be put in place.")
    })?;
    if published != temp {
        let _ = std::fs::remove_file(&temp);
    }
    let mut digest = Sha256::new();
    {
        let mut file = std::fs::File::open(out_path)
            .map_err(|_| ExportError::new("render_failed", "The film could not be read back."))?;
        std::io::copy(&mut file, &mut digest)
            .map_err(|_| ExportError::new("render_failed", "The film could not be read back."))?;
    }
    let bytes = std::fs::metadata(out_path)
        .map(|meta| meta.len())
        .unwrap_or(0);
    let master = quality.is_master().then(|| {
        json!({
            "codec": if quality == Quality::DnxHrHqx { "dnxhd" } else { "prores" },
            "frames": measured,
            "duration_seconds": (total as f64 / plan.rate.as_f64() * 1_000_000.0).round() / 1_000_000.0,
            "audio": {"codec": "pcm_s24le", "sample_rate": AUDIO_RATE, "channels": 2, "samples": total_samples}
        })
    });
    Ok(RenderResult {
        path: out_path.to_path_buf(),
        frames: total,
        rate: plan.rate,
        width: plan.width,
        height: plan.height,
        sha256: hex::encode(digest.finalize()),
        bytes,
        loudness,
        master,
    })
}

/// Manifest rows: clip -> source ref, source in/out frames, record in/out.
pub fn clip_table(plan: &Plan) -> Vec<Value> {
    let mut rows = Vec::new();
    for clip in plan.storyline.iter().chain(plan.overlays.iter()) {
        let mut row = json!({
            "id": clip.id,
            "track": clip.track,
            "type": clip.kind,
            "record_in": clip.record_start,
            "record_out": clip.record_end(),
            "duration_frames": clip.duration,
            "enabled": clip.enabled
        });
        if clip.kind == "clip" {
            if let Some(info) = &clip.info {
                row["source"] = clip.source.clone().unwrap_or(Value::Null);
                row["still"] = Value::Bool(info.is_still());
                row["source_in"] = if info.is_still() {
                    Value::Null
                } else {
                    Value::from(clip.source_in)
                };
                row["source_out"] = if info.is_still() {
                    Value::Null
                } else {
                    Value::from(clip.source_in + clip.source_frames_used(plan.rate, None))
                };
                row["source_rate"] = clip
                    .source_rate
                    .map(Rational::to_value)
                    .unwrap_or(Value::Null);
                row["source_frames"] = info.frames.map(Value::from).unwrap_or(Value::Null);
                row["audio"] = Value::String(if clip.audio { "on" } else { "off" }.to_string());
                row["file_name"] = Value::String(
                    info.path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("")
                        .to_string(),
                );
            }
            if let Some(retime) = &clip.retime {
                row["retime"] = json!({
                    "speed": retime.speed.to_value(),
                    "reverse": retime.reverse,
                    "sampling": retime.sampling,
                    "freeze": retime.freeze()
                });
            }
        }
        rows.push(row);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> Value {
        json!({
            "track": {"style": {"preset": "classic"}},
            "cues": [
                {"id": "st-1", "start": 0, "end": 4, "text": "One"},
                {"id": "st-2", "start": 6, "end": 8, "text": "Two"}
            ]
        })
    }

    #[test]
    fn burn_inputs_lists_one_frame_per_film_frame() {
        let folder = std::env::temp_dir().join(format!("cineo-burn-{}", uuid::Uuid::new_v4()));
        let rate = Rational::new(24, 1);
        let inputs = burn_inputs(&entry(), 64, 64, 10, rate, &folder).expect("burn inputs");
        let inputs = inputs.expect("states exist");
        assert_eq!(inputs[0], "-r");
        assert_eq!(inputs[1], "24/1");
        assert!(inputs.windows(4).any(|w| w == ["-f", "concat", "-safe", "0"]));
        assert!(inputs.windows(2).any(|w| w[0] == "-i" && std::path::Path::new(&w[1]).exists()));
        let listing = std::path::Path::new(inputs.last().expect("listing path"));
        let lines: Vec<String> = std::fs::read_to_string(listing)
            .expect("listing")
            .lines()
            .map(|line| line.to_string())
            .collect();
        assert_eq!(lines[0], "ffconcat version 1.0");
        assert_eq!(lines.len(), 11);
        // Frames 0..4 show st0, 4..6 the blank, 6..8 st1, 8..10 the blank.
        assert_eq!(lines[1], "file 'st0.png'");
        assert_eq!(lines[4], "file 'st0.png'");
        assert_eq!(lines[5], "file 'blank.png'");
        assert_eq!(lines[7], "file 'st1.png'");
        assert_eq!(lines[9], "file 'blank.png'");
        assert!(folder.join("blank.png").is_file());
        assert!(folder.join("st0.png").is_file());
        assert!(folder.join("st1.png").is_file());
        std::fs::remove_dir_all(&folder).ok();
    }

    #[test]
    fn burn_inputs_without_states_is_no_input() {
        let folder = std::env::temp_dir().join(format!("cineo-burn-{}", uuid::Uuid::new_v4()));
        let empty = json!({"track": {"style": {}}, "cues": []});
        assert!(burn_inputs(&empty, 64, 64, 10, Rational::new(24, 1), &folder)
            .expect("ok")
            .is_none());
        // Cues entirely past the end leave nothing to burn either.
        let past = json!({
            "track": {"style": {}},
            "cues": [{"id": "st-1", "start": 40, "end": 50, "text": "Later"}]
        });
        assert!(burn_inputs(&past, 64, 64, 10, Rational::new(24, 1), &folder)
            .expect("ok")
            .is_none());
        std::fs::remove_dir_all(&folder).ok();
    }

    #[test]
    fn burn_filter_restamps_the_stream_to_the_film_rate() {
        let filter = burn_filter(3, Rational::new(30000, 1001));
        assert!(filter.starts_with("[3:v:0]"));
        assert!(filter.contains("format=rgba"));
        assert!(filter.contains("out_color_matrix=bt709"));
        assert!(filter.contains("settb=1001/30000"));
        assert!(filter.contains("setpts=round(PTS)"));
        assert!(filter.contains("fps=30000/1001"));
        assert!(filter.ends_with("[subs]"));
    }
}
