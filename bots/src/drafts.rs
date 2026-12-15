//! The mail connector's drafts. `mail.draft` saves a reply to a case's mail thread as the case's
//! draft, which the host keeps, and puts a copy in the mailbox's Drafts folder to read in a
//! mail client. The copy is a mirror: the draft is the host's, a new version replaces the copy,
//! and edits made to the copy are not read back (`connectors.md` §7).

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use async_imap::types::NameAttribute;
use futures_util::StreamExt;
use lettre::message::header::ContentType;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::api::AppState;
use crate::config::Repo;
use crate::connectors::{Connector, Mailbox};
use crate::imap::{self, within};
use crate::runs::{Ran, Runner, Started};
use crate::time::Millis;

/// The most of a thread's Message-IDs a reply carries in `References`, its last ones.
const REFERENCES_MAX: usize = 20;

/// Whom a draft answers, and how it threads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    /// The mailbox it goes out from, by its name in `connectors.json`.
    pub connector: String,
    /// The address it goes to: the mail's Reply-To, or its From.
    pub to: String,
    pub subject: String,
    /// The Message-ID of the mail it answers.
    pub in_reply_to: Option<String>,
    /// The thread's Message-IDs, the answered mail's last.
    pub references: Vec<String>,
}

/// The reply a draft on `case` makes: to the newest mail that came in on the case and was not
/// sent from the mailbox itself. `Err` says, for the bot, why there is none.
pub fn reply_of(
    conn: &Connection,
    repo: &Repo,
    case: i64,
) -> Result<std::result::Result<(Reply, Mailbox), String>> {
    let mut query = conn.prepare(
        "SELECT e.connector, e.data FROM case_events c JOIN events e ON e.id = c.event_id
         WHERE c.case_id = ?1 AND e.kind = 'mail.received'
         ORDER BY e.id DESC",
    )?;
    let rows = query.query_map([case], |row| Ok((row.get::<_, String>(0)?, row.get(1)?)))?;
    let mut seen = false;
    for row in rows {
        let (connector, data): (String, String) = row?;
        seen = true;
        let Some(Connector::Mail(mailbox)) = repo.connectors.get(&connector) else {
            continue;
        };
        let Some(address) = &mailbox.address else {
            return Ok(Err(format!(
                "mailbox {connector} has no address in connectors.json, so no reply can go out \
                 from it"
            )));
        };
        let data: Value = serde_json::from_str(&data).unwrap_or_default();
        let text = |field: &str| data[field].as_str().map(str::to_string);
        // Who sent it decides whether it is one to answer; where it asks replies to go only
        // decides where the answer goes.
        let from = text("from");
        if from.as_deref().is_none_or(|from| from.eq_ignore_ascii_case(address)) {
            continue;
        }
        let to = text("reply_to").or(from);
        let Some(to) = to.filter(|to| !to.eq_ignore_ascii_case(address)) else {
            continue;
        };
        if !deliverable(&to) || to.parse::<lettre::Address>().is_err() {
            continue;
        }
        let in_reply_to = text("message_id");
        let mut references: Vec<String> = data["references"]
            .as_array()
            .map(|ids| ids.iter().filter_map(|id| id.as_str().map(String::from)).collect())
            .unwrap_or_default();
        references.extend(in_reply_to.clone());
        references.dedup();
        let skip = references.len().saturating_sub(REFERENCES_MAX);
        references.drain(..skip);
        let reply = Reply {
            connector,
            to,
            subject: re(&text("subject").unwrap_or_default()),
            in_reply_to,
            references,
        };
        return Ok(Ok((reply, mailbox.clone())));
    }
    Ok(Err(if seen {
        "no mail on this case came from someone a reply could go to".to_string()
    } else {
        "this case has no mail, so a draft has nothing to answer".to_string()
    }))
}

/// `subject` as a reply's: `Re: ` before it, once.
pub fn re(subject: &str) -> String {
    let subject = subject.trim();
    let replied = subject
        .get(..3)
        .is_some_and(|start| start.eq_ignore_ascii_case("re:"));
    if replied {
        subject.to_string()
    } else if subject.is_empty() {
        "Re: your mail".to_string()
    } else {
        format!("Re: {subject}")
    }
}

/// The whole message of a reply from `from`: headers and `text` as plain UTF-8, lines ending in
/// CRLF. `lettre` encodes what a header cannot carry as it is.
pub fn message(
    from: &str,
    reply: &Reply,
    text: &str,
    message_id: &str,
    at: Millis,
) -> Result<Vec<u8>> {
    let mut builder = lettre::Message::builder()
        .from(from.parse().context("the mailbox's address")?)
        .to(reply.to.parse().context("the address the reply goes to")?)
        .subject(reply.subject.clone())
        .message_id(Some(format!("<{message_id}>")))
        .date(UNIX_EPOCH + Duration::from_millis(u64::try_from(at).unwrap_or_default()))
        .header(ContentType::TEXT_PLAIN);
    if let Some(id) = &reply.in_reply_to {
        builder = builder.in_reply_to(format!("<{id}>"));
    }
    if !reply.references.is_empty() {
        let ids: Vec<String> = reply.references.iter().map(|id| format!("<{id}>")).collect();
        builder = builder.references(ids.join(" "));
    }
    let body = text.replace("\r\n", "\n").replace('\r', "\n").replace('\n', "\r\n");
    Ok(builder.body(body)?.formatted())
}

/// The case's draft as the host keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    pub version: i64,
    /// The Message-ID of this version, `cs-draft-c<case>-v<version>@<domain>`: the copy in
    /// Drafts is found by it.
    pub message_id: String,
}

/// Saves `text` as `case`'s draft, replacing the one before as its next version, made by run
/// `run`.
pub fn save(
    conn: &Connection,
    case: i64,
    run: i64,
    reply: &Reply,
    domain: &str,
    text: &str,
    now: Millis,
) -> Result<Saved> {
    save_by(conn, case, Some(run), reply, domain, text, now)
}

/// A draft the owner edited, saved: its version, the mailbox it goes out from, and the message
/// its copy in Drafts is.
pub type Edited = (Saved, Mailbox, Vec<u8>);

/// A draft the owner edited: the next version of `case`'s draft, to whom the one before went,
/// with `text`, and the message its copy in Drafts is, from the mailbox it goes out from. The
/// edit is of draft `shown`, the one the owner's proposal showed: once the bot drafted again,
/// the draft may answer someone else. `Err` says why there is none to edit, which is also so
/// while a send of the draft is on its way or its outcome is unsettled: the mark that it went
/// is kept by its version.
pub fn edit(
    conn: &Connection,
    repo: &Repo,
    case: i64,
    shown: i64,
    text: &str,
    now: Millis,
) -> Result<std::result::Result<Edited, String>> {
    let Some(before) = current(conn, case)? else {
        return Ok(Err("this case has no draft to edit".into()));
    };
    if before.version != shown {
        return Ok(Err(format!(
            "the proposal shows draft {shown}, and the case's draft is draft {} now; edit the \
             proposal that shows it",
            before.version
        )));
    }
    if before.sent_run.is_some() {
        return Ok(Err(format!("draft {} went out already", before.version)));
    }
    let sending: Option<i64> = conn
        .query_row(
            "SELECT id FROM runs WHERE case_id = ?1 AND action = ?3
               AND status IN ('queued', 'running')
               AND json_extract(body, '$.mail.draft') = ?2 LIMIT 1",
            params![case, before.version, crate::actions::MAIL_SEND],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(run) = sending {
        return Ok(Err(format!(
            "draft {} is on its way, with {}",
            before.version,
            crate::runs::run_ref(run)
        )));
    }
    if let Some(why) = crate::sending::held_back(conn, case, before.version, None)? {
        return Ok(Err(why));
    }
    let Some(Connector::Mail(mailbox)) = repo.connectors.get(&before.reply.connector) else {
        return Ok(Err(format!("mailbox {} is gone from connectors.json",
                              before.reply.connector)));
    };
    let Some(from) = mailbox.address.clone() else {
        return Ok(Err(format!("mailbox {} has no address", before.reply.connector)));
    };
    let domain = from.rsplit_once('@').map_or("localhost", |(_, d)| d);
    let saved = save_by(conn, case, None, &before.reply, domain, text, now)?;
    let bytes = message(&from, &before.reply, text, &saved.message_id, now)?;
    Ok(Ok((saved, mailbox.clone(), bytes)))
}

/// Saves the next version of `case`'s draft: `run`'s, or the owner's edit without one.
fn save_by(
    conn: &Connection,
    case: i64,
    run: Option<i64>,
    reply: &Reply,
    domain: &str,
    text: &str,
    now: Millis,
) -> Result<Saved> {
    let before: Option<i64> = conn
        .query_row("SELECT version FROM drafts WHERE case_id = ?1", [case], |row| row.get(0))
        .optional()?;
    let version = before.unwrap_or(0) + 1;
    let message_id = format!("cs-draft-c{case}-v{version}@{domain}");
    conn.execute(
        "INSERT INTO drafts (case_id, connector, version, message_id, reply, text, updated_at,
                             run_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT (case_id) DO UPDATE SET connector = ?2, version = ?3, message_id = ?4,
             reply = ?5, text = ?6, updated_at = ?7, mirrored_at = NULL, mirror_error = NULL,
             run_id = ?8, sent_at = NULL, sent_run = NULL, tidied_at = NULL",
        params![
            case,
            reply.connector,
            version,
            message_id,
            serde_json::to_string(reply)?,
            text,
            now,
            run
        ],
    )?;
    Ok(Saved { version, message_id })
}

/// The case's draft as it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Current {
    pub version: i64,
    pub reply: Reply,
    pub text: String,
    /// The run that sent this version, or whose send the owner said took effect.
    pub sent_run: Option<i64>,
}

/// `case`'s draft, if it has one.
pub fn current(conn: &Connection, case: i64) -> Result<Option<Current>> {
    let row: Option<(i64, String, String, Option<i64>)> = conn
        .query_row(
            "SELECT version, reply, text, sent_run FROM drafts WHERE case_id = ?1",
            [case],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((version, reply, text, sent_run)) = row else {
        return Ok(None);
    };
    let reply: Reply = serde_json::from_str(&reply)?;
    Ok(Some(Current { version, reply, text, sent_run }))
}

/// What a `mail.draft` run saved: to whom, which version, and what the host said of its send.
type SavedBy = (Reply, Saved, Option<String>);

/// The draft run `run` saved, also once a newer one or the owner's edit took its place.
fn saved_by(conn: &Connection, run: i64) -> Result<Option<SavedBy>> {
    let row: Option<(i64, String, String, Option<String>)> = conn
        .query_row(
            "SELECT version, message_id, reply, send FROM draft_runs WHERE run_id = ?1",
            [run],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((version, message_id, reply, send)) = row else {
        return Ok(None);
    };
    let reply: Reply = serde_json::from_str(&reply)?;
    Ok(Some((reply, Saved { version, message_id }, send)))
}

/// Records that run `run` saved `saved` on `case`, and what the host said of its send.
fn record_run(
    conn: &Connection,
    case: i64,
    run: i64,
    (reply, saved, send): (&Reply, &Saved, Option<&str>),
) -> Result<()> {
    conn.execute(
        "INSERT INTO draft_runs (run_id, case_id, version, message_id, reply, send)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![run, case, saved.version, saved.message_id, serde_json::to_string(reply)?, send],
    )?;
    Ok(())
}

/// Records that run `run` sent `version` of `case`'s draft, or that the owner said it did.
pub fn sent(conn: &Connection, case: i64, version: i64, run: i64, now: Millis) -> Result<()> {
    conn.execute(
        "UPDATE drafts SET sent_at = ?3, sent_run = ?4 WHERE case_id = ?1 AND version = ?2",
        params![case, version, now, run],
    )?;
    Ok(())
}

/// Records that the copies of `case`'s sent draft, `version`, are out of the mailbox's Drafts.
pub fn tidied(conn: &Connection, case: i64, version: i64, now: Millis) -> Result<()> {
    conn.execute(
        "UPDATE drafts SET tidied_at = ?3 WHERE case_id = ?1 AND version = ?2",
        params![case, version, now],
    )?;
    Ok(())
}

/// Whether the host sends to `address`: a dot-atom local part and a host name of at least two
/// labels, so no quoted local part, no address literal and nothing that reads as two addresses.
pub fn deliverable(address: &str) -> bool {
    let Some((local, host)) = address.split_once('@') else {
        return false;
    };
    let atext = |c: char| c.is_alphanumeric() || "!#$%&'*+-/=?^_`{|}~".contains(c);
    let label = |label: &str| {
        !label.is_empty()
            && label.chars().count() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.chars().all(|c| c.is_alphanumeric() || c == '-')
    };
    address.chars().count() <= 254
        && local.chars().count() <= 64
        && local.split('.').all(|atom| !atom.is_empty() && atom.chars().all(atext))
        && host.split('.').count() >= 2
        && host.split('.').all(label)
}

/// Records how the copy of `version` of `case`'s draft fared, unless a newer version replaced
/// it meanwhile.
pub fn mirrored(
    conn: &Connection,
    case: i64,
    version: i64,
    error: Option<&str>,
    now: Millis,
) -> Result<()> {
    conn.execute(
        "UPDATE drafts SET mirrored_at = ?3, mirror_error = ?4 WHERE case_id = ?1 AND version = ?2",
        params![case, version, error.is_none().then_some(now), error],
    )?;
    Ok(())
}

/// The runner of the mail connector's own actions.
pub struct MailHands {
    /// The host's state.
    pub state: AppState,
    /// The folder of named secrets.
    pub secrets: PathBuf,
}

impl Runner for MailHands {
    fn run(&self, started: Started) -> Pin<Box<dyn Future<Output = Ran> + Send>> {
        let (state, secrets) = (self.state.clone(), self.secrets.clone());
        Box::pin(async move {
            match started.body["action"].as_str() {
                Some(crate::actions::MAIL_DRAFT) => draft(&state, &secrets, &started).await,
                Some(crate::actions::MAIL_SEND) => {
                    crate::sending::send(&state, &secrets, &started).await
                }
                other => Ran {
                    error: Some(format!("the mail runner has no action {other:?}")),
                    ..Ran::default()
                },
            }
        })
    }
}

async fn draft(state: &AppState, secrets: &Path, started: &Started) -> Ran {
    let failed = |why: String| Ran {
        error: Some(why),
        ..Ran::default()
    };
    let Some(text) = started.body["input"]["text"].as_str().map(str::to_string) else {
        return failed("the run has no text".into());
    };
    let (repo, case, run, now) = (state.repo(), started.case, started.id, state.now());
    let made = state
        .db
        .write(move |tx| {
            // A run retried after a restart finishes the draft it saved, to whom it saved it:
            // its text was written for that mail, whatever came in since. A draft that took
            // its place meanwhile, the owner's edit too, stays.
            if let Some((reply, saved, send)) = saved_by(tx, run)? {
                let Some(Connector::Mail(mailbox)) = repo.connectors.get(&reply.connector) else {
                    return Ok(Err(format!("mailbox {} is gone from connectors.json",
                                          reply.connector)));
                };
                let from = mailbox.address.clone().unwrap_or_default();
                let bytes = message(&from, &reply, &text, &saved.message_id, now)?;
                return Ok(Ok((reply, mailbox.clone(), saved, bytes, send)));
            }
            let (reply, mailbox) = match reply_of(tx, &repo, case)? {
                Ok(found) => found,
                Err(why) => return Ok(Err(why)),
            };
            // reply_of answers only for a mailbox with an address.
            let from = mailbox.address.clone().unwrap_or_default();
            let domain = from.rsplit_once('@').map_or("localhost", |(_, d)| d).to_string();
            let saved = save(tx, case, run, &reply, &domain, &text, now)?;
            let bytes = message(&from, &reply, &text, &saved.message_id, now)?;
            // In the same transaction: a draft is never saved without its send asked.
            let send = crate::sending::propose_send(tx, &repo, case, now)?;
            record_run(tx, case, run, (&reply, &saved, send.as_deref()))?;
            Ok(Ok((reply, mailbox, saved, bytes, send)))
        })
        .await;
    let (reply, mailbox, saved, bytes, send) = match made {
        Ok(Ok(made)) => made,
        Ok(Err(why)) => return failed(why),
        Err(error) => return failed(format!("{error:#}")),
    };
    let send = send.map(|send| format!(" {send}")).unwrap_or_default();
    let Some(copy) = mirror_current(state, secrets, &mailbox, case, saved.version, &bytes).await
    else {
        return Ran {
            exit_code: Some(0),
            output: format!(
                "Saved draft {} of the reply to {} ({:?}); nothing is sent. It was replaced or \
                 sent before its copy went to Drafts, so it has none.{send}",
                saved.version, reply.to, reply.subject
            ),
            ..Ran::default()
        };
    };
    let error = copy.as_ref().err().map(|error| format!("{error:#}"));
    let (version, logged) = (saved.version, error.clone());
    let now = state.now();
    let recorded = state
        .db
        .write(move |tx| mirrored(tx, case, version, logged.as_deref(), now))
        .await;
    if let Err(error) = recorded {
        eprintln!("codescope-bots: recording a draft's copy: {error:#}");
    }
    let saved_line = format!(
        "Saved draft {} of the reply to {} ({:?}); nothing is sent.",
        saved.version, reply.to, reply.subject
    );
    let output = match copy {
        Ok(folder) => format!("{saved_line} A copy is in {folder}.{send}"),
        Err(_) => format!(
            "{saved_line} The copy in Drafts failed: {}{send}",
            error.unwrap_or_default()
        ),
    };
    Ran {
        exit_code: Some(0),
        output,
        ..Ran::default()
    }
}

/// [`mirror`] in the host's turn at Drafts, while version `version` is still `case`'s draft and
/// unsent; None, and no login, once it is not. In that turn, and only after a send marked its
/// draft sent, does the send take the copies out ([`AppState::drafts_turn`]), so a late copy
/// never lands after a newer one or after the draft went.
pub async fn mirror_current(
    state: &AppState,
    secrets: &Path,
    mailbox: &Mailbox,
    case: i64,
    version: i64,
    bytes: &[u8],
) -> Option<Result<String>> {
    let _turn = state.drafts_turn().await;
    match state.db.read(move |conn| current(conn, case)).await {
        Ok(Some(draft)) if draft.version == version && draft.sent_run.is_none() => {}
        Ok(_) => return None,
        Err(error) => return Some(Err(error)),
    }
    Some(mirror(secrets, mailbox, case, version, bytes).await)
}

/// Puts `bytes`, version `version` of `case`'s draft, in the mailbox's Drafts folder, and takes
/// the copies of its earlier versions out; returns the folder's name.
pub async fn mirror(
    secrets: &Path,
    mailbox: &Mailbox,
    case: i64,
    version: i64,
    bytes: &[u8],
) -> Result<String> {
    let mut session = imap::login(secrets, mailbox).await?;
    let folder = special_folder(&mut session, NameAttribute::Drafts, "\\Drafts").await?;
    within(session.append(&folder, Some("(\\Draft \\Seen)"), None, bytes))
        .await?
        .with_context(|| format!("appending to {folder:?}"))?;
    let domain = message_id(bytes).and_then(|id| id.rsplit_once('@').map(|(_, d)| d.to_string()));
    if let Some(domain) = domain {
        take_out(&mut session, &folder, case, &domain, Some(version)).await?;
    }
    let _ = within(session.logout()).await;
    Ok(folder)
}

/// Puts `bytes`, a message the host sent, in the mailbox's Sent folder, flagged `\Seen`; returns
/// the folder's name.
pub async fn file_in_sent(secrets: &Path, mailbox: &Mailbox, bytes: &[u8]) -> Result<String> {
    let mut session = imap::login(secrets, mailbox).await?;
    let sent = special_folder(&mut session, NameAttribute::Sent, "\\Sent").await?;
    within(session.append(&sent, Some("(\\Seen)"), None, bytes))
        .await?
        .with_context(|| format!("appending to {sent:?}"))?;
    let _ = within(session.logout()).await;
    Ok(sent)
}

/// Takes every copy of `case`'s draft, made with Message-IDs at `domain`, out of the mailbox's
/// Drafts, where a mail client would offer to send it again; returns the folder's name.
pub async fn clear_drafts(
    secrets: &Path,
    mailbox: &Mailbox,
    case: i64,
    domain: &str,
) -> Result<String> {
    let mut session = imap::login(secrets, mailbox).await?;
    let drafts = special_folder(&mut session, NameAttribute::Drafts, "\\Drafts").await?;
    take_out(&mut session, &drafts, case, domain, None).await?;
    let _ = within(session.logout()).await;
    Ok(drafts)
}

/// Whether the copy of draft `found` leaves Drafts when `keep` goes in: an older one does, a
/// newer one stays, as one mirrored before this one finished; with no `keep`, every one.
fn older_copy(found: i64, keep: Option<i64>) -> bool {
    keep.is_none_or(|keep| found < keep)
}

/// Takes the copies of `case`'s draft out of `folder`, every version older than `keep`.
async fn take_out(
    session: &mut imap::Session,
    folder: &str,
    case: i64,
    domain: &str,
    keep: Option<i64>,
) -> Result<()> {
    within(session.select(folder)).await??;
    // HEADER matches a part of the field, so a match is only a candidate: each one's whole
    // Message-ID must be one this host made for this case's draft.
    let search = format!("HEADER Message-ID \"cs-draft-c{case}-v\"");
    let candidates = within(session.uid_search(search)).await??;
    let mut stale = Vec::new();
    if !candidates.is_empty() {
        let set: Vec<String> = candidates.iter().map(u32::to_string).collect();
        let query = "(UID BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)])";
        let headers = within(async {
            let mut found = Vec::new();
            let mut fetched = session.uid_fetch(set.join(","), query).await?;
            while let Some(message) = fetched.next().await {
                let message = message?;
                if let (Some(uid), Some(header)) = (message.uid, message.header()) {
                    found.push((uid, header.to_vec()));
                }
            }
            Ok::<_, async_imap::error::Error>(found)
        })
        .await??;
        for (uid, header) in headers {
            if let Some(found) = message_id(&header).and_then(|id| version_of(&id, case, domain))
                && older_copy(found, keep)
            {
                stale.push(uid.to_string());
            }
        }
    }
    if !stale.is_empty() {
        let set = stale.join(",");
        let uidplus = within(session.capabilities()).await??.has_str("UIDPLUS");
        within(drain(session.uid_store(&set, "+FLAGS.SILENT (\\Deleted)"))).await??;
        // Without UIDPLUS an EXPUNGE would take every message marked deleted, the owner's too,
        // so the old copies stay marked for the owner's client to remove.
        if uidplus {
            within(async {
                let gone = session.uid_expunge(&set).await?;
                let mut gone = std::pin::pin!(gone);
                while let Some(uid) = gone.next().await {
                    uid?;
                }
                Ok::<_, async_imap::error::Error>(())
            })
            .await??;
        }
    }
    Ok(())
}

/// The Message-ID of the message or header block `bytes`.
fn message_id(bytes: &[u8]) -> Option<String> {
    let parsed = mail_parser::MessageParser::default().parse_headers(bytes)?;
    parsed.message_id().map(str::to_string)
}

/// The version `id` names when it is exactly `cs-draft-c<case>-v<version>@<domain>`.
fn version_of(id: &str, case: i64, domain: &str) -> Option<i64> {
    let rest = id.strip_prefix(&format!("cs-draft-c{case}-v"))?;
    let (version, at) = rest.split_once('@')?;
    let digits = !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit());
    (digits && at.eq_ignore_ascii_case(domain)).then(|| version.parse().ok())?
}

async fn drain<S, T>(
    started: impl Future<Output = async_imap::error::Result<S>>,
) -> async_imap::error::Result<()>
where
    S: futures_util::Stream<Item = async_imap::error::Result<T>> + Unpin,
{
    let mut stream = started.await?;
    while let Some(item) = stream.next().await {
        item?;
    }
    Ok(())
}

/// The folder the server marks with `attribute` (RFC 6154), which reads `shown`.
async fn special_folder(
    session: &mut imap::Session,
    attribute: NameAttribute<'static>,
    shown: &str,
) -> Result<String> {
    let names: Vec<String> = within(async {
        let mut names = Vec::new();
        let mut listed = session.list(Some(""), Some("*")).await?;
        while let Some(name) = listed.next().await {
            let name = name?;
            if name.attributes().contains(&attribute) {
                names.push(name.name().to_string());
            }
        }
        Ok::<_, async_imap::error::Error>(names)
    })
    .await??;
    names
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("the mailbox has no folder marked {shown}"))
}

/// What a case's draft is now, for a view: its reply, text, version and how its copy fared.
pub fn of(conn: &Connection, case: i64) -> Result<Option<Value>> {
    let row = conn
        .query_row(
            "SELECT version, reply, text, updated_at, mirrored_at, mirror_error, sent_at, sent_run
             FROM drafts WHERE case_id = ?1",
            [case],
            |row| {
                Ok((
                    (row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?),
                    (row.get::<_, i64>(3)?, row.get::<_, Option<i64>>(4)?),
                    row.get::<_, Option<String>>(5)?,
                    (row.get::<_, Option<i64>>(6)?, row.get::<_, Option<i64>>(7)?),
                ))
            },
        )
        .optional()?;
    Ok(row.map(|((version, reply, text), (updated, mirrored), error, (sent, by))| {
        let reply: Value = serde_json::from_str(&reply).unwrap_or_default();
        json!({ "version": version, "reply": reply, "text": text, "updated_at": updated,
                "mirrored_at": mirrored, "mirror_error": error, "sent_at": sent,
                "sent_by": by.map(crate::runs::run_ref) })
    }))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;

    use tempfile::TempDir;

    use super::*;
    use crate::config::tests::write_repo;
    use crate::db::Db;

    const CONNECTORS: &str = r#"{
      "support": { "type": "mail", "imap": { "host": "127.0.0.1", "port": 1, "tls": false },
                   "user": "bot", "password": { "secret": "mail-password" },
                   "address": "support@example.com", "authserv_id": "mx.example.com" },
      "info": { "type": "mail", "imap": { "host": "imap.example.com" }, "user": "info",
                "password": { "secret": "mail-password" }, "authserv_id": "mx.example.com" }
    }"#;

    struct Host {
        _dir: TempDir,
        state: AppState,
        secrets: PathBuf,
    }

    fn host() -> Host {
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        write_repo(&repo_dir);
        std::fs::write(repo_dir.join("connectors.json"), CONNECTORS).unwrap();
        let secrets = dir.path().join("secrets");
        std::fs::create_dir_all(&secrets).unwrap();
        std::fs::write(secrets.join("mail-password"), "pw").unwrap();
        let repo = Repo::load(&repo_dir).unwrap();
        let db = Db::open(&dir.path().join("host.db")).unwrap();
        let state = AppState::new(db, repo, Arc::new(|| 1_000));
        Host {
            _dir: dir,
            state,
            secrets,
        }
    }

    /// Case 1, with each of `mails` as a `mail.received` event on it, oldest first.
    pub(crate) fn case_with(conn: &Connection, mails: &[(&str, Value)]) {
        conn.execute(
            "INSERT INTO cases (id, bot, kind, title, status, priority, opened_at, updated_at)
             VALUES (1, 'sentinel', 'support', 'a mail', 'open', 'normal', 0, 0)",
            [],
        )
        .unwrap();
        for (index, (connector, data)) in mails.iter().enumerate() {
            conn.execute(
                "INSERT INTO events (connector, external_id, kind, subject, origin, occurred_at,
                                     received_at, title, body, data)
                 VALUES (?1, ?2, 'mail.received', ?3, 'outsider', '', 0, 't', 'b', ?4)",
                params![
                    connector,
                    format!("uid/1/{index}"),
                    format!("{connector}:thread/t"),
                    data.to_string()
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO case_events (case_id, bot, event_id, priority)
                 VALUES (1, 'sentinel', last_insert_rowid(), 'normal')",
                [],
            )
            .unwrap();
        }
    }

    async fn reply(
        host: &Host,
        mails: Vec<(&'static str, Value)>,
    ) -> std::result::Result<Reply, String> {
        let repo = host.state.repo();
        host.state
            .db
            .write(move |tx| {
                case_with(tx, &mails);
                Ok(reply_of(tx, &repo, 1)?.map(|(reply, _)| reply))
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_draft_answers_the_newest_mail_from_outside_where_it_asks_replies_to_go() {
        let host = host();
        let first = json!({ "from": "ann@customer.example", "message_id": "1@c",
                            "subject": "Invoice 2026-118", "references": [] });
        let second = json!({ "from": "ann@customer.example", "reply_to": "billing@customer.example",
                             "message_id": "3@c", "subject": "RE: Invoice 2026-118",
                             "references": ["1@c", "2@example.com"] });
        // The mailbox's own copy of a reply it sent is no one to answer.
        let own = json!({ "from": "support@example.com", "message_id": "4@example.com",
                          "subject": "Re: Invoice",
                          "references": ["1@c", "2@example.com", "3@c"] });
        let reply = reply(&host, vec![("support", first), ("support", second), ("support", own)])
            .await
            .unwrap();
        assert_eq!(reply.to, "billing@customer.example");
        assert_eq!(reply.subject, "RE: Invoice 2026-118");
        assert_eq!(reply.in_reply_to.as_deref(), Some("3@c"));
        assert_eq!(reply.references, ["1@c", "2@example.com", "3@c"]);
        assert_eq!(reply.connector, "support");
    }

    #[tokio::test]
    async fn a_mail_the_mailbox_sent_itself_is_not_answered_whatever_its_reply_to_says() {
        let customer = json!({ "from": "ann@customer.example", "message_id": "1@c",
                               "subject": "s" });
        let own = json!({ "from": "support@example.com", "reply_to": "bob@elsewhere.example",
                          "message_id": "2@example.com", "subject": "Re: s" });
        let reply = reply(&host(), vec![("support", customer), ("support", own)]).await.unwrap();
        assert_eq!(reply.to, "ann@customer.example");
        assert_eq!(reply.in_reply_to.as_deref(), Some("1@c"));
    }

    #[tokio::test]
    async fn without_a_mail_or_an_address_to_send_from_there_is_no_draft() {
        let none = reply(&host(), vec![]).await.unwrap_err();
        assert!(none.contains("no mail"), "{none}");
        let info = json!({ "from": "ann@customer.example", "message_id": "1@c", "subject": "s" });
        let unaddressed = reply(&host(), vec![("info", info)]).await.unwrap_err();
        assert!(unaddressed.contains("info has no address"), "{unaddressed}");
        let own = json!({ "from": "support@example.com", "message_id": "1@c", "subject": "s" });
        let only_own = reply(&host(), vec![("support", own)]).await.unwrap_err();
        assert!(only_own.contains("no mail on this case came from someone"), "{only_own}");
    }

    /// Against the lab's Dovecot, named by `CS_MAIL_LAB` (`127.0.0.1:1143`, user `bot`, password
    /// `lab-pw-1`): `cargo test -- --ignored drafts`.
    #[tokio::test]
    #[ignore]
    async fn the_copy_in_a_real_mailboxs_drafts_is_replaced_by_the_next_version() {
        let lab = std::env::var("CS_MAIL_LAB").expect("CS_MAIL_LAB names the lab's IMAP server");
        let (host, port) = lab.rsplit_once(':').unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("lab-mail"), "lab-pw-1").unwrap();
        let mailbox: Mailbox = serde_json::from_value(json!({
            "imap": { "host": host, "port": port.parse::<u16>().unwrap(), "tls": false },
            "user": "bot", "password": { "secret": "lab-mail" },
            "address": "support@example.com", "authserv_id": "mx.example.com"
        }))
        .unwrap();
        let case = 1_000 + i64::from(std::process::id());
        let reply = Reply {
            connector: "support".into(),
            to: "ann@customer.example".into(),
            subject: "Re: lab".into(),
            in_reply_to: Some("1@c".into()),
            references: vec!["1@c".into()],
        };
        // Someone else's draft, whose Message-ID holds this case's pattern.
        let foreign = format!(
            "Message-ID: <other-cs-draft-c{case}-v1@example.com>\r\nSubject: mine\r\n\r\nx\r\n"
        );
        let mut session = imap::login(dir.path(), &mailbox).await.unwrap();
        session.append("Drafts", Some("(\\Draft)"), None, foreign).await.unwrap();
        session.logout().await.unwrap();
        for version in 1..=2 {
            let id = format!("cs-draft-c{case}-v{version}@example.com");
            let bytes = message("support@example.com", &reply, "words", &id, 0).unwrap();
            let folder = mirror(dir.path(), &mailbox, case, version, &bytes).await.unwrap();
            assert_eq!(folder, "Drafts");
        }
        let mut session = imap::login(dir.path(), &mailbox).await.unwrap();
        session.select("Drafts").await.unwrap();
        let every = format!("HEADER Message-ID \"cs-draft-c{case}-\"");
        let left = session.uid_search(every).await.unwrap();
        let second = format!("HEADER Message-ID \"cs-draft-c{case}-v2@\"");
        let second = session.uid_search(second).await.unwrap();
        let ours = |uids: &std::collections::HashSet<u32>| {
            uids.is_subset(&left) && !uids.is_empty()
        };
        assert!(ours(&second), "the second version's copy is there");
        let foreign = format!("HEADER Message-ID \"<other-cs-draft-c{case}-v1@\"");
        let foreign = session.uid_search(foreign).await.unwrap();
        assert!(ours(&foreign), "someone else's draft is left alone");
        assert_eq!(left.len(), 2, "the first version's copy is gone");
    }

    /// The owner's edit is the draft after the bot's, to the same reply, and no run's; a case
    /// without a draft, or whose draft went out, has none to edit, so an edit never clears
    /// the mark that keeps a sent draft from going twice.
    #[tokio::test]
    async fn the_owner_edits_the_next_version_but_not_a_draft_that_went_out() {
        let host = host();
        let repo = host.state.repo();
        let edited = host
            .state
            .db
            .write(move |tx| {
                let mail = json!({ "from": "ann@customer.example", "message_id": "1@c",
                                   "subject": "Invoice" });
                case_with(tx, &[("support", mail)]);
                let none = edit(tx, &repo, 1, 1, "Mine.", 2_000)?.unwrap_err();
                let (reply, _) = reply_of(tx, &repo, 1)?.unwrap();
                save(tx, 1, 7, &reply, "example.com", "The bot's.", 1_500)?;
                let (saved, mailbox, bytes) =
                    edit(tx, &repo, 1, 1, "Mine.\n", 2_000)?.unwrap();
                let draft = current(tx, 1)?.unwrap();
                let run: Option<i64> =
                    tx.query_row("SELECT run_id FROM drafts WHERE case_id = 1", [], |r| r.get(0))?;
                tx.execute("UPDATE drafts SET sent_run = 9 WHERE case_id = 1", [])?;
                let sent = edit(tx, &repo, 1, 2, "Later.", 3_000)?.unwrap_err();
                let left = current(tx, 1)?.unwrap();
                Ok((none, saved, mailbox, bytes, (draft, run), reply, sent, left))
            })
            .await
            .unwrap();
        let (none, saved, mailbox, bytes, (draft, run), reply, sent, left) = edited;
        assert!(none.contains("no draft"), "{none}");
        assert_eq!((saved.version, draft.version), (2, 2));
        assert_eq!(saved.message_id, "cs-draft-c1-v2@example.com");
        assert_eq!((draft.text.as_str(), run), ("Mine.\n", None), "the owner's, no run's");
        assert_eq!(draft.reply, reply, "to whom the bot's went");
        assert_eq!(mailbox.address.as_deref(), Some("support@example.com"));
        let bytes = String::from_utf8(bytes).unwrap();
        assert!(bytes.contains("Message-ID: <cs-draft-c1-v2@example.com>"), "{bytes}");
        assert!(bytes.contains("To: ann@customer.example") && bytes.contains("Mine."), "{bytes}");
        assert!(sent.contains("draft 2 went out already"), "{sent}");
        assert_eq!((left.version, left.sent_run), (2, Some(9)), "the sent mark stays");
    }

    /// A send of the draft that is on its way, or whose outcome is unknown and not settled as
    /// not sent, holds the draft: an edit would take the mark that it went off the version.
    #[tokio::test]
    async fn a_draft_whose_send_is_on_its_way_or_unknown_is_not_edited() {
        let host = host();
        let repo = host.state.repo();
        let refused = host
            .state
            .db
            .write(move |tx| {
                let mail = json!({ "from": "ann@customer.example", "message_id": "1@c",
                                   "subject": "Invoice" });
                case_with(tx, &[("support", mail)]);
                let (reply, _) = reply_of(tx, &repo, 1)?.unwrap();
                save(tx, 1, 7, &reply, "example.com", "The bot's.", 1_500)?;
                tx.execute(
                    "INSERT INTO runs (case_id, bot, action, body, runner, idempotent, status,
                                       queued_at, kind)
                     VALUES (1, 'sentinel', 'mail.send', '{\"mail\":{\"draft\":1}}', 'mail',
                             0, 'running', 0, 'action')",
                    [],
                )?;
                let running = edit(tx, &repo, 1, 1, "Mine.", 2_000)?.unwrap_err();
                tx.execute("UPDATE runs SET status = 'unknown'", [])?;
                let unknown = edit(tx, &repo, 1, 1, "Mine.", 2_000)?.unwrap_err();
                tx.execute("UPDATE runs SET status = 'failed'", [])?;
                let failed = edit(tx, &repo, 1, 1, "Mine.", 2_000)?.map(|(saved, ..)| saved);
                Ok((running, unknown, failed))
            })
            .await
            .unwrap();
        let (running, unknown, failed) = refused;
        assert!(running.contains("on its way"), "{running}");
        assert!(unknown.contains("outcome is unknown"), "{unknown}");
        assert_eq!(failed.map(|saved| saved.version), Ok(2), "a failed send held nothing");
    }

    /// A copy goes to Drafts only while its version is the case's draft, unsent: a late one, of
    /// a draft replaced or sent since, never logs in (the test's server, on port 1, would fail).
    #[tokio::test]
    async fn only_the_current_unsent_draft_is_copied_to_drafts() {
        let host = host();
        let repo = host.state.repo();
        host.state
            .db
            .write(move |tx| {
                let mail = json!({ "from": "ann@customer.example", "message_id": "1@c",
                                   "subject": "Invoice" });
                case_with(tx, &[("support", mail)]);
                let (reply, _) = reply_of(tx, &repo, 1)?.unwrap();
                save(tx, 1, 7, &reply, "example.com", "One.", 1_000)?;
                save(tx, 1, 8, &reply, "example.com", "Two.", 1_100)?;
                Ok(())
            })
            .await
            .unwrap();
        let repo = host.state.repo();
        let Some(Connector::Mail(mailbox)) = repo.connectors.get("support") else {
            panic!("the test's mailbox");
        };
        let (state, secrets) = (&host.state, &host.secrets);
        let replaced = mirror_current(state, secrets, mailbox, 1, 1, b"x").await;
        assert!(replaced.is_none(), "draft 1 was replaced by draft 2: {replaced:?}");
        let current = mirror_current(state, secrets, mailbox, 1, 2, b"x").await;
        assert!(matches!(current, Some(Err(_))), "draft 2 is copied: {current:?}");
        host.state
            .db
            .write(|tx| Ok(tx.execute("UPDATE drafts SET sent_run = 9", [])?))
            .await
            .unwrap();
        let sent = mirror_current(state, secrets, mailbox, 1, 2, b"x").await;
        assert!(sent.is_none(), "draft 2 went out: {sent:?}");
    }

    #[test]
    fn a_copy_older_than_the_one_kept_leaves_drafts_and_a_newer_one_stays() {
        assert!(older_copy(1, Some(2)));
        assert!(!older_copy(2, Some(2)), "the one kept");
        assert!(!older_copy(3, Some(2)), "a newer one, mirrored before this");
        assert!(older_copy(3, None), "every copy, once the draft went out");
    }

    #[test]
    fn only_a_message_id_this_host_made_for_the_case_names_a_version() {
        assert_eq!(version_of("cs-draft-c41-v3@example.com", 41, "example.com"), Some(3));
        assert_eq!(version_of("cs-draft-c41-v3@EXAMPLE.com", 41, "example.com"), Some(3));
        for other in [
            "other-cs-draft-c41-v1@example.com",
            "cs-draft-c41-v1@example.com.evil",
            "cs-draft-c41-v1x@example.com",
            "cs-draft-c41-v@example.com",
            "cs-draft-c410-v1@example.com",
        ] {
            assert_eq!(version_of(other, 41, "example.com"), None, "{other}");
        }
        let header = b"Message-ID: <cs-draft-c41-v3@example.com>\r\n\r\n";
        assert_eq!(message_id(header).as_deref(), Some("cs-draft-c41-v3@example.com"));
    }

    #[test]
    fn a_replys_subject_starts_with_re_once() {
        assert_eq!(re("Invoice"), "Re: Invoice");
        assert_eq!(re("re: Invoice"), "re: Invoice");
        assert_eq!(re("  "), "Re: your mail");
        assert_eq!(re("Ré"), "Re: Ré");
    }

    #[test]
    fn a_draft_threads_and_its_customers_subject_cannot_add_a_header() {
        let reply = Reply {
            connector: "support".into(),
            to: "ann@customer.example".into(),
            subject: "Re: hi\r\nBcc: all@evil.example".into(),
            in_reply_to: Some("3@c".into()),
            references: vec!["1@c".into(), "3@c".into()],
        };
        let text = "Dear Ann,\n\nThe VAT changed on 1 December — a corrected invoice follows.\n";
        let bytes = message("support@example.com", &reply, text, "cs-draft-c1-v1@example.com", 0)
            .unwrap();
        let read = mail_parser::MessageParser::default().parse(&bytes).unwrap();
        assert!(read.header_raw("Bcc").is_none(), "{}", String::from_utf8_lossy(&bytes));
        assert_eq!(read.subject(), Some("Re: hi\r\nBcc: all@evil.example"));
        assert_eq!(read.message_id(), Some("cs-draft-c1-v1@example.com"));
        assert_eq!(read.in_reply_to().as_text(), Some("3@c"));
        let references = read.references().as_text_list().unwrap();
        assert_eq!(references, ["1@c", "3@c"]);
        let to = read.to().and_then(|to| to.first()).and_then(|a| a.address());
        assert_eq!(to, Some("ann@customer.example"));
        assert_eq!(read.body_text(0).unwrap().replace("\r\n", "\n"), text);
    }

    #[tokio::test]
    async fn a_saved_draft_comes_with_its_send_asked_and_the_run_says_so() {
        let host = host();
        let mut repo = (*host.state.repo()).clone();
        let mailbox = json!({ "imap": { "host": "127.0.0.1", "port": 1, "tls": false },
                              "smtp": { "host": "127.0.0.1", "port": 1, "tls": false },
                              "user": "bot", "password": { "secret": "mail-password" },
                              "address": "support@example.com",
                              "authserv_id": "mx.example.com" });
        let mailbox = serde_json::from_value(mailbox).unwrap();
        repo.connectors.insert("support".into(), Connector::Mail(mailbox));
        for action in crate::actions::builtin(&repo.connectors) {
            repo.actions.insert(action.id.clone(), action);
        }
        let sentinel = repo.bots.get_mut("sentinel").unwrap();
        sentinel.config.actions = vec!["mail.draft".into(), "mail.send".into()];
        host.state.accept(repo);
        let mail = json!({ "from": "ann@customer.example", "message_id": "1@c", "subject": "s" });
        host.state
            .db
            .write(move |tx| {
                case_with(tx, &[("support", mail)]);
                Ok(())
            })
            .await
            .unwrap();
        let hands = MailHands {
            state: host.state.clone(),
            secrets: host.secrets.clone(),
        };
        let started = || Started {
            id: 1,
            case: 1,
            body: json!({ "action": "mail.draft", "input": { "text": "Dear Ann." } }),
            runner: "mail".into(),
            kind: "action".into(),
        };
        let asked = "The host asked your owner to send it, as a_1 with p_1";
        let ran = hands.run(started()).await;
        assert_eq!(ran.exit_code, Some(0), "{ran:?}");
        assert!(ran.output.contains(asked), "{}", ran.output);

        // The owner edits the draft on that ask while its copy is on its way to Drafts, and the
        // host restarts: the run again leaves their words and the ask, and says the same.
        let repo = host.state.repo();
        host.state
            .db
            .write(move |tx| Ok(edit(tx, &repo, 1, 1, "Mine.\n", 2_000)?.unwrap().0))
            .await
            .unwrap();
        let ran = hands.run(started()).await;
        assert_eq!(ran.exit_code, Some(0), "{ran:?}");
        assert!(ran.output.contains("Saved draft 1"), "{}", ran.output);
        assert!(ran.output.contains(asked), "{}", ran.output);
        let (draft, open) = host
            .state
            .db
            .read(|conn| Ok((current(conn, 1)?.unwrap(), crate::cases::open_asks(conn, 1)?)))
            .await
            .unwrap();
        assert_eq!((draft.version, draft.text.as_str()), (2, "Mine.\n"));
        assert_eq!(open, vec![1]);
    }

    #[tokio::test]
    async fn a_draft_is_saved_though_its_copy_fails_and_each_one_is_a_new_version() {
        let host = host();
        let mail = json!({ "from": "ann@customer.example", "message_id": "1@c", "subject": "s" });
        host.state
            .db
            .write(move |tx| {
                case_with(tx, &[("support", mail)]);
                Ok(())
            })
            .await
            .unwrap();
        let hands = MailHands {
            state: host.state.clone(),
            secrets: host.secrets.clone(),
        };
        let started = |text: &str| Started {
            id: 1,
            case: 1,
            body: json!({ "action": "mail.draft", "input": { "text": text } }),
            runner: "mail".into(),
            kind: "action".into(),
        };
        let ran = hands.run(started("First words.")).await;
        assert_eq!(ran.exit_code, Some(0), "{ran:?}");
        assert!(ran.output.contains("Saved draft 1 of the reply to ann@customer.example"));
        assert!(ran.output.contains("The copy in Drafts failed"), "{}", ran.output);
        let mut second = started("Better words.");
        second.id = 2;
        let ran = hands.run(second).await;
        assert!(ran.output.contains("Saved draft 2"), "{}", ran.output);
        let draft = host.state.db.read(|conn| of(conn, 1)).await.unwrap().unwrap();
        assert_eq!(draft["version"], 2);

        // The host stopped after run 2 saved; meanwhile someone else mailed on the case. Run 2
        // again, as a restart retries it, keeps the reply it made: its text was for Ann.
        let other = json!({ "from": "bob@other.example", "message_id": "9@o", "subject": "x" });
        host.state
            .db
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO events (connector, external_id, kind, subject, origin,
                                         occurred_at, received_at, title, body, data)
                     VALUES ('support', 'uid/1/9', 'mail.received', 'support:thread/o',
                             'outsider', '', 0, 't', 'b', ?1)",
                    [other.to_string()],
                )?;
                tx.execute(
                    "INSERT INTO case_events (case_id, bot, event_id, priority)
                     VALUES (1, 'sentinel', last_insert_rowid(), 'normal')",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let mut again = started("Better words.");
        again.id = 2;
        let ran = hands.run(again).await;
        assert!(ran.output.contains("Saved draft 2 of the reply to ann@"), "{}", ran.output);
        let draft = host.state.db.read(|conn| of(conn, 1)).await.unwrap().unwrap();
        assert_eq!((draft["version"].as_i64(), draft["reply"]["to"].as_str()),
                   (Some(2), Some("ann@customer.example")));
        assert_eq!(draft["text"], "Better words.");
        assert_eq!(draft["reply"]["to"], "ann@customer.example");
        assert!(draft["mirror_error"].as_str().is_some(), "{draft}");
        assert!(draft["mirrored_at"].is_null());
    }
}
