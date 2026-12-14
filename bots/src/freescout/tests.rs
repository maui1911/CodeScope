use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::{Path as Segment, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;
use crate::config::tests::write_repo;
use crate::connectors::Connector;
use crate::db::Db;

const NOW: Millis = 1_765_000_000_000;

/// FreeScout's API as the host calls it: the list, one conversation, and a new thread.
#[derive(Clone, Default)]
pub(crate) struct Fake(Arc<Mutex<Served>>);

#[derive(Default)]
pub(crate) struct Served {
    /// The conversations it holds, by id.
    pub conversations: BTreeMap<u64, Value>,
    /// What it answers every call with instead, when set.
    pub status: Option<u16>,
    /// The pages its list says it has; one by default.
    pub pages: Option<u64>,
    /// Each call heard: its method, path and query, and the API key it carried.
    pub heard: Vec<(String, Option<String>)>,
    /// The body of each thread posted.
    pub posted: Vec<Value>,
    /// What it answers a post with instead, when set; with a 5xx it still makes the thread.
    pub post_status: Option<u16>,
}

impl Fake {
    pub(crate) fn hold(&self, conversation: Value) {
        let id = conversation["id"].as_u64().unwrap();
        self.0.lock().unwrap().conversations.insert(id, conversation);
    }

    pub(crate) fn with<T>(&self, f: impl FnOnce(&mut Served) -> T) -> T {
        f(&mut self.0.lock().unwrap())
    }

    fn hear(&self, call: String, headers: &HeaderMap) -> Option<StatusCode> {
        let key = headers.get("x-freescout-api-key").and_then(|v| v.to_str().ok());
        let mut served = self.0.lock().unwrap();
        served.heard.push((call, key.map(str::to_string)));
        if key != Some("api-key-1") {
            return Some(StatusCode::UNAUTHORIZED);
        }
        served.status.map(|status| StatusCode::from_u16(status).unwrap())
    }
}

async fn list(State(fake): State<Fake>, query: RawQuery, headers: HeaderMap) -> Response {
    let call = format!("GET /api/conversations?{}", query.0.unwrap_or_default());
    if let Some(status) = fake.hear(call, &headers) {
        return status.into_response();
    }
    let served = fake.0.lock().unwrap();
    let mut conversations: Vec<Value> = served.conversations.values().cloned().collect();
    conversations.sort_by_key(|c| c["updatedAt"].as_str().unwrap_or_default().to_string());
    let total = conversations.len();
    let page = json!({ "size": 50, "totalElements": total,
                       "totalPages": served.pages.unwrap_or(1), "number": 1 });
    axum::Json(json!({ "_embedded": { "conversations": conversations }, "page": page }))
        .into_response()
}

async fn one(
    State(fake): State<Fake>,
    Segment(id): Segment<u64>,
    query: RawQuery,
    headers: HeaderMap,
) -> Response {
    let call = format!("GET /api/conversations/{id}?{}", query.0.unwrap_or_default());
    if let Some(status) = fake.hear(call, &headers) {
        return status.into_response();
    }
    match fake.0.lock().unwrap().conversations.get(&id) {
        Some(conversation) => axum::Json(conversation.clone()).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn thread(
    State(fake): State<Fake>,
    Segment(id): Segment<u64>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    if let Some(status) = fake.hear(format!("POST /api/conversations/{id}/threads"), &headers) {
        return status.into_response();
    }
    let mut served = fake.0.lock().unwrap();
    served.posted.push(body.clone());
    let refused = served.post_status.filter(|status| *status < 500);
    if let Some(status) = refused {
        return StatusCode::from_u16(status).unwrap().into_response();
    }
    let Some(conversation) = served.conversations.get(&id).cloned() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let next = conversation["_embedded"]["threads"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["id"].as_u64())
        .max()
        .unwrap_or(900)
        + 1;
    let kind = body["type"].as_str().unwrap_or_default();
    let text = body["text"].as_str().unwrap_or_default();
    let grown = with_thread(conversation, next, kind, text);
    served.conversations.insert(id, grown);
    if let Some(status) = served.post_status {
        return StatusCode::from_u16(status).unwrap().into_response();
    }
    (StatusCode::CREATED, [("Resource-ID", next.to_string())]).into_response()
}

/// A host whose FreeScout `freescout` is a [`Fake`] on loopback.
pub(crate) struct Host {
    _dir: TempDir,
    pub state: AppState,
    pub secrets: std::path::PathBuf,
    pub fake: Fake,
    pub clock: Arc<AtomicI64>,
}

impl Host {
    pub(crate) async fn new() -> Self {
        let fake = Fake::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at: SocketAddr = listener.local_addr().unwrap();
        let app = axum::Router::new()
            .route("/help/api/conversations", get(list))
            .route("/help/api/conversations/{id}", get(one))
            .route("/help/api/conversations/{id}/threads", post(thread))
            .with_state(fake.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        write_repo(&repo_dir);
        let connectors = format!(
            r#"{{ "freescout": {{ "type": "freescout", "url": "http://{at}/help/", "user": 7,
                    "api_key": {{ "secret": "freescout-key" }},
                    "webhook_secret": {{ "secret": "freescout-hook" }} }} }}"#
        );
        std::fs::write(repo_dir.join("connectors.json"), connectors).unwrap();
        let watches = r#"[
          { "id": "tickets", "on": { "connector": "freescout", "kind": "ticket.created" },
            "case": "open", "kind": "support", "prompt": "Answer the customer." },
          { "id": "replies", "on": { "connector": "freescout", "kind": "ticket.customer_reply" },
            "case": "open", "kind": "support", "prompt": "Answer the customer." }
        ]"#;
        std::fs::write(repo_dir.join("bots/sentinel/watches.json"), watches).unwrap();
        let bot = repo_dir.join("bots/sentinel/bot.json");
        let listed = std::fs::read_to_string(&bot).unwrap().replace(
            r#""actions": []"#,
            r#""actions": ["ticket.note", "ticket.reply"]"#,
        );
        std::fs::write(&bot, listed).unwrap();
        let secrets = dir.path().join("secrets");
        std::fs::create_dir_all(&secrets).unwrap();
        std::fs::write(secrets.join("freescout-key"), "api-key-1\n").unwrap();
        std::fs::write(secrets.join("freescout-hook"), "hook-key-1").unwrap();
        let repo = Repo::load(&repo_dir).unwrap();
        let db = Db::open(&dir.path().join("host.db")).unwrap();
        let clock = Arc::new(AtomicI64::new(at_time("2026-12-14T09:20:00Z")));
        let reading = clock.clone();
        let state = AppState::new(db, repo, Arc::new(move || reading.load(Ordering::SeqCst)));
        Host { _dir: dir, state, secrets, fake, clock }
    }

    pub(crate) fn freescout(&self) -> FreeScout {
        let Connector::FreeScout(freescout) = &self.state.repo().connectors["freescout"] else {
            panic!()
        };
        freescout.clone()
    }

    pub(crate) fn at(&self, time: &str) {
        self.clock.store(at_time(time), Ordering::SeqCst);
    }

    pub(crate) async fn reconcile(&self) {
        reconcile(&self.state, &self.secrets, "freescout", &self.freescout()).await;
    }

    /// Stores what FreeScout's webhook would have posted for `event` with `conversation`.
    pub(crate) async fn hooked(&self, event: &str, conversation: &Value) {
        let (repo, body, event) = (self.state.repo(), conversation.to_string(), event.to_string());
        let now = self.state.now();
        self.state
            .db
            .write(move |tx| {
                let draft = read("freescout", 7, Some(&event), body.as_bytes(), now);
                let draft = draft.unwrap().unwrap();
                crate::hooks::store(tx, &repo, draft, now)
            })
            .await
            .unwrap();
    }

    pub(crate) async fn rows(&self, sql: &'static str) -> Vec<String> {
        self.state
            .db
            .read(move |conn| {
                let mut query = conn.prepare(sql)?;
                let rows = query.query_map([], |row| row.get::<_, String>(0))?;
                Ok(rows.map(Result::unwrap).collect())
            })
            .await
            .unwrap()
    }
}

fn at_time(time: &str) -> Millis {
    millis(time).unwrap()
}

/// A conversation as FreeScout's API and webhook send it, with the first mail and a reply from
/// its customer, newest first.
pub(crate) fn conversation() -> Value {
    let ann = json!({ "id": 12, "type": "customer", "firstName": "Ann", "lastName": "Smith",
                      "email": "ann@customer.example" });
    json!({
        "id": 481, "number": 1017, "threadsCount": 2, "type": "email", "folderId": 1,
        "status": "active", "state": "published",
        "subject": "Invoice 2026-118 shows last month's hours",
        "preview": "Thanks, but the hours are still wrong.", "mailboxId": 1, "assignee": null,
        "createdBy": ann, "createdAt": "2026-12-14T09:00:00Z",
        "updatedAt": "2026-12-14T09:30:00Z", "closedBy": null, "closedByUser": null,
        "closedAt": null, "customer": ann, "cc": [], "bcc": [], "customFields": [],
        "_embedded": { "threads": [
            { "id": 902, "type": "customer", "status": "active", "state": "published",
              "body": "<div>Thanks, but the hours are <b>still</b> wrong.</div>",
              "customer": ann, "createdBy": ann, "createdAt": "2026-12-14T09:30:00Z",
              "_embedded": { "attachments": [] } },
            { "id": 901, "type": "customer", "status": "active", "state": "published",
              "body": "<p>Hi,<br>invoice 2026-118 bills last month's hours.</p><p>Ann</p>",
              "customer": ann, "createdBy": ann, "createdAt": "2026-12-14T09:00:00Z",
              "_embedded": { "attachments": [] } }
        ] }
    })
}

/// `thread` added as the newest thread of `conversation`, by FreeScout user 7.
pub(crate) fn with_thread(mut conversation: Value, id: u64, kind: &str, body: &str) -> Value {
    let user = json!({ "id": 7, "type": "user", "firstName": "Bot", "lastName": "Host",
                       "email": "bots@example.com" });
    let thread = json!({ "id": id, "type": kind, "status": "active", "state": "published",
                         "body": body, "createdBy": user, "createdAt": "2026-12-14T10:00:00Z" });
    let threads = conversation["_embedded"]["threads"].as_array_mut().unwrap();
    threads.insert(0, thread);
    conversation["updatedAt"] = json!("2026-12-14T10:00:00Z");
    conversation
}

const ANOTHER_USER: u64 = 8;

fn posted(event: &str, conversation: &Value) -> Result<Option<Draft>, String> {
    read("freescout", ANOTHER_USER, Some(event), conversation.to_string().as_bytes(), NOW)
}

fn event(event: &str, conversation: &Value) -> Event {
    posted(event, conversation).unwrap().unwrap().event
}

#[test]
fn a_signature_is_the_hmac_sha1_of_the_raw_body_in_base64() {
    let body = b"The quick brown fox jumps over the lazy dog";
    assert!(signs("key", body, "3nybhbi3iqa8ino29wqQcBydtNk="), "RFC 2202's vector");
    assert!(signs("key", body, " 3nybhbi3iqa8ino29wqQcBydtNk=\r\n"));
    let cat = b"The quick brown fox jumps over the lazy cat";
    assert!(!signs("key", cat, "3nybhbi3iqa8ino29wqQcBydtNk="));
    assert!(!signs("other", body, "3nybhbi3iqa8ino29wqQcBydtNk="));
    assert!(!signs("key", body, "de7c9b85b8b78aa6bc8a7a36f70a90701c9db4d9"), "hex is not it");
    assert!(!signs("key", body, ""));
}

#[test]
fn a_new_conversation_is_a_ticket_from_its_customer_with_its_first_mail_as_text() {
    let created = event("convo.created", &conversation());
    assert_eq!(created.kind, CREATED);
    assert_eq!(created.id, "created/481");
    assert_eq!(created.connector, "freescout");
    assert_eq!(created.subject, "freescout:conversation/481");
    assert_eq!(created.title, "Invoice 2026-118 shows last month's hours");
    assert_eq!(created.actor, Some(json!({ "freescout": "customer/12" })));
    assert_eq!(created.occurred_at, "2026-12-14T09:00:00Z");
    assert!(created.body.contains("FreeScout conversation #1017"), "{}", created.body);
    assert!(created.body.contains("Ann Smith <ann@customer.example>"), "{}", created.body);
    assert!(created.body.contains("invoice 2026-118 bills last month's hours"), "{}", created.body);
    assert!(!created.body.contains("<p>") && !created.body.contains("still"), "{}", created.body);
    assert_eq!(created.data["conversation"]["number"], json!(1017));
    assert_eq!(created.data["conversation"]["status"], json!("active"));
    assert_eq!(created.data["customer"]["email"], json!("ann@customer.example"));
    assert_eq!(created.data["thread"]["id"], json!(901));
    assert_eq!(created.data["event"], json!("convo.created"));
}

#[test]
fn a_reply_is_the_newest_thread_of_its_kind_whatever_the_order_sent() {
    let mut oldest_first = conversation();
    oldest_first["_embedded"]["threads"].as_array_mut().unwrap().reverse();
    for sent in [conversation(), oldest_first] {
        let reply = event("convo.customer.reply.created", &sent);
        assert_eq!((reply.kind.as_str(), reply.id.as_str()), (CUSTOMER_REPLY, "thread/902"));
        assert!(reply.body.contains("Thanks, but the hours are still wrong."), "{}", reply.body);
        assert!(!reply.body.contains("bills last month"), "{}", reply.body);
        assert_eq!(reply.actor, Some(json!({ "freescout": "customer/12" })));
        assert_eq!(reply.occurred_at, "2026-12-14T09:30:00Z");
    }
}

#[test]
fn the_hosts_own_note_or_reply_coming_back_is_no_news() {
    let noted = with_thread(conversation(), 903, "note", "<p>Checked the invoice run.</p>");
    let body = noted.to_string();
    let own = read("freescout", 7, Some("convo.note.created"), body.as_bytes(), NOW);
    assert_eq!(own, Ok(None), "the host's user 7 posted it");
    let answered = with_thread(conversation(), 904, "message", "Fixed.").to_string();
    let own = read("freescout", 7, Some("convo.agent.reply.created"), answered.as_bytes(), NOW);
    assert_eq!(own, Ok(None));
    let theirs = read("freescout", 8, Some("convo.note.created"), body.as_bytes(), NOW);
    assert_eq!(theirs.unwrap().unwrap().event.id, "thread/903", "a colleague's note is news");
}

#[tokio::test]
async fn a_reconcile_skips_what_the_host_posted_itself() {
    let host = Host::new().await;
    host.reconcile().await;
    let mine = with_thread(conversation(), 903, "note", "<p>Checked the invoice run.</p>");
    let mut theirs = with_thread(mine, 904, "note", "<p>I'll call Ann.</p>");
    theirs["_embedded"]["threads"][0]["createdBy"]["id"] = json!(8);
    host.fake.hold(theirs);
    host.at("2026-12-14T10:05:00Z");
    host.reconcile().await;
    let events = host.rows("SELECT external_id FROM events ORDER BY id").await;
    assert_eq!(events, ["thread/902", "thread/904"], "902 is Ann's, 904 a colleague's");
}

#[test]
fn what_happened_in_freescout_itself_comes_from_no_one_outside() {
    let noted = with_thread(conversation(), 903, "note", "<p>Checked the invoice run.</p>");
    let note = event("convo.note.created", &noted);
    assert_eq!((note.kind.as_str(), note.id.as_str()), (NOTE_ADDED, "thread/903"));
    assert_eq!(note.actor, None);
    assert!(note.body.contains("Checked the invoice run."), "{}", note.body);
    assert!(note.body.contains("Bot Host (FreeScout user 7)"), "{}", note.body);
    assert_eq!(note.title, "Note on #1017: Invoice 2026-118 shows last month's hours");

    let answered = with_thread(conversation(), 904, "message", "Fixed, see the new invoice.");
    let reply = event("convo.agent.reply.created", &answered);
    let shown = (reply.kind.as_str(), reply.id.as_str(), reply.actor);
    assert_eq!(shown, (AGENT_REPLY, "thread/904", None));

    let mut closed = conversation();
    closed["status"] = json!("closed");
    let status = event("convo.status", &closed);
    assert_eq!(status.kind, STATUS_CHANGED);
    assert_eq!(status.id, "status/481/closed/2026-12-14T09:30:00Z");
    assert_eq!(status.title, "#1017 is closed: Invoice 2026-118 shows last month's hours");
    assert_eq!(status.actor, None);
    assert_eq!(status.data["thread"], Value::Null);

    let mut by_agent = conversation();
    by_agent["createdBy"] = json!({ "id": 3, "type": "user", "email": "me@example.com" });
    assert_eq!(event("convo.created", &by_agent).actor, None, "the owner's staff opened it");
    let mut by_nobody = conversation();
    by_nobody["createdBy"] = Value::Null;
    by_nobody["_embedded"]["threads"][1]["createdBy"] = Value::Null;
    let unknown = event("convo.created", &by_nobody);
    assert_eq!(unknown.actor, Some(json!({ "freescout": "unknown" })), "no author is outside");
}

#[test]
fn an_event_the_host_does_not_follow_is_ignored_and_a_broken_one_refused() {
    assert_eq!(posted("convo.assigned", &conversation()), Ok(None));
    assert_eq!(posted("customer.created", &json!({ "id": 12 })), Ok(None));
    let none = read("freescout", ANOTHER_USER, None, b"{}", NOW).unwrap_err();
    assert!(none.contains("X-FreeScout-Event"), "{none}");
    let junk =
        read("freescout", ANOTHER_USER, Some("convo.created"), b"not json", NOW).unwrap_err();
    assert!(junk.contains("no conversation"), "{junk}");
    for id in [json!(0), json!("481"), json!(-1), Value::Null] {
        let mut odd = conversation();
        odd["id"] = id.clone();
        assert!(posted("convo.created", &odd).is_err(), "{id}");
    }
    let note = posted("convo.note.created", &conversation()).unwrap_err();
    assert!(note.contains("holds no note thread"), "{note}");
}

#[test]
fn what_a_customer_wrote_reaches_a_title_as_one_short_line_and_the_text_clipped() {
    let mut odd = conversation();
    odd["subject"] = json!(format!("Invoice\r\nBcc: x@evil.example {}", "x".repeat(400)));
    odd["_embedded"]["threads"][1]["body"] = json!(format!("<p>{}</p>", "word ".repeat(9_000)));
    let created = event("convo.created", &odd);
    assert!(!created.title.contains(['\r', '\n']), "{}", created.title);
    assert!(created.title.starts_with("Invoice Bcc: x@evil.example"), "{}", created.title);
    assert!(created.title.chars().count() <= TITLE_MAX + 1, "{}", created.title.len());
    assert!(created.body.chars().count() <= TEXT_MAX + 1, "{}", created.body.len());
    let mut no_subject = conversation();
    no_subject["subject"] = Value::Null;
    assert_eq!(event("convo.created", &no_subject).title, "FreeScout conversation #1017");
}

fn json_of(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

#[tokio::test]
async fn the_first_reconcile_starts_from_now_and_reads_nothing_of_the_past() {
    let host = Host::new().await;
    host.fake.hold(conversation());
    host.reconcile().await;
    assert!(host.fake.with(|served| served.heard.is_empty()), "no call");
    assert_eq!(host.rows("SELECT cursor FROM cursors").await, ["2026-12-14T09:20:00Z"]);
    assert!(host.rows("SELECT external_id FROM events").await.is_empty());
}

#[tokio::test]
async fn a_reconcile_reports_a_reply_the_hook_never_told_and_only_once() {
    let host = Host::new().await;
    host.reconcile().await;
    host.fake.hold(conversation());
    host.at("2026-12-14T09:35:00Z");
    host.reconcile().await;
    let heard = host.fake.with(|served| served.heard.clone());
    assert_eq!(heard.len(), 1, "{heard:?}");
    let (call, key) = &heard[0];
    assert_eq!(key.as_deref(), Some("api-key-1"));
    let wanted = ["updatedSince=2026-12-14T09%3A18%3A00Z", "sortField=updatedAt", "sortOrder=asc",
                  "embed=threads", "page=1", "pageSize=50"];
    for part in wanted {
        assert!(call.contains(part), "{part}: {call}");
    }
    let events = host.rows("SELECT kind || ' ' || external_id FROM events").await;
    assert_eq!(events, ["ticket.customer_reply thread/902"], "the first mail predates the round");
    let data = json_of(&host.rows("SELECT data FROM events").await[0]);
    assert_eq!(data["synthetic"], json!(true), "{data}");
    assert_eq!(host.rows("SELECT origin FROM events").await, ["outsider"]);
    assert_eq!(host.rows("SELECT cursor FROM cursors").await, ["2026-12-14T09:30:00Z"]);
    let logged = json_of(&host.rows("SELECT data FROM log WHERE type = 'connector.reconciled'")
        .await[0]);
    assert_eq!(logged["reported"], json!(["freescout:conversation/481 thread/902"]));

    host.at("2026-12-14T09:40:00Z");
    host.reconcile().await;
    assert_eq!(host.rows("SELECT external_id FROM events").await.len(), 1, "once");
}

#[tokio::test]
async fn what_the_hook_stored_is_not_reported_again_but_a_status_it_missed_is() {
    let host = Host::new().await;
    host.reconcile().await;
    host.hooked("convo.customer.reply.created", &conversation()).await;
    let mut closed = conversation();
    closed["status"] = json!("closed");
    closed["updatedAt"] = json!("2026-12-14T09:40:00Z");
    host.fake.hold(closed);
    host.at("2026-12-14T09:45:00Z");
    host.reconcile().await;
    let events = host.rows("SELECT external_id FROM events ORDER BY id").await;
    assert_eq!(events, ["thread/902", "status/481/closed/2026-12-14T09:40:00Z"]);
    host.at("2026-12-14T09:50:00Z");
    host.reconcile().await;
    assert_eq!(host.rows("SELECT external_id FROM events").await.len(), 2, "heard closed now");
}

#[tokio::test]
async fn a_conversation_new_since_the_last_round_is_a_ticket_with_its_first_mail() {
    let host = Host::new().await;
    host.reconcile().await;
    let mut new = conversation();
    new["id"] = json!(482);
    new["createdAt"] = json!("2026-12-14T09:25:00Z");
    new["_embedded"]["threads"][0]["id"] = json!(912);
    new["_embedded"]["threads"][1]["id"] = json!(911);
    new["_embedded"]["threads"][1]["createdAt"] = json!("2026-12-14T09:25:00Z");
    host.fake.hold(new);
    host.at("2026-12-14T09:35:00Z");
    host.reconcile().await;
    let events = host.rows("SELECT kind || ' ' || external_id FROM events ORDER BY id").await;
    assert_eq!(events, ["ticket.created created/482", "ticket.customer_reply thread/912"]);
}

#[tokio::test]
async fn a_freescout_without_its_module_or_taking_another_key_says_so_as_its_health() {
    let host = Host::new().await;
    host.reconcile().await;
    host.fake.with(|served| served.status = Some(404));
    host.at("2026-12-14T09:35:00Z");
    host.reconcile().await;
    let why = |host: &Host| {
        host.state.connectors.of("freescout").problems[&crate::connectors::Part::Reconcile].clone()
    };
    assert!(why(&host).contains("API & Webhooks module is off"), "{}", why(&host));
    assert!(why(&host).contains("/help/api/conversations"), "{}", why(&host));
    std::fs::write(host.secrets.join("freescout-key"), "api-key-2").unwrap();
    host.fake.with(|served| served.status = None);
    host.reconcile().await;
    assert!(why(&host).contains("refuses the API key (401"), "{}", why(&host));
    assert!(!why(&host).contains("api-key"), "{}", why(&host));
    assert_eq!(host.rows("SELECT cursor FROM cursors").await, ["2026-12-14T09:20:00Z"]);
}

#[tokio::test]
async fn a_long_list_is_read_four_pages_a_round() {
    let host = Host::new().await;
    host.reconcile().await;
    host.fake.hold(conversation());
    host.fake.with(|served| served.pages = Some(6));
    host.at("2026-12-14T09:35:00Z");
    host.reconcile().await;
    let pages: Vec<String> = host.fake.with(|served| {
        served.heard.iter().map(|(call, _)| call.split("page=").nth(1).unwrap()[..1].to_string())
            .collect()
    });
    assert_eq!(pages, ["1", "2", "3", "4"]);
}
