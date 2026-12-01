"""Generate the Rust generation-catalog contract from the Python reference.

Temporary Phase 0 tooling. Delete this file when the Python backend is removed.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TARGET = ROOT / "rust" / "contracts" / "generation-catalog.json"

sys.path.insert(0, str(ROOT / "core"))

from dashboard.generation import h3_conditioning, registry, video_steps  # noqa: E402

STEPS_TARGET = ROOT / "rust" / "contracts" / "video-steps.json"


def write(path: Path, value: object) -> None:
    path.write_text(
        json.dumps(value, ensure_ascii=False, separators=(",", ":")),
        encoding="utf-8",
    )


def main() -> None:
    catalog = registry.catalog()
    TARGET.parent.mkdir(parents=True, exist_ok=True)
    write(TARGET, catalog)
    steps = video_steps.manifests(
        video_steps.StepSource(h3_conditioning),
        catalog,
        video_steps.read_evidence(
            ROOT / "core" / "dashboard" / "generation" / "model_evidence.v1.json"
        ),
    )
    write(STEPS_TARGET, steps)
    print(
        f"{TARGET.relative_to(ROOT)}: {len(catalog.get('providers', []))} provider(s); "
        f"{STEPS_TARGET.relative_to(ROOT)}: {len(steps)} step(s)"
    )


if __name__ == "__main__":
    main()
