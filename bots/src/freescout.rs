//! FreeScout: its signed webhook, a reconcile from the conversations updated since, and its two
//! actions, `ticket.note` and `ticket.reply`. See `docs/bots/connectors.md` §8.1.

use base64::Engine;
use codescope_bots_proto::Event;
use hmac::{Hmac, Mac};
use serde::Deserialize;
use serde_json::{Value, json};
use sha1::Sha1;

use crate::reads::clip;
use crate::time::{Millis, rfc3339};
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

/// The event FreeScout connector `name` makes of a webhook for `event` with `body`; none for an
/// event it does not follow. Why a body makes none is said to the sender.
pub fn read(
    name: &str,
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
            let found = conversation.newest(wanted);
            if found.is_none() {
                return Err(format!("the body of {event} holds no {wanted} thread"));
            }
            found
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
