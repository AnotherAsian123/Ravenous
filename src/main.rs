use std::{
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    process::ExitCode,
    time::Duration,
};

use anyhow::Context;
use ravenous::{App, config::Settings, logging, web};

fn main() -> ExitCode {
    let settings = Settings::from_env();
    if std::env::args().nth(1).as_deref() == Some("healthcheck") {
        return if healthy(settings.port) { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    // The work is waiting for disks and networks, not computing: a few threads
    // serve any machine and keep memory low on servers with many cores.
    let cores = std::thread::available_parallelism().map_or(2, usize::from);
    let result = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(cores.min(4))
        .enable_all()
        .build()
        .context("could not start")
        .and_then(|runtime| runtime.block_on(serve(settings)));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Ravenous could not run: {e:?}");
            ExitCode::FAILURE
        }
    }
}

async fn serve(settings: Settings) -> anyhow::Result<()> {
    settings.ensure_dirs().context("could not create the config or downloads folder")?;
    logging::setup(&settings.logs_dir())?;
    log::info!(
        "Ravenous {} starting: config={} downloads={}",
        env!("CARGO_PKG_VERSION"),
        settings.config_dir.display(),
        settings.downloads_dir.display()
    );
    let address = SocketAddr::from((Ipv4Addr::UNSPECIFIED, settings.port));
    let app = App::new(settings)?;
    let watcher = app.watcher.clone();
    tokio::spawn(async move { watcher.run_daily().await });
    let thumbs = app.thumbs.clone();
    tokio::spawn(async move { thumbs.prune_daily().await });

    let listener = tokio::net::TcpListener::bind(address)
        .await
        .with_context(|| format!("could not listen on {address}"))?;
    log::info!("Listening on {address}");
    // No draining: live event streams never end by themselves. Stopping drops
    // every task, which removes half-written files and kills running tools;
    // the next start puts their items back in the queue.
    tokio::select! {
        served = axum::serve(listener, web::router(app)) => served?,
        () = stop_signal() => log::info!("Ravenous shutting down"),
    }
    Ok(())
}

async fn stop_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut terminate = signal(SignalKind::terminate()).expect("signal handlers are available");
        tokio::select! {
            _ = terminate.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}

/// `ravenous healthcheck`: asks the running app, for Docker's HEALTHCHECK.
fn healthy(port: u16) -> bool {
    let ask = || -> std::io::Result<String> {
        let limit = Some(Duration::from_secs(4));
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))?;
        stream.set_read_timeout(limit)?;
        stream.set_write_timeout(limit)?;
        stream.write_all(b"GET /healthz HTTP/1.0\r\n\r\n")?;
        let mut answer = String::new();
        stream.read_to_string(&mut answer)?;
        Ok(answer)
    };
    ask().is_ok_and(|answer| answer.contains(" 200 "))
}
