//! Ravenous: self-hosted Twitter/X media downloader.

pub mod config;
pub mod cookies;
pub mod db;
pub mod downloader;
pub mod events;
pub mod exif;
pub mod limiter;
pub mod logging;
pub mod paths;
pub mod resolver;
pub mod running;
pub mod sorter;
pub mod thumbs;
pub mod tools;
pub mod video;
pub mod watch;
pub mod web;

use std::{sync::Arc, time::Duration};

use anyhow::Context;

use config::Settings;

/// Everything the web handlers need.
pub struct App {
    pub settings: Arc<Settings>,
    pub db: db::Db,
    pub events: Arc<events::Events>,
    pub cookies: Arc<cookies::Cookies>,
    pub resolver: Arc<resolver::Resolver>,
    pub running: Arc<running::Running>,
    pub downloader: Arc<downloader::Downloader>,
    pub watcher: Arc<watch::Watcher>,
    pub sorter: sorter::Sorter,
    pub thumbs: Arc<thumbs::Thumbs>,
    pub folders: web::FolderCache,
}

impl App {
    pub fn new(settings: Settings) -> anyhow::Result<Arc<Self>> {
        settings.ensure_dirs().context("could not create the config or downloads folder")?;
        let client = reqwest::Client::builder()
            .user_agent("Ravenous (self-hosted media downloader)")
            .connect_timeout(Duration::from_secs(20))
            .read_timeout(Duration::from_secs(60))
            .build()?;

        let settings = Arc::new(settings);
        let db = db::Db::open(&settings.db_path())?;
        let events = Arc::new(events::Events::default());
        let running = Arc::new(running::Running::default());
        let cookies = Arc::new(cookies::Cookies::new(settings.cookies_dir()));
        let resolver =
            Arc::new(resolver::Resolver::new(settings.clone(), client.clone(), cookies.clone()));
        Ok(Arc::new(Self {
            downloader: Arc::new(downloader::Downloader::new(
                settings.clone(),
                db.clone(),
                events.clone(),
                running.clone(),
                client.clone(),
                cookies.clone(),
            )),
            watcher: Arc::new(watch::Watcher::new(
                settings.clone(),
                db.clone(),
                events.clone(),
                running.clone(),
                client,
                cookies.clone(),
            )),
            sorter: sorter::Sorter::new(settings.clone(), db.clone(), resolver.clone()),
            thumbs: Arc::new(thumbs::Thumbs::new(settings.clone())),
            folders: web::FolderCache::default(),
            settings,
            db,
            events,
            running,
            cookies,
            resolver,
        }))
    }
}
