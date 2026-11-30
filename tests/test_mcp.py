from __future__ import annotations

import asyncio
import json
from pathlib import Path

import httpx2
import pytest
from mcp import ClientSession
from mcp.client.streamable_http import streamable_http_client

from local.cineo.catalog import BRIDGE_TOOLS, CORE_TOOLS


def _data(result) -> dict:
    return json.loads(result.content[0].text)


def _headers(app) -> dict[str, str]:
    token = app.state.cineo["auth"].token
    return {"Authorization": f"Bearer {token}", "Host": "testserver"}


async def _session(app, callback):
    async with app.router.lifespan_context(app):
        transport = httpx2.ASGITransport(app=app)
        async with httpx2.AsyncClient(transport=transport, base_url="http://testserver",
                                      headers=_headers(app)) as client:
            async with streamable_http_client("http://testserver/mcp", http_client=client) as (read, write):
                async with ClientSession(read, write) as session:
                    await session.initialize()
                    return await callback(session)


def test_catalog_has_all_route_tools(app):
    runtime = app.state.cineo["mcp"]
    assert runtime.profile == "full"
    assert len(runtime.specs) == 201
    assert len(runtime.composites) == 7
    assert not any(spec.upstream in BRIDGE_TOOLS for spec in runtime.specs)
    assert CORE_TOOLS <= {spec.upstream for spec in runtime.specs}
    assert all(spec.description and len(spec.description) <= 220 for spec in runtime.specs)
    assert len({spec.wire for spec in runtime.specs}) == len(runtime.specs)
    assert runtime.specs[0].input_schema.get("type") == "object"
    assert {spec.wire for spec in runtime.specs} >= {"projects_list", "script_read", "timeline_export"}


def test_core_profile_is_smaller(app):
    from local.cineo.config import Config
    from local.cineo.mcp import create_mcp_runtime

    runtime = create_mcp_runtime(app.state.cineo["config"], app.state.cineo["core"], profile="core")
    assert runtime.profile == "core"
    assert 30 <= len(runtime.specs) <= 60
    assert {"projects_list", "brief", "wait", "help"} <= ({s.wire for s in runtime.specs} | {c["name"] for c in runtime.composites})


def test_mcp_requires_bearer(app):
    async def run():
        transport = httpx2.ASGITransport(app=app)
        async with httpx2.AsyncClient(transport=transport, base_url="http://testserver") as client:
            response = await client.post("/mcp", json={"jsonrpc": "2.0", "id": 1, "method": "tools/list"})
            assert response.status_code == 401

    asyncio.run(run())


def test_mcp_lists_and_calls_project_tools(app, tmp_path):
    async def run(session):
        tools = await session.list_tools()
        names = {tool.name for tool in tools.tools}
        assert len(tools.tools) == 208
        assert {"projects_list", "project_create", "brief", "wait", "help", "artifact_path"} <= names
        assert "continuo_suite_state" not in names
        assert "projects_list" in {tool.name for tool in tools.tools}

        project_dir = tmp_path / "mcp-film"
        project_dir.mkdir()
        created = _data(await session.call_tool(
            "project_create", {"directory": str(project_dir), "name": "MCP Film"},
        ))
        assert created["ok"] is True
        project_id = created["data"]["project"]["project_id"]

        listed = _data(await session.call_tool("projects_list", {}))
        assert project_id in {item["project_id"] for item in listed["data"]["projects"]}

        brief = _data(await session.call_tool("brief", {"project_id": project_id}))
        assert brief["ok"] is True
        assert brief["project"]["project_id"] == project_id

        docs = _data(await session.call_tool("help", {"name": "projects_list"}))
        assert docs["ok"] is True
        assert docs["full_description"]
        assert docs["opencode_name"] == "cineo_projects_list"

        caps = await session.read_resource("cineo://capabilities")
        caps_data = json.loads(caps.contents[0].text)
        assert caps_data["capabilities"]["tools"]["route_tools"] == 201
        catalog = await session.read_resource("cineo://catalog/tools")
        catalog_data = json.loads(catalog.contents[0].text)
        assert len(catalog_data["tools"]) == 201
        tool_docs = await session.read_resource("cineo://docs/tools/projects_list")
        assert "recent" in tool_docs.contents[0].text.lower()
        skill = await session.read_resource("cineo://skills/cineo")
        assert "# Cineo" in json.loads(skill.contents[0].text)["text"]

    asyncio.run(_session(app, run))


def test_mcp_sample_script_timeline_export(app, tmp_path):
    async def run(session):
        parent = tmp_path / "samples"
        parent.mkdir()
        sample = _data(await session.call_tool("project_sample", {"parent": str(parent)}))
        assert sample["ok"] is True, sample
        project_id = sample["data"]["project"]["project_id"]

        brief = _data(await session.call_tool("brief", {"project_id": project_id}))
        assert brief["ok"] is True
        assert brief["script"]["scene_count"] == 3
        scene = brief["script"]["scenes"][0]["id"]

        brief_resource = await session.read_resource(f"cineo://project/{project_id}/brief")
        assert json.loads(brief_resource.contents[0].text)["ok"] is True
        script_resource = await session.read_resource(f"cineo://project/{project_id}/script")
        assert "EXT. HARBOUR" in script_resource.contents[0].text

        applied = _data(await session.call_tool("script_apply", {
            "project_id": project_id,
            "edits": [{"scene": scene, "synopsis": "Updated from MCP."}],
        }))
        assert applied["ok"] is True, applied
        assert applied["revision"] == 2

        timeline = _data(await session.call_tool("timeline_read", {
            "project_ref": {"project_id": project_id}, "detail": "summary",
        }))
        assert timeline["ok"] is True
        assert timeline["data"]["timelines"][0]["length"] == 576

        exported = _data(await session.call_tool("export", {
            "project_id": project_id, "kind": "edl", "wait_ms": 5000,
        }))
        assert exported["ok"] is True, exported
        assert exported["state"] == "done"
        job_id = exported["job_id"]

        artifact = _data(await session.call_tool("artifact_path", {
            "job_id": job_id, "project_id": project_id,
        }))
        assert artifact["ok"] is True
        assert artifact["absolute"] is True
        edl = artifact["paths"]["edl"]
        assert Path(edl).is_file()
        assert Path(edl).read_text(encoding="utf-8").strip()

    asyncio.run(_session(app, run))


def test_mcp_wait_times_out_without_blocking(app, tmp_path):
    async def run(session):
        result = _data(await session.call_tool("wait", {
            "jobs": [{"id": "imgjob_" + "0" * 32, "kind": "image",
                      "owner_scope": "film_owner:scratch"}],
            "timeout_ms": 0,
            "poll_ms": 250,
        }))
        assert result["ok"] is True
        assert result["timed_out"] is True

    asyncio.run(_session(app, run))


def test_mcp_config_names_cineo_tools(cineo_home, capsys):
    from local.cineo.cli import main

    assert main(["--home", str(cineo_home), "mcp-config"]) == 0
    out = capsys.readouterr().out
    config = json.loads(out)
    server = config["mcp"]["servers"]["cineo"]
    assert server["url"].endswith("/mcp")
    assert server["oauth"] is False
    assert server["headers"]["Authorization"] == "Bearer {env:CINEO_TOKEN}"
