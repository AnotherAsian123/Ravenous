//! Download path: photos and videos straight from X, yt-dlp for the videos that
//! need it, a sidecar JSON per file, dual-logged failures.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::anyhow;
use reqwest::header::CONTENT_TYPE;
use serde_json::{Value, json};
use tokio::{fs, sync::oneshot::Receiver, task::JoinSet};

use crate::{
    config::Settings,
    cookies::Cookies,
    db::{Db, Item},
    events::Events,
    exif,
    limiter::{Attempt, Limiter, check},
    logging::{FailureDetail, excerpt, summarise_error},
    paths,
    running::Running,
    tools::TempFile,
    video,
};

const ATTEMPTS: u32 = 4;
/// Letters of a failure's details kept for the job report. The log file has
/// all of it; a tool can print a great deal.
const DETAIL_KEPT: usize = 4_000;

pub struct Downloader {
    settings: Arc<Settings>,
    db: Db,
    events: Arc<Events>,
    running: Arc<Running>,
    client: reqwest::Client,
    cookies: Arc<Cookies>,
    photos: Limiter,
    videos: Limiter,
    /// On its own because its fixed command sleeps between requests: waiting
    /// there must not hold up anything else.
    ytdlp: Limiter,
}

impl Downloader {
    pub fn new(
        settings: Arc<Settings>,
        db: Db,
        events: Arc<Events>,
        running: Arc<Running>,
        client: reqwest::Client,
        cookies: Arc<Cookies>,
    ) -> Self {
        let limiter = || Limiter::new(settings.max_concurrent, Duration::ZERO, settings.retry_base);
        Self {
            photos: limiter(),
            videos: limiter(),
            ytdlp: limiter(),
            settings,
            db,
            events,
            running,
            client,
            cookies,
        }
    }

    /// Downloads everything pending or failed, in the background. Returns how
    /// many files that is.
    pub async fn start_batch(self: &Arc<Self>, dest: &str) -> anyhow::Result<usize> {
        paths::destination(&self.settings.downloads_dir, dest, "probe")?; // refuse before starting
        let items = self.db.claim_all().await?;
        let count = items.len();
        if count == 0 {
            return Ok(0);
        }
        let plural = if count == 1 { "" } else { "s" };
        let job = self
            .db
            .create_job("download", format!("Batch download ({count} item{plural})"))
            .await?;
        self.db.add_job_items(job, &items).await?;
        let stopped = self.running.start(job);
        self.events.queue();
        self.events.job_started();
        let (this, dest) = (self.clone(), dest.to_owned());
        tokio::spawn(async move {
            if let Err(e) = this.run_batch(job, items, dest, stopped).await {
                log::error!("Batch {job} could not be recorded: {e:?}");
            }
        });
        Ok(count)
    }

    async fn run_batch(
        self: Arc<Self>,
        job: i64,
        items: Vec<Item>,
        dest: String,
        stopped: Receiver<()>,
    ) -> anyhow::Result<()> {
        let dest: Arc<str> = dest.into();
        let mut tasks = JoinSet::new();
        let total = items.len();
        for item in items {
            let (this, dest) = (self.clone(), dest.clone());
            tasks.spawn(async move { this.download_item(job, item, &dest).await });
        }
        let mut failed = 0;
        let work = async {
            while let Some(saved) = tasks.join_next().await {
                failed += usize::from(!saved.unwrap_or(false));
            }
        };
        let mut left = 0;
        if !self.running.unless_stopped(job, stopped, work).await {
            tasks.shutdown().await; // also removes half-written files and ends tools
            left = self.db.release_items(job).await?;
        }
        let done = total - failed - left;
        let mut detail = format!("{done} downloaded");
        if failed > 0 {
            detail.push_str(&format!(", {failed} failed"));
        }
        if left > 0 {
            detail.push_str(&format!(", {left} back in the queue"));
        }
        let status = match (done, failed) {
            _ if left > 0 => "stopped",
            (_, 0) => "success",
            (0, _) => "failed",
            _ => "partial",
        };
        self.events.job(&self.db.finish_job(job, status, detail).await?);
        Ok(())
    }

    async fn download_item(&self, job: i64, item: Item, dest: &str) -> bool {
        let label = format!("{}_{}.{}", item.tweet_id, item.idx, item.ext);
        let saved = self.save(&item, dest).await;
        let (status, stored) = match &saved {
            Ok(path) => {
                log::info!("Downloaded {} -> {}", item.url, path.display());
                ("done", self.db.set_media_done(job, item.id, path.display().to_string()).await)
            }
            Err(error) => {
                let detail = FailureDetail {
                    action: &format!("{} download {label}", item.kind),
                    tweet_url: &item.post_url,
                    media_url: &item.url,
                    account: &item.author_handle,
                }
                .write(error);
                let summary = summarise_error(&format!("Downloading {label}"), &error.to_string());
                let detail = excerpt(&detail, DETAIL_KEPT);
                ("failed", self.db.set_media_failed(job, item.id, summary, detail).await)
            }
        };
        if let Err(e) = stored {
            log::error!("Could not record {label} as {status}: {e:?}");
        }
        self.events.media(item.id, status, job);
        saved.is_ok()
    }

    async fn save(&self, item: &Item, dest: &str) -> anyhow::Result<PathBuf> {
        let folder = paths::destination(&self.settings.downloads_dir, dest, &item.author_handle)?;
        fs::create_dir_all(&folder).await?;
        let raw = self.db.post_raw(item.tweet_id.clone()).await?;
        let raw: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
        let path = if item.kind == "photo" {
            let path =
                folder.join(paths::file_name(&self.settings.filename_pattern, item, &item.ext));
            self.photos.run(ATTEMPTS, || self.save_photo(item, &path)).await?;
            path
        } else {
            self.save_video(item, &raw, &folder).await?
        };
        write_sidecar(&path, item, raw).await?;
        Ok(path)
    }

    /// Videos and gifs: X's own MP4 if we know it, else the fixed yt-dlp command.
    async fn save_video(&self, item: &Item, raw: &Value, folder: &Path) -> anyhow::Result<PathBuf> {
        let stem = paths::file_stem(&self.settings.filename_pattern, item);
        if let Some(source) = video::find_source(&item.url, raw) {
            let path = folder.join(format!("{stem}.mp4"));
            let direct = video::Direct {
                client: &self.client,
                ffmpeg: &self.settings.ffmpeg,
                resume_delay: self.settings.retry_base,
            };
            match self.videos.run(ATTEMPTS, || direct.download(&source, item, &path)).await {
                Ok(()) => return Ok(path),
                Err(e) => log::warn!(
                    "Direct download of {} failed, trying yt-dlp instead: {e:?}",
                    source.url
                ),
            }
        }
        let _slot = self.ytdlp.slot().await;
        video::ytdlp(&self.settings.ytdlp, item, folder, &stem, self.cookies.file().as_deref())
            .await
    }

    async fn save_photo(&self, item: &Item, path: &Path) -> Result<(), Attempt> {
        let resp = check(self.client.get(&item.url).send().await?)?;
        let kind = resp.headers().get(CONTENT_TYPE).and_then(|v| v.to_str().ok());
        if kind.is_some_and(|k| k.starts_with("text/")) {
            return Err(anyhow!("received a web page instead of the image").into());
        }
        let photo = resp.bytes().await?;
        let tagged = exif::embed(&photo, item).unwrap_or_else(|e| {
            log::warn!("{} is saved without its date and caption: {e:#}", path.display());
            None
        });
        let part = TempFile::beside(path, ".part");
        fs::write(part.path(), tagged.as_deref().unwrap_or(&photo)).await?;
        fs::rename(part.path(), path).await?;
        Ok(())
    }
}

/// Full metadata next to the file; the database keeps the same, searchable.
async fn write_sidecar(media_path: &Path, item: &Item, raw: Value) -> anyhow::Result<()> {
    let sidecar = json!({
        "tweet_id": item.tweet_id,
        "tweet_url": item.post_url,
        "text": item.text,
        "author": {"handle": item.author_handle, "name": item.author_name},
        "created_at": item.created_at,
        "created_timestamp": item.created_timestamp,
        "downloaded_at": chrono::Utc::now().to_rfc3339(),
        "media": {
            "index": item.idx,
            "kind": item.kind,
            "source_url": item.url,
            "width": item.width,
            "height": item.height,
        },
        "raw": raw,
    });
    fs::write(media_path.with_extension("json"), serde_json::to_vec_pretty(&sidecar)?).await?;
    Ok(())
}
