from fastapi.testclient import TestClient

from app import routes
from app.config import settings
from app.main import app
from app.routes import _scan_folders


def test_scan_is_directories_only_and_depth_bounded(tmp_path):
    (tmp_path / "acct_a").mkdir()
    (tmp_path / "acct_a" / "sub").mkdir()
    (tmp_path / "acct_a" / "sub" / "deep").mkdir()  # depth 3: excluded
    (tmp_path / "acct_b").mkdir()
    (tmp_path / "acct_a" / "photo.jpg").write_bytes(b"x")  # file: excluded
    names = _scan_folders(tmp_path)
    assert names == ["acct_a", "acct_a/sub", "acct_b"]


def test_scan_missing_base_is_empty(tmp_path):
    assert _scan_folders(tmp_path / "nope") == []


def test_scan_caps_entries(tmp_path):
    for i in range(600):
        (tmp_path / f"d{i:03d}").mkdir()
    assert len(_scan_folders(tmp_path)) == routes._FOLDER_LIMIT


def test_folders_endpoint_caches_and_escapes(tmp_path, monkeypatch):
    weird = settings.downloads_dir / "tom & jerry's"  # legal on NTFS, needs escaping
    weird.mkdir(parents=True, exist_ok=True)
    routes._FOLDER_CACHE["at"] = 0.0  # force rescan
    try:
        with TestClient(app) as client:
            first = client.get("/api/folders").text
            assert "tom &amp; jerry&#x27;s" in first

            # cached: a new folder does not appear until the TTL expires
            (settings.downloads_dir / "brand_new").mkdir(exist_ok=True)
            assert "brand_new" not in client.get("/api/folders").text

            routes._FOLDER_CACHE["at"] = 0.0
            assert "brand_new" in client.get("/api/folders").text
    finally:
        import shutil

        shutil.rmtree(weird, ignore_errors=True)
        shutil.rmtree(settings.downloads_dir / "brand_new", ignore_errors=True)
        routes._FOLDER_CACHE["at"] = 0.0
