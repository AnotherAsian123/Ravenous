import json

import pytest

from app.resolver import PostNotFound, PostUnavailable, ResolvedPost
from app.resolver.composite import CompositeResolver
from app.resolver.gallerydl import parse_dump

DUMP = json.dumps([
    [2, {"category": "twitter", "subcategory": "tweet"}],
    [3, "https://pbs.twimg.com/media/NSFW111.jpg",
     {"tweet_id": 900, "type": "photo", "num": 1, "extension": "jpg",
      "content": "spicy art", "date": "2026-07-01 10:00:00", "sensitive": True,
      "author": {"name": "nsfw_artist", "nick": "NSFW Artist", "id": 42},
      "width": 2000, "height": 3000}],
    [3, "https://video.twimg.com/tweet_video/NSFW222.mp4",
     {"tweet_id": 900, "type": "animated_gif", "num": 2, "extension": "mp4",
      "content": "spicy art", "date": "2026-07-01 10:00:00", "sensitive": True,
      "author": {"name": "nsfw_artist", "nick": "NSFW Artist", "id": 42}}],
])


def test_parse_dump_maps_media_and_author():
    post = parse_dump(DUMP, "900")
    assert post.author_handle == "nsfw_artist"
    assert post.possibly_sensitive is True
    assert [m.kind for m in post.media] == ["photo", "gif"]
    assert post.media[0].url == "https://pbs.twimg.com/media/NSFW111?format=jpg&name=orig"
    assert post.media[1].ext == "mp4"
    assert post.url == "https://x.com/nsfw_artist/status/900"


def test_parse_dump_without_media_raises():
    with pytest.raises(PostNotFound):
        parse_dump(json.dumps([[2, {"category": "twitter"}]]), "1")


class PrimaryStub:
    async def resolve(self, tweet_id):
        raise PostUnavailable("post is private — cookies required")

    async def aclose(self):
        pass


class FallbackPost:
    pass


async def test_composite_falls_back_when_cookies_present(monkeypatch, tmp_path):
    cookie = tmp_path / "twitter.txt"
    cookie.write_text("x")
    sentinel = parse_dump(DUMP, "900")

    class FakeGdl:
        def __init__(self, cookie_file):
            assert cookie_file == cookie

        async def resolve(self, tweet_id):
            return sentinel

    monkeypatch.setattr("app.resolver.composite.GalleryDlResolver", FakeGdl)
    resolver = CompositeResolver(PrimaryStub(), lambda: cookie)
    post = await resolver.resolve("900")
    assert post is sentinel


async def test_composite_without_cookies_reraises_primary_error():
    resolver = CompositeResolver(PrimaryStub(), lambda: None)
    with pytest.raises(PostUnavailable, match="cookies"):
        await resolver.resolve("900")
