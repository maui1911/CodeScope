//! The address as the internet reaches it, attacked from outside: over real connections, and by
//! someone with no phone, an old one, or a session of another kind.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::*;

impl Host {
    /// The same host after a restart with `public` in its `host.json`, on the same database.
    pub(super) fn restarted(self, public: bool) -> Self {
        self.restarted_at(PhoneUrl::parse(URL).unwrap().reached_by_all(public))
    }

    pub(super) fn restarted_at(mut self, url: PhoneUrl) -> Self {
        let repo = (*self.state.repo()).clone();
        let db = Db::open(&self._dir.path().join("host.db")).unwrap();
        let reading = self.clock.clone();
        let now = Arc::new(move || reading.load(Ordering::SeqCst));
        self.state = AppState::new(db, repo, now);
        self.state.set_phone(url.clone());
        self.phones = Phones::new(self.state.clone(), url).unwrap();
        self
    }

    /// Serves the page on a port of its own, within `limits`.
    async fn serve(&self, limits: Limits) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let app = router(self.phones.clone());
        tokio::spawn(listener::serve(listener, app, limits, self.state.stopping()));
        at
    }
}

/// What the host answers to `request`, to the byte but for the time.
async fn raw(at: SocketAddr, request: &str) -> String {
    let mut stream = TcpStream::connect(at).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    let read = stream.read_to_end(&mut answer);
    // A body nobody reads can end in a reset, after the answer.
    let _ = tokio::time::timeout(Duration::from_secs(5), read).await.expect("the host hangs up");
    let answer = String::from_utf8(answer).unwrap();
    answer.lines().filter(|line| !line.starts_with("date:")).collect::<Vec<_>>().join("\n")
}

fn with_session(session: &str) -> String {
    format!("cookie: {COOKIE}={session}\r\n")
}

const NOTHING: &str = "HTTP/1.1 404 Not Found\nconnection: close\ncontent-length: 0\n";

#[tokio::test]
async fn a_stranger_gets_the_same_empty_answer_whatever_they_ask() {
    let host = Host::new();
    let signed_out = host.phone().await;
    assert_eq!(
        host.post("/v1/phone/sign-out", &signed_out, Value::Null).await.0,
        StatusCode::NO_CONTENT
    );
    let (desk, _) = host.desk().await;
    let code = host.phone_code(None).await;
    let phone = host.phone().await;
    let host = host.restarted(true);
    let at = host.serve(LIMITS).await;

    let page = page::FILES.into_iter().map(|(path, ..)| path);
    let api = api::routes().into_iter().map(|(path, ..)| path);
    let own = ["pair", "challenge", "unlock", "lock", "sign-out", "push", "push/test", "stream"];
    let own = own.map(|path| format!("/v1/phone/{path}"));
    let others = ["/v1/phone", "/nothing", "/hooks/kuma", "/../etc/passwd", "/v1/bots/%2e%2e"];
    let paths: Vec<String> =
        page.chain(api).chain(others).map(str::to_string).chain(own).collect();
    for path in &paths {
        for method in ["GET", "HEAD", "POST", "DELETE", "OPTIONS", "BREW"] {
            let request = format!("{method} {path} HTTP/1.1\r\nhost: {NAME}\r\n\r\n");
            // An answer to HEAD names no length, on any path.
            let nothing = match method {
                "HEAD" => NOTHING.trim_end_matches("content-length: 0\n"),
                _ => NOTHING,
            };
            assert_eq!(raw(at, &request).await, nothing, "{method} {path}");
        }
    }

    let unknown = format!("{}x", &phone[..phone.len() - 1]);
    let cookies = [
        with_session(&signed_out),
        with_session(&unknown),
        with_session(&desk),
        with_session(""),
        format!("cookie: {COOKIE}={phone}; {COOKIE}={phone}\r\n"),
        format!("cookie: other={phone}\r\n"),
        format!("authorization: Bearer {desk}\r\n"),
        format!("authorization: Bearer {phone}\r\n"),
    ];
    for sent in &cookies {
        for path in ["/", "/v1/phone", "/v1/bots", "/v1/host"] {
            let request = format!("GET {path} HTTP/1.1\r\nhost: {NAME}\r\n{sent}\r\n");
            assert_eq!(raw(at, &request).await, NOTHING, "{path} with another session");
        }
    }
    // Another name, another page, and an upgrade say nothing more.
    for headers in [
        "host: evil.example\r\n".to_string(),
        format!("host: {NAME}\r\norigin: https://evil.example\r\n"),
        format!(
            "host: {NAME}\r\norigin: {URL}\r\nconnection: upgrade\r\nupgrade: websocket\r\n\
             sec-websocket-version: 13\r\nsec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
        ),
    ] {
        let request = format!("GET /v1/phone/stream HTTP/1.1\r\n{headers}\r\n");
        assert_eq!(raw(at, &request).await, NOTHING, "{headers}");
    }
    // A code from before the page was public pairs nobody, and is not used up by the try.
    let body = with_passkey(&code, &finger()).to_string();
    let request = format!(
        "POST /v1/phone/pair HTTP/1.1\r\nhost: {NAME}\r\norigin: {URL}\r\n\
         content-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    );
    assert_eq!(raw(at, &request).await, NOTHING);
    // A body is not waited for, however long it says it is.
    let request =
        format!("POST /v1/phone/pair HTTP/1.1\r\nhost: {NAME}\r\ncontent-length: 9999999\r\n\r\n");
    assert_eq!(raw(at, &request).await, NOTHING);

    let request = format!("GET / HTTP/1.1\r\nhost: {NAME}\r\n{}\r\n", with_session(&phone));
    assert!(raw(at, &request).await.starts_with("HTTP/1.1 200 OK"), "the paired phone has it");
    let log = host.state.db.read(|conn| store::log_after(conn, 0, 500)).await.unwrap();
    assert!(log.iter().all(|e| e.kind != "phone.refused"), "a stranger fills no log");
    let rows = host.state.db.read(devices::list).await.unwrap();
    assert_eq!(rows.iter().filter(|d| d.kind == "phone").count(), 2, "nobody paired");
    host.state.stop();
    assert_eq!(host.restarted(false).pair(&code).await.0, StatusCode::OK, "the code is still good");
}

#[tokio::test]
async fn a_stranger_is_told_so_without_the_database_and_a_phone_that_it_is_out() {
    let host = Host::new();
    let phone = host.phone().await;
    let host = host.restarted(true);
    assert_eq!(host.get("/v1/phone", &phone).await.0, StatusCode::OK);
    let gone = host.state.db.write(|tx| Ok(tx.execute_batch("ALTER TABLE devices RENAME TO d")?));
    gone.await.unwrap();
    let unknown = format!("{}x", &phone[..phone.len() - 1]);
    assert_eq!(host.get("/v1/phone", &unknown).await, (StatusCode::NOT_FOUND, Value::Null));
    let out = (StatusCode::SERVICE_UNAVAILABLE, Value::Null);
    assert_eq!(host.get("/v1/phone", &phone).await, out, "not a 404: it is still paired");
    // Nor before the sessions were ever read.
    let host = host.restarted(true);
    assert_eq!(host.get("/v1/phone", &phone).await, out);
    let (status, ..) = host.send(from_page("GET", "/"), Value::Null).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "without a session there is nothing to look up");
}

#[tokio::test]
async fn a_public_page_the_host_case_does_not_know_of_is_not_served() {
    let host = Host::new().restarted(true);
    let gone = host.state.db.write(|tx| Ok(tx.execute_batch("ALTER TABLE events RENAME TO e")?));
    gone.await.unwrap();
    let listening = listen("127.0.0.1:0".parse().unwrap(), host.phones.clone());
    tokio::time::timeout(Duration::from_secs(5), listening).await.expect("it gives up");
    assert_eq!(host.state.db.read(served).await.unwrap(), None);
}

#[tokio::test]
async fn a_phone_signed_out_while_the_page_is_public_is_a_stranger_at_once() {
    let host = Host::new();
    let phone = host.phone().await;
    let host = host.restarted(true);
    assert_eq!(host.get("/v1/phone", &phone).await.0, StatusCode::OK);
    let out = host.post("/v1/phone/sign-out", &phone, Value::Null).await;
    assert_eq!(out.0, StatusCode::NO_CONTENT);
    for path in ["/", "/v1/phone", "/v1/cases"] {
        assert_eq!(host.get(path, &phone).await, (StatusCode::NOT_FOUND, Value::Null), "{path}");
    }
}

#[tokio::test]
async fn what_cannot_be_taken_back_and_memory_stay_at_the_desk_while_public() {
    let host = Host::new();
    let finger = finger();
    let phone = host.phone_of(&finger).await;
    let host = host.restarted(true);
    let (_, me) = host.get("/v1/phone", &phone).await;
    assert_eq!(me["public"], true, "{me}");
    for path in ["/v1/bots", "/v1/cases", "/v1/asks", "/v1/log", "/"] {
        assert_eq!(host.get(path, &phone).await.0, StatusCode::OK, "{path}");
    }
    let memory = "/v1/bots/sentinel/memory";
    for path in [memory.to_string(), format!("{memory}/history")] {
        let (status, body) = host.get(&path, &phone).await;
        assert_eq!((status, code_of(&body)), (StatusCode::NOT_FOUND, "not_found"), "{path}");
    }
    for what in ["revert", "accept", "reject"] {
        let path = format!("{memory}/{what}");
        let (status, _) = host.sealed(&path, &phone, &finger, json!({})).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }
    // With the fingerprint for that very answer, so nothing else is what refuses it.
    for (effect, option) in [(Some("irreversible"), "A"), (None, "B")] {
        let (ask, hash) = ask_with(&host, effect).await;
        let path = format!("/v1/asks/{ask}/answer");
        let answer = match effect {
            Some(_) => json!({ "option": option, "hash": hash }),
            None => json!({ "option": option }),
        };
        for signed in [false, true] {
            let (status, body) = match signed {
                true => host.sealed(&path, &phone, &finger, answer.clone()).await,
                false => host.post(&path, &phone, answer.clone()).await,
            };
            assert_eq!((status, code_of(&body)), (StatusCode::FORBIDDEN, "at_desk"), "{body}");
        }
        let id = parse_ref("a", &ask).unwrap();
        let status = host.state.db.read(move |conn| cases::ask_status(conn, id)).await.unwrap();
        assert_eq!(status.as_deref(), Some("open"));
    }
    // Who a bot is, and whether there is one. Nothing commits here, so a host that went ahead
    // would never answer.
    let soon = Duration::from_secs(10);
    let make = host.sealed("/v1/bots", &phone, &finger, json!({ "name": "Herald" }));
    let (status, _) = tokio::time::timeout(soon, make).await.expect("no bot is made");
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    let remove = host.delete("/v1/bots/sentinel", &phone, Some(&finger));
    let (status, _) = tokio::time::timeout(soon, remove).await.expect("none is removed");
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    let (ask, hash) = ask_with(&host, Some("change")).await;
    let id = parse_ref("a", &ask).unwrap();
    let itself = host.state.db.write(move |tx| {
        let sql = "UPDATE proposals SET body = json_set(body, '$.action', '~self')
                   WHERE ask_id = ?1";
        Ok(tx.execute(sql, [id])?)
    });
    assert_eq!(itself.await.unwrap(), 1);
    let path = format!("/v1/asks/{ask}/answer");
    let answer = json!({ "option": "A", "hash": hash, "rights": [] });
    let answered = host.sealed(&path, &phone, &finger, answer);
    let (status, body) = tokio::time::timeout(soon, answered).await.expect("nor changed");
    assert_eq!((status, code_of(&body)), (StatusCode::FORBIDDEN, "at_desk"), "{body}");

    let (ask, hash) = ask_with(&host, Some("change")).await;
    let path = format!("/v1/asks/{ask}/answer");
    let answer = json!({ "option": "A", "hash": hash });
    let (status, body) = host.post(&path, &phone, answer.clone()).await;
    assert_eq!((status, code_of(&body)), (StatusCode::FORBIDDEN, "fingerprint"), "{body}");
    let (status, body) = host.sealed(&path, &phone, &finger, answer).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
}

#[tokio::test]
async fn no_link_is_made_while_the_page_is_public() {
    let host = Host::new().restarted(true);
    let (desk, pin) = host.desk().await;
    let (_, about) = host.api("GET", "/v1/host", Some(&desk), Value::Null).await;
    let features = about["features"].as_array().unwrap();
    assert!(features.contains(&json!("phones")) && features.contains(&json!("phones_public")));
    for pin in [pin.as_str(), "000000"] {
        let body = json!({ "pin": pin });
        let (status, no) = host.api("POST", "/v1/phones/code", Some(&desk), body).await;
        assert_eq!((status, code_of(&no)), (StatusCode::CONFLICT, "phone_page_public"));
    }
    let host = host.restarted(false);
    let (_, about) = host.api("GET", "/v1/host", Some(&desk), Value::Null).await;
    assert!(!about["features"].as_array().unwrap().contains(&json!("phones_public")), "{about}");
    let made = host.api("POST", "/v1/phones/code", Some(&desk), json!({ "pin": pin })).await;
    assert_eq!(made.0, StatusCode::OK);
}

#[tokio::test]
async fn funnel_opens_nothing_while_the_page_is_not_public() {
    let host = Host::new();
    let phone = host.phone().await;
    let code = host.phone_code(None).await;
    for (method, path) in [("GET", "/"), ("GET", "/v1/phone"), ("POST", "/v1/phone/lock")] {
        let request = from_page(method, path)
            .header("cookie", format!("{COOKIE}={phone}"))
            .header("Tailscale-Funnel-Request", "?1");
        let (status, headers, body) = host.send(request, Value::Null).await;
        assert_eq!((status, body), (StatusCode::NOT_FOUND, Value::Null), "{method} {path}");
        assert!(headers.keys().all(|name| name == "content-length"), "{headers:?}");
    }
    let request = from_page("POST", "/v1/phone/pair").header("Tailscale-Funnel-Request", "?1");
    let (status, ..) = host.send(request, with_passkey(&code, &finger())).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(host.get("/v1/phone", &phone).await.0, StatusCode::OK, "over the tailnet it is");
    let host = host.restarted(true);
    let request = from_page("GET", "/v1/phone")
        .header("cookie", format!("{COOKIE}={phone}"))
        .header("Tailscale-Funnel-Request", "?1");
    assert_eq!(host.send(request, Value::Null).await.0, StatusCode::OK);
}

#[tokio::test]
async fn a_phones_request_keeps_no_stranger_out_and_the_other_way_round() {
    let host = Host::new();
    let phone = host.phone().await;
    let host = host.restarted(true);
    let limits = Limits {
        connections: 1,
        own: 1,
        headers_within: Duration::from_millis(400),
        answered_within: Duration::from_secs(20),
    };
    let at = host.serve(limits).await;
    // A phone on a bad line: its body takes long, and it has the one place of its own.
    let mut slow = TcpStream::connect(at).await.unwrap();
    let head = format!(
        "POST /v1/phone/challenge HTTP/1.1\r\nhost: {NAME}\r\norigin: {URL}\r\n{}\
         content-type: application/json\r\ncontent-length: 2\r\n\r\n{{",
        with_session(&phone)
    );
    slow.write_all(head.as_bytes()).await.unwrap();
    let ask = format!("GET /v1/phone HTTP/1.1\r\nhost: {NAME}\r\n{}\r\n", with_session(&phone));
    let began = Instant::now();
    assert_eq!(raw(at, &format!("GET / HTTP/1.1\r\nhost: {NAME}\r\n\r\n")).await, NOTHING);
    // Strangers who send half a request hold a place until their headers' time is over.
    let mut idle = Vec::new();
    for _ in 0..3 {
        let mut stream = TcpStream::connect(at).await.unwrap();
        stream.write_all(b"GET / HT").await.unwrap();
        idle.push(stream);
    }
    assert!(raw(at, &ask).await.starts_with("HTTP/1.1 200 OK"));
    assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
    slow.write_all(b"}").await.unwrap();
    let mut answer = String::new();
    slow.read_to_string(&mut answer).await.unwrap();
    assert!(answer.starts_with("HTTP/1.1 200 OK"), "{answer}");
    host.state.stop();
}

#[tokio::test]
async fn the_host_case_says_when_the_page_becomes_public_and_when_it_no_longer_is() {
    let host = Host::new();
    let at = |public| PhoneUrl::parse(URL).unwrap().reached_by_all(public);
    let mut said = Vec::new();
    for public in [Some(false), Some(true), Some(true), Some(false), None, Some(true), None, None] {
        host.later(MINUTE);
        let now = host.state.now();
        let kinds = host.state.db.write(move |tx| {
            // As a start does, before the page is served.
            keep_served(tx, None)?;
            assert_eq!(served(tx)?, None);
            match public {
                Some(public) => now_served(tx, &at(public), now)?,
                None => none_served(tx, now)?,
            }
            assert_eq!(served(tx)?, public.map(at));
            let mut read = tx.prepare("SELECT kind FROM events ORDER BY id")?;
            let kinds = read.query_map([], |row| row.get::<_, String>(0))?;
            Ok(kinds.collect::<rusqlite::Result<Vec<_>>>()?)
        });
        said = kinds.await.unwrap();
    }
    assert_eq!(said, ["phone.public", "phone.private", "phone.public", "phone.private"]);
}
