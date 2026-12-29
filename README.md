# Ravenous

Self-hosted Twitter/X media downloader, built for Unraid. Drop a post link in —
Ravenous grabs every image and video belonging to that post in **original
quality**, queues them for review, and batch-downloads into per-account folders.

## Features

- **Drop zone** — paste or drag in as many post links as you like, then add them
  to the queue together. They are looked up in the background, so you can carry
  on pasting. Or share straight from the Twitter app on mobile (PWA share target).
- **Button on X** — a small button under posts on x.com sends them to your queue,
  without copying links ([how to install it](#button-on-x)).
- **Original quality** — images fetched at `name=orig` with the true format
  preserved (jpg/png/webp, never transcoded); videos straight from X in the best
  quality it holds, with metadata, thumbnail and English captions embedded.
  Twitter "GIFs" are saved as the MP4s they really are.
- **Queue, don't grab** — resolved posts land in a reviewable queue with
  thumbnails and copyable direct links; press the ✕ on any image you don't want
  (*Restore* brings it back), then download per-batch when ready. *Clear queue*
  empties it in one go.
- **Thread mode** — optionally pull the author's own reply chain along with the
  linked post (other people's replies never included).
- **Retweets** — resolve to the original post; files are credited and saved to
  the *original* author's folder.
- **Watch mode** — watch accounts; a daily digest of thumbnails shows what's
  new, and *you* choose what gets downloaded in full quality. Junky
  fancam-preview shots never touch the library.
- **History & dedupe** — everything downloaded is searchable, and can be narrowed
  to one account, or to only images or only videos. Re-adding a post tells you
  when it was downloaded, with one-click re-download.
- **Carousel & viewer** — swipe through everything in History, or open any
  picture or video full size. Both show the files on your server, so they work
  after a post is gone from X. The viewer can also delete a file from the server.
- **Job reports** — the *Jobs* tab lists what ran and what is running. Each
  report has its progress, the files it saved, its posts, an activity log and
  the full details of every failure. *Stop* ends a running job: what it has saved
  stays, and the rest goes back to the queue.
- **Notification centre** — job outcomes as floating bubbles (click to
  dismiss) plus a bell dropdown of timestamped successes/failures. Both open
  the job's report.
- **Cookies** — upload a Twitter/X `cookies.txt` for age-restricted/NSFW posts
  and watch mode. Files exported from other sites are detected and refused.
- **Sorter** — scans a folder of loose media and files it into per-account
  folders (sidecar-aware, dry-run first).
- **Metadata** — the post's date, author and text are written into the files
  themselves, so a photo app such as Immich sorts them by the day they were
  posted. Every file also gets a sidecar JSON (full post text, author, timestamps,
  raw API payload), and the same data is queryable in the app.

- **Light** — one small Rust program: about 10 MB of memory when idle, and it
  is up in milliseconds.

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
| `MAX_CONCURRENT` | `2` | Simultaneous downloads of each kind: images, videos, post lookups (polite by default) |
| `RESOLVER_URL` | `https://api.fxtwitter.com` | FxEmbed instance for post resolution |
| `WATCH_FETCH_TIME` | `06:00` | Daily digest fetch time (HH:MM) |
| `THUMB_RETENTION_DAYS` | `30` | Days to keep the small pictures of the digest, carousel and job reports in `/config/cache` |
| `YTDLP_AUTOUPDATE` | `true` | Self-update yt-dlp/gallery-dl on start |

Every setting, the port, `/config` and its database are the same as in the
Python versions (1.x). Going back to an older image works too.

## Cookies (NSFW / age-restricted posts, watch mode)

Without a logged-in session, X hides NSFW/age-restricted posts from *every*
downloader. To unlock them: log in to x.com in your browser, export cookies
with a "cookies.txt" extension (Netscape format), and upload the file under
**Settings → Cookies → Twitter / X**. Cookies persist in `/config/cookies/`
across restarts. Watch mode also requires them (timeline enumeration).

## Button on X

A small script in your browser adds the button to posts with pictures or videos:

1. Install the [Tampermonkey](https://www.tampermonkey.net) or
   [Violentmonkey](https://violentmonkey.github.io) extension.
2. In Chrome or Edge, open that extension's details and switch on **Allow User
   Scripts**.
3. Open Ravenous under the address you normally use, then **Settings → Button on
   X → Install the script**.

The first time you press the button, the extension may ask whether the script may
reach your server. The script only knows the address it was installed from, so
install it again if that changes. A post that only quotes someone else's pictures
has no button: open the quoted post for that.

## Photos

The date, author and text go into the EXIF data of JPG and PNG files, which is
almost everything on X. The picture itself is not touched. The date is in the
timezone set with `TZ`. A WebP file is saved as it came, and so is a photo that
already has EXIF data. Photos downloaded by earlier versions stay as they are;
*Download again* in History replaces them with ones that have the date.

## Videos

Ravenous already knows where X keeps the MP4 of a queued video, so it fetches
that file itself and adds the metadata, thumbnail and English captions with one
ffmpeg pass that copies the streams untouched. Whatever that cannot handle, such
as private or age-restricted posts, goes to yt-dlp:

```
yt-dlp --embed-metadata --embed-thumbnail --abort-on-error \
       -f "bv+ba/b" -t sleep --sub-lang en --embed-subs \
       --cookies <your cookie file> <link>
```

## Logging

Every failure is reported twice: a short friendly toast in the UI, and the
full detail — exact command run (cookies redacted), exit code, complete tool
output, every underlying cause — in `/config/logs/ravenous.log`. Failed items are also
listed one-per-line in `/config/logs/failed_downloads.log` and can be
re-queued with one click.

The last 500 jobs keep a report in the database: about 100 bytes per file, and
up to 4 KB for each failure.

## Development

Needs [Rust](https://rustup.rs), plus `ffmpeg`, `yt-dlp` and `gallery-dl` on the
`PATH` for videos and watch mode.

```powershell
cargo test
powershell -File scripts/dev.ps1   # http://localhost:8123
```

The server is in `src/`, the page (templates, styles, scripts) in `app/`. Both
end up in the one program, so restart it to see a change to either.

CI tests every pull request. It publishes `ghcr.io/anotherasian123/ravenous` on
every push to `main` and on `v*` tags.

## Roadmap

- `ravenous:ml` — optional image variant with the face-recognition sorter
  (ArcFace embeddings + human-in-the-loop labelling, Immich-style).
