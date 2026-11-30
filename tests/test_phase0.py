from __future__ import annotations

from pathlib import Path

import pytest

from local.cineo import UPSTREAM_COMMIT, UPSTREAM_VERSION, VERSION
from local.cineo.state import (
    AlreadyRunning,
    Layout,
    SingleInstanceLock,
    StateError,
    migrate,
)


def test_health_is_public(app, client):
    response = client.get("/api/health")
    assert response.status_code == 200
    body = response.json()
    assert body["ok"] is True
    assert body["version"] == VERSION
    assert body["upstream"] == {"version": UPSTREAM_VERSION, "commit": UPSTREAM_COMMIT}
    assert body["core"]["loaded"] is True
    assert body["core"]["routes"] > 0
    assert body["mcp"]["enabled"] is True
    assert body["mcp"]["profile"] == "full"
    assert body["mcp"]["tools"] == 208
    assert "token" not in response.text.lower()


def test_core_health_alias(client):
    response = client.get("/api/health/core")
    assert response.status_code == 200
    assert "available" in response.json()


def test_api_requires_auth(app):
    from fastapi.testclient import TestClient

    with TestClient(app) as anonymous:
        response = anonymous.get("/api/projects/recent")
        assert response.status_code == 401
        assert response.json()["error"]["code"] == "unauthorized"


def test_host_is_loopback_only(client):
    response = client.get("/api/health", headers={"host": "evil.example"})
    assert response.status_code == 400
    assert response.json()["error"]["code"] == "invalid_host"


def test_bootstrap_is_single_use_and_sets_cookie(app):
    from fastapi.testclient import TestClient

    auth = app.state.cineo["auth"]
    token = auth.new_bootstrap()
    with TestClient(app) as browser:
        first = browser.get("/auth/bootstrap", params={"token": token}, follow_redirects=False)
        assert first.status_code == 302
        assert "cineo_session" in first.cookies
        second = browser.get("/auth/bootstrap", params={"token": token}, follow_redirects=False)
        assert second.status_code == 401
        assert browser.get("/api/projects/recent").status_code == 200


def test_create_and_list_project(signed_in, tmp_path):
    folder = tmp_path / "films"
    folder.mkdir()
    added = signed_in.post(
        "/api/folders",
        json={"path": str(folder)},
        headers={"X-Cineo-CSRF": "1", "Origin": "http://testserver"},
    )
    assert added.status_code == 200, added.text
    folder_id = added.json()["folder"]["id"]
    created = signed_in.post(
        "/api/projects/create",
        json={"name": "Phase Zero", "folder_id": folder_id},
        headers={"X-Cineo-CSRF": "1", "Origin": "http://testserver"},
    )
    assert created.status_code == 200, created.text
    project = created.json()["project"]
    assert project["project_id"].startswith("prj_")
    assert project["name"] == "Phase Zero"

    listed = signed_in.get("/api/projects/recent")
    assert listed.status_code == 200
    ids = {entry["project_id"] for entry in listed.json()["projects"]}
    assert project["project_id"] in ids
    entry = next(item for item in listed.json()["projects"] if item["project_id"] == project["project_id"])
    assert entry["available"] is True


def test_write_requires_csrf(signed_in, tmp_path):
    project_dir = tmp_path / "film-no-csrf"
    project_dir.mkdir()
    response = signed_in.post(
        "/api/projects/create",
        json={"directory": str(project_dir), "name": "No CSRF"},
    )
    assert response.status_code == 403
    assert response.json()["error"]["code"] == "csrf_required"

    bad_origin = signed_in.post(
        "/api/projects/create",
        json={"directory": str(project_dir), "name": "Bad Origin"},
        headers={"X-Cineo-CSRF": "1", "Origin": "http://evil.example"},
    )
    assert bad_origin.status_code == 403
    assert bad_origin.json()["error"]["code"] == "bad_origin"

    wrong_port = signed_in.post(
        "/api/projects/create",
        json={"directory": str(project_dir), "name": "Wrong Port"},
        headers={"X-Cineo-CSRF": "1", "Origin": "http://127.0.0.1:9999"},
    )
    assert wrong_port.status_code == 403
    assert wrong_port.json()["error"]["code"] == "bad_origin"


def test_settings_write_reaches_config(signed_in, app):
    config = app.state.cineo["config"]
    response = signed_in.put(
        "/api/settings",
        json={"unload_after_minutes": 5},
        headers={"X-Cineo-CSRF": "1", "Origin": "http://testserver"},
    )
    assert response.status_code == 200, response.text
    assert config.setting("unload_after_minutes") == 5
    read = signed_in.get("/api/settings")
    assert read.status_code == 200
    assert read.json()["settings"]["unload_after_minutes"]["value"] == 5

    config.set_setting("comfy_url", "http://127.0.0.1:8188")
    assert config.setting("comfy_url") == "http://127.0.0.1:8188"
    config.set_setting("comfy_url", "")
    assert config.setting("comfy_url") == ""


def test_core_tool_catalog_is_flat_and_complete(app):
    import agent_tools

    api = agent_tools.backend_api()
    assert api is app.state.cineo["core"]
    schemas = agent_tools.schemas_for(api)
    assert len(schemas) == 201
    assert "continuo_project_create" in schemas
    assert "continuo_projects_list" in schemas


def test_version_matches_pyproject():
    import tomllib

    root = Path(__file__).resolve().parents[1]
    project = tomllib.loads((root / "pyproject.toml").read_text(encoding="utf-8"))
    assert project["project"]["version"] == VERSION


def test_state_layout(cineo_home):
    layout = Layout(cineo_home)
    layout.create()
    for path in (layout.runtime, layout.logs, layout.plugin_data, layout.records):
        assert path.is_dir()


def test_layout_does_not_create_a_second_id_root(tmp_path):
    home = tmp_path / "home"
    (home / "plugin-data" / "flux3-console").mkdir(parents=True)
    Layout(home).create()
    assert not (home / "plugin-data" / "film-suite").exists()
    assert (home / "plugin-data" / "flux3-console").is_dir()


def test_layout_refuses_two_id_roots(tmp_path):
    home = tmp_path / "home"
    (home / "plugin-data" / "flux3-console").mkdir(parents=True)
    (home / "plugin-data" / "film-suite").mkdir(parents=True)
    with pytest.raises(StateError):
        Layout(home).create()


def test_token_file_is_private(app):
    layout = app.state.cineo["layout"]
    token = app.state.cineo["auth"].token
    assert token
    assert layout.token_file.is_file()
    assert (layout.token_file.stat().st_mode & 0o777) == 0o600


def test_single_instance_lock(cineo_home):
    layout = Layout(cineo_home)
    layout.create()
    first = SingleInstanceLock(layout).acquire()
    try:
        second = SingleInstanceLock(layout)
        with pytest.raises(AlreadyRunning):
            second.acquire()
    finally:
        first.release()


def test_non_loopback_host_is_refused(tmp_path):
    from local.cineo.cli import main

    assert main(["--home", str(tmp_path / "home"), "serve", "--host", "0.0.0.0"]) == 2


def test_migration_copies_and_refuses_conflict(tmp_path):
    source = tmp_path / "old-home"
    (source / "plugin-data" / "film-suite").mkdir(parents=True)
    (source / "plugin-data" / "film-suite" / "state.json").write_text('{"a": 1}', encoding="utf-8")
    (source / "hermes" / "film-suite").mkdir(parents=True)
    (source / "hermes" / "film-suite" / "record.json").write_text('{"b": 2}', encoding="utf-8")

    target = tmp_path / "new-home"
    result = migrate(source, target)
    assert (target / "plugin-data" / "film-suite" / "state.json").read_text(encoding="utf-8") == '{"a": 1}'
    assert (target / "hermes" / "film-suite" / "record.json").read_text(encoding="utf-8") == '{"b": 2}'
    assert result["backup"] == str(source)
    assert (source / "plugin-data" / "film-suite" / "state.json").exists()

    with pytest.raises(StateError):
        migrate(source, target)


def test_migration_refuses_two_roots(tmp_path):
    source = tmp_path / "old-home"
    (source / "plugin-data" / "film-suite").mkdir(parents=True)
    (source / "plugin-data" / "film-suite" / "x").write_text("x", encoding="utf-8")
    target = tmp_path / "new-home"
    (target / "plugin-data" / "flux3-console").mkdir(parents=True)
    with pytest.raises(StateError):
        migrate(source, target)


def test_migration_refuses_source_with_two_roots(tmp_path):
    source = tmp_path / "old-home"
    for name in ("flux3-console", "film-suite"):
        (source / "plugin-data" / name).mkdir(parents=True)
    target = tmp_path / "new-home"
    with pytest.raises(StateError):
        migrate(source, target)
    assert not (target / "plugin-data").exists()
