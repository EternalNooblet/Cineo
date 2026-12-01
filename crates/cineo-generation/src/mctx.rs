//! `mctx_v1` take sidecars: the open safetensors header a local H3 take pairs
//! with its mp4, ported from `core/dashboard/generation/h3_mctx.py`.
//!
//! Only the JSON header is read; no tensor is loaded and no code of the
//! ComfyUI node pack runs here. `self_id` is the SHA-256 of the mp4, so any
//! re-encode, trim or edit breaks the pair.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

pub const FORMAT: &str = "mctx_v1";
pub const SIDECAR_SUFFIX: &str = ".mctx.safetensors";
const MAX_HEADER_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct MctxError {
    pub code: String,
    pub message: String,
}

impl MctxError {
    fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
        }
    }
}

impl std::fmt::Display for MctxError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for MctxError {}

/// `take.mp4` -> `take.mctx.safetensors` in the same folder.
pub fn sidecar_path(video_path: &Path) -> PathBuf {
    let stem = video_path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("take");
    video_path.with_file_name(format!("{stem}{SIDECAR_SUFFIX}"))
}

pub fn sha256_file(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut digest = Sha256::new();
    std::io::copy(&mut file, &mut digest).ok()?;
    Some(hex::encode(digest.finalize()))
}

/// `__metadata__` of a safetensors prefix (`raw` holds at least the header).
pub fn parse_header(raw: &[u8]) -> Result<Map<String, Value>, MctxError> {
    if raw.len() < 8 {
        return Err(MctxError::new("no_sidecar", "the sidecar is too short"));
    }
    let length = u64::from_le_bytes(raw[..8].try_into().expect("eight bytes"));
    if length <= 1 || length > MAX_HEADER_BYTES || (raw.len() as u64) < 8 + length {
        return Err(MctxError::new(
            "no_sidecar",
            "the sidecar header is not readable",
        ));
    }
    let header: Value = serde_json::from_slice(&raw[8..8 + length as usize])
        .map_err(|_| MctxError::new("no_sidecar", "the sidecar header is not readable"))?;
    let Some(meta) = header.get("__metadata__").and_then(Value::as_object) else {
        return Err(MctxError::new(
            "no_sidecar",
            "the file is not an mctx_v1 sidecar",
        ));
    };
    if meta.get("format").and_then(Value::as_str) != Some(FORMAT) {
        return Err(MctxError::new(
            "no_sidecar",
            "the file is not an mctx_v1 sidecar",
        ));
    }
    if meta.values().any(|value| !value.is_string()) {
        return Err(MctxError::new(
            "no_sidecar",
            "the sidecar header is not readable",
        ));
    }
    Ok(meta.clone())
}

/// The sidecar's string metadata, without reading any tensor.
pub fn read_header(path: &Path) -> Result<Map<String, Value>, MctxError> {
    let prefix = read_prefix(path, 8)?;
    if prefix.len() != 8 {
        return Err(MctxError::new("no_sidecar", "the sidecar is too short"));
    }
    let length = u64::from_le_bytes(prefix[..8].try_into().expect("eight bytes"));
    if length <= 1 || length > MAX_HEADER_BYTES {
        return Err(MctxError::new(
            "no_sidecar",
            "the sidecar header is not readable",
        ));
    }
    let raw = read_prefix(path, 8 + length)?;
    parse_header(&raw)
}

fn read_prefix(path: &Path, length: u64) -> Result<Vec<u8>, MctxError> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)
        .map_err(|_| MctxError::new("no_sidecar", "the sidecar cannot be read"))?;
    let mut buffer = Vec::new();
    let mut taken = file.by_ref().take(length);
    taken
        .read_to_end(&mut buffer)
        .map_err(|_| MctxError::new("no_sidecar", "the sidecar cannot be read"))?;
    Ok(buffer)
}

fn meta_text<'a>(meta: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    meta.get(key).and_then(Value::as_str)
}

fn meta_int(meta: &Map<String, Value>, key: &str) -> Result<i64, MctxError> {
    let text = meta_text(meta, key).unwrap_or("0");
    text.parse::<i64>()
        .map_err(|_| MctxError::new("no_sidecar", "the sidecar header has no whole number"))
}

fn is_hex64(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[derive(Debug, Clone)]
pub struct PairFacts {
    pub self_id: String,
    pub width: i64,
    pub height: i64,
    pub delivered_frames: i64,
    pub pinned_head_frames: i64,
    pub pinned_tail_frames: i64,
    pub raw_frames: i64,
    pub parent_id: String,
    pub relation: String,
}

/// Facts of a take whose sidecar pairs with its mp4 (SHA-256 == `self_id`).
pub fn verify_pair(video_path: &Path) -> Result<PairFacts, MctxError> {
    let sidecar = sidecar_path(video_path);
    if !sidecar.is_file() {
        return Err(MctxError::new(
            "no_sidecar",
            "This take was made before continuation existed",
        ));
    }
    let meta = read_header(&sidecar)?;
    let self_id = meta_text(&meta, "self_id").unwrap_or("");
    if !is_hex64(self_id) {
        return Err(MctxError::new(
            "no_sidecar",
            "the sidecar has no take identity",
        ));
    }
    let actual = sha256_file(video_path)
        .ok_or_else(|| MctxError::new("no_sidecar", "the take cannot be read"))?;
    if actual != self_id {
        return Err(MctxError::new(
            "pair_broken",
            "This take was changed after it was made; it cannot be continued",
        ));
    }
    Ok(PairFacts {
        self_id: self_id.to_string(),
        width: meta_int(&meta, "width")?,
        height: meta_int(&meta, "height")?,
        delivered_frames: meta_int(&meta, "delivered_frames")?,
        pinned_head_frames: meta_int(&meta, "pinned_head_frames")?,
        pinned_tail_frames: meta_int(&meta, "pinned_tail_frames")?,
        raw_frames: meta_int(&meta, "raw_frames")?,
        parent_id: meta_text(&meta, "parent_id").unwrap_or("").to_string(),
        relation: meta_text(&meta, "relation").unwrap_or("").to_string(),
    })
}

/// The sidecar bytes an upload stages beside the mp4.
pub fn sidecar_bytes(video_path: &Path) -> Result<Vec<u8>, MctxError> {
    std::fs::read(sidecar_path(video_path))
        .map_err(|_| MctxError::new("no_sidecar", "the sidecar cannot be read"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn write_pair(dir: &Path, video: &[u8]) -> PathBuf {
        let path = dir.join("take.mp4");
        std::fs::write(&path, video).unwrap();
        let self_id = hex::encode(Sha256::digest(video));
        let header = json!({
            "__metadata__": {
                "format": FORMAT,
                "self_id": self_id,
                "width": "960",
                "height": "544",
                "delivered_frames": "107",
                "pinned_head_frames": "0",
                "pinned_tail_frames": "0",
                "raw_frames": "107",
                "relation": "root"
            }
        })
        .to_string();
        let mut bytes = (header.len() as u64).to_le_bytes().to_vec();
        bytes.extend(header.as_bytes());
        std::fs::write(sidecar_path(&path), bytes).unwrap();
        path
    }

    #[test]
    fn a_pair_reads_its_header_facts() {
        let home = tempfile::tempdir().unwrap();
        let path = write_pair(home.path(), b"video bytes");
        let facts = verify_pair(&path).unwrap();
        assert_eq!(facts.width, 960);
        assert_eq!(facts.height, 544);
        assert_eq!(facts.delivered_frames, 107);
        assert_eq!(facts.relation, "root");
    }

    #[test]
    fn a_changed_mp4_breaks_the_pair() {
        let home = tempfile::tempdir().unwrap();
        let path = write_pair(home.path(), b"video bytes");
        std::fs::write(&path, b"another video").unwrap();
        let error = verify_pair(&path).unwrap_err();
        assert_eq!(error.code, "pair_broken");
    }

    #[test]
    fn a_missing_sidecar_names_the_plain_reason() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("take.mp4");
        std::fs::write(&path, b"video").unwrap();
        let error = verify_pair(&path).unwrap_err();
        assert_eq!(error.code, "no_sidecar");
        assert_eq!(
            error.message,
            "This take was made before continuation existed"
        );
    }
}
