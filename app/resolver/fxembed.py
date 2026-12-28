"""FxEmbed / FxTwitter resolver.

Talks to a FxEmbed instance (public api.fxtwitter.com by default, RESOLVER_URL
to override). Notes from probing the live instance:

- ``/i/status/<id>`` returns the tweet JSON — no screen name needed.
- Retweet links resolve to the *original* tweet; the retweeter appears in
  ``reposted_by``. That matches our policy of crediting the original author.
- Missing/unavailable posts come back as an HTML embed page with HTTP 200,
  so "response is not JSON" must be treated as post-not-found.
- Photo URLs already carry ``name=orig`` but we normalise regardless.
"""

import logging
from urllib.parse import parse_qsl, urlencode, urlsplit, urlunsplit

import httpx

from ..config import settings
from .models import (
    MediaItem,
    PostNotFound,
    PostUnavailable,
    ResolvedPost,
    ResolverUnavailable,
    ResolverError,
)

LOG = logging.getLogger("ravenous.resolver")

_PHOTO_EXTS = (".jpg", ".jpeg", ".png", ".webp")


def _photo_url(url: str, size: str) -> tuple[str, str]:
    """Normalise a pbs.twimg.com photo URL to the given size variant.

    Returns (url, true_extension). The true format comes from the path
    extension or the ``format`` query param, whichever is present.
    """
    parsed = urlsplit(url)
    params = dict(parse_qsl(parsed.query))
    path = parsed.path
    ext = params.get("format", "")
    for known in _PHOTO_EXTS:
        if path.lower().endswith(known):
            ext = ext or known.lstrip(".")
            path = path[: -len(known)]
            break
    ext = (ext or "jpg").lower()
    if ext == "jpeg":
        ext = "jpg"
    query = urlencode({"format": ext, "name": size})
    return urlunsplit((parsed.scheme, parsed.netloc, path, query, "")), ext


def to_orig(url: str) -> tuple[str, str]:
    """Original-quality URL + true extension for a photo."""
    return _photo_url(url, "orig")


def to_thumb(url: str) -> str:
    """Small preview variant of a photo URL."""
    return _photo_url(url, "small")[0]


def _video_ext(url: str) -> str:
    path = urlsplit(url).path.lower()
    return path.rsplit(".", 1)[-1] if "." in path.rsplit("/", 1)[-1] else "mp4"


class FxEmbedResolver:
    def __init__(self, base_url: str | None = None, client: httpx.AsyncClient | None = None):
        self._base = (base_url or settings.resolver_url).rstrip("/")
        self._client = client or httpx.AsyncClient(
            timeout=20,
            follow_redirects=True,
            headers={"User-Agent": "Ravenous (self-hosted media downloader)"},
        )

    async def aclose(self) -> None:
        await self._client.aclose()

    async def resolve(self, tweet_id: str) -> ResolvedPost:
        url = f"{self._base}/i/status/{tweet_id}"
        try:
            resp = await self._client.get(url)
        except httpx.HTTPError as exc:
            raise ResolverUnavailable(
                f"could not reach the resolver ({exc.__class__.__name__})"
            ) from exc

        try:
            data = resp.json()
        except ValueError:
            LOG.debug(
                "Resolver returned non-JSON for %s (HTTP %s): %.500r",
                tweet_id, resp.status_code, resp.text,
            )
            if resp.status_code == 429 or resp.status_code >= 500:
                raise ResolverUnavailable(f"resolver returned error {resp.status_code}")
            raise PostNotFound("post not found — it may be deleted or unavailable")

        code = data.get("code", resp.status_code)
        if code == 401:
            raise PostUnavailable(
                "post is private or age-restricted — upload Twitter cookies to access it"
            )
        if code == 404:
            raise PostNotFound("post does not exist")
        if code != 200 or "tweet" not in data:
            LOG.debug("Resolver error for %s: %r", tweet_id, data)
            raise ResolverUnavailable(f"resolver returned error {code}")
        return self._parse(data["tweet"])

    async def resolve_thread(self, tweet_id: str, limit: int = 50) -> list[ResolvedPost]:
        """The author's own reply chain containing this post, oldest first.

        FxEmbed only exposes parents (``replying_to_status``), so the walk goes
        upward; posts by other accounts are never included.
        """
        post = await self.resolve(tweet_id)
        author = post.author_handle.lower()
        chain = [post]
        current = post
        while (
            current.replying_to_status
            and len(chain) < limit
            and (current.replying_to or "").lower() == author
        ):
            try:
                parent = await self.resolve(current.replying_to_status)
            except ResolverError:
                break  # parent deleted/unavailable: keep what we have
            if parent.author_handle.lower() != author:
                break
            chain.append(parent)
            current = parent
        chain.reverse()
        return chain

    def _parse(self, tweet: dict) -> ResolvedPost:
        author = tweet.get("author") or {}
        media_block = tweet.get("media") or {}
        items = media_block.get("all")
        if items is None:
            items = list(media_block.get("photos") or []) + list(media_block.get("videos") or [])

        media: list[MediaItem] = []
        for i, item in enumerate(items, start=1):
            kind = item.get("type", "photo")
            if kind == "photo":
                url, ext = to_orig(item.get("url", ""))
                thumb = to_thumb(item.get("url", ""))
                duration = 0.0
            else:  # video | gif — both MP4s; gifs saved as MP4 per decision
                url = item.get("url", "")
                ext = _video_ext(url)
                thumb = item.get("thumbnail_url", "")
                duration = float(item.get("duration") or 0.0)
            media.append(
                MediaItem(
                    kind=kind,
                    url=url,
                    ext=ext,
                    index=i,
                    thumbnail_url=thumb,
                    width=int(item.get("width") or 0),
                    height=int(item.get("height") or 0),
                    duration=duration,
                )
            )

        return ResolvedPost(
            tweet_id=str(tweet.get("id", "")),
            url=tweet.get("url", ""),
            author_handle=author.get("screen_name", ""),
            author_name=author.get("name", ""),
            author_id=str(author.get("id", "")),
            text=tweet.get("text", ""),
            created_at=tweet.get("created_at", ""),
            created_timestamp=int(tweet.get("created_timestamp") or 0),
            possibly_sensitive=bool(tweet.get("possibly_sensitive")),
            media=tuple(media),
            reposted_by=(tweet.get("reposted_by") or {}).get("screen_name")
            if isinstance(tweet.get("reposted_by"), dict)
            else tweet.get("reposted_by"),
            replying_to=tweet.get("replying_to"),
            replying_to_status=tweet.get("replying_to_status"),
            raw=tweet,
        )
