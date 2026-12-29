//! Watch mode: daily metadata-only sweep of watched accounts.
//!
//! Enumerates each account's media timeline with `gallery-dl -j` (needs the
//! Twitter cookie file), caches small thumbnails locally, and records digest
//! items for the user to browse. Nothing is downloaded in original quality
//! until the user queues a post from the digest. That is the point: junky
//! fancam previews can be ignored without ever touching the library.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, bail};
use chrono::{DateTime, Days, Local, NaiveTime};
use futures_util::{StreamExt, stream};
use serde_json::Value;
use tokio::{fs, time::timeout};

use crate::{
    config::Settings,
    cookies::Cookies,
    db::{Db, DigestItem, Watched},
    events::Events,
    limiter::{Attempt, Limiter, check},
    logging::FailureDetail,
    resolver::{gallerydl, photo_url},
    running::Running,
    tools::{self, TempFile},
};

/// Newest timeline entries examined per account per run.
const FETCH_RANGE: u32 = 60;
const LONGEST_FETCH: Duration = Duration::from_secs(15 * 60);

pub struct Watcher {
    settings: Arc<Settings>,
    db: Db,
    events: Arc<Events>,
    jobs: Arc<Running>,
    client: reqwest::Client,
    cookies: Arc<Cookies>,
    thumbs: Limiter,
    running: AtomicBool,
}

#[derive(Debug, PartialEq)]
struct TimelineMedia {
    tweet_id: u64,
    idx: i64,
    kind: &'static str,
    url: String,
}

/// Maps a `gallery-dl -j` media-timeline dump to timeline media entries.
fn parse_timeline(text: &str) -> anyhow::Result<Vec<TimelineMedia>> {
    let dump: Value =
        serde_json::from_str(text).context("gallery-dl returned unreadable output")?;
    Ok(gallerydl::file_entries(&dump)
        .filter_map(|(url, meta)| {
            let id = &meta["tweet_id"];
            Some(TimelineMedia {
                tweet_id: id.as_u64().or_else(|| id.as_str()?.parse().ok())?,
                idx: meta["num"].as_i64().filter(|n| *n > 0).unwrap_or(1),
                kind: gallerydl::kind_of(meta),
                url: url.to_owned(),
            })
        })
        .collect())
}

/// The next time the clock shows `at`. A time skipped by daylight saving runs
/// the day after.
fn next_run(now: DateTime<Local>, at: NaiveTime) -> Option<DateTime<Local>> {
    (0..3)
        .filter_map(|day| {
            (now.date_naive() + Days::new(day)).and_time(at).and_local_timezone(Local).earliest()
        })
        .find(|t| *t > now)
}

impl Watcher {
    pub fn new(
        settings: Arc<Settings>,
        db: Db,
        events: Arc<Events>,
        jobs: Arc<Running>,
        client: reqwest::Client,
        cookies: Arc<Cookies>,
    ) -> Self {
        Self {
            thumbs: Limiter::new(settings.max_concurrent, Duration::ZERO, settings.retry_base),
            settings,
            db,
            events,
            jobs,
            client,
            cookies,
            running: AtomicBool::new(false),
        }
    }

    /// Fetches the digest every day at WATCH_FETCH_TIME, for ever.
    pub async fn run_daily(&self) {
        let time = &self.settings.watch_fetch_time;
        let Ok(at) = NaiveTime::parse_from_str(time, "%H:%M") else {
            log::error!("Invalid WATCH_FETCH_TIME {time:?}, daily watch fetch disabled");
            return;
        };
        log::info!("Watch fetch scheduled daily at {time}");
        while let Some(next) = next_run(Local::now(), at) {
            // Short naps: the server may sleep or its clock may be corrected
            while let Ok(left) = (next - Local::now()).to_std() {
                if left.is_zero() {
                    break;
                }
                tokio::time::sleep(left.min(Duration::from_secs(600))).await;
            }
            self.fetch_all().await;
        }
    }

    pub async fn fetch_all(&self) {
        if self.running.swap(true, Ordering::SeqCst) {
            log::info!("Watch fetch already running; skipping");
            return;
        }
        if let Err(e) = self.fetch_accounts().await {
            log::error!("Watch fetch failed: {e:?}");
        }
        self.running.store(false, Ordering::SeqCst);
    }

    async fn fetch_accounts(&self) -> anyhow::Result<()> {
        let accounts = self.db.watched_accounts().await?;
        if accounts.is_empty() {
            log::info!("Watch fetch: no watched accounts");
            return Ok(());
        }
        let plural = |n: usize| if n == 1 { "" } else { "s" };
        let count = accounts.len();
        let job = self
            .db
            .create_job("watch", format!("Watch fetch ({count} account{})", plural(count)))
            .await?;
        self.events.job_started();
        if self.cookies.file().is_none() {
            let detail = "Twitter cookies required — upload them in Settings".into();
            self.events.job(&self.db.finish_job(job, "failed", detail).await?);
            return Ok(());
        }

        let stopped = self.jobs.start(job);
        let (mut new, mut failures) = (0, 0);
        let work = async {
            for account in &accounts {
                match self.fetch_account(account).await {
                    Ok(added) => new += added,
                    Err(e) => {
                        failures += 1;
                        let action = format!("watch fetch @{}", account.handle);
                        FailureDetail {
                            action: &action,
                            account: &account.handle,
                            ..Default::default()
                        }
                        .write(&e);
                    }
                }
            }
        };
        let finished = self.jobs.unless_stopped(job, stopped, work).await;
        if let Err(e) = self.prune().await {
            log::warn!("Old digest thumbnails could not be removed: {e:?}");
        }

        let status = match failures {
            _ if !finished => "stopped",
            0 => "success",
            n if n == count => "failed",
            _ => "partial",
        };
        let mut detail = format!("{new} new item{}", plural(new));
        if failures > 0 {
            detail.push_str(&format!(", {failures} account{} failed", plural(failures)));
        }
        self.events.job(&self.db.finish_job(job, status, detail).await?);
        self.events.digest();
        Ok(())
    }

    async fn fetch_account(&self, account: &Watched) -> anyhow::Result<usize> {
        let handle = &account.handle;
        let cookies = self.cookies.file().context("the Twitter cookies were deleted")?;
        let program = &self.settings.gallery_dl;
        let args = [
            "-j".to_owned(),
            "--cookies".to_owned(),
            cookies.display().to_string(),
            "--range".to_owned(),
            format!("1-{FETCH_RANGE}"),
            format!("https://x.com/{handle}/media"),
        ];
        log::info!("Running: {}", tools::printable(program, &args));
        let output = timeout(LONGEST_FETCH, tools::run(program, &args))
            .await
            .context("gallery-dl did not finish in time")??;
        if !output.status.success() {
            let message = String::from_utf8_lossy(&output.stderr);
            bail!("gallery-dl stopped with {} for @{handle}: {}", output.status, message.trim());
        }

        let last_seen: u64 = account.last_tweet_id.parse().unwrap_or(0);
        let mut media = parse_timeline(&String::from_utf8_lossy(&output.stdout))?;
        media.retain(|m| m.tweet_id > last_seen);
        let Some(newest) = media.iter().map(|m| m.tweet_id).max() else {
            log::info!("Watch fetch @{handle}: nothing new");
            return Ok(0);
        };
        let today = Local::now().format("%Y-%m-%d").to_string();
        let items: Vec<DigestItem> = stream::iter(media)
            .map(|m| self.digest_item(handle, &today, m))
            .buffered(self.settings.max_concurrent)
            .collect()
            .await;
        let added = self.db.add_digest_items(items).await?;
        self.db.set_last_tweet(handle.clone(), newest.to_string()).await?;
        log::info!("Watch fetch @{handle}: {added} new digest items");
        Ok(added)
    }

    async fn digest_item(&self, handle: &str, today: &str, m: TimelineMedia) -> DigestItem {
        let mut item = DigestItem {
            handle: handle.to_owned(),
            tweet_id: m.tweet_id.to_string(),
            idx: m.idx,
            kind: m.kind.to_owned(),
            tweet_url: format!("https://x.com/{handle}/status/{}", m.tweet_id),
            fetched_date: today.to_owned(),
            ..DigestItem::default()
        };
        if m.kind == "photo" {
            item.preview_url = photo_url(&m.url, "medium").0;
            let source = photo_url(&m.url, "small").0;
            let name = format!("{}_{}.jpg", m.tweet_id, m.idx);
            match self.cache_thumb(&source, &name).await {
                Ok(()) => item.thumb_path = name,
                Err(e) => log::warn!("Thumbnail cache failed for {source}: {e:#}"),
            }
        }
        item
    }

    /// Stores the small preview locally; digest tiles never hotlink.
    async fn cache_thumb(&self, url: &str, name: &str) -> anyhow::Result<()> {
        let path = self.settings.thumbs_dir().join(name);
        if fs::try_exists(&path).await? {
            return Ok(());
        }
        let image = self
            .thumbs
            .run(4, || async {
                Ok::<_, Attempt>(check(self.client.get(url).send().await?)?.bytes().await?)
            })
            .await?;
        let part = TempFile::beside(&path, ".part");
        fs::write(part.path(), &image).await?;
        fs::rename(part.path(), &path).await?;
        Ok(())
    }

    async fn prune(&self) -> anyhow::Result<()> {
        let days = Days::new(self.settings.thumb_retention_days.into());
        let cutoff = Local::now().date_naive() - days;
        let thumbs = self.db.prune_digest(cutoff.format("%Y-%m-%d").to_string()).await?;
        self.delete_thumbs(thumbs).await;
        Ok(())
    }

    /// Stops watching an account and clears its part of the digest.
    pub async fn unwatch(&self, handle: &str) -> anyhow::Result<()> {
        let thumbs = self.db.remove_watch(handle.to_owned()).await?;
        self.delete_thumbs(thumbs).await;
        Ok(())
    }

    async fn delete_thumbs(&self, names: Vec<String>) {
        for name in names.iter().filter(|name| !name.is_empty()) {
            let _ = fs::remove_file(self.settings.thumbs_dir().join(name)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn timeline_entries_are_mapped() {
        let entry = |url: &str, id: Value, kind: &str, num: i64| json!([3, url, {"tweet_id": id, "type": kind, "num": num}]);
        let dump = json!([
            [2, {"category": "twitter"}],
            entry("https://pbs.twimg.com/media/A.jpg", json!(2000), "photo", 1),
            entry("https://video.twimg.com/v.mp4", json!("1500"), "video", 1),
            [3, "https://pbs.twimg.com/media/B.jpg", {"type": "photo"}],
        ]);
        let items = parse_timeline(&dump.to_string()).unwrap();
        let got: Vec<_> = items.iter().map(|m| (m.tweet_id, m.idx, m.kind)).collect();
        assert_eq!(got, [(2000, 1, "photo"), (1500, 1, "video")]);
        assert!(parse_timeline("not json").is_err());
        assert!(parse_timeline("[]").unwrap().is_empty());
    }

    #[test]
    fn the_next_run_is_today_or_tomorrow() {
        let now = Local::now();
        let soon = next_run(now, now.time() + chrono::Duration::minutes(1)).unwrap();
        assert!(soon > now && soon - now < chrono::Duration::hours(26));
        let tomorrow = next_run(now, now.time()).unwrap();
        assert!(tomorrow > now && tomorrow - now > chrono::Duration::hours(22));
    }
}
