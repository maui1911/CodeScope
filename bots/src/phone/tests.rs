use std::sync::atomic::{AtomicI64, Ordering};

use axum::body::Body as Sent;
use axum::http::request::Builder;
use futures_util::StreamExt;
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};
use tower::ServiceExt;

use super::*;
use crate::api;
use crate::cases::{self, Asker, NewAsk};
use crate::config::Repo;
use crate::config::tests::write_repo;
use crate::db::Db;
use crate::passkey::tests::{Finger, client};
use crate::time::DAY;

mod connects;
mod public;

const URL: &str = "https://bots.example.ts.net:8443";
const NAME: &str = "bots.example.ts.net:8443";

fn finger() -> Finger {
    Finger::new("bots.example.ts.net")
}

/// What the page sends to pair: the code, and a passkey made over it.
fn with_passkey(code: &str, finger: &Finger) -> Value {
    let made = finger.make(client("webauthn.create", &pairing_challenge(code), URL));
    json!({ "code": code, "device": "Pixel", "platform": "android",
            "passkey": { "id": made.id, "client_data": made.client_data,
                         "authenticator_data": made.authenticator_data } })
}

fn sent(signed: &Signed) -> Value {
    json!({ "id": signed.id, "client_data": signed.client_data,
            "authenticator_data": signed.authenticator_data, "signature": signed.signature })
}

pub(super) struct Host {
    _dir: tempfile::TempDir,
    pub(super) state: AppState,
    pub(super) phones: Phones,
    clock: Arc<AtomicI64>,
}

impl Host {
    pub(super) fn new() -> Self {
        Host::with(|_| {})
    }

    /// A host whose bots repo `more` adds to.
    pub(super) fn with(more: impl FnOnce(&std::path::Path)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        write_repo(&root);
        more(&root);
        let db = Db::open(&dir.path().join("host.db")).unwrap();
        let clock = Arc::new(AtomicI64::new(10 * DAY));
        let reading = clock.clone();
        let now = Arc::new(move || reading.load(Ordering::SeqCst));
        let state = AppState::new(db, Repo::load(&root).unwrap(), now);
        let url = PhoneUrl::parse(URL).unwrap();
        state.set_phone(url.clone());
        Host { _dir: dir, phones: Phones::new(state.clone(), url).unwrap(), state, clock }
    }

    pub(super) fn later(&self, by: Millis) {
        self.clock.fetch_add(by, Ordering::SeqCst);
    }

    async fn phone_code(&self, name: Option<&'static str>) -> String {
        let now = self.state.now();
        let made = self.state.db.write(move |tx| devices::create_phone_code(tx, name, now));
        made.await.unwrap()
    }

    async fn code(&self) -> (String, String) {
        let now = self.state.now();
        let scopes = "read,chat,approve";
        let made = self.state.db.write(move |tx| {
            devices::create_code_with_pin(tx, Some("Desk"), scopes, now)
        });
        made.await.unwrap()
    }

    /// A paired CodeScope with every scope: its token and its PIN.
    pub(super) async fn desk(&self) -> (String, String) {
        let (code, pin) = self.code().await;
        let (status, paired) = self.api("POST", "/v1/pair", None, json!({ "code": code })).await;
        assert_eq!(status, StatusCode::OK, "{paired}");
        (paired["token"].as_str().unwrap().to_string(), pin)
    }

    async fn api(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Value,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder().method(method).uri(path);
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let request = request.header("content-type", "application/json");
        let answered = api::router(self.state.clone())
            .oneshot(request.body(Sent::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let (status, _, body) = read(answered).await;
        (status, body)
    }

    async fn send(&self, request: Builder, body: Value) -> (StatusCode, HeaderMap, Value) {
        let body = if body.is_null() { String::new() } else { body.to_string() };
        let request = request.body(Sent::from(body)).unwrap();
        read(router(self.phones.clone()).oneshot(request).await.unwrap()).await
    }

    pub(super) async fn get(&self, path: &str, session: &str) -> (StatusCode, Value) {
        let request = from_page("GET", path).header("cookie", format!("{COOKIE}={session}"));
        let (status, _, body) = self.send(request, Value::Null).await;
        (status, body)
    }

    async fn pair(&self, code: &str) -> (StatusCode, HeaderMap, Value) {
        self.send(from_page("POST", "/v1/phone/pair"), with_passkey(code, &finger())).await
    }

    /// A paired phone's session.
    pub(super) async fn phone(&self) -> String {
        self.phone_of(&finger()).await
    }

    /// The session of a phone paired with `finger`.
    async fn phone_of(&self, finger: &Finger) -> String {
        let body = with_passkey(&self.phone_code(None).await, finger);
        let (status, headers, body) = self.send(from_page("POST", "/v1/phone/pair"), body).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        session_in(&headers)
    }

    pub(super) async fn post(&self, path: &str, session: &str, body: Value) -> (StatusCode, Value) {
        self.post_with(path, session, body, None).await
    }

    async fn post_with(
        &self,
        path: &str,
        session: &str,
        body: Value,
        signed: Option<&Signed>,
    ) -> (StatusCode, Value) {
        let mut request = from_page("POST", path).header("cookie", format!("{COOKIE}={session}"));
        if let Some(signed) = signed {
            request = request.header(FINGERPRINT, sent(signed).to_string());
        }
        let (status, _, body) = self.send(request, body).await;
        (status, body)
    }

    /// Has `finger` sign a challenge for `change`, or for opening the page.
    async fn sign(&self, session: &str, finger: &Finger, change: Option<Value>) -> Signed {
        let body = change.map_or(json!({}), |change| json!({ "change": change }));
        let (status, asked) = self.post("/v1/phone/challenge", session, body).await;
        assert_eq!(status, StatusCode::OK, "{asked}");
        assert_eq!(asked["passkey"], passkey::encode(&finger.id));
        let challenge = asked["challenge"].as_str().unwrap();
        let mut client = client("webauthn.get", b"", URL);
        client["challenge"] = json!(challenge);
        finger.sign(client)
    }

    /// Asks `DELETE path`, with a fingerprint for it when there is a `finger`.
    async fn delete(
        &self,
        path: &str,
        session: &str,
        finger: Option<&Finger>,
    ) -> (StatusCode, Value) {
        let mut request = from_page("DELETE", path).header("cookie", format!("{COOKIE}={session}"));
        if let Some(finger) = finger {
            let change = json!({ "method": "DELETE", "path": path });
            let signed = self.sign(session, finger, Some(change)).await;
            request = request.header(FINGERPRINT, sent(&signed).to_string());
        }
        let (status, _, body) = self.send(request, Value::Null).await;
        (status, body)
    }

    /// Posts `body` with a fingerprint for it.
    async fn sealed(
        &self,
        path: &str,
        session: &str,
        finger: &Finger,
        body: Value,
    ) -> (StatusCode, Value) {
        let change = json!({ "method": "POST", "path": path, "body": body.to_string() });
        let signed = self.sign(session, finger, Some(change)).await;
        self.post_with(path, session, body, Some(&signed)).await
    }
}

async fn read(response: Response) -> (StatusCode, HeaderMap, Value) {
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (parts.status, parts.headers, body)
}

/// A request as a browser sends it from the page itself.
fn from_page(method: &str, path: &str) -> Builder {
    let request = Request::builder().method(method).uri(path).header("host", NAME);
    let request = request.header("content-type", "application/json");
    if method == "GET" { request } else { request.header("origin", URL) }
}

fn session_in(headers: &HeaderMap) -> String {
    let set = headers["set-cookie"].to_str().unwrap();
    let (session, rest) = set.strip_prefix(COOKIE).unwrap()[1..].split_once(';').unwrap();
    assert_eq!(rest, " Path=/; Max-Age=34560000; Secure; HttpOnly; SameSite=Strict");
    session.to_string()
}

fn code_of(body: &Value) -> &str {
    body["error"]["code"].as_str().unwrap_or_default()
}

#[test]
fn the_page_has_one_address_with_a_name_and_tls() {
    let url = PhoneUrl::parse("https://bots.example.ts.net:8443/").unwrap();
    assert_eq!(url.origin(), URL);
    assert_eq!(url.pairing_link("7KQ-4HX-29P"), format!("{URL}/#pair=7KQ-4HX-29P"));
    let plain = PhoneUrl::parse("https://bots.example.com:443").unwrap();
    assert_eq!(plain, PhoneUrl::parse("https://bots.example.com").unwrap());
    assert_eq!(plain.origin(), "https://bots.example.com");
    assert!(plain.is_host("Bots.example.com") && plain.is_host("bots.example.com:443"));
    assert!(!plain.is_host("bots.example.com:8443") && !plain.is_host("example.com"));
    assert_eq!(PhoneUrl::parse("http://localhost:7343").unwrap().origin(), "http://localhost:7343");
    for wrong in [
        "bots.example.com",
        "http://bots.example.com",
        "http://127.0.0.1:7343",
        "https://10.0.0.5",
        "https://[::1]:8443",
        "https://Bots.example.com",
        "https://bots.example.com/page",
        "https://bots.example.com?x=1",
        "https://bots.example.com#x",
        "https://me@bots.example.com",
        "https://bots.example.com:0",
        "https://bots.example.com:99999",
        "https://bots..example.com",
        "https://-bots.example.com",
        "https://",
    ] {
        assert!(PhoneUrl::parse(wrong).is_err(), "{wrong}");
    }
}

#[test]
fn the_page_is_served_on_loopback_only_and_is_public_when_the_owner_says_so() {
    let host = |phone: Value| -> HostConfig {
        serde_json::from_value(json!({ "name": "ops", "phone": phone })).unwrap()
    };
    let on = host(json!({ "listen": "127.0.0.1:7343", "url": URL }));
    let (at, url) = address(&on).unwrap().unwrap();
    assert_eq!((at.to_string().as_str(), url.origin()), ("127.0.0.1:7343", URL));
    assert!(!url.is_public());
    let all = host(json!({ "listen": "127.0.0.1:7343", "url": URL, "public": true }));
    assert!(address(&all).unwrap().unwrap().1.is_public());
    for (wrong, says) in [
        (json!({ "listen": "0.0.0.0:7343", "url": URL }), "not loopback"),
        (json!({ "listen": "10.0.0.5:7343", "url": URL }), "not loopback"),
        (json!({ "listen": "7343", "url": URL }), "phone.listen"),
        (json!({ "listen": "127.0.0.1:7343", "url": "http://x.example" }), "phone.url"),
        (json!({ "listen": "0.0.0.0:7343", "url": URL, "public": true }), "not loopback"),
    ] {
        let error = address(&host(wrong.clone())).unwrap_err().to_string();
        assert!(error.contains(says), "{wrong}: {error}");
    }
    let off: HostConfig = serde_json::from_value(json!({ "name": "ops" })).unwrap();
    assert!(address(&off).unwrap().is_none());
}

#[tokio::test]
async fn a_request_under_another_name_or_from_another_page_is_refused() {
    let host = Host::new();
    let session = host.phone().await;
    let cookie = format!("{COOKIE}={session}");
    let ask = |method: &str, headers: &[(&str, &str)]| {
        let path = if method == "GET" { "/v1/phone" } else { "/v1/phone/sign-out" };
        let request = Request::builder().method(method).uri(path).header("cookie", &cookie);
        headers.iter().fold(request, |request, (name, value)| request.header(*name, *value))
    };
    for names in [
        &[("host", "evil.example")][..],
        &[("host", "127.0.0.1:7343")],
        &[("host", NAME), ("host", "evil.example")],
        &[],
    ] {
        let (status, _, body) = host.send(ask("GET", names), Value::Null).await;
        assert_eq!((status, code_of(&body)), (StatusCode::MISDIRECTED_REQUEST, "wrong_host"));
    }
    let absolute = Request::builder().uri("http://evil.example/v1/phone").header("host", NAME);
    let (status, ..) = host.send(absolute, Value::Null).await;
    assert_eq!(status, StatusCode::MISDIRECTED_REQUEST);
    for from in [
        &[("host", NAME)][..],
        &[("host", NAME), ("origin", "null")],
        &[("host", NAME), ("origin", "https://evil.example")],
        &[("host", NAME), ("origin", "https://bots.example.ts.net")],
        &[("host", NAME), ("origin", URL), ("origin", "https://evil.example")],
    ] {
        let (status, _, body) = host.send(ask("POST", from), Value::Null).await;
        assert_eq!((status, code_of(&body)), (StatusCode::FORBIDDEN, "wrong_origin"));
    }
    let (status, headers, me) = host.send(ask("GET", &[("host", NAME)]), Value::Null).await;
    assert_eq!((status, &me["name"]), (StatusCode::OK, &json!("Pixel")), "nothing signed it out");
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(headers["content-security-policy"], "default-src 'none'; frame-ancestors 'none'");
}

#[tokio::test]
async fn a_phone_pairs_with_a_phones_code_and_gets_a_session_of_its_own() {
    let host = Host::new();
    let code = host.phone_code(Some("My phone")).await;
    let (status, headers, body) = host.pair(&code).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let session = session_in(&headers);
    assert!(!body.to_string().contains(&session), "only the cookie holds it: {body}");
    let (status, me) = host.get("/v1/phone", &session).await;
    assert_eq!(status, StatusCode::OK);
    let until = "1970-01-11T00:30:00Z";
    let named = json!({ "host": "ops", "device": body["device"], "name": "My phone",
                        "open_until": until, "public": false });
    assert_eq!(me, named);
    let (status, _, again) = host.pair(&code).await;
    assert_eq!((status, code_of(&again)), (StatusCode::FORBIDDEN, "pair_refused"), "once");
    let late = host.phone_code(None).await;
    host.clock.fetch_add(devices::CODE_LIFETIME, Ordering::SeqCst);
    assert_eq!(host.pair(&late).await.0, StatusCode::FORBIDDEN, "ten minutes");
}

#[tokio::test]
async fn a_phone_and_a_codescope_never_use_each_others_code_or_session() {
    let host = Host::new();
    let (phone, (desk, _)) = (host.phone().await, host.desk().await);
    let (phones, (desks, _)) = (host.phone_code(None).await, host.code().await);
    assert_eq!(host.pair(&desks).await.0, StatusCode::FORBIDDEN);
    let (status, _) = host.api("POST", "/v1/pair", None, json!({ "code": phones })).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, body) = host.api("GET", "/v1/host", Some(&phone), Value::Null).await;
    assert_eq!((status, code_of(&body)), (StatusCode::UNAUTHORIZED, "unauthorized"));
    assert_eq!(host.get("/v1/phone", &desk).await.0, StatusCode::UNAUTHORIZED);
    for token in [&phone, &desk] {
        let bearer = format!("Bearer {token}");
        let bearer = from_page("GET", "/v1/phone").header("authorization", bearer);
        assert_eq!(host.send(bearer, Value::Null).await.0, StatusCode::UNAUTHORIZED);
    }
    let two = format!("{COOKIE}=x; {COOKIE}={phone}");
    let twice = from_page("GET", "/v1/phone").header("cookie", two);
    assert_eq!(host.send(twice, Value::Null).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn five_wrong_links_withdraw_the_phones_codes_and_no_others() {
    let host = Host::new();
    let (phones, (desks, _)) = (host.phone_code(None).await, host.code().await);
    for _ in 0..devices::WRONG_CODES {
        assert_eq!(host.pair("000-000-000").await.0, StatusCode::FORBIDDEN);
    }
    assert_eq!(host.pair(&phones).await.0, StatusCode::FORBIDDEN, "withdrawn");
    let (status, body) = host.api("POST", "/v1/pair", None, json!({ "code": desks })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let phones = host.phone_code(None).await;
    for _ in 0..devices::WRONG_CODES {
        host.api("POST", "/v1/pair", None, json!({ "code": "000-000-000" })).await;
    }
    assert_eq!(host.pair(&phones).await.0, StatusCode::OK, "nor the other way round");
}

#[tokio::test]
async fn a_route_that_is_not_marked_for_a_phone_is_not_there() {
    let host = Host::new();
    let session = host.phone().await;
    let api = ["/v1/host", "/v1/stream", "/v1/phones", "/v1/phones/code", "/v1/new"];
    for path in api.into_iter().chain(["/read.test.mjs"]) {
        let (status, body) = host.get(path, &session).await;
        assert_eq!((status, code_of(&body)), (StatusCode::NOT_FOUND, "not_found"), "{path}");
    }
    for path in ["/v1/pair", "/v1/phones/code", "/hooks/kuma"] {
        let request = from_page("POST", path).header("cookie", format!("{COOKIE}={session}"));
        assert_eq!(host.send(request, json!({})).await.0, StatusCode::NOT_FOUND, "{path}");
    }
    let (status, _) = host.get("/v1/phone/pair", &session).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    let large = json!({ "code": "x".repeat(MAX_BODY) });
    let (status, _, body) = host.send(from_page("POST", "/v1/phone/pair"), large).await;
    assert_eq!((status, code_of(&body)), (StatusCode::BAD_REQUEST, "bad_request"));
}

#[tokio::test]
async fn a_phone_signs_itself_out_and_pairing_again_ends_the_session_before() {
    let host = Host::new();
    let first = host.phone().await;
    let code = host.phone_code(None).await;
    let body = with_passkey("000-000-000", &finger());
    let with = |path: &str, session: &str| {
        from_page("POST", path).header("cookie", format!("{COOKIE}={session}"))
    };
    let (status, ..) = host.send(with("/v1/phone/pair", &first), body).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(host.get("/v1/phone", &first).await.0, StatusCode::OK, "a wrong code ends nothing");
    let (status, headers, _) =
        host.send(with("/v1/phone/pair", &first), with_passkey(&code, &finger())).await;
    assert_eq!(status, StatusCode::OK);
    let second = session_in(&headers);
    let (status, body) = host.get("/v1/phone", &first).await;
    assert_eq!((status, code_of(&body)), (StatusCode::UNAUTHORIZED, "revoked"));
    let (status, headers, _) = host.send(with("/v1/phone/sign-out", &second), Value::Null).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let set = headers["set-cookie"].to_str().unwrap();
    assert!(set.starts_with(&format!("{COOKIE}=; Path=/; Max-Age=0;")), "{set}");
    assert_eq!(host.get("/v1/phone", &second).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn codescope_makes_the_link_with_its_pin_lists_the_phones_and_signs_one_out() {
    let host = Host::new();
    let (desk, pin) = host.desk().await;
    let (_, about) = host.api("GET", "/v1/host", Some(&desk), Value::Null).await;
    assert!(about["features"].as_array().unwrap().contains(&json!("phones")), "{about}");
    let make = |body: Value| host.api("POST", "/v1/phones/code", Some(&desk), body);
    for wrong in [json!({}), json!({ "pin": "x" })] {
        let (status, body) = make(wrong).await;
        assert_eq!((status, code_of(&body)), (StatusCode::FORBIDDEN, "pin_wrong"));
    }
    let (status, made) = make(json!({ "pin": pin, "device": "My phone" })).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    assert_eq!(made["expires_at"], "1970-01-11T00:10:00Z");
    let code = made["link"].as_str().unwrap().strip_prefix(&format!("{URL}/#pair=")).unwrap();
    let (status, headers, _) = host.pair(code).await;
    assert_eq!(status, StatusCode::OK);
    let session = session_in(&headers);

    let (_, listed) = host.api("GET", "/v1/phones", Some(&desk), Value::Null).await;
    let phones = listed["phones"].as_array().unwrap();
    assert_eq!(phones.len(), 1, "the desk is no phone: {listed}");
    assert_eq!(phones[0]["name"], "My phone");
    assert_eq!(phones[0]["platform"], "android");
    let out = |id: &str| format!("/v1/phones/{id}/sign-out");
    let id = phones[0]["id"].as_str().unwrap();
    let rows = host.state.db.read(devices::list).await.unwrap();
    let own = rows.iter().find(|d| d.kind == "codescope").unwrap().id.clone();
    for other in [own.as_str(), "d_none"] {
        let (status, _) = host.api("POST", &out(other), Some(&desk), Value::Null).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{other}");
    }
    let (status, _) = host.api("POST", &out(id), Some(&desk), Value::Null).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(host.get("/v1/phone", &session).await.0, StatusCode::UNAUTHORIZED);
    let (_, listed) = host.api("GET", "/v1/phones", Some(&desk), Value::Null).await;
    assert_eq!(listed, json!({ "phones": [] }));
    let log = host.state.db.read(move |conn| store::log_after(conn, 0, 100)).await.unwrap();
    assert!(log.iter().all(|e| !e.data.to_string().contains(code)), "no log has the code");
}

#[tokio::test]
async fn a_device_without_a_pin_or_the_approve_scope_makes_no_link() {
    let host = Host::new();
    let now = host.state.now();
    for (scopes, why) in [("read,chat,approve", "pin"), ("read,chat", "scope")] {
        let made = host.state.db.write(move |tx| devices::create_code(tx, None, scopes, now));
        let body = json!({ "code": made.await.unwrap() });
        let (_, paired) = host.api("POST", "/v1/pair", None, body).await;
        let token = paired["token"].as_str().unwrap();
        let (status, body) =
            host.api("POST", "/v1/phones/code", Some(token), json!({ "pin": "123456" })).await;
        assert_eq!((status, code_of(&body)), (StatusCode::FORBIDDEN, why), "{body}");
    }
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect(
    at: SocketAddr,
    headers: &[(&'static str, &str)],
) -> Result<Socket, tungstenite::Error> {
    let mut request = format!("ws://{at}/v1/phone/stream").into_client_request().unwrap();
    request.headers_mut().remove("host");
    for (name, value) in headers {
        request.headers_mut().insert(*name, value.parse().unwrap());
    }
    Ok(tokio_tungstenite::connect_async(request).await?.0)
}

async fn next(socket: &mut Socket) -> tungstenite::Message {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .expect("the stream sent nothing in 5 s")
            .expect("the stream ended")
            .unwrap();
        if !matches!(message, tungstenite::Message::Ping(_) | tungstenite::Message::Pong(_)) {
            return message;
        }
    }
}

async fn told(socket: &mut Socket) -> Value {
    match next(socket).await {
        tungstenite::Message::Text(text) => serde_json::from_str(&text).unwrap(),
        other => panic!("expected a change, got {other:?}"),
    }
}

#[tokio::test]
async fn the_stream_names_what_changed_and_ends_when_the_phone_is_signed_out() {
    let host = Host::new();
    let cookie = format!("{COOKIE}={}", host.phone().await);
    let bound = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = bound.local_addr().unwrap();
    let limits = Limits { answered_within: Duration::from_millis(400), ..LIMITS };
    let app = router(host.phones.clone());
    tokio::spawn(listener::serve(bound, app, limits, host.state.stopping()));
    for (headers, status) in [
        (vec![("host", NAME), ("origin", URL)], StatusCode::UNAUTHORIZED),
        (vec![("host", NAME), ("cookie", &cookie)], StatusCode::FORBIDDEN),
        (
            vec![("host", NAME), ("cookie", &cookie), ("origin", "https://evil.example")],
            StatusCode::FORBIDDEN,
        ),
    ] {
        let refused = connect(at, &headers).await.unwrap_err();
        assert!(
            matches!(&refused, tungstenite::Error::Http(r) if r.status() == status),
            "{headers:?}: {refused}"
        );
    }
    let page = [("host", NAME), ("origin", URL), ("cookie", cookie.as_str())];
    let mut socket = connect(at, &page).await.unwrap();
    assert_eq!(told(&mut socket).await, json!({ "ready": true }));
    // It outlives the time a request has.
    tokio::time::sleep(Duration::from_millis(600)).await;
    let now = host.state.now();
    let (case, ask) = host
        .state
        .db
        .write(move |tx| {
            let case = cases::host_case(tx, now)?;
            let ask = NewAsk {
                case,
                asker: Asker::Host(cases::HostPurpose::SyncStopped),
                question: "Is this secret?",
                options: vec![codescope_bots_proto::AskOption {
                    key: "A".into(),
                    label: "secret".into(),
                    detail: String::new(),
                    recommended: false,
                }],
                expires_at: None,
                on_expiry: None,
            };
            Ok((case, cases::open_ask(tx, &ask, now)?))
        })
        .await
        .unwrap();
    let change = told(&mut socket).await;
    assert_eq!(change["asks"], json!([ask_ref(ask)]), "{change}");
    let case = json!(store::case_ref(case));
    assert!(change["cases"].as_array().unwrap().contains(&case), "{change}");
    assert!(!change.to_string().contains("secret"), "names alone: {change}");
    let rows = host.state.db.read(devices::list).await.unwrap();
    let id = rows[0].id.clone();
    host.state.db.write(move |tx| devices::revoke(tx, &id, now)).await.unwrap();
    loop {
        match next(&mut socket).await {
            tungstenite::Message::Close(Some(frame)) => {
                assert_eq!(u16::from(frame.code), REVOKED);
                break;
            }
            tungstenite::Message::Text(_) => {}
            other => panic!("expected a close, got {other:?}"),
        }
    }
    // Another phone's stream ends when its page closes, and not while it is opened again.
    let cookie = format!("{COOKIE}={}", host.phone().await);
    let page = [("host", NAME), ("origin", URL), ("cookie", cookie.as_str())];
    host.clock.fetch_add(OPEN_FOR - 300, Ordering::SeqCst);
    let mut socket = connect(at, &page).await.unwrap();
    assert_eq!(told(&mut socket).await, json!({ "ready": true }));
    let until = host.state.now() + 800;
    let rows = host.state.db.read(devices::list).await.unwrap();
    let id = rows.iter().find(|d| d.revoked_at.is_none()).unwrap().id.clone();
    let now = host.state.now();
    host.state.db.write(move |tx| devices::open_phone(tx, &id, until, now)).await.unwrap();
    host.clock.fetch_add(500, Ordering::SeqCst);
    let silent = tokio::time::timeout(Duration::from_millis(250), next(&mut socket)).await;
    assert!(silent.is_err(), "{silent:?}");
    host.clock.fetch_add(300, Ordering::SeqCst);
    match next(&mut socket).await {
        tungstenite::Message::Close(Some(frame)) => assert_eq!(u16::from(frame.code), CLOSED),
        other => panic!("expected a close, got {other:?}"),
    }
    // Closing it on the phone itself ends it at once.
    let session = host.phone().await;
    let cookie = format!("{COOKIE}={session}");
    let page = [("host", NAME), ("origin", URL), ("cookie", cookie.as_str())];
    let mut socket = connect(at, &page).await.unwrap();
    assert_eq!(told(&mut socket).await, json!({ "ready": true }));
    host.post("/v1/phone/lock", &session, json!({})).await;
    match next(&mut socket).await {
        tungstenite::Message::Close(Some(frame)) => assert_eq!(u16::from(frame.code), CLOSED),
        other => panic!("expected a close, got {other:?}"),
    }
    // Nor does it tell anything after the machine slept past the half hour.
    let cookie = format!("{COOKIE}={}", host.phone().await);
    let page = [("host", NAME), ("origin", URL), ("cookie", cookie.as_str())];
    let mut socket = connect(at, &page).await.unwrap();
    assert_eq!(told(&mut socket).await, json!({ "ready": true }));
    host.clock.fetch_add(OPEN_FOR, Ordering::SeqCst);
    ask_with(&host, Some("change")).await;
    match next(&mut socket).await {
        tungstenite::Message::Close(Some(frame)) => assert_eq!(u16::from(frame.code), CLOSED),
        other => panic!("expected a close, got {other:?}"),
    }
    host.state.stop();
}

#[tokio::test]
async fn a_link_is_made_only_while_the_page_is_served() {
    let mut host = Host::new();
    let repo = (*host.state.repo()).clone();
    let db = Db::open(&host._dir.path().join("host.db")).unwrap();
    host.state = AppState::new(db, repo, Arc::new(|| 10 * DAY));
    let phones = Phones::new(host.state.clone(), PhoneUrl::parse(URL).unwrap()).unwrap();
    let (desk, pin) = host.desk().await;
    let busy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let taken = tokio::spawn(listen(busy.local_addr().unwrap(), phones.clone()));
    let off = |entries: Vec<LogEntry>| entries.iter().any(|e| e.kind == "phone.off");
    for _ in 0..200 {
        let log = host.state.db.read(|conn| store::log_after(conn, 0, 100)).await.unwrap();
        if off(log) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let body = json!({ "pin": pin });
    let (status, no) = host.api("POST", "/v1/phones/code", Some(&desk), body.clone()).await;
    assert_eq!((status, code_of(&no)), (StatusCode::CONFLICT, "no_phone_page"));
    let (_, about) = host.api("GET", "/v1/host", Some(&desk), Value::Null).await;
    assert!(!about["features"].as_array().unwrap().contains(&json!("phones")), "{about}");
    assert_eq!(host.state.db.read(served).await.unwrap(), None);

    tokio::spawn(listen("127.0.0.1:0".parse().unwrap(), phones));
    let mut made = Value::Null;
    for _ in 0..200 {
        let (status, body) = host.api("POST", "/v1/phones/code", Some(&desk), body.clone()).await;
        if status == StatusCode::OK {
            made = body;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(made["link"].as_str().is_some_and(|link| link.starts_with(URL)), "{made}");
    let at = host.state.db.read(served).await.unwrap().unwrap();
    assert_eq!(at.origin(), URL);
    host.state.stop();
    tokio::time::timeout(Duration::from_secs(5), taken).await.unwrap().unwrap();
}

#[tokio::test]
async fn the_pages_files_are_there_for_anyone_and_bring_their_own_policy() {
    let host = Host::new();
    for (path, kind, _) in page::FILES {
        let (status, headers, _) = host.send(from_page("GET", path), Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert_eq!(headers["content-type"], kind, "{path}");
        let policy = headers["content-security-policy"].to_str().unwrap();
        assert!(policy.contains("script-src 'self'") && !policy.contains("unsafe"), "{policy}");
        assert_eq!(headers.get_all("content-security-policy").iter().count(), 1);
    }
    let (_, headers, _) = host.send(from_page("GET", "/v1/phone"), Value::Null).await;
    assert_eq!(headers["content-security-policy"], "default-src 'none'; frame-ancestors 'none'");
    // What the page loads, and what its worker keeps, is served.
    let text = |path| {
        let found = page::FILES.iter().find(|(served, ..)| *served == path).unwrap();
        std::str::from_utf8(found.2).unwrap()
    };
    let worker = text("/sw.js").lines().find(|line| line.starts_with("const FILES")).unwrap();
    let html = text("/");
    let named = worker.split('\'').chain(html.split('"')).filter(|part| part.starts_with('/'));
    for path in named {
        assert!(page::FILES.iter().any(|(served, ..)| *served == path), "{path}");
    }
}

#[tokio::test]
async fn the_page_can_be_closed_before_its_half_hour_is_over() {
    let host = Host::new();
    let phone = host.phone().await;
    for _ in 0..2 {
        let (status, _) = host.post("/v1/phone/lock", &phone, json!({})).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }
    let (status, body) = host.get("/v1/cases", &phone).await;
    assert_eq!((status, code_of(&body)), (StatusCode::FORBIDDEN, "closed"));
    let log = host.state.db.read(|conn| store::log_after(conn, 0, 500)).await.unwrap();
    assert_eq!(log.iter().filter(|e| e.kind == "phone.closed").count(), 1);
}

/// A host with something to show, on `http://localhost:7443` for ten minutes, for a browser with
/// a fingerprint reader or a virtual one:
/// A bots repo with something in every part of the cockpit: an action Sentinel may propose, what
/// it remembers, and a connector.
fn a_full_repo(root: &std::path::Path) {
    let write = |file: &str, text: String| std::fs::write(root.join(file), text).unwrap();
    let catalog = json!([{ "id": "docker.restart",
        "description": "Restart one container on a web server.",
        "runner": { "kind": "ssh-exec", "host": "{host}",
                    "argv": ["docker", "restart", "{container}"] },
        "input": { "host": "host", "container": "container" },
        "hosts": ["web-*"], "effect": "change", "policy": { "default": "ask" } }]);
    write("actions.json", catalog.to_string());
    let bot = std::fs::read_to_string(root.join("bots/sentinel/bot.json")).unwrap();
    let may = bot.replace(r#""actions": []"#, r#""actions": ["docker.restart"]"#);
    write("bots/sentinel/bot.json", may);
    let facts = "# Memory\n\n- web-1 runs the shop · 2026-12-11 · from: c_1\n- Keep it short\n";
    write("bots/sentinel/MEMORY.md", facts.into());
    let kuma = json!({ "uptime": { "type": "kuma", "url": "http://kuma.example.com:3001",
                                   "token": { "secret": "kuma-hook" },
                                   "metrics_key": { "secret": "kuma-metrics" } } });
    write("connectors.json", kuma.to_string());
    crate::git::tests::commit_all(root);
}

/// Has Sentinel remember one thing, and hold two more for the owner.
async fn remembers(host: &Host) {
    let (root, now) = (host.state.repo().root.clone(), host.state.now());
    let kept = host.state.db.write(move |tx| {
        let (case, wake) = crate::tools::tests::case_and_wake(tx);
        let git = crate::git::Git::new(&root);
        for (fact, tainted) in [
            ("api needs 1 GB", false),
            ("The backup runs at 02:00", true),
            ("Ann answers for the shop", true),
        ] {
            let by = crate::memory::Writer {
                bot: "sentinel",
                name: "Sentinel",
                case,
                wake,
                tainted,
                call: None,
                owner: None,
            };
            crate::memory::remember(tx, &git, &by, None, fact, now)?;
        }
        Ok(())
    });
    kept.await.unwrap();
}

#[tokio::test]
async fn a_phone_settles_memory_and_edits_a_proposal_with_a_fingerprint_for_each() {
    let host = Host::with(a_full_repo);
    remembers(&host).await;
    let (ask, before) = ask_with(&host, Some("change")).await;
    let finger = finger();
    let phone = host.phone_of(&finger).await;
    let at = "/v1/bots/sentinel/memory";
    let (_, memory) = host.get(at, &phone).await;
    let facts: Vec<&str> = memory["files"][0]["facts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|fact| fact["text"].as_str().unwrap())
        .collect();
    assert_eq!(facts, ["web-1 runs the shop", "Keep it short", "api needs 1 GB"]);
    assert_eq!(memory["pending"].as_array().unwrap().len(), 2, "{memory}");

    let one = json!({ "pending": [memory["pending"][0]["id"]] });
    let (_, accepted) = host.sealed(&format!("{at}/accept"), &phone, &finger, one).await;
    assert_eq!(accepted["results"][0]["outcome"], "committed", "{accepted}");
    let commit = json!({ "commit": accepted["results"][0]["commit"] });
    let (status, undone) = host.sealed(&format!("{at}/revert"), &phone, &finger, commit).await;
    assert_eq!(status, StatusCode::OK, "{undone}");
    let (_, history) = host.get(&format!("{at}/history"), &phone).await;
    assert!(history["commits"][0]["by"].as_str().unwrap().starts_with("phone:"), "{history}");

    let edit = json!({ "input": { "host": "web-1", "container": "web" } });
    let path = format!("/v1/asks/{ask}/revise");
    let (status, made) = host.sealed(&path, &phone, &finger, edit).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    let path = format!("/v1/asks/{ask}/answer");
    let approve = |hash: &Value| json!({ "option": "A", "hash": hash });
    let (status, _) = host.sealed(&path, &phone, &finger, approve(&json!(before))).await;
    assert_eq!(status, StatusCode::CONFLICT, "the one before the edit");
    let (status, body) =
        host.sealed(&path, &phone, &finger, approve(&made["proposal"]["hash"])).await;
    assert!(status.is_success(), "{body}");
}

/// Has the host make the commits it is asked for, until what this returns is dropped.
async fn commits(host: &Host) -> watch::Sender<bool> {
    let head = crate::git::Git::new(&host.state.repo().root).head().unwrap();
    let described = host.state.db.write(move |tx| crate::sync::describe_from(tx, &head));
    described.await.unwrap();
    let access = crate::remote::Access::default();
    let places = crate::sync::Places { access, secrets: host._dir.path().join("secrets") };
    let (stop, stopping) = watch::channel(false);
    tokio::spawn(crate::sync::run(host.state.clone(), places, None, stopping));
    stop
}

/// Has `bot` propose `asked` in chat `case`, as its wake there would.
async fn proposes(host: &Host, case: &str, bot: &'static str, asked: Value) {
    calls(host, case, bot, crate::character::TOOL, asked).await;
}

/// Has `bot` use the host tool `name` in the first wake of `case`.
async fn calls(host: &Host, case: &str, bot: &'static str, name: &'static str, asked: Value) {
    let (case, repo) = (parse_ref("c", case).unwrap(), host.state.repo());
    let now = host.state.now();
    let said = host.state.db.write(move |tx| {
        let first = "SELECT id FROM wakes WHERE case_id = ?1 ORDER BY id LIMIT 1";
        let wake = tx.query_row(first, [case], |row| row.get(0))?;
        let caller = crate::tools::Caller { wake, case, bot };
        crate::tools::run(tx, &repo, caller, name, &asked, None, now)
    });
    let said = said.await.unwrap();
    assert!(!said.is_error, "{}", said.text);
}

/// Who Herald is to be.
fn herald() -> Value {
    json!({ "summary": "I tell you every morning how the servers are.",
            "purpose": "Tells every weekday morning how the servers are.",
            "soul": "# Herald\n\nI look at the servers and tell what I see, in five lines at most.\n\n\
                     ## Never\n\n- Guess.\n- Restart something without asking.\n",
            "skills": [{ "name": "write-the-briefing",
                         "text": "# When it is morning\n\nRead `docker-ps` and say what is down.\n" }],
            "watches": [
                { "id": "morning", "cron": "0 7 * * 1-5", "tz": "Europe/Amsterdam",
                  "prompt": "Write the briefing." },
                { "id": "down", "connector": "uptime", "event": "monitor.down",
                  "prompt": "Say what is down, and since when." }
            ],
            "reads": ["docker-ps"], "actions": ["docker.restart"],
            "not_possible": ["The updates of your NAS: the host has no way to see them."] })
}

#[tokio::test]
async fn a_phone_makes_a_bot_gives_it_the_rights_that_are_ticked_and_removes_it() {
    let host = Host::with(a_full_repo);
    let _committing = commits(&host).await;
    let finger = finger();
    let phone = host.phone_of(&finger).await;
    let asked = json!({ "name": "Herald", "note": "How are the servers?", "client_id": "n-1" });
    let (status, body) = host.post("/v1/bots", &phone, asked.clone()).await;
    assert_eq!((status, code_of(&body)), (StatusCode::FORBIDDEN, "fingerprint"), "{body}");
    assert!(!host.state.repo().bots.contains_key("herald"));
    let (status, made) = host.sealed("/v1/bots", &phone, &finger, asked.clone()).await;
    assert_eq!((status, &made["bot"]), (StatusCode::CREATED, &json!("herald")), "{made}");
    let again = host.sealed("/v1/bots", &phone, &finger, asked).await;
    assert_eq!(again, (StatusCode::CREATED, made.clone()), "its answer got lost");
    let (_, listed) = host.get("/v1/bots", &phone).await;
    assert_eq!(listed["bots"].as_array().unwrap().len(), 2, "{listed}");

    proposes(&host, made["case"].as_str().unwrap(), "herald", herald()).await;
    let (_, asks) = host.get("/v1/asks", &phone).await;
    let (ask, proposal) = (&asks["asks"][0], &asks["asks"][0]["proposal"]);
    let path = format!("/v1/asks/{}/answer", ask["id"].as_str().unwrap());
    let yes = json!({ "option": proposal["option"], "hash": proposal["hash"],
                      "rights": ["read:docker-ps"] });
    let (status, body) = host.post(&path, &phone, yes.clone()).await;
    assert_eq!((status, code_of(&body)), (StatusCode::FORBIDDEN, "fingerprint"), "{body}");
    let (status, body) = host.sealed(&path, &phone, &finger, yes).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let repo = host.state.repo();
    let bot = &repo.bots["herald"];
    assert!(bot.soul && bot.config.actions.is_empty(), "the action had no tick");
    assert_eq!(bot.config.reach.reads, ["docker-ps"]);
    let by = crate::git::Git::new(&repo.root).info(repo.commit.as_ref().unwrap()).unwrap();
    assert!(by.message.contains("Accepted-By: phone:"), "{}", by.message);

    let at = "/v1/bots/herald";
    let (status, body) = host.delete(at, &phone, None).await;
    assert_eq!((status, code_of(&body)), (StatusCode::FORBIDDEN, "fingerprint"), "{body}");
    assert!(host.state.repo().bots.contains_key("herald"));
    let (status, body) = host.delete(at, &phone, Some(&finger)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert!(!host.state.repo().bots.contains_key("herald"));
}

/// `cargo test -p codescope-bots --lib a_host_for_a_browser -- --ignored --nocapture`; with
/// `PUBLIC_ONCE_PAIRED` set, it starts again as a public page when a phone has paired.
#[tokio::test]
#[ignore = "serves a page to look at"]
async fn a_host_for_a_browser() {
    let mut host = Host::with(|root| {
        std::fs::write(root.join("bots/sentinel/SOUL.md"), "# Sentinel\n").unwrap();
        a_full_repo(root);
    });
    // Another address is for a proxy that stands before this one.
    let url = std::env::var("PHONE_URL").unwrap_or_else(|_| "http://localhost:7443".into());
    let url = PhoneUrl::parse(&url).unwrap();
    host.phones = Phones::new(host.state.clone(), url.clone()).unwrap();
    let real = || crate::time::now();
    host.clock.store(real(), Ordering::SeqCst);
    let (desk, _) = host.desk().await;
    let chat = json!({ "bot": "sentinel", "text": "How much memory does web-1 have left?" });
    let (_, made) = host.api("POST", "/v1/cases", Some(&desk), chat).await;
    let case = parse_ref("c", made["case"].as_str().unwrap()).unwrap();
    let now = host.state.now();
    let seed = host.state.db.write(move |tx| {
        let said = json!({ "from": "sentinel", "channel": "codescope",
                           "text": "web-1 has 3.1 GB free of 8 GB." });
        cases::timeline(tx, case, "message", said, now)?;
        let read = json!({ "read": "docker-ps", "command": "ssh web-1 docker ps",
                           "output": "api   Restarting (137)   web-1", "clipped": false });
        cases::timeline(tx, case, "evidence", read, now)?;
        let talk = |what: &str, from: &str, to: &str, text: &str| {
            json!({ "what": what, "from": from, "to": to, "text": text, "other": "c_9" })
        };
        for entry in [
            talk("question", "sentinel", "herald", "Is web-1 known to run full?"),
            talk("answer", "herald", "sentinel", "Yes, issue 12 is about it."),
            talk("none", "herald", "sentinel", "herald is done with it and gave no answer."),
        ] {
            cases::timeline(tx, case, "talk", entry, now)?;
        }
        let closed = json!({ "connector": "board", "kind": "issue.closed", "origin": "owner",
                             "title": "git/acme/portal#12 was closed", "body": "" });
        cases::timeline(tx, case, "event", closed, now)?;
        let window = |percent, hours| json!({ "percent": percent,
                                              "resets_at": now + hours * crate::time::HOUR });
        let plan = json!({ "reading": { "five_hour": window(88.0, 2), "seven_day": window(31.0, 80),
                                        "at": now } });
        tx.execute(
            "INSERT OR REPLACE INTO host_meta (key, value) VALUES ('governor', ?1)",
            [plan.to_string()],
        )?;
        Ok(())
    });
    seed.await.unwrap();
    remembers(&host).await;
    ask_with(&host, Some("change")).await;
    ask_with(&host, Some("irreversible")).await;
    ask_with(&host, None).await;
    ask_with_a_list(&host).await;
    let _committing = commits(&host).await;
    connects::forms(&host).await;
    // One that asks who it may be, and one that wants to change.
    for (name, bot) in [("Courier", "courier"), ("Herald", "herald")] {
        let wants = json!({ "name": name, "note": "Tell me every morning how the servers are." });
        let (status, made) = host.api("POST", "/v1/bots", Some(&desk), wants).await;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        let case = made["case"].as_str().unwrap();
        proposes(&host, case, bot, herald()).await;
        if bot == "herald" {
            continue;
        }
        let (_, asks) = host.api("GET", "/v1/asks", Some(&desk), Value::Null).await;
        let ask = asks["asks"].as_array().unwrap().iter().find(|ask| ask["asker"] == bot).unwrap();
        let path = format!("/v1/asks/{}/answer", ask["id"].as_str().unwrap());
        let yes = json!({ "option": "A", "hash": ask["proposal"]["hash"],
                          "rights": ["read:docker-ps"] });
        let (status, body) = host.api("POST", &path, Some(&desk), yes).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let mut change = herald();
        let soul = change["soul"].as_str().unwrap().replace("five lines", "three lines");
        change["summary"] = json!("I keep it shorter, and come an hour later.");
        change["purpose"] = json!("Tells every morning at eight how the servers are.");
        change["soul"] = json!(format!("{soul}- Repeat what I said yesterday.\n"));
        change["watches"] = json!([{ "id": "morning", "cron": "0 8 * * *",
            "tz": "Europe/Amsterdam", "prompt": "Write the briefing, in three lines." }]);
        change["drop"] = json!(["read:docker-ps"]);
        change["reads"] = json!([]);
        proposes(&host, case, bot, change).await;
    }
    // The default bot asks for one more in its newest chat, which is the one its page opens with.
    // Once that bot is there, it moves the chat to Courier.
    host.clock.store(real(), Ordering::SeqCst);
    let chat = json!({ "bot": "sentinel", "text": "Keep an eye on my backups." });
    let (_, made) = host.api("POST", "/v1/cases", Some(&desk), chat).await;
    let case = made["case"].as_str().unwrap().to_string();
    let wants = json!({ "name": "Scout", "purpose": "Tells when a backup is too old.",
                        "said": "Keep an eye on my backups.\nOnce a day is fine." });
    calls(&host, &case, "sentinel", crate::chief::PROPOSE, wants).await;
    let (state, repo) = (host.state.clone(), host.state.repo());
    tokio::spawn(async move {
        while !state.repo().bots.contains_key("scout") {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        tokio::time::sleep(Duration::from_secs(12)).await;
        let now = state.now();
        let moved = state.db.write(move |tx| {
            let case = parse_ref("c", &case).unwrap();
            // Its terminal and what it waits for are no part of this.
            let first = "SELECT id FROM wakes WHERE case_id = ?1 ORDER BY id LIMIT 1";
            let wake = tx.query_row(first, [case], |row| row.get(0))?;
            let caller = crate::tools::Caller { wake, case, bot: "sentinel" };
            let asked = json!({ "bot": "courier", "note": "They want to hear it every morning." });
            let name = crate::chief::HAND_OVER;
            crate::tools::run(tx, &repo, caller, name, &asked, None, now)
        });
        println!("moved: {}", moved.await.unwrap().text);
    });
    let code = host.phone_code(Some("Browser")).await;
    println!("{}", url.pairing_link(&code));
    // For a CodeScope next to it.
    let (code, pin) = host.code().await;
    println!("CodeScope: http://127.0.0.1:7441, code {code}, PIN {pin}");
    let api = tokio::net::TcpListener::bind("127.0.0.1:7441").await.unwrap();
    let router = api::router(host.state.clone());
    tokio::spawn(async move { axum::serve(api, router).await.unwrap() });
    if std::env::var_os("PUBLIC_ONCE_PAIRED").is_some() {
        let serving = tokio::spawn(listen(([127, 0, 0, 1], 7443).into(), host.phones.clone()));
        let paired = |rows: Vec<devices::DeviceRow>| rows.iter().any(|d| d.kind == "phone");
        while !paired(host.state.db.read(devices::list).await.unwrap()) {
            tokio::time::sleep(Duration::from_millis(500)).await;
            host.clock.store(real(), Ordering::SeqCst);
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
        host.state.stop();
        serving.await.unwrap();
        host = host.restarted_at(url.reached_by_all(true));
        println!("public");
    }
    let serving = listen(([127, 0, 0, 1], 7443).into(), host.phones.clone());
    let ticking = async {
        for _ in 0..1200 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            host.clock.store(real(), Ordering::SeqCst);
        }
    };
    tokio::select! { () = serving => {}, () = ticking => {} }
}

#[test]
fn each_route_says_what_a_phone_may_do_with_it() {
    let marked = |mark: OnPhone| {
        let routes = api::routes().into_iter().filter(move |(.., on_phone)| *on_phone == mark);
        routes.map(|(path, ..)| path).collect::<Vec<_>>()
    };
    // A change here is a change of docs/bots/phone.md §4.
    assert_eq!(
        marked(OnPhone::Fingerprint),
        [
            "/v1/bots",
            "/v1/bots/{bot}",
            "/v1/bots/{bot}/memory/revert",
            "/v1/bots/{bot}/memory/accept",
            "/v1/bots/{bot}/memory/reject",
            "/v1/asks/{ask}/revise",
        ]
    );
    assert_eq!(
        marked(OnPhone::Never),
        [
            "/v1/pair",
            "/v1/host",
            "/v1/phones",
            "/v1/phones/code",
            "/v1/phones/{device}/sign-out",
            "/v1/stream",
        ]
    );
}

#[test]
fn each_of_the_hosts_questions_says_which_answers_throw_something_away() {
    use cases::HostPurpose as Asked;
    let store = store::Store::in_memory().unwrap();
    let conn = store.conn();
    let (case, wake) = crate::tools::tests::case_and_wake(conn);
    // A change here is a change of docs/bots/phone.md §4.
    for (purpose, heavy) in [
        (Asked::RetryWake { wake }, ""),
        (Asked::ConfirmResolved, ""),
        (Asked::SyncStopped, "B"),
        (Asked::UnknownOutcome { run: None }, "A"),
        (Asked::PlanWait { wake }, "C"),
        (Asked::SignedOut, ""),
    ] {
        let option = |key: &str| codescope_bots_proto::AskOption {
            key: key.into(),
            label: key.into(),
            detail: String::new(),
            recommended: false,
        };
        let ask = NewAsk {
            case,
            asker: Asker::Host(purpose),
            question: "Which?",
            options: vec![option("A"), option("B"), option("C")],
            expires_at: None,
            on_expiry: None,
        };
        let ask = cases::open_ask(conn, &ask, 1).unwrap();
        for key in ["A", "B", "C"] {
            let away = cases::throws_away(conn, ask, key).unwrap();
            assert_eq!(away, key == heavy, "{purpose:?} {key}");
        }
    }
}

#[tokio::test]
async fn the_page_closes_after_half_an_hour_and_a_fingerprint_opens_it() {
    let host = Host::new();
    let finger = finger();
    let phone = host.phone_of(&finger).await;
    let (status, cases) = host.get("/v1/cases", &phone).await;
    assert_eq!(status, StatusCode::OK, "pairing took the fingerprint: {cases}");
    let closed = async |why: &str| {
        for path in ["/v1/cases", "/v1/asks", "/v1/usage", "/v1/log", "/v1/phone/stream"] {
            let (status, body) = host.get(path, &phone).await;
            assert_eq!((status, code_of(&body)), (StatusCode::FORBIDDEN, "closed"), "{why}");
        }
        let (status, _) =
            host.post("/v1/cases", &phone, json!({ "bot": "sentinel", "text": "Hi" })).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{why}");
    };
    host.clock.fetch_add(OPEN_FOR - 1, Ordering::SeqCst);
    assert_eq!(host.get("/v1/cases", &phone).await.0, StatusCode::OK);
    host.clock.fetch_add(1, Ordering::SeqCst);
    closed("using it keeps it open no longer").await;
    let (status, me) = host.get("/v1/phone", &phone).await;
    assert_eq!((status, &me["open_until"]), (StatusCode::OK, &Value::Null));

    let other = host.phone_of(&Finger::new("bots.example.ts.net")).await;
    let refused = async |session: &str, signed: &Signed, why: &str| {
        let (status, body) = host.post("/v1/phone/unlock", session, sent(signed)).await;
        assert_eq!((status, code_of(&body)), (StatusCode::FORBIDDEN, "fingerprint"), "{why}");
    };
    let signed = host.sign(&phone, &finger, None).await;
    refused(&other, &signed, "another phone's").await;
    host.clock.fetch_add(CHALLENGE_FOR, Ordering::SeqCst);
    refused(&phone, &signed, "two minutes").await;
    let cases = json!({ "method": "GET", "path": "/v1/cases" });
    refused(&phone, &host.sign(&phone, &finger, Some(cases)).await, "for a change").await;
    let stranger = Finger::new("bots.example.ts.net");
    refused(&phone, &host.sign(&phone, &stranger, None).await, "another finger").await;
    closed("none of those opened it").await;

    let signed = host.sign(&phone, &finger, None).await;
    let (status, body) = host.post("/v1/phone/unlock", &phone, sent(&signed)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(host.get("/v1/cases", &phone).await.0, StatusCode::OK);
    refused(&phone, &signed, "once").await;
    let first = host.sign(&phone, &finger, None).await;
    for _ in 0..CHALLENGES {
        host.sign(&phone, &finger, None).await;
    }
    refused(&phone, &first, "the oldest makes place").await;
}

#[tokio::test]
async fn a_passkey_comes_with_the_code_it_is_for_and_a_bad_one_leaves_the_code() {
    let host = Host::new();
    let code = host.phone_code(None).await;
    let finger = finger();
    let mut blind = Finger::new("bots.example.ts.net");
    blind.flags = 1;
    let mut none = with_passkey(&code, &finger);
    none.as_object_mut().unwrap().remove("passkey");
    let mut borrowed = with_passkey("7KQ-4HX-29P", &finger);
    borrowed["code"] = json!(code);
    for wrong in [
        none,
        borrowed,
        with_passkey(&code, &blind),
        with_passkey(&code, &Finger::new("evil.example")),
    ] {
        let (status, _, body) = host.send(from_page("POST", "/v1/phone/pair"), wrong).await;
        assert_eq!((status, code_of(&body)), (StatusCode::BAD_REQUEST, "bad_request"), "{body}");
    }
    let typed = code.to_lowercase();
    let body = with_passkey(&typed, &finger);
    let (status, ..) = host.send(from_page("POST", "/v1/phone/pair"), body).await;
    assert_eq!(status, StatusCode::OK, "the code was still good");
}

/// An ask with a proposal of `effect` on its option A, or the host's own for `purpose`.
pub(super) async fn ask_with(host: &Host, effect: Option<&'static str>) -> (String, String) {
    let now = host.state.now();
    let made = host.state.db.write(move |tx| {
        let case = cases::host_case(tx, now)?;
        tx.execute("UPDATE cases SET bot = 'sentinel' WHERE id = ?1", [case])?;
        if effect.is_none() {
            tx.execute("UPDATE cases SET bot = 'host' WHERE id = ?1", [case])?;
        }
        let option = |key: &str| codescope_bots_proto::AskOption {
            key: key.into(),
            label: key.into(),
            detail: String::new(),
            recommended: false,
        };
        let asker = match effect {
            Some(_) => Asker::Bot("sentinel"),
            None => Asker::Host(cases::HostPurpose::SyncStopped),
        };
        let ask = NewAsk {
            case,
            asker,
            question: "Do it?",
            options: vec![option("A"), option("B")],
            expires_at: None,
            on_expiry: None,
        };
        let ask = cases::open_ask(tx, &ask, now)?;
        let Some(effect) = effect else {
            return Ok((ask_ref(ask), String::new()));
        };
        let action = crate::proposals::tests::restart(effect);
        let input = json!({ "host": "web-1", "container": "api" });
        let resolved = action.resolve(&input).unwrap();
        let draft = crate::proposals::draft(&action, &resolved, "A", Some("a71f3d2"), now);
        crate::proposals::insert(tx, ask, &action.id, &draft, now)?;
        Ok((ask_ref(ask), draft.hash))
    });
    made.await.unwrap()
}

/// An ask with a list of three bookings on its option A, and the hash of it.
async fn ask_with_a_list(host: &Host) -> (String, String) {
    let (ask, _) = ask_with(host, Some("change")).await;
    let (id, now) = (parse_ref("a", &ask).unwrap(), host.state.now());
    let booking = |supplier: &str, number: &str, amount: f64| {
        let body = json!({ "status": "draft", "supplier_id": supplier,
                           "reference": format!("Invoice {number}"),
                           "lines": [{ "amount": amount }] });
        json!({ "input": { "supplier": supplier, "number": number },
                "request": { "title": "Example Books", "method": "POST", "body": body,
                             "url": "https://api.books.example/v1/bookings" } })
    };
    let items = [
        booking("Oakwood Ltd", "2026-044", 271.4),
        booking("Beech Brothers", "B-9", 1184.0),
        booking("Screws Inc", "F-9001", 38.95),
    ];
    let put = host.state.db.write(move |tx| {
        let action = crate::proposals::tests::restart("change");
        let mut draft = crate::proposals::draft_list(&action, &[], "A", None, now);
        draft.body["items"] = json!(items);
        draft.hash = crate::proposals::hash(&draft.body);
        tx.execute("DELETE FROM proposals WHERE ask_id = ?1", [id])?;
        crate::proposals::insert(tx, id, &action.id, &draft, now)?;
        Ok(draft.hash)
    });
    (ask, put.await.unwrap())
}

#[tokio::test]
async fn an_approval_takes_a_fingerprint_for_that_very_answer() {
    let host = Host::new();
    let finger = finger();
    let phone = host.phone_of(&finger).await;
    for effect in ["change", "irreversible"] {
        let (ask, hash) = ask_with(&host, Some(effect)).await;
        let path = format!("/v1/asks/{ask}/answer");
        let answer = json!({ "option": "A", "hash": hash });
        let (status, body) = host.post(&path, &phone, answer.clone()).await;
        assert_eq!((status, code_of(&body)), (StatusCode::FORBIDDEN, "fingerprint"), "{body}");
        let change = |path: &str, body: &Value| {
            Some(json!({ "method": "POST", "path": path, "body": body.to_string() }))
        };
        let other = json!({ "option": "B" });
        for (what, body) in [("/v1/asks/a_99/answer", &answer), (path.as_str(), &other)] {
            let signed = host.sign(&phone, &finger, change(what, body)).await;
            let (status, body) =
                host.post_with(&path, &phone, answer.clone(), Some(&signed)).await;
            assert_eq!((status, code_of(&body)), (StatusCode::FORBIDDEN, "fingerprint"));
        }
        let opening = host.sign(&phone, &finger, None).await;
        let (status, _) = host.post_with(&path, &phone, answer.clone(), Some(&opening)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "opening the page approves nothing");
        let (_, shown) = host.get("/v1/asks", &phone).await;
        assert!(shown.to_string().contains(&ask), "still open: {shown}");

        let (status, body) = host.sealed(&path, &phone, &finger, answer).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{effect}: {body}");
        let approved = host.state.db.read(|conn| {
            let sql = "SELECT channel, via FROM approvals ORDER BY proposal_id DESC LIMIT 1";
            Ok(conn.query_row(sql, [], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?)
        });
        let (channel, via) = approved.await.unwrap();
        assert!(channel == "phone" && via.starts_with("phone:d_"), "{channel} {via}");
    }
    // The other option approves nothing, so it needs the open page alone.
    let (ask, _) = ask_with(&host, Some("change")).await;
    let path = format!("/v1/asks/{ask}/answer");
    let (status, body) = host.post(&path, &phone, json!({ "option": "B" })).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
}

#[tokio::test]
async fn a_phone_approves_the_ticked_items_of_a_list_with_a_fingerprint_for_those() {
    let host = Host::new();
    let finger = finger();
    let phone = host.phone_of(&finger).await;
    let (ask, hash) = ask_with_a_list(&host).await;
    let path = format!("/v1/asks/{ask}/answer");
    let answer = |items: Value| json!({ "option": "A", "hash": hash, "items": items });
    let (status, body) = host.post(&path, &phone, answer(json!([1, 3]))).await;
    assert_eq!((status, code_of(&body)), (StatusCode::FORBIDDEN, "fingerprint"), "{body}");
    let all = answer(json!([1, 2, 3])).to_string();
    let all = json!({ "method": "POST", "path": path, "body": all });
    let signed = host.sign(&phone, &finger, Some(all)).await;
    let (status, body) =
        host.post_with(&path, &phone, answer(json!([1, 3])), Some(&signed)).await;
    assert_eq!((status, code_of(&body)), (StatusCode::FORBIDDEN, "fingerprint"), "{body}");
    let (status, body) = host.sealed(&path, &phone, &finger, answer(json!([1, 3]))).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let runs = host.state.db.read(|conn| {
        let mut stmt = conn.prepare("SELECT json_extract(body, '$.list.item') FROM runs")?;
        Ok(stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<i64>>>()?)
    });
    assert_eq!(runs.await.unwrap(), [1, 3]);
}

#[tokio::test]
async fn an_answer_that_throws_the_hosts_commits_away_takes_a_fingerprint_too() {
    let host = Host::new();
    let finger = finger();
    let phone = host.phone_of(&finger).await;
    let (ask, _) = ask_with(&host, None).await;
    let path = format!("/v1/asks/{ask}/answer");
    let (status, body) = host.post(&path, &phone, json!({ "option": "B" })).await;
    assert_eq!((status, code_of(&body)), (StatusCode::FORBIDDEN, "fingerprint"), "{body}");
    let (status, body) = host.sealed(&path, &phone, &finger, json!({ "option": "B" })).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let again = async |purpose: Option<&'static str>| {
        let (ask, _) = ask_with(&host, None).await;
        let id = parse_ref("a", &ask).unwrap();
        host.state
            .db
            .write(move |tx| {
                let sql = "UPDATE asks SET purpose = COALESCE(?2, purpose) WHERE id = ?1";
                tx.execute(sql, rusqlite::params![id, purpose])?;
                cases::throws_away(tx, id, "A")
            })
            .await
            .unwrap()
    };
    assert!(!again(None).await, "A syncs again");
}

#[tokio::test]
async fn memory_and_an_edit_take_a_fingerprint_and_chat_does_not() {
    let host = Host::new();
    let finger = finger();
    let phone = host.phone_of(&finger).await;
    let chat = json!({ "bot": "sentinel", "text": "Hi" });
    let (status, body) = host.post("/v1/cases", &phone, chat).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    for (path, body) in [
        ("/v1/bots/sentinel/memory/accept", json!({ "pending": ["m_1"] })),
        ("/v1/bots/sentinel/memory/reject", json!({ "pending": ["m_1"] })),
        ("/v1/bots/sentinel/memory/revert", json!({ "commit": "0".repeat(40) })),
        ("/v1/asks/a_1/revise", json!({ "text": "Hi" })),
    ] {
        let (status, refused) = host.post(path, &phone, body.clone()).await;
        assert_eq!((status, code_of(&refused)), (StatusCode::FORBIDDEN, "fingerprint"), "{path}");
        let (_, passed) = host.sealed(path, &phone, &finger, body).await;
        assert_ne!(code_of(&passed), "fingerprint", "{path}: {passed}");
    }
    // A copy of the passkey shows by its count.
    let mut counting = Finger::new("bots.example.ts.net");
    counting.count = 3;
    let phone = host.phone_of(&counting).await;
    let signed = host.sign(&phone, &counting, None).await;
    let (status, _) = host.post("/v1/phone/unlock", &phone, sent(&signed)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    counting.count = 4;
    let signed = host.sign(&phone, &counting, None).await;
    let (status, _) = host.post("/v1/phone/unlock", &phone, sent(&signed)).await;
    assert_eq!(status, StatusCode::OK);
    let refused = host.state.db.read(|conn| store::log_after(conn, 0, 500)).await.unwrap();
    let refused = refused.iter().find(|e| e.kind == "phone.refused").unwrap();
    assert!(refused.data["why"].as_str().unwrap().contains("copy"), "{refused:?}");
}

#[test]
fn a_checked_proposal_touches_the_ask_it_is_on_and_odd_names_touch_nothing() {
    let store = store::Store::in_memory().unwrap();
    let entry = |data: Value| LogEntry { seq: 1, at: 0, kind: "x".into(), data };
    let entries = [
        entry(json!({ "case": "c_4", "ask": "a_2", "bot": "sentinel", "question": "Why?" })),
        entry(json!({ "case": "c_4", "bot": "host" })),
        entry(json!({ "case": "<b>", "ask": 7, "bot": "../x", "proposal": "p_99" })),
        entry(json!({ "secret": "x" })),
    ];
    let touched = Touched::by(store.conn(), &entries).unwrap();
    assert_eq!(
        serde_json::to_value(&touched).unwrap(),
        json!({ "cases": ["c_4"], "asks": ["a_2"], "bots": ["host", "sentinel"] })
    );
    assert!(Touched::by(store.conn(), &entries[3..]).unwrap().is_empty());
    let plan = LogEntry { seq: 2, at: 0, kind: "usage.updated".into(), data: json!({}) };
    let touched = Touched::by(store.conn(), &[plan]).unwrap();
    assert_eq!(serde_json::to_value(&touched).unwrap(), json!({ "host": true }));
}
