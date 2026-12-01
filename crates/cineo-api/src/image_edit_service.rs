//! Crop, paste and proof for `/api/image/edit`.
//!
//! Ported from `core/dashboard/generation/image_edit_service.py` with the
//! `image` crate instead of PIL/numpy: a mask at picture size, the crop the
//! model sees at its work size, the neutral grey of Fill/Remove, the latent
//! mask's soft alpha, Outpaint's deterministic canvas and the paste-back that
//! leaves every pixel outside the mask byte-identical.

use std::io::Cursor;

use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
use image::imageops::FilterType;
use image::{GrayImage, ImageEncoder, Luma, Rgb, RgbImage, Rgba, RgbaImage};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::image_edit_contract::{self, Target};

pub const MAX_SOURCE_PIXELS: u64 = 67_108_864;
pub const MASK_MAX_BYTES: usize = 32 * 1024 * 1024;
pub const NEUTRAL_GREY: u8 = 128;
pub const REMOVE_GROW_FRACTION: f64 = 0.04;
pub const FILL_GREY_AT: u8 = 128;

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct EditServiceError {
    pub code: String,
    pub message: String,
}

impl EditServiceError {
    fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
        }
    }
}

fn hex_digest(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

pub fn encode_png(image: &DynamicImageRef<'_>) -> Result<Vec<u8>, EditServiceError> {
    let mut out = Cursor::new(Vec::new());
    let (width, height) = image.dimensions();
    let rgba = image.to_rgba8();
    PngEncoder::new_with_quality(&mut out, CompressionType::Default, PngFilter::Adaptive)
        .write_image(
            rgba.as_raw(),
            width,
            height,
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|_| {
            EditServiceError::new("invalid_picture", "The picture could not be written")
        })?;
    Ok(out.into_inner())
}

pub enum DynamicImageRef<'a> {
    Rgb(&'a RgbImage),
    Rgba(&'a RgbaImage),
    Gray(&'a GrayImage),
}

impl DynamicImageRef<'_> {
    pub fn dimensions(&self) -> (u32, u32) {
        match self {
            Self::Rgb(image) => image.dimensions(),
            Self::Rgba(image) => image.dimensions(),
            Self::Gray(image) => image.dimensions(),
        }
    }

    fn to_rgba8(&self) -> RgbaImage {
        match self {
            Self::Rgb(image) => {
                let mut out = RgbaImage::new(image.width(), image.height());
                for (target, pixel) in out.pixels_mut().zip(image.pixels()) {
                    *target = Rgba([pixel[0], pixel[1], pixel[2], 255]);
                }
                out
            }
            Self::Rgba(image) => (*image).clone(),
            Self::Gray(image) => {
                let mut out = RgbaImage::new(image.width(), image.height());
                for (target, pixel) in out.pixels_mut().zip(image.pixels()) {
                    *target = Rgba([pixel[0], pixel[0], pixel[0], 255]);
                }
                out
            }
        }
    }
}

pub fn png_size(data: &[u8]) -> Result<(u32, u32), EditServiceError> {
    if data.len() < 24 || &data[..8] != b"\x89PNG\r\n\x1a\n" || &data[12..16] != b"IHDR" {
        return Err(EditServiceError::new(
            "invalid_picture",
            "The picture is not a PNG",
        ));
    }
    Ok((
        u32::from_be_bytes([data[16], data[17], data[18], data[19]]),
        u32::from_be_bytes([data[20], data[21], data[22], data[23]]),
    ))
}

pub fn decode_picture(data: &[u8]) -> Result<RgbImage, EditServiceError> {
    let image = image::load_from_memory_with_format(data, image::ImageFormat::Png)
        .map_err(|_| EditServiceError::new("invalid_picture", "The picture is not a PNG"))?;
    let (width, height) = (image.width(), image.height());
    if width == 0 || height == 0 {
        return Err(EditServiceError::new(
            "invalid_picture",
            "The picture is not a PNG",
        ));
    }
    if u64::from(width) * u64::from(height) > MAX_SOURCE_PIXELS {
        return Err(EditServiceError::new(
            "picture_too_large",
            "The picture is too large to edit",
        ));
    }
    Ok(image.to_rgb8())
}

pub fn decode_mask(data: &[u8], size: (u32, u32)) -> Result<GrayImage, EditServiceError> {
    if data.is_empty() || data.len() > MASK_MAX_BYTES {
        return Err(EditServiceError::new(
            "invalid_mask",
            "The selection mask is invalid",
        ));
    }
    let image = image::load_from_memory_with_format(data, image::ImageFormat::Png)
        .map_err(|_| EditServiceError::new("invalid_mask", "The selection mask is invalid"))?;
    if (image.width(), image.height()) != size {
        return Err(EditServiceError::new(
            "mask_size_mismatch",
            &format!(
                "The selection mask must be {} x {} (the picture size)",
                size.0, size.1
            ),
        ));
    }
    Ok(image.to_luma8())
}

pub fn mask_bbox(mask: &GrayImage) -> Option<[i64; 4]> {
    let mut x0 = mask.width();
    let mut y0 = mask.height();
    let mut x1 = 0;
    let mut y1 = 0;
    for (x, y, pixel) in mask.enumerate_pixels() {
        if pixel[0] > 0 {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x + 1);
            y1 = y1.max(y + 1);
        }
    }
    if x1 == 0 && y1 == 0 {
        None
    } else {
        Some([x0 as i64, y0 as i64, x1 as i64, y1 as i64])
    }
}

pub fn mask_coverage(mask: &GrayImage) -> f64 {
    let total = u64::from(mask.width()) * u64::from(mask.height());
    if total == 0 {
        return 0.0;
    }
    let selected = mask.pixels().filter(|pixel| pixel[0] > 0).count() as f64;
    (selected * 100_000.0 / total as f64).round() / 1000.0
}

fn max_filter(image: &GrayImage, radius: u32) -> GrayImage {
    if radius == 0 {
        return image.clone();
    }
    let (width, height) = image.dimensions();
    let mut out = GrayImage::new(width, height);
    for y in 0..height {
        for x in 0..width {
            let x0 = x.saturating_sub(radius);
            let y0 = y.saturating_sub(radius);
            let x1 = (x + radius + 1).min(width);
            let y1 = (y + radius + 1).min(height);
            let mut value = 0u8;
            for yy in y0..y1 {
                for xx in x0..x1 {
                    value = value.max(image.get_pixel(xx, yy)[0]);
                }
            }
            out.put_pixel(x, y, Luma([value]));
        }
    }
    out
}

fn blur(image: &GrayImage, sigma: f32) -> GrayImage {
    if sigma <= 0.0 {
        return image.clone();
    }
    image::imageops::blur(image, sigma)
}

fn edit_region(mask: &GrayImage, grow: u32) -> GrayImage {
    if grow == 0 {
        return mask.clone();
    }
    let grown = max_filter(mask, grow);
    let soft = blur(&grown, grow as f32 / 2.0);
    let mut out = mask.clone();
    for (target, pixel) in out.pixels_mut().zip(soft.pixels()) {
        target[0] = target[0].max(pixel[0]);
    }
    out
}

pub fn neutral_grow(crop: [i64; 4], mode: Option<&str>) -> u32 {
    match mode {
        Some("remove") => {
            ((crop[2].max(crop[3]) as f64 * REMOVE_GROW_FRACTION).round() as u32).max(2)
        }
        _ => 0,
    }
}

fn neutralise(piece: &RgbImage, region: &GrayImage, work: (u32, u32), grey_at: u8) -> RgbImage {
    let hard = GrayImage::from_fn(region.width(), region.height(), |x, y| {
        Luma([if region.get_pixel(x, y)[0] >= grey_at {
            255
        } else {
            0
        }])
    });
    let resized = image::imageops::resize(&hard, work.0, work.1, FilterType::Triangle);
    let mut out = piece.clone();
    for (target, alpha) in out.pixels_mut().zip(resized.pixels()) {
        let weight = f32::from(alpha[0]) / 255.0;
        for channel in 0..3 {
            let value =
                f32::from(target[channel]) * (1.0 - weight) + f32::from(NEUTRAL_GREY) * weight;
            target[channel] = value.round().clamp(0.0, 255.0) as u8;
        }
    }
    out
}

pub fn soft_mask(mask: &GrayImage, crop: [i64; 4], work: (u32, u32), spec: &Value) -> GrayImage {
    let (x, y, w, h) = (crop[0], crop[1], crop[2], crop[3]);
    let mut selection = GrayImage::new(w as u32, h as u32);
    for yy in 0..h {
        for xx in 0..w {
            selection.put_pixel(
                xx as u32,
                yy as u32,
                *mask.get_pixel((x + xx) as u32, (y + yy) as u32),
            );
        }
    }
    let sel = image::imageops::resize(&selection, work.0, work.1, FilterType::Triangle);
    let mode = spec.get("mode").and_then(Value::as_str);
    let (grow, blur_sigma) = if mode == Some("scaled") {
        let feather_rel = spec
            .get("feather_rel")
            .and_then(Value::as_f64)
            .unwrap_or(0.10);
        let min_px = spec
            .get("feather_min_px")
            .and_then(Value::as_f64)
            .unwrap_or(32.0);
        let max_short_rel = spec
            .get("feather_max_short_rel")
            .and_then(Value::as_f64)
            .unwrap_or(0.25);
        let diag = (f64::from(work.0).powi(2) + f64::from(work.1).powi(2)).sqrt();
        let feather = (diag * feather_rel)
            .max(min_px)
            .min(f64::from(work.0.min(work.1)) * max_short_rel);
        let offset = spec
            .get("grow_offset_px")
            .and_then(Value::as_f64)
            .unwrap_or(4.0);
        (
            (feather / 2.0 + offset).round() as u32,
            (feather / 2.0) as f32,
        )
    } else {
        (
            spec.get("grow_px").and_then(Value::as_u64).unwrap_or(0) as u32,
            spec.get("blur_px").and_then(Value::as_f64).unwrap_or(0.0) as f32,
        )
    };
    let mut region = sel.clone();
    if grow > 0 {
        region = max_filter(&region, grow);
    }
    if blur_sigma > 0.0 {
        region = blur(&region, blur_sigma);
    }
    let work_mask = GrayImage::from_fn(work.0, work.1, |x, y| {
        let region = region.get_pixel(x, y)[0];
        let selected = sel.get_pixel(x, y)[0];
        let selected = if selected >= 128 { 255 } else { selected };
        Luma([region.max(selected)])
    });
    let back = image::imageops::resize(&work_mask, w as u32, h as u32, FilterType::Triangle);
    let mut full = GrayImage::new(mask.width(), mask.height());
    for yy in 0..h {
        for xx in 0..w {
            let px = (x + xx) as u32;
            let py = (y + yy) as u32;
            full.put_pixel(
                px,
                py,
                Luma([back.get_pixel(xx as u32, yy as u32)[0].max(mask.get_pixel(px, py)[0])]),
            );
        }
    }
    full
}

pub struct Prepared {
    pub source_size: (u32, u32),
    pub mask_bbox: [i64; 4],
    pub crop_box: [i64; 4],
    pub work_size: (u32, u32),
    pub crop_png: Vec<u8>,
    pub crop_sha256: String,
    pub mask_sha256: String,
    pub mask_coverage_pct: f64,
    pub neutral: Value,
    pub latent_mask: Option<Value>,
}

#[allow(clippy::too_many_arguments)]
pub fn prepare(
    source_png: &[u8],
    mask_png: &[u8],
    factor: f64,
    target: &Target,
    neutral: Option<&str>,
    cover: Option<[i64; 4]>,
    latent: Option<&Value>,
) -> Result<Prepared, EditServiceError> {
    let source = decode_picture(source_png)?;
    let (width, height) = source.dimensions();
    let mask = decode_mask(mask_png, (width, height))?;
    let Some(bbox) = mask_bbox(&mask) else {
        return Err(EditServiceError::new(
            "empty_mask",
            "The selection is empty",
        ));
    };
    let around = if let Some(cover) = cover {
        [
            bbox[0].min(cover[0]),
            bbox[1].min(cover[1]),
            bbox[2].max(cover[2]),
            bbox[3].max(cover[3]),
        ]
    } else {
        bbox
    };
    let crop = image_edit_contract::crop_box(
        around,
        i64::from(width),
        i64::from(height),
        factor,
        image_edit_contract::MIN_CROP_SIDE,
        target.grid,
    )
    .map_err(|error| EditServiceError::new(&error.code, &error.message))?;
    let work =
        image_edit_contract::work_size(crop[2], crop[3], target.work_resolution, target.grid);
    let work = (work[0] as u32, work[1] as u32);
    let piece = image::imageops::crop_imm(
        &source,
        crop[0] as u32,
        crop[1] as u32,
        crop[2] as u32,
        crop[3] as u32,
    )
    .to_image();
    let mut piece = if piece.dimensions() != work {
        image::imageops::resize(&piece, work.0, work.1, FilterType::Lanczos3)
    } else {
        piece
    };
    let mode = neutral;
    if let Some(mode) = mode {
        if mode != "outpaint" {
            let region = edit_region(&mask, neutral_grow(crop, Some(mode)));
            piece = neutralise(
                &piece,
                &image::imageops::crop_imm(
                    &region,
                    crop[0] as u32,
                    crop[1] as u32,
                    crop[2] as u32,
                    crop[3] as u32,
                )
                .to_image(),
                work,
                if mode == "fill" { FILL_GREY_AT } else { 1 },
            );
        }
    }
    let mut latent_facts = None;
    let crop_png = if let Some(latent) = latent {
        let full = soft_mask(&mask, crop, work, latent);
        let mut rgba = RgbaImage::new(work.0, work.1);
        for (target_pixel, pixel) in rgba.pixels_mut().zip(piece.pixels()) {
            *target_pixel = Rgba([pixel[0], pixel[1], pixel[2], 255]);
        }
        for y in 0..work.1 {
            for x in 0..work.0 {
                let source_x = (crop[0] as u32) + (x * (crop[2] as u32) / work.0);
                let source_y = (crop[1] as u32) + (y * (crop[3] as u32) / work.1);
                let alpha = 255u8.saturating_sub(full.get_pixel(source_x, source_y)[0]);
                rgba.get_pixel_mut(x, y)[3] = alpha;
            }
        }
        let png = encode_png(&DynamicImageRef::Rgba(&rgba))?;
        let soft_pixels = full.pixels().filter(|pixel| pixel[0] > 0).count();
        latent_facts = Some({
            let mut facts = latent.as_object().cloned().unwrap_or_default();
            facts.insert("soft_pixels".to_string(), Value::from(soft_pixels as u64));
            Value::Object(facts)
        });
        png
    } else {
        encode_png(&DynamicImageRef::Rgb(&piece))?
    };
    Ok(Prepared {
        source_size: (width, height),
        mask_bbox: bbox,
        crop_box: crop,
        work_size: work,
        crop_sha256: hex_digest(&crop_png),
        crop_png,
        mask_sha256: hex_digest(mask_png),
        mask_coverage_pct: mask_coverage(&mask),
        neutral: mode.map(Value::from).unwrap_or(Value::Bool(false)),
        latent_mask: latent_facts,
    })
}

pub struct Outpaint {
    pub canvas_png: Vec<u8>,
    pub mask_png: Vec<u8>,
    pub source_size: (u32, u32),
    pub band_px: i64,
}

pub fn outpaint_canvas(source_png: &[u8], margins: [i64; 4]) -> Result<Outpaint, EditServiceError> {
    let source = decode_picture(source_png)?;
    let (width, height) = source.dimensions();
    let [left, top, right, bottom] = margins;
    let canvas_width = i64::from(width) + left + right;
    let canvas_height = i64::from(height) + top + bottom;
    if canvas_width * canvas_height > MAX_SOURCE_PIXELS as i64 {
        return Err(EditServiceError::new(
            "picture_too_large",
            "The outpainted picture would be too large",
        ));
    }
    let mut canvas = RgbImage::from_pixel(
        canvas_width as u32,
        canvas_height as u32,
        Rgb([NEUTRAL_GREY, NEUTRAL_GREY, NEUTRAL_GREY]),
    );
    image::imageops::replace(&mut canvas, &source, left, top);
    let band = ((i64::from(width.max(height)) as f64) * image_edit_contract::OUTPAINT_BAND_FRACTION)
        .round() as i64;
    let band = band.max(2);
    let mut mask = GrayImage::from_pixel(canvas_width as u32, canvas_height as u32, Luma([255]));
    let mut inner = GrayImage::new(width, height);
    for y in 0..height {
        for x in 0..width {
            let mut weight = 0.0f64;
            if left > 0 {
                weight =
                    weight.max((1.0 - (f64::from(x) + 1.0) / (band as f64 + 1.0)).clamp(0.0, 1.0));
            }
            if right > 0 {
                weight = weight.max(
                    (1.0 - (f64::from(width - 1 - x) + 1.0) / (band as f64 + 1.0)).clamp(0.0, 1.0),
                );
            }
            if top > 0 {
                weight =
                    weight.max((1.0 - (f64::from(y) + 1.0) / (band as f64 + 1.0)).clamp(0.0, 1.0));
            }
            if bottom > 0 {
                weight = weight.max(
                    (1.0 - (f64::from(height - 1 - y) + 1.0) / (band as f64 + 1.0)).clamp(0.0, 1.0),
                );
            }
            inner.put_pixel(
                x,
                y,
                Luma([(weight * 255.0).round().clamp(0.0, 255.0) as u8]),
            );
        }
    }
    image::imageops::replace(&mut mask, &inner, left, top);
    Ok(Outpaint {
        canvas_png: encode_png(&DynamicImageRef::Rgb(&canvas))?,
        mask_png: encode_png(&DynamicImageRef::Gray(&mask))?,
        source_size: (width, height),
        band_px: band,
    })
}

fn unmasked_hash(source: &RgbImage, mask: &GrayImage) -> String {
    let mut hasher = Sha256::new();
    for (pixel, alpha) in source.pixels().zip(mask.pixels()) {
        if alpha[0] == 0 {
            hasher.update(pixel.0);
        }
    }
    hex::encode(hasher.finalize())
}

fn color_match(piece: &mut RgbImage, reference: &RgbImage, mask: &GrayImage) {
    let mut kept = 0usize;
    let mut piece_mean = [0.0f64; 3];
    let mut reference_mean = [0.0f64; 3];
    for (pixel, alpha) in piece.pixels().zip(mask.pixels()) {
        if alpha[0] != 0 {
            continue;
        }
        kept += 1;
        for channel in 0..3 {
            piece_mean[channel] += f64::from(pixel[channel]);
        }
    }
    for (pixel, alpha) in reference.pixels().zip(mask.pixels()) {
        if alpha[0] == 0 {
            for channel in 0..3 {
                reference_mean[channel] += f64::from(pixel[channel]);
            }
        }
    }
    if kept < 64 {
        return;
    }
    for channel in 0..3 {
        piece_mean[channel] /= kept as f64;
        reference_mean[channel] /= kept as f64;
    }
    let mut piece_std = [0.0f64; 3];
    let mut reference_std = [0.0f64; 3];
    for (pixel, alpha) in piece.pixels().zip(mask.pixels()) {
        if alpha[0] != 0 {
            continue;
        }
        for channel in 0..3 {
            let diff = f64::from(pixel[channel]) - piece_mean[channel];
            piece_std[channel] += diff * diff;
        }
    }
    for (pixel, alpha) in reference.pixels().zip(mask.pixels()) {
        if alpha[0] != 0 {
            continue;
        }
        for channel in 0..3 {
            let diff = f64::from(pixel[channel]) - reference_mean[channel];
            reference_std[channel] += diff * diff;
        }
    }
    for channel in 0..3 {
        piece_std[channel] = (piece_std[channel] / kept as f64).sqrt();
        reference_std[channel] = (reference_std[channel] / kept as f64).sqrt();
        if piece_std[channel] == 0.0 {
            piece_std[channel] = 1.0;
        }
        if reference_std[channel] == 0.0 {
            reference_std[channel] = 1.0;
        }
    }
    for pixel in piece.pixels_mut() {
        for channel in 0..3 {
            let value = (f64::from(pixel[channel]) - piece_mean[channel])
                * (reference_std[channel] / piece_std[channel])
                + reference_mean[channel];
            pixel[channel] = value.round().clamp(0.0, 255.0) as u8;
        }
    }
}

pub struct Stitched {
    pub patch_png: Vec<u8>,
    pub composite_png: Vec<u8>,
    pub model_output_size: (u32, u32),
    pub unmasked_sha256_before: String,
    pub unmasked_sha256_after: String,
    pub changed_outside_mask: u64,
    pub changed_pixels: u64,
    pub changed_bbox: Option<[u32; 4]>,
    pub grow_px: u32,
    pub latent_mask: bool,
}

#[allow(clippy::too_many_arguments)]
pub fn stitch(
    source_png: &[u8],
    mask_png: &[u8],
    output_png: &[u8],
    crop: [i64; 4],
    color_match_output: bool,
    neutral: Option<&str>,
    latent: Option<&Value>,
) -> Result<Stitched, EditServiceError> {
    let source = decode_picture(source_png)?;
    let (width, height) = source.dimensions();
    let mut mask = decode_mask(mask_png, (width, height))?;
    let output = decode_picture(output_png)?;
    let model_output_size = output.dimensions();
    let mut grow = 0;
    if let Some(latent) = latent {
        let work = latent
            .get("work_size")
            .and_then(Value::as_array)
            .and_then(|values| {
                Some((
                    values.first()?.as_u64()? as u32,
                    values.get(1)?.as_u64()? as u32,
                ))
            })
            .unwrap_or(model_output_size);
        mask = soft_mask(&mask, crop, work, latent);
    } else if let Some(mode) = neutral {
        grow = neutral_grow(crop, Some(mode));
        if grow > 0 {
            mask = edit_region(&mask, grow);
        }
    }
    let piece = image::imageops::crop_imm(
        &source,
        crop[0] as u32,
        crop[1] as u32,
        crop[2] as u32,
        crop[3] as u32,
    )
    .to_image();
    let mut output = if output.dimensions() != piece.dimensions() {
        image::imageops::resize(&output, piece.width(), piece.height(), FilterType::Lanczos3)
    } else {
        output
    };
    let region = image::imageops::crop_imm(
        &mask,
        crop[0] as u32,
        crop[1] as u32,
        crop[2] as u32,
        crop[3] as u32,
    )
    .to_image();
    if color_match_output {
        color_match(&mut output, &piece, &region);
    }
    let mut composite = source.clone();
    for y in 0..piece.height() {
        for x in 0..piece.width() {
            let alpha = u32::from(region.get_pixel(x, y)[0]);
            if alpha == 0 {
                continue;
            }
            let target = composite.get_pixel_mut(crop[0] as u32 + x, crop[1] as u32 + y);
            let output_pixel = output.get_pixel(x, y);
            for channel in 0..3 {
                let value = (u32::from(output_pixel[channel]) * alpha
                    + u32::from(target[channel]) * (255 - alpha)
                    + 127)
                    / 255;
                target[channel] = value as u8;
            }
        }
    }
    let mut patch = RgbaImage::from_fn(width, height, |x, y| {
        let pixel = source.get_pixel(x, y);
        Rgba([pixel[0], pixel[1], pixel[2], mask.get_pixel(x, y)[0]])
    });
    for y in 0..piece.height() {
        for x in 0..piece.width() {
            let target = patch.get_pixel_mut(crop[0] as u32 + x, crop[1] as u32 + y);
            let pixel = output.get_pixel(x, y);
            target[0] = pixel[0];
            target[1] = pixel[1];
            target[2] = pixel[2];
        }
    }
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    let mut changed_pixels = 0u64;
    let mut changed_outside_mask = 0u64;
    for y in 0..height {
        for x in 0..width {
            let before = source.get_pixel(x, y);
            let after = composite.get_pixel(x, y);
            if before != after {
                changed_pixels += 1;
                if mask.get_pixel(x, y)[0] == 0 {
                    changed_outside_mask += 1;
                }
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
            }
        }
    }
    let changed_bbox = (x0 != u32::MAX).then(|| [x0, y0, x1 - x0, y1 - y0]);
    Ok(Stitched {
        patch_png: encode_png(&DynamicImageRef::Rgba(&patch))?,
        composite_png: encode_png(&DynamicImageRef::Rgb(&composite))?,
        model_output_size,
        unmasked_sha256_before: unmasked_hash(&source, &mask),
        unmasked_sha256_after: unmasked_hash(&composite, &mask),
        changed_outside_mask,
        changed_pixels,
        changed_bbox,
        grow_px: grow,
        latent_mask: latent.is_some(),
    })
}
