"""SQLite persistence (single file in CONFIG_DIR, survives restarts)."""

import json
from pathlib import Path

import aiosqlite

from .resolver import MediaItem, ResolvedPost

SCHEMA = """
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS posts (
    tweet_id TEXT PRIMARY KEY,
    url TEXT NOT NULL,
    author_handle TEXT NOT NULL,
    author_name TEXT NOT NULL DEFAULT '',
    text TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL DEFAULT '',
    created_timestamp INTEGER NOT NULL DEFAULT 0,
    possibly_sensitive INTEGER NOT NULL DEFAULT 0,
    reposted_by TEXT,
    raw_json TEXT NOT NULL DEFAULT '{}',
    added_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE IF NOT EXISTS media_items (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    tweet_id TEXT NOT NULL REFERENCES posts(tweet_id) ON DELETE CASCADE,
    idx INTEGER NOT NULL,
    kind TEXT NOT NULL,
    url TEXT NOT NULL,
    ext TEXT NOT NULL,
    thumbnail_url TEXT NOT NULL DEFAULT '',
    width INTEGER NOT NULL DEFAULT 0,
    height INTEGER NOT NULL DEFAULT 0,
    duration REAL NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'pending',
    dest_path TEXT NOT NULL DEFAULT '',
    error_summary TEXT NOT NULL DEFAULT '',
    finished_at TEXT,
    UNIQUE (tweet_id, idx)
);

CREATE TABLE IF NOT EXISTS watched_accounts (
    handle TEXT PRIMARY KEY,
    added_at TEXT NOT NULL DEFAULT (datetime('now')),
    last_tweet_id TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS digest_items (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    handle TEXT NOT NULL,
    tweet_id TEXT NOT NULL,
    idx INTEGER NOT NULL,
    kind TEXT NOT NULL,
    thumb_path TEXT NOT NULL DEFAULT '',
    preview_url TEXT NOT NULL DEFAULT '',
    tweet_url TEXT NOT NULL DEFAULT '',
    fetched_date TEXT NOT NULL,
    queued INTEGER NOT NULL DEFAULT 0,
    UNIQUE (tweet_id, idx)
);

CREATE TABLE IF NOT EXISTS jobs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL,
    label TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'running',
    detail TEXT NOT NULL DEFAULT '',
    started_at TEXT NOT NULL DEFAULT (datetime('now')),
    finished_at TEXT,
    seen INTEGER NOT NULL DEFAULT 0
);
"""

JOBS_CAP = 500

# media_items.status: pending -> downloading -> done | failed, or "skipped"
# when the user removes that one item from the queue. Skipped rows are kept,
# not deleted: yt-dlp's -I number is counted from a post's rows (see
# pending_media), so a missing one would make later videos fetch the wrong clip.


class Database:
    def __init__(self, path: Path):
        self._path = str(path)
        self._db: aiosqlite.Connection | None = None

    async def connect(self) -> None:
        self._db = await aiosqlite.connect(self._path)
        self._db.row_factory = aiosqlite.Row
        await self._db.executescript(SCHEMA)
        await self._db.commit()

    async def close(self) -> None:
        if self._db is not None:
            await self._db.close()
            self._db = None

    # -- queue ---------------------------------------------------------------

    async def add_post(self, post: ResolvedPost) -> bool:
        """Store a resolved post and its media. False if already known."""
        cur = await self._db.execute(
            """INSERT OR IGNORE INTO posts
               (tweet_id, url, author_handle, author_name, text, created_at,
                created_timestamp, possibly_sensitive, reposted_by, raw_json)
               VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)""",
            (
                post.tweet_id,
                post.url,
                post.author_handle,
                post.author_name,
                post.text,
                post.created_at,
                post.created_timestamp,
                int(post.possibly_sensitive),
                post.reposted_by,
                json.dumps(post.raw, ensure_ascii=False),
            ),
        )
        if cur.rowcount == 0:
            return False
        await self._db.executemany(
            """INSERT INTO media_items
               (tweet_id, idx, kind, url, ext, thumbnail_url, width, height, duration)
               VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)""",
            [
                (post.tweet_id, m.index, m.kind, m.url, m.ext, m.thumbnail_url,
                 m.width, m.height, m.duration)
                for m in post.media
            ],
        )
        await self._db.commit()
        return True

    async def remove_post(self, tweet_id: str) -> None:
        await self._db.execute("DELETE FROM posts WHERE tweet_id = ?", (tweet_id,))
        await self._db.commit()

    async def skip_media(self, tweet_id: str, idx: int) -> bool:
        """Take one item out of the queue, leaving the rest of its post.

        False if it can no longer be removed (already downloading, downloaded
        or gone). Removing the last item left removes the post itself.
        """
        cur = await self._db.execute(
            """UPDATE media_items SET status = 'skipped', error_summary = '',
               finished_at = NULL
               WHERE tweet_id = ? AND idx = ? AND status IN ('pending', 'failed')""",
            (tweet_id, idx),
        )
        skipped = cur.rowcount > 0
        if skipped:
            await self._db.execute(
                """DELETE FROM posts WHERE tweet_id = ? AND NOT EXISTS
                   (SELECT 1 FROM media_items m
                    WHERE m.tweet_id = posts.tweet_id AND m.status != 'skipped')""",
                (tweet_id,),
            )
        await self._db.commit()
        return skipped

    async def restore_media(self, tweet_id: str) -> None:
        """Put a post's removed items back in the queue."""
        await self._db.execute(
            """UPDATE media_items SET status = 'pending'
               WHERE tweet_id = ? AND status = 'skipped'""",
            (tweet_id,),
        )
        await self._db.commit()

    async def get_post(self, tweet_id: str) -> dict | None:
        cur = await self._db.execute(
            "SELECT * FROM posts WHERE tweet_id = ?", (tweet_id,)
        )
        row = await cur.fetchone()
        return dict(row) if row else None

    # -- media status ---------------------------------------------------------

    async def pending_media(self, kinds: tuple[str, ...]) -> list[dict]:
        """Pending/failed media of the given kinds, with post context."""
        marks = ",".join("?" * len(kinds))
        # raw_json deliberately excluded: it would sit in memory inside every
        # queued task for the whole batch; the sidecar fetches it on demand
        cur = await self._db.execute(
            f"""SELECT m.*, p.author_handle, p.author_name, p.text, p.created_at,
                       p.created_timestamp, p.url AS post_url,
                       (SELECT COUNT(*) FROM media_items v
                        WHERE v.tweet_id = m.tweet_id AND v.kind != 'photo'
                          AND v.idx <= m.idx) AS video_number
                FROM media_items m JOIN posts p ON p.tweet_id = m.tweet_id
                WHERE m.status IN ('pending', 'failed') AND m.kind IN ({marks})
                ORDER BY p.added_at, m.idx""",
            kinds,
        )
        return [dict(r) for r in await cur.fetchall()]

    async def post_raw(self, tweet_id: str) -> str:
        cur = await self._db.execute(
            "SELECT raw_json FROM posts WHERE tweet_id = ?", (tweet_id,)
        )
        row = await cur.fetchone()
        return row["raw_json"] if row else "{}"

    async def claim_media(self, media_id: int) -> bool:
        """Mark one item as downloading. False if it left the queue meanwhile."""
        cur = await self._db.execute(
            """UPDATE media_items SET status = 'downloading'
               WHERE id = ? AND status IN ('pending', 'failed')""",
            (media_id,),
        )
        await self._db.commit()
        return cur.rowcount > 0

    async def set_media_done(self, media_id: int, dest_path: str) -> None:
        await self._db.execute(
            """UPDATE media_items SET status = 'done', dest_path = ?,
               error_summary = '',
               finished_at = strftime('%Y-%m-%d %H:%M:%f', 'now') WHERE id = ?""",
            (dest_path, media_id),
        )
        await self._db.commit()

    async def set_media_failed(self, media_id: int, summary: str) -> None:
        await self._db.execute(
            """UPDATE media_items SET status = 'failed', error_summary = ?,
               finished_at = strftime('%Y-%m-%d %H:%M:%f', 'now') WHERE id = ?""",
            (summary, media_id),
        )
        await self._db.commit()

    # posts columns for list views: raw_json (the full API payload, kilobytes
    # per row) is deliberately excluded — nothing in the UI renders it
    _LIST_COLS = (
        "tweet_id, url, author_handle, author_name, text, created_at, "
        "created_timestamp, possibly_sensitive, reposted_by, added_at"
    )

    async def _attach_media(self, posts: list[dict]) -> list[dict]:
        if not posts:
            return posts
        ids = [p["tweet_id"] for p in posts]
        marks = ",".join("?" * len(ids))
        cur = await self._db.execute(
            f"SELECT * FROM media_items WHERE tweet_id IN ({marks}) ORDER BY tweet_id, idx",
            ids,
        )
        by_post: dict[str, list[dict]] = {}
        for row in await cur.fetchall():
            by_post.setdefault(row["tweet_id"], []).append(dict(row))
        for post in posts:
            rows = by_post.get(post["tweet_id"], [])
            post["media"] = [m for m in rows if m["status"] != "skipped"]
            post["skipped"] = len(rows) - len(post["media"])
        return posts

    async def queue(self) -> list[dict]:
        """Posts with work left, newest-first.

        Fully-downloaded posts linger while a download batch is still
        running: the UI keeps them static mid-batch, then sweeps them into
        History in one animation when the batch's job completes.
        """
        cur = await self._db.execute(
            f"""SELECT {self._LIST_COLS} FROM posts WHERE
                 tweet_id IN
                   (SELECT DISTINCT tweet_id FROM media_items
                    WHERE status NOT IN ('done', 'skipped'))
                 OR tweet_id IN
                   (SELECT DISTINCT m.tweet_id FROM media_items m
                    WHERE m.status = 'done'
                      AND m.finished_at >= (SELECT MIN(started_at) FROM jobs
                                            WHERE kind = 'download'
                                              AND finished_at IS NULL))
               ORDER BY added_at DESC, tweet_id DESC"""
        )
        return await self._attach_media([dict(r) for r in await cur.fetchall()])

    async def history(self, search: str = "", limit: int = 60,
                      offset: int = 0) -> tuple[list[dict], bool]:
        """One page of posts with nothing left to download, latest first.

        Returns (posts, has_more). Paged because the library grows without
        bound — rendering it all on every refresh does not.
        """
        like = f"%{search.strip()}%"
        cols = ", ".join("p." + c.strip() for c in self._LIST_COLS.split(","))
        cur = await self._db.execute(
            f"""SELECT {cols}, (SELECT MAX(m.finished_at) FROM media_items m
                                WHERE m.tweet_id = p.tweet_id) AS downloaded_at
               FROM posts p
               WHERE NOT EXISTS (SELECT 1 FROM media_items m
                                 WHERE m.tweet_id = p.tweet_id
                                   AND m.status NOT IN ('done', 'skipped'))
                 AND EXISTS (SELECT 1 FROM media_items m
                             WHERE m.tweet_id = p.tweet_id AND m.status = 'done')
                 AND (? = '%%' OR p.author_handle LIKE ? OR p.author_name LIKE ?
                      OR p.text LIKE ? OR p.tweet_id LIKE ?)
               ORDER BY downloaded_at DESC, p.tweet_id DESC
               LIMIT ? OFFSET ?""",
            (like, like, like, like, like, limit + 1, offset),
        )
        rows = [dict(r) for r in await cur.fetchall()]
        has_more = len(rows) > limit
        return await self._attach_media(rows[:limit]), has_more

    async def post_state(self, tweet_id: str) -> dict | None:
        """For dedupe messages: is this post fully downloaded, and when?"""
        cur = await self._db.execute(
            """SELECT COUNT(*) AS total,
                      SUM(CASE WHEN status = 'done' THEN 1 ELSE 0 END) AS done,
                      MAX(finished_at) AS finished_at
               FROM media_items WHERE tweet_id = ? AND status != 'skipped'""",
            (tweet_id,),
        )
        row = await cur.fetchone()
        if row is None or row["total"] == 0:
            return None
        return {
            "all_done": row["done"] == row["total"],
            "finished_at": row["finished_at"] or "",
        }

    async def requeue_post(self, tweet_id: str) -> None:
        """Reset a post's media to pending (re-download from History).

        Items the user removed stay removed; the queue card can restore them.
        """
        await self._db.execute(
            """UPDATE media_items SET status = 'pending', error_summary = '',
               finished_at = NULL WHERE tweet_id = ? AND status != 'skipped'""",
            (tweet_id,),
        )
        await self._db.commit()

    # -- watch mode -------------------------------------------------------------

    async def watched_accounts(self) -> list[dict]:
        cur = await self._db.execute(
            "SELECT * FROM watched_accounts ORDER BY handle COLLATE NOCASE"
        )
        return [dict(r) for r in await cur.fetchall()]

    async def add_watch(self, handle: str) -> bool:
        cur = await self._db.execute(
            "INSERT OR IGNORE INTO watched_accounts (handle) VALUES (?)", (handle,)
        )
        await self._db.commit()
        return cur.rowcount > 0

    async def remove_watch(self, handle: str) -> None:
        await self._db.execute("DELETE FROM watched_accounts WHERE handle = ?", (handle,))
        await self._db.execute("DELETE FROM digest_items WHERE handle = ?", (handle,))
        await self._db.commit()

    async def set_last_tweet(self, handle: str, tweet_id: str) -> None:
        await self._db.execute(
            "UPDATE watched_accounts SET last_tweet_id = ? WHERE handle = ?",
            (tweet_id, handle),
        )
        await self._db.commit()

    async def add_digest_item(self, **fields) -> bool:
        cur = await self._db.execute(
            """INSERT OR IGNORE INTO digest_items
               (handle, tweet_id, idx, kind, thumb_path, preview_url, tweet_url, fetched_date)
               VALUES (:handle, :tweet_id, :idx, :kind, :thumb_path, :preview_url,
                       :tweet_url, :fetched_date)""",
            fields,
        )
        await self._db.commit()
        return cur.rowcount > 0

    async def digest(self) -> list[dict]:
        cur = await self._db.execute(
            """SELECT * FROM digest_items
               ORDER BY fetched_date DESC, handle COLLATE NOCASE, tweet_id DESC, idx"""
        )
        return [dict(r) for r in await cur.fetchall()]

    async def digest_tweet_ids(self, item_ids: list[int]) -> list[str]:
        marks = ",".join("?" * len(item_ids))
        cur = await self._db.execute(
            f"SELECT DISTINCT tweet_id FROM digest_items WHERE id IN ({marks})",
            item_ids,
        )
        return [r["tweet_id"] for r in await cur.fetchall()]

    async def mark_digest_queued(self, tweet_ids: list[str]) -> None:
        marks = ",".join("?" * len(tweet_ids))
        await self._db.execute(
            f"UPDATE digest_items SET queued = 1 WHERE tweet_id IN ({marks})",
            tweet_ids,
        )
        await self._db.commit()

    async def prune_digest(self, cutoff_date: str) -> list[str]:
        """Remove digest rows older than the cutoff; returns their thumb paths."""
        cur = await self._db.execute(
            "SELECT thumb_path FROM digest_items WHERE fetched_date < ? AND thumb_path != ''",
            (cutoff_date,),
        )
        paths = [r["thumb_path"] for r in await cur.fetchall()]
        await self._db.execute(
            "DELETE FROM digest_items WHERE fetched_date < ?", (cutoff_date,)
        )
        await self._db.commit()
        return paths

    # -- jobs / notifications --------------------------------------------------

    async def create_job(self, kind: str, label: str) -> int:
        # millisecond precision: the queue linger clause compares this against
        # media finished_at to scope lingering to the running batch only
        cur = await self._db.execute(
            """INSERT INTO jobs (kind, label, started_at)
               VALUES (?, ?, strftime('%Y-%m-%d %H:%M:%f', 'now'))""",
            (kind, label),
        )
        await self._db.commit()
        return cur.lastrowid

    async def finish_job(self, job_id: int, status: str, detail: str) -> dict:
        await self._db.execute(
            """UPDATE jobs SET status = ?, detail = ?, finished_at = datetime('now')
               WHERE id = ?""",
            (status, detail, job_id),
        )
        await self._db.execute(
            "DELETE FROM jobs WHERE id NOT IN (SELECT id FROM jobs ORDER BY id DESC LIMIT ?)",
            (JOBS_CAP,),
        )
        await self._db.commit()
        cur = await self._db.execute("SELECT * FROM jobs WHERE id = ?", (job_id,))
        return dict(await cur.fetchone())

    async def jobs(self, limit: int = 30) -> list[dict]:
        cur = await self._db.execute(
            "SELECT * FROM jobs WHERE finished_at IS NOT NULL ORDER BY id DESC LIMIT ?",
            (limit,),
        )
        return [dict(r) for r in await cur.fetchall()]

    async def unseen_jobs(self) -> int:
        cur = await self._db.execute(
            "SELECT COUNT(*) AS n FROM jobs WHERE finished_at IS NOT NULL AND seen = 0"
        )
        return (await cur.fetchone())["n"]

    async def mark_jobs_seen(self) -> None:
        await self._db.execute("UPDATE jobs SET seen = 1 WHERE finished_at IS NOT NULL")
        await self._db.commit()

    async def batch_outcome(self, media_ids: list[int]) -> tuple[int, int]:
        """(done, failed) counts for a finished batch."""
        marks = ",".join("?" * len(media_ids))
        cur = await self._db.execute(
            f"""SELECT SUM(CASE WHEN status = 'done' THEN 1 ELSE 0 END) AS done,
                       SUM(CASE WHEN status = 'failed' THEN 1 ELSE 0 END) AS failed
                FROM media_items WHERE id IN ({marks})""",
            media_ids,
        )
        row = await cur.fetchone()
        return int(row["done"] or 0), int(row["failed"] or 0)
