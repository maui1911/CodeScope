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
    let raw = query.0.unwrap_or_default();
    if let Some(status) = fake.hear(format!("GET /api/conversations?{raw}"), &headers) {
        return status.into_response();
    }
    let asked: BTreeMap<String, String> =
        reqwest::Url::parse(&format!("http://fake/?{raw}")).unwrap().query_pairs().into_owned()
            .collect();
    let since = asked.get("updatedSince").map(|since| millis(since).unwrap());
    let number = |key: &str, or: usize| asked.get(key).map_or(or, |n| n.parse().unwrap());
    let (page, size) = (number("page", 1), number("pageSize", 50));
    let threads = asked.get("embed").is_some_and(|embed| embed == "threads");
    let served = fake.0.lock().unwrap();
    let updated = |c: &Value| c["updatedAt"].as_str().and_then(millis);
    let mut conversations: Vec<Value> = served
        .conversations
        .values()
        .filter(|c| since.is_none_or(|since| updated(c) >= Some(since)))
        .cloned()
        .collect();
    conversations.sort_by_key(|c| (updated(c), c["id"].as_u64()));
    let total = conversations.len();
    let shown: Vec<Value> = conversations
        .into_iter()
        .skip((page - 1) * size)
        .take(size)
        .map(|mut c| {
            if !threads {
                c.as_object_mut().unwrap().remove("_embedded");
            }
            c
        })
        .collect();
    let page = json!({ "size": size, "totalElements": total,
                       "totalPages": total.div_ceil(size).max(1), "number": page });
    axum::Json(json!({ "_embedded": { "conversations": shown }, "page": page })).into_response()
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
    dir: TempDir,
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
        Host { dir, state, secrets, fake, clock }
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

    /// Has `owner.json` name `ids` as the owner's FreeScout users.
    pub(crate) fn owner_names(&self, ids: &str) {
        let root = self.dir.path().join("repo");
        let owner = root.join("owner.json");
        let named = std::fs::read_to_string(&owner).unwrap().replace(
            r#""email": ["me@example.com"]"#,
            &format!(r#""email": ["me@example.com"], "freescout": {ids}"#),
        );
        std::fs::write(&owner, named).unwrap();
        self.state.accept(Repo::load(&root).unwrap());
    }

    /// The reconcile's cursor: where it stopped, and since when it has been catching up.
    pub(crate) async fn kept(&self) -> (String, Option<String>) {
        let kept = json_of(&self.rows("SELECT cursor FROM cursors").await[0]);
        let at = kept["at"].as_str().unwrap().to_string();
        (at, kept["floor"].as_str().map(str::to_string))
    }

    /// Why the reconcile is failing.
    pub(crate) fn problem(&self) -> String {
        let status = self.state.connectors.of("freescout");
        status.problems[&crate::connectors::Part::Reconcile].clone()
    }

    /// Stores what FreeScout's webhook would have posted for `event` with `conversation`.
    pub(crate) async fn hooked(&self, event: &str, conversation: &Value) {
        let (repo, body, event) = (self.state.repo(), conversation.to_string(), event.to_string());
        let now = self.state.now();
        self.state
            .db
            .write(move |tx| {
                let heard = read("freescout", 7, Some(&event), body.as_bytes(), now);
                let Ok(Heard::Event(draft)) = heard else {
                    panic!("{event} makes no event");
                };
                store(tx, &repo, *draft, now)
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

/// The conversation when it was new: Ann's first mail and nothing more.
pub(crate) fn opened() -> Value {
    let mut opened = conversation();
    opened["_embedded"]["threads"].as_array_mut().unwrap().remove(0);
    opened["threadsCount"] = json!(1);
    opened["updatedAt"] = json!("2026-12-14T09:00:00Z");
    opened
}

/// Conversation `id`, opened by Ann before the host's first round, with her reply at `updated`.
fn replied(id: u64, updated: &str) -> Value {
    let mut replied = conversation();
    replied["id"] = json!(id);
    replied["number"] = json!(id + 1000);
    replied["updatedAt"] = json!(updated);
    replied["_embedded"]["threads"][0]["id"] = json!(id * 10 + 2);
    replied["_embedded"]["threads"][0]["createdAt"] = json!(updated);
    replied["_embedded"]["threads"][1]["id"] = json!(id * 10 + 1);
    replied
}

fn later(time: &str, seconds: u64) -> String {
    rfc3339(at_time(time) + i64::try_from(seconds).unwrap() * SECOND)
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

fn posted(event: &str, conversation: &Value) -> Result<Heard, String> {
    read("freescout", ANOTHER_USER, Some(event), conversation.to_string().as_bytes(), NOW)
}

fn event(event: &str, conversation: &Value) -> Event {
    match posted(event, conversation) {
        Ok(Heard::Event(draft)) => draft.event,
        other => panic!("{event}: {other:?}"),
    }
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
    let created = event("convo.created", &opened());
    assert_eq!(created.kind, CREATED);
    assert_eq!(created.id, "created/481");
    assert_eq!(created.connector, "freescout");
    assert_eq!(created.subject, "freescout:conversation/481");
    assert_eq!(created.title, "Invoice 2026-118 shows last month's hours");
    assert_eq!(created.actor, Some(json!({ "freescout": "freescout:customer/12" })));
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
        assert_eq!(reply.actor, Some(json!({ "freescout": "freescout:customer/12" })));
        assert_eq!(reply.occurred_at, "2026-12-14T09:30:00Z");
    }
}

#[test]
fn the_hosts_own_note_or_reply_coming_back_is_no_news() {
    let noted = with_thread(conversation(), 903, "note", "<p>Checked the invoice run.</p>");
    let body = noted.to_string();
    let mine = Ok(Heard::Ignored("the host posted this thread itself"));
    let own = read("freescout", 7, Some("convo.note.created"), body.as_bytes(), NOW);
    assert_eq!(own, mine, "the host's user 7 posted it");
    let answered = with_thread(conversation(), 904, "message", "Fixed.").to_string();
    let own = read("freescout", 7, Some("convo.agent.reply.created"), answered.as_bytes(), NOW);
    assert_eq!(own, mine);
    assert_eq!(event("convo.note.created", &noted).id, "thread/903", "a colleague's note is news");
}

#[test]
fn a_body_that_does_not_fit_its_event_is_left_to_the_reconcile() {
    let more =
        "the conversation holds more than its first thread; the reconcile reports what is new";
    assert_eq!(posted("convo.created", &conversation()), Ok(Heard::Ignored(more)));
    let noted = with_thread(conversation(), 903, "note", "<p>Checked.</p>");
    let newer = "a newer thread follows the event's own; the reconcile reports both";
    assert_eq!(posted("convo.customer.reply.created", &noted), Ok(Heard::Ignored(newer)));
    let own = read("freescout", 7, Some("convo.customer.reply.created"),
                   noted.to_string().as_bytes(), NOW);
    assert!(matches!(own, Ok(Heard::Event(_))), "the host's own note after it is no news: {own:?}");
}

#[test]
fn a_draft_or_a_line_of_history_is_no_thread() {
    let mut drafted = with_thread(conversation(), 905, "message", "<p>Dear Ann, half</p>");
    drafted["_embedded"]["threads"][0]["state"] = json!("draft");
    drafted["_embedded"]["threads"][0]["createdBy"]["id"] = json!(3);
    let history = json!({ "id": 906, "type": "lineitem", "state": "published",
                          "body": "Status changed to active",
                          "createdAt": "2026-12-14T10:01:00Z" });
    drafted["_embedded"]["threads"].as_array_mut().unwrap().insert(0, history);
    assert_eq!(event("convo.customer.reply.created", &drafted).id, "thread/902");
    let none = posted("convo.agent.reply.created", &drafted).unwrap_err();
    assert!(none.contains("holds no message thread"), "{none}");
}

#[tokio::test]
async fn a_reconcile_skips_what_the_host_posted_itself() {
    let host = Host::new().await;
    host.reconcile().await;
    let mine = with_thread(conversation(), 903, "note", "<p>Checked the invoice run.</p>");
    let mut theirs = with_thread(mine, 904, "note", "<p>I'll call Ann.</p>");
    theirs["_embedded"]["threads"][0]["createdBy"]["id"] = json!(8);
    let mut drafted = with_thread(theirs, 905, "message", "<p>Dear Ann, half</p>");
    drafted["_embedded"]["threads"][0]["createdBy"]["id"] = json!(8);
    drafted["_embedded"]["threads"][0]["state"] = json!("draft");
    host.fake.hold(drafted);
    host.at("2026-12-14T10:05:00Z");
    host.reconcile().await;
    let events = host.rows("SELECT external_id FROM events ORDER BY id").await;
    assert_eq!(events, ["thread/902", "thread/904"], "Ann's, a colleague's, and not the draft");
}

#[test]
fn a_freescout_user_is_named_and_only_a_customer_brings_the_subject_along() {
    let noted = with_thread(conversation(), 903, "note", "<p>Checked the invoice run.</p>");
    let note = event("convo.note.created", &noted);
    assert_eq!((note.kind.as_str(), note.id.as_str()), (NOTE_ADDED, "thread/903"));
    assert_eq!(note.actor, Some(json!({ "freescout": "freescout:user/7" })));
    assert!(note.body.contains("Checked the invoice run."), "{}", note.body);
    assert!(note.body.contains("Bot Host (FreeScout user 7)"), "{}", note.body);
    assert_eq!(note.title, "Note on #1017");
    assert!(!note.body.contains("Invoice 2026-118"), "{}", note.body);

    let answered = with_thread(conversation(), 904, "message", "Fixed, see the new invoice.");
    let reply = event("convo.agent.reply.created", &answered);
    let shown = (reply.kind.as_str(), reply.id.as_str(), reply.title.as_str());
    assert_eq!(shown, (AGENT_REPLY, "thread/904", "Reply on #1017"));

    let mut closed = conversation();
    closed["status"] = json!("closed");
    let status = event("convo.status", &closed);
    assert_eq!(status.kind, STATUS_CHANGED);
    assert_eq!(status.id, "status/481/closed/2026-12-14T09:30:00Z");
    assert_eq!(status.title, "#1017 is closed");
    assert_eq!(status.actor, None, "no one is named, so the router counts it as outside");
    assert_eq!(status.data["thread"], Value::Null);

    let mut around_a_mail = opened();
    around_a_mail["createdBy"] = json!({ "id": 3, "type": "user", "email": "me@example.com" });
    let created = event("convo.created", &around_a_mail);
    let ann = Some(json!({ "freescout": "freescout:customer/12" }));
    assert_eq!(created.actor, ann, "the mail it shows is Ann's");
    let mut by_nobody = opened();
    by_nobody["createdBy"] = Value::Null;
    by_nobody["_embedded"]["threads"][0]["createdBy"] = Value::Null;
    let unknown = event("convo.created", &by_nobody);
    assert_eq!(unknown.actor, None, "no author is outside");
    assert_eq!(unknown.title, "FreeScout conversation #1017", "and brings no subject");
}

#[tokio::test]
async fn a_freescout_user_the_owner_names_is_the_owner_and_anyone_else_is_outside() {
    let host = Host::new().await;
    let mut noted = with_thread(conversation(), 903, "note", "<p>Refund her.</p>");
    noted["_embedded"]["threads"][0]["createdBy"]["id"] = json!(3);
    host.hooked("convo.note.created", &noted).await;
    host.owner_names(r#"["freescout:user/3"]"#);
    let mut again = with_thread(noted, 904, "note", "<p>And close it.</p>");
    again["_embedded"]["threads"][0]["createdBy"]["id"] = json!(3);
    host.hooked("convo.note.created", &again).await;
    let mut closed = conversation();
    closed["status"] = json!("closed");
    closed["updatedAt"] = json!("2026-12-14T10:30:00Z");
    host.hooked("convo.status", &closed).await;
    let origins = host.rows("SELECT external_id || ' ' || origin FROM events ORDER BY id").await;
    assert_eq!(origins, ["thread/903 outsider", "thread/904 owner",
                         "status/481/closed/2026-12-14T10:30:00Z outsider"]);
}

#[tokio::test]
async fn a_status_heard_already_or_older_than_the_last_heard_is_not_stored_again() {
    let host = Host::new().await;
    let mut closed = conversation();
    closed["status"] = json!("closed");
    closed["updatedAt"] = json!("2026-12-14T09:40:00Z");
    host.hooked("convo.status", &closed).await;
    host.hooked("convo.status", &conversation()).await;
    let mut retried = closed.clone();
    retried["updatedAt"] = json!("2026-12-14T09:45:00Z");
    host.hooked("convo.status", &retried).await;
    let events = host.rows("SELECT external_id FROM events ORDER BY id").await;
    assert_eq!(events, ["status/481/closed/2026-12-14T09:40:00Z"], "older, then the same again");
    let mut active = conversation();
    active["updatedAt"] = json!("2026-12-14T09:50:00Z");
    host.hooked("convo.status", &active).await;
    assert_eq!(host.rows("SELECT external_id FROM events").await.len(), 2, "a newer one is news");
}

#[test]
fn an_event_the_host_does_not_follow_is_ignored_and_a_broken_one_refused() {
    let unfollowed = Ok(Heard::Ignored("the host does not follow this event"));
    assert_eq!(posted("convo.assigned", &conversation()), unfollowed);
    assert_eq!(posted("customer.created", &json!({ "id": 12 })), unfollowed);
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
    let mut odd = opened();
    odd["subject"] = json!(format!("Invoice\r\nBcc: x@evil.example {}", "x".repeat(400)));
    odd["_embedded"]["threads"][0]["body"] = json!(format!("<p>{}</p>", "word ".repeat(9_000)));
    let created = event("convo.created", &odd);
    assert!(!created.title.contains(['\r', '\n']), "{}", created.title);
    assert!(created.title.starts_with("Invoice Bcc: x@evil.example"), "{}", created.title);
    assert!(created.title.chars().count() <= TITLE_MAX + 1, "{}", created.title.len());
    assert!(created.body.chars().count() <= TEXT_MAX + 1, "{}", created.body.len());
    let mut no_subject = opened();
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
    assert_eq!(host.kept().await, ("2026-12-14T09:20:00Z".to_string(), None));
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
    assert_eq!(host.kept().await, ("2026-12-14T09:30:00Z".to_string(), None));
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
    let why = host.problem();
    assert!(why.contains("API & Webhooks module is off"), "{why}");
    assert!(why.contains("/help/api/conversations"), "{why}");
    std::fs::write(host.secrets.join("freescout-key"), "api-key-2").unwrap();
    host.fake.with(|served| served.status = None);
    host.reconcile().await;
    let why = host.problem();
    assert!(why.contains("refuses the API key (401"), "{why}");
    assert!(!why.contains("api-key"), "{why}");
    assert_eq!(host.kept().await, ("2026-12-14T09:20:00Z".to_string(), None));
}

fn backlog(host: &Host) {
    for n in 0..230 {
        host.fake.hold(replied(2000 + n, &later("2026-12-14T09:21:00Z", n * 10)));
    }
}

async fn found(host: &Host, id: &'static str) -> bool {
    let all = host.rows("SELECT external_id FROM events").await;
    all.iter().any(|external| external == id)
}

#[tokio::test]
async fn a_backlog_is_read_four_pages_a_round_and_the_rest_in_the_next() {
    let host = Host::new().await;
    host.reconcile().await;
    backlog(&host);
    host.at("2026-12-14T10:30:00Z");
    host.reconcile().await;
    assert_eq!(host.fake.with(|served| served.heard.len()), 4, "four pages past the cursor");
    let first = host.rows("SELECT external_id FROM events").await.len();
    assert!((190..230).contains(&first), "{first}");
    let (at, floor) = host.kept().await;
    assert_eq!(floor.as_deref(), Some("2026-12-14T09:18:00Z"), "it is catching up");
    assert!(("2026-12-14T09:50:00Z".."2026-12-14T09:59:00Z").contains(&at.as_str()), "{at}");
    let logged = host.rows("SELECT data FROM log WHERE type = 'connector.reconciled'").await;
    assert!(json_of(&logged[0])["held"].as_u64().unwrap() > 0, "{}", logged[0]);
    host.at("2026-12-14T10:35:00Z");
    host.reconcile().await;
    assert_eq!(host.rows("SELECT external_id FROM events").await.len(), 230, "each once");
    assert_eq!(host.kept().await, ("2026-12-14T09:59:10Z".to_string(), None));
}

#[tokio::test]
async fn a_reply_the_hook_missed_is_reported_after_a_backlog_moved_the_cursor_past_it() {
    let host = Host::new().await;
    host.reconcile().await;
    backlog(&host);
    let mut touched = replied(6000, "2026-12-14T09:22:00Z");
    touched["updatedAt"] = json!("2026-12-14T10:10:00Z");
    host.fake.hold(touched);
    host.at("2026-12-14T10:15:00Z");
    host.reconcile().await;
    assert!(!found(&host, "thread/60002").await, "it waits behind the backlog");
    host.at("2026-12-14T10:20:00Z");
    host.reconcile().await;
    assert!(found(&host, "thread/60002").await, "its 09:22 reply predates the moved cursor");
}

#[tokio::test]
async fn a_crowd_updated_in_one_second_is_paged_through() {
    let host = Host::new().await;
    host.reconcile().await;
    for n in 0..120 {
        host.fake.hold(replied(3000 + n, "2026-12-14T09:30:00Z"));
    }
    host.at("2026-12-14T09:35:00Z");
    host.reconcile().await;
    assert_eq!(host.rows("SELECT external_id FROM events").await.len(), 120);
    assert_eq!(host.kept().await, ("2026-12-14T09:30:00Z".to_string(), None));
}

#[tokio::test]
async fn more_than_a_round_of_conversations_in_the_overlap_does_not_hold_it_up() {
    let host = Host::new().await;
    host.at("2026-12-14T09:30:00Z");
    host.reconcile().await;
    for n in 0..250 {
        host.fake.hold(replied(4000 + n, "2026-12-14T09:29:30Z"));
    }
    host.fake.hold(replied(5000, "2026-12-14T09:31:00Z"));
    host.at("2026-12-14T09:35:00Z");
    host.reconcile().await;
    assert!(found(&host, "thread/50002").await, "the conversation past the crowd is read");
    assert_eq!(host.kept().await, ("2026-12-14T09:31:00Z".to_string(), None));
}

#[tokio::test]
async fn a_page_too_large_is_read_one_conversation_at_a_time_and_one_too_large_is_said() {
    let host = Host::new().await;
    host.reconcile().await;
    for n in 0..30 {
        host.fake.hold(replied(7000 + n, &later("2026-12-14T09:21:00Z", n)));
    }
    let mut huge = replied(7100, "2026-12-14T09:21:10Z");
    huge["_embedded"]["threads"][0]["body"] = json!("x".repeat(ANSWER_MAX + 1));
    host.fake.hold(huge);
    host.at("2026-12-14T09:35:00Z");
    host.reconcile().await;
    assert_eq!(host.rows("SELECT external_id FROM events").await.len(), 30, "all but the huge");
    let heard = host.fake.with(|served| served.heard.clone());
    let bare = heard.iter().filter(|(call, _)| call.contains("?") && !call.contains("embed="));
    assert_eq!(bare.count(), 1, "the page listed again without threads");
    let why = host.problem();
    assert!(why.contains("#8100, larger than 4 MiB with its threads"), "{why}");
    assert_eq!(host.kept().await, ("2026-12-14T09:21:29Z".to_string(), None), "past it");
}

#[tokio::test]
async fn a_conversation_the_reconcile_cannot_read_is_skipped_and_said() {
    let host = Host::new().await;
    host.reconcile().await;
    host.fake.hold(conversation());
    let mut odd = replied(8000, "2026-12-14T09:31:00Z");
    odd["_embedded"]["threads"][0]["id"] = json!("80002");
    host.fake.hold(odd);
    host.at("2026-12-14T09:35:00Z");
    host.reconcile().await;
    assert_eq!(host.rows("SELECT external_id FROM events").await, ["thread/902"]);
    let why = host.problem();
    assert!(why.contains("conversation 8000, as invalid type"), "{why}");
    assert_eq!(host.kept().await.0, "2026-12-14T09:31:00Z", "it moves past it");
}
