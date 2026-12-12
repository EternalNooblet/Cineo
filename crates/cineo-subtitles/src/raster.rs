//! One subtitle rasteriser for the Cut viewer and the burned-in film (lane
//! w23-subs, CUT-011), ported from
//! `core/dashboard/timeline_export/subtitle_raster.py`.
//!
//! A state (one cue, and in the Social style the active word) is drawn at the
//! cut's format as a transparent RGBA PNG the size of the frame. The viewer
//! lays exactly these PNGs over the program monitor
//! (`/projects/subtitles/frame`), and the film's burn-in overlays the same
//! PNGs frame by frame (`burn_inputs` in `cineo-export`), so the viewer shows
//! what is exported by construction.
//!
//! Fonts: the system's own (Windows Arial / Georgia / Consolas, macOS
//! Helvetica / Georgia / Menlo, Linux DejaVu), else a bundled fallback. The
//! font file is part of the state key, so a cached PNG is never drawn with
//! another font.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use ab_glyph::{Font, FontVec, Glyph, PxScale, ScaleFont};
use image::{Rgba, RgbaImage};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};


pub const RASTER_VERSION: &str = "w23-subs/1";

fn font_file(name: &str) -> Option<String> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<String>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(found) = cache.lock().expect("font cache").get(name) {
        return found.clone();
    }
    let candidates: &[&str] = match name {
        "sans" => &[
            "arial.ttf",
            "Arial.ttf",
            "Helvetica.ttc",
            "DejaVuSans.ttf",
            "LiberationSans-Regular.ttf",
        ],
        "sans_bold" => &[
            "arialbd.ttf",
            "Arial Bold.ttf",
            "HelveticaNeue.ttc",
            "DejaVuSans-Bold.ttf",
            "LiberationSans-Bold.ttf",
        ],
        "serif" => &[
            "georgia.ttf",
            "Georgia.ttf",
            "DejaVuSerif.ttf",
            "LiberationSerif-Regular.ttf",
        ],
        "mono" => &[
            "consola.ttf",
            "Menlo.ttc",
            "DejaVuSansMono.ttf",
            "LiberationMono-Regular.ttf",
        ],
        _ => &[],
    };
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(windir) = std::env::var_os("WINDIR") {
        dirs.push(PathBuf::from(windir).join("Fonts"));
    }
    dirs.push(PathBuf::from("/System/Library/Fonts"));
    dirs.push(PathBuf::from("/System/Library/Fonts/Supplemental"));
    dirs.push(PathBuf::from("/Library/Fonts"));
    dirs.push(PathBuf::from("/usr/share/fonts/truetype/dejavu"));
    dirs.push(PathBuf::from("/usr/share/fonts/truetype/liberation"));
    dirs.push(PathBuf::from("/usr/share/fonts"));
    let mut found = None;
    'outer: for candidate in candidates {
        for directory in &dirs {
            let path = directory.join(candidate);
            if path.is_file() {
                found = Some(path.to_string_lossy().to_string());
                break 'outer;
            }
        }
    }
    // Distributions that file fonts in subdirectories of /usr/share/fonts
    // (Arch's TTF/, Noto's noto/, …) are searched recursively, so a machine
    // with the font installed still draws with it instead of the fallback.
    if found.is_none() {
        'outer: for candidate in candidates {
            for root in ["/usr/share/fonts", "/usr/local/share/fonts"] {
                if let Some(path) = find_recursive(Path::new(root), candidate, 0) {
                    found = Some(path.to_string_lossy().to_string());
                    break 'outer;
                }
            }
        }
    }
    cache
        .lock()
        .expect("font cache")
        .insert(name.to_string(), found.clone());
    found
}

fn find_recursive(root: &Path, candidate: &str, depth: usize) -> Option<PathBuf> {
    if depth > 4 {
        return None;
    }
    let direct = root.join(candidate);
    if direct.is_file() {
        return Some(direct);
    }
    let entries = std::fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_recursive(&path, candidate, depth + 1) {
                return Some(found);
            }
        } else if entry.file_name() == candidate {
            return Some(path);
        }
    }
    None
}

fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = Map::new();
            for key in keys {
                out.insert(key.clone(), sorted(&map[key]));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

pub fn state_key(
    track: &Value,
    cue: &Value,
    active: Option<i64>,
    width: u32,
    height: u32,
) -> String {
    let style = track.get("style").cloned().unwrap_or(Value::Null);
    let rules = track.get("rules").cloned().unwrap_or(Value::Null);
    let font = font_file(style.get("font").and_then(Value::as_str).unwrap_or("sans"));
    let payload = json!([
        RASTER_VERSION,
        width,
        height,
        style,
        rules,
        cue.get("text").cloned().unwrap_or(Value::Null),
        active,
        font
    ]);
    let bytes = serde_json::to_vec(&sorted(&payload)).unwrap_or_default();
    hex::encode(Sha256::digest(&bytes))[..32].to_string()
}

fn rgba(color: &str, alpha: f64) -> Rgba<u8> {
    let value = |start: usize| {
        u8::from_str_radix(color.get(start..start + 2).unwrap_or("00"), 16).unwrap_or(0)
    };
    Rgba([
        value(1),
        value(3),
        value(5),
        (255.0 * alpha).round().clamp(0.0, 255.0) as u8,
    ])
}

fn blend(image: &mut RgbaImage, x: i32, y: i32, color: Rgba<u8>, coverage: f32) {
    if x < 0 || y < 0 || x >= image.width() as i32 || y >= image.height() as i32 {
        return;
    }
    let alpha = (color.0[3] as f32 / 255.0) * coverage.clamp(0.0, 1.0);
    if alpha <= 0.0 {
        return;
    }
    let pixel = image.get_pixel_mut(x as u32, y as u32);
    let out_a = alpha + (pixel.0[3] as f32 / 255.0) * (1.0 - alpha);
    if out_a <= 0.0 {
        *pixel = Rgba([0, 0, 0, 0]);
        return;
    }
    for channel in 0..3 {
        pixel.0[channel] = (((color.0[channel] as f32 * alpha)
            + (pixel.0[channel] as f32 * (pixel.0[3] as f32 / 255.0) * (1.0 - alpha)))
            / out_a)
            .round()
            .clamp(0.0, 255.0) as u8;
    }
    pixel.0[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

#[allow(clippy::too_many_arguments)]
fn draw_text(
    image: &mut RgbaImage,
    font: &FontVec,
    text: &str,
    x: f32,
    baseline: f32,
    size: f32,
    color: Rgba<u8>,
    stroke: u8,
    stroke_color: Rgba<u8>,
) {
    let scaled = font.as_scaled(PxScale::from(size));
    let mut caret = x;
    if stroke > 0 {
        for offset_x in -1..=1 {
            for offset_y in -1..=1 {
                if offset_x == 0 && offset_y == 0 {
                    continue;
                }
                let mut caret = caret;
                for ch in text.chars() {
                    let glyph_id = font.glyph_id(ch);
                    let glyph: Glyph = glyph_id.with_scale_and_position(
                        PxScale::from(size),
                        ab_glyph::point(
                            caret + offset_x as f32 * stroke as f32,
                            baseline + offset_y as f32 * stroke as f32,
                        ),
                    );
                    if let Some(outline) = font.outline_glyph(glyph) {
                        let bounds = outline.px_bounds();
                        outline.draw(|gx, gy, coverage| {
                            blend(
                                image,
                                bounds.min.x as i32 + gx as i32,
                                bounds.min.y as i32 + gy as i32,
                                stroke_color,
                                coverage,
                            );
                        });
                    }
                    caret += scaled.h_advance(glyph_id);
                }
            }
        }
    }
    for ch in text.chars() {
        let glyph_id = font.glyph_id(ch);
        let glyph: Glyph = glyph_id
            .with_scale_and_position(PxScale::from(size), ab_glyph::point(caret, baseline));
        if let Some(outline) = font.outline_glyph(glyph) {
            let bounds = outline.px_bounds();
            outline.draw(|gx, gy, coverage| {
                blend(
                    image,
                    bounds.min.x as i32 + gx as i32,
                    bounds.min.y as i32 + gy as i32,
                    color,
                    coverage,
                );
            });
        }
        caret += scaled.h_advance(glyph_id);
    }
}

fn font_bytes(name: &str) -> Option<Vec<u8>> {
    let path = font_file(name)?;
    std::fs::read(path).ok()
}

fn round_half_even(value: f64) -> f64 {
    let floor = value.floor();
    if value - floor == 0.5 {
        if (floor / 2.0).fract() == 0.0 {
            floor
        } else {
            floor + 1.0
        }
    } else {
        value.round()
    }
}

pub fn render(
    track: &Value,
    cue: &Value,
    active: Option<i64>,
    width: u32,
    height: u32,
) -> RgbaImage {
    let style = track.get("style").cloned().unwrap_or(Value::Null);
    let rules = track.get("rules").cloned().unwrap_or(Value::Null);
    let text = cue.get("text").and_then(Value::as_str).unwrap_or("");
    let mut lines = crate::layout_lines(text, &rules);
    if style.get("uppercase").and_then(Value::as_bool) == Some(true) {
        lines = lines.into_iter().map(|line| line.to_uppercase()).collect();
    }
    let size = style.get("size").and_then(Value::as_f64).unwrap_or(5.0);
    let size_px = round_half_even(height as f64 * size / 100.0).max(8.0);
    let font_name = style.get("font").and_then(Value::as_str).unwrap_or("sans");
    let parsed = font_bytes(font_name)
        .and_then(|bytes| FontVec::try_from_vec(bytes).ok())
        .or_else(|| font_bytes("sans").and_then(|bytes| FontVec::try_from_vec(bytes).ok()));
    let mut image = RgbaImage::from_pixel(width, height, Rgba([0, 0, 0, 0]));
    let Some(font) = parsed else {
        return image;
    };
    let scaled = font.as_scaled(PxScale::from(size_px as f32));
    let space = scaled.h_advance(font.glyph_id(' '));
    let line_h = (size_px * 1.22).round() as i32;
    let pad_x = (size_px * 0.35).round() as f32;
    let pad_y = (size_px * 0.18).round() as f32;
    let widths: Vec<Vec<f32>> = lines
        .iter()
        .map(|line| {
            line.split_whitespace()
                .map(|word| {
                    word.chars()
                        .map(|ch| scaled.h_advance(font.glyph_id(ch)))
                        .sum::<f32>()
                })
                .collect()
        })
        .collect();
    let line_w: Vec<f32> = widths
        .iter()
        .map(|words| words.iter().sum::<f32>() + space * words.len().saturating_sub(1) as f32)
        .collect();
    let block_h = line_h * lines.len() as i32;
    let cx = width as f64 * style.get("x").and_then(Value::as_f64).unwrap_or(50.0) / 100.0;
    let bottom = height as f64 * style.get("y").and_then(Value::as_f64).unwrap_or(92.0) / 100.0;
    let top =
        (bottom - block_h as f64).clamp(0.0, (height as i64 - block_h as i64).max(0) as f64);
    let color = rgba(
        style
            .get("color")
            .and_then(Value::as_str)
            .unwrap_or("#FFFFFF"),
        1.0,
    );
    let highlight = rgba(
        style
            .get("highlight")
            .and_then(Value::as_str)
            .unwrap_or("#FFFFFF"),
        1.0,
    );
    let outline_color = rgba(
        style
            .get("outline_color")
            .and_then(Value::as_str)
            .unwrap_or("#000000"),
        1.0,
    );
    let opacity = style
        .get("background_opacity")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    if opacity > 0.0 {
        let box_color = rgba(
            style
                .get("background")
                .and_then(Value::as_str)
                .unwrap_or("#000000"),
            opacity,
        );
        for (index, width_of_line) in line_w.iter().enumerate() {
            let x0 = cx as f32 - width_of_line / 2.0 - pad_x;
            let y0 = top as f32 + index as f32 * line_h as f32 - pad_y + line_h as f32 * 0.08;
            let x1 = x0 + width_of_line + 2.0 * pad_x;
            let y1 = y0 + line_h as f32 + pad_y * 2.0 - line_h as f32 * 0.16;
            for y in y0.round() as i32..=y1.round() as i32 {
                for x in x0.round() as i32..=x1.round() as i32 {
                    blend(&mut image, x, y, box_color, 1.0);
                }
            }
        }
    }
    let ascent = scaled.ascent();
    let stroke = (size_px * style.get("outline").and_then(Value::as_f64).unwrap_or(0.0) / 100.0)
        .round() as u8;
    let active_word = style.get("active_word").and_then(Value::as_bool) == Some(true);
    let mut index = 0;
    for (line_index, line) in lines.iter().enumerate() {
        let x = cx as f32 - line_w[line_index] / 2.0;
        let y = top as f32
            + line_index as f32 * line_h as f32
            + (line_h as f32 - size_px as f32) / 2.0;
        let baseline = y + ascent;
        let mut caret = x;
        for (text, width_of_word) in line.split_whitespace().zip(widths[line_index].iter()) {
            let fill = if active_word && active == Some(index as i64) {
                highlight
            } else {
                color
            };
            draw_text(
                &mut image,
                &font,
                text,
                caret,
                baseline,
                size_px as f32,
                fill,
                stroke,
                outline_color,
            );
            caret += width_of_word + space;
            index += 1;
        }
    }
    image
}

pub fn png(
    track: &Value,
    cue: &Value,
    active: Option<i64>,
    width: u32,
    height: u32,
) -> Vec<u8> {
    let image = render(track, cue, active, width, height);
    let mut cursor = std::io::Cursor::new(Vec::new());
    let _ = image.write_to(&mut cursor, image::ImageFormat::Png);
    cursor.into_inner()
}
