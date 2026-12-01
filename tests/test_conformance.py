"""CI entry point for the Rust-vs-Python conformance runner.

The runner starts both services and compares real HTTP answers.  It is skipped
until the Rust binary has been built; `cargo build` in CI makes it run.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
BINARY = ROOT / "target" / "debug" / "cineo"
RUNNER = ROOT / "scripts" / "conformance.py"

# The one known intentional difference: the Rust shell serves SSE, the Python
# reference still advertises the Phase 0 placeholder.  Every other diff is a
# regression this test must catch.
KNOWN_DIFFS = {
    ("GET", "/api/capabilities", "$.features.sse", False, True),
}

STARTER_PATHS = {
    "/api/health",
    "/api/health/core",
    "/api/capabilities",
    "/api/runtime",
    "/api/folders",
    "/api/projects/recent",
    "/api/generation/catalog",
    "/api/generation/video-steps",
    "/api/image/export/options",
    "/api/image/upscale/capabilities",
    "/api/image/mask-capabilities",
    "/api/music/song-map",
    "/api/audio/stems/read",
    "/api/image/upscale",
    "/api/image/compose",
}


@pytest.mark.skipif(not BINARY.is_file(), reason="target/debug/cineo is not built")
def test_runner_reports_only_the_known_capability_difference():
    # Keep the report inside the worktree; the runner already owns this folder.
    report_dir = ROOT / ".conformance-tmp"
    report_dir.mkdir(exist_ok=True)
    report_path = report_dir / f"report-{os.getpid()}.json"
    try:
        completed = subprocess.run(
            [
                sys.executable,
                str(RUNNER),
                "--binary",
                str(BINARY),
                "--report-json",
                str(report_path),
            ],
            cwd=ROOT,
            capture_output=True,
            text=True,
            timeout=240,
        )
        assert completed.returncode == 0, completed.stdout + completed.stderr
        report = json.loads(report_path.read_text(encoding="utf-8"))
    finally:
        report_path.unlink(missing_ok=True)

    requests = report["requests"]
    paths = {item["path"] for item in requests}
    assert STARTER_PATHS <= paths

    unexpected = [
        (
            item["method"],
            item["path"],
            item["first_mismatch"]["path"],
            item["first_mismatch"]["python"],
            item["first_mismatch"]["rust"],
        )
        for item in requests
        if item["status"] == "DIFF"
        and (
            item["method"],
            item["path"],
            item["first_mismatch"]["path"],
            item["first_mismatch"]["python"],
            item["first_mismatch"]["rust"],
        )
        not in KNOWN_DIFFS
    ]
    assert unexpected == [], completed.stdout + completed.stderr

    summary = report["summary"]
    assert summary["total"] == len(requests)
    assert summary["passed"] + summary["diff"] == summary["total"]
