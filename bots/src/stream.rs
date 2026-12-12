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
use rusqlite::{Connection, params};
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
pub const REVOKED: u16 = codescope_bots_proto::api::STREAM_SIGNED_OUT;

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
    let _open = state.stream_opened();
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

#[derive(Debug, PartialEq, Eq)]
enum Start {
    After(i64),
    Resync(i64),
    Revoked,
}

fn starting_point(
    conn: &Connection,
    device: &str,
    after: Option<i64>,
    now: Millis,
) -> Result<Start> {
    let last = store::last_seq(conn)?;
    let revoked = store::optional_i64(
        conn,
        "SELECT 1 FROM devices WHERE id = ?1 AND revoked_at IS NOT NULL",
        [device],
    )?;
    if revoked.is_some() {
        return Ok(Start::Revoked);
    }
    let Some(after) = after.filter(|after| (0..=last).contains(after)) else {
        return Ok(Start::Resync(last));
    };
    let first: Option<i64> = conn.query_row("SELECT MIN(seq) FROM log", [], |row| row.get(0))?;
    let pruned = first.is_some_and(|first| after < first - 1);
    let aged = store::optional_i64(
        conn,
        "SELECT 1 FROM log WHERE seq > ?1 AND at < ?2 LIMIT 1",
        params![after, now - REPLAY],
    )?;
    if pruned || aged.is_some() {
        Ok(Start::Resync(last))
    } else {
        Ok(Start::After(after))
    }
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
    let mut stopping = state.stopping();
    let now = state.now();
    let id = device.id.clone();
    let start = state
        .db
        .read(move |conn| starting_point(conn, &id, after, now))
        .await?;
    let mut cursor = match start {
        Start::Revoked => return Ok(Some(close(REVOKED, "the host signed this device out"))),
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
            () = async { let _ = stopping.wait_for(|stop| *stop).await; } => {
                return Ok(Some(close(1001, "the host is stopping")));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices;
    use crate::store::Store;
    use codescope_bots_proto::api::PairRequest;

    fn paired(conn: &Connection) -> String {
        let code = devices::create_code(conn, None, "read", 0).unwrap();
        let request = PairRequest {
            code,
            device: String::new(),
            platform: String::new(),
            app_version: String::new(),
        };
        devices::redeem(conn, &request, "ops", 1)
            .unwrap()
            .unwrap()
            .device_id
    }

    #[test]
    fn a_device_revoked_before_the_stream_starts_is_closed_whatever_the_cursor() {
        let mut store = Store::in_memory().unwrap();
        let tx = store.begin().unwrap();
        let device = paired(&tx);
        devices::revoke(&tx, &device, 2).unwrap();
        for after in [None, Some(0), Some(i64::MAX)] {
            assert_eq!(
                starting_point(&tx, &device, after, 3).unwrap(),
                Start::Revoked
            );
        }
    }

    #[test]
    fn odd_cursors_resync_instead_of_failing() {
        let store = Store::in_memory().unwrap();
        let empty = starting_point(store.conn(), "d_x", Some(0), 0).unwrap();
        assert_eq!(empty, Start::After(0), "an empty log is no error");
        for after in [Some(-1), Some(1), Some(i64::MAX), None] {
            let start = starting_point(store.conn(), "d_x", after, 0).unwrap();
            assert_eq!(start, Start::Resync(0), "{after:?}");
        }
    }

    #[test]
    fn a_cursor_before_the_oldest_kept_entry_resyncs() {
        let mut store = Store::in_memory().unwrap();
        let tx = store.begin().unwrap();
        for at in 0..5 {
            store::log(&tx, at, "test", json!({})).unwrap();
        }
        tx.execute("DELETE FROM log WHERE seq <= 2", []).unwrap();
        assert_eq!(
            starting_point(&tx, "d_x", Some(1), 10).unwrap(),
            Start::Resync(5)
        );
        assert_eq!(
            starting_point(&tx, "d_x", Some(2), 10).unwrap(),
            Start::After(2)
        );
    }
}
