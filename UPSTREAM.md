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
| core/dashboard/ | dashboard/ | 0b72b1f | none (verbatim subtree) |
| core/agent_tools.py | agent_tools.py | 0b72b1f | none |
| core/LICENSE | LICENSE | 0b72b1f | none |

## Upstream syncs

| Date | Upstream version/commit | Decision | Notes |
|---|---|---|---|
| 2026-11-30 | 1.2.2 / 0b72b1f | initial port | Phase 0 baseline |

## Rejected or deferred upstream files

| Upstream path | Reason |
|---|---|
| desktop/plugin.js | Hermes UI bundle; new Astro UI selected |
| dashboard/generation/paid/ | absent from this checkout |
| __init__.py | Hermes plugin registration; standalone composition is local/ |
| skills/ | Phase 1 (MCP surface) |

## Local changes not present upstream

| Local path | Purpose |
|---|---|
| local/cineo/app.py | standalone FastAPI composition |
| local/cineo/auth.py | loopback cookie/bearer auth |
| local/cineo/config.py | CINEO_HOME config |
| local/cineo/state.py | state layout, runtime file, single-instance lock, migration |
| local/cineo/shims/ | hermes_constants, hermes_cli.config, tools.url_safety, settings door |
| pyproject.toml | dependency pin: FastAPI 0.130.0 keeps `router.routes` flat for the ported `agent_tools` catalog |
| tests/ | Phase 0 smoke suite |
