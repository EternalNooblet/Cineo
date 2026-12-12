#!/usr/bin/env python3
"""Run identical API requests against the Rust server and the Python reference.

The Python service is the reference implementation until cutover; this runner
starts both services in separate throwaway homes, authenticates with bearer
tokens and compares status codes plus JSON bodies after normalizing only the
volatile facts (pids, uptimes, start times, timestamps, temp paths, generated
ids and the import's stored-PNG sha).  Everything else is kept visible so a
semantic difference is a DIFF, not a pass.

Before the fixture-dependent requests run, one shared project fixture is
created through the Python app's own project route, opened by the Rust app, and
one PNG is imported into each home through that app's own import route.  That
gives both sides the same project identity and published picture, so the
upscale and compose cases reach the ComfyUI probe with the engine down instead
of stopping at ``picture_unknown``.

Usage:
    .venv/bin/python scripts/conformance.py
    .venv/bin/python scripts/conformance.py --report-json rust/conformance/report.json
    .venv/bin/python scripts/conformance.py --fail-on-diff
"""

from __future__ import annotations

import argparse
import base64
import contextlib
import hashlib
import json
import os
import re
import socket
import struct
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
import wave
import zlib
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))
DEFAULT_BINARY = ROOT / "target" / "debug" / "cineo"
TMP_ROOT = ROOT / ".conformance-tmp"

FIXTURE_PROJECT_NAME = "Conformance film"
FIXTURE_PICTURE_NAME = "conformance-fixture.png"
FIXTURE_PICTURE_SIZE = 32

# The shared timeline's refs: an unknown ref, a take id neither ledger holds,
# a song the Music cache holds a playback WAV for, a file ref nothing holds,
# and the music lane's pinned recording.
FIXTURE_SONG_SHA = hashlib.sha256(b"conformance song").hexdigest()
FIXTURE_MUSIC_SHA = hashlib.sha256(b"conformance music").hexdigest()
FIXTURE_MISSING_SHA = hashlib.sha256(b"conformance missing").hexdigest()
FIXTURE_UNKNOWN_TAKE = "studio:" + "e" * 32

# Keys whose value is a fact about the process, not about the contract.
VOLATILE_KEYS = {
    "pid",
    "uptime_seconds",
    "started_at",
    "created_at",
    "updated_at",
    "generated_at",
    "modified_at",
    "timestamp",
    "ts",
    "mtime",
}
TIMESTAMP_RE = re.compile(
    r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})"
)
GENERATED_ID_RE = re.compile(
    r"\b(?:prj|imgjob|imgrev|imgop|stm|tlexp|act|job|draft|run|take|shot|asset)_[0-9a-f]{32}\b"
)
UUID_RE = re.compile(
    r"\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b"
)

# A valid tiny PNG (1x1, transparent).  Compose decodes it and then resolves the
# source picture, so the no-project answer is the same on both sides.
TINY_PNG_B64 = (
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAFgwJ/"
    "lK3W5QAAAABJRU5ErkJggg=="
)


def fixture_png(size: int = FIXTURE_PICTURE_SIZE) -> bytes:
    """A deterministic opaque RGBA PNG, encoded without Pillow.

    Both homes import these exact bytes, so the source identity is shared.  The
    alpha channel is present but every pixel is opaque, which is the case that
    separates "has an alpha channel" from "has transparency" in the stores.
    """
    raw = bytearray()
    for y in range(size):
        raw.append(0)  # filter: none
        for x in range(size):
            raw.extend(
                (
                    x * 255 // max(size - 1, 1),
                    y * 255 // max(size - 1, 1),
                    96,
                    255,
                )
            )

    def chunk(kind: bytes, payload: bytes) -> bytes:
        return (
            struct.pack(">I", len(payload))
            + kind
            + payload
            + struct.pack(">I", zlib.crc32(kind + payload) & 0xFFFFFFFF)
        )

    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(bytes(raw), 9))
        + chunk(b"IEND", b"")
    )


@dataclass
class Case:
    name: str
    method: str
    path: str
    body: Any = None
    note: str = ""
    # A side-specific body: the same identity, different ids the store issued.
    bodies: dict[str, Any] = field(default_factory=dict)

    def request_body(self, side: str) -> Any:
        return self.bodies.get(side, self.body)


@dataclass
class Fixture:
    """The project and picture both homes hold before the comparison."""

    project_dir: Path
    project_id: str
    source_path: Path
    png: bytes
    source_sha256: str
    python_job_id: str
    rust_job_id: str

    @property
    def owner_scope(self) -> str:
        return f"film_owner:{self.project_id}"

    @property
    def project_ref(self) -> dict[str, str]:
        return {"project_id": self.project_id, "directory": str(self.project_dir)}

    @property
    def import_body(self) -> dict[str, Any]:
        return {
            "schema": "studio.image-import-request/1",
            "owner_scope": self.owner_scope,
            "operation_id": "imgop_" + "d" * 32,
            "project_ref": self.project_ref,
            "path": str(self.source_path),
        }


@dataclass
class Result:
    case: Case
    python_status: int
    rust_status: int
    python_body: Any
    rust_body: Any
    mismatch: tuple[str, Any, Any] | None = None

    @property
    def passed(self) -> bool:
        return self.mismatch is None and self.python_status == self.rust_status


@dataclass
class Harness:
    rust_home: Path
    python_home: Path
    shared_fixture: Path
    rust_token: str
    python_token: str
    python_client: Any
    base_url: str
    rust_process: subprocess.Popen[str]
    temp_root: Path
    replacements: list[tuple[str, str]] = field(default_factory=list)
    fixture: Fixture | None = None

    def close(self) -> None:
        with contextlib.suppress(Exception):
            self.python_client.__exit__(None, None, None)
        stop_process(self.rust_process)
        temp = getattr(self, "_temp", None)
        if temp is not None:
            with contextlib.suppress(Exception):
                temp.cleanup()


def stop_process(process: subprocess.Popen[str]) -> None:
    if process.poll() is not None:
        return
    process.terminate()
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired:
        process.kill()
        process.wait(timeout=5)


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def write_config(home: Path, port: int, comfy_url: str, folders: list[str]) -> None:
    home.mkdir(parents=True, exist_ok=True)
    config = {
        "server": {"host": "127.0.0.1", "port": port, "open_browser": False},
        "auth": {"token_file": "runtime/token"},
        "folders": list(folders),
        "plugins": {
            "entries": {
                "film-suite": {
                    "settings": {
                        "comfy_url": comfy_url,
                        "comfy_root": "",
                        "comfy_models": "",
                        "unload_after_minutes": 10,
                    }
                }
            }
        },
    }
    (home / "config.json").write_text(json.dumps(config, indent=2) + "\n", encoding="utf-8")


def write_loose_folders(home: Path, root: Path) -> None:
    """Approve one non-project fixture folder for the engine-independent reads."""
    target = home / "hermes" / "film-suite"
    target.mkdir(parents=True, exist_ok=True)
    (target / "loose-work-folders.json").write_text(
        json.dumps(
            {
                "schema": "studio.loose-folders/1",
                "revision": 0,
                "approved_roots": [str(root)],
            },
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )


def write_tone(path: Path) -> None:
    with wave.open(str(path), "wb") as handle:
        handle.setnchannels(1)
        handle.setsampwidth(2)
        handle.setframerate(8000)
        handle.writeframes(b"\x00\x00" * 800)


def ensure_binary(binary: Path) -> None:
    # Always ask cargo to build: a stale binary from an earlier version would
    # make every route look like a proxy 503 and poison the comparison.
    print(f"Building {binary.relative_to(ROOT)} ...", flush=True)
    # `cineo-cli` is the library package; `cineo` carries the binary target.
    # Build the named CLI package first (the contract in the port plan), then
    # the thin binary package that links it.
    for package in ("cineo-cli", "cineo"):
        completed = subprocess.run(
            ["cargo", "build", "-p", package],
            cwd=ROOT,
            text=True,
        )
        if completed.returncode != 0:
            raise SystemExit(f"cargo build -p {package} failed")
    if not binary.is_file():
        raise SystemExit("cargo build -p cineo-cli -p cineo did not produce target/debug/cineo")


def wait_ready(base_url: str, process: subprocess.Popen[str], timeout: float = 30.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if process.poll() is not None:
            output = ""
            with contextlib.suppress(Exception):
                output = process.stdout.read() if process.stdout else ""
            raise RuntimeError(f"Rust server exited with {process.returncode}:\n{output}")
        try:
            with urllib.request.urlopen(f"{base_url}/api/health", timeout=1) as response:
                if response.status == 200:
                    return
        except (OSError, urllib.error.URLError):
            pass
        time.sleep(0.1)
    raise RuntimeError("Rust server did not answer /api/health within 30s")


def start_rust(binary: Path, home: Path, port: int) -> subprocess.Popen[str]:
    env = os.environ.copy()
    env["CINEO_HOME"] = str(home)
    env.pop("CINEO_TOKEN", None)
    env.pop("CINEO_PYTHON_URL", None)
    env.pop("FILM_SUITE_COMFY_URL", None)
    env.pop("FILM_SUITE_COMFY_NO_PROBE", None)
    process = subprocess.Popen(
        [
            str(binary),
            "--home",
            str(home),
            "serve",
            "--host",
            "127.0.0.1",
            "--port",
            str(port),
            "--log-level",
            "warn",
        ],
        cwd=ROOT,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    try:
        wait_ready(f"http://127.0.0.1:{port}", process)
    except BaseException:
        stop_process(process)
        raise
    return process


def decode_json(raw: bytes) -> Any:
    try:
        return json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError):
        return {"__non_json__": raw.decode("utf-8", errors="replace")}


def rust_request(base_url: str, token: str, case: Case) -> tuple[int, Any]:
    body = case.request_body("rust")
    data = None if body is None else json.dumps(body).encode("utf-8")
    headers = {"Authorization": f"Bearer {token}", "Accept": "application/json"}
    if data is not None:
        headers["Content-Type"] = "application/json"
    request = urllib.request.Request(
        f"{base_url}{case.path}", data=data, headers=headers, method=case.method
    )
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return response.status, decode_json(response.read())
    except urllib.error.HTTPError as error:
        return error.code, decode_json(error.read())


def python_request(client: Any, token: str, case: Case) -> tuple[int, Any]:
    kwargs: dict[str, Any] = {
        "headers": {"Authorization": f"Bearer {token}", "Accept": "application/json"}
    }
    body = case.request_body("python")
    if body is not None:
        kwargs["json"] = body
    response = client.request(case.method, case.path, **kwargs)
    try:
        return response.status_code, response.json()
    except ValueError:
        return response.status_code, {"__non_json__": response.text}


def analysis_dir_for(home: Path) -> Path:
    """The Music analysis-cache directory one home reads (its existing id root,
    or ``film-suite`` when the home holds neither, mirroring ``id_root_at``)."""
    parent = home / "hermes"
    legacy = parent / "flux3-console"
    current = parent / "film-suite"
    return (legacy if legacy.is_dir() else current) / "analysis"


def fixture_timeline_state(project_id: str) -> dict[str, Any]:
    """A complete, valid timeline state over the shared refs: two unknown take
    clips (an unknown ref and a take id neither ledger holds), a song clip that
    resolves through the Music-cache fallback, a file ref nothing holds, and a
    music lane pinned to the second seeded recording."""

    def clip(ident: str, kind: str, ref: str) -> dict[str, Any]:
        return {
            "id": ident,
            "type": "clip",
            "duration_frames": 48,
            "source": {"kind": kind, "ref": ref},
            "source_in_frame": 0,
            "source_rate": {"num": 24, "den": 1},
            "media_info": {"frames": 1000, "width": 1920, "height": 1080, "has_audio": True},
            "audio": "off",
            "enabled": True,
            "label": "",
            "note": "",
            "anchors": {"in": None, "out": None},
        }

    return {
        "active": "tl_1",
        "timelines": [
            {
                "id": "tl_1",
                "name": "Cut 1",
                "rate": {"num": 24, "den": 1},
                "format": {"width": 1280, "height": 704, "fit": "fit"},
                "start_tc_frame": 86400,
                "tracks": [
                    {
                        "id": "V1",
                        "kind": "video",
                        "role": "storyline",
                        "enabled": True,
                        "locked": False,
                        "items": [
                            clip("c1", "take", "mystery"),
                            clip("c2", "take", FIXTURE_UNKNOWN_TAKE),
                            clip("c3", "media", f"file:{FIXTURE_SONG_SHA}"),
                            clip("c4", "media", f"file:{FIXTURE_MISSING_SHA}"),
                        ],
                    },
                    {
                        "id": "V2",
                        "kind": "video",
                        "role": "overlay",
                        "enabled": True,
                        "locked": False,
                        "items": [],
                    },
                    {
                        "id": "M1",
                        "kind": "music",
                        "enabled": True,
                        "locked": False,
                        "music": {
                            "track_sha256": FIXTURE_MUSIC_SHA,
                            "map_id": FIXTURE_MUSIC_SHA,
                            "record_start_frame": 0,
                            "source_in_frame": 0,
                            "duration_frames": 48,
                            "gain_db": 0,
                        },
                    },
                ],
                "transitions": [],
                "markers": [],
            }
        ],
        "slots": [],
    }


def prepare_fixture(harness: Harness) -> Fixture:
    """Create one project and import one picture into both homes.

    The project is created through the Python app's own project route (the
    reference format) and opened by the Rust app, so both stores read the same
    project.json.  The PNG lives under the project's media/ folder and is
    imported through each app's own import route, so both homes hold a
    published picture with the same owner scope and source identity.
    """
    project_dir = harness.shared_fixture / "films" / FIXTURE_PROJECT_NAME
    project_dir.mkdir()

    # Create projects is artist-only: bootstrap one browser session, create,
    # then drop the cookie so the comparison requests stay bearer-token only.
    auth = harness.python_client.app.state.cineo["auth"]
    bootstrap = auth.new_bootstrap()
    boot = harness.python_client.get(
        "/auth/bootstrap", params={"token": bootstrap}, follow_redirects=False
    )
    if boot.status_code not in (302, 303):
        raise RuntimeError(f"fixture: browser bootstrap answered {boot.status_code}")
    try:
        created_response = harness.python_client.post(
            "/api/projects/create",
            json={"name": FIXTURE_PROJECT_NAME, "directory": str(project_dir)},
            headers={"x-cineo-csrf": "1"},
        )
    finally:
        harness.python_client.cookies.clear()
    if created_response.status_code != 200:
        raise RuntimeError(
            f"fixture: python project create answered {created_response.status_code}: "
            f"{short(created_response.text)}"
        )
    created = created_response.json()
    project_id = (created.get("project") or {}).get("project_id")
    if not isinstance(project_id, str) or not project_id:
        raise RuntimeError(f"fixture: python project create returned no id: {short(created)}")

    opened = Case(
        "fixture/open", "POST", "/api/projects/open", {"directory": str(project_dir)}
    )
    status, body = rust_request(harness.base_url, harness.rust_token, opened)
    if status != 200 or body.get("error") is not None:
        raise RuntimeError(
            f"fixture: rust project open answered {status}: {short(body)}"
        )

    png = fixture_png()
    media = project_dir / "media"
    media.mkdir()
    source_path = media / FIXTURE_PICTURE_NAME
    source_path.write_bytes(png)
    source_sha256 = hashlib.sha256(png).hexdigest()
    import_case = Case(
        "fixture/import",
        "POST",
        "/api/projects/image-producer/import",
        {
            "schema": "studio.image-import-request/1",
            "owner_scope": f"film_owner:{project_id}",
            "operation_id": "imgop_" + "d" * 32,
            "project_ref": {"project_id": project_id, "directory": str(project_dir)},
            "path": str(source_path),
        },
    )
    python_status, python_body = python_request(
        harness.python_client, harness.python_token, import_case
    )
    rust_status, rust_body = rust_request(harness.base_url, harness.rust_token, import_case)
    jobs: dict[str, str] = {}
    for side, status, body in (
        ("python", python_status, python_body),
        ("rust", rust_status, rust_body),
    ):
        if status != 200 or body.get("state") != "published":
            raise RuntimeError(f"fixture: {side} import answered {status}: {short(body)}")
        job_id = body.get("image_producer_job_id")
        if not isinstance(job_id, str) or not job_id.startswith("imgjob_"):
            raise RuntimeError(f"fixture: {side} import returned no job id: {short(body)}")
        imported = body.get("imported") or {}
        if imported.get("source_sha256") != source_sha256:
            raise RuntimeError(
                f"fixture: {side} import source sha differs from the fixture bytes"
            )
        if imported.get("alpha") is not False:
            raise RuntimeError(
                f"fixture: {side} import reports alpha for an opaque picture: "
                f"{short(imported.get('alpha'))}"
            )
        jobs[side] = job_id

    # The shared timeline and the two pinned songs: both homes resolve the
    # same refs -- offline reasons, the song fallback and the Music-cache
    # lane -- over the same project directory and the same analysis-cache
    # files.  The timeline is written straight to disk (no write route), so
    # both sides read the identical envelope.
    envelope = {
        "schema": "studio.timeline/1",
        "project_id": project_id,
        "revision": 1,
        "updated_at": "2026-01-01T00:00:00Z",
        "label": "conformance",
        "by": "artist",
        "state": fixture_timeline_state(project_id),
    }
    state_dir = project_dir / "state"
    state_dir.mkdir(exist_ok=True)
    (state_dir / "timeline.json").write_text(
        json.dumps(envelope, ensure_ascii=False), encoding="utf-8"
    )
    tone = (harness.shared_fixture / "tone.wav").read_bytes()
    for home in (harness.rust_home, harness.python_home):
        analysis = analysis_dir_for(home)
        analysis.mkdir(parents=True, exist_ok=True)
        for sha in (FIXTURE_SONG_SHA, FIXTURE_MUSIC_SHA):
            (analysis / f"{sha}.wav").write_bytes(tone)

    return Fixture(
        project_dir=project_dir,
        project_id=project_id,
        source_path=source_path,
        png=png,
        source_sha256=source_sha256,
        python_job_id=jobs["python"],
        rust_job_id=jobs["rust"],
    )


def make_base_cases(shared_fixture: Path) -> list[Case]:
    """Engine-independent reads plus the unknown-picture error envelopes.

    These run before the shared project exists, exactly as the suite did
    before the fixture, so recents and folders are compared in the same
    pristine state on both sides.
    """
    tone = str(shared_fixture / "tone.wav")
    return [
        Case("health", "GET", "/api/health"),
        Case("health/core", "GET", "/api/health/core"),
        Case("capabilities", "GET", "/api/capabilities"),
        Case("runtime", "GET", "/api/runtime"),
        Case("folders", "GET", "/api/folders"),
        Case("projects/recent", "GET", "/api/projects/recent"),
        Case("generation/catalog", "GET", "/api/generation/catalog"),
        Case("generation/video-steps", "GET", "/api/generation/video-steps"),
        Case("image/export/options", "GET", "/api/image/export/options"),
        Case("image/upscale/capabilities", "GET", "/api/image/upscale/capabilities"),
        Case("image/mask-capabilities", "GET", "/api/image/mask-capabilities"),
        Case(
            "music/song-map (no song)",
            "GET",
            "/api/music/song-map",
            note="validation envelope; no project or song state",
        ),
        Case(
            "audio/stems/read (unseparated)",
            "POST",
            "/api/audio/stems/read",
            {"path": tone, "approved_roots": [], "split": "four"},
            note="engine-independent: reads the stored-stems answer",
        ),
        # Without a published picture both sides answer the same no-project
        # error before probing ComfyUI: the error envelope, not the engine probe.
        Case(
            "image/upscale (unknown picture)",
            "POST",
            "/api/image/upscale",
            {
                "schema": "studio.image-upscale-request/1",
                "owner_scope": "film_owner:scratch",
                "operation_id": "imgop_" + "0" * 32,
                "source": {"image_producer_job_id": "imgjob_" + "0" * 32},
                "factor": 2,
            },
            note="no-project error envelope before the engine probe",
        ),
        Case(
            "image/compose (unknown picture)",
            "POST",
            "/api/image/compose",
            {
                "schema": "studio.image-compose-request/1",
                "owner_scope": "film_owner:scratch",
                "operation_id": "imgop_" + "1" * 32,
                "source": {"image_producer_job_id": "imgjob_" + "1" * 32},
                "kind": "accept",
                "png_b64": TINY_PNG_B64,
                "recipe": {},
            },
            note="no-project error envelope before the engine probe",
        ),
    ]


def make_fixture_cases(fixture: Fixture) -> list[Case]:
    """Reads and engine-down requests over the shared project and picture."""
    project_ref = fixture.project_ref
    scope = fixture.owner_scope
    png_b64 = base64.b64encode(fixture.png).decode("ascii")

    def upscale_body(job_id: str) -> dict[str, Any]:
        return {
            "schema": "studio.image-upscale-request/1",
            "owner_scope": scope,
            "operation_id": "imgop_" + "2" * 32,
            "source": {"image_producer_job_id": job_id},
            "factor": 2,
        }

    def compose_body(job_id: str) -> dict[str, Any]:
        return {
            "schema": "studio.image-compose-request/1",
            "owner_scope": scope,
            "operation_id": "imgop_" + "3" * 32,
            "source": {"image_producer_job_id": job_id},
            "kind": "accept",
            "png_b64": png_b64,
            "recipe": {},
        }

    return [
        Case(
            "image/import (replay)",
            "POST",
            "/api/projects/image-producer/import",
            fixture.import_body,
            note=(
                "the same bytes, scope and project in both homes; only the stored-PNG "
                "sha differs (each store re-encodes) and is normalized"
            ),
        ),
        # The shared published picture reaches the ComfyUI probe with the
        # engine down: both homes answer comfyui_unreachable for the same
        # address instead of picture_unknown.
        Case(
            "image/upscale (engine down)",
            "POST",
            "/api/image/upscale",
            bodies={
                "python": upscale_body(fixture.python_job_id),
                "rust": upscale_body(fixture.rust_job_id),
            },
            note="shared published picture; ComfyUI is not running",
        ),
        Case(
            "image/compose (engine down)",
            "POST",
            "/api/image/compose",
            bodies={
                "python": compose_body(fixture.python_job_id),
                "rust": compose_body(fixture.rust_job_id),
            },
            note="shared published picture and PNG; ComfyUI is not running",
        ),
        # Project reads over the same project directory both stores opened.
        Case("projects/state", "POST", "/api/projects/state", {"project_ref": project_ref}),
        Case(
            "projects/references/read",
            "POST",
            "/api/projects/references/read",
            {"project_ref": project_ref},
        ),
        Case(
            "projects/shot-plan/read",
            "POST",
            "/api/projects/shot-plan/read",
            {"project_ref": project_ref},
        ),
        Case(
            "projects/timeline/read",
            "POST",
            "/api/projects/timeline/read",
            {"project_ref": project_ref, "detail": "full"},
        ),
        # The shared timeline resolves natively in both homes: unknown refs and
        # missing takes/footage answer their offline reasons, the song ref
        # resolves through the Music-cache fallback, and the music lane's
        # pinned recording resolves online with its stream URL.
        Case(
            "projects/timeline/refs (resolve)",
            "POST",
            "/api/projects/timeline/refs",
            {"project_ref": project_ref, "resolve": True},
        ),
        Case(
            "projects/timeline/read (resolve)",
            "POST",
            "/api/projects/timeline/read",
            {"project_ref": project_ref, "resolve": True},
        ),
    ]


def start_python(python_home: Path) -> tuple[Any, str]:
    """The reference app in its own home, exactly as tests/conftest.py sets up."""
    os.environ["CINEO_HOME"] = str(python_home)
    os.environ["LOCALAPPDATA"] = str(python_home)
    os.environ["CINEO_CORE"] = str(ROOT / "core")
    os.environ["CINEO_STANDALONE"] = "1"
    os.environ.pop("CINEO_TOKEN", None)
    os.environ.pop("CINEO_PYTHON_URL", None)
    os.environ.pop("FILM_SUITE_COMFY_URL", None)
    os.environ.pop("FILM_SUITE_COMFY_NO_PROBE", None)

    from fastapi.testclient import TestClient

    from local.cineo.app import create_app
    from local.cineo.config import Config

    config = Config.load(python_home)
    config.ensure_file()
    app = create_app(config, testing=True)
    client = TestClient(app, raise_server_exceptions=False)
    try:
        client.__enter__()
        return client, app.state.cineo["auth"].token
    except BaseException:
        with contextlib.suppress(Exception):
            client.__exit__(None, None, None)
        raise


def start_harness(binary: Path) -> Harness:
    TMP_ROOT.mkdir(parents=True, exist_ok=True)
    temp = tempfile.TemporaryDirectory(prefix="run-", dir=TMP_ROOT)
    temp_root = Path(temp.name)
    rust_home = temp_root / "rust-home"
    python_home = temp_root / "python-home"
    shared_fixture = temp_root / "shared"
    shared_fixture.mkdir()
    write_tone(shared_fixture / "tone.wav")
    (shared_fixture / "films").mkdir()

    server_port = free_port()
    comfy_port = free_port()
    while comfy_port == server_port:
        comfy_port = free_port()
    comfy_url = f"http://127.0.0.1:{comfy_port}"

    write_config(rust_home, server_port, comfy_url, [str(shared_fixture / "films")])
    write_config(python_home, server_port, comfy_url, [str(shared_fixture / "films")])
    write_loose_folders(rust_home, shared_fixture)
    write_loose_folders(python_home, shared_fixture)

    process = start_rust(binary, rust_home, server_port)
    python_client = None
    try:
        token_path = rust_home / "runtime" / "token"
        deadline = time.monotonic() + 10
        while not token_path.is_file() and time.monotonic() < deadline:
            time.sleep(0.05)
        rust_token = token_path.read_text(encoding="utf-8").strip()

        python_client, python_token = start_python(python_home)

        replacements = [
            (str(rust_home), "<HOME>"),
            (str(python_home), "<HOME>"),
            (str(rust_home.resolve()), "<HOME>"),
            (str(python_home.resolve()), "<HOME>"),
            # The timeline resolver percent-encodes its stream URLs (the shell's
            # quote safe set replaces the default "/"), so the home path also
            # appears separator-encoded inside stream_url values.
            (str(rust_home).replace("/", "%2F"), "<HOME>"),
            (str(python_home).replace("/", "%2F"), "<HOME>"),
            (str(rust_home.resolve()).replace("/", "%2F"), "<HOME>"),
            (str(python_home.resolve()).replace("/", "%2F"), "<HOME>"),
            (str(shared_fixture), "<FIXTURE>"),
            (str(shared_fixture.resolve()), "<FIXTURE>"),
            (str(temp_root), "<TMP>"),
            (str(temp_root.resolve()), "<TMP>"),
            (comfy_url, "<COMFY>"),
            (f"127.0.0.1:{comfy_port}", "<COMFY_HOST>"),
            (str(ROOT), "<REPO>"),
        ]
        harness = Harness(
            rust_home=rust_home,
            python_home=python_home,
            shared_fixture=shared_fixture,
            rust_token=rust_token,
            python_token=python_token,
            python_client=python_client,
            base_url=f"http://127.0.0.1:{server_port}",
            rust_process=process,
            temp_root=temp_root,
            replacements=replacements,
        )
        harness._temp = temp  # keep the TemporaryDirectory alive
        return harness
    except BaseException:
        if python_client is not None:
            with contextlib.suppress(Exception):
                python_client.__exit__(None, None, None)
        stop_process(process)
        with contextlib.suppress(Exception):
            temp.cleanup()
        raise


def normalize_string(text: str, replacements: list[tuple[str, str]]) -> str:
    for source, target in replacements:
        if source:
            text = text.replace(source, target)
    text = TIMESTAMP_RE.sub("<TIMESTAMP>", text)
    text = UUID_RE.sub("<UUID>", text)
    text = GENERATED_ID_RE.sub(lambda match: match.group(0).split("_", 1)[0] + "_<ID>", text)
    return text


def normalize(
    value: Any,
    replacements: list[tuple[str, str]],
    key: str | None = None,
    parent: str | None = None,
) -> Any:
    if key in VOLATILE_KEYS:
        return "<volatile>"
    # Each store re-encodes the imported PNG, so its stored bytes (and sha)
    # legitimately differ; the source sha and every provenance fact stay visible.
    if parent == "imported" and key == "picture_sha256":
        return "<IMPORTED_PICTURE_SHA>"
    if isinstance(value, dict):
        return {
            item: normalize(other, replacements, item, key)
            for item, other in value.items()
        }
    if isinstance(value, list):
        return [normalize(item, replacements, parent=key) for item in value]
    if isinstance(value, str):
        return normalize_string(value, replacements)
    return value


def is_number(value: Any) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool)


def first_mismatch(python: Any, rust: Any, path: str = "$") -> tuple[str, Any, Any] | None:
    if isinstance(python, dict) and isinstance(rust, dict):
        for key in sorted(set(python) | set(rust)):
            child = f"{path}.{key}"
            if key not in python:
                return child, "<missing>", rust[key]
            if key not in rust:
                return child, python[key], "<missing>"
            found = first_mismatch(python[key], rust[key], child)
            if found is not None:
                return found
        return None
    if isinstance(python, list) and isinstance(rust, list):
        if len(python) != len(rust):
            return f"{path}.length", len(python), len(rust)
        for index, (left, right) in enumerate(zip(python, rust)):
            found = first_mismatch(left, right, f"{path}[{index}]")
            if found is not None:
                return found
        return None
    if isinstance(python, bool) or isinstance(rust, bool):
        return None if python is rust else (path, python, rust)
    if is_number(python) and is_number(rust):
        return None if python == rust else (path, python, rust)
    if python != rust:
        return path, python, rust
    return None


def short(value: Any, limit: int = 240) -> str:
    text = json.dumps(value, ensure_ascii=False)
    return text if len(text) <= limit else text[: limit - 3] + "..."


def compare_case(harness: Harness, case: Case) -> Result:
    python_status, python_body = python_request(
        harness.python_client, harness.python_token, case
    )
    rust_status, rust_body = rust_request(harness.base_url, harness.rust_token, case)
    normalized_python = normalize(python_body, harness.replacements)
    normalized_rust = normalize(rust_body, harness.replacements)
    mismatch = None
    if python_status != rust_status:
        mismatch = ("$.status", python_status, rust_status)
    else:
        mismatch = first_mismatch(normalized_python, normalized_rust)
    result = Result(
        case=case,
        python_status=python_status,
        rust_status=rust_status,
        python_body=normalized_python,
        rust_body=normalized_rust,
        mismatch=mismatch,
    )
    label = "PASS" if result.passed else "DIFF"
    print(f"{label:4}  {case.method:6} {case.path}  ({case.name})")
    if not result.passed:
        if python_status != rust_status:
            print(f"      status: python={python_status} rust={rust_status}")
        if mismatch is not None:
            where, python_value, rust_value = mismatch
            print(f"      first mismatch: {where}")
            print(f"        python: {short(python_value)}")
            print(f"        rust:   {short(rust_value)}")
        if case.note:
            print(f"      note: {case.note}")
    return result


def run(binary: Path) -> tuple[list[Result], Harness]:
    ensure_binary(binary)
    harness = start_harness(binary)
    results: list[Result] = []
    try:
        # The pristine reads run first: neither home has seen the fixture yet,
        # so recents and folders compare in the same state as before.
        for case in make_base_cases(harness.shared_fixture):
            results.append(compare_case(harness, case))
        fixture = prepare_fixture(harness)
        harness.fixture = fixture
        for case in make_fixture_cases(fixture):
            results.append(compare_case(harness, case))
        print()
        passed = sum(1 for result in results if result.passed)
        print(f"{len(results)} requests: {passed} PASS, {len(results) - passed} DIFF")
        print(
            f"Fixture: project {fixture.project_id} opened by both homes; "
            f"picture {fixture.source_sha256[:12]} imported in both"
        )
        return results, harness
    except BaseException:
        harness.close()
        raise


def write_report(path: Path, binary: Path, results: list[Result], harness: Harness) -> None:
    fixture = harness.fixture
    report = {
        "binary": str(binary),
        "rust_home": str(harness.rust_home),
        "python_home": str(harness.python_home),
        "fixture": None
        if fixture is None
        else {
            "project_id": fixture.project_id,
            "project_dir": str(fixture.project_dir),
            "source_path": str(fixture.source_path),
            "source_sha256": fixture.source_sha256,
            "python_job_id": fixture.python_job_id,
            "rust_job_id": fixture.rust_job_id,
        },
        "summary": {
            "total": len(results),
            "passed": sum(1 for result in results if result.passed),
            "diff": sum(1 for result in results if not result.passed),
        },
        "blockers": [],
        "requests": [
            {
                "name": result.case.name,
                "method": result.case.method,
                "path": result.case.path,
                "status": "PASS" if result.passed else "DIFF",
                "python_status": result.python_status,
                "rust_status": result.rust_status,
                "first_mismatch": None
                if result.mismatch is None
                else {
                    "path": result.mismatch[0],
                    "python": result.mismatch[1],
                    "rust": result.mismatch[2],
                },
                "note": result.case.note,
            }
            for result in results
        ],
    }
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"Report: {path}")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--binary",
        type=Path,
        default=DEFAULT_BINARY,
        help=f"Rust binary (default: {DEFAULT_BINARY.relative_to(ROOT)})",
    )
    parser.add_argument(
        "--report-json",
        type=Path,
        default=None,
        help="write the machine-readable report here",
    )
    parser.add_argument(
        "--fail-on-diff",
        action="store_true",
        help="exit 1 when any request differs (default: exit 0 after reporting)",
    )
    args = parser.parse_args(argv)

    binary = args.binary if args.binary.is_absolute() else (ROOT / args.binary)
    harness: Harness | None = None
    try:
        results, harness = run(binary)
    finally:
        if harness is not None:
            harness.close()
    if args.report_json is not None:
        report_path = (
            args.report_json
            if args.report_json.is_absolute()
            else ROOT / args.report_json
        )
        write_report(report_path, binary, results, harness)
    if args.fail_on_diff and any(not result.passed for result in results):
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
