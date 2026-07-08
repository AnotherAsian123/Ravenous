import json
import time

import httpx
import pytest
from fastapi.testclient import TestClient

from test_queue_api import FakeResolver, make_post

from app.config import settings
from app.main import app
from app.watch import parse_timeline

TIMELINE_DUMP = json.dumps([
    [2, {"category": "twitter", "subcategory": "media"}],
    [3, "https://pbs.twimg.com/media/NEW111.jpg",
     {"tweet_id": 2000, "type": "photo", "num": 1,
      "author": {"name": "idol", "nick": "Idol"}}],
    [3, "https://pbs.twimg.com/media/NEW222.jpg",
     {"tweet_id": 2000, "type": "photo", "num": 2,
      "author": {"name": "idol", "nick": "Idol"}}],
    [3, "https://video.twimg.com/ext_tw_video/1500/pu/vid/720x720/v.mp4",
     {"tweet_id": 1500, "type": "video", "num": 1,
      "author": {"name": "idol", "nick": "Idol"}}],
    [3, "https://pbs.twimg.com/media/OLD333.jpg",
     {"tweet_id": 1000, "type": "photo", "num": 1,
      "author": {"name": "idol", "nick": "Idol"}}],
])


def test_parse_timeline_maps_entries():
    items = parse_timeline(TIMELINE_DUMP)
    assert [(i.tweet_id, i.idx, i.kind) for i in items] == [
        ("2000", 1, "photo"), ("2000", 2, "photo"),
        ("1500", 1, "video"), ("1000", 1, "photo"),
    ]
    assert items[0].thumb_source == "https://pbs.twimg.com/media/NEW111?format=jpg&name=small"
    assert items[0].preview_url == "https://pbs.twimg.com/media/NEW111?format=jpg&name=medium"
    assert items[2].thumb_source == ""  # videos get a play tile, no hotlinked thumb


def test_parse_timeline_tolerates_garbage():
    assert parse_timeline("not json") == []
    assert parse_timeline(json.dumps([[2, {}]])) == []


@pytest.fixture
def client():
    for suffix in ("", "-wal", "-shm"):
        (settings.db_path.parent / (settings.db_path.name + suffix)).unlink(missing_ok=True)
    with TestClient(app) as c:
        fake = FakeResolver()
        app.state.resolver = fake
        c.fake = fake
        yield c


def test_watch_add_validate_remove(client):
    resp = client.post("/api/watch", data={"handle": "@Some_Idol"})
    assert "@Some_Idol" in resp.text
    assert "Watching @Some_Idol" in resp.headers["HX-Trigger"]

    resp = client.post("/api/watch", data={"handle": "not a handle!!"})
    assert "valid @handle" in resp.headers["HX-Trigger"]

    resp = client.post("/api/watch", data={"handle": "Some_Idol"})
    assert "already watched" in resp.headers["HX-Trigger"]

    resp = client.delete("/api/watch/Some_Idol")
    assert "Stopped watching" in resp.headers["HX-Trigger"]


def test_digest_requires_cookies_notice(client):
    client.post("/api/watch", data={"handle": "idol"})
    resp = client.get("/api/digest")
    assert "needs Twitter cookies" in resp.text


async def fake_fetch(client, monkeypatch, dump=TIMELINE_DUMP):
    """Run a watch fetch with subprocess + cookies faked out."""
    from app import watch as watch_mod

    class FakeProc:
        returncode = 0
        stdout = dump.encode()
        stderr = b""

    async def fake_to_thread(fn, *args, **kwargs):
        return FakeProc()

    monkeypatch.setattr(watch_mod.asyncio, "to_thread", fake_to_thread)
    monkeypatch.setattr(watch_mod.cookies, "available_cookie", lambda slot: settings.cookies_dir / "twitter.txt")

    def thumb_handler(request: httpx.Request) -> httpx.Response:
        return httpx.Response(200, content=b"thumbbytes")

    app.state.watcher._client = httpx.AsyncClient(
        transport=httpx.MockTransport(thumb_handler)
    )
    await app.state.watcher.fetch_all()


def wait_for_digest(client, needle: str, timeout: float = 5.0) -> str:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        html = client.get("/api/digest").text
        if needle in html:
            return html
        time.sleep(0.05)
    raise AssertionError(f"digest never showed {needle!r}")


def test_fetch_builds_digest_and_tracks_last_seen(client, monkeypatch):
    client.post("/api/watch", data={"handle": "idol"})
    client.portal.call(fake_fetch, client, monkeypatch)

    html = wait_for_digest(client, "@idol")
    assert html.count("tile") >= 4
    assert "/thumbs/2000_1.jpg" in html
    assert (settings.thumbs_dir / "2000_1.jpg").read_bytes() == b"thumbbytes"

    # second fetch: nothing new (last_tweet_id advanced to 2000)
    client.portal.call(fake_fetch, client, monkeypatch)
    notifications = client.get("/api/notifications").text
    assert "0 new items" in notifications


def test_queue_selected_digest_items(client, monkeypatch):
    client.post("/api/watch", data={"handle": "idol"})
    client.portal.call(fake_fetch, client, monkeypatch)
    wait_for_digest(client, "@idol")

    client.fake.posts["2000"] = make_post("2000", handle="idol", n_media=2)
    digest_html = client.get("/api/digest").text
    import re

    ids = re.findall(r'name="ids" value="(\d+)"', digest_html)[:2]
    resp = client.post("/api/digest/queue", data={"ids": ids})
    assert "Queued 1 post" in resp.headers["HX-Trigger"]
    assert "tile-queued" in resp.text
    assert "@idol" in client.get("/api/queue").text
