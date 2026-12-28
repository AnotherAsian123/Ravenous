use std::fs;

use serde_json::json;

use crate::support::*;

#[tokio::test]
async fn history_can_be_searched_and_keeps_what_was_open() {
    let mut ravenous = Ravenous::start().await;
    let ids: Vec<String> = (1000..1065).map(|n| n.to_string()).collect();
    for (n, id) in ids.iter().enumerate() {
        ravenous.host.post(id, if n < 5 { "alice" } else { "bob" }, &["photo"]);
    }
    ravenous.add(&ids.iter().map(String::as_str).collect::<Vec<_>>()).await;
    ravenous.download().await;

    let first = ravenous.get("/api/history").await;
    assert_eq!(first.count("history-card"), 60);
    assert!(first.has("offset=60"));
    let rest = ravenous.get("/api/history?q=&offset=60").await;
    assert_eq!(rest.count("history-card"), 5);
    assert!(!rest.has("Show more"));
    // a refresh of a page that already shows everything
    assert_eq!(ravenous.get("/api/history?q=&shown=65").await.count("history-card"), 65);

    let found = ravenous.get("/api/history?q=ALICE").await;
    assert_eq!(found.count("history-card"), 5);
    assert!(!found.has("@bob"));
    assert!(ravenous.get("/api/history?q=%3Czzz").await.has("No matches for &ldquo;&#60;zzz"));
}

fn timeline(entries: &[(u64, u32, &str)], host: &str) -> String {
    let mut dump = vec![json!([2, {"category": "twitter"}])];
    for (id, num, kind) in entries {
        let url = format!("{host}/media/T{id}_{num}.jpg");
        dump.push(json!([3, url, {"tweet_id": id, "num": num, "type": kind}]));
    }
    json!(dump).to_string()
}

#[tokio::test]
async fn watched_accounts_fill_the_digest() {
    let mut ravenous = Ravenous::start().await;
    assert!(ravenous.get("/api/digest").await.has("No watched accounts yet"));
    let page = ravenous.post("/api/watch", &[("handle", "not a handle!")]).await;
    assert!(page.toast().contains("valid @handle"));
    let page = ravenous.post("/api/watch", &[("handle", "@Some_Idol")]).await;
    assert!(page.has("@Some_Idol") && page.toast().starts_with("Watching @Some_Idol"));
    let page = ravenous.post("/api/watch", &[("handle", "some_idol")]).await;
    assert!(page.toast().contains("already watched"));

    assert!(ravenous.get("/api/digest").await.has("needs Twitter cookies"));
    ravenous.post("/api/watch/fetch", &[]).await;
    let job = ravenous.job().await;
    assert_eq!(job["status"], "failed");
    assert!(job["detail"].as_str().unwrap().contains("cookies required"));

    ravenous.upload_cookies(COOKIES).await;
    let dump = ravenous.config().join("cookies/Some_Idol.json");
    let host = ravenous.host.url.clone();
    let seen = [(2000, 1, "photo"), (2000, 2, "photo"), (1500, 1, "video")];
    fs::write(&dump, timeline(&seen, &host)).unwrap();
    ravenous.post("/api/watch/fetch", &[]).await;
    let job = ravenous.job().await;
    assert_eq!(
        (&job["label"], &job["detail"]),
        (&json!("Watch fetch (1 account)"), &json!("3 new items"))
    );
    let digest = ravenous.get("/api/digest").await;
    assert_eq!(digest.count("name=\"ids\""), 3);
    assert_eq!(digest.count("/thumbs/2000_"), 2);
    let thumb = ravenous.get("/thumbs/2000_1.jpg").await;
    assert_eq!((thumb.status, thumb.header("content-type")), (200, "image/jpeg"));

    // only what is new is added the next time
    fs::write(&dump, timeline(&[&[(2500, 1, "photo")][..], &seen].concat(), &host)).unwrap();
    ravenous.post("/api/watch/fetch", &[]).await;
    assert_eq!(ravenous.job().await["detail"], "1 new item");

    let page = ravenous.delete("/api/watch/Some_Idol").await;
    assert!(page.toast().contains("Stopped watching"));
    assert_eq!(ravenous.get("/thumbs/2000_1.jpg").await.status, 404);
}

#[tokio::test]
async fn picked_tiles_are_queued_and_failed_ones_stay_selectable() {
    let mut ravenous = Ravenous::start().await;
    ravenous.upload_cookies(COOKIES).await;
    ravenous.post("/api/watch", &[("handle", "idol")]).await;
    let dump = timeline(&[(31, 1, "photo"), (32, 1, "photo")], &ravenous.host.url);
    fs::write(ravenous.config().join("cookies/idol.json"), dump).unwrap();
    ravenous.post("/api/watch/fetch", &[]).await;
    ravenous.job().await;
    assert_eq!(ravenous.post("/api/digest/queue", &[]).await.toast(), "Select some tiles first.");

    ravenous.host.post("31", "idol", &["photo"]); // 32 has been deleted since
    let page = ravenous.post("/api/digest/queue", &[("ids", "1"), ("ids", "2")]).await;
    assert!(page.toast().starts_with("Queued 1 post for download. 1 failed"), "{}", page.toast());
    assert_eq!(page.count("tile-queued"), 1);
    assert!(ravenous.get("/api/queue").await.has("@idol"));
}

#[tokio::test]
async fn loose_files_are_sorted_into_account_folders() {
    let mut ravenous = Ravenous::start().await;
    let loose = ravenous.downloads().join("loose");
    ravenous.host.post("555555555", "early", &["photo"]);
    ravenous.host.post("777777777", "later", &["photo"]);
    ravenous.add(&["555555555"]).await;
    ravenous.post("/api/download", &[("dest", "loose")]).await; // leaves a sidecar
    ravenous.job().await;
    fs::write(loose.join("777777777_1.jpg"), "x").unwrap();
    fs::write(loose.join("888888888_1.jpg"), "x").unwrap();
    fs::write(loose.join("holiday.jpg"), "x").unwrap();

    let plan = ravenous.post("/api/sort/plan", &[("folder", "loose")]).await;
    assert!(plan.has("early/ <em>(sidecar)") && plan.has("later/ <em>(resolved)"), "{}", plan.text);
    assert!(plan.has("post could not be resolved (post not found"), "{}", plan.text);
    assert!(plan.has("no sidecar and no tweet id in the filename") && plan.has("Apply (2 moves)"));
    assert!(loose.join("777777777_1.jpg").exists(), "nothing moves before Apply");

    let done = ravenous.post("/api/sort/apply", &[("folder", "loose")]).await;
    assert!(done.has("2 moved, 2 skipped"));
    let folder = ravenous.downloads().join("early");
    assert!(folder.join("555555555_1.jpg").exists() && folder.join("555555555_1.json").exists());
    // History knows where the file went
    assert!(ravenous.get("/api/history").await.has("early/555555555_1.jpg"));

    for (folder, problem) in [("../..", "escapes"), ("nowhere", "does not exist")] {
        let page = ravenous.post("/api/sort/plan", &[("folder", folder)]).await;
        assert!(page.toast().contains(problem), "{}", page.toast());
    }
}
