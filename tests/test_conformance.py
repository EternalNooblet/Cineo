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
    "/api/projects/image-producer/import",
    "/api/image/upscale",
    "/api/image/compose",
    "/api/projects/state",
    "/api/projects/references/read",
    "/api/projects/shot-plan/read",
    "/api/projects/timeline/read",
    "/api/projects/timeline/refs",
}

# The fixture-dependent cases are named because their paths repeat (unknown
# picture and engine-down share /api/image/upscale and /api/image/compose).
STARTER_CASES = {
    ("POST", "/api/projects/image-producer/import", "image/import (replay)"),
    ("POST", "/api/image/upscale", "image/upscale (unknown picture)"),
    ("POST", "/api/image/upscale", "image/upscale (engine down)"),
    ("POST", "/api/image/compose", "image/compose (unknown picture)"),
    ("POST", "/api/image/compose", "image/compose (engine down)"),
    ("POST", "/api/projects/state", "projects/state"),
    ("POST", "/api/projects/references/read", "projects/references/read"),
    ("POST", "/api/projects/shot-plan/read", "projects/shot-plan/read"),
    ("POST", "/api/projects/timeline/read", "projects/timeline/read"),
    ("POST", "/api/projects/timeline/refs", "projects/timeline/refs (resolve)"),
    ("POST", "/api/projects/timeline/read", "projects/timeline/read (resolve)"),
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
    cases = {(item["method"], item["path"], item["name"]) for item in requests}
    assert STARTER_CASES <= cases

    fixture = report["fixture"]
    assert fixture is not None
    assert fixture["project_id"].startswith("prj_")
    source_sha = fixture["source_sha256"]
    assert len(source_sha) == 64
    assert set(source_sha) <= set("0123456789abcdef")
    assert fixture["python_job_id"].startswith("imgjob_")
    assert fixture["rust_job_id"].startswith("imgjob_")
    assert report["blockers"] == []

    # The shared picture must carry both engine-down routes past picture_unknown
    # to the ComfyUI probe; 503 comfyui_unreachable is the engine-down answer.
    by_case = {
        (item["method"], item["path"], item["name"]): item for item in requests
    }
    for path, name in (
        ("/api/image/upscale", "image/upscale (engine down)"),
        ("/api/image/compose", "image/compose (engine down)"),
    ):
        item = by_case[("POST", path, name)]
        assert item["python_status"] == 503, item
        assert item["rust_status"] == 503, item
    replay = by_case[
        ("POST", "/api/projects/image-producer/import", "image/import (replay)")
    ]
    assert replay["python_status"] == 200
    assert replay["rust_status"] == 200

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
    assert summary["diff"] == len(KNOWN_DIFFS)
