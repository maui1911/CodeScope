//! Bots that ask each other something. A bot puts a question to another one with `ask_bot`; that
//! one gets it on a case of its own, with its own rights, and what it answers with `answer_bot`
//! comes back as an event on the case the question came from. The host carries the words and no
//! rights: outside text stays outside text on the other side, and whoever wrote on the asking
//! case counts as outside on the answering one too. See `docs/bots/README.md` §5.8 and
//! `docs/bots/security.md` §2, R2.

use std::collections::BTreeSet;

use anyhow::Result;
use codescope_bots_proto::{CaseKind, CaseStatus, Priority};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::cases::{self, Case, NewCase};
use crate::config::{Bot, HOST, Repo};
use crate::origin::Origin;
use crate::reads::clip;
use crate::router;
use crate::store::{self, case_ref};
use crate::time::{DAY, Millis, rfc3339};
use crate::tools::Caller;
use crate::wakes;
use crate::written;

/// The host tool a bot asks another one with.
pub const ASK: &str = "ask_bot";
/// The host tool a bot answers with.
pub const ANSWER: &str = "answer_bot";

/// The kind of the event a question is.
pub const QUESTION: &str = "bot.question";
/// The kind of the event an answer is.
pub const ANSWERED: &str = "bot.answer";
/// The kind of the event that says no answer comes.
pub const UNANSWERED: &str = "bot.no-answer";

const TEXT_MAX: usize = 12_000;
/// The most messages two bots send each other about one case in a day: a misunderstanding between
/// them must not use up the plan.
const A_DAY: i64 = 20;

/// What one case has another bot find out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Talk {
    /// Row id.
    pub id: i64,
    /// The case the question came from.
    pub asking: i64,
    /// The bot that asks.
    pub asker: String,
    /// The case the other bot answers on.
    pub answering: i64,
    /// That bot.
    pub bot: String,
    /// Whether a question still waits for its answer.
    pub open: bool,
    /// How pressing the last question was.
    pub priority: Priority,
}

const COLUMNS: &str = "id, asking, asker, answering, bot, open, priority";

type Raw = (Talk, String);

fn raw(row: &Row) -> rusqlite::Result<Raw> {
    let talk = Talk {
        id: row.get(0)?,
        asking: row.get(1)?,
        asker: row.get(2)?,
        answering: row.get(3)?,
        bot: row.get(4)?,
        open: row.get(5)?,
        priority: Priority::Normal,
    };
    Ok((talk, row.get(6)?))
}

fn read((talk, priority): Raw) -> Result<Talk> {
    Ok(Talk { priority: store::decode(&priority, Priority::parse, "priority")?, ..talk })
}

/// The talk that bot's case `case` answers in; `None` for any other case.
pub fn of_case(conn: &Connection, case: i64) -> Result<Option<Talk>> {
    let sql = format!("SELECT {COLUMNS} FROM talks WHERE answering = ?1");
    conn.query_row(&sql, [case], raw).optional()?.map(read).transpose()
}

fn asked_from(conn: &Connection, case: i64) -> Result<Vec<Talk>> {
    let mut stmt =
        conn.prepare(&format!("SELECT {COLUMNS} FROM talks WHERE asking = ?1 ORDER BY id"))?;
    let rows = stmt.query_map([case], raw)?.collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter().map(read).collect()
}

/// The bots `bot` may put a question to: those its `reach.bots` names, that are there and have a
/// soul.
pub fn may_ask<'a>(repo: &'a Repo, bot: &Bot) -> Vec<&'a Bot> {
    let named = bot.config.reach.bots.iter().filter_map(|id| repo.bots.get(id));
    named.filter(|other| other.soul).collect()
}

/// `ask_bot` as MCP lists it.
pub fn ask_tool() -> Value {
    json!({
        "name": ASK,
        "description": "Ask another bot of your owner's something you need for this case: what \
            it knows, what it can look up, or something in its line of work, such as filing a \
            bug. Only the bots your instructions name. It has not seen this case, so give it all \
            it needs. It works with its own rights, and its answer wakes you again on this case; \
            go on with what else there is, or end the wake with NO_REPLY. Another question to the \
            same bot from this case goes on where the last one left off.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "bot": { "type": "string", "description": "The bot's id, from your \
                                                           instructions." },
                "question": { "type": "string", "maxLength": TEXT_MAX,
                              "description": "What you want to know or have done, with what it \
                                  needs to know for it. Name nobody when that is not needed." }
            },
            "required": ["bot", "question"],
            "additionalProperties": false
        }
    })
}

/// `answer_bot` as MCP lists it.
pub fn answer_tool() -> Value {
    json!({
        "name": ANSWER,
        "description": "Answer the bot that put a question to you on this case. It wakes with \
            your text. Ask back in the same way when you need to know more. You may answer again \
            when there is news, such as an issue that closed. Only on a case another bot opened \
            with a question.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "text": { "type": "string", "maxLength": TEXT_MAX,
                          "description": "Your answer. It may pass it on, so say what is not \
                              for outsiders." }
            },
            "required": ["text"],
            "additionalProperties": false
        }
    })
}

/// What a bot gives [`ASK`].
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Asked {
    bot: String,
    question: String,
}

/// What a bot gives [`ANSWER`].
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    text: String,
}

type Said = std::result::Result<String, String>;

/// Puts `asked` to the bot it names, on the case that bot has for the caller's `case`. `Err` says
/// why not, for the bot.
pub fn ask(
    conn: &Connection,
    repo: &Repo,
    caller: Caller,
    case: &Case,
    asked: &Asked,
    now: Millis,
) -> Result<Said> {
    if let Err(why) = written::message(&asked.question, "The question", TEXT_MAX) {
        return Ok(Err(why));
    }
    let Some(me) = repo.bots.get(caller.bot) else {
        return Ok(Err(format!("{} is not in the bots repo any more", caller.bot)));
    };
    let all = may_ask(repo, me);
    let Some(other) = all.iter().find(|bot| bot.id == asked.bot) else {
        let all: Vec<&str> = all.iter().map(|bot| bot.id.as_str()).collect();
        let all = if all.is_empty() { "none".to_string() } else { all.join(", ") };
        return Ok(Err(format!(
            "{:?} is no bot you may ask; those are: {all}. Your owner gives you that right, which \
             you ask for with propose_self, under bots",
            clip(&asked.bot, 40)
        )));
    };
    if askers(conn, case.id)?.contains(&other.id) {
        return Ok(Err(format!(
            "What you work on here comes from {} itself, so it waits for you. Answer with \
             {ANSWER}; say there what you miss",
            other.id
        )));
    }
    let earlier = asked_from(conn, case.id)?.into_iter().find(|talk| talk.bot == other.id);
    if let Some(talk) = &earlier
        && let Some(why) = too_many(conn, talk, now)?
    {
        return Ok(Err(why));
    }
    let priority: String = conn.query_row(
        "SELECT priority FROM wakes WHERE id = ?1",
        [caller.wake],
        |row| row.get(0),
    )?;
    let priority = store::decode(&priority, Priority::parse, "priority")?;
    let talk = match earlier {
        Some(talk) => {
            cases::reopen(conn, talk.answering, caller.bot, now)?;
            cases::raise_priority(conn, talk.answering, priority, now)?;
            Talk { priority, ..talk }
        }
        None => begin(conn, caller.bot, case, other, &asked.question, priority, now)?,
    };
    conn.execute(
        "UPDATE talks SET open = 1, priority = ?2 WHERE id = ?1",
        params![talk.id, priority.as_str()],
    )?;
    if case.tainted {
        cases::taint(conn, talk.answering, now)?;
    }
    send(conn, &talk, Sent::Question(&asked.question), now)?;
    let paused = if wakes::is_paused(conn, &other.id)? {
        " Your owner has it paused now, so it answers once they let it go on."
    } else {
        ""
    };
    Ok(Ok(format!(
        "Asked {}.{paused} Its answer wakes you here. You need not wait for it: go on with what \
         else there is, or end with NO_REPLY.",
        other.config.name
    )))
}

/// The first question of `case` to `other`: the case it answers on, and the talk itself.
fn begin(
    conn: &Connection,
    asker: &str,
    case: &Case,
    other: &Bot,
    question: &str,
    priority: Priority,
    now: Millis,
) -> Result<Talk> {
    let id: i64 =
        conn.query_row("SELECT coalesce(max(id), 0) + 1 FROM talks", [], |row| row.get(0))?;
    let title = question.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default();
    let answering = cases::open(
        conn,
        &NewCase {
            bot: &other.id,
            kind: CaseKind::Chat,
            title: &clip(title, 100),
            priority,
            subject: &subject(id),
            follows: None,
        },
        now,
    )?;
    conn.execute(
        "INSERT INTO talks (id, asking, asker, answering, bot, open, priority)
         VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6)",
        params![id, case.id, asker, answering, other.id, priority.as_str()],
    )?;
    Ok(Talk {
        id,
        asking: case.id,
        asker: asker.to_string(),
        answering,
        bot: other.id.clone(),
        open: true,
        priority,
    })
}

/// No connector may call itself `host`, so no event from outside can have this subject.
fn subject(talk: i64) -> String {
    format!("{HOST}:talk/{talk}")
}

/// The bots whose questions led to `case`, the last first.
fn askers(conn: &Connection, case: i64) -> Result<BTreeSet<String>> {
    let mut stmt = conn.prepare(
        "WITH RECURSIVE up (asking, asker) AS (
             SELECT asking, asker FROM talks WHERE answering = ?1
             UNION SELECT t.asking, t.asker FROM talks t JOIN up ON t.answering = up.asking)
         SELECT asker FROM up",
    )?;
    let rows = stmt.query_map([case], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn too_many(conn: &Connection, talk: &Talk, now: Millis) -> Result<Option<String>> {
    let sql = "SELECT count(*) FROM events WHERE connector = ?1 AND subject = ?2
               AND received_at > ?3";
    let sent: i64 =
        conn.query_row(sql, params![HOST, subject(talk.id), now - DAY], |row| row.get(0))?;
    Ok((sent >= A_DAY).then(|| {
        format!(
            "{} and {} sent each other {sent} messages about this in a day, which is the most. \
             Tell your owner where it stands",
            talk.asker, talk.bot
        )
    }))
}

/// Sends `answer` to the bot that asked. `Err` says why not, for the bot.
pub fn answer(
    conn: &Connection,
    caller: Caller,
    answer: &Answer,
    now: Millis,
) -> Result<Said> {
    if let Err(why) = written::message(&answer.text, "The answer", TEXT_MAX) {
        return Ok(Err(why));
    }
    let Some(talk) = of_case(conn, caller.case)? else {
        return Ok(Err("No bot put a question to you on this case; write to your owner with \
                       reply"
            .into()));
    };
    if let Some(why) = too_many(conn, &talk, now)? {
        return Ok(Err(why));
    }
    let wakes = give(conn, &talk, Sent::Answer(&answer.text), now)?;
    Ok(Ok(if wakes {
        format!("Sent to {}, which wakes with it.", talk.asker)
    } else {
        format!(
            "Kept on the case of {}, which your owner closed: it does not wake for it.",
            talk.asker
        )
    }))
}

/// A message between two bots.
#[derive(Clone, Copy)]
enum Sent<'a> {
    Question(&'a str),
    Answer(&'a str),
    /// Why no answer comes, in the host's words.
    Nothing(&'a str),
}

/// Gives the asking bot its answer, or why there is none. Its case opens again for an answer,
/// unless the owner closed that one. Says whether the bot wakes.
fn give(conn: &Connection, talk: &Talk, sent: Sent, now: Millis) -> Result<bool> {
    // A question that came in while the bot worked on this answer still waits for its own, as
    // long as the bot has its case.
    conn.execute(
        "UPDATE talks SET open = ?2 AND EXISTS (
             SELECT 1 FROM case_events ce JOIN events e ON e.id = ce.event_id
                 JOIN cases c ON c.id = ce.case_id
             WHERE ce.case_id = talks.answering AND ce.wake_id IS NULL
                 AND e.connector = 'host' AND e.kind = ?3 AND c.status != 'resolved')
         WHERE id = ?1",
        params![talk.id, matches!(sent, Sent::Answer(_)), QUESTION],
    )?;
    let (Some(asking), Some(answering)) =
        (cases::get(conn, talk.asking)?, cases::get(conn, talk.answering)?)
    else {
        return Ok(false);
    };
    if answering.tainted {
        cases::taint(conn, talk.asking, now)?;
    }
    if asking.status == CaseStatus::Resolved {
        if matches!(sent, Sent::Nothing(_)) || closed_by_owner(conn, talk.asking)? {
            note(conn, talk, sent, now)?;
            return Ok(false);
        }
        cases::reopen(conn, talk.asking, &talk.bot, now)?;
    }
    send(conn, talk, sent, now)?;
    Ok(true)
}

/// Whether the owner closed `case` themselves, the last time it closed.
fn closed_by_owner(conn: &Connection, case: i64) -> Result<bool> {
    let by: Option<String> = conn
        .query_row(
            "SELECT json_extract(data, '$.by') FROM timeline
             WHERE case_id = ?1 AND kind = 'status' AND json_extract(data, '$.status') = 'resolved'
             ORDER BY id DESC LIMIT 1",
            [case],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    Ok(by.is_some_and(|by| is_owner(&by)))
}

/// Whether `by`, who closed a case, is a device of the owner's.
fn is_owner(by: &str) -> bool {
    ["codescope:", "phone:"].iter().any(|kind| by.starts_with(kind))
}

/// Puts the message on both cases and wakes the bot it is for.
fn send(conn: &Connection, talk: &Talk, sent: Sent, now: Millis) -> Result<()> {
    let (kind, from, to, on, origin, text) = match sent {
        Sent::Question(text) => {
            (QUESTION, &talk.asker, &talk.bot, talk.answering, Origin::Bot, text)
        }
        Sent::Answer(text) => (ANSWERED, &talk.bot, &talk.asker, talk.asking, Origin::Bot, text),
        Sent::Nothing(why) => {
            (UNANSWERED, &talk.bot, &talk.asker, talk.asking, Origin::Machine, why)
        }
    };
    let subject = subject(talk.id);
    let sent_before: i64 = conn.query_row(
        "SELECT count(*) FROM events WHERE connector = ?1 AND subject = ?2",
        params![HOST, subject],
        |row| row.get(0),
    )?;
    let event = codescope_bots_proto::Event {
        id: format!("talk/{}/{}", talk.id, sent_before + 1),
        connector: HOST.to_string(),
        kind: kind.to_string(),
        subject,
        actor: Some(json!({ "bot": from })),
        to: Some(to.clone()),
        occurred_at: rfc3339(now),
        title: String::new(),
        body: text.to_string(),
        data: json!({}),
    };
    note(conn, talk, sent, now)?;
    if let Some(id) = router::insert_event(conn, &event, origin, now)? {
        wakes::enqueue(conn, on, to, id, None, talk.priority, false, now)?;
    }
    Ok(())
}

/// The message on the timeline of both cases, each of which names the other.
fn note(conn: &Connection, talk: &Talk, sent: Sent, now: Millis) -> Result<()> {
    let (what, from, to, text) = match sent {
        Sent::Question(text) => ("question", &talk.asker, &talk.bot, text),
        Sent::Answer(text) => ("answer", &talk.bot, &talk.asker, text),
        Sent::Nothing(why) => ("none", &talk.bot, &talk.asker, why),
    };
    for (case, other) in [(talk.asking, talk.answering), (talk.answering, talk.asking)] {
        let entry = json!({ "what": what, "from": from, "to": to, "text": text,
                            "other": case_ref(other) });
        cases::timeline(conn, case, "talk", entry, now)?;
    }
    Ok(())
}

/// Wake `wake` on `case` finished with `last` as its last message. When it had a question of
/// another bot's and did not answer it with the tool, that message is the answer. Says whether it
/// was: it then goes to that bot, and not to the owner.
pub fn last_words(
    conn: &Connection,
    wake: i64,
    case: i64,
    last: &str,
    now: Millis,
) -> Result<bool> {
    let Some(talk) = of_case(conn, case)?.filter(|talk| talk.open) else {
        return Ok(false);
    };
    // Where the owner wrote too, the last message is as likely for them.
    let (asked, owner): (bool, bool) = conn.query_row(
        "SELECT coalesce(max(e.connector = 'host' AND e.kind = ?2), 0),
                coalesce(max(e.origin = 'owner'), 0)
         FROM case_events ce JOIN events e ON e.id = ce.event_id WHERE ce.wake_id = ?1",
        params![wake, QUESTION],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    // More may come first: what it put to the owner, or an action that has yet to run.
    if !asked || owner || is_busy(conn, case)? || too_many(conn, &talk, now)?.is_some() {
        return Ok(false);
    }
    give(conn, &talk, Sent::Answer(&clip(last, TEXT_MAX)), now)?;
    Ok(true)
}

/// A wake on `case` ended for good. When the case answers another bot and nothing is left to wait
/// for, the host closes it; a question that is still open then gets no answer, and who asked
/// hears that. It stays open while it follows an issue, for the news of its close. While another
/// wake runs on it nothing is settled: the end of that one asks again.
pub fn ended(conn: &Connection, case: i64, now: Millis) -> Result<()> {
    let Some(talk) = of_case(conn, case)? else { return Ok(()) };
    let running = "SELECT 1 FROM wakes WHERE case_id = ?1 AND status = 'running'";
    if is_busy(conn, case)? || store::optional_i64(conn, running, [case])?.is_some() {
        return Ok(());
    }
    if talk.open {
        let why = format!("{} is done with it and gave no answer.", talk.bot);
        give(conn, &talk, Sent::Nothing(&why), now)?;
    }
    if follows_an_issue(conn, case)? {
        return Ok(());
    }
    cases::resolve(conn, case, HOST, now)
}

/// The owner dropped a wake on `case` before it started. When the case answers another bot, what
/// the wake was to read wakes nobody any more, and that bot hears that no answer comes. As on any
/// case, a next wake still reads it: with a next question, it is what was asked before.
pub fn dropped(conn: &Connection, case: i64, now: Millis) -> Result<()> {
    if of_case(conn, case)?.is_none() {
        return Ok(());
    }
    let sql = "UPDATE case_events SET quiet = 1 WHERE case_id = ?1 AND wake_id IS NULL";
    conn.execute(sql, [case])?;
    ended(conn, case, now)
}

/// An issue that `case` followed is closed or gone, which may wake nobody.
pub fn unfollowed(conn: &Connection, case: i64, now: Millis) -> Result<()> {
    match cases::get(conn, case)? {
        Some(held) if held.status != CaseStatus::Resolved => ended(conn, case, now),
        _ => Ok(()),
    }
}

/// Whether something is still to come on `case` that will wake its bot.
fn is_busy(conn: &Connection, case: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM case_events WHERE case_id = ?1 AND wake_id IS NULL
                            AND quiet = 0)
             OR EXISTS (SELECT 1 FROM wakes WHERE case_id = ?1 AND status = 'queued')
             OR EXISTS (SELECT 1 FROM asks WHERE case_id = ?1 AND status = 'open')
             OR EXISTS (SELECT 1 FROM runs WHERE case_id = ?1
                            AND status IN ('queued', 'running'))
             OR EXISTS (SELECT 1 FROM verifies WHERE case_id = ?1 AND status = 'waiting')
             OR EXISTS (SELECT 1 FROM talks WHERE asking = ?1 AND open = 1)",
        [case],
        |row| row.get(0),
    )?)
}

fn follows_an_issue(conn: &Connection, case: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM case_subjects s JOIN followed f ON f.subject = s.subject
                        WHERE s.case_id = ?1 AND s.until IS NULL AND f.closed_at IS NULL)",
        [case],
        |row| row.get(0),
    )?)
}

/// `case` was closed by `by`. A question it still had to answer gets none, and what it asked
/// others itself stops when its owner closed it. Closed by the host or its bot, as a case is whose
/// customer had a first reply, it opens again for an answer.
pub fn closed(conn: &Connection, case: i64, by: &str, now: Millis) -> Result<()> {
    if let Some(talk) = of_case(conn, case)?.filter(|talk| talk.open) {
        let why = format!("The case {} had for it was closed.", talk.bot);
        give(conn, &talk, Sent::Nothing(&why), now)?;
    }
    if !is_owner(by) {
        return Ok(());
    }
    for talk in asked_from(conn, case)?.into_iter().filter(|talk| talk.open) {
        conn.execute("UPDATE talks SET open = 0 WHERE id = ?1", [talk.id])?;
        cases::resolve(conn, talk.answering, by, now)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
