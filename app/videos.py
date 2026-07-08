"""Video downloads through yt-dlp, using the fixed command framework:

    yt-dlp --embed-metadata --embed-thumbnail --abort-on-error \
           -f "bv+ba/b" -t sleep --sub-lang en --embed-subs \
           --cookies <cookie file> <link>

Run as a subprocess so the exact command is logged verbatim (cookie path
redacted). ``-I`` selects the n-th video for multi-video posts and ``-o``
carries the FILENAME_PATTERN; both are required plumbing around the fixed
framework, not changes to it.
"""

import asyncio
import logging
import shutil
import subprocess
import sys
from pathlib import Path

LOG = logging.getLogger("ravenous.videos")


def find_tool(name: str) -> str:
    """Prefer the copy installed beside the running Python (venv/system pip)."""
    sibling = shutil.which(name, path=str(Path(sys.executable).parent))
    return sibling or shutil.which(name) or name

FIXED_ARGS = [
    "--embed-metadata",
    "--embed-thumbnail",
    "--abort-on-error",
    "-f", "bv+ba/b",
    "-t", "sleep",
    "--sub-lang", "en",
    "--embed-subs",
]

VIDEO_EXTS = (".mp4", ".mkv", ".webm", ".mov", ".m4v")


class VideoDownloadError(Exception):
    def __init__(self, message: str, command: str = "", exit_code: int | None = None,
                 output: str = ""):
        super().__init__(message)
        self.command = command
        self.exit_code = exit_code
        self.output = output


def build_command(link: str, output_template: str, cookie_file: Path | None,
                  video_number: int = 1) -> list[str]:
    cmd = [find_tool("yt-dlp"), *FIXED_ARGS]
    if cookie_file is not None:
        cmd += ["--cookies", str(cookie_file)]
    cmd += ["-I", str(video_number), "-o", output_template, link]
    return cmd


def redact_command(cmd: list[str]) -> str:
    """The exact command for the logs, cookie path hidden."""
    redacted = list(cmd)
    for i, arg in enumerate(redacted):
        if arg == "--cookies" and i + 1 < len(redacted):
            redacted[i + 1] = "<redacted cookie file>"
    return " ".join(redacted)


async def download_video(link: str, dest_dir: Path, stem: str,
                         cookie_file: Path | None, video_number: int = 1) -> Path:
    """Download one video; returns the final file path."""
    dest_dir.mkdir(parents=True, exist_ok=True)
    template = str(dest_dir / f"{stem}.%(ext)s")
    cmd = build_command(link, template, cookie_file, video_number)
    printable = redact_command(cmd)
    LOG.info("Running: %s", printable)

    # subprocess.run in a thread: asyncio subprocesses are unavailable on
    # Windows selector event loops, and this must work in local dev too.
    proc = await asyncio.to_thread(
        subprocess.run, cmd,
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
    )
    output = proc.stdout.decode("utf-8", errors="replace")
    LOG.debug("yt-dlp output for %s:\n%s", link, output)

    if proc.returncode != 0:
        raise VideoDownloadError(
            f"yt-dlp exited with code {proc.returncode}",
            command=printable,
            exit_code=proc.returncode,
            output=output,
        )

    for candidate in sorted(dest_dir.glob(f"{stem}.*")):
        if candidate.suffix.lower() in VIDEO_EXTS:
            return candidate
    raise VideoDownloadError(
        "yt-dlp reported success but no video file was found",
        command=printable,
        exit_code=proc.returncode,
        output=output,
    )
