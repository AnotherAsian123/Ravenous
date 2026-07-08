"""Resolver chain: FxEmbed first, gallery-dl (with cookies) as fallback."""

import logging

from .fxembed import FxEmbedResolver
from .gallerydl import GalleryDlResolver
from .models import PostUnavailable, ResolvedPost, ResolverError, ResolverUnavailable

LOG = logging.getLogger("ravenous.resolver")


class CompositeResolver:
    def __init__(self, primary: FxEmbedResolver, cookie_lookup):
        """``cookie_lookup``: zero-arg callable returning the Twitter cookie
        file path or None (checked per call so uploads apply immediately)."""
        self._primary = primary
        self._cookie_lookup = cookie_lookup

    async def resolve(self, tweet_id: str) -> ResolvedPost:
        try:
            return await self._primary.resolve(tweet_id)
        except (PostUnavailable, ResolverUnavailable) as primary_exc:
            cookie_file = self._cookie_lookup()
            if cookie_file is None:
                raise
            LOG.info("FxEmbed could not resolve %s (%s); trying gallery-dl", tweet_id, primary_exc)
            try:
                return await GalleryDlResolver(cookie_file).resolve(tweet_id)
            except ResolverError:
                LOG.warning("gallery-dl fallback also failed for %s", tweet_id, exc_info=True)
                raise primary_exc from None

    async def resolve_thread(self, tweet_id: str, limit: int = 50) -> list[ResolvedPost]:
        try:
            return await self._primary.resolve_thread(tweet_id, limit)
        except (PostUnavailable, ResolverUnavailable):
            # No parent-chain data without FxEmbed: fall back to the single post.
            return [await self.resolve(tweet_id)]

    async def aclose(self) -> None:
        await self._primary.aclose()
