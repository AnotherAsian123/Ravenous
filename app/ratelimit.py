"""Polite upstream access: bounded concurrency, jittered spacing, backoff.

FxTwitter and X both throttle aggressive clients; the defaults here
(MAX_CONCURRENT=2, >=0.5s jittered spacing, 1s/4s/16s backoff honouring
Retry-After) keep a self-hosted instance well under the radar.
"""

import asyncio
import random
import time
from contextlib import asynccontextmanager

import httpx


class RetryableUpstream(Exception):
    """Raise from a call to signal 429/5xx; retry_after in seconds if known."""

    def __init__(self, message: str, retry_after: float | None = None):
        super().__init__(message)
        self.retry_after = retry_after


def raise_for_upstream(resp: httpx.Response) -> None:
    """429/5xx become RetryableUpstream; any other error status raises as usual."""
    if resp.status_code == 429 or resp.status_code >= 500:
        retry_after = resp.headers.get("retry-after")
        raise RetryableUpstream(
            f"HTTP {resp.status_code} from {resp.request.url.host}",
            retry_after=float(retry_after) if retry_after else None,
        )
    resp.raise_for_status()


class RateLimiter:
    def __init__(self, max_concurrent: int = 2, min_interval: float = 0.5):
        self._sem = asyncio.Semaphore(max_concurrent)
        self._min_interval = min_interval
        self._last = 0.0
        self._pace_lock = asyncio.Lock()

    async def _pace(self) -> None:
        async with self._pace_lock:
            jittered = self._min_interval * (1.0 + random.random() * 0.5)
            wait = self._last + jittered - time.monotonic()
            if wait > 0:
                await asyncio.sleep(wait)
            self._last = time.monotonic()

    @asynccontextmanager
    async def slot(self):
        """A bare concurrency slot, for tools that pace themselves (yt-dlp)."""
        async with self._sem:
            yield

    async def run(self, fn, *args, attempts: int = 4, **kwargs):
        """Run ``await fn(...)`` under the limiter.

        Retries on RetryableUpstream with exponential backoff (1s, 4s, 16s),
        preferring the server's Retry-After when provided. The last attempt
        re-raises.
        """
        async with self._sem:
            for attempt in range(attempts):
                await self._pace()
                try:
                    return await fn(*args, **kwargs)
                except RetryableUpstream as exc:
                    if attempt == attempts - 1:
                        raise
                    delay = exc.retry_after or (4.0 ** attempt)
                    await asyncio.sleep(delay * (1.0 + random.random() * 0.25))
