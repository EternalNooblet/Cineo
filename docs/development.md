# Development setup

Local tooling that is not part of the app itself.

## Bun

Bun is installed inside the project at `.bun/bin/bun` (1.4.5), not globally:

```sh
export PATH="$PWD/.bun/bin:$PATH"
export BUN_INSTALL_CACHE_DIR="$PWD/.bun/cache"
bun --version
```

The binary and cache are ignored by Git. Use the same Bun for `web/` install,
check and build:

```sh
cd web
BUN_INSTALL_CACHE_DIR=../.bun/cache ../.bun/bin/bun install
BUN_INSTALL_CACHE_DIR=../.bun/cache ../.bun/bin/bun run check
BUN_INSTALL_CACHE_DIR=../.bun/cache ../.bun/bin/bun run build
```

Production output is static and has no Node runtime.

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
