import json

import pytest
from fastapi.testclient import TestClient

from test_queue_api import FakeResolver, make_post

from app.config import settings
from app.main import app


@pytest.fixture
def client():
    for suffix in ("", "-wal", "-shm"):
        (settings.db_path.parent / (settings.db_path.name + suffix)).unlink(missing_ok=True)
    with TestClient(app) as c:
        fake = FakeResolver()
        app.state.resolver = fake
        app.state.sorter._resolver = fake
        c.fake = fake
        yield c


def make_loose_files(folder, with_sidecar=True):
    folder.mkdir(parents=True, exist_ok=True)
    media = folder / "111111111_1.jpg"
    media.write_bytes(b"img")
    if with_sidecar:
        media.with_suffix(".json").write_text(
            json.dumps({"tweet_id": "111111111", "author": {"handle": "sidecar_gal"}}),
            encoding="utf-8",
        )
    (folder / "222222222_1.png").write_bytes(b"img2")  # no sidecar -> resolve
    (folder / "notes.txt").write_text("not media")
    (folder / "random.jpg").write_bytes(b"who knows")  # unidentifiable


# --- share target ------------------------------------------------------------


def test_share_target_ingests_and_redirects(client):
    client.fake.posts["31"] = make_post("31", handle="sharer")
    resp = client.get(
        "/share", params={"url": "https://x.com/sharer/status/31", "text": ""},
        follow_redirects=False,
    )
    assert resp.status_code == 303
    assert resp.headers["location"] == "/?shared=1"
    assert "@sharer" in client.get("/api/queue").text


def test_share_target_with_no_links(client):
    resp = client.get("/share", params={"text": "just words"}, follow_redirects=False)
    assert resp.headers["location"] == "/?shared=0"


# --- sorter -------------------------------------------------------------------


def test_sort_plan_and_apply(client):
    loose = settings.downloads_dir / "messy"
    make_loose_files(loose)
    client.fake.posts["222222222"] = make_post("222222222", handle="resolved_guy")

    plan = client.post("/api/sort/plan", data={"folder": "messy"})
    assert "sidecar_gal" in plan.text and "sidecar" in plan.text
    assert "resolved_guy" in plan.text and "resolved" in plan.text
    assert "random.jpg" in plan.text and "no sidecar" in plan.text
    # dry run: nothing moved yet
    assert (loose / "111111111_1.jpg").exists()

    result = client.post("/api/sort/apply", data={"folder": "messy"})
    assert "2 moved" in result.text
    assert (settings.downloads_dir / "sidecar_gal" / "111111111_1.jpg").exists()
    assert (settings.downloads_dir / "sidecar_gal" / "111111111_1.json").exists()
    assert (settings.downloads_dir / "resolved_guy" / "222222222_1.png").exists()
    assert (loose / "random.jpg").exists()  # unidentifiable stays put


def test_sort_rejects_traversal(client):
    resp = client.post("/api/sort/plan", data={"folder": "../evil"})
    assert "escapes" in resp.headers["HX-Trigger"]


def test_sort_missing_folder(client):
    resp = client.post("/api/sort/plan", data={"folder": "does-not-exist"})
    assert "does not exist" in resp.headers["HX-Trigger"]
