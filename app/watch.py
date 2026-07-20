"""Watch mode: daily metadata-only sweep of watched accounts.

Enumerates each account's media timeline with ``gallery-dl -j`` (needs the
Twitter cookie file), caches small thumbnails locally, and records digest
items for the user to browse. Nothing is downloaded in original quality
until the user queues a post from the digest — that is the point: junky
fancam previews can be ignored without ever touching the library.
"""

import asyncio
import json
import logging
import subprocess
import time
from dataclasses import dataclass
from datetime import datetime, timedelta
from pathlib import Path

import httpx

from . import cookies
from .config import settings
from .db import Database
from .events import Broadcaster
from .logging_setup import write_failure_detail
from .ratelimit import RateLimiter
from .resolver.fxembed import _photo_url
from .videos import find_tool

LOG = logging.getLogger("ravenous.watch")

FETCH_RANGE = 60  # newest timeline entries examined per account per run


@dataclass(frozen=True)
class TimelineMedia:
    tweet_id: str
    idx: int
    kind: str  # photo | video | gif
    thumb_source: str  # small variant URL to cache (photos only)
    preview_url: str  # larger non-orig variant for the lightbox


def parse_timeline(text: str) -> list[TimelineMedia]:
    """Map a gallery-dl -j media-timeline dump to timeline media entries."""
    try:
        entries = json.loads(text)
    except ValueError:
        LOG.debug("Unparseable gallery-dl timeline dump: %.500r", text)
        return []

    kind_map = {"photo": "photo", "video": "video", "animated_gif": "gif"}
    items: list[TimelineMedia] = []
    for entry in entries:
        if not (isinstance(entry, list) and len(entry) >= 3 and entry[0] == 3):
            continue
        file_url, meta = entry[1], entry[2]
        tweet_id = str(meta.get("tweet_id", ""))
        if not tweet_id:
            continue
        kind = kind_map.get(meta.get("type", "photo"), "photo")
        if kind == "photo":
            thumb = _photo_url(file_url, "small")[0]
            preview = _photo_url(file_url, "medium")[0]
        else:
            thumb = ""
            preview = ""
        items.append(
            TimelineMedia(
                tweet_id=tweet_id,
                idx=int(meta.get("num") or 1),
                kind=kind,
                thumb_source=thumb,
                preview_url=preview,
            )
        )
    return items


class WatchFetcher:
    def __init__(self, db: Database, limiter: RateLimiter, broadcaster: Broadcaster):
        self._db = db
        self._limiter = limiter
        self._events = broadcaster
        self._client = httpx.AsyncClient(
            timeout=60,
            follow_redirects=True,
            headers={"User-Agent": "Ravenous (self-hosted media downloader)"},
        )
        self._running = False

    async def aclose(self) -> None:
        await self._client.aclose()

    async def fetch_all(self) -> None:
        if self._running:
            LOG.info("Watch fetch already running; skipping")
            return
        self._running = True
        try:
            await self._fetch_all_inner()
        finally:
            self._running = False

    async def _fetch_all_inner(self) -> None:
        accounts = await self._db.watched_accounts()
        if not accounts:
            LOG.info("Watch fetch: no watched accounts")
            return

        job_id = await self._db.create_job(
            "watch", f"Watch fetch ({len(accounts)} account{'s' if len(accounts) != 1 else ''})"
        )
        cookie = cookies.available_cookie("twitter")
        if cookie is None:
            job = await self._db.finish_job(
                job_id, "failed", "Twitter cookies required — upload them in Settings"
            )
            self._publish_job(job)
            return

        total_new = 0
        failures = 0
        for account in accounts:
            try:
                total_new += await self._fetch_account(account, cookie)
            except Exception as exc:
                failures += 1
                write_failure_detail(
                    f"watch fetch @{account['handle']}",
                    exc=exc,
                    account=account["handle"],
                )

        await self._prune()
        status = "success" if failures == 0 else ("failed" if total_new == 0 else "partial")
        detail = f"{total_new} new item{'s' if total_new != 1 else ''}"
        if failures:
            detail += f", {failures} account{'s' if failures != 1 else ''} failed"
        job = await self._db.finish_job(job_id, status, detail)
        self._publish_job(job)
        self._events.publish("digest")

    def _publish_job(self, job: dict) -> None:
        self._events.publish("job", json.dumps({
            "kind": job["kind"], "label": job["label"],
            "status": job["status"], "detail": job["detail"],
        }))

    async def _fetch_account(self, account: dict, cookie: Path) -> int:
        handle = account["handle"]
        url = f"https://x.com/{handle}/media"
        cmd = [
            find_tool("gallery-dl"), "-j", "--cookies", str(cookie),
            "--range", f"1-{FETCH_RANGE}", url,
        ]
        LOG.info(
            "Running: gallery-dl -j --cookies <redacted cookie file> --range 1-%s %s",
            FETCH_RANGE, url,
        )
        proc = await asyncio.to_thread(
            subprocess.run, cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE
        )
        if proc.returncode != 0:
            raise RuntimeError(
                f"gallery-dl exited {proc.returncode} for @{handle}: "
                f"{proc.stderr.decode('utf-8', errors='replace')[-800:]}"
            )

        items = parse_timeline(proc.stdout.decode("utf-8", errors="replace"))
        last_seen = int(account["last_tweet_id"] or 0)
        new_items = [i for i in items if int(i.tweet_id) > last_seen]
        today = time.strftime("%Y-%m-%d")

        added = 0
        for item in new_items:
            thumb_path = ""
            if item.thumb_source:
                thumb_path = await self._cache_thumb(item)
            if await self._db.add_digest_item(
                handle=handle,
                tweet_id=item.tweet_id,
                idx=item.idx,
                kind=item.kind,
                thumb_path=thumb_path,
                preview_url=item.preview_url,
                tweet_url=f"https://x.com/{handle}/status/{item.tweet_id}",
                fetched_date=today,
            ):
                added += 1

        if new_items:
            newest = max(int(i.tweet_id) for i in new_items)
            await self._db.set_last_tweet(handle, str(max(newest, last_seen)))
        LOG.info("Watch fetch @%s: %d new digest items", handle, added)
        return added

    async def _cache_thumb(self, item: TimelineMedia) -> str:
        """Store the small preview locally; digest tiles never hotlink."""
        name = f"{item.tweet_id}_{item.idx}.jpg"
        path = settings.thumbs_dir / name
        if path.exists():
            return name
        try:
            resp = await self._limiter.run(self._client.get, item.thumb_source)
            resp.raise_for_status()
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(resp.content)
            return name
        except Exception:
            LOG.warning("Thumbnail cache failed for %s", item.thumb_source, exc_info=True)
            return ""

    async def _prune(self) -> None:
        cutoff = (datetime.now() - timedelta(days=settings.thumb_retention_days)).strftime("%Y-%m-%d")
        thumb_names = await self._db.prune_digest(cutoff)
        for name in thumb_names:
            (settings.thumbs_dir / name).unlink(missing_ok=True)
