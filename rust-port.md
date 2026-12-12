# Rust port plan

Status: Phase 0, Phase 1 and the project lifecycle slice are implemented in
Cineo 0.76.0. The Rust shell serves the web app, auth, health, SSE, capabilities,
runtime, approved folders, project create/open/state, recent projects, timeline
reads/writes/apply, script reads/writes/revisions and scene operations, sample
project copy, picture import, the image/take media feed, media marks, media
streaming, shot-plan and elements read/write, and previz read/block/write/
camera/figure/review, previz guide clips, the image/video/audio job list,
ComfyUI submit/poll/cancel and ready-output publication for local H3
workflows, and a generic ComfyUI manifest compiler. The Python proxy is gone:
every one of the 252 contract paths answers natively, timeline source
resolution (`refs`/`read` with `resolve:true`) is ported, and an unregistered
path answers the native 404 envelope. Missing-output reconciliation,
image-producer submit/status, picture collection, image edits read/write,
project references, job dismissal, GPU/Wan reads, voice document routes, the
suite bridge, project naming/rename/metadata, timeline revisions, the
generation catalog, media uploads/probes, image edit jobs, compose, mask,
upscale, preview, Deliver/refusal jobs and the MCP transport are all ported;
the remaining known gaps below are engine-up behaviors (live ComfyUI, librosa)
outside the conformance surface, not proxy dependencies.

## Resume checkpoint — 2026-12-01

Last shipped state: `v0.32.0`. The working tree is clean after the release
commit. `main` is ahead of `origin/main`; nothing has been pushed.

Resume verification:

```bash
git status -sb
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
.venv/bin/python -m pytest tests -q
```

Current baseline: the full Rust test workspace and the Python test suite pass,
and the conformance runner reports every request PASS except the one known
intentional capability difference (`GET /api/capabilities` `$.features.sse`).
All 252 contract paths answer natively; unregistered paths answer the native
404 envelope. The proxy fallback and `CINEO_PYTHON_URL` are removed.

Implemented slices:

- Shell/auth/CSRF/SSE/health/capabilities/runtime/folders; project lifecycle,
  state, recent projects and sample open.
- Script Fountain/FDX/PDF, scenes, revisions, import/export and review.
- Timeline read/write/apply subset, timeline revision list/read.
- Media picture import, feed, marks, image/take streaming and thumbnails;
  ffprobe/frame helpers ready for the probe/frame routes.
- Shot plan, elements, previz read/block/write/camera/figure/review/clip.
- Image/video/audio job list, ComfyUI submit/poll/cancel, output publication,
  missing-output reconciliation and `/jobs/dismiss`.
- Image-producer submit/status/catalog/session/model-files/loras/lora-thumbs/lora-info, image ledger
  rows, owner mapping and PNG collection; image edits read/write; job-dismissed
  and owner files.
- Project references, naming/rename/metadata and `projects/state` extras.
- Voice document routes: state read/write, take/set, match, history.
- Suite bridge state/actions/ack; GPU and Wan catalog; generation catalog.
- H3 take facts: freeze-check and lineage reads; video-step manifests and
  support validation; upscale settings/plans and sound checks.
- Approved-root resolver; media list/probe/frame/peaks/poster/trim routes; take
  review start/read/note/decide; Loose-work folders and folder grants.
- Native MCP transport and the 208-tool catalog; route tools dispatch through
  the HTTP API, with brief/wait/script_apply/media_import/help native.
- Project references, naming/rename/metadata/output folder, Loose-work
  folders and grants;
  timeline revision/refs reads; take review.
- Voice document reads/writes and the voice runtime (generate, import, takes,
  re-cut, sound, words, targets, transcribe); music song ranges, recipe reads.
- Media list/probe/frame/peaks/poster/trim/prepare/thumb and control
  list/use; image export options/session, upscale/mask capabilities, the image
  mask job and recipe reads; image producer workflow/context/keep/cancel, box,
  source catalog, steps and recipe routes; image preview/live and the image
  workbench bridge; image edit submit/capabilities/status/result; image
  upscale/compose/geometry submit and picture export; timeline peaks/QC,
  footage/audio placement, use-in-cut and export; project delivery uploads,
  exports and Wan; native MCP export/artifact_path composites; generation
  health, H3 controls and take finish/upscale submission; Rust-vs-Python
  conformance runner with a starter 15-request and fixture-backed
  22-request manifest; image upscale
  SeedVR2 engine submission and publication; image compose passthrough
  submission and publication; timeline delivery two-pass loudnorm; image-ledger quarantine/settlement transitions and running/job_lost
  polling; native edges/depth/pose/camera control extractors.
- Music song IN-OUT marks (`music/range` read/write), music analysis/song
  map/evidence/bridge/generation and audio stems; engine settings, style
  browser, model catalog and scene analyse/camera/maps; recipe stamp/backfill;
  subtitles, shot chain and film image.
- Timeline refs, image export options/session, core health, dependencies,
  the events ping and recipe reads.
- Tool contracts carry method/path/core/composite dispatch data; the static
  generation catalog is generated from Python and checked in.

Ordered next work:

1. Close the remaining engine-up and conformance gaps: script derived shape
   and timeline summary detail, image-ledger transitions, edit box/LaMa,
   preview hub and timeline stems/subtitles.
2. ~~Remove the Python proxy and the Python dependency once conformance
   passes.~~ Done in 0.76.0: the proxy fallback, the `CINEO_PYTHON_URL`
   setting and the media-stream/thumb proxy branches are removed; timeline
   source resolution is native. The Python tree stays only as the conformance
   reference and the packaged local service.

Route surface: 246 of 252 contract entries are registered natively. The
remaining four (`/`, `/login`, `/login/`, `/media/stream`) are served by the
static and media routers rather than the `/api` route table.

Known gaps in shipped slices:

- ComfyUI submission accepts `comfyui-local` only; image submission uses the
  current Krea 2 defaults/capability hashes and a fresh draft context.
- Previz blocking remains a subset: set-piece camera targeting and helm/console
  rules are not fully ported.
- Image jobs already `ready` are collected when status is requested, not
  automatically from the jobs list.
- Job dismissal does not read refused-job causes yet and has no process/file
  lock; the SSE `jobs.changed` event is not emitted.
- Suite bridge validation covers the suite snapshot/action/ack tables; the
  image and music bridges are not ported.
- Media probe/frame helpers exist and their HTTP routes are ported; ffmpeg
  probes run without the Python timeouts and child-environment allowlist.
- Timeline refs with `resolve:true` and timeline reads with `resolve:true`
  resolve natively (takes, pictures, footage, the song fallback and the
  music lane); full timeline algebra and media uploads remain partial.
- Scene take resolution and recipe stamping lack the private-operation receipt
  fallback; model readiness does not compile workflow graphs; scene camera
  needs `camera_flow.py`.
- Voice: no re-duck on Add to cut, no live generate progress, no `job_lost`
  settlement, no ASR child timeout, and no moved-footage relink.
- Project delivery: Wan is untested against a live engine/weights and there
  is no live end-to-end encode test.
- Image upscale owner tokens are not Python-verifiable, memory errors are not
  mapped to `out_of_memory`, prompt rejection is a finite 502, and publication
  uses the generic first-image publisher.
- Script read returns a reduced derived shape (no `fountain`, page
  line/scene/break detail); timeline read ignores `detail: "summary"`.
- Image upscale owner tokens are not Python-verifiable; publication uses the
  generic first-image publisher.
- The conformance starter manifest is engine-independent; engine-down image
  compose needs a shared published-image fixture.
- Generation finish/upscale submission is tested against a mock engine, not a
  live ComfyUI; live inference and weights are unverified.
- Camera control RANSAC tie-breaking can differ from numpy PCG64; timeline
  export lacks stems/music_dry, subtitle burn-in,
  nested-cut flattening, speed curves and framing rendering; verification is
  structural and the queue is in-process.
- Image upscale/compose engine submission and publication are not ported;
  geometry live execution is untested; lossy WebP export is refused.
- Image edit box rendering, LaMa inpaint removal and non-Qwen latent-mask
  adapters are not ported; readiness does not check live model files.
- Image live preview needs the ComfyUI websocket hub; preview is ledger-only.
- Image workflow submission needs the pinned graph compilers/reference
  upload; live box detection, pinned workflow health and the preview-hub steps
  source are not ported.
- Music analysis needs `librosa`; song-map needs the external song engine;
  stems need stored output or ComfyUI; music generation cannot submit without a
  live engine.
- Chain `measure` needs the unported camera-flow engine; subtitles need cached
  words or an external ASR; chain picture binding skips the kept ledger; film
  image receipt/binding hardening is partial.

Goal: replace the Python backend with one Rust binary while keeping the web app,
the HTTP API, the MCP surface and the on-disk project format unchanged.

This is a compatibility project first and a rewrite second. The Python backend is
the reference implementation until each area passes conformance and is cut over.

## 1. Scope

### In scope

All application-owned Python:

- `core/` — Continuo dashboard, routes, domain logic, jobs, generation
  orchestration, timeline, script, media, audio, previz, export and MCP route
  metadata.
- `local/cineo/` — FastAPI composition, auth, config, state, folders, media,
  SSE, MCP server, Wan adapter, CLI and shims.
- Python tests and fixtures needed to prove parity.

The Rust binary will serve:

```text
GET  /*                 web/dist static files
GET  /events            Server-sent events
GET  /media/thumb       thumbnails
GET  /media/stream      Range streaming
*    /api/*             the 227 core routes plus the 27 host routes
*    /mcp               MCP over streamable HTTP
```

### Out of scope

- `web/` — unchanged Astro and vanilla TypeScript app.
- ComfyUI itself, its custom nodes and its model inference.
- `ffmpeg` and `ffprobe` — external binaries, invoked by Rust exactly as Python
  invokes them now.
- Model weights and model runtimes: Qwen, Wan, Whisper, Silero, LaMa, Beat This!,
  etc.
- Paid/remote providers that are absent from this checkout.
- MiniMax H3 generation on this 12 GB machine.
- The optional OpenCode Desktop panel.

External processes may stay Python if they are model runtimes. Cineo itself must
not require Python after cutover.

### Fixed decisions

1. The web app is not modified for the port. API compatibility is the contract.
2. Existing project folders open without migration.
3. One process owns a project area at a time. Rust and Python never write the same
   state concurrently.
4. Areas are cut over behind feature flags after shadow testing.
5. `ffmpeg`/`ffprobe` remain subprocesses. Do not replace them with Rust codecs
   for authoring-critical paths.
6. Optional model work may remain external over HTTP or CLI. No Python import,
   embedded interpreter or Python-sidecar call from the Rust binary.
7. Linux x86_64 is the first target. Windows/macOS compatibility is a separate
   gate after Linux parity.

## 2. Current inventory

Measured at `v0.6.0`:

| Area | Files | Python lines | HTTP routes |
|---|---:|---:|---:|
| `core/dashboard/generation` | 73 | 36,924 | — |
| `core/dashboard/studio_core/image_core` | 11 | 10,724 | — |
| `core/dashboard/studio_core` | 11 | 10,124 | — |
| `core/dashboard/routes/generation` | 33 | 9,196 | 21 |
| `core/dashboard/timeline_export` | 26 | 8,362 | — |
| `core/dashboard/music_core` | 11 | 6,779 | — |
| `core/dashboard/timeline` | 18 | 5,644 | — |
| `core/dashboard/routes/projects` | 27 | 5,363 | 72 |
| `core/dashboard/routes/image` | 19 | 4,515 | 37 |
| `core/dashboard/script` | 11 | 3,637 | — |
| `core/dashboard/routes/media` | 9 | 2,717 | 16 |
| `core/dashboard/routes/music` | 11 | 2,018 | 22 |
| `core/dashboard/routes/shared` | 16 | 2,173 | 6 |
| `core/dashboard/routes/audio` | 3 | 526 | 11 |
| `core/dashboard/routes/planning` | 3 | 564 | 11 |
| `core/dashboard/routes/voice` | 2 | 795 | 11 |
| `core/dashboard/routes/scene` | 2 | 303 | 4 |
| `core/dashboard/routes/styles` | 2 | 186 | 5 |
| `local/cineo` | 13 | 4,031 | 27 host routes |
| **Total Python** | **351** | **128,265** | **216 decorators / 227 route objects + 27 host; 252 effective paths** |

Other contract sizes:

- 201 route-backed MCP tools.
- 7 MCP composites: `brief`, `wait`, `script_apply`, `media_import`, `export`,
  `artifact_path`, `help`.
- 4 MCP resources and 6 resource templates.
- 35 ComfyUI workflow manifests.
- 44 Python tests.
- 201 tools in `core/agent_tools.py`; 208 visible tools including composites.

These numbers must be generated from the tree during Phase 0, not trusted from
this document. The generated contracts become the build input.

## 3. Compatibility contract

The port is done only when these are true.

### HTTP

- Same method, path, status code and response body for every active route.
- Same error envelope per route family:
  - core: `{"error": {"code", "message", "retryable", "next"}}`
  - host: `{"error": {"code", "message"}}`
  - timeline/generation refusals: `{"ok": false, "reason_code", "message"}`
- Same `Content-Type`, `Content-Disposition`, `Content-Range`, `Accept-Ranges`
  and cache headers for media.
- Same cookie name, CSRF header, redirect behavior and auth failures.
- Same SSE event names and payload keys. Heartbeat stays 15 seconds.

### State

- Same directory layout under `CINEO_HOME` and project folders.
- Same JSON bytes for every document Rust writes from the same operation.
- Same revision numbering, retained revisions and request-id replay records.
- Same atomic-write and lock behavior.
- Same path rules: approved roots, symlink checks, no paths in API answers.

### MCP

- Same wire names, titles, descriptions, input schemas, annotations and results.
- Same `full` and `core` profiles.
- Same resources, templates, `help` behavior and skill resources.
- OpenCode sees the same tool list and the existing skills work unchanged.

### Media and exports

- Same frame counts, rates, channel counts and stream layout.
- Exports are frame-accurate and semantically equal. Container bytes may differ
  only where the current output is not deterministic; document every exception.
- Thumbnails remain representative; Range requests remain byte-exact.

### CLI

Same commands and output shape:

```text
cineo serve [--host --port --open --log-level]
cineo open
cineo token [--rotate]
cineo doctor
cineo migrate --from
cineo folders list|add|remove
cineo mcp-config
cineo version
```

## 4. Target architecture

```text
                         ┌────────────────────────────┐
web/dist ───────────────►│ cineo-api (axum)           │
                         │ auth · CSRF · SSE · static │
                         └─────────────┬──────────────┘
                                       │
              ┌────────────────────────┼────────────────────────┐
              │                        │                        │
      ┌───────▼────────┐      ┌────────▼───────┐       ┌────────▼───────┐
      │ domain crates  │      │ cineo-comfy    │       │ cineo-mcp      │
      │ store/script/  │      │ HTTP + WS      │       │ 208 tools      │
      │ timeline/media │      │ job compiler   │       │ resources      │
      └───────┬────────┘      └────────┬───────┘       └────────────────┘
              │                        │
      ┌───────▼────────┐      ┌────────▼───────┐
      │ project files  │      │ ComfyUI        │
      │ JSON + media   │      │ external       │
      └───────┬────────┘      └────────────────┘
              │
      ┌───────▼────────┐
      │ ffmpeg/ffprobe │
      │ external       │
      └────────────────┘
```

The Rust process is single-tenant and loopback-only, like the Python process.
It may spawn only fixed, resolved binaries (`ffmpeg`, `ffprobe`) and optional
external model workers configured by the operator.

## 5. Repository layout

Keep the Python tree in place during the transition. Add a Rust workspace beside
it:

```text
rust-port.md
Cargo.toml                 # workspace
crates/
  cineo-contracts/         # generated route/tool/workflow/state schemas
  cineo-domain/            # IDs, errors, canonical JSON, paths, time
  cineo-store/             # project store, locks, revisions, atomic files
  cineo-script/            # Fountain, FDX, PDF, scene/shots/elements
  cineo-timeline/          # timeline document and edit algebra
  cineo-export/            # EDL, FCPXML, FCP7, OTIO, film plan, subtitles, QC
  cineo-media/             # probes, uploads, thumbnails, media refs, Range
  cineo-audio/             # peaks, loudness, mix, fades, ducking, Silero
  cineo-previz/            # set, figure and camera rules
  cineo-comfy/             # ComfyUI client, compiler, jobs, preview
  cineo-images/            # image producer, materials, edits, masks
  cineo-music/             # song maps, beat grids, range interpretation
  cineo-voice/             # ASR orchestration
  cineo-api/               # Axum composition, auth, SSE, static
  cineo-mcp/               # MCP server and composites
  cineo-cli/               # clap commands
  cineo/                   # binary
rust/
  contracts/               # generated JSON contracts, checked in
  fixtures/                # shared golden fixtures and media
  tests/                   # workspace integration tests
src/                       # thin binary entry point (or crate above)
```

After cutover, remove `core/` and `local/`, freeze a Python tag for reference, and
keep the Rust workspace paths stable.

## 6. Technology choices

| Need | Crate |
|---|---|
| Async runtime | `tokio` |
| HTTP server | `axum`, `tower`, `tower-http` |
| JSON | `serde`, `serde_json` (preserve order via `preserve_order`) |
| Schema | `schemars` for Rust types; contracts stay JSON-first |
| Errors | `thiserror`, `anyhow` only at binary edges |
| Auth | `axum-extra` cookies, `hmac`, `sha2`, `subtle`, `rand` |
| HTTP client | `reqwest` |
| ComfyUI WebSocket | `tokio-tungstenite` |
| Files/locks | `fs4` or `fd-lock`, `tempfile`, `walkdir` |
| IDs/time | `uuid`, `time` |
| Images | `image`, `fast_image_resize`, `imgref` |
| Audio decode | `ffmpeg` pipe to `f32le`; `symphonia` only for tests |
| Resampling | `rubato` |
| Loudness | `ebur128` or parsed `ffmpeg ebur128` |
| ONNX | `ort` (`ndarray`) for Silero |
| XML | `quick-xml` |
| ZIP | `zip` |
| PDF | `printpdf`, `fontdb` |
| Subtitles | existing text formats; raster burn-in through ffmpeg |
| Geometry | `glam`, `num-rational`, `ordered-float` |
| MCP | `rmcp` first; JSON-RPC fallback on Axum |
| CLI | `clap` |
| Logging | `tracing`, `tracing-subscriber` |
| Tests | `insta`, `proptest`, `wiremock`, `assert_cmd` |
| Benchmarks | `criterion` |

Do not add an ORM. State is JSON files, not a database.

Do not add a JavaScript runtime. The web app is static.

## 7. Core design details

### 7.1 Canonical JSON and hashes

This is the highest-risk area. Python writes compact JSON with:

```python
json.dumps(value, ensure_ascii=False, allow_nan=False, separators=(",", ":"))
```

Some records use `sort_keys=True`. Workflow fingerprints and timeline request
hashes use SHA-256 over those bytes.

Rust must implement a `canonical` module with:

- UTF-8, no ASCII escaping.
- No spaces after `:` or `,`.
- `allow_nan=false` equivalent: reject NaN/Infinity.
- Python-compatible float formatting. Use a tested formatter, not the default
  serializer, until proven equal.
- Stable object order matching the source struct or `sort_keys` mode.
- A compatibility test that generates thousands of values in Python, writes the
  bytes, and asserts Rust produces identical output.

Never parse and reserialize a document unless the operation changes it. Preserve
original bytes for untouched files. When a document is read for hashing, hash the
raw bytes, not a Rust `Value`.

### 7.2 Project store

Implement the same operations:

- Resolve a project by id and directory.
- Revalidate the project folder against the approved roots.
- Take a per-project lock before read-modify-write.
- Read/write documents under `state/`, `script/`, revisions and caches.
- Atomic write: temp file in the same directory, fsync file, rename, fsync
  directory, preserve mode.
- Retain revision files with the same names and limits.
- Write job receipts and request-id replay records.

Use `spawn_blocking` for file IO and hashing. Hold locks across the full
transaction, not per file.

### 7.3 Domain model

Port schema strings exactly:

- `studio.project-state/1`
- `studio.script/1`
- `studio.timeline/1`, `studio.timeline/1.1`
- `studio.shot-plan/1`
- `studio.elements/1`
- `studio.previz/1`
- `studio.jobs-list/1`
- `studio.media-feed/1`
- generation schemas and image producer schemas

Use `serde(flatten)` or explicit unknown-field preservation wherever the Python
model allows extra keys. A typed struct that drops unknown data is a bug.

### 7.4 Paths and media refs

Port the host media layer:

- Opaque media refs with a process-local registry.
- Projects only under approved roots.
- Symlink/reparse checks and path traversal refusal.
- `Content-Range` parsing and `206` responses.
- `HEAD` support.
- Thumbnails via `image` for pictures and `ffmpeg` for video frames.
- Upload size limit (2 GiB in the current host) and suffix classification.

No API response may contain a filesystem path.

### 7.5 Auth

Port `local/cineo/auth.py` exactly:

- Token file `runtime/token`, mode `0600`.
- `CINEO_TOKEN` environment override.
- Bearer header `Authorization: Bearer <token>` with constant-time compare.
- Bootstrap tokens: 24-byte URL-safe, 5-minute TTL, single use, in memory.
- Session cookie `cineo_session`, 12-hour TTL, in memory, `HttpOnly`,
  `SameSite=Strict`, path `/`.
- `X-Cineo-CSRF: 1` required for cookie-authenticated writes.
- Exact Origin scheme/host/port match.
- Host allowlist: loopback names plus configured host; `testserver` only in tests.

On restart, sessions are lost. Do not silently persist them.

### 7.6 SSE

Port `/events`:

- `retry: 3000`
- initial `hello` event with event list and version
- 15-second keepalive comment
- event names from `film_events`
- 200-entry bounded subscriber queues, drop-oldest behavior

Use a Tokio broadcast channel or per-subscriber channels with the same
drop-oldest semantics.

### 7.7 Jobs

Port the durable job model:

- Image jobs, video takes, timeline exports and Wan jobs.
- States and transition names used by the UI.
- Startup recovery for interrupted jobs.
- Cancellation and timeout behavior.
- `provider_job_id` mapping to ComfyUI prompt ids.
- Admission limits (`max_active_studio_jobs`, submit interval).

Do not invent a new job schema. Keep the existing JSON stores until a later
version explicitly migrates them.

## 8. Subsystem plans

### 8.1 Projects, folders, settings, state

Routes: 72 under `routes/projects`, plus host project and folder routes.

Port:

- recent projects, sample project copy, project create/open
- project state read/write and revisions
- folder add/list/remove
- settings read/write, ComfyUI folder/URL settings, GPU status
- dependencies and health
- migrations from `~/.hermes`

Acceptance: project/folder/state routes pass shadow diff; state bytes unchanged.

### 8.2 Script

Port:

- Fountain parse/write with scene ids and shot ids
- FDX import
- PDF layout and page counting
- scene add/write/omit/delete/move/aside
- act breaks, title page, page size, scene numbers
- revisions and conflict behavior
- shot picture marks and legacy tag migration

Use a real parser (`winnow` or `nom`), not line regexes. Port the existing fixture
corpus and compare derived `numbers`, `pages`, `shots`, `characters`, `places`,
`lines`, `aside`.

PDF output must be page-identical where text extraction is compared; glyph
rendering may differ if fonts differ, but the CLI must produce a valid PDF with
the same pagination.

### 8.3 Timeline

Port the full algebra, not a subset:

- append, insert, overwrite, split, trim, roll, slip, move, delete, swap_take
- set_audio, set_enabled, set_label
- markers: add, move, remove, set
- music: place, remove, fit_to_beats, trim_to_picture
- sound: add track, place clip, set gain, fades, link/unlink
- volume keys, auto ducking
- transitions, retime, speed curves, holds
- freeze, fit_to_fill, set_frame, nesting, duplicate/delete timeline
- lift/extract range, slide, place_with_parent
- dry_run, `request_id` idempotency, revision conflicts

Start from the FilmCraft `crates/edit` implementation named in
`core/dashboard/timeline/ops.py`. Adapt it to Cineo's integer-frame magnetic
storyline and schema. Do not translate the Python line by line.

Acceptance: the existing timeline fixtures are byte-identical, plus property
tests for trim/roll/slip invariants.

### 8.4 Export and delivery

Port:

- render plan and source resolver
- film/audio mix via ffmpeg
- FCPXML, FCP7, EDL, OTIO
- subtitle generation and burn-in
- QC: duration, frame count, loudness, true peak, black/freeze checks
- export queue, cancel, status, file download
- deterministic package naming

Reuse FilmCraft `crates/interchange` for FCP7/FCPXML where it matches. Keep the
existing ffmpeg command plan as the authority; build argument vectors as data and
snapshot-test them.

Acceptance: same frame counts, stream layout, loudness and XML semantic
structure. Video encodes are compared by decoded frames, not container bytes.

### 8.5 Media and uploads

Port:

- upload streaming and suffix classification
- image import with material hashing
- video/audio footage registration
- media feed and marks
- probes and metadata
- thumbnails
- Range/HEAD streaming
- deletion/dismissal rules

Acceptance: browser upload/play/seek tests pass; refs never leak paths.

### 8.6 Audio and speech

Port:

- waveform peaks (same buckets and min/max)
- loudness measurement
- fade/gain/volume-key calculation at read and export
- preview FLAC base64
- auto-duck using Silero VAD

Use ffmpeg to decode to `f32le` exactly like Python (`timeline_peaks_1.py`). Use
`ort` for Silero with the pinned `silero_vad.onnx`, inputs `input`, `state`, `sr`,
window 512, context 64, threshold 0.40, gap 200 ms, min 100 ms, max 4 hours.
Cache regions by file SHA-256.

Acceptance: peaks match within the JSON rounding already used, and ducking
regions match on a fixture set.

### 8.7 Music

Port song maps, beat grids, range interpretation, evidence and analysis jobs.
This is mostly DSP around librosa/Beat This!.

Preferred path:

1. Port deterministic song-map and range logic to Rust.
2. For beat detection, evaluate an external worker with the same output contract.
3. Only port the DSP if quality parity is proven on the corpus.

Acceptance: same beat/downbeat/section times for fixtures within the documented
tolerance; song maps remain readable.

### 8.8 Previz, shot plan and elements

Port:

- shot plan read/write and camera authority
- elements read/write and versions
- previz set, boxes, figures, overrides, kept frames
- block-scene rules
- camera and figure updates
- proposal create/undo/dismiss

The 3D renderer stays in the web app. Rust returns the same data.

Acceptance: blocked scenes produce the same figures, boxes and cameras; proposal
undo is conflict-safe.

### 8.9 Generation and ComfyUI

This is the largest subsystem. Do not hand-port 35 graphs.

Build one generic manifest engine:

- Load `manifest.json` and the API graph.
- Validate `fixed_assertions`, model filenames, class types and output shape.
- Apply only declared mutable JSON pointers.
- Validate parameters against the descriptor.
- Check live `/object_info` classes and input schemas.
- Apply LoRAs and prompt-enhancer branches where declared.
- Submit `/prompt`, poll `/history`, read `/view`, stream progress and previews.
- Persist receipts and recover jobs.

Port the ComfyUI client:

- `/system_stats`, `/object_info`, `/prompt`, `/queue`, `/history/{id}`,
  `/view`, `/upload/image`
- WebSocket progress/preview
- cancellation and timeout rules
- admission limits and idle unload policy

Port the image producer:

- operation ids and idempotency
- materials hashing and import
- image edits, masks, box find, crops, exports
- job state and media feed integration

Port the active local targets first:

- Qwen-Image 2.1 create/edit
- Wan 2.2 TI2V 5B
- audio stems and the workflows actually used by the current project

Mark dormant/paid targets unsupported behind a capability flag. They can be
added without changing the engine.

Acceptance: recorded ComfyUI responses replay to identical graph JSON; a real
Qwen image and Wan video complete through Rust; job states match.

### 8.10 Voice, inpaint, styles, scene, chain

Port orchestration; keep inference external.

- Voice: upload, takes, history, ASR job orchestration. Use an external
  faster-whisper worker or `whisper-rs`; do not embed Python.
- Inpaint: move LaMa inference to ComfyUI or an external worker; Rust owns job,
  masks and output registration.
- Styles: search/detail/thumb cache and open-world HTTP.
- Scene: scene engine, camera flow and sync evaluation.
- Chain: shot chains, measurement and lineage.

If a feature has no acceptable external runtime, mark it unsupported rather than
blocking the whole port.

## 9. MCP server

Port `local/cineo/mcp.py` and `catalog.py`.

### Catalog

- 201 route tools from the generated route table.
- 7 composites.
- Exact wire names: `continuo_*` maps to unprefixed `name`; OpenCode adds
  `cineo_`.
- Exact compact descriptions and full descriptions.
- Exact JSON input schemas.
- Annotations: readOnly, destructive, idempotent, openWorld.
- `CINEO_MCP_PROFILE=full|core`.
- Sorted by group then wire name.

The tool catalog is **data**, not generated at runtime from Rust handler structs.
Commit `rust/contracts/tools.json` generated from Python in Phase 0. Rust loads
it and binds handlers by wire name. This guarantees descriptions and schemas do
not drift during the port.

After cutover, the JSON becomes canonical and Rust tests assert handler coverage.
Future changes update the JSON deliberately.

### Transport

- Streamable HTTP at `/mcp`, same session manager behavior.
- Bearer auth, no OAuth.
- Same initialize/list/call behavior and error shape.
- Same 400/404/405 handling.

### Resources

- `cineo://capabilities`
- `cineo://projects`
- `cineo://jobs`
- `cineo://catalog/tools`
- Templates: project brief, script, timeline, media, docs/tools, skills.

### Composites

`brief`, `wait`, `script_apply`, `media_import`, `export`, `artifact_path`,
`help` must preserve their field names and result shaping.

Acceptance: OpenCode `mcp list`, tool list count, schemas and a real `brief` call
match Python.

## 10. API implementation

### 10.1 Route manifest

Phase 0 generates `rust/contracts/routes.json`:

```json
{
  "name": "continuo_timeline_apply",
  "method": "POST",
  "path": "/api/projects/timeline/apply",
  "request_model": "TimelineApplyRequest",
  "response_kind": "json",
  "area": "timeline",
  "status": "python"
}
```

`status` moves `python -> rust -> verified`. CI fails if a route is `rust` but
has no conformance test, or `python` after the Python tree is removed.

### 10.2 Validation

Match Pydantic where it matters:

- required vs optional
- `extra="forbid"` versus allow
- strict integers/floats
- string length/pattern limits
- enum values
- 422 response shape

Write per-route tests from the generated schemas. Do not assume all routes use
the same validation behavior.

### 10.3 Error mapping

Keep route-specific errors. A global `IntoResponse` that flattens all errors into
one shape will break the UI and agents.

### 10.4 Proxy fallback (removed in 0.76.0)

The Rust server once proxied unimplemented routes to a Python process on an
internal loopback port (`CINEO_PYTHON_URL`). With the port complete, every
contract path answers natively and unregistered paths answer the native 404
envelope; the proxy, the `Proxy` type and the media-stream/thumb proxy branches
are removed. The rules below are kept for the record.

Rules:

- Proxy only whole areas, never single writes inside a shared document.
- Preserve method, query, headers, body and cookies.
- Stream large uploads/downloads; do not buffer.
- Return the Python response unchanged, including headers.
- Disable the proxy once an area is verified.

## 11. Migration phases

### Phase 0 — Contract and harness (3 weeks)

Deliverables:

- `rust/contracts/routes.json`
- `rust/contracts/tools.json`
- `rust/contracts/workflows.json`
- project/state fixtures
- request recorder middleware for Python
- conformance runner
- FilmCraft crate audit

Exit criteria:

- CI can run the same request against Python and Rust and diff normalized output.
- Inventory of active/dormant/drop routes and workflows is checked in.
- FilmCraft code is vendored or rejected with a written decision.

### Phase 1 — Rust shell (4 weeks)

Deliverables:

- Axum app, static web, health, capabilities, runtime
- auth, bootstrap, cookie, bearer, CSRF, Host/Origin
- SSE
- CLI skeleton
- Python proxy fallback
- `cineo doctor`

Exit criteria:

- Browser loads and signs in through Rust.
- All health/auth/browser-shell tests pass.
- Proxy preserves uploads, downloads and Range requests.

### Phase 2 — Store and projects (6 weeks)

Deliverables:

- project store, locks, atomic writes, revisions
- projects, folders, state, settings, jobs, migrations
- canonical JSON module

Exit criteria:

- project/folder/state routes verified.
- State bytes identical for a corpus of operations.
- Crash/restart recovery test passes.

### Phase 3 — Script (5 weeks)

Deliverables:

- Fountain/FDX/PDF
- scene/shots/elements operations
- revisions and conflicts

Exit criteria:

- Script fixtures and PDF pagination match.
- Scene ids survive edits and undo.

### Phase 4 — Media and uploads (5 weeks)

Deliverables:

- upload streaming, refs, thumbs, Range
- probes, marks, media feed
- image import and footage registration

Exit criteria:

- Browser upload/play/seek tests pass.
- No path leakage in any response.

### Phase 5 — Timeline, audio and previz (10 weeks)

Deliverables:

- timeline algebra and revisions
- markers, retime, transitions, nesting
- peaks, loudness, mix, ducking
- previz/shot-plan/elements

Exit criteria:

- Timeline fixtures byte-identical.
- Ducking and mix fixtures match.
- Previz browser tests pass.

### Phase 6 — Export and delivery (8 weeks)

Deliverables:

- render plans, ffmpeg jobs
- EDL/FCPXML/FCP7/OTIO
- subtitles, QC, queue, downloads

Exit criteria:

- Frame counts and decoded frames match.
- XML validates and matches the Python structure.
- Deliver browser tests pass.

### Phase 7 — Generation and ComfyUI (12 weeks)

Deliverables:

- client, manifest engine, jobs, recovery
- image producer/materials/edits
- Qwen and Wan active targets
- workflow health and capability projection

Exit criteria:

- Recorded ComfyUI graphs match byte-for-byte.
- Real Qwen image and Wan clip complete through Rust.
- Dormant targets report unsupported cleanly.

### Phase 8 — MCP (8 weeks)

Deliverables:

- catalog loader and 208 tools
- resources/templates
- composites
- transport/session behavior

Exit criteria:

- Tool list and schemas match Python.
- OpenCode connects and calls `brief`, `image_submit`, `timeline_apply`.

### Phase 9 — Optional model orchestration (8–12 weeks)

Deliverables:

- music analysis worker contract
- ASR worker or native path
- inpaint via ComfyUI/worker
- style cache and scene/chain completion

Exit criteria:

- Feature parity for the agreed optional set, or explicit unsupported status.

### Phase 10 — Cutover (4 weeks)

Deliverables:

- every active route `verified`
- proxy removed
- Python tree deleted
- single binary packaging
- docs and install updated
- tag `1.0.0`

Exit criteria:

- `python` is not required to build or run Cineo.
- Full browser suite passes against Rust only.
- Fresh-machine install from `AI-SETUP.md` works with the Rust binary.

## 12. Testing strategy

### Conformance

- Record real requests from the web app and MCP client.
- Replay against Python and Rust on cloned state.
- Normalize only dynamic values: timestamps, random ids, process ids.
- Compare status, headers, body and resulting state files.

### Golden fixtures

- Timeline fixtures already exist and must be reused.
- Add script, previz, export, auth and workflow fixtures.
- Store under `rust/fixtures/` with a manifest and SHA-256.

### Property tests

- Timeline trim/roll/slip/split invariants.
- Canonical JSON round-trips.
- Fountain parse/write idempotence.
- Path traversal and approved-root boundaries.
- Range parsing.

### Integration

- Real ffmpeg/ffprobe with tiny generated media.
- Mock ComfyUI with `wiremock` and recorded `/history`/`/view` answers.
- Real ComfyUI smoke test, marked `#[ignore]` unless env is set.
- Browser tests unchanged, pointed at the Rust server.

### CI gates

```text
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo test --features integration
python conformance runner (until cutover)
pytest tests (until cutover)
astro check + build
```

## 13. Security

- Loopback bind only. Reject non-loopback config.
- Token file mode 0600.
- Constant-time token compare.
- CSRF header and exact Origin check for cookie writes.
- Host header allowlist.
- Approved-root checks on every path; no path in responses.
- Upload limit and streaming size enforcement.
- No shell invocation; fixed argv for ffmpeg/ffprobe.
- Child process environment sanitized; no inherited secrets.
- Symlink/reparse refusal.
- No directory listing outside web assets.
- MCP bearer auth; no OAuth.

## 14. Performance targets

Parity first, then:

- cold start under 1 second
- idle RSS under 100 MB excluding in-flight media
- API p95 under 50 ms for reads
- Range streaming without buffering the file
- 4K timeline reads under 200 ms
- no blocking calls on the Tokio reactor

Do not optimize before conformance.

## 15. Delivery estimate

Assumptions: 4 experienced Rust engineers, FilmCraft reuse works, optional model
runtimes stay external.

| Track | Weeks |
|---|---:|
| Phase 0 | 3 |
| Phase 1 | 4 |
| Phase 2 | 6 |
| Phase 3 | 5 |
| Phase 4 | 5 |
| Phase 5 | 10 |
| Phase 6 | 8 |
| Phase 7 | 12 |
| Phase 8 | 8 |
| Phase 9 | 8–12 |
| Phase 10 | 4 |

Parallelized calendar: **9–11 months**. Two engineers: **14–18 months**. One
engineer: **20–24 months**.

These estimates assume the web app is untouched and the Python reference stays
available. Any “port it all in one branch” approach invalidates them.

## 16. Release sequence

| Version | Content |
|---|---|
| 0.7.0 | Rust shell, auth, static, SSE, proxy, conformance harness |
| 0.8.0 | store, projects, folders, script |
| 0.9.0 | media, timeline, audio, previz |
| 0.10.0 | export/delivery, generation, MCP |
| 0.11.0 | optional workers, hardening |
| 1.0.0 | Rust-only runtime; Python removed |

Every shipped-behavior commit updates `local/` version and changelog during the
transition. After cutover, the Rust package owns the version and the changelog.
Release commits are tagged `vX.Y.Z`.

## 17. Risks and mitigations

| Risk | Impact | Mitigation |
|---|---|---|
| Canonical JSON drift | revision/hash corruption | byte tests, raw-byte hashing, no reserialize |
| MCP schema drift | agents break | data-driven catalog from generated JSON |
| Timeline edge cases | wrong cuts | FilmCraft reuse, fixtures, property tests |
| ffmpeg differences | bad exports | same argv, decoded-frame comparison |
| Generation breadth | schedule blowout | generic manifest engine, active targets first |
| Music/ASR quality | feature loss | external workers, benchmark gate |
| Split-brain state | corruption | area ownership, locks, no mixed writes |
| Auth regression | security bug | parity tests, review, fuzz |
| Scope creep | never ships | route/workflow status manifest, explicit drop list |
| Windows/macOS gaps | platform regression | Linux first, platform gate later |

## 18. Definition of done

- One `cineo` Rust binary serves the unchanged web app.
- No Python process is needed for app logic, API, MCP, CLI or state.
- All 227 core routes and 27 host routes are verified or explicitly dropped.
- All 208 MCP tools match names, schemas, descriptions and results.
- Existing projects open without migration.
- Timeline and script fixtures are byte-identical.
- Exports are frame-accurate and semantically equal.
- Browser, CLI, MCP and security tests pass against Rust only.
- `AI-SETUP.md` and `INSTALL.md` describe the Rust install.
- The Python tree is deleted from `main` and preserved only in the final Python
  tag.

## 19. First two sprints

Sprint 1:

1. Create the Rust workspace and CI.
2. Generate `routes.json`, `tools.json`, `workflows.json` from Python.
3. Add request recording to the Python server.
4. Build the conformance runner and normalization rules.
5. Vendor/audit FilmCraft `edit` and `interchange`.
6. Write the canonical JSON compatibility test.

Sprint 2:

1. Build the Axum shell with static, health, auth, CSRF and SSE.
2. Add the Python proxy fallback.
3. Port `/api/health`, `/api/capabilities`, `/api/runtime`, `/api/folders`.
4. Add `cineo doctor`, `token`, `open`.
5. Make the browser smoke test pass through Rust.
6. Add CI comparison for the ported routes.

Do not start with timeline or generation. The shell and harness are what make the
rest of the port safe.
