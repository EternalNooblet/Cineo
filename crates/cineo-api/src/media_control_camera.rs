//! The subject-masked camera solve of `core/dashboard/control/camera.py`, the
//! numpy port of Imagination Studio's Motion Previs: Shi-Tomasi corners,
//! pyramidal Lucas-Kanade, a deterministic RANSAC similarity fit, then the
//! camera sentence. No OpenCV is involved, so this runs on the CPU.

use serde_json::{json, Value};

use crate::media_control_depth::{read_gray_frames, subject_mask};
use crate::media_control_engine::{ControlError, PeopleFrames};

const CORNER_TARGET: usize = 150;
const LK_WINDOW: usize = 21;
const PYRAMID_LEVELS: usize = 3;
const ANALYSIS_EDGE: f64 = 384.0;
const RANSAC_INLIER_PX: f64 = 2.0;
const RANSAC_ITERS: usize = 400;
const SHAKE: f64 = 0.004;
const PAN_FLOOR: f64 = 0.05;
const ZOOM_FLOOR: f64 = 0.058;
const REFERENCE_MAX_SHIFT: f64 = 16.0;
const REFERENCE_MAX_ZOOM: f64 = 0.05;
const REFERENCE_MAX_FRAMES: usize = 24;
const REFERENCE_MIN_INLIERS: f64 = 0.6;

fn clamp(value: f64, low: f64, high: f64) -> f64 {
    value.max(low).min(high)
}

fn python_round(value: f64) -> f64 {
    value.round_ties_even()
}

fn round_to(value: f64, digits: i32) -> f64 {
    let factor = 10_f64.powi(digits);
    (value * factor).round_ties_even() / factor
}

pub(crate) fn analysis_size(width: i64, height: i64) -> (u32, u32) {
    if width <= 0 || height <= 0 {
        return (
            ANALYSIS_EDGE as u32,
            python_round(ANALYSIS_EDGE * 0.5625) as u32,
        );
    }
    let width = width as f64;
    let height = height as f64;
    if width >= height {
        (
            ANALYSIS_EDGE as u32,
            (height / width * ANALYSIS_EDGE).round_ties_even().max(48.0) as u32,
        )
    } else {
        (
            (width / height * ANALYSIS_EDGE).round_ties_even().max(48.0) as u32,
            ANALYSIS_EDGE as u32,
        )
    }
}

#[derive(Clone)]
struct Frame {
    width: usize,
    height: usize,
    pixels: Vec<f64>,
}

impl Frame {
    fn new(pixels: Vec<f64>, width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            pixels,
        }
    }
}

/// Mean over a `(2r+1)^2` window, edges replicated.
fn box_filter(image: &[f64], width: usize, height: usize, radius: usize) -> Vec<f64> {
    let pad = radius + 1;
    let padded_width = width + 2 * pad;
    let padded_height = height + 2 * pad;
    let mut prefix = vec![0.0; (padded_width + 1) * (padded_height + 1)];
    let at = |x: usize, y: usize| image[y * width + x];
    for y in 0..padded_height {
        let source_y = (y as isize - pad as isize).clamp(0, height as isize - 1) as usize;
        for x in 0..padded_width {
            let source_x = (x as isize - pad as isize).clamp(0, width as isize - 1) as usize;
            let index = (y + 1) * (padded_width + 1) + (x + 1);
            prefix[index] =
                at(source_x, source_y) + prefix[index - (padded_width + 1)] + prefix[index - 1]
                    - prefix[index - (padded_width + 1) - 1];
        }
    }
    let k = 2 * radius + 1;
    let mut out = vec![0.0; width * height];
    for y in 0..height {
        for x in 0..width {
            let bottom = y + k + 1;
            let right = x + k + 1;
            let top = y + 1;
            let left = x + 1;
            let total = prefix[bottom * (padded_width + 1) + right]
                - prefix[top * (padded_width + 1) + right]
                - prefix[bottom * (padded_width + 1) + left]
                + prefix[top * (padded_width + 1) + left];
            out[y * width + x] = total / (k * k) as f64;
        }
    }
    out
}

/// `np.gradient` on both axes.
fn gradients(image: &[f64], width: usize, height: usize) -> (Vec<f64>, Vec<f64>) {
    let mut gx = vec![0.0; width * height];
    let mut gy = vec![0.0; width * height];
    for y in 0..height {
        for x in 0..width {
            let index = y * width + x;
            gy[index] = if height == 1 {
                0.0
            } else if y == 0 {
                image[index + width] - image[index]
            } else if y == height - 1 {
                image[index] - image[index - width]
            } else {
                (image[index + width] - image[index - width]) / 2.0
            };
            gx[index] = if width == 1 {
                0.0
            } else if x == 0 {
                image[index + 1] - image[index]
            } else if x == width - 1 {
                image[index] - image[index - 1]
            } else {
                (image[index + 1] - image[index - 1]) / 2.0
            };
        }
    }
    (gx, gy)
}

fn down(image: &Frame) -> Frame {
    let height = image.height / 2 * 2;
    let width = image.width / 2 * 2;
    let mut pixels = vec![0.0; (width / 2) * (height / 2)];
    for y in 0..height / 2 {
        for x in 0..width / 2 {
            let at = |x: usize, y: usize| image.pixels[y * image.width + x];
            pixels[y * (width / 2) + x] = (at(2 * x, 2 * y)
                + at(2 * x + 1, 2 * y)
                + at(2 * x, 2 * y + 1)
                + at(2 * x + 1, 2 * y + 1))
                / 4.0;
        }
    }
    Frame::new(pixels, width / 2, height / 2)
}

fn sample(frame: &Frame, x: f64, y: f64) -> f64 {
    let x = x.clamp(0.0, (frame.width as f64 - 1.001).max(0.0));
    let y = y.clamp(0.0, (frame.height as f64 - 1.001).max(0.0));
    let x0 = x.floor() as usize;
    let y0 = y.floor() as usize;
    let x1 = (x0 + 1).min(frame.width - 1);
    let y1 = (y0 + 1).min(frame.height - 1);
    let fx = x - x0 as f64;
    let fy = y - y0 as f64;
    let at = |x: usize, y: usize| frame.pixels[y * frame.width + x];
    (at(x0, y0) * (1.0 - fx) + at(x1, y0) * fx) * (1.0 - fy)
        + (at(x0, y1) * (1.0 - fx) + at(x1, y1) * fx) * fy
}

fn pyramid(frame: &Frame) -> Vec<Frame> {
    let mut levels = vec![Frame::new(frame.pixels.clone(), frame.width, frame.height)];
    for _ in 1..PYRAMID_LEVELS {
        levels.push(down(levels.last().expect("pyramid level")));
    }
    levels
}

/// Up to 150 Shi-Tomasi corners where `mask` allows (or away from the middle).
fn seed_corners(gray: &Frame, mask: Option<&[u8]>) -> Vec<(f64, f64)> {
    let (gx, gy) = gradients(&gray.pixels, gray.width, gray.height);
    let width = gray.width;
    let height = gray.height;
    let sxx: Vec<f64> = gx.iter().map(|value| value * value).collect();
    let syy: Vec<f64> = gy.iter().map(|value| value * value).collect();
    let sxy: Vec<f64> = gx.iter().zip(&gy).map(|(x, y)| x * y).collect();
    let sxx = box_filter(&sxx, width, height, 1);
    let syy = box_filter(&syy, width, height, 1);
    let sxy = box_filter(&sxy, width, height, 1);
    let mut score = vec![0.0; width * height];
    for index in 0..score.len() {
        let half_trace = (sxx[index] + syy[index]) / 2.0;
        let spread = ((sxx[index] - syy[index]) / 2.0).powi(2) + sxy[index].powi(2);
        score[index] = half_trace - spread.max(0.0).sqrt();
    }
    let border = 3;
    for y in 0..height {
        for x in 0..width {
            if y < border
                || y >= height.saturating_sub(border)
                || x < border
                || x >= width.saturating_sub(border)
            {
                score[y * width + x] = 0.0;
            }
        }
    }
    let spacing = 3.max(python_round(width.min(height) as f64 / 18.0) as usize);
    let pick = |limit: usize, allowed: &[bool]| -> Vec<(f64, f64)> {
        if limit == 0 {
            return Vec::new();
        }
        let mut top = 0.0_f64;
        for index in 0..score.len() {
            if allowed[index] {
                top = top.max(score[index]);
            }
        }
        if top <= 0.0 {
            return Vec::new();
        }
        let threshold = top * 0.01;
        let mut candidates: Vec<(f64, usize, usize)> = Vec::new();
        for y in 0..height {
            for x in 0..width {
                let index = y * width + x;
                if allowed[index] && score[index] >= threshold {
                    candidates.push((score[index], x, y));
                }
            }
        }
        candidates.sort_by(|left, right| {
            right
                .0
                .partial_cmp(&left.0)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut taken = vec![false; (height / spacing + 2) * (width / spacing + 2)];
        let mut chosen: Vec<(usize, usize)> = Vec::new();
        let mut found = Vec::new();
        for (_, x, y) in candidates {
            let cx = x / spacing;
            let cy = y / spacing;
            if taken[cy * (width / spacing + 2) + cx] {
                continue;
            }
            let crowded = chosen.iter().any(|(px, py)| {
                (*px / spacing).abs_diff(cx) <= 1
                    && (*py / spacing).abs_diff(cy) <= 1
                    && ((x as isize - *px as isize).pow(2) + (y as isize - *py as isize).pow(2))
                        < (spacing * spacing) as isize
            });
            if crowded {
                continue;
            }
            chosen.push((x, y));
            taken[cy * (width / spacing + 2) + cx] = true;
            found.push((x as f64, y as f64));
            if found.len() >= limit {
                break;
            }
        }
        found
    };
    if let Some(mask) = mask {
        let allowed: Vec<bool> = mask.iter().map(|value| *value > 0).collect();
        return pick(CORNER_TARGET, &allowed);
    }
    let mut edge = vec![true; width * height];
    let y0 = python_round(height as f64 * 0.275) as usize;
    let y1 = python_round(height as f64 * 0.725) as usize;
    let x0 = python_round(width as f64 * 0.275) as usize;
    let x1 = python_round(width as f64 * 0.725) as usize;
    for y in y0..y1 {
        for x in x0..x1 {
            edge[y * width + x] = false;
        }
    }
    let mut points = pick(CORNER_TARGET, &edge);
    if points.len() < CORNER_TARGET * 6 / 10 {
        let inverse: Vec<bool> = edge.iter().map(|value| !value).collect();
        points.extend(pick(CORNER_TARGET - points.len(), &inverse));
    }
    points
}

/// Pyramidal Lucas-Kanade: where `points` of `previous` moved in `current`.
fn lk(
    previous: &[Frame],
    current: &[Frame],
    points: &[(f64, f64)],
) -> (Vec<(f64, f64)>, Vec<bool>) {
    let half = LK_WINDOW / 2;
    let offsets: Vec<f64> = (-(half as isize)..=half as isize)
        .map(|value| value as f64)
        .collect();
    let mut windows = Vec::with_capacity(LK_WINDOW * LK_WINDOW);
    for y in &offsets {
        for x in &offsets {
            windows.push((*x, *y));
        }
    }
    let mut flow = vec![(0.0, 0.0); points.len()];
    let mut ok = vec![true; points.len()];
    for level in (0..previous.len()).rev() {
        let scale = 2_f64.powi(level as i32);
        let a = &previous[level];
        let b = &current[level];
        let (gx, gy) = gradients(&a.pixels, a.width, a.height);
        let gx_frame = Frame::new(gx, a.width, a.height);
        let gy_frame = Frame::new(gy, a.width, a.height);
        for (index, point) in points.iter().enumerate() {
            let mut sum_xx = 0.0;
            let mut sum_yy = 0.0;
            let mut sum_xy = 0.0;
            let mut ia = Vec::with_capacity(windows.len());
            let mut ix = Vec::with_capacity(windows.len());
            let mut iy = Vec::with_capacity(windows.len());
            for (offset_x, offset_y) in &windows {
                let px = point.0 / scale + offset_x;
                let py = point.1 / scale + offset_y;
                ix.push(sample(&gx_frame, px, py));
                iy.push(sample(&gy_frame, px, py));
                ia.push(sample(a, px, py));
            }
            for (x, y) in ix.iter().zip(&iy) {
                sum_xx += x * x;
                sum_yy += y * y;
                sum_xy += x * y;
            }
            let determinant = sum_xx * sum_yy - sum_xy * sum_xy;
            if determinant <= 1e-6 * (LK_WINDOW * LK_WINDOW) as f64 {
                ok[index] = false;
            }
            let safe = if determinant.abs() > 1e-12 {
                determinant
            } else {
                1.0
            };
            for _ in 0..20 {
                let mut bx = 0.0;
                let mut by = 0.0;
                for (offset, (offset_x, offset_y)) in windows.iter().enumerate() {
                    let px = point.0 / scale + offset_x + flow[index].0;
                    let py = point.1 / scale + offset_y + flow[index].1;
                    let diff = ia[offset] - sample(b, px, py);
                    bx += diff * ix[offset];
                    by += diff * iy[offset];
                }
                let dx = (sum_yy * bx - sum_xy * by) / safe;
                let dy = (sum_xx * by - sum_xy * bx) / safe;
                flow[index].0 += dx;
                flow[index].1 += dy;
                if dx.abs().max(dy.abs()) < 0.01 {
                    break;
                }
            }
        }
        if level > 0 {
            for value in flow.iter_mut() {
                *value = (value.0 * 2.0, value.1 * 2.0);
            }
        }
    }
    let moved = points
        .iter()
        .zip(&flow)
        .map(|(point, flow)| (point.0 + flow.0, point.1 + flow.1))
        .collect();
    (moved, ok)
}

/// Gauss-Jordan with partial pivoting over an `n x (n+m)` augmented matrix.
fn solve_linear(mut rows: Vec<Vec<f64>>, n: usize, m: usize) -> Option<Vec<Vec<f64>>> {
    for column in 0..n {
        let mut pivot = column;
        for row in column + 1..n {
            if rows[row][column].abs() > rows[pivot][column].abs() {
                pivot = row;
            }
        }
        if rows[pivot][column].abs() < 1e-12 {
            return None;
        }
        rows.swap(column, pivot);
        let scale = rows[column][column];
        for value in rows[column][column..n + m].iter_mut() {
            *value /= scale;
        }
        for row in 0..n {
            if row == column {
                continue;
            }
            let factor = rows[row][column];
            if factor == 0.0 {
                continue;
            }
            let pivot_values = rows[column][column..n + m].to_vec();
            for (target, pivot) in rows[row][column..n + m].iter_mut().zip(&pivot_values) {
                *target -= pivot * factor;
            }
        }
    }
    Some(
        (0..n)
            .map(|row| (0..m).map(|rhs| rows[row][n + rhs]).collect())
            .collect(),
    )
}

#[derive(Clone, Copy)]
struct Similarity {
    a: f64,
    b: f64,
    tx: f64,
    ty: f64,
}

impl Similarity {
    fn identity() -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            tx: 0.0,
            ty: 0.0,
        }
    }

    fn apply(&self, point: (f64, f64)) -> (f64, f64) {
        (
            self.a * point.0 - self.b * point.1 + self.tx,
            self.b * point.0 + self.a * point.1 + self.ty,
        )
    }
}

fn similarity(start: &[(f64, f64)], end: &[(f64, f64)]) -> Similarity {
    let mut ata = vec![vec![0.0; 4]; 4];
    let mut atb = [0.0; 4];
    for (point, target) in start.iter().zip(end) {
        let (x, y) = *point;
        let (u, v) = *target;
        for (row, rhs) in [([x, -y, 1.0, 0.0], u), ([y, x, 0.0, 1.0], v)] {
            for i in 0..4 {
                for j in 0..4 {
                    ata[i][j] += row[i] * row[j];
                }
                atb[i] += row[i] * rhs;
            }
        }
    }
    let mut augmented = vec![vec![0.0; 5]; 4];
    for row in 0..4 {
        for column in 0..4 {
            augmented[row][column] = ata[row][column];
        }
        augmented[row][4] = atb[row];
    }
    let Some(solution) = solve_linear(augmented, 4, 1) else {
        return Similarity::identity();
    };
    Similarity {
        a: solution[0][0],
        b: solution[1][0],
        tx: solution[2][0],
        ty: solution[3][0],
    }
}

fn true_roll(start: &[(f64, f64)], end: &[(f64, f64)], fitted: f64) -> f64 {
    if start.len() < 6 {
        return fitted;
    }
    let mut ata = vec![vec![0.0; 3]; 3];
    let mut atb = vec![vec![0.0; 2]; 3];
    for (point, target) in start.iter().zip(end) {
        let row = [point.0, point.1, 1.0];
        for i in 0..3 {
            for j in 0..3 {
                ata[i][j] += row[i] * row[j];
            }
            atb[i][0] += row[i] * target.0;
            atb[i][1] += row[i] * target.1;
        }
    }
    let mut augmented = vec![vec![0.0; 5]; 3];
    for row in 0..3 {
        for column in 0..3 {
            augmented[row][column] = ata[row][column];
        }
        augmented[row][3] = atb[row][0];
        augmented[row][4] = atb[row][1];
    }
    let Some(solution) = solve_linear(augmented, 3, 2) else {
        return 0.0;
    };
    let across = solution[0][1].atan2(solution[0][0]);
    let down = (-solution[1][0]).atan2(solution[1][1]);
    if across * down <= 0.0 {
        return 0.0;
    }
    across.signum() * across.abs().min(down.abs()).min(fitted.abs())
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_by(|left, right| left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal));
    if values.is_empty() {
        return 0.0;
    }
    let middle = values.len() / 2;
    if values.len().is_multiple_of(2) {
        (values[middle - 1] + values[middle]) / 2.0
    } else {
        values[middle]
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        value ^ (value >> 31)
    }

    fn below(&mut self, limit: usize) -> usize {
        if limit == 0 {
            0
        } else {
            (self.next() % limit as u64) as usize
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Step {
    tx: f64,
    ty: f64,
    scale: f64,
    rotation: f64,
    inlier_ratio: f64,
}

fn solve_step(previous: &Frame, current: &Frame, mask: Option<&[u8]>) -> Step {
    let width = previous.width as f64;
    let height = previous.height as f64;
    let identity = Step {
        scale: 1.0,
        ..Step::default()
    };
    let corners = seed_corners(previous, mask);
    if corners.is_empty() {
        return identity;
    }
    let pa = pyramid(previous);
    let pb = pyramid(current);
    let (moved, ok_forward) = lk(&pa, &pb, &corners);
    let (back, ok_back) = lk(&pb, &pa, &moved);
    let mut start = Vec::new();
    let mut end = Vec::new();
    for index in 0..corners.len() {
        let flow_x = moved[index].0 - corners[index].0;
        let flow_y = moved[index].1 - corners[index].1;
        let keep = ok_forward[index]
            && ok_back[index]
            && (back[index].0 - corners[index].0)
                .abs()
                .max((back[index].1 - corners[index].1).abs())
                < 1.0
            && moved[index].0 >= 0.0
            && moved[index].1 >= 0.0
            && moved[index].0 < width
            && moved[index].1 < height
            && flow_x.abs().max(flow_y.abs()) <= width.min(height) * 0.5;
        if keep {
            start.push(corners[index]);
            end.push(moved[index]);
        }
    }
    if start.len() < 3 {
        return Step {
            inlier_ratio: if start.is_empty() { 0.0 } else { 0.15 },
            ..identity
        };
    }
    let mut rng = Rng(0x1E37_79B9);
    let mut best: Option<Vec<bool>> = None;
    let mut best_count = 0;
    for _ in 0..RANSAC_ITERS {
        let first = rng.below(start.len());
        let mut second = rng.below(start.len() - 1);
        if second >= first {
            second += 1;
        }
        let dx = start[first].0 - start[second].0;
        let dy = start[first].1 - start[second].1;
        if dx.hypot(dy) < 4.0 {
            continue;
        }
        let model = similarity(&[start[first], start[second]], &[end[first], end[second]]);
        let inliers: Vec<bool> = start
            .iter()
            .zip(&end)
            .map(|(point, target)| {
                let applied = model.apply(*point);
                (applied.0 - target.0).hypot(applied.1 - target.1) < RANSAC_INLIER_PX
            })
            .collect();
        let count = inliers.iter().filter(|value| **value).count();
        if count > best_count {
            best = Some(inliers);
            best_count = count;
        }
    }
    let Some(mut inliers) = best.filter(|_| best_count >= 3) else {
        let mut shift_x: Vec<f64> = end.iter().zip(&start).map(|(e, s)| e.0 - s.0).collect();
        let mut shift_y: Vec<f64> = end.iter().zip(&start).map(|(e, s)| e.1 - s.1).collect();
        return Step {
            tx: median(&mut shift_x),
            ty: median(&mut shift_y),
            scale: 1.0,
            rotation: 0.0,
            inlier_ratio: 0.2,
        };
    };
    for _ in 0..2 {
        let selected_start: Vec<(f64, f64)> = start
            .iter()
            .zip(&inliers)
            .filter_map(|(point, keep)| keep.then_some(*point))
            .collect();
        let selected_end: Vec<(f64, f64)> = end
            .iter()
            .zip(&inliers)
            .filter_map(|(point, keep)| keep.then_some(*point))
            .collect();
        let model = similarity(&selected_start, &selected_end);
        let refined: Vec<bool> = start
            .iter()
            .zip(&end)
            .map(|(point, target)| {
                let applied = model.apply(*point);
                (applied.0 - target.0).hypot(applied.1 - target.1) < RANSAC_INLIER_PX
            })
            .collect();
        if refined.iter().filter(|value| **value).count() < 3 {
            break;
        }
        inliers = refined;
    }
    let selected_start: Vec<(f64, f64)> = start
        .iter()
        .zip(&inliers)
        .filter_map(|(point, keep)| keep.then_some(*point))
        .collect();
    let selected_end: Vec<(f64, f64)> = end
        .iter()
        .zip(&inliers)
        .filter_map(|(point, keep)| keep.then_some(*point))
        .collect();
    let matrix = similarity(&selected_start, &selected_end);
    let centre_x = (width - 1.0) / 2.0;
    let centre_y = (height - 1.0) / 2.0;
    let tx = matrix.a * centre_x - matrix.b * centre_y + matrix.tx - centre_x;
    let ty = matrix.b * centre_x + matrix.a * centre_y + matrix.ty - centre_y;
    let limit = width.max(height) * 0.6;
    Step {
        tx: clamp(tx, -limit, limit),
        ty: clamp(ty, -limit, limit),
        scale: clamp(matrix.a.hypot(matrix.b), 0.8, 1.25),
        rotation: clamp(
            true_roll(&selected_start, &selected_end, matrix.b.atan2(matrix.a)),
            -0.2,
            0.2,
        ),
        inlier_ratio: inliers.iter().filter(|value| **value).count() as f64 / start.len() as f64,
    }
}

#[derive(Clone, Copy)]
struct ImageMotion {
    x_pixels: f64,
    y_pixels: f64,
}

#[derive(Clone, Copy)]
struct CameraMove {
    pan: f64,
    tilt: f64,
    dolly_zoom: f64,
    roll: f64,
}

struct TrackFrame {
    time: f64,
    image_motion: ImageMotion,
    camera_move: CameraMove,
    confidence: f64,
}

struct Solved {
    fps: f64,
    duration: f64,
    width: f64,
    height: f64,
    frames: Vec<TrackFrame>,
    average_confidence: f64,
}

fn people_at(people: Option<&PeopleFrames>, step: f64, index: usize) -> Option<&[Vec<[f64; 3]>]> {
    let people = people?;
    if people.is_empty() {
        return None;
    }
    let at = (index as f64 * step).round_ties_even() as usize;
    people.get(at).map(Vec::as_slice)
}

fn analyze_camera(
    frames: &[Frame],
    sample_fps: f64,
    width: i64,
    height: i64,
    people: Option<&PeopleFrames>,
    step: f64,
) -> Solved {
    let width_f = width as f64;
    let height_f = height as f64;
    let mut track: Vec<TrackFrame> = Vec::new();
    let mut reference: Option<Frame> = None;
    let mut ref_index = 0_usize;
    let mut base = (0.0, 0.0, 1.0, 0.0);
    let mut last = base;
    let mut scale_x = 1.0;
    let mut scale_y = 1.0;
    let mut last_gray: Option<Frame> = None;
    for (index, gray) in frames.iter().enumerate() {
        let mut confidence = 1.0;
        let current;
        if reference.is_none() {
            scale_x = width_f / gray.width as f64;
            scale_y = height_f / gray.height as f64;
            reference = Some(Frame::new(gray.pixels.clone(), gray.width, gray.height));
            ref_index = index;
            current = base;
        } else {
            let reference_frame = reference.as_ref().expect("reference frame");
            let mask = subject_mask(
                reference_frame.width,
                reference_frame.height,
                people_at(people, step, ref_index),
                0.25,
            );
            let mut step_result = solve_step(reference_frame, gray, mask.as_deref());
            let moved = step_result.tx.abs().max(step_result.ty.abs()) > REFERENCE_MAX_SHIFT
                || step_result.scale.ln().abs() > REFERENCE_MAX_ZOOM;
            if step_result.inlier_ratio < REFERENCE_MIN_INLIERS
                && last_gray.is_some()
                && ref_index != index.saturating_sub(1)
            {
                base = last;
                reference = last_gray.clone();
                ref_index = index.saturating_sub(1);
                let reference_frame = reference.as_ref().expect("reference frame");
                let mask = subject_mask(
                    reference_frame.width,
                    reference_frame.height,
                    people_at(people, step, ref_index),
                    0.25,
                );
                step_result = solve_step(reference_frame, gray, mask.as_deref());
            }
            confidence = clamp(step_result.inlier_ratio, 0.0, 1.0);
            current = (
                base.0 + step_result.tx * scale_x,
                base.1 + step_result.ty * scale_y,
                base.2 * step_result.scale,
                base.3 + step_result.rotation,
            );
            if moved || index - ref_index >= REFERENCE_MAX_FRAMES {
                base = current;
                reference = Some(Frame::new(gray.pixels.clone(), gray.width, gray.height));
                ref_index = index;
            }
        }
        let image_motion = ImageMotion {
            x_pixels: current.0 - last.0,
            y_pixels: current.1 - last.1,
        };
        track.push(TrackFrame {
            time: index as f64 / sample_fps,
            image_motion,
            camera_move: CameraMove {
                pan: -current.0 / width_f.max(1.0),
                tilt: -current.1 / height_f.max(1.0),
                dolly_zoom: current.2,
                roll: -current.3,
            },
            confidence,
        });
        last = current;
        last_gray = Some(Frame::new(gray.pixels.clone(), gray.width, gray.height));
    }
    let duration = if track.len() > 1 {
        (track.len() - 1) as f64 / sample_fps
    } else {
        0.0
    };
    let average_confidence =
        track.iter().map(|frame| frame.confidence).sum::<f64>() / track.len().max(1) as f64;
    Solved {
        fps: sample_fps,
        duration,
        width: width_f,
        height: height_f,
        frames: track,
        average_confidence,
    }
}

fn amount(track: &[f64], frames: &[TrackFrame], floor: f64) -> (f64, bool, Option<(f64, f64)>) {
    let end = *track.last().unwrap_or(&0.0);
    let peak = track
        .iter()
        .copied()
        .max_by(|left, right| {
            left.abs()
                .partial_cmp(&right.abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .unwrap_or(0.0);
    if peak.abs() >= floor && end.abs() < 0.4 * peak.abs() {
        return (peak, true, None);
    }
    if end.abs() < floor {
        return (0.0, false, None);
    }
    let last_time = frames
        .last()
        .map(|frame| frame.time.max(1e-6))
        .unwrap_or(1e-6);
    let passed = |part: f64| -> f64 {
        frames
            .iter()
            .zip(track)
            .find(|(_, value)| value.abs() >= part * end.abs() && *value * end > 0.0)
            .map(|(frame, _)| frame.time)
            .unwrap_or(0.0)
    };
    (
        end,
        false,
        Some((passed(0.2) / last_time, passed(0.8) / last_time)),
    )
}

fn pace(per_second: f64, slow: f64, fast: f64) -> &'static str {
    if per_second < slow {
        "slowly "
    } else if per_second > fast {
        "quickly "
    } else {
        ""
    }
}

fn span(value: f64) -> &'static str {
    let value = value.abs();
    if value < 0.08 {
        "a little"
    } else if value < 0.15 {
        "across about a tenth of the frame"
    } else if value < 0.3 {
        "across about a quarter of the frame"
    } else if value < 0.42 {
        "across about a third of the frame"
    } else if value < 0.65 {
        "across about half the frame"
    } else if value < 0.9 {
        "across most of the frame"
    } else {
        "across more than a full frame"
    }
}

fn describe_camera(camera: &Solved, seconds: Option<f64>) -> Value {
    if camera.frames.len() < 2 {
        return json!({"sentence": "", "moves": [], "confidence": 0.0, "reliable": false, "shake": 0.0});
    }
    let length = seconds
        .or(Some(camera.duration).filter(|value| *value != 0.0))
        .or(camera
            .frames
            .last()
            .map(|frame| frame.time)
            .filter(|value| *value != 0.0))
        .unwrap_or(1.0);
    let pan: Vec<f64> = camera
        .frames
        .iter()
        .map(|frame| frame.camera_move.pan)
        .collect();
    let tilt: Vec<f64> = camera
        .frames
        .iter()
        .map(|frame| -frame.camera_move.tilt)
        .collect();
    let zoom: Vec<f64> = camera
        .frames
        .iter()
        .map(|frame| frame.camera_move.dolly_zoom.max(1e-3).ln())
        .collect();
    let roll: Vec<f64> = camera
        .frames
        .iter()
        .map(|frame| frame.camera_move.roll.to_degrees())
        .collect();
    let confidence = camera.average_confidence;
    let mut moves: Vec<Value> = Vec::new();
    let mut parts: Vec<(f64, String)> = Vec::new();
    let mut timing: Vec<Option<(f64, f64)>> = Vec::new();
    for (name, track, words) in [
        ("pan", &pan, ("pans left", "pans right")),
        ("tilt", &tilt, ("tilts down", "tilts up")),
    ] {
        let (value, returns, when) = amount(track, &camera.frames, PAN_FLOOR);
        if value == 0.0 {
            continue;
        }
        let verb = if value > 0.0 { words.1 } else { words.0 };
        let text = if returns {
            format!("{verb} {} and comes back", span(value))
        } else if value.abs() / length > 0.7 {
            format!("whip-{verb} {}", span(value))
        } else {
            format!(
                "{}{verb} {}",
                pace(value.abs() / length, 0.05, 0.22),
                span(value)
            )
        };
        moves.push(json!({
            "move": name,
            "direction": verb.split_whitespace().nth(1).unwrap_or(""),
            "amount": round_to(value, 4),
            "returns": returns
        }));
        parts.push((value.abs(), text));
        timing.push(when);
    }
    let (value, returns, when) = amount(&zoom, &camera.frames, ZOOM_FLOOR);
    if value != 0.0 {
        let ratio = value.abs().exp();
        let verb = if value > 0.0 {
            "pushes in"
        } else {
            "pulls back"
        };
        let size = if ratio < 1.12 {
            " slightly"
        } else if ratio < 1.4 {
            ""
        } else {
            " a long way"
        };
        let text = if returns {
            format!("{verb} and returns")
        } else {
            format!("{}{verb}{size}", pace(value.abs() / length, 0.03, 0.15))
        };
        moves.push(json!({
            "move": "zoom",
            "direction": if value > 0.0 { "in" } else { "out" },
            "amount": round_to(value.exp(), 4),
            "returns": returns
        }));
        parts.push((value.abs() * 1.5, text));
        timing.push(when);
    }
    let (value, returns, when) = amount(&roll, &camera.frames, 4.0);
    if value != 0.0 {
        let text = format!(
            "rolls {} about {} degrees{}",
            if value > 0.0 {
                "clockwise"
            } else {
                "counter-clockwise"
            },
            value.abs().round_ties_even() as i64,
            if returns { " and back" } else { "" }
        );
        moves.push(json!({
            "move": "roll",
            "direction": if value > 0.0 { "clockwise" } else { "counter-clockwise" },
            "amount": round_to(value, 2),
            "returns": returns
        }));
        parts.push((value.abs() / 60.0, text));
        timing.push(when);
    }
    let width = camera.width.max(1.0);
    let height = camera.height.max(1.0);
    let dx: Vec<f64> = camera.frames[1..]
        .iter()
        .map(|frame| frame.image_motion.x_pixels / width)
        .collect();
    let dy: Vec<f64> = camera.frames[1..]
        .iter()
        .map(|frame| frame.image_motion.y_pixels / height)
        .collect();
    let near = (camera.fps * 0.25).round_ties_even().max(1.0) as usize;
    let rough = |track: &[f64]| -> f64 {
        if track.is_empty() {
            return 0.0;
        }
        let smooth: Vec<f64> = (0..track.len())
            .map(|index| {
                let start = index.saturating_sub(near);
                let end = (index + near + 1).min(track.len());
                let window = &track[start..end];
                window.iter().sum::<f64>() / window.len() as f64
            })
            .collect();
        (track
            .iter()
            .zip(&smooth)
            .map(|(value, average)| (value - average).powi(2))
            .sum::<f64>()
            / track.len() as f64)
            .sqrt()
    };
    let shake = rough(&dx).hypot(rough(&dy));
    parts.sort_by(|left, right| {
        right
            .0
            .partial_cmp(&left.0)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut sentence = if parts.is_empty() {
        if shake > SHAKE {
            "Handheld shot that holds its framing: the camera stays on one spot with a slight natural shake."
                .to_string()
        } else {
            "Locked-off static shot on a still camera.".to_string()
        }
    } else {
        let words: Vec<&str> = parts.iter().map(|(_, text)| text.as_str()).collect();
        let joined = if words.len() == 1 {
            words[0].to_string()
        } else {
            format!(
                "{} while it {}",
                words[..words.len() - 1].join(", "),
                words[words.len() - 1]
            )
        };
        format!("The camera {joined}.")
    };
    if !parts.is_empty() {
        let when = timing.iter().flatten().next().copied();
        if shake > SHAKE {
            sentence.push_str(" The move is handheld, with a slight natural shake.");
        } else if when.is_some_and(|(start, _)| start > 0.4) {
            sentence
                .push_str(" The move starts gently and gathers pace toward the end of the shot.");
        } else if when.is_some_and(|(_, end)| end < 0.6) {
            sentence.push_str(" The move is quickest at the start and then eases to a stop.");
        } else {
            sentence.push_str(" The move is smooth and continuous through the whole shot.");
        }
    }
    json!({
        "sentence": sentence,
        "moves": moves,
        "confidence": round_to(confidence, 4),
        "reliable": confidence >= 0.3,
        "shake": round_to(shake, 5)
    })
}

/// The camera sentence and its evidence for one video source.
pub(crate) fn camera_facts(
    path: &std::path::Path,
    width: i64,
    height: i64,
    fps: f64,
    range_in: Option<f64>,
    range_out: Option<f64>,
    people: Option<&PeopleFrames>,
) -> Result<Value, ControlError> {
    let (analysis_width, analysis_height) = analysis_size(width, height);
    let sample_fps = if fps > 0.0 { fps.min(12.0) } else { 12.0 };
    let raw = read_gray_frames(
        path,
        analysis_width,
        analysis_height,
        Some(sample_fps),
        range_in,
        range_out,
    )?;
    if raw.len() < 2 {
        return Err(ControlError::new(
            "no_frames",
            "No frames could be read from this clip.",
        ));
    }
    let frames: Vec<Frame> = raw
        .into_iter()
        .map(|pixels| Frame::new(pixels, analysis_width as usize, analysis_height as usize))
        .collect();
    let source_fps = if fps > 0.0 { fps } else { sample_fps };
    let step = source_fps / sample_fps;
    let solved = analyze_camera(&frames, sample_fps, width, height, people, step);
    let said = describe_camera(&solved, None);
    let end = solved.frames.last().map(|frame| frame.camera_move);
    let pan_pixels = end.map(|value| -value.pan * solved.width).unwrap_or(0.0);
    let tilt_pixels = end.map(|value| -value.tilt * solved.height).unwrap_or(0.0);
    let summary = json!({
        "panPixels": pan_pixels,
        "tiltPixels": tilt_pixels,
        "zoomRatio": end.map(|value| value.dolly_zoom).unwrap_or(1.0),
        "rollDegrees": end.map(|value| value.roll.to_degrees()).unwrap_or(0.0),
        "averageConfidence": solved.average_confidence
    });
    Ok(json!({
        "sentence": said["sentence"],
        "moves": said["moves"],
        "confidence": said["confidence"],
        "reliable": said["reliable"],
        "shake": said["shake"],
        "subject_masked": people.is_some_and(|frames| !frames.is_empty()),
        "samples": solved.frames.len(),
        "summary": summary
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rectangle_frame(width: usize, height: usize, left: f64) -> Frame {
        let mut pixels = vec![40.0; width * height];
        for y in 12..36 {
            for x in 0..width {
                let x = x as f64;
                if x >= left && x < left + 16.0 {
                    pixels[y * width + x as usize] = 220.0;
                }
            }
        }
        Frame::new(pixels, width, height)
    }

    #[test]
    fn analysis_size_follows_the_reference() {
        assert_eq!(analysis_size(1920, 1080), (384, 216));
        assert_eq!(analysis_size(1080, 1920), (216, 384));
        assert_eq!(analysis_size(0, 0), (384, 216));
    }

    #[test]
    fn a_locked_off_shot_says_static() {
        let frames: Vec<Frame> = (0..6).map(|_| rectangle_frame(64, 48, 20.0)).collect();
        let solved = analyze_camera(&frames, 12.0, 64, 48, None, 1.0);
        let said = describe_camera(&solved, None);
        assert_eq!(
            said["sentence"],
            "Locked-off static shot on a still camera."
        );
        assert_eq!(said["reliable"], true);
    }

    #[test]
    fn content_sliding_left_reads_as_a_pan_right() {
        let frames: Vec<Frame> = (0..8)
            .map(|index| rectangle_frame(64, 48, 36.0 - index as f64 * 3.0))
            .collect();
        let solved = analyze_camera(&frames, 12.0, 64, 48, None, 1.0);
        let said = describe_camera(&solved, None);
        let sentence = said["sentence"].as_str().unwrap();
        assert!(
            sentence.contains("pans right"),
            "unexpected sentence: {sentence}"
        );
        assert_eq!(said["moves"][0]["move"], "pan");
        assert_eq!(said["moves"][0]["direction"], "right");
    }

    #[test]
    fn subject_mask_opens_the_bottom_and_keeps_the_sides() {
        let people = vec![vec![[0.5, 0.4, 0.9], [0.55, 0.45, 0.9]]];
        let mask = subject_mask(64, 48, Some(&people), 0.25).expect("mask");
        assert_eq!(mask[0], 255);
        assert_eq!(mask[47 * 64 + 32], 0);
    }
}
