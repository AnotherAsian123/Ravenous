"""Sorter: organise loose Twitter media into /downloads/<account>/ folders.

Identification strategies run in order; the first that names an account
wins. Kept as a simple list so future strategies (the planned ML face
sorter) slot in without rework:

  1. sidecar  — read the ``<name>.json`` written at download time
  2. filename — parse a tweet ID from known filename patterns and
                re-resolve the post to learn the author

Always plan first (dry run), then apply the plan; apply skips anything
whose destination already exists.
"""

import json
import logging
import re
import shutil
from dataclasses import dataclass
from pathlib import Path

from .config import settings
from .logging_setup import write_failure_detail
from .resolver import ResolverError

LOG = logging.getLogger("ravenous.sorter")

MEDIA_EXTS = {".jpg", ".jpeg", ".png", ".webp", ".gif", ".mp4", ".mkv", ".webm", ".mov", ".m4v"}

# tweet IDs are long integers; require 8+ digits to avoid random numbers
_ID_PATTERNS = (
    re.compile(r"^(\d{8,20})_\d+$"),          # {tweet_id}_{n}   (our default)
    re.compile(r"^(\d{8,20})$"),              # bare id
    re.compile(r"[^\d](\d{15,20})_\d+$"),     # {account}_{tweet_id}_{n} etc.
)


@dataclass
class PlannedMove:
    source: str  # relative to the scanned folder
    dest_account: str  # empty when skipped
    reason: str  # 'sidecar' | 'resolved' | explanation of the skip

    @property
    def ok(self) -> bool:
        return bool(self.dest_account)


def _sidecar_account(path: Path) -> str | None:
    sidecar = path.with_suffix(".json")
    if not sidecar.exists():
        return None
    try:
        data = json.loads(sidecar.read_text(encoding="utf-8"))
    except (ValueError, OSError):
        return None
    handle = (data.get("author") or {}).get("handle", "")
    return handle or None


def _filename_tweet_id(path: Path) -> str | None:
    stem = path.stem
    for pattern in _ID_PATTERNS:
        match = pattern.search(stem)
        if match:
            return match.group(1)
    return None


class Sorter:
    def __init__(self, resolver, limiter):
        self._resolver = resolver
        self._limiter = limiter

    async def plan(self, folder: str) -> list[PlannedMove]:
        base = settings.downloads_dir.resolve()
        root = (base / folder).resolve() if folder.strip() else base
        if root != base and base not in root.parents:
            raise ValueError("folder escapes the downloads folder")
        if not root.is_dir():
            raise ValueError("that folder does not exist")

        moves: list[PlannedMove] = []
        resolved_cache: dict[str, str] = {}
        for path in sorted(root.iterdir()):
            if not path.is_file() or path.suffix.lower() not in MEDIA_EXTS:
                continue

            account = _sidecar_account(path)
            if account:
                moves.append(PlannedMove(path.name, account, "sidecar"))
                continue

            tweet_id = _filename_tweet_id(path)
            if tweet_id is None:
                moves.append(PlannedMove(path.name, "", "no sidecar and no tweet id in the filename"))
                continue
            if tweet_id in resolved_cache:
                account = resolved_cache[tweet_id]
                moves.append(
                    PlannedMove(path.name, account, "resolved")
                    if account else PlannedMove(path.name, "", "post could not be resolved")
                )
                continue
            try:
                post = await self._limiter.run(self._resolver.resolve, tweet_id)
                resolved_cache[tweet_id] = post.author_handle
                moves.append(PlannedMove(path.name, post.author_handle, "resolved"))
            except ResolverError as exc:
                resolved_cache[tweet_id] = ""
                moves.append(PlannedMove(path.name, "", f"post could not be resolved ({exc})"))
        return moves

    async def apply(self, folder: str, moves: list[PlannedMove]) -> tuple[int, int]:
        """Execute a plan. Returns (moved, skipped)."""
        base = settings.downloads_dir.resolve()
        root = (base / folder).resolve() if folder.strip() else base
        moved = skipped = 0
        for move in moves:
            if not move.ok:
                skipped += 1
                continue
            source = root / move.source
            dest_dir = base / move.dest_account
            dest = dest_dir / move.source
            try:
                if not source.exists():
                    skipped += 1
                    continue
                if dest.exists() or dest_dir.resolve() == root:
                    skipped += 1
                    continue
                dest_dir.mkdir(parents=True, exist_ok=True)
                shutil.move(str(source), str(dest))
                sidecar = source.with_suffix(".json")
                if sidecar.exists() and not dest.with_suffix(".json").exists():
                    shutil.move(str(sidecar), str(dest.with_suffix(".json")))
                moved += 1
                LOG.info("Sorted %s -> %s", source, dest)
            except OSError as exc:
                skipped += 1
                write_failure_detail(f"sort {move.source}", exc=exc)
        return moved, skipped
