"""Cineo standalone local service.

Phase 0: one process serves the existing Continuo router under ``/api``, a
health/capabilities surface, and loopback cookie/bearer authentication.
"""

VERSION = "0.52.0"
UPSTREAM_VERSION = "1.2.2"
UPSTREAM_COMMIT = "0b72b1f"

__all__ = ["VERSION", "UPSTREAM_VERSION", "UPSTREAM_COMMIT"]
