"""FastAPI composition for the standalone Cineo service.

One process: the existing Continuo router under ``/api``, browser auth, health,
and (later) MCP. The core is loaded by path so its ``__file__``-relative data
files keep working.
"""

from __future__ import annotations

import importlib.util
import inspect
import json
import os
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
from fastapi.responses import HTMLResponse, JSONResponse, RedirectResponse
from starlette.staticfiles import StaticFiles

from . import UPSTREAM_COMMIT, UPSTREAM_VERSION, VERSION
from .auth import COOKIE_NAME, CSRF_HEADER, Auth
from .config import Config, is_loopback_host
from .state import Layout, clear_runtime, write_runtime

REPO_ROOT = Path(__file__).resolve().parents[2]
SHIMS_DIR = Path(__file__).resolve().with_name("shims")
DEFAULT_CORE_DIR = REPO_ROOT / "core"
PUBLIC_PATHS = frozenset({"/", "/login", "/login/", "/api/health", "/api/health/core", "/api/runtime", "/api/capabilities"})
STARTED_AT = datetime.now(timezone.utc).isoformat()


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
        "started_at": STARTED_AT,
        "testing": testing,
    }

    allowed_hosts = {"127.0.0.1", "localhost", "::1"}
    allowed_hosts.add(cfg.host.lower())
    if testing:
        allowed_hosts.add("testserver")

    @app.middleware("http")
    async def guard(request: Request, call_next):
        host = request.headers.get("host")
        if not Auth.host_allowed(host, allowed_hosts):
            return _error("invalid_host", "Cineo only answers on loopback", 400)
        bearer = auth.validate_bearer(request.headers.get("authorization"))
        cookie = request.cookies.get(COOKIE_NAME)
        cookie_ok = auth.validate_session(cookie)
        request.state.cineo_auth = "bearer" if bearer else ("cookie" if cookie_ok else None)
        path = request.url.path
        public = path in PUBLIC_PATHS or path.startswith("/auth/")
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

    @app.get("/", response_class=HTMLResponse)
    async def index(request: Request) -> str:
        return _root_page(request.state.cineo_auth is not None)

    @app.get("/login", response_class=HTMLResponse)
    @app.get("/login/", response_class=HTMLResponse)
    async def login() -> str:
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

    dist = REPO_ROOT / "web" / "dist"
    if dist.is_dir():
        app.mount("/", StaticFiles(directory=str(dist), html=True), name="web")

    return app


_START_MONOTONIC = time.monotonic()
