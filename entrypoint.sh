#!/bin/sh
# Unraid-friendly entrypoint: run as PUID/PGID (default nobody:users), keep
# yt-dlp/gallery-dl current without a full image rebuild.
set -e

PUID="${PUID:-99}"
PGID="${PGID:-100}"

if ! getent group "$PGID" >/dev/null 2>&1; then
    groupadd -g "$PGID" ravenous
fi
if ! getent passwd "$PUID" >/dev/null 2>&1; then
    useradd -u "$PUID" -g "$PGID" -M -s /usr/sbin/nologin ravenous
fi

mkdir -p "$CONFIG_DIR/logs" "$CONFIG_DIR/cookies" "$CONFIG_DIR/cache/thumbs" "$DOWNLOADS_DIR"
chown -R "$PUID:$PGID" "$CONFIG_DIR"

if [ "${YTDLP_AUTOUPDATE:-true}" = "true" ]; then
    echo "Updating yt-dlp and gallery-dl..."
    pip install -q -U yt-dlp gallery-dl || echo "WARNING: yt-dlp/gallery-dl update failed, continuing with bundled versions"
fi

exec gosu "$PUID:$PGID" uvicorn app.main:app --host 0.0.0.0 --port 8080 --timeout-graceful-shutdown 5
