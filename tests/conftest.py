from __future__ import annotations

import os
import sys
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[1]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))


@pytest.fixture(scope="session")
def cineo_home(tmp_path_factory) -> Path:
    home = tmp_path_factory.mktemp("cineo-home")
    os.environ["CINEO_HOME"] = str(home)
    os.environ["LOCALAPPDATA"] = str(home)
    os.environ["CINEO_CORE"] = str(REPO_ROOT / "core")
    os.environ["FILM_SUITE_COMFY_NO_PROBE"] = "settings"
    os.environ.pop("CINEO_TOKEN", None)
    return home


@pytest.fixture(scope="session")
def app(cineo_home):
    from local.cineo.app import create_app
    from local.cineo.config import Config

    config = Config.load(cineo_home)
    config.ensure_file()
    return create_app(config, testing=True)


@pytest.fixture(scope="session")
def client(app):
    from fastapi.testclient import TestClient

    with TestClient(app) as test_client:
        yield test_client


@pytest.fixture()
def signed_in(client, app):
    """Bootstrap a fresh session before a test that needs the browser cookie."""
    auth = app.state.cineo["auth"]
    token = auth.new_bootstrap()
    response = client.get("/auth/bootstrap", params={"token": token}, follow_redirects=False)
    assert response.status_code == 302
    return client
