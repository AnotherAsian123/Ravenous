//! gallery-dl fallback lookup.
//!
//! Used when FxEmbed cannot see a post (NSFW/age-restricted, or the public
//! instance is down) and the user has uploaded Twitter cookies. Runs
//! `gallery-dl -j` (metadata only, no downloads) and maps the dump to a post.

use std::path::Path;

use anyhow::{Context, bail};
use serde_json::{Value, json};

use super::{MediaItem, Post, photo_url, str_of, unreadable};
use crate::tools;

/// gallery-dl's file entries are `[3, url, metadata]`.
pub fn file_entries(dump: &Value) -> impl Iterator<Item = (&str, &Value)> {
    dump.as_array()
        .into_iter()
        .flatten()
        .filter(|entry| entry[0] == 3)
        .filter_map(|entry| Some((entry[1].as_str()?, entry.get(2)?)))
}

pub fn kind_of(meta: &Value) -> &'static str {
    match meta["type"].as_str() {
        Some("video") => "video",
        Some("animated_gif") => "gif",
        _ => "photo",
    }
}

pub async fn resolve(program: &Path, cookies: &Path, tweet_id: &str) -> anyhow::Result<Post> {
    let args = [
        "-j".to_owned(),
        "--cookies".to_owned(),
        cookies.display().to_string(),
        format!("https://x.com/i/status/{tweet_id}"),
    ];
    log::info!("Running: {}", tools::printable(program, &args));
    let output = tools::run(program, &args).await?;
    if !output.status.success() {
        bail!(
            "gallery-dl exited with {}, cookies may be expired: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    parse_dump(&String::from_utf8_lossy(&output.stdout), tweet_id)
}

/// Maps a `gallery-dl -j` dump for one tweet to a post.
fn parse_dump(text: &str, tweet_id: &str) -> anyhow::Result<Post> {
    let dump: Value = serde_json::from_str(text).map_err(unreadable)?;
    let mut media = Vec::new();
    for (url, meta) in file_entries(&dump) {
        let kind = kind_of(meta);
        let (url, ext, thumbnail_url) = if kind == "photo" {
            let (orig, ext) = photo_url(url, "orig");
            (orig, ext, photo_url(url, "small").0)
        } else {
            let ext = meta["extension"].as_str().unwrap_or("mp4").to_lowercase();
            (url.to_owned(), ext, String::new())
        };
        media.push(MediaItem {
            kind: kind.to_owned(),
            url,
            ext,
            index: meta["num"].as_i64().filter(|n| *n > 0).unwrap_or(media.len() as i64 + 1),
            thumbnail_url,
            width: meta["width"].as_i64().unwrap_or(0),
            height: meta["height"].as_i64().unwrap_or(0),
            duration: 0.0,
        });
    }
    let (_, meta) =
        file_entries(&dump).last().context("gallery-dl found no media for that post")?;
    let author = if meta["author"].is_object() { &meta["author"] } else { &meta["user"] };
    let handle = str_of(&author["name"]);
    let created_at = str_of(&meta["date"]);
    Ok(Post {
        tweet_id: tweet_id.to_owned(),
        url: format!(
            "https://x.com/{}/status/{tweet_id}",
            if handle.is_empty() { "i" } else { &handle }
        ),
        author_name: str_of(&author["nick"]),
        author_handle: handle,
        text: str_of(&meta["content"]),
        created_timestamp: chrono::NaiveDateTime::parse_from_str(&created_at, "%Y-%m-%d %H:%M:%S")
            .map_or(0, |t| t.and_utc().timestamp()),
        created_at,
        possibly_sensitive: meta["sensitive"].as_bool().unwrap_or(false),
        media,
        raw: json!({"source": "gallery-dl", "entries": dump.as_array().map_or(0, Vec::len)}),
        ..Post::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dump_maps_media_and_author() {
        let meta = |kind: &str, num: i64, ext: &str| {
            json!({"tweet_id": 900, "type": kind, "num": num, "extension": ext,
                   "content": "spicy art", "date": "2026-07-01 10:00:00", "sensitive": true,
                   "author": {"name": "nsfw_artist", "nick": "NSFW Artist", "id": 42},
                   "width": 2000, "height": 3000})
        };
        let dump = json!([
            [2, {"category": "twitter", "subcategory": "tweet"}],
            [3, "https://pbs.twimg.com/media/NSFW111.jpg", meta("photo", 1, "jpg")],
            [3, "https://video.twimg.com/tweet_video/NSFW222.mp4", meta("animated_gif", 2, "mp4")],
        ]);
        let post = parse_dump(&dump.to_string(), "900").unwrap();
        assert_eq!(post.author_handle, "nsfw_artist");
        assert_eq!(post.url, "https://x.com/nsfw_artist/status/900");
        assert_eq!(post.created_timestamp, 1_782_900_000);
        assert!(post.possibly_sensitive);
        assert_eq!(post.media[0].url, "https://pbs.twimg.com/media/NSFW111?format=jpg&name=orig");
        assert_eq!((post.media[1].kind.as_str(), post.media[1].ext.as_str()), ("gif", "mp4"));
    }

    #[test]
    fn dump_without_media_is_an_error() {
        assert!(parse_dump(r#"[[2, {"category": "twitter"}]]"#, "1").is_err());
        assert!(parse_dump("not json", "1").is_err());
    }
}
