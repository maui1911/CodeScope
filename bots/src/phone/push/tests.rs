use std::sync::{Arc, Mutex};

use axum::http::{HeaderMap, StatusCode as Code};
use axum::routing::post;
use axum::{Router, body::Bytes as Body};
use codescope_bots_proto::api::PairRequest;
use serde_json::Value;
use ring::signature::{ECDSA_P256_SHA256_FIXED, UnparsedPublicKey as Verifier};

use super::*;
use crate::cases::{self, Answer};
use crate::db::Db;
use crate::phone::tests::{Host, ask_with};
use crate::time::MINUTE;

/// base64url, with the line breaks of the RFC.
fn bytes(text: &str) -> Vec<u8> {
    decode(&text.split_whitespace().collect::<String>()).unwrap()
}

/// RFC 8291, appendix A.
#[test]
fn a_message_is_sealed_as_the_standard_says() {
    let shared = bytes("kyrL1jIIOHEzg3sM2ZWRHDRB62YACZhhSlknJ672kSs");
    let public = bytes(
        "BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIg
         Dll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8",
    );
    let key = bytes(
        "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcx
         aOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4",
    );
    let (salt, auth) = (bytes("DGv6ra1nlYgDCS1FRnbzlw"), bytes("BTBZMqHH6r4Tts7J_aSIgg"));
    let text = b"When I grow up, I want to be a watermelon";
    let body = seal_with(text, &shared, &salt, &public, &key, &auth).unwrap();
    let header = bytes(
        "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27ml
         mlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8",
    );
    let record = bytes(
        "8pfeW0KbunFT06SuDKoJH9Ql87S1QUrdirN6GcG7sFz1y1sqLgVi1VhjVkHsUoEs
         bI_0LpXMuGvnzQ",
    );
    assert_eq!(body, [header, record].concat());
}

/// A phone's browser: it holds the key its messages are for. A key agrees once, so each message
/// takes a browser of its own.
struct Browser {
    secret: EphemeralPrivateKey,
    key: Vec<u8>,
    auth: Vec<u8>,
}

impl Browser {
    fn new() -> Self {
        let secret = EphemeralPrivateKey::generate(&ECDH_P256, &SystemRandom::new()).unwrap();
        let key = secret.compute_public_key().unwrap().as_ref().to_vec();
        Browser { secret, key, auth: devices::random_bytes(16).unwrap() }
    }

    fn line(&self, device: &str, endpoint: &str) -> Line {
        let (device, endpoint) = (device.to_string(), endpoint.to_string());
        Line { device, endpoint, key: self.key.clone(), auth: self.auth.clone() }
    }

    fn open(self, body: &[u8]) -> Value {
        let (salt, rest) = body.split_at(16);
        assert_eq!(rest[..5], [0, 0, 16, 0, 65]);
        let (public, record) = rest[5..].split_at(65);
        let theirs = UnparsedPublicKey::new(&ECDH_P256, public);
        let mut record = record.to_vec();
        agree_ephemeral(self.secret, &theirs, |shared| {
            let info: [&[u8]; 3] = [b"WebPush: info\0", &self.key, public];
            let input = derive(&self.auth, shared, &info, 32).unwrap();
            let key = derive(salt, &input, &[b"Content-Encoding: aes128gcm\0"], 16).unwrap();
            let nonce = derive(salt, &input, &[b"Content-Encoding: nonce\0"], 12).unwrap();
            let nonce = Nonce::try_assume_unique_for_key(&nonce).unwrap();
            let key = LessSafeKey::new(UnboundKey::new(&AES_128_GCM, &key).unwrap());
            let text = key.open_in_place(nonce, Aad::empty(), &mut record).unwrap();
            assert_eq!(text.last(), Some(&2));
            serde_json::from_slice(&text[..text.len() - 1]).unwrap()
        })
        .unwrap()
    }
}

/// What a push service was sent.
type Post = (HeaderMap, Vec<u8>);

/// A push service on this machine, which answers `status` and keeps what it was sent.
#[derive(Clone)]
struct Service {
    address: String,
    status: Arc<Mutex<u16>>,
    got: Arc<Mutex<Vec<Post>>>,
}

impl Service {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let service = Service { address, status: Arc::new(Mutex::new(201)), got: Arc::default() };
        let mine = service.clone();
        let take = move |headers: HeaderMap, body: Body| async move {
            mine.got.lock().unwrap().push((headers, body.to_vec()));
            Code::from_u16(*mine.status.lock().unwrap()).unwrap()
        };
        let router = Router::new().route("/{phone}", post(take));
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        service
    }

    fn answers(&self, status: u16) {
        *self.status.lock().unwrap() = status;
    }

    fn got(&self) -> Vec<Post> {
        std::mem::take(&mut self.got.lock().unwrap())
    }
}

/// A host whose asks go to the phone at once, and whose notifications hold the question. It sends
/// to this machine too, where its push service is.
fn host() -> Host {
    let mut host = Host::with(|root| {
        let owner = r#"{ "reach": { "order": ["phone", "codescope"], "preview": true } }"#;
        std::fs::write(root.join("owner.json"), owner).unwrap();
    });
    host.phones.push.sends_to = |url| is_service(url) || url.host_str() == Some("127.0.0.1");
    host
}

/// Pairs a phone; returns its session and its id.
async fn phone(host: &Host) -> (String, String) {
    let session = host.phone().await;
    let (_, me) = host.get("/v1/phone", &session).await;
    (session, me["device"].as_str().unwrap().to_string())
}

async fn round(host: &Host) -> Result<()> {
    reach::round(&host.state, &[PHONE], &host.phones.push()).await
}

async fn kinds(host: &Host) -> Vec<String> {
    let log = host.state.db.read(|conn| store::log_after(conn, 0, 500)).await.unwrap();
    log.into_iter().map(|entry| entry.kind).collect()
}

async fn standing_of(host: &Host, session: &str) -> Value {
    let (status, standing) = host.get("/v1/phone/push", session).await;
    assert_eq!(status, Code::OK, "{standing}");
    standing
}

#[tokio::test]
async fn an_ask_rings_the_phone_signed_and_sealed_and_closing_it_takes_it_back() {
    let (host, service) = (host(), Service::start().await);
    let (_, device) = phone(&host).await;
    let browser = Browser::new();
    let at = format!("{}/secret-address", service.address);
    host.phones.push().keep(browser.line(&device, &at)).await.unwrap();
    let (ask, _) = ask_with(&host, Some("change")).await;
    round(&host).await.unwrap();

    let mut got = service.got();
    assert_eq!(got.len(), 1);
    let (headers, body) = got.remove(0);
    let header = |name: &str| headers[name].to_str().unwrap();
    assert_eq!(header("content-encoding"), "aes128gcm");
    assert_eq!((header("topic"), header("ttl")), (ask.as_str(), "604800"));
    let message = browser.open(&body);
    assert_eq!(message["tag"], ask.as_str());
    assert!(message["title"].as_str().unwrap().ends_with(" needs you"), "{message}");
    assert_eq!((&message["body"], &message["silent"]), (&json!("Do it?"), &json!(false)));

    let signed = header("authorization").strip_prefix("vapid t=").unwrap();
    let (token, key) = signed.split_once(", k=").unwrap();
    let (said, signature) = token.rsplit_once('.').unwrap();
    Verifier::new(&ECDSA_P256_SHA256_FIXED, bytes(key))
        .verify(said.as_bytes(), &bytes(signature))
        .unwrap();
    let claims: Value = serde_json::from_slice(&bytes(said.split_once('.').unwrap().1)).unwrap();
    assert_eq!((&claims["aud"], &claims["sub"]), (&json!(service.address), &json!(CONTACT)));
    let until = claims["exp"].as_i64().unwrap() * 1000 - host.state.now();
    assert!(until > HOUR && until < 24 * HOUR, "{until}");

    // Answered at the desk: the phone hears so, without a sound.
    let browser = Browser::new();
    host.phones.push().keep(browser.line(&device, &at)).await.unwrap();
    answer(&host, &ask, "codescope:d_1".into()).await;
    round(&host).await.unwrap();
    let message = browser.open(&service.got().remove(0).1);
    assert_eq!((&message["tag"], &message["silent"]), (&json!(ask), &json!(true)));
    round(&host).await.unwrap();
    assert!(service.got().is_empty(), "once");
}

async fn answer(host: &Host, ask: &str, via: String) {
    let (id, now) = (store::parse_ref("a", ask).unwrap(), host.state.now());
    let answered = host.state.db.write(move |tx| {
        cases::answer_ask(tx, id, &Answer::Option("B".into()), &via, now)
    });
    answered.await.unwrap();
}

#[tokio::test]
async fn the_phone_that_answered_hears_nothing_and_one_that_came_later_neither() {
    let (host, service) = (host(), Service::start().await);
    let (_, device) = phone(&host).await;
    let at = |phone: &str| format!("{}/{phone}", service.address);
    host.phones.push().keep(Browser::new().line(&device, &at("one"))).await.unwrap();
    let (ask, _) = ask_with(&host, Some("change")).await;
    round(&host).await.unwrap();
    host.later(MINUTE);
    let (_, later) = phone(&host).await;
    host.phones.push().keep(Browser::new().line(&later, &at("two"))).await.unwrap();
    assert_eq!(service.got().len(), 1);
    answer(&host, &ask, format!("phone:{device}")).await;
    round(&host).await.unwrap();
    assert!(service.got().is_empty());
}

#[tokio::test]
async fn a_phone_its_service_forgot_is_asked_to_subscribe_again_and_the_ask_waits() {
    let (host, service) = (host(), Service::start().await);
    let (session, device) = phone(&host).await;
    let at = format!("{}/secret-address", service.address);
    host.phones.push().keep(Browser::new().line(&device, &at)).await.unwrap();
    ask_with(&host, Some("change")).await;
    service.answers(503);
    for _ in 0..2 {
        let error = format!("{:#}", round(&host).await.unwrap_err());
        assert!(error.contains("answered 503") && !error.contains("secret"), "{error}");
    }
    let kinds = kinds(&host).await;
    let failed = kinds.iter().filter(|kind| *kind == "phone.push_failed").count();
    assert_eq!(failed, 1, "the same trouble is logged once");
    assert_eq!(standing_of(&host, &session).await["problem"], "127.0.0.1 answered 503");
    service.answers(410);
    round(&host).await.unwrap_err();
    let standing = standing_of(&host, &session).await;
    assert_eq!((&standing["gone"], &standing["in_reach"]), (&json!(true), &json!(true)));
    service.got();
    round(&host).await.unwrap();
    assert!(service.got().is_empty(), "nothing goes to an address that is gone");

    service.answers(201);
    host.phones.push().keep(Browser::new().line(&device, &at)).await.unwrap();
    round(&host).await.unwrap();
    assert_eq!(service.got().len(), 1);
    assert_eq!(standing_of(&host, &session).await["problem"], Value::Null);
}

#[tokio::test]
async fn one_phone_in_trouble_does_not_make_the_other_ring_twice() {
    let (host, service) = (host(), Service::start().await);
    let (_, one) = phone(&host).await;
    let (_, two) = phone(&host).await;
    let at = format!("{}/one", service.address);
    host.phones.push().keep(Browser::new().line(&one, &at)).await.unwrap();
    // Nobody listens there.
    host.phones.push().keep(Browser::new().line(&two, "http://127.0.0.1:9/two")).await.unwrap();
    let (ask, _) = ask_with(&host, Some("change")).await;
    round(&host).await.unwrap();
    round(&host).await.unwrap();
    assert_eq!(service.got().len(), 1);
    answer(&host, &ask, "codescope:d_1".into()).await;
    round(&host).await.unwrap();
    round(&host).await.unwrap();
    assert_eq!(service.got().len(), 1);
}

#[tokio::test]
async fn a_phone_hears_of_a_device_paired_after_it_once_and_nothing_once_it_is_signed_out() {
    let (host, service) = (host(), Service::start().await);
    let (session, device) = phone(&host).await;
    let browser = Browser::new();
    let at = format!("{}/one", service.address);
    host.phones.push().keep(browser.line(&device, &at)).await.unwrap();
    host.phones.push().paired().await.unwrap();
    assert!(service.got().is_empty(), "not of itself");
    host.later(MINUTE);
    host.desk().await;
    host.phones.push().paired().await.unwrap();
    host.phones.push().paired().await.unwrap();
    let mut got = service.got();
    assert_eq!(got.len(), 1);
    let message = browser.open(&got.remove(0).1);
    assert_eq!(message["title"], "A device was paired");

    let (status, _) = host.post("/v1/phone/sign-out", &session, json!({})).await;
    assert_eq!(status, Code::NO_CONTENT);
    let count = "SELECT count(*) FROM pushes";
    let kept = host.state.db.read(move |conn| store::optional_i64(conn, count, [])).await;
    assert_eq!(kept.unwrap(), Some(0), "its keys do not stay either");
}

#[tokio::test]
async fn a_new_device_is_told_until_a_phone_takes_it_and_holds_up_no_other_phone() {
    let (host, service) = (host(), Service::start().await);
    let mut phones = [phone(&host).await.1, phone(&host).await.1];
    phones.sort();
    let [down, up] = phones;
    let at = format!("{}/up", service.address);
    host.phones.push().keep(Browser::new().line(&down, "http://127.0.0.1:9/")).await.unwrap();
    host.phones.push().keep(Browser::new().line(&up, &at)).await.unwrap();
    host.later(MINUTE);
    host.desk().await;
    service.answers(503);
    host.phones.push().paired().await.unwrap_err();
    service.answers(410);
    host.phones.push().paired().await.unwrap_err();
    assert_eq!(service.got().len(), 2);
    // It subscribes again, and still hears of the device.
    service.answers(201);
    host.later(MINUTE);
    host.phones.push().keep(Browser::new().line(&up, &at)).await.unwrap();
    host.phones.push().paired().await.unwrap_err();
    host.phones.push().paired().await.unwrap_err();
    assert_eq!(service.got().len(), 1);
}

#[tokio::test]
async fn a_message_fits_whatever_the_names_and_goes_to_no_stray_address() {
    let (mut host, service) = (host(), Service::start().await);
    let (session, device) = phone(&host).await;
    let at = format!("{}/one", service.address);
    host.phones.push().keep(Browser::new().line(&device, &at)).await.unwrap();
    host.later(MINUTE);
    let now = host.state.now();
    let paired = host.state.db.write(move |tx| {
        let code = devices::create_code(tx, None, "read", now)?;
        let device = "\u{202e}\u{1f41f}".repeat(4000);
        let (platform, app_version) = (String::new(), String::new());
        let request = PairRequest { code, device, platform, app_version };
        devices::redeem(tx, &request, &"h".repeat(9000), now)
    });
    assert!(paired.await.unwrap().is_some());
    host.phones.push().paired().await.unwrap();
    let body = service.got().remove(0).1;
    assert!(body.len() < 1024, "{}", body.len());

    host.phones.push.sends_to = is_service;
    ask_with(&host, Some("change")).await;
    round(&host).await.unwrap_err();
    assert!(service.got().is_empty());
    let problem = standing_of(&host, &session).await["problem"].clone();
    assert_eq!(problem, "its address is of no push service the host knows");
}

#[tokio::test]
async fn a_phone_that_is_away_when_its_ask_closes_does_not_keep_the_next_from_another() {
    let (host, service) = (host(), Service::start().await);
    let (_, one) = phone(&host).await;
    let at = |phone: &str| format!("{}/{phone}", service.address);
    host.phones.push().keep(Browser::new().line(&one, &at("one"))).await.unwrap();
    let (ask, _) = ask_with(&host, Some("change")).await;
    round(&host).await.unwrap();
    host.later(MINUTE);
    let (_, two) = phone(&host).await;
    host.phones.push().keep(Browser::new().line(&two, &at("two"))).await.unwrap();
    host.phones.push().keep(Browser::new().line(&one, "http://127.0.0.1:9/")).await.unwrap();
    service.got();
    answer(&host, &ask, "codescope:d_1".into()).await;
    ask_with(&host, Some("change")).await;
    round(&host).await.unwrap_err();
    assert_eq!(service.got().len(), 1);
}

#[tokio::test]
async fn nothing_is_kept_of_a_phone_signed_out_while_it_subscribes() {
    let host = host();
    let (_, device) = phone(&host).await;
    let line = Browser::new().line(&device, "https://fcm.googleapis.com/fcm/send/abc");
    let revoked = host.state.db.write(move |tx| devices::revoke(tx, &device, 1)).await;
    assert!(revoked.unwrap());
    host.phones.push().keep(line).await.unwrap();
    let count = "SELECT count(*) FROM pushes";
    let kept = host.state.db.read(move |conn| store::optional_i64(conn, count, [])).await;
    assert_eq!(kept.unwrap(), Some(0));
}

#[tokio::test]
async fn a_page_turns_notifications_on_and_off_only_while_it_is_open() {
    let host = Host::new();
    let (session, device) = phone(&host).await;
    let browser = Browser::new();
    let to = |endpoint: &str| {
        json!({ "device": device, "endpoint": endpoint, "p256dh": encode(&browser.key),
                "auth": encode(&browser.auth) })
    };
    let good = to("https://fcm.googleapis.com/fcm/send/abc");
    let before = standing_of(&host, &session).await;
    assert_eq!((&before["endpoint"], &before["in_reach"]), (&Value::Null, &json!(false)));
    assert_eq!(bytes(before["key"].as_str().unwrap()).len(), 65);
    let (status, _) = host.post("/v1/phone/push", &session, good.clone()).await;
    assert_eq!(status, Code::NO_CONTENT);
    let after = standing_of(&host, &session).await;
    assert_eq!((&after["key"], &after["endpoint"]), (&before["key"], &good["endpoint"]));

    let mut off_curve = good.clone();
    off_curve["p256dh"] = json!(encode(&[4; 65]));
    let mut short = good.clone();
    short["auth"] = json!(encode(&[4; 15]));
    let mut of_another = good.clone();
    of_another["device"] = json!("d_other");
    let inside = to("https://192.168.1.1/fcm/send/abc");
    for odd in [off_curve, short, of_another, inside, to("nonsense")] {
        let (status, body) = host.post("/v1/phone/push", &session, odd).await;
        assert_eq!(status, Code::BAD_REQUEST, "{body}");
    }
    host.later(31 * MINUTE);
    for path in ["/v1/phone/push", "/v1/phone/push/test"] {
        let (status, body) = host.post(path, &session, good.clone()).await;
        assert_eq!((status, &body["error"]["code"]), (Code::FORBIDDEN, &json!("closed")));
    }
    assert_eq!(host.get("/v1/phone/push", &session).await.0, Code::FORBIDDEN);
}

#[test]
fn a_subscription_points_the_host_only_at_a_push_service() {
    let is = |url: &str| Url::parse(url).is_ok_and(|url| is_service(&url));
    for known in [
        "https://fcm.googleapis.com/fcm/send/abc:def",
        "https://updates.push.services.mozilla.com/wpush/v2/abc",
        "https://web.push.apple.com/QGuQ",
        "https://WNS2-am3p.notify.windows.com/w/?token=abc",
        "https://fcm.googleapis.com:443/fcm/send/abc",
    ] {
        assert!(is(known), "{known}");
    }
    for other in [
        "http://fcm.googleapis.com/fcm/send/abc",
        "https://fcm.googleapis.com:8443/fcm/send/abc",
        "https://fcm.googleapis.com.evil.example/abc",
        "https://evil.example/fcm.googleapis.com",
        "https://evil.example#.notify.windows.com",
        "https://evil.example?.notify.windows.com",
        "https://evil.example\\.notify.windows.com",
        "https://fcm.googleapis.com@evil.example/abc",
        "https://me:secret@fcm.googleapis.com/abc",
        "https://evilnotify.windows.com/abc",
        "https://.notify.windows.com/abc",
        "https://127.0.0.1/abc",
        "file:///etc/passwd",
    ] {
        assert!(!is(other), "{other}");
    }
}

#[test]
fn a_question_is_cut_to_one_line_a_notification_holds() {
    assert_eq!(cut("Restart\n\n  api?", PREVIEW), "Restart api?");
    assert_eq!(cut("De\u{202e}sk\u{200b}", NAME), "Desk");
    let long = cut(&"é".repeat(500), PREVIEW);
    assert_eq!(long.chars().count(), PREVIEW + 1);
    assert!(long.ends_with('…'));
}

#[test]
fn the_hosts_key_for_push_stays_the_same_one() {
    let dir = tempfile::tempdir().unwrap();
    let _db = Db::open(&dir.path().join("host.db")).unwrap();
    let conn = Connection::open(dir.path().join("host.db")).unwrap();
    let first = own_key(&conn).unwrap().public_key().as_ref().to_vec();
    assert_eq!(own_key(&conn).unwrap().public_key().as_ref(), first);
}
