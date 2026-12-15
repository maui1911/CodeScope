//! When an open ask goes to the owner on a channel of their reach: the order, the wait on each
//! channel and the quiet hours of `owner.json` (docs/bots/README.md §5.5).
//!
//! Every ask is in CodeScope from the moment it opens, so the host sends nothing there: in the
//! order, it stands for the time an ask waits at the desk. What another channel was told is kept
//! in `notices`, so a restart tells nothing twice, and an ask that closed is taken back where it
//! was told.

use std::cmp::Reverse;
use std::future::Future;

use anyhow::{Context, Result};
use codescope_bots_proto::Priority;
use jiff::tz::TimeZone;
use rusqlite::{Connection, params};
use serde_json::json;

use crate::api::AppState;
use crate::config::{Quiet, Reach, parse_clock};
use crate::store::{self, ask_ref, case_ref};
use crate::time::{Millis, parse_duration};

/// The channel that shows every ask by itself.
pub const DESK: &str = "codescope";

/// How many asks one round tells a channel of.
const ROUND: usize = 20;

/// An ask that is due on a channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    /// The ask.
    pub ask: i64,
    /// Its case.
    pub case: i64,
    /// Who asks: a bot's id, or `host`.
    pub asker: String,
    /// What is asked; a bot wrote it, and it can quote someone outside.
    pub question: String,
    /// The case's priority now.
    pub priority: Priority,
}

/// A way to the owner that the host sends on.
pub trait Channel: Sync {
    /// Its name in `reach.order`.
    fn name(&self) -> &'static str;
    /// Whether there is someone on it to tell; one without is passed over, and costs no wait.
    fn ready(&self) -> impl Future<Output = Result<bool>> + Send;
    /// Tells the owner that an ask waits.
    fn tell(&self, notice: &Notice) -> impl Future<Output = Result<()>> + Send;
    /// Says that an ask told there needs nobody any more.
    fn over(&self, ask: i64) -> impl Future<Output = Result<()>> + Send;
}

/// From when an ask of `priority`, opened at `opened`, is due on `channel`. None when reach does
/// not name the channel, or never moves an ask of that priority on to it. `served` says which
/// channels there are: one the host does not serve is passed over and costs no wait.
pub fn due(
    reach: &Reach,
    served: &[&str],
    channel: &str,
    priority: Priority,
    opened: Millis,
) -> Option<Millis> {
    // A channel named twice is one channel.
    let mut order: Vec<&str> = Vec::new();
    for name in reach.order.iter().map(String::as_str) {
        if (name == DESK || served.contains(&name)) && !order.contains(&name) {
            order.push(name);
        }
    }
    let before = order.iter().position(|name| *name == channel)?;
    if before == 0 {
        return Some(opened);
    }
    let wait = parse_duration(reach.escalate_after.get(&priority)?)?;
    opened.checked_add(wait.checked_mul(i64::try_from(before).ok()?)?)
}

impl Quiet {
    /// Whether `now` is in these hours, on the clock of their time zone.
    pub fn holds(&self, now: Millis) -> Result<bool> {
        let zone = match &self.tz {
            Some(name) => zone(name)?,
            None => TimeZone::system(),
        };
        let time = jiff::Timestamp::from_millisecond(now)?.to_zoned(zone).time();
        let minute = time.hour() as u32 * 60 + time.minute() as u32;
        let at = |text| parse_clock(text).context("quiet hours take HH:MM");
        let (from, to) = (at(&self.from)?, at(&self.to)?);
        Ok(if from <= to {
            (from..to).contains(&minute)
        } else {
            minute >= from || minute < to
        })
    }

    /// Whether an ask of `priority` waits for the end of these hours at `now`.
    pub fn keeps(&self, priority: Priority, now: Millis) -> Result<bool> {
        let through = self.except.is_some_and(|least| priority >= least);
        Ok(!through && self.holds(now)?)
    }
}

/// The IANA time zone `name`.
pub fn zone(name: &str) -> Result<TimeZone> {
    TimeZone::get(name)
        .with_context(|| format!("{name:?} is not an IANA time zone such as Europe/Amsterdam"))
}

/// The open ask to tell `channel` of next, if one is due there at `now` and was not told yet: the
/// most urgent first, then the oldest.
pub fn next(
    conn: &Connection,
    reach: &Reach,
    served: &[&str],
    channel: &str,
    now: Millis,
) -> Result<Option<Notice>> {
    let mut stmt = conn.prepare_cached(
        "SELECT a.id, a.case_id, c.priority, a.opened_at
         FROM asks a JOIN cases c ON c.id = a.case_id
         WHERE a.status = 'open' AND (a.expires_at IS NULL OR a.expires_at > ?2)
           AND NOT EXISTS (SELECT 1 FROM notices n WHERE n.ask_id = a.id AND n.channel = ?1)",
    )?;
    let rows = stmt.query_map(params![channel, now], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get::<_, String>(2)?, row.get(3)?))
    })?;
    let mut first: Option<(Reverse<Priority>, Millis, i64, i64)> = None;
    for row in rows {
        let (ask, case, priority, opened): (i64, i64, String, Millis) = row?;
        let priority = store::decode(&priority, Priority::parse, "priority")?;
        let quiet = match &reach.quiet {
            Some(quiet) => quiet.keeps(priority, now)?,
            None => false,
        };
        let due = due(reach, served, channel, priority, opened).is_some_and(|due| due <= now);
        let this = (Reverse(priority), opened, ask, case);
        if due && !quiet && first.is_none_or(|first| this < first) {
            first = Some(this);
        }
    }
    let Some((Reverse(priority), _, ask, case)) = first else {
        return Ok(None);
    };
    let sql = "SELECT asker, question FROM asks WHERE id = ?1";
    let (asker, question) = conn.query_row(sql, [ask], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(Some(Notice { ask, case, asker, question, priority }))
}

/// Keeps that `notice` was told on `channel`.
pub fn told(conn: &Connection, notice: &Notice, channel: &str, now: Millis) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO notices (ask_id, channel, told_at) VALUES (?1, ?2, ?3)",
        params![notice.ask, channel, now],
    )?;
    store::log(
        conn,
        now,
        "ask.told",
        json!({ "ask": ask_ref(notice.ask), "case": case_ref(notice.case), "channel": channel }),
    )?;
    Ok(())
}

/// The asks told on `channel` that closed since, and that it was not told are over.
pub fn closed(conn: &Connection, channel: &str) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare(
        "SELECT n.ask_id FROM notices n JOIN asks a ON a.id = n.ask_id
         WHERE n.channel = ?1 AND n.over_at IS NULL AND a.status <> 'open' ORDER BY n.ask_id",
    )?;
    let rows = stmt.query_map([channel], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Keeps that `channel` heard that `ask` is over.
pub fn over(conn: &Connection, ask: i64, channel: &str, now: Millis) -> Result<()> {
    conn.execute(
        "UPDATE notices SET over_at = ?3 WHERE ask_id = ?1 AND channel = ?2",
        params![ask, channel, now],
    )?;
    Ok(())
}

/// One round on `channel`: takes back what closed, then tells what is due. What fails is left
/// for the next round. A failure to tell ends this one, as the channel is down then; one to take
/// back does not, as that can be about someone who is no longer there. One loop alone calls it
/// for a channel: two rounds at once would both tell the same ask.
pub async fn round(
    state: &AppState,
    served: &[&'static str],
    channel: &impl Channel,
) -> Result<()> {
    let name = channel.name();
    if !channel.ready().await? {
        return Ok(());
    }
    let mut taken_back = Ok(());
    for ask in state.db.read(move |conn| closed(conn, name)).await? {
        taken_back = channel.over(ask).await;
        if taken_back.is_err() {
            break;
        }
        let now = state.now();
        state.db.write(move |tx| over(tx, ask, name, now)).await?;
    }
    for _ in 0..ROUND {
        // Looked up again for each: while the one before was sent, an ask can be answered or
        // expire, and quiet hours can begin.
        let (repo, now, served) = (state.repo(), state.now(), served.to_vec());
        let due = state
            .db
            .read(move |conn| next(conn, &repo.owner.reach, &served, name, now))
            .await?;
        let Some(notice) = due else {
            break;
        };
        channel.tell(&notice).await?;
        let now = state.now();
        state.db.write(move |tx| told(tx, &notice, name, now)).await?;
    }
    taken_back
}

#[cfg(test)]
#[path = "reach/tests.rs"]
mod tests;
