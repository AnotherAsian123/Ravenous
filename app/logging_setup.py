"""Dual logging, per project convention.

Every failure is reported in two variations, produced together at the point
of failure:

  1. Frontend (summarised): short, friendly, actionable, ending with a pointer
     to the log file. Returned by ``summarise_error`` and shown as a toast.
  2. Backend (maximally detailed): full traceback, exact command run (secrets
     redacted), exit codes, complete tool output — written to
     ``CONFIG_DIR/logs/ravenous.log`` and, for download failures,
     ``CONFIG_DIR/logs/failed_downloads.log``.
"""

import logging
import logging.handlers
import traceback
from pathlib import Path

LOG = logging.getLogger("ravenous")
FAILED = logging.getLogger("ravenous.failed_downloads")

_LOG_FORMAT = "%(asctime)s %(levelname)-8s %(name)s: %(message)s"


def setup_logging(logs_dir: Path) -> None:
    logs_dir.mkdir(parents=True, exist_ok=True)

    root = logging.getLogger()
    root.setLevel(logging.DEBUG)

    console = logging.StreamHandler()
    console.setLevel(logging.INFO)
    console.setFormatter(logging.Formatter(_LOG_FORMAT))
    root.addHandler(console)

    detailed = logging.handlers.RotatingFileHandler(
        logs_dir / "ravenous.log", maxBytes=5_000_000, backupCount=5, encoding="utf-8"
    )
    detailed.setLevel(logging.DEBUG)
    detailed.setFormatter(logging.Formatter(_LOG_FORMAT))
    root.addHandler(detailed)

    failed = logging.handlers.RotatingFileHandler(
        logs_dir / "failed_downloads.log",
        maxBytes=5_000_000,
        backupCount=5,
        encoding="utf-8",
    )
    failed.setLevel(logging.INFO)
    failed.setFormatter(logging.Formatter(_LOG_FORMAT))
    FAILED.addHandler(failed)
    FAILED.propagate = True  # detail also lands in ravenous.log

    # Uvicorn's access log is useful in the detailed log but noisy on console.
    logging.getLogger("uvicorn.access").setLevel(logging.WARNING)

    # Library chatter caps: aiosqlite alone emits two DEBUG lines per SQL
    # operation (measured ~35ms + 250KB of log per 1000 ops), which floods the
    # rotating file and burns CPU/disk for zero diagnostic value. App loggers
    # ("ravenous.*") stay at DEBUG; failure detail is unaffected.
    for noisy in ("aiosqlite", "httpcore", "apscheduler", "watchfiles", "asyncio"):
        logging.getLogger(noisy).setLevel(logging.INFO)


def error_reason(exc: BaseException | str) -> str:
    """One short line saying what went wrong."""
    reason = str(exc).strip().splitlines()[0] if str(exc).strip() else exc.__class__.__name__
    if len(reason) > 120:
        reason = reason[:117] + "..."
    return reason


def summarise_error(action: str, exc: BaseException | str) -> str:
    """The frontend variation: short, friendly, no stack traces."""
    return f"{action} failed: {error_reason(exc)} — see the log file for full details."


def write_failure_detail(
    action: str,
    *,
    exc: BaseException | None = None,
    tweet_url: str = "",
    media_url: str = "",
    account: str = "",
    command: str = "",
    exit_code: int | None = None,
    output: str = "",
) -> None:
    """The backend variation: everything we know, to both log files."""
    lines = [f"FAILED: {action}"]
    if tweet_url:
        lines.append(f"  tweet:     {tweet_url}")
    if media_url:
        lines.append(f"  media:     {media_url}")
    if account:
        lines.append(f"  account:   {account}")
    if command:
        lines.append(f"  command:   {command}")
    if exit_code is not None:
        lines.append(f"  exit code: {exit_code}")
    if output:
        lines.append(f"  output:\n{output}")
    if exc is not None:
        tb = "".join(traceback.format_exception(exc))
        lines.append(f"  traceback:\n{tb}")
    FAILED.error("\n".join(lines))
