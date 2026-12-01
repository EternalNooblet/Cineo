from __future__ import annotations

import io
import json
import re
from pathlib import Path
from types import SimpleNamespace

import pytest
from PIL import Image


def _sample(signed_in, tmp_path) -> str:
    created = signed_in.post(
        "/api/projects/sample/open",
        json={"parent": str(tmp_path)},
        headers={"X-Cineo-CSRF": "1", "Origin": "http://testserver"},
    )
    assert created.status_code == 200, created.text
    return created.json()["project"]["project_id"]


def test_script_edit_timeline_and_export_download(signed_in, tmp_path):
    pid = _sample(signed_in, tmp_path)
    script = signed_in.post(
        "/api/projects/script/read",
        json={"project_ref": {"project_id": pid}, "view": "structured"},
        headers={"X-Cineo-CSRF": "1", "Origin": "http://testserver"},
    )
    assert script.status_code == 200, script.text
    data = script.json()
    scene = next(iter(data["state"]["scenes"]))
    written = signed_in.post(
        "/api/projects/script/scene/write",
        json={
            "project_ref": {"project_id": pid},
            "expected_revision": data["revision"],
            "scene": scene,
            "synopsis": "Edited in Phase 3.",
            "by": "artist",
        },
        headers={"X-Cineo-CSRF": "1", "Origin": "http://testserver"},
    )
    assert written.status_code == 200, written.text
    assert written.json()["revision"] == data["revision"] + 1
    reread = signed_in.post(
        "/api/projects/script/read",
        json={"project_ref": {"project_id": pid}, "view": "structured"},
        headers={"X-Cineo-CSRF": "1", "Origin": "http://testserver"},
    )
    assert reread.json()["state"]["scenes"][scene]["synopsis"] == "Edited in Phase 3."

    timeline = signed_in.post(
        "/api/projects/timeline/read",
        json={"project_ref": {"project_id": pid}, "detail": "summary"},
        headers={"X-Cineo-CSRF": "1", "Origin": "http://testserver"},
    )
    assert timeline.status_code == 200, timeline.text
    assert timeline.json()["timelines"][0]["length"] > 0

    exported = signed_in.post(
        f"/api/projects/{pid}/export",
        json={"kind": "edl", "quality": "review", "wait_ms": 5000},
        headers={"X-Cineo-CSRF": "1", "Origin": "http://testserver"},
    )
    assert exported.status_code == 200, exported.text
    body = exported.json()
    assert body["state"] == "done", body
    assert body["files"]
    first = body["files"][0]
    assert first["name"].endswith((".csv", ".edl", ".txt"))
    download = signed_in.get(first["url"])
    assert download.status_code == 200
    assert download.content


def test_image_upload_and_stream(signed_in, tmp_path):
    pid = _sample(signed_in, tmp_path)
    image = Image.new("RGB", (96, 64), (120, 80, 40))
    buffer = io.BytesIO()
    image.save(buffer, format="PNG")
    uploaded = signed_in.post(
        f"/api/projects/{pid}/upload",
        files={"file": ("phase3.png", buffer.getvalue(), "image/png")},
        headers={"X-Cineo-CSRF": "1", "Origin": "http://testserver"},
    )
    assert uploaded.status_code == 200, uploaded.text
    body = uploaded.json()
    assert body["ok"] is True
    assert body["kind"] == "image"
    uploads = signed_in.get(f"/api/projects/{pid}/uploads")
    assert uploads.status_code == 200
    names = [item["name"] for item in uploads.json()["items"]]
    assert "phase3.png" in names
    item = next(item for item in uploads.json()["items"] if item["name"] == "phase3.png")
    assert signed_in.get(item["stream_url"]).status_code == 200
    assert signed_in.get(item["thumb_url"]).status_code == 200


def test_generation_catalogs(signed_in):
    models = signed_in.post(
        "/api/models/catalog",
        json={"check_classes": False},
        headers={"X-Cineo-CSRF": "1", "Origin": "http://testserver"},
    )
    assert models.status_code == 200, models.text
    families = models.json()["families"]
    assert any(family["id"] == "qwen_image_2_1" for family in families)
    targets = signed_in.get("/api/generation/catalog")
    assert targets.status_code == 200
    assert targets.json()["providers"]


def test_standalone_caller_scope_and_image_sources(signed_in, app, tmp_path):
    core = app.state.cineo["core"]
    module = core._image_film_caller_scope_module
    resolve = module.resolve_trusted_image_film_caller_scope

    class Request:
        def __init__(self, auth=None):
            self.state = SimpleNamespace(cineo_auth=auth)

    browser = resolve(Request("cookie"))
    assert browser.provider == "cineo_standalone"
    assert browser.principal_kind == "cineo_standalone_principal"
    assert browser.principal_id == "local"
    with module.trusted_agent_call():
        agent = resolve(Request())
    assert agent.provider == "cineo_standalone"
    with pytest.raises(Exception):
        resolve(Request())

    answer = signed_in.post(
        "/api/image/sources/catalog",
        json={"schema": "studio.image-source-catalog-request/1", "kind": "image_source_catalog"},
        headers={"X-Cineo-CSRF": "1", "Origin": "http://testserver"},
    )
    assert answer.status_code == 200
    error = answer.json().get("error") or {}
    assert error.get("code") != "caller_identity_unavailable"


def test_wan_catalog_graph_and_jobs(signed_in, app, tmp_path, monkeypatch):
    pid = _sample(signed_in, tmp_path)
    wan = app.state.cineo["wan"]

    catalog = signed_in.get("/api/wan/catalog")
    assert catalog.status_code == 200
    provider = catalog.json()["providers"][0]
    assert provider["id"] == "wan-local"
    target = provider["targets"][0]
    assert target["id"] == "wan-2.2-ti2v-5b"
    control_ids = {control["id"] for control in target["controls"]}
    assert {"width", "height", "frames", "steps", "cfg", "seed"} <= control_ids

    graph = wan._graph(
        {"id": "wan_" + "1" * 32, "width": 640, "height": 384, "frames": 33,
         "steps": 10, "cfg": 5.0, "seed": 42},
        "A lighthouse at dusk.",
    )
    assert graph["1"]["class_type"] == "UnetLoaderGGUF"
    assert graph["1"]["inputs"]["unet_name"] == "Wan2.2-TI2V-5B-Q8_0.gguf"
    assert graph["2"]["inputs"]["clip_name"] == "umt5_xxl_fp8_e4m3fn_scaled.safetensors"
    assert graph["3"]["inputs"]["vae_name"] == "Wan2.2_VAE.safetensors"
    assert graph["11"]["class_type"] == "SaveVideo"

    async def idle(job, folder):
        return None

    monkeypatch.setattr(wan, "_run", idle)
    created = signed_in.post(
        f"/api/projects/{pid}/wan",
        json={"prompt": "A lighthouse at dusk.", "frames": 33, "steps": 10},
        headers={"X-Cineo-CSRF": "1", "Origin": "http://testserver"},
    )
    assert created.status_code == 200, created.text
    job_id = created.json()["job_id"]
    assert re.fullmatch(r"wan_[0-9a-f]{32}", job_id)

    polled = signed_in.get(f"/api/projects/{pid}/wan/{job_id}")
    assert polled.status_code == 200
    assert polled.json()["job"]["state"] == "queued"

    jobs = signed_in.get(f"/api/projects/{pid}/wan/jobs")
    assert jobs.status_code == 200
    assert job_id in {job["id"] for job in jobs.json()["jobs"]}

    uploads = next(path for path in tmp_path.iterdir() if path.is_dir()) / "media" / "uploads"
    uploads.mkdir(parents=True, exist_ok=True)
    clip = uploads / f"wan-{job_id}.mp4"
    clip.write_bytes(b"\x00\x00\x00\x18ftypmp42")
    feed = signed_in.get(f"/api/projects/{pid}/media?kind=video")
    assert feed.status_code == 200, feed.text
    names = [item.get("name") for item in feed.json()["data"]["items"]]
    assert clip.name in names

    missing = signed_in.get(f"/api/projects/{pid}/wan/wan_" + "0" * 32)
    assert missing.status_code == 404
