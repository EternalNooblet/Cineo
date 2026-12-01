# Upstream Provenance

- Upstream project: Continuo
- Upstream URL: https://github.com/realartsbro/continuo
- Upstream license: MIT
- Pinned upstream version: 1.2.2
- Pinned upstream commit: 0b72b1f
- Initial port date: 2026-11-30
- Reference checkout: `../original-continuo` (read-only; never committed)

## Ported files

| Local path | Upstream path | Upstream commit | Local changes |
|---|---|---|---|
| core/dashboard/ | dashboard/ | 0b72b1f | caller_scope.py: `cineo_standalone` principal branch |
| core/agent_tools.py | agent_tools.py | 0b72b1f | none |
| core/skills/ | skills/ | 0b72b1f | names and IDs adapted for Cineo/OpenCode (`cineo_*`, `cineo:`) |
| core/LICENSE | LICENSE | 0b72b1f | none |

## Upstream syncs

| Date | Upstream version/commit | Decision | Notes |
|---|---|---|---|
| 2026-11-30 | 1.2.2 / 0b72b1f | initial port | Phase 0 baseline |
| 2026-11-30 | 1.2.2 / 0b72b1f | Phase 1 | skills ported; MCP surface added locally |
| 2026-11-30 | 1.2.2 / 0b72b1f | Phase 2 | browser control room, folders, media refs, SSE added locally |
| 2026-11-30 | 1.2.2 / 0b72b1f | Phase 3 | generation UI, script edit, timeline, deliver, uploads, caller principal |

## Rejected or deferred upstream files

| Upstream path | Reason |
|---|---|
| desktop/plugin.js | Hermes UI bundle; new Astro UI selected |
| dashboard/generation/paid/ | absent from this checkout |
| __init__.py | Hermes plugin registration; standalone composition is local/ |

## Local changes not present upstream

| Local path | Purpose |
|---|---|
| local/cineo/app.py | standalone FastAPI composition |
| local/cineo/mcp.py | MCP server, dispatch, composites and resources |
| local/cineo/catalog.py | compact tool catalog and annotations |
| local/cineo/folders.py | approved-folder management |
| local/cineo/media.py | opaque media refs, thumbnails, Range streaming |
| local/cineo/events.py | SSE bus bridged from core film events |
| web/ | Astro control room |
| core/dashboard/studio_core/image_core/caller_scope.py | `cineo_standalone` caller principal |
| local/cineo/auth.py | loopback cookie/bearer auth |
| local/cineo/config.py | CINEO_HOME config |
| local/cineo/state.py | state layout, runtime file, single-instance lock, migration |
| local/cineo/shims/ | hermes_constants, hermes_cli.config, tools.url_safety, settings door |
| pyproject.toml | dependency pin: FastAPI 0.130.0 keeps `router.routes` flat for the ported `agent_tools` catalog |
| tests/ | Phase 0 and Phase 1 suites |
