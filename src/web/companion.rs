//! The button on X's own pages: a userscript, and where it sends posts.

use std::sync::Arc;

use axum::{
    Form, Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
};
use reqwest::Url;

use super::{
    Reply,
    queue::{Links, add_links},
};
use crate::{App, resolver::extract_tweet_ids};

const SCRIPT: &str = include_str!("../../app/companion/ravenous.user.js");

/// The script, with the address under which the browser knows this server.
/// Userscript managers offer to install whatever ends in `.user.js`.
pub async fn script(headers: HeaderMap) -> Reply {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or_default();
    let secure = header("x-forwarded-proto").starts_with("https"); // behind a reverse proxy
    let scheme = if secure { "https" } else { "http" };
    let Ok(server) = Url::parse(&format!("{scheme}://{}", header("host"))) else {
        return Ok(StatusCode::BAD_REQUEST.into_response());
    };
    let script = SCRIPT
        .replace("__HOST__", server.host_str().unwrap_or_default())
        .replace("__SERVER__", &server.origin().ascii_serialization());
    let kind = [
        (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
        (header::CACHE_CONTROL, "no-store"),
    ];
    Ok((kind, script).into_response())
}

/// Adds the post, and tells what became of it as a toast for the script to show.
pub async fn add(State(app): State<Arc<App>>, Form(links): Form<Links>) -> Reply {
    let (notice, _) = add_links(&app, extract_tweet_ids(&links.text), false).await?;
    Ok(Json(notice).into_response())
}
