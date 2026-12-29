//! SQLite persistence (single file in CONFIG_DIR, survives restarts).
//!
//! The file is shared with Ravenous 1.x: everything added here is a column,
//! table, index or trigger the old version ignores, so going back stays possible.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use anyhow::Context;
use chrono::{DateTime, Local, NaiveDateTime};
use rusqlite::{Connection, OptionalExtension, Row, named_params, params};

use crate::resolver::Post;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS posts (
    tweet_id TEXT PRIMARY KEY,
    url TEXT NOT NULL,
    author_handle TEXT NOT NULL,
    author_name TEXT NOT NULL DEFAULT '',
    text TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL DEFAULT '',
    created_timestamp INTEGER NOT NULL DEFAULT 0,
    possibly_sensitive INTEGER NOT NULL DEFAULT 0,
    reposted_by TEXT,
    raw_json TEXT NOT NULL DEFAULT '{}',
    added_at TEXT NOT NULL DEFAULT (datetime('now'))
);

-- status: pending -> downloading -> done | failed, or 'skipped' when the user
-- removes that one item from the queue. Skipped rows are kept, not deleted:
-- yt-dlp's -I number is counted from a post's rows (see CLAIMED), so a missing
-- one would make later videos fetch the wrong clip.
CREATE TABLE IF NOT EXISTS media_items (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    tweet_id TEXT NOT NULL REFERENCES posts(tweet_id) ON DELETE CASCADE,
    idx INTEGER NOT NULL,
    kind TEXT NOT NULL,
    url TEXT NOT NULL,
    ext TEXT NOT NULL,
    thumbnail_url TEXT NOT NULL DEFAULT '',
    width INTEGER NOT NULL DEFAULT 0,
    height INTEGER NOT NULL DEFAULT 0,
    duration REAL NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'pending',
    dest_path TEXT NOT NULL DEFAULT '',
    error_summary TEXT NOT NULL DEFAULT '',
    finished_at TEXT,
    UNIQUE (tweet_id, idx)
);

CREATE TABLE IF NOT EXISTS watched_accounts (
    handle TEXT PRIMARY KEY,
    added_at TEXT NOT NULL DEFAULT (datetime('now')),
    last_tweet_id TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS digest_items (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    handle TEXT NOT NULL,
    tweet_id TEXT NOT NULL,
    idx INTEGER NOT NULL,
    kind TEXT NOT NULL,
    thumb_path TEXT NOT NULL DEFAULT '',
    preview_url TEXT NOT NULL DEFAULT '',
    tweet_url TEXT NOT NULL DEFAULT '',
    fetched_date TEXT NOT NULL,
    queued INTEGER NOT NULL DEFAULT 0,
    UNIQUE (tweet_id, idx)
);

CREATE TABLE IF NOT EXISTS jobs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL,
    label TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'running',
    detail TEXT NOT NULL DEFAULT '',
    started_at TEXT NOT NULL DEFAULT (datetime('now')),
    finished_at TEXT,
    seen INTEGER NOT NULL DEFAULT 0
);

-- What each download job did with each file, for its report. A record of its
-- own, because the file may since have been retried by a later job, or its post
-- removed. status: downloading -> done | failed, or 'stopped' by the user, or
-- 'interrupted' by a restart.
CREATE TABLE IF NOT EXISTS job_items (
    job_id INTEGER NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    media_id INTEGER NOT NULL,
    tweet_id TEXT NOT NULL,
    idx INTEGER NOT NULL,
    kind TEXT NOT NULL,
    author_handle TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'downloading',
    dest_path TEXT NOT NULL DEFAULT '',
    error_summary TEXT NOT NULL DEFAULT '',
    error_detail TEXT NOT NULL DEFAULT '',
    finished_at TEXT,
    PRIMARY KEY (job_id, media_id)
);
";

/// `posts.downloaded_at` is set exactly while a post belongs in History: nothing
/// left to download and at least one file saved. A trigger keeps it right for
/// every way an item can change, so History is a walk along one index instead
/// of a look at every post ever downloaded.
const DOWNLOADED_AT: &str = "
    SELECT CASE WHEN SUM(status NOT IN ('done', 'skipped')) = 0
                THEN MAX(CASE WHEN status = 'done' THEN COALESCE(finished_at, '') END) END
    FROM media_items WHERE tweet_id = ";

const NOW: &str = "strftime('%Y-%m-%d %H:%M:%f', 'now')";
const JOBS_CAP: i64 = 500;

/// Jobs with the number of files they have, saved and could not save.
const JOB: &str = "
    SELECT j.id, j.kind, j.label, j.status, j.detail, j.started_at, j.finished_at,
           COUNT(i.media_id), COALESCE(SUM(i.status = 'done'), 0),
           COALESCE(SUM(i.status = 'failed'), 0)
    FROM jobs j LEFT JOIN job_items i ON i.job_id = j.id";

/// Queued items with their post, for the downloader. `?1` is a JSON list of ids.
const CLAIMED: &str = "
    SELECT m.id, m.tweet_id, m.idx, m.kind, m.url, m.ext, m.thumbnail_url, m.width, m.height,
           p.author_handle, p.author_name, p.text, p.created_at, p.created_timestamp, p.url,
           (SELECT COUNT(*) FROM media_items v
            WHERE v.tweet_id = m.tweet_id AND v.kind != 'photo' AND v.idx <= m.idx)
    FROM media_items m JOIN posts p ON p.tweet_id = m.tweet_id
    WHERE m.id IN (SELECT value FROM json_each(?1))
    ORDER BY p.added_at, p.tweet_id, m.idx";

/// Removes a post that has nothing but skipped items left.
const DROP_EMPTY: &str = "
    DELETE FROM posts WHERE tweet_id = ?1 AND NOT EXISTS
    (SELECT 1 FROM media_items WHERE tweet_id = ?1 AND status != 'skipped')";

/// Posts columns for list views: raw_json (the full API payload, kilobytes per
/// row) is deliberately excluded, nothing in the UI renders it.
const CARD: &str = "tweet_id, url, author_handle, author_name, text, reposted_by, downloaded_at";

/// One file to download, with everything about its post that ends up on disk.
#[derive(Clone, Debug, Default)]
pub struct Item {
    pub id: i64,
    pub tweet_id: String,
    pub idx: i64,
    pub kind: String,
    pub url: String,
    pub ext: String,
    pub thumbnail_url: String,
    pub width: i64,
    pub height: i64,
    pub author_handle: String,
    pub author_name: String,
    pub text: String,
    pub created_at: String,
    pub created_timestamp: i64,
    pub post_url: String,
    /// Position among the post's videos and gifs, as yt-dlp counts them.
    pub video_number: i64,
}

#[derive(Clone, Debug)]
pub struct Media {
    pub id: i64,
    pub idx: i64,
    pub kind: String,
    pub url: String,
    pub ext: String,
    pub thumbnail_url: String,
    pub width: i64,
    pub height: i64,
    pub status: String,
    pub dest_path: String,
}

/// A post as the Queue and History lists show it.
#[derive(Clone, Debug)]
pub struct Card {
    pub tweet_id: String,
    pub url: String,
    pub author_handle: String,
    pub author_name: String,
    pub text: String,
    pub reposted_by: Option<String>,
    pub downloaded_at: String,
    pub media: Vec<Media>,
    /// Items the user removed from the queue.
    pub skipped: usize,
}

#[derive(Clone, Debug)]
pub struct Job {
    pub id: i64,
    pub kind: String,
    pub label: String,
    pub status: String,
    pub detail: String,
    pub started: Option<DateTime<Local>>,
    /// None while it runs.
    pub finished: Option<DateTime<Local>>,
    pub total: i64,
    pub done: i64,
    pub failed: i64,
}

#[derive(Clone, Debug)]
pub struct SavedFile {
    pub kind: String,
    pub path: PathBuf,
    /// It is being downloaded again right now.
    pub busy: bool,
}

/// What a download job did with one file.
#[derive(Clone, Debug)]
pub struct JobItem {
    pub tweet_id: String,
    pub idx: i64,
    pub kind: String,
    pub author_handle: String,
    pub status: String,
    pub dest_path: String,
    pub error_summary: String,
    pub error_detail: String,
    pub finished: Option<DateTime<Local>>,
    /// Empty if the post has been removed since.
    pub text: String,
    /// The file has been deleted since, or its post removed.
    pub gone: bool,
}

#[derive(Clone, Debug)]
pub struct Watched {
    pub handle: String,
    pub last_tweet_id: String,
}

#[derive(Clone, Debug, Default)]
pub struct DigestItem {
    pub id: i64,
    pub handle: String,
    pub tweet_id: String,
    pub idx: i64,
    pub kind: String,
    pub thumb_path: String,
    pub preview_url: String,
    pub tweet_url: String,
    pub fetched_date: String,
    pub queued: bool,
}

/// Is a known post fully downloaded, and when?
#[derive(Debug, PartialEq)]
pub enum PostState {
    Queued,
    Downloaded(String),
}

type Sql<T> = rusqlite::Result<T>;

#[derive(Clone)]
pub struct Db(Arc<Mutex<Connection>>);

/// Stored times are UTC; people read them in their own time zone.
fn local(utc: &str) -> Option<DateTime<Local>> {
    let time = NaiveDateTime::parse_from_str(utc, "%Y-%m-%d %H:%M:%S%.f").ok()?;
    Some(time.and_utc().with_timezone(&Local))
}

fn local_time(utc: &str) -> String {
    local(utc).map_or_else(|| utc.to_owned(), |t| t.format("%Y-%m-%d %H:%M").to_string())
}

/// Which part of History to show; empty fields leave nothing out.
#[derive(Clone, Debug, Default)]
pub struct Filter {
    pub search: String,
    pub account: String,
    /// "images" or "videos", GIFs among them
    pub kind: String,
}

impl Filter {
    pub fn is_empty(&self) -> bool {
        self.search.trim().is_empty() && self.account.is_empty() && self.kind.is_empty()
    }

    fn shows(&self, kind: &str) -> bool {
        self.kind.is_empty() || (kind == "photo") == (self.kind == "images")
    }

    /// The search text as a LIKE pattern.
    fn like(&self) -> String {
        let mut like = String::from("%");
        for c in self.search.trim().chars() {
            if matches!(c, '%' | '_' | '\\') {
                like.push('\\'); // handles are full of underscores
            }
            like.push(c);
        }
        like + "%"
    }

    /// The condition for a post; `:like`, `:account` and `:kind` are always used.
    fn posts(&self) -> String {
        let search = if self.search.trim().is_empty() {
            ":like != ''"
        } else {
            "(author_handle LIKE :like ESCAPE '\\' OR author_name LIKE :like ESCAPE '\\'
              OR text LIKE :like ESCAPE '\\' OR tweet_id LIKE :like ESCAPE '\\')"
        };
        format!(
            "downloaded_at IS NOT NULL AND {search}
             AND (:account = '' OR author_handle = :account COLLATE NOCASE)
             AND (:kind = '' OR EXISTS (SELECT 1 FROM media_items
                  WHERE tweet_id = posts.tweet_id AND status = 'done' AND {KIND}))"
        )
    }
}

/// The condition for a file of the kind a [`Filter`] asks for.
const KIND: &str = "(:kind = '' OR (kind = 'photo') = (:kind = 'images'))";

fn json_list<T: serde::Serialize>(values: &[T]) -> String {
    serde_json::to_string(values).expect("plain lists always serialise")
}

fn card(row: &Row) -> Sql<Card> {
    Ok(Card {
        tweet_id: row.get(0)?,
        url: row.get(1)?,
        author_handle: row.get(2)?,
        author_name: row.get(3)?,
        text: row.get(4)?,
        reposted_by: row.get(5)?,
        downloaded_at: local_time(&row.get::<_, Option<String>>(6)?.unwrap_or_default()),
        media: Vec::new(),
        skipped: 0,
    })
}

fn job(row: &Row) -> Sql<Job> {
    Ok(Job {
        id: row.get(0)?,
        kind: row.get(1)?,
        label: row.get(2)?,
        status: row.get(3)?,
        detail: row.get(4)?,
        started: local(row.get_ref(5)?.as_str()?),
        finished: row.get::<_, Option<String>>(6)?.as_deref().and_then(local),
        total: row.get(7)?,
        done: row.get(8)?,
        failed: row.get(9)?,
    })
}

fn attach_media(db: &Connection, mut cards: Vec<Card>) -> Sql<Vec<Card>> {
    if cards.is_empty() {
        return Ok(cards);
    }
    let ids: Vec<&str> = cards.iter().map(|c| c.tweet_id.as_str()).collect();
    let ids = json_list(&ids);
    let at: HashMap<String, usize> =
        cards.iter().enumerate().map(|(i, c)| (c.tweet_id.clone(), i)).collect();
    let mut query = db.prepare_cached(
        "SELECT tweet_id, id, idx, kind, url, ext, thumbnail_url, width, height, status, dest_path
         FROM media_items WHERE tweet_id IN (SELECT value FROM json_each(?)) ORDER BY tweet_id, idx",
    )?;
    let mut rows = query.query([ids])?;
    while let Some(row) = rows.next()? {
        let card = &mut cards[at[row.get_ref(0)?.as_str()?]];
        let status: String = row.get(9)?;
        if status == "skipped" {
            card.skipped += 1;
            continue;
        }
        card.media.push(Media {
            id: row.get(1)?,
            idx: row.get(2)?,
            kind: row.get(3)?,
            url: row.get(4)?,
            ext: row.get(5)?,
            thumbnail_url: row.get(6)?,
            width: row.get(7)?,
            height: row.get(8)?,
            status,
            dest_path: row.get(10)?,
        });
    }
    Ok(cards)
}

fn migrate(db: &Connection) -> Sql<()> {
    db.execute_batch(SCHEMA)?;
    let known = db
        .prepare("SELECT 1 FROM pragma_table_info('posts') WHERE name = 'downloaded_at'")?
        .exists([])?;
    if !known {
        db.execute_batch(&format!(
            "BEGIN;
             ALTER TABLE posts ADD COLUMN downloaded_at TEXT;
             UPDATE posts SET downloaded_at = ({DOWNLOADED_AT} posts.tweet_id);
             COMMIT;"
        ))?;
    }
    db.execute_batch(&format!(
        "CREATE INDEX IF NOT EXISTS posts_downloaded ON posts(downloaded_at, tweet_id)
             WHERE downloaded_at IS NOT NULL;
         CREATE INDEX IF NOT EXISTS media_open ON media_items(tweet_id)
             WHERE status NOT IN ('done', 'skipped');
         CREATE TRIGGER IF NOT EXISTS media_changed AFTER UPDATE OF status, finished_at ON media_items
         BEGIN
             UPDATE posts SET downloaded_at = ({DOWNLOADED_AT} NEW.tweet_id)
             WHERE tweet_id = NEW.tweet_id;
         END;"
    ))
}

/// Whatever was running when the app last stopped will never finish on its own.
fn recover(db: &Connection) -> Sql<()> {
    let items =
        db.execute("UPDATE media_items SET status = 'pending' WHERE status = 'downloading'", [])?;
    db.execute("UPDATE job_items SET status = 'interrupted' WHERE status = 'downloading'", [])?;
    db.execute(
        "UPDATE jobs SET status = 'failed', finished_at = datetime('now'),
         detail = CASE kind WHEN 'download' THEN 'Interrupted by a restart; the rest is back in the queue'
                            ELSE 'Interrupted by a restart' END
         WHERE finished_at IS NULL",
        [],
    )?;
    if items > 0 {
        log::info!("{items} interrupted downloads are back in the queue");
    }
    Ok(())
}

impl Db {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let db = Connection::open(path)
            .with_context(|| format!("could not open the database {}", path.display()))?;
        // WAL + NORMAL: a crash of the app loses nothing; a power cut can only
        // lose the last moments, never damage the file
        db.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;",
        )?;
        db.set_prepared_statement_cache_capacity(64);
        migrate(&db).context("could not prepare the database")?;
        recover(&db)?;
        Ok(Self(Arc::new(Mutex::new(db))))
    }

    /// Runs one short piece of database work off the async threads.
    async fn run<T, F>(&self, work: F) -> anyhow::Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Sql<T> + Send + 'static,
    {
        let db = self.0.clone();
        let result = tokio::task::spawn_blocking(move || {
            // A panic elsewhere rolls its transaction back; the data is still good
            work(&mut db.lock().unwrap_or_else(|poisoned| poisoned.into_inner()))
        });
        Ok(result.await??)
    }

    // -- queue ---------------------------------------------------------------

    /// Stores a resolved post and its media. False if already known.
    pub async fn add_post(&self, post: Post) -> anyhow::Result<bool> {
        self.run(move |db| {
            let tx = db.transaction()?;
            let added = tx
                .prepare_cached(
                    "INSERT OR IGNORE INTO posts
                     (tweet_id, url, author_handle, author_name, text, created_at,
                      created_timestamp, possibly_sensitive, reposted_by, raw_json)
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                )?
                .execute(params![
                    post.tweet_id,
                    post.url,
                    post.author_handle,
                    post.author_name,
                    post.text,
                    post.created_at,
                    post.created_timestamp,
                    post.possibly_sensitive,
                    post.reposted_by,
                    post.raw.to_string(),
                ])?;
            if added == 0 {
                return Ok(false);
            }
            for m in &post.media {
                tx.prepare_cached(
                    "INSERT INTO media_items
                     (tweet_id, idx, kind, url, ext, thumbnail_url, width, height, duration)
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                )?
                .execute(params![
                    post.tweet_id,
                    m.index,
                    m.kind,
                    m.url,
                    m.ext,
                    m.thumbnail_url,
                    m.width,
                    m.height,
                    m.duration,
                ])?;
            }
            tx.commit()?;
            Ok(true)
        })
        .await
    }

    pub async fn remove_post(&self, tweet_id: String) -> anyhow::Result<()> {
        self.run(move |db| db.execute("DELETE FROM posts WHERE tweet_id = ?", [tweet_id]).map(drop))
            .await
    }

    /// Takes one item out of the queue, leaving the rest of its post.
    ///
    /// False if it can no longer be removed (already downloading, downloaded or
    /// gone). Removing the last item left removes the post itself.
    pub async fn skip_media(&self, tweet_id: String, idx: i64) -> anyhow::Result<bool> {
        self.run(move |db| {
            let tx = db.transaction()?;
            let skipped = tx.execute(
                "UPDATE media_items SET status = 'skipped', error_summary = '', finished_at = NULL
                 WHERE tweet_id = ? AND idx = ? AND status IN ('pending', 'failed')",
                params![tweet_id, idx],
            )?;
            if skipped > 0 {
                tx.execute(DROP_EMPTY, [&tweet_id])?;
            }
            tx.commit()?;
            Ok(skipped > 0)
        })
        .await
    }

    /// Empties the queue, except for what is downloading right now. Returns how
    /// many posts it touched.
    ///
    /// Files that are on the disk stay in History: those of a post that was only
    /// partly downloaded, and those waiting to be downloaded again.
    pub async fn clear_queue(&self) -> anyhow::Result<usize> {
        self.run(|db| {
            let tx = db.transaction()?;
            let mut posts: Vec<String> = tx
                .prepare(&format!(
                    "UPDATE media_items SET error_summary = '',
                     status = CASE dest_path WHEN '' THEN 'skipped' ELSE 'done' END,
                     finished_at = CASE dest_path WHEN '' THEN NULL ELSE COALESCE(
                         (SELECT MAX(i.finished_at) FROM job_items i
                          WHERE i.media_id = media_items.id AND i.status = 'done'), {NOW}) END
                     WHERE status IN ('pending', 'failed') RETURNING tweet_id"
                ))?
                .query_map([], |r| r.get(0))?
                .collect::<Sql<_>>()?;
            posts.sort();
            posts.dedup();
            for post in &posts {
                tx.prepare_cached(DROP_EMPTY)?.execute([post])?;
            }
            tx.commit()?;
            Ok(posts.len())
        })
        .await
    }

    /// Puts a post's removed items back in the queue.
    pub async fn restore_media(&self, tweet_id: String) -> anyhow::Result<()> {
        self.run(move |db| {
            db.execute(
                "UPDATE media_items SET status = 'pending' WHERE tweet_id = ? AND status = 'skipped'",
                [tweet_id],
            )
            .map(drop)
        })
        .await
    }

    /// Posts with work left, newest first.
    ///
    /// Fully-downloaded posts linger while a download batch is still running:
    /// the UI keeps them still mid-batch, then sweeps them into History in one
    /// animation when the batch's job completes.
    pub async fn queue(&self) -> anyhow::Result<Vec<Card>> {
        self.run(|db| {
            let cards = db
                .prepare_cached(&format!(
                    "SELECT {CARD} FROM posts
                     WHERE tweet_id IN (SELECT tweet_id FROM media_items
                                        WHERE status NOT IN ('done', 'skipped'))
                        OR downloaded_at >= (SELECT MIN(started_at) FROM jobs
                                             WHERE kind = 'download' AND finished_at IS NULL)
                     ORDER BY added_at DESC, tweet_id DESC"
                ))?
                .query_map([], card)?
                .collect::<Sql<_>>()?;
            attach_media(db, cards)
        })
        .await
    }

    // -- downloads -----------------------------------------------------------

    /// Marks everything pending or failed as downloading and returns it.
    ///
    /// One statement, so an item removed at the same moment is either claimed
    /// or gone, and two devices pressing "Download all" never share an item.
    pub async fn claim_all(&self) -> anyhow::Result<Vec<Item>> {
        self.run(|db| {
            let tx = db.transaction()?;
            let ids: Vec<i64> = tx
                .prepare_cached(
                    "UPDATE media_items SET status = 'downloading', error_summary = ''
                     WHERE status IN ('pending', 'failed') RETURNING id",
                )?
                .query_map([], |r| r.get(0))?
                .collect::<Sql<_>>()?;
            let items = tx
                .prepare_cached(CLAIMED)?
                .query_map([json_list(&ids)], |r| {
                    Ok(Item {
                        id: r.get(0)?,
                        tweet_id: r.get(1)?,
                        idx: r.get(2)?,
                        kind: r.get(3)?,
                        url: r.get(4)?,
                        ext: r.get(5)?,
                        thumbnail_url: r.get(6)?,
                        width: r.get(7)?,
                        height: r.get(8)?,
                        author_handle: r.get(9)?,
                        author_name: r.get(10)?,
                        text: r.get(11)?,
                        created_at: r.get(12)?,
                        created_timestamp: r.get(13)?,
                        post_url: r.get(14)?,
                        video_number: r.get(15)?,
                    })
                })?
                .collect::<Sql<_>>()?;
            tx.commit()?;
            Ok(items)
        })
        .await
    }

    /// The full API payload of a post, fetched only when a file needs it.
    pub async fn post_raw(&self, tweet_id: String) -> anyhow::Result<String> {
        self.run(move |db| {
            db.prepare_cached("SELECT raw_json FROM posts WHERE tweet_id = ?")?
                .query_row([tweet_id], |r| r.get(0))
                .optional()
                .map(|raw| raw.unwrap_or_else(|| "{}".into()))
        })
        .await
    }

    pub async fn set_media_done(&self, job: i64, id: i64, dest_path: String) -> anyhow::Result<()> {
        self.run(move |db| {
            let tx = db.transaction()?;
            tx.prepare_cached(&format!(
                "UPDATE media_items SET status = 'done', dest_path = ?, error_summary = '',
                 finished_at = {NOW} WHERE id = ?"
            ))?
            .execute(params![dest_path, id])?;
            tx.prepare_cached(&format!(
                "UPDATE job_items SET status = 'done', dest_path = ?, finished_at = {NOW}
                 WHERE job_id = ? AND media_id = ?"
            ))?
            .execute(params![dest_path, job, id])?;
            tx.commit()
        })
        .await
    }

    pub async fn set_media_failed(
        &self,
        job: i64,
        id: i64,
        summary: String,
        detail: String,
    ) -> anyhow::Result<()> {
        self.run(move |db| {
            let tx = db.transaction()?;
            tx.prepare_cached(&format!(
                "UPDATE media_items SET status = 'failed', error_summary = ?,
                 finished_at = {NOW} WHERE id = ?"
            ))?
            .execute(params![summary, id])?;
            tx.prepare_cached(&format!(
                "UPDATE job_items SET status = 'failed', error_summary = ?, error_detail = ?,
                 finished_at = {NOW} WHERE job_id = ? AND media_id = ?"
            ))?
            .execute(params![summary, detail, job, id])?;
            tx.commit()
        })
        .await
    }

    // -- history -------------------------------------------------------------

    /// One page of posts with nothing left to download, latest first, and
    /// whether there are more. Paged because the library grows without bound.
    pub async fn history(
        &self,
        filter: &Filter,
        limit: usize,
        offset: usize,
    ) -> anyhow::Result<(Vec<Card>, bool)> {
        let filter = filter.clone();
        self.run(move |db| {
            let mut cards: Vec<Card> = db
                .prepare_cached(&format!(
                    "SELECT {CARD} FROM posts WHERE {}
                     ORDER BY downloaded_at DESC, tweet_id DESC LIMIT :limit OFFSET :offset",
                    filter.posts()
                ))?
                .query_map(
                    named_params! {
                        ":like": filter.like(), ":account": filter.account, ":kind": filter.kind,
                        ":limit": limit as i64 + 1, ":offset": offset as i64,
                    },
                    card,
                )?
                .collect::<Sql<_>>()?;
            let has_more = cards.len() > limit;
            cards.truncate(limit);
            let mut cards = attach_media(db, cards)?;
            for card in &mut cards {
                card.media.retain(|m| filter.shows(&m.kind));
            }
            Ok((cards, has_more))
        })
        .await
    }

    /// How many files all pages of [`Self::history`] hold together.
    pub async fn history_files(&self, filter: &Filter) -> anyhow::Result<i64> {
        let filter = filter.clone();
        self.run(move |db| {
            db.prepare_cached(&format!(
                "SELECT COUNT(*) FROM media_items WHERE status = 'done' AND {KIND} AND tweet_id IN
                 (SELECT tweet_id FROM posts WHERE {})",
                filter.posts()
            ))?
            .query_row(
                named_params! {
                    ":like": filter.like(), ":account": filter.account, ":kind": filter.kind,
                },
                |r| r.get(0),
            )
        })
        .await
    }

    /// The accounts in History with their number of files, by name.
    pub async fn history_accounts(&self) -> anyhow::Result<Vec<(String, i64)>> {
        self.run(|db| {
            db.prepare_cached(
                "SELECT p.author_handle, COUNT(*)
                 FROM posts p JOIN media_items m ON m.tweet_id = p.tweet_id
                 WHERE p.downloaded_at IS NOT NULL AND m.status = 'done' AND p.author_handle != ''
                 GROUP BY p.author_handle COLLATE NOCASE ORDER BY p.author_handle COLLATE NOCASE",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect()
        })
        .await
    }

    /// A downloaded file; None if it was never downloaded, or deleted.
    pub async fn saved_file(
        &self,
        tweet_id: String,
        idx: i64,
    ) -> anyhow::Result<Option<SavedFile>> {
        self.run(move |db| {
            db.prepare_cached(
                "SELECT kind, dest_path, status = 'downloading' FROM media_items
                 WHERE tweet_id = ? AND idx = ? AND dest_path != ''",
            )?
            .query_row(params![tweet_id, idx], |r| {
                Ok(SavedFile {
                    kind: r.get(0)?,
                    path: r.get::<_, String>(1)?.into(),
                    busy: r.get(2)?,
                })
            })
            .optional()
        })
        .await
    }

    /// A downloaded file was deleted. Its item counts as removed by the user
    /// from now on; a post without any other is forgotten altogether, so its
    /// link can be added again.
    pub async fn forget_file(&self, tweet_id: String, idx: i64) -> anyhow::Result<()> {
        self.run(move |db| {
            let tx = db.transaction()?;
            tx.execute(
                "UPDATE media_items SET dest_path = '' WHERE tweet_id = ? AND idx = ?",
                params![tweet_id, idx],
            )?;
            // one that waits in the queue again stays there
            tx.execute(
                "UPDATE media_items SET status = 'skipped', finished_at = NULL
                 WHERE tweet_id = ? AND idx = ? AND status = 'done'",
                params![tweet_id, idx],
            )?;
            tx.execute(DROP_EMPTY, [&tweet_id])?;
            tx.commit()
        })
        .await
    }

    /// For dedupe messages; None for a post that is not stored.
    pub async fn post_state(&self, tweet_id: String) -> anyhow::Result<Option<PostState>> {
        self.run(move |db| {
            let found: Option<Option<String>> = db
                .query_row("SELECT downloaded_at FROM posts WHERE tweet_id = ?", [tweet_id], |r| {
                    r.get(0)
                })
                .optional()?;
            Ok(found.map(|at| match at {
                Some(at) => PostState::Downloaded(local_time(&at)),
                None => PostState::Queued,
            }))
        })
        .await
    }

    /// Resets a post's media to pending (re-download from History).
    ///
    /// Items the user removed stay removed; the queue card can restore them.
    pub async fn requeue_post(&self, tweet_id: String) -> anyhow::Result<()> {
        self.run(move |db| {
            db.execute(
                "UPDATE media_items SET status = 'pending', error_summary = '', finished_at = NULL
                 WHERE tweet_id = ? AND status IN ('done', 'failed')",
                [tweet_id],
            )
            .map(drop)
        })
        .await
    }

    /// A downloaded file was moved by the sorter.
    pub async fn file_moved(&self, from: String, to: String) -> anyhow::Result<()> {
        self.run(move |db| {
            db.execute("UPDATE media_items SET dest_path = ? WHERE dest_path = ?", [to, from])
                .map(drop)
        })
        .await
    }

    // -- watch mode ----------------------------------------------------------

    pub async fn watched_accounts(&self) -> anyhow::Result<Vec<Watched>> {
        self.run(|db| {
            db.prepare_cached(
                "SELECT handle, last_tweet_id FROM watched_accounts ORDER BY handle COLLATE NOCASE",
            )?
            .query_map([], |r| Ok(Watched { handle: r.get(0)?, last_tweet_id: r.get(1)? }))?
            .collect()
        })
        .await
    }

    /// False if the account is already watched; X handles ignore case.
    pub async fn add_watch(&self, handle: String) -> anyhow::Result<bool> {
        self.run(move |db| {
            db.execute(
                "INSERT INTO watched_accounts (handle) SELECT ?1 WHERE NOT EXISTS
                 (SELECT 1 FROM watched_accounts WHERE handle = ?1 COLLATE NOCASE)",
                [handle],
            )
            .map(|n| n > 0)
        })
        .await
    }

    /// Forgets an account and its digest tiles; returns their thumbnails.
    pub async fn remove_watch(&self, handle: String) -> anyhow::Result<Vec<String>> {
        self.run(move |db| {
            db.execute("DELETE FROM watched_accounts WHERE handle = ?", [&handle])?;
            db.prepare("DELETE FROM digest_items WHERE handle = ? RETURNING thumb_path")?
                .query_map([handle], |r| r.get(0))?
                .collect()
        })
        .await
    }

    pub async fn set_last_tweet(&self, handle: String, tweet_id: String) -> anyhow::Result<()> {
        self.run(move |db| {
            db.execute(
                "UPDATE watched_accounts SET last_tweet_id = ? WHERE handle = ?",
                [tweet_id, handle],
            )
            .map(drop)
        })
        .await
    }

    /// Stores new digest tiles; returns how many were not known yet.
    pub async fn add_digest_items(&self, items: Vec<DigestItem>) -> anyhow::Result<usize> {
        self.run(move |db| {
            let tx = db.transaction()?;
            let mut added = 0;
            for i in &items {
                added += tx
                    .prepare_cached(
                        "INSERT OR IGNORE INTO digest_items
                         (handle, tweet_id, idx, kind, thumb_path, preview_url, tweet_url, fetched_date)
                         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                    )?
                    .execute(params![
                        i.handle, i.tweet_id, i.idx, i.kind, i.thumb_path, i.preview_url, i.tweet_url,
                        i.fetched_date
                    ])?;
            }
            tx.commit()?;
            Ok(added)
        })
        .await
    }

    pub async fn digest(&self) -> anyhow::Result<Vec<DigestItem>> {
        self.run(|db| {
            db.prepare_cached(
                "SELECT id, handle, tweet_id, idx, kind, thumb_path, preview_url, tweet_url,
                        fetched_date, queued
                 FROM digest_items
                 ORDER BY fetched_date DESC, handle COLLATE NOCASE, handle, tweet_id DESC, idx",
            )?
            .query_map([], |r| {
                Ok(DigestItem {
                    id: r.get(0)?,
                    handle: r.get(1)?,
                    tweet_id: r.get(2)?,
                    idx: r.get(3)?,
                    kind: r.get(4)?,
                    thumb_path: r.get(5)?,
                    preview_url: r.get(6)?,
                    tweet_url: r.get(7)?,
                    fetched_date: r.get(8)?,
                    queued: r.get(9)?,
                })
            })?
            .collect()
        })
        .await
    }

    pub async fn digest_tweet_ids(&self, item_ids: Vec<i64>) -> anyhow::Result<Vec<String>> {
        self.run(move |db| {
            db.prepare(
                "SELECT DISTINCT tweet_id FROM digest_items WHERE id IN (SELECT value FROM json_each(?))",
            )?
            .query_map([json_list(&item_ids)], |r| r.get(0))?
            .collect()
        })
        .await
    }

    pub async fn mark_digest_queued(&self, tweet_ids: Vec<String>) -> anyhow::Result<()> {
        self.run(move |db| {
            db.execute(
                "UPDATE digest_items SET queued = 1 WHERE tweet_id IN (SELECT value FROM json_each(?))",
                [json_list(&tweet_ids)],
            )
            .map(drop)
        })
        .await
    }

    /// Removes digest tiles older than the cutoff; returns their thumbnails.
    pub async fn prune_digest(&self, cutoff_date: String) -> anyhow::Result<Vec<String>> {
        self.run(move |db| {
            db.prepare("DELETE FROM digest_items WHERE fetched_date < ? RETURNING thumb_path")?
                .query_map([cutoff_date], |r| r.get(0))?
                .collect()
        })
        .await
    }

    // -- jobs / notifications --------------------------------------------------

    pub async fn create_job(&self, kind: &'static str, label: String) -> anyhow::Result<i64> {
        // Millisecond precision: queue() compares this against finished_at to
        // let only the running batch's posts linger
        self.run(move |db| {
            db.execute(
                &format!("INSERT INTO jobs (kind, label, started_at) VALUES (?, ?, {NOW})"),
                [kind, &label],
            )?;
            Ok(db.last_insert_rowid())
        })
        .await
    }

    /// Notes what a download job is about to fetch, for its report.
    pub async fn add_job_items(&self, job: i64, items: &[Item]) -> anyhow::Result<()> {
        let ids = json_list(&items.iter().map(|item| item.id).collect::<Vec<_>>());
        self.run(move |db| {
            db.execute(
                "INSERT INTO job_items (job_id, media_id, tweet_id, idx, kind, author_handle)
                 SELECT ?1, m.id, m.tweet_id, m.idx, m.kind, p.author_handle
                 FROM json_each(?2) claimed JOIN media_items m ON m.id = claimed.value
                 JOIN posts p ON p.tweet_id = m.tweet_id ORDER BY claimed.key",
                params![job, ids],
            )
            .map(drop)
        })
        .await
    }

    /// Puts back in the queue what a stopped job did not finish; returns how
    /// many files that is.
    pub async fn release_items(&self, job: i64) -> anyhow::Result<usize> {
        self.run(move |db| {
            let tx = db.transaction()?;
            tx.execute(
                "UPDATE media_items SET status = 'pending' WHERE status = 'downloading' AND id IN
                 (SELECT media_id FROM job_items WHERE job_id = ? AND status = 'downloading')",
                [job],
            )?;
            let left = tx.execute(
                "UPDATE job_items SET status = 'stopped' WHERE job_id = ? AND status = 'downloading'",
                [job],
            )?;
            tx.commit()?;
            Ok(left)
        })
        .await
    }

    pub async fn finish_job(
        &self,
        id: i64,
        status: &'static str,
        detail: String,
    ) -> anyhow::Result<Job> {
        self.run(move |db| {
            db.execute(
                "UPDATE jobs SET status = ?, detail = ?, finished_at = datetime('now') WHERE id = ?",
                params![status, detail, id],
            )?;
            let finished =
                db.query_row(&format!("{JOB} WHERE j.id = ? GROUP BY j.id"), [id], job)?;
            db.execute(
                "DELETE FROM jobs WHERE id NOT IN (SELECT id FROM jobs ORDER BY id DESC LIMIT ?)",
                [JOBS_CAP],
            )?;
            Ok(finished)
        })
        .await
    }

    /// The latest jobs, newest first.
    pub async fn jobs(&self, limit: i64, with_running: bool) -> anyhow::Result<Vec<Job>> {
        self.run(move |db| {
            db.prepare_cached(&format!(
                "{JOB} WHERE j.id IN (SELECT id FROM jobs WHERE finished_at IS NOT NULL OR ?
                                      ORDER BY id DESC LIMIT ?)
                 GROUP BY j.id ORDER BY j.id DESC"
            ))?
            .query_map(params![with_running, limit], job)?
            .collect()
        })
        .await
    }

    /// One job and its files, in the order they were queued. None once the job
    /// is too old to be kept.
    pub async fn job_report(&self, id: i64) -> anyhow::Result<Option<(Job, Vec<JobItem>)>> {
        self.run(move |db| {
            let found = db
                .prepare_cached(&format!("{JOB} WHERE j.id = ? GROUP BY j.id"))?
                .query_row([id], job)
                .optional()?;
            let Some(found) = found else { return Ok(None) };
            let items = db
                .prepare_cached(
                    "SELECT i.tweet_id, i.idx, i.kind, i.author_handle, i.status, i.dest_path,
                            i.error_summary, i.error_detail, i.finished_at, COALESCE(p.text, ''),
                            COALESCE(m.dest_path, '') = ''
                     FROM job_items i LEFT JOIN posts p ON p.tweet_id = i.tweet_id
                     LEFT JOIN media_items m ON m.tweet_id = i.tweet_id AND m.idx = i.idx
                     WHERE i.job_id = ? ORDER BY i.rowid",
                )?
                .query_map([id], |r| {
                    Ok(JobItem {
                        tweet_id: r.get(0)?,
                        idx: r.get(1)?,
                        kind: r.get(2)?,
                        author_handle: r.get(3)?,
                        status: r.get(4)?,
                        dest_path: r.get(5)?,
                        error_summary: r.get(6)?,
                        error_detail: r.get(7)?,
                        finished: r.get::<_, Option<String>>(8)?.as_deref().and_then(local),
                        text: r.get(9)?,
                        gone: r.get(10)?,
                    })
                })?
                .collect::<Sql<_>>()?;
            Ok(Some((found, items)))
        })
        .await
    }

    pub async fn unseen_jobs(&self) -> anyhow::Result<i64> {
        self.run(|db| {
            db.query_row(
                "SELECT COUNT(*) FROM jobs WHERE finished_at IS NOT NULL AND seen = 0",
                [],
                |r| r.get(0),
            )
        })
        .await
    }

    pub async fn mark_jobs_seen(&self) -> anyhow::Result<()> {
        self.run(|db| {
            db.execute("UPDATE jobs SET seen = 1 WHERE finished_at IS NOT NULL AND seen = 0", [])
                .map(drop)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resolver::MediaItem;

    pub fn post(tweet_id: &str, kinds: &[&str]) -> Post {
        Post {
            tweet_id: tweet_id.into(),
            author_handle: "tester".into(),
            media: kinds
                .iter()
                .zip(1..)
                .map(|(kind, index)| MediaItem {
                    kind: (*kind).into(),
                    url: format!("https://pbs.twimg.com/media/M{tweet_id}_{index}"),
                    ext: "jpg".into(),
                    index,
                    thumbnail_url: String::new(),
                    width: 0,
                    height: 0,
                    duration: 0.0,
                })
                .collect(),
            ..Post::default()
        }
    }

    fn open() -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.db")).unwrap();
        (dir, db)
    }

    fn search(text: &str) -> Filter {
        Filter { search: text.into(), ..Filter::default() }
    }

    async fn queued(db: &Db) -> Vec<String> {
        db.queue().await.unwrap().into_iter().map(|c| c.tweet_id).collect()
    }

    async fn plan(db: &Db, sql: &'static str) -> String {
        db.run(move |db| {
            db.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?
                .query_map([], |r| r.get::<_, String>(3))?
                .collect::<Sql<Vec<_>>>()
        })
        .await
        .unwrap()
        .join("\n")
    }

    /// Posts completed DURING a running batch linger in the queue for the sweep
    /// animation; posts from earlier batches must never reappear.
    #[tokio::test]
    async fn done_posts_linger_only_for_their_own_batch() {
        let (_dir, db) = open();
        db.add_post(post("800", &["photo"])).await.unwrap();
        let old = db.claim_all().await.unwrap();
        db.set_media_done(0, old[0].id, "/x/800_1.jpg".into()).await.unwrap();
        assert!(queued(&db).await.is_empty());
        std::thread::sleep(std::time::Duration::from_millis(5));

        db.add_post(post("900", &["photo"])).await.unwrap();
        let job = db.create_job("download", "Batch".into()).await.unwrap();
        let new = db.claim_all().await.unwrap();
        db.set_media_done(job, new[0].id, "/x/900_1.jpg".into()).await.unwrap();
        assert_eq!(queued(&db).await, ["900"]);

        db.finish_job(job, "success", "1 downloaded".into()).await.unwrap();
        assert!(queued(&db).await.is_empty());
    }

    #[tokio::test]
    async fn history_is_paged_newest_first() {
        let (_dir, db) = open();
        for i in 0..70 {
            db.add_post(post(&(1000 + i).to_string(), &["photo"])).await.unwrap();
        }
        db.run(|db| {
            db.execute_batch(
                "UPDATE media_items SET status = 'done', finished_at = '2026-01-01 00:00:00.' || substr(tweet_id, 2)",
            )
        })
        .await
        .unwrap();
        let (first, more) = db.history(&Filter::default(), 60, 0).await.unwrap();
        assert_eq!((first.len(), more, first[0].tweet_id.as_str()), (60, true, "1069"));
        assert_eq!(first[0].media.len(), 1);
        let (second, more) = db.history(&Filter::default(), 60, 60).await.unwrap();
        assert_eq!((second.len(), more, second[0].tweet_id.as_str()), (10, false, "1009"));

        assert_eq!(db.history(&search("1042"), 60, 0).await.unwrap().0.len(), 1);
        assert_eq!(db.history(&search("TEST"), 60, 0).await.unwrap().0.len(), 60);
        assert_eq!(db.history(&search("t_ster"), 60, 0).await.unwrap().0.len(), 0); // _ is no wildcard
    }

    #[tokio::test]
    async fn lists_use_their_indexes() {
        let (_dir, db) = open();
        let history = "SELECT tweet_id FROM posts WHERE downloaded_at IS NOT NULL
                       ORDER BY downloaded_at DESC, tweet_id DESC LIMIT 61";
        let plan_text = plan(&db, history).await;
        assert!(
            plan_text.contains("posts_downloaded") && !plan_text.contains("TEMP B-TREE"),
            "{plan_text}"
        );
        let open = "SELECT tweet_id FROM media_items WHERE status NOT IN ('done', 'skipped')";
        assert!(plan(&db, open).await.contains("media_open"));
    }

    #[tokio::test]
    async fn items_already_downloading_or_done_cannot_be_removed() {
        let (_dir, db) = open();
        db.add_post(post("70", &["photo", "photo"])).await.unwrap();
        assert!(db.skip_media("70".into(), 2).await.unwrap());
        let claimed = db.claim_all().await.unwrap();
        assert_eq!(claimed.iter().map(|i| i.idx).collect::<Vec<_>>(), [1]); // a removed one never starts
        assert!(!db.skip_media("70".into(), 1).await.unwrap());
        db.set_media_done(0, claimed[0].id, "/x/70_1.jpg".into()).await.unwrap();
        assert!(!db.skip_media("70".into(), 1).await.unwrap());
        assert!(!db.skip_media("70".into(), 9).await.unwrap());
        assert_eq!(db.history(&Filter::default(), 60, 0).await.unwrap().0[0].skipped, 1);
    }

    /// yt-dlp picks a post's n-th video by number, so removing the first must
    /// not turn the second into number one.
    #[tokio::test]
    async fn removing_a_video_keeps_the_numbers_of_the_others() {
        let (_dir, db) = open();
        db.add_post(post("71", &["photo", "video", "gif"])).await.unwrap();
        db.skip_media("71".into(), 2).await.unwrap();
        let items = db.claim_all().await.unwrap();
        assert_eq!((items[1].idx, items[1].video_number), (3, 2));
    }

    /// A post that waited to be downloaded again goes back to where it was.
    #[tokio::test]
    async fn clearing_the_queue_keeps_the_date_of_what_is_on_the_disk() {
        let (_dir, db) = open();
        db.add_post(post("74", &["photo"])).await.unwrap();
        let job = db.create_job("download", "Batch".into()).await.unwrap();
        let items = db.claim_all().await.unwrap();
        db.add_job_items(job, &items).await.unwrap();
        db.set_media_done(job, items[0].id, "/x/74_1.jpg".into()).await.unwrap();
        db.run(|db| db.execute("UPDATE job_items SET finished_at = '2020-02-02 10:00:00'", []))
            .await
            .unwrap();
        db.requeue_post("74".into()).await.unwrap();
        assert_eq!(db.clear_queue().await.unwrap(), 1);
        let state = db.post_state("74".into()).await.unwrap();
        assert!(matches!(state, Some(PostState::Downloaded(at)) if at.starts_with("2020-02-0")));
    }

    #[tokio::test]
    async fn two_batches_never_share_an_item() {
        let (_dir, db) = open();
        db.add_post(post("72", &["photo", "photo"])).await.unwrap();
        let (a, b) = tokio::join!(db.claim_all(), db.claim_all());
        assert_eq!(a.unwrap().len() + b.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_restart_puts_interrupted_work_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let db = Db::open(&path).unwrap();
        db.add_post(post("73", &["photo"])).await.unwrap();
        db.create_job("download", "Batch".into()).await.unwrap();
        db.claim_all().await.unwrap();
        drop(db);

        let db = Db::open(&path).unwrap();
        assert_eq!(db.queue().await.unwrap()[0].media[0].status, "pending");
        assert!(db.jobs(30, false).await.unwrap()[0].detail.contains("Interrupted"));
    }

    /// A 1.x database gains the History column with the right contents.
    #[tokio::test]
    async fn a_database_from_version_one_is_upgraded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let old = Connection::open(&path).unwrap();
        old.execute_batch(SCHEMA).unwrap();
        old.execute_batch(
            "INSERT INTO posts (tweet_id, url, author_handle) VALUES ('1','','a'), ('2','','b'), ('3','','c');
             INSERT INTO media_items (tweet_id, idx, kind, url, ext, status, finished_at) VALUES
               ('1', 1, 'photo', '', 'jpg', 'done', '2026-01-01 10:00:00.000'),
               ('1', 2, 'photo', '', 'jpg', 'done', '2026-01-01 10:00:05.000'),
               ('2', 1, 'photo', '', 'jpg', 'done', '2026-01-01 11:00:00.000'),
               ('2', 2, 'photo', '', 'jpg', 'failed', '2026-01-01 11:00:00.000'),
               ('3', 1, 'photo', '', 'jpg', 'pending', NULL);",
        )
        .unwrap();
        drop(old);

        let db = Db::open(&path).unwrap();
        assert_eq!(
            db.history(&Filter::default(), 60, 0)
                .await
                .unwrap()
                .0
                .iter()
                .map(|c| c.tweet_id.as_str())
                .collect::<Vec<_>>(),
            ["1"]
        );
        assert_eq!(queued(&db).await, ["3", "2"]);
        assert!(
            matches!(db.post_state("1".into()).await.unwrap(), Some(PostState::Downloaded(at)) if at.starts_with("2026-01-01"))
        );
        assert_eq!(db.post_state("2".into()).await.unwrap(), Some(PostState::Queued));
        assert_eq!(db.post_state("9".into()).await.unwrap(), None);
    }
}
