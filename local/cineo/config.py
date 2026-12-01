"""CINEO_HOME config: one JSON file, read through on every access."""

from __future__ import annotations

import json
import os
import tempfile
from pathlib import Path
from typing import Any

PLUGIN_ID = "film-suite"
DEFAULT_PORT = 8765
DEFAULT_HOST = "127.0.0.1"
LOOPBACK_HOSTS = frozenset({"127.0.0.1", "localhost", "::1"})


def is_loopback_host(host: str | None) -> bool:
    return bool(host) and host.lower() in LOOPBACK_HOSTS


# The one settings surface the existing core reads:
# plugins.entries.film-suite.settings.<key>
DEFAULT_SETTINGS: dict[str, Any] = {
    "comfy_url": "http://127.0.0.1:8188",
    "comfy_root": "",
    "comfy_models": "",
    "unload_after_minutes": 10,
}

DEFAULT_CONFIG: dict[str, Any] = {
    "server": {"host": DEFAULT_HOST, "port": DEFAULT_PORT, "open_browser": False},
    "auth": {"token_file": "runtime/token"},
    "folders": [],
    "plugins": {"entries": {PLUGIN_ID: {"settings": dict(DEFAULT_SETTINGS)}}},
}


def default_home() -> Path:
    return Path(os.environ.get("CINEO_HOME", "~/.cineo")).expanduser()


def _merge(defaults: dict[str, Any], value: Any) -> dict[str, Any]:
    """Keep user keys; fill missing defaults; never drop unknown settings."""
    result = dict(defaults)
    if not isinstance(value, dict):
        return result
    for key, item in value.items():
        if isinstance(item, dict) and isinstance(result.get(key), dict):
            result[key] = _merge(result[key], item)
        else:
            result[key] = item
    return result


def atomic_write(path: Path, data: bytes, mode: int = 0o600) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp = tempfile.mkstemp(dir=str(path.parent), prefix=f".{path.name}.")
    try:
        with os.fdopen(fd, "wb") as handle:
            handle.write(data)
            handle.flush()
            os.fsync(handle.fileno())
        os.chmod(tmp, mode)
        os.replace(tmp, path)
        try:
            dir_fd = os.open(path.parent, os.O_RDONLY)
            try:
                os.fsync(dir_fd)
            finally:
                os.close(dir_fd)
        except OSError:
            pass
    except BaseException:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise


def read_config_file(path: Path) -> dict[str, Any]:
    """Return the merged config; an unreadable file reads as defaults."""
    try:
        raw = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError, UnicodeError):
        raw = {}
    return _merge(DEFAULT_CONFIG, raw)


class Config:
    """The process config. ``home`` is fixed for the process; settings are read fresh."""

    def __init__(self, home: Path | str | None = None) -> None:
        self.home = Path(home).expanduser() if home is not None else default_home()
        self.home = self.home.resolve()
        self.path = self.home / "config.json"

    @classmethod
    def load(cls, home: Path | str | None = None) -> "Config":
        return cls(home)

    def reload(self) -> dict[str, Any]:
        return read_config_file(self.path)

    @property
    def data(self) -> dict[str, Any]:
        return self.reload()

    @property
    def host(self) -> str:
        server = self.data.get("server")
        value = server.get("host") if isinstance(server, dict) else None
        return value if isinstance(value, str) and value else DEFAULT_HOST

    @property
    def port(self) -> int:
        server = self.data.get("server")
        value = server.get("port") if isinstance(server, dict) else None
        return value if isinstance(value, int) and 0 < value < 65536 else DEFAULT_PORT

    @property
    def open_browser(self) -> bool:
        server = self.data.get("server")
        value = server.get("open_browser") if isinstance(server, dict) else None
        return value is True

    @property
    def settings(self) -> dict[str, Any]:
        plugins = self.data.get("plugins")
        entries = plugins.get("entries") if isinstance(plugins, dict) else None
        entry = entries.get(PLUGIN_ID) if isinstance(entries, dict) else None
        settings = entry.get("settings") if isinstance(entry, dict) else None
        return settings if isinstance(settings, dict) else {}

    def setting(self, key: str) -> Any:
        return self.settings.get(key)

    def set_setting(self, key: str, value: Any) -> None:
        """The settings door: atomic write, no cache. ``None`` removes; "" is kept as a clear."""
        if not isinstance(key, str) or not key or len(key) > 80 or not key.replace("_", "").isalnum():
            raise ValueError("invalid setting key")
        data = self.reload()
        plugins = data.setdefault("plugins", {})
        entries = plugins.setdefault("entries", {})
        entry = entries.setdefault(PLUGIN_ID, {})
        settings = entry.setdefault("settings", {})
        if value is None:
            settings.pop(key, None)
        else:
            # Keep "" as an explicit clear: the core reads empty as "not set".
            settings[key] = value
        payload = json.dumps(data, ensure_ascii=False, indent=2, sort_keys=True).encode("utf-8") + b"\n"
        atomic_write(self.path, payload)

    def save(self, data: dict[str, Any] | None = None) -> None:
        payload = json.dumps(data if data is not None else self.data, ensure_ascii=False, indent=2,
                             sort_keys=True).encode("utf-8") + b"\n"
        atomic_write(self.path, payload)

    def ensure_file(self) -> None:
        if not self.path.exists():
            self.save(dict(DEFAULT_CONFIG))

    def environment(self) -> dict[str, str]:
        """Environment the existing core needs before it is imported."""
        return {
            "CINEO_HOME": str(self.home),
            # Records (approved folders, job authors, caches) must not fall back
            # to /tmp on Linux.
            "LOCALAPPDATA": str(self.home),
            # The Image/Film caller gate accepts this local principal.
            "CINEO_STANDALONE": "1",
        }

    def apply_environment(self) -> None:
        for key, value in self.environment().items():
            os.environ[key] = value
