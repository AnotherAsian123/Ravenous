//! The settings drawer and the notification bell.

use std::sync::Arc;

use axum::{
    Form,
    extract::{Multipart, Path, State},
    response::{Html, IntoResponse},
};
use serde::Deserialize;

use super::{Reply, ReplyExt, page, queue::sentence, views};
use crate::App;

type Ctx = State<Arc<App>>;

// --- watched accounts -----------------------------------------------------------

async fn watch_page(app: &App) -> Reply {
    page(views::Watching { accounts: app.db.watched_accounts().await? })
}

pub async fn watched(State(app): Ctx) -> Reply {
    watch_page(&app).await
}

#[derive(Deserialize)]
pub struct Handle {
    #[serde(default)]
    handle: String,
}

pub async fn watch(State(app): Ctx, Form(form): Form<Handle>) -> Reply {
    let handle = form.handle.trim();
    let handle = handle.strip_prefix('@').unwrap_or(handle);
    let valid = (1..=15).contains(&handle.len())
        && handle.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !valid {
        return watch_page(&app)
            .await
            .with_toast("error", "That does not look like a valid @handle.");
    }
    let added = app.db.add_watch(handle.to_owned()).await?;
    let list = watch_page(&app).await;
    if !added {
        return list.with_toast("info", format!("@{handle} is already watched."));
    }
    list.with_toast("success", format!("Watching @{handle} — new posts appear in the next digest."))
}

pub async fn unwatch(State(app): Ctx, Path(handle): Path<String>) -> Reply {
    app.watcher.unwatch(&handle).await?;
    app.events.digest();
    watch_page(&app).await.with_toast("info", format!("Stopped watching @{handle}."))
}

pub async fn fetch_now(State(app): Ctx) -> Reply {
    let watcher = app.watcher.clone();
    tokio::spawn(async move { watcher.fetch_all().await });
    watch_page(&app)
        .await
        .with_toast("info", "Watch fetch started — you'll get a notification when it finishes.")
}

// --- sorter ---------------------------------------------------------------------

#[derive(Deserialize)]
pub struct Folder {
    #[serde(default)]
    folder: String,
}

pub async fn sort_plan(State(app): Ctx, Form(Folder { folder }): Form<Folder>) -> Reply {
    match app.sorter.plan(&folder).await {
        Ok(moves) => page(views::SortPlan { moves, folder, applied: String::new() }),
        Err(e) => sort_failed(folder, e),
    }
}

pub async fn sort_apply(State(app): Ctx, Form(Folder { folder }): Form<Folder>) -> Reply {
    let moves = match app.sorter.plan(&folder).await {
        Ok(moves) => moves,
        Err(e) => return sort_failed(folder, e),
    };
    let (moved, skipped) = app.sorter.apply(&folder, moves).await?;
    let mut detail = format!("{moved} moved");
    if skipped > 0 {
        detail.push_str(&format!(", {skipped} skipped"));
    }
    let status = if moved > 0 || skipped == 0 { "success" } else { "partial" };
    let label = if folder.is_empty() { "/downloads" } else { &folder };
    let job = app.db.create_job("sort", format!("Sort {label}")).await?;
    app.events.job(&app.db.finish_job(job, status, detail.clone()).await?);
    let message = format!("Sorted: {detail}.");
    page(views::SortPlan { moves: Vec::new(), folder, applied: detail })
        .with_toast("success", message)
}

fn sort_failed(folder: String, error: anyhow::Error) -> Reply {
    log::warn!("Sorting {folder:?} failed: {error:?}");
    page(views::SortPlan { moves: Vec::new(), folder, applied: String::new() })
        .with_toast("error", sentence(&error))
}

// --- notification bell ----------------------------------------------------------

pub async fn jobs(State(app): Ctx) -> Reply {
    let jobs = app.db.jobs(30).await?;
    app.db.mark_jobs_seen().await?;
    page(views::Jobs { jobs })
}

pub async fn jobs_badge(State(app): Ctx) -> Reply {
    let badge = match app.db.unseen_jobs().await? {
        0 => String::new(),
        n => format!("<span class=\"bell-badge\">{n}</span>"),
    };
    Ok(Html(badge).into_response())
}

// --- cookies --------------------------------------------------------------------

fn cookie_page(app: &App) -> Reply {
    page(views::CookieCard { cookies: app.cookies.info() })
}

pub async fn cookies(State(app): Ctx) -> Reply {
    cookie_page(&app)
}

pub async fn upload_cookies(State(app): Ctx, mut form: Multipart) -> Reply {
    let mut content = None;
    while let Some(field) = form.next_field().await? {
        if field.name() == Some("file") && field.file_name().is_some_and(|name| !name.is_empty()) {
            content = Some(String::from_utf8_lossy(&field.bytes().await?).into_owned());
        }
    }
    let Some(content) = content else {
        return cookie_page(&app).with_toast("info", "Choose a cookies.txt file first.");
    };
    match app.cookies.save(&content) {
        Ok(info) => cookie_page(&app)
            .with_toast("success", format!("Twitter / X cookies saved ({} cookies).", info.count)),
        Err(e) => {
            log::warn!("Cookie upload rejected: {e:?}");
            cookie_page(&app).with_toast(
                "error",
                format!("Cookie upload failed: {e} — see the log file for full details."),
            )
        }
    }
}

pub async fn delete_cookies(State(app): Ctx) -> Reply {
    app.cookies.delete()?;
    cookie_page(&app).with_toast("info", "Cookies deleted.")
}
