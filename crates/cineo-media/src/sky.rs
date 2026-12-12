//! The sky colour refinement (lane w24-edit2, owner decision 2 — Photoshop
//! Select Sky + Refine Edge / Lightroom Select Sky): SAM3's sky matte refined
//! by colour. Sky seen through small enclosed gaps and in the top rows joins
//! it; thin dark lines through it (rigging) leave it, softly; the rest is
//! kept. Ported from `core/dashboard/generation/image_edit_service.py`
//! (`refine_sky`, `local_colour`, `sky_horizon`, `sky_both_sides`, `_blur`,
//! `_nconv`, `_lum`) — the same numbers, on the same reflect / border /
//! rounding conventions the reference's numpy + scipy produce.

/// `refine_sky`: the sky matte (`mask`, 0..255 per pixel) refined by the
/// picture's colour (`rgb`, 8-bit RGB, `width` x `height`). Answers the
/// refined matte and the `{"added", "lines"}` facts. An empty or a full mask
/// is returned unchanged.
pub fn refine_sky(rgb: &[u8], width: usize, height: usize, mask: &[u8]) -> (Vec<u8>, u64, u64) {
    let count = width * height;
    let sky: Vec<bool> = mask.iter().map(|value| *value >= 128).collect();
    let any_sky = sky.iter().any(|value| *value);
    let all_sky = sky.iter().all(|value| *value);
    if !any_sky || all_sky {
        return (mask.to_vec(), 0, 0);
    }
    let src: Vec<f64> = rgb.iter().map(|value| *value as f64).collect();
    // The old sky's local colour over the matte's eroded core (the whole
    // matte when the core is empty).
    let core = binary_erosion(&sky, width, height, 2);
    let weight: Vec<f64> = if core.iter().any(|value| *value) {
        core.iter().map(|value| *value as usize as f64).collect()
    } else {
        sky.iter().map(|value| *value as usize as f64).collect()
    };
    let old = local_colour(&src, &weight, width, height);
    let dist: Vec<f64> = (0..count)
        .map(|index| {
            let delta = [
                src[index * 3] - old[index * 3],
                src[index * 3 + 1] - old[index * 3 + 1],
                src[index * 3 + 2] - old[index * 3 + 2],
            ];
            (delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2]).sqrt()
        })
        .collect();
    // The horizon: a gap counts only up to the sky's lowest row in its
    // neighbourhood (a sail wide), and never below the line most of the
    // picture's sky ends on.
    let (lowest, line, local) = sky_horizon(&sky, width, height);
    let reach_wide = maximum_filter1d(&lowest, 41.max(width / 2));
    let reach: Vec<i64> = (0..width)
        .map(|x| reach_wide[x].min(line).max(local[x]))
        .collect();
    let above = |index: usize| (index / width) as i64 <= reach[index % width];
    let near: Vec<bool> = (0..count)
        .map(|index| !sky[index] && above(index) && dist[index] < SKY_TOL)
        .collect();
    // Enclosed gaps that read as sky join it: small enough, narrow enough, or
    // in the frame's top rows, and on average close to the old sky.
    let (labels, components) = label(&near, width, height);
    let mut add = vec![false; count];
    if components > 0 {
        let edt = distance_transform_edt(&near, width, height);
        let mut size = vec![0_i64; components];
        let mut top = vec![false; components];
        let mut sum = vec![0_f64; components];
        let mut radius = vec![0_f64; components];
        for index in 0..count {
            let label = labels[index];
            if label == 0 {
                continue;
            }
            let slot = (label - 1) as usize;
            size[slot] += 1;
            top[slot] |= index / width < 3;
            sum[slot] += dist[index];
            radius[slot] = radius[slot].max(edt[index]);
        }
        let share = SKY_GAP_REL * height as f64 * width as f64;
        for slot in 0..components {
            let mean = sum[slot] / size[slot] as f64;
            let ok = ((size[slot] as f64) <= share || radius[slot] <= SKY_GAP_RADIUS || top[slot])
                && mean < SKY_TOL * 0.6;
            if ok {
                let wanted = slot as i32 + 1;
                for index in 0..count {
                    if labels[index] == wanted {
                        add[index] = true;
                    }
                }
            }
        }
    }
    // Thin dark lines through the sky (rigging, a mast) leave it, softly.
    let lum = luminance(&src);
    let old_lum = luminance(&old);
    let closed = grey_closing(&lum, width, height, 2 * SKY_LINE_PX + 1);
    let hat: Vec<f64> = (0..count).map(|index| closed[index] - lum[index]).collect();
    let both = sky_both_sides(&sky, width, height);
    let line_mask: Vec<bool> = (0..count)
        .map(|index| {
            sky[index]
                && hat[index] > SKY_LINE_DARK
                && old_lum[index] - lum[index] > SKY_LINE_DARK
                && both[index]
        })
        .collect();
    let alpha: Vec<f64> = (0..count)
        .map(|index| {
            let mut alpha = if sky[index] || add[index] {
                mask[index] as f64 / 255.0
            } else {
                0.0
            };
            if add[index] {
                alpha = 1.0;
            }
            if line_mask[index] {
                let floor = (old_lum[index] - 35.0).max(20.0);
                let soft = (1.0 - hat[index] / floor).clamp(0.0, 1.0);
                alpha = alpha.min(soft);
            }
            alpha
        })
        .collect();
    let refined: Vec<u8> = alpha
        .iter()
        .map(|value| (value * 255.0).round_ties_even().clamp(0.0, 255.0) as u8)
        .collect();
    let added = add.iter().filter(|value| **value).count() as u64;
    let lines = line_mask.iter().filter(|value| **value).count() as u64;
    (refined, added, lines)
}

/// The refined mask PNG, its bbox `[x, y, w, h]` (pixels `>= 128`) and the
/// coverage percentage.
pub type RefinedSky = (Vec<u8>, Option<[u32; 4]>, f64);

/// `refine_sky_png` from the reference: the mask job's sky refinement. Decodes
/// the mask PNG (8-bit grayscale) and the picture (resized to the mask's size
/// when they differ, the reference's PIL bicubic), refines, re-encodes the
/// refined matte as a grayscale PNG, and answers its bbox `[x, y, w, h]` and
/// coverage percentage (the `>= 128` pixels).
pub fn refine_sky_png(
    mask_png: &[u8],
    picture: &[u8],
) -> Result<RefinedSky, super::mask::MaskError> {
    use image::GenericImageView;
    let mask_image = image::load_from_memory(mask_png)
        .map_err(|_| super::mask::MaskError::new("mask_png_invalid", "The mask is not a PNG."))?;
    let (mask_width, mask_height) = mask_image.dimensions();
    let mask = mask_image.to_luma8();
    let picture_image = image::load_from_memory(picture)
        .map_err(|_| super::mask::MaskError::new("mask_png_invalid", "The picture is not a PNG."))?;
    let mut rgb = picture_image.to_rgb8();
    if rgb.dimensions() != (mask_width, mask_height) {
        rgb = image::imageops::resize(
            &rgb,
            mask_width,
            mask_height,
            image::imageops::FilterType::CatmullRom,
        );
    }
    let (refined, _added, _lines) = refine_sky(
        rgb.as_raw(),
        mask_width as usize,
        mask_height as usize,
        mask.as_raw(),
    );
    let gray = image::GrayImage::from_raw(mask_width, mask_height, refined.clone())
        .ok_or_else(|| super::mask::MaskError::new("mask_png_invalid", "The mask could not be encoded."))?;
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageLuma8(gray)
        .write_to(&mut out, image::ImageFormat::Png)
        .map_err(|_| super::mask::MaskError::new("mask_png_invalid", "The mask could not be encoded."))?;
    let png = out.into_inner();
    let on: Vec<bool> = refined.iter().map(|value| *value >= 128).collect();
    let (bbox, selected) = bbox_and_coverage(&on, mask_width as usize, mask_height as usize);
    let coverage = round3(
        100.0 * selected as f64 / f64::from(mask_width) / f64::from(mask_height),
    );
    Ok((png, bbox, coverage))
}

// The reference's constants (image_edit_service.py).
pub(crate) const SKY_TOL: f64 = 22.0;
const SKY_GAP_REL: f64 = 0.004;
const SKY_GAP_RADIUS: f64 = 10.0;
pub(crate) const SKY_LINE_PX: usize = 2;
pub(crate) const SKY_LINE_DARK: f64 = 10.0;
/// Above this sigma the blur runs on a grid shrunk by sigma / 6 and comes back
/// bilinear (the reference's `NCONV_DIRECT_SIGMA` image pyramid).
const NCONV_DIRECT_SIGMA: f64 = 6.0;

/// scipy `ndimage.gaussian_filter`'s kernel: `truncate = 4.0` (radius
/// `int(4 * sigma + 0.5)`), normalised to sum 1.
fn gaussian_kernel(sigma: f64) -> (Vec<f64>, i64) {
    let radius = (4.0 * sigma + 0.5) as i64;
    let mut kernel = vec![0_f64; (2 * radius + 1) as usize];
    let mut total = 0.0;
    for (slot, weight) in kernel.iter_mut().enumerate() {
        let offset = slot as f64 - radius as f64;
        *weight = (-(offset * offset) / (2.0 * sigma * sigma)).exp();
        total += *weight;
    }
    for weight in kernel.iter_mut() {
        *weight /= total;
    }
    (kernel, radius)
}

/// scipy `ndimage.gaussian_filter`: a separable Gaussian, `mode = "reflect"` —
/// the half-sample reflection that repeats the edge (`i < 0 -> -i - 1`,
/// `i >= n -> 2n - 1 - i`), the rows first and then the columns (the order
/// scipy filters the axes in, so a sigma tuple gets the same treatment).
pub(crate) fn gaussian_filter(plane: &[f64], width: usize, height: usize, sigma: f64) -> Vec<f64> {
    gaussian_filter_axes(plane, width, height, sigma, sigma)
}

/// The same with a different sigma per axis (scipy's sigma tuple).
pub(crate) fn gaussian_filter_axes(
    plane: &[f64],
    width: usize,
    height: usize,
    sigma_y: f64,
    sigma_x: f64,
) -> Vec<f64> {
    let (kernel, radius) = gaussian_kernel(sigma_y);
    let mut rows = vec![0_f64; plane.len()];
    for y in 0..height {
        for x in 0..width {
            let mut sum = 0.0;
            for (slot, weight) in kernel.iter().enumerate() {
                let offset = slot as i64 - radius;
                let source = reflect_index(y as i64 + offset, height) as usize;
                sum += weight * plane[source * width + x];
            }
            rows[y * width + x] = sum;
        }
    }
    let (kernel, radius) = gaussian_kernel(sigma_x);
    let mut out = vec![0_f64; plane.len()];
    for y in 0..height {
        for x in 0..width {
            let mut sum = 0.0;
            for (slot, weight) in kernel.iter().enumerate() {
                let offset = slot as i64 - radius;
                let source = reflect_index(x as i64 + offset, width) as usize;
                sum += weight * rows[y * width + source];
            }
            out[y * width + x] = sum;
        }
    }
    out
}

/// scipy `ndimage.gaussian_filter1d(..., axis = 0)`: the same separable filter
/// with only the row pass (for an `(height, 3)` array this filters every
/// channel column along the rows).
pub(crate) fn gaussian_filter_rows(plane: &[f64], width: usize, height: usize, sigma: f64) -> Vec<f64> {
    let (kernel, radius) = gaussian_kernel(sigma);
    let mut out = vec![0_f64; plane.len()];
    for y in 0..height {
        for x in 0..width {
            let mut sum = 0.0;
            for (slot, weight) in kernel.iter().enumerate() {
                let offset = slot as i64 - radius;
                let source = reflect_index(y as i64 + offset, height) as usize;
                sum += weight * plane[source * width + x];
            }
            out[y * width + x] = sum;
        }
    }
    out
}

/// The reference's `_blur`: the direct filter up to sigma 6, the shrunk-grid
/// pyramid (area mean down, Gaussian, bilinear up) above it.
fn blur(plane: &[f64], width: usize, height: usize, sigma: f64) -> Vec<f64> {
    if sigma <= NCONV_DIRECT_SIGMA {
        return gaussian_filter(plane, width, height, sigma);
    }
    let factor = ((sigma / NCONV_DIRECT_SIGMA) as usize).max(1);
    let padded_height = height.div_ceil(factor) * factor;
    let padded_width = width.div_ceil(factor) * factor;
    let mut padded = vec![0_f64; padded_height * padded_width];
    for y in 0..padded_height {
        let source_y = y.min(height - 1);
        for x in 0..padded_width {
            let source_x = x.min(width - 1);
            padded[y * padded_width + x] = plane[source_y * width + source_x];
        }
    }
    let small_width = padded_width / factor;
    let small_height = padded_height / factor;
    let mut small = vec![0_f64; small_width * small_height];
    for y in 0..small_height {
        for x in 0..small_width {
            let mut sum = 0.0;
            for dy in 0..factor {
                for dx in 0..factor {
                    sum += padded[(y * factor + dy) * padded_width + x * factor + dx];
                }
            }
            small[y * small_width + x] = sum / (factor * factor) as f64;
        }
    }
    let small = gaussian_filter(&small, small_width, small_height, sigma / factor as f64);
    // Back to full size: the centre of pixel i lies at (i + 0.5) / factor - 0.5
    // on the small grid; rows interpolate first, then columns (one pass).
    let mut out = vec![0_f64; width * height];
    for y in 0..height {
        let ys = (((y as f64) + 0.5) / factor as f64 - 0.5).clamp(0.0, (small_height - 1) as f64);
        let y0 = ys.floor() as usize;
        let y1 = (y0 + 1).min(small_height - 1);
        let wy = ys - y0 as f64;
        let row: Vec<f64> = (0..small_width)
            .map(|x| {
                small[y0 * small_width + x] * (1.0 - wy) + small[y1 * small_width + x] * wy
            })
            .collect();
        for x in 0..width {
            let xs = (((x as f64) + 0.5) / factor as f64 - 0.5).clamp(0.0, (small_width - 1) as f64);
            let x0 = xs.floor() as usize;
            let x1 = (x0 + 1).min(small_width - 1);
            let wx = xs - x0 as f64;
            out[y * width + x] = row[x0] * (1.0 - wx) + row[x1] * wx;
        }
    }
    out
}

/// The reference's `_nconv`: the normalised convolution — the blurred product
/// over the blurred weight, the weight floored at 1e-6.
fn nconv(
    image: &[f64],
    weight: &[f64],
    width: usize,
    height: usize,
    sigma: f64,
) -> (Vec<f64>, Vec<f64>) {
    let den = blur(weight, width, height, sigma);
    let mut num = vec![0_f64; image.len()];
    for channel in 0..3 {
        let weighted: Vec<f64> = (0..width * height)
            .map(|index| image[index * 3 + channel] * weight[index])
            .collect();
        let blurred = blur(&weighted, width, height, sigma);
        for index in 0..width * height {
            num[index * 3 + channel] = blurred[index];
        }
    }
    for index in 0..width * height {
        let floor = den[index].max(1e-6);
        for channel in 0..3 {
            num[index * 3 + channel] /= floor;
        }
    }
    (num, den)
}

/// The reference's `local_colour`: the colour of the image near every pixel
/// over the weight (a normalised convolution), wider where there is none.
fn local_colour(image: &[f64], weight: &[f64], width: usize, height: usize) -> Vec<f64> {
    local_colour_sigmas(image, weight, width, height, &[4.0, 12.0, 40.0, 120.0])
}

/// The same with the reference's `sigmas` argument (the v2 composite asks for
/// narrower and wider bands than the default).
pub(crate) fn local_colour_sigmas(
    image: &[f64],
    weight: &[f64],
    width: usize,
    height: usize,
    sigmas: &[f64],
) -> Vec<f64> {
    let mut out: Vec<f64> = Vec::new();
    let mut have: Vec<f64> = Vec::new();
    for &sigma in sigmas {
        let (col, den) = nconv(image, weight, width, height, sigma);
        if out.is_empty() {
            out = col;
            have = den;
            continue;
        }
        for index in 0..width * height {
            let blend = (have[index] / 0.05).clamp(0.0, 1.0);
            for channel in 0..3 {
                out[index * 3 + channel] =
                    blend * out[index * 3 + channel] + (1.0 - blend) * col[index * 3 + channel];
            }
            have[index] = have[index].max(den[index]);
        }
    }
    out
}

/// The reference's `_lum`: ITU-R 601-2 luminance.
pub(crate) fn luminance(image: &[f64]) -> Vec<f64> {
    #[allow(clippy::chunks_exact_to_as_chunks)] // MSRV: as_chunks is newer than the workspace's rust-version
    image
        .chunks_exact(3)
        .map(|pixel| pixel[0] * 0.299 + pixel[1] * 0.587 + pixel[2] * 0.114)
        .collect()
}

/// scipy `ndimage.binary_erosion` with the default cross structure and
/// `border_value = 0` (the outside reads as empty), applied `iterations` times.
pub(crate) fn binary_erosion(input: &[bool], width: usize, height: usize, iterations: usize) -> Vec<bool> {
    let mut current = input.to_vec();
    for _ in 0..iterations {
        let mut next = vec![false; current.len()];
        for y in 0..height {
            for x in 0..width {
                let index = y * width + x;
                if !current[index] {
                    continue;
                }
                let up = y > 0 && current[index - width];
                let down = y + 1 < height && current[index + width];
                let left = x > 0 && current[index - 1];
                let right = x + 1 < width && current[index + 1];
                next[index] = up && down && left && right;
            }
        }
        current = next;
    }
    current
}

/// scipy `ndimage.label`: 4-connected regions, numbered in raster order (the
/// first pixel found takes the next label).
pub(crate) fn label(near: &[bool], width: usize, height: usize) -> (Vec<i32>, usize) {
    let mut labels = vec![0_i32; near.len()];
    let mut count = 0_usize;
    let mut stack = Vec::new();
    for start in 0..near.len() {
        if !near[start] || labels[start] != 0 {
            continue;
        }
        count += 1;
        labels[start] = count as i32;
        stack.push(start);
        while let Some(index) = stack.pop() {
            let x = index % width;
            let y = index / width;
            for (dx, dy) in [(-1_i64, 0_i64), (1, 0), (0, -1), (0, 1)] {
                let next_x = x as i64 + dx;
                let next_y = y as i64 + dy;
                if next_x < 0 || next_x >= width as i64 || next_y < 0 || next_y >= height as i64 {
                    continue;
                }
                let next = next_y as usize * width + next_x as usize;
                if near[next] && labels[next] == 0 {
                    labels[next] = count as i32;
                    stack.push(next);
                }
            }
        }
    }
    (labels, count)
}

/// scipy `ndimage.distance_transform_edt`: the exact Euclidean distance of
/// every selected pixel to the nearest unselected one (the Felzenszwalb
/// separable transform; squared distances in 128-bit so a column without a
/// selected pixel cannot overflow).
pub(crate) fn distance_transform_edt(near: &[bool], width: usize, height: usize) -> Vec<f64> {
    const FAR: i128 = i128::MAX / 4;
    let count = width * height;
    // Pass 1: the squared distance to the nearest unselected pixel of each
    // column (i128::MAX/4 when the column holds none).
    let mut column = vec![FAR; count];
    for x in 0..width {
        let mut nearest: Option<i128> = None;
        for y in (0..height).rev() {
            let index = y * width + x;
            if !near[index] {
                nearest = Some(y as i128);
            }
            column[index] = nearest.map(|row| (row - y as i128) * (row - y as i128)).unwrap_or(FAR);
        }
        let mut nearest: Option<i128> = None;
        for y in 0..height {
            let index = y * width + x;
            if !near[index] {
                nearest = Some(y as i128);
            }
            if let Some(row) = nearest {
                let squared = (row - y as i128) * (row - y as i128);
                column[index] = column[index].min(squared);
            }
        }
    }
    // Pass 2: the lower envelope of the column parabolas, per row.
    let mut out = vec![0_f64; count];
    let mut v = vec![0_usize; width];
    let mut z = vec![0_f64; width];
    for y in 0..height {
        let mut k = 0_usize;
        v[0] = 0;
        z[0] = f64::NEG_INFINITY;
        for q in 1..width {
            let site = column[y * width + q] as f64;
            let last = column[y * width + v[k]] as f64;
            let denominator = 2.0 * (q as f64 - v[k] as f64);
            let mut s =
                ((site + (q as f64) * (q as f64)) - (last + (v[k] as f64) * (v[k] as f64)))
                    / denominator;
            while s <= z[k] {
                k -= 1;
                let last = column[y * width + v[k]] as f64;
                let denominator = 2.0 * (q as f64 - v[k] as f64);
                s = ((site + (q as f64) * (q as f64)) - (last + (v[k] as f64) * (v[k] as f64)))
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
            let site = column[y * width + v[k]] as f64;
            let delta = q as f64 - v[k] as f64;
            out[y * width + q] = ((delta * delta + site).max(0.0)).sqrt();
        }
    }
    out
}

/// scipy `ndimage.maximum_filter1d`: the running maximum over a window of
/// `size` (left radius `size / 2`, the extra element to the right when `size`
/// is even), `mode = "reflect"`.
fn maximum_filter1d(values: &[i64], size: usize) -> Vec<i64> {
    let left = size / 2;
    let right = size - 1 - left;
    let count = values.len();
    (0..count)
        .map(|q| {
            let mut best = i64::MIN;
            for offset in -(left as i64)..=(right as i64) {
                let index = reflect_index(q as i64 + offset, count) as usize;
                best = best.max(values[index]);
            }
            best
        })
        .collect()
}

/// The reference's `sky_horizon`: per column the sky's lowest row, the line
/// most of the picture's sky ends on (the median, truncated), and the per
/// column maximum within 41 px (the mast's reach).
pub(crate) fn sky_horizon(sky: &[bool], width: usize, height: usize) -> (Vec<i64>, i64, Vec<i64>) {
    let mut lowest = vec![-1_i64; width];
    for x in 0..width {
        let mut found = -1_i64;
        for y in 0..height {
            if sky[y * width + x] {
                found = y as i64;
            }
        }
        lowest[x] = found;
    }
    let present: Vec<i64> = lowest.iter().copied().filter(|value| *value >= 0).collect();
    let line = if present.is_empty() {
        -1
    } else {
        percentile_median(&present) as i64
    };
    let local = maximum_filter1d(&lowest, 41);
    (lowest, line, local)
}

/// numpy's `percentile(values, 50)` (linear interpolation between the two
/// middle values of an even-length array).
pub(crate) fn percentile_median(values: &[i64]) -> f64 {
    let mut sorted: Vec<i64> = values.to_vec();
    sorted.sort_unstable();
    let count = sorted.len();
    if count == 1 {
        return sorted[0] as f64;
    }
    let position = 0.5 * (count as f64 - 1.0);
    let lower = position.floor() as usize;
    let upper = (position.ceil() as usize).min(count - 1);
    let fraction = position - lower as f64;
    sorted[lower] as f64 + (sorted[upper] as f64 - sorted[lower] as f64) * fraction
}

/// The reference's `sky_both_sides`: sky on both sides within a line's width
/// (above and below, or left and right) — a rope or a stay runs through the
/// sky; the top of the horizon band has sky on one side only.
pub(crate) fn sky_both_sides(sky: &[bool], width: usize, height: usize) -> Vec<bool> {
    let radius = (SKY_LINE_PX + 2) as i64;
    let any_shift = |dy0: i64, dy1: i64, dx0: i64, dx1: i64| -> Vec<bool> {
        let mut out = vec![false; sky.len()];
        for dy in dy0..=dy1 {
            for dx in dx0..=dx1 {
                for y in 0..height {
                    let source_y = y as i64 + dy;
                    if source_y < 0 || source_y >= height as i64 {
                        continue;
                    }
                    for x in 0..width {
                        let source_x = x as i64 + dx;
                        if source_x < 0 || source_x >= width as i64 {
                            continue;
                        }
                        out[y * width + x] |= sky[source_y as usize * width + source_x as usize];
                    }
                }
            }
        }
        out
    };
    let above = any_shift(-radius, -1, 0, 0);
    let below = any_shift(1, radius, 0, 0);
    let left = any_shift(0, 0, -radius, -1);
    let right = any_shift(0, 0, 1, radius);
    above
        .iter()
        .zip(&below)
        .zip(left.iter().zip(&right))
        .map(|((a, b), (l, r))| (*a && *b) || (*l && *r))
        .collect()
}

/// scipy `ndimage.grey_closing`: the grey dilation then the grey erosion over
/// a `span` x `span` square, `mode = "reflect"` (the border reads the reflected
/// image; the reference's default `border_value` never reaches it).
pub(crate) fn grey_closing(plane: &[f64], width: usize, height: usize, span: usize) -> Vec<f64> {
    let radius = (span / 2) as i64;
    let filter = |source: &[f64], take_max: bool| -> Vec<f64> {
        let mut out = vec![0_f64; source.len()];
        for y in 0..height {
            for x in 0..width {
                let mut best = if take_max { f64::NEG_INFINITY } else { f64::INFINITY };
                for dy in -radius..=radius {
                    for dx in -radius..=radius {
                        let source_y = reflect_index(y as i64 + dy, height) as usize;
                        let source_x = reflect_index(x as i64 + dx, width) as usize;
                        let value = source[source_y * width + source_x];
                        best = if take_max { best.max(value) } else { best.min(value) };
                    }
                }
                out[y * width + x] = best;
            }
        }
        out
    };
    let dilated = filter(plane, true);
    filter(&dilated, false)
}

/// The half-sample reflection scipy's `reflect` mode uses: the edge repeats
/// (`d c b a | a b c d | d c b a`), folded repeatedly with period `2n` —
/// verified against scipy 1.18 for offsets past one period (sigma 5 on a
/// 4-px axis, a 20-wide window on a 9-px axis).
pub(crate) fn reflect_index(index: i64, count: usize) -> i64 {
    let count = count as i64;
    let period = 2 * count;
    let folded = index.rem_euclid(period);
    if folded >= count {
        period - 1 - folded
    } else {
        folded
    }
}

pub(crate) fn bbox_and_coverage(on: &[bool], width: usize, height: usize) -> (Option<[u32; 4]>, u64) {
    let mut min_x = width;
    let mut min_y = height;
    let mut max_x = 0;
    let mut max_y = 0;
    let mut selected = 0_u64;
    for (index, value) in on.iter().enumerate() {
        if !*value {
            continue;
        }
        selected += 1;
        let x = index % width;
        let y = index / width;
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    if selected == 0 {
        return (None, 0);
    }
    (
        Some([
            min_x as u32,
            min_y as u32,
            (max_x - min_x + 1) as u32,
            (max_y - min_y + 1) as u32,
        ]),
        selected,
    )
}

pub(crate) fn round3(value: f64) -> f64 {
    (value * 1000.0).round_ties_even() / 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reflect_index_matches_scipy_half_sample() {
        // scipy mode "reflect": (d c b a | a b c d | d c b a).
        assert_eq!(reflect_index(-1, 4), 0);
        assert_eq!(reflect_index(-2, 4), 1);
        assert_eq!(reflect_index(-3, 4), 2);
        assert_eq!(reflect_index(4, 4), 3);
        assert_eq!(reflect_index(5, 4), 2);
        assert_eq!(reflect_index(0, 1), 0);
        assert_eq!(reflect_index(-1, 1), 0);
        // Offsets past one period fold repeatedly (scipy verified: sigma 5 on
        // a 4-px axis folds with period 2n).
        assert_eq!(reflect_index(4, 1), 0);
        assert_eq!(reflect_index(-3, 1), 0);
        assert_eq!(reflect_index(20, 4), reflect_index(4, 4));
        assert_eq!(reflect_index(-20, 4), reflect_index(-4, 4));
    }

    #[test]
    #[allow(clippy::excessive_precision)] // the values are scipy 1.18's own output
    fn gaussian_filter_reproduces_the_scipy_impulse() {
        // An impulse at index 4 of nine, sigma 1: scipy answers exactly the
        // normalised kernel (verified against scipy 1.18).
        let mut plane = vec![0_f64; 9];
        plane[4] = 1.0;
        let out = gaussian_filter(&plane, 9, 1, 1.0);
        let expected = [
            0.00013383062461474175,
            0.0044318616200312655,
            0.053991127420704409,
            0.24197144565660073,
            0.39894346935609776,
            0.24197144565660073,
            0.053991127420704409,
            0.0044318616200312655,
            0.00013383062461474175,
        ];
        for (got, want) in out.iter().zip(expected) {
            assert!((got - want).abs() < 1e-14, "{got} vs {want}");
        }
    }

    #[test]
    #[allow(clippy::excessive_precision)] // the values are scipy 1.18's own output
    fn gaussian_filter_edge_folds_like_scipy() {
        // An impulse at index 0 of nine, sigma 1: scipy's half-sample
        // reflection folds the kernel mass back onto the edge.
        let mut plane = vec![0_f64; 9];
        plane[0] = 1.0;
        let out = gaussian_filter(&plane, 9, 1, 1.0);
        let expected = [
            0.64091491501269848,
            0.29596257307730511,
            0.058422989040735673,
            0.0045656922446460071,
            0.00013383062461474175,
            0.0,
            0.0,
            0.0,
            0.0,
        ];
        for (got, want) in out.iter().zip(expected) {
            assert!((got - want).abs() < 1e-14, "{got} vs {want}");
        }
    }

    #[test]
    fn binary_erosion_uses_the_cross_and_an_empty_border() {
        let full = vec![true; 16];
        // A full 4 x 4 erodes to its 2 x 2 interior; twice, to nothing.
        let once = binary_erosion(&full, 4, 4, 1);
        assert_eq!(
            once,
            vec![
                false, false, false, false, false, true, true, false, false, true, true, false,
                false, false, false, false
            ]
        );
        assert!(binary_erosion(&full, 4, 4, 2).iter().all(|value| !*value));
        // A lone corner pixel dies (its cross leaves the frame).
        let mut corner = vec![false; 25];
        corner[0] = true;
        assert!(binary_erosion(&corner, 5, 5, 1).iter().all(|value| !*value));
    }

    #[test]
    fn labels_number_regions_in_raster_order() {
        let mut near = vec![false; 9];
        near[0] = true;
        near[4] = true;
        near[8] = true;
        let (labels, count) = label(&near, 3, 3);
        assert_eq!(count, 3);
        assert_eq!(labels[0], 1);
        assert_eq!(labels[4], 2);
        assert_eq!(labels[8], 3);
        // Diagonal neighbours are separate (4-connectivity).
        let mut touch = vec![false; 9];
        touch[0] = true;
        touch[1] = true;
        let (labels, count) = label(&touch, 3, 3);
        assert_eq!(count, 1);
        assert_eq!(labels[0], 1);
        assert_eq!(labels[1], 1);
    }

    #[test]
    fn edt_is_the_exact_euclidean_distance() {
        // A 3 x 3 with a single hole at the centre (1, 1): the edges are 1
        // away, the corners sqrt(2) (scipy verified).
        let mut near = vec![true; 9];
        near[4] = false;
        let out = distance_transform_edt(&near, 3, 3);
        let root2 = 2.0_f64.sqrt();
        let expected = [root2, 1.0, root2, 1.0, 0.0, 1.0, root2, 1.0, root2];
        for (got, want) in out.iter().zip(expected) {
            assert!((got - want).abs() < 1e-12, "{got} vs {want}");
        }
        // A hole at (0, 0): the corner is 0, its neighbours 1, the far corner
        // sqrt(8).
        let mut near = vec![true; 9];
        near[0] = false;
        let out = distance_transform_edt(&near, 3, 3);
        assert!(out[0].abs() < 1e-12);
        assert!((out[1] - 1.0).abs() < 1e-12);
        assert!((out[3] - 1.0).abs() < 1e-12);
        assert!((out[8] - 8.0_f64.sqrt()).abs() < 1e-12);
    }

    #[test]
    fn maximum_filter1d_windows_and_reflects() {
        // size 5 (odd): a 1 spreads two each way; size 4 (even): the window is
        // [q - 2, q + 1] (scipy's even-size convention).
        let v = [0, 0, 0, 1, 0, 0, 0, 0, 0];
        let five = maximum_filter1d(&v, 5);
        assert_eq!(five, [0, 1, 1, 1, 1, 1, 0, 0, 0]);
        let four = maximum_filter1d(&v, 4);
        assert_eq!(four, [0, 0, 1, 1, 1, 1, 0, 0, 0]);
        // Reflect at the ends: the lowest-row probe.
        let lowest = [5, -1, 3, -1, -1, 8];
        assert_eq!(maximum_filter1d(&lowest, 3), [5, 5, 3, 3, 8, 8]);
    }

    #[test]
    fn percentile_median_interpolates() {
        assert_eq!(percentile_median(&[1, 2, 4, 7]), 3.0);
        assert_eq!(percentile_median(&[1, 2, 3, 4]), 2.5);
        assert_eq!(percentile_median(&[5]), 5.0);
        assert_eq!(percentile_median(&[3, 1, 2]), 2.0);
    }

    #[test]
    fn grey_closing_lifts_a_thin_dark_line() {
        // A 1 px dark row through a bright plane: closing lifts it (the hat is
        // the lift), and the corner bright pixel survives at the corner only.
        let mut plane = vec![100_f64; 7 * 20];
        for x in 5..15 {
            plane[3 * 20 + x] = 20.0;
        }
        let closed = grey_closing(&plane, 20, 7, 5);
        for value in &closed {
            assert!((value - 100.0).abs() < 1e-9, "{value}");
        }
        let mut corner = vec![10_f64; 36];
        corner[0] = 200.0;
        let closed = grey_closing(&corner, 6, 6, 5);
        assert!((closed[0] - 200.0).abs() < 1e-9);
        for (index, value) in closed.iter().enumerate().skip(1) {
            assert!((value - 10.0).abs() < 1e-9, "{index}: {value}");
        }
    }

    #[test]
    fn sky_both_sides_needs_sky_on_both_sides() {
        // A sky row with a dark row above and below: sky on both sides
        // vertically. A lone sky column: sky left and right, but the row above
        // and below it is dark -> no vertical pair; horizontally it has sky on
        // both sides only where the column is.
        let mut sky = vec![false; 9 * 9];
        for x in 0..9 {
            sky[4 * 9 + x] = true; // one full sky row
        }
        let both = sky_both_sides(&sky, 9, 9);
        // The sky row itself: sky above? no (row 3 dark). So vertical fails.
        // Horizontally: sky left and right -> both sides true along the row.
        assert!(both[4 * 9 + 4]);
        // A row two above the sky row: no sky within 4 px below? row 4 is 4
        // px below row 0 -> yes within reach; but row 0 has no sky above.
        assert!(!both[0]);
        // A dark row far from any sky: nothing.
        assert!(!both[8 * 9 + 8]);
    }

    #[test]
    fn local_colour_keeps_the_channels_apart() {
        // A constant RGB picture over a full weight: the local colour is the
        // picture itself, and each channel keeps its own value.
        let width = 8;
        let height = 8;
        let mut image = vec![0_f64; width * height * 3];
        for index in 0..width * height {
            image[index * 3] = 100.0;
            image[index * 3 + 1] = 150.0;
            image[index * 3 + 2] = 200.0;
        }
        let weight = vec![1.0; width * height];
        let old = local_colour(&image, &weight, width, height);
        for index in 0..width * height {
            assert!((old[index * 3] - 100.0).abs() < 1e-9, "{}", old[index * 3]);
            assert!((old[index * 3 + 1] - 150.0).abs() < 1e-9, "{}", old[index * 3 + 1]);
            assert!((old[index * 3 + 2] - 200.0).abs() < 1e-9, "{}", old[index * 3 + 2]);
        }
    }

    #[test]
    fn refine_sky_keeps_an_empty_or_full_matte() {
        let rgb = vec![128_u8; 4 * 4 * 3];
        let empty = vec![0_u8; 16];
        let (out, added, lines) = refine_sky(&rgb, 4, 4, &empty);
        assert_eq!(out, empty);
        assert_eq!(added, 0);
        assert_eq!(lines, 0);
        let full = vec![255_u8; 16];
        let (out, _, _) = refine_sky(&rgb, 4, 4, &full);
        assert_eq!(out, full);
    }

    #[test]
    fn refine_sky_adds_a_narrow_enclosed_gap_of_sky_colour() {
        // A 12 x 12 picture: the sky matte covers everything except a 2 px
        // slot at (6, 4..5) that reads as the sky's colour (the mast-jib slot
        // SAM3 marked as subject). The slot is enclosed in the sky, above the
        // horizon, narrow (its farthest pixel is 1 px from the matte) and
        // sky-coloured -> it joins the matte at full alpha.
        let width = 12;
        let height = 12;
        let mut rgb = vec![0_u8; width * height * 3];
        let mut mask = vec![255_u8; width * height];
        for y in 0..height {
            for x in 0..width {
                let index = y * width + x;
                let slot = x == 6 && (y == 4 || y == 5);
                mask[index] = if slot { 0 } else { 255 };
                let value = if slot { 195 } else { 200 };
                rgb[index * 3] = value;
                rgb[index * 3 + 1] = value;
                rgb[index * 3 + 2] = value;
            }
        }
        let (refined, added, _lines) = refine_sky(&rgb, width, height, &mask);
        assert!(added >= 2, "the enclosed sky-coloured slot should join the matte");
        assert!(refined[4 * width + 6] >= 128);
        assert!(refined[5 * width + 6] >= 128);
    }

    #[test]
    fn refine_sky_leaves_a_sky_coloured_pixel_below_the_horizon() {
        // The gap rule only reaches up to the sky's lowest row: a
        // sky-coloured pixel in the subject BELOW the horizon stays out (the
        // water reflecting the sky is not sky).
        let width = 12;
        let height = 12;
        let mut rgb = vec![0_u8; width * height * 3];
        let mut mask = vec![0_u8; width * height];
        for y in 0..height {
            for x in 0..width {
                let index = y * width + x;
                let sky = y < 8;
                mask[index] = if sky { 255 } else { 0 };
                // The subject is dark EXCEPT a sky-coloured column at x = 6.
                let value = if sky {
                    200
                } else if x == 6 {
                    195
                } else {
                    40
                };
                rgb[index * 3] = value;
                rgb[index * 3 + 1] = value;
                rgb[index * 3 + 2] = value;
            }
        }
        let (refined, added, _lines) = refine_sky(&rgb, width, height, &mask);
        assert_eq!(added, 0, "below the horizon the gap rule does not reach");
        assert!(refined[8 * width + 6] < 128);
        assert!(refined[11 * width] < 128);
    }
}