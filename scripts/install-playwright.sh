#!/usr/bin/env bash
# Install Playwright and a codec-capable Chrome for Testing under the project.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PY="$ROOT/.venv/bin/python"
BROWSERS="$ROOT/.playwright-browsers"
CHROME="$BROWSERS/chrome-linux64/chrome"

if [[ ! -x "$PY" ]]; then
  echo "Create the Python venv first: uv venv .venv" >&2
  exit 1
fi
if [[ "$(uname -m)" != "x86_64" ]]; then
  echo "This installer supports Linux x86_64 only." >&2
  exit 1
fi
if ! command -v uv >/dev/null 2>&1; then
  echo "uv is required to install Playwright." >&2
  exit 1
fi

uv pip install --python "$PY" 'playwright>=1.65,<2'

if [[ ! -x "$CHROME" ]]; then
  mkdir -p "$BROWSERS"
  META="$("$PY" - <<'PY'
import json
import urllib.request

url = "https://googlechromelabs.github.io/chrome-for-testing/last-known-good-versions-with-downloads.json"
data = json.load(urllib.request.urlopen(url, timeout=30))
stable = data["channels"]["Stable"]
download = next(item for item in stable["downloads"]["chrome"] if item["platform"] == "linux64")
print(f"{download['url']}\t{stable['version']}")
PY
)"
  URL="${META%%$'\t'*}"
  VERSION="${META##*$'\t'}"
  echo "Installing Chrome for Testing $VERSION (H.264/AAC) …"
  TMP="$(mktemp -d)"
  trap 'rm -rf "$TMP"' EXIT
  curl -fL --retry 3 -o "$TMP/chrome.zip" "$URL"
  unzip -q "$TMP/chrome.zip" -d "$BROWSERS"
  rm -rf "$TMP"
  trap - EXIT
fi

"$CHROME" --version
"$PY" - "$CHROME" <<'PY'
import sys
from pathlib import Path

from playwright.sync_api import sync_playwright

exe = Path(sys.argv[1]).resolve()
with sync_playwright() as p:
    browser = p.chromium.launch(executable_path=str(exe), headless=True, args=["--no-sandbox"])
    page = browser.new_page()
    h264 = page.evaluate("document.createElement('video').canPlayType('video/mp4; codecs=\"avc1.42E01E\"')")
    aac = page.evaluate("document.createElement('audio').canPlayType('audio/mp4; codecs=\"mp4a.40.2\"')")
    vp9 = page.evaluate("document.createElement('video').canPlayType('video/webm; codecs=\"vp9\"')")
    print(f"H.264: {h264 or 'no'} · AAC: {aac or 'no'} · VP9: {vp9 or 'no'}")
    browser.close()
if h264 not in {"probably", "maybe"} or aac not in {"probably", "maybe"}:
    print("This Chrome build does not report H.264/AAC support.", file=sys.stderr)
    sys.exit(1)
PY

echo "Chrome for Testing ready at: $CHROME"
