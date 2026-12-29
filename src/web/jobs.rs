//! What the app has been doing: job reports and the notification bell.

use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{Html, IntoResponse},
};
use serde::Deserialize;

use super::{Reply, ReplyExt, page, views};
use crate::App;

type Ctx = State<Arc<App>>;

pub async fn list(State(app): Ctx) -> Reply {
    page(views::JobList { jobs: app.db.jobs(100, true).await? })
}

#[derive(Deserialize)]
pub struct Part {
    #[serde(default = "downloads")]
    part: String,
    #[serde(default)]
    all: bool,
}

fn downloads() -> String {
    "downloads".into()
}

pub async fn report(
    State(app): Ctx,
    Path(id): Path<i64>,
    Query(Part { part, all }): Query<Part>,
) -> Reply {
    match app.db.job_report(id).await? {
        Some((job, items)) => page(views::Report::new(job, items, part, all)),
        None => page(views::NoReport),
    }
}

/// The job itself reports what became of it, as at any other end.
pub async fn stop(State(app): Ctx, Path(id): Path<i64>) -> Reply {
    let reply = Ok(StatusCode::NO_CONTENT.into_response());
    if !app.running.stop(id) {
        return reply.with_toast("info", "That job has already finished.");
    }
    log::info!("Job {id} is stopped on request");
    reply
}

pub async fn bell(State(app): Ctx) -> Reply {
    let jobs = app.db.jobs(30, false).await?;
    app.db.mark_jobs_seen().await?;
    page(views::Bell { jobs })
}

pub async fn badge(State(app): Ctx) -> Reply {
    let badge = match app.db.unseen_jobs().await? {
        0 => String::new(),
        n => format!("<span class=\"bell-badge\">{n}</span>"),
    };
    Ok(Html(badge).into_response())
}
