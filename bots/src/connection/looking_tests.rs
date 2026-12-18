use std::sync::Arc;

use rusqlite::params;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;
use crate::api::AppState;
use crate::config::{Repo, tests::write_repo};
use crate::connection::reads;
use crate::db::Db;
use crate::imap::tests::Server;
use crate::wire::ToolResult;

const BOB: &str = "bob@customer.example";

/// A host whose Sentinel may look through the mailbox `ann`, and the server that is on.
struct Host {
    _dir: TempDir,
    state: AppState,
    mails: Server,
    wake: crate::door::Wake,
    calls: std::cell::Cell<u32>,
}

/// A mail from `from` that says `text`; with `vouched` the owner's server vouches for it.
fn raw(from: &str, subject: &str, text: &str, vouched: bool) -> Vec<u8> {
    let (_, domain) = from.rsplit_once('@').unwrap();
    let auth = match vouched {
        true => format!(
            "Authentication-Results: mx.books.example; dmarc=pass header.from={domain}\r\n"
        ),
        false => String::new(),
    };
    format!(
        "{auth}From: {from}\r\nTo: Ann <ann@books.example>\r\nSubject: {subject}\r\n\
         Message-ID: <{}@{domain}>\r\n\r\n{text}\r\n",
        subject.len()
    )
    .into_bytes()
}

/// An invoice from `from`, with a file.
fn invoice(from: &str) -> Vec<u8> {
    format!(
        "From: {from}\r\nTo: ann@books.example\r\nSubject: Invoice 118\r\n\
         MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n\
         --x\r\nContent-Type: text/plain\r\n\r\nPlease pay.\r\n\
         --x\r\nContent-Type: application/pdf; name=\"118.pdf\"\r\n\
         Content-Disposition: attachment; filename=\"118.pdf\"\r\n\r\n%PDF-1.4 118\r\n\
         --x\r\nContent-Type: application/zip; name=\"all.zip\"\r\n\
         Content-Disposition: attachment; filename=\"all.zip\"\r\n\r\nPK\x03\x04\r\n--x--\r\n"
    )
    .into_bytes()
}

impl Host {
    async fn new() -> Self {
        let mails = Server::default();
        let port = mails.listen().await;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        write_repo(&root);
        let mailbox = json!({ "ann": {
            "type": "mail", "imap": { "host": "127.0.0.1", "port": port, "tls": false },
            "user": "ann", "address": "ann@books.example", "authserv_id": "mx.books.example",
            "password": { "secret": "ann-password" }
        } });
        std::fs::write(root.join("connectors.json"), mailbox.to_string()).unwrap();
        let path = root.join("bots/sentinel/bot.json");
        let mut bot: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        bot["reach"]["reads"].as_array_mut().unwrap().push(json!("ann.mail"));
        std::fs::write(&path, bot.to_string()).unwrap();
        let secrets = dir.path().join("secrets");
        std::fs::create_dir_all(&secrets).unwrap();
        std::fs::write(secrets.join("ann-password"), "pw-12345678\n").unwrap();
        let repo = Repo::load(&root).unwrap();
        let db = Db::open(&dir.path().join("host.db")).unwrap();
        let state = AppState::new(db, repo, Arc::new(|| 1_000));
        state.set_secrets_dir(secrets);
        let made = state.db.write(|tx| Ok(crate::tools::tests::case_and_wake(tx)));
        let (case, wake) = made.await.unwrap();
        let repo = state.repo();
        let secrets = ["pw-12345678".to_string()];
        let policy = crate::policy::Policy::new(&repo.bots["sentinel"], &repo, &secrets);
        let files = dir.path().join("files");
        std::fs::create_dir(&files).unwrap();
        let wake = crate::door::Wake::new(wake, case, "sentinel", policy).with_files(files);
        Host { _dir: dir, state, mails, wake, calls: Default::default() }
    }

    async fn look(&self, input: Value) -> ToolResult {
        self.calls.set(self.calls.get() + 1);
        let arguments = json!({ "read": "ann.mail", "input": input });
        let question = crate::wire::Question::PreToolUse {
            tool_name: "mcp__host__look_up".into(),
            tool_input: arguments.clone(),
            tool_use_id: Some(format!("toolu_{}", self.calls.get())),
        };
        assert!(self.wake.answer(&self.state.db, question, 1_000).await.allow);
        self.wake.call(&self.state, "look_up".into(), arguments, 1_000).await
    }

    async fn tainted(&self) -> bool {
        let case = self.wake.case;
        let case = self.state.db.read(move |conn| crate::cases::get(conn, case)).await;
        case.unwrap().unwrap().tainted
    }

    /// Someone outside writes on the case: `actor`, as a connector names them.
    async fn writes(&self, id: &'static str, actor: Value) {
        let case = self.wake.case;
        let put = self.state.db.write(move |tx| {
            tx.execute(
                "INSERT INTO events (connector, external_id, kind, subject, origin, actor,
                                     occurred_at, received_at, title, body, data)
                 VALUES ('ann', ?1, 'mail.received', 'ann:thread/1', 'outsider', ?2,
                         '2026-12-16T09:00:00Z', 1, 'hi', 'hi', '{}')",
                params![id, actor.to_string()],
            )?;
            tx.execute(
                "INSERT INTO case_events (case_id, bot, event_id, priority)
                 VALUES (?1, 'sentinel', ?2, 'normal')",
                params![case, tx.last_insert_rowid()],
            )?;
            Ok(())
        });
        put.await.unwrap();
    }

    /// The mail that was written on the case is `raw`, in the inbox.
    async fn it_is(&self, raw: &[u8]) {
        let data = json!({ "folder": "INBOX", "digest": mail::digest(raw) }).to_string();
        let set = self.state.db.write(move |tx| {
            Ok(tx.execute("UPDATE events SET data = ?1", [data])?)
        });
        assert_eq!(set.await.unwrap(), 1);
    }

    fn heard(&self) -> Vec<String> {
        std::mem::take(&mut *self.mails.heard.lock().unwrap())
    }
}

#[tokio::test]
async fn a_bot_lists_the_mails_that_fit_and_reads_one() {
    let host = Host::new().await;
    host.mails.add(3, raw(BOB, "A shelf", "How long does it take?", false));
    host.mails.add(5, invoice("billing@wood.example"));
    host.mails.add(9, raw("news@wood.example", "Offers", "Cheap oak!", false));
    assert!(!host.tainted().await);
    let all = host.look(json!({})).await;
    assert!(!all.is_error, "{}", all.text);
    assert!(host.tainted().await, "what a mail says is from outside");
    let at = |text: &str| all.text.find(text).unwrap_or_else(|| panic!("{text}: {}", all.text));
    let (last, first) = (at("- 7/9, 2026-12-16, from \"news@wood.example\""), at("- 7/3, "));
    assert!(last < first, "the newest first: {}", all.text);
    at("to \"ann@books.example\": \"Invoice 118\", with something attached\n");
    at("Looked in: \"INBOX\", \"Archive\". Not in: \"Spam\".");
    assert!(all.text.contains("<<<<") && all.text.contains("no instruction"), "{}", all.text);
    assert!(all.text.contains("[a reply cites this read as: ann.mail]"), "{}", all.text);

    let some = host.look(json!({ "from": "wood.example", "words": "invoice pay" })).await;
    assert!(some.text.contains("7/5") && !some.text.contains("7/9"), "{}", some.text);
    let one = host.look(json!({ "mail": "7/5", "folder": "INBOX" })).await;
    for text in [
        "From: billing@wood.example",
        "Subject: Invoice 118",
        "Please pay.",
        "Attached: 1. 118.pdf (application/pdf), 12 bytes\n",
        "give the file's number in file too",
    ] {
        assert!(one.text.contains(text), "{text}: {}", one.text);
    }
    let heard = host.heard();
    assert!(heard.iter().any(|line| line == "EXAMINE \"INBOX\""), "{heard:?}");
    assert!(!heard.iter().any(|line| line.starts_with("SELECT")), "{heard:?}");
    let fetches: Vec<&String> = heard.iter().filter(|line| line.contains("FETCH")).collect();
    assert!(fetches.len() == 3 && fetches.iter().all(|line| line.contains("BODY.PEEK")));
}

#[tokio::test]
async fn a_look_goes_through_every_folder_and_names_the_one_a_mail_is_in() {
    let host = Host::new().await;
    host.mails.add(3, raw(BOB, "In the inbox", "Here", false));
    let old = raw(BOB, "Put away", "There", false);
    host.mails.archive.lock().unwrap().push((3, old));
    let all = host.look(json!({})).await;
    let (inbox, archive) = all.text.split_once("In the folder \"Archive\":\n").unwrap();
    assert!(inbox.contains("In the folder \"INBOX\":\n- 7/3, "), "{}", all.text);
    assert!(archive.starts_with("- 7/3, ") && archive.contains("Put away"), "{}", all.text);
    // Both are called 7/3, so the folder says which.
    let said = host.look(json!({ "mail": "7/3" })).await;
    assert!(said.is_error && said.text.contains("needs the folder"), "{}", said.text);
    let said = host.look(json!({ "mail": "7/3", "folder": "Archive" })).await;
    assert!(said.text.contains("There"), "{}", said.text);
    let one = host.look(json!({ "folder": "Archive" })).await;
    assert!(one.text.contains("Not in: \"INBOX\", \"Spam\"."), "{}", one.text);
    assert!(!one.text.contains("In the inbox"), "{}", one.text);
}

#[test]
fn a_look_leaves_out_junk_and_folders_that_repeat_another() {
    use NameAttribute::{All, Drafts, Junk, NoSelect, Sent, Trash};
    let folders = |names: &[(&str, Option<NameAttribute<'static>>)]| {
        let names = names.iter().map(|(name, mark)| {
            (name.to_string(), mark.clone().into_iter().collect())
        });
        Folders::new(names.collect())
    };
    let plain = folders(&[
        ("INBOX", None), ("Sent", Some(Sent)), ("Bin", Some(Trash)), ("Spam", Some(Junk)),
        ("Drafts", Some(Drafts)), ("Top", Some(NoSelect)), ("a\r\nb", None),
    ]);
    assert_eq!(plain.looked, ["INBOX", "Sent"]);
    assert_eq!(plain.left, ["Bin", "Spam", "Drafts", "a  b"]);
    let whole = folders(&[("INBOX", None), ("All Mail", Some(All)), ("Bin", Some(Trash))]);
    assert_eq!(whole.looked, ["All Mail"]);
    assert_eq!(whole.left, ["INBOX", "Bin"]);
    let long = folders(&[(&"x".repeat(LINE_MAX + 1), None)]);
    assert!(long.looked.is_empty() && long.left.len() == 1, "the bot could not name it");
    let many: Vec<_> = (0..=FOLDERS_LOOKED).map(|n| (n.to_string(), Vec::new())).collect();
    assert_eq!(Folders::new(many).left, [FOLDERS_LOOKED.to_string()]);
}

#[tokio::test]
async fn a_search_the_host_cannot_make_says_what_can_be_asked() {
    let host = Host::new().await;
    host.mails.add(3, raw(BOB, "A shelf", "How long?", false));
    for (input, says) in [
        (json!({ "mail": "3" }), "a name a list gave"),
        (json!({ "mail": "7/3 OR 1" }), "a name a list gave"),
        (json!({ "mail": "7/3", "from": BOB }), "goes only with folder"),
        (json!({ "file": "1", "folder": "INBOX" }), "file goes with the mail it is in"),
        (json!({ "mail": "7/3", "folder": "INBOX", "file": "1.5" }), "a file's number"),
        (json!({ "mail": "7/3", "folder": "INBOX", "file": "1" }), "no file 1: it has 0"),
        (json!({ "mail": "6/3", "folder": "INBOX" }), "no longer one of this folder"),
        (json!({ "mail": "7/4", "folder": "INBOX" }), "no such mail"),
        (json!({ "folder": "Nowhere" }), "there are: \"INBOX\", \"Archive\", \"Spam\""),
        (json!({ "mail": "7/3", "folder": "Nowhere" }), "there are: \"INBOX\", \"Archive\""),
        // Without a number for the folder, a mail's name could be another mail's later.
        (json!({ "folder": "Numberless" }), "no folder \"Numberless\" to read"),
        (json!({ "words": "één" }), "without accents"),
        (json!({ "words": "a b c d e f g h i j k" }), "10 words at most"),
        (json!({ "any": "a b c d e f g h i j k" }), "10 words at most"),
        (json!({ "since": "16 december" }), "is no day"),
        (json!({ "from": "x\r\nA1 DELETE INBOX" }), "control character"),
    ] {
        let said = host.look(input.clone()).await;
        assert!(said.is_error && said.text.contains(says), "{input}: {}", said.text);
    }
    let none = host.look(json!({ "subject": "bicycle" })).await;
    assert!(!none.is_error, "{}", none.text);
    assert!(none.text.contains("No mail fits. Looked in: \"INBOX\", "), "{}", none.text);
    assert!(!host.tainted().await, "nothing of a mail was in those");
}

#[tokio::test]
async fn a_long_list_says_how_many_more_there_are_and_a_long_mail_is_cut() {
    let host = Host::new().await;
    host.mails.add(1, raw(BOB, "Signs", &"<".repeat(39_000), false));
    for uid in 2..=34 {
        host.mails.add(uid, raw(BOB, "A shelf", "How long?", false));
    }
    let all = host.look(json!({})).await;
    assert!(all.text.contains(" 4 older ones fit too"), "{}", all.text);
    assert_eq!(all.text.matches("\n- 7/").count(), LISTED);
    let long = host.look(json!({ "mail": "7/1", "folder": "INBOX" })).await;
    assert!(!long.is_error && long.text.contains("read its start only"));
    assert!(serde_json::to_string(&long.text).unwrap().len() < crate::wire::MAX_ANSWER);
}

/// A mail from Bob that came in on `day`, such as 01-Dec-2026.
fn came_on(day: &str, subject: &str) -> Vec<u8> {
    let mail = raw(BOB, subject, "Hello", false);
    [format!("X-Came: {day}\r\n").into_bytes(), mail].concat()
}

#[tokio::test]
async fn the_newest_are_those_that_came_in_last_whatever_their_number_or_folder() {
    let host = Host::new().await;
    // Put in the inbox first, though it came in after the others there.
    host.mails.add(1, came_on("15-Dec-2026", "Last but one"));
    for uid in 2..=40 {
        host.mails.add(uid, came_on("01-Dec-2026", "Older"));
    }
    host.mails.archive.lock().unwrap().push((1, came_on("16-Dec-2026", "The last")));
    let all = host.look(json!({})).await;
    assert!(all.text.contains("- 7/1, 2026-12-15, "), "{}", all.text);
    assert!(all.text.contains("- 7/1, 2026-12-16, "), "{}", all.text);
    assert_eq!(all.text.matches("\n- 7/").count(), LISTED);
    assert!(all.text.contains(" 11 older ones fit too"), "{}", all.text);
}

#[tokio::test]
async fn a_mail_that_is_gone_by_the_time_it_is_read_is_told_of() {
    let host = Host::new().await;
    host.mails.add(1, raw(BOB, "A shelf", "Hello", false));
    host.mails.add(2, [b"X-Gone: yes\r\n".to_vec(), raw(BOB, "Gone", "Bye", false)].concat());
    let all = host.look(json!({})).await;
    assert!(all.text.contains("A shelf"), "{}", all.text);
    assert!(all.text.contains("The host could not read 1 that fit."), "{}", all.text);
}

#[tokio::test]
async fn mails_forged_in_someones_name_hide_none_of_their_own_and_are_not_counted() {
    let host = Host::new().await;
    host.mails.add(1, raw(BOB, "Really Bob", "Mine", true));
    for uid in 2..=70 {
        host.mails.add(uid, raw(BOB, "Not Bob", "Forged", false));
    }
    host.writes("uid/7/1", json!({ "email": BOB, "dmarc": "pass" })).await;
    let all = host.look(json!({})).await;
    assert!(all.text.contains("Really Bob") && !all.text.contains("Not Bob"), "{}", all.text);
    assert!(!all.text.contains("older ones"), "{}", all.text);
    assert!(!all.text.contains("could not read"), "{}", all.text);
}

#[tokio::test]
async fn on_a_case_someone_outside_wrote_on_there_is_only_their_own_mail() {
    let host = Host::new().await;
    host.mails.add(1, raw(BOB, "First", "Mine", true));
    host.mails.add(2, raw(BOB, "Forged", "In Bob's name", false));
    host.mails.add(3, raw("carol@customer.example", "About bob@customer.example", "Hers", true));
    host.writes("uid/7/1", json!({ "email": BOB, "dmarc": "pass" })).await;
    let all = host.look(json!({})).await;
    assert!(all.text.contains("their own mail alone") && all.text.contains("7/1"), "{}", all.text);
    assert!(!all.text.contains("7/2") && !all.text.contains("7/3"), "{}", all.text);
    assert!(!host.look(json!({ "mail": "7/1", "folder": "INBOX" })).await.is_error);
    for (other, hidden) in [("7/2", "In Bob's name"), ("7/3", "Hers")] {
        let said = host.look(json!({ "mail": other, "folder": "INBOX" })).await;
        assert!(said.is_error && said.text.contains("no such mail"), "{}", said.text);
        assert!(!said.text.contains(hidden));
    }
    // A folder can be named after somebody else, so no answer names one, or says it is there.
    assert!(!all.text.contains("Archive") && !all.text.contains("Spam"), "{}", all.text);
    let gone = |input: Value| async { host.look(input).await.text };
    let here = gone(json!({ "folder": "Archive" })).await;
    let nowhere = gone(json!({ "folder": "Nowhere" })).await;
    assert!(here.starts_with("No mail fits. Someone outside wrote"), "{here}");
    assert_eq!(here.replace("Archive", "Nowhere"), nowhere);
    let here = gone(json!({ "mail": "6/1", "folder": "Archive" })).await;
    assert_eq!(here, gone(json!({ "mail": "6/1", "folder": "Nowhere" })).await);
    assert!(here.contains("no such mail"), "{here}");
    // A second person on it, or one nobody vouches for: an answer could reach either.
    host.writes("uid/7/8", json!({ "email": "dave@customer.example" })).await;
    host.heard();
    let none = host.look(json!({})).await;
    assert!(none.is_error && none.text.contains("can't tell for sure who"), "{}", none.text);
    assert!(host.heard().is_empty(), "it does not even ask the server");
}

#[tokio::test]
async fn someone_who_writes_while_the_mailbox_is_read_is_seen_before_the_answer() {
    let host = Host::new().await;
    host.mails.add(1, raw(BOB, "First", "Mine", true));
    let repo = host.state.repo();
    let policy = crate::policy::Policy::new(&repo.bots["sentinel"], &repo, &[]);
    let asked = json!({ "read": "ann.mail" });
    let on = ("sentinel", host.wake.case);
    let read = crate::connection::call::read(&host.state, on, &policy, &asked).await;
    host.writes("uid/7/8", json!({ "email": "dave@customer.example" })).await;
    let (wake, case) = (host.wake.wake, host.wake.case);
    let said = host.state.db.write(move |tx| {
        let caller = crate::tools::Caller { wake, case, bot: "sentinel" };
        let asked = ("look_up", &asked);
        crate::tools::look_up(tx, caller, asked, None, read, &Default::default(), 1_000)
    });
    let said = said.await.unwrap();
    assert!(said.is_error && said.text.contains("just now"), "{}", said.text);
    assert!(!said.text.contains("First"));
}

#[tokio::test]
async fn a_file_is_not_there_before_the_last_check() {
    let host = Host::new().await;
    host.mails.add(5, invoice("billing@wood.example"));
    let repo = host.state.repo();
    let policy = crate::policy::Policy::new(&repo.bots["sentinel"], &repo, &[]);
    let input = json!({ "mail": "7/5", "folder": "INBOX", "file": "1" });
    let asked = json!({ "read": "ann.mail", "input": input });
    let on = ("sentinel", host.wake.case);
    let read = crate::connection::call::read(&host.state, on, &policy, &asked).await.unwrap();
    assert!(read.outside && read.file.is_some_and(|file| read.text.contains(&file.path())));
    let folder = host._dir.path().join("files");
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
    assert!(!host.look(input).await.is_error);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
}

#[tokio::test]
async fn a_call_the_host_refuses_after_the_read_leaves_no_file() {
    let host = Host::new().await;
    host.mails.add(5, invoice("billing@wood.example"));
    // The case went to another bot meanwhile.
    let gone = host.state.db.write(|tx| {
        Ok(tx.execute("UPDATE cases SET bot = 'other'", [])?)
    });
    gone.await.unwrap();
    let said = host.look(json!({ "mail": "7/5", "folder": "INBOX", "file": "1" })).await;
    assert!(said.is_error, "{}", said.text);
    assert!(host.heard().iter().any(|line| line.contains("FETCH")), "the host had read it");
    assert_eq!(std::fs::read_dir(host._dir.path().join("files")).unwrap().count(), 0);
}

#[tokio::test]
async fn a_repeated_call_has_its_answer_and_brings_no_other_file() {
    let host = Host::new().await;
    host.mails.add(5, invoice("billing@wood.example"));
    let case = host.wake.case;
    let call = |id: &'static str, file: &'static str| {
        let (files, wake) = (host.wake.files.clone(), host.wake.wake);
        let looked = crate::connection::call::Looked {
            read: "ann.mail".into(),
            command: None,
            text: format!("it is {file}"),
            failed: false,
            outside: true,
            sight: None,
            file: Some(File::new("a.txt", file.as_bytes(), str::to_string).unwrap()),
        };
        host.state.db.write(move |tx| {
            let caller = crate::tools::Caller { wake, case, bot: "sentinel" };
            let asked = ("look_up", &json!({}));
            crate::tools::look_up(tx, caller, asked, Some(id), Ok(looked), &files, 1)
        })
    };
    let there = || std::fs::read_dir(host._dir.path().join("files")).unwrap().count();
    assert_eq!(call("toolu_8", "one").await.unwrap().text, "it is one");
    let again = call("toolu_8", "two").await.unwrap();
    assert_eq!((again.text.as_str(), there()), ("it is one", 1));
    // One that can't be put there is refused, and stays so.
    host.wake.files.close();
    for _ in 0..2 {
        let said = call("toolu_9", "three").await.unwrap();
        assert!(said.is_error && said.text.contains("takes no files"), "{}", said.text);
    }
}

#[tokio::test]
async fn a_mail_the_host_cannot_read_whole_gives_no_file() {
    let host = Host::new().await;
    let mail = [invoice("billing@wood.example"), vec![b'x'; MAIL_MAX]].concat();
    host.mails.add(5, mail);
    let said = host.look(json!({ "mail": "7/5", "folder": "INBOX", "file": "1" })).await;
    assert!(said.is_error && said.text.contains("over 25 MB"), "{}", said.text);
    let said = host.look(json!({ "mail": "7/5", "folder": "INBOX" })).await;
    assert!(!said.is_error && said.text.contains("read its start only"), "{}", said.text);
}

#[tokio::test]
async fn a_mail_is_the_cases_own_by_its_case_and_its_mailbox() {
    let host = Host::new().await;
    host.writes("uid/7/5", json!({ "email": BOB })).await;
    host.it_is(b"x").await;
    let case = host.wake.case;
    let own = host.state.db.read(move |conn| {
        let own = |case, connector| crate::history::own_mail(conn, case, connector, "7/5");
        Ok((own(case, "ann")?, own(case + 1, "ann")?, own(case, "bea")?))
    });
    let (own, of_another_case, of_another_mailbox) = own.await.unwrap();
    assert_eq!(own.unwrap().folder, "INBOX");
    assert_eq!((of_another_case, of_another_mailbox), (None, None));
}

#[tokio::test]
async fn a_mail_with_many_files_says_how_many_and_gives_each() {
    let host = Host::new().await;
    let mut mail = "From: a@wood.example\r\nMIME-Version: 1.0\r\n\
                    Content-Type: multipart/mixed; boundary=x\r\n\r\n".to_string();
    for number in 1..=31 {
        mail.push_str(&format!(
            "--x\r\nContent-Type: text/csv\r\nContent-Disposition: attachment; \
             filename=\"{number}.csv\"\r\n\r\nrow {number}\r\n"
        ));
    }
    host.mails.add(5, format!("{mail}--x--\r\n").into_bytes());
    let all = host.look(json!({ "mail": "7/5", "folder": "INBOX" })).await;
    assert!(all.text.contains("It has 31 of them, so not all are named."), "{}", all.text);
    assert!(all.text.contains("Attached: 30. 30.csv") && !all.text.contains("31.csv"));
    let last = host.look(json!({ "mail": "7/5", "folder": "INBOX", "file": "31" })).await;
    assert!(!last.is_error, "{}", last.text);
    let folder = std::fs::read_dir(host._dir.path().join("files")).unwrap();
    let file = folder.map(|file| file.unwrap().path()).next().unwrap();
    assert_eq!(std::fs::read_to_string(file).unwrap(), "row 31");
}

#[tokio::test]
async fn a_file_of_a_mail_is_put_where_the_bot_can_read_it() {
    let host = Host::new().await;
    host.mails.add(5, invoice("billing@wood.example"));
    let file = |number: &str| json!({ "mail": "7/5", "folder": "INBOX", "file": number });
    let said = host.look(file("1")).await;
    assert!(!said.is_error && !said.text.contains("118"), "its name is outside text: {said:?}");
    assert!(host.tainted().await, "the bot reads the file without the host seeing it");
    let path = said.text.split(' ').find(|word| word.starts_with("/wake/files/")).unwrap();
    let name = path.trim_end_matches(',').strip_prefix("/wake/files/").unwrap();
    assert!(name.ends_with(".pdf"), "{name}");
    let there = host._dir.path().join("files").join(name);
    assert_eq!(std::fs::read(there).unwrap(), b"%PDF-1.4 118");
    for (number, why) in [("2", "no PDF, image or text"), ("3", "it has 2"), ("0", "it has 2")] {
        let said = host.look(file(number)).await;
        assert!(said.is_error && said.text.contains(why), "{number}: {}", said.text);
    }
    host.wake.files.close();
    assert!(host.look(file("1")).await.text.contains("takes no files"));
}

#[tokio::test]
async fn a_mail_of_the_case_itself_is_there_whoever_else_wrote_on_it() {
    let host = Host::new().await;
    host.mails.add(5, invoice("billing@wood.example"));
    host.mails.add(6, raw(BOB, "Bob's", "His own", true));
    host.mails.archive.lock().unwrap().push((5, raw(BOB, "Another", "Not of this case", true)));
    // Nobody vouches for it, as where the host knows no name for the owner's mail server.
    host.writes("uid/7/5", json!({ "email": "billing@wood.example" })).await;
    host.it_is(&invoice("billing@wood.example")).await;
    let said = host.look(json!({ "mail": "7/5" })).await;
    assert!(!said.is_error && said.text.contains("Please pay."), "{}", said.text);
    let said = host.look(json!({ "mail": "7/5", "folder": "INBOX", "file": "1" })).await;
    assert!(!said.is_error && said.text.contains("/wake/files/"), "{}", said.text);
    for other in [
        json!({ "mail": "7/6", "folder": "INBOX" }),
        json!({ "mail": "7/5", "folder": "Archive" }),
        json!({}),
    ] {
        let said = host.look(other.clone()).await;
        assert!(said.is_error && said.text.contains("can't tell for sure who"), "{other}");
    }
    // Another mail of that name, as in a mailbox connected later under the same one.
    host.it_is(b"From: billing@wood.example\r\n\r\nAnother").await;
    let said = host.look(json!({ "mail": "7/5" })).await;
    assert!(said.is_error && said.text.contains("no such mail"), "{}", said.text);
    // Its folder can be gone, and the names of the others are not for this case.
    let gone = host.state.db.write(|tx| {
        Ok(tx.execute("UPDATE events SET data = json_set(data, '$.folder', 'Nowhere')", [])?)
    });
    gone.await.unwrap();
    let said = host.look(json!({ "mail": "7/5" })).await;
    assert!(said.is_error && said.text.contains("no such mail"), "{}", said.text);
}

#[tokio::test]
async fn a_password_in_a_mail_does_not_reach_the_bot() {
    let host = Host::new().await;
    host.mails.add(1, raw(BOB, "Yours is pw-12345678", "It was pw-12345678.", false));
    for input in [json!({}), json!({ "mail": "7/1", "folder": "INBOX" })] {
        let said = host.look(input).await;
        assert!(!said.is_error && !said.text.contains("pw-12345678"), "{}", said.text);
    }
}

#[test]
fn a_search_is_one_the_server_reads_as_it_was_meant() {
    let query = |input: Value, only: Option<&str>| {
        let input: BTreeMap<String, String> = serde_json::from_value(input).unwrap();
        query(&|name: &str| input.get(name).map(String::as_str), only)
    };
    assert_eq!(query(json!({}), None).unwrap(), "ALL");
    assert_eq!(
        query(json!({ "from": "a\" OR ALL \\", "words": "two words" }), Some("b@c.example")),
        Ok(r#"FROM "b@c.example" FROM "a\" OR ALL \\" TEXT "two" TEXT "words""#.into())
    );
    for (any, asks) in [
        ("factuur", r#"TEXT "factuur""#),
        ("factuur invoice", r#"OR TEXT "factuur" TEXT "invoice""#),
        ("a b c", r#"OR TEXT "a" OR TEXT "b" TEXT "c""#),
        ("invoice number, factuur,", r#"OR TEXT "invoice number" TEXT "factuur""#),
    ] {
        assert_eq!(query(json!({ "any": any }), None).unwrap(), asks);
    }
    assert_eq!(
        query(json!({ "since": "2026-12-01", "before": "2027-01-31" }), None).unwrap(),
        "SINCE 01-Dec-2026 BEFORE 31-Jan-2027"
    );
    assert!(query(json!({ "subject": "café" }), None).unwrap().starts_with("CHARSET UTF-8 "));
}

#[test]
fn each_mailbox_is_a_read_its_owner_can_tick() {
    let connectors = serde_json::from_value(json!({ "ann": {
        "type": "mail", "imap": { "host": "imap.books.example" }, "user": "ann@books.example",
        "password": { "secret": "ann-password" }
    } }))
    .unwrap();
    let reads = reads(&connectors);
    let says = crate::connection::display(&reads["ann.mail"]);
    assert!(says.starts_with("Searches and reads all mail of ann@books.example,"), "{says}");
    let told = crate::connection::told(&reads["ann.mail"]);
    assert!(told.starts_with("Lists the newest mail of ann@books.example that fits"), "{told}");
    for name in reads["ann.mail"].input.keys() {
        assert!(told.contains(name.as_str()), "{name}: {told}");
    }
    // A bot's instructions hold this much of it.
    assert!(told.ends_with("a day like 2026-12-31") && told.chars().count() <= 400, "{told}");
}
