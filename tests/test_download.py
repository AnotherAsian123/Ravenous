import json
import shutil
import time

import httpx
import pytest
from fastapi.testclient import TestClient

from app.config import settings
from app.downloader import render_filename, resolve_dest
from app.main import app

from test_queue_api import FakeResolver, make_post

PNG_BYTES = b"\x89PNG\r\n\x1a\nfakepixels"


# --- filename pattern -------------------------------------------------------


def test_default_pattern():
    name = render_filename(
        "{tweet_id}_{n}.{ext}", tweet_id="123", n=2, ext="png", account="who", timestamp=0
    )
    assert name == "123_2.png"


def test_custom_pattern_with_account_and_date():
    name = render_filename(
        "{account}/{date}_{tweet_id}_{n}.{ext}",
        tweet_id="9",
        n=1,
        ext="jpg",
        account="artist",
        timestamp=1393815973,
    )
    # path separators in patterns are neutralised: the folder is chosen
    # separately, never smuggled through the filename
    assert name == "artist_20140303_9_1.jpg"


# --- destination safety ------------------------------------------------------


def test_default_dest_is_account_folder():
    assert resolve_dest(None, "someone") == settings.downloads_dir.resolve() / "someone"


def test_custom_dest_stays_inside_downloads():
    dest = resolve_dest("kpop/loona", "ignored")
    assert dest == settings.downloads_dir.resolve() / "kpop" / "loona"


def test_traversal_is_rejected():
    with pytest.raises(ValueError):
        resolve_dest("../outside", "x")
    with pytest.raises(ValueError):
        resolve_dest("a/../../b", "x")


# --- batch download ----------------------------------------------------------


@pytest.fixture
def client():
    for suffix in ("", "-wal", "-shm"):
        path = settings.db_path.parent / (settings.db_path.name + suffix)
        path.unlink(missing_ok=True)
    if settings.downloads_dir.exists():
        shutil.rmtree(settings.downloads_dir)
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


def wait_for_batch(client, timeout: float = 10.0) -> str:
    """Wait until the batch fully settles.

    Done posts linger in the queue while the batch job is running (for the
    sweep animation), so completion means no pending/downloading items AND
    the lingering done cards have been released by the finished job.
    """
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        html = client.get("/api/queue").text
        if all(marker not in html for marker in
               ("status-downloading", "status-pending", "status-done")):
            return html
        time.sleep(0.05)
    raise AssertionError("batch did not finish in time")


def test_batch_download_lands_files_and_sidecars(client):
    client.fake.posts["101"] = make_post("101", handle="tester", n_media=2)
    client.post("/api/ingest", data={"text": "https://x.com/tester/status/101"})

    resp = client.post("/api/download", data={"dest": ""})
    assert "Downloading 2 items" in resp.headers["HX-Trigger"]

    html = wait_for_batch(client)
    assert "Nothing queued yet" in html  # done posts move to History
    assert "@tester" in client.get("/api/history").text

    folder = settings.downloads_dir / "tester"
    for n in (1, 2):
        media = folder / f"101_{n}.jpg"
        assert media.read_bytes() == PNG_BYTES
        sidecar = json.loads((folder / f"101_{n}.json").read_text(encoding="utf-8"))
        assert sidecar["tweet_id"] == "101"
        assert sidecar["author"]["handle"] == "tester"
        assert sidecar["media"]["index"] == n
        assert sidecar["media"]["source_url"].startswith("https://pbs.twimg.com/")


def test_removed_image_is_never_downloaded(client):
    client.fake.posts["102"] = make_post("102", handle="picky", n_media=3)
    client.post("/api/ingest", data={"text": "https://x.com/picky/status/102"})
    client.delete("/api/queue/102/media/2")

    resp = client.post("/api/download", data={"dest": ""})
    assert "Downloading 2 items" in resp.headers["HX-Trigger"]
    html = wait_for_batch(client)
    assert "Nothing queued yet" in html  # a removed image does not hold the post back

    # the others keep their original numbers
    saved = sorted(p.name for p in (settings.downloads_dir / "picky").glob("*.jpg"))
    assert saved == ["102_1.jpg", "102_3.jpg"]

    history = client.get("/api/history").text
    assert "102_1.jpg" in history and "102_3.jpg" in history
    assert history.count("media-chip") == 2

    # "Download again" respects the choice too, and the queue can undo it
    client.post("/api/history/102/requeue", data={"q": ""})
    queue = client.get("/api/queue").text
    assert queue.count("media-chip") == 2
    assert "Restore 1" in queue


def test_batch_download_to_chosen_folder(client):
    client.fake.posts["7"] = make_post("7", handle="whoever")
    client.post("/api/ingest", data={"text": "https://x.com/whoever/status/7"})
    client.post("/api/download", data={"dest": "picked/place"})
    wait_for_batch(client)
    assert (settings.downloads_dir / "picked" / "place" / "7_1.jpg").exists()


def test_traversal_dest_refused_via_api(client):
    client.fake.posts["8"] = make_post("8")
    client.post("/api/ingest", data={"text": "https://x.com/tester/status/8"})
    resp = client.post("/api/download", data={"dest": "../nope"})
    assert "escapes" in resp.headers["HX-Trigger"]
    assert "status-pending" in client.get("/api/queue").text


def test_failed_download_is_dual_logged_and_marked(client):
    post = make_post("66", handle="tester")
    broken = post.media[0]
    object.__setattr__(broken, "url", "https://pbs.twimg.com/media/brokentweet?format=jpg&name=orig")
    client.fake.posts["66"] = post
    client.post("/api/ingest", data={"text": "https://x.com/tester/status/66"})
    client.post("/api/download", data={"dest": ""})
    html = wait_for_batch(client)

    assert "status-failed" in html
    failed_log = (settings.logs_dir / "failed_downloads.log").read_text(encoding="utf-8")
    assert "brokentweet" in failed_log
    assert "66" in failed_log


def test_removing_the_failed_image_sends_the_rest_to_history(client):
    post = make_post("67", handle="almost", n_media=2)
    object.__setattr__(post.media[1], "url",
                       "https://pbs.twimg.com/media/brokentweet?format=jpg&name=orig")
    client.fake.posts["67"] = post
    client.post("/api/ingest", data={"text": "https://x.com/almost/status/67"})
    client.post("/api/download", data={"dest": ""})
    wait_for_failure(client)
    assert "@almost" not in client.get("/api/history").text

    resp = client.delete("/api/queue/67/media/2")
    assert "Nothing queued yet" in resp.text
    assert "moved to History" in resp.headers["HX-Trigger"]
    assert "@almost" in client.get("/api/history").text


def wait_for_failure(client, timeout: float = 10.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if client.get("/api/notifications/badge").text:
            return
        time.sleep(0.05)
    raise AssertionError("batch did not finish in time")


# --- choosing images: database rules -----------------------------------------


@pytest.fixture
async def db(tmp_path):
    from app.db import Database

    database = Database(tmp_path / "pick.db")
    await database.connect()
    yield database
    await database.close()


async def test_item_already_downloading_or_done_cannot_be_removed(db):
    await db.add_post(make_post("70", n_media=2))
    first, second = (await db.queue())[0]["media"]
    assert await db.claim_media(first["id"])
    assert not await db.skip_media("70", 1)
    await db.set_media_done(first["id"], "/downloads/x/70_1.jpg")
    assert not await db.skip_media("70", 1)
    assert not await db.skip_media("70", 9)  # no such image

    assert await db.skip_media("70", 2)
    assert not await db.claim_media(second["id"])  # and a removed one cannot start


async def test_removing_a_video_keeps_the_numbers_of_the_others(db):
    """yt-dlp picks a post's n-th video by number, so removing the first must
    not turn the second into number one."""
    from dataclasses import replace

    post = make_post("71", n_media=3)
    photo, *clips = post.media
    clips = [replace(m, kind="video", ext="mp4") for m in clips]
    await db.add_post(replace(post, media=(photo, *clips)))

    assert await db.skip_media("71", 2)  # the first video
    items = await db.pending_media(("video",))
    assert [(i["idx"], i["video_number"]) for i in items] == [(3, 2)]


async def test_image_removed_while_the_batch_is_being_marked_is_left_out(db):
    """Marking a long queue takes a while; an x pressed meanwhile must win."""
    from app.downloader import Downloader
    from app.events import Broadcaster
    from app.ratelimit import RateLimiter

    await db.add_post(make_post("72", n_media=2))
    pending_media = db.pending_media

    async def pending_then_removed(kinds):
        items = await pending_media(kinds)
        await db.skip_media("72", 2)
        return items

    db.pending_media = pending_then_removed
    downloader = Downloader(db, RateLimiter(), Broadcaster())
    started = []

    async def record(item, dest):
        started.append(item["idx"])

    downloader._download_item = record
    try:
        assert await downloader.start_batch() == 1
        await downloader.wait_idle()
    finally:
        await downloader.aclose()
    assert started == [1]
