"""Direct video downloads: X's own MP4, without a second lookup by yt-dlp.

X keeps every video twice, as one MP4 and as the streamed (HLS) set yt-dlp
picks. Both hold the same encode, and FxEmbed already told us where the MP4
is, so it is fetched here. One ffmpeg pass then copies the streams untouched
and embeds what the yt-dlp framework embeds: metadata, thumbnail and English
captions, which exist only in the HLS playlist.

Whatever this module cannot do raises, and the downloader hands the item to
yt-dlp (see ``videos``).
"""

import asyncio
import logging
import re
import shutil
import subprocess
import tempfile
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from urllib.parse import urljoin, urlsplit

import httpx

from .ratelimit import RetryableUpstream, raise_for_upstream

LOG = logging.getLogger("ravenous.direct_video")

# Splitting a file speeds up large ones and slows down small ones
PARALLEL_FROM = 40_000_000
PARALLEL_PARTS = 4
# Dropped connections in a row, without a byte of progress, before giving up
MAX_STALLS = 4
RESUME_DELAY = 1.0  # seconds, doubled for each stall in a row

_ATTRIBUTE = re.compile(r'([A-Z0-9-]+)=("[^"]*"|[^,]*)')
_BLANK_LINE = re.compile(r"\r?\n\r?\n")


class DirectVideoError(Exception):
    pass


@dataclass(frozen=True)
class VideoSource:
    url: str
    playlist_url: str = ""  # HLS master playlist, the only home of captions


def _is_type(url: str, ext: str) -> bool:
    return urlsplit(url).path.lower().endswith(ext)


def find_source(url: str, raw: dict) -> VideoSource | None:
    """The best MP4 for a queued video, from the post's stored FxEmbed payload.

    None when there is nothing to fetch directly: posts that came through
    gallery-dl (private, age-restricted) carry no FxEmbed media block, and
    broadcasts have no MP4.
    """
    media = raw.get("media") or {}
    entries = media.get("all") or media.get("videos") or []
    entry = next((m for m in entries if m.get("url") == url), None)
    if entry is None:
        return None
    formats = [f for f in entry.get("formats") or [] if f.get("url")]
    mp4s = [f for f in formats if _is_type(f["url"], ".mp4")]
    best = max(mp4s, key=lambda f: f.get("bitrate") or 0)["url"] if mp4s else url
    if not _is_type(best, ".mp4"):
        return None
    playlist = next((f["url"] for f in formats if _is_type(f["url"], ".m3u8")), "")
    return VideoSource(best, playlist)


# --- fetching ----------------------------------------------------------------


async def _get(client: httpx.AsyncClient, url: str) -> httpx.Response:
    resp = await client.get(url)
    raise_for_upstream(resp)
    return resp


async def _fetch_part(client: httpx.AsyncClient, url: str, path: Path,
                      start: int, end: int) -> None:
    """Fetch bytes [start, end), resuming where a dropped connection left off."""
    pos, stalls = start, 0
    while pos < end:
        before, problem = pos, None
        try:
            async with client.stream(
                "GET", url,
                headers={"Range": f"bytes={pos}-{end - 1}", "Accept-Encoding": "identity"},
            ) as resp:
                raise_for_upstream(resp)
                if resp.status_code != 206:
                    raise DirectVideoError("the video host ignored the requested range")
                with open(path, "r+b") as f:
                    f.seek(pos)
                    async for chunk in resp.aiter_bytes(1 << 18):
                        f.write(chunk)
                        pos += len(chunk)
        except (httpx.TransportError, RetryableUpstream) as exc:
            problem = exc
        if pos >= end:
            break
        stalls = 0 if pos > before else stalls + 1
        if stalls >= MAX_STALLS:
            raise DirectVideoError(f"download stalled at byte {pos} of {end}") from problem
        LOG.debug("Connection for %s ended at byte %d of %d (%r); resuming",
                  url, pos, end, problem)
        retry_after = getattr(problem, "retry_after", None)
        await asyncio.sleep(retry_after or RESUME_DELAY * 2 ** stalls)
    if pos != end:
        raise DirectVideoError(f"received {pos - start} bytes, expected {end - start}")


async def fetch_file(client: httpx.AsyncClient, url: str, size: int, path: Path) -> None:
    parts = PARALLEL_PARTS if size >= PARALLEL_FROM else 1
    step = -(-size // parts)
    with open(path, "wb") as f:
        f.truncate(size)
    tasks = [
        asyncio.create_task(_fetch_part(client, url, path, start, min(start + step, size)))
        for start in range(0, size, step)
    ]
    try:
        await asyncio.gather(*tasks)
    finally:
        # one failed part must not leave the others writing to a deleted file
        for task in tasks:
            task.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)


async def _file_size(client: httpx.AsyncClient, url: str) -> int:
    resp = await client.head(url, headers={"Accept-Encoding": "identity"})
    raise_for_upstream(resp)
    size = int(resp.headers.get("content-length") or 0)
    if size <= 0:
        raise DirectVideoError("the video host did not say how large the file is")
    return size


def english_track(master: str) -> str:
    """URI of the English captions in an HLS master playlist, or ''.

    X labels them "en", "en-US" or "en-GB"; a plain "en" wins if both exist.
    """
    found = {}
    for line in master.splitlines():
        if not line.startswith("#EXT-X-MEDIA:"):
            continue
        attrs = {k: v.strip('"') for k, v in _ATTRIBUTE.findall(line)}
        language = attrs.get("LANGUAGE", "").lower()
        if attrs.get("TYPE") == "SUBTITLES" and re.fullmatch(r"en(-.+)?", language):
            found.setdefault(language, attrs.get("URI", ""))
    return found.get("en") or next(iter(found.values()), "")


async def fetch_captions(client: httpx.AsyncClient, playlist_url: str) -> str:
    """English captions as one WebVTT document, or '' when there are none."""
    if not playlist_url:
        return ""
    uri = english_track((await _get(client, playlist_url)).text)
    if not uri:
        return ""
    track_url = urljoin(playlist_url, uri)
    cues = []
    for line in (await _get(client, track_url)).text.splitlines():
        if line and not line.startswith("#"):
            segment = (await _get(client, urljoin(track_url, line))).content.decode("utf-8")
            _header, *body = _BLANK_LINE.split(segment, maxsplit=1)
            cues += [b.strip() for b in body if b.strip()]
    return "WEBVTT\n\n" + "\n\n".join(cues) + "\n" if cues else ""


async def fetch_thumbnail(client: httpx.AsyncClient, url: str) -> bytes:
    """The poster image, original size if X has it, or b'': a missing poster is
    no reason to give up on a good video."""
    if not url:
        return b""
    for candidate in (str(httpx.URL(url).copy_merge_params({"name": "orig"})), url):
        try:
            resp = await _get(client, candidate)
        except (httpx.HTTPError, RetryableUpstream) as exc:
            LOG.debug("Thumbnail %s could not be fetched: %r", candidate, exc)
            continue
        if resp.headers.get("content-type", "").startswith("image/"):
            return resp.content
    LOG.warning("No thumbnail embedded, %s could not be fetched", url)
    return b""


# --- finishing ---------------------------------------------------------------


def build_tags(item: dict) -> dict[str, str]:
    """The same fields yt-dlp's --embed-metadata writes."""
    text = item.get("text", "")
    title = re.sub(r"\s+", " ", re.sub(r"https?://\S+", "", text)).strip()
    if len(title) > 72:
        title = title[:69] + "..."
    timestamp = item.get("created_timestamp")
    tags = {
        "title": " - ".join(filter(None, [item.get("author_name", ""), title])),
        "date": datetime.fromtimestamp(timestamp, tz=timezone.utc).strftime("%Y%m%d")
        if timestamp else "",
        "description": text,
        "synopsis": text,
        "artist": item.get("author_name", ""),
        "comment": item.get("post_url", ""),
    }
    return {key: value for key, value in tags.items() if value}


def build_mux_command(video: Path, output: Path, tags: dict[str, str],
                      captions: Path | None, thumbnail: Path | None) -> list[str]:
    inputs = ["-i", str(video)]
    streams = ["-map", "0:v:0", "-map", "0:a?"]
    n = 1
    if captions:
        inputs += ["-i", str(captions)]
        streams += ["-map", str(n), "-c:s", "mov_text", "-metadata:s:s:0", "language=eng"]
        n += 1
    if thumbnail:
        inputs += ["-i", str(thumbnail)]
        streams += ["-map", str(n), "-disposition:v:1", "attached_pic"]
    metadata = [arg for key, value in tags.items() for arg in ("-metadata", f"{key}={value}")]
    return [
        shutil.which("ffmpeg") or "ffmpeg", "-nostdin", "-v", "error", "-y",
        *inputs, "-c", "copy", *streams, *metadata,
        "-movflags", "+faststart", "-f", "mp4", str(output),
    ]


async def _mux(cmd: list[str]) -> None:
    LOG.debug("Running: %s", cmd)
    # Thread + subprocess.run, as in videos.py: works on Windows loops too.
    proc = await asyncio.to_thread(
        subprocess.run, cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
    )
    if proc.returncode != 0:
        output = proc.stdout.decode("utf-8", errors="replace").strip()
        raise DirectVideoError(f"ffmpeg exited with code {proc.returncode}: {output}")


async def download(client: httpx.AsyncClient, source: VideoSource, item: dict,
                   path: Path) -> None:
    """Fetch one video to ``path``; nothing is left behind if it fails."""
    raw = path.with_name(path.name + ".part")
    finished = path.with_name(path.name + ".finished.part")
    # The small requests go first: if X is refusing us, it shows before the
    # big transfer starts, and the caller's back-off repeats only these.
    size, captions, thumbnail = await asyncio.gather(
        _file_size(client, source.url),
        fetch_captions(client, source.playlist_url),
        fetch_thumbnail(client, item.get("thumbnail_url", "")),
    )
    try:
        await fetch_file(client, source.url, size, raw)
        with tempfile.TemporaryDirectory(prefix="ravenous-") as tmp:
            captions_file = thumbnail_file = None
            if captions:
                captions_file = Path(tmp) / "captions.vtt"
                captions_file.write_text(captions, encoding="utf-8")
            if thumbnail:
                thumbnail_file = Path(tmp) / "thumbnail"  # ffmpeg goes by content
                thumbnail_file.write_bytes(thumbnail)
            await _mux(build_mux_command(
                raw, finished, build_tags(item), captions_file, thumbnail_file
            ))
        finished.replace(path)
    finally:
        raw.unlink(missing_ok=True)
        finished.unlink(missing_ok=True)
