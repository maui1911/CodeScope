//! The event stream: the host's log after a client's cursor, then every change as it is written,
//! over one WebSocket. See `docs/bots/host-api.md` §4.

use std::time::Duration;

use anyhow::Result;
use axum::body::Bytes;
use axum::extract::State;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::response::Response;
use codescope_bots_proto::api::{Change, Scope};
use rusqlite::params;
use serde::Deserialize;
use serde_json::json;

use crate::api::{AppState, Failure, Params, allow};
use crate::devices::Device;
use crate::store;
use crate::time::{DAY, Millis, rfc3339};
use crate::views;

/// How far back the stream replays; an older cursor gets `resync`.
pub const REPLAY: Millis = 7 * DAY;

/// The close code that ends the stream of a device the host revoked.
pub const REVOKED: u16 = 4401;

const BATCH: usize = 500;
const PING: Duration = Duration::from_secs(30);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StreamQuery {
    after: Option<i64>,
}

pub(crate) async fn upgrade(
    device: Device,
    State(state): State<AppState>,
    Params(query): Params<StreamQuery>,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Result<Response, Failure> {
    allow(&device, Scope::Read)?;
    let upgrade = upgrade.map_err(|rejection| Failure::bad(rejection.body_text()))?;
    Ok(upgrade.on_upgrade(move |socket| run(socket, state, device, query.after)))
}

async fn run(mut socket: WebSocket, state: AppState, device: Device, after: Option<i64>) {
    let closing = match pump(&mut socket, &state, &device, after).await {
        Ok(closing) => closing,
        Err(error) => {
            eprintln!("codescope-bots: the stream of {}: {error:#}", device.id);
            Some(close(1011, "the host failed"))
        }
    };
    if let Some(frame) = closing {
        let _ = socket.send(Message::Close(Some(frame))).await;
    }
}

fn close(code: u16, reason: &'static str) -> CloseFrame {
    CloseFrame {
        code,
        reason: reason.into(),
    }
}

enum Start {
    After(i64),
    Resync(i64),
}

async fn start(state: &AppState, after: Option<i64>, now: Millis) -> Result<Start> {
    state
        .db
        .read(move |conn| {
            let last = store::last_seq(conn)?;
            let Some(after) = after else {
                return Ok(Start::Resync(last));
            };
            let first = store::optional_i64(conn, "SELECT MIN(seq) FROM log", [])?;
            let pruned = first.is_some_and(|first| after + 1 < first);
            let aged = store::optional_i64(
                conn,
                "SELECT 1 FROM log WHERE seq > ?1 AND at < ?2 LIMIT 1",
                params![after, now - REPLAY],
            )?;
            if after < 0 || after > last || pruned || aged.is_some() {
                Ok(Start::Resync(last))
            } else {
                Ok(Start::After(after))
            }
        })
        .await
}

async fn send(socket: &mut WebSocket, change: &Change) -> Result<bool> {
    let text = serde_json::to_string(change)?;
    Ok(socket.send(Message::Text(text.into())).await.is_ok())
}

async fn pump(
    socket: &mut WebSocket,
    state: &AppState,
    device: &Device,
    after: Option<i64>,
) -> Result<Option<CloseFrame>> {
    let mut changes = state.db.changes();
    changes.borrow_and_update();
    let now = state.now();
    let mut cursor = match start(state, after, now).await? {
        Start::After(seq) => seq,
        Start::Resync(seq) => {
            let resync = Change {
                seq,
                at: rfc3339(now),
                kind: "resync".into(),
                data: json!({}),
            };
            if !send(socket, &resync).await? {
                return Ok(None);
            }
            seq
        }
    };
    let mut ping = tokio::time::interval(PING);
    ping.tick().await;
    loop {
        changes.borrow_and_update();
        let from = cursor;
        let batch = state
            .db
            .read(move |conn| store::log_after(conn, from, BATCH))
            .await?;
        let full = batch.len() == BATCH;
        for entry in batch {
            cursor = entry.seq;
            let revoked =
                entry.kind == "device.revoked" && entry.data["device"] == device.id.as_str();
            if !send(socket, &views::change(entry)).await? {
                return Ok(None);
            }
            if revoked {
                return Ok(Some(close(REVOKED, "the host signed this device out")));
            }
        }
        if full {
            continue;
        }
        tokio::select! {
            changed = changes.changed() => {
                if changed.is_err() {
                    return Ok(Some(close(1001, "the host is stopping")));
                }
            }
            _ = ping.tick() => {
                if socket.send(Message::Ping(Bytes::new())).await.is_err() {
                    return Ok(None);
                }
            }
            incoming = socket.recv() => {
                if matches!(incoming, None | Some(Err(_)) | Some(Ok(Message::Close(_)))) {
                    return Ok(None);
                }
            }
        }
    }
}
