//! Local speech recognition for voice clips and takes, ported from
//! `core/dashboard/voice/asr.py`.
//!
//! The Suite has no ASR route of its own; faster-whisper is installed in the
//! Hermes agent venv. This runs it in a child process with `local_files_only`
//! on the CPU, never downloading and never blocking a worker with a Python
//! import. A failure answers `None`; the words stay empty and editable.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

const SCRIPT: &str = r#"
import json, sys
from faster_whisper import WhisperModel
path, model, words = sys.argv[1], sys.argv[2], sys.argv[3] == "1"
m = WhisperModel(model, device="cpu", compute_type="int8", local_files_only=True)
segments, info = m.transcribe(path, beam_size=5, word_timestamps=words, vad_filter=False)
out = {"language": info.language, "text": "", "words": []}
parts = []
for s in segments:
    parts.append(s.text.strip())
    for w in (s.words or []):
        out["words"].append({"w": w.word.strip(), "start": round(w.start, 3), "end": round(w.end, 3)})
out["text"] = " ".join(p for p in parts if p)
print(json.dumps(out, ensure_ascii=False))
"#;

fn candidate_paths() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(value) = std::env::var_os("CINEO_ASR_PYTHON") {
        out.push(PathBuf::from(value));
    }
    let root = std::env::var_os("HERMES_AGENT_ROOT")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share"))
                })
                .map(|base| base.join("hermes/hermes-agent"))
        });
    if let Some(root) = root {
        out.push(root.join("venv/bin/python"));
    }
    out.push(PathBuf::from("python3"));
    out.push(PathBuf::from("python"));
    let mut seen = std::collections::HashSet::new();
    out.retain(|path| seen.insert(path.to_string_lossy().to_string()));
    out
}

fn importable(python: &Path) -> bool {
    Command::new(python)
        .args(["-I", "-c", "import faster_whisper"])
        .env("HF_HUB_OFFLINE", "1")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

pub fn python_with_whisper() -> Option<PathBuf> {
    candidate_paths().into_iter().find(|path| importable(path))
}

/// `{language, text, words[{w,start,end}]}` or `None` when no local recognizer
/// could run.
pub fn transcribe(path: &Path, words: bool) -> Option<Value> {
    let python = python_with_whisper()?;
    let output = Command::new(python)
        .args(["-I", "-X", "utf8", "-c", SCRIPT])
        .arg(path)
        .args(["large-v3", if words { "1" } else { "0" }])
        .env("HF_HUB_OFFLINE", "1")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text
        .lines()
        .rev()
        .find(|line| line.starts_with('{'))?
        .to_string();
    let value: Value = serde_json::from_str(&line).ok()?;
    if !value.is_object() || !value.get("text").is_some_and(Value::is_string) {
        return None;
    }
    Some(value)
}
