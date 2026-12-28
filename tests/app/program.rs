//! The program itself: start, health check, and a prompt stop.
#![cfg(unix)]

use std::{
    net::TcpListener,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[test]
fn it_starts_answers_and_stops_promptly() {
    let dir = tempfile::tempdir().unwrap();
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let ravenous = |args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ravenous"));
        command
            .args(args)
            .env("CONFIG_DIR", dir.path().join("config"))
            .env("DOWNLOADS_DIR", dir.path().join("downloads"))
            .env("PORT", port.to_string())
            .env("MAX_CONCURRENT", "many") // a typo must not keep it from starting
            .stderr(Stdio::null());
        command
    };
    let healthy = || ravenous(&["healthcheck"]).status().unwrap().success();
    assert!(!healthy());

    let mut server = ravenous(&[]).spawn().unwrap();
    let started = Instant::now();
    while !healthy() {
        assert!(started.elapsed() < Duration::from_secs(10), "it did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    // an open page must not hold up the end
    let page = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    std::io::Write::write_all(&mut &page, b"GET /api/events HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();

    let stopping = Instant::now();
    assert!(Command::new("kill").arg(server.id().to_string()).status().unwrap().success());
    assert!(server.wait().unwrap().success());
    assert!(stopping.elapsed() < Duration::from_secs(3));
    assert!(dir.path().join("config/logs/ravenous.log").exists());
}
