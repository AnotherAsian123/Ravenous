//! What the templates show.

use std::cmp::Reverse;

use askama::Template;

use crate::{
    cookies::CookieInfo,
    db::{Card, DigestItem, Filter, Job, JobItem, Watched},
    sorter::Move,
};

#[derive(Template)]
#[template(path = "index.html")]
pub struct Index;

#[derive(Template)]
#[template(path = "partials/queue.html")]
pub struct Queue {
    pub posts: Vec<Card>,
}

#[derive(Template)]
#[template(path = "partials/folders.html")]
pub struct Folders {
    pub names: Vec<String>,
}

#[derive(Template)]
#[template(path = "partials/history.html")]
pub struct History {
    pub posts: Vec<Card>,
    pub filter: Filter,
    pub offset: usize,
    /// Where the next page starts, if there is one.
    pub next: Option<usize>,
}

#[derive(Template)]
#[template(path = "partials/accounts.html")]
pub struct Accounts {
    /// With their number of files.
    pub accounts: Vec<(String, i64)>,
    pub chosen: String,
}

#[derive(Template)]
#[template(path = "partials/digest.html")]
pub struct Digest {
    pub days: Vec<Day>,
    pub watching: bool,
    pub has_cookies: bool,
}

pub struct Day {
    pub date: String,
    pub accounts: Vec<Account>,
}

pub struct Account {
    pub handle: String,
    pub items: Vec<DigestItem>,
}

#[derive(Template)]
#[template(path = "partials/watch.html")]
pub struct Watching {
    pub accounts: Vec<Watched>,
}

#[derive(Template)]
#[template(path = "partials/sort_plan.html")]
pub struct SortPlan {
    pub moves: Vec<Move>,
    pub folder: String,
    pub applied: String,
}

#[derive(Template)]
#[template(path = "partials/notifications.html")]
pub struct Bell {
    pub jobs: Vec<Job>,
}

#[derive(Template)]
#[template(path = "partials/jobs.html")]
pub struct JobList {
    pub jobs: Vec<Job>,
}

/// One job in detail. Only the part being looked at is sent.
#[derive(Template)]
#[template(path = "partials/job.html")]
pub struct Report {
    pub job: Job,
    pub items: Vec<JobItem>,
    pub posts: Vec<JobPost>,
    /// "downloads", "posts", "log" or "failures"
    pub part: String,
    /// Rows to show. A running job's report is refreshed all the time, which
    /// browsers cannot keep up with for thousands of rows.
    pub limit: usize,
}

#[derive(Template)]
#[template(source = "<p class=\"queue-empty\">This report is no longer kept.</p>", ext = "html")]
pub struct NoReport;

/// The files of one post in a job.
pub struct JobPost {
    pub tweet_id: String,
    pub handle: String,
    pub total: usize,
    pub done: usize,
    pub status: &'static str,
}

#[derive(Template)]
#[template(path = "partials/cookies.html")]
pub struct CookieCard {
    pub cookies: Option<CookieInfo>,
}

impl Card {
    fn name(&self) -> &str {
        if self.author_name.is_empty() { &self.author_handle } else { &self.author_name }
    }

    fn links(&self) -> String {
        self.media.iter().map(|m| m.url.as_str()).collect::<Vec<_>>().join("\n")
    }
}

impl Job {
    /// When it began, or when it ended.
    fn time(&self) -> String {
        let time = self.finished.or(self.started);
        time.map(|t| t.format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default()
    }

    fn took(&self) -> String {
        let (Some(started), Some(finished)) = (self.started, self.finished) else {
            return String::new();
        };
        match (finished - started).num_seconds().max(1) {
            s @ ..60 => format!("{s} s"),
            s @ ..3600 => format!("{} min {} s", s / 60, s % 60),
            s => format!("{} h {} min", s / 3600, s % 3600 / 60),
        }
    }

    fn percent(&self, count: &i64) -> f64 {
        100.0 * *count as f64 / self.total.max(1) as f64
    }
}

impl JobItem {
    fn name(&self) -> String {
        format!("{}_{}", self.tweet_id, self.idx)
    }

    fn at(&self) -> String {
        self.finished.map(|t| t.format("%H:%M:%S").to_string()).unwrap_or_default()
    }
}

impl Report {
    pub fn new(job: Job, items: Vec<JobItem>, part: String, all: bool) -> Self {
        let mut posts: Vec<JobPost> = Vec::new();
        for post in items.chunk_by(|a, b| a.tweet_id == b.tweet_id) {
            let count = |status: &str| post.iter().filter(|i| i.status == status).count();
            let (total, done) = (post.len(), count("done"));
            posts.push(JobPost {
                tweet_id: post[0].tweet_id.clone(),
                handle: post[0].author_handle.clone(),
                total,
                done,
                status: match () {
                    () if done == total => "done",
                    () if count("failed") > 0 => "failed",
                    () if count("stopped") > 0 => "stopped",
                    () if job.finished.is_none() => "downloading",
                    () => "interrupted",
                },
            });
        }
        Self { job, items, posts, part, limit: if all { usize::MAX } else { 200 } }
    }

    fn with_status(&self, status: &str) -> impl Iterator<Item = &JobItem> {
        self.items.iter().filter(move |item| item.status == status).take(self.limit)
    }

    /// Whether there are more rows than are shown.
    fn cut(&self) -> bool {
        let rows = match self.part.as_str() {
            "downloads" => self.job.done as usize,
            "posts" => self.posts.len(),
            "log" => (self.job.done + self.job.failed) as usize,
            _ => self.job.failed as usize,
        };
        rows > self.limit
    }

    /// What is finished, latest first.
    fn log(&self) -> Vec<&JobItem> {
        let mut log: Vec<&JobItem> =
            self.items.iter().filter(|item| item.finished.is_some()).collect();
        log.sort_by_key(|item| Reverse(item.finished));
        log.truncate(self.limit);
        log
    }
}

impl SortPlan {
    fn count(&self) -> usize {
        self.moves.iter().filter(|m| m.account.is_some()).count()
    }

    /// The folder as an extra form value, for htmx.
    fn values(&self) -> String {
        serde_json::json!({"folder": self.folder}).to_string()
    }
}

/// Splits tiles, already sorted, by day and then by account.
pub fn by_day(items: Vec<DigestItem>) -> Vec<Day> {
    let mut days: Vec<Day> = Vec::new();
    for item in items {
        if days.last().is_none_or(|day| day.date != item.fetched_date) {
            days.push(Day { date: item.fetched_date.clone(), accounts: Vec::new() });
        }
        let accounts = &mut days.last_mut().expect("just added").accounts;
        if accounts.last().is_none_or(|account| account.handle != item.handle) {
            accounts.push(Account { handle: item.handle.clone(), items: Vec::new() });
        }
        accounts.last_mut().expect("just added").items.push(item);
    }
    days
}
