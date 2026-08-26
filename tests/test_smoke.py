from fastapi.testclient import TestClient

from app.main import app


def test_healthz():
    with TestClient(app) as client:
        resp = client.get("/healthz")
        assert resp.status_code == 200
        assert resp.json() == {"status": "ok"}


def test_index_serves_shell():
    with TestClient(app) as client:
        resp = client.get("/")
        assert resp.status_code == 200
        assert "Ravenous" in resp.text
        assert "dropzone" in resp.text


def test_logging_writes_files():
    from app.config import settings

    with TestClient(app) as client:
        client.get("/healthz")
    assert (settings.logs_dir / "ravenous.log").exists()


def test_noisy_library_loggers_are_capped():
    import logging

    with TestClient(app):
        assert logging.getLogger("aiosqlite").level == logging.INFO
        assert logging.getLogger("ravenous").getEffectiveLevel() == logging.DEBUG
