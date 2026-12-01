"""Generate the Rust compatibility contracts from the Python reference.

Temporary Phase 0 tooling. Delete this file when the Python backend is removed.
"""

from __future__ import annotations

import json
import os
import shutil
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CONTRACTS = ROOT / "rust" / "contracts"
HOME = ROOT / ".uat" / "contract-home"

os.environ.setdefault("CINEO_HOME", str(HOME))
os.environ.setdefault("LOCALAPPDATA", str(HOME))
os.environ.setdefault("FILM_SUITE_COMFY_NO_PROBE", "settings")
sys.path.insert(0, str(ROOT))

from fastapi.routing import APIRoute  # noqa: E402

from local.cineo.app import create_app  # noqa: E402
from local.cineo.config import Config  # noqa: E402


def area_for(path: str) -> str:
    parts = [part for part in path.split("/") if part]
    if not parts:
        return "root"
    if parts[0] == "api":
        return parts[1] if len(parts) > 1 else "api"
    return parts[0]


def main() -> None:
    HOME.mkdir(parents=True, exist_ok=True)
    config = Config.load(HOME)
    app = create_app(config, testing=True)

    routes = []
    for route in app.routes:
        if not isinstance(route, APIRoute):
            continue
        for method in sorted(route.methods or []):
            if method in {"HEAD", "OPTIONS"}:
                continue
            routes.append({
                "name": route.name,
                "method": method,
                "path": route.path,
                "area": area_for(route.path),
                "status": "python",
            })
    routes.sort(key=lambda item: (item["path"], item["method"]))
    seen = set()
    deduped = []
    for route in routes:
        key = (route["method"], route["path"])
        if key in seen:
            continue
        seen.add(key)
        deduped.append(route)
    routes = deduped

    runtime = app.state.cineo["mcp"]
    tools = []
    for spec in runtime.specs:
        tools.append({
            "wire": spec.wire,
            "upstream": spec.upstream,
            "title": spec.title,
            "description": spec.description,
            "full_description": spec.full_description,
            "group": spec.group,
            "input_schema": spec.input_schema,
            "annotations": spec.annotations,
        })
    for spec in runtime._composite_specs():
        tools.append({
            "wire": spec["name"],
            "upstream": spec["name"],
            "title": spec["title"],
            "description": spec["description"],
            "full_description": spec["description"],
            "group": "composite",
            "input_schema": spec["inputSchema"],
            "annotations": spec["annotations"],
            "composite": True,
        })
    tools.sort(key=lambda item: (item["group"], item["wire"]))

    workflows = []
    for manifest_path in sorted((ROOT / "core" / "dashboard" / "workflows").glob("*/manifest.json")):
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        workflows.append({
            "id": manifest.get("id") or manifest_path.parent.name,
            "operation": manifest.get("operation"),
            "family": manifest.get("family"),
            "provider_id": manifest.get("provider_id"),
            "models": manifest.get("models"),
            "status": "active" if manifest_path.parent.name in {
                "qwen-image-2.1-create-pe-v3-v2",
                "qwen-image-2.1-edit-pe-v3-v2",
            } else "unclassified",
        })

    CONTRACTS.mkdir(parents=True, exist_ok=True)
    for name, value in (("routes.json", routes), ("tools.json", tools), ("workflows.json", workflows)):
        path = CONTRACTS / name
        path.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        print(f"{path.relative_to(ROOT)}: {len(value)}")
    shutil.rmtree(HOME, ignore_errors=True)


if __name__ == "__main__":
    main()
