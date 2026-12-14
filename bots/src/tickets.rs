//! FreeScout's two actions: `ticket.note`, an internal note, and `ticket.reply`, which FreeScout
//! mails to the customer. Both post on the case's own conversation. See
//! `docs/bots/connectors.md` §8.1.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use anyhow::Result;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::actions::{TICKET_NOTE, TICKET_REPLY, TicketOp};
use crate::api::AppState;
use crate::config::Repo;
use crate::connectors::Connector;
use crate::drafts::deliverable;
use crate::freescout::{self, Posted};
use crate::runs::{Ran, Runner, Started};

/// What a note or a reply posts, and where: on a proposal, what the owner approves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Posting {
    /// The FreeScout connector, by its name in `connectors.json`.
    pub connector: String,
    /// The conversation's id in FreeScout's API.
    pub conversation: u64,
    /// The number FreeScout shows for it, `#1017`; none when no event named it.
    pub number: Option<u64>,
    /// Its subject, one line; none when it has none.
    pub subject: Option<String>,
    /// The customer's address a reply goes to; none for a note.
    pub to: Option<String>,
    /// The addresses a reply goes to as copies; none for a note.
    #[serde(default)]
    pub cc: Vec<String>,
    /// The addresses a reply goes to as blind copies; none for a note.
    #[serde(default)]
    pub bcc: Vec<String>,
    /// `note` or `reply`.
    pub kind: String,
    /// The text posted, as the bot wrote it.
    pub text: String,
}

impl Posting {
    fn named(&self) -> String {
        match self.number {
            Some(number) => format!("#{number}"),
            None => format!("{} {}", self.connector, self.conversation),
        }
    }

    fn about(&self) -> String {
        match &self.subject {
            Some(subject) => format!("conversation {} ({subject:?})", self.named()),
            None => format!("conversation {}", self.named()),
        }
    }

    fn copies(&self) -> String {
        let list = |label: &str, to: &[String]| match to {
            [] => None,
            to => Some(format!("{label} {}", to.join(", "))),
        };
        let listed: Vec<String> =
            [list("cc", &self.cc), list("bcc", &self.bcc)].into_iter().flatten().collect();
        match listed.as_slice() {
            [] => String::new(),
            listed => format!(" ({})", listed.join("; ")),
        }
    }
}

fn listed(value: &Value) -> Vec<String> {
    let all = value.as_array().map(Vec::as_slice).unwrap_or_default();
    all.iter().filter_map(Value::as_str).map(str::to_string).collect()
}

fn same(one: &[String], other: &[String]) -> bool {
    let folded = |list: &[String]| {
        let mut folded: Vec<String> = list.iter().map(|a| a.to_lowercase()).collect();
        folded.sort();
        folded
    };
    folded(one) == folded(other)
}

fn shown(address: Option<&str>) -> String {
    match address {
        Some(address) if deliverable(address) => address.to_string(),
        Some(_) => "an address the host does not show".to_string(),
        None => "no address".to_string(),
    }
}

/// What `op` with `text` posts on `case`: its newest FreeScout conversation, named as its
/// events name it. `Err` says why there is none.
pub fn posting(
    conn: &Connection,
    repo: &Repo,
    case: i64,
    op: TicketOp,
    text: &str,
) -> Result<std::result::Result<Posting, String>> {
    let mut query = conn.prepare(
        "SELECT e.connector, e.subject, e.data FROM case_events c JOIN events e ON e.id = c.event_id
         WHERE c.case_id = ?1 ORDER BY e.id DESC",
    )?;
    let rows = query.query_map(params![case], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?))
    })?;
    for row in rows {
        let (connector, subject, data) = row?;
        if !matches!(repo.connectors.get(&connector), Some(Connector::FreeScout(_))) {
            continue;
        }
        let Some(id) = subject
            .strip_prefix(&format!("{connector}:conversation/"))
            .and_then(|id| id.parse::<u64>().ok())
        else {
            continue;
        };
        let data: Value = serde_json::from_str(&data).unwrap_or_default();
        let number = data["conversation"]["number"].as_u64();
        let (to, cc, bcc) = match op {
            TicketOp::Note => (None, Vec::new(), Vec::new()),
            TicketOp::Reply => {
                let to = data["customer"]["email"].as_str().unwrap_or_default().to_string();
                let cc = listed(&data["conversation"]["cc"]);
                let bcc = listed(&data["conversation"]["bcc"]);
                if !std::iter::once(&to).chain(&cc).chain(&bcc).all(|a| deliverable(a)) {
                    let named = number.map_or(format!("{connector} {id}"), |n| format!("#{n}"));
                    return Ok(Err(format!(
                        "a reply on {named} would go to an address the host does not show, so \
                         the host does not post one there; a ticket.note still can"
                    )));
                }
                (Some(to), cc, bcc)
            }
        };
        return Ok(Ok(Posting {
            connector,
            conversation: id,
            number,
            subject: data["conversation"]["subject"].as_str().map(str::to_string),
            to,
            cc,
            bcc,
            kind: kind_of(op).to_string(),
            text: text.to_string(),
        }));
    }
    Ok(Err("this case has no FreeScout conversation".to_string()))
}

fn kind_of(op: TicketOp) -> &'static str {
    match op {
        TicketOp::Note => "note",
        TicketOp::Reply => "reply",
    }
}

fn thread_kind(op: TicketOp) -> &'static str {
    match op {
        TicketOp::Note => "note",
        TicketOp::Reply => "message",
    }
}

/// The runner of FreeScout's own actions.
pub struct TicketHands {
    /// The host's state.
    pub state: AppState,
    /// The folder of named secrets.
    pub secrets: PathBuf,
}

impl Runner for TicketHands {
    fn run(&self, started: Started) -> Pin<Box<dyn Future<Output = Ran> + Send>> {
        let (state, secrets) = (self.state.clone(), self.secrets.clone());
        Box::pin(async move { run(&state, &secrets, &started).await })
    }
}

fn failed(why: String) -> Ran {
    Ran {
        error: Some(why),
        ..Ran::default()
    }
}

fn stale(why: String) -> Ran {
    Ran {
        stale: true,
        error: Some(why),
        ..Ran::default()
    }
}

async fn run(state: &AppState, secrets: &Path, started: &Started) -> Ran {
    let op = match started.body["action"].as_str() {
        Some(TICKET_NOTE) => TicketOp::Note,
        Some(TICKET_REPLY) => TicketOp::Reply,
        other => return failed(format!("the freescout runner has no action {other:?}")),
    };
    let approved: Option<Posting> = serde_json::from_value(started.body["ticket"].clone()).ok();
    if op == TicketOp::Reply && approved.is_none() {
        return failed("a reply runs only as the owner approved it, and this run has none".into());
    }
    let text = match &approved {
        Some(approved) => approved.text.clone(),
        None => started.body["input"]["text"].as_str().unwrap_or_default().to_string(),
    };
    if text.trim().is_empty() {
        return failed("the run has no text".into());
    }
    let (repo, case) = (state.repo(), started.case);
    let found = {
        let (repo, text) = (repo.clone(), text.clone());
        state.db.read(move |conn| posting(conn, &repo, case, op, &text)).await
    };
    let posting = match (found, approved) {
        (Err(error), _) => return failed(format!("{error:#}")),
        (Ok(Err(why)), _) => return failed(why),
        (Ok(Ok(now)), Some(approved))
            if (&now.connector, now.conversation) != (&approved.connector, approved.conversation) =>
        {
            return stale(format!(
                "the case's conversation is {} now, not the approved {}; nothing was posted",
                now.named(),
                approved.named()
            ));
        }
        (Ok(Ok(_)), Some(approved)) => approved,
        (Ok(Ok(now)), None) => now,
    };
    let Some(Connector::FreeScout(service)) = repo.connectors.get(&posting.connector) else {
        return failed(format!("FreeScout {} is gone from connectors.json", posting.connector));
    };
    let key = match crate::hooks::secret(secrets, &service.api_key.secret) {
        Ok(key) => key,
        Err(why) => return failed(why),
    };
    let kind = thread_kind(op);
    let about = posting.about();
    let read = match freescout::conversation(service, &key, posting.conversation).await {
        Ok(read) => read,
        Err(error) => return failed(format!("reading {about}: {error:#}; nothing was posted")),
    };
    let user = service.user;
    let before = freescout::posted_before(&read, posting.conversation, user, kind, &posting.text);
    let before = match before {
        Ok(before) => before,
        Err(why) => return failed(format!("reading {about}: {why}; nothing was posted")),
    };
    if let Some(thread) = before {
        let there = format!(
            "the same {} is on {about} already, as thread {thread}; it was not posted again",
            posting.kind
        );
        return match op {
            TicketOp::Note => Ran {
                exit_code: Some(0),
                output: capitalized(&there) + ".",
                ..Ran::default()
            },
            TicketOp::Reply => stale(there),
        };
    }
    if op == TicketOp::Reply {
        let (to, cc, bcc) = freescout::recipients(&read);
        let approved = posting.to.as_deref();
        if to.as_deref().map(str::to_lowercase) != approved.map(str::to_lowercase) {
            return stale(format!(
                "a reply on {about} goes to {} now, not the approved {}; nothing was posted",
                shown(to.as_deref()),
                shown(approved)
            ));
        }
        if !same(&cc, &posting.cc) || !same(&bcc, &posting.bcc) {
            return stale(format!(
                "the copies of a reply on {about} changed since it was approved; nothing was \
                 posted"
            ));
        }
    }
    let (id, text) = (posting.conversation, &posting.text);
    let posted = freescout::post(service, &key, id, kind, text, &posting.cc, &posting.bcc).await;
    match (posted, op) {
        (Posted::Thread(thread), _) => {
            let thread = thread.map(|id| format!(" as thread {id}")).unwrap_or_default();
            let output = match op {
                TicketOp::Note => format!("Posted the note on {about}{thread}."),
                TicketOp::Reply => format!(
                    "Posted the reply{}{} on {about}{thread}. FreeScout mails it to the customer.",
                    posting.to.as_deref().map(|to| format!(" to {to}")).unwrap_or_default(),
                    posting.copies()
                ),
            };
            Ran {
                exit_code: Some(0),
                output,
                ..Ran::default()
            }
        }
        (Posted::Refused(why), _) => failed(format!("{why}; nothing was posted")),
        (Posted::Unknown(why), TicketOp::Reply) => Ran {
            error: Some(format!("{why}, after the request went out")),
            uncertain: true,
            ..Ran::default()
        },
        (Posted::Unknown(why), TicketOp::Note) => failed(format!(
            "{why}, after the request went out: whether the note was posted is unknown, and \
             running it again posts it only if it was not"
        )),
    }
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests;
