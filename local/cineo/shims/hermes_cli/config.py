"""Read the standalone config in the shape the core expects.

The file is read on every call. ``comfy_endpoint.plugin_setting`` asks each time,
and the settings page must see a save immediately; a cache would hide it.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
from typing import Any

PLUGIN_ID = "film-suite"


def _empty() -> dict[str, Any]:
    return {"plugins": {"entries": {PLUGIN_ID: {"settings": {}}}}}


def load_config_readonly() -> dict[str, Any]:
    path = Path(os.environ.get("CINEO_HOME", "~/.cineo")).expanduser() / "config.json"
    try:
        value = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError, UnicodeError):
        return _empty()
    if not isinstance(value, dict):
        return _empty()
    plugins = value.setdefault("plugins", {})
    if not isinstance(plugins, dict):
        plugins = value["plugins"] = {}
    entries = plugins.setdefault("entries", {})
    if not isinstance(entries, dict):
        entries = plugins["entries"] = {}
    entry = entries.setdefault(PLUGIN_ID, {})
    if not isinstance(entry, dict):
        entry = entries[PLUGIN_ID] = {}
    entry.setdefault("settings", {})
    return value
