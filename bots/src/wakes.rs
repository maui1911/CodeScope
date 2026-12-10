//! The wake queue: folding events into one wake per case, choosing what runs next, and picking
//! up after a crash. See `docs/bots/README.md` §5.1 step 4, §5.2 and §5.10.

use anyhow::{Result, bail};
use codescope_bots_proto::{AskOption, Priority};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;

use crate::cases::{self, Asker, HostPurpose, NewAsk};
use crate::config::Repo;
use crate::store::{self, case_ref, wake_ref};
use crate::time::{HOUR, Millis};

/// How many times a wake runs before its failure goes to the owner.
pub const ATTEMPTS: u32 = 2;

/// Puts an event on a case for a bot. Unless `held`, a wake is queued for it, or the queued one
/// takes it at the higher of both priorities; a held event waits for the next wake.
pub fn enqueue(
    conn: &Connection,
    case: i64,
    bot: &str,
    event: i64,
    priority: Priority,
    held: bool,
    now: Millis,
) -> Result<Option<i64>> {
    conn.execute(
        "INSERT OR IGNORE INTO case_events (case_id, bot, event_id, priority)
         VALUES (?1, ?2, ?3, ?4)",
        params![case, bot, event, priority.as_str()],
    )?;
    if held {
        return Ok(None);
    }
    queue(conn, case, bot, priority, now).map(Some)
}

fn queued_wake(conn: &Connection, case: i64, bot: &str) -> Result<Option<(i64, Priority)>> {
    let row: Option<(i64, String)> = conn
        .query_row(
            "SELECT id, priority FROM wakes WHERE case_id = ?1 AND bot = ?2 AND status = 'queued'
             ORDER BY id LIMIT 1",
            params![case, bot],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    Ok(row.map(|(id, p)| (id, Priority::parse(&p).unwrap_or(Priority::Normal))))
}

fn queue(conn: &Connection, case: i64, bot: &str, priority: Priority, now: Millis) -> Result<i64> {
    if let Some((id, queued)) = queued_wake(conn, case, bot)? {
        if priority > queued {
            conn.execute(
                "UPDATE wakes SET priority = ?2 WHERE id = ?1",
                params![id, priority.as_str()],
            )?;
        }
        return Ok(id);
    }
    conn.execute(
        "INSERT INTO wakes (case_id, bot, priority, status, queued_at)
         VALUES (?1, ?2, ?3, 'queued', ?4)",
        params![case, bot, priority.as_str(), now],
    )?;
    let id = conn.last_insert_rowid();
    store::log(
        conn,
        now,
        "wake.queued",
        json!({ "wake": wake_ref(id), "case": case_ref(case), "bot": bot,
                "priority": priority.as_str() }),
    )?;
    Ok(id)
}

/// A wake the scheduler started.
#[derive(Debug, Clone, PartialEq)]
pub struct Started {
    /// Row id; `w_<id>` outside.
    pub wake: i64,
    /// The case it works on.
    pub case: i64,
    /// The bot it wakes.
    pub bot: String,
    /// Its priority.
    pub priority: Priority,
    /// The events it carries, oldest first: everything that came in on the case for the bot.
    pub events: Vec<i64>,
    /// 1 for a first run; higher after a failure or an interruption.
    pub attempt: u32,
}

struct Queued {
    id: i64,
    case: i64,
    bot: String,
    priority: Priority,
}

/// Starts the most urgent queued wake that may run, oldest first; one waits while its case, its
/// bot or the host is busy, its bot is paused or over its hour, or `allows` refuses its priority.
pub fn start_next(
    conn: &Connection,
    repo: &Repo,
    allows: &dyn Fn(Priority) -> bool,
    now: Millis,
) -> Result<Option<Started>> {
    let running: i64 = conn.query_row(
        "SELECT COUNT(*) FROM wakes WHERE status = 'running'",
        [],
        |r| r.get(0),
    )?;
    if running as usize >= repo.host.max_wakes {
        return Ok(None);
    }
    let mut queued: Vec<(Queued, Millis)> = {
        let mut stmt = conn.prepare(
            "SELECT id, case_id, bot, priority, queued_at FROM wakes WHERE status = 'queued'
             ORDER BY id",
        )?;
        let rows = stmt.query_map([], |row| {
            let priority: String = row.get(3)?;
            Ok((
                Queued {
                    id: row.get(0)?,
                    case: row.get(1)?,
                    bot: row.get(2)?,
                    priority: Priority::parse(&priority).unwrap_or(Priority::Normal),
                },
                row.get(4)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    queued.sort_by(|(a, at_a), (b, at_b)| {
        b.priority
            .cmp(&a.priority)
            .then(at_a.cmp(at_b))
            .then(a.id.cmp(&b.id))
    });
    for (wake, _) in queued {
        if may_start(conn, repo, &wake, allows, now)? {
            return start(conn, &wake, now).map(Some);
        }
    }
    Ok(None)
}

fn may_start(
    conn: &Connection,
    repo: &Repo,
    wake: &Queued,
    allows: &dyn Fn(Priority) -> bool,
    now: Millis,
) -> Result<bool> {
    let Some(bot) = repo.bots.get(&wake.bot) else {
        return Ok(false);
    };
    if is_paused(conn, &wake.bot)? || !allows(wake.priority) {
        return Ok(false);
    }
    let case_busy = store::optional_i64(
        conn,
        "SELECT 1 FROM wakes WHERE case_id = ?1 AND status = 'running' LIMIT 1",
        [wake.case],
    )?;
    if case_busy.is_some() {
        return Ok(false);
    }
    let bot_running: i64 = conn.query_row(
        "SELECT COUNT(*) FROM wakes WHERE bot = ?1 AND status = 'running'",
        [&wake.bot],
        |r| r.get(0),
    )?;
    if bot_running as usize >= bot.config.budgets.parallel_wakes {
        return Ok(false);
    }
    if wake.priority < Priority::Urgent {
        let last_hour: i64 = conn.query_row(
            "SELECT COUNT(*) FROM wakes WHERE bot = ?1 AND started_at > ?2",
            params![wake.bot, now - HOUR],
            |r| r.get(0),
        )?;
        if last_hour >= i64::from(bot.config.budgets.wakes_per_hour) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn start(conn: &Connection, wake: &Queued, now: Millis) -> Result<Started> {
    conn.execute(
        "UPDATE wakes SET status = 'running', started_at = ?2, attempts = attempts + 1
         WHERE id = ?1",
        params![wake.id, now],
    )?;
    conn.execute(
        "UPDATE case_events SET wake_id = ?1 WHERE case_id = ?2 AND bot = ?3 AND wake_id IS NULL",
        params![wake.id, wake.case, wake.bot],
    )?;
    let events: Vec<i64> = {
        let mut stmt =
            conn.prepare("SELECT event_id FROM case_events WHERE wake_id = ?1 ORDER BY event_id")?;
        let rows = stmt.query_map([wake.id], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let attempt: u32 =
        conn.query_row("SELECT attempts FROM wakes WHERE id = ?1", [wake.id], |r| {
            r.get(0)
        })?;
    cases::timeline(
        conn,
        wake.case,
        "wake",
        json!({ "wake": wake_ref(wake.id), "bot": wake.bot, "started": true,
                "events": events.len(), "attempt": attempt }),
        now,
    )?;
    store::log(
        conn,
        now,
        "wake.started",
        json!({ "wake": wake_ref(wake.id), "case": case_ref(wake.case), "bot": wake.bot }),
    )?;
    Ok(Started {
        wake: wake.id,
        case: wake.case,
        bot: wake.bot.clone(),
        priority: wake.priority,
        events,
        attempt,
    })
}

/// How a wake ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The agent finished its turn.
    Done,
    /// The agent failed; the text is its reason, kept as evidence.
    Failed(String),
    /// The wake ran past its budget and was stopped.
    Overran,
}

/// Ends a running wake. A failure runs once more; a second failure asks the owner. Events that
/// came in meanwhile get a wake of their own, unless an open ask holds them.
pub fn finish(conn: &Connection, wake: i64, outcome: &Outcome, now: Millis) -> Result<()> {
    let row: Option<(i64, String, String, u32, String)> = conn
        .query_row(
            "SELECT case_id, bot, status, attempts, priority FROM wakes WHERE id = ?1",
            [wake],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()?;
    let Some((case, bot, status, attempts, priority)) = row else {
        bail!("no wake {}", wake_ref(wake))
    };
    if status != "running" {
        bail!("wake {} is {status}, not running", wake_ref(wake));
    }
    let (status, text) = match outcome {
        Outcome::Done => ("finished", "done".to_string()),
        Outcome::Overran => ("finished", "overran its budget".to_string()),
        Outcome::Failed(reason) if attempts < ATTEMPTS => ("queued", format!("failed: {reason}")),
        Outcome::Failed(reason) => ("failed", format!("failed: {reason}")),
    };
    if status == "queued" {
        let priority = Priority::parse(&priority).unwrap_or(Priority::Normal);
        requeue(conn, wake, case, &bot, priority, &text, now)?;
    } else {
        conn.execute(
            "UPDATE wakes SET status = ?2, outcome = ?3, finished_at = ?4 WHERE id = ?1",
            params![wake, status, text, now],
        )?;
    }
    cases::timeline(
        conn,
        case,
        "wake",
        json!({ "wake": wake_ref(wake), "bot": bot, "outcome": text,
                "retrying": status == "queued" }),
        now,
    )?;
    store::log(
        conn,
        now,
        "wake.finished",
        json!({ "wake": wake_ref(wake), "case": case_ref(case), "outcome": text }),
    )?;
    if status == "failed" {
        cases::open_ask(
            conn,
            &NewAsk {
                case,
                asker: Asker::Host(HostPurpose::RetryWake),
                question: &format!("{bot} failed twice on this case: {text}"),
                options: vec![
                    host_option("A", "Wake it again"),
                    host_option("B", "Leave it"),
                ],
                expires_at: None,
                on_expiry: None,
            },
            now,
        )?;
    }
    if status != "queued" {
        queue_left_over(conn, case, &bot, now)?;
    }
    Ok(())
}

fn host_option(key: &str, label: &str) -> AskOption {
    AskOption {
        key: key.into(),
        label: label.into(),
        detail: String::new(),
        recommended: false,
    }
}

fn queue_left_over(conn: &Connection, case: i64, bot: &str, now: Millis) -> Result<()> {
    let waiting: Vec<String> = {
        let mut stmt = conn.prepare(
            "SELECT priority FROM case_events WHERE case_id = ?1 AND bot = ?2 AND wake_id IS NULL",
        )?;
        let rows = stmt.query_map(params![case, bot], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let Some(priority) = waiting.iter().filter_map(|p| Priority::parse(p)).max() else {
        return Ok(());
    };
    let open = cases::get(conn, case)?;
    let resolved = open.is_none_or(|c| c.status == codescope_bots_proto::CaseStatus::Resolved);
    if resolved || !cases::open_asks(conn, case)?.is_empty() {
        return Ok(());
    }
    queue(conn, case, bot, priority, now)?;
    Ok(())
}

/// Drops the queued wakes of a case, for a case that is resolved.
pub fn drop_queued(conn: &Connection, case: i64, now: Millis) -> Result<()> {
    conn.execute(
        "UPDATE wakes SET status = 'dropped', finished_at = ?2, outcome = 'case resolved'
         WHERE case_id = ?1 AND status = 'queued'",
        params![case, now],
    )?;
    Ok(())
}

/// At start, queues every wake left running again, with its events and any wake queued behind it;
/// returns their ids, so the caller can stop what they left behind.
pub fn recover(conn: &Connection, now: Millis) -> Result<Vec<i64>> {
    let interrupted: Vec<(i64, i64, String, String)> = {
        let mut stmt = conn.prepare(
            "SELECT id, case_id, bot, priority FROM wakes WHERE status = 'running' ORDER BY id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for (id, case, bot, priority) in &interrupted {
        let priority = Priority::parse(priority).unwrap_or(Priority::Normal);
        requeue(conn, *id, *case, bot, priority, "interrupted", now)?;
        cases::timeline(
            conn,
            *case,
            "wake",
            json!({ "wake": wake_ref(*id), "bot": bot, "outcome": "interrupted",
                    "retrying": true }),
            now,
        )?;
        store::log(
            conn,
            now,
            "wake.interrupted",
            json!({ "wake": wake_ref(*id), "case": case_ref(*case) }),
        )?;
    }
    Ok(interrupted.into_iter().map(|(id, ..)| id).collect())
}

fn requeue(
    conn: &Connection,
    wake: i64,
    case: i64,
    bot: &str,
    priority: Priority,
    outcome: &str,
    now: Millis,
) -> Result<()> {
    let mut priority = priority;
    if let Some((other, queued)) = queued_wake(conn, case, bot)? {
        priority = priority.max(queued);
        conn.execute(
            "UPDATE wakes SET status = 'dropped', finished_at = ?2, outcome = ?3 WHERE id = ?1",
            params![other, now, format!("taken over by {}", wake_ref(wake))],
        )?;
    }
    conn.execute(
        "UPDATE wakes SET status = 'queued', priority = ?2, outcome = ?3 WHERE id = ?1",
        params![wake, priority.as_str(), outcome],
    )?;
    Ok(())
}

/// Whether a bot's wakes are paused.
pub fn is_paused(conn: &Connection, bot: &str) -> Result<bool> {
    let paused = store::optional_i64(conn, "SELECT paused FROM bot_state WHERE bot = ?1", [bot])?;
    Ok(paused == Some(1))
}

/// Pauses or resumes a bot's wakes; running wakes finish.
pub fn set_paused(conn: &Connection, bot: &str, paused: bool, now: Millis) -> Result<()> {
    conn.execute(
        "INSERT INTO bot_state (bot, paused, since) VALUES (?1, ?2, ?3)
         ON CONFLICT (bot) DO UPDATE SET paused = ?2, since = ?3 WHERE paused != ?2",
        params![bot, paused, now],
    )?;
    store::log(
        conn,
        now,
        "bot.changed",
        json!({ "bot": bot, "paused": paused }),
    )?;
    Ok(())
}
