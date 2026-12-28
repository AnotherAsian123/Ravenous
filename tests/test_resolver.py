import json
from pathlib import Path

import httpx
import pytest

from app.resolver import (
    FxEmbedResolver,
    PostNotFound,
    PostUnavailable,
    ResolverUnavailable,
)
from app.resolver.fxembed import to_orig, to_thumb

FIXTURES = Path(__file__).parent / "fixtures"


def load(name: str) -> str:
    return (FIXTURES / name).read_text(encoding="utf-8")


def make_resolver(responses: dict[str, str]) -> FxEmbedResolver:
    """Resolver backed by a mock transport; keys are tweet IDs."""

    def handler(request: httpx.Request) -> httpx.Response:
        tweet_id = request.url.path.rsplit("/", 1)[-1]
        body = responses.get(tweet_id)
        if body is None:
            return httpx.Response(200, text=load("fx_missing.html"))
        return httpx.Response(200, text=body)

    client = httpx.AsyncClient(transport=httpx.MockTransport(handler))
    return FxEmbedResolver(base_url="https://api.fxtwitter.com", client=client)


# --- photo posts -----------------------------------------------------------


async def test_real_photo_post():
    resolver = make_resolver({"440322224407314432": load("fx_photo.json")})
    post = await resolver.resolve("440322224407314432")
    assert post.author_handle == "TheEllenShow"
    assert post.author_name == "The Ellen Show"
    assert len(post.media) == 1
    photo = post.media[0]
    assert photo.kind == "photo"
    assert photo.ext == "jpg"
    assert photo.url == "https://pbs.twimg.com/media/BhxWutnCEAAtEQ6?format=jpg&name=orig"
    assert photo.thumbnail_url == "https://pbs.twimg.com/media/BhxWutnCEAAtEQ6?format=jpg&name=small"
    assert photo.index == 1
    assert post.raw["id"] == "440322224407314432"


async def test_mixed_post_formats_preserved_and_ordered():
    resolver = make_resolver({"9200000000000000001": load("fx_mixed.json")})
    post = await resolver.resolve("9200000000000000001")
    kinds = [m.kind for m in post.media]
    exts = [m.ext for m in post.media]
    assert kinds == ["photo", "photo", "photo", "gif"]
    assert exts == ["png", "jpg", "webp", "mp4"]  # true formats, gif saved as mp4
    assert [m.index for m in post.media] == [1, 2, 3, 4]
    assert all("name=orig" in m.url for m in post.media if m.kind == "photo")


# --- videos ----------------------------------------------------------------


async def test_video_post():
    resolver = make_resolver({"9100000000000000001": load("fx_video.json")})
    post = await resolver.resolve("9100000000000000001")
    video = post.media[0]
    assert video.kind == "video"
    assert video.ext == "mp4"
    assert video.duration == 42.5
    assert video.thumbnail_url.startswith("https://pbs.twimg.com/")


# --- retweets --------------------------------------------------------------


async def test_retweet_resolves_to_original_author():
    resolver = make_resolver({"9300000000000000001": load("fx_retweet.json")})
    post = await resolver.resolve("9300000000000000001")
    assert post.author_handle == "original_artist"  # files go to original author
    assert post.reposted_by == "a_fan_account"


# --- threads ---------------------------------------------------------------


THREAD = {
    "9400000000000000001": "fx_thread_head.json",
    "9400000000000000002": "fx_thread_mid.json",
    "9400000000000000003": "fx_thread_tail.json",
}


async def test_thread_walks_to_head_from_tail():
    resolver = make_resolver({k: load(v) for k, v in THREAD.items()})
    chain = await resolver.resolve_thread("9400000000000000003")
    assert [p.tweet_id for p in chain] == list(THREAD.keys())


async def test_thread_from_head_is_just_the_head():
    resolver = make_resolver({k: load(v) for k, v in THREAD.items()})
    chain = await resolver.resolve_thread("9400000000000000001")
    assert [p.tweet_id for p in chain] == ["9400000000000000001"]


async def test_thread_stops_at_deleted_parent():
    responses = {k: load(v) for k, v in THREAD.items()}
    del responses["9400000000000000001"]  # head deleted -> HTML page
    resolver = make_resolver(responses)
    chain = await resolver.resolve_thread("9400000000000000003")
    assert [p.tweet_id for p in chain] == [
        "9400000000000000002",
        "9400000000000000003",
    ]


# --- text-only and failure modes -------------------------------------------


async def test_text_only_post_has_no_media():
    resolver = make_resolver({"20": load("fx_text_only.json")})
    post = await resolver.resolve("20")
    assert post.author_handle == "jack"
    assert post.media == ()


async def test_missing_post_html_page_raises_not_found():
    resolver = make_resolver({})
    with pytest.raises(PostNotFound):
        await resolver.resolve("1")


async def test_private_post_raises_unavailable_with_cookie_hint():
    resolver = make_resolver({"555": load("fx_private.json")})
    with pytest.raises(PostUnavailable, match="cookies"):
        await resolver.resolve("555")


@pytest.mark.parametrize("status", [429, 503])
async def test_busy_service_is_not_mistaken_for_a_deleted_post(status):
    client = httpx.AsyncClient(transport=httpx.MockTransport(
        lambda request: httpx.Response(status, text="<html>busy</html>")
    ))
    with pytest.raises(ResolverUnavailable):
        await FxEmbedResolver(base_url="https://x.test", client=client).resolve("1")


async def test_network_error_raises_resolver_unavailable():
    def handler(request: httpx.Request) -> httpx.Response:
        raise httpx.ConnectError("boom")

    client = httpx.AsyncClient(transport=httpx.MockTransport(handler))
    resolver = FxEmbedResolver(base_url="https://api.fxtwitter.com", client=client)
    with pytest.raises(ResolverUnavailable):
        await resolver.resolve("20")


# --- URL rewriting ----------------------------------------------------------


def test_to_orig_variants():
    assert to_orig("https://pbs.twimg.com/media/AAA.jpg?name=orig") == (
        "https://pbs.twimg.com/media/AAA?format=jpg&name=orig", "jpg",
    )
    assert to_orig("https://pbs.twimg.com/media/BBB.png") == (
        "https://pbs.twimg.com/media/BBB?format=png&name=orig", "png",
    )
    assert to_orig("https://pbs.twimg.com/media/CCC?format=webp&name=large") == (
        "https://pbs.twimg.com/media/CCC?format=webp&name=orig", "webp",
    )
    assert to_orig("https://pbs.twimg.com/media/DDD.jpeg") == (
        "https://pbs.twimg.com/media/DDD?format=jpg&name=orig", "jpg",
    )


def test_to_thumb():
    assert to_thumb("https://pbs.twimg.com/media/AAA.jpg?name=orig") == (
        "https://pbs.twimg.com/media/AAA?format=jpg&name=small"
    )
