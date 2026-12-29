use std::fs;

use serde_json::{Value, json};

use crate::support::*;

fn names(folder: std::path::PathBuf) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn a_batch_lands_files_sidecars_and_history() {
    let mut ravenous = Ravenous::start().await;
    ravenous.host.post("101", "tester", &["photo", "photo"]);
    ravenous.add(&["101"]).await;
    let job = ravenous.download().await;
    assert_eq!(job["label"], "Batch download (2 items)");
    assert_eq!((&job["status"], &job["detail"]), (&json!("success"), &json!("2 downloaded")));

    let folder = ravenous.downloads().join("tester");
    assert_eq!(names(folder.clone()), ["101_1.jpg", "101_1.json", "101_2.jpg", "101_2.json"]);
    assert_eq!(fs::read(folder.join("101_1.jpg")).unwrap(), PIXELS);
    assert_eq!(ravenous.host.requests("name=orig").len(), 2);
    let sidecar: Value =
        serde_json::from_slice(&fs::read(folder.join("101_2.json")).unwrap()).unwrap();
    assert_eq!(sidecar["tweet_id"], "101");
    assert_eq!(sidecar["author"]["handle"], "tester");
    assert_eq!(sidecar["media"]["index"], 2);
    assert_eq!(sidecar["raw"]["text"], "Post 101");

    assert!(ravenous.get("/api/queue").await.has("Nothing queued yet"));
    assert!(ravenous.get("/api/history").await.has("@tester"));
    assert!(ravenous.add(&["101"]).await.toast().starts_with("1 already downloaded (on 20"));

    assert!(ravenous.get("/api/notifications/badge").await.has(">1<"));
    assert!(ravenous.get("/api/notifications").await.has("2 downloaded"));
    assert_eq!(ravenous.get("/api/notifications/badge").await.text, "");
    assert_eq!(ravenous.post("/api/download", &[]).await.toast(), "Nothing pending to download.");
}

#[tokio::test]
async fn photos_carry_the_details_of_their_post() {
    let mut ravenous = Ravenous::start().await;
    ravenous.host.post("103", "artist", &["photo", "photo"]);
    let picture = b"\xff\xdb\0\x03x and the picture";
    let photo = [b"\xff\xd8", &picture[..]].concat();
    ravenous.host.answer("media/103_1", [Served::ok("image/jpeg", photo)]);
    ravenous.add(&["103"]).await;
    assert_eq!(ravenous.download().await["detail"], "2 downloaded");
    let folder = ravenous.downloads().join("artist");
    let saved = fs::read(folder.join("103_1.jpg")).unwrap();
    assert!(saved.starts_with(b"\xff\xd8\xff\xe1") && saved.ends_with(picture));
    let text = String::from_utf8_lossy(&saved);
    assert!(text.contains("Post 103\0") && text.contains("ARTIST (@artist)\0"));
    assert!(text.contains("\x002014:03:0"), "{text}");

    // one that cannot take them is kept as it came
    assert_eq!(fs::read(folder.join("103_2.jpg")).unwrap(), PIXELS);
    let log = fs::read_to_string(LOGS.path().join("ravenous.log")).unwrap();
    assert!(log.contains("103_2.jpg is saved without its date and caption"));
}

#[tokio::test]
async fn removed_images_are_never_downloaded() {
    let mut ravenous = Ravenous::start().await;
    ravenous.host.post("102", "picky", &["photo", "photo", "photo"]);
    ravenous.add(&["102"]).await;
    ravenous.delete("/api/queue/102/media/2").await;
    ravenous.download().await;
    // the others keep their numbers, and the post does not wait for the missing one
    let folder = ravenous.downloads().join("picky");
    assert_eq!(names(folder), ["102_1.jpg", "102_1.json", "102_3.jpg", "102_3.json"]);
    assert_eq!(ravenous.get("/api/history").await.count("media-chip"), 2);

    // "Download again" respects the choice too, and the queue can undo it
    let page = ravenous.post("/api/history/102/requeue", &[]).await;
    assert!(page.toast().starts_with("Moved back to the queue"));
    let queue = ravenous.get("/api/queue").await;
    assert_eq!(queue.count("media-chip"), 2);
    assert!(queue.has("Restore 1"));
    assert_eq!(ravenous.download().await["detail"], "2 downloaded");
}

#[tokio::test]
async fn a_chosen_folder_must_be_inside_downloads() {
    let mut ravenous = Ravenous::start().await;
    ravenous.host.post("7", "whoever", &["photo"]);
    ravenous.add(&["7"]).await;
    let page = ravenous.post("/api/download", &[("dest", "../nope")]).await;
    assert_eq!(page.toast(), "Destination escapes the downloads folder.");
    assert!(page.has("status-pending"));
    ravenous.post("/api/download", &[("dest", "picked/place")]).await;
    ravenous.job().await;
    assert!(ravenous.downloads().join("picked/place/7_1.jpg").exists());
}

#[tokio::test]
async fn failures_are_logged_in_full_and_can_be_retried_or_dropped() {
    let mut ravenous = Ravenous::start().await;
    ravenous.host.post("66", "almost", &["photo", "photo"]);
    ravenous.host.answer("media/66_2", [Served::error(404)]);
    ravenous.add(&["66"]).await;
    let job = ravenous.download().await;
    assert_eq!(
        (&job["status"], &job["detail"]),
        (&json!("partial"), &json!("1 downloaded, 1 failed"))
    );
    assert_eq!(ravenous.host.requests("66_2").len(), 1, "a missing file is not asked for again");

    let log = fs::read_to_string(LOGS.path().join("failed_downloads.log")).unwrap();
    assert!(log.contains("photo download 66_2.jpg") && log.contains("HTTP 404"), "{log}");
    assert!(ravenous.get("/api/notifications").await.has("see the log file"));
    assert_eq!(ravenous.get("/api/queue").await.count("status-failed"), 1);
    assert!(!ravenous.get("/api/history").await.has("@almost"));

    let page = ravenous.post("/api/download", &[]).await;
    assert_eq!(page.toast(), "Downloading 1 item…");
    ravenous.job().await;

    let page = ravenous.delete("/api/queue/66/media/2").await;
    assert!(page.toast().contains("moved to History") && page.has("Nothing queued yet"));
    assert!(ravenous.get("/api/history").await.has("@almost"));
}

#[tokio::test]
async fn a_busy_host_is_asked_again() {
    let mut ravenous = Ravenous::start().await;
    ravenous.host.post("67", "busy", &["photo"]);
    let mut cut = Served::ok("image/jpeg", PIXELS);
    cut.cut_after = 5;
    let answers = [Served::error(503), cut, Served::ok("image/jpeg", PIXELS)];
    ravenous.host.answer("media/67_1", answers);
    ravenous.add(&["67"]).await;
    assert_eq!(ravenous.download().await["status"], "success");
    assert_eq!(fs::read(ravenous.downloads().join("busy/67_1.jpg")).unwrap(), PIXELS);
}

#[tokio::test]
async fn two_devices_never_download_the_same_file_twice() {
    let mut ravenous = Ravenous::start().await;
    ravenous.host.post("68", "popular", &["photo"; 4]);
    ravenous.add(&["68"]).await;
    tokio::join!(ravenous.post("/api/download", &[]), ravenous.post("/api/download", &[]));
    ravenous.job().await;
    assert_eq!(ravenous.host.requests("name=orig").len(), 4);
}

#[tokio::test]
async fn a_restart_puts_unfinished_work_back_in_the_queue() {
    let ravenous = Ravenous::start().await;
    ravenous.host.post("69", "patient", &["photo", "photo"]);
    ravenous.add(&["69"]).await;
    ravenous.host.hold();
    ravenous.post("/api/download", &[]).await;
    assert_eq!(ravenous.get("/api/queue").await.count("status-downloading"), 2);

    let mut ravenous = ravenous.restart().await;
    assert_eq!(ravenous.get("/api/queue").await.count("status-pending"), 2);
    assert!(ravenous.get("/api/notifications").await.has("Interrupted by a restart"));
    ravenous.host.open();
    assert_eq!(ravenous.download().await["detail"], "2 downloaded");
}

// --- videos ---------------------------------------------------------------------

/// Serves the files of one video as X does. Returns the video itself.
fn film(host: &Host, name: &str, size: usize) -> Vec<u8> {
    let video: Vec<u8> = (0..size).map(|i| (i / 7) as u8).collect();
    host.answer(format!("video/{name}.mp4"), [Served::ok("video/mp4", video.clone())]);
    host.answer(format!("video/{name}_poster"), [Served::ok("image/jpeg", "POSTER")]);
    let playlist =
        |lines: &str| [Served::ok("application/x-mpegurl", format!("#EXTM3U\n{lines}\n"))];
    host.answer(
        format!("video/{name}.m3u8"),
        playlist(
            r#"#EXT-X-MEDIA:TYPE=SUBTITLES,NAME="en-US",URI="/video/subs.m3u8",LANGUAGE="en-US""#,
        ),
    );
    host.answer("video/subs.m3u8", playlist("subs.vtt"));
    host.answer(
        "video/subs.vtt",
        [Served::ok("text/vtt", "WEBVTT\n\n00:00.100 --> 00:00.900\nCAPTIONS\n")],
    );
    video
}

fn holds(file: &[u8], part: &[u8]) -> bool {
    file.windows(part.len()).any(|window| window == part)
}

#[tokio::test]
async fn videos_come_straight_from_x() {
    let mut ravenous = Ravenous::start().await;
    ravenous.host.post("80", "director", &["video"]);
    let video = film(&ravenous.host, "80_1", 50_000);
    ravenous.add(&["80"]).await;
    assert_eq!(ravenous.download().await["status"], "success");

    let folder = ravenous.downloads().join("director");
    assert_eq!(names(folder.clone()), ["80_1.json", "80_1.mp4"]);
    let saved = fs::read(folder.join("80_1.mp4")).unwrap();
    assert!(holds(&saved, &video) && holds(&saved, b"CAPTIONS") && holds(&saved, b"POSTER"));
    let command = String::from_utf8_lossy(&saved);
    let command = command.lines().next().unwrap();
    assert!(command.starts_with("ffmpeg ") && command.contains(" -c copy "), "{command}");
    assert!(command.contains("title=DIRECTOR - Post 80") && command.contains("language=eng"));
    assert!(ravenous.host.requests("_small").is_empty(), "the best version is chosen");
}

#[tokio::test]
async fn dropped_connections_resume_where_they_stopped() {
    let mut ravenous = Ravenous::start().await;
    ravenous.host.post("81", "director", &["video"]);
    let video = film(&ravenous.host, "81_1", 50_000);
    let whole = Served::ok("video/mp4", video.clone());
    // the first answer is for the size
    let cut = Served { cut_after: 20_000, ..whole.clone() };
    ravenous.host.answer("video/81_1.mp4", [whole.clone(), cut, whole]);
    ravenous.add(&["81"]).await;
    assert_eq!(ravenous.download().await["status"], "success");
    assert!(holds(&fs::read(ravenous.downloads().join("director/81_1.mp4")).unwrap(), &video));
    let ranges = ravenous.host.requests("81_1.mp4 bytes=");
    assert!(ranges[0].ends_with("bytes=0-49999"), "{ranges:?}");
    assert!(ranges.len() == 2 && !ranges[1].contains("bytes=0-"), "{ranges:?}");
}

#[tokio::test]
async fn large_videos_are_fetched_in_parts() {
    let mut ravenous = Ravenous::start().await;
    ravenous.host.post("82", "director", &["video"]);
    let video = film(&ravenous.host, "82_1", 40_000_001);
    ravenous.add(&["82"]).await;
    assert_eq!(ravenous.download().await["status"], "success");
    assert_eq!(ravenous.host.requests("82_1.mp4 bytes=").len(), 4);
    let saved = fs::read(ravenous.downloads().join("director/82_1.mp4")).unwrap();
    let start = saved.iter().position(|b| *b == b'\n').unwrap() + 1;
    assert!(saved[start..].starts_with(&video));
}

#[tokio::test]
async fn ytdlp_takes_over_when_the_direct_route_fails() {
    let mut ravenous = Ravenous::with(|s| s.ffmpeg = stub("failing")).await;
    ravenous.upload_cookies(COOKIES).await;
    ravenous.host.post("83", "director", &["photo", "video"]);
    film(&ravenous.host, "83_2", 1_000);
    ravenous.add(&["83"]).await;
    assert_eq!(ravenous.download().await["status"], "success");

    let folder = ravenous.downloads().join("director");
    // nothing of either attempt is left lying around
    assert_eq!(names(folder.clone()), ["83_1.jpg", "83_1.json", "83_2.json", "83_2.mp4"]);
    let command = fs::read_to_string(folder.join("83_2.mp4")).unwrap();
    let fixed = "yt-dlp --embed-metadata --embed-thumbnail --abort-on-error -f bv+ba/b -t sleep \
                 --sub-lang en --embed-subs --cookies ";
    assert!(command.starts_with(fixed), "{command}");
    assert!(command.contains("twitter.txt -I 1 -o "), "{command}");
    assert!(command.trim().ends_with("https://x.com/director/status/83"), "{command}");
}

#[tokio::test]
async fn a_video_nobody_can_fetch_is_a_failure_with_the_tools_words() {
    let mut ravenous = Ravenous::with(|s| s.ytdlp = stub("failing")).await;
    ravenous.host.post("84", "director", &["video"]);
    ravenous.add(&["84"]).await;
    assert_eq!(ravenous.download().await["status"], "failed");
    assert!(names(ravenous.downloads().join("director")).is_empty());
    let log = fs::read_to_string(LOGS.path().join("failed_downloads.log")).unwrap();
    assert!(log.contains("video download 84_1.mp4") && log.contains("this tool always fails"));
}
