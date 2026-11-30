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
from datetime import datetime, timezone
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit

from fastapi import FastAPI, Request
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

REPO_ROOT = Path(__file__).resolve().parents[2]
SHIMS_DIR = Path(__file__).resolve().with_name("shims")
DEFAULT_CORE_DIR = REPO_ROOT / "core"
WEB_DIST = REPO_ROOT / "web" / "dist"
PUBLIC_PATHS = frozenset({
    "/", "/login", "/login/", "/project", "/project/", "/jobs", "/jobs/",
    "/media", "/media/", "/settings", "/settings/", "/api/health",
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
        return await enrich_feed(core, mcp_runtime, media_refs, project_id,
                                 limit=max(1, min(limit, 500)), kind=kind)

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
