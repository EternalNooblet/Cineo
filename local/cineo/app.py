"""FastAPI composition for the standalone Cineo service.

One process: the existing Continuo router under ``/api``, browser auth, health,
and (later) MCP. The core is loaded by path so its ``__file__``-relative data
files keep working.
"""

from __future__ import annotations

import asyncio
import importlib.util
import inspect
import json
import os
import queue
import re
import shutil
import sys
import time
import types
import urllib.request
import uuid
from datetime import datetime, timezone
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit

from fastapi import FastAPI, File, Form, Request, UploadFile
from fastapi.responses import FileResponse, HTMLResponse, JSONResponse, RedirectResponse, Response, StreamingResponse
from pydantic import BaseModel, ConfigDict, Field
from starlette.staticfiles import StaticFiles

from . import UPSTREAM_COMMIT, UPSTREAM_VERSION, VERSION
from .auth import COOKIE_NAME, CSRF_HEADER, Auth
from .config import Config, is_loopback_host
from .events import EventBus, install_core_events, sse_line
from .folders import FolderError, add_folder, list_folders, path_allowed, project_folder_name, remove_folder, resolve_folder
from .media import MediaRefs, enrich_feed, stream_media, thumb_media
from .state import Layout, clear_runtime, write_runtime
from .wan import DEFAULT_CFG, DEFAULT_FRAMES, DEFAULT_HEIGHT, DEFAULT_SEED, DEFAULT_STEPS, DEFAULT_WIDTH, WanService

REPO_ROOT = Path(__file__).resolve().parents[2]
SHIMS_DIR = Path(__file__).resolve().with_name("shims")
DEFAULT_CORE_DIR = REPO_ROOT / "core"
WEB_DIST = REPO_ROOT / "web" / "dist"
PUBLIC_PATHS = frozenset({
    "/", "/login", "/login/", "/project", "/project/", "/script", "/script/",
    "/previz", "/previz/", "/jobs", "/jobs/",
    "/media", "/media/", "/settings", "/settings/", "/timeline", "/timeline/",
    "/deliver", "/deliver/", "/generate", "/generate/", "/api/health",
    "/api/health/core", "/api/runtime", "/api/capabilities", "/favicon.ico",
    "/favicon.svg",
})
PUBLIC_PREFIXES = ("/auth/", "/_astro/")
STARTED_AT = datetime.now(timezone.utc).isoformat()


class FolderAddRequest(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    path: str = Field(min_length=1, max_length=32767)


class BrowserProjectCreateRequest(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    name: str = Field(min_length=1, max_length=120)
    folder_id: str | None = Field(default=None, max_length=64)
    directory: str | None = Field(default=None, min_length=1, max_length=32767)
    copy_state: dict[str, Any] | None = None


class ExportRequest(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    kind: str = Field(default="film", max_length=16)
    quality: str = Field(default="review", max_length=32)
    timeline_id: str | None = Field(default=None, max_length=120)
    range: dict[str, Any] | None = None
    folder: str | None = Field(default=None, max_length=4096)
    subtitles: str = Field(default="files", max_length=16)
    wait_ms: int = Field(default=20_000, ge=0, le=60_000)


class WanRequest(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True, str_strip_whitespace=True)
    prompt: str = Field(min_length=1, max_length=4000)
    width: int = Field(default=DEFAULT_WIDTH, ge=256, le=1024)
    height: int = Field(default=DEFAULT_HEIGHT, ge=256, le=1024)
    frames: int = Field(default=DEFAULT_FRAMES, ge=17, le=161)
    steps: int = Field(default=DEFAULT_STEPS, ge=4, le=40)
    cfg: float = Field(default=DEFAULT_CFG, ge=1.0, le=20.0)
    seed: int = Field(default=DEFAULT_SEED, ge=0, le=2**63 - 1)


class CoreUnavailable(RuntimeError):
    pass


def _install_shims(config: Config) -> None:
    config.apply_environment()
    shims = str(SHIMS_DIR)
    if shims not in sys.path:
        sys.path.insert(0, shims)
    door = types.ModuleType("film_suite_settings_door")
    door.set_config = config.set_setting
    sys.modules["film_suite_settings_door"] = door


def _load_core(core_dir: Path) -> Any:
    api_path = core_dir / "dashboard" / "plugin_api.py"
    if not api_path.is_file():
        raise CoreUnavailable(f"Continuo core not found at {api_path}")
    core_text = str(core_dir)
    if core_text not in sys.path:
        sys.path.insert(0, core_text)
    name = "cineo_core_plugin_api"
    spec = importlib.util.spec_from_file_location(name, api_path)
    if spec is None or spec.loader is None:
        raise CoreUnavailable(f"cannot load Continuo core at {api_path}")
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    try:
        spec.loader.exec_module(module)
    except BaseException:
        sys.modules.pop(name, None)
        raise
    if not hasattr(module, "router"):
        sys.modules.pop(name, None)
        raise CoreUnavailable("the Continuo core did not expose a router")
    # agent_tools.backend_api() reuses a module found by this name or by __file__.
    sys.modules["hermes_dashboard_plugin_film-suite"] = module
    return module


def _comfy_status(config: Config) -> dict[str, Any]:
    value = os.environ.get("FILM_SUITE_COMFY_URL") or config.setting("comfy_url") or ""
    if not isinstance(value, str) or not value.strip():
        return {"configured": False, "reachable": False, "reason": "not_configured"}
    if os.environ.get("FILM_SUITE_COMFY_NO_PROBE"):
        return {"configured": True, "reachable": False, "reason": "probe_disabled"}
    url = value.strip().rstrip("/")
    try:
        parts = urlsplit(url)
        if parts.scheme not in ("http", "https") or not parts.hostname:
            raise ValueError
    except ValueError:
        return {"configured": True, "reachable": False, "reason": "invalid_address"}
    try:
        request = urllib.request.Request(url + "/system_stats", method="GET")
        with urllib.request.urlopen(request, timeout=0.4) as response:  # noqa: S310 - local probe
            payload = json.loads(response.read(1024 * 1024))
        reachable = isinstance(payload, dict) and isinstance(payload.get("system"), dict)
        return {"configured": True, "reachable": reachable, "reason": None if reachable else "not_comfy"}
    except (OSError, ValueError, TypeError):
        return {"configured": True, "reachable": False, "reason": "unreachable"}


def _error(code: str, message: str, status: int) -> JSONResponse:
    return JSONResponse(status_code=status, content={"error": {"code": code, "message": message}})


def _root_page(authenticated: bool) -> str:
    state = "Signed in." if authenticated else "Not signed in."
    return f"""<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Cineo</title>
<style>body{{font:15px/1.5 system-ui,sans-serif;max-width:40rem;margin:4rem auto;padding:0 1.5rem;background:#111315;color:#e7e5e2}}
code{{background:#171a1d;border:1px solid #2a2f33;border-radius:.25rem;padding:.1rem .35rem}}a{{color:#d6a85f}}</style>
</head><body><h1>Cineo</h1><p>The local service is running. {state}</p>
<p>Phase 0: the existing core is mounted at <code>/api</code>. The browser control room arrives in Phase 2.</p>
<p>Start with <code>cineo serve --open</code>. Health: <a href="/api/health">/api/health</a>.</p></body></html>"""


def create_app(
    config: Config | None = None,
    *,
    core_dir: Path | str | None = None,
    testing: bool = False,
) -> FastAPI:
    cfg = config or Config.load()
    if not testing and not is_loopback_host(cfg.host):
        raise ValueError(f"Cineo binds to loopback only, not {cfg.host!r}")
    cfg.home.mkdir(parents=True, exist_ok=True, mode=0o700)
    layout = Layout(cfg.home)
    layout.create()
    cfg.ensure_file()
    _install_shims(cfg)
    env_core = os.environ.get("CINEO_CORE")
    selected_core = Path(core_dir) if core_dir is not None else (Path(env_core) if env_core else DEFAULT_CORE_DIR)
    core = _load_core(selected_core)
    from .mcp import create_mcp_runtime

    mcp_runtime = create_mcp_runtime(cfg, core)
    bus = EventBus()
    media_refs = MediaRefs()
    install_core_events(getattr(core, "film_events", None), bus)

    async def _wan_media(project_id: str, path: Path) -> None:
        await mcp_runtime.call("timeline_footage_add", {
            "project_ref": {"project_id": project_id},
            "paths": [str(path)],
        })

    wan = WanService(cfg, bus, on_media=_wan_media)

    auth = Auth(layout)
    auth.token  # create the bearer token file at startup, mode 0600
    app = FastAPI(
        title="Cineo",
        version=VERSION,
        openapi_url="/api/openapi.json",
        docs_url="/api/docs",
        redoc_url=None,
    )
    app.state.cineo = {
        "config": cfg,
        "layout": layout,
        "auth": auth,
        "core": core,
        "mcp": mcp_runtime,
        "bus": bus,
        "media_refs": media_refs,
        "wan": wan,
        "started_at": STARTED_AT,
        "testing": testing,
    }

    allowed_hosts = {"127.0.0.1", "localhost", "::1"}
    allowed_hosts.add(cfg.host.lower())
    if testing:
        allowed_hosts.add("testserver")

    @app.middleware("http")
    async def guard(request: Request, call_next):
        if request.scope.get("path") == "/mcp":
            # Starlette Mount matches the trailing-slash form; keep the MCP
            # client's exact /mcp URL working without a redirect.
            request.scope["path"] = "/mcp/"
        host = request.headers.get("host")
        if not Auth.host_allowed(host, allowed_hosts):
            return _error("invalid_host", "Cineo only answers on loopback", 400)
        bearer = auth.validate_bearer(request.headers.get("authorization"))
        cookie = request.cookies.get(COOKIE_NAME)
        cookie_ok = auth.validate_session(cookie)
        request.state.cineo_auth = "bearer" if bearer else ("cookie" if cookie_ok else None)
        path = request.url.path
        public = path in PUBLIC_PATHS or path.startswith(PUBLIC_PREFIXES)
        if not public and not (bearer or cookie_ok):
            return _error("unauthorized", "Sign in through the bootstrap URL printed by cineo serve", 401)
        if request.method not in ("GET", "HEAD", "OPTIONS") and cookie_ok and not bearer:
            if request.headers.get(CSRF_HEADER) != "1":
                return _error("csrf_required", f"{CSRF_HEADER}: 1 is required", 403)
            if not Auth.origin_matches(request.headers.get("origin"), request.url.scheme, host):
                return _error("bad_origin", "The request did not come from this service", 403)
        return await call_next(request)

    @app.get("/auth/bootstrap")
    async def auth_bootstrap(token: str = "") -> Any:
        if not auth.consume_bootstrap(token):
            return _error("invalid_bootstrap", "This sign-in link is invalid or was already used", 401)
        session = auth.create_session()
        response = RedirectResponse("/", status_code=302)
        response.set_cookie(
            COOKIE_NAME,
            session,
            max_age=12 * 60 * 60,
            httponly=True,
            samesite="strict",
            path="/",
        )
        return response

    @app.post("/auth/bootstrap/new")
    async def auth_bootstrap_new(request: Request) -> Any:
        # A bearer client (the CLI) may mint one link; a browser cookie may not.
        if not auth.validate_bearer(request.headers.get("authorization")):
            return _error("unauthorized", "A bearer token is required", 401)
        token = auth.new_bootstrap()
        base = str(request.base_url).rstrip("/")
        return {"url": f"{base}/auth/bootstrap?token={token}", "expires_in": 300}

    @app.post("/auth/logout")
    async def auth_logout(request: Request) -> Any:
        cookie = request.cookies.get(COOKIE_NAME)
        auth.revoke_session(cookie)
        response = JSONResponse({"ok": True})
        response.delete_cookie(COOKIE_NAME, path="/")
        return response

    @app.get("/api/health")
    async def health() -> dict[str, Any]:
        routes = len(getattr(core.router, "routes", ()))
        return {
            "ok": True,
            "version": VERSION,
            "upstream": {"version": UPSTREAM_VERSION, "commit": UPSTREAM_COMMIT},
            "pid": os.getpid(),
            "uptime_seconds": round(time.monotonic() - _START_MONOTONIC, 1),
            "core": {"loaded": True, "routes": routes},
            "state": {"ready": True},
            "comfy": _comfy_status(cfg),
            "ffmpeg": shutil.which("ffmpeg") is not None,
            "mcp": mcp_runtime.health(),
            "auth": {"cookie": True, "bearer": True},
        }

    core_health = getattr(core, "health", None)
    if callable(core_health):
        @app.get("/api/health/core")
        async def core_health_route() -> Any:
            value = core_health()
            if inspect.isawaitable(value):
                value = await value
            return value

    @app.get("/api/capabilities")
    async def capabilities() -> dict[str, Any]:
        return {
            "version": VERSION,
            "upstream": {"version": UPSTREAM_VERSION, "commit": UPSTREAM_COMMIT},
            "core": {"loaded": True, "routes": len(getattr(core.router, "routes", ()))},
            "pages": [],
            "generation": {"local_comfy": True, "paid": False},
            "mcp": mcp_runtime.capabilities(),
            "features": {"browser_ui": False, "media_stream": False, "sse": False},
        }

    @app.get("/api/runtime")
    async def runtime() -> dict[str, Any]:
        return {
            "version": VERSION,
            "pid": os.getpid(),
            "port": cfg.port,
            "host": cfg.host,
            "started_at": STARTED_AT,
            "core": "loaded",
            "mcp": {"enabled": mcp_runtime.mount.running, "profile": mcp_runtime.profile,
                    "endpoint": "/mcp"},
        }

    @app.get("/events")
    async def events(request: Request) -> Response:
        async def stream():
            q = bus.subscribe()
            try:
                yield "retry: 3000\n\n"
                yield sse_line("hello", bus.hello_payload())
                last = time.monotonic()
                while True:
                    if await request.is_disconnected():
                        break
                    try:
                        event, payload = q.get_nowait()
                    except queue.Empty:
                        if time.monotonic() - last >= 15:
                            yield ": keepalive\n\n"
                            last = time.monotonic()
                        await asyncio.sleep(0.25)
                        continue
                    yield sse_line(event, payload)
            finally:
                bus.unsubscribe(q)

        return StreamingResponse(stream(), media_type="text/event-stream", headers={
            "Cache-Control": "no-cache",
            "Connection": "keep-alive",
            "X-Accel-Buffering": "no",
        })

    @app.get("/media/thumb")
    async def media_thumb(ref: str = "") -> Response:
        return await thumb_media(core, media_refs, ref)

    @app.api_route("/media/stream", methods=["GET", "HEAD"])
    async def media_stream(request: Request, ref: str = "") -> Response:
        return await stream_media(core, media_refs, request, ref)

    @app.get("/api/folders")
    async def folders_list() -> dict[str, Any]:
        return {"folders": list_folders(cfg)}

    @app.post("/api/folders")
    async def folders_add(request: Request, body: FolderAddRequest) -> Any:
        if getattr(request.state, "cineo_auth", None) != "cookie":
            return _error("artist_only", "Folder approval is the artist's action in the browser", 403)
        try:
            folder = add_folder(cfg, body.path)
        except FolderError as exc:
            return _error("folder_invalid", str(exc), 422)
        return {"ok": True, "folder": folder}

    @app.delete("/api/folders/{folder_id}")
    async def folders_remove(request: Request, folder_id: str) -> Any:
        if getattr(request.state, "cineo_auth", None) != "cookie":
            return _error("artist_only", "Folder approval is the artist's action in the browser", 403)
        if not remove_folder(cfg, folder_id):
            return _error("folder_not_found", "That approved folder was not found", 404)
        return {"ok": True}

    @app.post("/api/projects/create")
    async def browser_project_create(request: Request, body: BrowserProjectCreateRequest) -> Any:
        if getattr(request.state, "cineo_auth", None) != "cookie":
            return _error("artist_only", "Create projects from the browser with a session", 403)
        if body.folder_id:
            try:
                folder = resolve_folder(cfg, body.folder_id)
            except FolderError as exc:
                return _error("folder_unavailable", str(exc), 422)
            target = folder / project_folder_name(body.name)
            try:
                target.mkdir(parents=False, exist_ok=True)
            except OSError:
                return _error("folder_invalid", "The project folder could not be created", 422)
        elif body.directory:
            target = Path(body.directory).expanduser()
            if not path_allowed(cfg, target):
                return _error("folder_not_approved", "Choose one of the approved folders", 403)
        else:
            return _error("folder_required", "folder_id or directory is required", 422)
        request_model = core.ProjectCreateRequest(directory=str(target), name=body.name)
        if body.copy_state is not None:
            request_model = request_model.model_copy(update={"copy_state": body.copy_state})
        result = core.projects_create(request_model)
        if inspect.isawaitable(result):
            result = await result
        return result

    @app.get("/api/projects/{project_id}/media")
    async def project_media(project_id: str, limit: int = 200, kind: str = "all") -> Any:
        if not re.fullmatch(r"prj_[0-9a-f]{32}", project_id):
            return _error("invalid_project", "Invalid project ID", 422)
        result = await enrich_feed(core, mcp_runtime, media_refs, project_id,
                                   limit=max(1, min(limit, 500)), kind=kind)
        folder = await _project_folder(project_id)
        if result.get("ok") and folder is not None and kind in ("all", "video"):
            data = result.get("data")
            items = data.get("items") if isinstance(data, dict) else None
            if isinstance(items, list):
                known = {item.get("name") for item in items if isinstance(item, dict)}
                uploads = folder / "media" / "uploads"
                if uploads.is_dir():
                    for path in sorted(uploads.glob("wan-*.mp4"), key=lambda item: item.stat().st_mtime,
                                       reverse=True):
                        if path.name in known or not path.is_file():
                            continue
                        ref = media_refs.put({"kind": "file", "path": str(path), "media_kind": "video",
                                              "roots": [str(folder)]})
                        items.append({
                            "kind": "video",
                            "name": path.name,
                            "label": path.stem,
                            "size": path.stat().st_size,
                            "stream_url": f"/media/stream?ref={ref}",
                            "thumb_url": f"/media/thumb?ref={ref}",
                        })
        return result

    async def _project_folder(project_id: str) -> Path | None:
        state = await mcp_runtime.call("project_state", {"project_ref": {"project_id": project_id}})
        if not isinstance(state, dict) or not state.get("ok"):
            return None
        data = state.get("data")
        folder = data.get("project_folder") if isinstance(data, dict) else None
        if not isinstance(folder, str):
            return None
        path = Path(folder)
        return path if path.is_dir() else None

    @app.post("/api/projects/{project_id}/upload")
    async def project_upload(
        request: Request,
        project_id: str,
        file: UploadFile = File(...),
        kind: str = Form("auto"),
    ) -> Any:
        if getattr(request.state, "cineo_auth", None) != "cookie":
            return _error("artist_only", "Uploads are a browser action", 403)
        if not re.fullmatch(r"prj_[0-9a-f]{32}", project_id):
            return _error("invalid_project", "Invalid project ID", 422)
        folder = await _project_folder(project_id)
        if folder is None:
            return _error("project_unavailable", "The project folder is unavailable", 404)
        original = Path(file.filename or "upload")
        suffix = original.suffix.lower()
        if kind == "auto":
            if suffix in {".png", ".jpg", ".jpeg", ".webp", ".gif", ".tif", ".tiff"}:
                kind = "image"
            elif suffix in {".mp4", ".mov", ".webm", ".mkv", ".m4v", ".avi"}:
                kind = "video"
            elif suffix in {".wav", ".mp3", ".flac", ".opus", ".ogg", ".m4a", ".aac"}:
                kind = "audio"
            else:
                return _error("unsupported_upload", "Use a picture, clip or sound file", 415)
        if kind not in ("image", "video", "audio"):
            return _error("unsupported_upload", "kind must be image, video or audio", 415)
        safe = re.sub(r"[^A-Za-z0-9._ -]+", "_", original.stem).strip(" ._-")[:100] or "upload"
        target_dir = folder / "media" / "uploads"
        target_dir.mkdir(parents=True, exist_ok=True)
        target = target_dir / f"{safe}{suffix}"
        counter = 1
        while target.exists():
            target = target_dir / f"{safe}-{counter}{suffix}"
            counter += 1
        total = 0
        try:
            with target.open("wb") as handle:
                while True:
                    chunk = await file.read(1024 * 1024)
                    if not chunk:
                        break
                    total += len(chunk)
                    if total > 2 * 1024 * 1024 * 1024:
                        handle.close()
                        target.unlink(missing_ok=True)
                        return _error("upload_too_large", "Uploads are limited to 2 GB", 413)
                    handle.write(chunk)
        finally:
            await file.close()
        if total == 0:
            target.unlink(missing_ok=True)
            return _error("empty_upload", "The file is empty", 422)
        roots = [str(folder)]
        if kind == "image":
            operation_id = "imgop_" + uuid.uuid4().hex
            result = await mcp_runtime.call("image_import", {
                "schema": "studio.image-import-request/1",
                "owner_scope": f"film_owner:{project_id}",
                "operation_id": operation_id,
                "path": str(target),
                "approved_roots": roots,
                "project_ref": {"project_id": project_id},
            })
            return {"ok": bool(result.get("ok")), "kind": kind, "name": target.name,
                    "size": total, "result": result}
        tool = "timeline_footage_add" if kind == "video" else "timeline_audio_add"
        result = await mcp_runtime.call(tool, {
            "project_ref": {"project_id": project_id},
            "paths": [str(target)],
        })
        ref = media_refs.put({"kind": "file", "path": str(target), "media_kind": kind, "roots": roots})
        return {
            "ok": bool(result.get("ok")),
            "kind": kind,
            "name": target.name,
            "size": total,
            "stream_url": f"/media/stream?ref={ref}",
            "thumb_url": f"/media/thumb?ref={ref}",
            "result": result,
        }

    @app.get("/api/projects/{project_id}/uploads")
    async def project_uploads(project_id: str) -> Any:
        if not re.fullmatch(r"prj_[0-9a-f]{32}", project_id):
            return _error("invalid_project", "Invalid project ID", 422)
        folder = await _project_folder(project_id)
        if folder is None:
            return _error("project_unavailable", "The project folder is unavailable", 404)
        root = folder / "media" / "uploads"
        items = []
        if root.is_dir():
            for path in sorted(root.iterdir(), key=lambda item: item.stat().st_mtime, reverse=True):
                if not path.is_file() or path.suffix.lower() not in {
                    ".png", ".jpg", ".jpeg", ".webp", ".gif", ".tif", ".tiff",
                    ".mp4", ".mov", ".webm", ".mkv", ".m4v", ".avi",
                    ".wav", ".mp3", ".flac", ".opus", ".ogg", ".m4a", ".aac",
                }:
                    continue
                suffix = path.suffix.lower()
                kind = ("image" if suffix in {".png", ".jpg", ".jpeg", ".webp", ".gif", ".tif", ".tiff"}
                        else "video" if suffix in {".mp4", ".mov", ".webm", ".mkv", ".m4v", ".avi"}
                        else "audio")
                ref = media_refs.put({"kind": "file", "path": str(path), "media_kind": kind, "roots": [str(folder)]})
                items.append({
                    "name": path.name, "kind": kind, "size": path.stat().st_size,
                    "stream_url": f"/media/stream?ref={ref}",
                    "thumb_url": f"/media/thumb?ref={ref}",
                })
        return {"ok": True, "items": items}

    def _wan_payload(job: dict[str, Any], folder: Path | None) -> dict[str, Any]:
        payload: dict[str, Any] = {
            "id": job.get("id"),
            "job_id": job.get("id"),
            "kind": "video",
            "module": "wan",
            "label": job.get("prompt") or "Wan clip",
            "prompt": job.get("prompt"),
            "state": job.get("state"),
            "progress": job.get("progress"),
            "by": "artist",
            "created_at": job.get("created_at"),
            "updated_at": job.get("updated_at"),
            "reason_text": job.get("reason"),
            "width": job.get("width"),
            "height": job.get("height"),
            "frames": job.get("frames"),
            "steps": job.get("steps"),
            "cfg": job.get("cfg"),
            "seed": job.get("seed"),
            "duration_seconds": job.get("duration_seconds"),
        }
        name = job.get("media_name")
        if folder is not None and isinstance(name, str) and name:
            path = folder / "media" / "uploads" / name
            if path.is_file():
                ref = media_refs.put({"kind": "file", "path": str(path), "media_kind": "video",
                                      "roots": [str(folder)]})
                payload["media_name"] = name
                payload["stream_url"] = f"/media/stream?ref={ref}"
                payload["thumb_url"] = f"/media/thumb?ref={ref}"
        return payload

    @app.get("/api/wan/catalog")
    async def wan_catalog() -> dict[str, Any]:
        comfy = _comfy_status(cfg)
        health = "ready" if comfy.get("reachable") else "offline"
        return {
            "ok": True,
            "providers": [{
                "id": "wan-local",
                "label": "Local ComfyUI",
                "targets": [{
                    "id": "wan-2.2-ti2v-5b",
                    "label": "Wan 2.2 TI2V 5B (silent)",
                    "input_kind": "text",
                    "health": {"state": health},
                    "controls": [
                        {"id": "width", "label": "Width", "kind": "integer", "min": 256, "max": 1024,
                         "step": 16, "default": DEFAULT_WIDTH},
                        {"id": "height", "label": "Height", "kind": "integer", "min": 256, "max": 1024,
                         "step": 16, "default": DEFAULT_HEIGHT},
                        {"id": "frames", "label": "Frames", "kind": "integer", "min": 17, "max": 161,
                         "step": 4, "default": DEFAULT_FRAMES},
                        {"id": "steps", "label": "Steps", "kind": "integer", "min": 4, "max": 40,
                         "default": DEFAULT_STEPS},
                        {"id": "cfg", "label": "CFG", "kind": "number", "min": 1.0, "max": 20.0,
                         "step": 0.5, "default": DEFAULT_CFG},
                        {"id": "seed", "label": "Seed", "kind": "integer", "min": 0,
                         "max": 2**63 - 1, "default": DEFAULT_SEED},
                    ],
                }],
            }],
        }

    @app.post("/api/projects/{project_id}/wan")
    async def wan_submit(request: Request, project_id: str, body: WanRequest) -> Any:
        if getattr(request.state, "cineo_auth", None) != "cookie":
            return _error("artist_only", "Generation is a browser action", 403)
        if not re.fullmatch(r"prj_[0-9a-f]{32}", project_id):
            return _error("invalid_project", "Invalid project ID", 422)
        folder = await _project_folder(project_id)
        if folder is None:
            return _error("project_unavailable", "The project folder is unavailable", 404)
        job = wan.create(project_id, body.prompt, width=body.width, height=body.height,
                         frames=body.frames, steps=body.steps, cfg=body.cfg, seed=body.seed)
        wan.start(job, folder)
        return {"ok": True, "job": _wan_payload(job, folder), "job_id": job["id"]}

    @app.get("/api/projects/{project_id}/wan/jobs")
    async def wan_jobs(project_id: str) -> Any:
        if not re.fullmatch(r"prj_[0-9a-f]{32}", project_id):
            return _error("invalid_project", "Invalid project ID", 422)
        folder = await _project_folder(project_id)
        jobs = wan.store.list(project_id, limit=200)
        counts = {"running": 0, "waiting": 0, "failed": 0}
        for job in jobs:
            state = job.get("state")
            if state in ("queued", "waiting"):
                counts["waiting"] += 1
            elif state in ("running", "submitted"):
                counts["running"] += 1
            elif state in ("failed", "cancelled", "error"):
                counts["failed"] += 1
        return {"ok": True, "jobs": [_wan_payload(job, folder) for job in jobs], "counts": counts}

    @app.get("/api/projects/{project_id}/wan/{job_id}")
    async def wan_job(project_id: str, job_id: str) -> Any:
        if not re.fullmatch(r"prj_[0-9a-f]{32}", project_id) or not re.fullmatch(r"wan_[0-9a-f]{32}", job_id):
            return _error("invalid_job", "Invalid job", 422)
        job = wan.store.get(job_id)
        if not job or job.get("project_id") != project_id:
            return _error("job_not_found", "That Wan job was not found", 404)
        folder = await _project_folder(project_id)
        return {"ok": True, "job": _wan_payload(job, folder)}


    async def _export_detail(project_id: str, job_id: str) -> dict[str, Any] | None:
        answer = await mcp_runtime.call("timeline_export_status", {"job_id": job_id, "wait_ms": 0})
        if not isinstance(answer, dict) or not answer.get("ok"):
            return None
        return answer.get("data") if isinstance(answer.get("data"), dict) else None

    async def _export_payload(project_id: str, job: dict[str, Any]) -> dict[str, Any]:
        job_id = job.get("job_id") if isinstance(job.get("job_id"), str) else None
        if not job_id:
            return job
        detail = await _export_detail(project_id, job_id)
        if not detail:
            return job
        folder = detail.get("result", {}).get("folder") if isinstance(detail.get("result"), dict) else None
        if not isinstance(folder, str) and isinstance(detail.get("folder"), str):
            folder = detail["folder"]
        files = detail.get("result", {}).get("files") if isinstance(detail.get("result"), dict) else None
        if not isinstance(files, dict) and isinstance(detail.get("files"), dict):
            files = detail["files"]
        download = []
        if isinstance(files, dict):
            for key, filename in files.items():
                if isinstance(key, str) and isinstance(filename, str):
                    download.append({
                        "name": filename,
                        "key": key,
                        "url": f"/api/projects/{project_id}/exports/{job_id}/file/{key}",
                    })
        return {
            "job_id": job_id,
            "kind": detail.get("kind") or job.get("kind"),
            "state": detail.get("state") or job.get("state"),
            "progress": detail.get("progress") or job.get("progress"),
            "folder": folder,
            "files": download,
            "number": detail.get("number") or job.get("number"),
            "elapsed_ms": detail.get("elapsed_ms"),
        }

    @app.post("/api/projects/{project_id}/export")
    async def project_export(request: Request, project_id: str, body: ExportRequest) -> Any:
        if not re.fullmatch(r"prj_[0-9a-f]{32}", project_id):
            return _error("invalid_project", "Invalid project ID", 422)
        args: dict[str, Any] = {
            "project_id": project_id,
            "kind": body.kind,
            "quality": body.quality,
            "subtitles": body.subtitles,
            "wait_ms": body.wait_ms,
        }
        if body.timeline_id:
            args["timeline_id"] = body.timeline_id
        if body.range is not None:
            args["range"] = body.range
        if body.folder is not None:
            args["folder"] = body.folder
        result = await mcp_runtime.call("export", args)
        if not isinstance(result, dict):
            return _error("export_failed", "The export did not answer", 500)
        if result.get("ok") and isinstance(result.get("job_id"), str):
            result = await _export_payload(project_id, result)
        return result

    @app.get("/api/projects/{project_id}/exports")
    async def project_exports(project_id: str) -> Any:
        if not re.fullmatch(r"prj_[0-9a-f]{32}", project_id):
            return _error("invalid_project", "Invalid project ID", 422)
        answer = await mcp_runtime.call("timeline_export_queue", {
            "project_ref": {"project_id": project_id}, "action": "list",
        })
        if not isinstance(answer, dict) or not answer.get("ok"):
            return answer
        data = answer.get("data") or {}
        jobs = data.get("jobs") if isinstance(data, dict) else []
        payload = []
        for job in jobs if isinstance(jobs, list) else []:
            if isinstance(job, dict):
                payload.append(await _export_payload(project_id, job))
        return {"ok": True, "jobs": payload}

    @app.get("/api/projects/{project_id}/exports/{job_id}/file/{name}")
    async def project_export_file(project_id: str, job_id: str, name: str) -> Any:
        if not re.fullmatch(r"prj_[0-9a-f]{32}", project_id) or not re.fullmatch(r"tlexp_[0-9a-f]{32}", job_id):
            return _error("invalid_export", "Invalid export", 422)
        folder = await _project_folder(project_id)
        if folder is None:
            return _error("project_unavailable", "The project folder is unavailable", 404)
        detail = await _export_detail(project_id, job_id)
        if not detail:
            return _error("export_not_found", "That export was not found", 404)
        files = detail.get("result", {}).get("files") if isinstance(detail.get("result"), dict) else None
        if not isinstance(files, dict):
            files = detail.get("files") if isinstance(detail.get("files"), dict) else {}
        filename = files.get(name)
        if not isinstance(filename, str) or Path(filename).name != filename:
            return _error("export_not_found", "That export file was not found", 404)
        export_folder = detail.get("result", {}).get("folder") if isinstance(detail.get("result"), dict) else None
        if not isinstance(export_folder, str):
            export_folder = detail.get("folder") if isinstance(detail.get("folder"), str) else None
        if not export_folder:
            return _error("export_not_ready", "The export has no folder yet", 409)
        base = Path(export_folder)
        target = (base / filename).resolve() if base.is_absolute() else (folder / base / filename).resolve()
        try:
            target.relative_to(folder.resolve())
        except ValueError:
            return _error("export_not_found", "That export file was not found", 404)
        if not target.is_file():
            return _error("export_not_found", "That export file was not found", 404)
        return FileResponse(target, filename=filename)

    @app.get("/", response_class=HTMLResponse)
    async def index(request: Request) -> Any:
        page = WEB_DIST / "index.html"
        if page.is_file():
            return FileResponse(page, media_type="text/html")
        return _root_page(request.state.cineo_auth is not None)

    @app.get("/login", response_class=HTMLResponse)
    @app.get("/login/", response_class=HTMLResponse)
    async def login() -> Any:
        page = WEB_DIST / "login" / "index.html"
        if page.is_file():
            return FileResponse(page, media_type="text/html")
        return (
            "<!doctype html><html lang='en'><head><meta charset='utf-8'><title>Cineo sign in</title></head>"
            "<body style='font:15px/1.5 system-ui,sans-serif;max-width:40rem;margin:4rem auto;background:#111315;color:#e7e5e2'>"
            "<h1>Sign in</h1><p>Open the bootstrap URL printed by <code>cineo serve --open</code>.</p></body></html>"
        )

    def _startup() -> None:
        write_runtime(
            layout,
            {
                "version": VERSION,
                "pid": os.getpid(),
                "host": cfg.host,
                "port": cfg.port,
                "started_at": STARTED_AT,
                "core": "loaded",
                "mcp": {"enabled": False, "profile": None},
            },
        )

    def _shutdown() -> None:
        clear_runtime(layout)

    app.router.add_event_handler("startup", _startup)
    app.router.add_event_handler("startup", mcp_runtime.start)
    app.router.add_event_handler("shutdown", mcp_runtime.stop)
    app.router.add_event_handler("shutdown", _shutdown)

    # Include the core after the host's own routes so /api/health is the
    # standalone health answer, not the core's dependency probe.
    app.include_router(core.router, prefix="/api")
    app.mount("/mcp", mcp_runtime.mount)

    dist = WEB_DIST
    if dist.is_dir():
        app.mount("/", StaticFiles(directory=str(dist), html=True), name="web")

    return app


_START_MONOTONIC = time.monotonic()
