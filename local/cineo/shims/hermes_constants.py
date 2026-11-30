"""The one Hermes-home function the core imports."""

from __future__ import annotations

import os
from pathlib import Path


def get_hermes_home() -> Path:
    return Path(os.environ.get("CINEO_HOME", "~/.cineo")).expanduser()


def get_scratch_dir() -> Path:
    path = get_hermes_home() / "scratch"
    path.mkdir(parents=True, exist_ok=True)
    return path
