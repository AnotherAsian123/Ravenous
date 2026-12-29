//! Small copies of downloaded files, for the carousel and the job reports.
//!
//! An original can be 4096 pixels wide, which costs a browser some 60 MB of
//! memory however small it is drawn. ffmpeg makes a copy of about 50 KB the
//! first time one is needed; copies are thrown away after THUMB_RETENTION_DAYS
//! and simply made again when someone looks.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use tokio::{fs, sync::Semaphore};

use crate::{
    config::Settings,
    tools::{self, TempFile, ToolError},
};

/// Longest side in pixels: sharp for the pictures beside the middle one, also
/// on a phone.
const SIZE: u32 = 640;
/// A page can ask for dozens at once; the server has other work to do.
const AT_ONCE: usize = 2;
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

pub struct Thumbs {
    settings: Arc<Settings>,
    slots: Semaphore,
}

fn ffmpeg_args(source: &Path, stream: &str, out: &Path) -> Vec<String> {
    // accurate_rnd: without it, the scaler of the image's own ffmpeg, which is
    // built without assembler, turns pictures into coloured stripes
    let scale = format!(
        "scale='min({SIZE},iw)':'min({SIZE},ih)':force_original_aspect_ratio=decrease\
         :flags=bicubic+accurate_rnd"
    );
    let mut args = ["-v", "error", "-nostdin", "-threads", "1", "-i"].map(String::from).to_vec();
    args.push(source.display().to_string());
    args.extend(["-map", stream, "-frames:v", "1", "-vf", &scale].map(String::from));
    args.extend(["-pix_fmt", "yuvj420p", "-q:v", "4", "-f", "mjpeg", "-y"].map(String::from));
    args.push(out.display().to_string());
    args
}

impl Thumbs {
    pub fn new(settings: Arc<Settings>) -> Self {
        Self { settings, slots: Semaphore::new(AT_ONCE) }
    }

    fn path(&self, tweet_id: &str, idx: i64) -> PathBuf {
        self.settings.previews_dir().join(format!("{tweet_id}_{idx}.jpg"))
    }

    /// The original was deleted.
    pub async fn forget(&self, tweet_id: &str, idx: i64) {
        let _ = fs::remove_file(self.path(tweet_id, idx)).await; // there may be none
    }

    /// The small copy of a post's file, made now if there is none yet.
    pub async fn of(
        &self,
        tweet_id: &str,
        idx: i64,
        kind: &str,
        source: &Path,
    ) -> anyhow::Result<PathBuf> {
        let thumb = self.path(tweet_id, idx);
        if fs::try_exists(&thumb).await? {
            return Ok(thumb);
        }
        let _slot = self.slots.acquire().await?;
        if fs::try_exists(&thumb).await? {
            return Ok(thumb); // made while this one waited
        }
        // Videos carry X's own preview picture as a second stream. The first
        // frame, often black, is only for those without one.
        let streams: &[&str] = if kind == "photo" { &["0:v:0"] } else { &["0:v:1", "0:v:0"] };
        let part = TempFile::beside(&thumb, ".part");
        let mut failure = None;
        for stream in streams {
            let args = ffmpeg_args(source, stream, part.path());
            let output = tools::run(&self.settings.ffmpeg, &args).await?;
            let made = fs::metadata(part.path()).await.is_ok_and(|file| file.len() > 0);
            if output.status.success() && made {
                fs::rename(part.path(), &thumb).await?;
                return Ok(thumb);
            }
            failure = Some(ToolError {
                message: format!("no small copy of {}", source.display()),
                command: tools::printable(&self.settings.ffmpeg, &args),
                exit_code: output.status.code(),
                output: tools::text_of(&output),
            });
        }
        Err(failure.expect("at least one stream is tried").into())
    }

    /// Deletes old copies now and then every day, for ever.
    pub async fn prune_daily(&self) {
        loop {
            match self.prune(DAY * self.settings.thumb_retention_days).await {
                Ok(0) => {}
                Ok(count) => log::info!("Removed {count} old previews"),
                Err(e) => log::warn!("Old previews could not be removed: {e:?}"),
            }
            tokio::time::sleep(DAY).await;
        }
    }

    async fn prune(&self, age: Duration) -> anyhow::Result<usize> {
        let mut removed = 0;
        let mut entries = fs::read_dir(self.settings.previews_dir()).await?;
        while let Some(entry) = entries.next_entry().await? {
            let made = entry.metadata().await?.modified()?;
            if SystemTime::now().duration_since(made).is_ok_and(|old| old >= age) {
                fs::remove_file(entry.path()).await?;
                removed += 1;
            }
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_old_copies_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings { config_dir: dir.path().into(), ..Settings::default() };
        std::fs::create_dir_all(settings.previews_dir()).unwrap();
        for (name, age) in [("old.jpg", DAY * 31), ("new.jpg", DAY * 29)] {
            let file = std::fs::File::create(settings.previews_dir().join(name)).unwrap();
            file.set_modified(SystemTime::now() - age).unwrap();
        }
        let thumbs = Thumbs::new(Arc::new(settings.clone()));
        assert_eq!(thumbs.prune(DAY * 30).await.unwrap(), 1);
        assert!(settings.previews_dir().join("new.jpg").exists());
    }
}
