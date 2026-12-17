//! Cases, their subjects and timeline, and the asks on them. See `docs/bots/README.md` §5.1,
//! §5.5 and §5.9.

use anyhow::{Result, bail};
use codescope_bots_proto::{AskOption, AskStatus, CaseKind, CaseStatus, Priority};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use crate::config::HOST;
use crate::origin::Origin;
use crate::store::{self, ask_ref, case_ref};
use crate::time::{Millis, rfc3339};
use crate::wakes;

/// One case as stored.
#[derive(Debug, Clone, PartialEq)]
pub struct Case {
    /// Row id; `c_<id>` outside.
    pub id: i64,
    /// The bot that holds it, or `host`.
    pub bot: String,
    /// What evidence closes it.
    pub kind: CaseKind,
    /// One line.
    pub title: String,
    /// Open, needs you, or resolved.
    pub status: CaseStatus,
    /// The highest priority of what came in on it.
    pub priority: Priority,
    /// Whether outside text ever reached it.
    pub tainted: bool,
    /// The older case of the same subject this one follows, if any.
    pub follows: Option<i64>,
    /// When it was resolved last; `None` while open.
    pub resolved_at: Option<Millis>,
}

/// Reads one case.
pub fn get(conn: &Connection, id: i64) -> Result<Option<Case>> {
    let row = conn
        .query_row(
            "SELECT id, bot, kind, title, status, priority, tainted, follows, resolved_at
             FROM cases WHERE id = ?1",
            [id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, bool>(6)?,
                    row.get::<_, Option<i64>>(7)?,
                    row.get::<_, Option<Millis>>(8)?,
                ))
            },
        )
        .optional()?;
    let Some((id, bot, kind, title, status, priority, tainted, follows, resolved_at)) = row else {
        return Ok(None);
    };
    Ok(Some(Case {
        id,
        bot,
        kind: store::decode(&kind, CaseKind::parse, "case kind")?,
        title,
        status: store::decode(&status, CaseStatus::parse, "case status")?,
        priority: store::decode(&priority, Priority::parse, "priority")?,
        tainted,
        follows,
        resolved_at,
    }))
}

/// What a new case starts with.
pub struct NewCase<'a> {
    /// The bot that holds it.
    pub bot: &'a str,
    /// What evidence closes it.
    pub kind: CaseKind,
    /// One line.
    pub title: &'a str,
    /// Its first priority.
    pub priority: Priority,
    /// The subject it holds from the start.
    pub subject: &'a str,
    /// The older case of the same subject it follows.
    pub follows: Option<i64>,
}

/// Opens a case holding `subject`; returns its id.
pub fn open(conn: &Connection, case: &NewCase, now: Millis) -> Result<i64> {
    conn.execute(
        "INSERT INTO cases (bot, kind, title, status, priority, follows, opened_at, updated_at)
         VALUES (?1, ?2, ?3, 'open', ?4, ?5, ?6, ?6)",
        params![
            case.bot,
            case.kind.as_str(),
            case.title,
            case.priority.as_str(),
            case.follows,
            now
        ],
    )?;
    let id = conn.last_insert_rowid();
    hold_subject(conn, id, case.subject, now)?;
    hold_subject(conn, id, &crate::router::codescope_subject(id), now)?;
    store::log(
        conn,
        now,
        "case.opened",
        json!({
            "case": case_ref(id), "bot": case.bot, "kind": case.kind.as_str(),
            "title": case.title, "priority": case.priority.as_str(),
            "follows": case.follows.map(case_ref),
        }),
    )?;
    Ok(id)
}

/// The host's own case, opened the first time it is needed.
pub fn host_case(conn: &Connection, now: Millis) -> Result<i64> {
    let existing = store::optional_i64(
        conn,
        "SELECT id FROM cases WHERE bot = ?1 AND kind = 'host' ORDER BY id LIMIT 1",
        [HOST],
    )?;
    if let Some(id) = existing {
        return Ok(id);
    }
    open(
        conn,
        &NewCase {
            bot: HOST,
            kind: CaseKind::Host,
            title: "The host",
            priority: Priority::Normal,
            subject: "host:case",
            follows: None,
        },
        now,
    )
}

pub(crate) fn hold_subject(conn: &Connection, case: i64, subject: &str, now: Millis) -> Result<()> {
    let held = store::optional_i64(
        conn,
        "SELECT 1 FROM case_subjects WHERE case_id = ?1 AND subject = ?2 AND until IS NULL",
        params![case, subject],
    )?;
    if held.is_none() {
        conn.execute(
            "INSERT INTO case_subjects (case_id, subject, since) VALUES (?1, ?2, ?3)",
            params![case, subject, now],
        )?;
    }
    Ok(())
}

/// The open case of `bot` that holds `subject`.
pub fn find_open(conn: &Connection, bot: &str, subject: &str) -> Result<Option<i64>> {
    store::optional_i64(
        conn,
        "SELECT c.id FROM cases c JOIN case_subjects s ON s.case_id = c.id
         WHERE c.bot = ?1 AND s.subject = ?2 AND s.until IS NULL AND c.status != 'resolved'
         ORDER BY c.id DESC LIMIT 1",
        params![bot, subject],
    )
}

/// Whether `subject` is an issue on the board, which any number of cases follow at once; every
/// other subject is one open case's per bot.
fn is_shared(conn: &Connection, subject: &str) -> Result<bool> {
    let sql = "SELECT EXISTS (SELECT 1 FROM followed WHERE subject = ?1)";
    Ok(conn.query_row(sql, [subject], |row| row.get(0))?)
}

/// The open cases that hold `subject`, with their bots, oldest first, when it is an issue on the
/// board; none for another subject.
pub fn followers(conn: &Connection, subject: &str) -> Result<Vec<(String, i64)>> {
    let mut query = conn.prepare(
        "SELECT DISTINCT c.bot, c.id FROM cases c JOIN case_subjects s ON s.case_id = c.id
         JOIN followed f ON f.subject = s.subject
         WHERE s.subject = ?1 AND s.until IS NULL AND c.status != 'resolved' ORDER BY c.id",
    )?;
    let rows = query.query_map([subject], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Every case that holds or once held `subject`, oldest first.
pub fn that_held(conn: &Connection, subject: &str) -> Result<Vec<i64>> {
    let sql = "SELECT DISTINCT case_id FROM case_subjects WHERE subject = ?1 ORDER BY case_id";
    let mut query = conn.prepare(sql)?;
    let rows = query.query_map([subject], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The bot or host whose case holds `subject`: the open case's, else the last resolved one's.
pub fn holder(conn: &Connection, subject: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT c.bot FROM cases c JOIN case_subjects s ON s.case_id = c.id
             WHERE s.subject = ?1
             ORDER BY (c.status != 'resolved' AND s.until IS NULL) DESC,
                      c.resolved_at DESC, c.id DESC
             LIMIT 1",
            [subject],
            |row| row.get(0),
        )
        .optional()?)
}

/// The case of `bot` that held `subject` and was resolved last, with when.
pub fn last_resolved(conn: &Connection, bot: &str, subject: &str) -> Result<Option<(i64, Millis)>> {
    Ok(conn
        .query_row(
            "SELECT c.id, c.resolved_at FROM cases c JOIN case_subjects s ON s.case_id = c.id
             WHERE c.bot = ?1 AND s.subject = ?2 AND c.status = 'resolved'
             ORDER BY c.resolved_at DESC, c.id DESC LIMIT 1",
            params![bot, subject],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

/// Reopens a resolved case and queues a wake for the events that waited; it holds its subjects
/// again, less those another open case of its bot took since, but always its own CodeScope one
/// and the issues it follows, which another case may follow too.
pub fn reopen(conn: &Connection, id: i64, by: &str, now: Millis) -> Result<()> {
    let Some(case) = get(conn, id)? else {
        bail!("no case {}", case_ref(id))
    };
    if case.status != CaseStatus::Resolved {
        return Ok(());
    }
    crate::verify::void(conn, id, now)?;
    let subjects: Vec<String> = {
        let mut stmt =
            conn.prepare("SELECT subject FROM case_subjects WHERE case_id = ?1 AND until = ?2")?;
        let rows = stmt.query_map(params![id, case.resolved_at], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let own = crate::router::codescope_subject(id);
    for subject in &subjects {
        if *subject == own {
            conn.execute(
                "UPDATE case_subjects SET until = ?3
                 WHERE subject = ?1 AND case_id != ?2 AND until IS NULL",
                params![subject, id, now],
            )?;
            hold_subject(conn, id, subject, now)?;
        } else if is_shared(conn, subject)? || find_open(conn, &case.bot, subject)?.is_none() {
            hold_subject(conn, id, subject, now)?;
        }
    }
    conn.execute(
        "UPDATE cases SET status = 'open', resolved_at = NULL, updated_at = ?2 WHERE id = ?1",
        params![id, now],
    )?;
    timeline(
        conn,
        id,
        "status",
        json!({ "status": "open", "by": by }),
        now,
    )?;
    store::log(
        conn,
        now,
        "case.updated",
        json!({ "case": case_ref(id), "status": "open" }),
    )?;
    if case.bot != HOST {
        wakes::queue_left_over(conn, id, &case.bot, now)?;
    }
    Ok(())
}

/// Resolves a case: its subjects are released, its open asks withdrawn, its queued wakes dropped.
pub fn resolve(conn: &Connection, id: i64, by: &str, now: Millis) -> Result<()> {
    let Some(case) = get(conn, id)? else {
        bail!("no case {}", case_ref(id))
    };
    if case.kind == CaseKind::Host {
        bail!("the host case never closes");
    }
    if case.status == CaseStatus::Resolved {
        return Ok(());
    }
    for ask in open_asks(conn, id)? {
        withdraw_ask(conn, ask, by, now)?;
    }
    wakes::drop_queued(conn, id, now)?;
    conn.execute(
        "UPDATE case_subjects SET until = ?2 WHERE case_id = ?1 AND until IS NULL",
        params![id, now],
    )?;
    conn.execute(
        "UPDATE cases SET status = 'resolved', resolved_at = ?2, updated_at = ?2 WHERE id = ?1",
        params![id, now],
    )?;
    timeline(
        conn,
        id,
        "status",
        json!({ "status": "resolved", "by": by }),
        now,
    )?;
    store::log(
        conn,
        now,
        "case.resolved",
        json!({ "case": case_ref(id), "by": by }),
    )?;
    crate::connection::working::closed(conn, id, now)?;
    crate::talks::closed(conn, id, by, now)
}

/// Marks a case tainted, for good; returns whether it was not already.
pub fn taint(conn: &Connection, id: i64, now: Millis) -> Result<bool> {
    let changed = conn.execute(
        "UPDATE cases SET tainted = 1, updated_at = ?2 WHERE id = ?1 AND tainted = 0",
        params![id, now],
    )? > 0;
    if changed {
        store::log(
            conn,
            now,
            "case.updated",
            json!({ "case": case_ref(id), "tainted": true }),
        )?;
    }
    Ok(changed)
}

/// Raises a case's priority to at least `priority`.
pub fn raise_priority(conn: &Connection, id: i64, priority: Priority, now: Millis) -> Result<()> {
    let Some(case) = get(conn, id)? else {
        bail!("no case {}", case_ref(id))
    };
    if priority > case.priority {
        conn.execute(
            "UPDATE cases SET priority = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, priority.as_str(), now],
        )?;
        store::log(
            conn,
            now,
            "case.updated",
            json!({ "case": case_ref(id), "priority": priority.as_str() }),
        )?;
    }
    Ok(())
}

/// Appends an entry to a case's timeline; returns its id.
pub fn timeline(conn: &Connection, case: i64, kind: &str, data: Value, now: Millis) -> Result<i64> {
    conn.execute(
        "INSERT INTO timeline (case_id, at, kind, data) VALUES (?1, ?2, ?3, ?4)",
        params![case, now, kind, data.to_string()],
    )?;
    let id = conn.last_insert_rowid();
    conn.execute(
        "UPDATE cases SET updated_at = ?2 WHERE id = ?1",
        params![case, now],
    )?;
    store::log(
        conn,
        now,
        "timeline.appended",
        json!({ "case": case_ref(case), "entry": id, "kind": kind }),
    )?;
    Ok(id)
}

/// What the host does with the answer to one of its own asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostPurpose {
    /// The wake failed and stopped; option A runs it again with its events.
    RetryWake {
        /// The failed wake.
        wake: i64,
    },
    /// The bot says the case is resolved and the host has no evidence of it; option A resolves
    /// it, any other wakes the bot with the answer.
    ConfirmResolved,
    /// Syncing the bots repo stopped at a commit it cannot put on the remote's; option B drops
    /// the clone's own commits, any other syncs again. The sync reads the answer itself.
    SyncStopped,
    /// A run's outcome is unknown; any answer wakes the bot with it, and A, *it did*, counts a
    /// `mail.send`'s draft as sent.
    UnknownOutcome {
        /// The run; `None` on an ask in a database from before asks named their run.
        run: Option<i64>,
    },
    /// The plan stops an urgent wake: A runs it on the bot's fallback, B lets it wait, C drops
    /// it.
    PlanWait {
        /// The waiting wake.
        wake: i64,
    },
    /// The subscription is signed out; the governor reads the answer itself.
    SignedOut,
    /// A connection is worked out; option A connects it, any other leaves it. The bot wakes with
    /// the answer.
    Connect,
}

impl HostPurpose {
    /// Whether the answer `option` throws something away, which takes a fingerprint on a phone.
    /// A new question has to say so here before it compiles.
    fn throws_away(self, option: &str) -> bool {
        match self {
            // B drops the clone's commits.
            HostPurpose::SyncStopped => option == "B",
            // C drops the wake, and with it what came in.
            HostPurpose::PlanWait { .. } => option == "C",
            // A, *it did*, has the host delete a sent mail's copies from the Drafts folder.
            HostPurpose::UnknownOutcome { .. } => option == "A",
            HostPurpose::RetryWake { .. }
            | HostPurpose::ConfirmResolved
            | HostPurpose::SignedOut
            | HostPurpose::Connect => false,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            HostPurpose::RetryWake { .. } => "retry_wake",
            HostPurpose::ConfirmResolved => "confirm_resolved",
            HostPurpose::SyncStopped => "sync_stopped",
            HostPurpose::UnknownOutcome { .. } => "unknown_outcome",
            HostPurpose::PlanWait { .. } => "plan_wait",
            HostPurpose::SignedOut => "signed_out",
            HostPurpose::Connect => "connect",
        }
    }

    fn wake(self) -> Option<i64> {
        match self {
            HostPurpose::RetryWake { wake } | HostPurpose::PlanWait { wake } => Some(wake),
            HostPurpose::ConfirmResolved
            | HostPurpose::SyncStopped
            | HostPurpose::UnknownOutcome { .. }
            | HostPurpose::SignedOut
            | HostPurpose::Connect => None,
        }
    }

    fn run(self) -> Option<i64> {
        match self {
            HostPurpose::UnknownOutcome { run } => run,
            _ => None,
        }
    }

    fn parse(text: &str, wake: Option<i64>, run: Option<i64>) -> Option<Self> {
        match (text, wake) {
            ("retry_wake", Some(wake)) => Some(HostPurpose::RetryWake { wake }),
            ("confirm_resolved", None) => Some(HostPurpose::ConfirmResolved),
            ("sync_stopped", None) => Some(HostPurpose::SyncStopped),
            ("unknown_outcome", None) => Some(HostPurpose::UnknownOutcome { run }),
            ("plan_wait", Some(wake)) => Some(HostPurpose::PlanWait { wake }),
            ("signed_out", None) => Some(HostPurpose::SignedOut),
            ("connect", None) => Some(HostPurpose::Connect),
            _ => None,
        }
    }
}

/// Who asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asker<'a> {
    /// The case's bot, in a wake.
    Bot(&'a str),
    /// The host, for a reason it acts on itself.
    Host(HostPurpose),
}

/// What a new ask holds.
pub struct NewAsk<'a> {
    /// The case it is on.
    pub case: i64,
    /// Who asks.
    pub asker: Asker<'a>,
    /// The question.
    pub question: &'a str,
    /// Lettered options; at least one, keys unique.
    pub options: Vec<AskOption>,
    /// When nobody answering counts as `on_expiry`.
    pub expires_at: Option<Millis>,
    /// The option that counts as the answer after `expires_at`.
    pub on_expiry: Option<&'a str>,
}

/// Opens an ask; the case then needs you. Refuses an ask with no options, repeated keys, an
/// expiry that names no option, or a bot asking on a case it does not hold.
pub fn open_ask(conn: &Connection, ask: &NewAsk, now: Millis) -> Result<i64> {
    if ask.options.is_empty() {
        bail!("an ask needs at least one option");
    }
    let mut keys = std::collections::BTreeSet::new();
    for option in &ask.options {
        if option.key.is_empty() || !keys.insert(option.key.as_str()) {
            bail!("option keys must be unique and not empty");
        }
    }
    if ask.expires_at.is_some() != ask.on_expiry.is_some() {
        bail!("an ask that expires says which option counts then, and only then");
    }
    if let Some(key) = ask.on_expiry
        && !keys.contains(key)
    {
        bail!("on_expiry {key:?} is not one of the ask's options");
    }
    let Some(case) = get(conn, ask.case)? else {
        bail!("no case {}", case_ref(ask.case))
    };
    if case.status == CaseStatus::Resolved {
        bail!("case {} is resolved", case_ref(ask.case));
    }
    let (asker, purpose) = match ask.asker {
        Asker::Bot(bot) if bot != case.bot => {
            bail!(
                "{bot} cannot ask on case {}, which {} holds",
                case_ref(ask.case),
                case.bot
            )
        }
        Asker::Bot(bot) => (bot, None),
        Asker::Host(purpose) => (HOST, Some(purpose)),
    };
    let options = serde_json::to_string(&ask.options)?;
    conn.execute(
        "INSERT INTO asks (case_id, asker, question, options, status, opened_at, expires_at,
                           on_expiry, purpose, wake_id, run_id)
         VALUES (?1, ?2, ?3, ?4, 'open', ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            ask.case,
            asker,
            ask.question,
            options,
            now,
            ask.expires_at,
            ask.on_expiry,
            purpose.map(HostPurpose::as_str),
            purpose.and_then(HostPurpose::wake),
            purpose.and_then(HostPurpose::run)
        ],
    )?;
    let id = conn.last_insert_rowid();
    set_needs_you(conn, ask.case, now)?;
    timeline(
        conn,
        ask.case,
        "ask",
        json!({ "ask": ask_ref(id), "asker": asker, "question": ask.question,
                "options": ask.options, "expires_at": ask.expires_at.map(rfc3339),
                "on_expiry": ask.on_expiry }),
        now,
    )?;
    store::log(
        conn,
        now,
        "ask.opened",
        json!({ "ask": ask_ref(id), "case": case_ref(ask.case), "asker": asker,
                "question": ask.question }),
    )?;
    Ok(id)
}

/// Where an ask stands, as a bot that wants to withdraw it needs to know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskState {
    /// The case it is on.
    pub case: i64,
    /// The bot that asked, or `host`.
    pub asker: String,
    /// Open, answered, expired or withdrawn.
    pub status: AskStatus,
    /// What the host does with the answer, for an ask of the host's.
    pub purpose: Option<HostPurpose>,
    /// The answer, as the timeline holds it: `{"option": "B"}`, or the expiry's option.
    pub answer: Option<Value>,
}

/// Reads where an ask stands; `None` when there is no such ask.
pub fn ask_state(conn: &Connection, id: i64) -> Result<Option<AskState>> {
    let row = conn
        .query_row(
            "SELECT case_id, asker, status, purpose, wake_id, answer, run_id FROM asks
             WHERE id = ?1",
            [id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<i64>>(6)?,
                ))
            },
        )
        .optional()?;
    let Some((case, asker, status, purpose, wake, answer, run)) = row else {
        return Ok(None);
    };
    let answer = answer.map(|text| serde_json::from_str(&text)).transpose()?;
    let purpose = match purpose {
        None => None,
        Some(text) => Some(store::decode(
            &text,
            |t| HostPurpose::parse(t, wake, run),
            "ask purpose",
        )?),
    };
    Ok(Some(AskState {
        case,
        asker,
        status: store::decode(&status, AskStatus::parse, "ask status")?,
        purpose,
        answer,
    }))
}

/// Whether choosing `option` on ask `id` throws something away. A question of the host's whose
/// purpose this version does not know counts as one that does.
pub fn throws_away(conn: &Connection, id: i64, option: &str) -> Result<bool> {
    let (asker, purpose, wake, run): (String, Option<String>, Option<i64>, Option<i64>) = conn
        .query_row(
            "SELECT asker, purpose, wake_id, run_id FROM asks WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
    if asker != HOST {
        return Ok(false);
    }
    let purpose = purpose.and_then(|text| HostPurpose::parse(&text, wake, run));
    Ok(purpose.is_none_or(|purpose| purpose.throws_away(option)))
}

/// The open ask the host put on `case` for `purpose`, if there is one.
pub fn open_host_ask(conn: &Connection, case: i64, purpose: HostPurpose) -> Result<Option<i64>> {
    store::optional_i64(
        conn,
        "SELECT id FROM asks WHERE case_id = ?1 AND status = 'open' AND asker = ?2
         AND purpose = ?3 AND wake_id IS ?4 AND run_id IS ?5 ORDER BY id LIMIT 1",
        params![case, HOST, purpose.as_str(), purpose.wake(), purpose.run()],
    )
}

/// The run an open question of the host is about, among those on whether run `run` took effect
/// and those about any run on `case`; the one about `run` first.
pub fn asks_outcome(conn: &Connection, run: i64, case: i64) -> Result<Option<i64>> {
    let purpose = HostPurpose::UnknownOutcome { run: Some(run) };
    store::optional_i64(
        conn,
        "SELECT run_id FROM asks WHERE status = 'open' AND asker = ?1 AND purpose = ?2
         AND run_id IS NOT NULL AND (run_id = ?3 OR case_id = ?4) ORDER BY run_id != ?3 LIMIT 1",
        params![HOST, purpose.as_str(), run, case],
    )
}

/// An ask's status, `open`, `answered`, `expired` or `withdrawn`; `None` for no such ask.
pub fn ask_status(conn: &Connection, id: i64) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT status FROM asks WHERE id = ?1", [id], |row| row.get(0))
        .optional()?)
}

/// Sets a case's title, its summary, or both, as its bot wrote them; checking them is the
/// caller's.
pub fn describe(
    conn: &Connection,
    id: i64,
    title: Option<&str>,
    summary: Option<&str>,
    now: Millis,
) -> Result<()> {
    if title.is_none() && summary.is_none() {
        return Ok(());
    }
    conn.execute(
        "UPDATE cases SET title = COALESCE(?2, title), summary = COALESCE(?3, summary),
                          updated_at = ?4
         WHERE id = ?1",
        params![id, title, summary, now],
    )?;
    let mut change = json!({ "case": case_ref(id) });
    if let Some(title) = title {
        change["title"] = json!(title);
    }
    if let Some(summary) = summary {
        change["summary"] = json!(summary);
    }
    store::log(conn, now, "case.updated", change).map(|_| ())
}

/// The open asks on a case, oldest first.
pub fn open_asks(conn: &Connection, case: i64) -> Result<Vec<i64>> {
    let mut stmt =
        conn.prepare("SELECT id FROM asks WHERE case_id = ?1 AND status = 'open' ORDER BY id")?;
    let rows = stmt.query_map([case], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// An answer to an ask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// One of the ask's option keys.
    Option(String),
    /// Free text instead of an option.
    Text(String),
}

struct OpenAsk {
    case: i64,
    asker: String,
    purpose: Option<HostPurpose>,
    question: String,
    options: Vec<AskOption>,
    on_expiry: Option<String>,
}

impl OpenAsk {
    /// What option `key` says. Whoever reads the answer may not have the ask: it can be pages
    /// before on the timeline, and the bot never sees one the host made.
    fn label(&self, key: &str) -> Option<&str> {
        self.options.iter().find(|o| o.key == key).map(|o| o.label.as_str())
    }

    /// The question as the bot reads it, in an event that counts as its owner's words. The one
    /// on an unknown outcome can quote a server's own answer, so the bot gets one without.
    fn question_told(&self) -> String {
        match self.purpose {
            Some(HostPurpose::UnknownOutcome { run }) => format!(
                "The outcome of {} is unknown. Did it take effect?",
                run.map_or("a run".to_string(), crate::runs::run_ref)
            ),
            _ => self.question.clone(),
        }
    }
}

fn read_open_ask(conn: &Connection, id: i64) -> Result<OpenAsk> {
    let row = conn
        .query_row(
            "SELECT case_id, asker, purpose, options, on_expiry, status, wake_id, run_id, question
             FROM asks WHERE id = ?1",
            [id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<i64>>(6)?,
                    row.get::<_, Option<i64>>(7)?,
                    row.get::<_, String>(8)?,
                ))
            },
        )
        .optional()?;
    let Some((case, asker, purpose, options, on_expiry, status, wake, run, question)) = row else {
        bail!("no ask {}", ask_ref(id));
    };
    if store::decode(&status, AskStatus::parse, "ask status")? != AskStatus::Open {
        bail!("ask {} is {status}, not open", ask_ref(id));
    }
    let purpose = match purpose {
        None => None,
        Some(text) => Some(store::decode(
            &text,
            |t| HostPurpose::parse(t, wake, run),
            "ask purpose",
        )?),
    };
    Ok(OpenAsk {
        case,
        asker,
        purpose,
        question,
        options: serde_json::from_str(&options)?,
        on_expiry,
    })
}

/// Records the owner's answer. The answer is an event on the case: it wakes the bot that asked,
/// with everything the open ask held back; the host acts on an answer to its own ask.
pub fn answer_ask(
    conn: &Connection,
    id: i64,
    answer: &Answer,
    via: &str,
    now: Millis,
) -> Result<()> {
    answer_ask_noting(conn, id, answer, None, via, now)
}

/// [`answer_ask`], with `note`'s fields added to the answer the bot reads, such as the proposal
/// the answer approved.
pub fn answer_ask_noting(
    conn: &Connection,
    id: i64,
    answer: &Answer,
    note: Option<Value>,
    via: &str,
    now: Millis,
) -> Result<()> {
    let ask = read_open_ask(conn, id)?;
    if let Answer::Option(key) = answer
        && !ask.options.iter().any(|o| &o.key == key)
    {
        bail!("{key:?} is not an option of ask {}", ask_ref(id));
    }
    let mut answer_json = match answer {
        Answer::Option(key) => json!({ "option": key }),
        Answer::Text(text) => json!({ "text": text }),
    };
    if let (Some(Value::Object(note)), Some(fields)) = (note, answer_json.as_object_mut()) {
        fields.extend(note);
    }
    close_ask(conn, id, AskStatus::Answered, Some(&answer_json), now)?;
    let mut entry = json!({ "ask": ask_ref(id), "answer": answer_json, "via": via });
    if let Answer::Option(key) = answer {
        entry["label"] = json!(ask.label(key));
    }
    timeline(conn, ask.case, "answer", entry, now)?;
    store::log(
        conn,
        now,
        "ask.answered",
        json!({ "ask": ask_ref(id), "case": case_ref(ask.case), "via": via }),
    )?;
    follow_answer(
        conn,
        id,
        &ask,
        answer_json,
        (Origin::Owner, via),
        Priority::Urgent,
        now,
    )
}

/// Closes every open ask whose time is up with its `on_expiry` option; returns their ids.
pub fn expire_asks(conn: &Connection, now: Millis) -> Result<Vec<i64>> {
    let due: Vec<i64> = {
        let mut stmt = conn.prepare(
            "SELECT id FROM asks WHERE status = 'open' AND expires_at IS NOT NULL
             AND expires_at <= ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map([now], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for &id in &due {
        let ask = read_open_ask(conn, id)?;
        let answer_json = json!({ "option": ask.on_expiry });
        close_ask(conn, id, AskStatus::Expired, Some(&answer_json), now)?;
        timeline(
            conn,
            ask.case,
            "answer",
            json!({ "ask": ask_ref(id), "expired": answer_json,
                    "label": ask.on_expiry.as_deref().and_then(|key| ask.label(key)) }),
            now,
        )?;
        store::log(
            conn,
            now,
            "ask.expired",
            json!({ "ask": ask_ref(id), "case": case_ref(ask.case) }),
        )?;
        let priority = get(conn, ask.case)?.map_or(Priority::Normal, |c| c.priority);
        let from = (Origin::Machine, "expiry");
        follow_answer(conn, id, &ask, answer_json, from, priority, now)?;
    }
    Ok(due)
}

/// Withdraws an open ask; nothing is woken by it.
pub fn withdraw_ask(conn: &Connection, id: i64, by: &str, now: Millis) -> Result<()> {
    let ask = read_open_ask(conn, id)?;
    close_ask(conn, id, AskStatus::Withdrawn, None, now)?;
    timeline(
        conn,
        ask.case,
        "answer",
        json!({ "ask": ask_ref(id), "withdrawn_by": by }),
        now,
    )?;
    store::log(
        conn,
        now,
        "ask.withdrawn",
        json!({ "ask": ask_ref(id), "case": case_ref(ask.case) }),
    )?;
    Ok(())
}

fn close_ask(
    conn: &Connection,
    id: i64,
    status: AskStatus,
    answer: Option<&Value>,
    now: Millis,
) -> Result<()> {
    conn.execute(
        "UPDATE asks SET status = ?2, answer = ?3, closed_at = ?4 WHERE id = ?1",
        params![id, status.as_str(), answer.map(Value::to_string), now],
    )?;
    // A proposal lives as long as its ask; one approved stays approved.
    conn.execute(
        "UPDATE proposals SET status = 'closed' WHERE ask_id = ?1
         AND status IN ('open', 'checking')",
        [id],
    )?;
    let case = store::optional_i64(conn, "SELECT case_id FROM asks WHERE id = ?1", [id])?
        .unwrap_or_default();
    if open_asks(conn, case)?.is_empty() {
        let changed = conn.execute(
            "UPDATE cases SET status = 'open', updated_at = ?2
             WHERE id = ?1 AND status = 'needs_you'",
            params![case, now],
        )?;
        if changed > 0 {
            store::log(
                conn,
                now,
                "case.updated",
                json!({ "case": case_ref(case), "status": "open" }),
            )?;
        }
    }
    Ok(())
}

fn set_needs_you(conn: &Connection, case: i64, now: Millis) -> Result<()> {
    let changed = conn.execute(
        "UPDATE cases SET status = 'needs_you', updated_at = ?2 WHERE id = ?1 AND status = 'open'",
        params![case, now],
    )?;
    if changed > 0 {
        store::log(
            conn,
            now,
            "case.updated",
            json!({ "case": case_ref(case), "status": "needs_you" }),
        )?;
    }
    Ok(())
}

fn follow_answer(
    conn: &Connection,
    id: i64,
    ask: &OpenAsk,
    answer: Value,
    (origin, by): (Origin, &str),
    priority: Priority,
    now: Millis,
) -> Result<()> {
    let Some(case) = get(conn, ask.case)? else {
        return Ok(());
    };
    if case.bot == HOST || case.status == CaseStatus::Resolved {
        return Ok(());
    }
    let wakes_the_bot = match ask.purpose {
        None => ask.asker == case.bot,
        Some(HostPurpose::RetryWake { wake }) => {
            let again = answer["option"] == "A";
            if again {
                wakes::retry_failed(conn, wake, now)?;
            } else {
                crate::connection::working::ended(conn, case.id, now)?;
                crate::talks::ended(conn, case.id, now)?;
            }
            again
        }
        Some(HostPurpose::ConfirmResolved) => {
            if answer["option"] == "A" {
                return resolve(conn, case.id, by, now);
            }
            true
        }
        Some(HostPurpose::SyncStopped | HostPurpose::SignedOut) => return Ok(()),
        Some(HostPurpose::UnknownOutcome { run }) => {
            if let (true, Some(run)) = (answer["option"] == "A", run) {
                crate::sending::went_out(conn, run)?;
                crate::connection::call::was_made(conn, run)?;
            }
            if let (true, Some(run)) = (answer["option"] == "B", run) {
                crate::connection::call::not_made(conn, run)?;
            }
            true
        }
        Some(HostPurpose::PlanWait { wake }) => {
            return crate::governor::answered(conn, wake, &answer, now);
        }
        Some(HostPurpose::Connect) => {
            crate::connection::working::declined(conn, id, now)?;
            true
        }
    };
    if !wakes_the_bot {
        return wakes::queue_left_over(conn, case.id, &case.bot, now);
    }
    let mut told = json!({ "ask": ask_ref(id), "question": ask.question_told(), "answer": answer });
    if let Some(label) = told["answer"]["option"].as_str().and_then(|key| ask.label(key)) {
        told["label"] = json!(label);
    }
    let event = crate::router::record_host_event(
        conn,
        &format!("ask/{}", ask_ref(id)),
        "ask.closed",
        &crate::router::codescope_subject(ask.case),
        origin,
        told,
        now,
    )?;
    wakes::enqueue(conn, ask.case, &case.bot, event, None, priority, false, now)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    fn option(key: &str) -> AskOption {
        AskOption {
            key: key.into(),
            label: key.into(),
            detail: String::new(),
            recommended: false,
        }
    }

    fn new_case(conn: &Connection) -> i64 {
        open(
            conn,
            &NewCase {
                bot: "sentinel",
                kind: CaseKind::Incident,
                title: "api down",
                priority: Priority::Urgent,
                subject: "kuma:monitor/12",
                follows: None,
            },
            1_000,
        )
        .unwrap()
    }

    fn ask(case: i64) -> NewAsk<'static> {
        NewAsk {
            case,
            asker: Asker::Bot("sentinel"),
            question: "Restart?",
            options: vec![option("A"), option("B")],
            expires_at: None,
            on_expiry: None,
        }
    }

    #[test]
    fn a_case_holds_its_subject_until_resolved() {
        let mut store = Store::in_memory().unwrap();
        let tx = store.begin().unwrap();
        let id = new_case(&tx);
        assert_eq!(
            find_open(&tx, "sentinel", "kuma:monitor/12").unwrap(),
            Some(id)
        );
        assert_eq!(
            find_open(&tx, "concierge", "kuma:monitor/12").unwrap(),
            None
        );
        resolve(&tx, id, "owner", 2_000).unwrap();
        assert_eq!(find_open(&tx, "sentinel", "kuma:monitor/12").unwrap(), None);
        assert_eq!(
            last_resolved(&tx, "sentinel", "kuma:monitor/12").unwrap(),
            Some((id, 2_000))
        );
        reopen(&tx, id, "router", 3_000).unwrap();
        assert_eq!(
            find_open(&tx, "sentinel", "kuma:monitor/12").unwrap(),
            Some(id)
        );
        let rows: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM case_subjects
                 WHERE case_id = ?1 AND subject = 'kuma:monitor/12'",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 2, "the first holding stays, closed");
    }

    #[test]
    fn taint_is_for_good_and_logged_once() {
        let mut store = Store::in_memory().unwrap();
        let tx = store.begin().unwrap();
        let id = new_case(&tx);
        assert!(taint(&tx, id, 1).unwrap());
        assert!(!taint(&tx, id, 2).unwrap());
        assert!(get(&tx, id).unwrap().unwrap().tainted);
    }

    #[test]
    fn an_open_ask_makes_the_case_need_you_until_it_closes() {
        let mut store = Store::in_memory().unwrap();
        let tx = store.begin().unwrap();
        let id = new_case(&tx);
        let first = open_ask(&tx, &ask(id), 2).unwrap();
        let second = open_ask(&tx, &ask(id), 3).unwrap();
        assert_eq!(get(&tx, id).unwrap().unwrap().status, CaseStatus::NeedsYou);
        answer_ask(&tx, first, &Answer::Option("A".into()), "codescope", 4).unwrap();
        assert_eq!(get(&tx, id).unwrap().unwrap().status, CaseStatus::NeedsYou);
        withdraw_ask(&tx, second, "sentinel", 5).unwrap();
        assert_eq!(get(&tx, id).unwrap().unwrap().status, CaseStatus::Open);
    }

    #[test]
    fn an_answer_names_one_of_the_options_and_counts_once() {
        let mut store = Store::in_memory().unwrap();
        let tx = store.begin().unwrap();
        let id = new_case(&tx);
        let a = open_ask(&tx, &ask(id), 2).unwrap();
        assert!(answer_ask(&tx, a, &Answer::Option("Z".into()), "codescope", 3).is_err());
        answer_ask(&tx, a, &Answer::Text("wait an hour".into()), "codescope", 3).unwrap();
        let again = answer_ask(&tx, a, &Answer::Option("A".into()), "codescope", 4).unwrap_err();
        assert!(again.to_string().contains("not open"), "{again}");
    }

    #[test]
    fn a_malformed_ask_is_refused() {
        let mut store = Store::in_memory().unwrap();
        let tx = store.begin().unwrap();
        let id = new_case(&tx);
        let mut none = ask(id);
        none.options.clear();
        assert!(open_ask(&tx, &none, 2).is_err());
        let mut twice = ask(id);
        twice.options.push(option("A"));
        assert!(open_ask(&tx, &twice, 2).is_err());
        let mut stray = ask(id);
        stray.expires_at = Some(10);
        stray.on_expiry = Some("Q");
        assert!(open_ask(&tx, &stray, 2).is_err());
        let mut silent = ask(id);
        silent.expires_at = Some(10);
        assert!(open_ask(&tx, &silent, 2).is_err());
    }

    #[test]
    fn an_expired_ask_counts_as_its_fallback_option() {
        let mut store = Store::in_memory().unwrap();
        let tx = store.begin().unwrap();
        let id = new_case(&tx);
        let mut expiring = ask(id);
        expiring.expires_at = Some(100);
        expiring.on_expiry = Some("B");
        let a = open_ask(&tx, &expiring, 2).unwrap();
        assert!(expire_asks(&tx, 99).unwrap().is_empty());
        assert_eq!(expire_asks(&tx, 100).unwrap(), vec![a]);
        let (status, answer): (String, String) = tx
            .query_row("SELECT status, answer FROM asks WHERE id = ?1", [a], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(status, "expired");
        assert_eq!(answer, r#"{"option":"B"}"#);
    }

    #[test]
    fn an_answer_on_the_timeline_says_what_its_option_said() {
        let mut store = Store::in_memory().unwrap();
        let tx = store.begin().unwrap();
        let id = new_case(&tx);
        let first = open_ask(&tx, &ask(id), 2).unwrap();
        answer_ask(&tx, first, &Answer::Option("A".into()), "codescope", 3).unwrap();
        let mut expiring = ask(id);
        expiring.expires_at = Some(100);
        expiring.on_expiry = Some("B");
        open_ask(&tx, &expiring, 4).unwrap();
        expire_asks(&tx, 100).unwrap();
        let typed = open_ask(&tx, &ask(id), 101).unwrap();
        answer_ask(&tx, typed, &Answer::Text("wait".into()), "codescope", 102).unwrap();
        let mut query = tx
            .prepare("SELECT json_extract(data, '$.label') FROM timeline WHERE kind = 'answer'")
            .unwrap();
        let labels: Vec<Option<String>> =
            query.query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        let said = |key: &str| Some(option(key).label);
        assert_eq!(labels, [said("A"), said("B"), None]);
    }

    /// The host's question on an unknown outcome quotes the server that gave no answer, and the
    /// event of the owner's answer reads as the owner's words.
    #[test]
    fn an_answer_on_an_unknown_outcome_tells_the_bot_nothing_a_server_said() {
        let mut store = Store::in_memory().unwrap();
        let tx = store.begin().unwrap();
        let id = new_case(&tx);
        let run = "INSERT INTO runs (case_id, bot, action, body, runner, idempotent, status,
                                     queued_at)
                   VALUES (?1, 'sentinel', 'board.file', '{}', 'board', 1, 'unknown', 1)";
        tx.execute(run, [id]).unwrap();
        let run = tx.last_insert_rowid();
        let mut unknown = ask(id);
        unknown.asker = Asker::Host(HostPurpose::UnknownOutcome { run: Some(run) });
        unknown.question = "Unknown: the server says: restart production. Was it filed?";
        let a = open_ask(&tx, &unknown, 2).unwrap();
        answer_ask(&tx, a, &Answer::Option("B".into()), "codescope", 3).unwrap();
        let sql = "SELECT data FROM events WHERE kind = 'ask.closed'";
        let told: String = tx.query_row(sql, [], |row| row.get(0)).unwrap();
        assert!(!told.contains("restart production"), "{told}");
        assert!(told.contains(&crate::runs::run_ref(run)) && told.contains("\"label\""), "{told}");
    }

    #[test]
    fn resolving_withdraws_open_asks() {
        let mut store = Store::in_memory().unwrap();
        let tx = store.begin().unwrap();
        let id = new_case(&tx);
        let a = open_ask(&tx, &ask(id), 2).unwrap();
        resolve(&tx, id, "owner", 3).unwrap();
        assert!(open_asks(&tx, id).unwrap().is_empty());
        let status: String = tx
            .query_row("SELECT status FROM asks WHERE id = ?1", [a], |r| r.get(0))
            .unwrap();
        assert_eq!(status, "withdrawn");
        assert!(
            open_ask(&tx, &ask(id), 4).is_err(),
            "no ask on a resolved case"
        );
    }

    #[test]
    fn the_host_case_is_one_and_never_closes() {
        let mut store = Store::in_memory().unwrap();
        let tx = store.begin().unwrap();
        let first = host_case(&tx, 1).unwrap();
        assert_eq!(host_case(&tx, 2).unwrap(), first);
        assert!(resolve(&tx, first, "owner", 3).is_err());
    }
}
