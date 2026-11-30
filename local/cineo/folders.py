"""User-approved folders for the browser control room."""

from __future__ import annotations

import hashlib
import os
import re
from pathlib import Path

from .config import Config


class FolderError(ValueError):
    pass


def _paths(config: Config) -> list[str]:
    value = config.data.get("folders")
    if not isinstance(value, list):
        return []
    return [item for item in value if isinstance(item, str) and item]


def _id(path: str) -> str:
    return hashlib.sha256(path.encode("utf-8")).hexdigest()[:12]


def _check_path(text: str) -> Path:
    if not isinstance(text, str) or not text.strip():
        raise FolderError("A folder path is required")
    raw = text.strip()
    if "\x00" in raw or raw.startswith(("\\\\", "//", "\\\\?\\")):
        raise FolderError("Network and device paths are not allowed")
    path = Path(raw).expanduser()
    if not path.is_absolute():
        raise FolderError("Use an absolute local folder path")
    try:
        path = path.resolve()
    except OSError as exc:
        raise FolderError(f"The folder cannot be resolved: {exc}") from None
    if not path.is_dir():
        raise FolderError("The folder does not exist")
    return path


def list_folders(config: Config) -> list[dict[str, object]]:
    result = []
    for text in _paths(config):
        path = Path(text)
        result.append({
            "id": _id(text),
            "name": path.name or str(path),
            "available": path.is_dir(),
        })
    return result


def add_folder(config: Config, text: str) -> dict[str, object]:
    path = _check_path(text)
    if path.is_relative_to(config.home.resolve()):
        raise FolderError("A folder inside CINEO_HOME cannot hold a project")
    data = config.data
    folders = data.get("folders")
    if not isinstance(folders, list):
        folders = []
    normalized = str(path)
    if normalized not in folders:
        folders.append(normalized)
        data["folders"] = folders
        config.save(data)
    return {"id": _id(normalized), "name": path.name or normalized, "available": True}


def remove_folder(config: Config, folder_id: str) -> bool:
    data = config.data
    folders = data.get("folders")
    if not isinstance(folders, list):
        return False
    kept = [item for item in folders if not (isinstance(item, str) and _id(item) == folder_id)]
    if len(kept) == len(folders):
        return False
    data["folders"] = kept
    config.save(data)
    return True


def resolve_folder(config: Config, folder_id: str) -> Path:
    for text in _paths(config):
        if _id(text) == folder_id:
            path = Path(text)
            if not path.is_dir():
                raise FolderError("The approved folder is no longer available")
            return path
    raise FolderError("Unknown approved folder")


def path_allowed(config: Config, value: str | Path) -> bool:
    try:
        path = Path(value).resolve()
    except OSError:
        return False
    for text in _paths(config):
        try:
            if path == Path(text) or path.is_relative_to(Path(text)):
                return True
        except OSError:
            continue
    return False


def project_folder_name(name: str) -> str:
    text = re.sub(r"[^A-Za-z0-9 ._-]+", "-", (name or "").strip())
    text = text.strip(" .-_")[:80]
    return text or "project"
