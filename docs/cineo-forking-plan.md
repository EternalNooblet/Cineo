# Cineo — Repository and Forking Plan

Status: final repository decision, 2026-11-30.

This is a **hard fork plan**, not a GitHub fork plan. The new project starts as a fresh repository, ports code deliberately from the original, and applies future upstream changes through a repeated manual review process. Upstream Git history is not imported.

Related documents:

- `cineo-local-plan-astro.md` — implementation plan.
- `cineo-standalone-feasibility.md` — audit evidence and coupling reference.

---

## 1. Decision

- `cineo/` becomes its own Git repository with a clean history.
- `original-continuo/` remains beside it as a read-only reference checkout.
- Do not use GitHub’s Fork button.
- Do not copy the original `.git` directory.
- Do not add the original as a submodule or subtree.
- Port only the files the new project actually uses.
- Record every ported file and every local modification in `UPSTREAM.md`.
- Apply future upstream changes manually, file by file, as deliberate decisions.

This is a derivative work under the upstream MIT license, not a continuing upstream branch.

---

## 2. Why this shape

The new project changes the host model, UI stack, auth model, state layout, and tool surface:

- browser-only instead of Hermes Desktop,
- Astro instead of the Hermes UI bundle,
- local standalone auth instead of Hermes host authentication,
- MCP as a first-class agent surface,
- server-owned folders instead of native file dialogs.

Those are architectural changes, not small patches. Carrying upstream history or pretending this is a mergeable fork creates false expectations. A clean repository with explicit provenance is more honest and easier to reason about.

The cost is that upstream updates are manual. That cost is accepted deliberately.

---

## 3. Repository layout

```text
/home/papa/projects/continuo/
├── AGENTS.md
├── original-continuo/          # read-only reference; not committed to the new repo
└── cineo/                     # new Git repository
    ├── .gitignore
    ├── LICENSE                 # upstream MIT notice preserved
    ├── NOTICE                  # attribution and derivation statement
    ├── README.md               # new project, links upstream
    ├── UPSTREAM.md             # provenance ledger
    ├── docs/
    │   ├── cineo-local-plan-astro.md
    │   ├── cineo-forking-plan.md
    │   └── cineo-standalone-feasibility.md
    ├── local/                  # new Python service, shims, auth, MCP
    ├── web/                    # Astro + Tailwind + vanilla TypeScript
    ├── core/                   # ported upstream code, if vendored
    └── tests/                  # new smoke and integration tests
```

`original-continuo/` is a sibling reference. It is never added to the new repository.

The new repository may choose different top-level names, but keep the mapping in `UPSTREAM.md` accurate.

---

## 4. Initial setup

These commands are illustrative; they are not executed by this document.

```sh
cd /home/papa/projects/continuo/cineo
git init
git branch -M main

# Add the license and attribution first.
# Copy the upstream LICENSE verbatim.
# Write NOTICE, README.md, UPSTREAM.md, and .gitignore.

git add .
git commit -m "Start Cineo from the standalone plan"
```

Do not run `git init` inside `original-continuo/`. It already has its own repository. Do not copy or move its `.git`.

### .gitignore

At minimum:

```gitignore
.venv/
__pycache__/
*.pyc
node_modules/
web/dist/
runtime/
logs/
config.json
*.sqlite3
*.sqlite3-wal
*.sqlite3-shm
.env
```

Do not commit runtime state, tokens, generated media, or local configuration.

---

## 5. Porting rules

### 5.1 Port deliberately

For each file or subtree:

1. Identify the exact upstream path.
2. Identify the upstream version and commit.
3. Copy it into the new repository under a documented local path.
4. Preserve the upstream license header if present.
5. Record the mapping in `UPSTREAM.md`.
6. Record any local modification in the same entry.
7. Run the relevant test or smoke check before moving on.

Prefer wrappers, shims, and adapters in `local/` over editing upstream files. Every edit to a ported file increases the cost of future manual syncs.

### 5.2 What to port

Port only what the new architecture uses. Likely candidates:

- the Python backend route layer under `dashboard/**`,
- `agent_tools.py`,
- `__init__.py` only if its registration or skill metadata is reused,
- `plugin.yaml` only as a reference or for a separate manifest,
- `skills/**`,
- `scripts/install-*-engine.py`,
- workflow definitions under `dashboard/workflows/**`,
- sample data under `dashboard/samples/**`,
- image-builder data under `dashboard/image_builder/**`.

Do not port the Hermes UI bundle unless the architecture decision changes.

### 5.3 What not to copy

- `original-continuo/.git`
- the entire original root as a single snapshot
- `desktop/plugin.js` and the Hermes UI source, unless explicitly revisited
- generated runtime state
- local configuration, tokens, or SQLite databases
- caches, logs, model files, or engine environments
- paid provider code that is absent from this checkout

If the whole `dashboard/` subtree is needed, port it as a documented subtree snapshot. That is still a deliberate import, not inherited history.

---

## 6. UPSTREAM.md ledger

`UPSTREAM.md` is the mechanism that makes manual syncs possible. Keep it current from the first ported file.

Suggested format:

```md
# Upstream Provenance

- Upstream project: Continuo
- Upstream URL: <url>
- Upstream license: MIT
- Pinned upstream version: 1.2.2
- Pinned upstream commit: 0b72b1f
- Initial port date: 2026-11-30
- Reference checkout: ../original-continuo

## Ported files

| Local path | Upstream path | Upstream commit | Local changes |
|---|---|---|---|
| core/dashboard/plugin_api.py | dashboard/plugin_api.py | 0b72b1f | shims loaded externally |
| core/agent_tools.py | agent_tools.py | 0b72b1f | none |
| core/skills/ | skills/ | 0b72b1f | wording adapted for OpenCode |

## Upstream syncs

| Date | Upstream version/commit | Decision | Notes |
|---|---|---|---|
| 2026-11-30 | 1.2.2 / 0b72b1f | initial port | baseline |

## Rejected or deferred upstream files

| Upstream path | Reason |
|---|---|
| desktop/plugin.js | Hermes UI bundle; new Astro UI selected |
| dashboard/generation/paid/ | absent from this checkout |

## Local changes not present upstream

| Local path | Purpose |
|---|---|
| local/cineo/app.py | standalone FastAPI composition |
| local/cineo/mcp.py | MCP surface |
| web/ | Astro control room |
```

The exact format can change. The requirements are:

- every ported file is traceable,
- every local change is named,
- every upstream sync is dated,
- rejected files are recorded with a reason.

---

## 7. Attribution and licensing

The upstream project is MIT licensed. Preserve the license and add clear attribution.

Required:

- Keep the upstream `LICENSE` text verbatim.
- Add a `NOTICE` file with:
  - the upstream project name and URL,
  - the pinned version and commit,
  - the exact copyright line from the upstream license,
  - a statement that this project is a derivative and has been modified.
- State the relationship in `README.md`.
- Keep `THIRD_PARTY_NOTICES.md` for third-party code actually shipped.
- Do not remove copyright or license headers from ported files.
- Do not imply that the upstream authors endorse this version.
- Use a distinct project name, such as “Cineo,” unless the upstream name is used only for attribution.

Do not paraphrase or invent the upstream copyright line. Copy it exactly from the upstream license.

If the upstream license changes in a future version, stop and reassess before porting that version.

---

## 8. Applying future upstream changes

Upstream updates are manual decisions, not merges.

### 8.1 Prepare a clean reference

Use a fresh checkout at the new upstream tag, or a separate reference directory. Do not modify the pinned `original-continuo/` checkout if it is being kept as the exact baseline.

```sh
git clone --filter=blob:none <upstream-url> /tmp/continuo-upstream-<version>
cd /tmp/continuo-upstream-<version>
git checkout <tag>
```

### 8.2 Inspect the change

Compare the old pinned commit or tag with the new one, limited to the paths that matter:

```sh
git diff <old-commit>..<new-commit> -- dashboard agent_tools.py skills scripts
```

Also read the upstream release notes or changelog if present.

### 8.3 Triage

For each meaningful change, decide:

- port as-is,
- port with adaptation,
- skip because the new architecture replaces it,
- defer until a later release,
- reject because it conflicts with the new design.

Security fixes and data-loss fixes get priority. UI-only changes to the rejected Hermes bundle are normally skipped.

### 8.4 Apply and verify

- Apply changes by hand in the new repository.
- Adapt paths and imports to the new layout.
- Run the relevant tests and a smoke workflow.
- Update `UPSTREAM.md` with the new version, commit, date, and decisions.
- Commit with a clear message, for example:
  `sync: upstream 1.3.0 (security and job recovery fixes)`.

### 8.5 Keep the baseline

After a successful sync, record the new upstream commit in `UPSTREAM.md`. The next sync compares against that commit, not against memory.

---

## 9. Versioning

- The new project starts at its own version, for example `0.1.0`.
- Record the upstream baseline separately in `UPSTREAM.md`.
- Report both in `/api/health` and `cineo://capabilities`:
  - local version,
  - upstream baseline version/commit.
- Keep a changelog for local releases.
- Never label a local release as an upstream release.

---

## 10. Anti-patterns

Avoid:

- using GitHub’s Fork button for this project,
- copying the original `.git`,
- adding upstream as a submodule and then editing the core heavily inside it,
- adding a subtree after choosing a hard fork unless the decision is deliberately revisited,
- moving ported files without updating the ledger,
- editing ported files without recording the local change,
- using `git merge` against upstream when there is no common ancestry,
- shallow-cloning a repository you later intend to merge from,
- committing runtime state, tokens, or local configuration,
- deleting attribution because the code was rewritten,
- treating an upstream tag as a drop-in replacement after the architecture diverged.

---

## 11. Setup checklist

- [ ] `cineo` is its own Git repository.
- [ ] `original-continuo` is not committed.
- [ ] Upstream `LICENSE` is preserved verbatim.
- [ ] `NOTICE` names the upstream project, version, commit, and copyright.
- [ ] `README.md` states the derivative relationship.
- [ ] `UPSTREAM.md` records the baseline and the file map.
- [ ] `.gitignore` excludes state, secrets, dependencies, and build output.
- [ ] The first ported file has a ledger entry.
- [ ] Local changes live in `local/` where possible.
- [ ] Tests or smoke checks cover the first ported slice.
- [ ] The initial commit contains only intentional files.

---

## 12. When to revisit this decision

Revisit only if one of these becomes true:

- upstream development becomes active enough that manual syncs are too costly,
- the new project needs to contribute fixes back upstream,
- the new project decides to keep a large part of the core pristine,
- the licensing or governance of upstream changes.

Until then, stay with the fresh repository and manual porting. It is the simplest model consistent with the chosen architecture.
