#!/bin/sh
# Unraid-friendly entrypoint: run as PUID/PGID (default nobody:users), keep
# yt-dlp/gallery-dl current without a full image rebuild.
set -e

PUID="${PUID:-99}"
PGID="${PGID:-100}"

mkdir -p "$CONFIG_DIR/logs" "$CONFIG_DIR/cookies" "$CONFIG_DIR/cache/thumbs" \
    "$CONFIG_DIR/cache/previews" "$DOWNLOADS_DIR"
# Own the small dirs recursively; the picture caches can hold thousands of
# files (all created by the app user anyway), so only its dirs are touched -
# a recursive chown of everything made container starts crawl.
chown "$PUID:$PGID" "$CONFIG_DIR" "$CONFIG_DIR/cache" "$CONFIG_DIR/cache/thumbs" \
    "$CONFIG_DIR/cache/previews" "$DOWNLOADS_DIR"
chown -R "$PUID:$PGID" "$CONFIG_DIR/logs" "$CONFIG_DIR/cookies"
find "$CONFIG_DIR" -maxdepth 1 -type f -exec chown "$PUID:$PGID" {} +

if [ "${YTDLP_AUTOUPDATE:-true}" = "true" ]; then
    echo "Updating yt-dlp and gallery-dl..."
    # One short try: a server without internet should still start promptly
    pip install -q -U --no-cache-dir --root-user-action=ignore --disable-pip-version-check \
        --timeout 10 --retries 1 yt-dlp gallery-dl \
        || echo "WARNING: yt-dlp/gallery-dl update failed, continuing with bundled versions"
fi

# yt-dlp and gallery-dl keep small caches in the home folder
export HOME=/tmp
exec setpriv --reuid "$PUID" --regid "$PGID" --clear-groups ravenous
