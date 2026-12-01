"""MCP surface: the ported route tools plus a few composite tools and resources."""

from __future__ import annotations

import asyncio
import contextlib
import json
import logging
import os
import re
import time
import uuid
from pathlib import Path
from typing import Any
from urllib.parse import unquote

import mcp.types as types
from mcp.server.lowlevel import Server
from mcp.server.streamable_http_manager import StreamableHTTPSessionManager

from . import UPSTREAM_COMMIT, UPSTREAM_VERSION, VERSION
from .catalog import (
    CORE_TOOLS,
    TOOL_NAME_PREFIX,
    build_catalog,
    normalize_profile,
    safe_tool_key,
)
from .config import Config

log = logging.getLogger(__name__)

MAX_TOOL_TEXT = 400_000
DEFAULT_WAIT_MS = 30_000
MAX_WAIT_MS = 60_000
FINAL_STATES = frozenset({"published", "done", "completed", "finished", "failed", "error", "cancelled", "canceled", "ready"})
IMAGE_SUFFIXES = frozenset({".png", ".jpg", ".jpeg", ".webp", ".tif", ".tiff"})
AUDIO_SUFFIXES = frozenset({".wav", ".mp3", ".flac", ".opus", ".ogg", ".m4a", ".aac"})
VIDEO_SUFFIXES = frozenset({".mp4", ".mov", ".webm", ".mkv", ".avi", ".m4v"})

INSTRUCTIONS = """Cineo is the artist's local film workstation. These tools are the real Continuo route tools.
Wire tool names are unprefixed; OpenCode presents them as cineo_<name>. Read cineo://capabilities first.
Use cineo_brief to read a project, then the narrow read/write tool you need.
Generation runs on the local ComfyUI; submit only when the artist asked for it.
Poll jobs with cineo_wait instead of holding one call open."""


def _dumps(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"), default=str)


def _error(code: str, message: str) -> dict[str, Any]:
    return {"ok": False, "error": {"code": code, "message": message}}


def _find_key(value: Any, key: str, *, limit: int = 20_000) -> Any:
    """Small bounded search for a key in a nested route answer."""
    stack = [value]
    seen = 0
    while stack and seen < limit:
        current = stack.pop()
        seen += 1
        if isinstance(current, dict):
            if key in current:
                return current[key]
            stack.extend(current.values())
        elif isinstance(current, list):
            stack.extend(current[:50])
    return None


def _find_job_id(value: Any) -> str | None:
    for key in ("job_id", "id"):
        found = _find_key(value, key)
        if isinstance(found, str) and re.fullmatch(r"tlexp_[0-9a-f]{32}", found):
            return found
    return None


def _job_state(value: Any) -> str | None:
    for key in ("state", "status", "raw_state"):
        found = _find_key(value, key)
        if isinstance(found, str):
            return found.lower()
    return None


def _suffix_kind(path: str) -> str:
    suffix = Path(path).suffix.lower()
    if suffix in IMAGE_SUFFIXES:
        return "image"
    if suffix in AUDIO_SUFFIXES:
        return "audio"
    if suffix in VIDEO_SUFFIXES:
        return "video"
    return "unknown"


def _project_ref(project_id: str, directory: str | None = None) -> dict[str, Any]:
    ref: dict[str, Any] = {"project_id": project_id}
    if directory:
        ref["directory"] = directory
    return ref


class MCPRuntime:
    def __init__(self, config: Config, core: Any, *, profile: str | None = None) -> None:
        import agent_tools

        self.config = config
        self.core = core
        self.profile = normalize_profile(profile or os.environ.get("CINEO_MCP_PROFILE"))
        self.schemas = agent_tools.schemas_for(core)
        self.specs = build_catalog(agent_tools.ROUTE_TOOLS, self.schemas, profile=self.profile)
        self.by_wire = {spec.wire: spec for spec in self.specs}
        self.by_upstream = {spec.upstream: spec for spec in self.specs}
        self.handlers = agent_tools.handlers_for(core)
        self.composites = self._composite_specs()
        self.server = Server(
            "cineo",
            version=VERSION,
            title="Cineo",
            description="Local film workstation: projects, script, image, video, media, cut and delivery.",
            instructions=INSTRUCTIONS,
            on_list_tools=self._list_tools,
            on_call_tool=self._call_tool,
            on_list_resources=self._list_resources,
            on_list_resource_templates=self._list_resource_templates,
            on_read_resource=self._read_resource,
        )
        self.mount = MCPMount(self.server)
        self._started = False
        self._start_error: str | None = None

    # -- lifecycle ---------------------------------------------------------
    async def start(self) -> None:
        try:
            await self.mount.start()
            self._started = True
            self._start_error = None
        except Exception as exc:  # noqa: BLE001 - the rest of the service still serves
            self._started = False
            self._start_error = f"{type(exc).__name__}: {exc}"
            log.exception("MCP failed to start")

    async def stop(self) -> None:
        await self.mount.stop()
        self._started = False

    def health(self) -> dict[str, Any]:
        return {
            "enabled": bool(self._started and self.mount.running),
            "profile": self.profile,
            "tools": len(self.specs) + len(self.composites),
            "route_tools": len(self.specs),
            "composites": len(self.composites),
            "endpoint": "/mcp",
            "error": self._start_error,
        }

    def capabilities(self) -> dict[str, Any]:
        return {
            "server": "cineo",
            "version": VERSION,
            "upstream": {"version": UPSTREAM_VERSION, "commit": UPSTREAM_COMMIT},
            "profile": self.profile,
            "enabled": bool(self._started and self.mount.running),
            "naming": {
                "wire": "unprefixed (for example projects_list)",
                "opencode": "cineo_<wire> (for example cineo_projects_list)",
            },
            "tools": {
                "total": len(self.specs) + len(self.composites),
                "route_tools": len(self.specs),
                "composites": [item["name"] for item in self.composites],
                "core_profile": len(CORE_TOOLS),
            },
            "resources": [item["uri"] for item in self._static_resources()],
            "resource_templates": [item["uriTemplate"] for item in self._resource_templates()],
            "endpoint": "/mcp",
        }

    # -- tool definitions --------------------------------------------------
    def _tool_objects(self) -> list[types.Tool]:
        tools = [
            types.Tool(
                name=spec.wire,
                title=spec.title,
                description=spec.description,
                inputSchema=spec.input_schema,
                annotations=types.ToolAnnotations(**spec.annotations),
                _meta={"cineo": {"upstream": spec.upstream, "group": spec.group,
                                 "opencode_name": spec.opencode_name}},
            )
            for spec in self.specs
        ]
        for item in self.composites:
            tools.append(
                types.Tool(
                    name=item["name"],
                    title=item["title"],
                    description=item["description"],
                    inputSchema=item["inputSchema"],
                    annotations=types.ToolAnnotations(**item["annotations"]),
                    _meta={"cineo": {"group": "composite", "opencode_name": TOOL_NAME_PREFIX + item["name"]}},
                )
            )
        return tools

    async def _list_tools(self, ctx: Any, params: Any) -> types.ListToolsResult:
        return types.ListToolsResult(tools=self._tool_objects())

    async def _call_tool(self, ctx: Any, params: Any) -> types.CallToolResult:
        name = getattr(params, "name", "")
        arguments = getattr(params, "arguments", None) or {}
        try:
            result = await self.call(name, arguments)
        except Exception as exc:  # noqa: BLE001 - a tool never crashes the transport
            log.exception("tool %s failed", name)
            result = _error("tool_failed", f"{type(exc).__name__}: {exc}")
        text = _dumps(result)
        if len(text) > MAX_TOOL_TEXT:
            result = _error(
                "response_too_large",
                f"The answer was {len(text)} characters. Ask for a narrower page or detail.",
            )
            text = _dumps(result)
        return types.CallToolResult(
            content=[types.TextContent(type="text", text=text)],
            isError=not bool(result.get("ok", False)),
        )

    # -- dispatch ----------------------------------------------------------
    async def call(self, name: str, arguments: dict[str, Any]) -> dict[str, Any]:
        if not isinstance(arguments, dict):
            return _error("invalid_arguments", "Tool arguments must be an object")
        wire = safe_tool_key(name)
        if wire in self.by_wire:
            return await self._call_upstream(self.by_wire[wire].upstream, arguments)
        for item in self.composites:
            if wire == item["name"]:
                return await item["handler"](arguments)
        return _error("unknown_tool", f"No Cineo tool named {name!r}")

    async def _call_upstream(self, upstream: str, arguments: dict[str, Any]) -> dict[str, Any]:
        handler = self.handlers.get(upstream)
        if handler is None:
            return _error("tool_unavailable", f"{upstream} is not in this profile")
        try:
            raw = await handler(arguments)
            value = json.loads(raw)
        except Exception as exc:  # noqa: BLE001 - route failures become one tool error
            return _error("tool_failed", f"{type(exc).__name__}: {exc}")
        if not isinstance(value, dict):
            return _error("tool_failed", "The route did not answer a JSON object")
        return value

    def _ok(self, data: Any) -> bool:
        return isinstance(data, dict) and bool(data.get("ok", False))

    # -- composites --------------------------------------------------------
    def _composite_specs(self) -> list[dict[str, Any]]:
        return [
            {
                "name": "brief", "title": "Project Brief",
                "description": "Read project state, script summary, open jobs and recent media in one call.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "project_id": {"type": "string", "pattern": r"^prj_[0-9a-f]{32}$"},
                        "directory": {"type": ["string", "null"]},
                        "job_limit": {"type": "integer", "minimum": 1, "maximum": 100, "default": 20},
                        "media_limit": {"type": "integer", "minimum": 1, "maximum": 100, "default": 12},
                    },
                    "required": ["project_id"],
                    "additionalProperties": False,
                },
                "annotations": {"readOnlyHint": True, "destructiveHint": False,
                                "idempotentHint": True, "openWorldHint": False},
                "handler": self._brief,
            },
            {
                "name": "wait", "title": "Wait for Jobs",
                "description": "Bounded wait (max 60 s) for image/video jobs; returns final states or a timeout.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "jobs": {
                            "type": "array", "minItems": 1, "maxItems": 20,
                            "items": {
                                "type": "object",
                                "properties": {
                                    "id": {"type": "string"},
                                    "kind": {"type": "string", "enum": ["image", "video"]},
                                    "owner_scope": {"type": "string"},
                                    "expected_project_id": {"type": ["string", "null"]},
                                },
                                "required": ["id", "kind"],
                                "additionalProperties": False,
                            },
                        },
                        "timeout_ms": {"type": "integer", "minimum": 0, "maximum": 60000, "default": 30000},
                        "poll_ms": {"type": "integer", "minimum": 250, "maximum": 5000, "default": 1000},
                    },
                    "required": ["jobs"],
                    "additionalProperties": False,
                },
                "annotations": {"readOnlyHint": True, "destructiveHint": False,
                                "idempotentHint": True, "openWorldHint": False},
                "handler": self._wait,
            },
            {
                "name": "script_apply", "title": "Apply Script Edits",
                "description": "Write several scene edits in one call; stops on the first conflict.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "project_id": {"type": "string", "pattern": r"^prj_[0-9a-f]{32}$"},
                        "expected_revision": {"type": "integer", "minimum": 0},
                        "edits": {
                            "type": "array", "minItems": 1, "maxItems": 50,
                            "items": {
                                "type": "object",
                                "properties": {
                                    "scene": {"type": "string"},
                                    "text": {"type": ["string", "null"]},
                                    "synopsis": {"type": ["string", "null"]},
                                    "shots": {"type": ["array", "null"], "items": {"type": "string"}},
                                },
                                "required": ["scene"],
                                "additionalProperties": False,
                            },
                        },
                    },
                    "required": ["project_id", "edits"],
                    "additionalProperties": False,
                },
                "annotations": {"readOnlyHint": False, "destructiveHint": True,
                                "idempotentHint": False, "openWorldHint": False},
                "handler": self._script_apply,
            },
            {
                "name": "media_import", "title": "Import Media",
                "description": "Import a picture, clip or sound from an approved root into the project.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "project_id": {"type": "string", "pattern": r"^prj_[0-9a-f]{32}$"},
                        "path": {"type": "string", "minLength": 1},
                        "kind": {"type": "string", "enum": ["auto", "image", "video", "audio"], "default": "auto"},
                        "approved_roots": {"type": "array", "items": {"type": "string"}, "default": []},
                        "operation_id": {"type": "string"},
                    },
                    "required": ["project_id", "path"],
                    "additionalProperties": False,
                },
                "annotations": {"readOnlyHint": False, "destructiveHint": False,
                                "idempotentHint": False, "openWorldHint": False},
                "handler": self._media_import,
            },
            {
                "name": "export", "title": "Export Cut",
                "description": "Check and export the cut; optionally wait up to 60 s for the package.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "project_id": {"type": "string", "pattern": r"^prj_[0-9a-f]{32}$"},
                        "kind": {"type": "string", "enum": ["film", "fcpxml", "fcp7", "edl", "otio"], "default": "film"},
                        "quality": {"type": "string", "default": "review"},
                        "timeline_id": {"type": ["string", "null"]},
                        "range": {"type": ["object", "null"]},
                        "folder": {"type": ["string", "null"]},
                        "document": {"type": ["object", "null"]},
                        "sources": {"type": ["object", "null"]},
                        "music": {"type": ["object", "null"]},
                        "subtitles": {"type": "string", "enum": ["files", "burn", "off"], "default": "files"},
                        "wait_ms": {"type": "integer", "minimum": 0, "maximum": 60000, "default": 20000},
                    },
                    "required": ["project_id"],
                    "additionalProperties": False,
                },
                "annotations": {"readOnlyHint": False, "destructiveHint": False,
                                "idempotentHint": False, "openWorldHint": False},
                "handler": self._export,
            },
            {
                "name": "artifact_path", "title": "Resolve Artifact Path",
                "description": "SENSITIVE: resolve a finished export or local media to its path on this machine.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "job_id": {"type": "string"},
                        "project_id": {"type": "string", "pattern": r"^prj_[0-9a-f]{32}$"},
                        "item_id": {"type": "string"},
                        "path": {"type": "string"},
                    },
                    "additionalProperties": False,
                },
                "annotations": {"readOnlyHint": True, "destructiveHint": False,
                                "idempotentHint": True, "openWorldHint": False},
                "handler": self._artifact_path,
            },
            {
                "name": "help", "title": "Cineo Help",
                "description": "Read the full documentation for a tool, composite or resource.",
                "inputSchema": {
                    "type": "object",
                    "properties": {"name": {"type": ["string", "null"]}},
                    "additionalProperties": False,
                },
                "annotations": {"readOnlyHint": True, "destructiveHint": False,
                                "idempotentHint": True, "openWorldHint": False},
                "handler": self._help,
            },
        ]

    async def _brief(self, args: dict[str, Any]) -> dict[str, Any]:
        project_id = args.get("project_id")
        if not isinstance(project_id, str):
            return _error("invalid_arguments", "project_id is required")
        directory = args.get("directory")
        ref = _project_ref(project_id, directory if isinstance(directory, str) else None)
        limit = int(args.get("job_limit", 20) or 20)
        media_limit = int(args.get("media_limit", 12) or 12)
        scope = f"film_owner:{project_id}"
        calls = await asyncio.gather(
            self._call_upstream("continuo_project_state", {"project_ref": ref}),
            self._call_upstream("continuo_script_read", {"project_ref": ref, "view": "structured"}),
            self._call_upstream("continuo_jobs_list", {
                "schema": "studio.jobs-list/1", "owner_scope": scope, "limit": max(1, min(limit, 100)),
            }),
            self._call_upstream("continuo_media_feed", {
                "schema": "studio.media-feed/1", "owner_scope": scope, "limit": max(1, min(media_limit, 100)),
            }),
        )
        state, script, jobs, media = calls
        errors = {}
        for label, answer in (("project", state), ("script", script), ("jobs", jobs), ("media", media)):
            if not self._ok(answer):
                errors[label] = answer.get("error") if isinstance(answer, dict) else answer
        script_data = script.get("data") if isinstance(script, dict) else None
        if isinstance(script_data, dict):
            script_state = script_data.get("state") if isinstance(script_data.get("state"), dict) else {}
            scenes = script_state.get("scenes") if isinstance(script_state.get("scenes"), dict) else {}
            items = []
            for scene_id, scene in list(scenes.items())[:20]:
                if not isinstance(scene, dict):
                    continue
                text = scene.get("text") if isinstance(scene.get("text"), str) else ""
                heading = text.splitlines()[0].strip() if text else ""
                items.append({
                    "id": scene_id,
                    "heading": heading,
                    "synopsis": scene.get("synopsis"),
                    "revision": scene.get("revision"),
                })
            script_data = {
                "revision": script_data.get("revision"),
                "scene_count": len(scenes),
                "scenes": items,
                "truncated": len(scenes) > len(items),
                "title_page": script_state.get("title_page"),
            }
        result = {
            "ok": True,
            "project_id": project_id,
            "project": state.get("data") if isinstance(state, dict) else None,
            "script": script_data,
            "jobs": jobs.get("data") if isinstance(jobs, dict) else None,
            "media": media.get("data") if isinstance(media, dict) else None,
        }
        if errors:
            result["errors"] = errors
        return result

    async def _wait(self, args: dict[str, Any]) -> dict[str, Any]:
        jobs = args.get("jobs")
        if not isinstance(jobs, list) or not jobs:
            return _error("invalid_arguments", "jobs must be a non-empty array")
        timeout_ms = int(args.get("timeout_ms", DEFAULT_WAIT_MS) or DEFAULT_WAIT_MS)
        timeout_ms = max(0, min(timeout_ms, MAX_WAIT_MS))
        poll_ms = max(250, min(int(args.get("poll_ms", 1000) or 1000), 5000))
        deadline = time.monotonic() + timeout_ms / 1000.0
        latest: dict[str, Any] = {}
        pending: dict[str, dict[str, Any]] = {}
        for item in jobs:
            if not isinstance(item, dict) or not isinstance(item.get("id"), str):
                return _error("invalid_arguments", "each job needs an id")
            job_id = item["id"]
            kind = item.get("kind") or ("image" if job_id.startswith("imgjob_") else "video")
            pending[job_id] = {"id": job_id, "kind": kind, "owner_scope": item.get("owner_scope"),
                               "expected_project_id": item.get("expected_project_id")}
        while True:
            for job_id, item in list(pending.items()):
                if item["kind"] == "image":
                    scope = item.get("owner_scope")
                    if not scope and isinstance(item.get("expected_project_id"), str):
                        scope = f"film_owner:{item['expected_project_id']}"
                    if not scope:
                        latest[job_id] = _error("invalid_arguments", "image jobs need owner_scope")
                        pending.pop(job_id, None)
                        continue
                    answer = await self._call_upstream("continuo_image_poll", {
                        "schema": "studio.image-producer-operation/1",
                        "kind": "image_producer_status",
                        "owner_scope": scope,
                        "image_producer_job_id": job_id,
                    })
                else:
                    answer = await self._call_upstream("continuo_video_poll", {
                        "id": job_id,
                        "expected_project_id": item.get("expected_project_id"),
                    })
                latest[job_id] = answer
                state = _job_state(answer)
                if state in FINAL_STATES:
                    pending.pop(job_id, None)
            if not pending or time.monotonic() >= deadline:
                break
            await asyncio.sleep(min(poll_ms / 1000.0, max(0.0, deadline - time.monotonic())))
        return {
            "ok": True,
            "timed_out": bool(pending),
            "waited_ms": timeout_ms,
            "pending": sorted(pending),
            "results": latest,
            "message": "Call wait again for pending jobs." if pending else None,
        }

    async def _script_apply(self, args: dict[str, Any]) -> dict[str, Any]:
        project_id = args.get("project_id")
        edits = args.get("edits")
        if not isinstance(project_id, str) or not isinstance(edits, list):
            return _error("invalid_arguments", "project_id and edits are required")
        ref = _project_ref(project_id)
        revision = args.get("expected_revision")
        if not isinstance(revision, int):
            read = await self._call_upstream("continuo_script_read", {"project_ref": ref, "view": "structured"})
            data = read.get("data") if isinstance(read, dict) else None
            revision = data.get("revision") if isinstance(data, dict) else None
        if not isinstance(revision, int):
            return _error("script_unavailable", "Could not read the script revision")
        applied = []
        for index, edit in enumerate(edits):
            if not isinstance(edit, dict) or not isinstance(edit.get("scene"), str):
                return {**_error("invalid_arguments", f"edit {index} needs a scene"), "applied": applied}
            payload = {
                "project_ref": ref,
                "expected_revision": revision,
                "scene": edit["scene"],
                "by": "hermes",
            }
            for key in ("text", "synopsis", "shots"):
                if key in edit:
                    payload[key] = edit[key]
            answer = await self._call_upstream("continuo_script_scene_write", payload)
            if not self._ok(answer):
                return {
                    "ok": False,
                    "applied": applied,
                    "failed_edit": index,
                    "revision": revision,
                    "error": answer.get("error") if isinstance(answer, dict) else answer,
                }
            data = answer.get("data")
            if isinstance(data, dict) and isinstance(data.get("revision"), int):
                revision = data["revision"]
            else:
                revision += 1
            applied.append({"scene": edit["scene"], "revision": revision})
        return {"ok": True, "applied": applied, "revision": revision}

    async def _media_import(self, args: dict[str, Any]) -> dict[str, Any]:
        project_id = args.get("project_id")
        path = args.get("path")
        if not isinstance(project_id, str) or not isinstance(path, str) or not path:
            return _error("invalid_arguments", "project_id and path are required")
        kind = args.get("kind") or "auto"
        if kind == "auto":
            kind = _suffix_kind(path)
        ref = _project_ref(project_id)
        roots = args.get("approved_roots") if isinstance(args.get("approved_roots"), list) else []
        if kind == "image":
            operation_id = args.get("operation_id")
            if not isinstance(operation_id, str) or not re.fullmatch(r"imgop_[0-9a-f]{32}", operation_id):
                operation_id = "imgop_" + uuid.uuid4().hex
            answer = await self._call_upstream("continuo_image_import", {
                "schema": "studio.image-import-request/1",
                "owner_scope": f"film_owner:{project_id}",
                "operation_id": operation_id,
                "path": path,
                "approved_roots": roots,
                "project_ref": ref,
            })
        elif kind == "video":
            answer = await self._call_upstream("continuo_timeline_footage_add", {
                "project_ref": ref, "paths": [path],
            })
        elif kind == "audio":
            answer = await self._call_upstream("continuo_timeline_audio_add", {
                "project_ref": ref, "paths": [path],
            })
        else:
            return _error("unsupported_media_kind", f"Cannot import {path!r} as {kind!r}")
        if isinstance(answer, dict):
            answer = {**answer, "kind": kind}
        return answer

    async def _export(self, args: dict[str, Any]) -> dict[str, Any]:
        project_id = args.get("project_id")
        if not isinstance(project_id, str):
            return _error("invalid_arguments", "project_id is required")
        ref = _project_ref(project_id)
        document = args.get("document")
        if not isinstance(document, dict):
            read = await self._call_upstream("continuo_timeline_read", {
                "project_ref": ref, "detail": "full",
            })
            if not self._ok(read):
                return read
            data = read.get("data") if isinstance(read, dict) else None
            if isinstance(data, dict):
                document = data.get("state") or data.get("document") or data
            if not isinstance(document, dict):
                return _error("timeline_unavailable", "Could not read the timeline document")
        common = {"project_ref": ref, "document": document}
        for key in ("timeline_id", "range", "sources", "music"):
            if args.get(key) is not None:
                common[key] = args[key]
        check = await self._call_upstream("continuo_timeline_export_check", common)
        if not self._ok(check):
            return check
        kind = args.get("kind") or "film"
        quality = args.get("quality") or "review"
        wait_ms = int(args.get("wait_ms", 20_000) or 0)
        wait_ms = max(0, min(wait_ms, 20_000))
        payload = {
            "schema": "studio.timeline-export-request/1",
            "project_ref": ref,
            "kind": kind,
            "document": document,
            "quality": quality,
            "subtitles": args.get("subtitles") or "files",
            "wait_ms": wait_ms,
        }
        for key in ("timeline_id", "range", "folder", "sources", "music"):
            if args.get(key) is not None:
                payload[key] = args[key]
        start = await self._call_upstream("continuo_timeline_export", payload)
        if not self._ok(start):
            return start
        job_id = _find_job_id(start.get("data")) if isinstance(start, dict) else None
        if not job_id:
            return start
        deadline = time.monotonic() + wait_ms / 1000.0
        current = start
        while time.monotonic() < deadline:
            state = _job_state(current)
            if state in FINAL_STATES:
                break
            remaining = int(max(0, (deadline - time.monotonic()) * 1000))
            current = await self._call_upstream("continuo_timeline_export_status", {
                "job_id": job_id, "wait_ms": min(20_000, remaining),
            })
        return {
            "ok": True,
            "job_id": job_id,
            "state": _job_state(current),
            "timed_out": _job_state(current) not in FINAL_STATES,
            "result": current.get("data") if isinstance(current, dict) else None,
        }

    async def _artifact_path(self, args: dict[str, Any]) -> dict[str, Any]:
        project_id = args.get("project_id")
        job_id = args.get("job_id")
        if isinstance(job_id, str) and job_id:
            answer = await self._call_upstream("continuo_timeline_export_status", {"job_id": job_id, "wait_ms": 0})
            if not self._ok(answer):
                return answer
            data = answer.get("data")
            folder = _find_key(data, "folder")
            files = _find_key(data, "files")
            resolved = folder
            if isinstance(folder, str) and isinstance(project_id, str):
                project_dir = self._project_directory(project_id)
                if project_dir is not None:
                    candidate = (project_dir / folder).resolve() if not Path(folder).is_absolute() else Path(folder).resolve()
                    try:
                        candidate.relative_to(project_dir.resolve())
                    except ValueError:
                        return _error("artifact_outside_project", "The export folder is outside the project")
                    resolved = str(candidate)
            if isinstance(resolved, str) or isinstance(files, list) or isinstance(files, dict):
                paths = None
                if isinstance(resolved, str) and isinstance(files, dict):
                    base = Path(resolved)
                    paths = {name: str((base / value).resolve()) for name, value in files.items()
                             if isinstance(value, str)}
                return {
                    "ok": True, "sensitive": True, "job_id": job_id,
                    "folder": resolved, "files": files, "paths": paths,
                    "absolute": bool(isinstance(resolved, str) and Path(resolved).is_absolute()),
                }
            return _error("artifact_not_ready", "The export has no folder yet")
        path = args.get("path")
        if isinstance(path, str) and path:
            payload: dict[str, Any] = {"path": path}
            if isinstance(project_id, str):
                payload["project_ref"] = _project_ref(project_id)
            answer = await self._call_upstream("continuo_media_probe", payload)
            if self._ok(answer):
                return {"ok": True, "sensitive": True, "path": str(Path(path).resolve()),
                        "facts": answer.get("data")}
            return answer
        item_id = args.get("item_id")
        if isinstance(project_id, str) and isinstance(item_id, str):
            answer = await self._call_upstream("continuo_media_feed", {
                "schema": "studio.media-feed/1",
                "owner_scope": f"film_owner:{project_id}",
                "limit": 500,
            })
            if not self._ok(answer):
                return answer
            data = answer.get("data")
            items = _find_key(data, "items")
            if isinstance(items, list):
                for item in items:
                    if isinstance(item, dict) and item_id in (item.get("item_id"), item.get("id")):
                        for key in ("path", "file", "source_path"):
                            if isinstance(item.get(key), str):
                                return {"ok": True, "sensitive": True, "path": item[key], "item": item}
                        return _error("path_not_exposed", "The item has no raw path; use media_probe with its approved path")
        return _error("artifact_path_unavailable", "Pass job_id with project_id, path, or project_id with item_id")

    def _project_directory(self, project_id: str) -> Path | None:
        try:
            factory = getattr(self.core, "_recent_project_store_factory", None)
            resolver = getattr(self.core, "_recent_directory", None)
            if callable(factory) and callable(resolver):
                directory = resolver(factory(), project_id)
                if isinstance(directory, str):
                    return Path(directory)
        except Exception:  # noqa: BLE001 - a missing recent record is a plain None
            return None
        return None

    async def _help(self, args: dict[str, Any]) -> dict[str, Any]:
        name = args.get("name")
        if not isinstance(name, str) or not name.strip():
            return {
                "ok": True,
                "server": "cineo",
                "instructions": INSTRUCTIONS,
                "tools": [
                    {"name": spec.wire, "opencode_name": spec.opencode_name,
                     "group": spec.group, "description": spec.description}
                    for spec in self.specs
                ],
                "composites": [
                    {"name": item["name"], "description": item["description"]}
                    for item in self.composites
                ],
                "resources": [item["uri"] for item in self._static_resources()],
            }
        clean = name.strip()
        if clean.startswith("cineo://"):
            return await self._read_resource_payload(clean)
        wire = safe_tool_key(clean)
        spec = self.by_wire.get(wire)
        if spec is None:
            return _error("unknown_tool", f"No Cineo tool named {name!r}")
        return {
            "ok": True,
            "name": spec.wire,
            "opencode_name": spec.opencode_name,
            "upstream": spec.upstream,
            "description": spec.description,
            "full_description": spec.full_description,
            "input_schema": spec.input_schema,
            "annotations": spec.annotations,
            "docs_resource": f"cineo://docs/tools/{spec.wire}",
        }

    # -- resources ---------------------------------------------------------
    def _static_resources(self) -> list[dict[str, Any]]:
        return [
            {"uri": "cineo://capabilities", "name": "Cineo capabilities",
             "description": "Version, profile, tool naming and surface counts.", "mimeType": "application/json"},
            {"uri": "cineo://projects", "name": "Recent projects",
             "description": "The recent-project list.", "mimeType": "application/json"},
            {"uri": "cineo://jobs", "name": "Jobs by project",
             "description": "Open image/video jobs for recent projects.", "mimeType": "application/json"},
            {"uri": "cineo://catalog/tools", "name": "Compact tool catalog",
             "description": "Every exposed tool with its compact description.", "mimeType": "application/json"},
        ]

    def _resource_templates(self) -> list[dict[str, Any]]:
        return [
            {"uriTemplate": "cineo://project/{project_id}/brief", "name": "Project brief",
             "description": "Project state, script, jobs and media.", "mimeType": "application/json"},
            {"uriTemplate": "cineo://project/{project_id}/script", "name": "Project script",
             "description": "The screenplay as Fountain.", "mimeType": "text/plain"},
            {"uriTemplate": "cineo://project/{project_id}/timeline", "name": "Project timeline",
             "description": "The cut summary.", "mimeType": "application/json"},
            {"uriTemplate": "cineo://media/{ref}", "name": "Media item",
             "description": "Media facts or a local path for one reference.", "mimeType": "application/json"},
            {"uriTemplate": "cineo://docs/tools/{name}", "name": "Tool documentation",
             "description": "The full upstream description of one tool.", "mimeType": "application/json"},
            {"uriTemplate": "cineo://skills/{name}", "name": "Cineo skill",
             "description": "A bundled skill markdown file.", "mimeType": "text/markdown"},
        ]

    async def _list_resources(self, ctx: Any, params: Any) -> types.ListResourcesResult:
        return types.ListResourcesResult(resources=[
            types.Resource(uri=item["uri"], name=item["name"], description=item.get("description"),
                           mimeType=item.get("mimeType"))
            for item in self._static_resources()
        ])

    async def _list_resource_templates(self, ctx: Any, params: Any) -> types.ListResourceTemplatesResult:
        return types.ListResourceTemplatesResult(resourceTemplates=[
            types.ResourceTemplate(uriTemplate=item["uriTemplate"], name=item["name"],
                                   description=item.get("description"), mimeType=item.get("mimeType"))
            for item in self._resource_templates()
        ])

    async def _read_resource(self, ctx: Any, params: Any) -> types.ReadResourceResult:
        uri = getattr(params, "uri", "")
        payload = await self._read_resource_payload(uri)
        text = _dumps(payload)
        return types.ReadResourceResult(contents=[
            types.TextResourceContents(uri=uri, mimeType="application/json", text=text)
        ])

    async def _read_resource_payload(self, uri: str) -> dict[str, Any]:
        if uri == "cineo://capabilities":
            return {"ok": True, "capabilities": self.capabilities()}
        if uri == "cineo://catalog/tools":
            return {"ok": True, "tools": [
                {"name": spec.wire, "opencode_name": spec.opencode_name, "group": spec.group,
                 "description": spec.description, "annotations": spec.annotations}
                for spec in self.specs
            ], "composites": [{"name": item["name"], "description": item["description"]}
                              for item in self.composites]}
        if uri == "cineo://projects":
            return await self._call_upstream("continuo_projects_list", {})
        if uri == "cineo://jobs":
            projects = await self._call_upstream("continuo_projects_list", {})
            data = projects.get("data") if isinstance(projects, dict) else None
            entries = data.get("projects") if isinstance(data, dict) else None
            scopes = []
            for entry in (entries or [])[:3]:
                if isinstance(entry, dict) and entry.get("available") is not False and isinstance(entry.get("project_id"), str):
                    pid = entry["project_id"]
                    jobs = await self._call_upstream("continuo_jobs_list", {
                        "schema": "studio.jobs-list/1", "owner_scope": f"film_owner:{pid}", "limit": 20,
                    })
                    scopes.append({"project_id": pid, "jobs": jobs.get("data") if isinstance(jobs, dict) else None})
            return {"ok": True, "projects": scopes}
        if uri.startswith("cineo://project/"):
            rest = uri[len("cineo://project/"):]
            parts = rest.split("/")
            if len(parts) == 2 and re.fullmatch(r"prj_[0-9a-f]{32}", parts[0]):
                project_id, view = parts
                ref = _project_ref(project_id)
                if view == "brief":
                    return await self._brief({"project_id": project_id})
                if view == "script":
                    answer = await self._call_upstream("continuo_script_read", {
                        "project_ref": ref, "view": "fountain",
                    })
                    return answer
                if view == "timeline":
                    return await self._call_upstream("continuo_timeline_read", {
                        "project_ref": ref, "detail": "summary",
                    })
        if uri.startswith("cineo://docs/tools/"):
            wire = safe_tool_key(unquote(uri[len("cineo://docs/tools/"):]))
            spec = self.by_wire.get(wire)
            if spec is None:
                return _error("unknown_tool", f"No Cineo tool named {wire!r}")
            return {
                "ok": True,
                "name": spec.wire,
                "opencode_name": spec.opencode_name,
                "upstream": spec.upstream,
                "description": spec.full_description,
                "compact_description": spec.description,
                "input_schema": spec.input_schema,
                "annotations": spec.annotations,
            }
        if uri.startswith("cineo://skills/"):
            name = unquote(uri[len("cineo://skills/"):]).strip("/")
            if not re.fullmatch(r"[A-Za-z0-9_-]{1,80}", name):
                return _error("invalid_resource", "Invalid skill name")
            root = Path(__file__).resolve().parents[2] / "core" / "skills"
            path = root / name / "SKILL.md"
            try:
                text = path.read_text(encoding="utf-8")
            except OSError:
                return _error("skill_not_found", f"No bundled skill named {name!r}")
            return {"ok": True, "name": name, "path": str(path), "text": text}
        if uri.startswith("cineo://media/"):
            ref = unquote(uri[len("cineo://media/"):])
            if ref.startswith("/") or re.match(r"^[A-Za-z]:[\\/]", ref):
                answer = await self._call_upstream("continuo_media_probe", {"path": ref})
                if isinstance(answer, dict):
                    answer = {**answer, "sensitive": True, "path": ref}
                return answer
            return {
                "ok": True,
                "ref": ref,
                "note": "Pass this ref to media_feed/media_marks; use artifact_path for a local path.",
            }
        return _error("unknown_resource", f"No Cineo resource {uri!r}")


class MCPMount:
    """A mount whose streamable-HTTP session manager follows the app lifespan."""

    def __init__(self, server: Server[Any]) -> None:
        self.server = server
        self.manager: StreamableHTTPSessionManager | None = None
        self._cm: Any = None

    @property
    def running(self) -> bool:
        return self.manager is not None

    async def start(self) -> None:
        if self.manager is not None:
            return
        manager = StreamableHTTPSessionManager(
            app=self.server,
            stateless=True,
            json_response=False,
            max_request_body_size=16 * 1024 * 1024,
            max_sessions=100,
        )
        cm = manager.run()
        await cm.__aenter__()
        self.manager = manager
        self._cm = cm

    async def stop(self) -> None:
        cm, self._cm = self._cm, None
        self.manager = None
        if cm is not None:
            with contextlib.suppress(Exception):
                await cm.__aexit__(None, None, None)

    async def __call__(self, scope: Any, receive: Any, send: Any) -> None:
        manager = self.manager
        if manager is None:
            body = _dumps(_error("mcp_unavailable", "The MCP server is not running")).encode("utf-8")
            await send({
                "type": "http.response.start", "status": 503,
                "headers": [(b"content-type", b"application/json"),
                            (b"content-length", str(len(body)).encode("ascii"))],
            })
            await send({"type": "http.response.body", "body": body})
            return
        await manager.handle_request(scope, receive, send)


def create_mcp_runtime(config: Config, core: Any, *, profile: str | None = None) -> MCPRuntime:
    return MCPRuntime(config, core, profile=profile)
