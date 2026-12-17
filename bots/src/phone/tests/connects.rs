//! Connecting a service and a mailbox from a phone: the form of each takes its key with the
//! fingerprint for that answer.

use std::collections::BTreeSet;

use axum::http::Uri;

use super::*;
use crate::connection::{mailbox, working};
use crate::tools;

/// What the service of the tests takes.
const KEY: &str = "k-books-1";
/// What its mail server takes, for the user `bot`.
const PASSWORD: &str = "pw-1";

/// A service at `/v1` that takes [`KEY`] and one at `/open` that asks for none, which answer after
/// `pause`: where they are.
async fn books(pause: Duration) -> String {
    let answer = move |uri: Uri, headers: HeaderMap| async move {
        tokio::time::sleep(pause).await;
        let key = headers.get("authorization").map(|key| key.to_str().unwrap().to_string());
        let open = uri.path().starts_with("/open");
        match uri.path().rsplit('/').next() {
            _ if !open && key != Some(format!("Bearer {KEY}")) => {
                (StatusCode::UNAUTHORIZED, r#"{"error":"Unknown key"}"#)
            }
            Some("suppliers") => (StatusCode::OK, r#"[{"id":7}]"#),
            _ => (StatusCode::NOT_FOUND, r#"{"error":"No such thing"}"#),
        }
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new().fallback(answer);
    tokio::spawn(async move { axum::serve(listener, app).await });
    at
}

/// A mail server that takes [`PASSWORD`]: where it is.
async fn mails() -> String {
    let mut mails = crate::imap::tests::Server::default();
    mails.takes = Some(PASSWORD);
    format!("127.0.0.1:{}", mails.listen().await)
}

/// Where the host keeps its keys, made when it is not there.
fn store(host: &Host) -> std::path::PathBuf {
    let store = host._dir.path().join("secrets");
    std::fs::create_dir_all(&store).unwrap();
    host.state.set_secrets_dir(store.clone());
    store
}

fn kept(host: &Host) -> BTreeSet<String> {
    let kept = std::fs::read_dir(store(host)).unwrap().flatten();
    kept.map(|entry| entry.file_name().into_string().unwrap()).collect()
}

/// A chat with Sentinel that its owner starts with `text`.
async fn chat(host: &Host, text: String) -> i64 {
    let (desk, _) = host.desk().await;
    let said = json!({ "bot": "sentinel", "text": text });
    let (_, made) = host.api("POST", "/v1/cases", Some(&desk), said).await;
    parse_ref("c", made["case"].as_str().unwrap()).unwrap()
}

/// Has a wake of `case` call `tool`.
async fn calls(host: &Host, case: i64, tool: &'static str, asked: Value) {
    let (repo, now, names) = (host.state.repo(), host.state.now(), kept(host));
    let found = (tool == mailbox::TOOL).then(|| {
        let read = mailbox::Asked::read(&asked).unwrap();
        let named = read.named().unwrap().expect("the tests name servers");
        Ok((read, named))
    });
    let said = host.state.db.write(move |tx| {
        let (wake, bot): (i64, String) = tx.query_row(
            "SELECT id, bot FROM wakes WHERE case_id = ?1 ORDER BY id LIMIT 1",
            [case],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let caller = tools::Caller { wake, case, bot: &bot };
        match found {
            Some(found) => {
                tools::connect_mailbox(tx, &repo, caller, &asked, None, (found, &names), now)
            }
            None if tool == working::PROPOSE => {
                tools::working_out(tx, &repo, caller, tool, &asked, None, None, &names, now)
            }
            None => tools::run(tx, &repo, caller, tool, &asked, None, now),
        }
    });
    let said = said.await.unwrap();
    assert!(!said.is_error, "{}", said.text);
}

/// Has Sentinel ask to connect `service`, which answers under `url`; a form for it is there then.
async fn asks_for_a_service(host: &Host, service: &str, name: &str, url: &str, key: bool) {
    let case = chat(host, format!("Keep my books, at {url}.")).await;
    let asked = json!({ "service": service, "wants": "Make draft bookings.", "address": url });
    calls(host, case, working::CONNECT, asked).await;
    let last = "SELECT max(case_id) FROM workings";
    let on = host.state.db.read(move |db| Ok(db.query_row(last, [], |row| row.get(0))?));
    let mut found = json!({
        "name": name, "key_help": "Settings, then API, then New key.",
        "connection": {
            "title": service, "url": url, "headers": { "X-Version": "3" },
            "requests": {
                "suppliers": { "what": "Your suppliers, by a part of their name", "method": "GET",
                               "path": "/suppliers", "query": { "search": "{name}" },
                               "input": { "name": "line" }, "effect": "read" },
                "draft-booking": { "what": "Makes a draft of a booking", "method": "POST",
                                   "path": "/bookings", "effect": "change", "same": ["supplier"],
                                   "input": { "supplier": "line", "amount": "number" },
                                   "body": { "supplier": "{supplier}", "amount": "{amount}" } }
            }
        },
        "try": { "suppliers": { "name": "a" } }
    });
    if key {
        found["connection"]["sign_in"] = json!({ "kind": "bearer" });
    }
    calls(host, on.await.unwrap(), working::PROPOSE, found).await;
}

/// Has Sentinel ask to connect a mailbox read at `at`; a form for it is there then.
async fn asks_for_a_mailbox(host: &Host, at: &str) {
    let text = format!("Sort my mail: ann@books.example, on {at}, as bot.");
    let case = chat(host, text).await;
    let asked = json!({ "address": "ann@books.example", "imap": at, "user": "bot" });
    calls(host, case, mailbox::TOOL, asked).await;
}

/// Three forms for a browser to look at: a service with a key and one without, and a mailbox.
pub(super) async fn forms(host: &Host) {
    let at = books(Duration::from_secs(2)).await;
    asks_for_a_service(host, "Example Books", "books", &format!("{at}/v1"), true).await;
    asks_for_a_service(host, "Open Suppliers", "open", &format!("{at}/open"), false).await;
    asks_for_a_mailbox(host, &mails().await).await;
}

/// The open form whose action is `action`, as the phone reads it: the address its answer goes to,
/// and an answer that approves it, with `key`.
async fn form(host: &Host, phone: &str, action: &str) -> (String, impl Fn(&str) -> Value) {
    let (_, asks) = host.get("/v1/asks", phone).await;
    let asks = asks["asks"].as_array().unwrap();
    let ask = asks.iter().find(|ask| ask["proposal"]["action"] == action).expect("a form");
    let path = format!("/v1/asks/{}/answer", ask["id"].as_str().unwrap());
    let hash = ask["proposal"]["hash"].clone();
    (path, move |key: &str| json!({ "option": "A", "hash": hash, "key": key }))
}

#[tokio::test]
async fn a_phone_connects_a_service_with_the_key_its_fingerprint_is_for() {
    let host = Host::with(|root| drop(crate::git::tests::commit_all(root)));
    let _committing = commits(&host).await;
    let at = books(Duration::ZERO).await;
    asks_for_a_service(&host, "Example Books", "books", &format!("{at}/v1"), true).await;
    let finger = finger();
    let phone = host.phone_of(&finger).await;
    let (path, with) = form(&host, &phone, "~connect").await;
    let (status, body) = host.post(&path, &phone, with(KEY)).await;
    assert_eq!((status, code_of(&body)), (StatusCode::FORBIDDEN, "fingerprint"), "{body}");
    // A fingerprint for one key sends no other.
    let change = json!({ "method": "POST", "path": path, "body": with(KEY).to_string() });
    let signed = host.sign(&phone, &finger, Some(change)).await;
    let (status, body) = host.post_with(&path, &phone, with("k-other"), Some(&signed)).await;
    assert_eq!((status, code_of(&body)), (StatusCode::FORBIDDEN, "fingerprint"), "{body}");
    let (status, body) = host.sealed(&path, &phone, &finger, with("k-wrong")).await;
    assert_eq!((status, code_of(&body)), (StatusCode::CONFLICT, "key_refused"), "{body}");
    assert!(kept(&host).is_empty() && host.state.repo().connectors.is_empty());

    let (status, body) = host.sealed(&path, &phone, &finger, with(KEY)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert!(host.state.repo().connectors.contains_key("books"));
    assert_eq!(kept(&host), BTreeSet::from(["books-key".to_string()]));
    let log = host.state.db.read(|conn| store::log_after(conn, 0, 500)).await.unwrap();
    assert!(log.iter().all(|entry| !entry.data.to_string().contains("k-")), "a key is in the log");
}

#[tokio::test]
async fn a_phone_connects_a_mailbox_with_its_password() {
    let host = Host::with(|root| drop(crate::git::tests::commit_all(root)));
    let _committing = commits(&host).await;
    asks_for_a_mailbox(&host, &mails().await).await;
    let finger = finger();
    let phone = host.phone_of(&finger).await;
    let (path, with) = form(&host, &phone, "~mailbox").await;
    let (status, body) = host.sealed(&path, &phone, &finger, with("pw-wrong")).await;
    assert_eq!((status, code_of(&body)), (StatusCode::CONFLICT, "key_refused"), "{body}");
    let (status, body) = host.sealed(&path, &phone, &finger, with(PASSWORD)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert!(host.state.repo().connectors.contains_key("ann"));
}

#[tokio::test]
async fn what_a_bot_is_connected_to_is_answered_at_the_desk_while_public() {
    let host = Host::with(|root| drop(crate::git::tests::commit_all(root)));
    let finger = finger();
    let phone = host.phone_of(&finger).await;
    let at = books(Duration::ZERO).await;
    asks_for_a_service(&host, "Example Books", "books", &format!("{at}/v1"), true).await;
    asks_for_a_mailbox(&host, &mails().await).await;
    let host = host.restarted(true);
    for action in ["~connect", "~mailbox"] {
        let (path, with) = form(&host, &phone, action).await;
        let answered = host.sealed(&path, &phone, &finger, with(KEY));
        let soon = Duration::from_secs(10);
        let (status, body) = tokio::time::timeout(soon, answered).await.expect("not tried");
        assert_eq!((status, code_of(&body)), (StatusCode::FORBIDDEN, "at_desk"), "{body}");
        let (_, asks) = host.get("/v1/asks", &phone).await;
        let open = asks["asks"].as_array().unwrap().iter();
        assert_eq!(open.filter(|ask| ask["proposal"]["status"] == "open").count(), 2, "{asks}");
    }
}
