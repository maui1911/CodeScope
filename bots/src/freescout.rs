//! FreeScout: its signed webhook, a reconcile from the conversations updated since, and its two
//! actions, `ticket.note` and `ticket.reply`. See `docs/bots/connectors.md` §8.1.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use codescope_bots_proto::Event;
use hmac::{Hmac, Mac};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha1::Sha1;

use crate::api::AppState;
use crate::config::Repo;
use crate::connectors::FreeScout;
use crate::hooks;
use crate::reads::clip;
use crate::router::{self, Routed};
use crate::time::{MINUTE, Millis, SECOND, rfc3339};
use crate::webhook::{Draft, Once};

/// The header FreeScout signs a webhook's body in.
pub const SIGNATURE_HEADER: &str = "X-FreeScout-Signature";

/// The header FreeScout names a webhook's event in.
pub const EVENT_HEADER: &str = "X-FreeScout-Event";

/// A new conversation.
pub const CREATED: &str = "ticket.created";

/// The customer wrote again.
pub const CUSTOMER_REPLY: &str = "ticket.customer_reply";

/// Someone in FreeScout replied to the customer.
pub const AGENT_REPLY: &str = "ticket.agent_reply";

/// Someone in FreeScout added an internal note.
pub const NOTE_ADDED: &str = "ticket.note_added";

/// The conversation's status changed: active, pending, closed or spam.
pub const STATUS_CHANGED: &str = "ticket.status_changed";

/// Every event a FreeScout reports.
pub const EVENTS: [&str; 5] =
    [CREATED, CUSTOMER_REPLY, AGENT_REPLY, NOTE_ADDED, STATUS_CHANGED];

/// The longest title an event gets, in characters.
pub const TITLE_MAX: usize = crate::webhook::FIELD_MAX;

/// The longest text an event gets, in characters.
pub const TEXT_MAX: usize = crate::webhook::TEXT_MAX;

/// How long one call to FreeScout's API may take.
pub const PATIENCE: Duration = Duration::from_secs(30);

/// The most an answer of FreeScout's API may hold, in bytes.
pub const ANSWER_MAX: usize = 4 * 1024 * 1024;

/// The conversations a page of the API's list holds. A page too large to read is listed again
/// without threads and each of its conversations read alone; one too large is skipped and said.
pub const PAGE_SIZE: u64 = 50;

/// The pages past its cursor one reconcile reads; what is left waits for its next round.
pub const PAGES_A_ROUND: u64 = 4;

/// The calls to the list one reconcile makes at most, the pages it reads again included.
pub const CALLS_A_ROUND: u64 = 20;

/// The identity kind of a FreeScout's people: `"<connector>:user/<id>"` for a FreeScout user, as
/// `owner.json` names the owner's own, and `"<connector>:customer/<id>"` for a customer.
pub const IDENTITY: &str = "freescout";

/// How far before its cursor a reconcile reads again, so a conversation updated in the second
/// the last round stopped at is not missed; what it reads twice is stored once.
pub const OVERLAP: Millis = 2 * MINUTE;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Conversation {
    id: Value,
    #[serde(default)]
    number: Option<u64>,
    #[serde(default)]
    subject: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    mailbox_id: Option<u64>,
    #[serde(default)]
    customer: Option<Person>,
    #[serde(default)]
    created_by: Option<Person>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    updated_at: Option<String>,
    #[serde(default)]
    cc: Value,
    #[serde(default)]
    bcc: Value,
    #[serde(default, rename = "_embedded")]
    embedded: Option<Embedded>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct Embedded {
    #[serde(default)]
    threads: Option<Vec<Thread>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Thread {
    id: u64,
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    created_by: Option<Person>,
    #[serde(default)]
    created_at: Option<String>,
}

impl Thread {
    fn by_user(&self, user: u64) -> bool {
        self.created_by
            .as_ref()
            .is_some_and(|by| by.kind.as_deref() == Some("user") && by.id == Some(user))
    }

    fn written(&self) -> bool {
        matches!(self.kind.as_deref(), Some("customer" | "message" | "note"))
            && self.state.as_deref().is_none_or(|state| state == "published")
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Person {
    #[serde(default)]
    id: Option<u64>,
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    first_name: Option<String>,
    #[serde(default)]
    last_name: Option<String>,
}

impl Conversation {
    fn id(&self) -> Option<u64> {
        self.id.as_u64().filter(|id| *id > 0)
    }

    fn threads(&self) -> impl Iterator<Item = &Thread> {
        let all = self.embedded.as_ref().and_then(|embedded| embedded.threads.as_deref());
        all.unwrap_or_default().iter().filter(|thread| thread.written())
    }

    fn oldest(&self) -> Option<&Thread> {
        self.threads().min_by_key(|thread| thread.id)
    }

    fn newest(&self, kind: &str) -> Option<&Thread> {
        self.threads()
            .filter(|thread| thread.kind.as_deref() == Some(kind))
            .max_by_key(|thread| thread.id)
    }

    fn latest(&self, own: u64) -> Option<&Thread> {
        self.threads().filter(|thread| !thread.by_user(own)).max_by_key(|thread| thread.id)
    }

    fn named(&self) -> String {
        match self.number {
            Some(number) => format!("#{number}"),
            None => format!("#{}", self.id().unwrap_or_default()),
        }
    }

    fn subject(&self) -> Option<String> {
        let subject = one_line(self.subject.as_deref().unwrap_or_default());
        (!subject.is_empty()).then_some(subject)
    }
}

impl Person {
    fn is_customer(&self) -> bool {
        self.kind.as_deref() == Some("customer")
    }

    fn actor(&self, name: &str) -> Option<Value> {
        let kind = match self.kind.as_deref() {
            Some("customer") => "customer",
            Some("user") => "user",
            _ => return None,
        };
        let id = self.id.filter(|id| *id > 0)?;
        Some(json!({ "freescout": format!("{name}:{kind}/{id}") }))
    }

    fn name(&self) -> String {
        let parts = [self.first_name.as_deref(), self.last_name.as_deref()];
        let name: Vec<&str> = parts.into_iter().flatten().filter(|p| !p.is_empty()).collect();
        one_line(&name.join(" "))
    }

    fn shown(&self) -> String {
        let name = self.name();
        let email = one_line(self.email.as_deref().unwrap_or_default());
        match (self.is_customer(), name.is_empty(), self.id) {
            (true, false, _) if !email.is_empty() => format!("{name} <{email}>"),
            (true, true, _) if !email.is_empty() => email,
            (true, _, _) => name,
            (false, false, Some(id)) => format!("{name} (FreeScout user {id})"),
            (false, _, Some(id)) => format!("FreeScout user {id}"),
            (false, _, None) => "someone in FreeScout".to_string(),
        }
    }
}

/// Whether `sent` is the base64 of the HMAC-SHA1 of `body` keyed with `secret`, as FreeScout
/// signs a webhook.
pub fn signs(secret: &str, body: &[u8], sent: &str) -> bool {
    let Ok(sent) = base64::engine::general_purpose::STANDARD.decode(sent.trim()) else {
        return false;
    };
    let Ok(mut mac) = Hmac::<Sha1>::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(body);
    mac.verify_slice(&sent).is_ok()
}

/// What a webhook of FreeScout's comes to.
#[derive(Debug, Clone, PartialEq)]
pub enum Heard {
    /// An event to store.
    Event(Box<Draft>),
    /// Nothing to store, and why.
    Ignored(&'static str),
}

/// What FreeScout connector `name`, posting as user `own`, hears in a webhook for `event` with
/// `body`. A body that does not fit its event, whose name the signature leaves out, is left to
/// the reconcile; why a body is refused is said to the sender.
pub fn read(
    name: &str,
    own: u64,
    event: Option<&str>,
    body: &[u8],
    now: Millis,
) -> Result<Heard, String> {
    let Some(event) = event else {
        return Err(format!("the request names no event in {EVENT_HEADER}"));
    };
    let Some(kind) = kind_of(event) else {
        return Ok(Heard::Ignored("the host does not follow this event"));
    };
    let conversation: Conversation = serde_json::from_slice(body)
        .map_err(|error| format!("the body is no conversation: {error}"))?;
    if conversation.id().is_none() {
        return Err("the body is no conversation: its id is no positive number".to_string());
    }
    let latest = conversation.latest(own).map(|thread| thread.id);
    let thread = match kind {
        CREATED => {
            if conversation.threads().filter(|thread| !thread.by_user(own)).count() > 1 {
                return Ok(Heard::Ignored(
                    "the conversation holds more than its first thread; the reconcile reports \
                     what is new",
                ));
            }
            conversation.oldest()
        }
        STATUS_CHANGED => None,
        _ => {
            let wanted = thread_kind(kind);
            let Some(found) = conversation.newest(wanted) else {
                return Err(format!("the body of {event} holds no {wanted} thread"));
            };
            if found.by_user(own) {
                return Ok(Heard::Ignored("the host posted this thread itself"));
            }
            if Some(found.id) != latest {
                return Ok(Heard::Ignored(
                    "a newer thread follows the event's own; the reconcile reports both",
                ));
            }
            Some(found)
        }
    };
    let mut made = ticket_event(name, kind, &conversation, thread, now);
    made.data["event"] = json!(event);
    Ok(Heard::Event(Box::new(Draft {
        event: made,
        once: Once::Sent,
    })))
}

/// Stores and routes a FreeScout event: a status the host heard already, or one older than the
/// last it heard, is a duplicate.
pub fn store(conn: &Connection, repo: &Repo, draft: Draft, now: Millis) -> Result<Routed> {
    let event = draft.event;
    if event.kind == STATUS_CHANGED
        && let Some((heard, at)) = last_status(conn, &event.connector, &event.subject)?
    {
        let status = event.data["conversation"]["status"].as_str();
        let updated = event.data["conversation"]["updated_at"].as_str().and_then(millis);
        let older = updated.zip(at.as_deref().and_then(millis)).is_some_and(|(u, a)| u < a);
        if status == Some(heard.as_str()) || older {
            return Ok(Routed::Duplicate);
        }
    }
    router::route(conn, repo, &event, Some(IDENTITY), now)
}

fn kind_of(event: &str) -> Option<&'static str> {
    match event {
        "convo.created" => Some(CREATED),
        "convo.customer.reply.created" => Some(CUSTOMER_REPLY),
        "convo.agent.reply.created" => Some(AGENT_REPLY),
        "convo.note.created" => Some(NOTE_ADDED),
        "convo.status" => Some(STATUS_CHANGED),
        _ => None,
    }
}

fn thread_kind(kind: &str) -> &'static str {
    match kind {
        AGENT_REPLY => "message",
        NOTE_ADDED => "note",
        _ => "customer",
    }
}

fn ticket_event(
    name: &str,
    kind: &str,
    conversation: &Conversation,
    thread: Option<&Thread>,
    now: Millis,
) -> Event {
    let id = conversation.id().unwrap_or_default();
    let named = conversation.named();
    let subject = conversation.subject();
    let status = one_line(conversation.status.as_deref().unwrap_or_default());
    let updated = conversation.updated_at.clone().unwrap_or_default();
    let author = match (kind, thread) {
        (STATUS_CHANGED, _) => None,
        (_, Some(thread)) => thread.created_by.clone(),
        (CREATED, None) => conversation.created_by.clone(),
        (_, None) => None,
    };
    let about = subject.as_ref().filter(|_| author.as_ref().is_some_and(Person::is_customer));
    let title = match (kind, about) {
        (CREATED | CUSTOMER_REPLY, Some(about)) => about.clone(),
        (CREATED | CUSTOMER_REPLY, None) => format!("FreeScout conversation {named}"),
        (AGENT_REPLY, _) => format!("Reply on {named}"),
        (NOTE_ADDED, _) => format!("Note on {named}"),
        _ => format!("{named} is {status}"),
    };
    let heading = match about {
        Some(about) => format!("FreeScout conversation {named}: {about}"),
        None => format!("FreeScout conversation {named}"),
    };
    let text = match (kind, thread) {
        (STATUS_CHANGED, _) => format!("{heading}\nIts status is now {status}."),
        (_, Some(thread)) => {
            let by = author.as_ref().map(Person::shown).unwrap_or_else(|| "someone".into());
            format!("{heading}\nFrom: {by}\n\n{}", plain(thread.body.as_deref().unwrap_or("")))
        }
        (_, None) => format!("{heading}\nIt holds no message yet."),
    };
    let external = match kind {
        CREATED => format!("created/{id}"),
        STATUS_CHANGED => format!("status/{id}/{status}/{updated}"),
        _ => format!("thread/{}", thread.map(|t| t.id).unwrap_or_default()),
    };
    let when = match (kind, thread) {
        (STATUS_CHANGED, _) | (_, None) => conversation.updated_at.as_deref(),
        (_, Some(thread)) => thread.created_at.as_deref(),
    };
    let customer = conversation.customer.as_ref().map(|person| {
        json!({ "id": person.id, "email": person.email.as_deref().map(one_line),
                "name": person.name() })
    });
    Event {
        id: external,
        connector: name.to_string(),
        kind: kind.to_string(),
        subject: format!("{name}:conversation/{id}"),
        actor: author.as_ref().and_then(|person| person.actor(name)),
        to: None,
        occurred_at: when.and_then(millis).map(rfc3339).unwrap_or_else(|| rfc3339(now)),
        title: clip(&title, TITLE_MAX),
        body: clip(&text, TEXT_MAX),
        data: json!({
            "conversation": {
                "id": id, "number": conversation.number, "subject": subject,
                "status": (!status.is_empty()).then_some(status),
                "mailbox": conversation.mailbox_id, "updated_at": conversation.updated_at,
                "cc": addresses(&conversation.cc), "bcc": addresses(&conversation.bcc),
            },
            "customer": customer,
            "thread": thread.map(|thread| json!({
                "id": thread.id, "type": thread.kind,
                "by": author.as_ref().and_then(|person| person.kind.clone()),
                "user": author.as_ref().filter(|person| !person.is_customer())
                    .and_then(|person| person.id),
            })),
        }),
    }
}

/// Compares FreeScout `name`'s conversations updated since its last round with what the host
/// has, and reports the difference as synthetic events; a failure is the connector's health.
pub async fn reconcile(state: &AppState, secrets: &Path, name: &str, freescout: &FreeScout) {
    let outcome = reconcile_once(state, secrets, name, freescout).await;
    hooks::reconciled(state, name, outcome).await;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Kept {
    at: Millis,
    floor: Option<Millis>,
}

struct Round {
    read: Vec<Value>,
    next: Option<Millis>,
    newest: Option<Millis>,
    held: usize,
    skipped: Vec<String>,
}

async fn reconcile_once(
    state: &AppState,
    secrets: &Path,
    name: &str,
    freescout: &FreeScout,
) -> Result<(Vec<String>, usize)> {
    let key = hooks::secret(secrets, &freescout.api_key.secret).map_err(anyhow::Error::msg)?;
    let owned = name.to_string();
    let kept = state.db.read(move |conn| cursor(conn, &owned)).await?;
    let now = state.now();
    let Some(kept) = kept else {
        let (owned, start) = (name.to_string(), Kept { at: now, floor: None });
        state.db.write(move |tx| keep_cursor(tx, &owned, start, now)).await?;
        return Ok((Vec::new(), 0));
    };
    let from = kept.at - OVERLAP;
    let floor = kept.floor.map_or(from, |floor| floor.min(from));
    let Round { read, next, newest, held, mut skipped } =
        read_round(freescout, &key, kept.at, from).await?;
    let (repo, owned, own) = (state.repo(), name.to_string(), freescout.user);
    let (reported, unread) = state
        .db
        .write(move |tx| {
            let reported = report(tx, &repo, &owned, own, &read, floor, now)?;
            let moved = match next {
                None => {
                    let at = newest.map_or(kept.at, |newest| newest.max(kept.at));
                    Kept { at, floor: None }
                }
                Some(next) => Kept { at: next.max(kept.at), floor: Some(floor) },
            };
            keep_cursor(tx, &owned, moved, now)?;
            Ok(reported)
        })
        .await?;
    skipped.extend(unread);
    skipped.sort();
    skipped.dedup();
    if !skipped.is_empty() {
        let at = place(&api(freescout, "conversations", &[])?);
        bail!("{at} lists what the reconcile cannot read, so it skipped {}", skipped.join("; "));
    }
    Ok((reported, held))
}

async fn read_round(
    freescout: &FreeScout,
    key: &str,
    since: Millis,
    from: Millis,
) -> Result<Round> {
    let mut round =
        Round { read: Vec::new(), next: Some(from), newest: None, held: 0, skipped: Vec::new() };
    let mut seen = HashSet::new();
    let (mut at, mut page) = (from, 1);
    let (mut calls, mut onward) = (0, 0);
    while onward < PAGES_A_ROUND {
        if calls == CALLS_A_ROUND {
            if at <= since {
                let place = place(&api(freescout, "conversations", &[])?);
                bail!(
                    "{place} lists more conversations updated around {} than {CALLS_A_ROUND} \
                     pages hold; the reconcile cannot get past them",
                    rfc3339(at)
                );
            }
            break;
        }
        calls += 1;
        let mut left_out = HashSet::new();
        let answer = match list_page(freescout, key, at, page, true).await {
            Ok(answer) => answer,
            Err(error) if too_much(&error) => {
                one_by_one(freescout, key, at, page, &mut round.skipped, &mut left_out).await?
            }
            Err(error) => return Err(error),
        };
        let (listed, pages, elements) = listed(&answer)?;
        let (count, mut latest, mut fresh) = (listed.len(), None, false);
        for conversation in listed {
            let updated = conversation["updatedAt"].as_str().and_then(millis);
            latest = latest.max(updated);
            let id = conversation["id"].to_string();
            if seen.insert(id.clone()) && !left_out.contains(&id) {
                fresh |= updated.is_some_and(|updated| updated > since);
                round.read.push(conversation);
            }
        }
        round.newest = round.newest.max(latest);
        onward += u64::from(fresh);
        if page >= pages || count == 0 {
            round.next = None;
            round.held = 0;
            return Ok(round);
        }
        let past = usize::try_from(page * PAGE_SIZE).unwrap_or(usize::MAX);
        round.held = elements.saturating_sub(past);
        match latest {
            Some(latest) if latest - SECOND > at => (at, page) = (latest - SECOND, 1),
            _ => page += 1,
        }
        round.next = Some(at);
    }
    Ok(round)
}

async fn list_page(
    freescout: &FreeScout,
    key: &str,
    since: Millis,
    page: u64,
    threads: bool,
) -> Result<Value> {
    let mut query = vec![
        ("updatedSince", rfc3339(since)),
        ("sortField", "updatedAt".to_string()),
        ("sortOrder", "asc".to_string()),
    ];
    if threads {
        query.push(("embed", "threads".to_string()));
    }
    query.extend([("page", page.to_string()), ("pageSize", PAGE_SIZE.to_string())]);
    get(freescout, key, "conversations", &query).await
}

fn too_much(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.is::<TooLarge>()
            || cause.downcast_ref::<reqwest::Error>().is_some_and(reqwest::Error::is_timeout)
    })
}

async fn one_by_one(
    freescout: &FreeScout,
    key: &str,
    since: Millis,
    page: u64,
    skipped: &mut Vec<String>,
    left_out: &mut HashSet<String>,
) -> Result<Value> {
    let mut answer = list_page(freescout, key, since, page, false).await?;
    let Some(listed) = answer["_embedded"]["conversations"].as_array_mut() else {
        return Ok(answer);
    };
    for listing in listed.iter_mut() {
        let Some(id) = listing["id"].as_u64() else { continue };
        match conversation(freescout, key, id).await {
            Ok(read) => *listing = read,
            Err(error) if error.chain().any(|cause| cause.is::<TooLarge>()) => {
                let named = listing["number"].as_u64().unwrap_or(id);
                skipped.push(format!("#{named}, larger than 4 MiB with its threads"));
                left_out.insert(listing["id"].to_string());
            }
            Err(error) => return Err(error),
        }
    }
    Ok(answer)
}

/// Stores as synthetic events what `conversations`, as FreeScout's API lists them, hold since
/// `from` that the host lacks: a new conversation, a thread not posted by user `own`, and a
/// status other than the one last heard. Returns each reported event as its subject and id, and
/// each conversation it could not read.
pub fn report(
    conn: &Connection,
    repo: &Repo,
    name: &str,
    own: u64,
    conversations: &[Value],
    from: Millis,
    now: Millis,
) -> Result<(Vec<String>, Vec<String>)> {
    let (mut reported, mut unread) = (Vec::new(), Vec::new());
    for value in conversations {
        let named = clip(&value["id"].to_string(), 40);
        let conversation = match serde_json::from_value::<Conversation>(value.clone()) {
            Ok(conversation) => conversation,
            Err(error) => {
                unread.push(clip(&format!("conversation {named}, as {error}"), 200));
                continue;
            }
        };
        let Some(id) = conversation.id() else {
            unread.push(format!("conversation {named}, whose id is no positive number"));
            continue;
        };
        let subject = format!("{name}:conversation/{id}");
        let since =
            |at: &Option<String>| at.as_deref().and_then(millis).is_some_and(|at| at >= from);
        let mut events = Vec::new();
        if since(&conversation.created_at) {
            events.push(ticket_event(name, CREATED, &conversation, conversation.oldest(), now));
        }
        let oldest = conversation.oldest().map(|thread| thread.id);
        let mut threads: Vec<&Thread> = conversation
            .threads()
            .filter(|thread| Some(thread.id) != oldest && since(&thread.created_at))
            .filter(|thread| !thread.by_user(own))
            .collect();
        threads.sort_by_key(|thread| thread.id);
        for thread in threads {
            let kind = match thread.kind.as_deref() {
                Some("customer") => CUSTOMER_REPLY,
                Some("message") => AGENT_REPLY,
                Some("note") => NOTE_ADDED,
                _ => continue,
            };
            events.push(ticket_event(name, kind, &conversation, Some(thread), now));
        }
        let status = conversation.status.as_deref().map(one_line);
        let heard = last_status(conn, name, &subject)?.map(|(status, _)| status);
        if let (Some(status), Some(heard)) = (&status, &heard)
            && status != heard
            && !status.is_empty()
        {
            events.push(ticket_event(name, STATUS_CHANGED, &conversation, None, now));
        }
        for mut event in events {
            event.data["synthetic"] = json!(true);
            let shown = format!("{} {}", event.subject, event.id);
            let routed = router::route(conn, repo, &event, Some(IDENTITY), now)?;
            if !matches!(routed, Routed::Duplicate) {
                reported.push(shown);
            }
        }
    }
    Ok((reported, unread))
}

fn last_status(
    conn: &Connection,
    name: &str,
    subject: &str,
) -> Result<Option<(String, Option<String>)>> {
    Ok(conn
        .query_row(
            "SELECT json_extract(data, '$.conversation.status'),
                    json_extract(data, '$.conversation.updated_at') FROM events
             WHERE connector = ?1 AND subject = ?2
               AND json_extract(data, '$.conversation.status') IS NOT NULL
             ORDER BY json_extract(data, '$.conversation.updated_at') DESC, id DESC LIMIT 1",
            params![name, subject],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

fn cursor(conn: &Connection, name: &str) -> Result<Option<Kept>> {
    let stored: Option<String> = conn
        .query_row("SELECT cursor FROM cursors WHERE connector = ?1", [name], |row| row.get(0))
        .optional()?;
    Ok(stored.and_then(|text| {
        let kept: Value = serde_json::from_str(&text).ok()?;
        let at = kept["at"].as_str().and_then(millis)?;
        Some(Kept { at, floor: kept["floor"].as_str().and_then(millis) })
    }))
}

fn keep_cursor(conn: &Connection, name: &str, kept: Kept, now: Millis) -> Result<()> {
    let text = json!({ "at": rfc3339(kept.at), "floor": kept.floor.map(rfc3339) }).to_string();
    conn.execute(
        "INSERT INTO cursors (connector, cursor, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT (connector) DO UPDATE SET cursor = ?2, updated_at = ?3",
        params![name, text, now],
    )?;
    Ok(())
}

fn listed(answer: &Value) -> Result<(Vec<Value>, u64, usize)> {
    let conversations = match &answer["_embedded"]["conversations"] {
        Value::Array(list) => list.clone(),
        Value::Null => Vec::new(),
        _ => bail!("the API's list of conversations is no list"),
    };
    let pages = answer["page"]["totalPages"].as_u64().unwrap_or(1);
    let elements = answer["page"]["totalElements"].as_u64().map_or(conversations.len(), |n| {
        usize::try_from(n).unwrap_or(usize::MAX)
    });
    Ok((conversations, pages, elements))
}

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .timeout(PATIENCE)
        .redirect(reqwest::redirect::Policy::none())
        .build()?)
}

fn api(freescout: &FreeScout, path: &str, query: &[(&str, String)]) -> Result<reqwest::Url> {
    let url = format!("{}/api/{path}", freescout.url.trim_end_matches('/'));
    Ok(reqwest::Url::parse_with_params(&url, query)?)
}

fn place(url: &reqwest::Url) -> String {
    format!("FreeScout at {}{}", url.origin().ascii_serialization(), url.path())
}

fn refused(url: &reqwest::Url, status: reqwest::StatusCode) -> anyhow::Error {
    let at = place(url);
    let listed = url.path().trim_end_matches('/').ends_with("/api/conversations");
    match status.as_u16() {
        404 if listed => anyhow!("{at} answers 404: FreeScout's API & Webhooks module is off, or \
                                  the url is wrong"),
        404 => anyhow!("{at} answers 404: the conversation is not there, deleted or merged in \
                        FreeScout, or the API & Webhooks module is off"),
        401 | 403 => anyhow!("{at} refuses the API key ({status})"),
        _ => anyhow!("{at} answers {status}"),
    }
}

#[derive(Debug)]
struct TooLarge(String);

impl std::fmt::Display for TooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} answers with more than 4 MiB", self.0)
    }
}

impl std::error::Error for TooLarge {}

async fn answer_of(url: &reqwest::Url, mut response: reqwest::Response) -> Result<Value> {
    let too_large = || anyhow::Error::new(TooLarge(url.path().to_string()));
    if response.content_length().is_some_and(|length| length > ANSWER_MAX as u64) {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    let reading = || format!("reading {}", url.path());
    while let Some(chunk) = response.chunk().await.with_context(reading)? {
        if bytes.len() + chunk.len() > ANSWER_MAX {
            return Err(too_large());
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).with_context(|| format!("{} answers with no JSON", url.path()))
}

async fn get(
    freescout: &FreeScout,
    key: &str,
    path: &str,
    query: &[(&str, String)],
) -> Result<Value> {
    let url = api(freescout, path, query)?;
    let response = client()?
        .get(url.clone())
        .header("X-FreeScout-API-Key", key)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .with_context(|| format!("reading {}", place(&url)))?;
    if !response.status().is_success() {
        return Err(refused(&url, response.status()));
    }
    answer_of(&url, response).await
}

/// Reads conversation `id` of `freescout` with its threads.
pub async fn conversation(freescout: &FreeScout, key: &str, id: u64) -> Result<Value> {
    let embed = [("embed", "threads".to_string())];
    get(freescout, key, &format!("conversations/{id}"), &embed).await
}

/// What became of a thread the host posted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Posted {
    /// FreeScout made it; its id, when the answer named one.
    Thread(Option<u64>),
    /// FreeScout refused it, or it never reached FreeScout: nothing was posted.
    Refused(String),
    /// The request went out and no answer said what became of it.
    Unknown(String),
}

/// Posts `text` on conversation `id` as a thread of `kind` (`note` or `message`) by the host's
/// user; a message names its copies `cc` and blind copies `bcc`. The text is HTML-escaped, its
/// blank lines paragraphs and its line breaks kept.
pub async fn post(
    freescout: &FreeScout,
    key: &str,
    id: u64,
    kind: &str,
    text: &str,
    cc: &[String],
    bcc: &[String],
) -> Posted {
    let url = match api(freescout, &format!("conversations/{id}/threads"), &[]) {
        Ok(url) => url,
        Err(error) => return Posted::Refused(format!("{error:#}")),
    };
    let client = match client() {
        Ok(client) => client,
        Err(error) => return Posted::Refused(format!("{error:#}")),
    };
    let mut body = json!({ "type": kind, "text": html(text), "user": freescout.user });
    if kind == "message" {
        body["cc"] = json!(cc);
        body["bcc"] = json!(bcc);
    }
    let sent = client
        .post(url.clone())
        .header("X-FreeScout-API-Key", key)
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.to_string())
        .send()
        .await;
    let at = place(&url);
    let response = match sent {
        Ok(response) => response,
        Err(error) if error.is_connect() => {
            return Posted::Refused(format!("connecting to {at}: {error}"));
        }
        Err(error) => return Posted::Unknown(format!("{at}: {error}")),
    };
    let status = response.status();
    if status.is_success() {
        let header = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok());
        let named = header("Resource-ID")
            .or_else(|| header("Location").and_then(|location| location.rsplit('/').next()))
            .and_then(|id| id.trim().parse().ok());
        return Posted::Thread(named);
    }
    if status.is_server_error() {
        return Posted::Unknown(format!("{at} answers {status}"));
    }
    Posted::Refused(format!("{:#}", refused(&url, status)))
}

/// The thread of `kind` that FreeScout user `user` posted on `conversation`, conversation `id`
/// as the API sends it, with the words of `text`; none when there is no such thread. Why an
/// answer is no such conversation with its threads is the error.
pub fn posted_before(
    conversation: &Value,
    id: u64,
    user: u64,
    kind: &str,
    text: &str,
) -> Result<Option<u64>, String> {
    let read: Conversation = serde_json::from_value(conversation.clone())
        .map_err(|error| format!("its answer is no conversation: {error}"))?;
    if read.id() != Some(id) {
        return Err(format!("its answer is another conversation than {id}"));
    }
    if read.embedded.as_ref().and_then(|embedded| embedded.threads.as_ref()).is_none() {
        return Err("its answer holds no threads".to_string());
    }
    let words = |text: &str| one_line(text);
    let wanted = words(text);
    Ok(read
        .threads()
        .filter(|thread| thread.kind.as_deref() == Some(kind) && thread.by_user(user))
        .find(|thread| words(&plain(thread.body.as_deref().unwrap_or(""))) == wanted)
        .map(|thread| thread.id))
}

/// Who FreeScout mails a reply on `conversation` to, read as the API sends it: the customer's
/// address, the copies and the blind copies.
pub fn recipients(conversation: &Value) -> (Option<String>, Vec<String>, Vec<String>) {
    let to = conversation["customer"]["email"].as_str().map(one_line);
    let to = to.filter(|to| !to.is_empty());
    (to, addresses(&conversation["cc"]), addresses(&conversation["bcc"]))
}

/// `text` as the HTML of a thread: escaped, a paragraph for each run of lines between blank
/// lines, and `<br>` for each line break inside one.
pub fn html(text: &str) -> String {
    let escape = |part: &str| {
        part.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&#39;")
    };
    let text = text.replace("\r\n", "\n");
    let mut html = String::new();
    let mut lines: Vec<&str> = Vec::new();
    for line in text.split('\n').chain(std::iter::once("")) {
        if !line.trim().is_empty() {
            lines.push(line);
        } else if !lines.is_empty() {
            let paragraph: Vec<String> = lines.drain(..).map(escape).collect();
            html.push_str(&format!("<p>{}</p>", paragraph.join("<br>")));
        }
    }
    html
}

/// `html`, a thread's body, as text: tags gone, entities read, blank runs closed up.
fn plain(html: &str) -> String {
    let text = mail_parser::decoders::html::html_to_text(html);
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    let mut kept: Vec<&str> = Vec::new();
    for line in lines {
        if line.is_empty() && kept.last().is_none_or(|last| last.is_empty()) {
            continue;
        }
        kept.push(line);
    }
    kept.join("\n").trim().to_string()
}

fn addresses(list: &Value) -> Vec<String> {
    let listed = list.as_array().map(Vec::as_slice).unwrap_or_default();
    listed.iter().filter_map(Value::as_str).map(one_line).filter(|a| !a.is_empty()).collect()
}

fn one_line(text: &str) -> String {
    let words: Vec<&str> = text
        .split(|c: char| c.is_control() || c.is_whitespace())
        .filter(|word| !word.is_empty())
        .collect();
    words.join(" ")
}

/// The UTC milliseconds of `text`, an ISO 8601 time as FreeScout writes them.
pub fn millis(text: &str) -> Option<Millis> {
    text.parse::<jiff::Timestamp>().ok().map(|at| at.as_millisecond())
}

#[cfg(test)]
pub(crate) mod tests;
