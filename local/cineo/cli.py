"""The ``cineo`` command."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import secrets
import shutil
import socket
import sys
import traceback
import urllib.request
import webbrowser
from pathlib import Path

from . import UPSTREAM_COMMIT, UPSTREAM_VERSION, VERSION
from .auth import Auth
from .config import Config, atomic_write, is_loopback_host
from .folders import FolderError, add_folder, list_folders, remove_folder
from .state import AlreadyRunning, Layout, SingleInstanceLock, StateError, clear_runtime, migrate, read_runtime


def _layout(config: Config) -> Layout:
    layout = Layout(config.home)
    layout.create()
    return layout


def _browser_host(host: str) -> str:
    if host in ("0.0.0.0", "::"):
        return "127.0.0.1"
    if ":" in host and not host.startswith("["):
        return f"[{host}]"
    return host


def _bootstrap_url(host: str, port: int, token: str) -> str:
    return f"http://{_browser_host(host)}:{port}/auth/bootstrap?token={token}"


def _open_url(url: str) -> None:
    try:
        webbrowser.open(url, new=2)
    except Exception:  # noqa: BLE001 - printing the URL is the fallback
        pass


def cmd_serve(args: argparse.Namespace) -> int:
    config = Config.load(args.home)
    if args.host and not is_loopback_host(args.host):
        print("Cineo binds to loopback only (127.0.0.1, localhost, ::1).", file=sys.stderr)
        return 2
    config.ensure_file()
    if args.host:
        data = config.data
        data.setdefault("server", {})["host"] = args.host
        config.save(data)
    if args.port:
        data = config.data
        data.setdefault("server", {})["port"] = args.port
        config.save(data)
    if not is_loopback_host(config.host):
        print(f"Cineo binds to loopback only; config host is {config.host!r}.", file=sys.stderr)
        return 2
    config.apply_environment()
    layout = _layout(config)
    try:
        lock = SingleInstanceLock(layout).acquire()
    except AlreadyRunning as exc:
        print(str(exc), file=sys.stderr)
        return 2

    try:
        from .app import create_app

        try:
            app = create_app(config)
        except Exception as exc:  # noqa: BLE001 - report the startup failure plainly
            clear_runtime(layout)
            print(f"Cineo could not start: {type(exc).__name__}: {exc}", file=sys.stderr)
            traceback.print_exc()
            return 1
        auth = app.state.cineo["auth"]
        url = _bootstrap_url(config.host, config.port, auth.new_bootstrap())
        print(f"Cineo {VERSION} (upstream {UPSTREAM_VERSION})")
        print(f"State: {layout.home}")
        print(f"Open:  {url}")
        if args.open or config.open_browser:
            _open_url(url)
        import uvicorn

        uvicorn.run(app, host=config.host, port=config.port, log_level=args.log_level)
        return 0
    finally:
        lock.release()


def cmd_open(args: argparse.Namespace) -> int:
    config = Config.load(args.home)
    layout = _layout(config)
    runtime = read_runtime(layout)
    if not runtime:
        print("Cineo is not serving (no runtime.json). Start it with: cineo serve", file=sys.stderr)
        return 2
    port = runtime.get("port")
    host = runtime.get("host") or config.host
    token = Auth(layout).token
    request = urllib.request.Request(
        f"http://{_browser_host(str(host))}:{port}/auth/bootstrap/new",
        method="POST",
        headers={"Authorization": f"Bearer {token}"},
    )
    try:
        with urllib.request.urlopen(request, timeout=5) as response:  # noqa: S310 - loopback
            payload = json.loads(response.read(64 * 1024))
        url = payload.get("url")
    except (OSError, ValueError, TypeError):
        print("Cineo is not answering; start it with: cineo serve", file=sys.stderr)
        return 2
    if not isinstance(url, str) or not url:
        print("Cineo did not return a sign-in link", file=sys.stderr)
        return 2
    print(url)
    _open_url(url)
    return 0


def cmd_token(args: argparse.Namespace) -> int:
    config = Config.load(args.home)
    layout = _layout(config)
    auth = Auth(layout)
    if args.rotate:
        token = secrets.token_urlsafe(32)
        path = layout.token_file
        atomic_write(path, (token + "\n").encode("utf-8"), 0o600)
        print(token)
        print("Restart cineo serve for the new token to take effect.", file=sys.stderr)
        return 0
    print(auth.token)
    return 0


def _check(ok: bool, label: str, detail: str = "") -> bool:
    mark = "PASS" if ok else "FAIL"
    print(f"[{mark}] {label}" + (f" — {detail}" if detail else ""))
    return ok


def _warn(label: str, detail: str = "") -> None:
    print(f"[WARN] {label}" + (f" — {detail}" if detail else ""))


def cmd_doctor(args: argparse.Namespace) -> int:
    config = Config.load(args.home)
    try:
        layout = _layout(config)
    except StateError as exc:
        print(f"[FAIL] state roots — {exc}")
        print(json.dumps({"ok": False}, indent=2))
        return 1
    ok = True
    print(f"Cineo {VERSION} — upstream {UPSTREAM_VERSION} ({UPSTREAM_COMMIT})")
    print(f"Python {sys.version.split()[0]} ({sys.executable})")
    ok &= _check(True, "state root", str(layout.home))
    ok &= _check(os.access(layout.home, os.W_OK), "state root writable")
    for name in ("fastapi", "uvicorn", "httpx", "pydantic", "numpy", "PIL", "librosa", "soundfile", "mcp"):
        try:
            module = __import__(name)
            version = getattr(module, "__version__", "")
            ok &= _check(True, f"python package {name}", str(version))
        except Exception as exc:  # noqa: BLE001
            ok &= _check(False, f"python package {name}", type(exc).__name__)
    for binary in ("ffmpeg", "ffprobe"):
        path = shutil.which(binary)
        ok &= _check(path is not None, binary, path or "not found")
    comfy = os.environ.get("FILM_SUITE_COMFY_URL") or config.setting("comfy_url") or ""
    if os.environ.get("FILM_SUITE_COMFY_NO_PROBE"):
        _warn("ComfyUI", "probe disabled")
    elif isinstance(comfy, str) and comfy.strip():
        try:
            with urllib.request.urlopen(comfy.strip().rstrip("/") + "/system_stats", timeout=0.6) as response:  # noqa: S310
                payload = json.loads(response.read(1024 * 1024))
            reachable = isinstance(payload, dict) and isinstance(payload.get("system"), dict)
        except (OSError, ValueError, TypeError):
            reachable = False
        if reachable:
            _check(True, "ComfyUI", comfy)
        else:
            _warn("ComfyUI", f"no answer at {comfy}")
    else:
        _warn("ComfyUI", "no address set")
    core = Path(os.environ.get("CINEO_CORE", Path(__file__).resolve().parents[2] / "core"))
    ok &= _check((core / "dashboard" / "plugin_api.py").is_file(), "Continuo core", str(core))
    config_ok = True
    try:
        config.save(config.data)
    except OSError as exc:
        config_ok = False
        detail = str(exc)
    ok &= _check(config_ok, "config writable", str(config.path) if config_ok else detail)  # type: ignore[possibly-undefined]
    try:
        layout.check_conflicts()
        ok &= _check(True, "state roots", "no legacy/current conflict")
    except StateError as exc:
        ok &= _check(False, "state roots", str(exc))
    token = layout.token_file
    if token.exists():
        mode = token.stat().st_mode & 0o777
        ok &= _check(mode == 0o600, "token file", f"mode {oct(mode)}")
    else:
        ok &= _check(True, "token file", "created on first serve")
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    try:
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        sock.bind((config.host, config.port))
        ok &= _check(True, "port", f"{config.host}:{config.port} free")
    except OSError as exc:
        ok &= _check(False, "port", f"{config.host}:{config.port}: {exc}")
    finally:
        sock.close()
    print(json.dumps({"ok": bool(ok)}, indent=2))
    return 0 if ok else 1


def cmd_migrate(args: argparse.Namespace) -> int:
    config = Config.load(args.home)
    try:
        result = migrate(args.source, config.home)
    except StateError as exc:
        print(f"migration refused: {exc}", file=sys.stderr)
        return 1
    print(json.dumps(result, indent=2))
    return 0


def cmd_folders(args: argparse.Namespace) -> int:
    config = Config.load(args.home)
    if args.folders_command == "list":
        folders = list_folders(config)
        paths = {}
        for path in config.data.get("folders", []):
            if isinstance(path, str):
                paths[hashlib.sha256(path.encode("utf-8")).hexdigest()[:12]] = path
        for folder in folders:
            print(f"{folder['id']}\t{folder['name']}\t{'ok' if folder['available'] else 'missing'}\t{paths.get(folder['id'], '')}")
        return 0
    if args.folders_command == "add":
        try:
            folder = add_folder(config, args.path)
        except FolderError as exc:
            print(f"folder refused: {exc}", file=sys.stderr)
            return 1
        print(f"{folder['id']}\t{folder['name']}")
        return 0
    if args.folders_command == "remove":
        if not remove_folder(config, args.folder_id):
            print("folder not found", file=sys.stderr)
            return 1
        return 0
    return 2


def cmd_mcp_config(args: argparse.Namespace) -> int:
    config = Config.load(args.home)
    layout = _layout(config)
    runtime = read_runtime(layout) or {}
    host = runtime.get("host") or config.host
    port = runtime.get("port") or config.port
    value = {
        "$schema": "https://opencode.ai/config.json",
        "mcp": {
            "servers": {
                "cineo": {
                    "type": "remote",
                    "url": f"http://{_browser_host(str(host))}:{port}/mcp",
                    "oauth": False,
                    "headers": {"Authorization": "Bearer {env:CINEO_TOKEN}"},
                }
            }
        },
    }
    print(json.dumps(value, indent=2))
    print(
        "Set CINEO_TOKEN to `cineo token`; OpenCode exposes tools as cineo_<name>. "
        "Skills: core/skills/.",
        file=sys.stderr,
    )
    return 0


def cmd_version(args: argparse.Namespace) -> int:
    print(f"Cineo {VERSION}")
    print(f"Upstream Continuo {UPSTREAM_VERSION} ({UPSTREAM_COMMIT})")
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="cineo", description="Cineo local service")
    parser.add_argument("--home", help="state root (default: CINEO_HOME or ~/.cineo)")
    sub = parser.add_subparsers(dest="command", required=True)

    serve = sub.add_parser("serve", help="start the local service")
    serve.add_argument("--host", default=None)
    serve.add_argument("--port", type=int, default=None)
    serve.add_argument("--open", action="store_true", help="open the sign-in link")
    serve.add_argument("--log-level", default="info")
    serve.set_defaults(func=cmd_serve)

    open_cmd = sub.add_parser("open", help="open a fresh sign-in link")
    open_cmd.set_defaults(func=cmd_open)

    token = sub.add_parser("token", help="print the service token")
    token.add_argument("--rotate", action="store_true")
    token.set_defaults(func=cmd_token)

    doctor = sub.add_parser("doctor", help="check the local install")
    doctor.set_defaults(func=cmd_doctor)

    migrate_cmd = sub.add_parser("migrate", help="copy legacy state into CINEO_HOME")
    migrate_cmd.add_argument("--from", dest="source", required=True)
    migrate_cmd.set_defaults(func=cmd_migrate)

    folders = sub.add_parser("folders", help="manage approved folders")
    folders_sub = folders.add_subparsers(dest="folders_command", required=True)
    folders_list = folders_sub.add_parser("list")
    folders_list.set_defaults(func=cmd_folders)
    folders_add = folders_sub.add_parser("add")
    folders_add.add_argument("path")
    folders_add.set_defaults(func=cmd_folders)
    folders_remove = folders_sub.add_parser("remove")
    folders_remove.add_argument("folder_id")
    folders_remove.set_defaults(func=cmd_folders)

    mcp_config = sub.add_parser("mcp-config", help="print the OpenCode MCP config block")
    mcp_config.set_defaults(func=cmd_mcp_config)

    version = sub.add_parser("version", help="print versions")
    version.set_defaults(func=cmd_version)
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        return int(args.func(args))
    except KeyboardInterrupt:
        return 130
