import pytest
from fastapi.testclient import TestClient

from app.config import settings
from app.main import app
from app.resolver import MediaItem, PostNotFound, ResolvedPost


def make_post(tweet_id: str, handle: str = "tester", n_media: int = 1) -> ResolvedPost:
    media = tuple(
        MediaItem(
            kind="photo",
            url=f"https://pbs.twimg.com/media/M{tweet_id}_{i}?format=jpg&name=orig",
            ext="jpg",
            index=i,
            thumbnail_url=f"https://pbs.twimg.com/media/M{tweet_id}_{i}?format=jpg&name=small",
        )
        for i in range(1, n_media + 1)
    )
    return ResolvedPost(
        tweet_id=tweet_id,
        url=f"https://x.com/{handle}/status/{tweet_id}",
        author_handle=handle,
        author_name=handle.title(),
        author_id="1",
        text="hello",
        created_at="",
        created_timestamp=0,
        possibly_sensitive=False,
        media=media,
    )


class FakeResolver:
    def __init__(self):
        self.posts: dict[str, ResolvedPost] = {}
        self.threads: dict[str, list[ResolvedPost]] = {}

    async def resolve(self, tweet_id: str) -> ResolvedPost:
        if tweet_id not in self.posts:
            raise PostNotFound("post does not exist")
        return self.posts[tweet_id]

    async def resolve_thread(self, tweet_id: str) -> list[ResolvedPost]:
        return self.threads[tweet_id]

    async def aclose(self) -> None:
        pass


@pytest.fixture
def client():
    for suffix in ("", "-wal", "-shm"):
        path = settings.db_path.parent / (settings.db_path.name + suffix)
        path.unlink(missing_ok=True)
    with TestClient(app) as c:
        fake = FakeResolver()
        app.state.resolver = fake
        c.fake = fake
        yield c


def test_ingest_adds_post_to_queue(client):
    client.fake.posts["101"] = make_post("101", n_media=2)
    resp = client.post("/api/ingest", data={"text": "https://x.com/tester/status/101"})
    assert resp.status_code == 200
    assert "@tester" in resp.text
    assert resp.text.count("media-chip") == 2
    assert "Added 1 post" in resp.headers["HX-Trigger"]


def test_duplicate_ingest_reports_already_queued(client):
    client.fake.posts["101"] = make_post("101")
    client.post("/api/ingest", data={"text": "https://x.com/tester/status/101"})
    resp = client.post("/api/ingest", data={"text": "https://x.com/tester/status/101"})
    assert "1 already queued" in resp.headers["HX-Trigger"]


def test_ingest_without_links_says_so(client):
    resp = client.post("/api/ingest", data={"text": "hello world"})
    assert "No post links found" in resp.headers["HX-Trigger"]


def test_multi_link_paste(client):
    client.fake.posts["1"] = make_post("1", handle="alice")
    client.fake.posts["2"] = make_post("2", handle="bob")
    resp = client.post(
        "/api/ingest",
        data={"text": "https://x.com/a/status/1 then https://x.com/b/status/2"},
    )
    assert "Added 2 posts" in resp.headers["HX-Trigger"]
    assert "@alice" in resp.text and "@bob" in resp.text


def test_thread_mode_ingests_whole_chain(client):
    client.fake.threads["7"] = [make_post("6"), make_post("7")]
    resp = client.post(
        "/api/ingest",
        data={"text": "https://x.com/tester/status/7", "thread_mode": "true"},
    )
    assert "Added 2 posts" in resp.headers["HX-Trigger"]


def test_resolver_failure_produces_error_toast(client):
    resp = client.post("/api/ingest", data={"text": "https://x.com/tester/status/404404"})
    trigger = resp.headers["HX-Trigger"]
    assert "failed" in trigger
    assert "log file" in trigger


def test_remove_from_queue(client):
    client.fake.posts["55"] = make_post("55")
    client.post("/api/ingest", data={"text": "https://x.com/tester/status/55"})
    resp = client.delete("/api/queue/55")
    assert "@tester" not in resp.text
    assert "Nothing queued yet" in resp.text


def test_remove_one_image_keeps_the_rest_of_the_post(client):
    client.fake.posts["60"] = make_post("60", n_media=3)
    client.post("/api/ingest", data={"text": "https://x.com/tester/status/60"})

    resp = client.delete("/api/queue/60/media/2")
    assert resp.text.count("media-chip") == 2
    # gone from the thumbnails and from the "Copy links" button alike
    assert "M60_1" in resp.text and "M60_3" in resp.text
    assert "M60_2" not in resp.text
    assert "Restore 1" in resp.text


def test_restore_brings_removed_images_back(client):
    client.fake.posts["61"] = make_post("61", n_media=3)
    client.post("/api/ingest", data={"text": "https://x.com/tester/status/61"})
    client.delete("/api/queue/61/media/1")
    client.delete("/api/queue/61/media/3")

    resp = client.post("/api/queue/61/restore")
    assert resp.text.count("media-chip") == 3
    assert resp.text.count("status-pending") == 3
    assert "Restore" not in resp.text


def test_removing_the_last_image_removes_the_post(client):
    client.fake.posts["62"] = make_post("62", n_media=2)
    client.post("/api/ingest", data={"text": "https://x.com/tester/status/62"})
    client.delete("/api/queue/62/media/1")
    resp = client.delete("/api/queue/62/media/2")
    assert "Nothing queued yet" in resp.text
    assert "@tester" not in client.get("/api/history").text

    # the link can be added again from scratch
    resp = client.post("/api/ingest", data={"text": "https://x.com/tester/status/62"})
    assert "Added 1 post" in resp.headers["HX-Trigger"]
    assert resp.text.count("media-chip") == 2


def test_queue_persists_across_restart(client):
    client.fake.posts["77"] = make_post("77", handle="keeper")
    client.post("/api/ingest", data={"text": "https://x.com/keeper/status/77"})

    with TestClient(app) as second:  # fresh lifespan, same db file
        resp = second.get("/api/queue")
        assert "@keeper" in resp.text
