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
"""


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
        cur = await self._db.execute(
            f"""SELECT m.*, p.author_handle, p.author_name, p.text, p.created_at,
                       p.created_timestamp, p.url AS post_url, p.raw_json,
                       (SELECT COUNT(*) FROM media_items v
                        WHERE v.tweet_id = m.tweet_id AND v.kind != 'photo'
                          AND v.idx <= m.idx) AS video_number
                FROM media_items m JOIN posts p ON p.tweet_id = m.tweet_id
                WHERE m.status IN ('pending', 'failed') AND m.kind IN ({marks})
                ORDER BY p.added_at, m.idx""",
            kinds,
        )
        return [dict(r) for r in await cur.fetchall()]

    async def set_media_status(self, media_id: int, status: str) -> None:
        await self._db.execute(
            "UPDATE media_items SET status = ? WHERE id = ?", (status, media_id)
        )
        await self._db.commit()

    async def set_media_done(self, media_id: int, dest_path: str) -> None:
        await self._db.execute(
            """UPDATE media_items SET status = 'done', dest_path = ?,
               error_summary = '', finished_at = datetime('now') WHERE id = ?""",
            (dest_path, media_id),
        )
        await self._db.commit()

    async def set_media_failed(self, media_id: int, summary: str) -> None:
        await self._db.execute(
            """UPDATE media_items SET status = 'failed', error_summary = ?,
               finished_at = datetime('now') WHERE id = ?""",
            (summary, media_id),
        )
        await self._db.commit()

    async def queue(self) -> list[dict]:
        """Posts newest-first, each with its media items in post order."""
        cur = await self._db.execute(
            "SELECT * FROM posts ORDER BY added_at DESC, tweet_id DESC"
        )
        posts = [dict(r) for r in await cur.fetchall()]
        for post in posts:
            cur = await self._db.execute(
                "SELECT * FROM media_items WHERE tweet_id = ? ORDER BY idx",
                (post["tweet_id"],),
            )
            post["media"] = [dict(r) for r in await cur.fetchall()]
        return posts
