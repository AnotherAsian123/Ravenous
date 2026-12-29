use std::{fs, time::Duration};

use serde_json::{Value, json};

use crate::support::*;

#[tokio::test]
async fn links_are_queued_once() {
    let ravenous = Ravenous::start().await;
    ravenous.host.post("101", "tester", &["photo", "photo"]);

    let page = ravenous.add(&["101"]).await;
    assert_eq!(page.toast(), "Added 1 post to the queue.");
    assert!(page.has("@tester"));
    assert_eq!(page.count("media-chip"), 2);

    assert_eq!(ravenous.add(&["101"]).await.toast(), "1 already queued.");
    let page = ravenous.post("/api/ingest", &[("text", "hello world")]).await;
    assert_eq!(page.toast(), "No post links found in that text.");
}

#[tokio::test]
async fn text_from_posts_cannot_break_the_page() {
    let ravenous = Ravenous::start().await;
    let hostile = json!({"text": "<script>alert('é')</script>", "author": {"screen_name": "x", "name": "\"><b>"}});
    ravenous.host.post_with("102", "x", &["photo"], hostile);
    let page = ravenous.add(&["102"]).await;
    assert!(page.has("alert(") && !page.has("<script>") && !page.has("\"><b>"));
}

#[tokio::test]
async fn one_bad_link_does_not_cost_the_rest_of_the_batch() {
    let ravenous = Ravenous::start().await;
    ravenous.host.post("1", "alice", &["photo"]);
    ravenous.host.answer("i/status/2", [Served::ok("application/json", r#"{"code": 401}"#)]);
    ravenous.host.answer("i/status/3", [Served::error(503)]);
    ravenous.host.post("4", "bob", &["photo"]);

    let page = ravenous.add(&["1", "2", "3", "4", "5"]).await;
    assert!(page.has("@alice") && page.has("@bob"));
    let toast = page.toast();
    assert!(toast.contains("Added 2 posts"), "{toast}");
    assert!(toast.contains("3 posts failed") && toast.contains("log file"), "{toast}");
    assert!(toast.contains("2 (post is private or age-restricted"), "{toast}");
    assert_eq!(page.events()["toast"]["sticky"], true);
    // only the link worth trying again goes back to the page
    assert_eq!(page.events()["retry"], json!(["3"]));
}

#[tokio::test]
async fn a_busy_lookup_service_is_asked_again() {
    let ravenous = Ravenous::start().await;
    ravenous.host.post("1", "alice", &["photo"]);
    let post = Served::ok("application/json", {
        let page = ravenous.client.get(format!("{}/i/status/1", ravenous.host.url)).send().await;
        page.unwrap().bytes().await.unwrap()
    });
    ravenous.host.answer("i/status/1", [Served::error(429), Served::error(503), post]);
    assert_eq!(ravenous.add(&["1"]).await.toast(), "Added 1 post to the queue.");
}

#[tokio::test]
async fn private_posts_are_looked_up_with_the_cookies() {
    let ravenous = Ravenous::start().await;
    ravenous.host.answer("i/status/77", [Served::ok("application/json", r#"{"code": 401}"#)]);
    let dump = json!([[3, "https://pbs.twimg.com/media/P.jpg", {
        "tweet_id": 77, "num": 1, "extension": "jpg", "date": "2026-08-26 12:00:00",
        "author": {"name": "secretive", "nick": "S"},
    }]]);
    fs::write(ravenous.config().join("cookies/77.json"), dump.to_string()).unwrap();
    assert!(ravenous.add(&["77"]).await.toast().contains("upload Twitter cookies"));

    ravenous.upload_cookies(COOKIES).await;
    let page = ravenous.add(&["77"]).await;
    assert_eq!(page.toast(), "Added 1 post to the queue.");
    assert!(page.has("@secretive"));
}

#[tokio::test]
async fn thread_mode_adds_the_authors_own_chain() {
    let ravenous = Ravenous::start().await;
    let reply = |to: &str, id: &str| json!({"replying_to": to, "replying_to_status": id});
    ravenous.host.post_with("7", "writer", &["photo"], reply("Writer", "6"));
    ravenous.host.post_with("6", "writer", &["photo"], reply("stranger", "5"));
    ravenous.host.post("5", "stranger", &["photo"]);
    let fields = [("text", &*link("7")), ("thread_mode", "true")];
    assert_eq!(ravenous.post("/api/ingest", &fields).await.toast(), "Added 2 posts to the queue.");
}

#[tokio::test]
async fn links_reach_the_queue_even_if_the_page_is_closed() {
    let mut ravenous = Ravenous::with(|s| s.max_concurrent = 1).await;
    ravenous.host.answer("i/status/2", [Served::error(503)]); // tried again, so link 1 waits
    ravenous.host.post("1", "alice", &["photo"]);
    let text = [link("2"), link("1")].join("\n");
    let started = async {
        while ravenous.host.requests("i/status/2").is_empty() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    tokio::select! {
        _ = ravenous.form("/api/ingest", &[("text", &text)]).send() => panic!("answered too early"),
        () = started => {} // and the browser hangs up
    }
    ravenous.event("queue").await;
    assert!(ravenous.get("/api/queue").await.has("@alice"));
}

#[tokio::test]
async fn images_can_be_removed_and_restored() {
    let ravenous = Ravenous::start().await;
    ravenous.host.post("60", "picky", &["photo", "photo", "photo"]);
    ravenous.add(&["60"]).await;

    let page = ravenous.delete("/api/queue/60/media/2").await;
    assert_eq!(page.count("media-chip"), 2);
    // gone from the thumbnails and from the "Copy links" button alike
    assert!(page.has("60_1") && page.has("60_3") && !page.has("60_2"));
    assert!(page.has("Restore 1"));

    let page = ravenous.post("/api/queue/60/restore", &[]).await;
    assert_eq!(page.count("status-pending"), 3);
    assert!(!page.has("Restore"));

    for idx in 1..=3 {
        ravenous.delete(&format!("/api/queue/60/media/{idx}")).await;
    }
    assert!(ravenous.get("/api/queue").await.has("Nothing queued yet"));
    assert!(ravenous.get("/api/history").await.has("Nothing downloaded yet"));
    // the link can be added again from scratch
    assert_eq!(ravenous.add(&["60"]).await.count("media-chip"), 3);
}

#[tokio::test]
async fn a_whole_post_can_be_removed() {
    let ravenous = Ravenous::start().await;
    ravenous.host.post("55", "tester", &["photo"]);
    ravenous.add(&["55"]).await;
    assert!(ravenous.delete("/api/queue/55").await.has("Nothing queued yet"));
}

#[tokio::test]
async fn new_links_do_not_wait_behind_downloads() {
    let mut ravenous = Ravenous::start().await;
    ravenous.host.post("1", "slow", &["photo"; 4]);
    ravenous.host.post("2", "quick", &["photo"]);
    ravenous.add(&["1"]).await;
    ravenous.host.hold();
    ravenous.post("/api/download", &[]).await;

    assert_eq!(ravenous.add(&["2"]).await.toast(), "Added 1 post to the queue.");
    let page = ravenous.delete("/api/queue/1/media/1").await;
    assert!(page.toast().starts_with("Too late to remove that one"));

    ravenous.host.open();
    assert_eq!(ravenous.job().await["detail"], "4 downloaded");
}

#[tokio::test]
async fn the_share_target_adds_and_redirects() {
    let ravenous = Ravenous::start().await;
    ravenous.host.post("321", "sharer", &["photo"]);
    let query = encode(&[("text", &format!("look {}", link("321")))]);
    let page = ravenous.get(&format!("/share?{query}")).await;
    assert_eq!((page.status, page.header("location")), (303, "/?shared=1"));
    assert!(ravenous.get("/api/queue").await.has("@sharer"));
    assert_eq!(ravenous.get("/share?text=nothing").await.header("location"), "/?shared=0");
}

#[tokio::test]
async fn folder_suggestions_go_two_levels_deep() {
    let ravenous = Ravenous::start().await;
    fs::create_dir_all(ravenous.downloads().join("kpop/loona/deeper")).unwrap();
    fs::create_dir_all(ravenous.downloads().join("a & \"b\"")).unwrap();
    fs::write(ravenous.downloads().join("file.jpg"), "x").unwrap();
    let page = ravenous.get("/api/folders").await;
    assert_eq!(page.count("<option"), 3);
    assert!(page.has("value=\"kpop/loona\"") && page.has("a &#38; &#34;b&#34;"), "{}", page.text);

    // disks are not asked again for every page load
    fs::create_dir(ravenous.downloads().join("new")).unwrap();
    assert_eq!(ravenous.get("/api/folders").await.count("<option"), 3);
}

#[tokio::test]
async fn the_whole_queue_can_be_cleared() {
    let mut ravenous = Ravenous::start().await;
    ravenous.host.post("81", "ann", &["photo"]);
    ravenous.host.post("82", "ann", &["photo", "photo"]);
    ravenous.host.post("83", "ben", &["photo", "photo"]);
    ravenous.host.answer("media/82_2", [Served::error(404)]);
    ravenous.add(&["81", "82"]).await;
    ravenous.download().await;
    ravenous.post("/api/history/81/requeue", &[]).await;
    ravenous.add(&["83"]).await;
    assert_eq!(ravenous.get("/api/queue").await.count("post-card"), 3);

    let page = ravenous.delete("/api/queue").await;
    assert_eq!(page.toast(), "Cleared 3 posts from the queue.");
    assert!(page.has("Nothing queued yet"));
    // what is on the disk is still in History
    let history = ravenous.get("/api/history").await;
    assert_eq!(history.count("data-file="), 2);
    assert!(history.has("81/1") && history.has("82/1"));
    // and what was never downloaded can be added again
    assert_eq!(ravenous.add(&["83"]).await.toast(), "Added 1 post to the queue.");

    ravenous.host.hold();
    ravenous.post("/api/download", &[]).await;
    let page = ravenous.delete("/api/queue").await;
    assert!(page.toast().starts_with("Nothing to clear") && page.count("status-downloading") == 2);
    ravenous.host.open();
    assert_eq!(ravenous.job().await["detail"], "2 downloaded");
}

/// What the button on X's pages does.
#[tokio::test]
async fn posts_can_be_sent_from_x() {
    let ravenous = Ravenous::start().await;
    let script = ravenous.get("/companion/ravenous.user.js").await;
    assert!(script.header("content-type").starts_with("text/javascript"));
    assert!(script.has(&format!("const SERVER = \"{}\";", ravenous.url)));
    assert!(script.has("// @connect      127.0.0.1\n") && !script.has("__"), "{}", script.text);
    let proxied = ravenous
        .client
        .get(format!("{}/companion/ravenous.user.js", ravenous.url))
        .header("host", "ravenous.example")
        .header("x-forwarded-proto", "https");
    let proxied = proxied.send().await.unwrap().text().await.unwrap();
    assert!(proxied.contains("\"https://ravenous.example\""));

    ravenous.host.post("91", "someone", &["photo"]);
    ravenous.host.answer("i/status/92", [Served::error(503)]);
    let send = async |id: &str| -> Value {
        let page = ravenous.post("/api/companion", &[("text", &link(id))]).await;
        serde_json::from_str(&page.text).unwrap()
    };
    let sent = send("91").await;
    assert_eq!(
        (&sent["level"], &sent["message"]),
        (&json!("success"), &json!("Added 1 post to the queue."))
    );
    assert_eq!(send("91").await["message"], "1 already queued.");
    let failed = send("92").await;
    assert_eq!(failed["level"], "error");
    assert!(!failed["message"].as_str().unwrap().contains("back in the box"), "{failed}");
    assert!(ravenous.get("/api/queue").await.has("@someone"));
}
