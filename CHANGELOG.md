# Changelog

All notable changes to Cineo are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
[Semantic Versioning 2.0.0](https://semver.org/spec/v2.0.0.html).

## [0.85.0] - 2026-12-12

### Added

- Clip framing (lane w46-d, issue #4), end to end. `cineo-timeline` ports the
  reference's `frame_math.py` (`check_frame`, `value_at` half-up rounding,
  `progress`, `part_span`, `values_at`, `progress_of`, `rebase`, `part_fits`)
  and `ops_frame.py`: the `set_frame` verb (fit/zoom/x/y/move on V1 picture
  clips, `not_framable` for overlays and nested cuts, `_tidy` dropping frames
  that say nothing), `split_frame` (both parts keep the original move via
  `move.part {at, of}`), `shift_part` (a trim of a part's in edge moves its
  frames with it) and `fix_parts` after every targeted edit (a part an edit
  pushed outside the original move is rebased onto the clip). `split` itself is
  rewritten to the reference's `op_split` (named tracks, linked sounds cut with
  their picture, `nothing_to_split`), and `split_item` now keeps the framing.
  On the export side `cineo-export` ports `timeline_export/frame_chain.py`
  (`read_frame`, `moves`, `fitted_size`, `pre_chain`, `post_chain` perspective
  chain, `clip_fit`, `chain_for`): `PlanClip` carries `frame`, `frame_offset`
  and `frame_whole`, `render_film` draws the per-clip fit/move chain on
  segments, frozen and retimed clips and range pieces, and the package reports
  `frame_warnings` per format that drops framing. The verb conformance fixture
  grows 78 -> 105 cases (set_frame refusals, split/trim part maintenance,
  fix_parts rebases), all matching the Python reference.

## [0.84.0] - 2026-12-12

### Added

- Speed ramps (lane w6-tempo), the timeline side. `cineo-timeline` ports the
  reference's `speed_curve.py` in full on exact rationals (`num-rational`
  `BigRational`, matching Python `Fraction` at any length): `keys_of`, `q_of`,
  `position`, `speed_at`, `source_frames`, `duration_for`, `offsets`,
  `constant_keys`, `average_speed`, `check_keys`, `source_map`, `key_rows`,
  `normalise` and `fraction_text`. Nine verbs join `apply_ops`
  (`ops_pro.py`): `set_retime`, `fit_to_fill`, `freeze_frame`,
  `set_speed_curve`, `add_speed_key`, `move_speed_key`, `remove_speed_key`,
  `add_hold` and `snap_speed_key` (with the reference's `song_of` /
  `music_event_frames` beat grid, exact rational frame math and residual ppm),
  plus the curve guard (`curve_heads`/`curve_guard`, `CURVE_VERBS`/
  `CURVE_NEW_OK`) that refuses any edit moving a curved clip's first frame,
  and the schema-side curve branches: `clip_source_frames` maps through the
  curve, `handles` runs at edge speeds, and `active_timeline_index` matches
  `_timeline` exactly (raw id comparison, no index fallback). `trim` is now a
  full port of `op_trim` (handle clamps, neighbour clamps on free tracks,
  anchor drop, `_shift_in`/`_shift_out`/`_edge_moved` ripple) — it was a
  duration-only stub before. Two cross-check suites pin the port to the
  Python reference byte-for-byte: 106 curve-core cases
  (`rust/fixtures/curve-cases.json`) and 78 verb-layer cases
  (`rust/fixtures/verb-cases.json`, up from 16) covering every retime/curve
  verb, its refusals, the guard and trim.

## [0.83.0] - 2026-12-12

### Added

- Nested cuts end to end. The timeline crate now carries the reference's nest
  rules (`dashboard/timeline/nest.py`): `nested_refs`, `timeline_length`,
  `users`, `check_state`, `media_info` and `op_delete_timeline`, plus the
  edit-algebra helpers the placement verbs need (`make_clip`, split/ripple
  math, `insert_clip`, `op_overwrite`, `find_clip`, `split_item` with
  `split_linked`, overlay sort) and the `check_nest_state` self-check after
  every append/insert/overwrite/delete_timeline — matching the reference's
  `validate_state` → `nest.check_state`. `set_active` now reads `id` like the
  reference (`ops.py op_set_active`), not `timeline`. The export crate ports
  `export_nest.py` in full (`flatten_document`, `build_plan` nesting, the
  `nested_overlay`/`nested_sound_overlap`/`nested_retime_cut`/
  `nested_transition`/`invalid_timeline` refusals) and `Plan` now carries
  `nests`/`nest_ids`; clip and track gain defaults match the reference's
  `raw.get("gain_db", 0)` (missing key → 0, present-but-invalid refuses).
  `timeline_duck`'s enrich resolves cut sources through `nest.media_info`
  like the reference route layer. Two cross-check suites pin the port to the
  Python reference byte-for-byte: 18 export cases
  (`rust/fixtures/nest-cases.json`) and 16 verb-layer cases
  (`rust/fixtures/verb-cases.json`) covering nested-clip append/insert/
  overwrite, delete_timeline reassignment and every nest refusal code.

## [0.82.0] - 2026-12-12

### Added

- The paste-back lane for AI image edits (w24-edit): `stitch` pastes the
  model output back into the picture ONLY inside the soft mask, matching the
  reference's `image_edit_service.stitch` / `sky_replace` exactly — area
  edits join the matched output in the gradient domain through the membrane
  (`_laplace_fill`, seam-aware), Restyle registers the output on the kept
  area (block-shift phase correlation, mean move undone) and decontaminates
  its edge, and a Restyle with Sky settings runs the full Sky Replacement
  composite (v1 and the haze/water v2: clean-plate mirror fill, grain match,
  subject colour, horizon-aware sky synthesis, rim/slot refinement, haze and
  water overlays). `paste_for` selects the seam/matte/sky route per
  operation exactly like the reference's contract; the result route's proof
  carries the Sky proof when the `_sky_stitch` path ran. The numerical core
  lives in `cineo-media::paste` and reproduces the reference's scipy/numpy
  conventions (EDT with verified tie-breaks, scipy `median_filter` nearest
  border mode, `gaussian_filter` truncate/radius, pairwise summation order,
  numpy-linear percentile). Verified byte-for-byte against the Python
  implementation on eleven synthetic cases via the gated cross-check test
  `paste_cross` (CINEO_PASTE_CHECK_DIR) plus a comparison script.

## [0.81.0] - 2026-12-12

### Added

- Sky colour refinement for AI masks (lane w24-edit2, owner decision 2 —
  Photoshop Select Sky + Refine Edge / Lightroom Select Sky): a text mask
  for "sky" from `POST /api/image/mask-job` is refined by the picture's
  colour before the job answers, ported from the reference's
  `refine_sky_png` / `refine_sky`. Sky seen through small enclosed gaps
  (a mast-jib slot) and in the frame's top rows joins the matte; a
  sky-coloured pixel below the horizon (water reflecting the sky) stays
  out; thin dark lines through the sky (rigging, a mast) leave it, softly,
  by their hat over the old sky's local colour. The job's PNG, bbox,
  coverage and sha256 are the refined matte's.
- The numerical core in `cineo-media` (`sky.rs`): the reference's
  `local_colour`, `sky_horizon`, `sky_both_sides` and the normalised-
  convolution blur with its image pyramid above sigma 6, on the reference's
  own scipy/numpy conventions — half-sample reflection folded repeatedly,
  round-half-to-even, raster-order component labels, linear-interpolated
  median, an exact Euclidean distance transform. A gated cross-check test
  (`crates/cineo-media/tests/sky_cross.rs`, `CINEO_SKY_CHECK_DIR`) runs
  both sides on nine synthetic cases and the comparison checks them byte
  for byte.

## [0.80.0] - 2026-12-12

### Added

- The volume lane (lane fs-duck + p12-cutb): `set_volume_key`,
  `remove_volume_key`, `clear_volume_keys` and `auto_duck` on
  `POST /api/projects/timeline/apply`, ported from the reference's
  `ops_volume.py`. Volume keys sit in a sound clip's own source frames (they
  move, trim and split with it), gain in 0.1 dB steps added to clip and track
  gain and linear in dB between keys; a re-run of `auto_duck` replaces only
  auto keys, hand keys stay, and the track keeps its parameters (`duck`) for
  the next run.
- The local speech detector (lane fs-duck): `auto_duck` without `speech`
  fills the regions from the Silero VAD engine (`silero-vad-6.2`), the same
  python-subprocess pattern as the ASR lane — ffmpeg decodes to 16 kHz mono,
  the engine runs in a child runtime, regions are merged and cached per file.
  An engine that is absent or a different build answers the timeline's one
  unavailable refusal, never a half-ducked timeline.
- The re-duck after a dialogue edit (lane p12-cutb): an apply that changes
  the duck inputs (where the key-role sound is) re-keys every unlocked duck-on
  music track with its stored parameters in the same revision; hand keys stay.
- The `ducking` member of `POST /api/projects/timeline/read`: every music
  track's ducking switch (`on`) plus the standing notice ("Speech detector not
  installed · ducking is off") when dialogue sits under duck-on music with no
  automatic keys landed and the detector could not run.
- The reference's timeline error table: every known code keeps its public
  message, `retryable` and `next`, and a refusal names the op's position
  (`op_index`); an unknown code becomes `timeline_unavailable`.

## [0.79.0] - 2026-12-12

### Added

- Project creation with `copy_state` (lane p5-prj): `POST /api/projects/create`
  copies a full v2.0 shoot state into the new project. The copy keeps its
  content — prompt, seed, keyframes, media audit, drafts — while the new
  project owns its approved folders (taken from `copy_state.approvedRoots`,
  each opened and required to be an existing, non-symlink directory), and its
  `jobs`, `pending`, `heldQueue`, `outgoing` and `lastSubmitAt` are reset. The
  whole copy is validated as the v2.0 renderer state; a copy that is not a full
  allowlisted state is refused (`invalid_project`), never stored half-way.
- Shoot-state validation (lane p5d): every `PUT /api/projects/state` is now
  validated against the renderer's 33-field allowlist — the JSON tree bounds,
  timestamps, queue / draft / parent / range / keyframe shapes, path-text
  limits, the manifest's approved roots and the provider/target rules — and a
  state written under another spelling of the manifest's folders is mirrored
  into the manifest's own form, exactly as the reference stores it.
- The project routes answer errors through the reference's public message
  table: a known code keeps its code with the one public message, anything
  else becomes `project_unavailable`.

## [0.78.0] - 2026-12-12

### Added

- Export-queue persistence (lane p12-cut / w20-dlv): the render queue now lives
  in the project's `state/export-queue.json` (`studio.timeline-export-queue-
  store/1`), the one queue of the project for every process. Every job row
  carries its `<pid>:<token>` owner, its full request and settings, and a wall
  clock `started_at`; numbers continue from the store's `last_number`, so two
  processes never hand out the same number. Admission fails closed: a job whose
  waiting row cannot be written is never queued (`queue_write_failed`). A row
  left running by a dead owner comes back `failed` / `app_closed` (elapsed from
  `started_at`); a corrupted store is renamed `<name>.corrupt-<stamp>-<hex6>`
  and starts fresh. Status, Stop, Show in folder, Render again, Remove and
  Clear finished all answer from the stored row after a restart or from another
  process; a Stop that cannot reach the other process's store says so ("The job
  was not stopped."). Cross-process semantics ride an fs2 lock file and
  `kill(pid, 0)` liveness. A waiting exporter is woken only once its final
  answer is in the store, so a waiter never reads a store older than its
  answer. The queue route lists the project's whole queue with live positions
  and `files_missing` checked on every list; `not_waiting` refusals name the
  job number, not its id.

## [0.77.0] - 2026-12-12

### Added

- Export subtitles (lane w23-subs): the timeline export reads the cut's stored
  `state/subtitles.json` entry (the requested timeline, else the document's
  active one; `subtitles: "off"` skips it), crops and rebases it with the
  export range, and carries it into every package kind. Each package writes
  `<base>.srt` and `<base>.vtt` (frame-exact, cues filtered to the plan) and
  the manifest's `subtitles` facts (`cues`, `burned_in`, `fcpxml_captions`,
  `preset`); FCPXML writes the entry as iTT captions (lane 2, anchored like a
  connected clip, placed top/bottom by the style's `y`); `subtitles: "burn"`
  lays the rasterised states into the film through a one-entry-per-frame
  concat stream, so frames without a subtitle stay bit-identical. The job key
  changes when the stored entry changes.
- `music_dry` on the film export: the same music without its volume automation
  renders as `audio/music-dry.wav` beside the mix and its stems, published as
  `audio:<name>` manifest files (silent when the cut has no music track).
- The subtitle rasteriser moved to `cineo-subtitles` so the viewer and the
  film's burn-in share one picture; Linux font lookup now also searches the
  subdirectories of `/usr/share/fonts`, so a machine with the font installed
  draws with it instead of the fallback.

### Notes

- Tests: 6 new unit tests (iTT caption anchoring, burn-in frame listing, burn
  filter) and 2 integration tests (the stored-subtitle package with a
  pixel-level burn-in check, and `music_dry` files); cargo 302 passed /
  0 failed / 1 ignored, pytest 44 passed, conformance unchanged (23 PASS +
  the one intentional `$.features.sse` diff).

## [0.76.0] - 2026-12-12

### Added

- Native timeline source resolution: `POST /api/projects/timeline/refs` and
  `POST /api/projects/timeline/read` with `resolve: true` answer `sources`
  from the Rust backend — takes (generation ledger, project takes and their
  recipes), pictures, project footage, the Music-cache song fallback and the
  music lane — with the reference's offline reasons, fact shapes, ordering and
  `stream_url` projection.
- Conformance coverage for resolution: a shared timeline with an unknown ref,
  a take id no ledger holds, a song that resolves through the analysis-cache
  fallback, a file ref nothing holds and a pinned music recording, compared
  between the two homes, plus a Rust integration test for the same facts.

### Removed

- The Python proxy fallback: the `Proxy` type, the `CINEO_PYTHON_URL` setting,
  the router-level proxy fallbacks and the media stream/thumb proxy branches.
  The port is complete — all 252 contract paths answer natively — and
  unregistered paths now answer the native 404 envelope.

### Notes

- The Rust binary is the backend on its own; the Python tree remains only as
  the conformance reference and the packaged local service.
- Conformance: 24 requests, 23 PASS, 1 known intentional diff
  (`GET /api/capabilities` `$.features.sse`).

## [0.75.0] - 2026-12-01

### Added

- Native control extractors: edges (`CannyEdgePreprocessor` 100/200), depth
  (`DepthAnythingV2Preprocessor` with Rust levelling), pose
  (`SDPose/RT-DETR` keypoints) and camera (`subject-masked-solve/3`, pure-Rust
  Shi-Tomasi/LK/RANSAC solve).
- Shared control job service reuse: approved-root sources, per-layer cache,
  queue/history/TEMP view, per-layer problems and stop-after-current-layer.
- Ten mock-engine extractor tests plus the existing control tests.

### Notes

- Camera RANSAC uses a deterministic SplitMix64 stream seeded like the
  reference, not numpy PCG64, so tie-breaking can differ from the Python
  solver. The algorithm, subject mask, thresholds and sentence rules match.

## [0.74.0] - 2026-12-01

### Added

- Image-job polling now walks history and queue, transitions `queued` to
  `running`, publishes terminal output and quarantines unowned `job_lost`
  prompts after the Python double-read.
- Image submit timestamps (`submitted_at`) are stamped only when the provider
  prompt binds, matching the Python ledger.

## [0.73.0] - 2026-12-01

### Added

- Image-ledger transitions: rejected upscale/compose submissions record a
  `quarantined` row with submit-reconciliation instead of a bare 502, stuck
  submissions settle to `job_lost` like the Python coordinator, and ComfyUI
  memory errors map to `out_of_memory`.
- Tests cover rejection, stuck-submit settlement, execution memory errors and
  terminal transition answers.

## [0.72.0] - 2026-12-01

### Added

- Timeline delivery loudness: two-pass `loudnorm` on sound-track mixes and
  film-owned sound, with Python's target/ceiling/LRA defaults and ranges.
- Measured `audio.loudness` facts (`target`, `before`, `after`,
  `normalization`, `lra_target_lu`), gain-only ceiling handling when no target
  is requested, and the above-ceiling refusal before publication.
- Integration tests with generated tone/picture fixtures: target -14 measured
  -14.0 LUFS on the written film, no-target ceiling, LRA Off, and film-owned
  sound.

### Notes

- ffmpeg enforces the true-peak limit, so a real over-ceiling export cannot be
  forced end-to-end; the gate is covered by `check_ceiling` unit tests.
- Audio stems and `music_dry` remain unported.

## [0.71.0] - 2026-12-01

### Added

- Conformance runner project/engine fixtures: one shared project opened by
  both homes, a deterministic 32×32 RGBA PNG imported through each app, and
  engine-down upscale/compose plus project-state/reference/shot-plan/timeline
  reads. Run: 22 requests, 21 PASS, one intentional SSE diff.
- Project media and state extras tests for the shared fixture.

### Fixed

- Image import `imported.alpha` now reports actual transparency (minimum alpha
  below 255), not merely the presence of an alpha channel.
- `/api/projects/state` no longer lists the project `media/` folder as an
  approved root; only manifest roots and an existing output folder appear.

### Notes

- Observed but not pinned: `/api/projects/script/read` returns a smaller derived
  shape than Python (no `fountain`, page line/scene/break detail), and
  `/api/projects/timeline/read` ignores `detail: "summary"`. These are real port
  gaps for the next parity slice.

## [0.70.0] - 2026-12-01

### Added

- Image compose engine-up path: alpha detection, saved-revision/source basis
  claims, the pinned `studio.image-compose` snapshot, temp upload, plain and
  alpha passthrough graphs, ledger recording, publication and the compose
  operation answer.
- Decoded RGBA pixel identity after publication; re-encoded PNGs pass and
  flattened/changed pixels answer `502 compose_mismatch`.
- Replay without re-upload/re-prompt and `409 idempotency_conflict` for a
  different snapshot.
- Eight mock-engine tests plus three compose unit tests covering accept,
  expand, alpha, mismatch, missing engine, upload failure, prompt rejection,
  execution error and kept revisions.

### Notes

- Prompt rejection is a finite `502 compose_submit_failed` with no ledger row;
  Python records a quarantined row. Image-ledger quarantine/transition writers
  are not ported.
- A 20 s timeout returns the ledger's current `queued` state rather than
  transitioning to `running`/`job_lost`.
- The mock engine is not a live ComfyUI; the alpha graph was checked against
  the Python graph and hashes.

## [0.69.0] - 2026-12-01

### Added

- Image upscale engine-up path: SeedVR2 class/model health with the 120 s
  ready / 10 s not-ready cache, factor and long-edge normalization, derived
  idempotency keys with replay/conflict, current-owner basis claims, source
  upload, pinned graph submission, ledger recording and publication.
- `studio.image-upscale-operation/1` answers with source, recipe, History row
  and poll route, plus finite unreachable/missing-class/upload/rejection/
  execution/timeout failures.
- Seven mock-engine tests covering the graph, client id, studio extra data,
  ledger row, publication, replay, conflict, 4x, long edge, kept revisions and
  failure paths.

### Fixed

- The edit result cache is scoped by profile home, removing a cross-test-home
  collision.

### Notes

- Owner tokens are shape-compatible but signed with a deterministic
  owner-scope HMAC, not Python's profile receipt key; receipt fingerprints in
  Rust image-state files remain placeholders.
- ComfyUI memory errors are not mapped to `out_of_memory`; prompt rejection is
  a finite 502 rather than a quarantined ledger row; publication uses the
  generic first-image publisher.

## [0.68.0] - 2026-12-01

### Added

- Rust-vs-Python conformance runner (`scripts/conformance.py`) that starts
  both services, bootstraps authenticated sessions and compares status/JSON
  for a starter manifest of engine-independent routes, with volatile-field
  normalization and a JSON report.
- `tests/test_conformance.py` pins the one intentional difference (the Rust
  shell advertises SSE) and fails on any other diff.

### Fixed

- `/api/generation/catalog` now derives `endpoint_label` from the configured
  ComfyUI address instead of hard-coding `127.0.0.1:8188`.

### Notes

- The starter run is 14 PASS, 1 intentional DIFF. The engine-down
  upscale/compose comparison is blocked on a shared published-image fixture;
  the no-project `picture_unknown` envelopes do match.
- The runner rebuilds the `cineo` binary before every run so a stale binary
  cannot turn every route into a proxy 503.

## [0.67.0] - 2026-12-01

### Added

- Rust generation health: static target/provider dependency health with
  workflow/class/file facts, finite engine-down answers and paid-target
  refusal; it never queues work and reports `inference_tested: false`.
- Rust H3 inspector controls with sampling, LoRA, performance and scheduler
  noise-curve facts, plus the checked-in controls fixture.
- Rust H3 take finish: latent upscale (lbh, 1.5 MP, multiple of 32) and RIFE
  48 fps, with published-take resolution and `.mctx` pairing verification.
- Rust H3 take upscale submission (RelayVSR) and the pinned-workflow helper.
- Five generation route tests covering closed-engine, foreign-take and mock
  engine submission paths.

### Notes

- Generation finish/upscale submission is exercised against a mock engine, not
  a live ComfyUI; live weights and inference remain unverified.
- The API route surface is now complete: 246 of 252 contract entries are
  native, and the remaining four (`/`, `/login`, `/login/`, `/media/stream`)
  are served by the static and media routers.

## [0.66.0] - 2026-12-01

### Added

- Rust project delivery: export, export list/download, upload, upload list and
  Wan submit/jobs/job routes.
- Native MCP `export` and `artifact_path` composites; they no longer forward to
  Python and dispatch through the Rust HTTP API.
- Uploaded-media references for `/media/stream` and `/media/thumb`, plus image
  thumbnails and video posters.
- Four project-delivery tests and an MCP composite test.

### Notes

- Timeline render/check/status now dispatch to the native timeline-export
  routes; without a running Rust server the composite still fails closed.
- Wan is Rust-side ComfyUI orchestration but was not exercised against a live
  engine or with the Wan 2.2 weights.
- No live end-to-end encode test; list/download tests use a fabricated export
  package. Video/audio upload registration goes through the native timeline
  footage/audio routes.

## [0.65.0] - 2026-12-01

### Added

- Rust timeline peaks, QC, footage/audio add, use-in-cut and the export
  check/queue/status/cancel/reveal/export routes.
- New `cineo-export` crate: film render with frame-counted segments, gaps,
  stills, overlays, constant retime/reverse/freeze, V1 transitions, sound-track
  mix, ProRes/DNxHR masters and EDL/FCPXML/FCP7/OTIO packages.
- Private `file:<sha256>` footage index with approved-root confinement, probe
  facts, one-revision-per-placement, cached QC and one-render-at-a-time FIFO
  queue.
- Two integration tests covering peaks/QC/footage/audio/use-in-cut/export and
  waiting-job cancellation.

### Notes

- No two-pass `loudnorm` target application; mixes are measured and fail above
  the true-peak ceiling.
- No audio stems or `music_dry`, no subtitle burn-in or `.srt`/`.vtt`, no nested
  cut flattening, speed curves or clip framing/zoom/move rendering; framing is
  warned in the manifest.
- XML/EDL verification is structural only; the export queue is in-process and
  not persisted to `state/export-queue.json`; audio placement does not
  auto-duck.

## [0.64.0] - 2026-12-01

### Added

- Rust image upscale, compose, geometry-job and picture export routes.
- Shared image source resolution for producer jobs and kept revisions, with
  owner, published-state, size and sha256 checks.
- Geometry graph construction, MoGe node/model checks, upload, submit, polling,
  normals/depth conversion, cache and long-poll.
- Picture export for PNG 8/16, TIFF 8/16, JPEG and lossless WebP, including
  sRGB ICC, PNG iTXt/XMP recipe embedding, shown-pixel export, saved-develop
  refusal and no-replace publication under `exports/images/`.
- Nine route tests for validation, engine-down, geometry and export formats.

### Notes

- A ready engine still answers `upscale_unavailable` for upscale and
  `image_compose_unavailable` for compose; their upload, graph submission,
  ledger row and publication paths are not ported.
- The live MoGe geometry round trip was not exercised against ComfyUI.
- Lossy WebP is refused (`export_unavailable`) because the bundled encoder is
  lossless-only; Display P3 is refused as in Python. JPEG uses the `image`
  crate, so quality/subsampling may differ subtly from Pillow.

## [0.63.0] - 2026-12-01

### Added

- Rust image edit: submit, capabilities, status and result, with on-disk edit
  records/masks/results, imported-picture and kept-revision resolution,
  variant/aggregate envelopes, the 40-second result-building path, cached
  result builds, outpaint canvas and the proof envelope.
- Edit capability evidence and readiness; four route tests covering validation,
  engine-down, status and the result cache.

### Notes

- Box requests are validated but not rendered; a reachable engine returns
  `edit_not_available`.
- Remove on latent-mask targets returns `inpaint_engine_missing` because the
  LaMa prefill engine is not ported.
- Live latent-mask insertion covers Qwen Replace only; FLUX.3/FLUX.2/Krea
  adapters, membrane/matte/sky stitching, prompt-enhancer history and
  `comfy_ms` enrichment are not ported.
- Engine-up readiness checks workflows and node classes, not live model files.

## [0.62.0] - 2026-12-01

### Added

- Rust image preview and live-preview routes with owner-checked job lookup,
  ledger state mapping, `since`/ETag unchanged responses and `no-store`.
- Rust image workbench bridge: state, actions, ack and view, with canonical
  per-window storage, pending-action TTL/filtering and ack tables.
- Four preview/bridge route tests covering published and engine-down jobs,
  unknown/foreign requests and the bridge lifecycle.

### Notes

- There is no ComfyUI websocket preview hub: preview is ledger-only, so live
  preview reports `unavailable` even when the engine is up. Krea/Qwen
  preview-node bookkeeping and published-take step history are not ported.
- The bridge is file-backed and engine-independent.

## [0.61.0] - 2026-12-01

### Added

- Rust image-producer control: workflow health, contexts, workflow submit,
  stage opening frame, keep and cancel, with the persisted context/state
  ledger.
- Rust image box prompt/find, source catalog, steps and recipe reads, including
  strict image identities and the checked-in image workflow catalog.
- Six image-producer route tests covering contexts, keeps, cancels, boxes,
  sources, steps and recipe reads.

### Notes

- `workflow-submit` validates ownership, LoRA admission and context claims, but
  returns `image_workflow_unavailable` when ComfyUI answers because the pinned
  per-target graph compilers and reference-image upload path are not ported.
- `workflow-health` verifies the engine connection only; it does not yet check
  the pinned classes/files.
- `box/find` handles unknown, not-ready and engine-down cases; live SAM3
  detection is not implemented.
- `image/steps` reads the persisted step store, not the in-memory preview hub.

## [0.60.0] - 2026-12-01

### Added

- Rust music reads and jobs: peaks, waveform, open, analysis start/status/stop,
  song map read/start/status, map preview/resolve and request replay.
- Rust music interpretation read/write, evidence store and v6 import, and the
  bridge state/actions/ack routes.
- Rust music generation targets, takes and generate, including staged notes and
  seed validation.
- Rust audio stems read/start/status/stop/sound/to-media.
- Fifteen music/audio route tests; evidence and map ids checked byte-for-byte
  against the Python reference.

### Notes

- `/music/analyze` and `/music/analyse/start` reuse cached `flux3.music/6`
  analyses; without a cache they report `librosa not installed`.
- Song-map jobs require the external song engine and otherwise end
  `song_map_failed`; cached maps still read.
- Stem jobs answer stored stems or refuse `stems_not_ready` without a local
  ComfyUI engine.
- Music generation validates and records takes but cannot submit ComfyUI work;
  planned takes end `take_failed` when the engine is down.

## [0.59.0] - 2026-12-01

### Added

- Rust subtitles: read, apply, PNG/frame, export and local transcription jobs
  with the content-hash word cache and status reads.
- Rust shot chain: list, read, measure, plan, apply and shoot, plus guide stills
  confined to the manifest's approved roots.
- Rust film image: inspect, prepare, preview, preview cancel, status and
  execute, including the preview→prepare→execute→inspect flow.
- New `cineo-chain` and `cineo-subtitles` crates; 21 new domain and route tests.

### Notes

- Chain `measure` always reports `measure_unavailable` because the OpenCV
  camera-flow engine is not ported.
- Subtitles transcription uses cached word files; without one, the job fails
  `asr_unavailable` rather than running an embedded recognizer.
- Chain `bind_picture` accepts an owned published/imported image instead of
  requiring the unported kept-picture ledger row.
- Film image hardening (receipt enrollment, full binding-graph validation,
  v1→v2 upgrade, caller-claim verification) is partial; v1 binding files are
  refused, and the session authority does not survive restarts.
- The subtitle store rejects BOM/symlink/size/shape problems but serde's
  last-wins rule replaces Python's duplicate-key/NaN checks.

## [0.58.0] - 2026-12-01

### Added

- Rust voice runtime: generation, import, take import/recut/sound/to-cut/words,
  takes, targets and transcription.
- Local voice take ledger rows, the dedicated FIFO take worker, pause re-cut,
  target manifests, measured loudness and timeline Add to cut.
- Six route tests and sixteen `cineo-voice` unit tests, including a generated
  take through a stub local engine.

### Notes

- `take/to-cut` omits the `ducking` member because the Python re-duck/speech
  detector is not ported.
- `generate` has no live progress/preview percentages; `job_lost` settlement is
  not ported; the 600 s ASR child timeout is not enforced; and the footage
  index does not relink moved files.
- ASR uses the external faster-whisper runtime; without it words are `null`, as
  in Python.

## [0.57.0] - 2026-12-01

### Added

- Rust engine settings `GET/PUT /api/settings` and `POST /api/settings/test`,
  with validation, persistence and the engine probe.
- Rust style browser: search, detail, thumbnails and category read/write,
  backed by the checked-in style board catalog.
- Rust model catalog and missing-file reads, with the checked-in model
  catalog/evidence/source data and per-class readiness.
- Rust scene analysis, camera and map routes, including scene jobs and map
  read/write.
- Rust recipe stamping and backfill, including embedded media and sidecar
  idempotence.
- Nine route tests covering settings, styles, models, scene and recipes.

### Notes

- Scene take resolution and recipe stamping use the ledger's
  `published_path`; the private-operation receipt fallback is not ported, so
  rows without it report `take_unreadable`.
- Model readiness computes required classes and files but does not compile
  each image workflow's pinned graph.
- Scene camera extraction needs `camera_flow.py`; a deployment without it
  reports `engine_missing`.

## [0.56.0] - 2026-12-01

### Added

- Rust `/api/image/mask-job`: BiRefNet background and SAM3 click/box/text
  masks for an owned, published picture, with the Python request validation,
  API-format graph, ComfyUI temp upload, submit/history/view round trip, a
  48-entry result cache, two-minute class-info cache and 20-second long poll.
- `cineo_media::mask`: mask PNG decoding, PIL-style luma, resize to the source
  picture, hole fill/largest-region cleanup for click and box masks, bbox,
  coverage and 8-bit grayscale PNG output.
- ComfyUI client `upload_image` and `submit_extra`; `submit` now delegates.
- Tests cover unknown/foreign pictures, invalid points, whitespace text
  normalization and the deterministic engine-down `comfyui_unreachable` path,
  plus mask post-processing unit tests.

### Notes

- The SAM3 sky colour refinement (`refine_sky_png`) still proxies; resized masks
  use the `image` crate's triangle filter rather than PIL bilinear.
- An HTTP 400 from ComfyUI's prompt endpoint is reported as unreachable, which
  matches the Python client's behaviour.

## [0.55.0] - 2026-12-01

### Added

- Rust `/api/image/mask-capabilities`: engine-off and per-family readiness for
  subject/background (BiRefNet), object (SAM3 points/box) and words/sky (SAM3
  text), naming the first missing class or model file, with `no-store`.
- Test covers the schema, cache header and the engine-off answer.

### Notes

- The mask extract job and its picture pipeline remain proxied.

## [0.54.0] - 2026-12-01

### Added

- Rust `/api/image/upscale/capabilities`: SeedVR2 factors, long-edge bounds,
  tile/overlap/colour choices and the live class/model readiness from ComfyUI
  `/object_info`, with the unreachable engine as a state.
- Test covers the static options and the down-engine answer.

### Notes

- The capability probe is not cached yet; each request checks the eleven
  classes when the engine answers.

## [0.53.0] - 2026-12-01

### Added

- Rust `/api/generation/sound/check`: H3 reference-audio and sound-track
  validation, approved-root confinement, per-file lengths and used spans,
  clip-sound detection, the 15-second total and shot-length projection.
- Tests cover a valid 3 s reference, the over-limit total, the duration range
  refusal and a reference audio without a picture/clip.

### Notes

- Media ids (`file:`/`studio:`) inside sound args are not resolved yet; direct
  approved paths are. Reference images/clips are counted, not probed.

## [0.52.0] - 2026-12-01

### Added

- Rust `/api/generation/take/upscale/settings`: RelayVSR options, defaults,
  remembered project settings, strict setting normalization, take probing with
  packet counts, model/size/frame planning and the memory-need projection.
- Tests cover defaults, remembering, a concrete 64×48 take plan and a custom
  odd-size refusal.

### Notes

- Live free-RAM memory fitting stays null until the ComfyUI system-stats probe
  is ported; `/api/generation/sound/check` and the upscale submit still proxy.

## [0.51.0] - 2026-12-01

### Added

- Rust media control job service: `/api/media/control/extract`, `/status` and
  `/stop`, with source resolution for pictures/takes/approved files, source
  probing, 60-second range checks, cached layers, one extraction at a time,
  in-memory job states and bounded waits.
- Local line-art extraction through the reference ffmpeg filter chain, writing
  `studio.control-layers/1` items and files with stable cache/item ids.
- Tests cover a line-art job, cached replay, status and the unavailable-engine
  problem shape.

### Notes

- Pose, depth, edges and camera extraction are reported as
  `extractor_unavailable` until their ComfyUI/OpenCV pipelines are ported;
  jobs are not persisted across restarts.

## [0.50.0] - 2026-12-01

### Added

- LoRA local metadata: Civitai Helper / LoRA Manager / rgthree / A1111 sidecars,
  safetensors headers, trigger phrases, tags, base-family labels and preview
  detection.
- Rust `/api/projects/image-producer/lora-thumbs` and `/lora-info`: data-URL
  previews, local detail rows, the on-demand Civitai cache (by-hash JSON,
  bounded example pictures, model description fallback) and `fetch_error`.
- `thumbnail_bytes` in `cineo-media`; tests cover a real safetensors header,
  family labels, a fake engine listing, a local preview thumbnail and an
  unknown LoRA.

### Notes

- Preview/example images are re-encoded as JPEG rather than WebP; the Civitai
  network fetch is implemented but not exercised in the test suite.

## [0.49.0] - 2026-12-01

### Added

- Rust `/api/projects/image-producer/model-files`: live ComfyUI loader lists
  when the engine answers, and the per-role local folder scan when it does not,
  with known catalog variants tagged.
- Rust `/api/projects/image-producer/loras`: live LoraLoader options plus the
  builder catalog, installed/known/folder state and the unreachable fallback.
- `ComfyClient::object_info`; tests cover the unreachable local shape and the
  LoRA list contract.

### Notes

- LoRA thumbnails, local safetensors metadata, Civitai records and
  `extra_model_paths.yaml` are not ported; live lists need a reachable engine.

## [0.48.0] - 2026-12-01

### Added

- Generated image contracts: the bundled Krea 2 builder catalog and the
  render-spec v2 limits/file choices, checked in under `rust/contracts`.
- Rust `/api/projects/image-producer/catalog`: the catalog plus sampling and
  render-spec projections, with `installed` recomputed from the configured
  ComfyUI models folders.
- Tests cover the contracts and the catalog route.

### Notes

- `installed` does not yet read ComfyUI's live loader list or
  `extra_model_paths.yaml`; model files outside the configured models folder
  report not installed.

## [0.47.0] - 2026-12-01

### Added

- Rust `/api/media/control/list` and `/api/media/control/use`: the read-only
  control-layer index (`studio.control-layers/1`), path containment, newest
  layer per source/layer/range, grouped Media items, motion-guide, camera and
  picture-control hand-offs, and the scratch motion-guide refusal.
- Tests seed an index with a pose clip and a camera sentence and cover list,
  both hand-offs, wrong use and an unknown layer.

### Notes

- The extract/status/stop routes still run the Python extraction service.

## [0.46.0] - 2026-12-01

### Added

- Rust `/api/media/thumb`: approved-path confinement, picture thumbnails with
  white alpha compositing, clip posters at ten percent of the duration with a
  disk cache, data URLs or raw JPEG, and the reference cache headers.
- `extract_poster` in `cineo-media`; tests cover picture and clip thumbs and
  the unavailable sound answer.

### Notes

- Sound waveforms and cut refs still return the placeholder; they need the
  peaks cache and private footage index.

## [0.45.0] - 2026-12-01

### Added

- Rust `/api/generation/video-step/support`: frame grids, duration/frames
  agreement, keyframe frame/second resolution, duplicate and bounds checks,
  approved-root confinement and motion-guide probing with plain reasons.
- Test covers a supported 5 s request and the two-length refusal.

### Notes

- The canvas projection covers the local H3 targets; other providers still
  proxy.

## [0.44.0] - 2026-12-01

### Added

- Rust `/api/projects/settings/output`: reset to `<project>/output`, choose an
  existing folder, store it relative when inside the project, and record the
  machine-local output-folder consent.
- Tests cover the chosen folder, the consent file and the reset.

### Notes

- Output-folder consent is recorded but not yet consulted when reading a
  foreign project's output path; the approved-root resolver still confines
  every write.

## [0.43.0] - 2026-12-01

### Added

- Rust `/api/media/prepare`: frame bounds, the prepared cache key, per-key
  file lock, seven-day/two-gigabyte eviction, cached derivation validation and
  frame-accurate trimming.
- The trim writer is shared as `write_derived`; tests cover a miss then a cache
  hit for the same frame range.

### Notes

- The media thumbnail, control-layer and remaining image routes still proxy.

## [0.42.0] - 2026-12-01

### Added

- Rust `/api/recipe/read`: embedded `comment` recipes, sidecar fallback,
  approved-root confinement and the `studio.recipe-view/1` projection.
- Test covers the sidecar read and normalized recipe fields.

### Notes

- Recipe stamping/backfill and the image export writer still proxy.

## [0.41.0] - 2026-12-01

### Added

- Rust `/api/health/core`, `/api/dependencies` (ffmpeg/ffprobe facts plus the
  ComfyUI engine state) and `/api/events/ping`; the SSE hello now names the
  same nine events as the reference.
- Tests cover the three reads and the event list.

### Notes

- Plugin Python dependency readiness is reported ready because no plugin.yaml
  requirements exist in this checkout; the Python check is not reproduced.

## [0.40.0] - 2026-12-01

### Added

- Rust `/api/projects/timeline/refs`: the source refs of a cut with kinds,
  clip counts and timeline ids; `resolve:true` forwards to the Python sidecar.
- Rust `/api/image/export/options` (static format/size/profile catalog) and
  `/api/projects/image-producer/session`.
- Tests cover the refs walk, export options and the session answer.

### Notes

- Image edit/mask/upscale/preview and the export writer still proxy.

## [0.39.0] - 2026-12-01

### Added

- Rust `/api/media/trim`: confined source/destination, new-file and `.mp4`
  rules, frame-accurate or stream-copy ffmpeg argv, the hash-only
  `studio.derivation/1` comment (with inherited chains) and no-replace publish.
- Tests generate a clip, trim it, verify the derivation metadata and fields.

### Notes

- Media prepare and the control routes remain proxied.

## [0.38.0] - 2026-12-01

### Added

- Rust `/api/music/range` and `/api/music/range/read`: the per-project song
  IN-OUT marks with clear, bounds, six-decimal rounding, the 500-song cap and
  Python-default JSON bytes.
- Tests cover write/read, an inverted span and clearing the mark.

### Notes

- The music analysis, bridge, evidence and generation routes still proxy.

## [0.37.0] - 2026-12-01

### Added

- Native Rust `/mcp` streamable HTTP: initialize, tools/list, tools/call,
  resources/list, resources/read and resource templates over the generated
  208-tool contract, with the same wire names, schemas, annotations and
  `_meta` block.
- Route tools dispatch to this server's own `/api` (including the Python proxy
  fallback) with the service bearer; result shaping follows
  `{ok, http_status, data}` and the failed-state rules.
- Native composites: `brief`, `wait`, `script_apply`, `media_import`, `help`.
  `export` and `artifact_path` forward to the Python MCP server while their
  routes remain unported.
- MCP integration test covers initialize, the 208-tool list, a route tool call,
  help and a resource read.

### Notes

- The MCP `export`/`artifact_path` composites still need the Python sidecar.
  SSE responses are not emitted; the server answers JSON.

## [0.36.0] - 2026-12-01

### Added

- Rust `/api/projects/loose/folders` and `/api/projects/folder-grants`: the
  Loose-work list with revision conflicts, canonical folder checks and indent-2
  bytes, plus the host's grant/revocation report.
- Tests cover both writes, the conflict revision and the revoked folder.

### Notes

- Output-folder consent, project setting output and the remaining project
  routes still proxy.

## [0.35.0] - 2026-12-01

### Added

- Rust `/api/media/list`: bounded approved-root walk, folder refs, picture
  SHA-256, sound header facts, export-package and hidden-folder rules.
- Rust `/api/media/peaks`: f32le decode with per-bucket min/max, item ids and
  decoded sample counts.
- Rust `/api/media/feed/poster`: a finished ledger take's 320 px JPEG poster.
- Tests cover listing over generated media, waveform buckets and posters.

### Notes

- Trim/prepare and the control-layer routes remain proxied; the media probe
  cache is not carried into the listing (video entries return cached-free
  fields on a fresh process).

## [0.34.0] - 2026-12-01

### Added

- Rust approved-root resolver: project manifest roots plus output/media,
  Loose-work fallback, request narrowing (artist drops, Hermes refuses),
  revoked-folder removal, symlink/traversal refusal and offline-root handling.
- Rust `/api/media/probe` and `/api/media/frame`: confined paths, ffprobe
  video/sound facts, frame bounds and JPEG data URLs.
- Rust take review: `projects/review/start|read|note|decide` over append-only
  `studio.take-review/1` JSON Lines with sorted Python separators, file
  hashing and ledger take resolution.
- Tests cover roots, probe/frame over generated media, and the review routes.

### Notes

- Media list/trim/prepare/peaks and the image producer remain proxied; the
  Loose-work list is read-only in Rust (no seeding).

## [0.33.0] - 2026-12-01

### Added

- Rust H3 take facts: `/api/generation/take/freeze-check` and
  `/api/generation/take/lineage` read the video ledger and the write-once
  `h3-take-facts/<sha256>.json` sidecars; parents, children, relation labels
  and the unmeasured/not-continuable answers match the reference.
- Rust `/api/generation/video-steps`, generated from the Python video-step
  manifests and checked in as `rust/contracts/video-steps.json`.
- Tests cover the sidecar reader, the lineage answers and both HTTP routes.

### Notes

- Media probe/frame routes wait on the approved-root resolver; the rest of the
  generation lifecycle still proxies.

## [0.32.0] - 2026-12-01

### Added

- Rust voice document routes: `voice/state/read`, `voice/state/write`,
  `voice/take/set`, `voice/match`, `voice/history/read` and
  `voice/history/add`, with revision conflicts, one selected take per line,
  gain bounds, median match gains and the 500-entry history cap.
- Rust suite bridge: `/api/suite/bridge/state|actions|ack` over validated,
  sorted compact JSON with pending-action TTL and atomic replacement.
- Rust project settings: naming template write/read, rename, metadata and the
  `projects/state` extras (output folder, approved/offline roots, naming
  example).
- Rust `timeline/revisions` list/read and `/api/generation/catalog`.
- New `cineo-bridge` and `cineo-voice` crates; media probe/frame and naming
  foundations from the previous commit are now used by routes.

### Notes

- Media probe/frame HTTP routes, image producer remainder, MCP transport,
  audio/music and the rest of projects still proxy.

## [0.31.0] - 2026-12-01

### Added

- Generated MCP tool contracts now carry `method`, unprefixed `path`,
  `composite` and `core`, joined from `core/agent_tools.py::ROUTE_TOOLS`.
  208 tools: 201 route tools (POST 180, GET 17, PUT 4) and 7 composites.
- `ToolContract` exposes the dispatch fields and `route_target`; contract tests
  assert every route tool is static path-dispatchable and composites carry no
  method or path.
- Core profile count corrected to the reference's 43 tools.

### Notes

- No MCP transport is served by Rust yet; `/mcp` still proxies.

## [0.30.0] - 2026-12-01

### Added

- Rust project references read/use: `state/references.json`, case- and
  spacing-insensitive names, bounded names/items, compact bytes and per-item
  authors.
- Rust `/api/jobs/dismiss`: failed/cancelled rows of the scope's own list,
  append-only `studio.jobs-dismissed/1` files with Python separators, and the
  `jobs/list` dismissed projection.
- Rust `/api/system/gpu` (nvidia-smi, 2 s cache) and `/api/wan/catalog`
  (static Wan 2.2 target with ComfyUI health).
- API tests cover references, dismissal, GPU shape and the Wan catalog.

### Notes

- Remaining image-producer routes, media uploads/probes, MCP, audio/music/voice
  and the rest of the projects area still proxy.

## [0.29.0] - 2026-12-01

### Added

- Rust image edits read/write: project and scratch scopes, per-picture
  revisions, develop values and packed History, revision conflicts, bounded
  picture/scope sizes and atomic JSON files.
- API test covers write, index read, picture read, conflict revision and the
  stored document.

### Notes

- Image edit jobs, compose, mask, upscale, preview, other generation providers,
  Deliver/refusal jobs, dismiss, MCP and audio/music/voice still proxy.

## [0.28.0] - 2026-12-01

### Added

- Rust image-producer submit/status routes: compile the Krea 2 workflow, submit
  it to ComfyUI, record a validated `studio.image-producer-job/1` ledger row and
  owner mapping, then collect a completed PNG into `image-materials` and mark the
  job published.
- The published picture is served by the existing picture route and is readable
  by Python's `ImageProducerJobStore`.
- API test covers submit, completed ComfyUI history, PNG publication, material
  bytes and picture readback.

### Notes

- Image edit/compose/mask/upscale/preview, other generation providers,
  Deliver/refusal jobs, dismiss, MCP and audio/music/voice still proxy.

## [0.27.0] - 2026-12-01

### Added

- Jobs list reconciliation for pre-existing ready ComfyUI/video rows whose
  published file is missing: the row is persisted as `failed` with
  `output_missing` before it is listed.
- API test creates a ready ledger row with a missing output and verifies the
  persisted failure, raw state, reason and failed count.

### Notes

- Image-producer submission/collection, other generation providers,
  Deliver/refusal jobs, dismiss, MCP and audio/music/voice still proxy.

## [0.26.0] - 2026-12-01

### Added

- ComfyUI ready-output publication: poll downloads the output through `/view`,
  writes it atomically to the requested destination, records byte count and
  SHA-256, sets the V4 publication fields and returns `saved_path`/`saved_bytes`.
- The published take appears in the media feed and streams through
  `/media/stream` like other takes.
- API test covers submit, completed history, downloaded output, publication
  columns, media listing and byte-identical streaming from a fake ComfyUI.

### Notes

- Reconciliation/collection of jobs already `ready` when the Rust process starts
  is not ported. Image producer submission, other providers, Deliver/refusal
  jobs, dismiss, MCP and audio/music/voice still proxy.

## [0.25.0] - 2026-12-01

### Added

- ComfyUI workflow compilation now supports manifests with `parameters`
  (type/range/enum checks and JSON pointers), including the H3 video workflows.
- Rust ComfyUI client: submit, history, queue and cancel against the configured
  local origin.
- `POST /api/submit`, `/api/poll` and `/api/cancel` for `comfyui-local`:
  compile the workflow, POST `/prompt`, record a V4 `studio_jobs` row, then
  transition it from ComfyUI history or cancel it.
- API tests with a fake ComfyUI server; the submitted row is readable by
  Python's own `JobStore.list_recent`.

### Notes

- Ready-output download/collection and reconciliation are not ported, so a
  completed Rust submit is marked ready without publishing its file. Image
  producer submission, other providers, Deliver/refusal jobs, dismiss, MCP and
  audio/music/voice still proxy.

## [0.24.0] - 2026-12-01

### Added

- Rust `POST /api/jobs/list`: reads the image producer ledger and
  `generation-jobs.sqlite3` directly, maps states, labels, targets and times,
  folds `:run-N` image batches, marks dismissed rows, and returns jobs, sources
  and running/waiting/failed counts.
- A `cineo-generation` crate for the job ledger projection.
- API tests with image, video and audio ledger rows; a cross-check against a
  home created by the Python backend returned the same six published pictures.

### Notes

- Deliver/refusal jobs, ready-image reconciliation/collection and
  `/api/jobs/dismiss` are not ported, so `sources.export` is reported
  unavailable. ComfyUI submission, MCP and audio/music/voice still proxy.

## [0.23.0] - 2026-12-01

### Added

- Rust previz guide clip route: validates base64 PNG frames and exact sizes,
  encodes FFV1/RGB24 Matroska with ffmpeg, verifies width/height/frame count with
  ffprobe, and writes the project-relative clip and sidecar.
- Previz blocking now places action-derived props (suitcase, rope, crate, chair,
  bench) and resolves figures to element ids/versions from the elements
  catalogue.
- Tests for the guide clip bytes, probe facts, sidecar revisions and a rejected
  frame size.

### Notes

- The previz block still differs from Python on set-piece camera targeting and
  the helm/console rules. Generation/ComfyUI submission, MCP and
  audio/music/voice still proxy.

## [0.22.0] - 2026-12-01

### Added

- Rust elements read/write: script character/place seeding, immutable ids and
  aliases, versions and pictures, tombstones, remove and in-use checks.
- Rust previz write, figure, camera and review routes: set patches, figure
  upserts and per-shot overrides, camera writes against the shot-plan revision,
  and undo/dismiss with before/after camera recovery.
- The sample seeds its elements catalogue from the script (characters and
  places).
- Tests cover element seeding/upsert/conflict, previz set/figure writes, camera
  writes and stale revisions, and proposal undo.

### Notes

- The previz block remains a working subset: action-derived kit props and
  element/version resolution in figures are not fully ported. Previz clip,
  generation/ComfyUI, MCP and audio/music/voice still proxy.

## [0.21.0] - 2026-12-01

### Added

- Rust shot-plan read/write: per-shot details, pictures, elements, camera,
  picture/element ops, board order, vocabulary and expected-revision conflicts.
- Rust previz read/block: starting sets by heading, figures for scene people,
  a camera per unblocked shot, scene proposals and the shared shot-plan
  revision.
- The sample now seeds its six shot records, storyboard pictures and previz
  scenes/cameras; `shots`, `storyboard` and `previz_cameras` report 6.
- Tests cover plan read/write, board order, stale writes, camera clearing,
  previz blocking and the sample's seeded planning documents.

### Notes

- The previz block is a working subset: kit props from action, element
  resolution and the full undo/review workflow are not ported. Previz camera,
  figure, write and review routes still proxy, as do elements.

## [0.20.0] - 2026-12-01

### Added

- Rust media marks read/write for projects and scratch scopes, with expected
  revisions, rating/rejected/kept/tags changes and conflict/full/picture-keep
  errors.
- Media feed items and counts now apply marks: rating, rejected, clip kept,
  kept time, tags, kept/rated/rejected filters and bin counts.
- Tests for mark write/read, feed counts and filters, revision conflicts,
  picture-keep refusal and scratch marks.

### Notes

- Picture Keep still goes through the Image keep route. Generated-job extras,
  audio waveform thumbnails, generation submission, shot plan, previz and
  audio/music/voice remain Python.

## [0.19.0] - 2026-12-01

### Added

- Rust media feed reads the existing Python image ledger
  (`image-producer-jobs.sqlite3`, context owners and `image-materials`) and the
  video/audio take ledger (`generation-jobs.sqlite3`), including Contract-4
  takes whose file is recorded in `v4-private/records`.
- `/api/media/feed` and `/api/projects/{id}/media` now list generated pictures,
  video takes and sound takes together with imported pictures.
- `/media/stream` serves ledger pictures and takes with Range/HEAD support;
  `/media/thumb` renders ledger pictures and ffmpeg video posters.
- `/api/projects/image-producer/picture` reads generated jobs too.
- Tests build synthetic image/take ledgers and cover counts, generated-picture
  streaming, take Range streaming and a Contract-4 private-record take.

### Notes

- Media marks, generated-job extras and audio waveform thumbnails still proxy.
  Generation submission, shot plan, previz and audio/music/voice remain Python.

## [0.18.0] - 2026-12-01

### Added

- Rust picture import (`/api/projects/image-producer/import`), picture readback,
  the project Media feed (`/api/projects/{id}/media`), image streaming and
  thumbnails for imported pictures.
- The sample route now imports its six storyboard pictures into the Rust image
  ledger, so the sample Media page lists and streams them.
- A `cineo-media` crate storing normalized PNGs by content hash and a JSON job
  index scoped by owner.
- Tests for sample media listing, thumbnail/stream bytes, HEAD and image
  import/readback through the API.

### Notes

- The Rust Media feed lists Rust-imported pictures only. Generated image jobs
  and video/audio takes remain in Python's ledgers; those refs and
  `/api/media/feed` still proxy. Shot plan and previz are not seeded yet.

## [0.17.0] - 2026-12-01

### Added

- Rust sample-project open: copies the shipped sample into a new folder, creates
  the project with that folder approved, imports the script, copies the clips,
  sound and pictures, writes the cut in two revisions (six clips, then the music
  track), sets `musicTrack`, writes the first-open marker and rolls the folder and
  Recent entry back when the build fails.
- Store and API tests for sample open, second sample naming and failed-build
  rollback.
- FDX import and FDX/PDF export now call the Rust writers end to end; the previous
  slice still rejected them after routing.

### Notes

- The sample's shot plan, storyboard import and previz blocking are not seeded
  yet; those routes still proxy to Python. Media, generation and MCP also proxy.

## [0.16.0] - 2026-12-01

### Added

- Rust timeline write/apply routes with revision envelopes, changed-item
  summaries, revision files and byte-compatible add-marker conformance.
- Timeline apply support for set gain/fades, track mixing, markers, move,
  delete, split, trim, active-cut switching and ducking no-op.
- API tests for timeline apply and whole-cut write; conformance fixture against
  the Python timeline envelope.

### Notes

- Full timeline algebra, transition/retime/nesting operations, media and
  generation still proxy to Python.

## [0.15.0] - 2026-12-01

### Added

- Rust script import, export, restore, card-place and review routes.
- Fountain and FDX import/export; PDF export; revision restore with content-aware
  author/revision preservation; review baselines/clear/undo.
- API and unit tests for card placement, restore, review, import and export.

### Notes

- FDX/PDF writers are functional but not yet byte-identical to the Python
  layout; remaining project, timeline, media, generation and MCP routes still
  proxy.

## [0.14.0] - 2026-12-01

### Added

- Rust scene-level script routes: scene add/write/omit/delete, move, aside,
  act break add/rename/remove, scene numbers, title page and page size.
- Byte-compatible scene-write fixture against the Python reference, plus
  operation tests for ordering, omission, numbers and title-page edits.

### Notes

- Script import/export/restore/card place and review routes still proxy, as do
  sample-project copy, timeline writes, media and generation.

## [0.13.1] - 2026-12-01

### Fixed

- Script reads return the editor Fountain with scene ID notes, so a second
  whole-script save preserves the scene instead of creating a new one.
- Shot notes are stripped from stored scene text and their IDs survive a
  whole-script save.
- Added a Rust-only browser check: create project, save script, save again and
  list revisions without Python.

## [0.13.0] - 2026-12-01

### Added

- Rust whole-script writes and revision routes: Fountain parse/apply, scene ID
  preservation, revision files, plain `script.fountain` regeneration and
  expected-revision conflicts.
- `cineo-script` Fountain parser/writer with shot-note preservation and a
  Python-byte conformance fixture for a script save.
- Rust script revision list/read with structured, fountain and both views.

### Notes

- Scene-level script writes, sample-project copy, timeline writes, media and
  generation still proxy to Python.

## [0.12.0] - 2026-12-01

### Added

- Rust script reads from `script/script.json` and `script/script.fountain`, with
  structured, fountain and both views for the script and project pages.
- Project creation, recent listing, open/open-recent, state reads/writes and
  timeline reads now run in Rust against the reference files.

### Notes

- Script writes, sample-project copy, timeline writes, media and generation
  still proxy to Python.

## [0.11.0] - 2026-12-01

### Added

- Rust project creation with manifest, default shoot state and recent-registry
  entry, used by the browser's New Project form.
- Rust project state writes with revision conflicts and atomic replacement.
- Project read routes now cover create, open, open-recent, state and recent
  listing from the reference files.

### Notes

- Sample-project copy, script, timeline writes, media and generation still proxy
  to Python.

## [0.10.0] - 2026-12-01

### Added

- Rust project state writes with expected-revision conflicts, atomic
  `state/shoot.json` replacement and unchanged-state revision preservation.
- Rust project read routes now cover open, open-recent, state reads and timeline
  reads from the reference files.
- `cineo-comfy` workflow compiler with legacy and slot manifest support.

### Notes

- Project creation, script, timeline writes, media and generation still proxy to
  Python.

## [0.9.0] - 2026-12-01

### Added

- Rust timeline read route for existing `state/timeline.json` documents,
  including revision, label and full state.

### Notes

- Timeline writes, script, media and generation still proxy to Python.

## [0.8.0] - 2026-12-01

### Added

- Rust read-only project routes: recent projects, open, open-recent and state.
- `cineo-comfy` manifest compiler for legacy and slot workflows, with pinned
  assertions, model pointers, slot type checks and image-output selection.
- Rust tests for project-file reads, the ComfyUI compiler and generated
  contracts.

### Notes

- Project creation and state writes still proxy to Python; this is the first
  Phase 2 slice, not the full store cutover.

## [0.7.0] - 2026-12-01

### Added

- Rust backend shell at `cineo` with Axum static serving, health,
  capabilities, runtime, auth, CSRF, SSE and the Python proxy fallback.
- Generated Rust contracts for 252 effective HTTP paths, 208 MCP tools and 35
  ComfyUI workflows under `rust/contracts/`.
- Native Rust approved-folder routes and `cineo` CLI commands: `serve`, `open`,
  `token`, `doctor`, `folders`, `mcp-config`, `version`.
- Rust tests for auth/session/CSRF, static serving, folder round trips and
  proxy path/auth forwarding.

### Notes

- The Python service remains the reference implementation. Unported routes
  proxy to it with `CINEO_PYTHON_URL`; no Rust route writes Python-owned state
  directly yet.
- This is the Phase 1 shell from `rust-port.md`, not the final cutover.

## [0.6.0] - 2026-11-30

### Added

- Full Fountain editor at `/script`: CodeMirror 6, Fountain line styling,
  revision-guarded whole-script saves, scene navigator and script facts.
- Visual timeline editor at `/timeline`: canvas ruler and tracks, clip
  selection, drag-to-move (slide on V1), edge trimming, split, delete, markers,
  zoom, and cut switching.
- Audio mixing in the timeline: waveform display, clip gain and fades, track
  gain/mute/solo, automatic ducking, and Web Audio audition of the selected
  sound at its mixed gain.
- Previz at `/previz`: Three.js set view with the scene kit, figures, shot
  cameras and frustums, figure drag/pose/name editing, box editing, light and
  floor controls, block-scene from script, camera-from-view, and agent proposal
  review.
- Script and Previz navigation, plus project-page links; both pages are public
  routes like the other browser pages.
- Backend and browser tests for the Fountain round trip, timeline mix/trim,
  previz block and camera writes.

### Changed

- The Timeline page is now an editor; the previous read-only card view is gone.
- `README.md` documents the Phase 4 surface.

## [0.5.0] - 2026-11-30

### Added

- Local Wan 2.2 TI2V 5B video target for the installed ComfyUI: text-to-video
  at 640x384, 33 frames, ten steps, GGUF diffusion model.
- `GET /api/wan/catalog`, project Wan submit/status/jobs routes, and browser
  Generate integration with job polling.
- Wan jobs appear on the Jobs page; finished clips are registered as project
  footage and are playable from Media.

### Notes

- Wan 2.2 5B produces silent video. MiniMax H3 remains out of reach on this
  host because the smallest upstream set is 41 GB of weights.

## [0.4.0] - 2026-11-30

### Added

- Generate page: catalog-driven image forms (model, variant, descriptor
  controls) and video target forms; image submit/poll works against the local
  Qwen-Image 2.1 workflow.
- Project brief scene editing with the script revision guard.
- Read-only Timeline page with cuts, tracks, items, rates and lengths.
- Deliver page: export formats, queue status, and direct file downloads.
- Project uploads for pictures, clips and sounds with in-page playback; images
  are imported into the project, clips and sounds are staged in the timeline.
- `cineo_standalone` caller principal for the Image/Film routes, accepting the
  verified browser session or MCP agent call.
- Committed Playwright browser smoke test.

### Fixed

- Export downloads use the real file names and extensions instead of the
  internal file keys.
- Image catalog family filtering no longer offers video families in the image
  form.

## [0.3.2] - 2026-11-30

### Added

- Project-local Playwright + Chrome for Testing installer
  (`scripts/install-playwright.sh`); the browser reports H.264/AAC/VP9 support.
- Favicon for the control room.

### Fixed

- The header and Settings page now read the nested MCP tool counts correctly,
  showing `MCP 208 tools` instead of `[object Object]`.

## [0.3.1] - 2026-11-30

### Fixed

- The project brief page read the screenplay from the wrong path; it now uses
  `/api/projects/script/read`, so scenes render and MCP script edits appear in
  the browser.

## [0.3.0] - 2026-11-30

### Added

- Astro 7 control room with Tailwind 4 and vanilla TypeScript, built by Bun.
- Projects page: recent projects, approved-folder selection, project creation.
- Project brief page: state, read-only script scenes, jobs and recent media.
- Jobs page with live state counts and progress.
- Media page with kind filters, thumbnails, and in-page playback.
- Settings page for ComfyUI address/folders, approved folders, and MCP facts.
- `/events` SSE bus bridged from the core film events, with browser fallback
  polling.
- `/media/stream` with HTTP Range and HEAD support, and `/media/thumb`.
- `/api/folders` and a browser-only project-create path restricted to approved
  folders.
- `cineo folders list|add|remove`.

### Changed

- Static pages are served from `web/dist` by the same FastAPI process.
- `/mcp` accepts the exact client URL despite Starlette's trailing-slash mount
  behaviour.

## [0.2.0] - 2026-11-30

### Added

- MCP streamable-HTTP server at `/mcp`, bearer-token protected.
- All 201 headless route tools exposed with compact descriptions and
  read-only/destructive/idempotent/open-world annotations.
- `full` (201 route tools) and `core` (about 45 tools) MCP profiles via
  `CINEO_MCP_PROFILE`.
- Composite tools: `brief`, `wait`, `script_apply`, `media_import`, `export`,
  `artifact_path`, and `help`.
- Resources: capabilities, projects, jobs, project brief/script/timeline,
  media refs, tool docs, bundled skills, and the compact tool catalog.
- `cineo mcp-config` for OpenCode, with the `cineo_<tool>` naming documented.
- Bundled Cineo skills under `core/skills/`.

### Changed

- MCP tool names are unprefixed on the wire; OpenCode presents them as
  `cineo_<name>`.

## [0.1.0] - 2026-11-30

### Added

- Standalone `cineo` package and CLI (`serve`, `open`, `token`, `doctor`,
  `migrate`, `version`).
- FastAPI composition mounting the ported Continuo router at `/api`.
- Loopback-only browser auth with one-time bootstrap links, HttpOnly
  SameSite=Strict cookie sessions, CSRF checks, and same-origin checks.
- Bearer token for CLI/agent access, stored at `CINEO_HOME/runtime/token`
  with mode `0600`.
- `CINEO_HOME` config, state layout, runtime advertisement, single-instance
  lock, and non-destructive legacy state migration.
- `GET /api/health`, `/api/capabilities`, `/api/runtime`, and the core health
  alias at `/api/health/core`.
- Phase 0 smoke suite: auth, CSRF, Host/Origin rejection, project create/list,
  settings write/read, state layout, migration, lock, and all 201 core tool
  schemas.

### Changed

- Ported Continuo 1.2.2 (`0b72b1f`) into `core/`; see `UPSTREAM.md`.
- Pinned FastAPI to 0.130.0 so the ported core keeps a flat `router.routes`
  list for `agent_tools.schemas_for`.

### Security

- Service binds to loopback only and rejects non-loopback `Host` headers.
- Mutating browser requests require `X-Cineo-CSRF: 1` and an exact-origin
  `Origin` header.
- State, config, token, and runtime files are written atomically with private
  modes.

[0.4.0]: https://github.com/EternalNooblet/Cineo/releases/tag/v0.4.0
[0.3.2]: https://github.com/EternalNooblet/Cineo/releases/tag/v0.3.2
[0.3.1]: https://github.com/EternalNooblet/Cineo/releases/tag/v0.3.1
[0.3.0]: https://github.com/EternalNooblet/Cineo/releases/tag/v0.3.0
[0.2.0]: https://github.com/EternalNooblet/Cineo/releases/tag/v0.2.0
[0.1.0]: https://github.com/EternalNooblet/Cineo/releases/tag/v0.1.0
