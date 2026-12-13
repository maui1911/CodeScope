//! Verify after: once an action with a `verify` ran, the host reads the monitor of its case at
//! `first_after` and `then` more times `every` apart, each reading on the case as evidence. A
//! reading of *down* is a fix that did not hold, and wakes the bot. Readings that are all *up*
//! hold, and close the case when its bot asked for that; any other reading (pending, in
//! maintenance, missing, or one the host could not take) leaves it unverified: a reading that
//! could not be taken is not an empty one. See `docs/bots/README.md` §5.4 and §5.9.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use codescope_bots_proto::CaseStatus;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use crate::actions::Verify;
use crate::cases;
use crate::connectors::Connector;
use crate::runs::run_ref;
use crate::store::{self, case_ref};
use crate::time::{Millis, rfc3339};

/// One reading of a monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reading {
    /// Kuma's `monitor_status` 1.
    Up,
    /// 0: the fix did not hold.
    Down,
    /// 2: Kuma is trying again.
    Pending,
    /// 3.
    Maintenance,
    /// `/metrics` has no such monitor.
    Missing,
    /// The host could not read `/metrics`, and why.
    Unreadable(String),
}

impl Reading {
    fn word(&self) -> &'static str {
        match self {
            Reading::Up => "up",
            Reading::Down => "down",
            Reading::Pending => "pending",
            Reading::Maintenance => "maintenance",
            Reading::Missing => "missing",
            Reading::Unreadable(_) => "unreadable",
        }
    }
}

/// `v_<id>`.
pub fn verify_ref(id: i64) -> String {
    format!("v_{id}")
}

/// Plans the readings after run `run`, which ended `done`, as its action's `verify` says, of
/// the monitor of the probe's connector its case holds. A case that holds none gets an entry
/// saying it cannot be verified. Returns the verify's id.
pub fn schedule(conn: &Connection, run: i64, verify: &Verify, now: Millis) -> Result<Option<i64>> {
    let (case, bot): (i64, String) = conn.query_row(
        "SELECT case_id, bot FROM runs WHERE id = ?1",
        [run],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let connector = verify.probe.split('.').next().unwrap_or_default();
    let subject: Option<String> = conn
        .query_row(
            "SELECT subject FROM case_subjects WHERE case_id = ?1 AND until IS NULL
             AND subject GLOB ?2 ORDER BY since, rowid LIMIT 1",
            params![case, format!("{connector}:monitor/*")],
            |row| row.get(0),
        )
        .optional()?;
    let Some(subject) = subject else {
        unverifiable(conn, run, &format!("the case holds no monitor of {connector} to read"), now)?;
        return Ok(None);
    };
    let readings = 1 + i64::from(verify.then);
    let first = now + verify.first_after;
    conn.execute(
        "INSERT INTO verifies (run_id, case_id, bot, connector, subject, readings, every, next_at,
                               taken, status, made_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, '[]', 'waiting', ?9)",
        params![run, case, bot, connector, subject, readings, verify.every, first, now],
    )?;
    let id = conn.last_insert_rowid();
    let entry = json!({ "verify": verify_ref(id), "run": run_ref(run), "monitor": subject,
                        "status": "waiting", "readings": readings,
                        "first_at": rfc3339(first), "last_at":
                        rfc3339(first + (readings - 1) * verify.every) });
    cases::timeline(conn, case, "verify", entry, now)?;
    store::log(
        conn,
        now,
        "verify.scheduled",
        json!({ "verify": verify_ref(id), "run": run_ref(run), "case": case_ref(case) }),
    )?;
    Ok(Some(id))
}

/// Says on the case of run `run` that the host cannot verify it, and why.
pub fn unverifiable(conn: &Connection, run: i64, why: &str, now: Millis) -> Result<()> {
    let case: i64 =
        conn.query_row("SELECT case_id FROM runs WHERE id = ?1", [run], |row| row.get(0))?;
    let entry = json!({ "run": run_ref(run), "status": "unverified", "why": why });
    cases::timeline(conn, case, "verify", entry, now)?;
    Ok(())
}

/// A verify with a reading due.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Due {
    /// Its id.
    pub id: i64,
    /// The connector whose `/metrics` it reads.
    pub connector: String,
    /// The monitor: `<connector>:monitor/<id>`.
    pub subject: String,
}

/// The verifies with a reading due at `now`.
pub fn due(conn: &Connection, now: Millis) -> Result<Vec<Due>> {
    let mut stmt = conn.prepare(
        "SELECT id, connector, subject FROM verifies WHERE status = 'waiting' AND next_at <= ?1
         ORDER BY next_at, id",
    )?;
    let rows = stmt.query_map([now], |row| {
        Ok(Due {
            id: row.get(0)?,
            connector: row.get(1)?,
            subject: row.get(2)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Records `reading` for verify `id`, and what follows from it: the next reading, or the
/// verdict, which wakes the bot unless the readings held and closed the case it asked to close.
pub fn record(conn: &Connection, id: i64, reading: &Reading, now: Millis) -> Result<()> {
    let row = conn
        .query_row(
            "SELECT run_id, case_id, bot, subject, readings, every, taken, resolve_when_held
             FROM verifies WHERE id = ?1 AND status = 'waiting'",
            [id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, Millis>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, bool>(7)?,
                ))
            },
        )
        .optional()?;
    let Some((run, case, bot, subject, readings, every, taken, resolve)) = row else {
        return Ok(());
    };
    if cases::get(conn, case)?.is_none_or(|c| c.status == CaseStatus::Resolved)
        || !holds(conn, case, &subject)?
    {
        conn.execute(
            "UPDATE verifies SET status = 'dropped', finished_at = ?2 WHERE id = ?1",
            params![id, now],
        )?;
        return Ok(());
    }
    let mut taken: Vec<Value> = serde_json::from_str(&taken)?;
    let mut one = json!({ "at": rfc3339(now), "status": reading.word() });
    if let Reading::Unreadable(why) = reading {
        one["why"] = json!(why);
    }
    taken.push(one);
    let count = taken.len() as i64;
    let mut entry = json!({ "verify": verify_ref(id), "run": run_ref(run), "monitor": subject,
                            "reading": count, "of": readings, "status": reading.word() });
    if let Reading::Unreadable(why) = reading {
        entry["why"] = json!(why);
    }
    cases::timeline(conn, case, "verify", entry, now)?;
    let verdict = if *reading == Reading::Down {
        Some("failed")
    } else if count >= readings {
        let up = taken.iter().all(|t| t["status"] == json!("up"));
        Some(if up { "held" } else { "unverified" })
    } else {
        None
    };
    let Some(verdict) = verdict else {
        conn.execute(
            "UPDATE verifies SET taken = ?2, next_at = ?3 WHERE id = ?1",
            params![id, Value::from(taken).to_string(), now + every],
        )?;
        return Ok(());
    };
    conn.execute(
        "UPDATE verifies SET taken = ?2, status = ?3, finished_at = ?4 WHERE id = ?1",
        params![id, Value::from(taken.clone()).to_string(), verdict, now],
    )?;
    let summary = json!({ "verify": verify_ref(id), "run": run_ref(run), "monitor": subject,
                          "status": verdict, "readings": taken });
    cases::timeline(conn, case, "verify", summary.clone(), now)?;
    store::log(
        conn,
        now,
        "verify.finished",
        json!({ "verify": verify_ref(id), "case": case_ref(case), "status": verdict }),
    )?;
    if verdict == "held" && resolve && evidence(conn, case)? == Evidence::Held(id) {
        return cases::resolve(conn, case, &format!("host:verify {}", verify_ref(id)), now);
    }
    let external_id = format!("verify/{}/{verdict}", verify_ref(id));
    let kind = format!("verify.{verdict}");
    crate::runs::wake_with(conn, case, &bot, &external_id, &kind, summary, now)
}

/// What the host knows of whether case `case` is well again, from its verifies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Evidence {
    /// The readings after a run held, and the monitor has not gone down since.
    Held(i64),
    /// Readings are still to come: the verify, and the time of its last reading.
    Waiting(i64, Millis),
    /// Nothing that says so.
    None,
}

/// The evidence the newest verify of case `case` gives: none when a later action ran on the
/// case without one, or the case no longer holds its monitor.
pub fn evidence(conn: &Connection, case: i64) -> Result<Evidence> {
    let newest = conn
        .query_row(
            "SELECT id, status, subject, finished_at, next_at, readings, every, taken, run_id
             FROM verifies WHERE case_id = ?1 ORDER BY id DESC LIMIT 1",
            [case],
            |row| {
                Ok((
                    (
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<Millis>>(3)?,
                    ),
                    (
                        row.get::<_, Millis>(4)?,
                        row.get::<_, i64>(5)?,
                        row.get::<_, Millis>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, i64>(8)?,
                    ),
                ))
            },
        )
        .optional()?;
    let Some(((id, status, subject, finished), (next, readings, every, taken, run))) = newest
    else {
        return Ok(Evidence::None);
    };
    let last_run: Option<i64> = conn.query_row(
        "SELECT MAX(id) FROM runs WHERE case_id = ?1 AND kind = 'action'",
        [case],
        |row| row.get(0),
    )?;
    if last_run != Some(run) || !holds(conn, case, &subject)? {
        return Ok(Evidence::None);
    }
    match status.as_str() {
        "waiting" => {
            let left = readings - serde_json::from_str::<Vec<Value>>(&taken)?.len() as i64;
            Ok(Evidence::Waiting(id, next + (left - 1).max(0) * every))
        }
        "held" => {
            let down_since = conn
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM events WHERE subject = ?1
                     AND kind = 'monitor.down' AND received_at > ?2)",
                    params![subject, finished.unwrap_or_default()],
                    |row| row.get::<_, bool>(0),
                )?;
            Ok(if down_since { Evidence::None } else { Evidence::Held(id) })
        }
        _ => Ok(Evidence::None),
    }
}

fn holds(conn: &Connection, case: i64, subject: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM case_subjects WHERE case_id = ?1 AND subject = ?2
         AND until IS NULL)",
        params![case, subject],
        |row| row.get(0),
    )?)
}

/// Stops the verifies of case `case` and voids what they showed: it was resolved and opened
/// again, so its readings were of another time.
pub fn void(conn: &Connection, case: i64, now: Millis) -> Result<()> {
    conn.execute(
        "UPDATE verifies SET status = 'dropped', finished_at = COALESCE(finished_at, ?2)
         WHERE case_id = ?1 AND status IN ('waiting', 'held')",
        params![case, now],
    )?;
    Ok(())
}

/// Has the host close case `case` once verify `id` holds.
pub fn resolve_when_held(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("UPDATE verifies SET resolve_when_held = 1 WHERE id = ?1", [id])?;
    Ok(())
}

/// The reading of `subject`, `<connector>:monitor/<id>`, in what `/metrics` gave.
pub fn reading_of(monitors: &Result<Vec<crate::kuma::Monitor>, String>, subject: &str) -> Reading {
    let monitors = match monitors {
        Ok(monitors) => monitors,
        Err(why) => return Reading::Unreadable(why.clone()),
    };
    let id = subject.rsplit_once("monitor/").and_then(|(_, id)| id.parse::<u64>().ok());
    let Some(monitor) = id.and_then(|id| monitors.iter().find(|m| m.id == id)) else {
        return Reading::Missing;
    };
    match monitor.status {
        0.0 => Reading::Down,
        1.0 => Reading::Up,
        2.0 => Reading::Pending,
        3.0 => Reading::Maintenance,
        other => Reading::Unreadable(format!("Kuma gave monitor_status {other}")),
    }
}

/// Takes the readings that are due, every `every`, until `stopping` turns true: each
/// connector's `/metrics` once a round, for all its verifies.
pub async fn serve(
    state: crate::api::AppState,
    secrets: PathBuf,
    mut stopping: tokio::sync::watch::Receiver<bool>,
    every: Duration,
) {
    loop {
        let now = state.now();
        match state.db.read(move |conn| due(conn, now)).await {
            Ok(due) => read_round(&state, &secrets, due).await,
            Err(error) => eprintln!("codescope-bots: finding verifies: {error:#}"),
        }
        tokio::select! {
            _ = tokio::time::sleep(every) => {}
            _ = stopping.wait_for(|stop| *stop) => return,
        }
    }
}

/// Takes the readings of `due`: each connector's `/metrics` once, for all its verifies.
pub(crate) async fn read_round(
    state: &crate::api::AppState,
    secrets: &std::path::Path,
    due: Vec<Due>,
) {
    let mut read: BTreeMap<String, Result<Vec<crate::kuma::Monitor>, String>> = BTreeMap::new();
    for item in due {
        if !read.contains_key(&item.connector) {
            let repo = state.repo();
            let monitors = match repo.connectors.get(&item.connector) {
                Some(Connector::Kuma(kuma)) => {
                    match crate::hooks::secret(secrets, &kuma.metrics_key.secret) {
                        Ok(key) => crate::kuma::monitors(kuma, &key)
                            .await
                            .map_err(|error| format!("{error:#}")),
                        Err(why) => Err(why),
                    }
                }
                _ => Err(format!("connectors.json has no Kuma connector {}", item.connector)),
            };
            read.insert(item.connector.clone(), monitors);
        }
        let reading = reading_of(&read[&item.connector], &item.subject);
        let now = state.now();
        if let Err(error) = state.db.write(move |tx| record(tx, item.id, &reading, now)).await {
            eprintln!("codescope-bots: recording {}: {error:#}", verify_ref(item.id));
        }
    }
}

#[cfg(test)]
mod tests;
