//! The mail connector's sending. `mail.send` proposes the case's draft as the whole message, which
//! the owner approves byte for byte, and its run sends exactly that message (`connectors.md` §7).

use std::path::Path;

use anyhow::{Context, Result};
use lettre::transport::smtp::authentication::{Credentials, Mechanism};
use lettre::transport::smtp::client::{AsyncSmtpConnection, CertificateStore, TlsParameters};
use lettre::transport::smtp::commands::{Data, Mail, Rcpt};
use lettre::transport::smtp::extension::{ClientId, Extension, MailBodyParameter, MailParameter};
use lettre::transport::smtp::response::Severity;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::api::AppState;
use crate::config::Repo;
use crate::connectors::{Connector, Smtp};
use crate::drafts;
use crate::imap::{ANSWER_WITHIN, within};
use crate::runs::{Ran, Started, run_ref};
use crate::time::Millis;

/// What a `mail.send` proposal carries as its `mail`, and its run sends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outgoing {
    /// The mailbox it goes out from, by its name in `connectors.json`.
    pub connector: String,
    pub from: String,
    pub to: String,
    pub subject: String,
    /// The version of the case's draft it sends.
    pub draft: i64,
    /// `cs-reply-c<case>-v<version>@<domain>`: a draft's version always gets the same one.
    pub message_id: String,
    /// The draft's text, as the owner reads it.
    pub text: String,
    /// The whole message, headers and body, as it goes out.
    pub message: String,
}

/// The message `mail.send` would send on `case` now: the case's draft. `Err` says, for the bot,
/// why there is nothing to send.
pub fn outgoing(
    conn: &Connection,
    repo: &Repo,
    case: i64,
    now: Millis,
) -> Result<std::result::Result<Outgoing, String>> {
    let Some(draft) = drafts::current(conn, case)? else {
        let why = "this case has no draft to send; save the reply with mail.draft first";
        return Ok(Err(why.into()));
    };
    if let Some(run) = draft.sent_run {
        return Ok(Err(format!(
            "draft {} was sent already, by {}; save the next reply with mail.draft to send it",
            draft.version,
            run_ref(run)
        )));
    }
    let name = &draft.reply.connector;
    let Some(Connector::Mail(mailbox)) = repo.connectors.get(name) else {
        return Ok(Err(format!("mailbox {name} is gone from connectors.json")));
    };
    let (Some(from), Some(_)) = (&mailbox.address, &mailbox.smtp) else {
        return Ok(Err(format!(
            "mailbox {name} needs an address and an smtp server in connectors.json to send"
        )));
    };
    let domain = from.rsplit_once('@').map_or("localhost", |(_, domain)| domain);
    let message_id = format!("cs-reply-c{case}-v{}@{domain}", draft.version);
    let bytes = drafts::message(from, &draft.reply, &draft.text, &message_id, now)?;
    let message = String::from_utf8(bytes).context("the message is not text")?;
    Ok(Ok(Outgoing {
        connector: name.clone(),
        from: from.clone(),
        to: draft.reply.to.clone(),
        subject: draft.reply.subject.clone(),
        draft: draft.version,
        message_id,
        text: draft.text,
        message,
    }))
}

/// Runs `mail.send`: sends the approved message, while it is still the case's draft and unsent.
pub(crate) async fn send(state: &AppState, secrets: &Path, started: &Started) -> Ran {
    let failed = |why: String| Ran {
        error: Some(format!("{why}; nothing was sent")),
        ..Ran::default()
    };
    let outgoing: Outgoing = match serde_json::from_value(started.body["mail"].clone()) {
        Ok(outgoing) => outgoing,
        Err(error) => return failed(format!("the run carries no message: {error}")),
    };
    let (case, version) = (started.case, outgoing.draft);
    let standing = state.db.read(move |conn| drafts::current(conn, case)).await;
    let moved = match standing {
        Ok(Some(draft)) if draft.version == version => draft.sent_run.map(|run| {
            format!("draft {version} was sent already, by {}", run_ref(run))
        }),
        Ok(Some(draft)) => Some(format!(
            "draft {version} was replaced by draft {} after it was proposed; propose that one if \
             it should go",
            draft.version
        )),
        Ok(None) => Some(format!("draft {version} is gone from the case")),
        Err(error) => return failed(format!("{error:#}")),
    };
    if let Some(why) = moved {
        return Ran {
            stale: true,
            ..failed(why)
        };
    }
    let repo = state.repo();
    let Some(Connector::Mail(mailbox)) = repo.connectors.get(&outgoing.connector) else {
        return failed(format!("mailbox {} is gone from connectors.json", outgoing.connector));
    };
    let Some(smtp) = mailbox.smtp.clone() else {
        return failed(format!("mailbox {} has no smtp server", outgoing.connector));
    };
    let password = match crate::hooks::secret(secrets, &mailbox.password.secret) {
        Ok(password) => password,
        Err(why) => return failed(why),
    };
    let (user, mailbox) = (mailbox.user.clone(), mailbox.clone());
    drop(repo);
    let bytes = outgoing.message.as_bytes();
    let answer = match deliver(&smtp, &user, &password, &outgoing.from, &outgoing.to, bytes).await
    {
        Delivery::Accepted(answer) => answer,
        Delivery::NotSent(why) => return failed(why),
        Delivery::Unknown(why) => {
            return Ran {
                error: Some(format!("{why}, after the message went out")),
                uncertain: true,
                ..Ran::default()
            };
        }
    };
    let (run, now) = (started.id, state.now());
    let recorded = state.db.write(move |tx| drafts::sent(tx, case, version, run, now)).await;
    if let Err(error) = recorded {
        eprintln!("codescope-bots: recording that {} sent: {error:#}", run_ref(run));
    }
    let domain = outgoing.from.rsplit_once('@').map_or("localhost", |(_, domain)| domain);
    let filed = match drafts::file_sent(secrets, &mailbox, case, domain, bytes).await {
        Ok(folder) => format!("A copy is in {folder}, and the draft left Drafts."),
        Err(error) => format!("The copy in Sent failed: {error:#}"),
    };
    Ran {
        exit_code: Some(0),
        output: format!(
            "Sent draft {version}, the reply to {} ({:?}), as <{}>. The server answered: {answer}. \
             {filed}",
            outgoing.to, outgoing.subject, outgoing.message_id
        ),
        ..Ran::default()
    }
}

/// After the owner answered *it did* to unknown-outcome ask `ask`: when the run it asked about
/// was a `mail.send`, its draft counts as sent, so it is not proposed again. That run is the
/// newest one on the case whose outcome went unknown by the time the ask opened.
pub fn went_out(conn: &Connection, ask: i64, now: Millis) -> Result<()> {
    let run: Option<(i64, i64, String, String)> = conn
        .query_row(
            "SELECT runs.id, runs.case_id, runs.action, runs.body FROM runs
             JOIN asks ON asks.case_id = runs.case_id
             WHERE asks.id = ?1 AND runs.status = 'unknown' AND runs.finished_at <= asks.opened_at
             ORDER BY runs.id DESC LIMIT 1",
            [ask],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((run, case, action, body)) = run else {
        return Ok(());
    };
    let body: serde_json::Value = serde_json::from_str(&body)?;
    match (action == crate::actions::MAIL_SEND, body["mail"]["draft"].as_i64()) {
        (true, Some(version)) => drafts::sent(conn, case, version, run, now),
        _ => Ok(()),
    }
}

/// The run that sent `case`'s reply, when no mail came in on the case after it: the evidence
/// a support case closes on.
pub fn answered(conn: &Connection, case: i64) -> Result<Option<i64>> {
    let sent: Option<(i64, Millis)> = conn
        .query_row(
            "SELECT sent_run, sent_at FROM drafts
             WHERE case_id = ?1 AND sent_run IS NOT NULL AND sent_at IS NOT NULL",
            [case],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((run, at)) = sent else {
        return Ok(None);
    };
    let later: i64 = conn.query_row(
        "SELECT COUNT(*) FROM case_events JOIN events ON events.id = case_events.event_id
         WHERE case_events.case_id = ?1 AND events.kind = 'mail.received'
           AND events.received_at > ?2",
        params![case, at],
        |row| row.get(0),
    )?;
    Ok((later == 0).then_some(run))
}

/// How a message fared at the SMTP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
    /// The server took it, and answered this.
    Accepted(String),
    /// It never went out, for this reason.
    NotSent(String),
    /// It went out and the server's answer never came, for this reason.
    Unknown(String),
}

/// Sends `message` from `from` to `to` through `smtp`, logged in as `user`. Until the message's
/// bytes go out nothing is sent; after them, only the server's answer says whether it took it.
pub async fn deliver(
    smtp: &Smtp,
    user: &str,
    password: &str,
    from: &str,
    to: &str,
    message: &[u8],
) -> Delivery {
    let at = format!("{}:{}", smtp.host, smtp.port());
    let mut connection = match connect(smtp, from).await {
        Ok(connection) => connection,
        Err(why) => return Delivery::NotSent(format!("connecting to {at}: {why:#}")),
    };
    let credentials = Credentials::new(user.to_string(), password.to_string());
    let login = connection.auth(&[Mechanism::Plain, Mechanism::Login], &credentials);
    if let Err(why) = flatten(within(login).await) {
        return Delivery::NotSent(format!("logging in to {at} as {user:?}: {why:#}"));
    }
    let before = envelope(&mut connection, from, to, message).await;
    if let Err(why) = before {
        connection.abort().await;
        return Delivery::NotSent(format!("{at}: {why:#}"));
    }
    let delivery = match within(connection.message(message)).await {
        Ok(Ok(answer)) if answer.code().severity == Severity::PositiveCompletion => {
            Delivery::Accepted(answer.message().collect::<Vec<_>>().join(" "))
        }
        Ok(Ok(answer)) => Delivery::Unknown(format!("{at} answered {}", answer.code())),
        Ok(Err(refused)) if refused.is_permanent() || refused.is_transient() => {
            Delivery::NotSent(format!("{at} refused the message: {refused}"))
        }
        Ok(Err(lost)) => Delivery::Unknown(format!("{at}: {lost}")),
        Err(silent) => Delivery::Unknown(format!("{at}: {silent:#}")),
    };
    let _ = within(connection.quit()).await;
    delivery
}

async fn connect(smtp: &Smtp, from: &str) -> Result<AsyncSmtpConnection> {
    let domain = from.rsplit_once('@').map_or("localhost", |(_, domain)| domain);
    let hello = ClientId::Domain(domain.to_string());
    let tls = if smtp.tls {
        let parameters = TlsParameters::builder(smtp.host.clone())
            .certificate_store(CertificateStore::WebpkiRoots)
            .build_rustls()?;
        Some(parameters)
    } else {
        None
    };
    let address = (smtp.host.as_str(), smtp.port());
    let connecting =
        AsyncSmtpConnection::connect_tokio1(address, Some(ANSWER_WITHIN), &hello, tls, None);
    flatten(within(connecting).await)
}

async fn envelope(
    connection: &mut AsyncSmtpConnection,
    from: &str,
    to: &str,
    message: &[u8],
) -> Result<()> {
    let (from, to): (lettre::Address, lettre::Address) = (from.parse()?, to.parse()?);
    let mut parameters = Vec::new();
    let server = connection.server_info().clone();
    if !(from.to_string() + to.as_ref()).is_ascii() {
        anyhow::ensure!(
            server.supports_feature(Extension::SmtpUtfEight),
            "an address is not ASCII and the server does not take SMTPUTF8"
        );
        parameters.push(MailParameter::SmtpUtfEight);
    }
    if !message.is_ascii() {
        anyhow::ensure!(
            server.supports_feature(Extension::EightBitMime),
            "the message is not ASCII and the server does not take 8BITMIME"
        );
        parameters.push(MailParameter::Body(MailBodyParameter::EightBitMime));
    }
    flatten(within(connection.command(Mail::new(Some(from), parameters))).await)?;
    flatten(within(connection.command(Rcpt::new(to, Vec::new()))).await)?;
    let data = flatten(within(connection.command(Data)).await)?;
    anyhow::ensure!(
        data.code().severity == Severity::PositiveIntermediate,
        "DATA was answered {}",
        data.code()
    );
    Ok(())
}

fn flatten<T, E>(result: Result<std::result::Result<T, E>>) -> Result<T>
where
    E: std::error::Error + Send + Sync + 'static,
{
    Ok(result??)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use serde_json::{Value, json};
    use tempfile::TempDir;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    use super::*;
    use crate::config::tests::write_repo;
    use crate::db::Db;
    use crate::drafts::MailHands;
    use crate::drafts::tests::case_with;
    use crate::runs::Runner;

    pub(crate) struct Host {
        _dir: TempDir,
        pub state: AppState,
        pub secrets: PathBuf,
    }

    /// A host with two mailboxes: `support` reads from the IMAP server at `imap` and sends
    /// through the SMTP server at `smtp`, both on loopback, and `info` has no SMTP server. Both
    /// log in as `bot` with `password`.
    fn host_with(imap: &str, smtp: &str, password: &str) -> Host {
        let ((imap_host, imap_port), (smtp_host, smtp_port)) =
            (imap.rsplit_once(':').unwrap(), smtp.rsplit_once(':').unwrap());
        let connectors = format!(
            r#"{{
              "support": {{ "type": "mail",
                            "imap": {{ "host": "{imap_host}", "port": {imap_port}, "tls": false }},
                            "smtp": {{ "host": "{smtp_host}", "port": {smtp_port}, "tls": false }},
                            "user": "bot", "password": {{ "secret": "mail-password" }},
                            "address": "support@example.com", "authserv_id": "mx.example.com" }},
              "info": {{ "type": "mail", "imap": {{ "host": "imap.example.com" }}, "user": "info",
                         "password": {{ "secret": "mail-password" }},
                         "address": "info@example.com", "authserv_id": "mx.example.com" }}
            }}"#
        );
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        write_repo(&repo_dir);
        std::fs::write(repo_dir.join("connectors.json"), connectors).unwrap();
        let secrets = dir.path().join("secrets");
        std::fs::create_dir_all(&secrets).unwrap();
        std::fs::write(secrets.join("mail-password"), password).unwrap();
        let repo = Repo::load(&repo_dir).unwrap();
        let db = Db::open(&dir.path().join("host.db")).unwrap();
        let state = AppState::new(db, repo, Arc::new(|| 1_000));
        Host {
            _dir: dir,
            state,
            secrets,
        }
    }

    /// A host whose `support` sends through the fake SMTP server on port `smtp`, as `bot` with
    /// password `pw-1`, and has no IMAP server to reach.
    pub(crate) fn host(smtp: u16) -> Host {
        host_with("127.0.0.1:1", &format!("127.0.0.1:{smtp}"), "pw-1")
    }

    /// Case 1 with Ann's mail on `mailbox`, and `versions` drafts of the reply, saved by runs 1
    /// and up.
    pub(crate) async fn drafted(host: &Host, mailbox: &'static str, versions: i64) {
        let repo = host.state.repo();
        host.state
            .db
            .write(move |tx| {
                let mail = json!({ "from": "ann@customer.example", "message_id": "1@c",
                                   "subject": "Invoice 2026-118", "references": [] });
                case_with(tx, &[(mailbox, mail)]);
                let (reply, _) = drafts::reply_of(tx, &repo, 1)?.unwrap();
                for run in 1..=versions {
                    let text = format!("Dear Ann,\n\nA corrected invoice follows ({run}).\n");
                    drafts::save(tx, 1, run, &reply, "example.com", &text, 1_000)?;
                }
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn proposed(host: &Host) -> std::result::Result<Outgoing, String> {
        let repo = host.state.repo();
        host.state.db.read(move |conn| outgoing(conn, &repo, 1, 5_000)).await.unwrap()
    }

    /// How the fake SMTP server answers.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Server {
        Takes,
        RefusesLogin,
        RefusesRecipient,
        RefusesMessage,
        HangsUpAfterData,
    }

    const PLAIN_BOT_PW_1: &str = "AGJvdABwdy0x";

    /// What the fake SMTP server heard: its commands, and the message between DATA and its end.
    #[derive(Debug, Default)]
    pub(crate) struct Heard {
        pub commands: Vec<String>,
        pub message: Vec<u8>,
    }

    /// A fake SMTP server on loopback for one session, expecting user `bot` and password `pw-1`;
    /// returns its port and what it heard.
    pub(crate) async fn smtp(server: Server) -> (u16, tokio::task::JoinHandle<Heard>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let session = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut lines = BufReader::new(read);
            let mut heard = Heard::default();
            let mut say = async |text: &str| write.write_all(text.as_bytes()).await.is_ok();
            say("220 lab ESMTP\r\n").await;
            loop {
                let mut line = String::new();
                if lines.read_line(&mut line).await.unwrap_or(0) == 0 {
                    return heard;
                }
                let line = line.trim_end().to_string();
                heard.commands.push(line.clone());
                let verb = line.split(' ').next().unwrap_or_default().to_ascii_uppercase();
                let answer = match verb.as_str() {
                    "EHLO" => "250-lab\r\n250-AUTH PLAIN LOGIN\r\n250 8BITMIME\r\n",
                    "AUTH" if server == Server::RefusesLogin => "535 5.7.8 bad credentials\r\n",
                    "AUTH" if line.ends_with(PLAIN_BOT_PW_1) => "235 2.7.0 ok\r\n",
                    "AUTH" => "535 5.7.8 bad credentials\r\n",
                    "RCPT" if server == Server::RefusesRecipient => "550 5.1.1 no such user\r\n",
                    "MAIL" | "RCPT" | "RSET" | "NOOP" => "250 2.0.0 ok\r\n",
                    "QUIT" => {
                        say("221 2.0.0 bye\r\n").await;
                        return heard;
                    }
                    "DATA" => {
                        say("354 go ahead\r\n").await;
                        loop {
                            let mut part = Vec::new();
                            lines.read_until(b'\n', &mut part).await.unwrap();
                            if part == b".\r\n" || part.is_empty() {
                                break;
                            }
                            heard.message.extend(part);
                        }
                        match server {
                            Server::HangsUpAfterData => return heard,
                            Server::RefusesMessage => "554 5.7.1 rejected as spam\r\n",
                            _ => "250 2.0.0 queued as 42\r\n",
                        }
                    }
                    _ => "502 5.5.1 unknown command\r\n",
                };
                say(answer).await;
            }
        });
        (port, session)
    }

    async fn sending(host: &Host) -> Ran {
        let outgoing = proposed(host).await.unwrap();
        let started = Started {
            id: 9,
            case: 1,
            body: json!({ "action": "mail.send", "input": {}, "argv": [],
                          "mail": serde_json::to_value(outgoing).unwrap() }),
            runner: "mail".into(),
            kind: "action".into(),
        };
        let hands = MailHands {
            state: host.state.clone(),
            secrets: host.secrets.clone(),
        };
        hands.run(started).await
    }

    async fn draft_of(host: &Host) -> Value {
        host.state.db.read(|conn| drafts::of(conn, 1)).await.unwrap().unwrap()
    }

    #[tokio::test]
    async fn a_message_the_server_takes_is_the_approved_bytes_and_its_draft_is_sent() {
        let (port, session) = smtp(Server::Takes).await;
        let host = host(port);
        drafted(&host, "support", 1).await;
        let approved = proposed(&host).await.unwrap();
        let ran = sending(&host).await;
        assert_eq!((ran.exit_code, &ran.error, ran.uncertain), (Some(0), &None, false), "{ran:?}");
        assert!(ran.output.contains("Sent draft 1, the reply to ann@customer.example"));
        assert!(ran.output.contains("as <cs-reply-c1-v1@example.com>"), "{}", ran.output);
        assert!(ran.output.contains("queued as 42"), "{}", ran.output);
        assert!(ran.output.contains("The copy in Sent failed: connecting"), "{}", ran.output);
        let heard = session.await.unwrap();
        assert!(heard.commands.contains(&"MAIL FROM:<support@example.com>".to_string()));
        assert!(heard.commands.contains(&"RCPT TO:<ann@customer.example>".to_string()));
        assert_eq!(String::from_utf8(heard.message).unwrap(), approved.message);
        let draft = draft_of(&host).await;
        assert_eq!(draft["sent_by"], json!("r_9"), "{draft}");
    }

    #[tokio::test]
    async fn a_refused_login_recipient_or_message_sends_nothing_and_says_why() {
        for (server, says) in [
            (Server::RefusesLogin, "logging in to 127.0.0.1"),
            (Server::RefusesRecipient, "550"),
            (Server::RefusesMessage, "refused the message: permanent error (554)"),
        ] {
            let (port, _session) = smtp(server).await;
            let host = host(port);
            drafted(&host, "support", 1).await;
            let ran = sending(&host).await;
            let error = ran.error.clone().unwrap_or_default();
            assert!(error.contains(says) && error.ends_with("nothing was sent"), "{ran:?}");
            assert!(!ran.uncertain && !ran.stale && ran.exit_code.is_none(), "{ran:?}");
            assert!(draft_of(&host).await["sent_by"].is_null());
        }
    }

    #[tokio::test]
    async fn a_server_that_cannot_be_reached_sends_nothing() {
        let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);
        let host = host(port);
        drafted(&host, "support", 1).await;
        let ran = sending(&host).await;
        let error = ran.error.clone().unwrap_or_default();
        assert!(error.starts_with(&format!("connecting to 127.0.0.1:{port}")), "{ran:?}");
        assert!(!ran.uncertain, "{ran:?}");
    }

    #[tokio::test]
    async fn a_server_that_hangs_up_after_the_message_leaves_its_outcome_unknown() {
        let (port, session) = smtp(Server::HangsUpAfterData).await;
        let host = host(port);
        drafted(&host, "support", 1).await;
        let ran = sending(&host).await;
        assert!(ran.uncertain, "{ran:?}");
        let error = ran.error.clone().unwrap_or_default();
        assert!(error.ends_with("after the message went out"), "{error}");
        assert!(!session.await.unwrap().message.is_empty(), "the message went out");
        assert!(draft_of(&host).await["sent_by"].is_null());
    }

    #[tokio::test]
    async fn an_approved_send_whose_draft_moved_on_or_went_already_sends_nothing() {
        let host = host(1);
        drafted(&host, "support", 1).await;
        let approved = proposed(&host).await.unwrap();
        let run = |host: &Host| {
            let started = Started {
                id: 9,
                case: 1,
                body: json!({ "action": "mail.send", "mail": approved.clone() }),
                runner: "mail".into(),
                kind: "action".into(),
            };
            let hands = MailHands {
                state: host.state.clone(),
                secrets: host.secrets.clone(),
            };
            hands.run(started)
        };
        let repo = host.state.repo();
        host.state
            .db
            .write(move |tx| {
                let (reply, _) = drafts::reply_of(tx, &repo, 1)?.unwrap();
                drafts::save(tx, 1, 2, &reply, "example.com", "Better words.", 2_000)?;
                Ok(())
            })
            .await
            .unwrap();
        let ran = run(&host).await;
        assert!(ran.stale, "{ran:?}");
        let error = ran.error.unwrap_or_default();
        assert!(error.contains("draft 1 was replaced by draft 2"), "{error}");

        let sent = host_with_sent_draft().await;
        let ran = run(&sent).await;
        assert!(ran.stale, "{ran:?}");
        assert!(ran.error.unwrap_or_default().contains("draft 1 was sent already, by r_4"));
    }

    async fn uids(host: &Host, folder: &str, search: &str) -> std::collections::HashSet<u32> {
        let repo = host.state.repo();
        let Some(Connector::Mail(mailbox)) = repo.connectors.get("support") else { panic!() };
        let mut session = crate::imap::login(&host.secrets, mailbox).await.unwrap();
        session.select(folder).await.unwrap();
        let found = session.uid_search(format!("HEADER Message-ID \"{search}\"")).await.unwrap();
        session.logout().await.unwrap();
        found
    }

    /// Against the lab: its Dovecot, named by `CS_MAIL_LAB` (`127.0.0.1:1143`, user `bot`,
    /// password `lab-pw-1`), and an SMTP server that takes that login, named by `CS_SMTP_LAB`
    /// (`127.0.0.1:1025`): `cargo test -- --ignored sending`.
    #[tokio::test]
    #[ignore]
    async fn a_lab_server_takes_the_reply_its_copy_lands_in_sent_and_its_draft_leaves_drafts() {
        let lab = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is unset"));
        let host = host_with(&lab("CS_MAIL_LAB"), &lab("CS_SMTP_LAB"), "lab-pw-1");
        drafted(&host, "support", 1).await;
        let draft = host.state.db.read(|conn| drafts::current(conn, 1)).await.unwrap().unwrap();
        let repo = host.state.repo();
        let Some(Connector::Mail(mailbox)) = repo.connectors.get("support") else { panic!() };
        let copy_id = "cs-draft-c1-v1@example.com";
        let copy = drafts::message("support@example.com", &draft.reply, &draft.text, copy_id, 0);
        drafts::mirror(&host.secrets, mailbox, 1, 1, &copy.unwrap()).await.unwrap();
        assert!(!uids(&host, "Drafts", "cs-draft-c1-").await.is_empty(), "the copy is there");
        let before = uids(&host, "Sent", "cs-reply-c1-v1@example.com").await;

        let ran = sending(&host).await;
        assert_eq!(ran.exit_code, Some(0), "{ran:?}");
        assert!(ran.output.contains("A copy is in Sent, and the draft left Drafts."), "{ran:?}");
        let after = uids(&host, "Sent", "cs-reply-c1-v1@example.com").await;
        assert_eq!(after.difference(&before).count(), 1, "one more copy in Sent");
        assert!(uids(&host, "Drafts", "cs-draft-c1-").await.is_empty(), "the draft left");
    }

    /// Run 1 sends case 1's draft and its outcome goes unknown; the owner answers `option`.
    /// Returns the question the owner was asked.
    async fn settled(host: &Host, option: &'static str) -> String {
        let outgoing = proposed(host).await.unwrap();
        host.state
            .db
            .write(move |tx| {
                let body = json!({ "action": "mail.send", "input": {}, "argv": [],
                                   "commits": { "bots": null }, "mail": outgoing });
                let run = crate::runs::queue(tx, 1, "sentinel", None, None, &body, "mail", false,
                                             2_000)?;
                crate::runs::take(tx, None, 2_000)?.unwrap();
                let lost = Ran {
                    error: Some("127.0.0.1:1025: network error, after the message went out".into()),
                    uncertain: true,
                    ..Ran::default()
                };
                crate::runs::finish(tx, run, &lost, 3_000)?;
                let purpose = crate::cases::HostPurpose::UnknownOutcome;
                let ask = crate::cases::open_host_ask(tx, 1, purpose)?.unwrap();
                let question: String =
                    tx.query_row("SELECT question FROM asks WHERE id = ?1", [ask], |r| r.get(0))?;
                let answer = crate::cases::Answer::Option(option.into());
                crate::cases::answer_ask(tx, ask, &answer, "codescope:d_1", 4_000)?;
                Ok(question)
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn the_owner_settles_a_send_whose_outcome_is_unknown_and_did_counts_it_sent() {
        let went = host(1);
        drafted(&went, "support", 1).await;
        let question = settled(&went, "A").await;
        assert!(question.contains("Whether the mail server took r_1, the reply to ann@"));
        assert!(question.contains("unknown: 127.0.0.1:1025: network error, after the message"));
        assert!(question.contains("Message-ID <cs-reply-c1-v1@example.com>"), "{question}");
        assert_eq!(draft_of(&went).await["sent_by"], json!("r_1"));
        let again = proposed(&went).await.unwrap_err();
        assert!(again.contains("draft 1 was sent already, by r_1"), "{again}");

        let undone = host(1);
        drafted(&undone, "support", 1).await;
        settled(&undone, "B").await;
        assert!(draft_of(&undone).await["sent_by"].is_null(), "it did not: the draft waits");
        assert_eq!(proposed(&undone).await.unwrap().draft, 1);
    }

    #[tokio::test]
    async fn a_sent_reply_answers_its_case_until_the_next_mail_comes_in() {
        let sent = host_with_sent_draft().await;
        async fn answered_on(host: &Host) -> Option<i64> {
            host.state.db.read(|conn| answered(conn, 1)).await.unwrap()
        }
        assert_eq!(answered_on(&sent).await, Some(4));
        sent.state
            .db
            .write(|tx| {
                tx.execute(
                    "INSERT INTO events (connector, external_id, kind, subject, origin,
                                         occurred_at, received_at, title, body, data)
                     VALUES ('support', 'uid/1/9', 'mail.received', 'support:thread/t',
                             'outsider', '', 3000, 'Re: Re: Invoice', 'Still wrong.', '{}')",
                    [],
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
        assert_eq!(answered_on(&sent).await, None, "the customer wrote back");
        let unsent = host(1);
        drafted(&unsent, "support", 1).await;
        assert_eq!(answered_on(&unsent).await, None);
    }

    async fn host_with_sent_draft() -> Host {
        let host = host(1);
        drafted(&host, "support", 1).await;
        host.state
            .db
            .write(|tx| drafts::sent(tx, 1, 1, 4, 2_000))
            .await
            .unwrap();
        host
    }

    #[tokio::test]
    async fn a_send_carries_the_drafts_whole_message_under_a_message_id_of_its_version() {
        let host = host(1);
        drafted(&host, "support", 2).await;
        let sent = proposed(&host).await.unwrap();
        assert_eq!((sent.draft, sent.message_id.as_str()), (2, "cs-reply-c1-v2@example.com"));
        assert_eq!(
            (sent.connector.as_str(), sent.from.as_str(), sent.to.as_str()),
            ("support", "support@example.com", "ann@customer.example")
        );
        assert_eq!(sent.text, "Dear Ann,\n\nA corrected invoice follows (2).\n");
        let read = mail_parser::MessageParser::default().parse(sent.message.as_bytes()).unwrap();
        assert_eq!(read.message_id(), Some("cs-reply-c1-v2@example.com"));
        assert_eq!(read.in_reply_to().as_text(), Some("1@c"));
        assert_eq!(read.subject(), Some("Re: Invoice 2026-118"));
        assert_eq!(read.body_text(0).unwrap().replace("\r\n", "\n"), sent.text);
    }

    #[tokio::test]
    async fn nothing_is_proposed_without_a_draft_or_a_server_to_send_through_or_once_it_went() {
        let empty = host(1);
        let none = proposed(&empty).await.unwrap_err();
        assert!(none.contains("no draft to send"), "{none}");

        let info = host(1);
        drafted(&info, "info", 1).await;
        let serverless = proposed(&info).await.unwrap_err();
        assert!(serverless.contains("info needs an address and an smtp server"), "{serverless}");

        let again = proposed(&host_with_sent_draft().await).await.unwrap_err();
        assert!(again.contains("draft 1 was sent already, by r_4"), "{again}");
    }
}
