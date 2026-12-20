//! From event to case: who sent it, which bots it is for, which case takes it, and whether it
//! wakes the bot. See `docs/bots/README.md` §5.1.

use std::sync::LazyLock;

use anyhow::{Result, bail};
use codescope_bots_proto::{CaseKind, Event, Priority};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

use crate::cases::{self, NewCase};
use crate::config::{CaseMode, Repo, Watch};
use crate::origin::{self, Origin};
use crate::store::{self, case_ref};
use crate::time::{DAY, Millis};
use crate::wakes;

/// The connector name of events the host makes itself.
pub(crate) const HOST_CONNECTOR: &str = "host";

/// What became of an event.
#[derive(Debug, Clone, PartialEq)]
pub enum Routed {
    /// The connector delivered it before; nothing changed.
    Duplicate,
    /// No bot took it; it is on the host case.
    Unmatched {
        /// The stored event.
        event: i64,
        /// The host case it was put on.
        case: i64,
    },
    /// One or more bots took it.
    Delivered {
        /// The stored event.
        event: i64,
        /// What each bot did with it.
        deliveries: Vec<Delivery>,
    },
}

/// What one bot did with an event.
#[derive(Debug, Clone, PartialEq)]
pub struct Delivery {
    /// The bot.
    pub bot: String,
    /// What happened to its case.
    pub how: How,
    /// The case that took the event; `None` when it was dropped.
    pub case: Option<i64>,
    /// The wake queued for it; `None` when dropped or held by an open ask.
    pub wake: Option<i64>,
}

/// How an event found its case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum How {
    /// A new case.
    Opened,
    /// A case of the subject resolved within the watch's `reopen_within`.
    Reopened,
    /// The open case of the subject.
    Joined,
    /// An `attach` watch with no open case: the event is logged and goes no further.
    Dropped,
}

struct Target<'a> {
    bot: &'a str,
    watch: Option<&'a Watch>,
    /// The one case it is for; every open case of the bot that has the subject when absent.
    only: Option<i64>,
}

/// Stores an event and routes it. `identity` is the kind of identity its connector reports
/// (`None` for a connector without people). Refuses a subject that is not the connector's own.
pub fn route(
    conn: &Connection,
    repo: &Repo,
    event: &Event,
    identity: Option<&str>,
    now: Millis,
) -> Result<Routed> {
    let own = event
        .subject
        .strip_prefix(&event.connector)
        .and_then(|s| s.strip_prefix(':'));
    if event.connector.is_empty() || own.is_none_or(str::is_empty) {
        bail!(
            "subject {:?} does not belong to connector {:?}",
            event.subject,
            event.connector
        );
    }
    if event.connector == HOST_CONNECTOR {
        bail!("no connector may call itself {HOST_CONNECTOR:?}");
    }
    let origin = origin::resolve(&repo.owner, identity, event.actor.as_ref());
    let Some(id) = insert_event(conn, event, origin, now)? else {
        return Ok(Routed::Duplicate);
    };
    let targets = targets(conn, repo, event, origin)?;
    if targets.is_empty() {
        let case = cases::host_case(conn, now)?;
        cases::timeline(
            conn,
            case,
            "event",
            timeline_entry(id, event, origin, true),
            now,
        )?;
        return Ok(Routed::Unmatched { event: id, case });
    }
    let mut deliveries = Vec::new();
    let followers = cases::followers(conn, &event.subject)?;
    for target in targets {
        if let Some(case) = target.only {
            deliveries.push(deliver(conn, repo, id, event, origin, &target, Some(case), now)?);
            continue;
        }
        let mut open = followers.iter().filter(|(bot, _)| bot == target.bot).peekable();
        if open.peek().is_none() {
            deliveries.push(deliver(conn, repo, id, event, origin, &target, None, now)?);
        }
        for (_, case) in open {
            deliveries.push(deliver(conn, repo, id, event, origin, &target, Some(*case), now)?);
        }
    }
    Ok(Routed::Delivered {
        event: id,
        deliveries,
    })
}

fn targets<'a>(
    conn: &Connection,
    repo: &'a Repo,
    event: &Event,
    origin: Origin,
) -> Result<Vec<Target<'a>>> {
    let bot = |name: &str| {
        repo.bots
            .get_key_value(name)
            .map(|(bot, _)| Target { bot, watch: None, only: None })
    };
    if origin == Origin::Owner {
        if let Some(to) = event.to.as_deref() {
            return Ok(bot(to).into_iter().collect());
        }
        let mut followers: Vec<String> =
            cases::followers(conn, &event.subject)?.into_iter().map(|(bot, _)| bot).collect();
        if !followers.is_empty() {
            followers.sort();
            followers.dedup();
            return Ok(followers.iter().filter_map(|name| bot(name)).collect());
        }
        if let Some(holder) = cases::holder(conn, &event.subject)? {
            return Ok(bot(&holder).into_iter().collect());
        }
    }
    let mut watched: Vec<Target> = repo
        .bots
        .iter()
        .filter_map(|(bot, config)| {
            let watch = config
                .watches
                .iter()
                .find(|w| w.matches(&event.connector, &event.kind))?;
            Some(Target {
                bot,
                watch: Some(watch),
                only: None,
            })
        })
        .collect();
    if watched.is_empty()
        && origin == Origin::Owner
        && let Some(default) = repo.owner.default_bot.as_deref()
    {
        return Ok(bot(default).into_iter().collect());
    }
    // Another bot waits to hear that the issue closed which this one filed for it, also when this
    // one has no watch on the board.
    if event.kind == crate::board::follow::CLOSED {
        let mut asked = Vec::new();
        for (name, case) in cases::followers(conn, &event.subject)? {
            let known = watched.iter().any(|target| target.bot == name);
            if !known && crate::talks::of_case(conn, case)?.is_some() {
                let only = Some(case);
                asked.extend(bot(&name).map(|to| Target { watch: Some(&ASKED_ABOUT), only, ..to }));
            }
        }
        watched.extend(asked);
    }
    Ok(watched)
}

/// The host's own watch on an issue that a bot filed or follows for another bot.
static ASKED_ABOUT: LazyLock<Watch> = LazyLock::new(|| Watch {
    id: "~asked".to_string(),
    on: None,
    schedule: None,
    case: CaseMode::Attach,
    kind: CaseKind::Chat,
    priority: Some(Priority::Normal),
    prompt: String::new(),
    reopen_within: None,
    precheck: None,
    paused: false,
    wake: true,
});

/// Delivers the event to a case of `target`'s bot: `to`, one that follows the issue it is about,
/// or the one its subject finds.
#[allow(clippy::too_many_arguments)]
fn deliver(
    conn: &Connection,
    repo: &Repo,
    event_id: i64,
    event: &Event,
    origin: Origin,
    target: &Target,
    to: Option<i64>,
    now: Millis,
) -> Result<Delivery> {
    let bot = target.bot;
    let priority = match target.watch {
        None => Priority::Urgent,
        Some(watch) => watch.priority.unwrap_or(repo.bots[bot].config.priority),
    };
    // The owner's message is answered first, which says nothing of how pressing its case is.
    let pressing = target.watch.map(|_| priority);
    let (mode, kind, window) = match target.watch {
        None => (CaseMode::Open, CaseKind::Chat, DAY),
        Some(watch) => (watch.case, watch.kind, watch.reopen_window()),
    };
    let open = match to {
        Some(case) => Some(case),
        None => cases::find_open(conn, bot, &event.subject)?,
    };
    let (case, how) = if let Some(case) = open {
        (case, How::Joined)
    } else {
        let last = cases::last_resolved(conn, bot, &event.subject)?;
        match (last, mode) {
            (Some((case, at)), CaseMode::Open) if now - at < window => {
                cases::reopen(conn, case, "router", now)?;
                (case, How::Reopened)
            }
            (_, CaseMode::Attach) => {
                store::log(
                    conn,
                    now,
                    "event.dropped",
                    json!({ "event": event_id, "bot": bot,
                            "watch": target.watch.map(|w| w.id.as_str()),
                            "subject": event.subject }),
                )?;
                return Ok(Delivery {
                    bot: bot.to_string(),
                    how: How::Dropped,
                    case: None,
                    wake: None,
                });
            }
            (last, CaseMode::Open) => {
                let title = case_title(event);
                let case = cases::open(
                    conn,
                    &NewCase {
                        bot,
                        kind,
                        title: &title,
                        priority: pressing.unwrap_or(Priority::Normal),
                        subject: &event.subject,
                        follows: last.map(|(case, _)| case),
                    },
                    now,
                )?;
                (case, How::Opened)
            }
        }
    };
    if origin == Origin::Outsider {
        cases::taint(conn, case, now)?;
    }
    if let Some(pressing) = pressing {
        cases::raise_priority(conn, case, pressing, now)?;
    }
    cases::timeline(
        conn,
        case,
        "event",
        timeline_entry(event_id, event, origin, false),
        now,
    )?;
    let held = origin != Origin::Owner
        && priority < Priority::Urgent
        && !cases::open_asks(conn, case)?.is_empty();
    if let Some(quiet) = target.watch.filter(|w| !w.wake) {
        wakes::attach_quietly(conn, case, bot, event_id, Some(&quiet.id), priority)?;
        return Ok(Delivery { bot: bot.to_string(), how, case: Some(case), wake: None });
    }
    let watch = target.watch.map(|w| w.id.as_str());
    let wake = wakes::enqueue(conn, case, bot, event_id, watch, priority, held, now)?;
    Ok(Delivery {
        bot: bot.to_string(),
        how,
        case: Some(case),
        wake,
    })
}

fn case_title(event: &Event) -> String {
    let source = if event.title.trim().is_empty() {
        event
            .body
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or(&event.kind)
    } else {
        event.title.trim()
    };
    let mut title: String = source.chars().take(100).collect();
    if source.chars().count() > 100 {
        title.push('…');
    }
    title
}

fn timeline_entry(id: i64, event: &Event, origin: Origin, unmatched: bool) -> Value {
    let mut entry = json!({
        "event": id, "connector": event.connector, "kind": event.kind,
        "subject": event.subject, "title": event.title, "origin": origin.as_str(),
        "unmatched": unmatched,
    });
    // The host's own words, such as what a schedule's precheck found, show on the timeline.
    if event.connector == HOST_CONNECTOR && !event.body.is_empty() {
        entry["body"] = json!(event.body);
    }
    entry
}

/// Stores `event` and returns its id; `None` when its connector delivered it before.
pub(crate) fn insert_event(
    conn: &Connection,
    event: &Event,
    origin: Origin,
    now: Millis,
) -> Result<Option<i64>> {
    let inserted = conn.execute(
        "INSERT OR IGNORE INTO events
             (connector, external_id, kind, subject, origin, actor, to_bot, occurred_at,
              received_at, title, body, data)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            event.connector,
            event.id,
            event.kind,
            event.subject,
            origin.as_str(),
            event.actor.as_ref().map(Value::to_string),
            event.to,
            event.occurred_at,
            now,
            event.title,
            event.body,
            event.data.to_string(),
        ],
    )?;
    if inserted == 0 {
        return Ok(None);
    }
    let id = conn.last_insert_rowid();
    store::log(
        conn,
        now,
        "event.received",
        json!({ "event": id, "connector": event.connector, "kind": event.kind,
                "subject": event.subject, "origin": origin.as_str() }),
    )?;
    Ok(Some(id))
}

/// What a schedule that came due tells its bot.
pub struct DueEvent<'a> {
    /// The bot.
    pub bot: &'a str,
    /// Its watch with the schedule.
    pub watch: &'a Watch,
    /// The occurrence: the time the schedule named.
    pub due: Millis,
    /// What its precheck found, or that it has none.
    pub body: String,
    /// The same, for the record.
    pub data: Value,
}

/// Stores the event of a schedule that came due and delivers it to its bot through the watch,
/// as `route` does an event a watch matched. `None` when this occurrence came before.
pub fn route_schedule(
    conn: &Connection,
    repo: &Repo,
    due: &DueEvent,
    now: Millis,
) -> Result<Option<Delivery>> {
    let watch = due.watch;
    let event = Event {
        id: format!("schedule:{}/{}@{}", due.bot, watch.id, due.due),
        connector: HOST_CONNECTOR.to_string(),
        kind: "schedule".to_string(),
        subject: format!("{HOST_CONNECTOR}:schedule/{}/{}", due.bot, watch.id),
        actor: None,
        to: None,
        occurred_at: crate::time::rfc3339(due.due),
        title: format!("The schedule {} came due", watch.id),
        body: due.body.clone(),
        data: due.data.clone(),
    };
    let Some(id) = insert_event(conn, &event, Origin::Machine, now)? else {
        return Ok(None);
    };
    let target = Target {
        bot: due.bot,
        watch: Some(watch),
        only: None,
    };
    deliver(conn, repo, id, &event, Origin::Machine, &target, None, now).map(Some)
}

/// The id of the event that a bot was made, asked for with `request`.
pub fn made_id(request: &str) -> String {
    format!("bot-made/{request}")
}

/// Opens the first chat of the new bot `bot`, on `subject`, and wakes it there, so that it speaks
/// first. `told` is what it hears about itself, when that is known.
#[expect(clippy::too_many_arguments)]
pub fn introduce(
    conn: &Connection,
    repo: &Repo,
    bot: &str,
    name: &str,
    request: &str,
    subject: &str,
    told: &str,
    now: Millis,
) -> Result<()> {
    let event = Event {
        id: made_id(request),
        connector: HOST_CONNECTOR.to_string(),
        kind: "bot.made".to_string(),
        subject: subject.to_string(),
        actor: None,
        to: Some(bot.to_string()),
        occurred_at: crate::time::rfc3339(now),
        title: format!("Getting to know {name}"),
        body: told.to_string(),
        data: serde_json::json!({}),
    };
    let target = Target { bot, watch: None, only: None };
    if let Some(id) = insert_event(conn, &event, Origin::Machine, now)? {
        deliver(conn, repo, id, &event, Origin::Machine, &target, None, now)?;
    }
    Ok(())
}

/// Stores an event the host makes itself, such as an answer to an ask; returns its id, the same
/// one again for the same `external_id`.
pub fn record_host_event(
    conn: &Connection,
    external_id: &str,
    kind: &str,
    subject: &str,
    origin: Origin,
    data: Value,
    now: Millis,
) -> Result<i64> {
    let event = Event {
        id: external_id.to_string(),
        connector: HOST_CONNECTOR.to_string(),
        kind: kind.to_string(),
        subject: subject.to_string(),
        actor: None,
        to: None,
        occurred_at: crate::time::rfc3339(now),
        title: String::new(),
        body: String::new(),
        data,
    };
    if let Some(id) = insert_event(conn, &event, origin, now)? {
        return Ok(id);
    }
    let existing = store::optional_i64(
        conn,
        "SELECT id FROM events WHERE connector = ?1 AND external_id = ?2",
        params![HOST_CONNECTOR, external_id],
    )?;
    existing.ok_or_else(|| anyhow::anyhow!("host event {external_id} vanished"))
}

/// Stores an event the host reports about itself, such as a change of policy in the bots repo,
/// and puts it on the host case; returns its id, or `None` when its `id` came before.
pub fn record_on_host_case(conn: &Connection, event: &Event, now: Millis) -> Result<Option<i64>> {
    let event = Event {
        connector: HOST_CONNECTOR.to_string(),
        ..event.clone()
    };
    let Some(id) = insert_event(conn, &event, Origin::Machine, now)? else {
        return Ok(None);
    };
    let case = cases::host_case(conn, now)?;
    let entry = timeline_entry(id, &event, Origin::Machine, false);
    cases::timeline(conn, case, "event", entry, now)?;
    Ok(Some(id))
}

/// The subject the CodeScope channel uses for messages on a case.
pub fn codescope_subject(case: i64) -> String {
    format!("codescope:case/{}", case_ref(case))
}
