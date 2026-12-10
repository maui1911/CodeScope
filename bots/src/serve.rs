//! `codescope-bots serve`: the host. See `docs/bots/README.md` §4 and `host-api.md` §1.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::net::TcpListener;

use crate::api::{self, AppState};
use crate::cases;
use crate::config::Repo;
use crate::db::Db;
use crate::paths::HostPaths;
use crate::store;
use crate::time;
use crate::wakes;

const EXPIRY_TICK: Duration = Duration::from_secs(15);
const LOG_TICK: Duration = Duration::from_secs(1);

/// Reads the bots repo, picks up the wakes a stop interrupted, and serves the API on loopback
/// until Ctrl-C or SIGTERM.
pub async fn serve(paths: &HostPaths) -> Result<()> {
    paths.ensure_dirs().context("creating the host's folders")?;
    let repo_dir = paths.repo_dir();
    let repo = Repo::load(&repo_dir).with_context(|| {
        format!(
            "reading the bots repo at {}; clone it there first",
            repo_dir.display()
        )
    })?;
    let name = repo.host.name.clone();
    let db = Db::open(&paths.database_file())?;
    let now = time::now();
    let recovered = db.write(move |tx| wakes::recover(tx, now)).await?;
    let state = AppState::new(db, repo, repo_dir, Arc::new(time::now));
    tokio::spawn(expire_asks(state.clone()));
    tokio::spawn(follow_log(state.clone()));
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, paths.port));
    let listener = TcpListener::bind(address)
        .await
        .with_context(|| format!("listening on {address}"))?;
    eprintln!(
        "codescope-bots: {name} serves on http://{address}; {} interrupted wakes queued again",
        recovered.len()
    );
    axum::serve(listener, api::router(state))
        .with_graceful_shutdown(stopped())
        .await?;
    Ok(())
}

async fn expire_asks(state: AppState) {
    let mut tick = tokio::time::interval(EXPIRY_TICK);
    loop {
        tick.tick().await;
        let now = state.now();
        if let Err(error) = state.db.write(move |tx| cases::expire_asks(tx, now)).await {
            eprintln!("codescope-bots: expiring asks: {error:#}");
        }
    }
}

pub(crate) async fn follow_log(state: AppState) {
    let mut tick = tokio::time::interval(LOG_TICK);
    loop {
        tick.tick().await;
        match state.db.read(store::last_seq).await {
            Ok(last) => state.db.saw(last),
            Err(error) => eprintln!("codescope-bots: reading the log: {error:#}"),
        }
    }
}

async fn stopped() {
    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut terminate) => {
                terminate.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = terminate => {}
    }
    eprintln!("codescope-bots: stopping");
}
