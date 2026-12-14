//! The mail connector's sending. `mail.send` proposes the case's draft as the whole message, which
//! the owner approves byte for byte, and its run sends exactly that message (`connectors.md` §7).

use anyhow::{Context, Result};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::config::Repo;
use crate::connectors::Connector;
use crate::drafts;
use crate::runs::run_ref;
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
        return Ok(Err("this case has no draft to send; save the reply with mail.draft first".into()));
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

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;

    use serde_json::json;
    use tempfile::TempDir;

    use super::*;
    use crate::api::AppState;
    use crate::config::tests::write_repo;
    use crate::db::Db;
    use crate::drafts::tests::case_with;

    pub(crate) struct Host {
        _dir: TempDir,
        pub state: AppState,
    }

    /// A host with two mailboxes: `support` sends through the SMTP server on loopback port
    /// `smtp`, and `info` has no SMTP server.
    pub(crate) fn host(smtp: u16) -> Host {
        let connectors = format!(
            r#"{{
              "support": {{ "type": "mail",
                            "imap": {{ "host": "127.0.0.1", "port": 1, "tls": false }},
                            "smtp": {{ "host": "127.0.0.1", "port": {smtp}, "tls": false }},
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
        std::fs::write(secrets.join("mail-password"), "pw-1").unwrap();
        let repo = Repo::load(&repo_dir).unwrap();
        let db = Db::open(&dir.path().join("host.db")).unwrap();
        let state = AppState::new(db, repo, Arc::new(|| 1_000));
        Host { _dir: dir, state }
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

        let support = host(1);
        drafted(&support, "support", 1).await;
        support
            .state
            .db
            .write(|tx| Ok(tx.execute("UPDATE drafts SET sent_run = 4, sent_at = 2000", [])?))
            .await
            .unwrap();
        let again = proposed(&support).await.unwrap_err();
        assert!(again.contains("draft 1 was sent already, by r_4"), "{again}");
    }
}
