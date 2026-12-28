//! Sorter: organise loose Twitter media into /downloads/<account>/ folders.
//!
//! Identification strategies run in order; the first that names an account
//! wins:
//!
//!   1. sidecar  — read the `<name>.json` written at download time
//!   2. filename — parse a tweet ID from known filename patterns and
//!      re-resolve the post to learn the author
//!
//! Always plan first (dry run), then apply the plan; apply skips anything whose
//! destination already exists.

use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
};

use anyhow::bail;
use futures_util::{StreamExt, stream};
use regex::Regex;
use serde_json::Value;
use tokio::task::spawn_blocking;

use crate::{config::Settings, db::Db, logging::FailureDetail, paths, resolver::Resolver};

const MEDIA_EXTS: [&str; 10] =
    ["jpg", "jpeg", "png", "webp", "gif", "mp4", "mkv", "webm", "mov", "m4v"];

/// Tweet IDs are long integers; 8+ digits are required to avoid random numbers.
static TWEET_ID: LazyLock<[Regex; 3]> = LazyLock::new(|| {
    [
        r"^([0-9]{8,20})_[0-9]+$",       // {tweet_id}_{n}, our default
        r"^([0-9]{8,20})$",              // bare id
        r"[^0-9]([0-9]{15,20})_[0-9]+$", // {account}_{tweet_id}_{n} etc.
    ]
    .map(|p| Regex::new(p).expect("valid pattern"))
});

pub struct Sorter {
    settings: Arc<Settings>,
    db: Db,
    resolver: Arc<Resolver>,
}

pub struct Move {
    /// File name inside the scanned folder.
    pub source: String,
    /// The account folder it belongs in; None when skipped.
    pub account: Option<String>,
    /// 'sidecar', 'resolved', or why it is skipped.
    pub reason: String,
}

enum Clue {
    Account(String),
    TweetId(String),
    Nothing,
}

fn tweet_id_in(stem: &str) -> Option<String> {
    TWEET_ID.iter().find_map(|p| Some(p.captures(stem)?[1].to_owned()))
}

fn sidecar_account(path: &Path) -> Option<String> {
    let data: Value = serde_json::from_slice(&fs::read(path.with_extension("json")).ok()?).ok()?;
    Some(data["author"]["handle"].as_str()?.to_owned()).filter(|h| !h.is_empty())
}

/// The media files directly inside a folder, by name, with what they tell.
fn scan(root: &Path) -> io::Result<Vec<(String, Clue)>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_lowercase();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        if !MEDIA_EXTS.contains(&ext.as_str()) || !path.is_file() {
            continue;
        }
        let clue = if let Some(account) = sidecar_account(&path) {
            Clue::Account(account)
        } else if let Some(id) = path.file_stem().and_then(|s| tweet_id_in(s.to_str()?)) {
            Clue::TweetId(id)
        } else {
            Clue::Nothing
        };
        found.push((name.to_owned(), clue));
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(found)
}

/// Moves a file; across disks (Unraid can place folders on different ones)
/// that means copying first.
fn move_file(from: &Path, to: &Path) -> io::Result<()> {
    match fs::rename(from, to) {
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
            if let Err(e) = fs::copy(from, to) {
                let _ = fs::remove_file(to);
                return Err(e);
            }
            fs::remove_file(from)
        }
        done => done,
    }
}

/// Moves one file and its sidecar. None if there is nothing to do.
fn relocate(source: &Path, folder: &Path) -> io::Result<Option<PathBuf>> {
    let target = folder.join(source.file_name().unwrap_or_default());
    if !source.exists() || target.exists() || source.parent() == Some(folder) {
        return Ok(None);
    }
    fs::create_dir_all(folder)?;
    move_file(source, &target)?;
    let (sidecar, sidecar_target) = (source.with_extension("json"), target.with_extension("json"));
    if sidecar.exists() && !sidecar_target.exists() {
        move_file(&sidecar, &sidecar_target)?;
    }
    Ok(Some(target))
}

impl Sorter {
    pub fn new(settings: Arc<Settings>, db: Db, resolver: Arc<Resolver>) -> Self {
        Self { settings, db, resolver }
    }

    fn root(&self, folder: &str) -> anyhow::Result<PathBuf> {
        let root = paths::inside(&self.settings.downloads_dir, folder)
            .map_err(|_| anyhow::anyhow!("folder escapes the downloads folder"))?;
        if !root.is_dir() {
            bail!("that folder does not exist");
        }
        Ok(root)
    }

    pub async fn plan(&self, folder: &str) -> anyhow::Result<Vec<Move>> {
        let root = self.root(folder)?;
        let files = spawn_blocking(move || scan(&root)).await??;

        let mut unknown: Vec<String> = files
            .iter()
            .filter_map(
                |(_, clue)| if let Clue::TweetId(id) = clue { Some(id.clone()) } else { None },
            )
            .collect();
        unknown.sort();
        unknown.dedup();
        let authors: HashMap<String, Result<String, String>> = stream::iter(unknown)
            .map(|id| async move {
                let author = self.resolver.resolve(&id).await;
                (id, author.map(|p| p.author_handle).map_err(|e| e.to_string()))
            })
            .buffer_unordered(self.settings.max_concurrent)
            .collect()
            .await;

        Ok(files
            .into_iter()
            .map(|(source, clue)| {
                let (account, reason) = match clue {
                    Clue::Account(account) => (Some(account), "sidecar".into()),
                    Clue::TweetId(id) => match &authors[&id] {
                        Ok(account) => (Some(account.clone()), "resolved".into()),
                        Err(e) => (None, format!("post could not be resolved ({e})")),
                    },
                    Clue::Nothing => (None, "no sidecar and no tweet id in the filename".into()),
                };
                Move { source, account, reason }
            })
            .collect())
    }

    /// Executes a plan. Returns (moved, skipped).
    pub async fn apply(&self, folder: &str, moves: Vec<Move>) -> anyhow::Result<(usize, usize)> {
        let root = self.root(folder)?;
        let (mut moved, mut skipped) = (0, 0);
        for planned in moves {
            let Some(account) = &planned.account else {
                skipped += 1;
                continue;
            };
            let source = root.join(&planned.source);
            let target = paths::destination(&self.settings.downloads_dir, "", account)?;
            let from = source.clone();
            match spawn_blocking(move || relocate(&from, &target)).await? {
                Ok(Some(to)) => {
                    moved += 1;
                    log::info!("Sorted {} -> {}", source.display(), to.display());
                    self.db
                        .file_moved(source.display().to_string(), to.display().to_string())
                        .await?;
                }
                Ok(None) => skipped += 1,
                Err(e) => {
                    skipped += 1;
                    let action = format!("sort {}", planned.source);
                    FailureDetail { action: &action, account, ..Default::default() }
                        .write(&e.into());
                }
            }
        }
        Ok((moved, skipped))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tweet_ids_are_found_in_known_file_names() {
        for (stem, expected) in [
            ("1234567890_1", Some("1234567890")),
            ("1234567890", Some("1234567890")),
            ("idol_1234567890123456789_2", Some("1234567890123456789")),
            ("IMG_20260101_1", None),
            ("holiday", None),
        ] {
            assert_eq!(tweet_id_in(stem).as_deref(), expected, "{stem}");
        }
    }
}
