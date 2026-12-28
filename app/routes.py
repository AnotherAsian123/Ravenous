import asyncio
import json
import logging
import re

from fastapi import APIRouter, Form, Request
from fastapi.responses import HTMLResponse, StreamingResponse

from .logging_setup import error_reason, summarise_error
from .resolver import ResolverError, ResolverUnavailable, extract_tweet_ids
from .templating import templates

LOG = logging.getLogger("ravenous.routes")

router = APIRouter()


def _queue_response(request: Request, posts: list[dict], toast: dict | None = None,
                    retry: list[str] | None = None):
    resp = templates.TemplateResponse(
        request, "partials/queue.html", {"posts": posts}
    )
    events: dict = {}
    if toast:
        events["toast"] = toast
    if retry:
        events["retry"] = retry
    if events:
        resp.headers["HX-Trigger"] = json.dumps(events)
    return resp


@router.get("/api/queue", response_class=HTMLResponse)
async def get_queue(request: Request):
    posts = await request.app.state.db.queue()
    return _queue_response(request, posts)


def _failure_summary(failures: list[tuple[str, Exception]]) -> str:
    """One sentence for however many links of a batch failed."""
    if len(failures) == 1:
        tweet_id, exc = failures[0]
        return summarise_error(f"Adding post {tweet_id}", exc)
    listed = ", ".join(f"{tweet_id} ({error_reason(exc)})" for tweet_id, exc in failures[:5])
    more = f" and {len(failures) - 5} more" if len(failures) > 5 else ""
    return f"{len(failures)} posts failed: {listed}{more} — see the log file for full details."


@router.post("/api/ingest", response_class=HTMLResponse)
async def ingest(request: Request, text: str = Form(""), thread_mode: bool = Form(False)):
    """Look up every link in ``text`` and queue the posts that have media.

    Cards appear one by one as they resolve, and one bad link never costs the
    rest of the batch. Links that failed only because the lookup service was
    unreachable are named in the ``retry`` event, so the page can hand them
    back instead of losing them.
    """
    state = request.app.state
    tweet_ids = extract_tweet_ids(text)
    if not tweet_ids:
        posts = await state.db.queue()
        return _queue_response(
            request, posts,
            {"message": "No post links found in that text.", "level": "info"},
        )

    added = duplicates = no_media = downloaded = 0
    downloaded_when = ""
    failures: list[tuple[str, Exception]] = []
    for tweet_id in tweet_ids:
        try:
            if thread_mode:
                resolved = await state.lookups.run(
                    state.resolver.resolve_thread, tweet_id
                )
            else:
                resolved = [await state.lookups.run(state.resolver.resolve, tweet_id)]
        except Exception as exc:
            LOG.warning("Resolve failed for %s", tweet_id, exc_info=True)
            failures.append((tweet_id, exc))
            continue
        for post in resolved:
            if not post.media:
                no_media += 1
                continue
            if await state.db.add_post(post):
                added += 1
                state.broadcaster.publish("queue")
                continue
            state_info = await state.db.post_state(post.tweet_id)
            if state_info and state_info["all_done"]:
                downloaded += 1
                downloaded_when = state_info["finished_at"]
            else:
                duplicates += 1

    parts = []
    if added:
        parts.append(f"Added {added} post{'s' if added != 1 else ''} to the queue.")
    if duplicates:
        parts.append(f"{duplicates} already queued.")
    if downloaded:
        parts.append(
            f"{downloaded} already downloaded (on {downloaded_when}) — "
            f"use History → Download again to redo."
        )
    if no_media:
        parts.append(f"{no_media} had no media.")
    level = "success" if added else "info"
    toast = {"message": " ".join(parts), "level": level}
    retry = [tid for tid, exc in failures if isinstance(exc, ResolverUnavailable)]
    if failures:
        parts.append(_failure_summary(failures))
        if retry:
            parts.append(
                f"{len(retry)} link{'s are' if len(retry) != 1 else ' is'} "
                f"back in the box to try again."
            )
        toast = {
            "message": " ".join(parts),
            "level": "info" if added else "error",
            "sticky": True,  # a failure must not fade before it is read
        }

    posts = await state.db.queue()
    return _queue_response(request, posts, toast, retry)


@router.delete("/api/queue/{tweet_id}", response_class=HTMLResponse)
async def remove_from_queue(request: Request, tweet_id: str):
    await request.app.state.db.remove_post(tweet_id)
    request.app.state.broadcaster.publish("queue")
    posts = await request.app.state.db.queue()
    return _queue_response(request, posts)


@router.delete("/api/queue/{tweet_id}/media/{idx}", response_class=HTMLResponse)
async def remove_media_from_queue(request: Request, tweet_id: str, idx: int):
    state = request.app.state
    toast = None
    if await state.db.skip_media(tweet_id, idx):
        state.broadcaster.publish("queue")
        remaining = await state.db.post_state(tweet_id)
        if remaining and remaining["all_done"]:
            state.broadcaster.publish("history")
            toast = {
                "message": "The rest of that post is already downloaded, so it moved to History.",
                "level": "info",
            }
    else:
        toast = {
            "message": "Too late to remove that one: it is already downloading or gone.",
            "level": "info",
        }
    return _queue_response(request, await state.db.queue(), toast)


@router.post("/api/queue/{tweet_id}/restore", response_class=HTMLResponse)
async def restore_removed_media(request: Request, tweet_id: str):
    state = request.app.state
    await state.db.restore_media(tweet_id)
    state.broadcaster.publish("queue")
    return _queue_response(request, await state.db.queue())


@router.post("/api/download", response_class=HTMLResponse)
async def download_all(request: Request, dest: str = Form("")):
    state = request.app.state
    try:
        if dest.strip():
            from .downloader import resolve_dest

            resolve_dest(dest, "probe")  # traversal check before starting
        count = await state.downloader.start_batch(dest=dest or None)
    except ValueError as exc:
        posts = await state.db.queue()
        return _queue_response(
            request, posts, {"message": str(exc).capitalize() + ".", "level": "error"}
        )
    toast = (
        {"message": f"Downloading {count} item{'s' if count != 1 else ''}…", "level": "success"}
        if count
        else {"message": "Nothing pending to download.", "level": "info"}
    )
    posts = await state.db.queue()
    return _queue_response(request, posts, toast)


_FOLDER_CACHE: dict = {"at": 0.0, "names": []}
_FOLDER_CACHE_TTL = 30.0
_FOLDER_LIMIT = 500


def _scan_folders(base) -> list[str]:
    """Two levels of directory names only — never a full share walk.

    /downloads on Unraid can hold hundreds of thousands of media files on
    spinning disks; enumerating them (the old rglob) could block for a very
    long time. This lists directories at depth 1 and 2 and stops there.
    """
    import os

    names: list[str] = []
    try:
        with os.scandir(base) as level1:
            for e1 in level1:
                if len(names) >= _FOLDER_LIMIT:
                    break
                if not e1.is_dir(follow_symlinks=False):
                    continue
                names.append(e1.name)
                try:
                    with os.scandir(e1.path) as level2:
                        for e2 in level2:
                            if len(names) >= _FOLDER_LIMIT:
                                break
                            if e2.is_dir(follow_symlinks=False):
                                names.append(f"{e1.name}/{e2.name}")
                except OSError:
                    continue
    except OSError:
        return []
    return sorted(names)


@router.get("/api/folders", response_class=HTMLResponse)
async def list_folders(request: Request):
    import html
    import time

    from .config import settings

    now = time.monotonic()
    if now - _FOLDER_CACHE["at"] > _FOLDER_CACHE_TTL:
        # scandir runs in a worker thread: the event loop (SSE, downloads,
        # the healthcheck) never waits on disk
        _FOLDER_CACHE["names"] = await asyncio.to_thread(
            _scan_folders, settings.downloads_dir
        )
        _FOLDER_CACHE["at"] = now
    options = "".join(
        f'<option value="{html.escape(n, quote=True)}"></option>'
        for n in _FOLDER_CACHE["names"]
    )
    return HTMLResponse(options)


@router.get("/share")
async def share_target(request: Request, url: str = "", text: str = "", title: str = ""):
    """PWA share target: 'Share -> Ravenous' from the Twitter app."""
    from fastapi.responses import RedirectResponse

    state = request.app.state
    tweet_ids = extract_tweet_ids(" ".join((url, text, title)))
    added = 0
    for tweet_id in tweet_ids:
        try:
            post = await state.lookups.run(state.resolver.resolve, tweet_id)
            if post.media and await state.db.add_post(post):
                added += 1
        except ResolverError:
            LOG.warning("Share ingest failed for %s", tweet_id, exc_info=True)
    state.broadcaster.publish("queue")
    return RedirectResponse(f"/?shared={added}", status_code=303)


HISTORY_PAGE = 60


@router.get("/api/history", response_class=HTMLResponse)
async def get_history(request: Request, q: str = "", offset: int = 0):
    posts, has_more = await request.app.state.db.history(
        q, limit=HISTORY_PAGE, offset=max(0, offset)
    )
    template = "partials/history_page.html" if offset else "partials/history.html"
    return templates.TemplateResponse(
        request, template,
        {"posts": posts, "q": q, "has_more": has_more,
         "next_offset": max(0, offset) + HISTORY_PAGE},
    )


@router.post("/api/history/{tweet_id}/requeue", response_class=HTMLResponse)
async def requeue_post(request: Request, tweet_id: str, q: str = Form("")):
    state = request.app.state
    await state.db.requeue_post(tweet_id)
    state.broadcaster.publish("queue")
    posts, has_more = await state.db.history(q, limit=HISTORY_PAGE)
    resp = templates.TemplateResponse(
        request, "partials/history.html",
        {"posts": posts, "q": q, "has_more": has_more, "next_offset": HISTORY_PAGE},
    )
    resp.headers["HX-Trigger"] = json.dumps(
        {"toast": {"message": "Moved back to the queue — press Download all when ready.",
                   "level": "success"}}
    )
    return resp


_HANDLE_RE = re.compile(r"^@?([A-Za-z0-9_]{1,15})$")


def _watch_response(request: Request, accounts: list[dict], toast: dict | None = None):
    resp = templates.TemplateResponse(
        request, "partials/watch.html", {"accounts": accounts}
    )
    if toast:
        resp.headers["HX-Trigger"] = json.dumps({"toast": toast})
    return resp


@router.get("/api/watch", response_class=HTMLResponse)
async def get_watch(request: Request):
    return _watch_response(request, await request.app.state.db.watched_accounts())


@router.post("/api/watch", response_class=HTMLResponse)
async def add_watch(request: Request, handle: str = Form("")):
    db = request.app.state.db
    match = _HANDLE_RE.match(handle.strip())
    if not match:
        return _watch_response(
            request, await db.watched_accounts(),
            {"message": "That does not look like a valid @handle.", "level": "error"},
        )
    clean = match.group(1)
    added = await db.add_watch(clean)
    toast = (
        {"message": f"Watching @{clean} — new posts appear in the next digest.", "level": "success"}
        if added else {"message": f"@{clean} is already watched.", "level": "info"}
    )
    return _watch_response(request, await db.watched_accounts(), toast)


@router.delete("/api/watch/{handle}", response_class=HTMLResponse)
async def remove_watch(request: Request, handle: str):
    db = request.app.state.db
    await db.remove_watch(handle)
    request.app.state.broadcaster.publish("digest")
    return _watch_response(
        request, await db.watched_accounts(),
        {"message": f"Stopped watching @{handle}.", "level": "info"},
    )


@router.post("/api/watch/fetch", response_class=HTMLResponse)
async def fetch_watch_now(request: Request):
    state = request.app.state
    asyncio.create_task(state.watcher.fetch_all())
    return _watch_response(
        request, await state.db.watched_accounts(),
        {"message": "Watch fetch started — you'll get a notification when it finishes.",
         "level": "info"},
    )


@router.get("/api/digest", response_class=HTMLResponse)
async def get_digest(request: Request):
    items = await request.app.state.db.digest()
    watched = await request.app.state.db.watched_accounts()
    days: dict[str, dict[str, list[dict]]] = {}
    for item in items:
        days.setdefault(item["fetched_date"], {}).setdefault(item["handle"], []).append(item)
    from . import cookies

    return templates.TemplateResponse(
        request, "partials/digest.html",
        {
            "days": days,
            "watched": watched,
            "has_cookies": cookies.available_cookie("twitter") is not None,
        },
    )


@router.post("/api/digest/queue", response_class=HTMLResponse)
async def queue_digest_items(request: Request):
    state = request.app.state
    form = await request.form()
    item_ids = [int(v) for v in form.getlist("ids")]
    if not item_ids:
        resp = await get_digest(request)
        resp.headers["HX-Trigger"] = json.dumps(
            {"toast": {"message": "Select some tiles first.", "level": "info"}}
        )
        return resp

    tweet_ids = await state.db.digest_tweet_ids(item_ids)
    added = failed = 0
    for tweet_id in tweet_ids:
        try:
            post = await state.lookups.run(state.resolver.resolve, tweet_id)
            if post.media and await state.db.add_post(post):
                added += 1
        except ResolverError:
            failed += 1
            LOG.warning("Digest queue failed for %s", tweet_id, exc_info=True)
    await state.db.mark_digest_queued(tweet_ids)
    state.broadcaster.publish("queue")

    message = f"Queued {added} post{'s' if added != 1 else ''} for download."
    if failed:
        message += f" {failed} failed — see the log file for full details."
    resp = await get_digest(request)
    resp.headers["HX-Trigger"] = json.dumps(
        {"toast": {"message": message, "level": "error" if failed and not added else "success"}}
    )
    return resp


def _sort_response(request: Request, moves, folder: str, applied: str = "",
                   toast: dict | None = None):
    resp = templates.TemplateResponse(
        request, "partials/sort_plan.html",
        {"moves": moves, "folder": folder, "applied": applied},
    )
    if toast:
        resp.headers["HX-Trigger"] = json.dumps({"toast": toast})
    return resp


@router.post("/api/sort/plan", response_class=HTMLResponse)
async def sort_plan(request: Request, folder: str = Form("")):
    try:
        moves = await request.app.state.sorter.plan(folder)
    except ValueError as exc:
        return _sort_response(request, [], folder,
                              toast={"message": str(exc).capitalize() + ".", "level": "error"})
    return _sort_response(request, moves, folder)


@router.post("/api/sort/apply", response_class=HTMLResponse)
async def sort_apply(request: Request, folder: str = Form("")):
    state = request.app.state
    try:
        moves = await state.sorter.plan(folder)
        moved, skipped = await state.sorter.apply(folder, moves)
    except ValueError as exc:
        return _sort_response(request, [], folder,
                              toast={"message": str(exc).capitalize() + ".", "level": "error"})
    detail = f"{moved} moved" + (f", {skipped} skipped" if skipped else "")
    job_id = await state.db.create_job("sort", f"Sort {folder or '/downloads'}")
    job = await state.db.finish_job(job_id, "success" if moved or not skipped else "partial", detail)
    state.broadcaster.publish("job", json.dumps(
        {"kind": job["kind"], "label": job["label"],
         "status": job["status"], "detail": job["detail"]}
    ))
    return _sort_response(
        request, [], folder, applied=detail,
        toast={"message": f"Sorted: {detail}.", "level": "success"},
    )


@router.get("/api/notifications", response_class=HTMLResponse)
async def get_notifications(request: Request):
    db = request.app.state.db
    jobs = await db.jobs()
    await db.mark_jobs_seen()
    return templates.TemplateResponse(request, "partials/notifications.html", {"jobs": jobs})


@router.get("/api/notifications/badge", response_class=HTMLResponse)
async def notifications_badge(request: Request):
    count = await request.app.state.db.unseen_jobs()
    if count == 0:
        return HTMLResponse("")
    return HTMLResponse(f'<span class="bell-badge">{count}</span>')


def _cookies_response(request: Request, toast: dict | None = None):
    from . import cookies

    resp = templates.TemplateResponse(
        request, "partials/cookies.html", {"slots": cookies.all_cookie_info()}
    )
    if toast:
        resp.headers["HX-Trigger"] = json.dumps({"toast": toast})
    return resp


@router.get("/api/cookies", response_class=HTMLResponse)
async def get_cookies(request: Request):
    return _cookies_response(request)


@router.post("/api/cookies/{slot}", response_class=HTMLResponse)
async def upload_cookie(request: Request, slot: str):
    from . import cookies

    form = await request.form()
    upload = form.get("file")
    if upload is None or not getattr(upload, "filename", ""):
        return _cookies_response(
            request, {"message": "Choose a cookies.txt file first.", "level": "info"}
        )
    try:
        content = (await upload.read()).decode("utf-8", errors="replace")
        info = cookies.save_cookie(slot, content)
    except cookies.CookieError as exc:
        LOG.warning("Cookie upload to %s slot rejected: %s", slot, exc)
        return _cookies_response(
            request,
            {"message": f"Cookie upload failed: {exc} — see the log file for full details.",
             "level": "error"},
        )
    return _cookies_response(
        request,
        {"message": f"{info.label} cookies saved ({info.cookie_count} cookies).",
         "level": "success"},
    )


@router.delete("/api/cookies/{slot}", response_class=HTMLResponse)
async def remove_cookie(request: Request, slot: str):
    from . import cookies

    try:
        cookies.delete_cookie(slot)
    except cookies.CookieError as exc:
        return _cookies_response(request, {"message": str(exc), "level": "error"})
    return _cookies_response(
        request, {"message": "Cookies deleted.", "level": "info"}
    )


@router.get("/api/events")
async def sse_events(request: Request):
    broadcaster = request.app.state.broadcaster

    async def stream():
        q = broadcaster.subscribe()
        try:
            yield "event: hello\ndata: 1\n\n"
            while True:
                if await request.is_disconnected():
                    return
                try:
                    event, data = await asyncio.wait_for(q.get(), timeout=15.0)
                    yield f"event: {event}\ndata: {data}\n\n"
                except asyncio.TimeoutError:
                    yield ": keepalive\n\n"
        finally:
            broadcaster.unsubscribe(q)

    return StreamingResponse(stream(), media_type="text/event-stream")
