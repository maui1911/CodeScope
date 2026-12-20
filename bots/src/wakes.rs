//! The wake queue: folding events into one wake per case, choosing what runs next, and picking
//! up after a crash. See `docs/bots/README.md` §5.1 step 4, §5.2 and §5.10.

use anyhow::{Result, bail};
use codescope_bots_proto::{AskOption, CaseStatus, Priority};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;

use crate::cases::{self, Asker, HostPurpose, NewAsk};
use crate::config::Repo;
use crate::store::{self, case_ref, wake_ref};
use crate::time::{HOUR, Millis};

/// How many times a wake may fail before the host stops it and asks the owner; a host restart
/// does not count.
pub const TRIES: u32 = 2;

/// Puts an event on a case for a bot, with the id of the `watch` that matched it. Unless `held`,
/// a wake is queued for it, or the queued one takes it at the higher of both priorities; a held
/// event waits for the next wake.
#[expect(clippy::too_many_arguments)]
pub fn enqueue(
    conn: &Connection,
    case: i64,
    bot: &str,
    event: i64,
    watch: Option<&str>,
    priority: Priority,
    held: bool,
    now: Millis,
) -> Result<Option<i64>> {
    conn.execute(
        "INSERT OR IGNORE INTO case_events (case_id, bot, event_id, priority, watch)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![case, bot, event, priority.as_str(), watch],
    )?;
    if held {
        return Ok(None);
    }
    queue(conn, case, bot, priority, now).map(Some)
}

/// Puts `event` on `case` for the next wake of `bot` to read, and queues none: a watch with
/// `"wake": false`, or what the host notes for it.
pub fn attach_quietly(
    conn: &Connection,
    case: i64,
    bot: &str,
    event: i64,
    watch: Option<&str>,
    priority: Priority,
) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO case_events (case_id, bot, event_id, priority, watch, quiet)
         VALUES (?1, ?2, ?3, ?4, ?5, 1)",
        params![case, bot, event, priority.as_str(), watch],
    )?;
    Ok(())
}

/// The case events a tidy-up's wake takes, and an ordinary wake leaves: the host's `tidy` events.
const TIDY_EVENT: &str =
    "event_id IN (SELECT id FROM events WHERE connector = 'host' AND kind = 'tidy')";

fn queued_wake(conn: &Connection, case: i64, bot: &str) -> Result<Option<(i64, Priority)>> {
    let row: Option<(i64, String)> = conn
        .query_row(
            "SELECT id, priority FROM wakes WHERE case_id = ?1 AND bot = ?2 AND status = 'queued'
                 AND purpose IS NULL
             ORDER BY id LIMIT 1",
            params![case, bot],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    match row {
        None => Ok(None),
        Some((id, p)) => Ok(Some((id, store::decode(&p, Priority::parse, "priority")?))),
    }
}

fn log_queued(
    conn: &Connection,
    wake: i64,
    case: i64,
    bot: &str,
    priority: Priority,
    now: Millis,
) -> Result<()> {
    store::log(
        conn,
        now,
        "wake.queued",
        json!({ "wake": wake_ref(wake), "case": case_ref(case), "bot": bot,
                "priority": priority.as_str() }),
    )?;
    Ok(())
}

fn queue(conn: &Connection, case: i64, bot: &str, priority: Priority, now: Millis) -> Result<i64> {
    if let Some((id, queued)) = queued_wake(conn, case, bot)? {
        if priority > queued {
            conn.execute(
                "UPDATE wakes SET priority = ?2 WHERE id = ?1",
                params![id, priority.as_str()],
            )?;
            log_queued(conn, id, case, bot, priority, now)?;
        }
        return Ok(id);
    }
    conn.execute(
        "INSERT INTO wakes (case_id, bot, priority, status, queued_at)
         VALUES (?1, ?2, ?3, 'queued', ?4)",
        params![case, bot, priority.as_str(), now],
    )?;
    let id = conn.last_insert_rowid();
    log_queued(conn, id, case, bot, priority, now)?;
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
    /// Whether it runs on the bot's fallback, as the owner chose when the plan stopped it.
    pub on_fallback: bool,
    /// Whether it is the nightly tidy-up of the bot's memory: a wake without tools.
    pub tidy: bool,
}

struct Queued {
    id: i64,
    case: i64,
    bot: String,
    priority: Priority,
    on_fallback: bool,
    tidy: bool,
}

/// Queues the tidy-up of `bot`'s memory on `case`, carrying `event`; returns the wake, or the
/// tidy-up already queued there.
pub fn enqueue_tidy(
    conn: &Connection,
    case: i64,
    bot: &str,
    event: i64,
    now: Millis,
) -> Result<i64> {
    conn.execute(
        "INSERT OR IGNORE INTO case_events (case_id, bot, event_id, priority, watch)
         VALUES (?1, ?2, ?3, 'background', NULL)",
        params![case, bot, event],
    )?;
    let queued = store::optional_i64(
        conn,
        "SELECT id FROM wakes WHERE case_id = ?1 AND bot = ?2 AND status = 'queued'
             AND purpose = 'tidy'",
        params![case, bot],
    )?;
    if let Some(id) = queued {
        return Ok(id);
    }
    conn.execute(
        "INSERT INTO wakes (case_id, bot, priority, status, queued_at, purpose)
         VALUES (?1, ?2, 'background', 'queued', ?3, 'tidy')",
        params![case, bot, now],
    )?;
    let id = conn.last_insert_rowid();
    log_queued(conn, id, case, bot, Priority::Background, now)?;
    Ok(id)
}

/// Starts the most urgent queued wake that may run, oldest first: not while its case, bot or host
/// is busy, an open ask or the usage governor holds it, its bot is paused or over its hour, or
/// `allows` refuses it.
pub fn start_next(
    conn: &Connection,
    repo: &Repo,
    allows: &dyn Fn(Priority) -> bool,
    now: Millis,
) -> Result<Option<Started>> {
    // The owner's attached sessions hold back their own cases only.
    let running: i64 = conn.query_row(
        "SELECT COUNT(*) FROM wakes WHERE status = 'running' AND purpose IS NOT 'attach'",
        [],
        |r| r.get(0),
    )?;
    if running as usize >= repo.host.max_wakes {
        return Ok(None);
    }
    let rows: Vec<(i64, i64, String, String, Millis, bool, bool)> = {
        let mut stmt = conn.prepare(
            "SELECT id, case_id, bot, priority, queued_at, on_fallback, purpose IS 'tidy'
             FROM wakes WHERE status = 'queued' AND plan_hold IS NULL ORDER BY id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut queued = Vec::with_capacity(rows.len());
    for (id, case, bot, priority, at, on_fallback, tidy) in rows {
        let priority = store::decode(&priority, Priority::parse, "priority")?;
        queued.push((
            Queued {
                id,
                case,
                bot,
                priority,
                on_fallback,
                tidy,
            },
            at,
        ));
    }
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
    if crate::newborn::is_held(conn, &wake.bot)? {
        return Ok(false);
    }
    let resolved = cases::get(conn, wake.case)?.is_none_or(|c| c.status == CaseStatus::Resolved);
    if resolved {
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
    if is_held(conn, wake)? {
        return Ok(false);
    }
    let works_out = crate::connection::working::of_case(conn, wake.case)?.is_some();
    let bot_running: i64 = conn.query_row(
        // The owner's attached session holds back its own case only, and so does a connection
        // that is worked out: that takes minutes, and its chat goes on meanwhile.
        "SELECT COUNT(*) FROM wakes
         WHERE bot = ?1 AND status = 'running' AND purpose IS NOT 'attach'
           AND case_id NOT IN (SELECT case_id FROM workings)",
        [&wake.bot],
        |r| r.get(0),
    )?;
    if !works_out && bot_running as usize >= bot.config.budgets.parallel_wakes {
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

fn is_held(conn: &Connection, wake: &Queued) -> Result<bool> {
    if wake.priority == Priority::Urgent || cases::open_asks(conn, wake.case)?.is_empty() {
        return Ok(false);
    }
    let passes = store::optional_i64(
        conn,
        // A quiet event passes no ask: it wakes no one, so it lets no waiting wake start.
        "SELECT 1 FROM case_events ce JOIN events e ON e.id = ce.event_id
         WHERE ce.case_id = ?1 AND ce.bot = ?2 AND (ce.wake_id IS NULL OR ce.wake_id = ?3)
           AND ce.quiet = 0
           AND (e.origin = 'owner' OR e.connector = 'host' OR ce.priority = 'urgent')
         LIMIT 1",
        params![wake.case, wake.bot, wake.id],
    )?;
    Ok(passes.is_none())
}

fn start(conn: &Connection, wake: &Queued, now: Millis) -> Result<Started> {
    conn.execute(
        "UPDATE wakes SET status = 'running', started_at = ?2, attempts = attempts + 1,
                          plan_used = NULL, week_used = NULL
         WHERE id = ?1",
        params![wake.id, now],
    )?;
    crate::governor::stamp_start(conn, wake.id, now)?;
    conn.execute(
        &format!(
            "UPDATE case_events SET wake_id = ?1
             WHERE case_id = ?2 AND bot = ?3 AND wake_id IS NULL AND ({TIDY_EVENT}) = ?4"
        ),
        params![wake.id, wake.case, wake.bot, wake.tidy],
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
        json!({ "wake": wake_ref(wake.id), "case": case_ref(wake.case), "bot": wake.bot,
                "house_rules": crate::instructions::house_rules_version() }),
    )?;
    Ok(Started {
        wake: wake.id,
        case: wake.case,
        bot: wake.bot.clone(),
        priority: wake.priority,
        events,
        attempt,
        on_fallback: wake.on_fallback,
        tidy: wake.tidy,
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
    /// The plan stopped it, at a limit or signed out: it waits for the usage governor and runs
    /// again, and counts as no failure.
    Waits(String),
}

struct WakeRow {
    case: i64,
    bot: String,
    status: String,
    failures: u32,
    priority: Priority,
}

fn read_wake(conn: &Connection, wake: i64) -> Result<WakeRow> {
    let row: Option<(i64, String, String, u32, String)> = conn
        .query_row(
            "SELECT case_id, bot, status, failures, priority FROM wakes WHERE id = ?1",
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
    let Some((case, bot, status, failures, priority)) = row else {
        bail!("no wake {}", wake_ref(wake))
    };
    let priority = store::decode(&priority, Priority::parse, "priority")?;
    Ok(WakeRow {
        case,
        bot,
        status,
        failures,
        priority,
    })
}

fn case_is_resolved(conn: &Connection, case: i64) -> Result<bool> {
    Ok(cases::get(conn, case)?.is_none_or(|c| c.status == CaseStatus::Resolved))
}

/// Whether `bot` has nothing left to do on `case`: it is resolved, or went to another bot.
fn is_over(conn: &Connection, case: i64, bot: &str) -> Result<bool> {
    Ok(cases::get(conn, case)?.is_none_or(|c| c.status == CaseStatus::Resolved || c.bot != bot))
}

/// The priority of `wake`.
pub(crate) fn priority_of(conn: &Connection, wake: i64) -> Result<Priority> {
    Ok(read_wake(conn, wake)?.priority)
}

/// Whether `wake` is the owner's attached session.
pub(crate) fn is_attached(conn: &Connection, wake: i64) -> Result<bool> {
    let sql = "SELECT 1 FROM wakes WHERE id = ?1 AND purpose = 'attach'";
    Ok(store::optional_i64(conn, sql, [wake])?.is_some())
}

/// Whether a wake of `bot` runs.
pub fn is_working(conn: &Connection, bot: &str) -> Result<bool> {
    let sql = "SELECT EXISTS (SELECT 1 FROM wakes WHERE bot = ?1 AND status = 'running')";
    Ok(conn.query_row(sql, [bot], |row| row.get(0))?)
}

/// `case` went from the bot `from` to `to`: what came in on it and `from` has not read yet goes
/// along, and the wakes queued for `from` there are dropped.
pub(crate) fn move_waiting(
    conn: &Connection,
    case: i64,
    from: &str,
    to: &str,
    now: Millis,
) -> Result<()> {
    let queued: Vec<i64> = {
        let mut stmt = conn.prepare(
            "SELECT id FROM wakes WHERE case_id = ?1 AND bot = ?2 AND status = 'queued'",
        )?;
        let rows = stmt.query_map(params![case, from], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for wake in queued {
        drop_wake(conn, wake, case, &format!("the case went to {to}"), now)?;
    }
    conn.execute(
        "UPDATE case_events SET bot = ?3 WHERE case_id = ?1 AND bot = ?2 AND wake_id IS NULL",
        params![case, from, to],
    )?;
    queue_left_over(conn, case, to, now)
}

/// Ends a running wake. A failure runs again until it has failed `TRIES` times, then the host
/// asks the owner; nothing reruns on a resolved case. Events that came in meanwhile get a wake.
pub fn finish(conn: &Connection, wake: i64, outcome: &Outcome, now: Millis) -> Result<()> {
    let row = read_wake(conn, wake)?;
    if row.status != "running" {
        bail!("wake {} is {}, not running", wake_ref(wake), row.status);
    }
    let resolved = is_over(conn, row.case, &row.bot)?;
    let failures = row.failures + u32::from(matches!(outcome, Outcome::Failed(_)));
    let (status, text) = match outcome {
        Outcome::Done => ("finished", "done".to_string()),
        Outcome::Overran => ("finished", "overran its budget".to_string()),
        Outcome::Waits(reason) if resolved => ("failed", format!("stopped: {reason}")),
        Outcome::Waits(reason) => ("queued", format!("waits: {reason}")),
        Outcome::Failed(reason) if resolved => ("failed", format!("failed: {reason}")),
        Outcome::Failed(reason) if failures < TRIES => ("queued", format!("failed: {reason}")),
        Outcome::Failed(reason) => ("failed", format!("failed: {reason}")),
    };
    let retrying = status == "queued";
    conn.execute(
        "UPDATE wakes SET status = ?2, outcome = ?3, failures = ?4,
                          finished_at = CASE WHEN ?2 = 'queued' THEN NULL ELSE ?5 END
         WHERE id = ?1",
        params![wake, status, text, failures, now],
    )?;
    cases::timeline(
        conn,
        row.case,
        "wake",
        json!({ "wake": wake_ref(wake), "bot": row.bot, "outcome": text, "retrying": retrying }),
        now,
    )?;
    store::log(
        conn,
        now,
        "wake.finished",
        json!({ "wake": wake_ref(wake), "case": case_ref(row.case), "outcome": text,
                "retrying": retrying }),
    )?;
    if retrying {
        return requeue(conn, wake, row.case, &row.bot, row.priority, now);
    }
    if status == "failed" && !resolved {
        cases::open_ask(
            conn,
            &NewAsk {
                case: row.case,
                asker: Asker::Host(HostPurpose::RetryWake { wake }),
                question: &format!("{} failed {failures} times on this case: {text}", row.bot),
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
    if status == "finished" {
        crate::connection::working::ended(conn, row.case, now)?;
        crate::talks::ended(conn, row.case, now)?;
    }
    queue_left_over(conn, row.case, &row.bot, now)
}

/// Runs a failed wake again with its events, for the owner's *wake it again*.
pub(crate) fn retry_failed(conn: &Connection, wake: i64, now: Millis) -> Result<()> {
    let row = read_wake(conn, wake)?;
    if row.status != "failed" || is_over(conn, row.case, &row.bot)? {
        return Ok(());
    }
    conn.execute(
        "UPDATE wakes SET status = 'queued', failures = 0, finished_at = NULL,
                          outcome = 'woken again by the owner'
         WHERE id = ?1",
        [wake],
    )?;
    requeue(conn, wake, row.case, &row.bot, row.priority, now)
}

fn host_option(key: &str, label: &str) -> AskOption {
    AskOption {
        key: key.into(),
        label: label.into(),
        detail: String::new(),
        recommended: false,
    }
}

/// Queues a wake for events still waiting on a case, once no open ask holds them.
pub(crate) fn queue_left_over(conn: &Connection, case: i64, bot: &str, now: Millis) -> Result<()> {
    let waiting: Vec<String> = {
        let mut stmt = conn.prepare(&format!(
            "SELECT priority FROM case_events
             WHERE case_id = ?1 AND bot = ?2 AND wake_id IS NULL AND quiet = 0
               AND NOT {TIDY_EVENT}"
        ))?;
        let rows = stmt.query_map(params![case, bot], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut highest = None;
    for text in &waiting {
        highest = highest.max(Some(store::decode(text, Priority::parse, "priority")?));
    }
    let Some(priority) = highest else {
        return Ok(());
    };
    if case_is_resolved(conn, case)? || !cases::open_asks(conn, case)?.is_empty() {
        return Ok(());
    }
    queue(conn, case, bot, priority, now)?;
    Ok(())
}

pub(crate) fn drop_wake(
    conn: &Connection,
    wake: i64,
    case: i64,
    outcome: &str,
    now: Millis,
) -> Result<()> {
    conn.execute(
        "UPDATE wakes SET status = 'dropped', finished_at = ?2, outcome = ?3 WHERE id = ?1",
        params![wake, now, outcome],
    )?;
    store::log(
        conn,
        now,
        "wake.finished",
        json!({ "wake": wake_ref(wake), "case": case_ref(case), "outcome": outcome,
                "dropped": true }),
    )?;
    Ok(())
}

/// Drops the queued wakes of a case, for a case that is resolved.
pub fn drop_queued(conn: &Connection, case: i64, now: Millis) -> Result<()> {
    let queued: Vec<i64> = {
        let mut stmt =
            conn.prepare("SELECT id FROM wakes WHERE case_id = ?1 AND status = 'queued'")?;
        let rows = stmt.query_map([case], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for wake in queued {
        drop_wake(conn, wake, case, "case resolved", now)?;
    }
    Ok(())
}

/// At start, queues every wake left running again, with its events and any wake queued behind it,
/// or drops it when its case was resolved; returns their ids, so the caller can stop what remains.
pub fn recover(conn: &Connection, now: Millis) -> Result<Vec<i64>> {
    let interrupted: Vec<i64> = {
        let mut stmt = conn.prepare("SELECT id FROM wakes WHERE status = 'running' ORDER BY id")?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for &id in &interrupted {
        if is_attached(conn, id)? {
            end_attach(conn, id, "the host restarted", now)?;
            continue;
        }
        let row = read_wake(conn, id)?;
        if case_is_resolved(conn, row.case)? {
            drop_wake(
                conn,
                id,
                row.case,
                "interrupted; the case was resolved",
                now,
            )?;
            continue;
        }
        if is_over(conn, row.case, &row.bot)? {
            drop_wake(conn, id, row.case, "interrupted; the case went to another bot", now)?;
            continue;
        }
        conn.execute(
            "UPDATE wakes SET status = 'queued', outcome = 'interrupted' WHERE id = ?1",
            [id],
        )?;
        cases::timeline(
            conn,
            row.case,
            "wake",
            json!({ "wake": wake_ref(id), "bot": row.bot, "outcome": "interrupted",
                    "retrying": true }),
            now,
        )?;
        store::log(
            conn,
            now,
            "wake.interrupted",
            json!({ "wake": wake_ref(id), "case": case_ref(row.case) }),
        )?;
        requeue(conn, id, row.case, &row.bot, row.priority, now)?;
    }
    Ok(interrupted)
}

fn requeue(
    conn: &Connection,
    wake: i64,
    case: i64,
    bot: &str,
    priority: Priority,
    now: Millis,
) -> Result<()> {
    let mut priority = priority;
    let behind: Vec<(i64, String)> = {
        let mut stmt = conn.prepare(
            "SELECT id, priority FROM wakes
             WHERE case_id = ?1 AND bot = ?2 AND status = 'queued' AND id != ?3
               AND purpose IS (SELECT purpose FROM wakes WHERE id = ?3)",
        )?;
        let rows = stmt.query_map(params![case, bot, wake], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for (other, queued) in behind {
        priority = priority.max(store::decode(&queued, Priority::parse, "priority")?);
        drop_wake(
            conn,
            other,
            case,
            &format!("taken over by {}", wake_ref(wake)),
            now,
        )?;
    }
    conn.execute(
        "UPDATE wakes SET status = 'queued', priority = ?2 WHERE id = ?1",
        params![wake, priority.as_str()],
    )?;
    log_queued(conn, wake, case, bot, priority, now)
}

/// Starts the owner's attached session on `case`, or on `bot`'s case updated last: a running
/// wake of purpose `attach`, so no other wake starts on the case while it lasts. Refuses, with a
/// sentence for the owner, a bot or case that is not there, a resolved case, and a case a wake
/// runs on.
pub fn start_attach(
    conn: &Connection,
    repo: &Repo,
    bot: &str,
    case: Option<i64>,
    now: Millis,
) -> Result<Started> {
    if !repo.bots.contains_key(bot) {
        bail!("there is no bot {bot} in the bots repo");
    }
    if crate::newborn::is_held(conn, bot)? {
        bail!("{bot} is being removed");
    }
    let case = match case {
        Some(id) => {
            let Some(found) = cases::get(conn, id)? else {
                bail!("there is no case {}", case_ref(id));
            };
            if found.bot != bot {
                bail!("{} is {}'s case, not {bot}'s", case_ref(id), found.bot);
            }
            if found.status == CaseStatus::Resolved {
                bail!("{} is resolved; reopen it in CodeScope first", case_ref(id));
            }
            id
        }
        None => {
            let open = store::optional_i64(
                conn,
                "SELECT id FROM cases WHERE bot = ?1 AND status != 'resolved'
                 ORDER BY updated_at DESC, id DESC LIMIT 1",
                [bot],
            )?;
            let Some(id) = open else {
                bail!("{bot} has no open case; name one");
            };
            id
        }
    };
    let running = store::optional_i64(
        conn,
        "SELECT id FROM wakes WHERE case_id = ?1 AND status = 'running' ORDER BY id LIMIT 1",
        [case],
    )?;
    if let Some(running) = running {
        bail!("{} runs on {} now; attach when it ends", wake_ref(running), case_ref(case));
    }
    conn.execute(
        "INSERT INTO wakes (case_id, bot, priority, status, queued_at, started_at, purpose)
         VALUES (?1, ?2, 'urgent', 'running', ?3, ?3, 'attach')",
        params![case, bot, now],
    )?;
    let wake = conn.last_insert_rowid();
    let data = json!({ "wake": wake_ref(wake), "bot": bot, "outcome": "started" });
    cases::timeline(conn, case, "attach", data, now)?;
    store::log(
        conn,
        now,
        "attach.started",
        json!({ "wake": wake_ref(wake), "case": case_ref(case), "bot": bot }),
    )?;
    Ok(Started {
        wake,
        case,
        bot: bot.to_string(),
        priority: Priority::Urgent,
        events: Vec::new(),
        attempt: 1,
        on_fallback: false,
        tidy: false,
    })
}

/// Ends the attached session `wake`, for `why`: it is never tried again, and what came in on
/// its case meanwhile gets a wake.
pub fn end_attach(conn: &Connection, wake: i64, why: &str, now: Millis) -> Result<()> {
    let row = read_wake(conn, wake)?;
    if row.status != "running" {
        return Ok(());
    }
    conn.execute(
        "UPDATE wakes SET status = 'finished', outcome = ?2, finished_at = ?3 WHERE id = ?1",
        params![wake, why, now],
    )?;
    let data = json!({ "wake": wake_ref(wake), "bot": row.bot, "outcome": "ended", "why": why });
    cases::timeline(conn, row.case, "attach", data, now)?;
    store::log(
        conn,
        now,
        "attach.ended",
        json!({ "wake": wake_ref(wake), "case": case_ref(row.case), "why": why }),
    )?;
    if !case_is_resolved(conn, row.case)? {
        crate::talks::ended(conn, row.case, now)?;
    }
    queue_left_over(conn, row.case, &row.bot, now)
}

/// Whether a bot's wakes are paused.
pub fn is_paused(conn: &Connection, bot: &str) -> Result<bool> {
    let paused = store::optional_i64(conn, "SELECT paused FROM bot_state WHERE bot = ?1", [bot])?;
    Ok(paused == Some(1))
}

/// Pauses or resumes a bot's wakes; running wakes finish. Logs only an actual change.
pub fn set_paused(conn: &Connection, bot: &str, paused: bool, now: Millis) -> Result<()> {
    if is_paused(conn, bot)? == paused {
        return Ok(());
    }
    conn.execute(
        "INSERT INTO bot_state (bot, paused, since) VALUES (?1, ?2, ?3)
         ON CONFLICT (bot) DO UPDATE SET paused = ?2, since = ?3",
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
