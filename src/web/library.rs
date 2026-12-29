//! Browsing: what has been downloaded, and what watched accounts posted.

use std::sync::Arc;

use axum::{
    Form, Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::json;

use super::{Reply, ReplyExt, page, queue, toast, views};
use crate::{App, db::Filter};

type Ctx = State<Arc<App>>;

const HISTORY_PAGE: usize = 60;

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Browse {
    q: String,
    account: String,
    kind: String,
    offset: usize,
    /// How many posts the page already shows, so a refresh keeps them all.
    shown: usize,
}

impl Browse {
    /// What to show, how much of it, and from where on.
    fn read(self) -> (Filter, usize, usize) {
        let filter = Filter { search: self.q, account: self.account, kind: self.kind };
        (filter, self.shown.clamp(HISTORY_PAGE, 50 * HISTORY_PAGE), self.offset)
    }
}

pub async fn history(State(app): Ctx, Query(browse): Query<Browse>) -> Reply {
    let (filter, limit, offset) = browse.read();
    let (posts, has_more) = app.db.history(&filter, limit, offset).await?;
    page(views::History { posts, filter, offset, next: has_more.then_some(offset + limit) })
}

/// The choices for the account filter.
pub async fn accounts(State(app): Ctx, Query(browse): Query<Browse>) -> Reply {
    let chosen = browse.account;
    let mut accounts = app.db.history_accounts().await?;
    if !chosen.is_empty() && !accounts.iter().any(|(handle, _)| *handle == chosen) {
        accounts.push((chosen.clone(), 0)); // its last file has just been deleted
    }
    page(views::Accounts { accounts, chosen })
}

/// A page of History as a plain list of files, for the carousel.
pub async fn history_files(State(app): Ctx, Query(browse): Query<Browse>) -> Reply {
    let (filter, limit, offset) = browse.read();
    let (posts, has_more) = app.db.history(&filter, limit, offset).await?;
    let files: Vec<_> = posts
        .iter()
        .flat_map(|post| {
            post.media.iter().map(move |m| {
                json!({
                    "file": format!("{}/{}", post.tweet_id, m.idx),
                    "kind": m.kind, "width": m.width, "height": m.height,
                    "handle": post.author_handle, "text": post.text,
                    "when": post.downloaded_at, "link": post.url,
                })
            })
        })
        .collect();
    Ok(Json(json!({
        "files": files,
        "total": app.db.history_files(&filter).await?,
        "posts": offset + posts.len(),
        "more": has_more,
    }))
    .into_response())
}

pub async fn requeue(State(app): Ctx, Path(id): Path<String>) -> Reply {
    app.db.requeue_post(id).await?;
    app.events.queue();
    app.events.history();
    Ok(StatusCode::NO_CONTENT.into_response())
        .with_toast("success", "Moved back to the queue — press Download all when ready.")
}

async fn digest_page(app: &App) -> Reply {
    page(views::Digest {
        days: views::by_day(app.db.digest().await?),
        watching: !app.db.watched_accounts().await?.is_empty(),
        has_cookies: app.cookies.file().is_some(),
    })
}

pub async fn digest(State(app): Ctx) -> Reply {
    digest_page(&app).await
}

pub async fn queue_digest(State(app): Ctx, Form(fields): Form<Vec<(String, String)>>) -> Reply {
    let picked: Vec<i64> = fields
        .iter()
        .filter(|(name, _)| name == "ids")
        .filter_map(|(_, value)| value.parse().ok())
        .collect();
    if picked.is_empty() {
        return digest_page(&app).await.with_toast("info", "Select some tiles first.");
    }

    let ids = app.db.digest_tweet_ids(picked).await?;
    let (mut added, mut failed) = (0, 0);
    let mut handled = Vec::new();
    let mut lookups = queue::look_up(&app, ids, false);
    while let Some((id, found)) = lookups.next().await {
        let Ok(posts) = found else {
            failed += 1; // its tiles stay selectable, to try again
            continue;
        };
        for post in posts {
            if !post.media.is_empty() && queue::add(&app, post).await? {
                added += 1;
            }
        }
        handled.push(id);
    }
    app.db.mark_digest_queued(handled).await?;

    let mut message =
        format!("Queued {added} post{} for download.", if added == 1 { "" } else { "s" });
    if failed > 0 {
        message.push_str(&format!(" {failed} failed — see the log file for full details."));
    }
    let level = if failed > 0 && added == 0 { "error" } else { "success" };
    digest_page(&app).await.triggering(json!({"toast": toast(level, message)}))
}
