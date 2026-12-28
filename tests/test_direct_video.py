import json
import re
import shutil
import subprocess
from pathlib import Path

import httpx
import pytest

from app import direct_video, videos
from app.config import settings
from app.direct_video import DirectVideoError, VideoSource, english_track, find_source
from app.main import app
from app.ratelimit import RetryableUpstream
from app.resolver import MediaItem, ResolvedPost

from test_download import client, wait_for_batch  # noqa: F401  (client is a fixture)

FIXTURES = Path(__file__).parent / "fixtures"
HOST = "https://video.twimg.com"
MP4 = f"{HOST}/amplify_video/1/vid/avc1/1920x1080/top.mp4?tag=14"
PLAYLIST = f"{HOST}/amplify_video/1/pl/master.m3u8"
MASTER = (
    '#EXTM3U\n'
    '#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID="subs",NAME="en-US (auto-generated)",'
    'DEFAULT=NO,URI="/amplify_video/1/pl/s0/subs.m3u8",LANGUAGE="en-US"\n'
)
SUBS = "#EXTM3U\n#EXTINF:3,\n/subtitles/a.vtt\n#EXTINF:3,\n/subtitles/b.vtt\n#EXT-X-ENDLIST\n"
VTT_A = "WEBVTT\n\n00:00.100 --> 00:00.900\nfirst line\n"
VTT_B = "WEBVTT\r\n\r\n00:01.000 --> 00:01.900\r\nsecond line\r\n"
RAW = {"media": {"all": [{
    "type": "video", "url": MP4,
    "formats": [
        {"url": PLAYLIST, "container": "m3u8"},
        {"url": MP4.replace("top", "low"), "bitrate": 832000, "container": "mp4"},
        {"url": MP4, "bitrate": 10368000, "container": "mp4"},
    ],
}]}}
ITEM = {
    "author_name": "Someone", "text": "look at this https://t.co/abc",
    "created_timestamp": 1393815973, "post_url": "https://x.com/someone/status/55",
    "thumbnail_url": "https://pbs.twimg.com/amplify_video_thumb/1/img/t.jpg",
}


class FakeHost:
    """Stand-in for X's media hosts: serves ranges, can cut a transfer short."""

    def __init__(self, body: bytes, thumbnail: bytes = b""):
        self.body = body
        self.thumbnail = thumbnail
        self.thumbnail_sizes = ("orig", "")
        self.drops = 0  # how many transfers to cut half way
        self.video_status = 200
        self.ranges: list[tuple[int, int]] = []

    def __call__(self, request: httpx.Request) -> httpx.Response:
        path = request.url.path
        texts = {"/amplify_video/1/pl/master.m3u8": MASTER,
                 "/amplify_video/1/pl/s0/subs.m3u8": SUBS,
                 "/subtitles/a.vtt": VTT_A, "/subtitles/b.vtt": VTT_B}
        if path in texts:
            return httpx.Response(200, text=texts[path])
        if request.url.host == "pbs.twimg.com":
            wanted = request.url.params.get("name", "")
            if wanted not in self.thumbnail_sizes:
                return httpx.Response(404)
            return httpx.Response(200, content=self.thumbnail,
                                  headers={"content-type": "image/jpeg"})
        if self.video_status != 200:
            return httpx.Response(self.video_status)
        if request.method == "HEAD":
            return httpx.Response(200, headers={"content-length": str(len(self.body))})
        start, end = map(int, re.fullmatch(r"bytes=(\d+)-(\d+)",
                                           request.headers["range"]).groups())
        self.ranges.append((start, end))
        data = self.body[start:end + 1]
        if self.drops:
            self.drops -= 1

            async def cut():
                yield data[: len(data) // 2]
                raise httpx.ReadError("connection lost")

            return httpx.Response(206, content=cut())
        return httpx.Response(206, content=data)

    def client(self) -> httpx.AsyncClient:
        return httpx.AsyncClient(transport=httpx.MockTransport(self))


@pytest.fixture(autouse=True)
def no_waiting(monkeypatch):
    monkeypatch.setattr(direct_video, "RESUME_DELAY", 0)


# --- choosing the file -------------------------------------------------------


def test_source_is_the_best_mp4_with_its_playlist():
    raw = json.loads((FIXTURES / "fx_video_live.json").read_text(encoding="utf-8"))["tweet"]
    source = find_source(raw["media"]["all"][0]["url"], raw)
    assert "/1280x720/" in source.url
    assert ".m3u8" in source.playlist_url


def test_best_mp4_wins_even_if_the_resolver_suggests_a_smaller_one():
    low = MP4.replace("top", "low")
    raw = {"media": {"all": [{**RAW["media"]["all"][0], "url": low}]}}
    assert find_source(low, raw).url == MP4


@pytest.mark.parametrize("raw", [
    {},
    {"source": "gallery-dl", "entries": 3},
    {"media": {"all": [{"type": "video", "url": "https://video.twimg.com/other.mp4"}]}},
])
def test_unknown_videos_are_left_to_ytdlp(raw):
    assert find_source(MP4, raw) is None


def test_streams_without_an_mp4_are_left_to_ytdlp():
    entry = {"type": "video", "url": PLAYLIST, "formats": [{"url": PLAYLIST}]}
    assert find_source(PLAYLIST, {"media": {"all": [entry]}}) is None


# --- captions ----------------------------------------------------------------


def track(language: str) -> str:
    return f'#EXT-X-MEDIA:TYPE=SUBTITLES,NAME="a, b",URI="/{language}.m3u8",LANGUAGE="{language}"'


@pytest.mark.parametrize("languages, expected", [
    (["en-US"], "/en-US.m3u8"),
    (["en-GB", "en"], "/en.m3u8"),
    (["ja", "en-GB"], "/en-GB.m3u8"),
    (["ja", "enm"], ""),
    ([], ""),
])
def test_english_caption_track(languages, expected):
    assert english_track("\n".join(["#EXTM3U", *map(track, languages)])) == expected


async def test_caption_segments_become_one_document():
    async with FakeHost(b"").client() as c:
        captions = await direct_video.fetch_captions(c, PLAYLIST)
    assert captions.count("WEBVTT") == 1
    assert captions.index("first line") < captions.index("second line")


# --- fetching ----------------------------------------------------------------


@pytest.mark.parametrize("parallel_from", [10**9, 1])
async def test_dropped_connections_resume_where_they_stopped(tmp_path, monkeypatch, parallel_from):
    monkeypatch.setattr(direct_video, "PARALLEL_FROM", parallel_from)
    host = FakeHost(bytes(range(256)) * 40 + b"odd")
    host.drops = 3
    async with host.client() as c:
        await direct_video.fetch_file(c, MP4, len(host.body), tmp_path / "v")
    assert (tmp_path / "v").read_bytes() == host.body
    assert len(host.ranges) == 3 + (1 if parallel_from > 1 else direct_video.PARALLEL_PARTS)


async def test_a_transfer_that_never_progresses_gives_up(tmp_path):
    def handler(request):
        raise httpx.ConnectError("no route")

    async with httpx.AsyncClient(transport=httpx.MockTransport(handler)) as c:
        with pytest.raises(DirectVideoError, match="stalled at byte 0"):
            await direct_video.fetch_file(c, MP4, 10, tmp_path / "v")


async def test_being_throttled_is_reported_for_back_off(tmp_path):
    host = FakeHost(b"x" * 100)
    host.video_status = 429
    async with host.client() as c:
        with pytest.raises(RetryableUpstream):
            await direct_video.download(c, VideoSource(MP4), ITEM, tmp_path / "v.mp4")


async def test_failure_leaves_nothing_behind(tmp_path, monkeypatch):
    async def broken(cmd):
        raise DirectVideoError("ffmpeg exited with code 1")

    monkeypatch.setattr(direct_video, "_mux", broken)
    async with FakeHost(b"x" * 100).client() as c:
        with pytest.raises(DirectVideoError):
            await direct_video.download(c, VideoSource(MP4), ITEM, tmp_path / "v.mp4")
    assert list(tmp_path.iterdir()) == []


@pytest.mark.parametrize("sizes, expected", [
    (("orig", ""), b"poster"),
    (("",), b"poster"),
    ((), b""),
])
async def test_thumbnail_falls_back_to_the_plain_address(sizes, expected):
    host = FakeHost(b"", b"poster")
    host.thumbnail_sizes = sizes
    async with host.client() as c:
        assert await direct_video.fetch_thumbnail(c, ITEM["thumbnail_url"]) == expected


# --- the finished file -------------------------------------------------------


@pytest.mark.skipif(not (shutil.which("ffmpeg") and shutil.which("ffprobe")),
                    reason="needs ffmpeg")
async def test_finished_file_has_captions_thumbnail_and_metadata(tmp_path):
    def ffmpeg(*args):
        subprocess.run(["ffmpeg", "-v", "error", "-y", *args], check=True)

    ffmpeg("-f", "lavfi", "-i", "testsrc=s=64x64:d=2", "-f", "lavfi", "-i", "sine=d=2",
           "-shortest", str(tmp_path / "in.mp4"))
    ffmpeg("-f", "lavfi", "-i", "testsrc=s=64x64", "-frames:v", "1", str(tmp_path / "t.jpg"))
    host = FakeHost((tmp_path / "in.mp4").read_bytes(), (tmp_path / "t.jpg").read_bytes())
    out = tmp_path / "out" / "v.mp4"
    out.parent.mkdir()
    async with host.client() as c:
        await direct_video.download(c, VideoSource(MP4, PLAYLIST), ITEM, out)

    probe = json.loads(subprocess.run(
        ["ffprobe", "-v", "error", "-show_streams", "-show_format", "-of", "json", str(out)],
        capture_output=True, check=True).stdout)
    streams = probe["streams"]
    assert [s["codec_type"] for s in streams] == ["video", "audio", "subtitle", "video"]
    assert streams[2]["tags"]["language"] == "eng"
    assert streams[3]["disposition"]["attached_pic"] == 1
    tags = probe["format"]["tags"]
    assert tags["title"] == "Someone - look at this"
    assert tags["description"] == ITEM["text"]
    assert tags["comment"] == ITEM["post_url"]
    assert tags["date"] == "20140303"
    assert [p.name for p in out.parent.iterdir()] == ["v.mp4"]


# --- through the app ---------------------------------------------------------


def queue_video(client, monkeypatch, host: FakeHost, raw: dict = RAW) -> list[tuple]:  # noqa: F811
    """Queue one video post; returns the list yt-dlp calls get recorded in."""
    ytdlp_calls = []

    async def fake_ytdlp(link, dest_dir, stem, cookie_file, video_number=1):
        ytdlp_calls.append((link, stem, video_number))
        path = dest_dir / f"{stem}.mp4"
        path.write_bytes(b"from yt-dlp")
        return path

    async def fake_mux(cmd):
        shutil.copy(cmd[cmd.index("-i") + 1], cmd[-1])

    monkeypatch.setattr(videos, "download_video", fake_ytdlp)
    monkeypatch.setattr(direct_video, "_mux", fake_mux)
    app.state.downloader._client = host.client()
    client.fake.posts["55"] = ResolvedPost(
        tweet_id="55", url="https://x.com/someone/status/55", author_handle="someone",
        author_name="Someone", author_id="1", text="look", created_at="",
        created_timestamp=0, possibly_sensitive=False, raw=raw,
        media=(MediaItem(kind="video", url=MP4, ext="mp4", index=1, thumbnail_url=""),),
    )
    client.post("/api/ingest", data={"text": "https://x.com/someone/status/55"})
    client.post("/api/download", data={"dest": ""})
    wait_for_batch(client)
    return ytdlp_calls


def saved_video() -> bytes:
    folder = settings.downloads_dir / "someone"
    assert sorted(p.name for p in folder.iterdir()) == ["55_1.json", "55_1.mp4"]
    return (folder / "55_1.mp4").read_bytes()


def test_video_is_fetched_directly(client, monkeypatch):  # noqa: F811
    host = FakeHost(b"the real mp4")
    assert queue_video(client, monkeypatch, host) == []
    assert saved_video() == b"the real mp4"


def test_ytdlp_takes_over_when_the_saved_address_is_gone(client, monkeypatch, caplog):  # noqa: F811
    host = FakeHost(b"")
    host.video_status = 404
    calls = queue_video(client, monkeypatch, host)
    assert calls == [("https://x.com/someone/status/55", "55_1", 1)]
    assert saved_video() == b"from yt-dlp"
    assert "trying yt-dlp instead" in caplog.text


def test_posts_resolved_with_cookies_go_straight_to_ytdlp(client, monkeypatch):  # noqa: F811
    host = FakeHost(b"unused")
    calls = queue_video(client, monkeypatch, host, raw={"source": "gallery-dl", "entries": 1})
    assert len(calls) == 1
    assert host.ranges == []
