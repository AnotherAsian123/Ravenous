from test_download import PNG_BYTES, wait_for_batch
from test_queue_api import FakeResolver, make_post

import httpx
import pytest
from fastapi.testclient import TestClient

from app.config import settings
from app.main import app


@pytest.fixture
def client():
    for suffix in ("", "-wal", "-shm"):
        (settings.db_path.parent / (settings.db_path.name + suffix)).unlink(missing_ok=True)
    with TestClient(app) as c:
        fake = FakeResolver()
        app.state.resolver = fake
        c.fake = fake

        def handler(request: httpx.Request) -> httpx.Response:
            if "brokentweet" in str(request.url):
                return httpx.Response(404, text="gone")
            return httpx.Response(200, content=PNG_BYTES)

        app.state.downloader._client = httpx.AsyncClient(
            transport=httpx.MockTransport(handler)
        )
        yield c


def finish_a_download(client, tweet_id="500", handle="historian"):
    client.fake.posts[tweet_id] = make_post(tweet_id, handle=handle)
    client.post("/api/ingest", data={"text": f"https://x.com/{handle}/status/{tweet_id}"})
    client.post("/api/download", data={"dest": ""})
    wait_for_batch(client)


async def test_done_posts_linger_only_for_their_own_batch(tmp_path):
    """Posts completed DURING a running download job linger in the queue for
    the sweep animation; posts downloaded in earlier batches must never
    reappear (regression: Download all resurrected the whole History and the
    sweep sucked it all up)."""
    from app.db import Database

    db = Database(tmp_path / "linger.db")
    await db.connect()
    try:
        # an old post fully downloaded in a previous batch
        await db.add_post(make_post("800"))
        old_media_id = (await db.queue())[0]["media"][0]["id"]
        await db.set_media_done(old_media_id, "/downloads/x/800_1.jpg")
        assert await db.queue() == []  # in history, not in queue

        # a new batch starts and downloads a new post
        await db.add_post(make_post("900"))
        media_id = (await db.queue())[0]["media"][0]["id"]
        job_id = await db.create_job("download", "Batch download (1 item)")

        queued = [p["tweet_id"] for p in await db.queue()]
        assert "800" not in queued  # history stays in history

        await db.set_media_done(media_id, "/downloads/x/900_1.jpg")
        queued = [p["tweet_id"] for p in await db.queue()]
        assert queued == ["900"]  # only this batch's post lingers

        await db.finish_job(job_id, "success", "1 downloaded")
        assert await db.queue() == []  # released after the job completes
    finally:
        await db.close()


async def test_history_is_paged_and_slim(tmp_path):
    """History returns pages (the library grows forever; renders must not)
    and never ships the raw API payload to the list view."""
    from app.db import Database

    db = Database(tmp_path / "paging.db")
    await db.connect()
    try:
        for i in range(70):
            await db.add_post(make_post(str(1000 + i)))
        await db._db.execute(
            "UPDATE media_items SET status='done', dest_path='/x.jpg', "
            "finished_at=strftime('%Y-%m-%d %H:%M:%f','now','-1 hour', '+' || tweet_id || ' seconds')"
        )
        await db._db.commit()

        page1, has_more = await db.history(limit=60)
        assert len(page1) == 60 and has_more
        assert "raw_json" not in page1[0]
        assert page1[0]["media"]  # media still attached

        page2, has_more = await db.history(limit=60, offset=60)
        assert len(page2) == 10 and not has_more
        assert not set(p["tweet_id"] for p in page1) & set(p["tweet_id"] for p in page2)
    finally:
        await db.close()


def test_history_show_more_via_api(client):
    resp = client.get("/api/history?offset=60")
    assert resp.status_code == 200  # empty page renders fine


def test_done_post_moves_from_queue_to_history(client):
    finish_a_download(client)
    assert "Nothing queued yet" in client.get("/api/queue").text
    history = client.get("/api/history").text
    assert "@historian" in history
    assert "downloaded" in history


def test_history_search(client):
    finish_a_download(client, "501", "alice")
    finish_a_download(client, "502", "bob")
    assert "@alice" in client.get("/api/history?q=alice").text
    assert "@bob" not in client.get("/api/history?q=alice").text
    assert "No matches" in client.get("/api/history?q=zzz").text


def test_reingest_of_downloaded_post_mentions_history(client):
    finish_a_download(client, "503", "keeper")
    resp = client.post(
        "/api/ingest", data={"text": "https://x.com/keeper/status/503"}
    )
    assert "already downloaded" in resp.headers["HX-Trigger"]


def test_download_again_requeues(client):
    finish_a_download(client, "504", "again")
    client.post("/api/history/504/requeue", data={"q": ""})
    queue = client.get("/api/queue").text
    assert "@again" in queue and "status-pending" in queue


def wait_for_badge(client, timeout: float = 5.0) -> str:
    import time

    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        badge = client.get("/api/notifications/badge").text
        if badge:
            return badge
        time.sleep(0.05)
    raise AssertionError("no notification badge appeared")


def test_successful_batch_creates_seen_notification_flow(client):
    finish_a_download(client, "505")
    badge = wait_for_badge(client)  # job supervisor finishes just after items
    assert "bell-badge" in badge  # unseen job

    notifications = client.get("/api/notifications").text
    assert "Batch download" in notifications
    assert "1 downloaded" in notifications

    assert client.get("/api/notifications/badge").text == ""  # now seen


def test_failed_batch_notification_and_requeue_via_download_all(client):
    post = make_post("506", handle="tester")
    object.__setattr__(post.media[0], "url",
                       "https://pbs.twimg.com/media/brokentweet?format=jpg&name=orig")
    client.fake.posts["506"] = post
    client.post("/api/ingest", data={"text": "https://x.com/tester/status/506"})
    client.post("/api/download", data={"dest": ""})
    wait_for_batch(client)

    notifications = client.get("/api/notifications").text
    assert "1 failed" in notifications
    assert "log file" in notifications

    # failed items stay in the queue and are picked up by the next batch
    assert "status-failed" in client.get("/api/queue").text
    resp = client.post("/api/download", data={"dest": ""})
    assert "Downloading 1 item" in resp.headers["HX-Trigger"]
