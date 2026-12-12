//! Imported pictures: decode once, store the PNG by content, keep a small index
//! for the Media feed and the picture/picture-stream routes.

pub mod derivation;
pub mod edits;
pub mod footage;
mod ledger;
pub mod marks;
pub mod mask;
pub mod paste;
pub mod peaks;
pub mod probe;
pub mod sky;

use std::collections::HashSet;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, ExtendedColorType, ImageFormat};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

const INDEX_SCHEMA: &str = "cineo.image-jobs/1";
const TARGET_ID: &str = "filmsuite-import-v1";
const MAX_SOURCE_BYTES: usize = 64 * 1024 * 1024;
const MAX_DIMENSION: u32 = 16_384;
const MAX_PIXELS: u64 = 67_108_864;

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct MediaError {
    pub code: String,
    pub message: String,
}

impl MediaError {
    pub fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageJob {
    pub image_producer_job_id: String,
    pub owner_scope: String,
    pub operation_id: String,
    pub source_sha256: String,
    pub picture_sha256: String,
    pub file_name: String,
    pub width: u32,
    pub height: u32,
    pub source_format: String,
    pub bit_depth: u8,
    pub alpha: bool,
    pub created_at: f64,
    pub target_id: String,
}

#[derive(Debug, Clone)]
pub struct Picture {
    pub image_producer_job_id: String,
    pub owner_scope: String,
    pub prompt: String,
    pub width: u32,
    pub height: u32,
    pub target_id: String,
    pub source_sha256: Option<String>,
    pub finished_at: Option<f64>,
    pub mime_type: String,
    pub sha256: String,
    pub path: PathBuf,
    pub imported: bool,
}

#[derive(Debug, Clone)]
pub struct Take {
    pub studio_job_id: String,
    pub kind: String,
    pub prompt: String,
    pub label: String,
    pub settings: Value,
    pub target_id: String,
    pub finished_at: Option<f64>,
    pub has_file: bool,
    pub path: Option<PathBuf>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Index {
    #[serde(default)]
    schema: String,
    #[serde(default)]
    jobs: Vec<ImageJob>,
}

fn state_root(home: &Path) -> PathBuf {
    home.join("plugin-data").join("cineo")
}

fn index_path(home: &Path) -> PathBuf {
    state_root(home).join("image-jobs.json")
}

fn picture_path(home: &Path, sha: &str) -> PathBuf {
    state_root(home).join("images").join(format!("{sha}.png"))
}

fn lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn read_index(home: &Path) -> Index {
    fs::read_to_string(index_path(home))
        .ok()
        .and_then(|text| serde_json::from_str::<Index>(&text).ok())
        .filter(|index| index.schema == INDEX_SCHEMA || index.schema.is_empty())
        .unwrap_or_default()
}

fn write_index(home: &Path, mut index: Index) -> Result<(), MediaError> {
    if index.schema.is_empty() {
        index.schema = INDEX_SCHEMA.to_string();
    }
    let path = index_path(home);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|_| {
            MediaError::new("picture_unavailable", "The picture index is unavailable")
        })?;
    }
    let bytes = serde_json::to_vec(&index)
        .map_err(|_| MediaError::new("picture_unavailable", "The picture index is unavailable"))?;
    crate::atomic_write(&path, &bytes).map_err(|_| {
        MediaError::new(
            "picture_unavailable",
            "The picture index could not be saved",
        )
    })
}

pub(crate) fn atomic_write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    static TEMP: AtomicU64 = AtomicU64::new(0);
    let temporary = parent.join(format!(
        ".cineo-{:016x}.tmp",
        (std::process::id() as u64) << 32 ^ TEMP.fetch_add(1, Ordering::Relaxed) ^ epoch_nanos()
    ));
    fs::write(&temporary, data)?;
    match fs::rename(&temporary, path) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = fs::remove_file(&temporary);
            Err(error)
        }
    }
}

fn epoch_nanos() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.subsec_nanos() as u64)
        .unwrap_or(0)
}

fn epoch_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs_f64())
        .unwrap_or(0.0)
}

fn digest(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn source_format(format: ImageFormat) -> Option<&'static str> {
    match format {
        ImageFormat::Png => Some("PNG"),
        ImageFormat::Jpeg => Some("JPEG"),
        ImageFormat::WebP => Some("WEBP"),
        ImageFormat::Tiff => Some("TIFF"),
        _ => None,
    }
}

fn bit_depth(image: &DynamicImage) -> u8 {
    use image::ColorType;
    match image.color() {
        ColorType::L16 | ColorType::La16 | ColorType::Rgb16 | ColorType::Rgba16 => 16,
        _ => 8,
    }
}

fn clean_file_name(value: &str) -> String {
    let name = value
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(value)
        .trim()
        .chars()
        .filter(|ch| !ch.is_control())
        .take(255)
        .collect::<String>();
    if name.is_empty() {
        "Pasted picture".to_string()
    } else {
        name
    }
}

pub fn import_image(
    home: &Path,
    owner_scope: &str,
    operation_id: &str,
    data: &[u8],
    file_name: &str,
) -> Result<(ImageJob, bool), MediaError> {
    if data.is_empty() {
        return Err(MediaError::new(
            "not_a_picture",
            "The file is not a picture Continuo can open (PNG, JPEG, WebP or TIFF)",
        ));
    }
    if data.len() > MAX_SOURCE_BYTES {
        return Err(MediaError::new(
            "picture_too_large",
            "The file is too large to import (over 64 MB)",
        ));
    }
    let source_sha256 = digest(data);
    let key = format!("import:{owner_scope}:{source_sha256}");
    let job_id = format!("imgjob_{}", &digest(key.as_bytes())[..32]);
    let _guard = lock();
    let mut index = read_index(home);
    if let Some(existing) = index
        .jobs
        .iter()
        .find(|job| job.owner_scope == owner_scope && job.source_sha256 == source_sha256)
    {
        return Ok((existing.clone(), true));
    }
    let format = image::guess_format(data).map_err(|_| {
        MediaError::new(
            "not_a_picture",
            "The file is not a picture Continuo can open (PNG, JPEG, WebP or TIFF)",
        )
    })?;
    let source_format = source_format(format).ok_or_else(|| {
        MediaError::new(
            "not_a_picture",
            "The file is not a picture Continuo can open (PNG, JPEG, WebP or TIFF)",
        )
    })?;
    let decoded = image::load_from_memory_with_format(data, format).map_err(|_| {
        MediaError::new(
            "not_a_picture",
            "The file is not a picture Continuo can open (PNG, JPEG, WebP or TIFF)",
        )
    })?;
    let alpha =
        decoded.color().has_alpha() && decoded.to_rgba8().pixels().any(|pixel| pixel[3] < 255);
    let (width, height) = (decoded.width(), decoded.height());
    if width == 0 || height == 0 {
        return Err(MediaError::new(
            "not_a_picture",
            "The file is not a picture Continuo can open (PNG, JPEG, WebP or TIFF)",
        ));
    }
    if width > MAX_DIMENSION
        || height > MAX_DIMENSION
        || u64::from(width) * u64::from(height) > MAX_PIXELS
    {
        return Err(MediaError::new(
            "picture_too_large",
            "The picture has too many pixels to import",
        ));
    }
    let mut png = Cursor::new(Vec::new());
    decoded
        .write_to(&mut png, ImageFormat::Png)
        .map_err(|_| MediaError::new("not_a_picture", "The picture could not be imported"))?;
    let png = png.into_inner();
    let picture_sha256 = digest(&png);
    let picture = picture_path(home, &picture_sha256);
    if !picture.is_file() {
        atomic_write(&picture, &png).map_err(|_| {
            MediaError::new("picture_unavailable", "The picture could not be saved")
        })?;
    }
    let job = ImageJob {
        image_producer_job_id: job_id,
        owner_scope: owner_scope.to_string(),
        operation_id: operation_id.to_string(),
        source_sha256,
        picture_sha256,
        file_name: clean_file_name(file_name),
        width,
        height,
        source_format: source_format.to_string(),
        bit_depth: bit_depth(&decoded),
        alpha,
        created_at: epoch_seconds(),
        target_id: TARGET_ID.to_string(),
    };
    index.jobs.push(job.clone());
    write_index(home, index)?;
    Ok((job, false))
}

fn image_job_picture(home: &Path, job: &ImageJob) -> Picture {
    Picture {
        image_producer_job_id: job.image_producer_job_id.clone(),
        owner_scope: job.owner_scope.clone(),
        prompt: job.file_name.clone(),
        width: job.width,
        height: job.height,
        target_id: job.target_id.clone(),
        source_sha256: Some(job.source_sha256.clone()),
        finished_at: Some(job.created_at),
        mime_type: "image/png".to_string(),
        sha256: job.picture_sha256.clone(),
        path: picture_path(home, &job.picture_sha256),
        imported: true,
    }
}

pub fn list_pictures(home: &Path, owner_scope: &str) -> Vec<Picture> {
    let mut out = ledger::images(home, owner_scope);
    let mut seen: HashSet<String> = out
        .iter()
        .filter_map(|picture| picture.source_sha256.clone())
        .collect();
    let _guard = lock();
    for job in read_index(home)
        .jobs
        .iter()
        .filter(|job| job.owner_scope == owner_scope)
    {
        if !seen.insert(job.source_sha256.clone()) {
            continue;
        }
        out.push(image_job_picture(home, job));
    }
    out.sort_by(|left, right| {
        right
            .finished_at
            .unwrap_or(0.0)
            .partial_cmp(&left.finished_at.unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

pub fn picture(home: &Path, job_id: &str) -> Option<Picture> {
    if let Some(job) = get_job(home, job_id) {
        return Some(image_job_picture(home, &job));
    }
    ledger::image(home, job_id)
}

/// One ledger job as its stored JSON envelope. An imported picture of the
/// Rust index (which has no Python ledger row) is answered with the same
/// import snapshot and artifact shape the Python import writes.
pub fn job(home: &Path, job_id: &str) -> Option<Value> {
    if let Some(job) = ledger::job(home, job_id) {
        return Some(job);
    }
    let imported = get_job(home, job_id)?;
    let picture = image_job_picture(home, &imported);
    let byte_size = fs::metadata(&picture.path).ok()?.len();
    let material = format!(
        "imgmat_{}",
        &digest(imported.picture_sha256.as_bytes())[..32]
    );
    let context_id = format!(
        "imgctx_{}",
        &digest(format!("working-context:{}", imported.owner_scope).as_bytes())[..32]
    );
    let work_id = format!(
        "imgwork_{}",
        &digest(format!("working-work:{}", imported.owner_scope).as_bytes())[..32]
    );
    let basis_content_sha256 = digest(b"");
    let basis = serde_json::json!({
        "context_id": context_id,
        "work_id": work_id,
        "basis_kind": "draft",
        "revision_id": null,
        "draft_generation": 0,
        "basis_content_sha256": basis_content_sha256
    });
    let policy = serde_json::json!({
        "mode": "current",
        "owner_token": format!("imgown_{}", digest(format!("import-owner:{}", imported.owner_scope).as_bytes())),
        "expected_revision": 1
    });
    let imported_ref = serde_json::json!({
        "schema": "studio.image-import/1",
        "file_name": imported.file_name,
        "source_sha256": imported.source_sha256,
        "picture_sha256": imported.picture_sha256,
        "source_format": imported.source_format,
        "bit_depth": imported.bit_depth,
        "orientation": 1,
        "icc": null,
        "alpha": imported.alpha
    });
    let snapshot = serde_json::json!({
        "operation": "import",
        "target_id": TARGET_ID,
        "artist_input": {
            "prompt": imported.file_name,
            "width": imported.width,
            "height": imported.height
        },
        "effective_input": {"imported": imported_ref},
        "context_basis": basis,
        "attach_policy": policy,
        "capability_manifest_sha256": digest(b"import-capability"),
        "api_graph_sha256": digest(b"import-graph")
    });
    let snapshot_sha256 = digest(canonical_json(&snapshot).as_bytes());
    Some(serde_json::json!({
        "schema": "studio.image-producer-job/1",
        "image_producer_job_id": imported.image_producer_job_id,
        "idempotency_key": format!("import:{}:{}", imported.owner_scope, imported.source_sha256),
        "client_request_id": format!("import:{}:{}", imported.owner_scope, imported.source_sha256),
        "request_snapshot": snapshot,
        "request_snapshot_sha256": snapshot_sha256,
        "capability_manifest_sha256": snapshot["capability_manifest_sha256"],
        "api_graph_sha256": snapshot["api_graph_sha256"],
        "context_basis": snapshot["context_basis"],
        "attach_policy": snapshot["attach_policy"],
        "provider": {
            "provider_id": "filmsuite-import-v1",
            "target_id": TARGET_ID,
            "client_request_id": format!("import:{}:{}", imported.owner_scope, imported.source_sha256),
            "prompt_id": null
        },
        "submit_intent": {
            "attempt": 1,
            "client_request_id": format!("import:{}:{}", imported.owner_scope, imported.source_sha256),
            "request_snapshot_sha256": snapshot_sha256
        },
        "state": "published",
        "attempt": 1,
        "submission_count": 1,
        "artifact": {
            "material_id": material,
            "artifact_sha256": imported.picture_sha256,
            "byte_size": byte_size,
            "width": imported.width,
            "height": imported.height,
            "format": "png",
            "mime_type": "image/png",
            "artifact_version": 1
        },
        "publication_path": format!("materials/{}.png", imported.picture_sha256),
        "revision_count": 1,
        "retry_keys": [],
        "quarantine_record_ids": []
    }))
}

/// Persist one terminal ledger state (Cancel). Imported pictures of the
/// Rust index have no Python ledger row and are left unchanged.
pub fn set_job_state(
    home: &Path,
    job_id: &str,
    state: &str,
    reason: Option<&str>,
) -> Option<Value> {
    ledger::set_job_state(home, job_id, state, reason)
}

pub fn job_owner(home: &Path, job: &Value) -> Option<String> {
    let job_id = job.get("image_producer_job_id").and_then(Value::as_str)?;
    if ledger::job(home, job_id).is_some() {
        return Some(ledger::job_owner(home, job));
    }
    get_job(home, job_id).map(|job| job.owner_scope)
}

fn canonical_json(value: &Value) -> String {
    match value {
        Value::Object(object) => {
            let mut keys: Vec<&String> = object.keys().collect();
            keys.sort();
            let rows: Vec<String> = keys
                .into_iter()
                .map(|key| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(key).unwrap_or_else(|_| "\"\"".to_string()),
                        canonical_json(&object[key])
                    )
                })
                .collect();
            format!("{{{}}}", rows.join(","))
        }
        Value::Array(rows) => format!(
            "[{}]",
            rows.iter()
                .map(canonical_json)
                .collect::<Vec<_>>()
                .join(",")
        ),
        other => serde_json::to_string(other).unwrap_or_else(|_| "null".to_string()),
    }
}

pub fn list_takes(home: &Path, project_id: &str) -> Vec<Take> {
    ledger::takes(home, project_id)
}

pub fn take(home: &Path, job_id: &str) -> Option<Take> {
    ledger::take(home, job_id)
}

pub fn list_images(home: &Path, owner_scope: &str) -> Vec<ImageJob> {
    let _guard = lock();
    let mut jobs: Vec<ImageJob> = read_index(home)
        .jobs
        .into_iter()
        .filter(|job| job.owner_scope == owner_scope)
        .collect();
    jobs.sort_by(|left, right| {
        right
            .created_at
            .partial_cmp(&left.created_at)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.image_producer_job_id.cmp(&right.image_producer_job_id))
    });
    jobs
}

pub fn get_job(home: &Path, job_id: &str) -> Option<ImageJob> {
    let _guard = lock();
    read_index(home)
        .jobs
        .into_iter()
        .find(|job| job.image_producer_job_id == job_id)
}

pub fn read_picture(home: &Path, job_id: &str) -> Option<Vec<u8>> {
    let picture = picture(home, job_id)?;
    fs::read(picture.path).ok()
}

/// A JPEG no larger than `size` on its long edge, alpha composited on white.
pub fn thumbnail_file(path: &Path, size: u32, quality: u8) -> Option<Vec<u8>> {
    let image = image::open(path).ok()?;
    encode_thumbnail(image, size, quality)
}

/// The same thumbnail from picture bytes (format guessed by content).
pub fn thumbnail_bytes(data: &[u8], size: u32, quality: u8) -> Option<Vec<u8>> {
    let image = image::load_from_memory(data).ok()?;
    encode_thumbnail(image, size, quality)
}

fn encode_thumbnail(image: DynamicImage, size: u32, quality: u8) -> Option<Vec<u8>> {
    let thumb = image.thumbnail(size.max(1), size.max(1));
    let rgb = if thumb.color().has_alpha() {
        let rgba = thumb.to_rgba8();
        let mut white =
            image::RgbImage::from_pixel(rgba.width(), rgba.height(), image::Rgb([255, 255, 255]));
        for (x, y, pixel) in rgba.enumerate_pixels() {
            let alpha = pixel[3] as u32;
            let blend = |channel: u8| ((channel as u32 * alpha + 255 * (255 - alpha)) / 255) as u8;
            white.put_pixel(
                x,
                y,
                image::Rgb([blend(pixel[0]), blend(pixel[1]), blend(pixel[2])]),
            );
        }
        white
    } else {
        thumb.to_rgb8()
    };
    let mut out = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut out, quality.clamp(1, 100));
    encoder
        .encode(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            ExtendedColorType::Rgb8,
        )
        .ok()?;
    Some(out)
}

pub fn thumbnail(home: &Path, job_id: &str, size: u32, quality: u8) -> Option<Vec<u8>> {
    let bytes = read_picture(home, job_id)?;
    let image = image::load_from_memory_with_format(&bytes, ImageFormat::Png).ok()?;
    let thumb = image.thumbnail(size.max(1), size.max(1)).to_rgb8();
    let mut out = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut out, quality.clamp(1, 100));
    encoder
        .encode(
            thumb.as_raw(),
            thumb.width(),
            thumb.height(),
            ExtendedColorType::Rgb8,
        )
        .ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(image: image::RgbaImage) -> Vec<u8> {
        let mut bytes = Vec::new();
        image
            .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
            .unwrap();
        bytes
    }

    #[test]
    fn imported_alpha_means_transparency_not_an_alpha_channel() {
        let home = tempfile::tempdir().unwrap();
        // An RGBA PNG whose pixels are all opaque has an alpha channel but no transparency.
        let opaque = image::RgbaImage::from_pixel(2, 2, image::Rgba([10, 20, 30, 255]));
        let (job, _) = import_image(
            home.path(),
            "film_owner:scratch",
            "imgop_00000000000000000000000000000000",
            &png(opaque),
            "opaque.png",
        )
        .unwrap();
        assert!(!job.alpha);

        let transparent = image::RgbaImage::from_fn(2, 2, |x, _| {
            image::Rgba([10, 20, 30, if x == 0 { 200 } else { 255 }])
        });
        let (job, _) = import_image(
            home.path(),
            "film_owner:scratch",
            "imgop_11111111111111111111111111111111",
            &png(transparent),
            "transparent.png",
        )
        .unwrap();
        assert!(job.alpha);
    }
}
