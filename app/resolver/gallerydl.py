"""gallery-dl fallback resolver.

Used when FxEmbed cannot see a post (NSFW/age-restricted, or the public
instance is down) and the user has uploaded Twitter cookies. Runs
``gallery-dl -j`` (metadata only, no downloads) and maps the dump to a
ResolvedPost.
"""

import asyncio
import json
import logging
import subprocess
from pathlib import Path

from .fxembed import to_orig, to_thumb
from .models import MediaItem, PostNotFound, ResolvedPost, ResolverUnavailable

LOG = logging.getLogger("ravenous.resolver.gallerydl")

_KIND_MAP = {"photo": "photo", "video": "video", "animated_gif": "gif"}


def parse_dump(text: str, tweet_id: str) -> ResolvedPost:
    """Map a ``gallery-dl -j`` dump for one tweet to a ResolvedPost."""
    try:
        entries = json.loads(text)
    except ValueError as exc:
        raise ResolverUnavailable("gallery-dl returned unparseable output") from exc

    media: list[MediaItem] = []
    author_handle = author_name = author_id = text_content = created_at = ""
    created_timestamp = 0
    sensitive = False

    for entry in entries:
        if not isinstance(entry, list) or not entry:
            continue
        if entry[0] == 3 and len(entry) >= 3:  # [3, file_url, metadata]
            file_url, meta = entry[1], entry[2]
            author = meta.get("author") or meta.get("user") or {}
            author_handle = author.get("name", author_handle)
            author_name = author.get("nick", author_name)
            author_id = str(author.get("id", author_id))
            text_content = meta.get("content", text_content)
            created_at = str(meta.get("date", created_at))
            sensitive = bool(meta.get("sensitive", sensitive))
            kind = _KIND_MAP.get(meta.get("type", "photo"), "photo")
            if kind == "photo":
                url, ext = to_orig(file_url)
                thumb = to_thumb(file_url)
            else:
                url = file_url
                ext = (meta.get("extension") or "mp4").lower()
                thumb = ""
            media.append(
                MediaItem(
                    kind=kind,
                    url=url,
                    ext=ext,
                    index=int(meta.get("num") or len(media) + 1),
                    thumbnail_url=thumb,
                    width=int(meta.get("width") or 0),
                    height=int(meta.get("height") or 0),
                )
            )

    if not media:
        raise PostNotFound("gallery-dl found no media for that post")

    return ResolvedPost(
        tweet_id=tweet_id,
        url=f"https://x.com/{author_handle or 'i'}/status/{tweet_id}",
        author_handle=author_handle,
        author_name=author_name,
        author_id=author_id,
        text=text_content,
        created_at=created_at,
        created_timestamp=created_timestamp,
        possibly_sensitive=sensitive,
        media=tuple(media),
        raw={"source": "gallery-dl", "entries": len(entries)},
    )


class GalleryDlResolver:
    def __init__(self, cookie_file: Path):
        self._cookie_file = cookie_file

    async def resolve(self, tweet_id: str) -> ResolvedPost:
        url = f"https://x.com/i/status/{tweet_id}"
        from ..videos import find_tool

        cmd = [find_tool("gallery-dl"), "-j", "--cookies", str(self._cookie_file), url]
        LOG.info("Running: gallery-dl -j --cookies <redacted cookie file> %s", url)
        # Thread + subprocess.run: works on Windows selector loops too.
        proc = await asyncio.to_thread(
            subprocess.run, cmd,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        if proc.returncode != 0:
            LOG.debug(
                "gallery-dl failed for %s (exit %s):\n%s",
                tweet_id, proc.returncode, proc.stderr.decode("utf-8", errors="replace"),
            )
            raise ResolverUnavailable(
                f"gallery-dl exited with code {proc.returncode} — cookies may be expired"
            )
        return parse_dump(proc.stdout.decode("utf-8", errors="replace"), tweet_id)
