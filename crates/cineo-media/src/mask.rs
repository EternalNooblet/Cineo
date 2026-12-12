//! Mask output from ComfyUI: decode the `MaskToImage` PNG, resample it to the
//! picture size, optionally clean click/box masks up to one object, and return
//! an 8-bit grayscale PNG with its bounding box and coverage. Ported from
//! `core/dashboard/generation/image_mask_jobs.py` (`mask_from_png`,
//! `_one_object`).

use std::collections::VecDeque;
use std::io::Cursor;

use image::{DynamicImage, GrayImage, ImageFormat};

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct MaskError {
    pub code: String,
    pub message: String,
}

impl MaskError {
    pub(crate) fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct MaskOutput {
    pub png: Vec<u8>,
    pub bbox: Option<[u32; 4]>,
    pub coverage_pct: f64,
    pub sha256: String,
}

/// `MaskToImage` output -> binary 8-bit grayscale PNG at the picture size,
/// bbox `[x, y, w, h]` of the selected pixels and their coverage percentage.
pub fn mask_from_png(
    data: &[u8],
    width: u32,
    height: u32,
    one_object: bool,
) -> Result<MaskOutput, MaskError> {
    if width == 0 || height == 0 {
        return Err(MaskError::new("mask_png_invalid", "The mask has no size."));
    }
    let decoded = image::load_from_memory_with_format(data, ImageFormat::Png)
        .map_err(|_| MaskError::new("mask_png_invalid", "The mask is not a PNG."))?;
    let mut gray = luma(&decoded);
    if gray.width() != width || gray.height() != height {
        gray = image::imageops::resize(&gray, width, height, image::imageops::FilterType::Triangle);
    }
    let mut on: Vec<bool> = gray.iter().map(|value| *value >= 128).collect();
    if one_object {
        on = one_object_mask(&on, width as usize, height as usize);
    }
    let (bbox, selected) = bbox_and_coverage(&on, width as usize, height as usize);
    let png = encode(&on, width, height)?;
    let sha256 = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&png));
    Ok(MaskOutput {
        png,
        bbox,
        coverage_pct: round3(100.0 * selected as f64 / f64::from(width) / f64::from(height)),
        sha256,
    })
}

/// PIL's `convert("L")`: ITU-R 601-2 luma (`R*299 + G*587 + B*114`) from the
/// colour channels; alpha is ignored, like the Python mask pipeline.
fn luma(image: &DynamicImage) -> GrayImage {
    let rgba = image.to_rgba8();
    let mut out = GrayImage::new(rgba.width(), rgba.height());
    for (target, pixel) in out.pixels_mut().zip(rgba.pixels()) {
        let value =
            (299 * u32::from(pixel[0]) + 587 * u32::from(pixel[1]) + 114 * u32::from(pixel[2]))
                / 1000;
        target[0] = value as u8;
    }
    out
}

/// `scipy.ndimage.binary_fill_holes` then the largest 4-connected region.
fn one_object_mask(on: &[bool], width: usize, height: usize) -> Vec<bool> {
    if !on.iter().any(|value| *value) {
        return on.to_vec();
    }
    let outside = outside_background(on, width, height);
    let filled: Vec<bool> = on
        .iter()
        .zip(&outside)
        .map(|(selected, outside)| *selected || !*outside)
        .collect();
    largest_region(&filled, width, height)
}

/// Background pixels reachable from the border through 4-connected moves.
fn outside_background(on: &[bool], width: usize, height: usize) -> Vec<bool> {
    let mut outside = vec![false; on.len()];
    let mut queue = VecDeque::new();
    let seed = |index: usize, outside: &mut Vec<bool>, queue: &mut VecDeque<usize>| {
        if !on[index] && !outside[index] {
            outside[index] = true;
            queue.push_back(index);
        }
    };
    for x in 0..width {
        seed(x, &mut outside, &mut queue);
        seed((height - 1) * width + x, &mut outside, &mut queue);
    }
    for y in 0..height {
        seed(y * width, &mut outside, &mut queue);
        seed(y * width + width - 1, &mut outside, &mut queue);
    }
    while let Some(index) = queue.pop_front() {
        let x = index % width;
        let y = index / width;
        let visit = |next: usize, outside: &mut Vec<bool>, queue: &mut VecDeque<usize>| {
            if !on[next] && !outside[next] {
                outside[next] = true;
                queue.push_back(next);
            }
        };
        if x > 0 {
            visit(index - 1, &mut outside, &mut queue);
        }
        if x + 1 < width {
            visit(index + 1, &mut outside, &mut queue);
        }
        if y > 0 {
            visit(index - width, &mut outside, &mut queue);
        }
        if y + 1 < height {
            visit(index + width, &mut outside, &mut queue);
        }
    }
    outside
}

fn largest_region(on: &[bool], width: usize, height: usize) -> Vec<bool> {
    let mut seen = vec![false; on.len()];
    let mut best: Vec<usize> = Vec::new();
    for start in 0..on.len() {
        if !on[start] || seen[start] {
            continue;
        }
        let mut region = Vec::new();
        let mut queue = VecDeque::from([start]);
        seen[start] = true;
        while let Some(index) = queue.pop_front() {
            region.push(index);
            let x = index % width;
            let y = index / width;
            let visit = |next: usize, seen: &mut Vec<bool>, queue: &mut VecDeque<usize>| {
                if on[next] && !seen[next] {
                    seen[next] = true;
                    queue.push_back(next);
                }
            };
            if x > 0 {
                visit(index - 1, &mut seen, &mut queue);
            }
            if x + 1 < width {
                visit(index + 1, &mut seen, &mut queue);
            }
            if y > 0 {
                visit(index - width, &mut seen, &mut queue);
            }
            if y + 1 < height {
                visit(index + width, &mut seen, &mut queue);
            }
        }
        if region.len() > best.len() {
            best = region;
        }
    }
    if best.is_empty() {
        return on.to_vec();
    }
    let mut keep = vec![false; on.len()];
    for index in best {
        keep[index] = true;
    }
    keep
}

fn bbox_and_coverage(on: &[bool], width: usize, height: usize) -> (Option<[u32; 4]>, u64) {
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

fn encode(on: &[bool], width: u32, height: u32) -> Result<Vec<u8>, MaskError> {
    let pixels: Vec<u8> = on
        .iter()
        .map(|value| if *value { 255 } else { 0 })
        .collect();
    let gray = GrayImage::from_raw(width, height, pixels)
        .ok_or_else(|| MaskError::new("mask_png_invalid", "The mask could not be encoded."))?;
    let mut out = Cursor::new(Vec::new());
    DynamicImage::ImageLuma8(gray)
        .write_to(&mut out, ImageFormat::Png)
        .map_err(|_| MaskError::new("mask_png_invalid", "The mask could not be encoded."))?;
    Ok(out.into_inner())
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round_ties_even() / 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(pixels: &[u8], width: u32, height: u32) -> Vec<u8> {
        let gray = GrayImage::from_raw(width, height, pixels.to_vec()).unwrap();
        let mut out = Cursor::new(Vec::new());
        DynamicImage::ImageLuma8(gray)
            .write_to(&mut out, ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    #[test]
    fn makes_a_binary_png_at_the_picture_size() {
        let mut pixels = vec![0_u8; 16];
        pixels[5] = 255;
        pixels[6] = 255;
        pixels[9] = 255;
        pixels[10] = 255;
        let output = mask_from_png(&png(&pixels, 4, 4), 4, 4, false).unwrap();
        assert_eq!(output.bbox, Some([1, 1, 2, 2]));
        assert_eq!(output.coverage_pct, 25.0);
        assert_eq!(output.sha256.len(), 64);
        let decoded = image::load_from_memory_with_format(&output.png, ImageFormat::Png)
            .unwrap()
            .to_luma8();
        assert_eq!(decoded.dimensions(), (4, 4));
        for (index, value) in decoded.iter().enumerate() {
            let expected = if matches!(index, 5 | 6 | 9 | 10) {
                255
            } else {
                0
            };
            assert_eq!(*value, expected, "pixel {index}");
        }
    }

    #[test]
    fn one_object_fills_holes_and_keeps_the_largest_region() {
        let mut pixels = vec![0_u8; 36];
        for x in 0..3 {
            for y in 0..3 {
                pixels[y * 6 + x] = 255;
            }
        }
        pixels[7] = 0;
        pixels[30] = 255;
        let output = mask_from_png(&png(&pixels, 6, 6), 6, 6, true).unwrap();
        assert_eq!(output.bbox, Some([0, 0, 3, 3]));
        assert_eq!(output.coverage_pct, 25.0);
        let decoded = image::load_from_memory_with_format(&output.png, ImageFormat::Png)
            .unwrap()
            .to_luma8();
        assert_eq!(decoded.get_pixel(1, 1)[0], 255);
        assert_eq!(decoded.get_pixel(5, 5)[0], 0);
    }
}
