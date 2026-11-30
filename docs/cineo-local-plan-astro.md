# Cineo — Browser-First Plan with Astro, Tailwind, and Bun

Status: implementation plan, 2026-11-30. Based on the audit already gathered; no additional project files were read for this plan.

## 0. Decisions locked

- **Browser-only GUI.** No Electron, no Tauri, no OpenCode Desktop, no Hermes Desktop.
- **Release 1 UI stack: Astro + vanilla TypeScript + Tailwind.** No React, no Preact, no Svelte, no Solid, no Vue, no Lit, no Alpine. Astro pages plus vanilla TypeScript islands only.
- **Bun only.** `bun` for install, scripts, tests, and `bunx` for tooling. No npm, no `npx`, no `package-lock.json`.
- **Static Astro output.** `astro build` produces static files served by FastAPI. No Node runtime in production.
- **Existing Python core stays.** Do not rewrite the 127k-line route layer. Add a thin application layer around it.
- **Richer MCP is a first-class product surface.** Expose all 201 headless tools, plus resources and composite helpers. Exclude the 11 page-bridge tools.
- **OpenCode CLI is the first agentic consumer.** No OpenCode plugin package in pass 1. A remote MCP endpoint plus skills is enough.
- **Server owns files and folders.** The browser never needs absolute paths. Folder approval is a CLI/user action, never an MCP action.
- **One process.** Browser, API, MCP, and background jobs share stores, locks, and queues. A second instance is refused.
- **Authorship.** Browser actions are `artist`; MCP actions use the existing agent path. Keep the internal `hermes` value for now and label it “Agent” in the new UI. Migrate the database only if necessary.

---

## 1. Target architecture

```text
cineo serve
  ├─ /                       Astro static build (control room)
  ├─ /api/*                  existing core routes + new host routes
  ├─ /mcp                    MCP over streamable HTTP
  ├─ /media/stream/*         Range-capable video/audio
  ├─ /events                 SSE for browser updates
  ├─ /auth/*                 browser bootstrap + session cookie
  └─ background threads      existing take line, publication, exports
```

One local service, one port, one state root, one token. The browser and MCP are two clients of the same backend.

### Process model

- FastAPI app mounts the existing core router under `/api`.
- FastAPI serves the Astro build from `web/dist`.
- The MCP endpoint is mounted in the same ASGI app.
- Background jobs run in the same Python process.
- The browser uses a cookie; MCP uses a bearer token.
- A runtime file advertises the port, pid, and token location.

### Why static Astro

- No second server to run.
- No Node in production.
- No SSR secrets or server-side session complexity.
- The API is already JSON-over-HTTP.
- Astro pages are static; project IDs live in query strings, not build-time routes.

Do **not** use Astro SSR or the Node adapter for pass 1.

---

## 2. Repository layout

Add a new `local/` tree; leave `dashboard/`, `desktop/`, and the Hermes plugin entrypoint untouched.

```text
local/
  cineo/
    __init__.py
    __main__.py
    app.py                 FastAPI composition
    cli.py                 `cineo` command
    config.py              CINEO_HOME, config.json, runtime.json
    auth.py                cookie, bearer, CSRF, Host checks
    folders.py             approved roots, browse, grants
    media.py               Range streaming, refs, codec facts
    events.py              SSE bus
    mcp.py                 MCP catalog + server
    catalog.py             compact MCP descriptions/annotations
    state.py               state-root and migration helpers
    shims/
      hermes_constants.py
      hermes_cli/
        __init__.py
        config.py
      tools/
        __init__.py
        url_safety.py
  web/
    package.json
    bun.lock
    astro.config.mjs
    tsconfig.json
    src/
      layouts/Shell.astro
      pages/index.astro
      pages/project.astro
      pages/script.astro
      pages/jobs.astro
      pages/media.astro
      pages/generate.astro
      pages/deliver.astro
      pages/settings.astro
      pages/login.astro
      components/
        ProjectBar.astro
        JobList.astro
        MediaGrid.astro
        Toast.astro
        EmptyState.astro
        Spinner.astro
      lib/
        api.ts
        session.ts
        events.ts
        format.ts
        media.ts
        jobs.ts
      scripts/
        app.ts
        project.ts
        script.ts
        jobs.ts
        media.ts
        generate.ts
        deliver.ts
        settings.ts
      styles/global.css
  tests/
    test_app.py
    test_auth.py
    test_folders.py
    test_mcp_catalog.py
    test_media.py
    test_state_migration.py
```

`web/` is not loaded by the Python package at import time. It is built separately and copied or mounted at runtime.

---

## 3. Python application layer

### 3.1 Composition

`local/cineo/app.py` owns:

1. Load config.
2. Resolve `CINEO_HOME`.
3. Install shims in `sys.modules`.
4. Seed the settings door.
5. Import `dashboard/plugin_api.py` by path and register that module in `sys.modules`.
6. Create the FastAPI app.
7. Include `api.router` under `/api`.
8. Add auth, folders, media, events, MCP, and static routes.
9. Run router startup handlers.
10. Write `runtime.json`.
11. Serve.

Important: `agent_tools.backend_api()` reuses a mounted `plugin_api` module if it can find one by `__file__`. Register the same module object in `sys.modules` and pass that same object to `schemas_for(api)` and `handlers_for(api)`. Two copies mean duplicate stores, locks, and background threads.

### 3.2 Shims

Minimum shims:

`local/cineo/shims/hermes_constants.py`

```python
from pathlib import Path
import os

def get_hermes_home() -> Path:
    return Path(os.environ.get("CINEO_HOME", Path.home() / ".cineo")).expanduser()

def get_scratch_dir() -> Path:
    path = get_hermes_home() / "scratch"
    path.mkdir(parents=True, exist_ok=True)
    return path
```

`local/cineo/shims/tools/url_safety.py`

- Must provide `create_ssrf_safe_async_client` with the same call shape used by the routes.
- Observed usage accepts `timeout`, `follow_redirects`, and `max_redirects`, and returns an async context manager compatible with `httpx.AsyncClient`.
- For local-only use, a plain `httpx.AsyncClient` is enough for local ComfyUI, but it is not SSRF-safe. Do not reuse it for arbitrary remote URLs.
- The only current callers are the absent paid/GMI path and managed sample downloads. Keep the helper isolated so it can be replaced with a real SSRF-safe implementation later.

`local/cineo/shims/hermes_cli/config.py`

- Provide `load_config_readonly()` returning the shape the existing readers expect:
  `{"plugins": {"entries": {"film-suite": {"settings": {...}}}}}`.
- Read `CINEO_HOME/config.json`.
- Do not cache without invalidation; `comfy_endpoint.plugin_setting` calls the reader on every access, and the settings page expects a fresh read after save.

`hermes_cli/plugin_events` and `hermes_cli/dashboard_auth` can stay absent. The event helper is guarded and becomes a no-op. The hosted-session branch is not used in a local single-user build.

### 3.3 Config

Use `CINEO_HOME/config.json` as the source of truth:

```json
{
  "server": {
    "host": "127.0.0.1",
    "port": 8765,
    "open_browser": true
  },
  "auth": {
    "token_file": "runtime/token"
  },
  "folders": [
    "/home/user/Films"
  ],
  "plugins": {
    "entries": {
      "film-suite": {
        "settings": {
          "comfy_url": "http://127.0.0.1:8188",
          "comfy_root": "/opt/ComfyUI",
          "comfy_models": "/mnt/models",
          "unload_after_minutes": 10
        }
      }
    }
  }
}
```

- Environment overrides win as they do today: `FILM_SUITE_COMFY_URL`, `FILM_SUITE_COMFY_ROOT`, `FILM_SUITE_COMFY_MODELS`, `CINEO_HOME`, `CINEO_TOKEN`.
- The settings write route calls `sys.modules["film_suite_settings_door"].set_config(key, value)`. Seed that module at startup with a writer that updates `config.json` atomically (write temp, fsync, replace) and invalidates any cache.
- Do not write settings into a Hermes config file.

### 3.4 State root and migration

Two roots exist in the current code:

- Private plugin stores: `state_root(get_hermes_home() / "plugin-data")`.
- Machine-local records: `records_base() / "hermes"`.

For standalone, set:

```text
CINEO_HOME=/home/user/.local/share/cineo
LOCALAPPDATA=/home/user/.local/share/cineo
```

Expected layout:

```text
CINEO_HOME/
  config.json
  runtime.json
  runtime/token
  logs/
  plugin-data/film-suite/...       # private stores
  hermes/film-suite/...            # records, grants, caches, engines
```

`state_root` may choose `flux3-console` for legacy data. If both `flux3-console` and `film-suite` exist under the same parent, it raises `MigrationConflict`. Do not merge automatically.

Add `cineo migrate --from <hermes-home>`:

- Detect both trees.
- Copy, never move, into `CINEO_HOME`.
- Verify checksums.
- Refuse if the destination already has both legacy and current roots.
- Print the exact directories written.
- Keep a backup path.

On Linux, `records_base()` falls back to the temp folder without `LOCALAPPDATA`. The launcher must set it or the new `local_data` adapter must return `CINEO_HOME`.

### 3.5 Auth

Single-user local app; no accounts.

Browser:

- CLI prints a bootstrap URL containing a one-time token.
- `GET /auth/bootstrap?token=...` validates the token, sets an `HttpOnly`, `SameSite=Strict` cookie, and redirects to `/`.
- Cookie name: `cineo_session`.
- Do not store the service token in JavaScript.
- Mutating requests require `X-Cineo-CSRF: 1` and a same-origin `Origin`/`Referer` check.
- Bind only to loopback. Reject non-loopback `Host` headers.

MCP:

- `Authorization: Bearer <token>`.
- Token generated at startup and stored in `CINEO_HOME/runtime/token` with mode `0600`.
- `CINEO_TOKEN` overrides for tests or explicit config.

Media:

- Same-origin cookie is enough for `<video>` and `<audio>`.
- Still use an opaque reference in the URL; do not expose raw filesystem paths.
- If media must work without cookies later, add short-lived HMAC URLs.

Do not ship the `HERMES_DESKTOP=1` loopback spoof as the long-term security model. It is acceptable only as a temporary compatibility bridge while adding a real `cineo_standalone` principal to `caller_scope.py`.

### 3.6 Caller scope

The current gate lives in `dashboard/studio_core/image_core/caller_scope.py`.

For standalone, add a `cineo_standalone` branch:

- Middleware verifies the session cookie or bearer token.
- It sets a verified local principal on `request.state`.
- `resolve_trusted_image_film_caller_scope` returns a `studio.image-film-caller-scope/1` projection with:
  - kind/provider `cineo_standalone`,
  - empty org/user,
  - a per-process nonce.
- `trusted_agent_call()` reuses that nonce for in-process MCP calls.

Affected upstream route tools (6; mapped to `cineo_*` in the Cineo MCP catalog):

- `continuo_image_sources`
- `continuo_film_image_preview`
- `continuo_film_image_preview_cancel`
- `continuo_film_image_prepare`
- `continuo_film_image_execute`
- `continuo_film_image_status`

`continuo_film_image_inspect` (upstream identifier) does not call the caller gate, but requires an opened/cached project.

Most image producer routes accept `owner_scope` (`film_owner:scratch` or `film_owner:prj_<id>`) and do not resolve caller identity. They are headless-capable once the project is opened or scratch is initialized.

### 3.7 Settings

Add a settings adapter, not a new settings model:

- Read through the existing `dashboard/generation/comfy_endpoint.py` and `dashboard/generation/comfy_root.py`.
- Write through `film_suite_settings_door.set_config`.
- Preserve existing refusals:
  - agent cannot set folders (`settings_folder_artist`),
  - agent cannot set a non-loopback ComfyUI URL (`settings_other_host`),
  - env override wins (`settings_overridden`).
- Browser settings actions are `artist` because page requests default to `_FILM_CALLER = "artist"`.
- MCP settings actions go through the agent path and remain restricted.

### 3.8 Authorship

- `dashboard/routes/generation/job_authors_1.py` has `_FILM_CALLER` default `"artist"` and a SQLite `CHECK (by IN ('artist','hermes'))`.
- Browser requests stay `artist`.
- MCP calls set `hermes` through the existing `agent_tools` dispatcher.
- Label `hermes` as “Agent” in the new UI.
- Do not migrate the DB in pass 1. If you later want `agent` in the database, do a real migration with a backup and a compatibility read.

### 3.9 Background jobs and startup

- Mounting the router runs `router.on_startup`, including `_vq_on_startup` from `dashboard/routes/generation/video_line_1.py`.
- Verify the startup handler runs after `include_router`; otherwise waiting video takes are not recovered after restart.
- Background threads are daemon threads. On process exit they die; jobs continue from durable state on next start where the code supports it.
- Add a single-instance lock keyed by `CINEO_HOME`. Refuse a second `cineo serve`.
- Add graceful shutdown: stop accepting requests, flush logs, write a clean `runtime.json` removal.

### 3.10 Health and capabilities

Add:

- `GET /api/health` — version, uptime, pid, `CINEO_HOME`, ComfyUI reachable, ffmpeg found, MCP enabled.
- `GET /api/capabilities` — pages, providers, generation targets, media codecs, feature flags, MCP profile.
- `GET /api/openapi.json` — existing FastAPI schema for HTTP-first agents.

Do not expose secrets, tokens, or raw paths in health output.

### 3.11 New host routes

Keep existing core routes. Add only what the browser host needs:

- `GET /auth/bootstrap`
- `POST /auth/logout`
- `GET /api/folders`
- `POST /api/folders` (user session only)
- `DELETE /api/folders/{id}` (user session only)
- `GET /api/fs/list?root=<id>&path=<relative>` — bounded, approved roots only
- `GET /media/stream?ref=<opaque>` — Range support
- `GET /events` — SSE
- `GET /mcp` / `POST /mcp` — MCP transport
- `GET /api/runtime` — port, pid, version, MCP profile; no token

Do not expose a generic “call any route” endpoint.

---

## 4. Media

### 4.1 Streaming

Implement `GET /media/stream?ref=<opaque>`:

- Resolve the opaque reference server-side to a path.
- Enforce approved roots, suffix allowlist, and no UNC/device paths.
- Support `HEAD` and `Range`.
- Use `StreamingResponse`, never load the whole file.
- Correct `Content-Type`, `Content-Length`, `Accept-Ranges`, `Content-Range`.
- Cookie auth for browser playback.
- Never include the path in an error body.

Opaque references can be:

- a short-lived signed token containing an HMAC and the relative path,
- or a server-side map from id to path.

Prefer the signed token so restarts do not lose references.

### 4.2 Existing `hermes-media://` output

Existing code emits `hermes-media://stream/<encoded path>` from:

- `dashboard/timeline/resolver.py`
- `desktop/plugin.js` (not used in the new UI)

For the new browser UI, add a server-side projection that returns `/media/stream?ref=...` instead. Do not try to register a custom scheme in a browser.

Keep the old scheme untouched for the Hermes plugin; the new app can ignore it.

### 4.3 Codecs

Browser support is not universal. First pass:

- Target MP4/H.264/AAC and WebM/VP9/Opus.
- If a file does not play, show a clear “format not supported in browser” message.
- Add an ffmpeg proxy/transcode step later, cached by file hash, only for preview.
- Do not transcode originals in place.

### 4.4 Thumbnails and frames

Use existing routes:

- `/media/thumb`
- `/media/frame`
- `/media/feed/poster`

Cache thumbnails in the browser with `Cache-Control` and a content hash. Do not put base64 thumbnails into MCP output.

---

## 5. Browser control room with Astro

### 5.1 Pages

Static Astro pages, all reading `?project=<id>` from the URL:

| Page | Purpose |
|---|---|
| `/` | Projects: recent, open, create from an approved folder |
| `/project/` | Brief: script read-only, jobs, recent media, project settings |
| `/script/` | Read-only Fountain text + scene list; simple scene edit later |
| `/jobs/` | All jobs, state, progress, cancel, failure reasons |
| `/media/` | Grid/list, thumbnails, play, download, marks |
| `/generate/` | Catalog-driven image/video forms |
| `/deliver/` | Exports, QC, download |
| `/settings/` | ComfyUI, folders, runtime, MCP profile |
| `/login/` | Fallback message: open the URL printed by `cineo open` |

No dynamic Astro routes with `getStaticPaths` for project IDs. Use query strings. This keeps the build static and avoids SSR.

### 5.2 Astro configuration

`web/astro.config.mjs` sketch:

```js
import { defineConfig } from "astro/config";
import tailwindcss from "@tailwindcss/vite";

export default defineConfig({
  output: "static",
  trailingSlash: "always",
  build: { format: "directory" },
  vite: {
    plugins: [tailwindcss()],
    server: {
      proxy: {
        "/api": "http://127.0.0.1:8765",
        "/auth": "http://127.0.0.1:8765",
        "/events": "http://127.0.0.1:8765",
        "/media": "http://127.0.0.1:8765",
        "/mcp": "http://127.0.0.1:8765"
      }
    }
  }
});
```

- `output: "static"`.
- `trailingSlash: "always"` plus `build.format: "directory"` gives `page/index.html`, which `StaticFiles(html=True)` serves cleanly.
- No `@astrojs/node`.
- No `@astrojs/react`.
- Tailwind v4 through the Vite plugin.
- Dev proxy keeps the browser same-origin and avoids CORS.

### 5.3 Bun workflow

`package.json`:

```json
{
  "name": "cineo-web",
  "private": true,
  "type": "module",
  "scripts": {
    "dev": "astro dev",
    "build": "astro build",
    "preview": "astro preview",
    "check": "astro check"
  },
  "dependencies": {
    "astro": "latest",
    "tailwindcss": "latest",
    "@tailwindcss/vite": "latest"
  },
  "devDependencies": {
    "@astrojs/check": "latest",
    "typescript": "latest"
  }
}
```

Install and run:

```sh
cd local/web
bun install
bun run dev
bun run build
bun run check
```

Rules:

- Commit `bun.lock`.
- No `package-lock.json`, no `yarn.lock`, no `pnpm-lock.yaml`.
- No `npm` or `npx` in scripts, docs, or CI.
- CI uses `oven-sh/setup-bun` and `bun install --frozen-lockfile`.
- Use `bunx astro ...` for one-off Astro commands.
- If an Astro/Vite dev path assumes Node, keep Bun as the package/task runner and run the build with Bun; production is static output and has no Node runtime.

### 5.4 Tailwind

`src/styles/global.css`:

```css
@import "tailwindcss";

@theme {
  --color-surface: #111315;
  --color-surface-raised: #171a1d;
  --color-line: #2a2f33;
  --color-ink: #e7e5e2;
  --color-muted: #9ba1a6;
  --color-accent: #d6a85f;
  --color-danger: #d96b6b;
  --color-ok: #76b583;
  --font-sans: "Inter", system-ui, sans-serif;
  --font-mono: "JetBrains Mono", monospace;
}
```

- Dark-first control-room palette.
- Use Tailwind utilities in `.astro` files.
- Keep custom CSS small and local.
- Do not inherit Hermes `--ui-*` or `--fw-*` tokens; define new Cineo tokens.
- Add light theme later only if needed.

### 5.5 Release 1 component strategy: vanilla TypeScript only

- Release 1 uses no client framework. Do not add Svelte, Solid, Vue, Preact, Lit, or Alpine.
- `.astro` components for layout and repeated markup.
- Vanilla `.ts` modules for behavior.
- `<template>` elements for repeated rows/cards when needed.
- `textContent` for all API-provided text; never `innerHTML` with server data.
- Small DOM helpers in `src/lib/dom.ts` if needed.
- Future CodeMirror editor: vanilla CodeMirror 6, no React wrapper.
- Future timeline: `<canvas>` + vanilla pointer events.
- Future previz: vanilla Three.js, loaded only on the previz page.

No hydration framework means no client-side component tree. Each page owns its controller and fetches what it needs.

Release 1 does not plan a framework migration. If a later phase needs one, it is a separate decision and a separate rewrite gate; do not introduce a framework into R1 pages speculatively.

### 5.6 Page structure

`Shell.astro`:

- left nav: Projects, Jobs, Media, Generate, Deliver, Settings
- top project bar: project name, revision, ComfyUI status, agent/MCP status
- main slot
- toast region
- status footer

`ProjectBar.astro`:

- project selector
- open project button
- current revision
- dirty/saving indicator

`JobList.astro` / `MediaGrid.astro`:

- server-render empty skeletons
- client controller fills rows

### 5.7 Client modules

`src/lib/api.ts`:

```ts
export type ApiError = { error?: { code?: string; message?: string } };

export async function api<T>(path: string, init: RequestInit = {}): Promise<T> {
  const method = (init.method ?? "GET").toUpperCase();
  const headers = new Headers(init.headers);
  headers.set("Accept", "application/json");
  if (method !== "GET" && method !== "HEAD") {
    headers.set("X-Cineo-CSRF", "1");
    if (init.body && !headers.has("Content-Type")) {
      headers.set("Content-Type", "application/json");
    }
  }
  const response = await fetch(path, {
    ...init,
    method,
    headers,
    credentials: "same-origin"
  });
  const text = await response.text();
  const data = text ? JSON.parse(text) : null;
  if (!response.ok) {
    const message = data?.error?.message ?? `Request failed (${response.status})`;
    throw new Error(message);
  }
  return data as T;
}
```

`src/lib/session.ts`:

- read `project` from `URLSearchParams`
- persist last project in `localStorage`
- navigate by setting the query string, not a client router

`src/lib/events.ts`:

- `EventSource("/events")`
- reconnect with backoff
- emit typed callbacks for `jobs.changed`, `media.changed`, `project.changed`, `script.changed`, `timeline.changed`
- fall back to a 5-second poll if SSE fails

`src/lib/media.ts`:

- build media URLs from opaque refs
- format duration, bytes, dimensions
- map failure reasons to plain text

`src/lib/jobs.ts`:

- normalize job states
- sort active first
- compute progress text
- group by kind

### 5.8 Page behavior

**Projects**

- `GET /api/projects/recent`
- `POST /api/projects/open`
- `POST /api/projects/create`
- show whether the folder still exists
- show “Loose work” / scratch project

**Project brief**

- `POST /api/projects/state` or the read route the UI already uses
- `POST /api/script/read`
- `POST /api/jobs/list`
- `POST /api/media/feed`
- show script text read-only, recent jobs, recent media

**Script**

- read-only `<pre>` or styled scene blocks
- scene list with headings
- simple “edit scene text” form later
- no CodeMirror in v0

**Jobs**

- `POST /api/jobs/list`
- cancel via the existing cancel route
- show state, progress, reason, author (Artist/Agent)
- SSE refresh + fallback poll

**Media**

- `POST /api/media/feed`
- `POST /api/media/thumb`
- play via `/media/stream?ref=...`
- show kind, duration, dimensions, marks, author
- download via a stable endpoint or the browser’s save link

**Generate**

- fetch catalog from `/api/models/catalog` and `/api/generation/catalog`
- render controls generically from the catalog’s control metadata
- image submit via `/api/projects/image-producer/submit`
- video submit via `/api/submit`
- stable `operation_id` / `client_request_id` in the form state
- poll via jobs/status
- show the resulting media

**Deliver**

- list exports
- start export
- show progress
- download finished files
- show QC facts

**Settings**

- read `/api/settings`
- write ComfyUI address and unload minutes
- folder list from `/api/folders`
- show MCP endpoint, profile, and token status
- never show the token itself

### 5.9 SSE events

Reuse the existing event vocabulary from `dashboard/film_events.py`:

- `hello`
- `jobs.changed`
- `media.changed`
- `project.changed`
- `script.changed`
- `timeline.changed`
- `shoot.changed`

Do not send raw paths. Send ids, states, counts, and revision numbers.

The browser is a hint consumer; the existing routes remain the truth. SSE is an optimization, not a requirement.

### 5.10 Static serving

FastAPI:

- Register API, auth, media, events, MCP routes first.
- Mount `web/dist` at `/` last with `StaticFiles(html=True)`.
- `/project/` resolves to `web/dist/project/index.html`.
- Unknown paths return the static 404; do not add an SPA catch-all.
- Set long cache for hashed assets, no-cache for HTML.

---

## 6. MCP server

### 6.1 Surface

Expose all 201 route tools from `agent_tools.ROUTE_TOOLS`.

Do not expose these 11 upstream page-bridge tools:

- `continuo_music_state`
- `continuo_music_action`
- `continuo_music_analyze`
- `continuo_music_describe`
- `continuo_music_events`
- `continuo_music_spans`
- `continuo_image_state`
- `continuo_image_catalog`
- `continuo_image_action`
- `continuo_suite_state`
- `continuo_suite_action`

They read heartbeat snapshots and are meaningless without the Hermes UI.

### 6.2 Catalog generation

Build the MCP catalog at startup from:

- `agent_tools.schemas_for(api)` for input schemas,
- `agent_tools.ROUTE_TOOLS` for method/path,
- a new `local/cineo/catalog.py` table for compact descriptions and annotations,
- the full existing description stored as a resource, not in the tool list.

Why: the existing descriptions are extremely long. 201 tools with those descriptions would consume a large part of an agent’s context before any work starts.

Each tool entry should have:

- name
- 1–2 line description
- JSON schema
- annotations: `readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint`
- optional `title`
- optional `group`

### 6.3 Profiles

- `CINEO_MCP_PROFILE=full` — all 201 tools. Default.
- `CINEO_MCP_PROFILE=core` — about 40 high-value tools for small-context agents.

Core profile should include:

- project list/open/create/state
- script read/write/import/export
- elements read/write
- shot plan read/write
- models catalog / targets catalog / health
- image submit/poll/cancel/keep/import
- video submit/poll/cancel
- jobs list/dismiss
- media feed/list/probe/marks
- timeline read/write/apply/export
- settings read
- `cineo_brief`, `cineo_wait`, `cineo_help`

The full profile adds the remaining route tools.

### 6.4 Composite tools

Add a small set of higher-level tools. They call existing routes internally; they do not duplicate domain logic.

- `cineo_brief` — project state, script summary, open jobs, recent media in one call.
- `cineo_wait` — bounded wait for one job or a set; returns final state or timeout.
- `cineo_script_apply` — batch scene edits with expected revision.
- `cineo_media_import` — import a file from an approved root.
- `cineo_export` — start and track an export.
- `cineo_help` — return the full documentation for a tool or resource.
- `cineo_artifact_path` — resolve a media/job/file ref to a local path inside approved roots. Mark sensitive.

`cineo_wait` should cap at 30–60 seconds and instruct the agent to call again. Do not hold an MCP request open indefinitely.

### 6.5 Resources

- `cineo://capabilities`
- `cineo://projects`
- `cineo://project/{id}/brief`
- `cineo://project/{id}/script`
- `cineo://project/{id}/timeline`
- `cineo://jobs`
- `cineo://media/{ref}`
- `cineo://docs/tools/{name}` — full existing description
- `cineo://skills/{name}` — skill markdown
- `cineo://catalog/tools` — the compact catalog

Resource reads should be cheap and bounded. Large binary media is not a resource; return a ref/URL.

### 6.6 Tool naming

Upstream route tools start with `continuo_`. The Cineo-facing MCP surface uses `cineo_*`. Avoid doubled prefixes such as `cineo_continuo_*` or `cineo_cineo_*`.

Decide once, test in OpenCode CLI, and keep it stable:

- server name: `cineo`
- tool names: map upstream `continuo_<name>` to `cineo_<name>`, or to `<name>` if the client adds the `cineo` prefix automatically.

Document the final names in `cineo://capabilities`.

### 6.7 Auth and transport

- Streamable HTTP at `/mcp`.
- `Authorization: Bearer <token>`.
- Same process and state as the API.
- No CORS; local clients only.
- Optional stdio adapter later, for clients that cannot do HTTP. It should proxy to the same service, not load a second core.

### 6.8 OpenCode CLI config

Point OpenCode at the remote MCP endpoint. Shape:

```jsonc
{
  "mcp": {
    "servers": {
      "cineo": {
        "type": "remote",
        "url": "http://127.0.0.1:8765/mcp",
        "headers": {
          "Authorization": "Bearer {env:CINEO_TOKEN}"
        }
      }
    }
  }
}
```

`cineo mcp-config` prints this block with the current port and token source. Do not print the token itself.

Install skills by copying or linking `skills/*` into the OpenCode skill path, or configure the skills directory.

### 6.9 First OpenCode CLI acceptance workflow

1. Open or create a project.
2. Read the project brief.
3. Write a scene through MCP.
4. Submit one image generation.
5. Wait for completion.
6. List the resulting media.
7. Submit one video take.
8. Wait, then read the timeline.
9. Export a cut.
10. Resolve the exported file path.

All ten must work from OpenCode CLI with no browser open.

---

## 7. CLI

Command surface:

```text
cineo serve [--host 127.0.0.1] [--port 8765] [--open]
cineo open
cineo folders add <path>
cineo folders list
cineo folders remove <path>
cineo token
cineo token rotate
cineo mcp-config
cineo doctor
cineo migrate --from <hermes-home>
cineo version
```

Rules:

- `serve` is foreground by default.
- `--open` prints the bootstrap URL and opens the browser.
- `folders add` is the only approval path; MCP cannot approve folders.
- `doctor` checks Python deps, ffmpeg, ComfyUI, state root, port, token file, and write permissions.
- `migrate` is explicit and never automatic.

---

## 8. Packaging and dependencies

### 8.1 Python

The existing `plugin.yaml` lists only:

- numpy
- librosa
- soundfile
- httpx
- pillow

Hermes provides FastAPI, Pydantic, Starlette, and friends. The standalone package must declare at least:

- fastapi
- uvicorn
- pydantic >= 2
- starlette
- httpx
- numpy
- librosa
- soundfile
- pillow
- pyyaml (only if the legacy config migration helper is kept)
- optional: mcp, python-multipart, onnxruntime, faster-whisper

Add a `pyproject.toml` for the local package. Keep the Hermes plugin manifest separate.

### 8.2 System

- ffmpeg
- ffprobe
- ComfyUI (local)
- `uv` and `git` if using the engine installers
- optional engine venvs installed by `scripts/install-*-engine.py`

### 8.3 Data files

Package data is not only Python:

- 330 `.py` files
- 85 `.json` files
- `dashboard/workflows/**`
- `dashboard/samples/**`
- `dashboard/image_builder/**`
- `skills/**`
- `desktop/plugin.js` only if the old Hermes UI is still shipped

The backend reads many files relative to `__file__`. A wheel or zip must include them. Verify with a clean install, not only an editable checkout.

### 8.4 Paid providers

`dashboard/generation/paid/` is absent in this checkout. The paid loader returns inert stand-ins and local ComfyUI is the practical generation target. Do not promise remote paid generation in pass 1.

### 8.5 Version metadata

Remove `requires_hermes` from the standalone manifest. Keep the Hermes plugin manifest for Hermes users. The standalone package should report its own version and protocol version in `/api/health` and `cineo://capabilities`.

---

## 9. Security checklist

- Bind to loopback only.
- Validate `Host` and `Origin`.
- HttpOnly, SameSite=Strict cookie.
- CSRF header for mutations.
- Bearer token for MCP.
- Token file mode 0600.
- No raw paths in browser responses.
- Approved-root confinement for every file operation.
- Refuse UNC/device paths before filesystem calls.
- SSE payloads contain ids and states only.
- No generic route proxy exposed to agents.
- Folder approval is user-only.
- No shell execution from MCP.
- Rate-limit or bound expensive MCP calls; existing route limits still apply.
- Log auth failures and refused paths without secrets.

---

## 10. Testing

No tests are tracked in this checkout. Add a minimal suite before changing auth or state.

Backend:

- `pytest` + `httpx` ASGI client.
- Import and start the app with a temp `CINEO_HOME`.
- Health route.
- Auth bootstrap, cookie, CSRF rejection.
- Folder approval/list/remove.
- Path confinement and UNC refusal.
- Media Range requests (`200`, `206`, `416`).
- MCP tool list and one read tool call.
- One image submit against a fake ComfyUI.
- Settings write/read.
- State migration refuses conflicting roots.

Frontend:

- `bun run check` for Astro/TypeScript.
- `bun test` for pure TS helpers: api error parsing, job state normalization, media formatting, query param handling.
- Manual smoke: all pages load, SSE reconnects, media plays.
- Optional Playwright later; do not add it to pass 1 unless needed.

OpenCode:

- `cineo mcp-config` output connects.
- Tool list is visible.
- The ten-step acceptance workflow passes.

---

## 11. Phases

### Phase 0 — Core extraction

- `local/cineo` package, shims, config, state root, auth, health.
- FastAPI app mounts the existing router.
- One read route and one write route work.
- Exit: `cineo serve` starts; `/api/health` answers; a project can be listed.

### Phase 1 — MCP first

- Generate the MCP catalog from `agent_tools`.
- Compact descriptions, annotations, resources.
- `cineo_brief`, `cineo_wait`, `cineo_help`.
- OpenCode CLI connects.
- Exit: ten-step workflow succeeds without a browser.

### Phase 2 — Astro control room v0

- Astro + vanilla TypeScript + Tailwind + Bun scaffold.
- Static build served by FastAPI.
- Projects, project brief, jobs, media, settings.
- SSE + fallback polling.
- Media Range playback.
- Exit: the same project state is visible in the browser and editable through MCP.

### Phase 3 — Richer core and GUI

- Generic generation forms.
- Script read + simple scene edit.
- Timeline read-only view.
- Uploads for pictures, then audio/video staging.
- Export/download.
- Exit: a user can create, generate, inspect, and deliver from the browser without Hermes.

### Phase 4 — Parity later

- Full Fountain editor with CodeMirror 6 vanilla.
- Visual timeline editing with canvas.
- Audio mixing.
- Previz with vanilla Three.js.
- Optional OpenCode Desktop panel later.

Not in Release 1:

- React or any component framework.
- npm or npx.
- Electron or desktop shell.
- OpenCode Desktop plugin.
- Hermes UI bundle shim.
- Full script editor.
- Timeline editing.
- Audio editing.
- Previz.
- Drag-and-drop uploads.
- Multi-user accounts.

---

## 12. Risks

| Risk | Mitigation |
|---|---|
| Astro/Vite dev assumes Node | Bun for install/scripts; static production output; keep Node available only if a dev tool insists |
| No React means more manual DOM code | Small page controllers, templates, pure TS helpers; avoid building a client framework |
| 201 MCP tools bloat context | Compact descriptions, `core` profile, full docs as resources |
| Tool names double-prefix | Test in OpenCode CLI; normalize once and document |
| Media codecs | Start with MP4/WebM; add cached ffmpeg proxy later |
| Cookie media auth | Same-origin cookie; opaque refs; no Authorization header on `<video>` |
| Large MCP outputs | Return refs/URLs, not base64; cap text |
| Dual module load | Register the exact `plugin_api` module in `sys.modules` and pass it to `agent_tools` |
| State migration | Copy, verify, refuse conflicting roots, keep backup |
| Linux `/tmp` records | Set `CINEO_HOME` and `LOCALAPPDATA` at launch |
| Background jobs on exit | Existing durable recovery; verify startup handler runs |
| Auth bypass | Loopback bind, token, cookie, CSRF, Host/Origin checks |
| No tests | Add a smoke suite before auth/state changes |

---

## 13. Acceptance criteria for the first pass

- `bun install --frozen-lockfile` and `bun run build` succeed with no npm.
- `cineo serve` starts on loopback and writes `runtime.json`.
- Browser bootstrap sets a cookie; unauthenticated API calls fail.
- Astro pages load from the FastAPI static mount.
- Projects list/open/create works.
- Jobs list and cancel work.
- Media thumbnails and Range playback work.
- Settings read/write works.
- MCP lists 201 headless tools with compact descriptions.
- OpenCode CLI completes the ten-step workflow.
- No React, Preact, Svelte, Solid, Vue, Lit, Alpine, Electron, or Hermes UI bundle in Release 1.
- `cineo doctor` reports Python, ffmpeg, ComfyUI, state, and port status.

---

## 14. Reference index from the audit

- `plugin.yaml` — 212 tools, dependencies, config schema, `requires_hermes`.
- `__init__.py:1371` — Hermes `register(ctx)`.
- `__init__.py:1414` — settings door.
- `dashboard/plugin_api.py` — FastAPI router composition.
- `dashboard/routes/shared/validation_1.py` — `router = APIRouter()`.
- `dashboard/routes/shared/bootstrap_1.py:15` — `tools.url_safety` import.
- `dashboard/routes/shared/profile_1.py:4` — `get_hermes_home`.
- `dashboard/generation/comfy_endpoint.py:104` — `plugin_setting`.
- `dashboard/routes/shared/settings_1.py:114` — settings writer.
- `dashboard/studio_core/image_core/caller_scope.py:38,197,272` — caller gate.
- `agent_tools.py:23,294,337,389` — route tools, schemas, handlers, registration.
- `dashboard/timeline/resolver.py:231` — `hermes-media://` scheme.
- `dashboard/local_data/__init__.py:34` — Linux temp records.
- `dashboard/routes/generation/job_authors_1.py:8-23` — `_FILM_CALLER`, `artist|hermes`.
- `dashboard/routes/generation/video_line_1.py:509` — startup recovery.
- `skills/*/SKILL.md` — portable skill text.

## Appendix A — Upstream MCP page-bridge tools to exclude

```
continuo_music_state
continuo_music_action
continuo_music_analyze
continuo_music_describe
continuo_music_events
continuo_music_spans
continuo_image_state
continuo_image_catalog
continuo_image_action
continuo_suite_state
continuo_suite_action
```

## Appendix B — Upstream caller-scope route tools (mapped to `cineo_*`)

```
continuo_image_sources
continuo_film_image_preview
continuo_film_image_preview_cancel
continuo_film_image_prepare
continuo_film_image_execute
continuo_film_image_status
```

## Appendix C — Astro package policy

- `astro`
- `tailwindcss`
- `@tailwindcss/vite`
- `@astrojs/check`
- `typescript`

No React, Preact, Svelte, Solid, Vue, Lit, Alpine, or framework integrations. No `npm`, `npx`, `package-lock.json`, `yarn.lock`, or `pnpm-lock.yaml`.

## Appendix D — First commands

```sh
cd local/web
bun install
bun run build

cd ../..
python -m local.cineo serve --open
```

or, once packaged:

```sh
cineo serve --open
cineo folders add /path/to/approved/folder
cineo mcp-config
```
