//! What the templates show.

use askama::Template;

use crate::{
    cookies::CookieInfo,
    db::{Card, DigestItem, Job, Watched},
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
    pub q: String,
    pub offset: usize,
    /// Where the next page starts, if there is one.
    pub next: Option<usize>,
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
pub struct Jobs {
    pub jobs: Vec<Job>,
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
