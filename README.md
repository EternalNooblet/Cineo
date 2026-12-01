# Cineo

<p align="center">
  <a href="previews/lighthouse-dusk.mp4">
    <img src="previews/lighthouse-dusk.png" width="640" alt="A lighthouse on a rocky shore at dusk under an orange sky" />
  </a>
</p>
<p align="center">
  <a href="previews/lighthouse-dusk.mp4">Watch the local Wan 2.2 test clip</a> · silent · 1.4 s
</p>

Cineo is the standalone local build of [Continuo](https://github.com/realartsbro/continuo):
one process serves the existing Python core, the MCP surface, and the browser
control room.

This repository is a hard fork. The upstream core lives in `core/` as a
documented snapshot; see [UPSTREAM.md](UPSTREAM.md) for the exact mapping. It is
a derivative work under the upstream MIT license.

## Thank you, Continuo

Cineo exists because of [Continuo](https://github.com/realartsbro/continuo),
created by [Arts Bro](https://github.com/realartsbro). The screenplay model, the
timeline algebra, the audio engine, the previz rules, the generation workflows
and most of what makes this app useful were designed and built there first.
Thank you for making it and for releasing it under the MIT license. Any bugs
here are Cineo's; the good ideas are Continuo's.

- [Original Continuo repository](https://github.com/realartsbro/continuo)
- [Upstream provenance and pinned commit](UPSTREAM.md)
- [Upstream MIT license](core/LICENSE)

<p align="center">
  <a href="previews/lighthouse-dusk.mp4">
    <img src="previews/lighthouse-dusk.png" width="640" alt="A lighthouse on a rocky shore at dusk under an orange sky" />
  </a>
</p>
<p align="center">
  <a href="previews/lighthouse-dusk.mp4">Lighthouse at dusk — Wan 2.2 test clip (MP4, silent)</a>
</p>

## Phase 4 status

Done and verified:

- Full Fountain editor at `/script`: CodeMirror 6 with Fountain line styling,
  whole-script saves guarded by the script revision, scene navigation, page and
  line facts.
- Visual timeline editor at `/timeline`: canvas ruler and tracks, select,
  drag-to-move, edge trim, split, delete, markers, zoom and cut switching.
- Audio mixing in the cut: waveforms, clip gain and fades, track gain, mute,
  solo, automatic ducking, and Web Audio audition at the mixed gain.
- Previz at `/previz`: Three.js set and figures, shot cameras and frustums,
  figure drag/pose/name editing, box editing, light and floor controls,
  block-scene from the script, camera-from-view, and agent proposal review.
- Local Wan 2.2 TI2V 5B generation through the installed ComfyUI (silent video).
- Phase 3 remains: generation forms, script scene editing, uploads, exports,
  delivery downloads and the standalone caller principal.
- Phase 2 remains: projects, approved folders, jobs, media, settings, SSE,
  thumbnails and Range streaming.

Not included: the optional OpenCode Desktop panel, and MiniMax H3 generation —
the smallest upstream H3 set is 41 GB and does not fit this host. The image path
and Wan video path are ready.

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
.venv/bin/python -m local.cineo folders list  # approved folders
.venv/bin/python -m local.cineo mcp-config    # OpenCode MCP block
.venv/bin/python -m local.cineo migrate --from ~/.hermes
```

## Web build

The browser app lives in `web/` and builds to `web/dist`:

```sh
cd web
BUN_INSTALL_CACHE_DIR=../.bun/cache ../.bun/bin/bun install
BUN_INSTALL_CACHE_DIR=../.bun/cache ../.bun/bin/bun run check
BUN_INSTALL_CACHE_DIR=../.bun/cache ../.bun/bin/bun run build
```

Rebuild after changing `web/`; `cineo serve` serves the current `web/dist`.
For development, `bun run dev` proxies `/api`, `/events`, `/media` and `/mcp`
to `http://127.0.0.1:8765`.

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

## Browser QA (Playwright + Chrome for Testing)

Playwright's bundled Chromium does not ship H.264/AAC. Install Playwright and a
codec-capable Chrome for Testing under the project:

```sh
./scripts/install-playwright.sh
```

The script installs Playwright into `.venv`, downloads the current stable Chrome
for Testing into `.playwright-browsers/chrome-linux64/`, and verifies H.264, AAC
and VP9 support. The binary and browser cache are ignored by Git.

Use it from a browser test with:

```python
from playwright.sync_api import sync_playwright

with sync_playwright() as p:
    browser = p.chromium.launch(
        executable_path=".playwright-browsers/chrome-linux64/chrome",
        headless=True,
        args=["--no-sandbox"],
    )
```

## Tests

```sh
.venv/bin/python -m pytest tests -q
```

The suite covers the Phase 0 auth/state behavior, the MCP handshake and all 201
tools, a sample-film script/timeline/export flow, folders, the static pages,
media refs, thumbnails, and HTTP Range streaming. FastAPI is pinned to 0.130.0
because newer releases wrap included routers and break the core's flat tool
catalog; see `UPSTREAM.md`.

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
local/cineo/    standalone package: app, auth, config, state, folders, media,
                events, MCP, CLI, shims
web/            Astro + Tailwind + vanilla TypeScript control room
tests/          Phase 0–2 suites
docs/           plans and audit evidence
```
