//! The API as a client sees it: requests through the router, the stream over a real socket.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use codescope_bots_proto::AskOption;
use codescope_bots_proto::api::{Change, PairRequest};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};
use tower::ServiceExt;

use crate::api::{self, AppState};
use crate::cases::{self, Asker, NewAsk};
use crate::config::Repo;
use crate::config::tests::write_repo;
use crate::connectors::Part;
use crate::db::Db;
use crate::devices;
use crate::store::{self, parse_ref};
use rusqlite::{OptionalExtension, params};
use crate::stream::{REPLAY, REVOKED};
use crate::time::{DAY, MINUTE};

struct Api {
    dir: TempDir,
    state: AppState,
    clock: Arc<AtomicI64>,
}

impl Api {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        write_repo(&repo_dir);
        let repo = Repo::load(&repo_dir).unwrap();
        let db = Db::open(&dir.path().join("host.db")).unwrap();
        let clock = Arc::new(AtomicI64::new(10 * DAY));
        let reading = clock.clone();
        let state = AppState::new(db, repo, Arc::new(move || reading.load(Ordering::SeqCst)));
        Api { dir, state, clock }
    }

    fn advance(&self, by: i64) {
        self.clock.fetch_add(by, Ordering::SeqCst);
    }

    async fn code(&self, scopes: &'static str) -> String {
        let now = self.state.now();
        self.state
            .db
            .write(move |tx| devices::create_code(tx, None, scopes, now))
            .await
            .unwrap()
    }

    /// A device paired with the approve scope and a PIN: its token and its PIN.
    async fn token_with_pin(&self) -> (String, String) {
        let now = self.state.now();
        let (code, pin) = self
            .state
            .db
            .write(move |tx| devices::create_code_with_pin(tx, None, "read,chat,approve", now))
            .await
            .unwrap();
        let (status, paired) =
            self.call(Method::POST, "/v1/pair", None, Some(json!({ "code": code }))).await;
        assert_eq!(status, StatusCode::OK, "{paired}");
        (paired["token"].as_str().unwrap().to_string(), pin)
    }

    /// Lets Sentinel run `docker.restart`, as the catalog the host serves says.
    fn serve_restart(&self) {
        let mut repo = (*self.state.repo()).clone();
        let action = crate::proposals::tests::restart("change");
        repo.actions.insert(action.id.clone(), action);
        let sentinel = repo.bots.get_mut("sentinel").unwrap();
        sentinel.config.actions = vec!["docker.restart".into()];
        self.state.accept(repo);
    }

    async fn token(&self, scopes: &'static str) -> String {
        let code = self.code(scopes).await;
        let (status, paired) = self
            .call(
                Method::POST,
                "/v1/pair",
                None,
                Some(json!({ "code": code })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{paired}");
        paired["token"].as_str().unwrap().to_string()
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder().method(method).uri(path);
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let body = match body {
            Some(json) => {
                request = request.header("content-type", "application/json");
                Body::from(json.to_string())
            }
            None => Body::empty(),
        };
        self.send(request.body(body).unwrap()).await
    }

    async fn send(&self, request: Request<Body>) -> (StatusCode, Value) {
        let response = api::router(self.state.clone())
            .oneshot(request)
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (status, json)
    }

    async fn get(&self, path: &str, token: &str) -> (StatusCode, Value) {
        self.call(Method::GET, path, Some(token), None).await
    }

    async fn post(&self, path: &str, token: &str, body: Value) -> (StatusCode, Value) {
        self.call(Method::POST, path, Some(token), Some(body)).await
    }

    async fn chat(&self, token: &str, text: &str) -> (String, String) {
        let (status, posted) = self
            .post(
                "/v1/cases",
                token,
                json!({ "bot": "sentinel", "text": text }),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{posted}");
        (
            posted["case"].as_str().unwrap().to_string(),
            posted["wake"].as_str().unwrap().to_string(),
        )
    }

    async fn ask(&self, case: &str) -> String {
        let (case, now) = (parse_ref("c", case).unwrap(), self.state.now());
        let id = self
            .state
            .db
            .write(move |tx| {
                cases::open_ask(
                    tx,
                    &NewAsk {
                        case,
                        asker: Asker::Bot("sentinel"),
                        question: "Restart the api?",
                        options: vec![option("A"), option("B")],
                        expires_at: None,
                        on_expiry: None,
                    },
                    now,
                )
            })
            .await
            .unwrap();
        store::ask_ref(id)
    }
}

fn option(key: &str) -> AskOption {
    AskOption {
        key: key.into(),
        label: key.into(),
        detail: String::new(),
        recommended: false,
    }
}

fn code_of(error: &Value) -> &str {
    error["error"]["code"].as_str().unwrap_or_default()
}

#[tokio::test]
async fn a_pairing_code_gives_one_device_a_token_that_reads_the_host() {
    let api = Api::new();
    let code = api.code("read,chat").await;
    let request = PairRequest {
        code: code.to_lowercase(),
        device: "Desk".into(),
        platform: "windows".into(),
        app_version: "0.10.0".into(),
    };
    let body = serde_json::to_value(&request).unwrap();
    let (status, paired) = api
        .call(Method::POST, "/v1/pair", None, Some(body.clone()))
        .await;
    assert_eq!(status, StatusCode::OK, "{paired}");
    assert_eq!(paired["host_name"], "ops");
    assert_eq!(paired["scopes"], json!(["read", "chat"]));
    let token = paired["token"].as_str().unwrap();
    let (status, host) = api.get("/v1/host", token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(host["name"], "ops");
    assert_eq!(host["api_version"], codescope_bots_proto::API_VERSION);
    assert_eq!(host["backends"], json!(["claude", "claude-api"]));
    let (status, again) = api.call(Method::POST, "/v1/pair", None, Some(body)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(code_of(&again), "pair_refused");
}

#[tokio::test]
async fn wrong_codes_in_a_row_withdraw_the_open_one() {
    let api = Api::new();
    let code = api.code("read").await;
    for _ in 0..devices::WRONG_CODES {
        let (status, _) = api
            .call(
                Method::POST,
                "/v1/pair",
                None,
                Some(json!({ "code": "000-000-000" })),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let (status, refused) = api
        .call(
            Method::POST,
            "/v1/pair",
            None,
            Some(json!({ "code": code })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
}

#[tokio::test]
async fn a_request_without_a_paired_token_is_refused() {
    let api = Api::new();
    let (status, error) = api.call(Method::GET, "/v1/host", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(code_of(&error), "unauthorized");
    let (status, _) = api.get("/v1/host", "csb_0123").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_revoked_device_is_signed_out_at_once() {
    let api = Api::new();
    let token = api.token("read").await;
    let device = {
        let token = token.clone();
        api.state
            .db
            .read(move |conn| devices::by_token(conn, &token))
            .await
            .unwrap()
            .unwrap()
    };
    let now = api.state.now();
    api.state
        .db
        .write(move |tx| devices::revoke(tx, &device.id, now))
        .await
        .unwrap();
    let (status, error) = api.get("/v1/bots", &token).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(code_of(&error), "revoked");
}

#[tokio::test]
async fn a_device_acts_only_within_its_scopes() {
    let api = Api::new();
    let reader = api.token("read").await;
    let (status, error) = api
        .post(
            "/v1/cases",
            &reader,
            json!({ "bot": "sentinel", "text": "hi" }),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(code_of(&error), "scope");
    let (status, _) = api
        .call(Method::POST, "/v1/bots/sentinel/pause", Some(&reader), None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = api.get("/v1/bots", &reader).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn a_conversation_opens_a_chat_case_that_wakes_the_bot() {
    let api = Api::new();
    let token = api.token("read,chat").await;
    let (case, wake) = api.chat(&token, "  Is the api all right?\n").await;
    let (status, detail) = api.get(&format!("/v1/cases/{case}"), &token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["kind"], "chat");
    assert_eq!(detail["bot"], "sentinel");
    assert_eq!(detail["title"], "Is the api all right?");
    assert_eq!(detail["priority"], "normal", "a question is answered first, and is no alarm");
    assert_eq!(detail["tainted"], false);
    let event = detail["timeline"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "event")
        .unwrap();
    assert_eq!(event["data"]["body"], "Is the api all right?");
    assert_eq!(event["data"]["origin"], "owner");
    assert!(
        event["data"]["actor"]["codescope"]
            .as_str()
            .unwrap()
            .starts_with("d_")
    );
    let (_, wake) = api.get(&format!("/v1/wakes/{wake}"), &token).await;
    assert_eq!(wake["status"], "queued");
    assert_eq!(wake["priority"], "urgent");
    assert_eq!(wake["events"].as_array().unwrap().len(), 1);
    let (_, bots) = api.get("/v1/bots", &token).await;
    assert_eq!(bots["bots"][0]["id"], "sentinel");
    assert_eq!(bots["bots"][0]["open_cases"], 1);
    let (_, page) = api
        .get("/v1/cases?status=open,needs_you&bot=sentinel", &token)
        .await;
    assert_eq!(page["cases"][0]["id"], case);
    let (_, bot) = api.get("/v1/bots/sentinel", &token).await;
    assert_eq!(bot["config"]["name"], "Sentinel");
    assert_eq!(bot["watches"].as_array().unwrap().len(), 3);
    assert_eq!(bot["wakes"][0]["status"], "queued");
}

#[tokio::test]
async fn a_bot_works_while_one_of_its_wakes_runs() {
    let api = Api::new();
    let token = api.token("read,chat").await;
    api.chat(&token, "Hello").await;
    let (_, bots) = api.get("/v1/bots", &token).await;
    assert_eq!(bots["bots"][0]["working"], false);
    let (repo, now) = (api.state.repo(), api.state.now());
    let started = api
        .state
        .db
        .write(move |tx| crate::wakes::start_next(tx, &repo, &|_| true, now))
        .await
        .unwrap();
    assert!(started.is_some());
    let (_, bots) = api.get("/v1/bots", &token).await;
    assert_eq!(bots["bots"][0]["working"], true);
}

#[tokio::test]
async fn a_message_sent_twice_with_one_client_id_counts_once() {
    let api = Api::new();
    let token = api.token("read,chat").await;
    let (case, _) = api.chat(&token, "Hello").await;
    let path = format!("/v1/cases/{case}/messages");
    let message = json!({ "text": "And the database?", "client_id": "m-1" });
    let (status, first) = api.post(&path, &token, message.clone()).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{first}");
    assert_eq!(first["case"], case);
    let (status, second) = api.post(&path, &token, message).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(second["case"], case);
    assert!(second.get("wake").is_none());
    let (_, detail) = api.get(&format!("/v1/cases/{case}"), &token).await;
    let events = detail["timeline"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "event")
        .count();
    assert_eq!(events, 2);
}

#[tokio::test]
async fn a_message_on_a_case_resolved_long_ago_opens_one_that_follows_it() {
    let api = Api::new();
    let token = api.token("read,chat").await;
    let (case, _) = api.chat(&token, "Hello").await;
    let (status, _) = api
        .call(
            Method::POST,
            &format!("/v1/cases/{case}/resolve"),
            Some(&token),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    api.advance(2 * DAY);
    let (_, posted) = api
        .post(
            &format!("/v1/cases/{case}/messages"),
            &token,
            json!({ "text": "Again?" }),
        )
        .await;
    let newer = posted["case"].as_str().unwrap();
    assert_ne!(newer, case);
    let (_, detail) = api.get(&format!("/v1/cases/{newer}"), &token).await;
    assert_eq!(detail["follows"], case);
}

#[tokio::test]
async fn what_does_not_exist_is_not_found() {
    let api = Api::new();
    let token = api.token("read,chat").await;
    for (method, path, body) in [
        (
            Method::POST,
            "/v1/cases",
            Some(json!({ "bot": "sentnel", "text": "hi" })),
        ),
        (
            Method::POST,
            "/v1/cases/c_999/messages",
            Some(json!({ "text": "hi" })),
        ),
        (Method::GET, "/v1/cases/c_999", None),
        (Method::GET, "/v1/cases/41", None),
        (Method::GET, "/v1/bots/sentnel", None),
        (Method::GET, "/v1/wakes/w_9", None),
        (
            Method::POST,
            "/v1/asks/a_9/answer",
            Some(json!({ "option": "A" })),
        ),
        (Method::POST, "/v1/cases/c_999/resolve", None),
        (Method::GET, "/v1/nothing", None),
    ] {
        let (status, error) = api.call(method.clone(), path, Some(&token), body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}: {error}");
        assert_eq!(code_of(&error), "not_found", "{path}");
    }
}

#[tokio::test]
async fn bad_input_is_refused_in_the_error_shape() {
    let api = Api::new();
    let token = api.token("read,chat").await;
    let (case, _) = api.chat(&token, "Hello").await;
    let ask = api.ask(&case).await;
    let raw = Request::post("/v1/cases")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from("{not json"))
        .unwrap();
    let (status, error) = api.send(raw).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(code_of(&error), "bad_request");
    for (path, body) in [
        ("/v1/cases", json!({ "bot": "sentinel", "txt": "hi" })),
        ("/v1/cases", json!({ "bot": "sentinel", "text": "   " })),
        (
            "/v1/cases",
            json!({ "bot": "sentinel", "text": "x".repeat(api::MAX_TEXT + 1) }),
        ),
        (
            "/v1/cases",
            json!({ "bot": "sentinel", "text": "hi", "client_id": "a/b" }),
        ),
        (&format!("/v1/asks/{ask}/answer"), json!({})),
        (
            &format!("/v1/asks/{ask}/answer"),
            json!({ "option": "A", "text": "also" }),
        ),
        (&format!("/v1/asks/{ask}/answer"), json!({ "option": "Z" })),
    ] {
        let (status, error) = api.post(path, &token, body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path} {body}: {error}");
        assert_eq!(code_of(&error), "bad_request");
    }
    for path in [
        "/v1/cases?status=closed",
        "/v1/cases?before=41",
        "/v1/asks?status=gone",
    ] {
        let (status, error) = api.get(path, &token).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {error}");
    }
}

#[tokio::test]
async fn the_owner_answers_an_ask_once() {
    let api = Api::new();
    let token = api.token("read,chat").await;
    let (case, _) = api.chat(&token, "Hello").await;
    let ask = api.ask(&case).await;
    let (_, open) = api.get("/v1/asks", &token).await;
    assert_eq!(open["asks"][0]["id"], ask);
    assert_eq!(open["asks"][0]["status"], "open");
    let (_, detail) = api.get(&format!("/v1/cases/{case}"), &token).await;
    assert_eq!(detail["status"], "needs_you");
    assert_eq!(detail["open_asks"], json!([ask]));
    let path = format!("/v1/asks/{ask}/answer");
    let (status, _) = api.post(&path, &token, json!({ "option": "A" })).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, error) = api.post(&path, &token, json!({ "option": "B" })).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(code_of(&error), "ask_closed");
    let (_, open) = api.get("/v1/asks", &token).await;
    assert_eq!(open["asks"], json!([]));
    let (_, answered) = api
        .get(&format!("/v1/asks?status=answered&case={case}"), &token)
        .await;
    assert_eq!(answered["asks"][0]["answer"], json!({ "option": "A" }));
    let (_, detail) = api.get(&format!("/v1/cases/{case}"), &token).await;
    let answer = detail["timeline"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "answer")
        .unwrap();
    assert!(
        answer["data"]["via"]
            .as_str()
            .unwrap()
            .starts_with("codescope:d_")
    );
}

#[tokio::test]
async fn the_owner_resolves_reopens_and_pauses() {
    let api = Api::new();
    let token = api.token("read,chat").await;
    let (case, _) = api.chat(&token, "Hello").await;
    let post = |path: String| {
        let token = token.clone();
        let api = &api;
        async move { api.call(Method::POST, &path, Some(&token), None).await }
    };
    let (status, _) = post(format!("/v1/cases/{case}/resolve")).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, detail) = api.get(&format!("/v1/cases/{case}"), &token).await;
    assert_eq!(detail["status"], "resolved");
    assert!(detail["resolved_at"].is_string());
    let (status, _) = post(format!("/v1/cases/{case}/reopen")).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, detail) = api.get(&format!("/v1/cases/{case}"), &token).await;
    assert_eq!(detail["status"], "open");
    let host_case = {
        let now = api.state.now();
        let id = api
            .state
            .db
            .write(move |tx| cases::host_case(tx, now))
            .await
            .unwrap();
        store::case_ref(id)
    };
    let (status, error) = post(format!("/v1/cases/{host_case}/resolve")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(code_of(&error), "host_case");
    let (status, _) = post("/v1/bots/sentinel/pause".into()).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, bots) = api.get("/v1/bots", &token).await;
    assert_eq!(bots["bots"][0]["paused"], true);
    let (status, _) = post("/v1/bots/sentinel/resume".into()).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = post("/v1/bots/sentnel/pause".into()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_log_pages_newest_first_too() {
    let api = Api::new();
    let token = api.token("read").await;
    let seqs = |page: &Value| {
        let entries = page["entries"].as_array().unwrap().iter();
        entries.map(|e| e["seq"].as_i64().unwrap()).collect::<Vec<_>>()
    };
    let (_, all) = api.get("/v1/log", &token).await;
    let mut expected = seqs(&all);
    expected.reverse();
    let mut read = Vec::new();
    let mut page = api.get("/v1/log?order=newest&limit=1", &token).await.1;
    while let Some(next) = page["next"].as_i64() {
        read.extend(seqs(&page));
        page = api.get(&format!("/v1/log?order=newest&limit=1&before={next}"), &token).await.1;
    }
    assert_eq!(read, expected);
    for mixed in ["before=3", "order=newest&after=1", "order=oldest"] {
        let (status, _) = api.get(&format!("/v1/log?{mixed}"), &token).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{mixed}");
    }
}

#[tokio::test]
async fn the_log_pages_oldest_first() {
    let api = Api::new();
    let token = api.token("read").await;
    let (_, page) = api.get("/v1/log?after=0&limit=2", &token).await;
    let entries = page["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["type"], "pair.code");
    let next = page["next"].as_i64().unwrap();
    let (_, rest) = api.get(&format!("/v1/log?after={next}"), &token).await;
    let kinds: Vec<&str> = rest["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["type"].as_str().unwrap())
        .collect();
    assert!(kinds.contains(&"device.paired"), "{kinds:?}");
    assert!(rest.get("next").is_none());
}

#[tokio::test]
async fn the_case_list_pages_newest_first() {
    let api = Api::new();
    let token = api.token("read,chat").await;
    let mut opened = Vec::new();
    for n in 0..3 {
        opened.push(api.chat(&token, &format!("chat {n}")).await.0);
    }
    let (_, first) = api.get("/v1/cases?bot=sentinel&limit=2", &token).await;
    assert_eq!(first["cases"][0]["id"], opened[2]);
    assert_eq!(first["cases"][1]["id"], opened[1]);
    let next = first["next"].as_str().unwrap();
    let (_, second) = api
        .get(
            &format!("/v1/cases?bot=sentinel&limit=2&before={next}"),
            &token,
        )
        .await;
    assert_eq!(second["cases"][0]["id"], opened[0]);
    assert!(second.get("next").is_none());
}

struct Served {
    api: Api,
    address: std::net::SocketAddr,
}

async fn serve() -> Served {
    let api = Api::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = api::router(api.state.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    tokio::spawn(crate::serve::follow_log(api.state.clone()));
    Served { api, address }
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect(served: &Served, token: &str, query: &str) -> Socket {
    let mut request = format!("ws://{}/v1/stream{query}", served.address)
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    tokio_tungstenite::connect_async(request).await.unwrap().0
}

async fn next(socket: &mut Socket) -> tungstenite::Message {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .expect("the stream sent nothing in 5 s")
            .expect("the stream ended")
            .unwrap();
        if !matches!(
            message,
            tungstenite::Message::Ping(_) | tungstenite::Message::Pong(_)
        ) {
            return message;
        }
    }
}

async fn change(socket: &mut Socket) -> Change {
    match next(socket).await {
        tungstenite::Message::Text(text) => serde_json::from_str(&text).unwrap(),
        other => panic!("expected a change, got {other:?}"),
    }
}

#[tokio::test]
async fn the_stream_replays_after_the_cursor_then_sends_changes_as_they_come() {
    let served = serve().await;
    let token = served.api.token("read,chat").await;
    let mut socket = connect(&served, &token, "?after=0").await;
    let mut kinds = Vec::new();
    loop {
        let change = change(&mut socket).await;
        kinds.push(change.kind.clone());
        if change.kind == "device.paired" {
            break;
        }
    }
    assert_eq!(kinds.first().map(String::as_str), Some("pair.code"));
    served.api.chat(&token, "Hello").await;
    let mut live = Vec::new();
    while !live.contains(&"wake.queued".to_string()) {
        live.push(change(&mut socket).await.kind);
    }
    assert!(live.contains(&"case.opened".to_string()), "{live:?}");
}

#[tokio::test]
async fn without_a_cursor_or_with_one_too_old_the_stream_starts_with_resync() {
    let served = serve().await;
    let token = served.api.token("read").await;
    let last = served.api.state.db.read(store::last_seq).await.unwrap();
    let mut fresh = connect(&served, &token, "").await;
    let resync = change(&mut fresh).await;
    assert_eq!(resync.kind, "resync");
    assert_eq!(resync.seq, last);
    served.api.advance(REPLAY + MINUTE);
    let mut old = connect(&served, &token, "?after=0").await;
    assert_eq!(change(&mut old).await.kind, "resync");
    let mut ahead = connect(&served, &token, &format!("?after={}", last + 100)).await;
    assert_eq!(change(&mut ahead).await.kind, "resync");
}

#[tokio::test]
async fn the_stream_of_a_revoked_device_closes() {
    let served = serve().await;
    let token = served.api.token("read").await;
    let mut socket = connect(&served, &token, "").await;
    assert_eq!(change(&mut socket).await.kind, "resync");
    let store_path = served.api.dir.path().join("host.db");
    let device = served
        .api
        .state
        .db
        .read({
            let token = token.clone();
            move |conn| devices::by_token(conn, &token)
        })
        .await
        .unwrap()
        .unwrap();
    let mut ctl = store::Store::open(&store_path).unwrap();
    let tx = ctl.begin().unwrap();
    devices::revoke(&tx, &device.id, served.api.state.now()).unwrap();
    tx.commit().unwrap();
    loop {
        match next(&mut socket).await {
            tungstenite::Message::Close(Some(frame)) => {
                assert_eq!(u16::from(frame.code), REVOKED);
                break;
            }
            tungstenite::Message::Text(_) => {}
            other => panic!("expected the close, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn the_stream_needs_a_token_and_a_websocket() {
    let served = serve().await;
    let request = format!("ws://{}/v1/stream", served.address)
        .into_client_request()
        .unwrap();
    let refused = tokio_tungstenite::connect_async(request).await.unwrap_err();
    assert!(
        matches!(&refused, tungstenite::Error::Http(r) if r.status() == StatusCode::UNAUTHORIZED),
        "{refused}"
    );
    let token = served.api.token("read").await;
    let (status, error) = served.api.get("/v1/stream", &token).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
}

async fn wake_of(api: &Api, token: &str, case: &str) -> Option<Value> {
    let (_, bot) = api.get("/v1/bots/sentinel", token).await;
    bot["wakes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["case"] == case && w["status"] == "queued")
        .cloned()
}

#[tokio::test]
async fn reopening_a_case_wakes_the_bot_for_what_resolving_left_waiting() {
    let api = Api::new();
    let token = api.token("read,chat").await;
    let (case, _) = api.chat(&token, "Is the api all right?").await;
    let post = |path: String| {
        let token = token.clone();
        let api = &api;
        async move { api.call(Method::POST, &path, Some(&token), None).await }
    };
    post(format!("/v1/cases/{case}/resolve")).await;
    assert!(
        wake_of(&api, &token, &case).await.is_none(),
        "resolving dropped the wake"
    );
    let (status, _) = post(format!("/v1/cases/{case}/reopen")).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let wake = wake_of(&api, &token, &case)
        .await
        .expect("a wake for the waiting message");
    assert_eq!(wake["events"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn a_reopened_case_takes_its_own_messages_back_from_its_follow_up() {
    let api = Api::new();
    let token = api.token("read,chat").await;
    let (old, _) = api.chat(&token, "Hello").await;
    api.call(
        Method::POST,
        &format!("/v1/cases/{old}/resolve"),
        Some(&token),
        None,
    )
    .await;
    api.advance(2 * DAY);
    let (_, posted) = api
        .post(
            &format!("/v1/cases/{old}/messages"),
            &token,
            json!({ "text": "Again?" }),
        )
        .await;
    let follow_up = posted["case"].as_str().unwrap().to_string();
    assert_ne!(follow_up, old);
    api.call(
        Method::POST,
        &format!("/v1/cases/{old}/reopen"),
        Some(&token),
        None,
    )
    .await;
    let (_, on_old) = api
        .post(
            &format!("/v1/cases/{old}/messages"),
            &token,
            json!({ "text": "Here" }),
        )
        .await;
    assert_eq!(on_old["case"], old);
    let (_, on_follow_up) = api
        .post(
            &format!("/v1/cases/{follow_up}/messages"),
            &token,
            json!({ "text": "And here" }),
        )
        .await;
    assert_eq!(on_follow_up["case"], follow_up);
}

#[tokio::test]
async fn a_wrong_method_or_a_broken_path_still_answers_in_the_error_shape() {
    let api = Api::new();
    let token = api.token("read").await;
    let (status, error) = api
        .call(Method::DELETE, "/v1/cases/c_1", Some(&token), None)
        .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(code_of(&error), "method_not_allowed");
    let (status, error) = api.get("/v1/cases/%FF", &token).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(code_of(&error), "bad_request");
}

#[tokio::test]
async fn asks_page_newest_first() {
    let api = Api::new();
    let token = api.token("read,chat").await;
    let (case, _) = api.chat(&token, "Hello").await;
    let mut opened = Vec::new();
    for _ in 0..3 {
        opened.push(api.ask(&case).await);
    }
    let (_, first) = api.get("/v1/asks?limit=2", &token).await;
    assert_eq!(first["asks"][0]["id"], opened[2]);
    assert_eq!(first["asks"][1]["id"], opened[1]);
    let next = first["next"].as_str().unwrap();
    let (_, second) = api
        .get(&format!("/v1/asks?limit=2&before={next}"), &token)
        .await;
    assert_eq!(second["asks"][0]["id"], opened[0]);
    assert!(second.get("next").is_none());
}

#[tokio::test]
async fn a_bot_shows_the_config_the_host_runs_not_the_file_on_disk() {
    let api = Api::new();
    let token = api.token("read").await;
    let bot_file = api.dir.path().join("repo/bots/sentinel/bot.json");
    std::fs::write(&bot_file, "{ half written").unwrap();
    let (status, bot) = api.get("/v1/bots/sentinel", &token).await;
    assert_eq!(status, StatusCode::OK, "{bot}");
    assert_eq!(bot["config"]["name"], "Sentinel");
    assert_eq!(
        bot["config"]["budgets"]["parallel_wakes"], 1,
        "with the defaults filled in"
    );
    assert_eq!(bot["watches"][0]["id"], "monitor-down");
}

#[tokio::test]
async fn an_asks_expiry_reads_as_a_time_on_the_timeline_too() {
    let api = Api::new();
    let token = api.token("read,chat").await;
    let (case, _) = api.chat(&token, "Hello").await;
    let (id, now) = (parse_ref("c", &case).unwrap(), api.state.now());
    api.state
        .db
        .write(move |tx| {
            cases::open_ask(
                tx,
                &NewAsk {
                    case: id,
                    asker: Asker::Bot("sentinel"),
                    question: "Restart?",
                    options: vec![option("A"), option("B")],
                    expires_at: Some(now + MINUTE),
                    on_expiry: Some("B"),
                },
                now,
            )
        })
        .await
        .unwrap();
    let (_, detail) = api.get(&format!("/v1/cases/{case}"), &token).await;
    let entry = detail["timeline"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "ask")
        .unwrap();
    let (_, asks) = api.get("/v1/asks", &token).await;
    assert_eq!(entry["data"]["expires_at"], asks["asks"][0]["expires_at"]);
    assert!(entry["data"]["expires_at"].as_str().unwrap().ends_with('Z'));
}

#[tokio::test]
async fn a_stopping_host_closes_its_streams_with_going_away() {
    let served = serve().await;
    let token = served.api.token("read").await;
    let mut socket = connect(&served, &token, "").await;
    assert_eq!(change(&mut socket).await.kind, "resync");
    assert_eq!(served.api.state.open_streams(), 1);
    served.api.state.stop();
    match next(&mut socket).await {
        tungstenite::Message::Close(Some(frame)) => assert_eq!(u16::from(frame.code), 1001),
        other => panic!("expected the close, got {other:?}"),
    }
}

#[tokio::test]
async fn the_connectors_show_their_health_and_their_last_event() {
    let api = Api::new();
    let repo_dir = api.dir.path().join("repo");
    std::fs::write(
        repo_dir.join("connectors.json"),
        r#"{ "kuma": { "type": "kuma", "url": "http://kuma.lan:3001",
                       "token": { "secret": "h" }, "metrics_key": { "secret": "m" } },
             "bots-repo": { "type": "repo-push", "token": { "secret": "r" } },
             "help": { "type": "freescout", "url": "https://help.example.com", "user": 7,
                       "api_key": { "secret": "k" }, "webhook_secret": { "secret": "w" } } }"#,
    )
    .unwrap();
    api.state.accept(Repo::load(&repo_dir).unwrap());
    let token = api.token("read").await;
    let (status, list) = api.get("/v1/connectors", &token).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(
        list,
        json!({ "connectors": [
            { "name": "bots-repo", "type": "repo-push", "ok": true, "problems": {},
              "last_event_at": null, "reconciled_at": null },
            { "name": "help", "type": "freescout", "ok": true, "problems": {},
              "last_event_at": null, "reconciled_at": null },
            { "name": "kuma", "type": "kuma", "ok": true, "problems": {},
              "last_event_at": null, "reconciled_at": null },
        ] })
    );
    let now = api.state.now();
    let refused = "FreeScout at https://help.example.com/api/conversations refuses the API key";
    api.state.connectors.fail("help", Part::Reconcile, refused);
    api.state.connectors.reconciled("help", now - 60_000);
    let (_, list) = api.get("/v1/connectors", &token).await;
    let help = &list["connectors"][1];
    assert_eq!(help["ok"], false, "{list}");
    assert_eq!(help["problems"], json!({ "reconcile": refused }));
    assert_eq!(help["reconciled_at"], crate::time::rfc3339(now - 60_000));
    let now = api.state.now();
    api.state.connectors.fail("kuma", Part::Reconcile, "Kuma's /metrics answers 404");
    api.state.connectors.reconciled("kuma", now);
    let repo = api.state.repo();
    api.state
        .db
        .write(move |tx| {
            let event = codescope_bots_proto::Event {
                id: "monitor/12/0/t".into(),
                connector: "kuma".into(),
                kind: "monitor.down".into(),
                subject: "kuma:monitor/12".into(),
                actor: None,
                to: None,
                occurred_at: String::new(),
                title: "web-1 is down".into(),
                body: String::new(),
                data: Value::Null,
            };
            crate::router::route(tx, &repo, &event, None, now)
        })
        .await
        .unwrap();
    let (_, list) = api.get("/v1/connectors", &token).await;
    let kuma = &list["connectors"][2];
    assert_eq!(kuma["ok"], false);
    assert_eq!(kuma["problems"], json!({ "reconcile": "Kuma's /metrics answers 404" }));
    assert_eq!(kuma["last_event_at"], crate::time::rfc3339(now));
    assert_eq!(kuma["reconciled_at"], crate::time::rfc3339(now));
    std::fs::write(
        repo_dir.join("connectors.json"),
        r#"{ "kuma": { "type": "repo-push", "token": { "secret": "h" } } }"#,
    )
    .unwrap();
    api.state.accept(Repo::load(&repo_dir).unwrap());
    let (_, list) = api.get("/v1/connectors", &token).await;
    let kuma = &list["connectors"][0];
    assert_eq!(kuma["problems"], json!({}), "no reconcile once it is no Kuma: {list}");
    assert_eq!(kuma["reconciled_at"], Value::Null);
    let (status, _) = api.call(Method::GET, "/v1/connectors", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (_, host) = api.get("/v1/host", &token).await;
    assert!(host["features"].as_array().unwrap().contains(&json!("connectors")), "{host}");
}

#[tokio::test]
async fn the_usage_shows_the_plan_the_bots_share_and_what_it_holds_back() {
    let api = Api::new();
    let token = api.token("read").await;
    let (status, usage) = api.get("/v1/usage", &token).await;
    assert_eq!(status, StatusCode::OK, "{usage}");
    assert_eq!(usage["fresh"], false);
    assert_eq!(usage["five_hour"], Value::Null);
    let now = api.state.now();
    let repo = api.state.repo();
    api.state
        .db
        .write(move |tx| {
            let window = |percent| Some(crate::usage::Window { percent, resets_at: None });
            let reading = crate::usage::Reading {
                five_hour: window(91.5),
                seven_day: window(40.0),
                at: now,
            };
            crate::governor::read(tx, Ok(reading), now)?;
            let event = codescope_bots_proto::Event {
                id: "monitor/12/0/t".into(),
                connector: "kuma".into(),
                kind: "monitor.down".into(),
                subject: "kuma:monitor/12".into(),
                actor: None,
                to: None,
                occurred_at: String::new(),
                title: "web-1 is down".into(),
                body: String::new(),
                data: Value::Null,
            };
            crate::router::route(tx, &repo, &event, None, now)?;
            crate::governor::stopped(tx, crate::governor::Stopped::Limit, now)?;
            crate::governor::tend(tx, &repo, None, now)
        })
        .await
        .unwrap();
    let (_, usage) = api.get("/v1/usage", &token).await;
    assert_eq!(usage["five_hour"], json!({ "percent": 91.5, "resets_at": null }), "{usage}");
    assert_eq!(usage["fresh"], true);
    assert_eq!(usage["read_at"], crate::time::rfc3339(now));
    let held = usage["held"].as_array().unwrap();
    assert_eq!(held.len(), 1, "{usage}");
    assert_eq!(held[0]["why"], "plan_limit");
    assert_eq!(usage["limit_until"], crate::time::rfc3339(now + crate::governor::LIMIT_UNKNOWN));
    assert_eq!(held[0]["bot"], "sentinel");
    let (status, _) = api.call(Method::GET, "/v1/usage", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (_, host) = api.get("/v1/host", &token).await;
    assert!(host["features"].as_array().unwrap().contains(&json!("usage")), "{host}");
}

#[tokio::test]
async fn the_schedules_say_when_each_comes_due_and_how_the_last_went() {
    let api = Api::new();
    let token = api.token("read").await;
    let (status, list) = api.get("/v1/schedules", &token).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let nightly = &list["schedules"][0];
    assert_eq!(nightly["watch"], "nightly-look", "{list}");
    assert_eq!(nightly["tz"], "Europe/Amsterdam");
    assert_eq!(nightly["precheck"], "http");
    assert_eq!(nightly["next_due"], Value::Null, "the host has not looked yet");
    let now = api.state.now();
    let repo = api.state.repo();
    api.state.db.write(move |tx| crate::schedules::due(tx, &repo, now)).await.unwrap();
    let (_, list) = api.get("/v1/schedules", &token).await;
    let next = list["schedules"][0]["next_due"].as_str().unwrap().to_string();
    let next = crate::time::parse_rfc3339(&next).unwrap();
    assert!(next > now && next <= now + crate::time::DAY, "{list}");
    assert_eq!(list["schedules"][0]["last_outcome"], Value::Null);
    let (status, _) = api.call(Method::GET, "/v1/schedules", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (_, host) = api.get("/v1/host", &token).await;
    assert!(host["features"].as_array().unwrap().contains(&json!("schedules")), "{host}");
}

impl Api {
    /// Puts a `docker.restart` of `api` with `effect` on option A of `ask`; returns its hash.
    async fn propose(&self, ask: &str, effect: &'static str) -> String {
        let (ask, now) = (parse_ref("a", ask).unwrap(), self.state.now());
        self.state
            .db
            .write(move |tx| {
                let action = crate::proposals::tests::restart(effect);
                let input = json!({ "host": "web-1", "container": "api" });
                let resolved = action.resolve(&input).unwrap();
                let draft = crate::proposals::draft(&action, &resolved, "A", Some("a71f3d2"), now);
                crate::proposals::insert(tx, ask, &action.id, &draft, now)?;
                Ok(draft.hash)
            })
            .await
            .unwrap()
    }

    /// Puts a list of three restarts on option A of `ask`; returns its hash.
    async fn propose_list(&self, ask: &str) -> String {
        let (ask, now) = (parse_ref("a", ask).unwrap(), self.state.now());
        let put = self.state.db.write(move |tx| {
            let action = crate::proposals::tests::restart("change");
            let item = |container| {
                action.resolve(&json!({ "host": "web-1", "container": container })).unwrap()
            };
            let items = [item("api"), item("api"), item("api")];
            let draft = crate::proposals::draft_list(&action, &items, "A", Some("a71f3d2"), now);
            crate::proposals::insert(tx, ask, &action.id, &draft, now)?;
            Ok(draft.hash)
        });
        put.await.unwrap()
    }

    async fn ask_status(&self, token: &str, case: &str, status: &str) -> Value {
        let path = format!("/v1/asks?status={status}&case={case}");
        let (_, asks) = self.get(&path, token).await;
        asks["asks"][0].clone()
    }
}

#[tokio::test]
async fn an_option_with_a_proposal_is_approved_only_with_the_scope_and_the_hash_shown() {
    let api = Api::new();
    let chat = api.token("read,chat").await;
    let approve = api.token("read,chat,approve").await;
    let (case, _) = api.chat(&chat, "Hello").await;
    let ask = api.ask(&case).await;
    let hash = api.propose(&ask, "change").await;
    let shown = api.ask_status(&chat, &case, "open").await;
    assert_eq!(shown["proposal"]["hash"], json!(hash));
    assert_eq!(shown["proposal"]["argv"], json!(["docker", "restart", "api"]));
    assert_eq!(shown["proposal"]["status"], json!("open"));

    let path = format!("/v1/asks/{ask}/answer");
    let (status, error) = api.post(&path, &chat, json!({ "option": "A", "hash": hash })).await;
    assert_eq!((status, code_of(&error)), (StatusCode::FORBIDDEN, "scope"));
    for named in [json!({ "option": "A" }), json!({ "option": "A", "hash": "sha256:00" })] {
        let (status, error) = api.post(&path, &approve, named).await;
        assert_eq!((status, code_of(&error)), (StatusCode::CONFLICT, "proposal_changed"));
    }
    assert_eq!(api.ask_status(&chat, &case, "open").await["id"], json!(ask));

    let (status, _) = api.post(&path, &approve, json!({ "option": "A", "hash": hash })).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let answered = api.ask_status(&chat, &case, "answered").await;
    assert_eq!(
        answered["answer"],
        json!({ "option": "A", "approved": "p_1", "run": "r_1" })
    );
    assert_eq!(answered["proposal"]["status"], json!("approved"));
    let approval = api
        .state
        .db
        .read(|conn| {
            Ok(conn.query_row("SELECT hash, channel, via FROM approvals", [], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?))
            })?)
        })
        .await
        .unwrap();
    assert_eq!((approval.0.as_str(), approval.1.as_str()), (hash.as_str(), "codescope"));
    assert!(approval.2.starts_with("codescope:d_"), "{}", approval.2);
}

#[tokio::test]
async fn the_answer_to_a_list_says_which_of_it_goes_out() {
    let api = Api::new();
    let approve = api.token("read,chat,approve").await;
    let (case, _) = api.chat(&approve, "Hello").await;
    let ask = api.ask(&case).await;
    let hash = api.propose_list(&ask).await;
    let path = format!("/v1/asks/{ask}/answer");
    let (status, error) = api
        .post(&format!("/v1/asks/{ask}/revise"), &approve, json!({ "input": { "host": "web-1" } }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert!(error.to_string().contains("a list is not edited"), "{error}");
    let wrong = [None, Some(json!([])), Some(json!([0, 1])), Some(json!([4])), Some(json!([2, 2]))];
    for items in wrong {
        let mut answer = json!({ "option": "A", "hash": hash });
        if let Some(items) = &items {
            answer["items"] = items.clone();
        }
        let (status, error) = api.post(&path, &approve, answer).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{items:?}: {error}");
        assert!(error.to_string().contains("from 1 to 3"), "{error}");
    }
    let (status, _) = api.post(&path, &approve, json!({ "option": "B", "items": [1] })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "another option takes no items");
    let answer = json!({ "option": "A", "hash": hash, "items": [3, 1] });
    assert_eq!(api.post(&path, &approve, answer).await.0, StatusCode::NO_CONTENT);
    let answered = api.ask_status(&approve, &case, "answered").await;
    assert_eq!(
        answered["answer"],
        json!({ "option": "A", "approved": "p_1", "items": [1, 3], "runs": ["r_1", "r_2"],
                "left_out": [2] })
    );
    let noted = api.state.db.read(|conn| {
        let sql = "SELECT data FROM timeline WHERE kind = 'approval'";
        Ok(conn.query_row(sql, [], |row| row.get::<_, String>(0))?)
    });
    let noted: Value = serde_json::from_str(&noted.await.unwrap()).unwrap();
    assert_eq!((&noted["items"], &noted["of"]), (&json!([1, 3]), &json!(3)));

    // One thing has no items to pick.
    let (case, _) = api.chat(&approve, "Again").await;
    let ask = api.ask(&case).await;
    let hash = api.propose(&ask, "change").await;
    let answer = json!({ "option": "A", "hash": hash, "items": [1] });
    let (status, _) = api.post(&format!("/v1/asks/{ask}/answer"), &approve, answer).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_late_or_irreversible_approval_runs_nothing_and_another_option_closes_the_proposal() {
    let api = Api::new();
    let approve = api.token("read,chat,approve").await;
    let (case, _) = api.chat(&approve, "Hello").await;

    let ask = api.ask(&case).await;
    let hash = api.propose(&ask, "irreversible").await;
    let path = format!("/v1/asks/{ask}/answer");
    let (status, error) = api.post(&path, &approve, json!({ "option": "A", "hash": hash })).await;
    assert_eq!((status, code_of(&error)), (StatusCode::FORBIDDEN, "pin"));
    let (status, _) = api.post(&path, &approve, json!({ "option": "B" })).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let answered = api.ask_status(&approve, &case, "answered").await;
    assert_eq!(answered["answer"], json!({ "option": "B" }));
    assert_eq!(answered["proposal"]["status"], json!("closed"));

    let ask = api.ask(&case).await;
    let hash = api.propose(&ask, "change").await;
    api.advance(61 * MINUTE);
    let path = format!("/v1/asks/{ask}/answer");
    let (status, error) = api.post(&path, &approve, json!({ "option": "A", "hash": hash })).await;
    assert_eq!((status, code_of(&error)), (StatusCode::CONFLICT, "proposal_expired"));
    let answered = api.ask_status(&approve, &case, "answered").await;
    assert_eq!(answered["id"], json!(ask));
    assert_eq!(answered["answer"], json!({ "option": "A", "expired": "p_2" }));
    assert_eq!(answered["proposal"]["status"], json!("expired"));
    let approvals = api
        .state
        .db
        .read(|conn| {
            Ok(conn.query_row("SELECT COUNT(*) FROM approvals", [], |r| r.get::<_, i64>(0))?)
        })
        .await
        .unwrap();
    assert_eq!(approvals, 0);
}

/// A runner that says what it would have restarted, and prints a secret of the host's and a line
/// shaped like a key.
struct Fake;

impl crate::runs::Runner for Fake {
    fn run(
        &self,
        started: crate::runs::Started,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::runs::Ran> + Send>> {
        Box::pin(async move {
            crate::runs::Ran {
                exit_code: Some(0),
                output: format!(
                    "restarted {} with s3cr3t-value\napi_key=Zx81kLq0Pz93mWv7Tt5Rb2Yc\n",
                    started.body["input"]["container"].as_str().unwrap_or_default()
                ),
                error: None,
                uncertain: false,
                ..Default::default()
            }
        })
    }
}

#[tokio::test]
async fn an_approved_proposal_runs_once_and_its_output_keeps_no_secret() {
    let api = Api::new();
    let approve = api.token("read,chat,approve").await;
    let (case, _) = api.chat(&approve, "Hello").await;
    let ask = api.ask(&case).await;
    let (ask_id, now) = (parse_ref("a", &ask).unwrap(), api.state.now());
    let commit = api.state.repo().commit.clone();
    let hash = api
        .state
        .db
        .write(move |tx| {
            let action = crate::proposals::tests::restart("change");
            let input = json!({ "host": "web-1", "container": "api" });
            let resolved = action.resolve(&input).unwrap();
            let draft = crate::proposals::draft(&action, &resolved, "A", commit.as_deref(), now);
            crate::proposals::insert(tx, ask_id, &action.id, &draft, now)?;
            Ok(draft.hash)
        })
        .await
        .unwrap();
    let path = format!("/v1/asks/{ask}/answer");
    let (status, _) = api.post(&path, &approve, json!({ "option": "A", "hash": hash })).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let answered = api.ask_status(&approve, &case, "answered").await;
    assert_eq!(answered["answer"]["run"], json!("r_1"));
    // The catalog says how to verify it.
    let mut repo = (*api.state.repo()).clone();
    let mut action = crate::proposals::tests::restart("change");
    action.verify = Some(crate::actions::Verify {
        probe: "kuma.monitor.status".into(),
        of: "case.subject".into(),
        first_after: 60_000,
        then: 0,
        every: 0,
    });
    repo.actions.insert(action.id.clone(), action);
    api.state.accept(repo);

    let (stop, stopping) = tokio::sync::watch::channel(false);
    let serving = tokio::spawn(crate::runs::serve(
        api.state.clone(),
        Arc::new(Fake),
        || vec!["s3cr3t-value".to_string()],
        stopping,
        Duration::from_millis(10),
    ));
    let read = |state: AppState| async move {
        state
            .db
            .read(|conn| {
                Ok(conn.query_row("SELECT status, output FROM runs", [], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
                })?)
            })
            .await
            .unwrap()
    };
    let mut ran = read(api.state.clone()).await;
    for _ in 0..200 {
        if ran.0 == "done" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        ran = read(api.state.clone()).await;
    }
    let _ = stop.send(true);
    serving.await.unwrap();
    assert_eq!(ran.0, "done");
    let output = ran.1.unwrap();
    assert!(output.starts_with("restarted api with [secret]\n"), "{output}");
    assert!(!output.contains("s3cr3t-value") && !output.contains("Zx81kLq0"), "{output}");
    let runs = api
        .state
        .db
        .read(|conn| Ok(conn.query_row("SELECT COUNT(*) FROM runs", [], |r| r.get::<_, i64>(0))?))
        .await
        .unwrap();
    assert_eq!(runs, 1, "one approval, one run");
    let verify = api
        .state
        .db
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT data FROM timeline WHERE kind = 'verify'",
                [],
                |r| r.get::<_, String>(0),
            )?)
        })
        .await
        .unwrap();
    assert!(verify.contains("holds no monitor of kuma"), "a chat has none to read: {verify}");
}

#[tokio::test]
async fn a_proposal_being_checked_or_whose_check_failed_cannot_be_chosen() {
    let api = Api::new();
    let approve = api.token("read,chat,approve").await;
    let (case, _) = api.chat(&approve, "Hello").await;
    let ask = api.ask(&case).await;
    let (ask_id, now) = (parse_ref("a", &ask).unwrap(), api.state.now());
    let proposal = api
        .state
        .db
        .write(move |tx| {
            let action = crate::proposals::tests::apply_role();
            let resolved = action.resolve(&json!({ "host": "web-1" })).unwrap();
            let draft = crate::proposals::draft(&action, &resolved, "A", None, now);
            crate::proposals::insert_checking(tx, ask_id, &action.id, &draft, now)
        })
        .await
        .unwrap();
    let path = format!("/v1/asks/{ask}/answer");
    let (status, body) = api.post(&path, &approve, json!({ "option": "A", "hash": "" })).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], json!("proposal_checking"));
    let open = api.ask_status(&approve, &case, "open").await;
    assert_eq!(open["proposal"]["status"], json!("checking"));

    api.state
        .db
        .write(move |tx| crate::proposals::check_failed(tx, proposal, now))
        .await
        .unwrap();
    let (status, body) = api.post(&path, &approve, json!({ "option": "A", "hash": "" })).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], json!("proposal_check_failed"));
    let (status, _) = api.post(&path, &approve, json!({ "option": "B" })).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "the other option still answers");
}

#[tokio::test]
async fn an_irreversible_proposal_is_approved_only_with_the_devices_pin() {
    let api = Api::new();
    let (token, pin) = api.token_with_pin().await;
    assert_eq!(pin.len(), 6);
    assert!(pin.bytes().all(|b| b.is_ascii_digit()), "{pin}");
    let (case, _) = api.chat(&token, "Hello").await;
    let ask = api.ask(&case).await;
    let hash = api.propose(&ask, "irreversible").await;
    let path = format!("/v1/asks/{ask}/answer");
    let answer = |pin: Option<&str>| json!({ "option": "A", "hash": hash, "pin": pin });

    let (status, body) = api.post(&path, &token, answer(None)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], json!("pin_wrong"));
    let wrong = if pin == "000000" { "111111" } else { "000000" };
    let (_, body) = api.post(&path, &token, answer(Some(wrong))).await;
    assert!(body["error"]["message"].as_str().unwrap().contains("3 more wrong"), "{body}");
    assert_eq!(api.ask_status(&token, &case, "open").await["id"], json!(ask));

    let (status, body) = api.post(&path, &token, answer(Some(&pin))).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let answered = api.ask_status(&token, &case, "answered").await;
    assert_eq!(answered["answer"]["approved"], json!("p_1"));
}

#[tokio::test]
async fn five_wrong_pins_lock_a_device_out_of_irreversible_approvals() {
    let api = Api::new();
    let (token, pin) = api.token_with_pin().await;
    let (case, _) = api.chat(&token, "Hello").await;
    let ask = api.ask(&case).await;
    let hash = api.propose(&ask, "irreversible").await;
    let path = format!("/v1/asks/{ask}/answer");
    let wrong = if pin == "000000" { "111111" } else { "000000" };
    let answer = |pin: &str| json!({ "option": "A", "hash": hash, "pin": pin });
    for _ in 0..4 {
        let (_, body) = api.post(&path, &token, answer(wrong)).await;
        assert_eq!(body["error"]["code"], json!("pin_wrong"));
    }
    let (_, body) = api.post(&path, &token, answer(wrong)).await;
    assert_eq!(body["error"]["code"], json!("pin_locked"));
    let (status, body) = api.post(&path, &token, answer(&pin)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "the right PIN, too late");
    assert_eq!(body["error"]["code"], json!("pin_locked"));
}

#[tokio::test]
/// The stale-approver (security.md §8): approving a proposal by the hash shown before an edit.
async fn the_stale_approver_cannot_approve_an_edited_proposal_by_its_old_hash() {
    let api = Api::new();
    api.serve_restart();
    let chat = api.token("read,chat").await;
    let approve = api.token("read,chat,approve").await;
    let (case, _) = api.chat(&approve, "Hello").await;
    let ask = api.ask(&case).await;
    let old = api.propose(&ask, "change").await;
    let path = format!("/v1/asks/{ask}/revise");
    let edit = |container: &str| json!({ "input": { "host": "web-1", "container": container } });

    let (status, _) = api.post(&path, &chat, edit("web")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "an edit needs the approve scope");
    let (status, body) = api.post(&path, &approve, edit("-rf")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["error"]["message"].as_str().unwrap().contains("flag"), "{body}");

    let (status, body) = api.post(&path, &approve, edit("web")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let proposal = &body["proposal"];
    assert_eq!(proposal["id"], json!("p_2"));
    assert_eq!(proposal["argv"], json!(["docker", "restart", "web"]));
    assert_eq!(proposal["status"], json!("open"));
    let new = proposal["hash"].as_str().unwrap().to_string();
    assert_ne!(new, old);

    let answer = format!("/v1/asks/{ask}/answer");
    let (status, body) = api.post(&answer, &approve, json!({ "option": "A", "hash": old })).await;
    assert_eq!(status, StatusCode::CONFLICT, "the hash shown before the edit: {body}");
    let (status, _) = api.post(&answer, &approve, json!({ "option": "A", "hash": new })).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let answered = api.ask_status(&approve, &case, "answered").await;
    assert_eq!(answered["answer"]["approved"], json!("p_2"));
    let argv = api
        .state
        .db
        .read(|conn| Ok(conn.query_row("SELECT body FROM runs", [], |r| r.get::<_, String>(0))?))
        .await
        .unwrap();
    assert!(argv.contains(r#""argv":["docker","restart","web"]"#), "{argv}");

    let (status, body) = api.post(&path, &approve, edit("api")).await;
    assert_eq!(status, StatusCode::CONFLICT, "the ask is answered: {body}");
}

impl Api {
    /// A mailbox `support`, whose server refuses at once, and Sentinel with its mail actions.
    fn serve_mail(&self) {
        self.serve_mailbox(json!({ "imap": { "host": "127.0.0.1", "port": 1, "tls": false },
                                   "smtp": { "host": "127.0.0.1", "port": 1, "tls": false },
                                   "user": "support", "password": { "secret": "mail-pw" },
                                   "address": "support@example.com",
                                   "authserv_id": "mx.example.com" }));
    }

    /// `mailbox` as the mailbox `support`, and Sentinel with its mail actions.
    fn serve_mailbox(&self, mailbox: Value) {
        let mut repo = (*self.state.repo()).clone();
        let mailbox = serde_json::from_value(mailbox).unwrap();
        repo.connectors.insert("support".into(), crate::connectors::Connector::Mail(mailbox));
        for action in crate::actions::builtin(&repo.connectors) {
            repo.actions.insert(action.id.clone(), action);
        }
        let sentinel = repo.bots.get_mut("sentinel").unwrap();
        sentinel.config.actions = vec!["mail.draft".into(), "mail.send".into()];
        self.state.accept(repo);
    }

    /// A draft of `text` on `case` to Ann, and its send proposed on `ask`: the proposal's hash.
    async fn propose_send(&self, case: &str, ask: &str, text: &'static str) -> String {
        let (case, ask) = (parse_ref("c", case).unwrap(), parse_ref("a", ask).unwrap());
        let (repo, now) = (self.state.repo(), self.state.now());
        self.state
            .db
            .write(move |tx| {
                let reply = crate::drafts::Reply {
                    connector: "support".into(),
                    to: "ann@customer.example".into(),
                    subject: "Re: Invoice".into(),
                    in_reply_to: Some("1@c".into()),
                    references: vec!["1@c".into()],
                };
                crate::drafts::save(tx, case, 1, &reply, "example.com", text, now)?;
                let action = &repo.actions["mail.send"];
                let resolved = action.resolve(&json!({})).unwrap();
                let mail = crate::tools::mail_of(tx, &repo, action, case, now)?.unwrap();
                let proposed = crate::tools::Proposed {
                    option: "A".into(),
                    action,
                    resolved: crate::tools::What::One(Box::new(resolved)),
                    bots_commit: repo.commit.as_deref(),
                    source: None,
                    mail,
                    ticket: None,
                };
                crate::tools::put_proposal(tx, ask, case, "sentinel", None, &proposed, now)?;
                Ok(crate::proposals::of_ask(tx, ask)?.unwrap()["hash"]
                    .as_str()
                    .unwrap()
                    .to_string())
            })
            .await
            .unwrap()
    }
}

/// The owner changes a sentence of the draft a `mail.send` proposes: the host keeps it as the
/// case's next draft, to the same address, and proposes sending that. Only its hash approves,
/// and the send carries the owner's words.
#[tokio::test]
async fn the_owner_edits_the_draft_a_send_proposes_and_approves_their_own_words() {
    let api = Api::new();
    api.serve_mail();
    let approve = api.token("read,chat,approve").await;
    let (case, _) = api.chat(&approve, "Hello").await;
    let ask = api.ask(&case).await;
    let old = api.propose_send(&case, &ask, "Dear Ann,\n\nIt is fixed.\n").await;
    let path = format!("/v1/asks/{ask}/revise");
    let edited = "Dear Ann,\n\nIt is fixed, and a corrected invoice follows.\n";

    let (status, body) = api.post(&path, &approve, json!({ "text": "  " })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "an empty draft: {body}");
    let both = json!({ "text": edited, "input": { "text": edited } });
    let (status, body) = api.post(&path, &approve, both).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "text or input, not both: {body}");

    let (status, body) = api.post(&path, &approve, json!({ "text": edited })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mail = &body["proposal"]["mail"];
    assert_eq!(body["proposal"]["id"], json!("p_2"));
    assert_eq!(mail["text"], json!(edited));
    assert_eq!(mail["to"], json!("ann@customer.example"), "the address stays the draft's");
    assert_eq!(mail["draft"], json!(2));
    assert!(mail["message"].as_str().unwrap().contains("a corrected invoice follows"));
    let new = body["proposal"]["hash"].as_str().unwrap().to_string();
    let case_id = parse_ref("c", &case).unwrap();
    let draft = api
        .state
        .db
        .read(move |conn| Ok(crate::drafts::current(conn, case_id)?.unwrap()))
        .await
        .unwrap();
    assert_eq!((draft.version, draft.text.as_str()), (2, edited));

    let copied = api.draft_copy(case_id, 2).await;
    assert!(copied.is_some_and(|error| error.contains("secret store")), "the copy's fate is kept");

    let answer = format!("/v1/asks/{ask}/answer");
    let (status, body) = api.post(&answer, &approve, json!({ "option": "A", "hash": old })).await;
    assert_eq!(status, StatusCode::CONFLICT, "the draft before the edit: {body}");
    let (status, _) = api.post(&answer, &approve, json!({ "option": "A", "hash": new })).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let body = api
        .state
        .db
        .read(|conn| Ok(conn.query_row("SELECT body FROM runs", [], |r| r.get::<_, String>(0))?))
        .await
        .unwrap();
    assert!(body.contains("a corrected invoice follows"), "{body}");
    // Phase 2's run: told only that p_2 was approved, the bot took draft 2 for a draft of its
    // own made by mistake. The answer says the owner edited p_1 into it.
    let closed = api
        .state
        .db
        .read(|conn| {
            let sql = "SELECT data FROM events WHERE kind = 'ask.closed'";
            Ok(conn.query_row(sql, [], |r| r.get::<_, String>(0))?)
        })
        .await
        .unwrap();
    let closed: Value = serde_json::from_str(&closed).unwrap();
    assert_eq!(closed["answer"]["owner_edited"], json!("p_1"), "{closed}");
    assert_eq!(closed["answer"]["draft"], json!(2), "{closed}");
}

/// An edit the host refuses leaves the draft and the proposal as they were: a send's input, an
/// empty request, a send the mailbox can no longer make, and the edit of a draft the bot has
/// drafted again since, which would go to whoever the newer one answers.
#[tokio::test]
async fn a_refused_edit_changes_no_draft_and_an_older_drafts_edit_is_refused() {
    let api = Api::new();
    api.serve_mail();
    let approve = api.token("read,chat,approve").await;
    let (case, _) = api.chat(&approve, "Hello").await;
    let ask = api.ask(&case).await;
    api.propose_send(&case, &ask, "The bot's words.\n").await;
    let case_id = parse_ref("c", &case).unwrap();
    let path = format!("/v1/asks/{ask}/revise");
    let standing = || async {
        api.state
            .db
            .read(move |conn| {
                let draft = crate::drafts::current(conn, case_id)?.unwrap();
                let open: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM proposals WHERE status = 'open'",
                    [],
                    |r| r.get(0),
                )?;
                let all: i64 =
                    conn.query_row("SELECT COUNT(*) FROM proposals", [], |r| r.get(0))?;
                Ok((draft.version, draft.text, open, all))
            })
            .await
            .unwrap()
    };
    let before = (1, "The bot's words.\n".to_string(), 1, 1);

    let input = json!({ "input": { "text": "Mine.\n" } });
    let (status, body) = api.post(&path, &approve, input).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a send's input: {body}");
    let (status, body) = api.post(&path, &approve, json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "nothing to edit: {body}");
    assert_eq!(standing().await, before);

    let mut repo = (*api.state.repo()).clone();
    if let Some(crate::connectors::Connector::Mail(mailbox)) = repo.connectors.get_mut("support") {
        mailbox.smtp = None;
    }
    api.state.accept(repo);
    let (status, body) = api.post(&path, &approve, json!({ "text": "Mine.\n" })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "no smtp to send with: {body}");
    assert_eq!(standing().await, before, "the refused edit is not the draft");

    api.serve_mail();
    let repo = api.state.repo();
    let now = api.state.now();
    api.state
        .db
        .write(move |tx| {
            let mut reply = crate::drafts::current(tx, case_id)?.unwrap().reply;
            reply.to = "bob@customer.example".into();
            crate::drafts::save(tx, case_id, 5, &reply, "example.com", "To Bob.\n", now)?;
            let _ = &repo;
            Ok(())
        })
        .await
        .unwrap();
    let (status, body) = api.post(&path, &approve, json!({ "text": "Mine.\n" })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "p_1 shows draft 1: {body}");
    assert!(body.to_string().contains("draft 2"), "{body}");
    assert_eq!(standing().await, (2, "To Bob.\n".to_string(), 1, 1));
}

impl Api {
    /// A draft of `text` on `case` to Ann, saved as `mail.draft`'s run `run` saves one, and what
    /// the host then says of its send.
    async fn drafted(&self, case: i64, run: i64, text: &'static str) -> Option<String> {
        let (repo, now) = (self.state.repo(), self.state.now());
        self.state
            .db
            .write(move |tx| {
                let reply = crate::drafts::Reply {
                    connector: "support".into(),
                    to: "ann@customer.example".into(),
                    subject: "Re: Invoice".into(),
                    in_reply_to: Some("1@c".into()),
                    references: vec!["1@c".into()],
                };
                crate::drafts::save(tx, case, run, &reply, "example.com", text, now)?;
                crate::sending::propose_send(tx, &repo, case, now)
            })
            .await
            .unwrap()
    }

    /// The asks on `case`, oldest first: name, asker, status, and the draft its open proposal
    /// sends, if it has one.
    async fn sends(&self, case: i64) -> Vec<(String, String, String, Option<i64>)> {
        self.state
            .db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT a.id, a.asker, a.status, json_extract(p.body, '$.mail.draft')
                     FROM asks a LEFT JOIN proposals p ON p.ask_id = a.id AND p.status = 'open'
                     WHERE a.case_id = ?1 ORDER BY a.id",
                )?;
                let rows = stmt.query_map([case], |r| {
                    Ok((store::ask_ref(r.get(0)?), r.get(1)?, r.get(2)?, r.get(3)?))
                })?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
            .unwrap()
    }
}

/// Phase 2's run: Concierge saved drafts and told the owner to approve a send it never proposed.
/// The host proposes the send of each draft itself, as the bot's ask: one at a time, the newest
/// draft's, and not while the bot waits on an ask of its own.
#[tokio::test]
async fn the_host_proposes_sending_each_draft_the_bot_saves() {
    let api = Api::new();
    api.serve_mail();
    let approve = api.token("read,chat,approve").await;
    let (case, _) = api.chat(&approve, "Hello").await;
    let case = parse_ref("c", &case).unwrap();

    let said = api.drafted(case, 1, "Dear Ann,\n\nIt is fixed.\n").await.unwrap();
    assert!(said.contains("a_1") && said.contains("p_1"), "{said}");
    assert!(said.contains("do not propose mail.send"), "{said}");
    let open = |ask: &str, draft| (ask.to_string(), "sentinel".into(), "open".into(), draft);
    assert_eq!(api.sends(case).await, vec![open("a_1", Some(1))]);
    let ask = api.state.db.read(|conn| crate::proposals::of_ask(conn, 1)).await.unwrap();
    let ask = ask.unwrap();
    assert_eq!(ask["action"], json!("mail.send"));
    assert_eq!(ask["mail"]["to"], json!("ann@customer.example"));

    // The next draft takes the place of the first one's send.
    let said = api.drafted(case, 2, "Dear Ann,\n\nIt is fixed now.\n").await.unwrap();
    assert!(said.contains("a_2"), "{said}");
    let withdrawn = ("a_1".to_string(), "sentinel".into(), "withdrawn".into(), None);
    assert_eq!(api.sends(case).await, vec![withdrawn.clone(), open("a_2", Some(2))]);

    // While the bot waits on a question of its own, the send waits for the bot.
    api.state
        .db
        .write(move |tx| cases::withdraw_ask(tx, 2, "sentinel", 1))
        .await
        .unwrap();
    let question = api.ask(&store::case_ref(case)).await;
    let said = api.drafted(case, 3, "Dear Ann,\n\nFixed.\n").await.unwrap();
    assert!(said.contains(&question) && said.contains("not proposed"), "{said}");
    assert_eq!(api.sends(case).await.len(), 3, "no new ask");

    // A bot that may not send gets no proposal.
    let mut repo = (*api.state.repo()).clone();
    repo.bots.get_mut("sentinel").unwrap().config.actions = vec!["mail.draft".into()];
    api.state.accept(repo);
    api.state
        .db
        .write(move |tx| cases::withdraw_ask(tx, 3, "sentinel", 1))
        .await
        .unwrap();
    assert_eq!(api.drafted(case, 4, "Dear Ann,\n\nDone.\n").await, None);
    assert_eq!(api.sends(case).await.len(), 3);
}

impl Api {
    /// How the copy of `version` of `case`'s draft fared, once it did: its error, empty when it
    /// is in Drafts.
    async fn draft_copy(&self, case: i64, version: i64) -> Option<String> {
        for _ in 0..200 {
            let fared = self
                .state
                .db
                .read(move |conn| {
                    let row = conn.query_row(
                        "SELECT mirrored_at, mirror_error FROM drafts
                         WHERE case_id = ?1 AND version = ?2",
                        params![case, version],
                        |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<String>>(1)?)),
                    );
                    Ok(row.optional()?)
                })
                .await
                .unwrap();
            match fared {
                Some((_, Some(error))) => return Some(error),
                Some((Some(_), None)) => return Some(String::new()),
                _ => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
            }
        }
        None
    }
}

/// Against the lab's Dovecot, named by `CS_MAIL_LAB` (`127.0.0.1:1143`, user `bot`, password
/// `lab-pw-1`): the owner's edit takes the bot's draft's place in Drafts.
#[tokio::test]
#[ignore]
async fn a_lab_mailboxs_drafts_holds_the_owners_edit_in_place_of_the_bots() {
    let lab = std::env::var("CS_MAIL_LAB").expect("CS_MAIL_LAB names the lab's IMAP server");
    let (host, port) = lab.rsplit_once(':').unwrap();
    let api = Api::new();
    let secrets = api.dir.path().join("secrets");
    std::fs::create_dir_all(&secrets).unwrap();
    std::fs::write(secrets.join("lab-mail"), "lab-pw-1").unwrap();
    api.state.set_secrets_dir(secrets.clone());
    // A domain of its own, so copies from earlier runs are not this run's.
    let domain = format!("run{}.example", std::process::id());
    let mailbox = json!({ "imap": { "host": host, "port": port.parse::<u16>().unwrap(),
                                    "tls": false },
                          "smtp": { "host": "127.0.0.1", "port": 1, "tls": false },
                          "user": "bot", "password": { "secret": "lab-mail" },
                          "address": format!("support@{domain}"),
                          "authserv_id": "mx.example.com" });
    api.serve_mailbox(mailbox.clone());
    let approve = api.token("read,chat,approve").await;
    let (case, _) = api.chat(&approve, "Hello").await;
    let ask = api.ask(&case).await;
    api.propose_send(&case, &ask, "The bot's words.\n").await;
    let case_id = parse_ref("c", &case).unwrap();
    let mailbox: crate::connectors::Mailbox = serde_json::from_value(mailbox).unwrap();
    let reply = crate::drafts::Reply {
        connector: "support".into(),
        to: "ann@customer.example".into(),
        subject: "Re: Invoice".into(),
        in_reply_to: Some("1@c".into()),
        references: vec!["1@c".into()],
    };
    let first = format!("cs-draft-c{case_id}-v1@{domain}");
    let from = format!("support@{domain}");
    let bytes = crate::drafts::message(&from, &reply, "The bot's words.\n", &first, 0).unwrap();
    crate::drafts::mirror(&secrets, &mailbox, case_id, 1, &bytes).await.unwrap();

    let path = format!("/v1/asks/{ask}/revise");
    let edited = "The owner's words.\n";
    let (status, body) = api.post(&path, &approve, json!({ "text": edited })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(api.draft_copy(case_id, 2).await.as_deref(), Some(""), "the copy went in");

    let mut session = crate::imap::login(&secrets, &mailbox).await.unwrap();
    session.select("Drafts").await.unwrap();
    let ours = format!("HEADER Message-ID \"cs-draft-c{case_id}-\"");
    let ours = format!("{ours} HEADER Message-ID \"@{domain}\"");
    let left = session.uid_search(ours).await.unwrap();
    let second = format!("HEADER Message-ID \"cs-draft-c{case_id}-v2@{domain}\"");
    let second = session.uid_search(second).await.unwrap();
    assert_eq!(left.len(), 1, "only one copy is left");
    assert_eq!(left, second, "and it is the owner's");
    let _ = session.logout().await;
}

/// A text edits only a draft: a proposal that runs a command takes its input.
#[tokio::test]
async fn a_text_edits_only_the_draft_of_a_send() {
    let api = Api::new();
    api.serve_restart();
    let approve = api.token("read,chat,approve").await;
    let (case, _) = api.chat(&approve, "Hello").await;
    let ask = api.ask(&case).await;
    api.propose(&ask, "change").await;
    let path = format!("/v1/asks/{ask}/revise");
    let (status, body) = api.post(&path, &approve, json!({ "text": "web" })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["error"]["message"].as_str().unwrap().contains("mail.send"), "{body}");
}

#[tokio::test]
async fn the_owner_reads_a_bots_memory_accepts_what_waits_and_reverts_a_commit() {
    let api = Api::new();
    let repo_dir = api.dir.path().join("repo");
    let memory = "# Sentinel\n\n- api runs on web-1 · 2026-11-02 · from: owner\n";
    std::fs::write(repo_dir.join("bots/sentinel/MEMORY.md"), memory).unwrap();
    let git = crate::git::tests::commit_all(&repo_dir);
    let root = git.head().unwrap();
    let reader = api.token("read,chat").await;
    let approver = api.token("read,chat,approve").await;
    let (case, wake) = api.chat(&reader, "remember the portal").await;
    let (case, wake) = (parse_ref("c", &case).unwrap(), parse_ref("w", &wake).unwrap());
    let held = api
        .state
        .db
        .write(move |tx| {
            let by = crate::memory::Writer {
                bot: "sentinel", name: "Sentinel", case, wake, tainted: true, call: None,
                owner: None,
            };
            let git = crate::git::Git::new(&repo_dir);
            crate::memory::remember(tx, &git, &by, None, "the portal is slow on Mondays", 1)
        })
        .await
        .unwrap();
    let crate::memory::Outcome::Held(held) = held else { panic!("{held:?}") };
    let held = crate::memory::pending_ref(held);

    let (status, view) = api.get("/v1/bots/sentinel/memory", &reader).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["files"][0]["file"], "MEMORY.md");
    assert_eq!(view["files"][0]["facts"][0]["text"], "api runs on web-1");
    assert_eq!(view["pending"][0]["id"], held.as_str());
    let (status, _) = api.get("/v1/bots/nobody/memory", &reader).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let accept = json!({ "pending": [held] });
    let (status, _) = api.post("/v1/bots/sentinel/memory/accept", &reader, accept.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "accepting needs approve");
    let (status, _) =
        api.post("/v1/bots/sentinel/memory/accept", &approver, json!({ "pending": [] })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, body) = api.post("/v1/bots/sentinel/memory/accept", &approver, accept).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["results"][0]["outcome"], "committed", "{body}");
    let accepted = body["results"][0]["commit"].as_str().unwrap().to_string();

    let (status, history) = api.get("/v1/bots/sentinel/memory/history", &reader).await;
    assert_eq!(status, StatusCode::OK, "{history}");
    let newest = &history["commits"][0];
    assert_eq!(newest["commit"], accepted.as_str());
    assert!(newest["by"].as_str().unwrap().starts_with("codescope:d_"), "{newest}");
    assert_eq!(history["commits"][1]["commit"], root.as_str());

    let revert = |commit: &str| json!({ "commit": commit });
    let path = "/v1/bots/sentinel/memory/revert";
    let (status, _) = api.post(path, &reader, revert(&accepted)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "reverting needs approve");
    let (status, body) = api.post(path, &approver, revert(&accepted)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["commit"].is_string(), "{body}");
    let (status, body) = api.post(path, &approver, revert(&accepted)).await;
    assert_eq!((status, &body["commit"]), (StatusCode::OK, &Value::Null), "undone already");
    let (status, body) = api.post(path, &approver, revert(&root)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "not_memory");
    let (status, _) = api.post(path, &approver, revert("0123456789abcdef")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = api.post(path, &approver, revert("0123456789a\u{e9}bc")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "a character across the 12th byte");

    let (_, view) = api.get("/v1/bots/sentinel/memory", &reader).await;
    assert_eq!(view["pending"], json!([]));
    let facts = view["files"][0]["facts"].as_array().unwrap().len();
    assert_eq!(facts, 1, "the accepted fact is reverted: {view}");
}

#[tokio::test]
async fn a_case_reads_its_newest_entries_and_older_pages_on_request() {
    let api = Api::new();
    let token = api.token("read,chat").await;
    let (case, _) = api.chat(&token, "first").await;
    for n in 0..4 {
        let path = format!("/v1/cases/{case}/messages");
        let (status, _) = api.post(&path, &token, json!({ "text": format!("more {n}") })).await;
        assert_eq!(status, StatusCode::ACCEPTED);
    }
    let ids = |detail: &Value| -> Vec<i64> {
        detail["timeline"].as_array().unwrap().iter().map(|e| e["id"].as_i64().unwrap()).collect()
    };
    let (status, whole) = api.get(&format!("/v1/cases/{case}"), &token).await;
    assert_eq!(status, StatusCode::OK, "{whole}");
    let all = ids(&whole);
    assert!(all.len() >= 5, "{all:?}");
    assert_eq!(whole.get("older"), None, "the default page holds all of a short case");

    let (_, newest) = api.get(&format!("/v1/cases/{case}?limit=2"), &token).await;
    assert_eq!(ids(&newest), all[all.len() - 2..], "the newest, oldest first");
    let older = newest["older"].as_i64().unwrap();
    assert_eq!(older, all[all.len() - 2]);
    assert_eq!(newest["title"], whole["title"], "the case comes with every page");

    let path = format!("/v1/cases/{case}?limit=2&before={older}");
    let (_, page) = api.get(&path, &token).await;
    assert_eq!(ids(&page), all[all.len() - 4..all.len() - 2]);
    let path = format!("/v1/cases/{case}?limit=500&before={}", all[1]);
    let (_, first) = api.get(&path, &token).await;
    assert_eq!(ids(&first), all[..1]);
    assert_eq!(first.get("older"), None, "nothing before the first");

    let (status, _) = api.get(&format!("/v1/cases/{case}?before=x"), &token).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_page_of_a_timeline_stays_well_under_what_the_app_reads() {
    let api = Api::new();
    let token = api.token("read,chat").await;
    let (case, _) = api.chat(&token, "long ones").await;
    let long = "x".repeat(crate::api::MAX_TEXT);
    for _ in 0..60 {
        let path = format!("/v1/cases/{case}/messages");
        let (status, _) = api.post(&path, &token, json!({ "text": long })).await;
        assert_eq!(status, StatusCode::ACCEPTED);
    }
    let (status, page) = api.get(&format!("/v1/cases/{case}"), &token).await;
    assert_eq!(status, StatusCode::OK);
    let size = page.to_string().len();
    assert!(size < 640 * 1024, "{size} bytes in one page");
    let first = page["timeline"][0]["id"].as_i64().unwrap();
    assert_eq!(page["older"].as_i64(), Some(first), "the rest is a page further");
}
