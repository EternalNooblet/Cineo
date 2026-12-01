//! Source probing, gray-frame IO and the depth levelling of
//! `core/dashboard/control/extract.py`: each depth frame is re-levelled (gain
//! and offset, least squares) to the previous levelled frame on pixels that do
//! not change in the source and lie outside the subject. The gain is solved at
//! half size and applied at full size, exactly like the reference.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::media_control_engine::{ControlError, PeopleFrames};

const LEVEL_MIN_SPREAD: f64 = 6.0;
const LEVEL_GAIN: (f64, f64) = (0.5, 2.0);

fn number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    }
}

/// The facts the control probe reads: stream size, rate, frames and duration.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Probe {
    pub width: i64,
    pub height: i64,
    pub fps: f64,
    pub frames: i64,
    pub seconds: f64,
}

/// `probe()` of the Python control service: the first video stream's size and
/// rate, `nb_frames` or `duration * fps`, and the format duration as fallback.
pub(crate) fn probe_media(path: &Path) -> Result<Probe, ControlError> {
    let output = Command::new(cineo_media::probe::locate("ffprobe"))
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,r_frame_rate,nb_frames,duration:format=duration",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .map_err(|_| ControlError::new("unreadable", "The source could not be read."))?;
    if !output.status.success() {
        return Err(ControlError::new(
            "unreadable",
            "The source could not be read.",
        ));
    }
    let payload: Value = serde_json::from_slice(&output.stdout)
        .map_err(|_| ControlError::new("unreadable", "The source could not be read."))?;
    let Some(stream) = payload
        .get("streams")
        .and_then(Value::as_array)
        .and_then(|streams| streams.first())
    else {
        return Err(ControlError::new(
            "unreadable",
            "The source could not be read.",
        ));
    };
    let rate = stream
        .get("r_frame_rate")
        .and_then(Value::as_str)
        .unwrap_or("0/1");
    let (numerator, denominator) = rate.split_once('/').unwrap_or((rate, "1"));
    let denominator = denominator.parse::<f64>().unwrap_or(1.0);
    let fps = if denominator == 0.0 {
        0.0
    } else {
        numerator.parse::<f64>().unwrap_or(0.0) / denominator
    };
    let seconds = number(stream.get("duration"))
        .or_else(|| {
            number(
                payload
                    .get("format")
                    .and_then(|format| format.get("duration")),
            )
        })
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or(0.0);
    let mut frames = stream
        .get("nb_frames")
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    if frames <= 0 && seconds > 0.0 && fps > 0.0 {
        frames = (seconds * fps).round_ties_even() as i64;
    }
    Ok(Probe {
        width: stream.get("width").and_then(Value::as_i64).unwrap_or(0),
        height: stream.get("height").and_then(Value::as_i64).unwrap_or(0),
        fps,
        frames,
        seconds,
    })
}

fn range_args(range_in: Option<f64>, range_out: Option<f64>) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(start) = range_in.filter(|value| *value != 0.0) {
        args.push("-ss".to_string());
        args.push(format!("{start:.3}"));
    }
    if let Some(end) = range_out {
        args.push("-to".to_string());
        args.push(format!("{end:.3}"));
    }
    args
}

/// Gray frames of a clip (or a picture) at `width x height`, as float arrays.
pub(crate) fn read_gray_frames(
    path: &Path,
    width: u32,
    height: u32,
    fps: Option<f64>,
    range_in: Option<f64>,
    range_out: Option<f64>,
) -> Result<Vec<Vec<f64>>, ControlError> {
    let mut filter = format!("scale={width}:{height}:flags=area,format=gray");
    if let Some(fps) = fps.filter(|value| *value != 0.0) {
        filter.push_str(&format!(",fps={fps}"));
    }
    let output = Command::new(cineo_media::probe::locate("ffmpeg"))
        .args(["-v", "error"])
        .args(range_args(range_in, range_out))
        .arg("-i")
        .arg(path)
        .args(["-vf", &filter])
        .args(["-f", "rawvideo", "-pix_fmt", "gray", "-"])
        .output()
        .map_err(|_| ControlError::new("no_frames", "No frames could be read from this clip."))?;
    if !output.status.success() {
        return Err(ControlError::new(
            "no_frames",
            "No frames could be read from this clip.",
        ));
    }
    let size = width as usize * height as usize;
    if size == 0 {
        return Ok(Vec::new());
    }
    Ok(output
        .stdout
        .chunks_exact(size)
        .map(|frame| frame.iter().map(|value| f64::from(*value)).collect())
        .collect())
}

/// Bilinear sample at float coordinates, clamped to the frame.
fn sample(frame: &[f64], width: usize, height: usize, x: f64, y: f64) -> f64 {
    let x = x.clamp(0.0, (width as f64 - 1.001).max(0.0));
    let y = y.clamp(0.0, (height as f64 - 1.001).max(0.0));
    let x0 = x.floor() as usize;
    let y0 = y.floor() as usize;
    let x1 = (x0 + 1).min(width - 1);
    let y1 = (y0 + 1).min(height - 1);
    let fx = x - x0 as f64;
    let fy = y - y0 as f64;
    let at = |x: usize, y: usize| frame[y * width + x];
    (at(x0, y0) * (1.0 - fx) + at(x1, y0) * fx) * (1.0 - fy)
        + (at(x0, y1) * (1.0 - fx) + at(x1, y1) * fx) * fy
}

/// `_resize`: the reference frame mapped onto `width x height`.
fn resize(
    frame: &[f64],
    source_width: usize,
    source_height: usize,
    width: usize,
    height: usize,
) -> Vec<f64> {
    let mut out = Vec::with_capacity(width * height);
    for row in 0..height {
        let y = (row as f64 + 0.5) * source_height as f64 / height as f64 - 0.5;
        for column in 0..width {
            let x = (column as f64 + 0.5) * source_width as f64 / width as f64 - 0.5;
            out.push(sample(frame, source_width, source_height, x, y));
        }
    }
    out
}

/// 255 where a corner may be seeded: everything but a padded box round each
/// person, open to the bottom edge. `people` are OpenPose-18 points in 0..1.
pub(crate) fn subject_mask(
    width: usize,
    height: usize,
    people: Option<&[Vec<[f64; 3]>]>,
    pad: f64,
) -> Option<Vec<u8>> {
    let people = people?;
    if people.is_empty() {
        return None;
    }
    let mut mask = vec![255_u8; width * height];
    let mut drawn = false;
    for marks in people {
        let seen: Vec<(f64, f64)> = marks
            .iter()
            .filter(|point| point[0] > 0.0 || point[1] > 0.0)
            .filter(|point| point[2] > 0.3)
            .map(|point| (point[0], point[1]))
            .collect();
        if seen.is_empty() {
            continue;
        }
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for (x, y) in &seen {
            min_x = min_x.min(*x);
            max_x = max_x.max(*x);
            min_y = min_y.min(*y);
            max_y = max_y.max(*y);
        }
        let box_width = max_x - min_x;
        let box_height = max_y - min_y;
        let grow = pad * box_width.max(box_height * 0.4).max(0.05);
        let x0 = ((min_x - grow) * width as f64).max(0.0) as usize;
        let x1 = (((max_x + grow) * width as f64).ceil() as usize).min(width);
        let y0 = ((min_y - pad * box_height.max(0.1)) * height as f64).max(0.0) as usize;
        for row in y0..height {
            for column in x0..x1 {
                mask[row * width + column] = 0;
            }
        }
        drawn = true;
    }
    if !drawn {
        return None;
    }
    let mean = mask.iter().map(|value| f64::from(*value)).sum::<f64>() / mask.len() as f64;
    if mean < 255.0 * 0.08 {
        return Some(mask);
    }
    Some(mask)
}

fn mean(values: impl Iterator<Item = f64>) -> f64 {
    let mut total = 0.0;
    let mut count = 0_usize;
    for value in values {
        total += value;
        count += 1;
    }
    if count == 0 {
        0.0
    } else {
        total / count as f64
    }
}

fn std_dev(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let average = mean(values.iter().copied());
    let variance = values
        .iter()
        .map(|value| (value - average) * (value - average))
        .sum::<f64>()
        / values.len() as f64;
    variance.sqrt()
}

/// Least-squares `[x, 1] -> y`: `(gain, offset)`.
fn least_squares(xs: &[f64], ys: &[f64]) -> (f64, f64) {
    let n = xs.len() as f64;
    if n == 0.0 {
        return (1.0, 0.0);
    }
    let sum_x: f64 = xs.iter().sum();
    let sum_y: f64 = ys.iter().sum();
    let sum_xx: f64 = xs.iter().map(|value| value * value).sum();
    let sum_xy: f64 = xs.iter().zip(ys).map(|(x, y)| x * y).sum();
    let determinant = n * sum_xx - sum_x * sum_x;
    if determinant.abs() < 1e-12 {
        return (0.0, sum_y / n);
    }
    (
        (n * sum_xy - sum_x * sum_y) / determinant,
        (sum_xx * sum_y - sum_x * sum_xy) / determinant,
    )
}

fn all_close(left: &[f64], right: &[f64]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(a, b)| (a - b).abs() <= 1e-8 + 1e-5 * b.abs())
}

/// `level_depth`: each frame levelled to the previous levelled one on the
/// static, subject-free pixels.
pub(crate) fn level_depth(
    depth: &[Vec<f64>],
    gray: &[Vec<f64>],
    people: Option<&PeopleFrames>,
    width: usize,
    height: usize,
) -> Vec<Vec<f64>> {
    if depth.len() < 2 {
        return depth.to_vec();
    }
    let mut out = vec![depth[0].clone()];
    for (index, frame) in depth.iter().enumerate().skip(1) {
        let before_index = index.saturating_sub(1).min(gray.len().saturating_sub(1));
        let current_index = index.min(gray.len().saturating_sub(1));
        let Some(a) = gray.get(before_index) else {
            out.push(frame.clone());
            continue;
        };
        let Some(b) = gray.get(current_index) else {
            out.push(frame.clone());
            continue;
        };
        let (a, b) = if a.len() != width * height || b.len() != width * height {
            (
                resize(a, width, height, width, height),
                resize(b, width, height, width, height),
            )
        } else {
            (a.clone(), b.clone())
        };
        let mut mask: Vec<bool> = a
            .iter()
            .zip(&b)
            .map(|(left, right)| (left - right).abs() < 3.0)
            .collect();
        let persons = people
            .and_then(|frames| frames.get(index - 1))
            .map(Vec::as_slice);
        if let Some(box_mask) = subject_mask(width, height, persons, 0.25) {
            for (keep, allowed) in mask.iter_mut().zip(&box_mask) {
                *keep &= *allowed > 0;
            }
        }
        let count = mask.iter().filter(|keep| **keep).count();
        if count > 50 {
            let mut here = Vec::with_capacity(count);
            let mut before = Vec::with_capacity(count);
            for (position, keep) in mask.iter().enumerate() {
                if *keep {
                    here.push(frame[position]);
                    before.push(out[out.len() - 1][position]);
                }
            }
            let (gain, offset) = if std_dev(&here) < LEVEL_MIN_SPREAD {
                (
                    1.0,
                    mean(before.iter().copied()) - mean(here.iter().copied()),
                )
            } else {
                let (gain, offset) = least_squares(&here, &before);
                if (LEVEL_GAIN.0..=LEVEL_GAIN.1).contains(&gain) {
                    (gain, offset)
                } else {
                    let gain = gain.clamp(LEVEL_GAIN.0, LEVEL_GAIN.1);
                    (
                        gain,
                        mean(before.iter().copied()) - gain * mean(here.iter().copied()),
                    )
                }
            };
            out.push(
                frame
                    .iter()
                    .map(|value| (value * gain + offset).clamp(0.0, 255.0))
                    .collect(),
            );
        } else {
            out.push(frame.clone());
        }
    }
    out
}

fn part_path(target: &Path) -> std::path::PathBuf {
    let stem = target
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("layer");
    let suffix = target
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| format!(".{value}"))
        .unwrap_or_default();
    target.with_file_name(format!("{stem}.part{suffix}"))
}

/// `_level_and_write`: decode the engine's depth clip, level it against the
/// source, and encode the levelled gray frames back to `target`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn level_and_write(
    data: &[u8],
    target: &Path,
    source_path: &Path,
    range_in: Option<f64>,
    range_out: Option<f64>,
    people: Option<&PeopleFrames>,
    source_fps: f64,
) -> Result<(), ControlError> {
    let scratch = tempfile::Builder::new()
        .prefix("fs-ctrl-depth-")
        .tempdir()
        .map_err(|_| ControlError::new("unreadable", "The layer could not be written."))?;
    let raw = scratch.path().join("depth.mp4");
    std::fs::write(&raw, data)
        .map_err(|_| ControlError::new("unreadable", "The layer could not be written."))?;
    let facts = probe_media(&raw)?;
    let width = (facts.width / 2 * 2).max(2) as usize;
    let height = (facts.height / 2 * 2).max(2) as usize;
    let depth = read_gray_frames(&raw, width as u32, height as u32, None, None, None)?;
    if depth.is_empty() {
        return Err(ControlError::new(
            "unreadable",
            "The layer could not be read.",
        ));
    }
    let small_width = (width / 2).max(64);
    let small_height = (height / 2).max(64);
    let gray = read_gray_frames(
        source_path,
        small_width as u32,
        small_height as u32,
        None,
        range_in,
        range_out,
    )?;
    if gray.is_empty() {
        return Err(ControlError::new(
            "no_frames",
            "No frames could be read from this clip.",
        ));
    }
    let small: Vec<Vec<f64>> = depth
        .iter()
        .map(|frame| resize(frame, width, height, small_width, small_height))
        .collect();
    let levelled = level_depth(&small, &gray, people, small_width, small_height);
    let mut out = Vec::with_capacity(depth.len());
    for (index, frame) in depth.iter().enumerate() {
        let Some(before) = small.get(index) else {
            out.push(frame.clone());
            continue;
        };
        let Some(after) = levelled.get(index) else {
            out.push(frame.clone());
            continue;
        };
        if all_close(before, after) {
            out.push(frame.clone());
            continue;
        }
        let (gain, offset) = least_squares(before, after);
        out.push(
            frame
                .iter()
                .map(|value| (value * gain + offset).clamp(0.0, 255.0))
                .collect(),
        );
    }
    let fps = if facts.fps > 0.0 {
        facts.fps
    } else if source_fps > 0.0 {
        source_fps
    } else {
        24.0
    };
    encode_gray_frames(&out, width, height, target, fps)
}

fn encode_gray_frames(
    frames: &[Vec<f64>],
    width: usize,
    height: usize,
    target: &Path,
    fps: f64,
) -> Result<(), ControlError> {
    let part = part_path(target);
    let mut child = Command::new(cineo_media::probe::locate("ffmpeg"))
        .args([
            "-v",
            "error",
            "-y",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "gray",
            "-s",
            &format!("{width}x{height}"),
            "-r",
            &format!("{fps:.6}"),
            "-i",
            "-",
            "-c:v",
            "libx264",
            "-crf",
            "14",
            "-pix_fmt",
            "yuv420p",
            "-vf",
            "scale=trunc(iw/2)*2:trunc(ih/2)*2",
        ])
        .arg(&part)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| ControlError::new("unreadable", "The layer could not be written."))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| ControlError::new("unreadable", "The layer could not be written."))?;
    for frame in frames {
        let bytes: Vec<u8> = frame
            .iter()
            .map(|value| value.clamp(0.0, 255.0) as u8)
            .collect();
        if stdin.write_all(&bytes).is_err() {
            break;
        }
    }
    drop(stdin);
    let output = child
        .wait_with_output()
        .map_err(|_| ControlError::new("unreadable", "The layer could not be written."))?;
    if !output.status.success() {
        let _ = std::fs::remove_file(&part);
        return Err(ControlError::new(
            "unreadable",
            "The layer could not be written.",
        ));
    }
    std::fs::rename(&part, target)
        .map_err(|_| ControlError::new("unreadable", "The layer could not be written."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_brightness_shift_is_levelled_on_the_static_pixels() {
        let depth = vec![vec![100.0; 16 * 12], vec![104.0; 16 * 12]];
        let gray = vec![vec![50.0; 16 * 12], vec![50.0; 16 * 12]];
        let levelled = level_depth(&depth, &gray, None, 16, 12);
        assert_eq!(levelled[0][0], 100.0);
        assert_eq!(levelled[1][0], 100.0);
    }

    #[test]
    fn a_flat_depth_frame_moves_only_its_level() {
        let depth = vec![vec![100.0; 16 * 12], vec![140.0; 16 * 12]];
        let gray = vec![vec![50.0; 16 * 12], vec![50.0; 16 * 12]];
        let levelled = level_depth(&depth, &gray, None, 16, 12);
        assert!((levelled[1][0] - 100.0).abs() < 1e-9);
    }

    #[test]
    fn subject_mask_opens_the_bottom_edge() {
        let people = vec![vec![[0.5, 0.4, 0.9], [0.55, 0.45, 0.9]]];
        let mask = subject_mask(64, 48, Some(&people), 0.25).expect("mask");
        assert_eq!(mask[0], 255);
        assert_eq!(mask[47 * 64 + 32], 0);
    }
}
