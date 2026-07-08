import asyncio
import json
import logging
from pathlib import Path

from fastapi import APIRouter, Form, Request
from fastapi.responses import HTMLResponse, StreamingResponse
from fastapi.templating import Jinja2Templates

from .logging_setup import summarise_error
from .resolver import PostUnavailable, ResolverError, extract_tweet_ids

LOG = logging.getLogger("ravenous.routes")

router = APIRouter()
templates = Jinja2Templates(directory=Path(__file__).parent / "templates")


def _queue_response(request: Request, posts: list[dict], toast: dict | None = None):
    resp = templates.TemplateResponse(
        request, "partials/queue.html", {"posts": posts}
    )
    if toast:
        resp.headers["HX-Trigger"] = json.dumps({"toast": toast})
    return resp


@router.get("/api/queue", response_class=HTMLResponse)
async def get_queue(request: Request):
    posts = await request.app.state.db.queue()
    return _queue_response(request, posts)


@router.post("/api/ingest", response_class=HTMLResponse)
async def ingest(request: Request, text: str = Form(""), thread_mode: bool = Form(False)):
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
    errors: list[str] = []
    for tweet_id in tweet_ids:
        try:
            if thread_mode:
                resolved = await state.limiter.run(
                    state.resolver.resolve_thread, tweet_id
                )
            else:
                resolved = [await state.limiter.run(state.resolver.resolve, tweet_id)]
        except ResolverError as exc:
            LOG.warning("Resolve failed for %s", tweet_id, exc_info=True)
            errors.append(summarise_error(f"Adding post {tweet_id}", exc))
            continue
        for post in resolved:
            if not post.media:
                no_media += 1
                continue
            if await state.db.add_post(post):
                added += 1
                continue
            state_info = await state.db.post_state(post.tweet_id)
            if state_info and state_info["all_done"]:
                downloaded += 1
                downloaded_when = state_info["finished_at"]
            else:
                duplicates += 1

    state.broadcaster.publish("queue")

    parts = []
    if added:
        parts.append(f"Added {added} post{'s' if added != 1 else ''} to the queue.")
    if duplicates:
        parts.append(f"{duplicates} already queued.")
    if downloaded:
        parts.append(
            f"{downloaded} already downloaded (on {downloaded_when}) — "
            f"use History &rarr; Download again to redo."
        )
    if no_media:
        parts.append(f"{no_media} had no media.")
    level = "success" if added else "info"
    if errors:
        parts.extend(errors)
        level = "error" if not added else "info"
    toast = {"message": " ".join(parts), "level": level}

    posts = await state.db.queue()
    return _queue_response(request, posts, toast)


@router.delete("/api/queue/{tweet_id}", response_class=HTMLResponse)
async def remove_from_queue(request: Request, tweet_id: str):
    await request.app.state.db.remove_post(tweet_id)
    request.app.state.broadcaster.publish("queue")
    posts = await request.app.state.db.queue()
    return _queue_response(request, posts)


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


@router.get("/api/folders", response_class=HTMLResponse)
async def list_folders(request: Request):
    from .config import settings

    base = settings.downloads_dir
    names = sorted(
        p.relative_to(base).as_posix()
        for p in base.rglob("*")
        if p.is_dir() and len(p.relative_to(base).parts) <= 2
    ) if base.exists() else []
    options = "".join(f'<option value="{n}"></option>' for n in names)
    return HTMLResponse(options)


@router.get("/api/history", response_class=HTMLResponse)
async def get_history(request: Request, q: str = ""):
    posts = await request.app.state.db.history(q)
    return templates.TemplateResponse(
        request, "partials/history.html", {"posts": posts, "q": q}
    )


@router.post("/api/history/{tweet_id}/requeue", response_class=HTMLResponse)
async def requeue_post(request: Request, tweet_id: str, q: str = Form("")):
    state = request.app.state
    await state.db.requeue_post(tweet_id)
    state.broadcaster.publish("queue")
    posts = await state.db.history(q)
    resp = templates.TemplateResponse(
        request, "partials/history.html", {"posts": posts, "q": q}
    )
    resp.headers["HX-Trigger"] = json.dumps(
        {"toast": {"message": "Moved back to the queue — press Download all when ready.",
                   "level": "success"}}
    )
    return resp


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
