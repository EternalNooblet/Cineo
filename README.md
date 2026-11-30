# Cineo

Cineo is the standalone local build of Continuo: one process serves the existing
Python core, the MCP surface, and (in Phase 2) a browser control room.

This repository is a hard fork. The upstream core lives in `core/` as a
documented snapshot; see `UPSTREAM.md` for the exact mapping. It is a derivative
work under the upstream MIT license.

## Phase 1 status

Done and verified:

- MCP streamable HTTP at `/mcp`, protected by the same bearer token as the CLI.
- All 201 headless route tools exposed, plus 7 composites: `brief`, `wait`,
  `script_apply`, `media_import`, `export`, `artifact_path`, `help`.
- Compact tool descriptions and annotations; full documentation is available
  through `cineo://docs/tools/<name>` and `help`.
- `full` and `core` profiles (`CINEO_MCP_PROFILE=full|core`).
- Resources for capabilities, projects, jobs, project brief/script/timeline,
  media refs, tool docs, bundled skills, and the tool catalog.
- Bundled skills under `core/skills/`.
- `cineo mcp-config` prints the OpenCode config block.
- Phase 0 still works: loopback auth, CSRF, state, project create/list, health,
  single-instance lock, and clean shutdown.

MCP wire names are unprefixed (`projects_list`); OpenCode exposes them as
`cineo_projects_list`. The full profile lists 201 route tools and costs more
context; use `CINEO_MCP_PROFILE=core` for about 45 high-value tools.

Not in Phase 1: folder routes, media streaming, SSE, the Astro UI, and the
standalone caller principal. Those are later phases in
`docs/cineo-local-plan-astro.md`.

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
.venv/bin/python -m local.cineo mcp-config    # OpenCode MCP block
.venv/bin/python -m local.cineo migrate --from ~/.hermes
```

## OpenCode

```sh
.venv/bin/cineo serve
export CINEO_TOKEN="$(.venv/bin/cineo token)"
.venv/bin/cineo mcp-config        # merge under mcp.servers in opencode.json
opencode mcp list                 # should report cineo connected
```

Copy or link `core/skills/*` into the OpenCode skills directory (or add the
directory to `skills` in OpenCode config).

## Bun (Phase 2 tooling)

Bun is installed inside the project at `.bun/bin/bun` (1.4.5), not globally:

```sh
export PATH="$PWD/.bun/bin:$PATH"
export BUN_INSTALL_CACHE_DIR="$PWD/.bun/cache"
bun --version
```

The binary and cache are ignored by Git.

## Tests

```sh
.venv/bin/python -m pytest tests -q
```

The suite covers the MCP handshake, bearer rejection, all 201 tools, composites,
resources, a sample-film script/timeline/export flow, artifact paths, and the
Phase 0 auth/state behavior. FastAPI is pinned to 0.130.0 because newer releases
wrap included routers and break the core's flat tool catalog; see `UPSTREAM.md`.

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
