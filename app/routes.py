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

    added = duplicates = no_media = 0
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
            else:
                duplicates += 1

    state.broadcaster.publish("queue")

    parts = []
    if added:
        parts.append(f"Added {added} post{'s' if added != 1 else ''} to the queue.")
    if duplicates:
        parts.append(f"{duplicates} already queued.")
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
