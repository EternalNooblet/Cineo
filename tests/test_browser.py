from __future__ import annotations

import json
import os
import shutil
import socket
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
CHROME = ROOT / ".playwright-browsers" / "chrome-linux64" / "chrome"


def _free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


@pytest.mark.skipif(not CHROME.is_file(), reason="Chrome for Testing is not installed")
@pytest.mark.skipif(not (ROOT / "web" / "dist" / "index.html").is_file(), reason="web/dist is not built")
def test_phase3_browser_smoke(tmp_path):
    playwright = pytest.importorskip("playwright.sync_api")
    home = tmp_path / "home"
    samples = tmp_path / "samples"
    home.mkdir()
    samples.mkdir()
    port = _free_port()
    env = {key: value for key, value in os.environ.items() if key != "CINEO_TOKEN"}
    env.update({
        "CINEO_HOME": str(home),
        "LOCALAPPDATA": str(home),
        "FILM_SUITE_COMFY_NO_PROBE": "settings",
    })
    server = subprocess.Popen(
        [sys.executable, "-m", "local.cineo", "serve", "--port", str(port)],
        cwd=ROOT,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
    )
    try:
        base = f"http://127.0.0.1:{port}"
        for _ in range(100):
            try:
                urllib.request.urlopen(base + "/api/health", timeout=1).read()
                break
            except Exception:
                time.sleep(0.2)
        else:
            raise AssertionError("cineo serve did not start")
        token = (home / "runtime" / "token").read_text(encoding="utf-8").strip()
        request = urllib.request.Request(
            base + "/auth/bootstrap/new", method="POST",
            headers={"Authorization": f"Bearer {token}"},
        )
        link = json.loads(urllib.request.urlopen(request, timeout=5).read())["url"]

        with playwright.sync_playwright() as context:
            browser = context.chromium.launch(executable_path=str(CHROME), headless=True, args=["--no-sandbox"])
            page = browser.new_page(viewport={"width": 1440, "height": 1000})
            errors: list[str] = []
            page.on("console", lambda message: errors.append(message.text) if message.type == "error" else None)
            page.on("pageerror", lambda error: errors.append(str(error)))
            page.goto(link, wait_until="networkidle")
            sample = page.request.post(
                base + "/api/projects/sample/open",
                data={"parent": str(samples)},
                headers={"X-Cineo-CSRF": "1"},
            ).json()
            pid = sample["project"]["project_id"]

            page.goto(base + "/", wait_until="networkidle")
            page.wait_for_selector("#project-list > div")
            assert "Projects" in page.title()

            page.goto(base + f"/project/?project={pid}", wait_until="networkidle")
            page.wait_for_selector("#script-scenes details")
            assert page.locator("#script-scenes > details").count() == 3
            assert page.locator("#project-media button").count() == 6

            page.goto(base + f"/timeline/?project={pid}", wait_until="networkidle")
            page.wait_for_selector("#timeline-body .rounded-xl")
            assert page.locator("#timeline-body > .rounded-xl").count() == 1

            page.goto(base + f"/media/?project={pid}", wait_until="networkidle")
            page.wait_for_selector("#media-grid-page button")
            assert page.locator("#media-grid-page button").count() == 6

            page.goto(base + f"/generate/?project={pid}", wait_until="networkidle")
            page.wait_for_function("document.querySelectorAll('#image-family option').length > 0")
            assert page.locator("#image-family option").count() >= 1
            assert page.locator("#video-target option").count() >= 1
            assert any("Wan 2.2" in text for text in page.locator("#video-target option").all_inner_texts())

            page.goto(base + f"/deliver/?project={pid}", wait_until="networkidle")
            page.wait_for_selector("#export-form")

            page.goto(base + "/settings/", wait_until="networkidle")
            page.wait_for_selector("#folder-list")
            assert "208" in page.locator("#mcp-tools").inner_text()
            assert errors == []
            browser.close()
    finally:
        server.terminate()
        try:
            server.wait(timeout=10)
        except subprocess.TimeoutExpired:
            server.kill()
            server.wait()
