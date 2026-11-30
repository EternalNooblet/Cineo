# Cineo Standalone Knowledge Reference

> **This is not a plan.** Read `cineo-local-plan-astro.md` first.
>
> This file records the audit evidence, hard couplings, and traps that shaped that plan. It deliberately contains no implementation sequence and no architecture recommendation. Where an earlier draft recommended Electron, OpenCode Desktop, or reusing the Hermes UI bundle, that is marked as a rejected or deferred option.
>
> If a fact here conflicts with the plan, the plan wins.

Status: static code audit, 2026-11-30. Original source tree 1.2.2 (`0b72b1f`).

The original Continuo repository now lives in `original-continuo/`. Paths below are relative to that directory unless prefixed with `cineo/`.

The audit was static. `fastapi`, `httpx`, `numpy`, and `librosa` were not installed in the audit environment, so no runtime import test was performed.

---

## 1. Why this file exists

The implementation plan already fixes the architecture:

- browser-only,
- Astro + vanilla TypeScript + Tailwind,
- Bun only,
- new UI, not the Hermes bundle,
- Python core reused,
- MCP first,
- OpenCode CLI as the first agent consumer.

This file exists to answer later questions such as:

- Why is the Python core portable?
- Which Hermes imports are real blockers?
- Which routes need caller identity?
- What is the exact state layout?
- Why was the existing UI bundle rejected?
- Which tools are headless and which need a page?
- What will bite during packaging or migration?

Use it as evidence. Do not treat its older option analysis as a second plan.

---

## 2. Repository facts

| Item | Fact |
|---|---|
| Tracked files | 501 |
| Python | ~127,486 lines |
| UI bundle | `desktop/plugin.js`, 132,019 lines, 6.4 MB |
| Tool count | 212 in `plugin.yaml`; 201 route tools + 11 page-bridge tools |
| Tests | none tracked |
| Standalone entrypoint | none |
| HTML shell / static frontend | none |
| Original frontend source | absent; only the generated bundle |
| Paid providers | absent (`dashboard/generation/paid/` is not in the tree); local ComfyUI only |
| License | MIT (`plugin.yaml`), notices in `THIRD_PARTY_NOTICES.md` |

`BUILD-INFO.json` describes a catalog build: 501 files, 6,696,037 desktop bytes, 212 tools, `requires_hermes: >=0.22.7`. It lists `dashboard/workflows` and `dashboard/generation/paid` as excluded from that build. The checkout still contains `dashboard/workflows`, but not `paid/`.

The absence of tests matters. Auth and state are security-sensitive; the standalone implementation needs its own smoke suite.

---

## 3. Runtime facts

### 3.1 Python backend

The backend is not a standalone app. It is a FastAPI router plus a Hermes plugin entrypoint.

- `dashboard/plugin_api.py` imports FastAPI, Pydantic, and Starlette, then loads area files from `dashboard/routes/**` into one module namespace. It exposes a single `router`; it does not create an ASGI app.
- `dashboard/routes/shared/validation_1.py` defines `router = APIRouter()`.
- `__init__.py:1371` is the Hermes `register(ctx)` entrypoint. It registers tools, route tools, skills, and the settings door.
- `__init__.py:1414` defines `SETTINGS_DOOR = "film_suite_settings_door"`.
- `agent_tools.py` is the model-neutral tool layer over the HTTP routes:
  - `ROUTE_TOOLS` has 201 tools.
  - `schemas_for(api)` derives JSON schemas from the FastAPI route models.
  - `handlers_for(api)` dispatches in-process through `httpx.ASGITransport`.
  - The dispatcher sets `_FILM_CALLER` to `"hermes"`.
- Background work is in-process: video-take line, publication threads, export jobs, engine idle watcher, control extraction.
- `router.on_startup` includes `_vq_on_startup` (`dashboard/routes/generation/video_line_1.py:509`). Mounting the router in a normal FastAPI app runs the recovery path; verify this after composition.

There is no Hermes database or conversation state. The core state is local files and SQLite.

### 3.2 State roots

Two roots exist:

1. **Private plugin stores** through `dashboard/generation/legacy_plugin_migration.py::state_root`.
   - Typical: `get_hermes_home()/plugin-data` as parent, then `parent/film-suite/...`.
   - Legacy id is `flux3-console`.
   - If both `flux3-console` and `film-suite` exist under the same parent, `state_root` raises `MigrationConflict` rather than merging.
2. **Machine-local records** through `dashboard/local_data/__init__.py::records_base()`.
   - `LOCALAPPDATA` wins.
   - macOS: `~/Library/Application Support`.
   - Linux: the temp folder unless `LOCALAPPDATA` is set.
   - This is a data-loss trap. On Linux, records such as approved folders, job authors, and caches can live in `/tmp` and disappear.

Existing data is split between `<hermes home>/plugin-data/film-suite` (private stores) and `<records base>/hermes/film-suite` (machine records). Preserve both subtree names during migration. Do not rename `film-suite` casually.

### 3.3 Tool layer

`agent_tools.py` is the most portable part of the repository.

- 201 route tools already have names, descriptions, and JSON schemas.
- Handlers return JSON strings shaped as `{ok, http_status, data}`.
- Dispatch is in-process; it sets the agent caller and uses `trusted_agent_call()`.
- 11 tools are page bridges and need a live UI: 6 music, 3 image, 2 suite (Appendix A).
- The 201 route tools exclude the bridge tools, but 6 of them still resolve caller identity (Appendix B).

The existing tool descriptions are very long. A 201-tool MCP server that reuses them verbatim would consume a large part of an agent’s context. The plan compacts descriptions and moves full text to resources.

### 3.4 UI bundle

`desktop/plugin.js` is a generated Hermes plugin bundle, not a standalone web app.

- 138 imports from `@hermes/plugin-sdk`; 32 distinct exports.
- 183 imports from `react/jsx-runtime`; 11 from `react`.
- 3,653 `className:` occurrences.
- 2,483 uses of CSS `var(--...)`.
- Hundreds of REST calls through `ctx.rest`.
- Uses `ctx.storage`, `ctx.files`, `ctx.os`, `ctx.registerMany`, `ctx.registerSettingsPage`, `ctx.runAction`.
- Uses `host.onEvent`, `host.navigate`, `host.notify`, `host.notifyError`.
- Uses `hermes-media://stream/` in `mediaStreamUrl` and two timeline constants.
- Relies on Hermes’ compiled Tailwind stylesheet and `--ui-*` / `--fw-*` theme tokens. The bundle says so around line 129745.
- Registers one route page (`film-suite-page`), one sidebar row, one palette command, one status-bar item, and one settings page.

Only three bare module imports exist: `react`, `react/jsx-runtime`, `@hermes/plugin-sdk`. Three.js and CodeMirror are already bundled.

This is why reuse was technically plausible. It is not the selected path; see section 6.

---

## 4. Coupling inventory

| Area | Coupling | File / line | Effect outside Hermes | Plan resolution |
|---|---|---|---|---|
| Import | `from tools.url_safety import create_ssrf_safe_async_client` | `dashboard/routes/shared/bootstrap_1.py:15` | Backend fails to import | Shim or vendor the helper |
| Home | `from hermes_constants import get_hermes_home` | `dashboard/routes/shared/profile_1.py:4`; many stores have fallbacks | Routes that call `_active_hermes_home()` raise | `hermes_constants` shim returning `CINEO_HOME` |
| Config | `from hermes_cli.config import load_config_readonly` | `dashboard/generation/comfy_endpoint.py:104-121` | Guarded; no setting is read | Config shim with the expected shape, or env vars |
| Settings write | `ctx.set_config` via `film_suite_settings_door` | `__init__.py:1414`; `dashboard/routes/shared/settings_1.py:114` | `settings_unavailable` on write | Seed a settings-door module with `set_config` |
| Events | `hermes_cli.plugin_events.broadcast_plugin_event` | `dashboard/film_events.py:63`; `settings_1.py:129` | Guarded no-op | Leave no-op; browser uses SSE/polling |
| Hosted auth | `hermes_cli.dashboard_auth.Session` | `dashboard/studio_core/image_core/caller_scope.py:135` | Guarded; hosted path fails | Standalone principal |
| Identity | Desktop gate requires `HERMES_DESKTOP=1`, loopback peer/host, `/api/plugins/film-suite/` mount | `caller_scope.py:38,197-212` | Image/film caller routes fail | Real local principal |
| Agent identity | `trusted_agent_call()` + `_FILM_CALLER` | `caller_scope.py:46`; `agent_tools.py:363` | Some image routes need an existing scope nonce | Agent reuses the local principal nonce |
| Media | `hermes-media://stream/` with Range served by Hermes Electron | `dashboard/timeline/resolver.py:231-252`; `desktop/plugin.js:51794,96394,107036` | Video/audio do not play in a browser | HTTP Range route with cookie auth |
| Native files | `ctx.files.folders/requestFolder/readDataUrl`, `ctx.os.pickOpenPath/revealPath` | `desktop/plugin.js:51329-51420` | No native dialogs or folder grants | Server owns folders; browser browses approved roots |
| Settings page | `ctx.registerSettingsPage` | `desktop/plugin.js:131938` | Page not registered | New Astro settings page |
| Plugin metadata | `requires_hermes: ">=0.22.7"` | `plugin.yaml:5`; `BUILD-INFO.json:20` | Installer refuses non-Hermes host | Separate standalone manifest |
| Installers | Default engine dirs hardcode `hermes/film-suite/engines` | `scripts/install-*-engine.py` | Installs under a Hermes-looking path | `--engine-dir` or a `CINEO_HOME` default |

### 4.1 Shims the code expects

The only unconditional Hermes-specific import-time failure found is `tools.url_safety`. Everything else is guarded or reached through a shim-able function. Standard third-party imports still have to be installed.

`hermes_constants.py` shape:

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

`tools/url_safety.py`:

- Must provide `create_ssrf_safe_async_client`.
- Observed usage accepts `timeout`, `follow_redirects`, and `max_redirects`.
- It returns an async context manager compatible with `httpx.AsyncClient`.
- A plain `httpx.AsyncClient` is enough for local ComfyUI but is not SSRF-safe. Do not use it for arbitrary remote URLs.
- The only current callers are the absent paid/GMI path and managed sample downloads.

Optional `hermes_cli` shims:

- `config.load_config_readonly()` returning `plugins.entries.film-suite.settings`.
- `dashboard_auth.Session` only for the hosted-session branch.
- `plugin_events.broadcast_plugin_event` can stay absent.

### 4.2 Caller scope

`dashboard/studio_core/image_core/caller_scope.py` is deliberately strict:

- `_PLUGIN_MOUNT = "/api/plugins/film-suite/"`.
- `_desktop_loopback_request_is_authenticated` requires:
  - `HERMES_DESKTOP == "1"`,
  - a path under the plugin mount,
  - a loopback peer and loopback `Host`,
  - no `token_principal`,
  - `token_authenticated is False`.
- `resolve_trusted_image_film_caller_scope` accepts either a verified Hermes `Session` or that desktop loopback path.
- Agent calls use `trusted_agent_call()` and may only reuse a scope the person established; they cannot create one.

The standalone answer is a real local principal:

- middleware verifies a session cookie or bearer token,
- sets a verified local principal on `request.state`,
- adds a `cineo_standalone` branch that returns a `studio.image-film-caller-scope/1` projection,
- lets `trusted_agent_call()` reuse the same per-process nonce.

Most image producer routes do **not** resolve caller identity. They accept `owner_scope` (`film_owner:scratch` or `film_owner:prj_<id>`) and use `_image_producer_root`. The gate is needed only for the session endpoint and the 6 routes in Appendix B.

Agent calls are marked `_FILM_CALLER = "hermes"` in `agent_tools.handlers_for`. Page requests default to `"artist"` (`dashboard/routes/generation/job_authors_1.py:8-23`). The job-authors SQLite table has `CHECK (by IN ('artist','hermes'))`. If the UI labels the agent “Agent”, relabel at display time or do a deliberate schema migration; do not write a half-migrated database.

### 4.3 Settings and config

- `dashboard/generation/comfy_endpoint.py::plugin_setting` reads `plugins.entries.film-suite.settings.<key>` through `hermes_cli.config.load_config_readonly`, returning `None` on any failure.
- `FILM_SUITE_COMFY_URL`, `FILM_SUITE_COMFY_ROOT`, and `FILM_SUITE_COMFY_MODELS` override the settings.
- The settings write route (`dashboard/routes/shared/settings_1.py:138`) looks for `sys.modules["film_suite_settings_door"].set_config`. If absent, it returns `settings_unavailable` (503).
- A standalone launcher can seed that module before serving; no route edit is required. `set_config(key, value)` must write atomically and durably.
- The settings page also calls `GET /settings` and `POST /settings/test`; both work without Hermes once the config reader and ComfyUI probe exist.

Config shape the existing readers expect:

```json
{
  "plugins": {
    "entries": {
      "film-suite": {
        "settings": {
          "comfy_url": "http://127.0.0.1:8188",
          "comfy_root": "/path/to/ComfyUI",
          "comfy_models": "/path/to/models",
          "unload_after_minutes": 10
        }
      }
    }
  }
}
```

### 4.4 Media

- `dashboard/timeline/resolver.py::stream_url` emits `hermes-media://stream/<encoded path>` for online takes, footage, and music.
- The comment at lines 240-244 says a plugin route cannot serve a `<video>` element because the desktop session header cannot be attached.
- That reason disappears in a standalone browser app if media uses a same-origin cookie or signed URL.
- A browser-facing route must accept only approved roots, use an opaque ref, support `Range` and `HEAD`, send correct `Content-Type`, cap size, refuse device/UNC paths, and never expose the path in an error body.
- Browser codec support is not universal. Start with MP4/H.264/AAC and WebM/VP9/Opus; add a cached ffmpeg proxy later for unsupported previews.
- Keep `hermes-media://` untouched for the old Hermes plugin; the new browser app should not try to register a custom scheme.

---

## 5. Packaging and dependencies

`plugin.yaml` lists only:

- numpy
- librosa
- soundfile
- httpx
- pillow

Hermes provides FastAPI, Pydantic, Starlette, and others. A standalone package must declare at least:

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

System:

- ffmpeg
- ffprobe
- ComfyUI (local)
- `uv` and `git` if using the engine installers
- optional engine venvs installed by `scripts/install-*-engine.py`

Packaging is not only Python:

- 330 `.py` files
- 85 `.json` files
- `dashboard/workflows/**`
- `dashboard/samples/**`
- `dashboard/image_builder/**`
- `skills/**`

The backend reads many files relative to `__file__`. A wheel or zip must include these as package data. Verify with a clean install, not only an editable checkout.

`dashboard/generation/paid/` is absent. The paid loader returns inert stand-ins; remote paid generation is not available in this checkout. Local ComfyUI is the practical generation target.

---

## 6. Rejected option: reusing the Hermes UI bundle

This was evaluated and rejected for Release 1. Recorded here so it is not re-litigated without new evidence.

### 6.1 What would be required

The bundle expects a host context:

```ts
ctx = {
  rest(path, opts),
  storage: { get, set, remove },
  files: { folders, requestFolder, readDataUrl },
  os: { pickOpenPath, revealPath },
  registerMany(items),
  registerSettingsPage(item),
  runAction(id),
}
```

Plus the SDK’s `host` singleton and 32 UI exports (Appendix D).

A host would need to provide:

- `rest` over the Cineo API,
- local storage,
- native file/folder dialogs with absolute paths,
- data-URL reads for audio,
- route and settings mounting,
- event and navigation behavior,
- a Tailwind build and theme tokens.

### 6.2 Why it was rejected

- The original `desktop/film-suite/src` is absent; debugging is against generated code.
- 138 SDK imports and 32 exports must be emulated.
- The bundle depends on Hermes’ compiled Tailwind and theme tokens; dynamic class names are easy to miss.
- Browser file/folder flows assume absolute paths and native dialogs.
- `hermes-media://` needs an Electron protocol or URL rewrites.
- It keeps React in the stack, which conflicts with the Release 1 rule.
- A new Astro UI is smaller, testable, and independent.

### 6.3 Facts retained for future reference

- Bare imports: `react`, `react/jsx-runtime`, `@hermes/plugin-sdk`.
- Three.js and CodeMirror are bundled.
- `mediaStreamUrl` is at `desktop/plugin.js:51794`; timeline constants at `96394` and `107036`.
- `hermes-media` scheme is emitted by `dashboard/timeline/resolver.py:231-252`.
- `ctx.files`/`ctx.os` bridge is around `desktop/plugin.js:51329-51420`.
- The settings page registration is around `desktop/plugin.js:131938`.

---

## 7. Deferred option: OpenCode Desktop

Not part of Release 1.

Facts for later:

- OpenCode Desktop has an experimental GUI plugin API.
- It supports panels, settings pages, and `WebContentsView` embeds in the Electron main process (`ctx.embeds.create(view, window)`, `embed.show(true)`).
- `ctx.desktop.pick()` provides absolute file/folder paths in the desktop window.
- A future GUI plugin could wrap the standalone web UI or call the same MCP server.
- The API is experimental and may change.

Release 1 remains OpenCode CLI + browser. Do not build a desktop plugin before the service and MCP surface are stable.

---

## 8. MCP and OpenCode facts

The selected MCP shape is one Python process serving both HTTP and MCP.

- Build tools from `agent_tools.schemas_for(api)`.
- Dispatch through `agent_tools.handlers_for(api)` in the same process so `_FILM_CALLER = "hermes"` and `trusted_agent_call()` semantics are preserved.
- A separate MCP process would need its own backend copy or shared state; avoid that.
- `/mcp` over streamable HTTP with a bearer token.
- A stdio adapter is optional and should proxy to the same service, not load a second core.
- Do not rewrite 201 schemas by hand.
- Tool output is already JSON `{ok, http_status, data}`; keep or unwrap in the adapter.
- Exclude the 11 page-bridge tools.
- The 6 caller-scope tools need the standalone principal.

OpenCode CLI:

- It has no visual workbench.
- It gets the 201 headless tools and the skills.
- It cannot show Image develop, timeline, previz, or video preview.
- Point it at the remote MCP endpoint with a bearer header.
- Install `skills/*` into the OpenCode skill path.

Skills:

- upstream `skills/continuo/SKILL.md`, copied or renamed to `skills/cineo/SKILL.md`
- `skills/voice-prompts`
- `skills/video-prompts`
- `skills/image-prompts`
- `skills/music-prompts`

They are plain markdown. Rewrite “Hermes” and `film-suite:` skill IDs for OpenCode.

---

## 9. Known traps

1. **Two backend module instances.** `agent_tools.backend_api()` looks for a mounted `plugin_api` module by `__file__`, then falls back to loading its own copy. Register the server’s module in `sys.modules` and pass that same object to `handlers_for(api)`/`schemas_for(api)`. Two copies mean duplicate stores, caches, and threads.
2. **Config cache.** If the standalone config reader caches in memory, invalidate after `set_config`. `comfy_endpoint.plugin_setting` reads on every access; a read-through implementation is safest.
3. **Startup handler.** The video recovery path is on `router.on_startup`. Confirm it runs after `include_router`; otherwise waiting takes are not recovered after restart.
4. **State migration.** `state_root` refuses both `flux3-console` and `film-suite`. Treat migration as a copy with backup and verification, never an automatic merge.
5. **Linux records.** Without `LOCALAPPDATA`, records go to `/tmp`. Set it or patch `records_base()`.
6. **Media paths.** Never expose raw filesystem paths in browser responses. Use opaque refs and approved-root checks.
7. **Media auth.** `<video>`/`<audio>` cannot send an `Authorization` header. Use a same-origin cookie or signed URL.
8. **Tool description bloat.** 201 full Hermes descriptions are too large for MCP context. Compact them; keep full text as resources.
9. **Payments/remote generation.** `paid/` is absent; do not promise remote paid providers.
10. **No tests.** Add a smoke suite before changing auth or state.

The React/SDK singleton and theme traps apply only if someone reopens the rejected bundle-reuse option.

---

## 10. Plan mapping

| Knowledge topic | Where the plan handles it |
|---|---|
| Python composition and shims | Python application layer |
| State roots and migration | State root and migration |
| Auth and caller scope | Auth; Caller scope |
| Settings writer | Settings |
| Media streaming | Media |
| Browser pages and vanilla TS | Browser control room with Astro |
| MCP catalog, profiles, resources | MCP server |
| OpenCode CLI config and skills | MCP server; OpenCode CLI config |
| Dependencies and package data | Packaging and dependencies |
| Tests and acceptance | Testing; Acceptance criteria |
| Deferred desktop work | Deferred option: OpenCode Desktop |

---

## 11. Reference index

Paths relative to `original-continuo/`.

- `plugin.yaml` — manifest, 212 tools, dependencies, config schema.
- `BUILD-INFO.json` — catalog build metadata, 501 files, 212 tools.
- `__init__.py:1371` — `register(ctx)`.
- `__init__.py:1414` — settings door.
- `dashboard/plugin_api.py` — FastAPI router composition.
- `dashboard/routes/shared/validation_1.py` — router definition.
- `dashboard/routes/shared/bootstrap_1.py:15` — `tools.url_safety` import.
- `dashboard/routes/shared/profile_1.py:4` — `get_hermes_home`.
- `dashboard/generation/comfy_endpoint.py:104` — `plugin_setting`.
- `dashboard/routes/shared/settings_1.py:114` — settings writer.
- `dashboard/studio_core/image_core/caller_scope.py:38,197,272` — caller gate.
- `agent_tools.py:23,294,337,389` — route tools, schemas, handlers, registration.
- `dashboard/timeline/resolver.py:231` — `hermes-media` scheme.
- `dashboard/local_data/__init__.py:34` — Linux temp records.
- `dashboard/routes/generation/job_authors_1.py:8-23` — `_FILM_CALLER`, `artist|hermes`.
- `dashboard/routes/generation/video_line_1.py:509` — startup recovery.
- `desktop/plugin.js:51794,96394,107036` — media scheme.
- `desktop/plugin.js:129745` — Hermes CSS dependency note.
- `desktop/plugin.js:131965` — default plugin export.
- `skills/*/SKILL.md` — portable skill text.

---

## Appendix A — Upstream page-bridge tool identifiers (excluded)

Music (6):

- `continuo_music_state`
- `continuo_music_action`
- `continuo_music_analyze`
- `continuo_music_describe`
- `continuo_music_events`
- `continuo_music_spans`

Image (3):

- `continuo_image_state`
- `continuo_image_catalog`
- `continuo_image_action`

Suite (2):

- `continuo_suite_state`
- `continuo_suite_action`

These read or write heartbeat snapshots from `dashboard/music_bridge.py`, `dashboard/image_bridge.py`, and `dashboard/routes/shared/suite_bridge.py`. They are useful only with a UI connected and are excluded from the headless MCP surface.

## Appendix B — Upstream route tools that resolve caller identity (mapped to `cineo_*`)

- `continuo_image_sources` — `POST /image/sources/catalog`
- `continuo_film_image_preview` — `POST /projects/film-image/preview`
- `continuo_film_image_preview_cancel` — `POST /projects/film-image/preview/cancel`
- `continuo_film_image_prepare` — `POST /projects/film-image/prepare`
- `continuo_film_image_execute` — `POST /projects/film-image/execute`
- `continuo_film_image_status` — `POST /projects/film-image/status`

`continuo_film_image_inspect` (upstream identifier) does not call the caller gate, but requires an opened/cached project.

Everything else in the 201-tool surface uses body-scoped `owner_scope` / project references and is headless-capable once the backend is running.

## Appendix C — SDK exports used by the rejected bundle

```
Badge, Button, Codicon, ConfirmDialog, CopyButton, EmptyState,
GlyphSpinner, Input, KbdGroup, ListRow, PALETTE_AREA, ROUTES_AREA,
SIDEBAR_NAV_AREA, SegmentedControl, Select, SelectContent, SelectItem,
SelectTrigger, SelectValue, StatusDot, Switch, Textarea, Tip, atom, cn,
haptic, host, icons, pluginSettingsHref, relativeTime, useQuery, useValue
```

## Appendix D — Evidence limit

This audit did not run the backend. FastAPI, httpx, numpy, and librosa were missing from the audit environment. The import-failure claim for `tools.url_safety` is static, based on the import at `dashboard/routes/shared/bootstrap_1.py:15`, not a runtime trace. Verify it in the implementation environment before treating it as the only blocker.
