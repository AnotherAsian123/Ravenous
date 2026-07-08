"""Runtime configuration, sourced from environment variables.

All state lives under CONFIG_DIR (Unraid: /mnt/user/appdata/ravenous -> /config)
and all output under DOWNLOADS_DIR (a user share -> /downloads).
"""

import os
from dataclasses import dataclass, field
from pathlib import Path


@dataclass(frozen=True)
class Settings:
    config_dir: Path = field(
        default_factory=lambda: Path(os.environ.get("CONFIG_DIR", "/config"))
    )
    downloads_dir: Path = field(
        default_factory=lambda: Path(os.environ.get("DOWNLOADS_DIR", "/downloads"))
    )
    filename_pattern: str = field(
        default_factory=lambda: os.environ.get("FILENAME_PATTERN", "{tweet_id}_{n}.{ext}")
    )
    max_concurrent: int = field(
        default_factory=lambda: int(os.environ.get("MAX_CONCURRENT", "2"))
    )
    resolver_url: str = field(
        default_factory=lambda: os.environ.get(
            "RESOLVER_URL", "https://api.fxtwitter.com"
        ).rstrip("/")
    )
    watch_fetch_time: str = field(
        default_factory=lambda: os.environ.get("WATCH_FETCH_TIME", "06:00")
    )
    thumb_retention_days: int = field(
        default_factory=lambda: int(os.environ.get("THUMB_RETENTION_DAYS", "30"))
    )

    @property
    def logs_dir(self) -> Path:
        return self.config_dir / "logs"

    @property
    def cookies_dir(self) -> Path:
        return self.config_dir / "cookies"

    @property
    def thumbs_dir(self) -> Path:
        return self.config_dir / "cache" / "thumbs"

    @property
    def db_path(self) -> Path:
        return self.config_dir / "ravenous.db"

    def ensure_dirs(self) -> None:
        for d in (self.logs_dir, self.cookies_dir, self.thumbs_dir, self.downloads_dir):
            d.mkdir(parents=True, exist_ok=True)


settings = Settings()
