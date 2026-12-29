//! Adding posts, choosing what to keep, and starting downloads.

use std::{
    fs, io,
    path::Path as FsPath,
    sync::Arc,
    time::{Duration, Instant},
};

use askama::Template;
use axum::{
    Form,
    extract::{Path, Query, State},
    response::{Html, IntoResponse, Redirect, Response},
};
use futures_util::{Stream, StreamExt, stream};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{sync::Mutex, task::spawn_blocking};

use super::{Error, Reply, ReplyExt, page, toast, views};
use crate::{
    App,
    db::PostState,
    logging::{error_reason, summarise_error},
    paths,
    resolver::{Post, ResolveError, extract_tweet_ids},
};

type Ctx = State<Arc<App>>;

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

async fn queue_page(app: &App) -> Reply {
    page(views::Queue { posts: app.db.queue().await? })
}

pub async fn show(State(app): Ctx) -> Reply {
    queue_page(&app).await
}

/// Looks posts up side by side; each comes out as soon as it is known.
pub(super) fn look_up(
    app: &Arc<App>,
    ids: Vec<String>,
    whole_threads: bool,
) -> impl Stream<Item = (String, Result<Vec<Post>, ResolveError>)> + use<> {
    let slots = app.settings.max_concurrent;
    let app = app.clone();
    stream::iter(ids)
        .map(move |id| {
            let app = app.clone();
            async move {
                let found = if whole_threads {
                    app.resolver.resolve_thread(&id).await
                } else {
                    app.resolver.resolve(&id).await.map(|post| vec![post])
                };
                if let Err(e) = &found {
                    log::warn!("Lookup of post {id} failed: {e}");
                }
                (id, found)
            }
        })
        .buffer_unordered(slots)
}

/// Queues a post with media. False if it is already known.
pub(super) async fn add(app: &App, post: Post) -> anyhow::Result<bool> {
    let added = app.db.add_post(post).await?;
    if added {
        app.events.queue();
    }
    Ok(added)
}

#[derive(Deserialize)]
pub struct Links {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    thread_mode: bool,
}

/// Looks up every link in the text and queues the posts that have media.
///
/// Links that failed only because the lookup service was unreachable are named
/// in the `retry` event, so the page can hand them back instead of losing them.
pub async fn ingest(State(app): Ctx, Form(links): Form<Links>) -> Reply {
    let ids = extract_tweet_ids(&links.text);
    if ids.is_empty() {
        return queue_page(&app).await.with_toast("info", "No post links found in that text.");
    }
    let (mut notice, retry) = add_links(&app, ids, links.thread_mode).await?;
    if !retry.is_empty() {
        let are = if retry.len() == 1 { " is" } else { "s are" };
        let message = notice["message"].as_str().unwrap_or_default();
        notice["message"] =
            format!("{message} {} link{are} back in the box to try again.", retry.len()).into();
    }
    queue_page(&app).await.triggering(json!({"toast": notice, "retry": retry}))
}

/// Queues the posts that have media. Returns a toast that says what became of
/// them all, and the ids that are worth another try.
///
/// Cards appear one by one as they resolve, and one bad link never costs the
/// rest of the batch.
pub(super) async fn add_links(
    app: &Arc<App>,
    ids: Vec<String>,
    whole_threads: bool,
) -> anyhow::Result<(Value, Vec<String>)> {
    let (mut added, mut duplicates, mut downloaded, mut no_media) = (0, 0, 0, 0);
    let mut downloaded_when = String::new();
    let mut failures = Vec::new();
    let mut lookups = look_up(app, ids, whole_threads);
    while let Some((id, found)) = lookups.next().await {
        let posts = match found {
            Ok(posts) => posts,
            Err(e) => {
                failures.push((id, e));
                continue;
            }
        };
        for post in posts {
            let id = post.tweet_id.clone();
            if post.media.is_empty() {
                no_media += 1;
            } else if add(app, post).await? {
                added += 1;
            } else if let Some(PostState::Downloaded(when)) = app.db.post_state(id).await? {
                downloaded += 1;
                downloaded_when = when;
            } else {
                duplicates += 1;
            }
        }
    }

    let mut parts = Vec::new();
    if added > 0 {
        parts.push(format!("Added {added} post{} to the queue.", plural(added)));
    }
    if duplicates > 0 {
        parts.push(format!("{duplicates} already queued."));
    }
    if downloaded > 0 {
        parts.push(format!(
            "{downloaded} already downloaded (on {downloaded_when}) — \
             use History → Download again to redo."
        ));
    }
    if no_media > 0 {
        parts.push(format!("{no_media} had no media."));
    }
    let mut level = if added > 0 { "success" } else { "info" };
    if !failures.is_empty() {
        level = if added > 0 { "info" } else { "error" };
        parts.push(failure_summary(&failures));
    }
    let mut notice = toast(level, parts.join(" "));
    if !failures.is_empty() {
        notice["sticky"] = Value::Bool(true); // a failure must not fade before it is read
    }
    let retry = failures
        .into_iter()
        .filter(|(_, e)| matches!(e, ResolveError::Unavailable(_)))
        .map(|(id, _)| id)
        .collect();
    Ok((notice, retry))
}

/// One sentence for however many links of a batch failed.
fn failure_summary(failures: &[(String, ResolveError)]) -> String {
    if let [(id, error)] = failures {
        return summarise_error(&format!("Adding post {id}"), &error.to_string());
    }
    let listed: Vec<String> = failures
        .iter()
        .take(5)
        .map(|(id, error)| format!("{id} ({})", error_reason(&error.to_string())))
        .collect();
    let more = match failures.len().saturating_sub(5) {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    format!(
        "{} posts failed: {}{more} — see the log file for full details.",
        failures.len(),
        listed.join(", ")
    )
}

#[derive(Deserialize)]
#[serde(default)]
#[derive(Default)]
pub struct Shared {
    url: String,
    text: String,
    title: String,
}

/// PWA share target: 'Share -> Ravenous' from the Twitter app.
pub async fn share(State(app): Ctx, Query(shared): Query<Shared>) -> Result<Redirect, Error> {
    let ids = extract_tweet_ids(&format!("{} {} {}", shared.url, shared.text, shared.title));
    let mut added = 0;
    let mut lookups = look_up(&app, ids, false);
    while let Some((_, found)) = lookups.next().await {
        for post in found.unwrap_or_default() {
            if !post.media.is_empty() && add(&app, post).await? {
                added += 1;
            }
        }
    }
    Ok(Redirect::to(&format!("/?shared={added}")))
}

pub async fn clear(State(app): Ctx) -> Reply {
    let count = app.db.clear_queue().await?;
    app.events.queue();
    app.events.history();
    let queue = queue_page(&app).await;
    if count == 0 {
        return queue
            .with_toast("info", "Nothing to clear: what is left is downloading right now.");
    }
    queue.with_toast("success", format!("Cleared {count} post{} from the queue.", plural(count)))
}

pub async fn remove(State(app): Ctx, Path(id): Path<String>) -> Reply {
    app.db.remove_post(id).await?;
    app.events.queue();
    queue_page(&app).await
}

pub async fn remove_media(State(app): Ctx, Path((id, idx)): Path<(String, i64)>) -> Reply {
    if !app.db.skip_media(id.clone(), idx).await? {
        return queue_page(&app)
            .await
            .with_toast("info", "Too late to remove that one: it is already downloading or gone.");
    }
    app.events.queue();
    let queue = queue_page(&app).await;
    if let Some(PostState::Downloaded(_)) = app.db.post_state(id).await? {
        app.events.history();
        return queue.with_toast(
            "info",
            "The rest of that post is already downloaded, so it moved to History.",
        );
    }
    queue
}

pub async fn restore_media(State(app): Ctx, Path(id): Path<String>) -> Reply {
    app.db.restore_media(id).await?;
    app.events.queue();
    queue_page(&app).await
}

#[derive(Deserialize)]
pub struct Destination {
    #[serde(default)]
    dest: String,
}

pub async fn download_all(State(app): Ctx, Form(form): Form<Destination>) -> Reply {
    let dest = form.dest.trim();
    if let Err(e) = paths::inside(&app.settings.downloads_dir, dest) {
        return queue_page(&app).await.with_toast("error", sentence(&e));
    }
    let count = app.downloader.start_batch(dest).await?;
    let queue = queue_page(&app).await;
    if count == 0 {
        return queue.with_toast("info", "Nothing pending to download.");
    }
    queue.with_toast("success", format!("Downloading {count} item{}…", plural(count)))
}

/// An error message as a sentence of its own.
pub(super) fn sentence(error: &anyhow::Error) -> String {
    let message = error.to_string();
    let mut chars = message.chars();
    let first = chars.next().map(|c| c.to_uppercase().to_string()).unwrap_or_default();
    format!("{first}{}.", chars.as_str())
}

const FOLDER_LIMIT: usize = 500;
const FOLDERS_FRESH: Duration = Duration::from_secs(30);

/// The suggestions for the folder boxes and when they were made.
#[derive(Default)]
pub struct FolderCache(Mutex<Option<(Instant, String)>>);

/// Two levels of directory names only, never a full share walk: /downloads on
/// Unraid can hold hundreds of thousands of files on spinning disks.
fn scan_folders(base: &FsPath) -> Vec<String> {
    fn subfolders(of: &FsPath) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(of)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                names.extend(entry.file_name().into_string());
            }
        }
        Ok(names)
    }
    let mut found = Vec::new();
    for name in subfolders(base).unwrap_or_default() {
        if found.len() >= FOLDER_LIMIT {
            break;
        }
        let below = subfolders(&base.join(&name)).unwrap_or_default();
        found.push(name.clone());
        found.extend(below.into_iter().map(|sub| format!("{name}/{sub}")));
    }
    found.truncate(FOLDER_LIMIT);
    found.sort();
    found
}

pub async fn folders(State(app): Ctx) -> Result<Response, Error> {
    let mut cache = app.folders.0.lock().await;
    if cache.as_ref().is_none_or(|(at, _)| at.elapsed() > FOLDERS_FRESH) {
        let base = app.settings.downloads_dir.clone();
        let names = spawn_blocking(move || scan_folders(&base)).await?;
        *cache = Some((Instant::now(), views::Folders { names }.render()?));
    }
    let options = cache.as_ref().map(|(_, options)| options.clone()).unwrap_or_default();
    Ok(Html(options).into_response())
}
