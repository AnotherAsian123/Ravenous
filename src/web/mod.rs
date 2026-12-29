//! The web page: htmx partials, live events and the static files behind them.

pub mod assets;
mod companion;
mod files;
mod jobs;
mod library;
mod queue;
mod settings;
mod views;

use std::{convert::Infallible, sync::Arc};

use askama::Template;
use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{
        Html, IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{delete, get, post},
};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use tower_http::compression::CompressionLayer;

use crate::App;
pub use queue::FolderCache;

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/", get(|| async { page(views::Index) }))
        .route("/healthz", get(|| async { axum::Json(json!({"status": "ok"})) }))
        .route("/static/{*path}", get(assets::serve))
        .route("/thumbs/{name}", get(assets::thumbnail))
        .route("/share", get(queue::share))
        .route("/companion/ravenous.user.js", get(companion::script))
        .route("/api/companion", post(companion::add))
        .route("/api/events", get(live_events))
        .route("/api/queue", get(queue::show).delete(queue::clear))
        .route("/api/queue/{id}", delete(queue::remove))
        .route("/api/queue/{id}/media/{idx}", delete(queue::remove_media))
        .route("/api/queue/{id}/restore", post(queue::restore_media))
        .route("/api/ingest", post(queue::ingest))
        .route("/api/download", post(queue::download_all))
        .route("/api/folders", get(queue::folders))
        .route("/api/history", get(library::history))
        .route("/api/history/files", get(library::history_files))
        .route("/api/history/accounts", get(library::accounts))
        .route("/api/history/{id}/requeue", post(library::requeue))
        .route("/api/files/{id}/{idx}", delete(files::delete))
        .route("/api/digest", get(library::digest))
        .route("/api/digest/queue", post(library::queue_digest))
        .route("/api/watch", get(settings::watched).post(settings::watch))
        .route("/api/watch/{handle}", delete(settings::unwatch))
        .route("/api/watch/fetch", post(settings::fetch_now))
        .route("/api/sort/plan", post(settings::sort_plan))
        .route("/api/sort/apply", post(settings::sort_apply))
        .route("/api/jobs", get(jobs::list))
        .route("/api/jobs/{id}", get(jobs::report))
        .route("/api/jobs/{id}/stop", post(jobs::stop))
        .route("/api/notifications", get(jobs::bell))
        .route("/api/notifications/badge", get(jobs::badge))
        .route("/api/cookies", get(settings::cookies))
        .route(
            "/api/cookies/twitter",
            post(settings::upload_cookies).delete(settings::delete_cookies),
        )
        .layer(middleware::from_fn(run_to_the_end))
        .layer(CompressionLayer::new())
        // Pictures and videos: compressed already, and players ask for parts
        .route("/files/{id}/{idx}", get(files::original))
        .route("/files/{id}/{idx}/small", get(files::small))
        .with_state(app)
}

/// Finishes a request even if whoever asked is gone: links added on a phone
/// that is locked a second later must still reach the queue.
async fn run_to_the_end(request: Request, next: Next) -> Response {
    match tokio::spawn(next.run(request)).await {
        Ok(response) => response,
        Err(e) => Error(e.into()).into_response(),
    }
}

/// Anything unexpected. Mistakes the user can fix are toasts, not errors.
struct Error(anyhow::Error);

impl<E: Into<anyhow::Error>> From<E> for Error {
    fn from(error: E) -> Self {
        Self(error.into())
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        log::error!("Request failed: {:?}", self.0);
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Something went wrong — see the log file for full details.",
        )
            .into_response()
    }
}

type Reply = Result<Response, Error>;

fn page(template: impl Template) -> Reply {
    Ok(Html(template.render()?).into_response())
}

fn toast(level: &str, message: impl Into<String>) -> Value {
    json!({"message": message.into(), "level": level})
}

trait ReplyExt {
    /// Sends events along for the page to act on, such as a toast.
    fn triggering(self, events: Value) -> Reply;

    fn with_toast(self, level: &str, message: impl Into<String>) -> Reply
    where
        Self: Sized,
    {
        self.triggering(json!({"toast": toast(level, message)}))
    }
}

impl ReplyExt for Reply {
    fn triggering(self, events: Value) -> Reply {
        let mut response = self?;
        response.headers_mut().insert("HX-Trigger", HeaderValue::from_str(&ascii(&events))?);
        Ok(response)
    }
}

/// JSON for a header, which cannot carry anything beyond ASCII as it is.
fn ascii(value: &Value) -> String {
    let mut out = String::new();
    for c in value.to_string().chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            for unit in c.encode_utf16(&mut [0; 2]) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}

async fn live_events(State(app): State<Arc<App>>) -> impl IntoResponse {
    let hello = stream::iter([Event::default().event("hello").data("1")]);
    let updates = stream::unfold(app.events.subscribe(), |mut events| async {
        // A page that fell too far behind is cut off. It reconnects by itself
        // and reloads its lists when it is greeted again.
        let event = events.recv().await.ok()?;
        Some((Event::default().event(event.name).data(event.data), events))
    });
    (
        [("X-Accel-Buffering", "no")], // nginx would hold the events back
        Sse::new(hello.chain(updates).map(Ok::<_, Infallible>)).keep_alive(KeepAlive::default()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_json_is_plain_ascii_and_survives() {
        let value = json!({"toast": {"message": "é → 🎉 \"quoted\"\nline"}});
        let sent = ascii(&value);
        assert!(HeaderValue::from_str(&sent).unwrap().to_str().is_ok());
        assert_eq!(serde_json::from_str::<Value>(&sent).unwrap(), value);
    }
}
