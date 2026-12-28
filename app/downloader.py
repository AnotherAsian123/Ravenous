"""Download path: originals via httpx (videos fall back to yt-dlp), sidecar JSON,
dual-logged failures."""

import asyncio
import json
import logging
import re
from datetime import datetime, timezone
from pathlib import Path

import httpx

from . import cookies, direct_video, videos
from .config import settings
from .db import Database
from .events import Broadcaster
from .logging_setup import summarise_error, write_failure_detail
from .ratelimit import RateLimiter, raise_for_upstream

LOG = logging.getLogger("ravenous.downloader")

_UNSAFE = re.compile(r'[<>:"/\\|?*\x00-\x1f]')


def render_filename(pattern: str, *, tweet_id: str, n: int, ext: str,
                    account: str, timestamp: int) -> str:
    date = (
        datetime.fromtimestamp(timestamp, tz=timezone.utc).strftime("%Y%m%d")
        if timestamp else "unknown"
    )
    name = pattern.format(tweet_id=tweet_id, n=n, ext=ext, account=account, date=date)
    return _UNSAFE.sub("_", name)


def resolve_dest(dest: str | None, account: str) -> Path:
    """Destination folder; custom choices may never escape /downloads."""
    base = settings.downloads_dir.resolve()
    if dest and dest.strip():
        target = (base / dest.strip()).resolve()
        if target != base and base not in target.parents:
            raise ValueError("destination escapes the downloads folder")
        return target
    return base / _UNSAFE.sub("_", account)


def _load_raw(raw_json: str) -> dict:
    try:
        return json.loads(raw_json or "{}")
    except ValueError:
        return {}


class Downloader:
    def __init__(self, db: Database, limiter: RateLimiter, broadcaster: Broadcaster):
        self._db = db
        self._limiter = limiter
        self._events = broadcaster
        self._tasks: set[asyncio.Task] = set()
        self._client = httpx.AsyncClient(
            timeout=120,
            follow_redirects=True,
            headers={"User-Agent": "Ravenous (self-hosted media downloader)"},
        )

    async def aclose(self) -> None:
        for task in list(self._tasks):
            task.cancel()
        if self._tasks:
            await asyncio.gather(*list(self._tasks), return_exceptions=True)
        await self._client.aclose()

    async def wait_idle(self) -> None:
        while self._tasks:
            await asyncio.gather(*list(self._tasks), return_exceptions=True)

    async def start_batch(self, dest: str | None = None,
                          kinds: tuple[str, ...] = ("photo", "video", "gif")) -> int:
        """Queue every pending/failed item of the given kinds. Returns count."""
        items = await self._db.pending_media(kinds)
        if not items:
            return 0
        for item in items:
            await self._db.set_media_status(item["id"], "downloading")
        self._events.publish("queue")
        job_id = await self._db.create_job(
            "download", f"Batch download ({len(items)} item{'s' if len(items) != 1 else ''})"
        )
        item_tasks = []
        for item in items:
            task = asyncio.create_task(self._download_item(item, dest))
            self._tasks.add(task)
            task.add_done_callback(self._tasks.discard)
            item_tasks.append(task)
        supervisor = asyncio.create_task(
            self._finish_batch(job_id, [i["id"] for i in items], item_tasks)
        )
        self._tasks.add(supervisor)
        supervisor.add_done_callback(self._tasks.discard)
        return len(items)

    async def _finish_batch(self, job_id: int, media_ids: list[int],
                            item_tasks: list[asyncio.Task]) -> None:
        await asyncio.gather(*item_tasks, return_exceptions=True)
        done, failed = await self._db.batch_outcome(media_ids)
        if failed == 0:
            status = "success"
        elif done == 0:
            status = "failed"
        else:
            status = "partial"
        detail = f"{done} downloaded" + (f", {failed} failed" if failed else "")
        job = await self._db.finish_job(job_id, status, detail)
        self._events.publish("job", json.dumps({
            "kind": job["kind"],
            "label": job["label"],
            "status": job["status"],
            "detail": job["detail"],
        }))

    async def _download_item(self, item: dict, dest: str | None) -> None:
        label = f"{item['tweet_id']}_{item['idx']}.{item['ext']}"
        try:
            folder = resolve_dest(dest, item["author_handle"])
            folder.mkdir(parents=True, exist_ok=True)
            if item["kind"] == "photo":
                filename = render_filename(
                    settings.filename_pattern,
                    tweet_id=item["tweet_id"],
                    n=item["idx"],
                    ext=item["ext"],
                    account=item["author_handle"],
                    timestamp=item["created_timestamp"],
                )
                path = folder / filename
                await self._limiter.run(self._fetch, item["url"], path)
            else:
                path = await self._download_video(item, folder)
            raw_json = await self._db.post_raw(item["tweet_id"])
            self._write_sidecar(path, item, raw_json)
            await self._db.set_media_done(item["id"], str(path))
            LOG.info("Downloaded %s -> %s", item["url"], path)
        except videos.VideoDownloadError as exc:
            summary = summarise_error(f"Downloading video {label}", exc)
            write_failure_detail(
                f"video download {label}",
                exc=exc,
                tweet_url=item.get("post_url", ""),
                media_url=item["url"],
                account=item.get("author_handle", ""),
                command=exc.command,
                exit_code=exc.exit_code,
                output=exc.output,
            )
            await self._db.set_media_failed(item["id"], summary)
        except Exception as exc:
            summary = summarise_error(f"Downloading {label}", exc)
            write_failure_detail(
                f"media download {label}",
                exc=exc,
                tweet_url=item.get("post_url", ""),
                media_url=item["url"],
                account=item.get("author_handle", ""),
            )
            await self._db.set_media_failed(item["id"], summary)
        finally:
            self._events.publish("queue")

    async def _download_video(self, item: dict, folder: Path) -> Path:
        """Videos and gifs: X's own MP4 if we know it, else the fixed yt-dlp
        command framework."""
        stem_name = render_filename(
            settings.filename_pattern,
            tweet_id=item["tweet_id"],
            n=item["idx"],
            ext="__EXT__",
            account=item["author_handle"],
            timestamp=item["created_timestamp"],
        )
        stem = stem_name.removesuffix(".__EXT__").replace("__EXT__", "")
        source = direct_video.find_source(
            item["url"], _load_raw(await self._db.post_raw(item["tweet_id"]))
        )
        if source:
            path = folder / f"{stem}.mp4"
            try:
                await self._limiter.run(
                    direct_video.download, self._client, source, item, path
                )
                return path
            except Exception:
                LOG.warning("Direct download of %s failed, trying yt-dlp instead",
                            source.url, exc_info=True)
        async with self._limiter.slot():  # yt-dlp paces itself (-t sleep)
            return await videos.download_video(
                item["post_url"],
                folder,
                stem,
                cookies.available_cookie("twitter"),
                video_number=item.get("video_number") or 1,
            )

    async def _fetch(self, url: str, path: Path) -> None:
        tmp = path.with_name(path.name + ".part")
        try:
            async with self._client.stream("GET", url) as resp:
                raise_for_upstream(resp)
                with open(tmp, "wb") as f:
                    async for chunk in resp.aiter_bytes(1 << 16):
                        f.write(chunk)
            tmp.replace(path)
        finally:
            tmp.unlink(missing_ok=True)

    def _write_sidecar(self, media_path: Path, item: dict, raw_json: str) -> None:
        """Full metadata next to the file; the DB keeps the same, searchable."""
        raw = _load_raw(raw_json)
        sidecar = {
            "tweet_id": item["tweet_id"],
            "tweet_url": item.get("post_url", ""),
            "text": item.get("text", ""),
            "author": {
                "handle": item.get("author_handle", ""),
                "name": item.get("author_name", ""),
            },
            "created_at": item.get("created_at", ""),
            "created_timestamp": item.get("created_timestamp", 0),
            "downloaded_at": datetime.now(tz=timezone.utc).isoformat(),
            "media": {
                "index": item["idx"],
                "kind": item["kind"],
                "source_url": item["url"],
                "width": item["width"],
                "height": item["height"],
            },
            "raw": raw,
        }
        media_path.with_suffix(".json").write_text(
            json.dumps(sidecar, ensure_ascii=False, indent=2), encoding="utf-8"
        )
