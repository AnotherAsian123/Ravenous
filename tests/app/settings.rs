use futures_util::StreamExt;

use crate::support::*;

#[tokio::test]
async fn cookies_are_checked_before_they_are_kept() {
    let ravenous = Ravenous::start().await;
    assert!(ravenous.get("/api/cookies").await.has("not uploaded"));
    let page = ravenous.upload_cookies(".youtube.com\tTRUE\t/\tTRUE\t0\tSID\tv\n").await;
    assert!(page.toast().contains("those cookies are for YouTube"), "{}", page.toast());
    assert!(ravenous.upload_cookies("junk").await.toast().contains("Netscape"));

    let page = ravenous.upload_cookies(COOKIES).await;
    assert_eq!(page.toast(), "Twitter / X cookies saved (1 cookies).");
    assert!(page.has("1 cookies · uploaded"));
    let page = ravenous.delete("/api/cookies/twitter").await;
    assert!(page.toast() == "Cookies deleted." && page.has("not uploaded"));
}

#[tokio::test]
async fn the_page_and_its_files_are_cached_sensibly() {
    let ravenous = Ravenous::start().await;
    let page = ravenous.get("/").await;
    assert!(page.has("Drop Twitter / X post links here") && page.has("status(?:es)?)/([0-9]+)"));

    let start = page.text.find("/static/js/app.js?v=").unwrap();
    let script = page.text[start..].split('"').next().unwrap();
    let stamped = ravenous.get(script).await;
    assert!(stamped.has("EventSource") && stamped.header("cache-control").contains("immutable"));

    let plain = ravenous.get("/static/js/app.js").await;
    assert_eq!(plain.header("cache-control"), "no-cache");
    let again = ravenous
        .client
        .get(format!("{}/static/js/app.js", ravenous.url))
        .header("if-none-match", plain.header("etag"))
        .header("accept-encoding", "gzip");
    assert_eq!(again.send().await.unwrap().status(), 304);
    let packed =
        ravenous.client.get(format!("{}/", ravenous.url)).header("accept-encoding", "gzip");
    assert_eq!(packed.send().await.unwrap().headers()["content-encoding"], "gzip");

    assert_eq!(ravenous.get("/static/nothing.js").await.status, 404);
    for path in ["/thumbs/..%2F..%2Fravenous.db", "/thumbs/.hidden", "/static/..%2FCargo.toml"] {
        assert_eq!(ravenous.get(path).await.status, 404, "{path}");
    }
}

#[tokio::test]
async fn open_pages_hear_about_changes() {
    let ravenous = Ravenous::start().await;
    ravenous.host.post("1", "alice", &["photo"]);
    let live = ravenous.client.get(format!("{}/api/events", ravenous.url)).send().await.unwrap();
    assert_eq!(live.headers()["content-type"], "text/event-stream");
    assert_eq!(live.headers()["x-accel-buffering"], "no");
    let mut stream = live.bytes_stream();
    let mut heard = String::new();
    ravenous.add(&["1"]).await;
    ravenous.post("/api/download", &[]).await;
    while !heard.contains("event: job") {
        heard.push_str(&String::from_utf8_lossy(&stream.next().await.unwrap().unwrap()));
    }
    assert!(heard.starts_with("event: hello\ndata: 1\n\nevent: queue\ndata: 1\n\n"), "{heard}");
    assert!(
        heard.contains("event: media\ndata: {\"id\":1,\"status\":\"done\",\"job\":1}\n\n"),
        "{heard}"
    );
}
