//! The mail connector's intake: IMAP IDLE on a folder, each new message an event. A message's
//! UID is acknowledged in the transaction that stores its event, so a crash on either side
//! delivers it again and never loses it (`connectors.md` §3 and §7).

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use async_imap::imap_proto::{MailboxDatum, Response, Status};
use async_imap::types::UnsolicitedResponse;
use codescope_bots_proto::Event;
use futures_util::StreamExt;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::watch;
use tokio::time::{Instant, timeout};

use crate::api::AppState;
use crate::config::Repo;
use crate::connectors::{Connector, Imap, Mailbox, Part};
use crate::hooks;
use crate::mail::{self, Mail};
use crate::router::{self, Routed};
use crate::store;
use crate::time::{Millis, rfc3339};

/// How long one IDLE lasts before the host ends and re-issues it, as RFC 2177 asks.
pub const IDLE_FOR: Duration = Duration::from_secs(29 * 60);
/// How often a server without IDLE is asked for new mail.
pub const POLL_EVERY: Duration = Duration::from_secs(60);
/// The most of one message the host fetches; a longer one is read from its start.
pub const FETCH_MAX: u32 = 1024 * 1024;
/// Messages fetched per command, so a long backlog never sits in memory at once.
const BATCH: usize = 20;
/// How long the server may take over one answer.
pub(crate) const ANSWER_WITHIN: Duration = Duration::from_secs(120);
/// The longest wait before connecting again.
const BACKOFF_MAX: Duration = Duration::from_secs(300);
/// How often the host looks for mailboxes added to, changed in or gone from `connectors.json`.
const CHECK_EVERY: Duration = Duration::from_secs(10);
/// The longest title an event of a mail gets, in characters.
const TITLE_MAX: usize = 200;

/// A connection to the server, with or without TLS.
pub trait Io: AsyncRead + AsyncWrite + Unpin + Send + Debug {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + Debug> Io for T {}

pub(crate) type Session = async_imap::Session<Box<dyn Io>>;

/// Where a mailbox's intake stands, from its cursor: the folder's UIDVALIDITY and the last UID
/// it stored. A cursor for another folder, or one the host cannot read, is none.
pub fn position(conn: &Connection, name: &str, folder: &str) -> Result<Option<(u32, u32)>> {
    let cursor: Option<String> = conn
        .query_row(
            "SELECT cursor FROM cursors WHERE connector = ?1",
            params![name],
            |row| row.get(0),
        )
        .optional()?;
    let Some(cursor) = cursor.and_then(|text| serde_json::from_str::<Value>(&text).ok()) else {
        return Ok(None);
    };
    let number = |field: &str| cursor[field].as_u64().and_then(|n| u32::try_from(n).ok());
    if cursor["folder"].as_str() != Some(folder) {
        return Ok(None);
    }
    Ok(number("uid_validity").zip(number("last_uid")))
}

/// Records that the intake of `name` has stored every message up to `last`.
pub fn set_position(
    conn: &Connection,
    name: &str,
    folder: &str,
    validity: u32,
    last: u32,
    now: Millis,
) -> Result<()> {
    let cursor = json!({ "folder": folder, "uid_validity": validity, "last_uid": last });
    conn.execute(
        "INSERT INTO cursors (connector, cursor, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT (connector) DO UPDATE SET cursor = ?2, updated_at = ?3",
        params![name, cursor.to_string(), now],
    )?;
    Ok(())
}

/// The event of `mail`, message `uid` of `folder` at `validity`.
pub fn event(
    name: &str,
    mail: &Mail,
    (folder, validity, uid): (&str, u32, u32),
    now: Millis,
) -> Event {
    let files = mail.files.iter().enumerate();
    let files: Vec<String> = files.map(|(at, file)| file.shown(at + 1)).collect();
    let subject = mail.subject.trim();
    let title = if subject.is_empty() {
        "(no subject)".to_string()
    } else {
        subject.chars().take(TITLE_MAX).collect()
    };
    Event {
        id: format!("uid/{validity}/{uid}"),
        connector: name.to_string(),
        kind: "mail.received".to_string(),
        subject: format!("{name}:thread/{}", mail.thread),
        actor: mail.actor(),
        to: None,
        occurred_at: rfc3339(now),
        title,
        body: mail.text.clone(),
        data: json!({
            "message_id": mail.message_id,
            "from": mail.from,
            "reply_to": mail.reply_to,
            "references": mail.references,
            "subject": mail.subject,
            "cut": mail.cut,
            "uid": uid,
            "folder": folder,
            "mail": format!("{validity}/{uid}"),
            "files": files,
        }),
    }
}

/// What became of one message.
#[derive(Debug, PartialEq)]
pub enum Taken {
    /// Stored as an event, and routed.
    Stored(Routed),
    /// Skipped: gone before it was read, or no mail at all. The log says which.
    Skipped,
}

/// One message taken in: its event stored and routed, and the position moved past it, in the
/// one transaction `conn` is.
#[allow(clippy::too_many_arguments)]
pub fn take(
    conn: &Connection,
    repo: &Repo,
    name: &str,
    mailbox: &Mailbox,
    validity: u32,
    uid: u32,
    raw: Option<&[u8]>,
    now: Millis,
) -> Result<Taken> {
    let read = raw.map(|raw| mail::parse(raw, mailbox.authserv_id.as_deref()));
    let taken = match read {
        Some(Some(mail)) => {
            let mut event = event(name, &mail, (&mailbox.folder, validity, uid), now);
            let raw = raw.unwrap_or_default();
            event.data["digest"] = mail::digest(raw).into();
            // The host may have read its start only, and files can come after that.
            let more = raw.len() >= FETCH_MAX as usize || mail.attached > mail.files.len();
            event.data["more"] = more.into();
            Taken::Stored(router::route(conn, repo, &event, Some("email"), now)?)
        }
        _ => {
            let why = if raw.is_none() {
                "gone from the folder before it was read"
            } else {
                "no mail the host can read"
            };
            let data = json!({ "connector": name, "uid": uid, "why": why });
            store::log(conn, now, "mail.skipped", data)?;
            Taken::Skipped
        }
    };
    set_position(conn, name, &mailbox.folder, validity, uid, now)?;
    Ok(taken)
}

/// Runs an intake for each mailbox of `connectors.json`, starting, restarting and stopping
/// them as it changes, until `stopping`.
pub async fn serve(state: AppState, secrets: PathBuf, mut stopping: watch::Receiver<bool>) {
    let mut running: BTreeMap<String, (Mailbox, watch::Sender<bool>)> = BTreeMap::new();
    loop {
        let repo = state.repo();
        let wanted: BTreeMap<&String, &Mailbox> = repo
            .connectors
            .iter()
            .filter_map(|(name, connector)| match connector {
                Connector::Mail(mailbox) => Some((name, mailbox)),
                _ => None,
            })
            .collect();
        running.retain(|name, (mailbox, stop)| {
            let keep = wanted.get(name).is_some_and(|wanted| *wanted == mailbox);
            if !keep {
                let _ = stop.send(true);
            }
            keep
        });
        for (name, mailbox) in wanted {
            if !running.contains_key(name) {
                let (stop, told) = watch::channel(false);
                let (state, secrets) = (state.clone(), secrets.clone());
                let task = run(state, secrets, name.clone(), mailbox.clone(), told);
                tokio::spawn(task);
                running.insert(name.clone(), (mailbox.clone(), stop));
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(CHECK_EVERY) => {}
            _ = stopping.wait_for(|stop| *stop) => break,
        }
    }
    for (_, stop) in running.values() {
        let _ = stop.send(true);
    }
}

/// One mailbox's intake: a session, and after it ends a wait that grows to five minutes before
/// the next, until `stop`.
async fn run(
    state: AppState,
    secrets: PathBuf,
    name: String,
    mailbox: Mailbox,
    mut stop: watch::Receiver<bool>,
) {
    let mut delay = Duration::from_secs(5);
    loop {
        let started = Instant::now();
        let ended = tokio::select! {
            ended = session(&state, &secrets, &name, &mailbox) => ended,
            _ = stop.wait_for(|stop| *stop) => return,
        };
        let why = match ended {
            Ok(()) => "the server ended the connection".to_string(),
            Err(error) => format!("{error:#}"),
        };
        failing(&state, &name, &why).await;
        if started.elapsed() > BACKOFF_MAX {
            delay = Duration::from_secs(5);
        }
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = stop.wait_for(|stop| *stop) => return,
        }
        delay = (delay * 2).min(BACKOFF_MAX);
    }
}

/// Connects, logs in, takes in what came since the position, then waits for more: IDLE where
/// the server has it, a poll every minute where it does not. Returns only on a failure, or when
/// the server ends the connection.
async fn session(state: &AppState, secrets: &Path, name: &str, mailbox: &Mailbox) -> Result<()> {
    let mut session = login(secrets, mailbox).await?;
    let idles = within(session.capabilities()).await??.has_str("IDLE");
    let folder = within(session.select(&mailbox.folder))
        .await?
        .with_context(|| format!("selecting folder {:?}", mailbox.folder))?;
    let validity = folder
        .uid_validity
        .context("the server gave the folder no UIDVALIDITY")?;
    healed(state, name).await;
    let mut exists = folder.exists;
    let mut last = match known(state, name, &mailbox.folder).await? {
        Some((known, last)) if known == validity => last,
        _ => start(state, &mut session, name, mailbox, validity, &folder).await?,
    };
    loop {
        last = catch_up(state, &mut session, name, mailbox, validity, last).await?;
        if changed(|| session.unsolicited_responses.try_recv().ok(), &mut exists) {
            continue;
        }
        if idles {
            let unsolicited = session.unsolicited_responses.clone();
            let mut idle = session.idle();
            within(idle.init()).await??;
            // What the server said before its continuation was filed, not waited for.
            if !changed(|| unsolicited.try_recv().ok(), &mut exists) {
                let (wait, _interrupt) = idle.wait_with_timeout(IDLE_FOR);
                // The server's keepalives restart the wait's own clock; this one is the RFC's.
                let _ = timeout(IDLE_FOR, wait).await;
            }
            session = within(idle.done()).await??;
        } else {
            tokio::time::sleep(POLL_EVERY).await;
            within(session.noop()).await??;
        }
    }
}

/// Whether the server reported, in its answer to another command, a change to the folder's
/// count since `exists`, which it updates. A server tells each change once, so an IDLE begun
/// after it would wait for the next.
fn changed(mut next: impl FnMut() -> Option<UnsolicitedResponse>, exists: &mut u32) -> bool {
    let mut changed = false;
    while let Some(response) = next() {
        match response {
            UnsolicitedResponse::Exists(count) => {
                changed |= count != *exists;
                *exists = count;
            }
            UnsolicitedResponse::Expunge(_) => *exists = exists.saturating_sub(1),
            _ => {}
        }
    }
    changed
}

/// A session with `mailbox`'s server, logged in with its password from the secret store.
pub(crate) async fn login(secrets: &Path, mailbox: &Mailbox) -> Result<Session> {
    let password = hooks::secret(secrets, &mailbox.password.secret).map_err(anyhow::Error::msg)?;
    login_with(mailbox, &password).await?.map_err(|why| {
        anyhow!("logging in as {:?}: {why}", mailbox.user)
    })
}

/// A session with `mailbox`'s server, logged in with `password`; the inner error is what the
/// server says when it does not take that.
pub(crate) async fn login_with(
    mailbox: &Mailbox,
    password: &str,
) -> Result<std::result::Result<Session, String>> {
    let stream = connect(&mailbox.imap).await?;
    let mut client = async_imap::Client::new(stream);
    within(client.read_response())
        .await??
        .context("the server sent no greeting")?;
    match within(client.login(&mailbox.user, password)).await? {
        Ok(session) => Ok(Ok(session)),
        Err((async_imap::error::Error::No(why) | async_imap::error::Error::Bad(why), _)) => {
            Ok(Err(said(&why)))
        }
        Err((error, _)) => Err(error).with_context(|| format!("logging in as {:?}", mailbox.user)),
    }
}

/// The server's own words in `why`, which the library gives as it would print them for itself:
/// `code: None, info: Some("Wrong password")`.
fn said(why: &str) -> String {
    let words = why.split_once("info: Some(\"").and_then(|(_, rest)| rest.strip_suffix("\")"));
    let Some(words) = words else { return why.to_string() };
    // The quotes in it are written as JSON writes them.
    serde_json::from_str(&format!("\"{words}\"")).unwrap_or_else(|_| words.to_string())
}

async fn known(state: &AppState, name: &str, folder: &str) -> Result<Option<(u32, u32)>> {
    let (name, folder) = (name.to_string(), folder.to_string());
    state
        .db
        .read(move |conn| position(conn, &name, &folder))
        .await
}

/// The position of a folder the host has not read before, or whose UIDVALIDITY changed: after
/// the last message there now. What the folder held before is history, not news.
async fn start(
    state: &AppState,
    session: &mut Session,
    name: &str,
    mailbox: &Mailbox,
    validity: u32,
    folder: &async_imap::types::Mailbox,
) -> Result<u32> {
    let last = match folder.uid_next {
        Some(next) => next.saturating_sub(1),
        None => {
            let all = search(session, "ALL").await?;
            let all = all.map_err(|why| anyhow!("the server refused a search: {why}"))?;
            let last = all.into_iter().max();
            // Taken for an empty folder, all that is in it would be news.
            anyhow::ensure!(last.is_some() || folder.exists == 0, "the server named no message");
            last.unwrap_or(0)
        }
    };
    let (owned, folder) = (name.to_string(), mailbox.folder.clone());
    let now = state.now();
    state
        .db
        .write(move |tx| {
            set_position(tx, &owned, &folder, validity, last, now)?;
            let data = json!({ "connector": owned, "folder": folder, "after_uid": last });
            store::log(tx, now, "mail.started", data)?;
            Ok(())
        })
        .await?;
    Ok(last)
}

/// Takes in every message after `last`, in UID order and in batches; returns the new last.
async fn catch_up(
    state: &AppState,
    session: &mut Session,
    name: &str,
    mailbox: &Mailbox,
    validity: u32,
    mut last: u32,
) -> Result<u32> {
    let query = format!("UID {}:*", last.saturating_add(1));
    let found = within(session.uid_search(query)).await??;
    // `n:*` always matches the folder's last message, even one at or below `n`.
    let mut found: Vec<u32> = found.into_iter().filter(|uid| *uid > last).collect();
    found.sort_unstable();
    for batch in found.chunks(BATCH) {
        let set: Vec<String> = batch.iter().map(u32::to_string).collect();
        let query = format!("(UID BODY.PEEK[]<0.{FETCH_MAX}>)");
        let mut bodies: BTreeMap<u32, Vec<u8>> = within(async {
            let mut fetched = BTreeMap::new();
            let mut stream = session.uid_fetch(set.join(","), &query).await?;
            while let Some(message) = stream.next().await {
                let message = message?;
                if let (Some(uid), Some(body)) = (message.uid, message.body()) {
                    fetched.insert(uid, body.to_vec());
                }
            }
            Ok::<_, async_imap::error::Error>(fetched)
        })
        .await??;
        for &uid in batch {
            let raw = bodies.remove(&uid);
            let (repo, owned, mailbox) = (state.repo(), name.to_string(), mailbox.clone());
            let now = state.now();
            state
                .db
                .write(move |tx| {
                    take(tx, &repo, &owned, &mailbox, validity, uid, raw.as_deref(), now)
                })
                .await?;
            last = uid;
        }
    }
    Ok(last)
}

/// The UIDs in the open folder that fit `query`; the inner error is the server's, when it refuses
/// to search. The library's own search takes a refusal for nothing found. What else the server
/// reports meanwhile, such as new mail, is dropped here.
pub(crate) async fn search(
    session: &mut Session,
    query: &str,
) -> Result<std::result::Result<Vec<u32>, String>> {
    within(async {
        let asked = session.run_command(format!("UID SEARCH {query}")).await?;
        let mut found = Vec::new();
        loop {
            let answer = session.read_response().await?.context("the server hung up")?;
            match answer.parsed() {
                Response::MailboxData(MailboxDatum::Search(uids)) => found.extend(uids),
                Response::Done { tag, status, outcome } if *tag == asked => {
                    if *status == Status::Ok {
                        return Ok(Ok(found));
                    }
                    let why = outcome.information.as_deref().unwrap_or("it did not say why");
                    return Ok(Err(why.to_string()));
                }
                _ => {}
            }
        }
    })
    .await?
}

/// A connection to `imap`: TLS from the first byte, checked against the web's roots, or plain
/// for a server on loopback.
pub(crate) async fn connect(imap: &Imap) -> Result<Box<dyn Io>> {
    let address = (imap.host.as_str(), imap.port());
    let tcp = within(tokio::net::TcpStream::connect(address))
        .await?
        .with_context(|| format!("connecting to {}:{}", imap.host, imap.port()))?;
    if !imap.tls {
        return Ok(Box::new(tcp));
    }
    let roots = tokio_rustls::rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let config = tokio_rustls::rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let server = tokio_rustls::rustls::pki_types::ServerName::try_from(imap.host.clone())
        .with_context(|| format!("{:?} is no server name for TLS", imap.host))?;
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    let tls = within(connector.connect(server, tcp))
        .await?
        .with_context(|| format!("TLS with {}", imap.host))?;
    Ok(Box::new(tls))
}

pub(crate) async fn within<T>(future: impl Future<Output = T>) -> Result<T> {
    timeout(ANSWER_WITHIN, future)
        .await
        .map_err(|_| anyhow!("the server did not answer within {ANSWER_WITHIN:?}"))
}

async fn failing(state: &AppState, name: &str, why: &str) {
    if !state.connectors.fail(name, Part::Intake, why) {
        return;
    }
    eprintln!("codescope-bots: connector {name}: {why}");
    let data = json!({ "connector": name, "part": Part::Intake.as_str(), "why": why });
    hooks::note(state, "connector.failing", data).await;
}

async fn healed(state: &AppState, name: &str) {
    if state.connectors.heal(name, Part::Intake) {
        let data = json!({ "connector": name, "part": Part::Intake.as_str() });
        hooks::note(state, "connector.ok", data).await;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicI64, Ordering};

    use tempfile::TempDir;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;
    use tokio::sync::Notify;

    use super::*;
    use crate::config::tests::write_repo;
    use crate::db::Db;
    use crate::time::DAY;

    const CONNECTORS: &str = r#"{
      "support": { "type": "mail", "imap": { "host": "127.0.0.1", "port": 1, "tls": false },
                   "user": "bot", "password": { "secret": "mail-password" },
                   "authserv_id": "mx.example.com" }
    }"#;

    fn mailbox(port: u16) -> Mailbox {
        Mailbox {
            imap: Imap {
                host: "127.0.0.1".into(),
                port: Some(port),
                tls: false,
            },
            user: "bot".into(),
            address: Some("support@example.com".into()),
            smtp: None,
            password: crate::connectors::SecretRef {
                secret: "mail-password".into(),
            },
            authserv_id: Some("mx.example.com".into()),
            folder: "INBOX".into(),
        }
    }

    fn raw(from: &str, id: &str, vouched: bool) -> Vec<u8> {
        let auth = if vouched {
            "Authentication-Results: mx.example.com; dmarc=pass header.from=example.com\r\n"
        } else {
            ""
        };
        format!(
            "{auth}From: {from}\r\nMessage-ID: <{id}>\r\nSubject: about {id}\r\n\
             Content-Type: text/plain\r\n\r\nBody of {id}.\r\n"
        )
        .into_bytes()
    }

    struct Host {
        _dir: TempDir,
        state: AppState,
        secrets: PathBuf,
    }

    impl Host {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let repo_dir = dir.path().join("repo");
            std::fs::create_dir_all(&repo_dir).unwrap();
            write_repo(&repo_dir);
            std::fs::write(repo_dir.join("connectors.json"), CONNECTORS).unwrap();
            let secrets = dir.path().join("secrets");
            std::fs::create_dir_all(&secrets).unwrap();
            std::fs::write(secrets.join("mail-password"), "pw-1\n").unwrap();
            let repo = Repo::load(&repo_dir).unwrap();
            let db = Db::open(&dir.path().join("host.db")).unwrap();
            let clock = Arc::new(AtomicI64::new(10 * DAY));
            let state = AppState::new(db, repo, Arc::new(move || clock.load(Ordering::SeqCst)));
            Host {
                _dir: dir,
                state,
                secrets,
            }
        }

        /// The events stored, as `(id, origin, subject)`, oldest first.
        async fn events(&self) -> Vec<(String, String, String)> {
            self.state
                .db
                .read(|conn| {
                    let mut query = conn.prepare(
                        "SELECT external_id, origin, subject FROM events ORDER BY id",
                    )?;
                    let rows = query.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
                })
                .await
                .unwrap()
        }

        /// Waits until `count` events are stored, or fails after ten seconds.
        async fn until_events(&self, count: usize) -> Vec<(String, String, String)> {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let events = self.events().await;
                if events.len() >= count || Instant::now() > deadline {
                    return events;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }

        async fn position(&self) -> Option<(u32, u32)> {
            self.state
                .db
                .read(|conn| position(conn, "support", "INBOX"))
                .await
                .unwrap()
        }
    }

    /// The folder's messages, by UID.
    pub(crate) type Folder = Arc<Mutex<Vec<Message>>>;
    /// A message: its UID and its bytes.
    type Message = (u32, Vec<u8>);

    /// A scripted IMAP server: one folder at UIDVALIDITY 7 and the login it was given. Like a
    /// real one, it tells a client of new messages once: at the start of an IDLE, during one,
    /// or in the answer to whatever command it is busy with.
    #[derive(Clone, Default)]
    pub(crate) struct Server {
        messages: Folder,
        /// What the folder `Archive` holds, which has the same UIDVALIDITY.
        pub archive: Folder,
        added: Arc<Notify>,
        pub logins: Arc<Mutex<Vec<String>>>,
        /// Every other command it got, without its tag.
        pub heard: Arc<Mutex<Vec<String>>>,
        /// The password it takes; any when there is none.
        pub takes: Option<&'static str>,
        /// It tells no next UID, and answers a search for all with no word of what it found.
        pub vague: bool,
        /// A message that arrives while the server answers the next UID FETCH.
        in_fetch: Arc<Mutex<Option<Message>>>,
        /// A message that arrives as the next IDLE starts, reported before its continuation.
        in_idle_start: Arc<Mutex<Option<Message>>>,
    }

    impl Server {
        pub fn add(&self, uid: u32, raw: Vec<u8>) {
            self.messages.lock().unwrap().push((uid, raw));
            self.added.notify_waiters();
        }

        fn count(&self) -> usize {
            self.messages.lock().unwrap().len()
        }

        pub async fn listen(&self) -> u16 {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = self.clone();
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    tokio::spawn(server.clone().serve(stream));
                }
            });
            port
        }

        async fn serve(self, stream: tokio::net::TcpStream) {
            let (read, mut write) = stream.into_split();
            let mut lines = BufReader::new(read).lines();
            write.write_all(b"* OK fake ready\r\n").await.unwrap();
            // How many messages this client has been told of.
            let mut told = 0;
            let mut open = self.messages.clone();
            while let Ok(Some(line)) = lines.next_line().await {
                let (tag, command) = line.split_once(' ').unwrap();
                let upper = command.to_ascii_uppercase();
                let mut out = String::new();
                if !upper.starts_with("LOGIN") {
                    self.heard.lock().unwrap().push(command.to_string());
                }
                if upper.contains("CHARSET") || upper == "EXAMINE \"NOWHERE\"" {
                    let no = format!("{tag} NO can't do that\r\n");
                    write.write_all(no.as_bytes()).await.unwrap();
                    continue;
                }
                if upper.starts_with("LOGIN") {
                    self.logins.lock().unwrap().push(command.to_string());
                    if self.takes.is_some_and(|takes| !command.contains(takes)) {
                        let no = format!("{tag} NO [AUTHENTICATIONFAILED] Wrong password\r\n");
                        write.write_all(no.as_bytes()).await.unwrap();
                        continue;
                    }
                } else if upper.starts_with("CAPABILITY") {
                    out.push_str("* CAPABILITY IMAP4rev1 IDLE\r\n");
                } else if upper.starts_with("LIST") {
                    out.push_str("* LIST () \"/\" INBOX\r\n* LIST () \"/\" Archive\r\n");
                    out.push_str("* LIST (\\Junk) \"/\" Spam\r\n");
                } else if upper.starts_with("SELECT") || upper.starts_with("EXAMINE") {
                    open = match upper.ends_with("\"ARCHIVE\"") {
                        true => self.archive.clone(),
                        false => self.messages.clone(),
                    };
                    let messages = open.lock().unwrap();
                    let next = messages.iter().map(|m| m.0).max().unwrap_or(0) + 1;
                    told = messages.len();
                    out.push_str(&format!("* {told} EXISTS\r\n"));
                    if !upper.ends_with("\"NUMBERLESS\"") {
                        out.push_str("* OK [UIDVALIDITY 7] ok\r\n");
                    }
                    if !self.vague {
                        out.push_str(&format!("* OK [UIDNEXT {next}] ok\r\n"));
                    }
                } else if self.vague && upper == "UID SEARCH ALL" {
                } else if let Some(range) = upper.strip_prefix("UID SEARCH UID ") {
                    let from: u32 = range.trim_end_matches(":*").parse().unwrap();
                    let messages = self.messages.lock().unwrap();
                    let max = messages.iter().map(|m| m.0).max();
                    let found: Vec<String> = messages
                        .iter()
                        .filter(|m| m.0 >= from || Some(m.0) == max)
                        .map(|m| m.0.to_string())
                        .collect();
                    out.push_str(&format!("* SEARCH {}\r\n", found.join(" ")));
                } else if let Some(keys) = upper.strip_prefix("UID SEARCH ") {
                    // Each message that holds every quoted text of the search.
                    let wanted: Vec<&str> = keys.split('"').skip(1).step_by(2).collect();
                    let messages = open.lock().unwrap();
                    let fits = messages.iter().filter(|(_, raw)| {
                        let text = String::from_utf8_lossy(raw).to_ascii_uppercase();
                        wanted.iter().all(|word| text.contains(word))
                    });
                    let found: Vec<String> = fits.map(|m| m.0.to_string()).collect();
                    out.push_str(&format!("* SEARCH {}\r\n", found.join(" ")));
                } else if let Some(rest) = upper.strip_prefix("UID FETCH ") {
                    let set = rest.split(' ').next().unwrap();
                    let wanted: Vec<u32> = set.split(',').map(|u| u.parse().unwrap()).collect();
                    let messages = open.lock().unwrap().clone();
                    let mut bytes = Vec::new();
                    for (seq, (uid, raw)) in messages.iter().enumerate() {
                        let text = String::from_utf8_lossy(raw);
                        // A mail says itself when it came in, and whether it is gone by now.
                        if wanted.contains(uid) && !text.contains("X-Gone: yes") {
                            let day = text.lines().find_map(|line| line.strip_prefix("X-Came: "));
                            let at = format!(
                                "INTERNALDATE \"{} 09:00:00 +0100\"",
                                day.unwrap_or("16-Dec-2026")
                            );
                            if !rest.contains("BODY") {
                                let line = format!("* {} FETCH (UID {uid} {at})\r\n", seq + 1);
                                bytes.extend_from_slice(line.as_bytes());
                                continue;
                            }
                            let end = raw.windows(4).position(|four| four == b"\r\n\r\n");
                            let (raw, part) = match rest.contains("[HEADER]") {
                                true => (&raw[..end.unwrap() + 4], "BODY[HEADER]"),
                                false => (&raw[..], "BODY[]<0>"),
                            };
                            let (seq, size) = (seq + 1, raw.len());
                            let head =
                                format!("* {seq} FETCH (UID {uid} {at} {part} {{{size}}}\r\n");
                            bytes.extend_from_slice(head.as_bytes());
                            bytes.extend_from_slice(raw);
                            bytes.extend_from_slice(b")\r\n");
                        }
                    }
                    write.write_all(&bytes).await.unwrap();
                    let arriving = self.in_fetch.lock().unwrap().take();
                    if let Some((uid, raw)) = arriving {
                        self.add(uid, raw);
                        told = self.count();
                        out.push_str(&format!("* {told} EXISTS\r\n"));
                    }
                } else if upper.starts_with("IDLE") {
                    let arriving = self.in_idle_start.lock().unwrap().take();
                    if let Some((uid, raw)) = arriving {
                        self.add(uid, raw);
                        told = self.count();
                        write.write_all(format!("* {told} EXISTS\r\n").as_bytes()).await.unwrap();
                    }
                    write.write_all(b"+ idling\r\n").await.unwrap();
                    let added = self.added.notified();
                    tokio::pin!(added);
                    added.as_mut().enable();
                    if self.count() == told {
                        tokio::select! {
                            _ = &mut added => {}
                            line = lines.next_line() => {
                                assert_eq!(line.unwrap().as_deref(), Some("DONE"));
                                let done = format!("{tag} OK idled\r\n");
                                write.write_all(done.as_bytes()).await.unwrap();
                                continue;
                            }
                        }
                    }
                    told = self.count();
                    write.write_all(format!("* {told} EXISTS\r\n").as_bytes()).await.unwrap();
                    assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("DONE"));
                } else if upper.starts_with("LOGOUT") {
                    out.push_str("* BYE\r\n");
                }
                out.push_str(&format!("{tag} OK done\r\n"));
                if write.write_all(out.as_bytes()).await.is_err() {
                    return;
                }
            }
        }
    }

    async fn start_session(host: &Host, mailbox: &Mailbox) -> tokio::task::JoinHandle<Result<()>> {
        let (state, secrets, mailbox) = (host.state.clone(), host.secrets.clone(), mailbox.clone());
        tokio::spawn(async move { session(&state, &secrets, "support", &mailbox).await })
    }

    #[tokio::test]
    async fn a_message_the_server_reports_during_another_command_is_not_left_until_the_next_idle(
    ) {
        let host = Host::new();
        let server = Server::default();
        let port = server.listen().await;
        let running = start_session(&host, &mailbox(port)).await;
        let deadline = Instant::now() + Duration::from_secs(10);
        while host.position().await.is_none() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // Message 2 arrives while the host fetches message 1; the server says so then, once.
        *server.in_fetch.lock().unwrap() = Some((2, raw("ann@customer.example", "2@c", false)));
        server.add(1, raw("ann@customer.example", "1@c", false));
        let events = host.until_events(2).await;
        let ids: Vec<&str> = events.iter().map(|e| e.0.as_str()).collect();
        assert_eq!(ids, ["uid/7/1", "uid/7/2"]);
        running.abort();
    }

    #[tokio::test]
    async fn a_folder_the_server_says_nothing_of_is_not_taken_for_an_empty_one() {
        let host = Host::new();
        let server = Server { vague: true, ..Default::default() };
        server.add(1, raw("ann@customer.example", "1@c", false));
        let port = server.listen().await;
        let running = start_session(&host, &mailbox(port)).await;
        let came = tokio::time::timeout(Duration::from_secs(5), running).await;
        let came = came.expect("it went on as if the folder were empty").unwrap();
        assert!(came.unwrap_err().to_string().contains("named no message"));
        assert!(host.position().await.is_none() && host.events().await.is_empty());
    }

    #[tokio::test]
    async fn a_message_reported_as_an_idle_starts_is_taken_in_at_once() {
        let host = Host::new();
        let server = Server::default();
        let port = server.listen().await;
        let first = raw("ann@customer.example", "1@c", false);
        *server.in_idle_start.lock().unwrap() = Some((1, first));
        let running = start_session(&host, &mailbox(port)).await;
        let events = host.until_events(1).await;
        let ids: Vec<&str> = events.iter().map(|e| e.0.as_str()).collect();
        assert_eq!(ids, ["uid/7/1"]);
        running.abort();
    }

    #[tokio::test]
    async fn new_mail_becomes_an_event_once_and_what_was_there_before_is_left() {
        let host = Host::new();
        let server = Server::default();
        server.add(1, raw("ann@customer.example", "1@c", false));
        server.add(2, raw("bob@customer.example", "2@c", false));
        let port = server.listen().await;
        let mailbox = mailbox(port);

        let (state, secrets) = (host.state.clone(), host.secrets.clone());
        let first = mailbox.clone();
        let running = tokio::spawn(async move {
            session(&state, &secrets, "support", &first).await
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        while host.position().await.is_none() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(host.position().await, Some((7, 2)), "history is left where it is");
        assert_eq!(server.logins.lock().unwrap().as_slice(), [r#"LOGIN "bot" "pw-1""#]);

        server.add(3, raw("me@example.com", "3@example.com", true));
        let events = host.until_events(1).await;
        assert_eq!(
            events,
            [("uid/7/3".into(), "owner".into(), "support:thread/3@example.com".into())]
        );
        server.add(5, raw("me@example.com", "5@evil.example", false));
        let events = host.until_events(2).await;
        assert_eq!(events[1].0, "uid/7/5");
        assert_eq!(events[1].1, "outsider", "the owner's address, but nothing vouches for it");
        running.abort();

        // Down for a while; a mail arrives; the next session takes it in, and only it.
        server.add(6, raw("carol@customer.example", "6@c", false));
        let (state, secrets) = (host.state.clone(), host.secrets.clone());
        let running = tokio::spawn(async move {
            session(&state, &secrets, "support", &mailbox).await
        });
        let events = host.until_events(3).await;
        let ids: Vec<&str> = events.iter().map(|e| e.0.as_str()).collect();
        assert_eq!(ids, ["uid/7/3", "uid/7/5", "uid/7/6"]);
        assert_eq!(host.position().await, Some((7, 6)));
        running.abort();
    }

    #[tokio::test]
    async fn a_message_taken_twice_is_stored_once_and_one_unread_moves_on() {
        let host = Host::new();
        let mailbox = mailbox(1);
        let repo = host.state.repo();
        let taken = host
            .state
            .db
            .write(move |tx| {
                let once = raw("ann@customer.example", "1@c", false);
                let first = take(tx, &repo, "support", &mailbox, 7, 4, Some(&once), 1)?;
                // As after a crash before the position was kept: the same message again.
                let again = take(tx, &repo, "support", &mailbox, 7, 4, Some(&once), 2)?;
                let gone = take(tx, &repo, "support", &mailbox, 7, 9, None, 3)?;
                Ok((first, again, gone))
            })
            .await
            .unwrap();
        assert!(matches!(taken.0, Taken::Stored(Routed::Unmatched { .. })), "{taken:?}");
        assert_eq!(taken.1, Taken::Stored(Routed::Duplicate));
        assert_eq!(taken.2, Taken::Skipped);
        assert_eq!(host.events().await.len(), 1);
        assert_eq!(host.position().await, Some((7, 9)));
    }

    #[test]
    fn a_refusal_is_told_in_the_servers_own_words() {
        for (info, told) in [
            (Some("Wrong password"), "Wrong password"),
            (Some("No login for \"Ann\" in C:\\mail"), "No login for \"Ann\" in C:\\mail"),
            (None, "code: None, info: None"),
        ] {
            assert_eq!(said(&format!("code: None, info: {info:?}")), told);
        }
        assert_eq!(said("something else"), "something else");
    }

    #[test]
    fn a_mail_events_title_is_its_subject_cut_and_its_subject_its_thread() {
        let mail = mail::parse(&raw("a@b.example", "x@y", false), Some("mx.example.com")).unwrap();
        let event = event("support", &mail, ("INBOX", 3, 8), 0);
        assert_eq!((event.id.as_str(), event.kind.as_str()), ("uid/3/8", "mail.received"));
        assert_eq!(event.subject, "support:thread/x@y");
        let of = |key: &str| event.data[key].clone();
        assert_eq!((of("mail"), of("folder")), (json!("3/8"), json!("INBOX")));
        assert_eq!(of("files"), json!([]));
        assert_eq!(event.title, "about x@y");
        let long = format!("From: a@b.example\r\nSubject: {}\r\n\r\nx", "é".repeat(500));
        let mail = mail::parse(long.as_bytes(), Some("mx.example.com")).unwrap();
        assert_eq!(event_title(&mail).chars().count(), TITLE_MAX);
        let none = mail::parse(b"From: a@b.example\r\n\r\nx", Some("mx.example.com")).unwrap();
        assert_eq!(event_title(&none), "(no subject)");
    }

    #[tokio::test]
    async fn a_long_mails_event_says_there_may_be_more_files() {
        let host = Host::new();
        let file = |name: &str, size: usize| format!(
            "--x\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; \
             filename=\"{name}\"\r\n\r\n{}\r\n",
            "P".repeat(size)
        );
        let mail = |size: usize| {
            let (one, two) = (file("one.pdf", size), file("two.pdf", 3));
            let head = "From: ann@customer.example\r\nMIME-Version: 1.0\r\n\
                        Content-Type: multipart/mixed; boundary=x\r\n\r\n";
            format!("{head}{one}{two}--x--\r\n").into_bytes()
        };
        let many = format!(
            "MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n{}--x--\r\n",
            file("a.pdf", 1).repeat(31)
        );
        for (uid, mut raw) in
            [(1, mail(3)), (2, mail(FETCH_MAX as usize)), (3, many.into_bytes())]
        {
            let repo = host.state.repo();
            raw.truncate(FETCH_MAX as usize);
            let took = host.state.db.write(move |tx| {
                take(tx, &repo, "support", &mailbox(1), 7, uid, Some(&raw), 1)
            });
            took.await.unwrap();
        }
        let data = host.state.db.read(|conn| {
            let mut stmt = conn.prepare("SELECT data FROM events ORDER BY id")?;
            let data = stmt.query_map([], |row| row.get::<_, String>(0))?;
            Ok(data.collect::<rusqlite::Result<Vec<_>>>()?)
        });
        let data: Vec<Value> =
            data.await.unwrap().iter().map(|data| serde_json::from_str(data).unwrap()).collect();
        let (one, two) = ("1. one.pdf (application/pdf)", "2. two.pdf (application/pdf)");
        assert_eq!((&data[0]["files"], &data[0]["more"]), (&json!([one, two]), &json!(false)));
        assert_eq!((&data[1]["files"], &data[1]["more"]), (&json!([one]), &json!(true)));
        assert_eq!(data[2]["files"].as_array().unwrap().len(), 30);
        assert_eq!(data[2]["more"], json!(true));
    }

    /// Reaches a public server, so it runs only when asked: `cargo test -- --ignored imap`.
    #[tokio::test]
    #[ignore]
    async fn a_server_with_a_certificate_the_web_trusts_is_reached_over_tls() {
        let imap = Imap {
            host: "imap.gmail.com".into(),
            port: None,
            tls: true,
        };
        let mut client = async_imap::Client::new(connect(&imap).await.unwrap());
        let greeting = within(client.read_response()).await.unwrap().unwrap();
        assert!(greeting.is_some(), "a greeting over TLS");
    }

    fn event_title(mail: &Mail) -> String {
        event("support", mail, ("INBOX", 1, 1), 0).title
    }
}
