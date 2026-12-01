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

from dashboard.generation import registry  # noqa: E402


def main() -> None:
    catalog = registry.catalog()
    TARGET.parent.mkdir(parents=True, exist_ok=True)
    TARGET.write_text(
        json.dumps(catalog, ensure_ascii=False, separators=(",", ":")),
        encoding="utf-8",
    )
    print(f"{TARGET.relative_to(ROOT)}: {len(catalog.get('providers', []))} provider(s)")


if __name__ == "__main__":
    main()
