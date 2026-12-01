#!/usr/bin/env python3
"""Run identical API requests against the Rust server and the Python reference.

The Python service is the reference implementation until cutover; this runner
starts both services in separate throwaway homes, authenticates with bearer
tokens and compares status codes plus JSON bodies after normalizing only the
volatile facts (pids, uptimes, start times, timestamps, temp paths and
generated ids).  Everything else is kept visible so a semantic difference is a
DIFF, not a pass.

Usage:
    .venv/bin/python scripts/conformance.py
    .venv/bin/python scripts/conformance.py --report-json rust/conformance/report.json
    .venv/bin/python scripts/conformance.py --fail-on-diff
"""

from __future__ import annotations

import argparse
import contextlib
import json
import os
import re
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
import wave
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))
DEFAULT_BINARY = ROOT / "target" / "debug" / "cineo"
TMP_ROOT = ROOT / ".conformance-tmp"

IMAGE_ENGINE_BLOCKER = (
    "The engine-down image upscale/compose comparison is blocked on a shared "
    "published-image fixture: each home needs a published imgjob_ with an "
    "artifact/picture and an owner scope before the request reaches the ComfyUI "
    "probe.  The no-project cases below stop at picture_unknown (404), so they "
    "verify the error envelope, not comfyui_unreachable."
)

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


@dataclass
class Case:
    name: str
    method: str
    path: str
    body: Any = None
    note: str = ""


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


def write_config(home: Path, port: int, comfy_url: str) -> None:
    home.mkdir(parents=True, exist_ok=True)
    config = {
        "server": {"host": "127.0.0.1", "port": port, "open_browser": False},
        "auth": {"token_file": "runtime/token"},
        "folders": [],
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
    data = None if case.body is None else json.dumps(case.body).encode("utf-8")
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
    if case.body is not None:
        kwargs["json"] = case.body
    response = client.request(case.method, case.path, **kwargs)
    try:
        return response.status_code, response.json()
    except ValueError:
        return response.status_code, {"__non_json__": response.text}


def make_cases(shared_fixture: Path) -> list[Case]:
    tone = str(shared_fixture / "tone.wav")
    cases = [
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
        # Image engine-down comparison: without a published picture both sides
        # answer the same no-project error before probing ComfyUI.  Reaching the
        # engine probe needs a shared published-image ledger fixture.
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
    return cases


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

    server_port = free_port()
    comfy_port = free_port()
    while comfy_port == server_port:
        comfy_port = free_port()
    comfy_url = f"http://127.0.0.1:{comfy_port}"

    write_config(rust_home, server_port, comfy_url)
    write_config(python_home, server_port, comfy_url)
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
            (str(shared_fixture), "<FIXTURE>"),
            (str(shared_fixture.resolve()), "<FIXTURE>"),
            (str(temp_root), "<TMP>"),
            (str(temp_root.resolve()), "<TMP>"),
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


def normalize(value: Any, replacements: list[tuple[str, str]], key: str | None = None) -> Any:
    if key in VOLATILE_KEYS:
        return "<volatile>"
    if isinstance(value, dict):
        return {item: normalize(other, replacements, item) for item, other in value.items()}
    if isinstance(value, list):
        return [normalize(item, replacements) for item in value]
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


def run(binary: Path) -> tuple[list[Result], Harness]:
    ensure_binary(binary)
    harness = start_harness(binary)
    results: list[Result] = []
    try:
        for case in make_cases(harness.shared_fixture):
            python_status, python_body = python_request(
                harness.python_client, harness.python_token, case
            )
            rust_status, rust_body = rust_request(
                harness.base_url, harness.rust_token, case
            )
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
            results.append(result)
            label = "PASS" if result.passed else "DIFF"
            print(f"{label:4}  {case.method:6} {case.path}")
            if result.passed:
                continue
            if python_status != rust_status:
                print(f"      status: python={python_status} rust={rust_status}")
            if mismatch is not None:
                where, python_value, rust_value = mismatch
                print(f"      first mismatch: {where}")
                print(f"        python: {short(python_value)}")
                print(f"        rust:   {short(rust_value)}")
            if case.note:
                print(f"      note: {case.note}")
        print()
        passed = sum(1 for result in results if result.passed)
        print(f"{len(results)} requests: {passed} PASS, {len(results) - passed} DIFF")
        print(f"Blocker: {IMAGE_ENGINE_BLOCKER}")
        return results, harness
    except BaseException:
        harness.close()
        raise


def write_report(path: Path, binary: Path, results: list[Result], harness: Harness) -> None:
    report = {
        "binary": str(binary),
        "rust_home": str(harness.rust_home),
        "python_home": str(harness.python_home),
        "summary": {
            "total": len(results),
            "passed": sum(1 for result in results if result.passed),
            "diff": sum(1 for result in results if not result.passed),
        },
        "blockers": [IMAGE_ENGINE_BLOCKER],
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
