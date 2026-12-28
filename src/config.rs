//! Runtime configuration, sourced from environment variables.
//!
//! All state lives under CONFIG_DIR (Unraid: /mnt/user/appdata/ravenous -> /config)
//! and all output under DOWNLOADS_DIR (a user share -> /downloads).

use std::{env, path::PathBuf, str::FromStr, time::Duration};

#[derive(Clone, Debug)]
pub struct Settings {
    pub config_dir: PathBuf,
    pub downloads_dir: PathBuf,
    pub filename_pattern: String,
    /// Slots per kind of work: lookups, photos, videos and yt-dlp each get this many.
    pub max_concurrent: usize,
    pub resolver_url: String,
    pub watch_fetch_time: String,
    pub thumb_retention_days: u32,
    pub port: u16,
    /// Minimum gap between two post lookups, jittered up to half as much again.
    pub lookup_spacing: Duration,
    /// First back-off after a 429/5xx; each further one is four times longer.
    pub retry_base: Duration,
    pub ytdlp: PathBuf,
    pub gallery_dl: PathBuf,
    pub ffmpeg: PathBuf,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            config_dir: "/config".into(),
            downloads_dir: "/downloads".into(),
            filename_pattern: "{tweet_id}_{n}.{ext}".into(),
            max_concurrent: 2,
            resolver_url: "https://api.fxtwitter.com".into(),
            watch_fetch_time: "06:00".into(),
            thumb_retention_days: 30,
            port: 8080,
            lookup_spacing: Duration::from_millis(500),
            retry_base: Duration::from_secs(1),
            ytdlp: "yt-dlp".into(),
            gallery_dl: "gallery-dl".into(),
            ffmpeg: "ffmpeg".into(),
        }
    }
}

/// An unset, empty or unreadable value falls back to the default: a typo in the
/// Unraid template should not keep the app from starting.
fn var<T: FromStr>(name: &str, default: T) -> T {
    match env::var(name) {
        Ok(value) if !value.trim().is_empty() => value.trim().parse().unwrap_or_else(|_| {
            eprintln!("WARNING: ignoring invalid {name}={value:?}");
            default
        }),
        _ => default,
    }
}

impl Settings {
    pub fn from_env() -> Self {
        let d = Self::default();
        Self {
            config_dir: var("CONFIG_DIR", d.config_dir),
            downloads_dir: var("DOWNLOADS_DIR", d.downloads_dir),
            filename_pattern: var("FILENAME_PATTERN", d.filename_pattern),
            max_concurrent: var("MAX_CONCURRENT", d.max_concurrent).max(1),
            resolver_url: var("RESOLVER_URL", d.resolver_url).trim_end_matches('/').to_owned(),
            watch_fetch_time: var("WATCH_FETCH_TIME", d.watch_fetch_time),
            thumb_retention_days: var("THUMB_RETENTION_DAYS", d.thumb_retention_days),
            port: var("PORT", d.port),
            ..d
        }
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.config_dir.join("logs")
    }

    pub fn cookies_dir(&self) -> PathBuf {
        self.config_dir.join("cookies")
    }

    pub fn thumbs_dir(&self) -> PathBuf {
        self.config_dir.join("cache").join("thumbs")
    }

    /// Small copies of downloaded files; the ones above are the digest's.
    pub fn previews_dir(&self) -> PathBuf {
        self.config_dir.join("cache").join("previews")
    }

    pub fn db_path(&self) -> PathBuf {
        self.config_dir.join("ravenous.db")
    }

    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        for dir in [
            self.logs_dir(),
            self.cookies_dir(),
            self.thumbs_dir(),
            self.previews_dir(),
            self.downloads_dir.clone(),
        ] {
            std::fs::create_dir_all(dir)?;
        }
        Ok(())
    }
}
