# Install Cineo

Cineo is one local process: the Continuo core, the MCP server and the browser
control room. This page is the human install path. For a complete machine build,
including exact model files, hashes and ComfyUI verification, use
[AI-SETUP.md](AI-SETUP.md).

## Rust backend (Phase 1)

The 0.7.0 tree also builds the Rust shell:

```sh
cargo build --release -p cineo
target/release/cineo --home "$HOME/.cineo-rust" serve --port 8765
```

The shell serves the web app, auth, health, SSE, capabilities, runtime and
approved folders. Every other route proxies to the Python reference while Phases
2-10 are ported. Set the sidecar address:

```sh
export CINEO_PYTHON_URL="http://127.0.0.1:8766"
```

Run the Python sidecar with the same service token as the Rust shell
(`CINEO_TOKEN`). The proxy replaces the browser cookie with that bearer, so the
sidecar never needs the browser session.

## Before you start

- Linux x86_64, with an NVIDIA GPU and driver for local generation.
- Python 3.11 or newer.
- `ffmpeg` and `ffprobe` on `PATH`.
- [uv](https://docs.astral.sh/uv/) for the Python environment.
- Bun for the web build, installed inside the repository.
- A local ComfyUI with the Qwen-Image 2.1 and Wan 2.2 model files. Exact
  downloads, folder names and hashes are in
  [AI-SETUP.md](AI-SETUP.md#5-download-the-model-files).
- About 60 GB of disk for the app, ComfyUI and both model sets.

## Clone and install

```sh
git clone https://github.com/EternalNooblet/Cineo.git
cd Cineo
uv venv .venv
uv pip install --python .venv/bin/python -e .
```

## Build the web app

The browser app lives in `web/` and builds to `web/dist`. Bun is installed
inside the repository:

```sh
export BUN_INSTALL="$PWD/.bun"
curl -fsSL https://bun.sh/install.sh | bash -s -- bun-v1.4.5
cd web
BUN_INSTALL_CACHE_DIR=../.bun/cache ../.bun/bin/bun install
BUN_INSTALL_CACHE_DIR=../.bun/cache ../.bun/bin/bun run check
BUN_INSTALL_CACHE_DIR=../.bun/cache ../.bun/bin/bun run build
```

Rebuild after changing `web/`; `cineo serve` serves the current `web/dist`.
For development, `bun run dev` proxies `/api`, `/events`, `/media` and `/mcp`
to `http://127.0.0.1:8765`.

## Run

Point Cineo at ComfyUI, then start it:

```sh
export FILM_SUITE_COMFY_URL="http://127.0.0.1:8188"
export FILM_SUITE_COMFY_ROOT="$HOME/ComfyUI"
export CINEO_HOME="$HOME/.cineo"

.venv/bin/cineo serve --open
```

State defaults to `~/.cineo`; set `CINEO_HOME` to use another root. The service
binds to loopback only. The ported core is read from `core/`; set `CINEO_CORE`
to point at another checkout.

The first start prints a one-time sign-in URL. After that:

```sh
.venv/bin/cineo open          # fresh sign-in link
.venv/bin/cineo doctor        # Python, ffmpeg, ComfyUI, state, port
.venv/bin/cineo token         # bearer token
.venv/bin/cineo folders list  # approved folders
.venv/bin/cineo mcp-config    # OpenCode MCP block
.venv/bin/cineo migrate --from ~/.hermes
```

Approve a folder for projects, then create the first project in the browser:

```sh
mkdir -p "$HOME/Films"
.venv/bin/cineo folders add "$HOME/Films"
```

## OpenCode

```sh
.venv/bin/cineo serve
export CINEO_TOKEN="$(.venv/bin/cineo token)"
.venv/bin/cineo mcp-config        # merge under mcp.servers in opencode.json
opencode mcp list                 # should report cineo connected
```

Copy or link `core/skills/*` into the OpenCode skills directory, or add the
directory to `skills` in the OpenCode config.

## Development tooling

Local Bun, Playwright and codec-capable Chrome setup:
[docs/development.md](docs/development.md).

The installer supports Linux x86_64 only and places Chrome for Testing in
`.playwright-browsers/chrome-linux64/chrome`.

## Tests

```sh
.venv/bin/python -m pytest tests -q
```

The suite covers auth/state behavior, the MCP handshake and all 201 tools, a
sample-film script/timeline/export flow, folders, the static pages, media refs,
thumbnails, and HTTP Range streaming. FastAPI is pinned to 0.130.0 because
newer releases wrap included routers and break the core's flat tool catalog;
see [UPSTREAM.md](UPSTREAM.md).

## Layout

```text
core/           ported upstream dashboard and agent_tools (see UPSTREAM.md)
local/cineo/    standalone package: app, auth, config, state, folders, media,
                events, MCP, CLI, shims
web/            Astro + Tailwind + vanilla TypeScript control room
tests/          test suites
docs/           plans, development setup and audit evidence
```

## Where to go next

- Complete machine setup, exact model files and verification:
  [AI-SETUP.md](AI-SETUP.md)
- Upstream origin and pinned commit: [UPSTREAM.md](UPSTREAM.md)
- Original Continuo: <https://github.com/realartsbro/continuo>
