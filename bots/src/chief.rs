//! What the bot can do that takes what the owner sends to no other, `default_bot` of `owner.json`:
//! see which bots there are, move a chat to the one it belongs with, and ask the owner to make a
//! new one. It does nothing in another bot's name. See `docs/bots/new-bot.md` §6.

use std::fmt::Write as _;

use anyhow::Result;
use codescope_bots_proto::{AskOption, CaseKind, Event};
use rusqlite::{Connection, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::actions::Effect;
use crate::cases::{self, Asker, Case, NewAsk};
use crate::character;
use crate::config::{Bot, HOST, Repo, Watch};
use crate::newborn;
use crate::origin::Origin;
use crate::proposals::{self, Draft};
use crate::reads::clip;
use crate::router;
use crate::store::{self, ask_ref, case_ref, wake_ref};
use crate::time::{DAY, Millis, rfc3339};
use crate::tools::Caller;
use crate::wakes;
use crate::written;

/// The host tool that lists the owner's bots.
pub const BOTS: &str = "bots";
/// The host tool that moves a chat to another bot.
pub const HAND_OVER: &str = "hand_over";
/// The host tool that asks the owner to make a bot.
pub const PROPOSE: &str = "propose_bot";
/// What such a proposal has as its action; no action of `actions.json` can be called that.
pub const ACTION: &str = "~bot";
/// The kind of the event that tells a bot it got a chat.
pub const HANDED: &str = "bot.handed";

/// How it works, for the instructions of the bot that has these tools.
pub const GUIDE: &str = include_str!("chief.md");
/// What its interview adds to any new bot's.
pub const INTERVIEW: &str = include_str!("chief-interview.md");

const YES: &str = "A";
const VALID: Millis = 30 * DAY;
const NOTE_MAX: usize = 4_000;
const SAID_MAX: usize = 4_000;
/// The most of the owner's messages that go along with a chat, the last ones.
const CARRIED: i64 = 10;
/// The most bots the list holds, and the most characters of a line about one.
const LISTED: usize = 50;
const LINE_MAX: usize = 600;
/// The most bytes of the list as JSON, well within what a tool's answer may hold.
const LIST_MAX: usize = 48_000;

type Said = std::result::Result<String, String>;

/// Whether `bot` takes what the owner sends to no other.
pub fn is(repo: &Repo, bot: &str) -> bool {
    repo.owner.default_bot.as_deref() == Some(bot)
}

/// The three tools as MCP lists them.
pub fn tools() -> [Value; 3] {
    [
        json!({
            "name": BOTS,
            "description": "List your owner's bots: what each is for, when it wakes, what it may \
                reach, and whether it works now. Only for the bot that takes what your owner \
                sends to no other. Changes nothing.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        }),
        json!({
            "name": HAND_OVER,
            "description": "Move this chat to another of your owner's bots, when it belongs \
                there. That bot gets what your owner wrote here and your note, and goes on with \
                them; the chat is no longer yours, and this ends the wake. Only for the bot that \
                takes what your owner sends to no other, and only a chat your owner started.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "bot": { "type": "string", "description": "Its id, from bots." },
                    "note": { "type": "string", "maxLength": NOTE_MAX,
                              "description": "What it should know: what your owner wants, what \
                                  you told them, and what is left. Your owner sees it too, so \
                                  write it in their language." }
                },
                "required": ["bot", "note"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": PROPOSE,
            "description": "Ask your owner to make a new bot, when none of theirs does what they \
                want. It then opens a chat of its own and finds out the rest there, so ask no \
                more here than you need for this. Only for the bot that takes what your owner \
                sends to no other, in a chat your owner started, before you ran a read command or \
                saw outside text in it. Asking ends the wake; the answer wakes you.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "maxLength": newborn::NAME_MAX,
                              "description": "What it is called: a short name of its own." },
                    "purpose": { "type": "string", "maxLength": character::PURPOSE_MAX,
                                 "description": "One line on what it is for, in your owner's \
                                     language." },
                    "said": { "type": "string", "maxLength": SAID_MAX,
                              "description": "What your owner told you about it, as they put it, \
                                  so that it does not ask that again. Add nothing they did not \
                                  say." }
                },
                "required": ["name", "purpose", "said"],
                "additionalProperties": false
            }
        }),
    ]
}

/// What a bot gives [`HAND_OVER`].
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Handing {
    bot: String,
    note: String,
}

/// What a bot gives [`PROPOSE`].
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wanted {
    name: String,
    purpose: String,
    said: String,
}

/// The bot that calls, when it may use these tools; `Err` says why not.
fn caller_of<'a>(repo: &'a Repo, caller: Caller) -> std::result::Result<&'a Bot, String> {
    match repo.bots.get(caller.bot) {
        None => Err(format!("{} is not in the bots repo any more", caller.bot)),
        Some(_) if !is(repo, caller.bot) => Err(
            "Only the bot that takes what your owner sends to no other has this tool, and that is \
             not you"
                .into(),
        ),
        Some(bot) => Ok(bot),
    }
}

/// The owner's other bots, for the one that calls.
pub fn list(conn: &Connection, repo: &Repo, caller: Caller) -> Result<Said> {
    if let Err(why) = caller_of(repo, caller) {
        return Ok(Err(why));
    }
    let others: Vec<&Bot> = repo.bots.values().filter(|bot| bot.id != caller.bot).collect();
    if others.is_empty() {
        return Ok(Ok("Your owner has no other bots yet.".into()));
    }
    let line = |text: &str| clip(&text.split_whitespace().collect::<Vec<_>>().join(" "), LINE_MAX);
    let (mut out, mut listed, mut bytes) = (String::new(), 0, 0);
    for bot in others.iter().take(LISTED) {
        let state = if newborn::is_held(conn, &bot.id)? {
            "is being removed"
        } else if !bot.soul {
            "not finished: your owner has yet to tell it what it is for, in its own chat"
        } else if wakes::is_paused(conn, &bot.id)? {
            "paused by your owner"
        } else if wakes::is_working(conn, &bot.id)? {
            "works now"
        } else {
            "idle"
        };
        let one = format!(
            "- {}: {}. {}\n  State: {state}\n  Wakes: {}\n  May reach: {}\n",
            bot.id,
            line(&bot.config.name),
            line(&bot.config.purpose),
            line(&or_none(bot.watches.iter().map(wakes_on))),
            line(&or_none(reaches(bot).into_iter()))
        );
        bytes += serde_json::to_string(&one)?.len();
        if bytes > LIST_MAX {
            break;
        }
        out.push_str(&one);
        listed += 1;
    }
    if others.len() > listed {
        writeln!(out, "- and {} more", others.len() - listed)?;
    }
    Ok(Ok(out))
}

fn or_none(all: impl Iterator<Item = String>) -> String {
    let all: Vec<String> = all.collect();
    if all.is_empty() { "only what your owner writes to it".into() } else { all.join("; ") }
}

fn wakes_on(watch: &Watch) -> String {
    let what = match (&watch.schedule, &watch.on) {
        (Some(schedule), _) => format!("at cron {} ({})", schedule.cron, schedule.tz),
        (None, Some(on)) => match &on.kind {
            Some(kind) => format!("on {kind} of {}", on.connector),
            None => format!("on any event of {}", on.connector),
        },
        (None, None) => watch.id.clone(),
    };
    if watch.paused { format!("{what}, paused") } else { what }
}

fn reaches(bot: &Bot) -> Vec<String> {
    let reach = &bot.config.reach;
    [
        ("reads", &reach.reads),
        ("servers", &reach.ssh),
        ("web", &reach.http),
        ("source code", &reach.code),
        ("actions", &bot.config.actions),
        ("may ask the bots", &reach.bots),
    ]
    .into_iter()
    .filter(|(_, names)| !names.is_empty())
    .map(|(what, names)| format!("{what} {}", names.join(", ")))
    .collect()
}

/// Moves the caller's `case` to the bot `asked` names: the case itself, with its timeline and
/// whether outside text reached it. `Err` says why not, for the bot.
pub fn hand_over(
    conn: &Connection,
    repo: &Repo,
    caller: Caller,
    case: &Case,
    asked: &Handing,
    now: Millis,
) -> Result<Said> {
    let me = match caller_of(repo, caller) {
        Ok(me) => me,
        Err(why) => return Ok(Err(why)),
    };
    if !me.soul {
        return Ok(Err(UNFINISHED.into()));
    }
    if let Err(why) = written::message(&asked.note, "The note", NOTE_MAX) {
        return Ok(Err(why));
    }
    let Some(to) = repo.bots.get(&asked.bot).filter(|bot| bot.id != caller.bot) else {
        return Ok(Err(format!(
            "{:?} is none of your owner's other bots; {BOTS} lists them",
            clip(&asked.bot, 40)
        )));
    };
    let name = &to.config.name;
    if newborn::is_held(conn, &to.id)? {
        return Ok(Err(format!("{name} is being removed")));
    }
    if !to.soul {
        return Ok(Err(format!(
            "{name} is not finished: it has yet to hear from your owner what it is for, in the \
             chat it has for that. Tell your owner to go on there"
        )));
    }
    if case.kind != CaseKind::Chat || !character::is_owners(conn, case.id)? {
        return Ok(Err("Only a chat your owner started moves to another bot".into()));
    }
    if wakes::is_attached(conn, caller.wake)? {
        return Ok(Err(
            "Your owner is on this chat in a terminal, which holds it here: ask them to leave it, \
             and to write that the chat may move"
                .into(),
        ));
    }
    if let Some(why) = unsettled(conn, case.id)? {
        return Ok(Err(why.into()));
    }

    let priority = wakes::priority_of(conn, caller.wake)?;
    conn.execute(
        "UPDATE cases SET bot = ?2, updated_at = ?3 WHERE id = ?1",
        params![case.id, to.id, now],
    )?;
    cases::timeline(
        conn,
        case.id,
        "hand_over",
        json!({ "from": caller.bot, "to": to.id, "note": asked.note,
                "wake": wake_ref(caller.wake) }),
        now,
    )?;
    wakes::move_waiting(conn, case.id, caller.bot, &to.id, now)?;
    for event in owner_said(conn, case.id, caller.bot)? {
        wakes::enqueue(conn, case.id, &to.id, event, None, priority, false, now)?;
    }
    let event = Event {
        id: format!("handed/{}/{}", case_ref(case.id), wake_ref(caller.wake)),
        connector: HOST.to_string(),
        kind: HANDED.to_string(),
        subject: router::codescope_subject(case.id),
        actor: Some(json!({ "bot": caller.bot })),
        to: Some(to.id.clone()),
        occurred_at: rfc3339(now),
        title: String::new(),
        body: asked.note.clone(),
        data: json!({}),
    };
    if let Some(id) = router::insert_event(conn, &event, Origin::Bot, now)? {
        wakes::enqueue(conn, case.id, &to.id, id, None, priority, false, now)?;
    }
    store::log(
        conn,
        now,
        "case.updated",
        json!({ "case": case_ref(case.id), "bot": to.id, "from": caller.bot }),
    )?;
    let paused = if wakes::is_paused(conn, &to.id)? {
        " Your owner has it paused now, so it goes on once they let it."
    } else {
        ""
    };
    Ok(Ok(format!("{name} has this chat now.{paused} It is no longer yours: stop here.")))
}

const UNFINISHED: &str = "Your owner has yet to say who you are. Finish that first, with \
                          propose_self";

/// What on `case` would come back to the bot that gives it away, for the bot.
fn unsettled(conn: &Connection, case: i64) -> Result<Option<&'static str>> {
    for (sql, why) in [
        (
            "SELECT 1 FROM asks WHERE case_id = ?1 AND status = 'open' LIMIT 1",
            "An ask on this chat still waits for your owner: withdraw it first",
        ),
        (
            "SELECT 1 FROM runs WHERE case_id = ?1 AND status IN ('queued', 'running')
             UNION ALL SELECT 1 FROM verifies WHERE case_id = ?1 AND status = 'waiting' LIMIT 1",
            "An action on this chat is still being carried out: wait for what comes of it",
        ),
        (
            "SELECT 1 FROM talks WHERE asking = ?1 LIMIT 1",
            "You asked another bot something on this chat, and what it answers comes to you. Pass \
             the answer on yourself, or have your owner write to the other bot",
        ),
        (
            "SELECT 1 FROM workings WHERE chat = ?1 AND status IN ('working', 'asked') LIMIT 1",
            "A service is still being connected for this chat: wait for what comes of it",
        ),
    ] {
        if store::optional_i64(conn, sql, [case])?.is_some() {
            return Ok(Some(why));
        }
    }
    Ok(None)
}

/// The last messages of the owner that `bot` had on `case`, oldest first.
fn owner_said(conn: &Connection, case: i64, bot: &str) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare(
        "SELECT e.id FROM case_events ce JOIN events e ON e.id = ce.event_id
         WHERE ce.case_id = ?1 AND ce.bot = ?2 AND e.origin = 'owner' AND e.connector != 'host'
         ORDER BY e.id DESC LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![case, bot, CARRIED], |row| row.get(0))?;
    let mut all = rows.collect::<rusqlite::Result<Vec<i64>>>()?;
    all.reverse();
    Ok(all)
}

/// Asks the owner, on the caller's `case`, to make the bot `wanted`. `Err` says why not, for the
/// bot.
pub fn propose(
    conn: &Connection,
    repo: &Repo,
    caller: Caller,
    case: &Case,
    wanted: &Wanted,
    now: Millis,
) -> Result<Said> {
    match caller_of(repo, caller) {
        Ok(me) if !me.soul => return Ok(Err(UNFINISHED.into())),
        Ok(_) => {}
        Err(why) => return Ok(Err(why)),
    }
    if let Some(why) = character::not_clean(conn, case)? {
        return Ok(Err(format!(
            "A new bot is proposed only in a chat your owner started that holds nothing from \
             outside, and {why}. Ask your owner to start a new chat about it"
        )));
    }
    let name = match newborn::name(&wanted.name) {
        Ok(name) => name,
        Err(why) => return Ok(Err(why)),
    };
    let purpose = wanted.purpose.trim();
    let said = wanted.said.trim();
    if let Err(why) = written::line(purpose, "The purpose", character::PURPOSE_MAX)
        .and_then(|()| written::message(said, "What your owner said", SAID_MAX))
    {
        return Ok(Err(why));
    }
    if let Some(has) = repo.bots.values().find(|bot| newborn::same_name(&bot.config.name, &name)) {
        return Ok(Err(format!(
            "There is a bot called {} already: {}. Hand this chat to it when it fits, or take \
             another name",
            has.config.name, has.id
        )));
    }
    if let Some(open) = cases::open_asks(conn, case.id)?.first() {
        return Ok(Err(format!(
            "The ask {} on this case is still open; withdraw it first, or wait for the answer",
            ask_ref(*open)
        )));
    }
    let body = json!({
        "option": YES, "action": ACTION, "effect": Effect::Change, "by": caller.bot,
        "name": name, "purpose": purpose, "said": said, "valid_until": rfc3339(now + VALID),
    });
    let option = |key: &str, label: &str| AskOption {
        key: key.into(),
        label: label.into(),
        detail: String::new(),
        recommended: false,
    };
    let ask = cases::open_ask(
        conn,
        &NewAsk {
            case: case.id,
            asker: Asker::Bot(caller.bot),
            question: &format!("{name}: {purpose}"),
            options: vec![option(YES, "Make it"), option("B", "Not yet")],
            expires_at: None,
            on_expiry: None,
        },
        now,
    )?;
    let draft = Draft {
        hash: proposals::hash(&body),
        body,
        effect: Effect::Change,
        valid_until: now + VALID,
    };
    proposals::insert(conn, ask, ACTION, &draft, now)?;
    Ok(Ok(format!(
        "Asked the owner as {}. Asking ends the wake: stop here. Once they agree, {name} speaks to \
         them in a chat of its own.",
        ask_ref(ask)
    )))
}

/// What the new bot of the approved proposal `body` hears when it wakes for the first time.
pub fn told(repo: &Repo, body: &Value) -> String {
    let text = |key: &str| body[key].as_str().unwrap_or_default();
    let by = repo.bots.get(text("by")).map_or(text("by"), |bot| bot.config.name.as_str());
    format!(
        "{by}, another of your owner's bots, proposed you, and your owner approved these words.\n\
         What you are for: {}\nWhat your owner said about it:\n{}",
        text("purpose"),
        text("said")
    )
}

#[cfg(test)]
mod tests;
