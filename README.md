# Cineo

Cineo is the standalone local build of Continuo: one process serves the existing
Python core, a browser surface, and (in Phase 1) MCP.

This repository is a hard fork. The upstream core lives in `core/` as a
documented snapshot; see `UPSTREAM.md` for the exact mapping. It is a derivative
work under the upstream MIT license.

## Phase 0 status

Done and verified:

- `cineo serve` starts one loopback process.
- The existing Continuo router is mounted at `/api`.
- `GET /api/health` answers with version, core status, ComfyUI status, ffmpeg,
  and MCP state.
- Browser bootstrap uses a one-time link and an HttpOnly, SameSite=Strict cookie.
- Mutating browser requests require `X-Cineo-CSRF: 1` and a same-origin Origin.
- CLI (and later MCP) use a bearer token stored at `CINEO_HOME/runtime/token` (mode 0600).
- A project can be created and listed through the real core routes.
- A second `cineo serve` on the same state root is refused.
- `runtime.json` is written on startup and removed on shutdown.

Not in Phase 0: folder routes, media streaming, SSE, MCP, the Astro UI, and the
standalone caller principal. Those are later phases in `docs/cineo-local-plan-astro.md`.

## Run

```sh
uv venv .venv
uv pip install --python .venv/bin/python -e .
.venv/bin/python -m local.cineo serve --open
```

State defaults to `~/.cineo`; set `CINEO_HOME` to use another root. The service
binds to loopback only. The ported core is read from `core/`; set `CINEO_CORE`
to point at another checkout.

```sh
.venv/bin/python -m local.cineo open          # fresh sign-in link
.venv/bin/python -m local.cineo doctor        # Python, ffmpeg, ComfyUI, state, port
.venv/bin/python -m local.cineo token         # bearer token
.venv/bin/python -m local.cineo migrate --from ~/.hermes
```

## Tests

```sh
.venv/bin/python -m pytest tests -q
```

The Phase 0 suite also proves the ported core still exposes all 201 route
tools (`agent_tools.schemas_for`). FastAPI is pinned to 0.130.0 because newer
releases wrap included routers and break that flat catalog; see `UPSTREAM.md`.

## Versioning

Cineo uses [Semantic Versioning 2.0.0](https://semver.org/spec/v2.0.0.html):
`MAJOR.MINOR.PATCH`.

- `MAJOR` for incompatible changes.
- `MINOR` for backward-compatible features.
- `PATCH` for backward-compatible fixes.
- Pre-1.0 releases still follow semver; `0.MINOR.PATCH` is current until the
  standalone surface is stable.

The version lives in `local/cineo/__init__.py`, is mirrored in
`pyproject.toml`, and is recorded in `CHANGELOG.md`. Every commit that changes
shipped behavior updates the version and changelog, and release commits are
tagged `vX.Y.Z`. Commit subjects use `feat:`, `fix:`, `docs:`, `test:`,
`refactor:`, `perf:`, `build:`, `ci:`, or `chore:`.

## Layout

```text
core/           ported upstream dashboard and agent_tools (see UPSTREAM.md)
local/cineo/    standalone package: app, auth, config, state, CLI, shims
tests/          Phase 0 smoke suite
docs/           plans and audit evidence
```
