use serde_json::json;

use crate::support::*;

#[tokio::test]
async fn a_report_shows_what_became_of_every_file() {
    let mut ravenous = Ravenous::start().await;
    ravenous.host.post("51", "alice", &["photo", "photo"]);
    ravenous.host.post("52", "bob", &["photo", "photo"]);
    ravenous.host.answer("media/52_2", [Served::error(404)]);
    assert!(ravenous.get("/api/jobs").await.has("No jobs yet"));
    ravenous.add(&["51", "52"]).await;
    let job = ravenous.download().await;
    assert_eq!(job["id"], 1);

    let list = ravenous.get("/api/jobs").await;
    assert!(list.has("Batch download (4 items)") && list.has("3 downloaded, 1 failed"));
    let downloads = ravenous.get("/api/jobs/1").await;
    assert_eq!(downloads.count("data-file="), 3);
    assert!(downloads.has("data-file=\"52/1\"") && downloads.has("Failures (1)"));
    let posts = ravenous.get("/api/jobs/1?part=posts").await;
    assert!(posts.has("2 of 2") && posts.has("status-done"));
    assert!(posts.has("1 of 2") && posts.has("status-failed"));
    let log = ravenous.get("/api/jobs/1?part=log").await;
    assert!(log.has("Started: Batch") && log.has("alice/51_1.jpg") && log.has("Finished: 3"));
    let failures = ravenous.get("/api/jobs/1?part=failures").await;
    assert_eq!(failures.count("report-failure"), 1);
    assert!(failures.has("Downloading 52_2.jpg failed: HTTP 404"), "{}", failures.text);
    assert!(failures.has("https://x.com/bob/status/52") && failures.has("media/52_2"));
}

/// A report is a record: what happens to the files later does not change it.
#[tokio::test]
async fn later_jobs_leave_earlier_reports_alone() {
    let mut ravenous = Ravenous::start().await;
    ravenous.host.post("53", "carol", &["photo", "photo"]);
    ravenous.host.answer("media/53_2", [Served::error(404), Served::ok("image/jpeg", PIXELS)]);
    ravenous.add(&["53"]).await;
    ravenous.download().await;
    ravenous.download().await;
    let first = ravenous.get("/api/jobs/1?part=failures").await;
    assert!(first.has("Failures (1)") && first.has("53_2.jpg failed"));
    let second = ravenous.get("/api/jobs/2").await;
    assert!(second.has("Downloads (1)") && second.has("data-file=\"53/2\""));

    ravenous.post("/api/history/53/requeue", &[]).await;
    ravenous.delete("/api/queue/53").await;
    assert!(ravenous.get("/api/jobs/1?part=log").await.has("carol/53_1.jpg"));
}

#[tokio::test]
async fn a_running_job_can_be_followed_and_a_restart_shows() {
    let mut ravenous = Ravenous::start().await;
    ravenous.host.post("54", "dave", &["photo", "photo", "photo"]);
    ravenous.add(&["54"]).await;
    ravenous.host.hold();
    ravenous.post("/api/download", &[]).await;
    ravenous.event("started").await;
    let list = ravenous.get("/api/jobs").await;
    assert!(list.has("0 of 3 finished") && list.has("running"));
    assert!(!ravenous.get("/api/notifications").await.has("Batch"), "the bell is for results");
    assert!(ravenous.get("/api/jobs/1").await.has("Files appear here as they finish"));

    let ravenous = ravenous.restart().await;
    let report = ravenous.get("/api/jobs/1?part=posts").await;
    assert!(report.has("Interrupted by a restart") && report.has("status-interrupted"));
}

#[tokio::test]
async fn jobs_without_files_still_have_a_report() {
    let mut ravenous = Ravenous::start().await;
    ravenous.post("/api/watch", &[("handle", "idol")]).await;
    ravenous.post("/api/watch/fetch", &[]).await;
    ravenous.job().await;
    let report = ravenous.get("/api/jobs/1").await;
    assert!(report.has("Watch fetch (1 account)") && report.has("cookies required"));
    assert!(!report.has("Downloads ("));
    assert!(ravenous.get("/api/jobs/99").await.has("no longer kept"));
}

#[tokio::test]
async fn long_reports_are_cut_until_all_is_asked_for() {
    let mut ravenous = Ravenous::start().await;
    let ids: Vec<String> = (3000..3060).map(|n| n.to_string()).collect();
    for id in &ids {
        ravenous.host.post(id, "eve", &["photo"; 4]);
    }
    ravenous.add(&ids.iter().map(String::as_str).collect::<Vec<_>>()).await;
    ravenous.download().await;
    let cut = ravenous.get("/api/jobs/1").await;
    assert_eq!(cut.count("data-file="), 200);
    assert!(cut.has("Downloads (240)") && cut.has("Show all"));
    let all = ravenous.get("/api/jobs/1?part=downloads&all=true").await;
    assert_eq!(all.count("data-file="), 240);
    assert!(!all.has("Show all") && !ravenous.get("/api/jobs/1?part=posts").await.has("Show all"));
}

#[tokio::test]
async fn a_running_job_can_be_stopped() {
    let mut ravenous = Ravenous::start().await;
    ravenous.host.post("56", "fay", &["photo"]);
    ravenous.host.post("57", "fay", &["photo"; 3]);
    ravenous.add(&["56"]).await;
    ravenous.download().await;
    ravenous.add(&["57"]).await;
    ravenous.host.hold();
    ravenous.post("/api/download", &[]).await;
    assert!(ravenous.get("/api/jobs/2").await.has("/api/jobs/2/stop"));
    assert_eq!(ravenous.post("/api/jobs/2/stop", &[]).await.status, 204);
    let job = ravenous.job().await;
    assert_eq!(
        (&job["status"], &job["detail"]),
        (&json!("stopped"), &json!("0 downloaded, 3 back in the queue"))
    );

    let queue = ravenous.get("/api/queue").await;
    assert_eq!(queue.count("status-pending"), 3);
    let left = std::fs::read_dir(ravenous.downloads().join("fay")).unwrap().count();
    assert_eq!(left, 2, "only the first file and its sidecar");
    let report = ravenous.get("/api/jobs/2?part=posts").await;
    assert!(report.has("status-stopped") && !report.has("/api/jobs/2/stop"));
    assert!(!ravenous.get("/api/notifications").await.has("see the log file"));
    assert!(ravenous.post("/api/jobs/2/stop", &[]).await.toast().contains("already finished"));

    ravenous.host.open();
    assert_eq!(ravenous.download().await["detail"], "3 downloaded");
}

/// Stopping ends the tool that is running, not only the wait for it.
#[tokio::test]
async fn a_watch_fetch_can_be_stopped() {
    let mut ravenous = Ravenous::with(|s| s.gallery_dl = stub("endless")).await;
    ravenous.upload_cookies(COOKIES).await;
    ravenous.post("/api/watch", &[("handle", "idol")]).await;
    ravenous.post("/api/watch/fetch", &[]).await;
    let note = ravenous.config().join("cookies/pid");
    let pid = loop {
        match std::fs::read_to_string(&note) {
            Ok(pid) if pid.ends_with('\n') => break pid,
            _ => tokio::time::sleep(std::time::Duration::from_millis(10)).await,
        }
    };
    ravenous.post("/api/jobs/1/stop", &[]).await;
    assert_eq!(ravenous.job().await["status"], "stopped");
    let running = std::path::PathBuf::from(format!("/proc/{}/cmdline", pid.trim()));
    for _ in 0..100 {
        if !std::fs::read(&running).is_ok_and(|line| !line.is_empty()) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("the tool is still running");
}
