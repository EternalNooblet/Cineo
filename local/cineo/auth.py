"""Loopback auth for the browser (cookie) and MCP/CLI (bearer token)."""

from __future__ import annotations

import hmac
import os
import secrets
import stat
import threading
import time
from pathlib import Path
from urllib.parse import urlsplit

from .config import atomic_write
from .state import Layout

COOKIE_NAME = "cineo_session"
CSRF_HEADER = "X-Cineo-CSRF"
SESSION_TTL_SECONDS = 12 * 60 * 60
BOOTSTRAP_TTL_SECONDS = 5 * 60


class Auth:
    def __init__(
        self,
        layout: Layout,
        *,
        token_override: str | None = None,
        session_ttl: int = SESSION_TTL_SECONDS,
        bootstrap_ttl: int = BOOTSTRAP_TTL_SECONDS,
    ) -> None:
        self.layout = layout
        self.session_ttl = session_ttl
        self.bootstrap_ttl = bootstrap_ttl
        self._token_override = token_override
        self._token: str | None = None
        self._sessions: dict[str, float] = {}
        self._bootstrap: dict[str, float] = {}
        self._lock = threading.Lock()

    # -- service token -----------------------------------------------------
    @property
    def token(self) -> str:
        if self._token is None:
            self._token = self._load_token()
        return self._token

    def _load_token(self) -> str:
        if self._token_override:
            return self._token_override
        env = os.environ.get("CINEO_TOKEN", "")
        if env:
            return env
        path = self.layout.token_file
        try:
            value = path.read_text(encoding="utf-8").strip()
        except OSError:
            value = ""
        if value:
            self._restrict(path)
            return value
        value = secrets.token_urlsafe(32)
        path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
        atomic_write(path, (value + "\n").encode("utf-8"), 0o600)
        return value

    @staticmethod
    def _restrict(path: Path) -> None:
        try:
            mode = stat.S_IMODE(path.stat().st_mode)
            if mode != 0o600:
                os.chmod(path, 0o600)
        except OSError:
            pass

    def validate_bearer(self, header: str | None) -> bool:
        if not header:
            return False
        prefix = "Bearer "
        if not header.startswith(prefix):
            return False
        return hmac.compare_digest(header[len(prefix):].strip(), self.token)

    # -- bootstrap ---------------------------------------------------------
    def new_bootstrap(self) -> str:
        token = secrets.token_urlsafe(24)
        with self._lock:
            now = time.monotonic()
            self._bootstrap = {key: exp for key, exp in self._bootstrap.items() if exp > now}
            self._bootstrap[token] = now + self.bootstrap_ttl
        return token

    def consume_bootstrap(self, token: str | None) -> bool:
        if not token:
            return False
        with self._lock:
            expiry = self._bootstrap.pop(token, None)
        return expiry is not None and expiry > time.monotonic()

    # -- sessions ----------------------------------------------------------
    def create_session(self) -> str:
        session = secrets.token_urlsafe(32)
        with self._lock:
            now = time.monotonic()
            self._sessions = {key: exp for key, exp in self._sessions.items() if exp > now}
            self._sessions[session] = now + self.session_ttl
        return session

    def validate_session(self, session: str | None) -> bool:
        if not session:
            return False
        with self._lock:
            expiry = self._sessions.get(session)
            if expiry is None:
                return False
            if expiry <= time.monotonic():
                self._sessions.pop(session, None)
                return False
            return True

    def revoke_session(self, session: str | None) -> None:
        if not session:
            return
        with self._lock:
            self._sessions.pop(session, None)

    # -- request checks ----------------------------------------------------
    @staticmethod
    def host_allowed(host_header: str | None, allowed: set[str] | frozenset[str]) -> bool:
        if not host_header:
            return False
        try:
            hostname = urlsplit(f"//{host_header}").hostname
        except ValueError:
            return False
        return bool(hostname and hostname.lower() in allowed)

    @staticmethod
    def origin_matches(origin: str | None, scheme: str, host_header: str | None) -> bool:
        """A browser Origin is the request's exact scheme/host/port, not just the hostname."""
        if not origin:
            return True  # a non-browser client; the CSRF header still applies
        if not host_header:
            return False
        try:
            got = urlsplit(origin)
            expected = urlsplit(f"{scheme}://{host_header}")
            default = {"http": 80, "https": 443}
            got_port = got.port or default.get(got.scheme)
            expected_port = expected.port or default.get(expected.scheme)
            return (
                got.scheme == expected.scheme
                and (got.hostname or "").lower() == (expected.hostname or "").lower()
                and got_port == expected_port
            )
        except ValueError:
            return False
