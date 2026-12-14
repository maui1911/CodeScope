//! FreeScout: its signed webhook, a reconcile from the conversations updated since, and its two
//! actions, `ticket.note` and `ticket.reply`. See `docs/bots/connectors.md` §8.1.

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
use crate::time::{MINUTE, Millis, rfc3339};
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

/// The longest title an event gets, in characters.
pub const TITLE_MAX: usize = crate::webhook::FIELD_MAX;

/// The longest text an event gets, in characters.
pub const TEXT_MAX: usize = crate::webhook::TEXT_MAX;

/// How long one call to FreeScout's API may take.
pub const PATIENCE: Duration = Duration::from_secs(30);

/// The most an answer of FreeScout's API may hold, in bytes.
pub const ANSWER_MAX: usize = 4 * 1024 * 1024;

/// The conversations a page of the API's list holds.
pub const PAGE_SIZE: u64 = 50;

/// The pages one reconcile reads; what is left waits for its next round.
pub const PAGES_A_ROUND: u64 = 4;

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

    fn threads(&self) -> &[Thread] {
        self.embedded
            .as_ref()
            .and_then(|embedded| embedded.threads.as_deref())
            .unwrap_or_default()
    }

    fn oldest(&self) -> Option<&Thread> {
        self.threads().iter().min_by_key(|thread| thread.id)
    }

    fn newest(&self, kind: &str) -> Option<&Thread> {
        self.threads()
            .iter()
            .filter(|thread| thread.kind.as_deref() == Some(kind))
            .max_by_key(|thread| thread.id)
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

/// The event FreeScout connector `name`, posting as user `own`, makes of a webhook for `event`
/// with `body`; none for an event it does not follow or a thread `own` posted. Why a body makes
/// none is said to the sender.
pub fn read(
    name: &str,
    own: u64,
    event: Option<&str>,
    body: &[u8],
    now: Millis,
) -> Result<Option<Draft>, String> {
    let Some(event) = event else {
        return Err(format!("the request names no event in {EVENT_HEADER}"));
    };
    let Some(kind) = kind_of(event) else {
        return Ok(None);
    };
    let conversation: Conversation = serde_json::from_slice(body)
        .map_err(|error| format!("the body is no conversation: {error}"))?;
    if conversation.id().is_none() {
        return Err("the body is no conversation: its id is no positive number".to_string());
    }
    let thread = match kind {
        CREATED => conversation.oldest(),
        STATUS_CHANGED => None,
        _ => {
            let wanted = thread_kind(kind);
            let Some(found) = conversation.newest(wanted) else {
                return Err(format!("the body of {event} holds no {wanted} thread"));
            };
            if found.by_user(own) {
                return Ok(None);
            }
            Some(found)
        }
    };
    let mut made = ticket_event(name, kind, &conversation, thread, now);
    made.data["event"] = json!(event);
    Ok(Some(Draft {
        event: made,
        once: Once::Sent,
    }))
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
    let author = match kind {
        CREATED => conversation.created_by.clone().or_else(|| thread?.created_by.clone()),
        STATUS_CHANGED => None,
        _ => thread.and_then(|thread| thread.created_by.clone()),
    };
    let actor = match (kind, &author) {
        (STATUS_CHANGED, _) => None,
        (_, Some(person)) if person.is_customer() => {
            Some(json!({ "freescout": format!("customer/{}", person.id.unwrap_or_default()) }))
        }
        (_, Some(person)) if person.kind.as_deref() == Some("user") => None,
        _ => Some(json!({ "freescout": "unknown" })),
    };
    let about = subject.clone().unwrap_or_else(|| format!("FreeScout conversation {named}"));
    let title = match kind {
        CREATED | CUSTOMER_REPLY => about.clone(),
        AGENT_REPLY => format!("Reply on {named}: {about}"),
        NOTE_ADDED => format!("Note on {named}: {about}"),
        _ => format!("{named} is {status}: {about}"),
    };
    let heading = match &subject {
        Some(subject) => format!("FreeScout conversation {named}: {subject}"),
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
        actor,
        to: None,
        occurred_at: when.and_then(millis).map(rfc3339).unwrap_or_else(|| rfc3339(now)),
        title: clip(&title, TITLE_MAX),
        body: clip(&text, TEXT_MAX),
        data: json!({
            "conversation": {
                "id": id, "number": conversation.number, "subject": subject,
                "status": (!status.is_empty()).then_some(status),
                "mailbox": conversation.mailbox_id, "updated_at": conversation.updated_at,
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

async fn reconcile_once(
    state: &AppState,
    secrets: &Path,
    name: &str,
    freescout: &FreeScout,
) -> Result<(Vec<String>, usize)> {
    let key = hooks::secret(secrets, &freescout.api_key.secret).map_err(anyhow::Error::msg)?;
    let owned = name.to_string();
    let cursor = state.db.read(move |conn| cursor(conn, &owned)).await?;
    let now = state.now();
    let Some(since) = cursor.as_deref().and_then(millis) else {
        let owned = name.to_string();
        state.db.write(move |tx| keep_cursor(tx, &owned, now, now)).await?;
        return Ok((Vec::new(), 0));
    };
    let from = since - OVERLAP;
    let mut conversations = Vec::new();
    let mut total = 0;
    for page in 1..=PAGES_A_ROUND {
        let query = [
            ("updatedSince", rfc3339(from)),
            ("sortField", "updatedAt".to_string()),
            ("sortOrder", "asc".to_string()),
            ("embed", "threads".to_string()),
            ("page", page.to_string()),
            ("pageSize", PAGE_SIZE.to_string()),
        ];
        let answer = get(freescout, &key, "conversations", &query).await?;
        let (listed, pages, elements) = listed(&answer)?;
        conversations.extend(listed);
        total = elements;
        if page >= pages {
            break;
        }
    }
    let held = total.saturating_sub(conversations.len());
    let (repo, owned, own) = (state.repo(), name.to_string(), freescout.user);
    let read: Vec<Value> = conversations;
    state
        .db
        .write(move |tx| {
            let reported = report(tx, &repo, &owned, own, &read, from, now)?;
            let newest = read
                .iter()
                .filter_map(|c| c["updatedAt"].as_str().and_then(millis))
                .max();
            if let Some(newest) = newest.filter(|newest| *newest > since) {
                keep_cursor(tx, &owned, newest, now)?;
            }
            Ok((reported, held))
        })
        .await
}

/// Stores as synthetic events what `conversations`, as FreeScout's API lists them, hold since
/// `from` that the host lacks: a new conversation, a thread not posted by user `own`, and a
/// status other than the one last heard. Returns each reported event as its subject and id.
pub fn report(
    conn: &Connection,
    repo: &Repo,
    name: &str,
    own: u64,
    conversations: &[Value],
    from: Millis,
    now: Millis,
) -> Result<Vec<String>> {
    let mut reported = Vec::new();
    for value in conversations {
        let Ok(conversation) = serde_json::from_value::<Conversation>(value.clone()) else {
            continue;
        };
        let Some(id) = conversation.id() else { continue };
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
            .iter()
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
        let heard = last_status(conn, name, &subject)?;
        if let (Some(status), Some(heard)) = (&status, &heard)
            && status != heard
            && !status.is_empty()
        {
            events.push(ticket_event(name, STATUS_CHANGED, &conversation, None, now));
        }
        for mut event in events {
            event.data["synthetic"] = json!(true);
            let shown = format!("{} {}", event.subject, event.id);
            if !matches!(router::route(conn, repo, &event, None, now)?, Routed::Duplicate) {
                reported.push(shown);
            }
        }
    }
    Ok(reported)
}

fn last_status(conn: &Connection, name: &str, subject: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT json_extract(data, '$.conversation.status') FROM events
             WHERE connector = ?1 AND subject = ?2
               AND json_extract(data, '$.conversation.status') IS NOT NULL
             ORDER BY id DESC LIMIT 1",
            params![name, subject],
            |row| row.get(0),
        )
        .optional()?)
}

/// Where FreeScout `name`'s last reconcile stopped, as an ISO 8601 time; none before its first.
pub fn cursor(conn: &Connection, name: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT cursor FROM cursors WHERE connector = ?1", [name], |row| row.get(0))
        .optional()?)
}

fn keep_cursor(conn: &Connection, name: &str, at: Millis, now: Millis) -> Result<()> {
    conn.execute(
        "INSERT INTO cursors (connector, cursor, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT (connector) DO UPDATE SET cursor = ?2, updated_at = ?3",
        params![name, rfc3339(at), now],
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
    match status.as_u16() {
        404 => anyhow!("{at} answers 404: FreeScout's API & Webhooks module is off, or the url \
                        is wrong"),
        401 | 403 => anyhow!("{at} refuses the API key ({status})"),
        _ => anyhow!("{at} answers {status}"),
    }
}

async fn answer_of(url: &reqwest::Url, mut response: reqwest::Response) -> Result<Value> {
    let too_large = || anyhow!("{} answers with more than 4 MiB", url.path());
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
/// user. The text is HTML-escaped, its blank lines paragraphs and its line breaks kept.
pub async fn post(freescout: &FreeScout, key: &str, id: u64, kind: &str, text: &str) -> Posted {
    let url = match api(freescout, &format!("conversations/{id}/threads"), &[]) {
        Ok(url) => url,
        Err(error) => return Posted::Refused(format!("{error:#}")),
    };
    let client = match client() {
        Ok(client) => client,
        Err(error) => return Posted::Refused(format!("{error:#}")),
    };
    let body = json!({ "type": kind, "text": html(text), "user": freescout.user });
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

/// The thread of `kind` that FreeScout user `user` posted on `conversation` with the words of
/// `text`, read as the API sends it; none when there is no such thread.
pub fn posted_before(conversation: &Value, user: u64, kind: &str, text: &str) -> Option<u64> {
    let read: Conversation = serde_json::from_value(conversation.clone()).ok()?;
    let words = |text: &str| one_line(text);
    let wanted = words(text);
    read.threads()
        .iter()
        .filter(|thread| thread.kind.as_deref() == Some(kind) && thread.by_user(user))
        .find(|thread| words(&plain(thread.body.as_deref().unwrap_or(""))) == wanted)
        .map(|thread| thread.id)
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
