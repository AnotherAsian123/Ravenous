"""Cookie manager, persisted in /config/cookies.

Ravenous only scrapes Twitter/X, so there is a single Twitter cookie slot.
Uploads are validated as Netscape-format and the cookie domains must belong
to Twitter/X — files from other sites (e.g. a YouTube export) are refused
with a message naming what they actually are.
"""

import os
import time
from dataclasses import dataclass
from pathlib import Path

from .config import settings


class CookieError(Exception):
    """User-facing validation failure; message is safe to show."""


SLOT_DOMAINS: dict[str, tuple[str, ...]] = {
    "twitter": ("twitter.com", "x.com"),
}

SLOT_LABELS = {"twitter": "Twitter / X"}

# Recognised for error messages only — never valid slots.
_DETECT_DOMAINS: dict[str, tuple[str, ...]] = {
    "twitter": ("twitter.com", "x.com"),
    "youtube": ("youtube.com", "google.com"),
}

_DETECT_LABELS = {"twitter": "Twitter / X", "youtube": "YouTube"}


@dataclass(frozen=True)
class CookieInfo:
    slot: str
    label: str
    present: bool
    uploaded_at: str = ""
    cookie_count: int = 0


def _domains_in(content: str) -> list[str]:
    """Cookie domains from a Netscape-format file; CookieError if malformed."""
    domains: list[str] = []
    for line in content.splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        fields = line.split("\t")
        if len(fields) != 7:
            raise CookieError(
                "that does not look like a Netscape-format cookies.txt export"
            )
        domains.append(fields[0].lstrip(".").lower())
    if not domains:
        raise CookieError("no cookies found in that file")
    return domains


def _detect_site(domains: list[str]) -> str | None:
    for site, site_domains in _DETECT_DOMAINS.items():
        for domain in domains:
            if any(domain == d or domain.endswith("." + d) for d in site_domains):
                return site
    return None


def cookie_path(slot: str) -> Path:
    if slot not in SLOT_DOMAINS:
        raise CookieError(f"unknown cookie slot {slot!r}")
    return settings.cookies_dir / f"{slot}.txt"


def available_cookie(slot: str) -> Path | None:
    path = cookie_path(slot)
    return path if path.exists() else None


def save_cookie(slot: str, content: str) -> CookieInfo:
    if slot not in SLOT_DOMAINS:
        raise CookieError(f"unknown cookie slot {slot!r}")
    domains = _domains_in(content)
    detected = _detect_site(domains)
    if detected != slot:
        detected_label = _DETECT_LABELS.get(detected, "an unrecognised site")
        raise CookieError(
            f"those cookies are for {detected_label}, not {SLOT_LABELS[slot]} — "
            f"export them from x.com while logged in"
        )
    path = cookie_path(slot)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")
    os.chmod(path, 0o600)
    return cookie_info(slot)


def delete_cookie(slot: str) -> None:
    cookie_path(slot).unlink(missing_ok=True)


def cookie_info(slot: str) -> CookieInfo:
    path = cookie_path(slot)
    if not path.exists():
        return CookieInfo(slot=slot, label=SLOT_LABELS[slot], present=False)
    try:
        count = len(_domains_in(path.read_text(encoding="utf-8")))
    except CookieError:
        count = 0
    uploaded = time.strftime("%Y-%m-%d %H:%M", time.localtime(path.stat().st_mtime))
    return CookieInfo(
        slot=slot,
        label=SLOT_LABELS[slot],
        present=True,
        uploaded_at=uploaded,
        cookie_count=count,
    )


def all_cookie_info() -> list[CookieInfo]:
    return [cookie_info(slot) for slot in SLOT_DOMAINS]
