//! Post lookup: FxEmbed first, gallery-dl (with cookies) as the fallback.

mod fxembed;
pub mod gallerydl;
mod urls;

use std::{fmt, sync::Arc};

use anyhow::anyhow;
use serde_json::Value;

use crate::{config::Settings, cookies::Cookies, limiter::Limiter};

pub use fxembed::{FxEmbed, photo_url};
pub use urls::{TWEET_LINK_PATTERN, extract_tweet_ids};

/// Longest thread walked upwards in thread mode.
const THREAD_LIMIT: usize = 50;
/// Attempts at one lookup before the link is handed back to the user.
const ATTEMPTS: u32 = 3;

/// Why a post could not be resolved; messages are safe to show to the user.
#[derive(Clone, Debug, PartialEq)]
pub enum ResolveError {
    /// The post does not exist (or was deleted).
    NotFound(String),
    /// The post exists but needs a logged-in session (private / NSFW).
    NeedsLogin(String),
    /// The lookup service itself failed or returned garbage: worth trying again.
    Unavailable(String),
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::NotFound(m) | Self::NeedsLogin(m) | Self::Unavailable(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for ResolveError {}

#[derive(Clone, Debug, PartialEq)]
pub struct MediaItem {
    pub kind: String, // photo | video | gif (gifs are MP4s, saved as such)
    pub url: String,  // original-quality direct URL
    pub ext: String,  // true format: jpg / png / webp / mp4
    pub index: i64,   // 1-based position within the post
    pub thumbnail_url: String,
    pub width: i64,
    pub height: i64,
    pub duration: f64,
}

#[derive(Clone, Debug, Default)]
pub struct Post {
    pub tweet_id: String,
    pub url: String,
    pub author_handle: String, // original author: retweets resolve to the original
    pub author_name: String,
    pub text: String,
    pub created_at: String,
    pub created_timestamp: i64,
    pub possibly_sensitive: bool,
    pub media: Vec<MediaItem>,
    pub reposted_by: Option<String>,
    pub replying_to: Option<String>,
    pub replying_to_status: Option<String>,
    pub raw: Value,
}

pub struct Resolver {
    fxembed: FxEmbed,
    limiter: Limiter,
    cookies: Arc<Cookies>,
    settings: Arc<Settings>,
}

impl Resolver {
    pub fn new(settings: Arc<Settings>, client: reqwest::Client, cookies: Arc<Cookies>) -> Self {
        Self {
            fxembed: FxEmbed::new(client, settings.resolver_url.clone()),
            limiter: Limiter::new(
                settings.max_concurrent,
                settings.lookup_spacing,
                settings.retry_base,
            ),
            cookies,
            settings,
        }
    }

    pub async fn resolve(&self, tweet_id: &str) -> Result<Post, ResolveError> {
        let primary = match self.primary(tweet_id).await {
            Err(e @ (ResolveError::NeedsLogin(_) | ResolveError::Unavailable(_))) => e,
            other => return other,
        };
        let Some(cookie_file) = self.cookies.file() else {
            return Err(primary);
        };
        log::info!("FxEmbed could not resolve {tweet_id} ({primary}); trying gallery-dl");
        let _slot = self.limiter.slot().await;
        gallerydl::resolve(&self.settings.gallery_dl, &cookie_file, tweet_id).await.map_err(|e| {
            log::warn!("gallery-dl fallback also failed for {tweet_id}: {e:#}");
            primary
        })
    }

    async fn primary(&self, tweet_id: &str) -> Result<Post, ResolveError> {
        self.limiter.run(ATTEMPTS, || self.fxembed.resolve(tweet_id)).await
    }

    /// The author's own reply chain ending at this post, oldest first.
    ///
    /// FxEmbed only exposes parents, so the walk goes upward; posts by other
    /// accounts are never included.
    pub async fn resolve_thread(&self, tweet_id: &str) -> Result<Vec<Post>, ResolveError> {
        let mut chain = vec![self.resolve(tweet_id).await?];
        while chain.len() < THREAD_LIMIT {
            let current = chain.last().expect("the chain starts with one post");
            let author = current.author_handle.to_lowercase();
            let parent = match (&current.replying_to_status, &current.replying_to) {
                (Some(id), Some(to)) if to.to_lowercase() == author => id.clone(),
                _ => break,
            };
            match self.primary(&parent).await {
                Ok(post) if post.author_handle.to_lowercase() == author => chain.push(post),
                Ok(_) => break,
                Err(e) => {
                    log::info!("Thread walk stopped at {parent}: {e}"); // keep what we have
                    break;
                }
            }
        }
        chain.reverse();
        Ok(chain)
    }
}

fn str_of(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn unreadable(e: impl fmt::Display) -> anyhow::Error {
    anyhow!("unreadable answer: {e}")
}
