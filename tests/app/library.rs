use std::fs;

use serde_json::{Value, json};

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

#[tokio::test]
async fn the_carousel_goes_through_every_file_in_history() {
    let mut ravenous = Ravenous::start().await;
    let ids: Vec<String> = (2000..2070).map(|n| n.to_string()).collect();
    for id in &ids {
        ravenous.host.post(id, if id == "2003" { "rare" } else { "often" }, &["photo", "photo"]);
    }
    ravenous.add(&ids.iter().map(String::as_str).collect::<Vec<_>>()).await;
    ravenous.delete("/api/queue/2003/media/1").await;
    ravenous.download().await;
    let page = async |query: &str| -> Value {
        let page = ravenous.get(&format!("/api/history/files{query}")).await;
        serde_json::from_str(&page.text).unwrap()
    };

    let first = page("").await;
    assert_eq!(
        (&first["total"], &first["posts"], &first["more"]),
        (&json!(139), &json!(60), &json!(true))
    );
    let rest = page("?offset=60").await;
    assert_eq!((&rest["posts"], &rest["more"]), (&json!(70), &json!(false)));
    let count = |page: &Value| page["files"].as_array().unwrap().len();
    assert_eq!(count(&first) + count(&rest), 139);
    assert_eq!(count(&page("?shown=70").await), 139);

    let found = page("?q=rare").await;
    assert_eq!((&found["total"], count(&found)), (&json!(1), 1)); // without the removed one
    let file = &found["files"][0];
    assert_eq!((&file["file"], &file["kind"]), (&json!("2003/2"), &json!("photo")));
    assert_eq!((&file["handle"], &file["text"]), (&json!("rare"), &json!("Post 2003")));
}

#[tokio::test]
async fn downloaded_files_can_be_looked_at() {
    let mut ravenous = Ravenous::start().await;
    ravenous.host.post("41", "artist", &["photo", "video"]);
    ravenous.host.answer("video/41_2.mp4", [Served::ok("video/mp4", vec![7; 5_000])]);
    ravenous.add(&["41"]).await;
    assert_eq!(ravenous.get("/files/41/1").await.status, 404, "nothing saved yet");
    ravenous.download().await;

    let photo = ravenous.get("/files/41/1").await;
    assert_eq!((photo.status, photo.header("content-type")), (200, "image/jpeg"));
    assert!(photo.header("cache-control").contains("immutable"));
    // players ask for parts, which must not come compressed
    let part = ravenous.client.get(format!("{}/files/41/2", ravenous.url));
    let part = part.header("range", "bytes=0-99").header("accept-encoding", "gzip");
    let part = part.send().await.unwrap();
    assert_eq!(
        (part.status().as_u16(), &part.headers()["content-type"]),
        (206, &"video/mp4".parse().unwrap())
    );
    assert_eq!(part.bytes().await.unwrap().len(), 100);

    // small copies are made once
    let small = ravenous.get("/files/41/1/small").await;
    assert!(small.text.starts_with("ffmpeg ") && small.has("accurate_rnd"), "{}", small.text);
    let copy = ravenous.config().join("cache/previews/41_1.jpg");
    fs::write(&copy, "kept").unwrap();
    assert_eq!(ravenous.get("/files/41/1/small").await.text, "kept");
    // a video's comes from the preview picture inside it
    assert!(ravenous.get("/files/41/2/small").await.has("-map 0:v:1"));

    // a file that was moved by hand
    fs::remove_file(ravenous.downloads().join("artist/41_1.jpg")).unwrap();
    let gone = ravenous.get("/files/41/1").await;
    assert_eq!((gone.status, gone.header("cache-control")), (404, ""));
    let log = fs::read_to_string(LOGS.path().join("ravenous.log")).unwrap();
    assert!(log.contains("artist/41_1.jpg is not on the disk any more"));
    for path in ["/files/41/3", "/files/42/1", "/files/..%2F41/1/small"] {
        assert_eq!(ravenous.get(path).await.status, 404, "{path}");
    }
}

#[tokio::test]
async fn a_photo_stands_in_for_a_small_copy_that_cannot_be_made() {
    let mut ravenous = Ravenous::with(|s| s.ffmpeg = stub("failing")).await;
    ravenous.host.post("43", "artist", &["photo"]);
    ravenous.add(&["43"]).await;
    ravenous.download().await;
    let small = ravenous.get("/files/43/1/small").await;
    assert_eq!((small.status, small.header("content-type")), (200, "image/jpeg"));
    assert!(small.has("not really a picture"));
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

#[tokio::test]
async fn history_can_be_filtered_by_account_and_kind() {
    let mut ravenous = Ravenous::start().await;
    ravenous.host.post("61", "alice", &["photo", "video", "gif"]);
    ravenous.host.post("62", "alice", &["photo"]);
    ravenous.host.post("63", "Bob_1", &["video"]);
    ravenous.add(&["61", "62", "63"]).await;
    assert!(!ravenous.get("/api/history/accounts").await.has("@"), "nothing downloaded yet");
    for id in ["61_2", "61_3", "63_1"] {
        ravenous.host.answer(format!("video/{id}.mp4"), [Served::ok("video/mp4", "x")]);
    }
    ravenous.download().await;

    let accounts = ravenous.get("/api/history/accounts?account=Bob_1").await;
    assert!(accounts.has("<option value=\"alice\">@alice (4)"), "{}", accounts.text);
    assert!(accounts.has("<option value=\"Bob_1\" selected>@Bob_1 (1)"), "{}", accounts.text);
    // the chosen one stays a choice after its last file is gone
    assert!(ravenous.get("/api/history/accounts?account=eve").await.has("selected>@eve (0)"));

    for (query, posts, files) in [
        ("account=alice", 2, 4),
        ("kind=images", 2, 2),
        ("kind=videos", 2, 3),
        ("account=alice&kind=videos", 1, 2),
        ("account=alice&kind=images&q=62", 1, 1),
        ("account=bob_1&kind=images", 0, 0),
    ] {
        let list = ravenous.get(&format!("/api/history?{query}")).await;
        assert_eq!(
            (list.count("history-card"), list.count("data-file=")),
            (posts, files),
            "{query}"
        );
        let page = ravenous.get(&format!("/api/history/files?{query}")).await;
        let page: Value = serde_json::from_str(&page.text).unwrap();
        assert_eq!(page["files"].as_array().unwrap().len(), files, "{query}");
        assert_eq!(page["total"], files, "{query}");
    }
    assert!(ravenous.get("/api/history?kind=images&account=Bob_1").await.has("Nothing matches."));
}

#[tokio::test]
async fn a_deleted_file_is_gone_everywhere() {
    let mut ravenous = Ravenous::start().await;
    ravenous.host.post("64", "artist", &["photo", "photo"]);
    ravenous.add(&["64"]).await;
    ravenous.download().await;
    ravenous.get("/files/64/1/small").await;
    let folder = ravenous.downloads().join("artist");
    let small = ravenous.config().join("cache/previews/64_1.jpg");
    assert!(small.exists());

    assert_eq!(ravenous.delete("/api/files/64/1").await.status, 204);
    let left: Vec<_> = fs::read_dir(&folder).unwrap().map(|f| f.unwrap().file_name()).collect();
    assert_eq!(left.len(), 2, "{left:?}"); // the other one and its sidecar
    assert!(!small.exists() && ravenous.get("/files/64/1").await.status == 404);
    assert_eq!(ravenous.get("/api/history").await.count("data-file="), 1);
    let report = ravenous.get("/api/jobs/1").await;
    assert!(report.count("data-file=") == 1 && report.has("64_1<br>removed since"));
    assert_eq!(ravenous.delete("/api/files/64/1").await.status, 204, "from another device");

    // with its last file the post is forgotten, and can be added again
    ravenous.delete("/api/files/64/2").await;
    assert!(ravenous.get("/api/history").await.has("Nothing downloaded yet"));
    assert!(ravenous.add(&["64"]).await.toast().starts_with("Added 1 post"));
}

#[tokio::test]
async fn a_file_that_cannot_be_deleted_stays_and_is_explained() {
    let mut ravenous = Ravenous::start().await;
    ravenous.host.post("65", "artist", &["photo"]);
    ravenous.add(&["65"]).await;
    ravenous.download().await;
    // a folder in its place: not even root can remove that like a file
    let path = ravenous.downloads().join("artist/65_1.jpg");
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    let page = ravenous.delete("/api/files/65/1").await;
    assert_eq!(page.status, 500);
    assert!(page.toast().starts_with("Deleting 65_1 failed"), "{}", page.toast());
    let log = fs::read_to_string(LOGS.path().join("failed_downloads.log")).unwrap();
    assert!(log.contains("FAILED: delete") && log.contains("artist/65_1.jpg"));
    assert!(ravenous.get("/api/history").await.has("65/1"));

    // nor while it is being downloaded again
    fs::remove_dir(&path).unwrap();
    ravenous.post("/api/history/65/requeue", &[]).await;
    ravenous.host.hold();
    ravenous.post("/api/download", &[]).await;
    let page = ravenous.delete("/api/files/65/1").await;
    assert_eq!((page.status, page.toast().contains("right now")), (409, true));
}
