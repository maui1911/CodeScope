use axum::http::StatusCode;
use codescope_bots_proto::AskStatus;
use serde_json::{Value, json};

use super::*;
use crate::connection::keys;
use crate::imap::tests::Server as Imaps;
use crate::newborn::tests::{Host, code};
use crate::sending::tests::{Server as Smtps, smtp};
use crate::store::parse_ref;
use crate::tools;

const NOW: Millis = 1_800_000_000_000;
/// What the mail servers of the tests take, for the user `bot`.
const PASSWORD: &str = "pw-1";
const ANN: &str = "ann@books.example";

struct Trial {
    host: Host,
    chat: i64,
    mails: Imaps,
    /// Where the mailbox is read.
    at: String,
    secrets: std::path::PathBuf,
}

impl Trial {
    /// A host with a chat of Sentinel's, in which its owner wrote their address, the server it is
    /// read on and `more`.
    async fn new(more: &str) -> Self {
        let host = Host::new().await;
        let secrets = host.dir.path().join("store");
        std::fs::create_dir_all(&secrets).unwrap();
        host.state.set_secrets_dir(secrets.clone());
        let mut mails = Imaps::default();
        mails.takes = Some(PASSWORD);
        let at = format!("127.0.0.1:{}", mails.listen().await);
        let text = format!("Sort my mail: Ann@Books.example, on {at}, as bot. {more}");
        let (_, opened) = host.post("/v1/cases", json!({ "bot": "sentinel", "text": text })).await;
        let chat = parse_ref("c", opened["case"].as_str().unwrap()).unwrap();
        Trial { host, chat, mails, at, secrets }
    }

    /// What the bot asks for, with the servers its owner wrote.
    fn asked(&self) -> Value {
        json!({ "address": ANN, "imap": self.at, "user": "bot" })
    }

    /// The bot calls the tool, in a wake of the chat.
    async fn call(&self, asked: Value) -> Result<String, String> {
        let (repo, case) = (self.host.state.repo(), self.chat);
        let names: BTreeSet<String> = self.kept().into_iter().collect();
        let found = match Asked::read(&asked) {
            Ok(read) => read.named().map(|named| (read, named.expect("the tests name servers"))),
            Err(why) => Err(why),
        };
        let said = self.write(move |tx| {
            let wake = tx.query_row("SELECT id FROM wakes ORDER BY id LIMIT 1", [], |r| r.get(0))?;
            let caller = Caller { wake, case, bot: "sentinel" };
            let found = (found, &names);
            tools::connect_mailbox(tx, &repo, caller, &asked, None, found, NOW)
        });
        let said = said.await;
        if said.is_error { Err(said.text) } else { Ok(said.text) }
    }

    async fn write<T: Send + 'static>(
        &self,
        change: impl FnOnce(&Db) -> anyhow::Result<T> + Send + 'static,
    ) -> T {
        self.host.state.db.write(move |tx| change(tx)).await.unwrap()
    }

    async fn forms(&self) -> Vec<Value> {
        let asks = self.host.get("/v1/asks").await;
        let asks = asks["asks"].as_array().unwrap().iter();
        asks.filter(|ask| ask["proposal"]["action"] == ACTION).cloned().collect()
    }

    async fn approve(&self, password: Option<&str>) -> (StatusCode, Value) {
        let ask = self.forms().await.pop().unwrap();
        let mut body = json!({ "option": "A", "hash": ask["proposal"]["hash"] });
        if let Some(password) = password {
            body["key"] = json!(password);
        }
        self.host.post(&format!("/v1/asks/{}/answer", ask["id"].as_str().unwrap()), body).await
    }

    /// What the bot's last wake was told.
    async fn told(&self) -> Value {
        let case = self.chat;
        let text: String = self
            .write(move |tx| {
                Ok(tx.query_row(
                    "SELECT e.data FROM case_events ce JOIN events e ON e.id = ce.event_id
                     WHERE ce.case_id = ?1 AND e.kind = 'ask.closed' ORDER BY e.id DESC LIMIT 1",
                    [case],
                    |row| row.get(0),
                )?)
            })
            .await;
        serde_json::from_str(&text).unwrap()
    }

    /// What the chat last heard of a try that failed.
    async fn failed(&self) -> String {
        let sql = "SELECT data FROM events WHERE kind = 'connect.failed' ORDER BY id DESC LIMIT 1";
        self.write(move |tx| Ok(tx.query_row(sql, [], |row| row.get(0))?)).await
    }

    fn kept(&self) -> Vec<String> {
        let kept = std::fs::read_dir(&self.secrets).unwrap().flatten();
        kept.map(|entry| entry.file_name().into_string().unwrap()).collect()
    }
}

#[tokio::test]
async fn a_mailbox_is_connected_once_its_server_takes_the_password_its_owner_typed() {
    let trial = Trial::new("").await;
    let said = trial.call(trial.asked()).await.unwrap();
    assert!(said.contains("a field for the password"), "{said}");
    let form = trial.forms().await.pop().unwrap();
    assert_eq!(form["question"], "Connect the mailbox ann@books.example?");
    let shown = &form["proposal"];
    assert_eq!((&shown["title"], &shown["user"]), (&json!(ANN), &json!("bot")));
    let reads_at = format!("{} without TLS, as it is on the host's own machine", trial.at);
    assert_eq!(shown["reads_at"], reads_at);
    assert_eq!((&shown["sends_at"], &shown["sends"]), (&Value::Null, &json!(false)));
    assert!(shown.get("connection").is_none() && shown.get("gives").is_none());

    let (status, said) = trial.approve(None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{said}");
    let (status, said) = trial.approve(Some("pw\n1")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{said}");
    assert!(trial.mails.logins.lock().unwrap().is_empty(), "nothing went out");
    let (status, said) = trial.approve(Some("wrong-one")).await;
    assert_eq!((status, code(&said)), (StatusCode::CONFLICT, "key_refused"));
    let says = "try again. ([AUTHENTICATIONFAILED] Wrong password)";
    assert!(said.to_string().contains(says), "what the server says: {said}");
    assert!(!said.to_string().contains("wrong-one"), "{said}");
    assert!(trial.kept().is_empty() && trial.host.at_remote("connectors.json").is_none());
    let told = trial.failed().await;
    assert!(told.contains("The mailbox ann@books.example could not be connected"), "{told}");
    assert!(told.contains("its server does not take the password"), "{told}");
    assert!(!told.contains("Wrong password") && !told.contains("wrong-one"), "{told}");

    let (status, said) = trial.approve(Some(" pw-1 ")).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{said}");
    assert_eq!(trial.kept(), ["ann-password"]);
    let repo = trial.host.state.repo();
    let Connector::Mail(mailbox) = &repo.connectors["ann"] else { panic!() };
    assert_eq!((mailbox.user.as_str(), mailbox.address.as_deref()), ("bot", Some(ANN)));
    // Nobody vouches for a sender until the owner says whose word counts.
    assert_eq!(mailbox.authserv_id, None);
    assert!(repo.bots["sentinel"].config.actions.is_empty(), "it asked for no sending");
    let told = trial.told().await;
    assert_eq!(told["answer"]["connected"], "ann");
    assert_eq!(told["answer"]["events"], json!(["mail.received"]));

    let again = trial.call(trial.asked()).await.unwrap_err();
    assert!(again.contains("connected already, as ann"), "{again}");
}

#[tokio::test]
async fn a_mailbox_that_answers_mail_is_tried_where_it_sends_too() {
    for (server, works) in [(Smtps::Takes, true), (Smtps::RefusesLogin, false)] {
        let (port, heard) = smtp(server).await;
        let trial = Trial::new(&format!("It sends on 127.0.0.1:{port}.")).await;
        let mut asked = trial.asked();
        asked["sends"] = json!(true);
        let none = trial.call(asked.clone()).await.unwrap_err();
        assert!(none.contains("no server that takes mail"), "{none}");
        asked["smtp"] = json!(format!("127.0.0.1:{port}"));
        trial.call(asked).await.unwrap();
        let (status, said) = trial.approve(Some(PASSWORD)).await;
        assert!(heard.await.unwrap().message.is_empty(), "it sends nothing");
        let repo = trial.host.state.repo();
        if works {
            assert_eq!(status, StatusCode::NO_CONTENT, "{said}");
            let actions = &repo.bots["sentinel"].config.actions;
            assert_eq!(*actions, ["mail.draft", "mail.send"]);
            assert_eq!(trial.told().await["answer"]["actions"], json!(["mail.draft", "mail.send"]));
        } else {
            assert_eq!((status, code(&said)), (StatusCode::CONFLICT, "key_refused"));
            assert!(said.to_string().contains("which the replies go out through"), "{said}");
            assert!(said.to_string().contains("(5.7.8 bad credentials)"), "{said}");
            assert!(repo.connectors.is_empty() && trial.kept().is_empty());
            assert_eq!(trial.forms().await.len(), 1, "the form waits");
        }
    }
}

#[tokio::test]
async fn a_mailbox_that_only_reads_has_no_server_to_send_on() {
    let trial = Trial::new("It sends on 127.0.0.1:2525.").await;
    let mut asked = trial.asked();
    asked["smtp"] = json!("127.0.0.1:2525");
    trial.call(asked).await.unwrap();
    let form = trial.forms().await.pop().unwrap();
    assert!(form["proposal"]["sends_at"].is_null(), "{form}");
    let (status, said) = trial.approve(Some(PASSWORD)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{said}");
    let repo = trial.host.state.repo();
    let Connector::Mail(mailbox) = &repo.connectors["ann"] else { panic!() };
    assert!(mailbox.smtp.is_none());
    assert!(repo.bots["sentinel"].config.actions.is_empty());
}

#[tokio::test]
async fn a_server_that_is_not_there_leaves_the_form_open() {
    let trial = Trial::new("Or on 127.0.0.1:1.").await;
    let mut asked = trial.asked();
    asked["imap"] = json!("127.0.0.1:1");
    trial.call(asked).await.unwrap();
    let (status, said) = trial.approve(Some(PASSWORD)).await;
    assert_eq!((status, code(&said)), (StatusCode::CONFLICT, "no_answer"), "{said}");
    assert!(trial.kept().is_empty());
    let told = trial.failed().await;
    assert!(told.contains("at its server, the connection is refused"), "{told}");
    // Another call takes its place.
    trial.call(trial.asked()).await.unwrap();
    let forms = trial.forms().await;
    let open: Vec<&Value> = forms.iter().filter(|ask| ask["status"] == "open").collect();
    assert_eq!(open.len(), 1, "{forms:?}");
    assert_eq!(trial.approve(Some(PASSWORD)).await.0, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn it_is_asked_for_only_in_a_clean_chat_and_as_its_owner_wrote_it() {
    let trial = Trial::new("").await;
    let (_, port) = trial.at.split_once(':').unwrap();
    for (field, value, says) in [
        ("address", "bob@books.example", "has not written that address"),
        ("address", "ann@books.example.org", "has not written that address"),
        ("address", "nn@books.example", "has not written that address"),
        ("address", "ann@localhost", "is no mail address"),
        ("address", "ann@böoks.example", "is no mail address"),
        ("imap", "imap.evil.example", "has not written that imap"),
        ("imap", "127.0.0.1", "has not written that imap"),
        ("imap", "https://imap.books.example", "is no server"),
        ("smtp", &format!("127.0.0.2:{port}"), "has not written that smtp"),
        ("user", "carol", "has not written that user"),
        ("user", "Bot", "has not written that user"),
        ("user", "Ann", "has not written that user"),
        ("imap", "books.example", "has not written that imap"),
    ] {
        let mut asked = trial.asked();
        asked[field] = json!(value);
        let why = trial.call(asked).await.unwrap_err();
        assert!(why.contains(says), "{field} {value}: {why}");
    }
    let only = trial.call(json!({ "address": ANN, "smtp": "127.0.0.1:25" })).await.unwrap_err();
    assert!(only.contains("Give imap too"), "{only}");
    assert!(trial.forms().await.is_empty());

    let chat = trial.chat;
    trial.write(move |tx| cases::taint(tx, chat, NOW)).await;
    let why = trial.call(trial.asked()).await.unwrap_err();
    assert!(why.contains("outside text"), "{why}");
}

#[tokio::test]
async fn a_chat_closed_meanwhile_or_a_no_connects_nothing() {
    let trial = Trial::new("").await;
    trial.call(trial.asked()).await.unwrap();
    let ask = trial.forms().await.pop().unwrap();
    let path = format!("/v1/asks/{}/answer", ask["id"].as_str().unwrap());
    let (status, _) = trial.host.post(&path, json!({ "option": "B" })).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(trial.told().await["answer"]["option"], "B");
    assert!(trial.kept().is_empty() && trial.host.state.repo().connectors.is_empty());

    trial.call(trial.asked()).await.unwrap();
    let ask = trial.forms().await.pop().unwrap();
    let id = parse_ref("a", ask["id"].as_str().unwrap()).unwrap();
    let chat = trial.chat;
    trial.write(move |tx| cases::resolve(tx, chat, "owner", NOW)).await;
    let status = trial.write(move |tx| Ok(cases::ask_state(tx, id)?.unwrap().status)).await;
    assert_ne!(status, AskStatus::Open);
    let body = json!({ "option": "A", "hash": ask["proposal"]["hash"], "key": PASSWORD });
    let path = format!("/v1/asks/{}/answer", ask["id"].as_str().unwrap());
    assert_eq!(trial.host.post(&path, body).await.0, StatusCode::CONFLICT);
    assert!(trial.mails.logins.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_mailbox_is_connected_once_also_from_two_chats() {
    let mut trial = Trial::new("").await;
    trial.call(trial.asked()).await.unwrap();
    let first = trial.forms().await.pop().unwrap();
    let text = format!("Sort this too: sales@books.example, on {}, as bot.", trial.at);
    let (_, opened) =
        trial.host.post("/v1/cases", json!({ "bot": "sentinel", "text": text })).await;
    trial.chat = parse_ref("c", opened["case"].as_str().unwrap()).unwrap();
    let mut asked = trial.asked();
    asked["address"] = json!("sales@books.example");
    trial.call(asked).await.unwrap();
    let forms = trial.forms().await;
    let second = forms.iter().find(|ask| ask["id"] != first["id"]).unwrap();
    for (form, status) in [(&first, StatusCode::NO_CONTENT), (second, StatusCode::CONFLICT)] {
        let body = json!({ "option": "A", "hash": form["proposal"]["hash"], "key": PASSWORD });
        let path = format!("/v1/asks/{}/answer", form["id"].as_str().unwrap());
        let (came, said) = trial.host.post(&path, body).await;
        assert_eq!(came, status, "{said}");
    }
    assert_eq!(trial.host.state.repo().connectors.keys().collect::<Vec<_>>(), ["ann"]);
    assert_eq!(trial.kept(), ["ann-password"]);
}

#[tokio::test]
async fn a_port_left_out_is_the_one_it_goes_to() {
    // On this machine the host goes to 143 without TLS, not to the 993 its owner wrote.
    let trial = Trial::new("Or 127.0.0.1:993.").await;
    let mut asked = trial.asked();
    asked["imap"] = json!("127.0.0.1");
    let why = trial.call(asked).await.unwrap_err();
    assert!(why.contains("has not written that imap"), "{why}");
}

#[tokio::test]
async fn a_password_waits_for_its_own_mailbox() {
    let trial = Trial::new("").await;
    let mailbox = |host: &str, secret: &str| {
        let its = json!({ "type": "mail", "imap": { "host": host }, "user": "ann",
                          "password": { "secret": secret } });
        Connector::Mail(mailbox_of(&its).unwrap())
    };
    // Its other server would get the password as well.
    let sending_on = |host: &str| {
        let Connector::Mail(mut its) = mailbox("imap.books.example", "ann-password") else {
            panic!()
        };
        its.smtp = Some(Smtp { host: host.into(), port: None, tls: true, starttls: false });
        Connector::Mail(its)
    };
    let its = mailbox("imap.books.example", "ann-password");
    keys::set_aside(&trial.secrets, "p_1", ("ann", &its), PASSWORD, NOW).unwrap();
    let mut repo = Repo::clone(&trial.host.state.repo());
    for (there, kept) in [
        (mailbox("imap.evil.example", "ann-password"), ".p_1.waiting"),
        (mailbox("imap.books.example", "other-password"), ".p_1.waiting"),
        (sending_on("smtp.evil.example"), ".p_1.waiting"),
        (its, "ann-password"),
    ] {
        repo.connectors.insert("ann".into(), there);
        keys::settle(&trial.secrets, &repo, NOW + 1);
        assert_eq!(trial.kept(), [kept]);
    }
}

#[tokio::test]
async fn a_mailboxs_names_are_its_own() {
    let trial = Trial::new("").await;
    let mut repo = Repo::clone(&trial.host.state.repo());
    for (address, name) in [
        ("jan.de.vries@b.example", "jan-de-vries"),
        ("2fast@b.example", "mail"),
        ("host@b.example", "mail"),
        ("a-very-long-name-that-goes-on-and-on@b.example", "a-very-long-name-that-go"),
    ] {
        assert_eq!(name_of(&repo, address).unwrap(), name);
    }
    let its = json!({ "imap": { "host": "i.example" }, "user": "x",
                      "password": { "secret": "ann-password" } });
    repo.connectors.insert("ann".into(), Connector::Mail(mailbox_of(&its).unwrap()));
    assert_eq!(name_of(&repo, ANN).unwrap(), "mail");
    let kept = BTreeSet::from(["mail-password".to_string()]);
    assert_eq!(working::free_secret(&repo, &kept, "mail-password").unwrap(), "mail-password-2");
    assert_eq!(working::free_secret(&repo, &kept, "ann-password").unwrap(), "ann-password-2");
}

#[tokio::test]
async fn a_port_says_how_a_server_starts_its_tls() {
    let asked = json!({ "address": ANN, "imap": "imap.books.example",
                        "smtp": "smtp.books.example:587" });
    let named = Asked::read(&asked).unwrap().named().unwrap().unwrap();
    assert!(named.imap.tls && named.smtp.as_ref().unwrap().starttls);
    let asked = json!({ "address": ANN, "imap": "imap.books.example", "smtp": "s.example:465" });
    let named = Asked::read(&asked).unwrap().named().unwrap().unwrap();
    assert!(named.smtp.as_ref().is_some_and(|smtp| smtp.tls && !smtp.starttls));
    assert_eq!(named.user, ANN);
}
