# Ravenous

Self-hosted Twitter/X media downloader, built for Unraid. Drop a post link in —
Ravenous grabs every image and video belonging to that post in **original
quality**, queues them for review, and batch-downloads into per-account folders.

## Features

- **Drop zone** — drag a post link in, paste several at once, or share straight
  from the Twitter app on mobile (PWA share target).
- **Original quality** — images fetched at `name=orig` with the true format
  preserved (jpg/png/webp, never transcoded); videos as X's own best MP4, never
  re-encoded, with embedded metadata, thumbnail and captions. Twitter "GIFs" are
  saved as the MP4s they really are.
- **Queue, don't grab** — resolved posts land in a reviewable queue with
  thumbnails and copyable direct links; download per-batch when ready.
- **Thread mode** — optionally pull the author's own reply chain along with the
  linked post (other people's replies never included).
- **Retweets** — resolve to the original post; files are credited and saved to
  the *original* author's folder.
- **Watch mode** — watch accounts; a daily digest of thumbnails shows what's
  new, and *you* choose what gets downloaded in full quality. Junky
  fancam-preview shots never touch the library.
- **History & dedupe** — everything downloaded is searchable; re-adding a post
  tells you when it was downloaded, with one-click re-download.
- **Notification centre** — job outcomes as floating bubbles (click to
  dismiss) plus a bell dropdown of timestamped successes/failures.
- **Cookies** — upload a Twitter/X `cookies.txt` for age-restricted/NSFW posts
  and watch mode. Files exported from other sites are detected and refused.
- **Sorter** — scans a folder of loose media and files it into per-account
  folders (sidecar-aware, dry-run first).
- **Metadata** — every file gets a sidecar JSON (full post text, author,
  timestamps, raw API payload) and the same data is queryable in the app.

## Install (Unraid)

Until the app is in Community Applications, add the template manually:

1. Copy [`unraid/ravenous.xml`](unraid/ravenous.xml) to
   `/boot/config/plugins/dockerMan/templates-user/` on your server.
2. Docker tab → **Add Container** → select the *Ravenous* template.
3. Map `/config` to appdata and `/downloads` to the share where media should
   land; keep `PUID=99` / `PGID=100` for `nobody:users` ownership.

> The GHCR package must be public (or `docker login ghcr.io` first) for the
> pull to work.

## Install (docker-compose)

```yaml
services:
  ravenous:
    image: ghcr.io/anotherasian123/ravenous:latest
    container_name: ravenous
    ports:
      - "8080:8080"
    environment:
      - PUID=99
      - PGID=100
      - TZ=Etc/UTC
    volumes:
      - ./config:/config
      - ./downloads:/downloads
    restart: unless-stopped
```

## Environment variables

| Variable | Default | Purpose |
|---|---|---|
| `PUID` / `PGID` | `99` / `100` | File ownership (Unraid `nobody:users`) |
| `TZ` | `Etc/UTC` | Timezone (digest schedule, timestamps) |
| `FILENAME_PATTERN` | `{tweet_id}_{n}.{ext}` | Tokens: `{tweet_id}` `{n}` `{ext}` `{account}` `{date}` |
| `MAX_CONCURRENT` | `2` | Simultaneous downloads (polite by default) |
| `RESOLVER_URL` | `https://api.fxtwitter.com` | FxEmbed instance for post resolution |
| `WATCH_FETCH_TIME` | `06:00` | Daily digest fetch time (HH:MM) |
| `THUMB_RETENTION_DAYS` | `30` | Digest thumbnail cache pruning |
| `YTDLP_AUTOUPDATE` | `true` | Self-update yt-dlp/gallery-dl on start |

## Cookies (NSFW / age-restricted posts, watch mode)

Without a logged-in session, X hides NSFW/age-restricted posts from *every*
downloader. To unlock them: log in to x.com in your browser, export cookies
with a "cookies.txt" extension (Netscape format), and upload the file under
**Settings → Cookies → Twitter / X**. Cookies persist in `/config/cookies/`
across restarts. Watch mode also requires them (timeline enumeration).

## Videos

Videos and GIFs are fetched straight from X as the highest-quality MP4 it
offers. English captions, the thumbnail and the post's details are embedded
without re-encoding.

yt-dlp takes over whenever that is not possible: for posts that need your
cookies, videos with no MP4, and any direct download that fails. It runs:

```
yt-dlp --embed-metadata --embed-thumbnail --abort-on-error \
       -f "bv+ba/b" -t sleep --sub-lang en --embed-subs \
       --cookies <your cookie file> <link>
```

## Logging

Every failure is reported twice: a short friendly toast in the UI, and the
full detail — exact command run (cookies redacted), exit code, complete tool
output, traceback — in `/config/logs/ravenous.log`. Failed items are also
listed one-per-line in `/config/logs/failed_downloads.log` and can be
re-queued with one click.

## Development

```powershell
python -m venv .venv
.venv/Scripts/pip install -r requirements.txt -r requirements-dev.txt
.venv/Scripts/pytest
powershell -File scripts/dev.ps1   # http://localhost:8123
```

CI builds and publishes `ghcr.io/anotherasian123/ravenous` on every push to
`main` and on `v*` tags.

## Roadmap

- `ravenous:ml` — optional image variant with the face-recognition sorter
  (ArcFace embeddings + human-in-the-loop labelling, Immich-style).
