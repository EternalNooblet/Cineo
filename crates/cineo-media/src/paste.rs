//! The edit result's paste layer (lanes w24-edit, w24-edit2, w25-sky): a
//! Restyle's output registered to the picture and decontaminated at the matte,
//! an area edit's output joined in the gradient domain (the membrane), and the
//! Sky Replacement composites (v1 and v2). Ported from
//! `core/dashboard/generation/image_edit_service.py` and
//! `core/dashboard/generation/sky_replace.py` — the same numbers on the same
//! scipy / numpy conventions the reference's own outputs carry (verified
//! byte for byte by the gated cross-check test).

use serde_json::{json, Map, Value};

use crate::sky::{
    binary_erosion, grey_closing, luminance, reflect_index, round3, sky_both_sides, sky_horizon,
    distance_transform_edt, local_colour_sigmas, SKY_LINE_DARK, SKY_LINE_PX, SKY_TOL,
};

pub type Facts = Map<String, Value>;

// ---------- the reference's constants (image_edit_service.py) ----------
const MATTE_BLOCK: usize = 64;
const MATTE_SHIFT_MAX_REL: f64 = 0.04;
const DECONTAMINATE_PX: f64 = 5.0;
const MEMBRANE_COARSE_MIN: usize = 24;
const MEMBRANE_ITERS_COARSE: usize = 200;
const MEMBRANE_ITERS_FINE: usize = 24;
const MEMBRANE_TONE_CLIP: f32 = 12.0;
const MEMBRANE_LOCAL_PX: f32 = 3.0;

// ---------- the reference's constants (sky_replace.py) ----------
const PLATE_EDGE_PX: usize = 2;
const PLATE_DEAD_REL: f64 = 0.2;
const PLATE_DEAD_MAX: usize = 48;
const GRAIN_SIGMA: f64 = 1.5;
const SOFT_TARGET: f64 = 0.6;
const SOFT_SIGMAS: [f64; 8] = [0.0, 0.6, 0.9, 1.2, 1.6, 2.0, 2.5, 3.0];
const LINE_TOL: f64 = 18.0;
const SLOT_REACH_PX: i64 = 40;
const SLOT_TOL: f64 = 16.0;
const LINE_MIN_PX: i64 = 4;
const HORIZON_OPEN_PX: i64 = 6;
const HORIZON_RAMP_PX: f64 = 4.0;
const WATER_COLOUR_TOL: f64 = 18.0;
const WATER_REACH_PX: i64 = 6;
const HAZE_BELOW_PX: f64 = 5.0;
const WATER_GRAD: f64 = 9.0;
const WATER_TEXTURE: f64 = 3.2;

// ---------------------------------------------------------------------------
// General filters (scipy.ndimage semantics verified against scipy 1.18)
// ---------------------------------------------------------------------------

/// scipy `ndimage.binary_dilation` with the default cross structure,
/// `border_value = 0` and an optional `mask`. A mask element restricts only
/// whether that element can be *modified*: an element that is already True
/// (a seed) stays True even where the mask is False, and growth travels only
/// into mask-True elements (verified against scipy 1.18: an isolated mask-False
/// seed survives and seeds its mask-True neighbours; a mask-False gap between
/// two seeds stays blocked). So `next = current || (neighbours && mask)`.
pub(crate) fn binary_dilation(
    input: &[bool],
    width: usize,
    height: usize,
    iterations: usize,
    mask: Option<&[bool]>,
) -> Vec<bool> {
    let mut current = input.to_vec();
    for _ in 0..iterations {
        let mut next = vec![false; current.len()];
        for y in 0..height {
            for x in 0..width {
                let index = y * width + x;
                let mut neighbours = false;
                if y > 0 {
                    neighbours |= current[index - width];
                }
                if y + 1 < height {
                    neighbours |= current[index + width];
                }
                if x > 0 {
                    neighbours |= current[index - 1];
                }
                if x + 1 < width {
                    neighbours |= current[index + 1];
                }
                let growable = neighbours && mask.is_none_or(|mask| mask[index]);
                next[index] = current[index] || growable;
            }
        }
        current = next;
    }
    current
}

/// scipy `ndimage.binary_propagation`: the seeds stay, and every cell they
/// reach through the mask joins (a seed outside the mask still propagates).
pub(crate) fn binary_propagation(
    seed: &[bool],
    mask: &[bool],
    width: usize,
    height: usize,
) -> Vec<bool> {
    let mut current = seed.to_vec();
    loop {
        let dilated = binary_dilation(&current, width, height, 1, None);
        let mut changed = false;
        let mut next = current.clone();
        for index in 0..current.len() {
            if dilated[index] && mask[index] && !next[index] {
                next[index] = true;
                changed = true;
            }
        }
        if !changed {
            return next;
        }
        current = next;
    }
}

/// scipy `ndimage.binary_opening`: the erosion step first, then the dilation,
/// each `iterations` times (scipy's own order: `binary_dilation` of
/// `binary_erosion(input, iterations)`), cross structure, empty border.
pub(crate) fn binary_opening(
    input: &[bool],
    width: usize,
    height: usize,
    iterations: usize,
) -> Vec<bool> {
    let eroded = binary_erosion(input, width, height, iterations);
    binary_dilation(&eroded, width, height, iterations, None)
}

/// scipy `ndimage.maximum_filter` with a `size` x `size` square, origin
/// centred, `mode = "reflect"`.
pub(crate) fn maximum_filter2d(
    plane: &[f64],
    width: usize,
    height: usize,
    size: usize,
) -> Vec<f64> {
    let left = (size / 2) as i64;
    let right = size as i64 - 1 - left;
    let mut out = vec![0_f64; plane.len()];
    for y in 0..height {
        for x in 0..width {
            let mut best = f64::NEG_INFINITY;
            for dy in -left..=right {
                let source_y = reflect_index(y as i64 + dy, height) as usize;
                for dx in -left..=right {
                    let source_x = reflect_index(x as i64 + dx, width) as usize;
                    best = best.max(plane[source_y * width + source_x]);
                }
            }
            out[y * width + x] = best;
        }
    }
    out
}

/// scipy `ndimage.uniform_filter` with a `size` x `size` box, `mode =
/// "reflect"`.
pub(crate) fn uniform_filter(plane: &[f64], width: usize, height: usize, size: usize) -> Vec<f64> {
    let left = (size / 2) as i64;
    let right = size as i64 - 1 - left;
    let area = (size * size) as f64;
    let mut out = vec![0_f64; plane.len()];
    for y in 0..height {
        for x in 0..width {
            let mut sum = 0.0;
            for dy in -left..=right {
                let source_y = reflect_index(y as i64 + dy, height) as usize;
                for dx in -left..=right {
                    let source_x = reflect_index(x as i64 + dx, width) as usize;
                    sum += plane[source_y * width + source_x];
                }
            }
            out[y * width + x] = sum / area;
        }
    }
    out
}

/// The scipy `ndimage.gaussian_filter` order-1 kernel: `x * phi(x)` with the
/// order-0 kernel `phi` normalised to sum 1 (scipy 1.18's `_gaussian_kernel1d`
/// normalises first, then differentiates).
fn gaussian_derivative_kernel(sigma: f64) -> (Vec<f64>, i64) {
    let radius = (4.0 * sigma + 0.5) as i64;
    let count = (2 * radius + 1) as usize;
    let mut kernel = vec![0_f64; count];
    let mut total = 0.0;
    for (slot, value) in kernel.iter_mut().enumerate() {
        let offset = slot as f64 - radius as f64;
        *value = (-(offset * offset) / (2.0 * sigma * sigma)).exp();
        total += *value;
    }
    for (slot, value) in kernel.iter_mut().enumerate() {
        let offset = slot as f64 - radius as f64;
        *value = offset * *value / total;
    }
    (kernel, radius)
}

/// scipy `ndimage.gaussian_gradient_magnitude` (sigma per axis, `mode =
/// "reflect"`): the Gaussian derivative of every axis, the magnitude of their
/// sum of squares.
pub(crate) fn gaussian_gradient_magnitude(
    plane: &[f64],
    width: usize,
    height: usize,
    sigma: f64,
) -> Vec<f64> {
    let (kernel, radius) = gaussian_derivative_kernel(sigma);
    let mut gradient_x = vec![0_f64; plane.len()];
    for y in 0..height {
        for x in 0..width {
            let mut sum = 0.0;
            for (slot, weight) in kernel.iter().enumerate() {
                let offset = slot as i64 - radius;
                let source = reflect_index(x as i64 + offset, width) as usize;
                sum += weight * plane[y * width + source];
            }
            gradient_x[y * width + x] = sum;
        }
    }
    let mut out = vec![0_f64; plane.len()];
    for y in 0..height {
        for x in 0..width {
            let mut sum = 0.0;
            for (slot, weight) in kernel.iter().enumerate() {
                let offset = slot as i64 - radius;
                let source = reflect_index(y as i64 + offset, height) as usize;
                sum += weight * plane[source * width + x];
            }
            let gradient_y = sum;
            out[y * width + x] =
                (gradient_x[y * width + x] * gradient_x[y * width + x] + gradient_y * gradient_y)
                    .sqrt();
        }
    }
    out
}

/// scipy `ndimage.grey_erosion` with a `size` x `size` square (the default
/// structure scipy builds from `size` — verified: a 3x3 window, not the cross)
/// and `mode = "reflect"` (the reference only ever passes an odd size).
pub(crate) fn grey_erosion(plane: &[f64], width: usize, height: usize, size: usize) -> Vec<f64> {
    let left = (size / 2) as i64;
    let right = size as i64 - 1 - left;
    let mut out = vec![0_f64; plane.len()];
    for y in 0..height {
        for x in 0..width {
            let mut best = f64::INFINITY;
            for dy in -left..=right {
                let source_y = reflect_index(y as i64 + dy, height) as usize;
                for dx in -left..=right {
                    let source_x = reflect_index(x as i64 + dx, width) as usize;
                    best = best.min(plane[source_y * width + source_x]);
                }
            }
            out[y * width + x] = best;
        }
    }
    out
}

/// scipy `ndimage.distance_transform_edt(..., return_indices = True)`: the
/// exact Euclidean distance of every selected pixel to the nearest unselected
/// one, and the index of that nearest unselected pixel.
pub(crate) fn edt_indices(
    near: &[bool],
    width: usize,
    height: usize,
) -> (Vec<f64>, Vec<usize>) {
    const FAR: i128 = i128::MAX / 4;
    let count = width * height;
    // Pass 1: per column the squared distance and the row of the nearest
    // unselected pixel (the one above wins a tie, like the two-pass minimum).
    let mut column = vec![FAR; count];
    let mut site = vec![0_usize; count];
    for x in 0..width {
        let mut nearest: Option<i128> = None;
        for y in (0..height).rev() {
            let index = y * width + x;
            if !near[index] {
                nearest = Some(y as i128);
            }
            column[index] = nearest
                .map(|row| (row - y as i128) * (row - y as i128))
                .unwrap_or(FAR);
            site[index] = nearest.map(|row| row as usize).unwrap_or(0);
        }
        let mut nearest: Option<i128> = None;
        for y in 0..height {
            let index = y * width + x;
            if !near[index] {
                nearest = Some(y as i128);
            }
            if let Some(row) = nearest {
                let squared = (row - y as i128) * (row - y as i128);
                // `<=` not `<`: on an equal-distance tie scipy keeps the
                // upper site (verified against scipy 1.18: vertical ties pick
                // the nearer-up over the equidistant down).
                if squared <= column[index] {
                    column[index] = squared;
                    site[index] = row as usize;
                }
            }
        }
    }
    // Pass 2: the lower envelope of the column parabolas, per row; the winning
    // column and its site give the nearest unselected pixel.
    let mut out = vec![0_f64; count];
    let mut indices = vec![0_usize; count];
    let mut v = vec![0_usize; width];
    let mut z = vec![0_f64; width];
    for y in 0..height {
        let mut k = 0_usize;
        v[0] = 0;
        z[0] = f64::NEG_INFINITY;
        for q in 1..width {
            let sq = column[y * width + q];
            let site_v = column[y * width + v[k]];
            let denominator = 2.0 * (q as f64 - v[k] as f64);
            let mut s = ((sq as f64 + (q as f64) * (q as f64))
                - (site_v as f64 + (v[k] as f64) * (v[k] as f64)))
                / denominator;
            while s <= z[k] {
                k -= 1;
                let site_v = column[y * width + v[k]];
                let denominator = 2.0 * (q as f64 - v[k] as f64);
                s = ((sq as f64 + (q as f64) * (q as f64))
                    - (site_v as f64 + (v[k] as f64) * (v[k] as f64)))
                    / denominator;
            }
            k += 1;
            v[k] = q;
            z[k] = s;
        }
        let last = k;
        k = 0;
        for q in 0..width {
            while k < last && z[k + 1] < q as f64 {
                k += 1;
            }
            let winner = v[k];
            let sq = column[y * width + winner] as f64;
            let delta = q as f64 - winner as f64;
            out[y * width + q] = ((delta * delta + sq).max(0.0)).sqrt();
            indices[y * width + q] = site[y * width + winner] * width + winner;
        }
    }
    (out, indices)
}

/// numpy's `percentile` (linear interpolation between the closest ranks).
fn percentile(values: &[f64], quantile: f64) -> f64 {
    let mut sorted: Vec<f64> = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let count = sorted.len();
    if count == 1 {
        return sorted[0];
    }
    let position = quantile / 100.0 * (count as f64 - 1.0);
    let lower = position.floor() as usize;
    let upper = (position.ceil() as usize).min(count - 1);
    let fraction = position - lower as f64;
    sorted[lower] + (sorted[upper] - sorted[lower]) * fraction
}

/// scipy `ndimage.label` with an 8-connected structure (`np.ones((3, 3))`):
/// raster-order numbering like the 4-connected labelling.
fn label8(input: &[bool], width: usize, height: usize) -> (Vec<i32>, usize) {
    let mut labels = vec![0_i32; input.len()];
    let mut count = 0_usize;
    let mut stack = Vec::new();
    for start in 0..input.len() {
        if !input[start] || labels[start] != 0 {
            continue;
        }
        count += 1;
        labels[start] = count as i32;
        stack.push(start);
        while let Some(index) = stack.pop() {
            let x = index % width;
            let y = index / width;
            for dy in -1_i64..=1 {
                for dx in -1_i64..=1 {
                    let next_x = x as i64 + dx;
                    let next_y = y as i64 + dy;
                    if next_x < 0 || next_x >= width as i64 || next_y < 0 || next_y >= height as i64
                    {
                        continue;
                    }
                    let next = next_y as usize * width + next_x as usize;
                    if input[next] && labels[next] == 0 {
                        labels[next] = count as i32;
                        stack.push(next);
                    }
                }
            }
        }
    }
    (labels, count)
}

// ---------------------------------------------------------------------------
// register_output (w24-edit): the model's reframing measured and undone
// ---------------------------------------------------------------------------

/// A radix-2 in-place complex FFT (MATTE_BLOCK is a power of two); `inverse`
/// flips the sign and does not scale (the caller divides by the size).
fn fft_in_place(real: &mut [f64], imag: &mut [f64], inverse: bool) {
    let count = real.len();
    assert!(count.is_power_of_two(), "the block FFT needs a power of two");
    let mut j = 0_usize;
    for i in 1..count {
        let mut bit = count / 2;
        while j & bit != 0 {
            j ^= bit;
            bit /= 2;
        }
        j |= bit;
        if i < j {
            real.swap(i, j);
            imag.swap(i, j);
        }
    }
    let mut length = 2;
    while length <= count {
        let angle = if inverse {
            2.0 * std::f64::consts::PI / length as f64
        } else {
            -2.0 * std::f64::consts::PI / length as f64
        };
        let step_re = angle.cos();
        let step_im = angle.sin();
        let mut start = 0;
        while start < count {
            let mut w_re = 1.0;
            let mut w_im = 0.0;
            for offset in 0..length / 2 {
                let even = start + offset;
                let odd = even + length / 2;
                let t_re = w_re * real[odd] - w_im * imag[odd];
                let t_im = w_re * imag[odd] + w_im * real[odd];
                real[odd] = real[even] - t_re;
                imag[odd] = imag[even] - t_im;
                real[even] += t_re;
                imag[even] += t_im;
                let next_re = w_re * step_re - w_im * step_im;
                w_im = w_re * step_im + w_im * step_re;
                w_re = next_re;
            }
            start += length;
        }
        length *= 2;
    }
}

/// The 2D FFT of a square plane (the rows then the columns, like numpy's
/// `fft2`); `inverse` computes the scaled inverse.
fn fft2(plane: &[f64], count: usize, inverse: bool) -> (Vec<f64>, Vec<f64>) {
    let imag = vec![0_f64; plane.len()];
    fft2_complex(plane, &imag, count, inverse)
}

/// The 2D FFT of a complex plane (rows then columns); `inverse` scales by
/// 1 / (count x count) like numpy's `ifft2`.
fn fft2_complex(real: &[f64], imag: &[f64], count: usize, inverse: bool) -> (Vec<f64>, Vec<f64>) {
    let mut real = real.to_vec();
    let mut imag = imag.to_vec();
    for y in 0..count {
        let row = &mut real[y * count..(y + 1) * count];
        let row_imag = &mut imag[y * count..(y + 1) * count];
        fft_in_place(row, row_imag, inverse);
    }
    for x in 0..count {
        let mut column = vec![0_f64; count];
        let mut column_imag = vec![0_f64; count];
        for y in 0..count {
            column[y] = real[y * count + x];
            column_imag[y] = imag[y * count + x];
        }
        fft_in_place(&mut column, &mut column_imag, inverse);
        for y in 0..count {
            real[y * count + x] = column[y];
            imag[y * count + x] = column_imag[y];
        }
    }
    if inverse {
        let scale = 1.0 / (count * count) as f64;
        for value in &mut real {
            *value *= scale;
        }
        for value in &mut imag {
            *value *= scale;
        }
    }
    (real, imag)
}

/// The reference's `_block_shift`: `(dx, dy, peak)` that moves `b` onto `a`
/// (phase correlation of the two square luminance planes under a Hann window).
fn block_shift(a: &[f64], b: &[f64], count: usize) -> (f64, f64, f64) {
    let mean_a: f64 = a.iter().sum::<f64>() / count as f64 / count as f64;
    let mean_b: f64 = b.iter().sum::<f64>() / count as f64 / count as f64;
    // np.hanning(n) = 0.5 - 0.5 * cos(2 pi i / (n - 1)); the window is the
    // outer product, applied to both centred planes.
    let hanning: Vec<f64> = (0..count)
        .map(|index| {
            0.5 - 0.5 * (2.0 * std::f64::consts::PI * index as f64 / (count as f64 - 1.0)).cos()
        })
        .collect();
    let windowed = |plane: &[f64], mean: f64| -> Vec<f64> {
        let mut out = vec![0_f64; count * count];
        for y in 0..count {
            for x in 0..count {
                out[y * count + x] = (plane[y * count + x] - mean) * hanning[y] * hanning[x];
            }
        }
        out
    };
    let (fa_re, fa_im) = fft2(&windowed(a, mean_a), count, false);
    let (fb_re, fb_im) = fft2(&windowed(b, mean_b), count, false);
    let mut cross_re = vec![0_f64; fa_re.len()];
    let mut cross_im = vec![0_f64; fa_im.len()];
    for index in 0..fa_re.len() {
        // fa * conj(fb), then divided by |fa conj(fb)| + 1e-9
        let re = fa_re[index] * fb_re[index] + fa_im[index] * fb_im[index];
        let im = fa_im[index] * fb_re[index] - fa_re[index] * fb_im[index];
        let magnitude = (re * re + im * im).sqrt() + 1e-9;
        cross_re[index] = re / magnitude;
        cross_im[index] = im / magnitude;
    }
    let (corr_re, corr_im) = fft2_complex(&cross_re, &cross_im, count, true);
    let _ = corr_im;
    let mut best = 0_usize;
    let mut peak = f64::NEG_INFINITY;
    for (index, value) in corr_re.iter().enumerate() {
        if *value > peak {
            peak = *value;
            best = index;
        }
    }
    let iy = best / count;
    let ix = best % count;
    let dy = if iy < count / 2 {
        iy as f64
    } else {
        iy as f64 - count as f64
    };
    let dx = if ix < count / 2 {
        ix as f64
    } else {
        ix as f64 - count as f64
    };
    (dx, dy, peak)
}

/// Bilinear sampling with `mode = "nearest"` (the coordinates clamp to the
/// edge), per channel of an interleaved RGB plane.
fn sample_nearest(plane: &[f64], width: usize, height: usize, y: f64, x: f64) -> [f64; 3] {
    let y = y.clamp(0.0, (height - 1) as f64);
    let x = x.clamp(0.0, (width - 1) as f64);
    let y0 = y.floor() as usize;
    let x0 = x.floor() as usize;
    let y1 = (y0 + 1).min(height - 1);
    let x1 = (x0 + 1).min(width - 1);
    let wy = y - y0 as f64;
    let wx = x - x0 as f64;
    let mut out = [0_f64; 3];
    for channel in 0..3 {
        let top = plane[(y0 * width + x0) * 3 + channel] * (1.0 - wx)
            + plane[(y0 * width + x1) * 3 + channel] * wx;
        let bottom = plane[(y1 * width + x0) * 3 + channel] * (1.0 - wx)
            + plane[(y1 * width + x1) * 3 + channel] * wx;
        out[channel] = top * (1.0 - wy) + bottom * wy;
    }
    out
}

/// The reference's `register_output`: `piece` (crop-sized RGB) moved onto
/// `reference` by the shift measured on `keep` — per axis a line (offset +
/// scale) fitted to the block shifts. Returns the moved piece and the model's
/// mean move `[dx, dy]` (undone), or `None` when there is too little kept
/// detail to measure it.
pub fn register_output(
    reference: &[u8],
    piece: &[u8],
    width: usize,
    height: usize,
    keep: &[bool],
) -> (Vec<u8>, Option<[i64; 2]>) {
    let reference_lum = luminance(&reference.iter().map(|v| *v as f64).collect::<Vec<_>>());
    let piece_lum = luminance(&piece.iter().map(|v| *v as f64).collect::<Vec<_>>());
    let n = MATTE_BLOCK;
    let step = n / 2;
    let limit = MATTE_SHIFT_MAX_REL * (width.max(height)) as f64;
    let mut points: Vec<(f64, f64, f64, f64, f64)> = Vec::new();
    let mut y0 = 0;
    while y0 + n <= height {
        let mut x0 = 0;
        while x0 + n <= width {
            let mut kept = true;
            for y in y0..y0 + n {
                for x in x0..x0 + n {
                    if !keep[y * width + x] {
                        kept = false;
                    }
                }
            }
            if kept {
                // The block's detail: the reference luminance's std (ddof 0).
                let mut block = vec![0_f64; n * n];
                for y in y0..y0 + n {
                    for x in x0..x0 + n {
                        block[(y - y0) * n + x - x0] = reference_lum[y * width + x];
                    }
                }
                let mean: f64 = block.iter().sum::<f64>() / (n * n) as f64;
                let variance: f64 = block.iter().map(|v| (v - mean) * (v - mean)).sum::<f64>()
                    / (n * n) as f64;
                if variance.sqrt() >= 4.0 {
                    let mut other = vec![0_f64; n * n];
                    for y in y0..y0 + n {
                        for x in x0..x0 + n {
                            other[(y - y0) * n + x - x0] = piece_lum[y * width + x];
                        }
                    }
                    let (dx, dy, peak) = block_shift(&block, &other, n);
                    if peak >= 0.04 && dx.abs() <= limit && dy.abs() <= limit {
                        points.push((
                            x0 as f64 + n as f64 / 2.0,
                            y0 as f64 + n as f64 / 2.0,
                            dx,
                            dy,
                            peak,
                        ));
                    }
                }
            }
            x0 += step;
        }
        y0 += step;
    }
    if points.len() < 3 {
        return (piece.to_vec(), None);
    }
    // Per axis: a line (offset + scale) fitted to the block shifts, weighted
    // by the correlation peaks. One row/column of blocks: an offset only.
    let fit = |positions: &[f64], values: &[f64]| -> [f64; 2] {
        let weights: Vec<f64> = points.iter().map(|point| point.4).collect();
        let lowest = positions.iter().cloned().fold(f64::INFINITY, f64::min);
        let highest = positions.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        if (highest - lowest) < n as f64 {
            // np.average(values, weights)
            let mut numerator = 0.0;
            let mut denominator = 0.0;
            for (value, weight) in values.iter().zip(&weights) {
                numerator += value * weight;
                denominator += weight;
            }
            return [numerator / denominator, 0.0];
        }
        // Weighted least squares through the normal equations.
        let mut a00 = 0.0;
        let mut a01 = 0.0;
        let mut a11 = 0.0;
        let mut b0 = 0.0;
        let mut b1 = 0.0;
        for (index, position) in positions.iter().enumerate() {
            let weight = weights[index];
            let scaled = weight * weight;
            a00 += scaled;
            a01 += scaled * position;
            a11 += scaled * position * position;
            b0 += scaled * values[index];
            b1 += scaled * position * values[index];
        }
        let determinant = a00 * a11 - a01 * a01;
        [
            (a11 * b0 - a01 * b1) / determinant,
            (a00 * b1 - a01 * b0) / determinant,
        ]
    };
    let positions_x: Vec<f64> = points.iter().map(|point| point.0).collect();
    let positions_y: Vec<f64> = points.iter().map(|point| point.1).collect();
    let values_dx: Vec<f64> = points.iter().map(|point| point.2).collect();
    let values_dy: Vec<f64> = points.iter().map(|point| point.3).collect();
    let axis_x = fit(&positions_x, &values_dx);
    let axis_y = fit(&positions_y, &values_dy);
    // Move the piece: sample it at (x - fitted(x), y - fitted(y)).
    let source: Vec<f64> = piece.iter().map(|v| *v as f64).collect();
    let mut moved = vec![0_u8; piece.len()];
    for y in 0..height {
        for x in 0..width {
            let sx = x as f64 - (axis_x[0] + axis_x[1] * x as f64);
            let sy = y as f64 - (axis_y[0] + axis_y[1] * y as f64);
            let values = sample_nearest(&source, width, height, sy, sx);
            for channel in 0..3 {
                moved[(y * width + x) * 3 + channel] =
                    (values[channel]).round_ties_even().clamp(0.0, 255.0) as u8;
            }
        }
    }
    // The model's own mean move (px right, px down) that was undone.
    let mean_x: f64 = (0..width)
        .map(|x| axis_x[0] + axis_x[1] * x as f64)
        .sum::<f64>()
        / width as f64;
    let mean_y: f64 = (0..height)
        .map(|y| axis_y[0] + axis_y[1] * y as f64)
        .sum::<f64>()
        / height as f64;
    (
        moved,
        Some([
            -mean_x.round_ties_even() as i64,
            -mean_y.round_ties_even() as i64,
        ]),
    )
}

/// The reference's `decontaminate`: the matte's band within `depth` px of the
/// kept area takes the colour of the nearest output pixel deeper inside
/// (Photoshop's Decontaminate Colors).
pub fn decontaminate(piece: &[u8], alpha: &[u8], width: usize, height: usize) -> Vec<u8> {
    let inside: Vec<bool> = alpha.iter().map(|value| *value > 0).collect();
    let kept: Vec<bool> = alpha.iter().map(|value| *value < 128).collect();
    if !inside.iter().any(|value| *value) || !kept.iter().any(|value| *value) {
        return piece.to_vec();
    }
    let solid: Vec<bool> = alpha.iter().map(|value| *value >= 128).collect();
    let distances = distance_transform_edt(&solid, width, height);
    let deep: Vec<bool> = (0..inside.len())
        .map(|index| inside[index] && distances[index] > DECONTAMINATE_PX)
        .collect();
    if !deep.iter().any(|value| *value) {
        return piece.to_vec();
    }
    let shallow: Vec<bool> = deep.iter().map(|value| !*value).collect();
    let (_, indices) = edt_indices(&shallow, width, height);
    let mut out = piece.to_vec();
    for index in 0..inside.len() {
        if inside[index] && !deep[index] {
            let source = indices[index];
            for channel in 0..3 {
                out[index * 3 + channel] = piece[source * 3 + channel];
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// membrane: the gradient-domain join of an area edit
// ---------------------------------------------------------------------------

/// The reference's `_edge_weight`: 1 on the first pixel inside `inside`'s
/// edge, falling linearly to 0 at `depth` px (4-neighbour erosion rounds; the
/// array border counts as inside).
fn edge_weight(inside: &[bool], depth: f32, width: usize, height: usize) -> Vec<f32> {
    let mut weight = vec![0_f32; inside.len()];
    let mut current = inside.to_vec();
    for step in 0..depth as usize {
        let eroded: Vec<bool> = (0..inside.len())
            .map(|index| {
                let x = index % width;
                let y = index / width;
                // np.pad(cur, 1, mode = "edge"): out of bounds reads the edge.
                let up = if y > 0 {
                    current[index - width]
                } else {
                    current[index]
                };
                let down = if y + 1 < height {
                    current[index + width]
                } else {
                    current[index]
                };
                let left = if x > 0 { current[index - 1] } else { current[index] };
                let right = if x + 1 < width {
                    current[index + 1]
                } else {
                    current[index]
                };
                current[index] && up && down && left && right
            })
            .collect();
        // np.float32(1.0 - k / depth): the division runs in f64, the cast after.
        let level = (1.0 - step as f64 / f64::from(depth)) as f32;
        for index in 0..inside.len() {
            if current[index] && !eroded[index] {
                weight[index] = level;
            }
        }
        current = eroded;
    }
    weight
}

/// One pyramid level of [`laplace_fill`]: the known mask, the inside set, the
/// plane's values and its size.
type LaplaceLevel = (Vec<bool>, Vec<bool>, Vec<f32>, usize, usize);

/// The reference's `_laplace_fill`: harmonic `M` on `inside` with `M = values`
/// on `known` (3-channel float32), coarse-to-fine Jacobi on a 2x pyramid;
/// pixels neither known nor inside are free (zero-flux at the box edge).
fn laplace_fill(
    values: &[f32],
    known: &[bool],
    inside: &[bool],
    width: usize,
    height: usize,
) -> Vec<f32> {
    let mut levels: Vec<LaplaceLevel> = Vec::new();
    let (mut k, mut i, mut d) = (known.to_vec(), inside.to_vec(), values.to_vec());
    let (mut w, mut h) = (width, height);
    while w.min(h) > MEMBRANE_COARSE_MIN {
        levels.push((k.clone(), i.clone(), d.clone(), w, h));
        let (next_w, next_h) = (w.div_ceil(2), h.div_ceil(2));
        let (pw, ph) = (next_w * 2, next_h * 2);
        let mut pk = vec![false; pw * ph];
        let mut pi = vec![false; pw * ph];
        let mut pd = vec![0_f32; pw * ph * 3];
        for y in 0..h {
            for x in 0..w {
                pk[y * pw + x] = k[y * w + x];
                pi[y * pw + x] = i[y * w + x];
                for channel in 0..3 {
                    pd[(y * pw + x) * 3 + channel] = d[(y * w + x) * 3 + channel];
                }
            }
        }
        let mut nk = vec![false; next_w * next_h];
        let mut ni = vec![false; next_w * next_h];
        let mut nd = vec![0_f32; next_w * next_h * 3];
        for y in 0..next_h {
            for x in 0..next_w {
                let target = y * next_w + x;
                let mut count = 0_usize;
                let mut sums = [0_f32; 3];
                for dy in 0..2 {
                    for dx in 0..2 {
                        let source = (y * 2 + dy) * pw + x * 2 + dx;
                        if pk[source] {
                            count += 1;
                            for channel in 0..3 {
                                sums[channel] += pd[source * 3 + channel];
                            }
                        }
                    }
                }
                nk[target] = count > 0;
                let divisor = count.max(1) as f32;
                for channel in 0..3 {
                    nd[target * 3 + channel] = sums[channel] / divisor;
                }
            }
        }
        // `i = pi.any & ~k` — the any() must run over every sub-pixel.
        for y in 0..next_h {
            for x in 0..next_w {
                let target = y * next_w + x;
                let mut any = false;
                for dy in 0..2 {
                    for dx in 0..2 {
                        any |= pi[(y * 2 + dy) * pw + x * 2 + dx];
                    }
                }
                ni[target] = any && !nk[target];
            }
        }
        k = nk;
        i = ni;
        d = nd;
        w = next_w;
        h = next_h;
    }
    levels.push((k, i, d, w, h));
    let mut m: Option<(Vec<f32>, usize)> = None;
    for (level, (k, _i, d, w, h)) in levels.iter().enumerate().rev() {
        let (w, h) = (*w, *h);
        // Coarse-to-fine: the known pixels take their values, the free ones
        // start from the upsampled coarse answer (np.repeat 2x, cropped).
        let mut next = match &m {
            Some((previous, pw)) => (0..w * h * 3)
                .map(|index| {
                    let y = index / (w * 3);
                    let x = (index % (w * 3)) / 3;
                    let c = index % 3;
                    previous[((y / 2) * pw + x / 2) * 3 + c]
                })
                .collect(),
            None => vec![0_f32; w * h * 3],
        };
        for index in 0..w * h {
            for channel in 0..3 {
                if k[index] {
                    next[index * 3 + channel] = d[index * 3 + channel];
                }
            }
        }
        let iterations = if level + 1 == levels.len() {
            // the coarsest level (the last one built) takes the long solve,
            // like the reference's `enumerate(reversed(levels))` giving li = 0
            // to the coarsest level
            MEMBRANE_ITERS_COARSE
        } else {
            MEMBRANE_ITERS_FINE
        };
        let mut free = vec![false; w * h];
        for index in 0..w * h {
            free[index] = !k[index];
        }
        let mut average = vec![0_f32; next.len()];
        for _ in 0..iterations {
            for index in 0..w * h {
                if !free[index] {
                    continue;
                }
                let x = index % w;
                let y = index / w;
                for channel in 0..3 {
                    // the plane is interleaved: pixel (y, x) channel c sits at
                    // (y * w + x) * 3 + c
                    let take = |y: usize, x: usize| next[(y * w + x) * 3 + channel];
                    let up = take(y.saturating_sub(1), x);
                    let down = take((y + 1).min(h - 1), x);
                    let left = take(y, x.saturating_sub(1));
                    let right = take(y, (x + 1).min(w - 1));
                    average[index * 3 + channel] = (up + down + left + right) * 0.25;
                }
            }
            for index in 0..w * h {
                if free[index] {
                    for channel in 0..3 {
                        next[index * 3 + channel] = average[index * 3 + channel];
                    }
                }
            }
        }
        m = Some((next, w));
    }
    m.map(|(values, _)| values).unwrap_or_default()
}

/// The reference's `membrane`: the gradient-domain correction for `piece`
/// (crop-sized, colour-matched) pasted over `reference` through `alpha`:
/// float32 `width` x `height` x 3, zero where nothing is selected, or `None`
/// when the selection has no ring inside the crop.
pub fn membrane(
    reference: &[u8],
    piece: &[u8],
    alpha: &[u8],
    width: usize,
    height: usize,
) -> Option<Vec<f32>> {
    let selected: Vec<bool> = alpha.iter().map(|value| *value > 0).collect();
    let dilated = binary_dilation(&selected, width, height, 1, None);
    let ring: Vec<bool> = (0..selected.len())
        .map(|index| dilated[index] && !selected[index])
        .collect();
    if !ring.iter().any(|value| *value) || !selected.iter().any(|value| *value) {
        return None;
    }
    let mut min_x = width;
    let mut min_y = height;
    let mut max_x = 0;
    let mut max_y = 0;
    for (index, grown) in dilated.iter().enumerate() {
        if !*grown {
            continue;
        }
        let x = index % width;
        let y = index / width;
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    let (box_w, box_h) = (max_x - min_x + 1, max_y - min_y + 1);
    // diff = reference - piece (float32) over the box.
    let mut diff = vec![0_f32; box_w * box_h * 3];
    let mut rg = vec![false; box_w * box_h];
    let mut s = vec![false; box_w * box_h];
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let source = y * width + x;
            let target = (y - min_y) * box_w + (x - min_x);
            rg[target] = ring[source];
            s[target] = selected[source];
            for channel in 0..3 {
                diff[target * 3 + channel] =
                    f32::from(reference[source * 3 + channel]) - f32::from(piece[source * 3 + channel]);
            }
        }
    }
    // The per-channel median of the ring's differences.
    let mut median = [0_f32; 3];
    for channel in 0..3 {
        let mut values: Vec<f32> = (0..box_w * box_h)
            .filter(|index| rg[*index])
            .map(|index| diff[index * 3 + channel])
            .collect();
        values.sort_by(f32::total_cmp);
        let count = values.len();
        median[channel] = if count % 2 == 1 {
            values[count / 2]
        } else {
            (values[count / 2 - 1] + values[count / 2]) / 2.0
        };
    }
    // np.clip(diff, med - T, med + T): the bounds are f32 arithmetic on the median.
    let tone_ring: Vec<f32> = diff
        .iter()
        .enumerate()
        .map(|(index, value)| {
            let channel = index % 3;
            value.clamp(median[channel] - MEMBRANE_TONE_CLIP, median[channel] + MEMBRANE_TONE_CLIP)
        })
        .collect();
    let resid_ring: Vec<f32> = diff
        .iter()
        .zip(&tone_ring)
        .map(|(value, tone)| value - tone)
        .collect();
    let tone_values: Vec<f32> = (0..box_w * box_h * 3)
        .map(|index| if rg[index / 3] { tone_ring[index] } else { 0.0 })
        .collect();
    let local_values: Vec<f32> = (0..box_w * box_h * 3)
        .map(|index| if rg[index / 3] { resid_ring[index] } else { 0.0 })
        .collect();
    let tone = laplace_fill(&tone_values, &rg, &s, box_w, box_h);
    let local = laplace_fill(&local_values, &rg, &s, box_w, box_h);
    let weight = edge_weight(&s, MEMBRANE_LOCAL_PX, box_w, box_h);
    let mut out = vec![0_f32; width * height * 3];
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let target = (y - min_y) * box_w + (x - min_x);
            if !s[target] {
                continue;
            }
            let destination = (y * width + x) * 3;
            for channel in 0..3 {
                out[destination + channel] =
                    tone[target * 3 + channel] + local[target * 3 + channel] * weight[target];
            }
        }
    }
    Some(out)
}
// ---------------------------------------------------------------------------
// The Sky Replacement settings (the recorded `options.sky`)
// ---------------------------------------------------------------------------

/// The reference reads every setting with `.get` and a default, so an old
/// recipe without a key keeps the reference's own default. `v2` records that
/// the dict carries `haze` or `reflect` (the reference's `SKY_V2_KEYS & set(sky)`).
pub struct SkySettings {
    pub shift_edge: i64,
    pub fade_edge: f64,
    pub brightness: f64,
    pub temperature: f64,
    pub lighting_mode: String,
    pub lighting: f64,
    pub color: f64,
    pub haze: f64,
    pub reflect: f64,
    pub v2: bool,
}

impl SkySettings {
    pub fn from_value(value: &Value) -> Self {
        let number = |key: &str| -> f64 {
            value
                .get(key)
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
        };
        let shift_edge = match value.get("shift_edge") {
            Some(entry) => entry
                .as_i64()
                .or_else(|| entry.as_f64().map(|value| value.trunc() as i64))
                .unwrap_or(0),
            None => 0,
        };
        Self {
            shift_edge,
            fade_edge: number("fade_edge"),
            brightness: number("brightness"),
            temperature: number("temperature"),
            lighting_mode: value
                .get("lighting_mode")
                .and_then(Value::as_str)
                .unwrap_or("multiply")
                .to_string(),
            lighting: number("lighting"),
            color: number("color"),
            haze: number("haze"),
            reflect: number("reflect"),
            v2: value.get("haze").is_some() || value.get("reflect").is_some(),
        }
    }
}

fn plane_f64(image: &[u8]) -> Vec<f64> {
    image.iter().map(|value| *value as f64).collect()
}

fn to_u8(plane: &[f64]) -> Vec<u8> {
    plane
        .iter()
        .map(|value| value.round_ties_even().clamp(0.0, 255.0) as u8)
        .collect()
}

fn norm3(a: f64, b: f64, c: f64) -> f64 {
    (a * a + b * b + c * c).sqrt()
}

fn luminance_of(mean: &[f64; 3]) -> f64 {
    mean[0] * 0.299 + mean[1] * 0.587 + mean[2] * 0.114
}

/// Temporary cross-check dump: with `CINEO_PASTE_DUMP_DIR` and
/// `CINEO_PASTE_DUMP_STEM` set, writes `values` as native-endian f64 to
/// `<dir>/<stem>.<suffix>.f64` so a Python probe can diff every stage.
fn paste_dump(suffix: &str, values: &[f64]) {
    let dir = match std::env::var("CINEO_PASTE_DUMP_DIR") {
        Ok(dir) => dir,
        Err(_) => return,
    };
    let stem = std::env::var("CINEO_PASTE_DUMP_STEM").unwrap_or_else(|_| "case".to_string());
    let mut bytes = Vec::with_capacity(values.len() * 8);
    for value in values {
        bytes.extend_from_slice(&value.to_ne_bytes());
    }
    let _ = std::fs::write(
        std::path::Path::new(&dir).join(format!("{stem}.{suffix}.f64")),
        bytes,
    );
}

/// The reference's `sky_composite` (v1): Photoshop Sky Replacement on the
/// whole picture — the matte moved by Shift Edge and faded by Fade Edge, the
/// new sky by Brightness and Temperature, the edge decontaminated, the
/// foreground harmonised by Lighting and Colour. Returns the RGB result, the
/// new alpha and the facts.
pub fn sky_composite(
    source: &[u8],
    piece: &[u8],
    alpha: &[u8],
    width: usize,
    height: usize,
    sky: &SkySettings,
) -> (Vec<u8>, Vec<u8>, Facts) {
    let count = width * height;
    let src = plane_f64(source);
    let mut new = plane_f64(piece);
    let a0: Vec<f64> = alpha.iter().map(|value| *value as f64 / 255.0).collect();
    let sky_px: Vec<bool> = a0.iter().map(|value| *value >= 0.5).collect();
    let any_sky = sky_px.iter().any(|value| *value);
    let old = if any_sky {
        let core = binary_erosion(&sky_px, width, height, 2);
        let weight: Vec<f64> = core.iter().map(|value| *value as usize as f64).collect();
        local_colour_sigmas(&src, &weight, width, height, &[4.0, 12.0, 40.0, 120.0])
    } else {
        src.clone()
    };
    let lum_src = luminance(&src);
    let lum_old = luminance(&old);
    let closed = grey_closing(&lum_src, width, height, 2 * SKY_LINE_PX + 1);
    let both = sky_both_sides(&sky_px, width, height);
    let thin: Vec<bool> = (0..count)
        .map(|index| {
            closed[index] - lum_src[index] > SKY_LINE_DARK
                && lum_old[index] - lum_src[index] > SKY_LINE_DARK
                && both[index]
        })
        .collect();
    let (_lowest, _line, local) = sky_horizon(&sky_px, width, height);
    let upper: Vec<bool> = (0..count)
        .map(|index| (index / width) as i64 <= local[index % width])
        .collect();
    let oldness: Vec<bool> = (0..count)
        .map(|index| {
            let delta = [
                src[index * 3] - old[index * 3],
                src[index * 3 + 1] - old[index * 3 + 1],
                src[index * 3 + 2] - old[index * 3 + 2],
            ];
            norm3(delta[0], delta[1], delta[2]) < SKY_TOL && !thin[index]
        })
        .collect();
    let shift = sky.shift_edge;
    let mut a = a0.clone();
    if shift > 0 {
        // The old-sky pixels go over to the new sky up to 3 x Shift Edge
        // away, grown only through pixels that read as the old sky.
        let grow_mask: Vec<bool> = (0..count).map(|index| oldness[index] || sky_px[index]).collect();
        let dilated = binary_dilation(&sky_px, width, height, (3 * shift) as usize, Some(&grow_mask));
        for index in 0..count {
            if dilated[index] && oldness[index] {
                a[index] = 1.0;
            }
        }
        let now: Vec<bool> = a.iter().map(|value| *value >= 0.5).collect();
        let reach = binary_dilation(&now, width, height, (3 * shift) as usize, None);
        let near: Vec<bool> = (0..count).map(|index| reach[index] && !now[index]).collect();
        let solid_dilated = binary_dilation(&now, width, height, (3 * shift + 2) as usize, None);
        let solid: Vec<bool> = solid_dilated.iter().map(|value| !*value).collect();
        if near.iter().any(|value| *value) && solid.iter().any(|value| *value) {
            let shallow: Vec<bool> = solid.iter().map(|value| !*value).collect();
            let (_, indices) = edt_indices(&shallow, width, height);
            let mut share = vec![0_f64; count];
            for index in 0..count {
                let source_index = indices[index];
                let bf: [f64; 3] = [
                    old[index * 3] - src[source_index * 3],
                    old[index * 3 + 1] - src[source_index * 3 + 1],
                    old[index * 3 + 2] - src[source_index * 3 + 2],
                ];
                let delta: [f64; 3] = [
                    src[index * 3] - src[source_index * 3],
                    src[index * 3 + 1] - src[source_index * 3 + 1],
                    src[index * 3 + 2] - src[source_index * 3 + 2],
                ];
                let dot: f64 =
                    (0..3).map(|channel| delta[channel] * bf[channel]).sum::<f64>();
                let squared: f64 = (0..3).map(|channel| bf[channel] * bf[channel]).sum::<f64>();
                let value = (dot / squared.max(1.0)).clamp(0.0, 1.0);
                share[index] = if norm3(bf[0], bf[1], bf[2]) > 30.0 {
                    value
                } else {
                    0.0
                };
            }
            let mixed: Vec<bool> = (0..count)
                .map(|index| share[index] > 0.1 && !thin[index])
                .collect();
            let rim_dilated = binary_dilation(&now, width, height, shift as usize, Some(&mixed));
            for index in 0..count {
                let rim = upper[index] || (rim_dilated[index] && !now[index]);
                if near[index] && !thin[index] && rim {
                    a[index] = a[index].max(share[index]);
                }
            }
        }
    } else if shift < 0 {
        a = grey_erosion(&a, width, height, (-2 * shift + 1) as usize);
    }
    let fade = sky.fade_edge;
    if fade > 0.0 {
        let blurred = crate::sky::gaussian_filter(&a, width, height, fade * 0.5);
        for index in 0..count {
            a[index] = a[index].min(blurred[index]);
        }
    }
    paste_dump("a", &a);
    let bright = sky.brightness / 100.0;
    let temp = sky.temperature / 100.0;
    for index in 0..count {
        for channel in 0..3 {
            let value = new[index * 3 + channel] * (1.0 + 0.5 * bright)
                + [20.0, 0.0, -20.0][channel] * temp;
            new[index * 3 + channel] = value.clamp(0.0, 255.0);
        }
    }
    paste_dump("new", &new);
    // Decontaminate Colors: the subject's own colours spread out under the
    // soft edge.
    let band: Vec<bool> = a.iter().map(|value| *value > 0.02).collect();
    let mut fg = src.clone();
    let solid: Vec<bool> = a.iter().map(|value| *value <= 0.02).collect();
    if band.iter().any(|value| *value) && solid.iter().any(|value| *value) {
        let shallow: Vec<bool> = solid.iter().map(|value| !*value).collect();
        let (_, indices) = edt_indices(&shallow, width, height);
        for index in 0..count {
            if band[index] {
                let source_index = indices[index];
                for channel in 0..3 {
                    fg[index * 3 + channel] = src[source_index * 3 + channel];
                }
            }
        }
    }
    paste_dump("fg_decon", &fg);
    let mut facts = Facts::new();
    facts.insert("shift_edge".into(), json!(shift));
    facts.insert("fade_edge".into(), json!(fade));
    let light = sky.lighting / 100.0;
    let colour = sky.color / 100.0;
    if (light > 0.0 || colour > 0.0) && any_sky {
        let weight: Vec<f64> = a.iter().map(|value| value.clamp(0.0, 1.0)).collect();
        let mut mean_new = [0_f64; 3];
        let mut mean_old = [0_f64; 3];
        let mut weight_sum = 0.0_f64;
        let mut sky_sum = 0.0_f64;
        for index in 0..count {
            weight_sum += weight[index];
            if sky_px[index] {
                sky_sum += 1.0;
            }
            for channel in 0..3 {
                mean_new[channel] += new[index * 3 + channel] * weight[index];
                if sky_px[index] {
                    mean_old[channel] += src[index * 3 + channel];
                }
            }
        }
        for channel in 0..3 {
            mean_new[channel] /= weight_sum.max(1e-6);
            mean_old[channel] /= sky_sum.max(1.0);
        }
        let ratio = ((luminance_of(&mean_new) + 8.0) / (luminance_of(&mean_old) + 8.0))
            .clamp(0.25, 4.0);
        let mode = &sky.lighting_mode;
        let extreme = if mode == "multiply" {
            ratio.min(1.0)
        } else {
            ratio.max(1.0)
        };
        let gain = 1.0 + light * (extreme - 1.0) * 0.6;
        for index in 0..count {
            for channel in 0..3 {
                fg[index * 3 + channel] *= gain;
            }
        }
        let new_lum = luminance_of(&mean_new);
        let old_lum = luminance_of(&mean_old);
        for index in 0..count {
            let local = (luminance_slice(&fg, index) / 128.0).clamp(0.25, 1.0);
            for channel in 0..3 {
                let chroma = (mean_new[channel] - new_lum) - (mean_old[channel] - old_lum);
                fg[index * 3 + channel] += colour * chroma * local;
            }
        }
        for index in 0..count {
            for channel in 0..3 {
                fg[index * 3 + channel] = fg[index * 3 + channel].clamp(0.0, 255.0);
            }
        }
        facts.insert("lighting".into(), json!((light * 100.0).round_ties_even() as i64));
        facts.insert("lighting_mode".into(), json!(mode));
        facts.insert("color".into(), json!((colour * 100.0).round_ties_even() as i64));
        facts.insert("luminance_ratio".into(), json!(round3(ratio)));
    }
    paste_dump("fg_harm", &fg);
    let mut out = vec![0_f64; count * 3];
    let mut alpha_out = vec![0_u8; count];
    for index in 0..count {
        for channel in 0..3 {
            out[index * 3 + channel] = new[index * 3 + channel] * a[index]
                + fg[index * 3 + channel] * (1.0 - a[index]);
        }
        alpha_out[index] = (a[index] * 255.0).round_ties_even().clamp(0.0, 255.0) as u8;
    }
    paste_dump("out", &out);
    (to_u8(&out), alpha_out, facts)
}

fn luminance_slice(image: &[f64], index: usize) -> f64 {
    image[index * 3] * 0.299 + image[index * 3 + 1] * 0.587 + image[index * 3 + 2] * 0.114
}

// ---------------------------------------------------------------------------
// 1D filters (scipy on a one-column plane; verified against scipy 1.18)
// ---------------------------------------------------------------------------

/// scipy `ndimage.median_filter` on a line, `mode = "nearest"`: a full window
/// of `size` elements whose out-of-bounds indices clamp to the nearest edge
/// (the edge value repeats), then the median (index `size / 2`). Truncating the
/// window instead would shrink it at the ends and, for an even remainder,
/// average the two middle values — scipy does not (verified against 1.18).
fn median_filter1d(values: &[f64], size: usize) -> Vec<f64> {
    let half = (size / 2) as i64;
    let last = values.len() as i64 - 1;
    values
        .iter()
        .enumerate()
        .map(|(index, _)| {
            let mut window = Vec::with_capacity(size);
            for offset in -half..=half {
                let clamped = (index as i64 + offset).clamp(0, last) as usize;
                window.push(values[clamped]);
            }
            window.sort_by(f64::total_cmp);
            window[size / 2]
        })
        .collect()
}

/// A 1D dilation with the `[1, 1, 1]` structure (scipy's rank-1 connectivity
/// 1), the outside reading as empty.
fn dilate1d(input: &[bool]) -> Vec<bool> {
    input
        .iter()
        .enumerate()
        .map(|(index, _)| {
            input[index.saturating_sub(1)]
                || input[index]
                || input.get(index + 1).copied().unwrap_or(false)
        })
        .collect()
}

/// A 1D erosion with the `[1, 1, 1]` structure, the outside reading as empty.
fn erode1d(input: &[bool]) -> Vec<bool> {
    input
        .iter()
        .enumerate()
        .map(|(index, _)| {
            input[index.saturating_sub(1)]
                && input[index]
                && input.get(index + 1).copied().unwrap_or(false)
        })
        .collect()
}

/// scipy `ndimage.binary_opening` on a line: the erosion step first, then the
/// dilation, each `iterations` times (scipy's order).
fn opening1d(input: &[bool], iterations: usize) -> Vec<bool> {
    let mut current = input.to_vec();
    for _ in 0..iterations {
        current = erode1d(&current);
    }
    for _ in 0..iterations {
        current = dilate1d(&current);
    }
    current
}

// ---------------------------------------------------------------------------
// Sky Replacement v2 (sky_replace.py): the plate, the grain, the rim and the
// open-horizon ramp
// ---------------------------------------------------------------------------

/// The reference's `clean_plate`: the new sky's border artefacts mirrored from
/// valid plate pixels (never stretched), the detail measured on the sky rows
/// and columns only. Returns the cleaned plate (crop-sized RGB, f64) and the
/// rebuilt width per side.
fn clean_plate(plate: &[f64], width: usize, height: usize, sky: &[bool]) -> (Vec<f64>, Facts) {
    let mut out = plate.to_vec();
    let lum = crate::sky::luminance(plate);
    let row_sky: Vec<bool> = (0..height)
        .map(|y| (0..width).filter(|x| sky[y * width + *x]).count() as f64 / width as f64 > 0.5)
        .collect();
    let col_sky: Vec<bool> = (0..width)
        .map(|x| (0..height).filter(|y| sky[y * width + x]).count() as f64 / height as f64 > 0.5)
        .collect();
    let rows_used: Vec<usize> = if row_sky.iter().any(|value| *value) {
        (0..height).filter(|y| row_sky[*y]).collect()
    } else {
        (0..height).collect()
    };
    let cols_used: Vec<usize> = if col_sky.iter().any(|value| *value) {
        (0..width).filter(|x| col_sky[*x]).collect()
    } else {
        (0..width).collect()
    };
    // dx: per column the mean |horizontal difference| over the sky rows.
    let dx: Vec<f64> = if width > 1 {
        (0..width - 1)
            .map(|x| {
                let sum: f64 = rows_used
                    .iter()
                    .map(|y| (lum[y * width + x + 1] - lum[y * width + x]).abs())
                    .sum();
                sum / rows_used.len() as f64
            })
            .collect()
    } else {
        Vec::new()
    };
    // dy: per row the mean |vertical difference| over the sky columns.
    let dy: Vec<f64> = if height > 1 {
        (0..height - 1)
            .map(|y| {
                let sum: f64 = cols_used
                    .iter()
                    .map(|x| (lum[(y + 1) * width + x] - lum[y * width + x]).abs())
                    .sum();
                sum / cols_used.len() as f64
            })
            .collect()
    } else {
        Vec::new()
    };
    let ref_x = if dx.is_empty() { 0.0 } else { percentile(&dx, 50.0) };
    let ref_y = if dy.is_empty() { 0.0 } else { percentile(&dy, 50.0) };
    let dead = |profile: &[f64], reference: f64| -> usize {
        let mut count = 0_usize;
        let cap = PLATE_DEAD_MAX.min(profile.len() / 4);
        while count < cap && profile[count] < PLATE_DEAD_REL * reference.max(1e-6) {
            count += 1;
        }
        count
    };
    let reversed_dx: Vec<f64> = dx.iter().rev().copied().collect();
    let reversed_dy: Vec<f64> = dy.iter().rev().copied().collect();
    let sides = [
        ("left", dead(&dx, ref_x)),
        ("right", dead(&reversed_dx, ref_x)),
        ("top", dead(&dy, ref_y)),
        ("bottom", dead(&reversed_dy, ref_y)),
    ];
    let mut facts = Facts::new();
    for (side, found) in sides {
        let count = found + PLATE_EDGE_PX;
        facts.insert(side.to_string(), json!(count));
        match side {
            "left" => {
                for y in 0..height {
                    for x in 0..count {
                        for channel in 0..3 {
                            let target = (y * width + x) * 3 + channel;
                            let source = (y * width + 2 * count - x) * 3 + channel;
                            out[target] = out[source];
                        }
                    }
                }
            }
            "right" => {
                for y in 0..height {
                    for offset in 0..count {
                        for channel in 0..3 {
                            let target = (y * width + width - count + offset) * 3 + channel;
                            // the reference mirrors `out[:, w-2n-1:w-n][::-1][-n:]`,
                            // so target w-n+offset reads source w-n-2-offset (not
                            // w-n-1-offset): the mirror skips the column adjacent
                            // to the rebuilt strip.
                            let source = (y * width + width - count - 2 - offset) * 3 + channel;
                            out[target] = out[source];
                        }
                    }
                }
            }
            "top" => {
                for row in 0..count {
                    for x in 0..width {
                        for channel in 0..3 {
                            let target = (row * width + x) * 3 + channel;
                            let source = ((2 * count - row) * width + x) * 3 + channel;
                            out[target] = out[source];
                        }
                    }
                }
            }
            _ => {
                for offset in 0..count {
                    for x in 0..width {
                        for channel in 0..3 {
                            let target = ((height - count + offset) * width + x) * 3 + channel;
                            // as the right mirror: source h-n-2-offset, not h-n-1-offset.
                            let source = ((height - count - 2 - offset) * width + x) * 3 + channel;
                            out[target] = out[source];
                        }
                    }
                }
            }
        }
    }
    (out, facts)
}

/// The standard deviation of a set of values (numpy's, ddof 0).
fn std_of(values: &[f64]) -> f64 {
    let count = values.len() as f64;
    let mean: f64 = values.iter().sum::<f64>() / count;
    let variance: f64 = values.iter().map(|value| (value - mean) * (value - mean)).sum::<f64>()
        / count;
    variance.sqrt()
}

fn masked_lum_values(lum: &[f64], sky: &[bool]) -> Vec<f64> {
    lum.iter()
        .enumerate()
        .filter(|(index, _)| sky[*index])
        .map(|(_, value)| *value)
        .collect()
}

/// The reference's `match_grain`: the plate softened to the photo's sharpness
/// (sampled over the sky only), then the photo's own grain (clipped to 3 robust
/// std) laid over it. Returns the matched plate, the soften sigma picked and
/// the rounded grain spread (the facts record exactly these).
fn match_grain(
    src: &[f64],
    new: &[f64],
    width: usize,
    height: usize,
    sky: &[bool],
) -> (Vec<f64>, f64, f64) {
    if sky.iter().filter(|value| **value).count() < 64 {
        return (new.to_vec(), 0.0, 0.0);
    }
    let lum_src = crate::sky::luminance(src);
    let lum_new = crate::sky::luminance(new);
    let high_pass = |plane: &[f64], sigma: f64| -> Vec<f64> {
        let blurred = crate::sky::gaussian_filter(plane, width, height, sigma);
        plane
            .iter()
            .zip(&blurred)
            .map(|(value, blur)| value - blur)
            .collect()
    };
    let s_src = std_of(&masked_lum_values(&high_pass(&lum_src, 2.0), sky));
    let mut pick = 0.0;
    for &sigma in &SOFT_SIGMAS {
        let soft = if sigma != 0.0 {
            crate::sky::gaussian_filter(&lum_new, width, height, sigma)
        } else {
            lum_new.clone()
        };
        pick = sigma;
        let spread = std_of(&masked_lum_values(&high_pass(&soft, 2.0), sky));
        if spread <= SOFT_TARGET * s_src.max(0.5) {
            break;
        }
    }
    let mut out = new.to_vec();
    if pick != 0.0 {
        let weight: Vec<f64> = sky.iter().map(|value| *value as usize as f64).collect();
        let den = crate::sky::gaussian_filter(&weight, width, height, pick);
        for channel in 0..3 {
            let weighted: Vec<f64> = (0..width * height)
                .map(|index| new[index * 3 + channel] * weight[index])
                .collect();
            let blurred = crate::sky::gaussian_filter(&weighted, width, height, pick);
            for index in 0..width * height {
                if den[index] > 0.05 {
                    out[index * 3 + channel] = blurred[index] / den[index].max(1e-6);
                }
            }
        }
    }
    let grain = high_pass(&lum_src, GRAIN_SIGMA);
    let grain_abs: Vec<f64> = grain
        .iter()
        .enumerate()
        .filter(|(index, _)| sky[*index])
        .map(|(_, value)| value.abs())
        .collect();
    let spread = if grain_abs.is_empty() {
        0.0
    } else {
        1.4826 * percentile(&grain_abs, 50.0)
    };
    for index in 0..width * height {
        let value = grain[index].clamp(-3.0 * spread, 3.0 * spread);
        for channel in 0..3 {
            out[index * 3 + channel] += value;
        }
    }
    (out, pick, round3(spread))
}

/// The reference's `subject_colour`: per pixel the colour of the neighbour
/// within `radius` px (not sky) that differs most from the old sky — the
/// subject's own colour for unmixing an edge pixel. The comparison updates as
/// the offsets walk (a later offset beats the running winner), exactly like the
/// reference's in-place `copyto`.
fn subject_colour(
    src: &[f64],
    dist: &[f64],
    allowed: &[bool],
    radius: i64,
    width: usize,
    height: usize,
) -> Vec<f64> {
    let count = width * height;
    let mut best: Vec<f64> = (0..count)
        .map(|index| {
            if allowed[index] {
                dist[index]
            } else {
                -1.0
            }
        })
        .collect();
    let mut won = vec![(0_i64, 0_i64); count];
    // The reference pads `pad_d` ONCE from the initial best and never updates
    // it, so every offset compares the neighbour's INITIAL best against the
    // target's running best (no multi-hop propagation): the winner is the
    // offset of the last strict improvement over the initial field.
    let initial = best.clone();
    for dy in -radius..=radius {
        for dx in -radius..=radius {
            if dy * dy + dx * dx > radius * radius {
                continue;
            }
            for y in 0..height {
                let source_y = y as i64 + dy;
                if source_y < 0 || source_y >= height as i64 {
                    continue; // the padded -1.0 never beats anything
                }
                for x in 0..width {
                    let source_x = x as i64 + dx;
                    if source_x < 0 || source_x >= width as i64 {
                        continue;
                    }
                    let target = y * width + x;
                    let source = source_y as usize * width + source_x as usize;
                    if initial[source] > best[target] {
                        best[target] = initial[source];
                        won[target] = (dy, dx);
                    }
                }
            }
        }
    }
    let mut out = vec![0_f64; count * 3];
    for y in 0..height {
        for x in 0..width {
            let (dy, dx) = won[y * width + x];
            let source = ((y as i64 + dy) as usize) * width + ((x as i64 + dx) as usize);
            for channel in 0..3 {
                out[(y * width + x) * 3 + channel] = src[source * 3 + channel];
            }
        }
    }
    out
}

/// The reference's `sky_replace.composite` (v2): Sky Replacement on the whole
/// picture with plate edges and grain, unmixed rim and slots, thin structures,
/// an open-horizon ramp, water reflection and a haze band. Returns the RGB
/// result, the new alpha and the facts.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn sky_composite_v2(
    source: &[u8],
    full: &[u8],
    alpha: &[u8],
    width: usize,
    height: usize,
    crop: [i64; 4],
    sky: &Value,
) -> (Vec<u8>, Vec<u8>, Facts) {
    let count = width * height;
    let setting = |key: &str| -> f64 { sky.get(key).and_then(Value::as_f64).unwrap_or(0.0) };
    let src: Vec<f64> = source.iter().map(|value| *value as f64).collect();
    let a0: Vec<f64> = alpha.iter().map(|value| *value as f64 / 255.0).collect();
    let sky_px: Vec<bool> = a0.iter().map(|value| *value >= 0.5).collect();
    let mut facts = Facts::new();
    facts.insert("version".into(), json!(2));
    let shift = sky.get("shift_edge").and_then(Value::as_i64).unwrap_or(0);
    facts.insert("shift_edge".into(), json!(shift));
    facts.insert("fade_edge".into(), json!(setting("fade_edge")));
    if !sky_px.iter().any(|value| *value) {
        return (source.to_vec(), alpha.to_vec(), facts);
    }
    // ---- the plate (item 2) ----
    let (crop_x, crop_y) = (crop[0] as usize, crop[1] as usize);
    let (crop_w, crop_h) = (crop[2] as usize, crop[3] as usize);
    let plate_crop: Vec<f64> = (0..crop_h)
        .flat_map(|y| {
            (0..crop_w).flat_map(move |x| {
                let index = ((crop_y + y) * width + crop_x + x) * 3;
                (0..3).map(move |channel| full[index + channel] as f64)
            })
        })
        .collect();
    let sky_crop: Vec<bool> = {
        let sky_ref = &sky_px;
        (0..crop_h)
            .flat_map(|y| (0..crop_w).map(move |x| sky_ref[(crop_y + y) * width + crop_x + x]))
            .collect()
    };
    let (plate, edges) = clean_plate(&plate_crop, crop_w, crop_h, &sky_crop);
    paste_dump("v2_plate", &plate);
    let mut new = src.clone();
    for y in 0..crop_h {
        for x in 0..crop_w {
            for channel in 0..3 {
                new[((crop_y + y) * width + crop_x + x) * 3 + channel] =
                    plate[(y * crop_w + x) * 3 + channel];
            }
        }
    }
    facts.insert("plate_rebuilt".into(), Value::Object(edges));
    // ---- the old sky's local colour, robust to what stands in it ----
    let core = crate::sky::binary_erosion(&sky_px, width, height, 2);
    let core_any = core.iter().any(|value| *value);
    let base_weight: Vec<f64> = (if core_any { &core } else { &sky_px })
        .iter()
        .map(|value| *value as usize as f64)
        .collect();
    let mut old = crate::sky::local_colour_sigmas(&src, &base_weight, width, height, &[4.0, 12.0, 40.0, 120.0]);
    let mut dist: Vec<f64> = (0..count)
        .map(|index| {
            let delta = [
                src[index * 3] - old[index * 3],
                src[index * 3 + 1] - old[index * 3 + 1],
                src[index * 3 + 2] - old[index * 3 + 2],
            ];
            norm3(delta[0], delta[1], delta[2])
        })
        .collect();
    let clean: Vec<bool> = (0..count)
        .map(|index| {
            let base = if core_any { core[index] } else { sky_px[index] };
            base && dist[index] < LINE_TOL
        })
        .collect();
    if clean.iter().filter(|value| **value).count() > 64 {
        let weight: Vec<f64> = clean.iter().map(|value| *value as usize as f64).collect();
        old = crate::sky::local_colour_sigmas(&src, &weight, width, height, &[4.0, 12.0, 40.0, 120.0]);
        for index in 0..count {
            let delta = [
                src[index * 3] - old[index * 3],
                src[index * 3 + 1] - old[index * 3 + 1],
                src[index * 3 + 2] - old[index * 3 + 2],
            ];
            dist[index] = norm3(delta[0], delta[1], delta[2]);
        }
    }
    let inner = crate::sky::binary_erosion(&sky_px, width, height, 3);
    let (mut new, soften, grain_spread) = match_grain(&src, &new, width, height, &inner);
    facts.insert("soften".into(), json!(soften));
    facts.insert("grain".into(), json!(grain_spread));
    let bright = setting("brightness") / 100.0;
    let temp = setting("temperature") / 100.0;
    for index in 0..count {
        for channel in 0..3 {
            let value = new[index * 3 + channel] * (1.0 + 0.5 * bright) + [20.0, 0.0, -20.0][channel] * temp;
            new[index * 3 + channel] = value.clamp(0.0, 255.0);
        }
    }
    // ---- the matte (item 1) ----
    let mut a = a0.clone();
    let mut fg = src.clone();
    let (lowest, line, _local) = crate::sky::sky_horizon(&sky_px, width, height);
    let line_f = line as f64;
    let above: Vec<bool> = (0..count)
        .map(|index| (index / width) as f64 <= line_f + 1.0)
        .collect();
    // (a) thin structures inside the sky (either polarity): unmixed against the local old sky
    let mut struct_mask: Vec<bool> = (0..count)
        .map(|index| sky_px[index] && above[index] && dist[index] > LINE_TOL)
        .collect();
    let (labels, label_count) = label8(&struct_mask, width, height);
    if label_count > 0 {
        let mut sizes = vec![0_usize; label_count];
        for &label in &labels {
            if label > 0 {
                sizes[(label - 1) as usize] += 1;
            }
        }
        for index in 0..count {
            let label = labels[index];
            struct_mask[index] = label > 0 && sizes[(label - 1) as usize] >= LINE_MIN_PX as usize;
        }
    }
    let dist_masked: Vec<f64> = (0..count)
        .map(|index| {
            if struct_mask[index] {
                dist[index]
            } else {
                0.0
            }
        })
        .collect();
    let peak = maximum_filter2d(&dist_masked, width, height, 5);
    let share_line: Vec<f64> = (0..count)
        .map(|index| (1.0 - dist[index] / peak[index].max(40.0)).clamp(0.0, 1.0))
        .collect();
    let struct_dilated = binary_dilation(&struct_mask, width, height, 1, None);
    let grow: Vec<bool> = (0..count)
        .map(|index| struct_dilated[index] && sky_px[index] && above[index])
        .collect();
    for index in 0..count {
        if grow[index] {
            a[index] = a[index].min(share_line[index]);
        }
    }
    facts.insert("lines".into(), json!(struct_mask.iter().filter(|value| **value).count()));
    // (b0) the frame's top rows above sky columns join the sky
    let top_k = if shift > 0 { 4 } else { 0 };
    let col_sky: Vec<bool> = (0..width)
        .map(|x| (top_k..top_k + 3).all(|y| sky_px[y * width + x]))
        .collect();
    for index in 0..top_k * width {
        if col_sky[index % width] {
            a[index] = 1.0;
        }
    }
    facts.insert("top_rows".into(), json!(col_sky.iter().filter(|value| **value).count()));
    if shift > 0 {
        // (b) the subject's rim: unmixed (F = nearest solid subject colour, B = old sky)
        let reach = 2 * shift;
        let now: Vec<bool> = a.iter().map(|value| *value >= 0.5).collect();
        let now_dilated = binary_dilation(&now, width, height, reach as usize, None);
        let near: Vec<bool> = (0..count)
            .map(|index| {
                now_dilated[index] && !now[index] && (index / width) as f64 <= line_f
            })
            .collect();
        let solid_dilated = binary_dilation(&now, width, height, (reach + 2) as usize, None);
        let solid: Vec<bool> = solid_dilated.iter().map(|value| !*value).collect();
        if near.iter().any(|value| *value) && solid.iter().any(|value| *value) {
            let not_now: Vec<bool> = now.iter().map(|value| !*value).collect();
            let fcol = subject_colour(&src, &dist, &not_now, 3, width, height);
            let mut share = vec![0_f64; count];
            for index in 0..count {
                let bf: [f64; 3] = [
                    old[index * 3] - fcol[index * 3],
                    old[index * 3 + 1] - fcol[index * 3 + 1],
                    old[index * 3 + 2] - fcol[index * 3 + 2],
                ];
                let delta: [f64; 3] = [
                    src[index * 3] - fcol[index * 3],
                    src[index * 3 + 1] - fcol[index * 3 + 1],
                    src[index * 3 + 2] - fcol[index * 3 + 2],
                ];
                let dot: f64 = (0..3).map(|channel| delta[channel] * bf[channel]).sum();
                let squared: f64 = (0..3).map(|channel| bf[channel] * bf[channel]).sum();
                let value = (dot / squared.max(1.0)).clamp(0.0, 1.0);
                share[index] = if norm3(bf[0], bf[1], bf[2]) > 30.0 { value } else { 0.0 };
            }
            let mut mixed: Vec<bool> = (0..count)
                .map(|index| near[index] && share[index] > 0.08)
                .collect();
            let seed_dilated = binary_dilation(&now, width, height, 1, None);
            let seed: Vec<bool> = (0..count)
                .map(|index| seed_dilated[index] && mixed[index])
                .collect();
            mixed = binary_propagation(&seed, &mixed, width, height);
            for index in 0..count {
                if mixed[index] {
                    a[index] = a[index].max(share[index]);
                }
            }
            facts.insert("rim_px".into(), json!(mixed.iter().filter(|value| **value).count()));
        }
        // (b2) a narrow slot of old sky enclosed by the subject. The
        // reference computes `now` ONCE before the rim and never updates it,
        // so the slot section (solid2, the subject_colour seed, the deep
        // dilation, the propagation seed) all read the PRE-rim `now`.
        let deep = SLOT_REACH_PX;
        let solid_dilated = binary_dilation(&now, width, height, (deep + 2) as usize, None);
        let solid2: Vec<bool> = solid_dilated.iter().map(|value| !*value).collect();
        if solid2.iter().any(|value| *value) {
            let not_now: Vec<bool> = now.iter().map(|value| !*value).collect();
            let fcol = subject_colour(&src, &dist, &not_now, 4, width, height);
            let mut share = vec![0_f64; count];
            for index in 0..count {
                let bf: [f64; 3] = [
                    old[index * 3] - fcol[index * 3],
                    old[index * 3 + 1] - fcol[index * 3 + 1],
                    old[index * 3 + 2] - fcol[index * 3 + 2],
                ];
                let delta: [f64; 3] = [
                    src[index * 3] - fcol[index * 3],
                    src[index * 3 + 1] - fcol[index * 3 + 1],
                    src[index * 3 + 2] - fcol[index * 3 + 2],
                ];
                let dot: f64 = (0..3).map(|channel| delta[channel] * bf[channel]).sum();
                let squared: f64 = (0..3).map(|channel| bf[channel] * bf[channel]).sum();
                // the slot's share has NO |bf| > 30 filter (the rim's does): an
                // enclosed old-sky sliver mixes along the F..B segment whatever
                // the segment's length.
                share[index] = (dot / squared.max(1.0)).clamp(0.0, 1.0);
            }
            let now_dilated_deep = binary_dilation(&now, width, height, deep as usize, None);
            let skyish: Vec<bool> = (0..count)
                .map(|index| {
                    let residual = norm3(
                        src[index * 3] - (fcol[index * 3] + share[index] * (old[index * 3] - fcol[index * 3])),
                        src[index * 3 + 1] - (fcol[index * 3 + 1] + share[index] * (old[index * 3 + 1] - fcol[index * 3 + 1])),
                        src[index * 3 + 2] - (fcol[index * 3 + 2] + share[index] * (old[index * 3 + 2] - fcol[index * 3 + 2])),
                    );
                    !now[index]
                        && share[index] > 0.45
                        && residual < SLOT_TOL
                        && ((index / width) as f64) < line_f - 2.0
                        && !struct_mask[index]
                        && now_dilated_deep[index]
                })
                .collect();
            let seed_dilated = binary_dilation(&now, width, height, 1, None);
            let seed: Vec<bool> = (0..count)
                .map(|index| seed_dilated[index] && skyish[index])
                .collect();
            let slot = binary_propagation(&seed, &skyish, width, height);
            for index in 0..count {
                if slot[index] {
                    a[index] = a[index].max(share[index]);
                }
            }
            facts.insert("slot_px".into(), json!(slot.iter().filter(|value| **value).count()));
        }
    } else if shift < 0 {
        a = grey_erosion(&a, width, height, (-2 * shift + 1) as usize);
    }
    // (c) the open horizon: a clean ramp (no specks of the old shoreline)
    let smooth_low = median_filter1d(
        &lowest.iter().map(|value| *value as f64).collect::<Vec<_>>(),
        31,
    );
    let open_col: Vec<bool> = (0..width)
        .map(|x| {
            lowest[x] >= 0
                && (lowest[x] as f64 - line_f).abs() <= HORIZON_OPEN_PX as f64
                && (smooth_low[x] - line_f).abs() <= HORIZON_OPEN_PX as f64
        })
        .collect();
    let open_col = opening1d(&open_col, 3);
    let haze_raw = setting("haze");
    let band_ramp = |index: usize| -> f64 {
        let rows = (index / width) as f64;
        (((smooth_low[index % width] + 0.5 - rows) / (2.0 * HORIZON_RAMP_PX)) * 2.0 + 0.5).clamp(0.0, 1.0)
    };
    for index in 0..count {
        let x = index % width;
        let rows = (index / width) as f64;
        let band = open_col[x]
            && (rows - smooth_low[x]).abs() <= HORIZON_RAMP_PX + 1.0
            && !(grow[index] || struct_mask[index]);
        if band {
            let ramp = band_ramp(index);
            a[index] = if haze_raw > 0.0 { ramp } else { a[index].min(ramp) };
        }
    }
    facts.insert(
        "horizon_open_cols".into(),
        json!(open_col.iter().filter(|value| **value).count()),
    );
    // small islands of either kind left along the horizon band go with their surroundings
    let band_start = (line - 12).max(0) as usize;
    let band_end = (line + 12).min(height as i64) as usize;
    let hb: Vec<bool> = (0..count)
        .map(|index| {
            let y = index / width;
            y >= band_start && y < band_end && !(grow[index] || struct_mask[index])
        })
        .collect();
    for is_sky in [true, false] {
        let selected: Vec<bool> = (0..count)
            .map(|index| hb[index] && ((a[index] >= 0.5) == is_sky))
            .collect();
        let (labels, label_count) = crate::sky::label(&selected, width, height);
        if label_count > 0 {
            let mut sizes = vec![0_usize; label_count];
            for &label in &labels {
                if label > 0 {
                    sizes[(label - 1) as usize] += 1;
                }
            }
            for index in 0..count {
                let label = labels[index];
                if label > 0 && sizes[(label - 1) as usize] <= 40 {
                    if is_sky {
                        if (index / width) as f64 > smooth_low[index % width] {
                            a[index] = 0.0;
                        }
                    } else if shift > 0 && dist[index] < LINE_TOL * 1.5 {
                        a[index] = 1.0;
                    }
                }
            }
        }
    }
    let fade = setting("fade_edge");
    if fade > 0.0 {
        let blurred = crate::sky::gaussian_filter(&a, width, height, fade * 0.5);
        for index in 0..count {
            if !(grow[index] || struct_mask[index]) {
                a[index] = a[index].min(blurred[index]);
            }
        }
    }
    // pixels the matte gave over to the sky beyond the model's own sky take the
    // plate's local sky colour (plus the photo's grain)
    let sky_eroded = crate::sky::binary_erosion(&sky_px, width, height, 1);
    let added: Vec<bool> = (0..count)
        .map(|index| a[index] > 0.02 && !sky_eroded[index] && !(grow[index] || struct_mask[index]))
        .collect();
    if added.iter().any(|value| *value) {
        let inner_sky = crate::sky::binary_erosion(&sky_px, width, height, 3);
        let inner_any = inner_sky.iter().any(|value| *value);
        let weight: Vec<f64> = (if inner_any { &inner_sky } else { &sky_px })
            .iter()
            .map(|value| *value as usize as f64)
            .collect();
        let fill = crate::sky::local_colour_sigmas(&new, &weight, width, height, &[2.0, 5.0, 12.0, 40.0]);
        let mut fine = vec![0_f64; count * 3];
        for channel in 0..3 {
            let plane: Vec<f64> = (0..count).map(|pixel| new[pixel * 3 + channel]).collect();
            let blurred = crate::sky::gaussian_filter(&plane, width, height, GRAIN_SIGMA);
            for index in 0..count {
                fine[index * 3 + channel] = new[index * 3 + channel] - blurred[index];
            }
        }
        let edt_near: Vec<bool> = (if inner_any { &inner_sky } else { &sky_px })
            .iter()
            .map(|value| !*value)
            .collect();
        let (_, indices) = edt_indices(&edt_near, width, height);
        for index in 0..count {
            let source = indices[index];
            for channel in 0..3 {
                let value = fine[source * 3 + channel].clamp(-3.0 * grain_spread, 3.0 * grain_spread);
                if added[index] {
                    new[index * 3 + channel] = fill[index * 3 + channel] + value;
                }
            }
        }
        facts.insert("added_px".into(), json!(added.iter().filter(|value| **value).count()));
    }
    paste_dump("v2_a_pre_clip", &a);
    a.iter_mut().for_each(|value| *value = value.clamp(0.0, 1.0));
    // decontaminate under a soft alpha
    let soft: Vec<bool> = a.iter().map(|value| *value > 0.02).collect();
    let solid: Vec<bool> = a.iter().map(|value| *value <= 0.02).collect();
    if soft.iter().any(|value| *value) && solid.iter().any(|value| *value) {
        let edt_near: Vec<bool> = solid.iter().map(|value| !*value).collect();
        let (_, indices) = edt_indices(&edt_near, width, height);
        for index in 0..count {
            if !soft[index] {
                continue;
            }
            let source = indices[index];
            let mut valid = a[index] < 0.7;
            let mut unmixed = [0_f64; 3];
            let mut near_col = [0_f64; 3];
            for channel in 0..3 {
                let unmix = (src[index * 3 + channel] - a[index] * old[index * 3 + channel])
                    / (1.0 - a[index]).max(1e-3);
                if !(0.0..=255.0).contains(&unmix) {
                    valid = false;
                }
                unmixed[channel] = unmix;
                near_col[channel] = src[source * 3 + channel];
            }
            if valid {
                let delta = [
                    unmixed[0] - near_col[0],
                    unmixed[1] - near_col[1],
                    unmixed[2] - near_col[2],
                ];
                valid = norm3(delta[0], delta[1], delta[2]) < 60.0;
            }
            for channel in 0..3 {
                fg[index * 3 + channel] = if valid { unmixed[channel] } else { near_col[channel] };
            }
        }
    }
    // ---- foreground harmonise: lighting + colour (Photoshop) ----
    let light = setting("lighting") / 100.0;
    let colour = setting("color") / 100.0;
    let reflect = setting("reflect") / 100.0;
    let hz_start = (line - (height / 12).max(8) as i64).max(0) as usize;
    let hz_stop = (line - 1).max(1) as usize;
    let hz_sky: Vec<bool> = (0..count)
        .map(|index| {
            let y = index / width;
            sky_px[index] && y >= hz_start && y < hz_stop
        })
        .collect();
    let mean_of = |plane: &[f64], selected: &[bool]| -> [f64; 3] {
        let mut mean = [0_f64; 3];
        let mut total = 0_usize;
        for index in 0..count {
            if selected[index] {
                total += 1;
                for channel in 0..3 {
                    mean[channel] += plane[index * 3 + channel];
                }
            }
        }
        if total > 0 {
            for value in mean.iter_mut() {
                *value /= total as f64;
            }
        }
        mean
    };
    let hz_any = hz_sky.iter().any(|value| *value);
    let mean_new = mean_of(&new, if hz_any { &hz_sky } else { &sky_px });
    let mean_old = mean_of(&src, if hz_any { &hz_sky } else { &sky_px });
    if light > 0.0 || colour > 0.0 {
        let ratio = ((luminance_of(&mean_new) + 8.0) / (luminance_of(&mean_old) + 8.0)).clamp(0.25, 4.0);
        let mode = sky
            .get("lighting_mode")
            .and_then(Value::as_str)
            .unwrap_or("multiply");
        let extreme = if mode == "multiply" { ratio.min(1.0) } else { ratio.max(1.0) };
        let gain = 1.0 + light * (extreme - 1.0);
        for value in fg.iter_mut() {
            *value *= gain;
        }
        let new_lum = luminance_of(&mean_new);
        let old_lum = luminance_of(&mean_old);
        for index in 0..count {
            let local = (luminance_slice(&fg, index) / 128.0).clamp(0.25, 1.0);
            for channel in 0..3 {
                let chroma = (mean_new[channel] - new_lum) - (mean_old[channel] - old_lum);
                fg[index * 3 + channel] += colour * chroma * local;
            }
        }
        facts.insert("lighting".into(), json!((light * 100.0).round_ties_even() as i64));
        facts.insert("lighting_mode".into(), json!(mode));
        facts.insert("color".into(), json!((colour * 100.0).round_ties_even() as i64));
        facts.insert("luminance_ratio".into(), json!(round3(ratio)));
    }
    // ---- water reflection (Luminar) ----
    let mut water = vec![0_f64; count];
    if reflect > 0.0 && 0 < line && line < height as i64 - 4 {
        let lum_src = crate::sky::luminance(&src);
        let grad = gaussian_gradient_magnitude(&lum_src, width, height, 1.0);
        let low_pass = crate::sky::gaussian_filter(&lum_src, width, height, 1.5);
        let detail_plane: Vec<f64> = lum_src
            .iter()
            .zip(&low_pass)
            .map(|(value, blur)| (value - blur).abs())
            .collect();
        let tex = uniform_filter(&detail_plane, width, height, 5);
        let below: Vec<bool> = (0..count)
            .map(|index| (index / width) as f64 > line_f + 1.0)
            .collect();
        let ok: Vec<bool> = (0..count)
            .map(|index| below[index] && grad[index] < WATER_GRAD && tex[index] < WATER_TEXTURE)
            .collect();
        let seed_start = (line + 2).min(height as i64 - 1) as usize;
        let seed_end = (line + 6).min(height as i64) as usize;
        let seed: Vec<bool> = (0..count)
            .map(|index| {
                let y = index / width;
                y >= seed_start && y < seed_end && ok[index] && open_col[index % width]
            })
            .collect();
        let mut region = binary_propagation(&seed, &ok, width, height);
        region = binary_opening(&region, width, height, 2);
        // the rows between the horizon line and the water belong to it where the gap is a few rows
        let mut top = vec![height as i64; width];
        for x in 0..width {
            for y in 0..height {
                if region[y * width + x] {
                    top[x] = y as i64;
                    break;
                }
            }
        }
        for x in 0..width {
            let gap = top[x] - line > 1 && top[x] - line <= 5 && open_col[x];
            if gap {
                for y in 0..height {
                    let index = y * width + x;
                    if below[index] && (y as f64) < top[x] as f64 {
                        region[index] = true;
                    }
                }
            }
        }
        if region.iter().any(|value| *value) {
            let weight: Vec<f64> = region.iter().map(|value| *value as usize as f64).collect();
            let wcol = crate::sky::local_colour_sigmas(&src, &weight, width, height, &[6.0, 18.0, 60.0]);
            let soft_w: Vec<f64> = (0..count)
                .map(|index| {
                    let wd = norm3(
                        src[index * 3] - wcol[index * 3],
                        src[index * 3 + 1] - wcol[index * 3 + 1],
                        src[index * 3 + 2] - wcol[index * 3 + 2],
                    );
                    (1.0 - (wd - WATER_COLOUR_TOL) / WATER_COLOUR_TOL).clamp(0.0, 1.0)
                })
                .collect();
            // pockets of the same water enclosed by objects join, within reach of the water's rows
            let near_rows: Vec<bool> = (0..count)
                .map(|index| {
                    region[index]
                        && (index / width) as f64 <= line_f + (height / 10).max(12) as f64
                        && open_col[index % width]
                })
                .collect();
            let near_count = near_rows.iter().filter(|value| **value).count();
            let sample: Vec<bool> = if near_count > 64 { near_rows.clone() } else { region.clone() };
            let mut lo_c = [0_f64; 3];
            let mut hi_c = [0_f64; 3];
            for channel in 0..3 {
                let values: Vec<f64> = (0..count)
                    .filter(|index| sample[*index])
                    .map(|index| src[index * 3 + channel])
                    .collect();
                lo_c[channel] = percentile(&values, 5.0) - 8.0;
                hi_c[channel] = percentile(&values, 95.0) + 8.0;
            }
            let mut pockets: Vec<bool> = (0..count)
                .map(|index| {
                    below[index]
                        && !region[index]
                        && (0..3).all(|channel| {
                            src[index * 3 + channel] >= lo_c[channel]
                                && src[index * 3 + channel] <= hi_c[channel]
                        })
                })
                .collect();
            let (labels, label_count) = crate::sky::label(&pockets, width, height);
            if label_count > 0 {
                let mut sizes = vec![0_usize; label_count];
                for &label in &labels {
                    if label > 0 {
                        sizes[(label - 1) as usize] += 1;
                    }
                }
                for index in 0..count {
                    let label = labels[index];
                    pockets[index] = label > 0 && sizes[(label - 1) as usize] >= 6;
                }
            }
            for index in 0..count {
                region[index] |= pockets[index];
            }
            let region_dilated = binary_dilation(&region, width, height, WATER_REACH_PX as usize, None);
            let reach: Vec<bool> = (0..count)
                .map(|index| region_dilated[index] && below[index])
                .collect();
            let mut region_soft: Vec<f64> = (0..count)
                .map(|index| {
                    if region[index] {
                        1.0
                    } else if reach[index] {
                        soft_w[index]
                    } else {
                        0.0
                    }
                })
                .collect();
            // an edge pixel unmixed: the share of water in it along object colour -> water colour
            let edt_near: Vec<bool> = (0..count)
                .map(|index| (reach[index] && soft_w[index] <= 0.0) || !reach[index])
                .collect();
            let (_, indices) = edt_indices(&edt_near, width, height);
            let mut mix = vec![0_f64; count];
            for index in 0..count {
                let source = indices[index];
                let ow: [f64; 3] = [
                    wcol[index * 3] - src[source * 3],
                    wcol[index * 3 + 1] - src[source * 3 + 1],
                    wcol[index * 3 + 2] - src[source * 3 + 2],
                ];
                let delta: [f64; 3] = [
                    src[index * 3] - src[source * 3],
                    src[index * 3 + 1] - src[source * 3 + 1],
                    src[index * 3 + 2] - src[source * 3 + 2],
                ];
                let dot: f64 = (0..3).map(|channel| delta[channel] * ow[channel]).sum();
                let squared: f64 = (0..3).map(|channel| ow[channel] * ow[channel]).sum();
                let value = (dot / squared.max(1.0)).clamp(0.0, 1.0);
                mix[index] = if norm3(ow[0], ow[1], ow[2]) > 30.0 { value } else { 0.0 };
            }
            for index in 0..count {
                let ring = reach[index] && !region[index] && soft_w[index] < 1.0;
                if ring {
                    region_soft[index] = region_soft[index].max(mix[index]);
                }
            }
            water = region_soft.clone();
            for index in 0..count {
                region[index] = region_soft[index] > 0.02;
            }
        } else {
            water = region.iter().map(|value| *value as usize as f64).collect();
        }
        if region.iter().any(|value| *value) {
            let last_row = (0..height)
                .rev()
                .find(|y| (0..width).any(|x| region[y * width + x]))
                .map(|y| y as i64)
                .unwrap_or(line);
            let span = ((last_row - line).max(1)) as f64;
            // the mirror: every row takes the picture's row at line - 1 - k * line / span
            let mirror_row: Vec<usize> = (0..height)
                .map(|y| {
                    let k = (y as f64 - line_f).max(0.0);
                    let value = line_f - 1.0 - k * (line_f / span);
                    value.clamp(0.0, (line - 1) as f64) as usize
                })
                .collect();
            let mut mirrored: Vec<Vec<f64>> = Vec::with_capacity(3);
            for channel in 0..3 {
                let mut plane = vec![0_f64; count];
                for y in 0..height {
                    for x in 0..width {
                        plane[y * width + x] = new[mirror_row[y] * width * 3 + x * 3 + channel];
                    }
                }
                let blurred = crate::sky::gaussian_filter_axes(&plane, width, height, 3.0, 8.0);
                mirrored.push(blurred);
            }
            let fg_lum = crate::sky::luminance(&fg);
            let fg_blur = crate::sky::gaussian_filter(&fg_lum, width, height, 6.0);
            let detail: Vec<f64> = fg_lum.iter().zip(&fg_blur).map(|(value, blur)| value - blur).collect();
            let region_mean = mean_of(&src, &region);
            let dim = ((luminance_of(&region_mean) + 8.0) / (luminance_of(&mean_old) + 8.0)).clamp(0.4, 1.0);
            for index in 0..count {
                let y = index / width;
                let k = (y as f64 - line_f).max(0.0);
                let fresnel = 1.0 - 0.4 * (k / span).clamp(0.0, 1.0);
                let weight = reflect * fresnel * water[index];
                for channel in 0..3 {
                    let target = mirrored[channel][index] * dim + detail[index] * 0.9;
                    fg[index * 3 + channel] =
                        fg[index * 3 + channel] * (1.0 - weight) + target * weight;
                }
            }
        }
        facts.insert("reflect".into(), json!((reflect * 100.0).round_ties_even() as i64));
        facts.insert("water_px".into(), json!(region.iter().filter(|value| **value).count()));
    }
    fg.iter_mut().for_each(|value| *value = value.clamp(0.0, 255.0));
    paste_dump("v2_fg_clipped", &fg);
    paste_dump("v2_new_final", &new);
    let mut out = vec![0_f64; count * 3];
    for index in 0..count {
        for channel in 0..3 {
            out[index * 3 + channel] = new[index * 3 + channel] * a[index] + fg[index * 3 + channel] * (1.0 - a[index]);
        }
    }
    paste_dump("v2_out_pre_haze", &out);
    // ---- the haze band: sky and water joined like Luminar's Horizon Blending ----
    let haze = setting("haze") / 100.0;
    if haze > 0.0 && 0 < line && line < height as i64 - 4 {
        let hb_px = (2.0_f64).max(haze * 0.06 * height as f64);
        let lowrow: Vec<f64> = (0..width)
            .map(|x| {
                if open_col[x] {
                    smooth_low[x]
                } else {
                    line_f
                }
            })
            .collect();
        let reach_below = (HAZE_BELOW_PX).max(0.5 * hb_px);
        let strength = (1.0_f64).min(0.35 + 0.65 * haze);
        // the haze colour: per column 0.6 the water below + 0.4 the sky above, blurred along the columns
        let mut hazecol = vec![0_f64; width * 3];
        for x in 0..width {
            let under = (lowrow[x] + reach_below + 3.0).clamp(0.0, (height - 1) as f64) as usize;
            let above_row = (lowrow[x] - hb_px).clamp(0.0, (height - 1) as f64) as usize;
            for channel in 0..3 {
                let water_col = out[under * width * 3 + x * 3 + channel];
                let sky_col = out[above_row * width * 3 + x * 3 + channel];
                hazecol[x * 3 + channel] = 0.6 * water_col + 0.4 * sky_col;
            }
        }
        for channel in 0..3 {
            let plane: Vec<f64> = (0..width).map(|x| hazecol[x * 3 + channel]).collect();
            // a line of W pixels: filter it as one column (the row pass runs along it)
            let blurred = crate::sky::gaussian_filter_rows(&plane, 1, width, 30.0);
            for x in 0..width {
                hazecol[x * 3 + channel] = blurred[x];
            }
        }
        for index in 0..count {
            let x = index % width;
            let dyy = lowrow[x] - (index / width) as f64;
            let above_w = (1.0 - dyy / hb_px)
                .clamp(0.0, 1.0)
                .powf(1.6)
                * if dyy >= -0.5 { 1.0 } else { 0.0 }
                * a[index];
            let below_w = (1.0 + dyy / reach_below)
                .clamp(0.0, 1.0)
                * if dyy < -0.5 { 1.0 } else { 0.0 }
                * if open_col[x] { 1.0 } else { 0.0 };
            let weight = strength * above_w.max(below_w);
            for channel in 0..3 {
                out[index * 3 + channel] =
                    out[index * 3 + channel] * (1.0 - weight) + hazecol[x * 3 + channel] * weight;
            }
        }
        // the step itself softened over a few rows on open columns
        let soft_rows: Vec<bool> = (0..count)
            .map(|index| {
                open_col[index % width]
                    && ((index / width) as f64 - lowrow[index % width]).abs() <= 2.0
            })
            .collect();
        if soft_rows.iter().any(|value| *value) {
            let mut blurred_out = out.clone();
            for channel in 0..3 {
                let plane: Vec<f64> = (0..count).map(|index| out[index * 3 + channel]).collect();
                let blurred = crate::sky::gaussian_filter_rows(&plane, width, height, 1.2);
                for index in 0..count {
                    if soft_rows[index] {
                        blurred_out[index * 3 + channel] = blurred[index];
                    }
                }
            }
            out = blurred_out;
        }
        facts.insert("haze".into(), json!((haze * 100.0).round_ties_even() as i64));
        // Python records the band width rounded to one decimal (round(hb_px, 1))
        facts.insert("haze_px".into(), json!((hb_px * 10.0).round_ties_even() / 10.0));
    }
    let a_out: Vec<f64> = (0..count)
        .map(|index| a[index].max(water[index].clamp(0.0, 1.0) * reflect))
        .collect();
    paste_dump("v2_out_final", &out);
    (to_u8(&out), to_u8(&a_out.iter().map(|value| value * 255.0).collect::<Vec<_>>()), facts)
}

// ---------------------------------------------------------------------------
// The Sky Replacement stitch (image_edit_service._sky_stitch)
// ---------------------------------------------------------------------------

/// The composite of one Restyle with Sky settings: the whole picture with the
/// new sky composited in, and the recorded settings merged with the facts the
/// composite produced (exactly the reference's `sky` proof member: the sorted
/// settings, then the composite's facts, then the refine's `added`/`lines`,
/// then `outside_by`).
pub struct SkyStitch {
    pub composite: Vec<u8>,
    pub sky: Facts,
}

pub fn sky_stitch(
    source: &[u8],
    mask: &[u8],
    piece: &[u8],
    width: usize,
    height: usize,
    crop: [i64; 4],
    sky: &Value,
) -> SkyStitch {
    let (crop_x, crop_y) = (crop[0] as usize, crop[1] as usize);
    let (crop_w, crop_h) = (crop[2] as usize, crop[3] as usize);
    let mut full = source.to_vec();
    for y in 0..crop_h {
        for x in 0..crop_w {
            for channel in 0..3 {
                full[((crop_y + y) * width + crop_x + x) * 3 + channel] =
                    piece[(y * crop_w + x) * 3 + channel];
            }
        }
    }
    // the Sky mask job already refines a new Sky mask; with Shift Edge on, a
    // mask made before is refined here too
    let shift = sky.get("shift_edge").and_then(Value::as_i64).unwrap_or(0);
    let (refined, added, lines) = if shift > 0 {
        let (refined, added, lines) = crate::sky::refine_sky(source, width, height, mask);
        (refined, added, lines)
    } else {
        (mask.to_vec(), 0_u64, 0_u64)
    };
    // a recipe that records haze or reflect uses the v2 composite
    let v2 = sky.get("haze").is_some() || sky.get("reflect").is_some();
    let (composite, _alpha, facts) = if v2 {
        sky_composite_v2(source, &full, &refined, width, height, crop, sky)
    } else {
        let settings = SkySettings::from_value(sky);
        sky_composite(source, &full, &refined, width, height, &settings)
    };
    // the settings as they were recorded (sorted keys), then the facts, then the refine's
    let mut merged = Facts::new();
    if let Some(map) = sky.as_object() {
        let mut keys: Vec<&String> = map.keys().collect();
        keys.sort();
        for key in keys {
            merged.insert(key.clone(), map.get(key).cloned().unwrap_or(Value::Null));
        }
    }
    for (key, value) in facts {
        merged.insert(key, value);
    }
    merged.insert("added".into(), json!(added));
    merged.insert("lines".into(), json!(lines));
    // the settings that changed pixels outside the mask
    let changed_outside = (0..width * height).any(|index| {
        mask[index] == 0
            && (0..3).any(|channel| composite[index * 3 + channel] != source[index * 3 + channel])
    });
    let outside_by: Vec<String> = if changed_outside {
        ["shift_edge", "lighting", "color", "reflect", "haze"]
            .iter()
            .filter(|key| {
                sky.get(**key)
                    .and_then(Value::as_f64)
                    .map(|value| value != 0.0)
                    .unwrap_or(false)
            })
            .map(|key| (*key).to_string())
            .collect()
    } else {
        Vec::new()
    };
    merged.insert("outside_by".into(), json!(outside_by));
    SkyStitch { composite, sky: merged }
}
