"""Local Wan 2.2 TI2V 5B adapter over ComfyUI.

This is a Cineo host-level target, not the H3 route: the core's versioned
``/submit`` path is pinned to the MiniMax H3 manifest. Wan is silent video.
"""

from __future__ import annotations

import asyncio
import json
import os
import re
import threading
import time
import uuid
from collections.abc import Awaitable, Callable
from pathlib import Path
from typing import Any

import httpx

from .config import Config, atomic_write
from .events import EventBus

STORE_NAME = "wan-jobs.json"
DEFAULT_WIDTH = 640
DEFAULT_HEIGHT = 384
DEFAULT_FRAMES = 33
DEFAULT_STEPS = 10
DEFAULT_CFG = 5.0
DEFAULT_SEED = 42
MAX_FRAMES = 161
MAX_STEPS = 40
JOB_PREFIX = "wan_"


def _now() -> str:
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())


def _safe_text(value: Any, limit: int = 500) -> str | None:
    if not isinstance(value, str) or not value:
        return None
    text = " ".join(value.split())
    return text[:limit]


class WanStore:
    def __init__(self, config: Config) -> None:
        self.path = config.home / STORE_NAME
        self._lock = threading.Lock()

    def _read(self) -> dict[str, Any]:
        try:
            data = json.loads(self.path.read_text(encoding="utf-8"))
        except (OSError, ValueError, UnicodeError):
            return {"jobs": {}}
        return data if isinstance(data, dict) and isinstance(data.get("jobs"), dict) else {"jobs": {}}

    def _write(self, data: dict[str, Any]) -> None:
        atomic_write(self.path, json.dumps(data, ensure_ascii=False, indent=2).encode("utf-8") + b"\n")

    def create(self, project_id: str, params: dict[str, Any]) -> dict[str, Any]:
        job = {
            "id": JOB_PREFIX + uuid.uuid4().hex,
            "project_id": project_id,
            "state": "queued",
            "progress": 0.0,
            "created_at": _now(),
            "updated_at": _now(),
            "prompt": params["prompt"],
            "width": params["width"],
            "height": params["height"],
            "frames": params["frames"],
            "steps": params["steps"],
            "cfg": params["cfg"],
            "seed": params["seed"],
            "provider_job_id": None,
            "media_name": None,
            "duration_seconds": None,
            "reason": None,
        }
        with self._lock:
            data = self._read()
            data["jobs"][job["id"]] = job
            self._write(data)
        return job

    def update(self, job_id: str, **fields: Any) -> dict[str, Any] | None:
        with self._lock:
            data = self._read()
            job = data["jobs"].get(job_id)
            if not isinstance(job, dict):
                return None
            job.update(fields)
            job["updated_at"] = _now()
            self._write(data)
            return dict(job)

    def get(self, job_id: str) -> dict[str, Any] | None:
        with self._lock:
            job = self._read()["jobs"].get(job_id)
            return dict(job) if isinstance(job, dict) else None

    def list(self, project_id: str | None = None, limit: int = 50) -> list[dict[str, Any]]:
        with self._lock:
            jobs = [dict(job) for job in self._read()["jobs"].values() if isinstance(job, dict)]
        if project_id:
            jobs = [job for job in jobs if job.get("project_id") == project_id]
        jobs.sort(key=lambda job: str(job.get("created_at") or ""), reverse=True)
        return jobs[:limit]


class WanService:
    def __init__(
        self,
        config: Config,
        bus: EventBus,
        on_media: Callable[[str, Path], Awaitable[None]] | None = None,
    ) -> None:
        self.config = config
        self.bus = bus
        self.store = WanStore(config)
        self.on_media = on_media
        self.tasks: set[asyncio.Task] = set()

    def create(self, project_id: str, prompt: str, *, width: int = DEFAULT_WIDTH,
               height: int = DEFAULT_HEIGHT, frames: int = DEFAULT_FRAMES,
               steps: int = DEFAULT_STEPS, cfg: float = DEFAULT_CFG,
               seed: int = DEFAULT_SEED) -> dict[str, Any]:
        params = {
            "prompt": " ".join(prompt.split())[:4000],
            "width": max(256, min(1024, int(width) // 16 * 16)),
            "height": max(256, min(1024, int(height) // 16 * 16)),
            "frames": max(17, min(MAX_FRAMES, (int(frames) - 1) // 4 * 4 + 1)),
            "steps": max(4, min(MAX_STEPS, int(steps))),
            "cfg": max(1.0, min(20.0, float(cfg))),
            "seed": max(0, min(2**63 - 1, int(seed))),
        }
        return self.store.create(project_id, params)

    def start(self, job: dict[str, Any], project_folder: Path) -> None:
        task = asyncio.create_task(self._run(job, project_folder))
        self.tasks.add(task)
        task.add_done_callback(self.tasks.discard)

    def _origin(self) -> str:
        value = os.environ.get("FILM_SUITE_COMFY_URL") or self.config.setting("comfy_url") or "http://127.0.0.1:8188"
        if not isinstance(value, str):
            raise ValueError("ComfyUI address is not configured")
        value = value.strip().rstrip("/")
        if not re.match(r"^https?://[^/]+$", value):
            raise ValueError("ComfyUI address is invalid")
        return value

    def _graph(self, job: dict[str, Any], prompt: str) -> dict[str, Any]:
        return {
            "1": {"class_type": "UnetLoaderGGUF", "inputs": {"unet_name": "Wan2.2-TI2V-5B-Q8_0.gguf"}},
            "2": {"class_type": "CLIPLoader", "inputs": {
                "clip_name": "umt5_xxl_fp8_e4m3fn_scaled.safetensors", "type": "wan", "device": "default",
            }},
            "3": {"class_type": "VAELoader", "inputs": {"vae_name": "Wan2.2_VAE.safetensors"}},
            "4": {"class_type": "CLIPTextEncode", "inputs": {"text": prompt, "clip": ["2", 0]}},
            "5": {"class_type": "CLIPTextEncode", "inputs": {
                "text": "blurry, low quality, distorted, watermark", "clip": ["2", 0],
            }},
            "6": {"class_type": "EmptyHunyuanLatentVideo", "inputs": {
                "width": job["width"], "height": job["height"], "length": job["frames"], "batch_size": 1,
            }},
            "7": {"class_type": "ModelSamplingSD3", "inputs": {"model": ["1", 0], "shift": 8.0}},
            "8": {"class_type": "KSampler", "inputs": {
                "model": ["7", 0], "seed": job["seed"], "steps": job["steps"], "cfg": job["cfg"],
                "sampler_name": "euler", "scheduler": "simple", "denoise": 1.0,
                "positive": ["4", 0], "negative": ["5", 0], "latent_image": ["6", 0],
            }},
            "9": {"class_type": "VAEDecode", "inputs": {"samples": ["8", 0], "vae": ["3", 0]}},
            "10": {"class_type": "CreateVideo", "inputs": {"images": ["9", 0], "fps": 24.0}},
            "11": {"class_type": "SaveVideo", "inputs": {
                "video": ["10", 0], "filename_prefix": f"cineo_wan_{job['id']}", "format": "auto",
            }},
        }

    async def _run(self, job: dict[str, Any], project_folder: Path) -> None:
        job_id = job["id"]
        try:
            origin = self._origin()
            async with httpx.AsyncClient(base_url=origin, timeout=httpx.Timeout(30.0, read=120.0)) as client:
                info = await client.get("/object_info/UnetLoaderGGUF")
                info.raise_for_status()
                receipt = await client.post("/prompt", json={
                    "prompt": self._graph(job, job["prompt"]),
                    "client_id": f"cineo-{job_id}",
                })
                if receipt.status_code != 200:
                    self.store.update(job_id, state="failed", reason=f"ComfyUI refused the graph ({receipt.status_code})")
                    self._event(job)
                    return
                prompt_id = receipt.json().get("prompt_id")
                if not isinstance(prompt_id, str):
                    self.store.update(job_id, state="failed", reason="ComfyUI returned no prompt id")
                    self._event(job)
                    return
                self.store.update(job_id, state="running", progress=0.05, provider_job_id=prompt_id)
                self._event(job)
                deadline = time.monotonic() + 1800
                output = None
                while time.monotonic() < deadline:
                    await asyncio.sleep(3)
                    history = await client.get(f"/history/{prompt_id}")
                    history.raise_for_status()
                    item = history.json().get(prompt_id)
                    if not isinstance(item, dict):
                        continue
                    status = item.get("status") if isinstance(item.get("status"), dict) else {}
                    progress = float(status.get("progress") or 0) if isinstance(status.get("progress"), (int, float)) else 0.1
                    self.store.update(job_id, progress=max(0.05, min(0.95, progress)))
                    if status.get("status_str") == "error":
                        reason = None
                        for message in status.get("messages") or []:
                            if isinstance(message, list) and len(message) > 1 and isinstance(message[1], dict):
                                reason = _safe_text(message[1].get("exception_message"))
                        self.store.update(job_id, state="failed", reason=reason or "ComfyUI failed the graph")
                        self._event(job)
                        return
                    if status.get("completed") is True:
                        outputs = item.get("outputs") if isinstance(item.get("outputs"), dict) else {}
                        for node in outputs.values():
                            if not isinstance(node, dict):
                                continue
                            for key in ("images", "gifs", "video"):
                                items = node.get(key)
                                if isinstance(items, list) and items and isinstance(items[0], dict):
                                    output = items[0]
                                    break
                            if output:
                                break
                        if output:
                            break
                if not output:
                    self.store.update(job_id, state="failed", reason="Wan did not finish before the timeout")
                    self._event(job)
                    return
                filename = output.get("filename")
                subfolder = output.get("subfolder") or ""
                if not isinstance(filename, str):
                    self.store.update(job_id, state="failed", reason="Wan returned no video file")
                    self._event(job)
                    return
                response = await client.get("/view", params={
                    "filename": filename, "subfolder": subfolder, "type": "output",
                })
                response.raise_for_status()
                uploads = project_folder / "media" / "uploads"
                uploads.mkdir(parents=True, exist_ok=True)
                target = uploads / f"wan-{job_id}.mp4"
                target.write_bytes(response.content)
                if self.on_media is not None:
                    try:
                        await self.on_media(job["project_id"], target)
                    except Exception:  # noqa: BLE001 - registration never blocks delivery
                        pass
                meta = output.get("metadata") if isinstance(output.get("metadata"), dict) else {}
                self.store.update(
                    job_id, state="published", progress=1.0, media_name=target.name,
                    duration_seconds=meta.get("duration"), width=meta.get("width") or job["width"],
                    height=meta.get("height") or job["height"],
                )
                self._event(job)
        except Exception as exc:  # noqa: BLE001 - one job failure never kills the service
            self.store.update(job_id, state="failed", reason=_safe_text(f"{type(exc).__name__}: {exc}", 300))
            self._event(job)

    def _event(self, job: dict[str, Any]) -> None:
        self.bus.publish("jobs.changed", {"job_ids": [job["id"]], "reason": "state"})
        current = self.store.get(job["id"]) or job
        if current.get("state") == "published":
            self.bus.publish("media.changed", {"owner_scope": f"film_owner:{job['project_id']}"})
