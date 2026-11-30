"""State layout, runtime advertisement, single-instance lock, and migration."""

from __future__ import annotations

import hashlib
import json
import os
import shutil
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from .config import atomic_write

LEGACY_ID = "flux3-console"
PLUGIN_ID = "film-suite"


class StateError(RuntimeError):
    pass


class AlreadyRunning(StateError):
    pass


@dataclass(frozen=True)
class Layout:
    home: Path

    @property
    def runtime(self) -> Path:
        return self.home / "runtime"

    @property
    def runtime_file(self) -> Path:
        return self.home / "runtime.json"

    @property
    def token_file(self) -> Path:
        return self.runtime / "token"

    @property
    def bootstrap_file(self) -> Path:
        return self.runtime / "bootstrap"

    @property
    def lock_file(self) -> Path:
        return self.runtime / "instance.lock"

    @property
    def logs(self) -> Path:
        return self.home / "logs"

    @property
    def plugin_data(self) -> Path:
        return self.home / "plugin-data" / PLUGIN_ID

    @property
    def records(self) -> Path:
        return self.home / "hermes" / PLUGIN_ID

    @property
    def scratch(self) -> Path:
        return self.home / "scratch"

    def create(self) -> None:
        self.check_conflicts()
        self.home.mkdir(parents=True, exist_ok=True, mode=0o700)
        try:
            os.chmod(self.home, 0o700)
        except OSError:
            pass
        for folder in (self.runtime, self.logs, self.scratch):
            folder.mkdir(parents=True, exist_ok=True, mode=0o700)
        # Never create the current id root beside a legacy one: state_root()
        # would then fail closed on two authorities.
        for parent in (self.home / "plugin-data", self.home / "hermes"):
            if (parent / LEGACY_ID).exists() and not (parent / PLUGIN_ID).exists():
                continue
            (parent / PLUGIN_ID).mkdir(parents=True, exist_ok=True, mode=0o700)

    def check_conflicts(self) -> None:
        for parent in (self.home / "plugin-data", self.home / "hermes"):
            old = parent / LEGACY_ID
            new = parent / PLUGIN_ID
            if old.exists() and new.exists():
                raise StateError(
                    f"both legacy and current state exist under {parent}; "
                    "reconcile them explicitly (no automatic merge)"
                )


def write_runtime(layout: Layout, payload: dict[str, Any]) -> None:
    body = json.dumps(payload, ensure_ascii=False, indent=2, sort_keys=True).encode("utf-8") + b"\n"
    atomic_write(layout.runtime_file, body)


def read_runtime(layout: Layout) -> dict[str, Any] | None:
    try:
        data = json.loads(layout.runtime_file.read_text(encoding="utf-8"))
    except (OSError, ValueError, UnicodeError):
        return None
    return data if isinstance(data, dict) else None


def clear_runtime(layout: Layout) -> None:
    try:
        layout.runtime_file.unlink()
    except FileNotFoundError:
        pass


class SingleInstanceLock:
    """One process per CINEO_HOME, held for the life of the server."""

    def __init__(self, layout: Layout) -> None:
        self.layout = layout
        self._handle: Any = None

    def acquire(self) -> "SingleInstanceLock":
        self.layout.runtime.mkdir(parents=True, exist_ok=True)
        handle = open(self.layout.lock_file, "a+b")
        try:
            if os.name == "nt":
                import msvcrt

                handle.seek(0)
                msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
            else:
                import fcntl

                fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError:
            handle.close()
            raise AlreadyRunning(f"Cineo is already serving from {self.layout.home}") from None
        handle.seek(0)
        handle.truncate()
        handle.write(str(os.getpid()).encode("ascii"))
        handle.flush()
        self._handle = handle
        return self

    def release(self) -> None:
        handle, self._handle = self._handle, None
        if handle is None:
            return
        try:
            if os.name == "nt":
                import msvcrt

                handle.seek(0)
                msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)
            else:
                import fcntl

                fcntl.flock(handle.fileno(), fcntl.LOCK_UN)
        except OSError:
            pass
        finally:
            handle.close()

    def __enter__(self) -> "SingleInstanceLock":
        return self.acquire()

    def __exit__(self, *exc: Any) -> None:
        self.release()


def _tree_digest(root: Path) -> dict[str, str]:
    digest: dict[str, str] = {}
    for path in sorted(root.rglob("*")):
        if path.is_file() and not path.is_symlink():
            rel = str(path.relative_to(root))
            hasher = hashlib.sha256()
            with path.open("rb") as handle:
                for chunk in iter(lambda: handle.read(1024 * 1024), b""):
                    hasher.update(chunk)
            digest[rel] = hasher.hexdigest()
    return digest


def _reject_symlinks(root: Path) -> None:
    for path in root.rglob("*"):
        if path.is_symlink():
            raise StateError(f"migration refuses a symlink: {path}")


def migrate(from_home: Path | str, to_home: Path | str) -> dict[str, Any]:
    """Copy legacy state into CINEO_HOME; never move, never merge two roots."""
    source = Path(from_home).expanduser().resolve()
    target = Path(to_home).expanduser().resolve()
    if not source.is_dir():
        raise StateError(f"source home does not exist: {source}")
    if source == target or target.is_relative_to(source):
        raise StateError("the destination must be outside the source home")
    target.mkdir(parents=True, exist_ok=True, mode=0o700)
    layout = Layout(target)
    layout.check_conflicts()
    for name in ("plugin-data", "hermes"):
        if (source / name / LEGACY_ID).exists() and (source / name / PLUGIN_ID).exists():
            raise StateError(
                f"both {LEGACY_ID} and {PLUGIN_ID} exist under {source / name}; "
                "reconcile them before migrating"
            )

    copied: list[str] = []
    for name in ("plugin-data", "hermes"):
        src = source / name
        if not src.is_dir():
            continue
        for plugin_id in (LEGACY_ID, PLUGIN_ID):
            leaf = src / plugin_id
            if not leaf.is_dir():
                continue
            dest = target / name / plugin_id
            if dest.exists():
                raise StateError(f"destination already exists: {dest}")
            # Refuse a second id root beside an existing one.
            sibling = target / name / (PLUGIN_ID if plugin_id == LEGACY_ID else LEGACY_ID)
            if sibling.exists():
                raise StateError(f"refusing to create both {LEGACY_ID} and {PLUGIN_ID} under {target / name}")
            _reject_symlinks(leaf)
            staging = target / name / f".migrate-{plugin_id}-{int(time.time())}"
            try:
                shutil.copytree(leaf, staging, symlinks=False)
                before = _tree_digest(leaf)
                after = _tree_digest(staging)
                if before != after:
                    raise StateError(f"checksum verification failed for {leaf}")
                staging.rename(dest)
            except BaseException:
                shutil.rmtree(staging, ignore_errors=True)
                raise
            copied.append(str(dest))

    if not copied:
        raise StateError("no plugin state found in the source home")
    return {
        "source": str(source),
        "destination": str(target),
        "copied": copied,
        "backup": str(source),
        "note": "source was copied, not moved; it remains the backup",
    }
