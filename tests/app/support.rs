use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::{Path, Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use futures_util::{StreamExt, stream};
use ravenous::{App, config::Settings, events::Event, logging, web};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    net::TcpListener,
    runtime::{self, Runtime},
    sync::{Semaphore, broadcast, oneshot},
};

pub const PIXELS: &[u8] = b"\xff\xd8\xff not really a picture";

/// Logging is set up once per process, so every test writes to the same files.
pub static LOGS: LazyLock<TempDir> = LazyLock::new(|| {
    let dir = tempfile::tempdir().unwrap();
    logging::setup(dir.path()).unwrap();
    dir
});

// --- the stand-in for X and FxEmbed ---------------------------------------------

#[derive(Clone)]
pub struct Served {
    pub status: u16,
    pub kind: &'static str,
    pub body: Bytes,
    /// Cut every connection after this many bytes.
    pub cut_after: usize,
}

impl Served {
    pub fn ok(kind: &'static str, body: impl Into<Bytes>) -> Self {
        Self { status: 200, kind, body: body.into(), cut_after: usize::MAX }
    }

    pub fn error(status: u16) -> Self {
        Self { status, ..Self::ok("text/html", "<html>sorry</html>") }
    }
}

pub struct Host {
    pub url: String,
    /// Answers by path. Several are given one after another; the last one stays.
    answers: Mutex<HashMap<String, Vec<Served>>>,
    requests: Mutex<Vec<String>>,
    /// Media requests wait here while it has no permits.
    gate: Semaphore,
}

impl Host {
    async fn start() -> Arc<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = Arc::new(Self {
            url: format!("http://{}", listener.local_addr().unwrap()),
            answers: Mutex::default(),
            requests: Mutex::default(),
            gate: Semaphore::new(Semaphore::MAX_PERMITS),
        });
        let routes = Router::new().route("/{*path}", get(answer)).with_state(host.clone());
        tokio::spawn(async move { axum::serve(listener, routes).await });
        host
    }

    pub fn answer(&self, path: impl Into<String>, answers: impl Into<Vec<Served>>) {
        self.answers.lock().unwrap().insert(path.into(), answers.into());
    }

    /// Publishes a post with the given media ("photo", "video").
    pub fn post(&self, id: &str, handle: &str, kinds: &[&str]) {
        self.post_with(id, handle, kinds, json!({}));
    }

    pub fn post_with(&self, id: &str, handle: &str, kinds: &[&str], extra: Value) {
        let media: Vec<Value> = kinds
            .iter()
            .enumerate()
            .map(|(i, kind)| match *kind {
                "photo" => json!({"type": "photo", "url": format!("{}/media/{id}_{}.jpg", self.url, i + 1)}),
                _ => {
                    let url = |name: &str| format!("{}/video/{id}_{}{name}", self.url, i + 1);
                    json!({
                        "type": kind,
                        "url": url("_small.mp4"),
                        "thumbnail_url": url("_poster"),
                        "formats": [
                            {"url": url(".m3u8")},
                            {"url": url("_small.mp4"), "bitrate": 256_000},
                            {"url": url(".mp4"), "bitrate": 2_176_000},
                        ],
                    })
                }
            })
            .collect();
        let mut tweet = json!({
            "id": id,
            "url": format!("https://x.com/{handle}/status/{id}"),
            "text": format!("Post {id}"),
            "author": {"screen_name": handle, "name": handle.to_uppercase()},
            "created_timestamp": 1_393_815_973,
            "media": {"all": media},
        });
        tweet.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let body = json!({"code": 200, "tweet": tweet}).to_string();
        self.answer(format!("i/status/{id}"), [Served::ok("application/json", body)]);
    }

    pub fn requests(&self, containing: &str) -> Vec<String> {
        self.requests.lock().unwrap().iter().filter(|r| r.contains(containing)).cloned().collect()
    }

    /// Makes media requests wait until [`Host::open`].
    pub fn hold(&self) {
        self.gate.forget_permits(Semaphore::MAX_PERMITS);
    }

    pub fn open(&self) {
        self.gate.add_permits(1_000);
    }
}

async fn answer(State(host): State<Arc<Host>>, Path(path): Path<String>, req: Request) -> Response {
    let range = req.headers().get(header::RANGE).map(|r| r.to_str().unwrap().to_owned());
    host.requests.lock().unwrap().push(format!(
        "{} {}{}",
        req.method(),
        req.uri(),
        range.as_ref().map(|r| format!(" {r}")).unwrap_or_default()
    ));
    let served = match host.answers.lock().unwrap().get_mut(&path) {
        Some(answers) if answers.len() > 1 => answers.remove(0),
        Some(answers) => answers[0].clone(),
        None if path.starts_with("media/") => Served::ok("image/jpeg", PIXELS),
        None => Served::error(404),
    };
    if path.starts_with("media/") || path.starts_with("video/") {
        host.gate.acquire().await.unwrap().forget();
        host.gate.add_permits(1);
    }
    let (mut status, mut body) = (served.status, served.body);
    if let Some(range) = range.filter(|_| status == 200) {
        let (from, to) = range.strip_prefix("bytes=").unwrap().split_once('-').unwrap();
        body = body.slice(from.parse::<usize>().unwrap()..=to.parse().unwrap());
        status = 206;
    }
    let length = [
        (header::CONTENT_TYPE, served.kind.to_owned()),
        (header::CONTENT_LENGTH, body.len().to_string()),
    ];
    let status = StatusCode::from_u16(status).unwrap();
    if served.cut_after >= body.len() {
        return (status, length, body).into_response();
    }
    let start = body.slice(..served.cut_after);
    let cut = async {
        tokio::time::sleep(Duration::from_millis(20)).await; // the start gets through first
        Err(std::io::Error::other("cut"))
    };
    let broken = stream::iter([Ok(start)]).chain(stream::once(cut));
    (status, length, Body::from_stream(broken)).into_response()
}

// --- the app under test ---------------------------------------------------------

pub struct Page {
    pub status: u16,
    pub headers: reqwest::header::HeaderMap,
    pub text: String,
}

impl Page {
    pub fn header(&self, name: &str) -> &str {
        self.headers.get(name).map_or("", |v| v.to_str().unwrap())
    }

    /// Events sent along in the HX-Trigger header.
    pub fn events(&self) -> Value {
        serde_json::from_str(self.header("HX-Trigger")).unwrap_or_default()
    }

    pub fn toast(&self) -> String {
        self.events()["toast"]["message"].as_str().unwrap_or_default().to_owned()
    }

    pub fn count(&self, text: &str) -> usize {
        self.text.matches(text).count()
    }

    pub fn has(&self, text: &str) -> bool {
        self.text.contains(text)
    }
}

pub struct Ravenous {
    pub app: Arc<App>,
    pub host: Arc<Host>,
    pub url: String,
    pub client: reqwest::Client,
    pub events: broadcast::Receiver<Event>,
    dir: TempDir,
    process: Process,
}

/// The threads the app runs on. Ending them stops all of its work at once, as
/// the end of a real process does.
struct Process(Option<Runtime>);

impl Process {
    async fn end(mut self) {
        let runtime = self.0.take().unwrap();
        let ended = move || runtime.shutdown_timeout(Duration::from_secs(5));
        tokio::task::spawn_blocking(ended).await.unwrap();
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take() {
            runtime.shutdown_background();
        }
    }
}

pub fn stub(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/stubs").join(name)
}

pub fn encode(fields: &[(&str, &str)]) -> String {
    let mut url = reqwest::Url::parse("http://form").unwrap();
    url.query_pairs_mut().extend_pairs(fields);
    url.query().unwrap_or_default().to_owned()
}

pub fn link(id: &str) -> String {
    format!("https://x.com/someone/status/{id}")
}

impl Ravenous {
    pub async fn start() -> Self {
        Self::with(|_| {}).await
    }

    pub async fn with(change: impl FnOnce(&mut Settings)) -> Self {
        LazyLock::force(&LOGS);
        let dir = tempfile::tempdir().unwrap();
        let host = Host::start().await;
        let mut settings = Settings {
            config_dir: dir.path().join("config"),
            downloads_dir: dir.path().join("downloads"),
            resolver_url: host.url.clone(),
            lookup_spacing: Duration::ZERO,
            retry_base: Duration::from_millis(5),
            ytdlp: stub("yt-dlp"),
            gallery_dl: stub("gallery-dl"),
            ffmpeg: stub("ffmpeg"),
            ..Settings::default()
        };
        change(&mut settings);
        Self::serve(settings, dir, host).await
    }

    async fn serve(settings: Settings, dir: TempDir, host: Arc<Host>) -> Self {
        let app = App::new(settings).unwrap();
        let router = web::router(app.clone());
        let runtime = runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build();
        let process = Process(Some(runtime.unwrap()));
        let (tell, address) = oneshot::channel();
        process.0.as_ref().unwrap().spawn(async move {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            tell.send(listener.local_addr().unwrap()).unwrap();
            axum::serve(listener, router).await.unwrap();
        });
        let url = format!("http://{}", address.await.unwrap());
        let client =
            reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
        Self { events: app.events.subscribe(), app, host, url, client, dir, process }
    }

    /// Ends the app in the middle of whatever it does and starts it again on the
    /// same files.
    pub async fn restart(self) -> Self {
        self.process.end().await;
        let settings = (*self.app.settings).clone();
        Self::serve(settings, self.dir, self.host).await
    }

    pub fn downloads(&self) -> PathBuf {
        self.dir.path().join("downloads")
    }

    pub fn config(&self) -> PathBuf {
        self.dir.path().join("config")
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> Page {
        let resp = request.send().await.unwrap();
        Page {
            status: resp.status().as_u16(),
            headers: resp.headers().clone(),
            text: resp.text().await.unwrap(),
        }
    }

    pub async fn get(&self, path: &str) -> Page {
        self.send(self.client.get(format!("{}{path}", self.url))).await
    }

    pub async fn delete(&self, path: &str) -> Page {
        self.send(self.client.delete(format!("{}{path}", self.url))).await
    }

    pub fn form(&self, path: &str, fields: &[(&str, &str)]) -> reqwest::RequestBuilder {
        self.client
            .post(format!("{}{path}", self.url))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(encode(fields))
    }

    pub async fn post(&self, path: &str, fields: &[(&str, &str)]) -> Page {
        self.send(self.form(path, fields)).await
    }

    pub async fn add(&self, ids: &[&str]) -> Page {
        let links: Vec<String> = ids.iter().map(|id| link(id)).collect();
        self.post("/api/ingest", &[("text", &links.join("\n"))]).await
    }

    pub async fn upload_cookies(&self, content: &str) -> Page {
        let body = format!(
            "--b\r\nContent-Disposition: form-data; name=\"file\"; filename=\"cookies.txt\"\r\n\r\n{content}\r\n--b--\r\n"
        );
        self.send(
            self.client
                .post(format!("{}/api/cookies/twitter", self.url))
                .header("content-type", "multipart/form-data; boundary=b")
                .body(body),
        )
        .await
    }

    /// Waits for the next live event with this name.
    pub async fn event(&mut self, name: &str) -> Event {
        let next = async {
            loop {
                let event = self.events.recv().await.unwrap();
                if event.name == name {
                    return event;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(10), next)
            .await
            .unwrap_or_else(|_| panic!("no {name} event"))
    }

    /// Waits for a job to finish and returns it.
    pub async fn job(&mut self) -> Value {
        serde_json::from_str(&self.event("job").await.data).unwrap()
    }

    /// "Download all", waited for.
    pub async fn download(&mut self) -> Value {
        assert!(self.post("/api/download", &[]).await.toast().starts_with("Downloading"));
        self.job().await
    }
}

pub const COOKIES: &str =
    "# Netscape HTTP Cookie File\n.x.com\tTRUE\t/\tTRUE\t0\tauth_token\tsecret\n";
