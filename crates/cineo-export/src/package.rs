//! Write one export package (film | fcpxml | fcp7 | edl | otio) atomically,
//! ported from `core/dashboard/timeline_export/export_package.py`.
//!
//! Everything is built in `.<name>.partial-<hex>` next to the final folder and
//! only renamed into place when the package is written. The Rust port writes
//! EDL/OTIO/FCPXML/FCP7 and a manifest; the deep XML verifiers of the Python
//! reference are not ported (reported as an engine gap).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::model::{Plan, PlanClip};
use crate::timebase::{timecode, Rational};
use crate::ExportError;

pub const MANIFEST_SCHEMA: &str = "studio.timeline-export/1";
pub const KINDS: [&str; 5] = ["film", "fcpxml", "fcp7", "edl", "otio"];

#[derive(Debug)]
pub struct ExportResult {
    pub folder: PathBuf,
    pub manifest: Value,
}

pub fn safe_name(text: &str, fallback: &str) -> String {
    let mut cleaned = String::new();
    let mut last_dash = false;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            cleaned.push(ch);
            last_dash = ch == '-';
        } else if !last_dash {
            cleaned.push('-');
            last_dash = true;
        }
    }
    let cleaned = cleaned.trim_matches(|ch| matches!(ch, '-' | '.' | '_'));
    let cleaned: String = cleaned.chars().take(60).collect();
    if cleaned.is_empty() {
        fallback.to_string()
    } else {
        cleaned
    }
}

pub fn sha256(path: &Path) -> String {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    if let Ok(mut file) = std::fs::File::open(path) {
        let _ = std::io::copy(&mut file, &mut digest);
    }
    hex::encode(digest.finalize())
}

fn sha8(text: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(text.as_bytes()))[..8].to_string()
}

fn remux_video_only(
    plan: &Plan,
    media_dir: &Path,
    ffmpeg: &Path,
    ffprobe: &Path,
    cancel: Option<&dyn Fn() -> bool>,
) -> Result<HashMap<String, PathBuf>, ExportError> {
    std::fs::create_dir_all(media_dir)
        .map_err(|_| ExportError::new("export_failed", "The media folder could not be made."))?;
    let mut remuxes = HashMap::new();
    for clip in plan.storyline.iter().chain(plan.overlays.iter()) {
        let Some(info) = &clip.info else {
            continue;
        };
        if clip.kind != "clip" || info.is_still() {
            continue;
        }
        let reference = clip
            .source
            .as_ref()
            .and_then(|source| source.get("ref"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if remuxes.contains_key(reference) {
            continue;
        }
        let target = media_dir.join(format!(
            "{:03}-{}-{}.mp4",
            remuxes.len() + 1,
            safe_name(
                info.path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or("clip"),
                "clip"
            ),
            sha8(reference)
        ));
        let mut command = vec![
            ffmpeg.to_string_lossy().to_string(),
            "-y".to_string(),
            "-i".to_string(),
            info.path.to_string_lossy().to_string(),
            "-map".to_string(),
            "0:v:0".to_string(),
        ];
        if info.vfr {
            command.extend([
                "-vf".to_string(),
                format!(
                    "setpts=N/({})/TB",
                    crate::timebase::ffmpeg_rate(info.rate.unwrap_or(plan.rate))
                ),
                "-fps_mode".to_string(),
                "cfr".to_string(),
                "-r".to_string(),
                crate::timebase::ffmpeg_rate(info.rate.unwrap_or(plan.rate)),
                "-c:v".to_string(),
                "libx264".to_string(),
                "-preset".to_string(),
                "medium".to_string(),
                "-crf".to_string(),
                "10".to_string(),
                "-pix_fmt".to_string(),
                "yuv420p".to_string(),
            ]);
        } else {
            command.extend(["-c:v".to_string(), "copy".to_string()]);
        }
        command.extend([
            "-an".to_string(),
            "-movflags".to_string(),
            "+faststart".to_string(),
            "-map_metadata".to_string(),
            "-1".to_string(),
            target.to_string_lossy().to_string(),
        ]);
        crate::film::run_ffmpeg(&command, cancel, &format!("Remux {}", info.path.display()))?;
        let frames = crate::resolver::count_frames(ffprobe, &target, cancel)?;
        if Some(frames) != info.frames {
            return Err(ExportError::new(
                "remux_mismatch",
                &format!(
                    "The remux of {} has {frames} frames, the source {:?}.",
                    info.path.display(),
                    info.frames
                ),
            ));
        }
        remuxes.insert(reference.to_string(), target);
    }
    Ok(remuxes)
}

fn still_name(index: usize, path: &Path, reference: &str) -> String {
    let suffix = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extension.to_ascii_lowercase())
        .unwrap_or_else(|| "png".to_string());
    format!(
        "{:03}-{}-{}-still.{suffix}",
        index,
        safe_name(
            path.file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("still"),
            "still"
        ),
        sha8(reference)
    )
}

fn copy_stills(
    plan: &Plan,
    media_dir: &Path,
    final_media: &Path,
) -> Result<(Plan, HashMap<String, PathBuf>), ExportError> {
    std::fs::create_dir_all(media_dir)
        .map_err(|_| ExportError::new("export_failed", "The media folder could not be made."))?;
    let mut copies: HashMap<String, PathBuf> = HashMap::new();
    let mut named: HashMap<String, PathBuf> = HashMap::new();
    for clip in plan.storyline.iter().chain(plan.overlays.iter()) {
        let Some(info) = &clip.info else {
            continue;
        };
        if clip.kind != "clip" || !info.is_still() {
            continue;
        }
        let reference = clip
            .source
            .as_ref()
            .and_then(|source| source.get("ref"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if copies.contains_key(reference) {
            continue;
        }
        let target = media_dir.join(still_name(copies.len() + 1, &info.path, reference));
        std::fs::copy(&info.path, &target).map_err(|_| {
            ExportError::new(
                "export_failed",
                "A still could not be copied into the package.",
            )
        })?;
        named.insert(
            reference.to_string(),
            final_media.join(target.file_name().expect("name")),
        );
        copies.insert(reference.to_string(), target);
    }
    let mut moved = plan.clone();
    let replace = |clip: &mut crate::model::PlanClip| {
        if clip.is_still() {
            if let Some(info) = clip.info.as_mut() {
                let reference = clip
                    .source
                    .as_ref()
                    .and_then(|source| source.get("ref"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if let Some(path) = named.get(reference) {
                    info.path = path.clone();
                }
            }
        }
    };
    for clip in moved.storyline.iter_mut().chain(moved.overlays.iter_mut()) {
        replace(clip);
    }
    Ok((moved, copies))
}

fn csv_cell(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        return format!("\"{}\"", value.replace('"', "\"\""));
    }
    let starts_formula = value
        .chars()
        .next()
        .is_some_and(|ch| matches!(ch, '=' | '+' | '-' | '@' | '\t' | '\r'));
    if starts_formula {
        format!("'{value}")
    } else {
        value.to_string()
    }
}

fn csv(rows: &[Vec<String>]) -> String {
    let body = rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|cell| csv_cell(cell))
                .collect::<Vec<_>>()
                .join(",")
        })
        .collect::<Vec<_>>()
        .join("\r\n");
    format!("\u{feff}{body}\r\n")
}

fn rate_text(rate: Rational) -> String {
    if rate.den == 1 {
        rate.num.to_string()
    } else {
        format!("{}/{}", rate.num, rate.den)
    }
}

fn stamp(text: i64, rate: Rational, drop: bool) -> String {
    timecode(text, rate, drop).unwrap_or_else(|_| "00:00:00:00".to_string())
}

fn clips_csv(plan: &Plan, remuxes: &HashMap<String, PathBuf>) -> String {
    let mut rows = vec![vec![
        "id".into(),
        "track".into(),
        "type".into(),
        "record_in".into(),
        "record_out".into(),
        "record_in_tc".into(),
        "record_out_tc".into(),
        "frames".into(),
        "source_ref".into(),
        "source_file".into(),
        "source_in".into(),
        "source_out".into(),
        "source_rate".into(),
        "still".into(),
        "audio".into(),
        "enabled".into(),
        "label".into(),
    ]];
    for clip in plan.storyline.iter().chain(plan.overlays.iter()) {
        let reference = clip
            .source
            .as_ref()
            .and_then(|source| source.get("ref"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let info = clip.info.as_ref();
        rows.push(vec![
            clip.id.clone(),
            clip.track.clone(),
            clip.kind.clone(),
            clip.record_start.to_string(),
            clip.record_end().to_string(),
            stamp(
                plan.start_tc_frame + clip.record_start,
                plan.rate,
                plan.drop_frame,
            ),
            stamp(
                plan.start_tc_frame + clip.record_end(),
                plan.rate,
                plan.drop_frame,
            ),
            clip.duration.to_string(),
            reference.to_string(),
            remuxes
                .get(reference)
                .and_then(|path| path.file_name())
                .and_then(|name| name.to_str())
                .map(str::to_string)
                .or_else(|| {
                    info.and_then(|info| info.path.file_name())
                        .and_then(|name| name.to_str())
                        .map(str::to_string)
                })
                .unwrap_or_default(),
            if info.is_some_and(|info| info.is_still()) {
                String::new()
            } else {
                clip.source_in.to_string()
            },
            if info.is_some_and(|info| info.is_still()) {
                String::new()
            } else {
                (clip.source_in + clip.source_frames_used(plan.rate, None)).to_string()
            },
            clip.source_rate.map(rate_text).unwrap_or_default(),
            if info.is_some_and(|info| info.is_still()) {
                "True".into()
            } else {
                "False".into()
            },
            if clip.audio {
                "on".into()
            } else {
                "off".into()
            },
            if clip.enabled {
                "True".into()
            } else {
                "False".into()
            },
            clip.label.clone(),
        ]);
    }
    csv(&rows)
}

fn markers_csv(plan: &Plan) -> String {
    let mut rows = vec![vec![
        "id".into(),
        "frame".into(),
        "timecode".into(),
        "seconds".into(),
        "duration_frames".into(),
        "name".into(),
        "note".into(),
    ]];
    for marker in &plan.markers {
        rows.push(vec![
            marker.id.clone(),
            marker.frame.to_string(),
            stamp(
                plan.start_tc_frame + marker.frame,
                plan.rate,
                plan.drop_frame,
            ),
            format!("{:.3}", marker.frame as f64 / plan.rate.as_f64()),
            marker.duration.to_string(),
            marker.name.clone(),
            marker.note.clone(),
        ]);
    }
    csv(&rows)
}

fn readme(plan: &Plan, name: &str, kind: &str) -> String {
    let mut lines = vec![
        format!("{} - timeline export ({kind})", plan.name),
        String::new(),
        "Import".to_string(),
        format!("1. Import {name} in your editing application."),
        format!(
            "2. Keep the imported settings: {}x{}, {} fps, start {}.",
            plan.width,
            plan.height,
            rate_text(plan.rate),
            stamp(plan.start_tc_frame, plan.rate, plan.drop_frame)
        ),
        "3. If clips are offline, relink to the media folder next to this file.".to_string(),
        String::new(),
        "This package was written by the Rust port; the Python reference's deep XML".to_string(),
        "verifier is not part of this port yet.".to_string(),
    ];
    if !plan.warnings.is_empty() {
        lines.push(String::new());
        lines.push("Warnings".to_string());
        for warning in &plan.warnings {
            lines.push(format!("- {warning}"));
        }
    }
    lines.join("\r\n") + "\r\n"
}

fn relative_name(folder: &Path, path: &Path) -> String {
    path.strip_prefix(folder)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn verify_light(kind: &str, path: &Path, plan: &Plan) -> Value {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let storyline_clips = plan.storyline_clips().len();
    let moving_media = plan
        .storyline
        .iter()
        .chain(plan.overlays.iter())
        .filter(|clip| clip.info.as_ref().is_some_and(|info| !info.is_still()))
        .map(|clip| {
            clip.source
                .as_ref()
                .and_then(|source| source.get("ref"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        })
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    let (count, expected, what) = match kind {
        "fcpxml" => (
            text.matches("<asset-clip").count(),
            storyline_clips + plan.overlays.len(),
            "asset-clip",
        ),
        "fcp7" => {
            let audio = plan
                .sound_tracks
                .iter()
                .flat_map(|track| track.clips.iter())
                .count();
            (
                text.matches("<clipitem").count(),
                storyline_clips + audio + usize::from(plan.music.is_some()),
                "clipitem",
            )
        }
        "otio" => (
            text.matches("\"OTIO_SCHEMA\": \"Clip.2\"").count(),
            storyline_clips + plan.overlays.len(),
            "Clip.2",
        ),
        "edl" => (
            text.lines()
                .filter(|line| {
                    let parts: Vec<&str> = line.split_whitespace().collect();
                    parts.len() >= 8
                        && parts[0].bytes().all(|byte| byte.is_ascii_digit())
                        && parts.contains(&"V")
                })
                .count(),
            plan.storyline.len(),
            "event",
        ),
        _ => (0, 0, "file"),
    };
    let ok = expected == 0 || (count >= expected && !text.is_empty());
    json!({
        "ok": ok,
        "summary": {
            "ok": ok,
            "storyline_clips": storyline_clips,
            "music_clips": usize::from(plan.music.is_some()),
            "moving_media_checked": moving_media
        },
        "count": count,
        "expected": expected,
        "unit": what,
        "note": "Structural check by the Rust port; the Python reference's deep XML/EDL verifier is not ported."
    })
}

#[allow(clippy::too_many_arguments)]
/// Lane w46-d (issue #4): one warning per format of the package that drops a
/// clip's zoom, position or move, naming the clips (a clip with only its own fit
/// is exact in FCPXML; the other formats name it too). `frame_warnings(plan, None)`
/// names every format (the agent's check); the package always passes its kind.
fn frame_formats(kind: Option<&str>) -> Vec<(&'static str, &'static str)> {
    let all: Vec<(&str, &str)> = vec![
        ("FCPXML", "its own fit is written; the transform is not"),
        ("FCP7 XML", "clip framing is not written"),
        ("OTIO", "framing is stored only as custom metadata"),
        ("EDL", "CMX 3600 has no picture transform"),
    ];
    let wanted: Vec<&str> = match kind {
        None => all.iter().map(|(format, _)| *format).collect(),
        Some("fcpxml") => vec!["FCPXML", "EDL"],
        Some("fcp7") => vec!["FCP7 XML", "EDL"],
        Some("otio") => vec!["OTIO", "EDL"],
        Some("edl") => vec!["EDL"],
        _ => Vec::new(), // the film renders every frame; no format drops it
    };
    all.into_iter().filter(|(format, _)| wanted.contains(format)).collect()
}

pub fn frame_warnings(plan: &Plan, kind: Option<&str>) -> Vec<String> {
    let named: Vec<&PlanClip> = plan
        .storyline
        .iter()
        .filter(|clip| clip.kind == "clip" && clip.frame.is_some())
        .collect();
    if named.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (format, why) in frame_formats(kind) {
        let clips: Vec<&&PlanClip> = named
            .iter()
            .filter(|clip| {
                crate::frame_chain::moves(clip.frame.as_ref()) || format != "FCPXML"
            })
            .collect();
        if clips.is_empty() {
            continue;
        }
        let names: Vec<String> = clips
            .iter()
            .map(|clip| {
                if !clip.label.is_empty() {
                    clip.label.clone()
                } else if !clip.id.is_empty() {
                    clip.id.clone()
                } else {
                    "clip".to_string()
                }
            })
            .collect();
        let listed: Vec<String> = names.iter().take(5).cloned().collect();
        let listed = listed.join(", ");
        let listed = if names.len() > 5 {
            format!("{listed} …")
        } else {
            listed
        };
        let has_moves = clips
            .iter()
            .any(|clip| crate::frame_chain::moves(clip.frame.as_ref()));
        let has_fit = format != "FCPXML"
            && clips.iter().any(|clip| {
                clip.frame
                    .as_ref()
                    .and_then(|frame| frame.get("fit"))
                    .and_then(Value::as_str)
                    .is_some_and(|fit| !fit.is_empty())
            });
        let mut features = if has_moves {
            "zoom, position or move"
        } else {
            "fit"
        }
        .to_string();
        if has_moves && has_fit {
            features.push_str(" and fit");
        }
        out.push(format!(
            "{format} does not apply all clip framing as standard picture controls ({why}). It affects {features} on {} clip(s) ({listed}). Export a film separately to see the framing.",
            clips.len()
        ));
    }
    out
}

pub fn export_package(
    plan: &Plan,
    export_root: &Path,
    kind: &str,
    ffmpeg: &Path,
    ffprobe: &Path,
    quality: Option<&str>,
    name: Option<&str>,
    folder_name: Option<&str>,
    cancel: Option<&dyn Fn() -> bool>,
    delivery: Option<crate::mix::Delivery>,
    subtitles: Option<&Value>,
    burn_subtitles: bool,
    music_dry: bool,
) -> Result<ExportResult, ExportError> {
    if !KINDS.contains(&kind) {
        return Err(ExportError::new(
            "invalid_request",
            "Kind must be film, fcpxml, fcp7, edl or otio.",
        ));
    }
    crate::package::require_sources_online(plan)?;
    std::fs::create_dir_all(export_root)
        .map_err(|_| ExportError::new("export_failed", "The export folder could not be made."))?;
    let timestamp = chrono::Utc::now().format("%Y%m%d-%H%M%S").to_string();
    let base = safe_name(name.unwrap_or(&plan.name), "timeline");
    let folder_name = match folder_name {
        Some(folder) => safe_name(folder, &base),
        None => format!("{base}-{kind}-{timestamp}"),
    };
    let mut final_folder = export_root.join(&folder_name);
    let mut number = 2;
    while final_folder.exists() {
        final_folder = export_root.join(format!("{folder_name}-{number}"));
        number += 1;
    }
    let partial = export_root.join(format!(
        ".{}.partial-{}",
        final_folder
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("export"),
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    std::fs::create_dir_all(&partial)
        .map_err(|_| ExportError::new("export_failed", "The export folder could not be made."))?;
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    let mut warnings = plan.warnings.clone();
    // Lane w46-d (issue #4): name every format of the package that drops a clip's framing.
    warnings.extend(frame_warnings(plan, Some(kind)));
    let mut master = Value::Null;
    let mut loudness = Value::Null;
    let mut verification = Value::Null;
    let result = (|| {
        if kind == "film" {
            let quality =
                crate::film::Quality::parse(quality.unwrap_or("review")).ok_or_else(|| {
                    ExportError::new("invalid_request", "The film quality is invalid.")
                })?;
            let film_path = partial.join(format!("{base}{}", quality.suffix()));
            let audio_dir = if plan.sound_tracks.is_empty() {
                None
            } else {
                Some(partial.join("audio"))
            };
            let rendered = crate::film::render_film(
                plan,
                &film_path,
                ffmpeg,
                ffprobe,
                quality,
                &partial.join(".work"),
                cancel,
                delivery,
                audio_dir.as_deref(),
                if burn_subtitles { subtitles } else { None },
                music_dry,
            )?;
            if let Some(audio) = &rendered.loudness {
                let mut audio = audio.clone();
                if let Some(list) = audio.get("warnings").and_then(Value::as_array) {
                    for warning in list.iter().filter_map(Value::as_str) {
                        warnings.push(warning.to_string());
                    }
                }
                if let Some(object) = audio.as_object_mut() {
                    object.remove("warnings");
                    // The mix's own files travel with the report; the package
                    // publishes them as `audio:<name>` entries.
                    if let Some(Value::Array(stems)) = object.remove("stems") {
                        for stem in stems {
                            if let Some(pair) = stem.as_array() {
                                if pair.len() == 2 {
                                    if let (Some(name), Some(path)) = (
                                        pair[0].as_str(),
                                        pair[1].as_str(),
                                    ) {
                                        files.push((
                                            format!("audio:{name}"),
                                            PathBuf::from(path),
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
                loudness = audio;
            }
            master = rendered.master.clone().unwrap_or(Value::Null);
            files.push(("film".to_string(), film_path));
        } else {
            let staged = remux_video_only(plan, &partial.join("media"), ffmpeg, ffprobe, cancel)?;
            let mut remuxes: HashMap<String, PathBuf> = staged
                .iter()
                .map(|(reference, path)| {
                    (
                        reference.clone(),
                        final_folder
                            .join("media")
                            .join(path.file_name().expect("media name")),
                    )
                })
                .collect();
            let (plan_for_writers, stills) =
                copy_stills(plan, &partial.join("media"), &final_folder.join("media"))?;
            for (reference, path) in &stills {
                remuxes.insert(
                    reference.clone(),
                    final_folder
                        .join("media")
                        .join(path.file_name().expect("still name")),
                );
            }
            let edl = crate::edl::build_edl(&plan_for_writers, &remuxes, &plan.name, "V1");
            let edl_path = partial.join(format!("{base}.edl"));
            std::fs::write(&edl_path, edl.as_bytes())
                .map_err(|_| ExportError::new("export_failed", "The EDL could not be written."))?;
            files.push(("edl".to_string(), edl_path.clone()));
            if !plan.overlays.is_empty() {
                let v2 = crate::edl::build_edl(
                    &plan_for_writers,
                    &remuxes,
                    &format!("{} V2", plan.name),
                    "V2",
                );
                let path = partial.join(format!("{base}-V2.edl"));
                std::fs::write(&path, v2.as_bytes()).map_err(|_| {
                    ExportError::new("export_failed", "The V2 EDL could not be written.")
                })?;
                files.push(("edl_v2".to_string(), path));
            }
            if !plan.markers.is_empty() {
                let markers = crate::edl::build_marker_edl(&plan_for_writers, &plan.name);
                let path = partial.join(format!("{base}-markers.edl"));
                std::fs::write(&path, markers.as_bytes()).map_err(|_| {
                    ExportError::new("export_failed", "The marker EDL could not be written.")
                })?;
                files.push(("markers_edl".to_string(), path));
            }
            let clips = partial.join(format!("{base}-clips.csv"));
            std::fs::write(&clips, clips_csv(&plan_for_writers, &remuxes).as_bytes()).map_err(
                |_| ExportError::new("export_failed", "The clip table could not be written."),
            )?;
            files.push(("clips_csv".to_string(), clips));
            let markers = partial.join(format!("{base}-markers.csv"));
            std::fs::write(&markers, markers_csv(&plan_for_writers).as_bytes()).map_err(|_| {
                ExportError::new("export_failed", "The marker table could not be written.")
            })?;
            files.push(("markers_csv".to_string(), markers));
            let mut primary: Option<(String, PathBuf)> = None;
            match kind {
                "fcpxml" => {
                    let document = crate::fcpxml::build_fcpxml(
                        &plan_for_writers,
                        &remuxes,
                        &plan.name,
                        &plan.name,
                        subtitles,
                    );
                    let path = partial.join(format!("{base}.fcpxml"));
                    std::fs::write(&path, document.as_bytes()).map_err(|_| {
                        ExportError::new("export_failed", "The FCPXML could not be written.")
                    })?;
                    files.push(("fcpxml".to_string(), path.clone()));
                    primary = Some(("fcpxml".to_string(), path));
                }
                "fcp7" => {
                    let document = crate::fcp7::build_fcp7(&plan_for_writers, &remuxes, &plan.name);
                    let path = partial.join(format!("{base}.xml"));
                    std::fs::write(&path, document.as_bytes()).map_err(|_| {
                        ExportError::new("export_failed", "The FCP7 XML could not be written.")
                    })?;
                    files.push(("fcp7".to_string(), path.clone()));
                    primary = Some(("fcp7".to_string(), path));
                }
                "otio" => {
                    let document = crate::otio::build_otio(&plan_for_writers, &remuxes, &plan.name);
                    let path = partial.join(format!("{base}.otio"));
                    std::fs::write(&path, crate::otio::dumps(&document).as_bytes()).map_err(
                        |_| ExportError::new("export_failed", "The OTIO could not be written."),
                    )?;
                    files.push(("otio".to_string(), path.clone()));
                    primary = Some(("otio".to_string(), path));
                }
                "edl" => primary = Some(("edl".to_string(), edl_path)),
                _ => {}
            }
            let readme_path = partial.join("README.txt");
            std::fs::write(
                &readme_path,
                readme(&plan_for_writers, &base, kind).as_bytes(),
            )
            .map_err(|_| ExportError::new("export_failed", "The README could not be written."))?;
            files.push(("readme".to_string(), readme_path));
            for (reference, path) in staged {
                files.push((format!("media:{reference}"), path));
            }
            for (reference, path) in &stills {
                files.push((format!("media:{reference}"), path.clone()));
            }
            verification = primary
                .as_ref()
                .map(|(kind, path)| verify_light(kind, path, plan))
                .unwrap_or(Value::Null);
        }
        // Lane w23-subs: every package carries the cut's subtitles as
        // <base>.srt and <base>.vtt, frame-exact against the plan.
        let mut subtitle_facts = Value::Null;
        if let Some(entry) = subtitles {
            if entry.get("cues").and_then(Value::as_array).is_some_and(|cues| !cues.is_empty()) {
                let rate_doc = json!({"num": plan.rate.num, "den": plan.rate.den});
                let track = entry.get("track").cloned().unwrap_or(Value::Null);
                let rules = track.get("rules").cloned().unwrap_or(Value::Null);
                let style = track.get("style").cloned();
                let all_cues: Vec<Value> = entry
                    .get("cues")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let in_plan: Vec<Value> = all_cues
                    .into_iter()
                    .filter(|cue| {
                        cue.get("start")
                            .and_then(Value::as_i64)
                            .unwrap_or(0)
                            < plan.total_frames()
                    })
                    .collect();
                for (suffix, written) in [
                    ("srt", cineo_subtitles::srt(&in_plan, &rate_doc, &rules, style.as_ref())),
                    ("vtt", cineo_subtitles::vtt(&in_plan, &rate_doc, &rules, style.as_ref())),
                ] {
                    let path = partial.join(format!("{base}.{suffix}"));
                    std::fs::write(&path, written.as_bytes()).map_err(|_| {
                        ExportError::new("export_failed", "The subtitle file could not be written.")
                    })?;
                    files.push((format!("subtitles_{suffix}"), path));
                }
                subtitle_facts = json!({
                    "cues": in_plan.len(),
                    "burned_in": kind == "film" && burn_subtitles,
                    "fcpxml_captions": kind == "fcpxml",
                    "preset": style.as_ref().and_then(|style| style.get("preset")).cloned().unwrap_or(Value::Null)
                });
            }
        }
        let mut file_rows = serde_json::Map::new();
        for (key, path) in &files {
            let relative = relative_name(&partial, path);
            file_rows.insert(
                key.clone(),
                json!({
                    "name": relative,
                    "sha256": sha256(path),
                    "bytes": std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
                }),
            );
        }
        let mut manifest = json!({
            "schema": MANIFEST_SCHEMA,
            "kind": kind,
            "created_at": chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
            "project_id": plan.project_id,
            "timeline": {"id": plan.timeline_id, "name": plan.name, "revision": plan.revision},
            "rate": plan.rate.to_value(),
            "format": {"width": plan.width, "height": plan.height, "fit": plan.fit},
            "start_tc_frame": plan.start_tc_frame,
            "start_tc": stamp(plan.start_tc_frame, plan.rate, plan.drop_frame),
            "tc_format": if plan.drop_frame { "DF" } else { "NDF" },
            "total_frames": plan.total_frames(),
            "format_version": match kind { "fcpxml" => json!(crate::fcpxml::FCPXML_VERSION), "fcp7" => json!(format!("xmeml {}", crate::fcp7::XMEML_VERSION)), "otio" => json!("Timeline.1"), _ => Value::Null },
            "quality": if kind == "film" { quality.map(Value::from).unwrap_or(Value::Null) } else { Value::Null },
            "clips": crate::film::clip_table(plan),
            "music": plan.music.as_ref().map(|music| json!({
                "track_sha256": music.track_sha256, "map_id": music.map_id,
                "record_start_frame": music.record_start, "source_in_frame": music.source_in,
                "duration_frames": music.duration, "gain_db": music.gain_db,
                "file_name": music.info.path.file_name().and_then(|name| name.to_str()).unwrap_or("")
            })).unwrap_or(Value::Null),
            "markers": plan.markers.iter().map(|marker| json!({"id": marker.id, "frame": marker.frame, "name": marker.name})).collect::<Vec<_>>(),
            "files": Value::Object(file_rows),
            "verification": verification,
            "warnings": warnings,
            "master": master,
            "audio": {
                "loudness": loudness,
                "sample_rate": 48000
            },
            "sound_tracks": if plan.sound_tracks.is_empty() { Value::Null } else { crate::mix::sound_tracks_manifest(plan) }
        });
        if !subtitle_facts.is_null() {
            manifest["subtitles"] = subtitle_facts;
        }
        if let Some(object) = manifest.as_object_mut() {
            if object.get("master").is_some_and(Value::is_null) {
                object.remove("master");
            }
            if object.get("sound_tracks").is_some_and(Value::is_null) {
                object.remove("sound_tracks");
            }
            let empty_loudness = object
                .get("audio")
                .and_then(|audio| audio.get("loudness"))
                .is_some_and(Value::is_null);
            if empty_loudness && plan.sound_tracks.is_empty() {
                object.remove("audio");
            }
        }
        let manifest_path = partial.join("manifest.json");
        std::fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest).unwrap_or_else(|_| "{}".to_string()) + "\n",
        )
        .map_err(|_| ExportError::new("export_failed", "The manifest could not be written."))?;
        std::fs::remove_dir_all(partial.join(".work")).ok();
        std::fs::rename(&partial, &final_folder).map_err(|_| {
            ExportError::new(
                "export_failed",
                "The export package could not be put in place.",
            )
        })?;
        manifest["folder"] = Value::String(final_folder.to_string_lossy().to_string());
        Ok(ExportResult {
            folder: final_folder,
            manifest,
        })
    })();
    if result.is_err() {
        std::fs::remove_dir_all(&partial).ok();
    }
    result
}

pub fn require_sources_online(plan: &Plan) -> Result<(), ExportError> {
    let mut picture = Vec::new();
    let mut sound = Vec::new();
    let mut music = Vec::new();
    for clip in plan.storyline.iter().chain(plan.overlays.iter()) {
        if clip.kind == "clip" && clip.info.as_ref().is_some_and(|info| !info.path.is_file()) {
            picture.push(clip.id.clone());
        }
    }
    for track in &plan.sound_tracks {
        for clip in &track.clips {
            if !clip.info.path.is_file() {
                sound.push(clip.id.clone());
            }
        }
    }
    if let Some(music_info) = &plan.music {
        if !music_info.info.path.is_file() {
            music.push("music".to_string());
        }
    }
    if picture.is_empty() && sound.is_empty() && music.is_empty() {
        return Ok(());
    }
    let items: Vec<String> = picture
        .iter()
        .chain(sound.iter())
        .chain(music.iter())
        .cloned()
        .collect();
    Err(ExportError::with_details(
        "source_offline",
        &crate::model::offline_message(&picture, &sound, &music),
        json!({"items": items}),
    ))
}
