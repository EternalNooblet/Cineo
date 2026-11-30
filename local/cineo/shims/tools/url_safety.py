"""The URL-safety helper the core imports at module load.

Plain ``httpx.AsyncClient`` is enough for a local ComfyUI. It is NOT SSRF-safe:
do not use this shim for arbitrary remote URLs. The only current callers are
the absent paid/GMI path and managed sample downloads.
"""

from __future__ import annotations

from typing import Any

import httpx


def create_ssrf_safe_async_client(
    *,
    timeout: Any = 30.0,
    follow_redirects: bool = False,
    max_redirects: int | None = None,
    **kwargs: Any,
) -> httpx.AsyncClient:
    # httpx has no max_redirects; follow_redirects is the supported switch.
    kwargs.pop("max_redirects", None)
    return httpx.AsyncClient(timeout=timeout, follow_redirects=follow_redirects, **kwargs)


__all__ = ["create_ssrf_safe_async_client"]
