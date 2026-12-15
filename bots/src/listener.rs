//! The addresses the host serves besides its API's: the hooks' and the phone page's. Each is
//! plain HTTP with one request per connection, and limits that keep whoever reaches it from
//! tying up the host. See `docs/bots/host-api.md` §1.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware;
use axum::response::Response;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use serde_json::json;
use tokio::net::TcpListener;

use crate::api::AppState;
use crate::store;

const RETRY: Duration = Duration::from_secs(60);

/// What one address gives whoever connects to it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    /// The most connections open at once.
    pub connections: usize,
    /// How long a request's headers may take.
    pub headers_within: Duration,
    /// How long a connection lasts, unless it becomes a WebSocket.
    pub answered_within: Duration,
}

/// How an address that cannot be bound is told.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Off {
    /// The log entry: `hooks.off`.
    pub kind: &'static str,
    /// What does not happen, as stderr says it: `no hook is heard`.
    pub lost: &'static str,
}

/// Binds `address`; while it cannot be bound, says why once and tries again every minute. `None`
/// when the host stops first.
pub(crate) async fn bind(address: SocketAddr, state: &AppState, off: Off) -> Option<TcpListener> {
    let mut stopping = state.stopping();
    let mut said: Option<String> = None;
    loop {
        match TcpListener::bind(address).await {
            Ok(listener) => return Some(listener),
            Err(error) => {
                let why = format!("listening on {address}: {error}");
                if said.as_ref() != Some(&why) {
                    eprintln!("codescope-bots: {} on {address}: {why}", off.lost);
                    note(state, off.kind, json!({ "address": address, "why": why })).await;
                    said = Some(why);
                }
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(RETRY) => {}
            _ = stopping.wait_for(|stop| *stop) => return None,
        }
    }
}

/// Serves `app` on `listener` within `limits`, until the host stops.
pub(crate) async fn serve(
    listener: TcpListener,
    app: Router,
    limits: Limits,
    mut stopping: tokio::sync::watch::Receiver<bool>,
) {
    let permits = Arc::new(tokio::sync::Semaphore::new(limits.connections));
    // hyper's own `keep_alive(false)` writes `connection: close` over a WebSocket's `upgrade`.
    let app = app.layer(middleware::map_response(|mut response: Response| async {
        if response.status() != StatusCode::SWITCHING_PROTOCOLS {
            let close = HeaderValue::from_static("close");
            response.headers_mut().insert(header::CONNECTION, close);
        }
        response
    }));
    let service = TowerToHyperService::new(app);
    loop {
        let permit = tokio::select! {
            permit = permits.clone().acquire_owned() => permit,
            _ = stopping.wait_for(|stop| *stop) => return,
        };
        let Ok(permit) = permit else { return };
        let accepted = tokio::select! {
            accepted = listener.accept() => accepted,
            _ = stopping.wait_for(|stop| *stop) => return,
        };
        let stream = match accepted {
            Ok((stream, _)) => stream,
            Err(error) => {
                eprintln!("codescope-bots: accepting a connection: {error}");
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        let service = service.clone();
        tokio::spawn(async move {
            let _held = permit;
            // A connection that becomes a WebSocket is done here: whoever took it over counts it.
            let connection = hyper::server::conn::http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(limits.headers_within)
                .serve_connection(TokioIo::new(stream), service)
                .with_upgrades();
            let _ = tokio::time::timeout(limits.answered_within, connection).await;
        });
    }
}

/// Writes `kind` in the host's log.
pub(crate) async fn note(state: &AppState, kind: &'static str, data: serde_json::Value) {
    let now = state.now();
    let logged = state.db.write(move |tx| store::log(tx, now, kind, data)).await;
    if let Err(error) = logged {
        eprintln!("codescope-bots: logging {kind}: {error:#}");
    }
}
