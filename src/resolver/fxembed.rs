//! FxEmbed / FxTwitter lookup.
//!
//! Talks to a FxEmbed instance (public api.fxtwitter.com by default, RESOLVER_URL
//! to override). Notes from probing the live instance:
//!
//! - `/i/status/<id>` returns the tweet JSON, no screen name needed.
//! - Retweet links resolve to the *original* tweet; the retweeter appears in
//!   `reposted_by`. That matches our policy of crediting the original author.
//! - Missing/unavailable posts come back as an HTML embed page with HTTP 200,
//!   so "response is not JSON" must be treated as post-not-found.
//! - Photo URLs already carry `name=orig` but we normalise regardless.

use std::time::Duration;

use reqwest::Url;
use serde_json::Value;

use super::{MediaItem, Post, ResolveError, str_of};
use crate::limiter::{Attempt, is_busy, retry_after};

const TIMEOUT: Duration = Duration::from_secs(20);

pub struct FxEmbed {
    client: reqwest::Client,
    base: String,
}

impl FxEmbed {
    pub fn new(client: reqwest::Client, base: String) -> Self {
        Self { client, base }
    }

    pub async fn resolve(&self, tweet_id: &str) -> Result<Post, Attempt<ResolveError>> {
        let unreachable = |e: reqwest::Error| {
            log::debug!("Lookup of {tweet_id} failed: {e:?}");
            Attempt::Fail(ResolveError::Unavailable("could not reach the resolver".into()))
        };
        let resp = self
            .client
            .get(format!("{}/i/status/{tweet_id}", self.base))
            .timeout(TIMEOUT)
            .send()
            .await
            .map_err(unreachable)?;
        let status = resp.status();
        let wait = retry_after(&resp);
        let body = resp.text().await.map_err(unreachable)?;
        let busy = || {
            let error =
                ResolveError::Unavailable(format!("resolver returned error {}", status.as_u16()));
            Attempt::Retry(error, wait)
        };

        let Ok(mut data) = serde_json::from_str::<Value>(&body) else {
            let start: String = body.chars().take(500).collect();
            log::debug!("Resolver returned non-JSON for {tweet_id} (HTTP {status}): {start:?}");
            return Err(if is_busy(status) {
                busy()
            } else {
                Attempt::Fail(ResolveError::NotFound(
                    "post not found — it may be deleted or unavailable".into(),
                ))
            });
        };
        match data["code"].as_u64().unwrap_or(status.as_u16().into()) {
            200 if data["tweet"].is_object() => Ok(parse(data["tweet"].take())),
            401 => Err(Attempt::Fail(ResolveError::NeedsLogin(
                "post is private or age-restricted — upload Twitter cookies to access it".into(),
            ))),
            404 => Err(Attempt::Fail(ResolveError::NotFound("post does not exist".into()))),
            code => {
                log::debug!("Resolver error for {tweet_id}: {data}");
                Err(if is_busy(status) {
                    busy()
                } else {
                    Attempt::Fail(ResolveError::Unavailable(format!(
                        "resolver returned error {code}"
                    )))
                })
            }
        }
    }
}

/// Normalises a pbs.twimg.com photo URL to the given size variant.
///
/// Returns (url, true extension). The true format comes from the path extension
/// or the `format` query param, whichever is present.
pub fn photo_url(url: &str, size: &str) -> (String, String) {
    let Ok(mut parsed) = Url::parse(url) else {
        return (url.to_owned(), "jpg".into());
    };
    let mut ext = parsed.query_pairs().find(|(k, _)| k == "format").map(|(_, v)| v.to_lowercase());
    let path = parsed.path().to_owned();
    for known in ["jpg", "jpeg", "png", "webp"] {
        let Some(split) = path.len().checked_sub(known.len() + 1) else { continue };
        if path.is_char_boundary(split) && path[split..].eq_ignore_ascii_case(&format!(".{known}"))
        {
            ext.get_or_insert_with(|| known.to_owned());
            parsed.set_path(&path[..split]);
            break;
        }
    }
    let ext = match ext.as_deref() {
        None | Some("" | "jpeg") => "jpg".to_owned(),
        Some(other) => other.to_owned(),
    };
    parsed.query_pairs_mut().clear().append_pair("format", &ext).append_pair("name", size);
    (parsed.into(), ext)
}

fn video_ext(url: &str) -> String {
    let path = Url::parse(url).map(|u| u.path().to_lowercase()).unwrap_or_default();
    let name = path.rsplit('/').next().unwrap_or_default();
    name.rsplit_once('.').map_or("mp4", |(_, ext)| ext).to_owned()
}

fn parse_media(item: &Value, index: i64) -> MediaItem {
    let kind = item["type"].as_str().unwrap_or("photo");
    let source = str_of(&item["url"]);
    let (url, ext, thumbnail_url) = if kind == "photo" {
        let (url, ext) = photo_url(&source, "orig");
        (url, ext, photo_url(&source, "small").0)
    } else {
        // video | gif: both MP4s, gifs are saved as the MP4s they are
        let ext = video_ext(&source);
        (source, ext, str_of(&item["thumbnail_url"]))
    };
    MediaItem {
        kind: kind.to_owned(),
        url,
        ext,
        index,
        thumbnail_url,
        width: item["width"].as_i64().unwrap_or(0),
        height: item["height"].as_i64().unwrap_or(0),
        duration: item["duration"].as_f64().unwrap_or(0.0),
    }
}

fn parse(tweet: Value) -> Post {
    let media = &tweet["media"];
    let items: Vec<&Value> = match media["all"].as_array() {
        Some(all) => all.iter().collect(),
        None => [&media["photos"], &media["videos"]]
            .into_iter()
            .filter_map(Value::as_array)
            .flatten()
            .collect(),
    };
    let optional = |v: &Value| Some(str_of(v)).filter(|s| !s.is_empty());
    let reposted_by = match &tweet["reposted_by"] {
        Value::Object(by) => by.get("screen_name").and_then(optional),
        other => optional(other),
    };
    Post {
        tweet_id: str_of(&tweet["id"]),
        url: str_of(&tweet["url"]),
        author_handle: str_of(&tweet["author"]["screen_name"]),
        author_name: str_of(&tweet["author"]["name"]),
        text: str_of(&tweet["text"]),
        created_at: str_of(&tweet["created_at"]),
        created_timestamp: tweet["created_timestamp"].as_i64().unwrap_or(0),
        possibly_sensitive: tweet["possibly_sensitive"].as_bool().unwrap_or(false),
        media: items.into_iter().zip(1..).map(|(item, i)| parse_media(item, i)).collect(),
        reposted_by,
        replying_to: optional(&tweet["replying_to"]),
        replying_to_status: optional(&tweet["replying_to_status"]),
        raw: tweet,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Post {
        let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        let mut data: Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        parse(data["tweet"].take())
    }

    #[test]
    fn photo_post() {
        let post = fixture("fx_photo.json");
        assert_eq!(
            (post.author_handle.as_str(), post.author_name.as_str()),
            ("TheEllenShow", "The Ellen Show")
        );
        assert_eq!(post.media.len(), 1);
        let photo = &post.media[0];
        assert_eq!((photo.kind.as_str(), photo.ext.as_str(), photo.index), ("photo", "jpg", 1));
        assert_eq!(photo.url, "https://pbs.twimg.com/media/BhxWutnCEAAtEQ6?format=jpg&name=orig");
        assert_eq!(
            photo.thumbnail_url,
            "https://pbs.twimg.com/media/BhxWutnCEAAtEQ6?format=jpg&name=small"
        );
        assert_eq!(post.raw["id"], "440322224407314432");
    }

    #[test]
    fn mixed_post_keeps_true_formats_and_order() {
        let post = fixture("fx_mixed.json");
        let got: Vec<_> =
            post.media.iter().map(|m| (m.index, m.kind.as_str(), m.ext.as_str())).collect();
        assert_eq!(
            got,
            [(1, "photo", "png"), (2, "photo", "jpg"), (3, "photo", "webp"), (4, "gif", "mp4")]
        );
        assert!(post.media[..3].iter().all(|m| m.url.contains("name=orig")));
    }

    #[test]
    fn video_retweet_and_text_only_posts() {
        let video = &fixture("fx_video.json").media[0];
        assert_eq!(
            (video.kind.as_str(), video.ext.as_str(), video.duration),
            ("video", "mp4", 42.5)
        );
        assert!(video.thumbnail_url.starts_with("https://pbs.twimg.com/"));

        let retweet = fixture("fx_retweet.json");
        assert_eq!(retweet.author_handle, "original_artist"); // files go to the original author
        assert_eq!(retweet.reposted_by.as_deref(), Some("a_fan_account"));

        assert!(fixture("fx_text_only.json").media.is_empty());
    }

    #[test]
    fn photo_url_variants() {
        for (url, expected, ext) in [
            (
                "https://pbs.twimg.com/media/AAA.jpg?name=orig",
                "https://pbs.twimg.com/media/AAA?format=jpg&name=orig",
                "jpg",
            ),
            (
                "https://pbs.twimg.com/media/BBB.png",
                "https://pbs.twimg.com/media/BBB?format=png&name=orig",
                "png",
            ),
            (
                "https://pbs.twimg.com/media/CCC?format=webp&name=large",
                "https://pbs.twimg.com/media/CCC?format=webp&name=orig",
                "webp",
            ),
            (
                "https://pbs.twimg.com/media/DDD.jpeg",
                "https://pbs.twimg.com/media/DDD?format=jpg&name=orig",
                "jpg",
            ),
        ] {
            assert_eq!(photo_url(url, "orig"), (expected.to_owned(), ext.to_owned()));
        }
        assert_eq!(
            photo_url("https://pbs.twimg.com/media/AAA.jpg", "small").0,
            "https://pbs.twimg.com/media/AAA?format=jpg&name=small"
        );
        assert_eq!(photo_url("", "orig").1, "jpg");
    }
}
