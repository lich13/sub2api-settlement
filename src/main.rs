use futures_util::FutureExt;
use settlement::{config::Config, error::Result, http::App};
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    panic::AssertUnwindSafe,
    time::Duration,
};
use tokio::sync::watch;

// Large bill results cross async and blocking workers. Share reclaimed pages
// across those workers instead of retaining a separate allocation high-water
// mark for each thread during repeated imports.
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "settlement=info".into()),
        )
        .with_target(false)
        .init();
    if let Err(e) = run().await {
        tracing::error!(status = e.status, reason = %e.message, "service stopped");
        std::process::exit(1);
    }
}

fn tcp_healthcheck(bind: SocketAddr) -> Result<()> {
    let target = if bind.ip().is_unspecified() {
        SocketAddr::new(
            if bind.is_ipv6() {
                std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
            } else {
                std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
            },
            bind.port(),
        )
    } else {
        bind
    };
    let timeout = Duration::from_secs(3);
    let mut stream = TcpStream::connect_timeout(&target, timeout)
        .map_err(|_| settlement::error::Error::unavailable())?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    stream
        .write_all(
            b"GET /settlement/healthz HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .map_err(|_| settlement::error::Error::unavailable())?;
    let mut head = [0u8; 64];
    let n = stream
        .read(&mut head)
        .map_err(|_| settlement::error::Error::unavailable())?;
    let line = std::str::from_utf8(&head[..n]).unwrap_or("");
    if !line.starts_with("HTTP/1.1 200") && !line.starts_with("HTTP/1.0 200") {
        return Err(settlement::error::Error::unavailable());
    }
    Ok(())
}

async fn wait_stop(mut rx: watch::Receiver<bool>) {
    let _ = rx.wait_for(|stopped| *stopped).await;
}

async fn run() -> Result<()> {
    let config = Config::env()?;
    let arguments = std::env::args().collect::<Vec<_>>();
    let ledger = config.data_dir.join("settlement.sqlite3");
    if arguments.get(1).is_some_and(|command| command == "backup") {
        if arguments.len() != 4 || arguments[2] != "--output" {
            return Err(settlement::error::Error::invalid(
                "用法：settlement backup --output FILE",
            ));
        }
        settlement::backup::create(&ledger, std::path::Path::new(&arguments[3])).await?;
        println!("{{\"status\":\"backed_up\",\"integrity\":\"ok\"}}");
        return Ok(());
    }
    if arguments.get(1).is_some_and(|command| command == "migrate") {
        if arguments.len() == 3 && arguments[2] == "--check" {
            println!(
                "{}",
                serde_json::to_string(&settlement::store::migrations::inspect(&ledger).await?)?
            );
        } else if arguments.len() == 2 {
            let _lock = settlement::keys::LedgerLock::acquire(&config.data_dir)?;
            let store = settlement::store::Store::open(&ledger).await?;
            store.close().await;
            println!("{{\"status\":\"migrated\"}}");
        } else {
            return Err(settlement::error::Error::invalid(
                "用法：settlement migrate [--check]",
            ));
        }
        return Ok(());
    }
    if arguments.get(1).map(String::as_str) == Some("rotate-session-key") {
        if arguments.len() != 4 || arguments[2] != "--id" {
            return Err(settlement::error::Error::invalid(
                "用法：settlement rotate-session-key --id KEY_ID",
            ));
        }
        let _lock = settlement::keys::LedgerLock::acquire(&config.data_dir)?;
        let store = settlement::store::Store::open(&ledger).await?;
        settlement::keys::rotate(&config.data_dir, &store, &arguments[3]).await?;
        store.close().await;
        println!("{{\"status\":\"rotated\"}}");
        return Ok(());
    }
    if arguments.get(1).map(String::as_str) == Some("healthcheck") {
        return tcp_healthcheck(config.bind);
    }
    if arguments.len() != 1 {
        return Err(settlement::error::Error::invalid(
            "命令无效，可用命令：healthcheck、backup、migrate、rotate-session-key",
        ));
    }
    let app = App::new(config).await?;
    app.recover_deletions().await?;
    app.reminders.recover(&app).await?;
    let _ = app.service.sync(true).await;
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let mut tasks = tokio::task::JoinSet::new();
    for kind in ["sync", "accounts", "deletions", "reminders"] {
        if kind == "reminders" && !app.reminders.enabled() {
            continue;
        }
        if kind != "deletions" && !app.config.background {
            continue;
        }
        let app = app.clone();
        let cancel = cancel_rx.clone();
        tasks.spawn(async move {
            let mut failures = 0;
            loop {
                if kind == "deletions" {
                    tokio::select! {
                        _ = wait_stop(cancel.clone()) => break,
                        _ = app.deletion_wake.notified() => {},
                        _ = tokio::time::sleep(Duration::from_secs(5)), if app.config.background => {},
                    }
                }
                let tick = AssertUnwindSafe(async {
                    match kind {
                        "sync" => app.service.sync(false).await,
                        "accounts" => {
                            if app.service.inventory.refresh(false).await["error"].is_null() { Ok(()) }
                            else { Err(settlement::error::Error::unavailable()) }
                        },
                        "reminders" => app.reminders.tick(&app).await,
                        _ => app.pending_deletions().await,
                    }
                }).catch_unwind().await;
                let ok = matches!(tick, Ok(Ok(())));
                if tick.is_err() {
                    tracing::error!(task=kind, status="restarting");
                    if kind == "deletions" { let _ = app.recover_deletions().await; }
                }
                failures = if ok { 0 } else { (failures + 1).min(4) };
                tracing::debug!(task=kind, failures, request_capacity=app.requests.available_permits(), calculation_capacity=app.service.cpu.available_permits());
                if kind != "deletions" {
                    let delay = if kind == "sync" || kind == "reminders" { 60 + failures * 5 } else { 5 };
                    tokio::select! {
                        _ = wait_stop(cancel.clone()) => break,
                        _ = tokio::time::sleep(Duration::from_secs(delay)) => {},
                    }
                }
            }
        });
    }
    let listener = tokio::net::TcpListener::bind(app.config.bind).await?;
    let stop = cancel_tx.clone();
    let server = axum::serve(
        listener,
        app.router()
            .into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown_signal().await;
        let _ = stop.send(true);
    });
    let result = server.await;
    let _ = cancel_tx.send(true);
    while let Some(result) = tasks.join_next().await {
        if result.is_err() {
            tracing::error!(task = "background", status = "stopped");
        }
    }
    let _ = app.service.flush_sync_state().await;
    app.service.source.close().await;
    app.service.store.close().await;
    result?;
    Ok(())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("signal registration");
        tokio::select! {_=tokio::signal::ctrl_c()=>{},_=term.recv()=>{}}
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
