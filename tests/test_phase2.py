from __future__ import annotations

from pathlib import Path

import pytest

from local.cineo.events import EventBus

ROOT = Path(__file__).resolve().parents[1]


def test_event_bus_delivers_and_drops_safely():
    bus = EventBus(max_queue=2)
    q = bus.subscribe()
    assert bus.publish("media.changed", {"owner_scope": "film_owner:scratch"}) is True
    event, payload = q.get_nowait()
    assert event == "media.changed"
    assert payload["owner_scope"] == "film_owner:scratch"
    assert payload["v"] == 1
    bus.unsubscribe(q)


def test_folders_do_not_expose_paths(signed_in):
    response = signed_in.get("/api/folders")
    assert response.status_code == 200
    for folder in response.json()["folders"]:
        assert "path" not in folder
        assert set(folder) == {"id", "name", "available"}


def test_folder_approval_is_browser_only(app):
    from fastapi.testclient import TestClient

    with TestClient(app) as client:
        token = app.state.cineo["auth"].token
        response = client.post("/api/folders", json={"path": "/tmp"},
                               headers={"Authorization": f"Bearer {token}"})
        assert response.status_code == 403
        assert response.json()["error"]["code"] == "artist_only"


def test_browser_project_create_uses_folder(signed_in, tmp_path):
    folder = tmp_path / "approved"
    folder.mkdir()
    added = signed_in.post(
        "/api/folders", json={"path": str(folder)},
        headers={"X-Cineo-CSRF": "1", "Origin": "http://testserver"},
    )
    assert added.status_code == 200, added.text
    folder_id = added.json()["folder"]["id"]
    created = signed_in.post(
        "/api/projects/create",
        json={"name": "Browser Project", "folder_id": folder_id},
        headers={"X-Cineo-CSRF": "1", "Origin": "http://testserver"},
    )
    assert created.status_code == 200, created.text
    assert (folder / "Browser Project").is_dir()
    assert created.json()["project"]["name"] == "Browser Project"


def test_media_stream_range_and_head(signed_in, app, tmp_path):
    video = tmp_path / "clip.mp4"
    video.write_bytes(bytes(range(100)))
    ref = app.state.cineo["media_refs"].put({
        "kind": "file", "path": str(video), "media_kind": "video", "roots": [str(tmp_path)],
    })
    partial = signed_in.get(f"/media/stream?ref={ref}", headers={"Range": "bytes=0-9"})
    assert partial.status_code == 206
    assert partial.headers["content-range"] == "bytes 0-9/100"
    assert partial.content == bytes(range(10))
    head = signed_in.head(f"/media/stream?ref={ref}", headers={"Range": "bytes=90-99"})
    assert head.status_code == 206
    assert head.headers["content-range"] == "bytes 90-99/100"
    full = signed_in.get(f"/media/stream?ref={ref}")
    assert full.status_code == 200
    assert len(full.content) == 100
    outside = signed_in.get(f"/media/stream?ref={ref}", headers={"Range": "bytes=200-300"})
    assert outside.status_code == 416
    assert str(video) not in outside.text


def test_media_refs_unknown_is_generic(signed_in):
    response = signed_in.get("/media/stream?ref=missing")
    assert response.status_code == 404
    assert "media_not_found" in response.text


def test_sample_media_endpoint_thumbs_and_streams(signed_in, tmp_path):
    created = signed_in.post(
        "/api/projects/sample/open", json={"parent": str(tmp_path)},
        headers={"X-Cineo-CSRF": "1", "Origin": "http://testserver"},
    )
    assert created.status_code == 200, created.text
    project_id = created.json()["project"]["project_id"]
    media = signed_in.get(f"/api/projects/{project_id}/media?limit=6")
    assert media.status_code == 200, media.text
    items = media.json()["data"]["items"]
    assert len(items) == 6
    item = items[0]
    assert item["kind"] == "image"
    assert item["thumb_url"].startswith("/media/thumb?ref=")
    assert item["stream_url"].startswith("/media/stream?ref=")
    thumb = signed_in.get(item["thumb_url"])
    assert thumb.status_code == 200
    assert thumb.headers["content-type"] == "image/jpeg"
    full = signed_in.get(item["stream_url"])
    assert full.status_code == 200
    assert full.headers["content-type"].startswith("image/")


def test_take_path_uses_published_path(tmp_path):
    import asyncio
    from types import SimpleNamespace

    from local.cineo.media import _take_path

    clip = tmp_path / "take.mp4"
    clip.write_bytes(b"clip")

    class Core:
        def _shoot_take(self, job_id, project_id):
            assert job_id == "job_1"
            assert project_id == "prj_x"
            return SimpleNamespace(published_path=str(clip))

    assert asyncio.run(_take_path(Core(), "job_1", "prj_x")) == clip


def test_static_pages_are_served(client):
    dist = ROOT / "web" / "dist"
    if not dist.is_dir():
        pytest.skip("web/dist is not built")
    pages = {
        "/": "Projects",
        "/project/": "Project",
        "/jobs/": "Jobs",
        "/media/": "Media",
        "/settings/": "Settings",
        "/timeline/": "Timeline",
        "/deliver/": "Deliver",
        "/generate/": "Generate",
        "/login/": "Sign in",
    }
    for path, title in pages.items():
        response = client.get(path)
        assert response.status_code == 200, path
        assert title in response.text
    root = client.get("/")
    assert "/_astro/" in root.text
    css = root.text.split('href="')[1].split('"')[0] if 'href="' in root.text else ""
    if css.startswith("/_astro/"):
        assert client.get(css).status_code == 200
