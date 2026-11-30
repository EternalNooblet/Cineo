"""Opaque media refs, image-job bytes, thumbnails, and Range streaming."""

from __future__ import annotations

import base64
import io
import inspect
import mimetypes
import os
import secrets
import threading
from pathlib import Path
from typing import Any, Iterator

from fastapi import Request
from fastapi.responses import FileResponse, Response, StreamingResponse

MEDIA_SUFFIXES = frozenset({
    ".png", ".jpg", ".jpeg", ".webp", ".gif", ".tif", ".tiff",
    ".mp4", ".mov", ".webm", ".mkv", ".m4v", ".avi",
    ".wav", ".mp3", ".flac", ".opus", ".ogg", ".m4a", ".aac",
})
VIDEO_SUFFIXES = frozenset({".mp4", ".mov", ".webm", ".mkv", ".m4v", ".avi"})
IMAGE_SUFFIXES = frozenset({".png", ".jpg", ".jpeg", ".webp", ".gif", ".tif", ".tiff"})
AUDIO_SUFFIXES = frozenset({".wav", ".mp3", ".flac", ".opus", ".ogg", ".m4a", ".aac"})
CHUNK = 256 * 1024


class MediaRefs:
    def __init__(self, max_entries: int = 5000) -> None:
        self._lock = threading.Lock()
        self._items: dict[str, dict[str, Any]] = {}
        self._max = max_entries

    def put(self, entry: dict[str, Any]) -> str:
        ref = secrets.token_urlsafe(18)
        with self._lock:
            if len(self._items) >= self._max:
                for key in list(self._items)[: max(1, self._max // 10)]:
                    self._items.pop(key, None)
            self._items[ref] = dict(entry)
        return ref

    def get(self, ref: str) -> dict[str, Any] | None:
        if not isinstance(ref, str) or not ref:
            return None
        with self._lock:
            item = self._items.get(ref)
            return dict(item) if item else None


def _roots_from_state(data: dict[str, Any]) -> list[str]:
    values: list[str] = []
    for key in ("project_folder", "output_folder"):
        value = data.get(key)
        if isinstance(value, str) and os.path.isdir(value):
            values.append(value)
    approved = data.get("approved_roots")
    if isinstance(approved, list):
        for value in approved:
            if isinstance(value, str) and os.path.isdir(value):
                values.append(value)
    unique: list[str] = []
    for value in sorted({str(Path(item).resolve()) for item in values}, key=len):
        if any(value == old or value.startswith(old + os.sep) for old in unique):
            continue
        unique.append(value)
    return unique


async def _take_path(core: Any, item_id: str, project_id: str) -> Path | None:
    try:
        record = core._shoot_take(item_id, project_id)
        if inspect.isawaitable(record):
            record = await record
        for key in ("published_path", "path", "file"):
            value = getattr(record, key, None)
            if isinstance(value, str) and Path(value).is_file():
                return Path(value)
    except Exception:  # noqa: BLE001 - a missing take has no file
        return None
    return None


async def enrich_feed(core: Any, mcp: Any, refs: MediaRefs, project_id: str, *,
                      limit: int = 200, kind: str = "all") -> dict[str, Any]:
    state = await mcp.call("project_state", {"project_ref": {"project_id": project_id}})
    if not isinstance(state, dict) or not state.get("ok"):
        return {"ok": False, "error": state.get("error") if isinstance(state, dict) else "project_unavailable"}
    state_data = state.get("data")
    roots = _roots_from_state(state_data) if isinstance(state_data, dict) else []
    scope = f"film_owner:{project_id}"
    feed = await mcp.call("media_feed", {
        "schema": "studio.media-feed/1",
        "owner_scope": scope,
        "limit": max(1, min(int(limit), 500)),
        "kind": kind if kind in ("all", "image", "video", "audio") else "all",
    })
    if not isinstance(feed, dict) or not feed.get("ok"):
        return {"ok": False, "error": feed.get("error") if isinstance(feed, dict) else "media_unavailable"}
    data = feed.get("data")
    items = list(data.get("items") or []) if isinstance(data, dict) else []
    enriched = []
    for item in items:
        if not isinstance(item, dict):
            continue
        entry = dict(item)
        item_id = item.get("item_id")
        item_kind = str(item.get("kind") or "image")
        ref = None
        if isinstance(item_id, str) and item_kind == "image":
            ref = refs.put({"kind": "image_job", "job_id": item_id, "owner_scope": scope})
            entry["name"] = item.get("label") or item_id
        elif isinstance(item_id, str) and item_kind in ("video", "audio"):
            path = await _take_path(core, item_id, project_id)
            if path is not None:
                ref = refs.put({"kind": "file", "path": str(path), "media_kind": item_kind, "roots": roots})
                entry["name"] = path.name
        if ref is not None:
            entry["stream_ref"] = ref
            entry["thumb_ref"] = ref
            entry["stream_url"] = f"/media/stream?ref={ref}"
            entry["thumb_url"] = f"/media/thumb?ref={ref}"
        enriched.append(entry)
    payload = dict(data) if isinstance(data, dict) else {}
    payload["items"] = enriched
    payload["project_id"] = project_id
    return {"ok": True, "data": payload}


async def _image_job(core: Any, entry: dict[str, Any]) -> tuple[bytes, str] | None:
    try:
        request = core.ImageProducerPictureRequest(
            schema="studio.image-producer-operation/1",
            kind="image_producer_picture",
            owner_scope=entry["owner_scope"],
            image_producer_job_id=entry["job_id"],
        )
        result = core.image_producer_picture(request)
        if inspect.isawaitable(result):
            result = await result
        if not isinstance(result, dict) or not isinstance(result.get("data_base64"), str):
            return None
        return base64.b64decode(result["data_base64"]), str(result.get("mime_type") or "image/png")
    except Exception:  # noqa: BLE001 - unknown/closed job
        return None


def _content_type(path: Path) -> str:
    guessed, _ = mimetypes.guess_type(str(path))
    return guessed or "application/octet-stream"


def _parse_range(value: str, size: int) -> tuple[int, int] | None:
    if not value.startswith("bytes="):
        return None
    spec = value[6:].strip().split(",", 1)[0]
    start_text, _, end_text = spec.partition("-")
    try:
        if start_text == "":
            length = int(end_text)
            if length <= 0:
                return None
            return max(0, size - length), size - 1
        start = int(start_text)
        end = int(end_text) if end_text else size - 1
    except ValueError:
        return None
    if start < 0 or start >= size or end < start:
        return None
    return start, min(end, size - 1)


def _file_chunks(path: Path, start: int, length: int) -> Iterator[bytes]:
    with path.open("rb") as handle:
        handle.seek(start)
        remaining = length
        while remaining > 0:
            chunk = handle.read(min(CHUNK, remaining))
            if not chunk:
                break
            remaining -= len(chunk)
            yield chunk


async def stream_media(core: Any, refs: MediaRefs, request: Request, ref: str) -> Response:
    entry = refs.get(ref)
    if entry is None:
        return _plain_error(404, "media_not_found", "That media reference is not available")
    if entry.get("kind") == "image_job":
        found = await _image_job(core, entry)
        if found is None:
            return _plain_error(404, "media_not_found", "That picture is not available")
        body, mime = found
        headers = {"Content-Type": mime, "Content-Length": str(len(body)),
                   "Accept-Ranges": "none", "Cache-Control": "private, max-age=300"}
        if request.method == "HEAD":
            return Response(status_code=200, headers=headers)
        return Response(content=body, status_code=200, headers=headers)
    path = Path(entry.get("path", ""))
    if path.suffix.lower() not in MEDIA_SUFFIXES or not path.is_file():
        return _plain_error(404, "media_not_found", "That media reference is not available")
    try:
        size = path.stat().st_size
    except OSError:
        return _plain_error(404, "media_not_found", "That media reference is not available")
    content_type = _content_type(path)
    range_header = request.headers.get("range")
    if range_header:
        span = _parse_range(range_header, size)
        if span is None:
            return Response(status_code=416, headers={"Content-Range": f"bytes */{size}"})
        start, end = span
        length = end - start + 1
        headers = {
            "Content-Type": content_type,
            "Content-Length": str(length),
            "Content-Range": f"bytes {start}-{end}/{size}",
            "Accept-Ranges": "bytes",
            "Cache-Control": "private, max-age=60",
        }
        if request.method == "HEAD":
            return Response(status_code=206, headers=headers)
        return StreamingResponse(_file_chunks(path, start, length), status_code=206, headers=headers)
    headers = {
        "Content-Type": content_type,
        "Content-Length": str(size),
        "Accept-Ranges": "bytes",
        "Cache-Control": "private, max-age=60",
    }
    if request.method == "HEAD":
        return Response(status_code=200, headers=headers)
    return StreamingResponse(_file_chunks(path, 0, size), status_code=200, headers=headers)


async def thumb_media(core: Any, refs: MediaRefs, ref: str) -> Response:
    entry = refs.get(ref)
    if entry is None:
        return _plain_error(404, "media_not_found", "That thumbnail is not available")
    if entry.get("kind") == "image_job":
        found = await _image_job(core, entry)
        if found is None:
            return _plain_error(404, "media_not_found", "That thumbnail is not available")
        body, _mime = found
        try:
            from PIL import Image

            image = Image.open(io.BytesIO(body))
            image.thumbnail((480, 480))
            if image.mode not in ("RGB", "L"):
                image = image.convert("RGB")
            output = io.BytesIO()
            image.save(output, format="JPEG", quality=82)
            body = output.getvalue()
        except Exception:  # noqa: BLE001 - serve the original picture
            pass
        return Response(content=body, media_type="image/jpeg", headers={"Cache-Control": "private, max-age=300"})
    path = Path(entry.get("path", ""))
    if not path.is_file():
        return _plain_error(404, "media_not_found", "That thumbnail is not available")
    kind = entry.get("media_kind")
    roots = entry.get("roots") or []
    if kind in ("image", "video", "audio"):
        try:
            request = core.MediaThumbRequest(path=str(path), approved_roots=list(roots))
            response = core.media_thumb(request)
            if inspect.isawaitable(response):
                response = await response
            if getattr(response, "status_code", 500) == 200:
                response.headers["Cache-Control"] = "private, max-age=300"
                return response
        except Exception:  # noqa: BLE001 - fall through to the original picture
            pass
    if kind == "image" or path.suffix.lower() in IMAGE_SUFFIXES:
        return FileResponse(path, media_type=_content_type(path), headers={"Cache-Control": "private, max-age=300"})
    return _plain_error(404, "media_not_found", "That thumbnail is not available")


def _plain_error(status: int, code: str, message: str) -> Response:
    return Response(
        content=f'{{"error":{{"code":"{code}","message":"{message}"}}}}',
        status_code=status,
        media_type="application/json",
    )
