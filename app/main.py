from contextlib import asynccontextmanager
from pathlib import Path

from apscheduler.schedulers.asyncio import AsyncIOScheduler
from fastapi import FastAPI, Request
from fastapi.responses import HTMLResponse
from fastapi.staticfiles import StaticFiles

from . import cookies
from .config import settings
from .db import Database
from .downloader import Downloader
from .events import Broadcaster
from .logging_setup import LOG, setup_logging
from .ratelimit import RateLimiter
from .resolver import TWEET_LINK_PATTERN, CompositeResolver, FxEmbedResolver
from .routes import router
from .sorter import Sorter
from .templating import templates
from .watch import WatchFetcher

APP_DIR = Path(__file__).parent


@asynccontextmanager
async def lifespan(app: FastAPI):
    settings.ensure_dirs()
    setup_logging(settings.logs_dir)
    LOG.info("Ravenous starting: config=%s downloads=%s", settings.config_dir, settings.downloads_dir)

    app.state.db = Database(settings.db_path)
    await app.state.db.connect()
    app.state.resolver = CompositeResolver(
        FxEmbedResolver(), lambda: cookies.available_cookie("twitter")
    )
    app.state.limiter = RateLimiter(max_concurrent=settings.max_concurrent)
    # Lookups get their own slots: sharing the downloads' would leave a new link
    # waiting behind every file of a running batch.
    app.state.lookups = RateLimiter(max_concurrent=settings.max_concurrent)
    app.state.broadcaster = Broadcaster()
    app.state.downloader = Downloader(
        app.state.db, app.state.limiter, app.state.broadcaster
    )
    app.state.watcher = WatchFetcher(
        app.state.db, app.state.limiter, app.state.broadcaster
    )
    app.state.sorter = Sorter(app.state.resolver, app.state.limiter)

    scheduler = AsyncIOScheduler()
    try:
        hour, minute = settings.watch_fetch_time.split(":")
        scheduler.add_job(
            app.state.watcher.fetch_all, "cron", hour=int(hour), minute=int(minute)
        )
        scheduler.start()
        LOG.info("Watch fetch scheduled daily at %s", settings.watch_fetch_time)
    except ValueError:
        LOG.error("Invalid WATCH_FETCH_TIME %r — watch scheduling disabled", settings.watch_fetch_time)

    yield

    if scheduler.running:
        scheduler.shutdown(wait=False)
    await app.state.watcher.aclose()
    await app.state.downloader.aclose()
    await app.state.resolver.aclose()
    await app.state.db.close()
    LOG.info("Ravenous shutting down")


app = FastAPI(title="Ravenous", lifespan=lifespan)
app.mount("/static", StaticFiles(directory=APP_DIR / "static"), name="static")
app.mount(
    "/thumbs",
    StaticFiles(directory=settings.thumbs_dir, check_dir=False),
    name="thumbs",
)
app.include_router(router)


@app.get("/healthz")
async def healthz() -> dict:
    return {"status": "ok"}


@app.get("/", response_class=HTMLResponse)
async def index(request: Request):
    return templates.TemplateResponse(
        request, "index.html", {"link_pattern": TWEET_LINK_PATTERN}
    )
