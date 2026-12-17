//! What the API shows: the database read into the shapes of `codescope_bots_proto::api`.

use anyhow::Result;
use codescope_bots_proto::api::{
    AskList, AskView, BotDetail, BotMade, BotView, CasePage, CaseSession, CaseView, Change, LogPage,
    TimelineEntry, WakeView,
};
use codescope_bots_proto::{AskStatus, CaseKind, CaseStatus, Priority};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::Value;

use crate::cases;
use crate::config::{Bot, Repo};
use crate::store::{self, LogEntry, ask_ref, case_ref, wake_ref};
use crate::time::{Millis, rfc3339};

/// When each connector's last event arrived, by connector.
pub fn last_events(conn: &Connection) -> Result<std::collections::BTreeMap<String, Millis>> {
    let mut query =
        conn.prepare("SELECT connector, MAX(received_at) FROM events GROUP BY connector")?;
    let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Every bot in the repo, in id order.
pub fn bots(conn: &Connection, repo: &Repo) -> Result<Vec<BotView>> {
    repo.bots.values().map(|bot| bot_view(conn, bot)).collect()
}

fn bot_view(conn: &Connection, bot: &Bot) -> Result<BotView> {
    let (open, needs_you): (u32, u32) = conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(status = 'needs_you'), 0)
         FROM cases WHERE bot = ?1 AND status != 'resolved'",
        [&bot.id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(BotView {
        id: bot.id.clone(),
        name: bot.config.name.clone(),
        purpose: bot.config.purpose.clone(),
        paused: crate::wakes::is_paused(conn, &bot.id)?,
        working: conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM wakes WHERE bot = ?1 AND status = 'running')",
            [&bot.id],
            |row| row.get(0),
        )?,
        new: !bot.soul,
        open_cases: open,
        needs_you,
    })
}

/// The bot that the event `made` reports, with its first chat; `None` when there is none yet.
pub fn made_bot(conn: &Connection, made: &str) -> Result<Option<BotMade>> {
    let sql = "SELECT ce.bot, ce.case_id FROM events e JOIN case_events ce ON ce.event_id = e.id
               WHERE e.connector = 'host' AND e.external_id = ?1";
    let found = conn
        .query_row(sql, [made], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    Ok(found.map(|(bot, case)| BotMade { bot, case: case_ref(case) }))
}

/// Every watch with a schedule, by bot, and where the host is with it.
pub fn schedules(
    conn: &Connection,
    repo: &Repo,
) -> Result<Vec<codescope_bots_proto::api::ScheduleView>> {
    let mut out = Vec::new();
    for (bot, config) in &repo.bots {
        for watch in &config.watches {
            let Some(schedule) = &watch.schedule else {
                continue;
            };
            let row: Option<(i64, Option<i64>, Option<String>)> = conn
                .query_row(
                    "SELECT last_due, next_due, last_outcome FROM schedules
                     WHERE bot = ?1 AND watch = ?2",
                    rusqlite::params![bot, watch.id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            let next = if watch.paused { None } else { row.as_ref().and_then(|r| r.1) };
            out.push(codescope_bots_proto::api::ScheduleView {
                bot: bot.clone(),
                watch: watch.id.clone(),
                cron: schedule.cron.clone(),
                tz: schedule.tz.clone(),
                paused: watch.paused,
                precheck: watch.precheck.as_ref().map(|p| {
                    match p {
                        crate::config::Precheck::Http { .. } => "http",
                        crate::config::Precheck::Tcp { .. } => "tcp",
                        crate::config::Precheck::Command { .. } => "command",
                    }
                    .to_string()
                }),
                next_due: next.map(crate::time::rfc3339),
                last_due: row
                    .as_ref()
                    .filter(|r| r.2.is_some())
                    .map(|r| crate::time::rfc3339(r.0)),
                last_outcome: row.and_then(|r| r.2),
            });
        }
    }
    Ok(out)
}

/// One bot as the host loaded it, defaults filled in, with its last 20 wakes; `None` for a bot
/// not in the repo.
pub fn bot_detail(conn: &Connection, repo: &Repo, id: &str) -> Result<Option<BotDetail>> {
    let Some(bot) = repo.bots.get(id) else {
        return Ok(None);
    };
    let ids: Vec<i64> = {
        let mut stmt =
            conn.prepare("SELECT id FROM wakes WHERE bot = ?1 ORDER BY id DESC LIMIT 20")?;
        let rows = stmt.query_map([id], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut wakes = Vec::new();
    for wake_id in ids {
        wakes.extend(wake(conn, wake_id)?);
    }
    Ok(Some(BotDetail {
        bot: bot_view(conn, bot)?,
        config: serde_json::to_value(&bot.config)?,
        watches: serde_json::to_value(&bot.watches)?,
        wakes,
    }))
}

/// Which cases `GET /v1/cases` lists.
#[derive(Debug, Clone, Default)]
pub struct CaseFilter {
    /// Only this bot's.
    pub bot: Option<String>,
    /// Only cases in one of these; all when empty.
    pub statuses: Vec<CaseStatus>,
    /// Only cases older than this one, for the next page.
    pub before: Option<i64>,
    /// At most this many.
    pub limit: usize,
}

/// Cases, newest first.
pub fn cases(conn: &Connection, filter: &CaseFilter) -> Result<CasePage> {
    let statuses = (!filter.statuses.is_empty()).then(|| {
        let names: Vec<&str> = filter.statuses.iter().map(|s| s.as_str()).collect();
        format!(",{},", names.join(","))
    });
    let ids: Vec<i64> = {
        let mut stmt = conn.prepare(
            "SELECT id FROM cases
             WHERE (?1 IS NULL OR bot = ?1) AND (?2 IS NULL OR id < ?2)
               AND (?3 IS NULL OR instr(?3, ',' || status || ',') > 0)
             ORDER BY id DESC LIMIT ?4",
        )?;
        let rows = stmt.query_map(
            params![filter.bot, filter.before, statuses, filter.limit as i64],
            |row| row.get(0),
        )?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let next = (ids.len() == filter.limit)
        .then(|| ids.last().map(|id| case_ref(*id)))
        .flatten();
    let mut cases = Vec::new();
    for id in ids {
        cases.extend(case(conn, id)?);
    }
    Ok(CasePage { cases, next })
}

/// One case without its timeline.
pub fn case(conn: &Connection, id: i64) -> Result<Option<CaseView>> {
    let row = conn
        .query_row(
            "SELECT bot, kind, title, status, priority, tainted, summary, follows, opened_at,
                    updated_at, resolved_at
             FROM cases WHERE id = ?1",
            [id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, bool>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, Option<i64>>(7)?,
                    row.get::<_, Millis>(8)?,
                    row.get::<_, Millis>(9)?,
                    row.get::<_, Option<Millis>>(10)?,
                ))
            },
        )
        .optional()?;
    let Some((
        bot,
        kind,
        title,
        status,
        priority,
        tainted,
        summary,
        follows,
        opened,
        updated,
        resolved,
    )) = row
    else {
        return Ok(None);
    };
    let subjects: Vec<String> = {
        let mut stmt = conn.prepare(
            "SELECT subject FROM case_subjects WHERE case_id = ?1 AND until IS NULL
             ORDER BY since, rowid",
        )?;
        let rows = stmt.query_map([id], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    // Asked of the closed ones too, so a resolved case stays what it was.
    let background = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM case_subjects WHERE case_id = ?1
                        AND (subject LIKE 'host:tidy/%' OR subject LIKE 'connect:%'
                             OR subject LIKE 'host:talk/%'))",
        [id],
        |row| row.get(0),
    )?;
    let sessions: Vec<CaseSession> = {
        let mut stmt = conn.prepare(
            "SELECT bot, backend, session_id FROM sessions WHERE case_id = ?1
             ORDER BY created_at, bot, backend",
        )?;
        let rows = stmt.query_map([id], |row| {
            Ok(CaseSession {
                bot: row.get(0)?,
                backend: row.get(1)?,
                id: row.get(2)?,
            })
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    Ok(Some(CaseView {
        id: case_ref(id),
        bot,
        kind: store::decode(&kind, CaseKind::parse, "case kind")?,
        title,
        status: store::decode(&status, CaseStatus::parse, "case status")?,
        priority: store::decode(&priority, Priority::parse, "priority")?,
        tainted,
        background,
        subjects,
        summary,
        follows: follows.map(case_ref),
        opened_at: rfc3339(opened),
        updated_at: rfc3339(updated),
        resolved_at: resolved.map(rfc3339),
        sessions,
        open_asks: cases::open_asks(conn, id)?
            .into_iter()
            .map(ask_ref)
            .collect(),
    }))
}

/// The newest `limit` entries of a case's timeline before entry `before` (all, without it),
/// oldest first, with the entry to read on from when there are older ones; `event` entries carry
/// the event's text and who sent it.
pub fn timeline(
    conn: &Connection,
    case: i64,
    before: Option<i64>,
    limit: usize,
) -> Result<(Vec<TimelineEntry>, Option<i64>)> {
    let mut stmt = conn.prepare(
        "SELECT t.id, t.at, t.kind, t.data, e.body, e.actor, e.occurred_at
         FROM timeline t
         LEFT JOIN events e ON t.kind = 'event' AND e.id = json_extract(t.data, '$.event')
         WHERE t.case_id = ?1 AND t.id < ?2 ORDER BY t.id DESC LIMIT ?3",
    )?;
    // One more than asked says whether there are older ones.
    let more = i64::try_from(limit).unwrap_or(i64::MAX).saturating_add(1);
    let rows = stmt.query_map(params![case, before.unwrap_or(i64::MAX), more], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, Millis>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, Option<String>>(4)?,
            row.get::<_, Option<String>>(5)?,
            row.get::<_, Option<String>>(6)?,
        ))
    })?;
    let (mut entries, mut size, mut more) = (Vec::new(), 0, false);
    for row in rows {
        let (id, at, kind, data, body, actor, occurred_at) = row?;
        let mut data: Value = serde_json::from_str(&data)?;
        if let (Some(body), Some(fields)) = (body, data.as_object_mut()) {
            fields.insert("body".into(), Value::String(body));
            let actor = actor.map(|a| serde_json::from_str(&a)).transpose()?;
            fields.insert("actor".into(), actor.unwrap_or(Value::Null));
            fields.insert("occurred_at".into(), occurred_at.into());
        }
        let entry = TimelineEntry {
            id,
            at: rfc3339(at),
            kind,
            data,
        };
        // A page ends at `limit` entries, or before it grows past what one answer should hold.
        size += serde_json::to_string(&entry)?.len();
        if entries.len() == limit || (!entries.is_empty() && size > TIMELINE_BYTES) {
            more = true;
            break;
        }
        entries.push(entry);
    }
    let older = if more { entries.last().map(|entry| entry.id) } else { None };
    entries.reverse();
    Ok((entries, older))
}

/// The most of a timeline one read returns, in JSON bytes: well under the 1 MiB the app reads.
const TIMELINE_BYTES: usize = 512 * 1024;

/// Which asks `GET /v1/asks` lists.
#[derive(Debug, Clone, Default)]
pub struct AskFilter {
    /// Only asks in this state; all when `None`.
    pub status: Option<AskStatus>,
    /// Only asks on this case.
    pub case: Option<i64>,
    /// Only asks older than this one, for the next page.
    pub before: Option<i64>,
    /// At most this many.
    pub limit: usize,
}

/// Asks, newest first.
pub fn asks(conn: &Connection, filter: &AskFilter) -> Result<AskList> {
    let mut stmt = conn.prepare(
        "SELECT id, case_id, asker, question, options, status, answer, opened_at, expires_at,
                on_expiry
         FROM asks WHERE (?1 IS NULL OR status = ?1) AND (?2 IS NULL OR case_id = ?2)
                     AND (?3 IS NULL OR id < ?3)
         ORDER BY id DESC LIMIT ?4",
    )?;
    let rows = stmt.query_map(
        params![
            filter.status.map(AskStatus::as_str),
            filter.case,
            filter.before,
            filter.limit as i64
        ],
        ask_row,
    )?;
    let mut asks = Vec::new();
    for row in rows {
        let row = row?;
        let id = row.0;
        let mut view = ask_view(row)?;
        view.proposal = crate::proposals::of_ask(conn, id)?;
        asks.push(view);
    }
    let next = (asks.len() == filter.limit)
        .then(|| asks.last().map(|a: &AskView| a.id.clone()))
        .flatten();
    Ok(AskList { asks, next })
}

type AskRow = (
    i64,
    i64,
    String,
    String,
    String,
    String,
    Option<String>,
    Millis,
    Option<Millis>,
    Option<String>,
);

fn ask_row(row: &Row) -> rusqlite::Result<AskRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
        row.get(9)?,
    ))
}

fn ask_view(row: AskRow) -> Result<AskView> {
    let (id, case, asker, question, options, status, answer, opened, expires, on_expiry) = row;
    Ok(AskView {
        id: ask_ref(id),
        case: case_ref(case),
        asker,
        question,
        options: serde_json::from_str(&options)?,
        status: store::decode(&status, AskStatus::parse, "ask status")?,
        answer: answer.map(|a| serde_json::from_str(&a)).transpose()?,
        opened_at: rfc3339(opened),
        expires_at: expires.map(rfc3339),
        on_expiry,
        proposal: None,
    })
}

/// One wake with its events: those it carried, or for a queued one also those it will carry.
pub fn wake(conn: &Connection, id: i64) -> Result<Option<WakeView>> {
    let row = conn
        .query_row(
            "SELECT case_id, bot, priority, status, attempts, failures, queued_at, started_at,
                    finished_at, outcome
             FROM wakes WHERE id = ?1",
            [id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, u32>(4)?,
                    row.get::<_, u32>(5)?,
                    row.get::<_, Millis>(6)?,
                    row.get::<_, Option<Millis>>(7)?,
                    row.get::<_, Option<Millis>>(8)?,
                    row.get::<_, Option<String>>(9)?,
                ))
            },
        )
        .optional()?;
    let Some((case, bot, priority, status, attempts, failures, queued, started, ended, outcome)) =
        row
    else {
        return Ok(None);
    };
    let events: Vec<i64> = {
        let mut stmt = conn.prepare(
            "SELECT event_id FROM case_events
             WHERE wake_id = ?1 OR (?2 AND wake_id IS NULL AND case_id = ?3 AND bot = ?4)
             ORDER BY event_id",
        )?;
        let rows = stmt.query_map(params![id, status == "queued", case, bot], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    Ok(Some(WakeView {
        id: wake_ref(id),
        case: case_ref(case),
        bot,
        priority: store::decode(&priority, Priority::parse, "priority")?,
        status,
        attempts,
        failures,
        queued_at: rfc3339(queued),
        started_at: started.map(rfc3339),
        finished_at: ended.map(rfc3339),
        outcome,
        events,
    }))
}

/// The log after `after`, oldest first.
pub fn log(conn: &Connection, after: i64, limit: usize) -> Result<LogPage> {
    Ok(log_page(store::log_after(conn, after, limit)?, limit))
}

/// The log's newest entries, newest first; `next` is then the `before` of the page that follows.
pub fn log_newest(conn: &Connection, before: Option<i64>, limit: usize) -> Result<LogPage> {
    Ok(log_page(store::log_newest(conn, before, limit)?, limit))
}

fn log_page(entries: Vec<LogEntry>, limit: usize) -> LogPage {
    let entries: Vec<Change> = entries.into_iter().map(change).collect();
    let next = (entries.len() == limit)
        .then(|| entries.last().map(|e| e.seq))
        .flatten();
    LogPage { entries, next }
}

/// A log entry as the stream sends it.
pub fn change(entry: LogEntry) -> Change {
    Change {
        seq: entry.seq,
        at: rfc3339(entry.at),
        kind: entry.kind,
        data: entry.data,
    }
}
