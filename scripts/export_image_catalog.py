"""Generate the image builder + Krea 2 render-spec contracts from Python.

Temporary Phase 0 tooling. Delete this file when the Python backend is removed.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CONTRACTS = ROOT / "rust" / "contracts"
CATALOG = ROOT / "core" / "dashboard" / "image_builder" / "krea2-builder-catalog.v1.json"

sys.path.insert(0, str(ROOT / "core"))

from dashboard.generation import krea2_render_spec as spec  # noqa: E402


def write(path: Path, value: object) -> None:
    path.write_text(
        json.dumps(value, ensure_ascii=False, separators=(",", ":")),
        encoding="utf-8",
    )


def main() -> None:
    catalog = json.loads(CATALOG.read_text(encoding="utf-8"))
    files = {
        role: [
            {"name": item["name"], "variant": item["variant"], "installed": False}
            for item in items
        ]
        for role, items in spec.v2_file_choices().items()
    }
    profiles = {}
    for profile in ("turbo", "raw"):
        default = spec.default_spec_v2(0, 1024, 1024, profile)
        profiles[profile] = {
            "values": {key: default[key] for key in ("steps", "cfg", "sampler", "scheduler")},
            "files": dict(default["files"]),
            "negative_allowed": profile != "turbo",
        }
    render_spec = {
        "schema": spec.SCHEMA_V2,
        "files": files,
        "profiles": profiles,
        "batch": {"min": spec.V2_BATCH_MIN, "max": spec.V2_BATCH_MAX},
        "size": {
            "min_px": spec.V2_SIZE_MIN,
            "max_px": spec.V2_SIZE_MAX,
            "step": spec.V2_SIZE_STEP,
            "max_pixels": spec.V2_MAX_PIXELS,
        },
        "aspect_presets": spec.aspect_preset_sizes(1.0),
        "steps": {"min": 1, "max": 100},
        "cfg": {"min": 0.1, "max": 20},
        "lora_max": spec.LORA_MAX,
        "lora_strength": {"min": 0, "max": 2},
        "samplers": list(spec.SAMPLERS),
        "schedulers": list(spec.SCHEDULERS),
    }
    CONTRACTS.mkdir(parents=True, exist_ok=True)
    write(CONTRACTS / "image-builder-catalog.json", catalog)
    write(CONTRACTS / "krea2-render-spec-v2.json", render_spec)
    print(
        f"image-builder-catalog.json: {len(catalog.get('options', []))} options; "
        f"krea2-render-spec-v2.json: {sum(len(v) for v in files.values())} files"
    )


if __name__ == "__main__":
    main()
