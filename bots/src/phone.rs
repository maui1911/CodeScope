//! The phone page's address: a list of routes of its own, behind a TLS proxy on the same machine,
//! for phones paired with a code of their own, and the fingerprint that guards them. See
//! `docs/bots/phone.md` §2 to §4.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use codescope_bots_proto::Event;
use codescope_bots_proto::api::{PairRequest, pairing_code};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{OnceCell, OwnedSemaphorePermit, Semaphore};

use crate::api::{self, AppState, Body, Failure, OnPhone};
use crate::config::{self, HostConfig};
use crate::devices::{self, Device, Lock};
use crate::listener::{self, Limits, Off, Place};
use crate::passkey::{self, Made, Signed, Site};
use crate::router;
use crate::store::{self, LogEntry, ask_ref, parse_ref};
use crate::stream::REVOKED;
use crate::time::{MINUTE, Millis, rfc3339};

use self::push::{Push, Standing, Subscription};

mod page;
pub mod push;

/// The cookie a phone's session is in. With this prefix a browser takes it only over TLS, for
/// this name alone, and from no page but ours.
pub const COOKIE: &str = "__Host-codescope-bots";

/// How long a browser keeps the session, in seconds: the 400 days it keeps any cookie at most.
const COOKIE_AGE: u32 = 400 * 24 * 60 * 60;

/// The largest body the address takes, in bytes.
pub const MAX_BODY: usize = 64 * 1024;

/// How long a fingerprint keeps the page open.
pub const OPEN_FOR: Millis = 30 * MINUTE;

/// How long a challenge can be answered, once.
pub const CHALLENGE_FOR: Millis = 2 * MINUTE;

/// The header a fingerprint for one request comes in: what the passkey signed, as JSON.
pub const FINGERPRINT: &str = "codescope-fingerprint";

/// The header Tailscale puts on what comes from the internet, over Funnel. It takes one that a
/// stranger sends off first.
const FUNNEL: &str = "tailscale-funnel-request";

/// What stays at the desk while the internet reaches the page: every route under `MEMORY`, and
/// making a bot or removing one.
const MEMORY: &str = "/v1/bots/{bot}/memory";
const BOTS: [&str; 2] = ["/v1/bots", "/v1/bots/{bot}"];

/// The close code of a stream whose page closed, 30 minutes after the fingerprint.
pub const CLOSED: u16 = 4403;

/// The most challenges a phone has open; one more takes the place of its oldest.
const CHALLENGES: usize = 4;

const STREAMS: usize = 32;
const BATCH: usize = 500;
const PING: Duration = Duration::from_secs(30);
/// A browser answers every ping, so one that sent nothing for this long is gone.
const SILENT: Duration = Duration::from_secs(75);

const LIMITS: Limits = Limits {
    connections: 256,
    own: 64,
    headers_within: Duration::from_secs(10),
    answered_within: Duration::from_secs(60),
};

/// The page's one address, `phone.url` in `host.json`, and who reaches it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhoneUrl {
    origin: String,
    host: String,
    /// The same with the port its scheme has anyway, which a proxy may write out.
    host_with_port: String,
    name: String,
    public: bool,
}

impl PhoneUrl {
    /// Reads `https://name[:port]`, with nothing after it but a `/`. A passkey is bound to a
    /// name, so an IP address is refused; plain HTTP only does on `localhost`, for development.
    pub fn parse(text: &str) -> Result<Self> {
        let (scheme, rest, usual) = if let Some(rest) = text.strip_prefix("https://") {
            ("https", rest, 443)
        } else if let Some(rest) = text.strip_prefix("http://") {
            ("http", rest, 80)
        } else {
            bail!("host.json: phone.url {text:?} does not start with https://");
        };
        let rest = rest.strip_suffix('/').unwrap_or(rest);
        let (name, port) = match rest.split_once(':') {
            Some((name, port)) => (name, port.parse::<u16>().ok().filter(|port| *port > 0)),
            None => (rest, Some(usual)),
        };
        let Some(port) = port.filter(|_| is_name(name)) else {
            bail!(
                "host.json: phone.url {text:?} is no address such as \
                 \"https://bots.example.ts.net:8443\": a name in lowercase, with a port or \
                 without, and no path"
            );
        };
        if scheme == "http" && name != "localhost" {
            bail!("host.json: phone.url {text:?} needs https; plain http does for localhost only");
        }
        let host_with_port = format!("{name}:{port}");
        let host = if port == usual { name.to_string() } else { host_with_port.clone() };
        let origin = format!("{scheme}://{host}");
        Ok(PhoneUrl { origin, host, host_with_port, name: name.to_string(), public: false })
    }

    /// As a browser names it in `Origin`.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// The link that pairs a phone with `code`. A browser keeps what is behind the `#` to itself,
    /// so the code reaches no proxy's log.
    pub fn pairing_link(&self, code: &str) -> String {
        format!("{}/#pair={code}", self.origin)
    }

    /// The same address, which the internet reaches when `public`.
    pub fn reached_by_all(self, public: bool) -> Self {
        PhoneUrl { public, ..self }
    }

    /// Whether the internet reaches the page: then a stranger gets nothing at all, no phone
    /// pairs, and the heaviest changes stay at the desk (`docs/bots/phone.md` §6).
    pub fn is_public(&self) -> bool {
        self.public
    }

    fn site(&self) -> Site<'_> {
        Site { origin: &self.origin, name: &self.name }
    }

    fn is_host(&self, host: &str) -> bool {
        host.eq_ignore_ascii_case(&self.host) || host.eq_ignore_ascii_case(&self.host_with_port)
    }
}

/// Whether `text` is a DNS name in lowercase, and not an IP address.
fn is_name(text: &str) -> bool {
    let label = |label: &str| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    text.len() <= 253
        && text.split('.').all(label)
        && text.rsplit('.').next().is_some_and(|last| !last.bytes().all(|b| b.is_ascii_digit()))
}

/// Where `host.json` has the phone page, and the address a phone opens it at; none when it has no
/// `phone`. Refuses anything but loopback: a proxy on the same machine brings TLS.
pub fn address(host: &HostConfig) -> Result<Option<(SocketAddr, PhoneUrl)>> {
    let Some(phone) = &host.phone else {
        return Ok(None);
    };
    let Ok(address) = phone.listen.parse::<SocketAddr>() else {
        bail!(
            "host.json: phone.listen {:?} is no address and port such as \"127.0.0.1:7343\"",
            phone.listen
        );
    };
    if !address.ip().is_loopback() {
        bail!(
            "host.json: phone.listen {address} is not loopback; the phone page is served to a \
             proxy on the same machine, which brings TLS"
        );
    }
    Ok(Some((address, PhoneUrl::parse(&phone.url)?.reached_by_all(phone.public))))
}

/// Writes down where the running host serves the phone page, for `ctl`, which has no other way
/// to know: the bots repo can name another address by now, which takes a restart.
pub fn keep_served(conn: &Connection, url: Option<&PhoneUrl>) -> Result<()> {
    let Some(url) = url else {
        conn.execute("DELETE FROM host_meta WHERE key = 'phone_url'", [])?;
        return Ok(());
    };
    for (key, value) in [("phone_url", url.origin()), (PUBLIC, yes_or_no(url.public))] {
        conn.execute(
            "INSERT INTO host_meta (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = ?2",
            [key, value],
        )?;
    }
    Ok(())
}

/// Where `host_meta` has whether the page was public when it was last served. It stays when the
/// host stops, so the next start can tell that it changed.
const PUBLIC: &str = "phone_public";

fn yes_or_no(public: bool) -> &'static str {
    if public { "yes" } else { "no" }
}

fn meta(conn: &Connection, key: &str) -> Result<Option<String>> {
    let sql = "SELECT value FROM host_meta WHERE key = ?1";
    Ok(conn.query_row(sql, [key], |row| row.get(0)).optional()?)
}

/// Writes down where the page is served from now on, and puts on the host case that the internet
/// reaches it, or no longer does.
fn now_served(conn: &Connection, url: &PhoneUrl, now: Millis) -> Result<()> {
    let was = was_public(conn)?;
    keep_served(conn, Some(url))?;
    if was == url.public {
        return Ok(());
    }
    note_public(conn, url.public, now)
}

/// Notes for a host that starts without a phone page that the internet no longer reaches one.
pub fn none_served(conn: &Connection, now: Millis) -> Result<()> {
    if !was_public(conn)? {
        return Ok(());
    }
    conn.execute("DELETE FROM host_meta WHERE key = ?1", [PUBLIC])?;
    note_public(conn, false, now)
}

fn was_public(conn: &Connection) -> Result<bool> {
    Ok(meta(conn, PUBLIC)?.is_some_and(|value| value == yes_or_no(true)))
}

fn note_public(conn: &Connection, public: bool, now: Millis) -> Result<()> {
    let (kind, title, body) = if public {
        (
            "phone.public",
            "The phone page is public",
            "host.json sets phone.public, so the host answers requests from the internet. Whoever \
             has no paired phone gets an empty answer. No phone can be paired, and irreversible \
             approvals, memory and files stay at the desk.",
        )
    } else {
        (
            "phone.private",
            "The phone page is no longer public",
            "host.json no longer sets phone.public, or has no phone page.",
        )
    };
    let event = Event {
        id: format!("phone/{kind}/{now}"),
        connector: String::new(),
        kind: kind.into(),
        subject: "host:phone".into(),
        actor: None,
        to: None,
        occurred_at: rfc3339(now),
        title: title.into(),
        body: body.into(),
        data: json!({}),
    };
    router::record_on_host_case(conn, &event, now)?;
    Ok(())
}

/// Where the host serves the phone page, as [`keep_served`] wrote it.
pub fn served(conn: &Connection) -> Result<Option<PhoneUrl>> {
    let Some(url) = meta(conn, "phone_url")? else { return Ok(None) };
    Ok(Some(PhoneUrl::parse(&url)?.reached_by_all(was_public(conn)?)))
}

/// What a phone was asked to sign.
struct Challenge {
    bytes: [u8; 32],
    asked_for: For,
    until: Millis,
}

/// What a signature is good for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum For {
    /// Opening the page.
    Opening,
    /// The one request with this method, path and body.
    Change([u8; 32]),
}

impl For {
    fn change(method: &str, path: &str, body: &[u8]) -> Self {
        let mut hash = Sha256::new();
        for part in [method.as_bytes(), path.as_bytes(), body] {
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part);
        }
        For::Change(hash.finalize().into())
    }
}

/// What the address needs: the host's state and the one name it answers to.
#[derive(Clone)]
pub struct Phones {
    state: AppState,
    url: Arc<PhoneUrl>,
    streams: Arc<Semaphore>,
    /// The challenges not answered yet, by phone, oldest first. A restart forgets them, and the
    /// page asks for another.
    challenges: Arc<Mutex<HashMap<String, Vec<Challenge>>>>,
    /// The sessions there were when the first request came, by hash. No phone pairs while the
    /// page is public, so any other is a stranger's, who is told so without a look at the disk.
    sessions: Arc<OnceCell<HashSet<String>>>,
    push: Push,
}

impl Phones {
    /// The page of the host `state` is of, at `url`.
    pub fn new(state: AppState, url: PhoneUrl) -> Result<Self> {
        Ok(Phones {
            push: Push::new(state.clone())?,
            state,
            url: Arc::new(url),
            streams: Arc::new(Semaphore::new(STREAMS)),
            challenges: Arc::default(),
            sessions: Arc::default(),
        })
    }

    /// The channel of the owner's reach that these phones are.
    pub fn push(&self) -> Push {
        self.push.clone()
    }

    fn challenge(&self, phone: &str, asked_for: For) -> Result<[u8; 32]> {
        let now = self.state.now();
        let mut bytes = [0; 32];
        bytes.copy_from_slice(&devices::random_bytes(32)?);
        let mut all = self.challenges.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|_, open| {
            open.retain(|challenge| now < challenge.until);
            !open.is_empty()
        });
        let open = all.entry(phone.to_string()).or_default();
        if open.len() >= CHALLENGES {
            open.remove(0);
        }
        open.push(Challenge { bytes, asked_for, until: now + CHALLENGE_FOR });
        Ok(bytes)
    }

    /// Takes the challenge `signed` answers, so it is good once, whatever comes of it.
    fn take(&self, phone: &str, signed: &Signed, asked_for: For) -> Option<[u8; 32]> {
        let bytes = passkey::challenge_of(signed)?;
        let mut all = self.challenges.lock().unwrap_or_else(PoisonError::into_inner);
        let open = all.get_mut(phone)?;
        let at = open.iter().position(|challenge| challenge.bytes[..] == bytes[..])?;
        let found = open.remove(at);
        let good = self.state.now() < found.until && found.asked_for == asked_for;
        good.then_some(found.bytes)
    }

    /// Checks that phone `id` signed for `asked_for`, and opens the page when that is what it
    /// was for. The reason it does not do goes to the log; the page asks again.
    async fn fingerprint(
        &self,
        id: &str,
        signed: Signed,
        asked_for: For,
    ) -> Result<Option<Millis>, Failure> {
        let (challenge, url) = (self.take(id, &signed, asked_for), self.url.clone());
        let (id, now) = (id.to_string(), self.state.now());
        let checked = self
            .state
            .db
            .write(move |tx| {
                let Some(Lock { passkey: Some(passkey), .. }) = devices::lock(tx, &id)? else {
                    return Ok(Err("this phone has no passkey"));
                };
                let checked = challenge
                    .ok_or("it answers no challenge that is open for this")
                    .and_then(|bytes| passkey::check(&signed, &passkey, &bytes, url.site()));
                let count = match checked {
                    Ok(count) => count,
                    Err(why) => {
                        let what = json!({ "device": id, "why": why });
                        store::log(tx, now, "phone.refused", what)?;
                        return Ok(Err(why));
                    }
                };
                devices::count_passkey(tx, &id, count)?;
                let until = (asked_for == For::Opening).then_some(now + OPEN_FOR);
                if let Some(until) = until {
                    devices::open_phone(tx, &id, until, now)?;
                }
                Ok(Ok(until))
            })
            .await?;
        checked.map_err(|why| {
            eprintln!("codescope-bots: a fingerprint was refused: {why}");
            Failure::fingerprint()
        })
    }

    /// The answer for a request that gets none, if it is one: from the internet while the page is
    /// for the owner's own network, or without the session of a paired phone while it is public.
    /// A session that cannot be looked up is a 503: after a 404 a phone takes itself for signed
    /// out, and drops what was being typed.
    async fn nothing_for(&self, parts: &mut Parts) -> Option<Response> {
        if !self.url.public {
            return parts.headers.contains_key(FUNNEL).then(|| nothing(StatusCode::NOT_FOUND));
        }
        let Some(session) = session(&parts.headers) else {
            return Some(nothing(StatusCode::NOT_FOUND));
        };
        let read = || self.state.db.read(devices::phone_sessions);
        match self.sessions.get_or_try_init(read).await {
            Ok(known) if known.contains(&devices::session_hash(&session)) => {}
            Ok(_) => return Some(nothing(StatusCode::NOT_FOUND)),
            Err(error) => {
                eprintln!("codescope-bots: reading the phones' sessions: {error:#}");
                return Some(nothing(StatusCode::SERVICE_UNAVAILABLE));
            }
        }
        // It can be signed out since.
        match Session::from_request_parts(parts, self).await {
            Ok(_) => None,
            Err(failure) if failure.is(StatusCode::UNAUTHORIZED) => {
                Some(nothing(StatusCode::NOT_FOUND))
            }
            Err(_) => Some(nothing(StatusCode::SERVICE_UNAVAILABLE)),
        }
    }

    /// Why a request is not for this page: another name, as a page of a stranger's has that
    /// points its own name here, or a change another page asks for.
    fn stray(&self, request: &Request) -> Option<Failure> {
        let headers = request.headers();
        let named = only(headers, header::HOST).is_some_and(|host| self.url.is_host(host))
            && request.uri().authority().is_none_or(|a| self.url.is_host(a.as_str()));
        if !named {
            return Some(Failure::new(
                StatusCode::MISDIRECTED_REQUEST,
                "wrong_host",
                "The host does not answer to that name.",
            ));
        }
        let changes = !matches!(*request.method(), Method::GET | Method::HEAD);
        // A browser lets any page open a WebSocket anywhere, so that needs our own origin too.
        let guarded = changes || headers.contains_key(header::UPGRADE);
        if guarded && only(headers, header::ORIGIN) != Some(self.url.origin()) {
            return Some(Failure::new(
                StatusCode::FORBIDDEN,
                "wrong_origin",
                "Only the phone page itself can ask that.",
            ));
        }
        None
    }
}

/// An answer that says nothing, not even whose it is.
fn nothing(status: StatusCode) -> Response {
    status.into_response()
}

/// The value of a header that is there once.
fn only(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    value.to_str().ok()
}

/// Every route a phone reaches: its own, and those of the API marked for it. Any other is 404,
/// whatever the API has.
pub fn router(phones: Phones) -> Router {
    let mut cockpit = Router::new();
    for (path, how, on_phone) in api::routes() {
        let of_bots = on_phone == OnPhone::Fingerprint && BOTS.contains(&path);
        let at_desk = phones.url.public && (of_bots || path.starts_with(MEMORY));
        if on_phone != OnPhone::Never && !at_desk {
            let gate = middleware::from_fn_with_state((phones.clone(), on_phone), gate);
            cockpit = cockpit.route(path, how.layer(gate));
        }
    }
    let mut own = Router::new();
    if !phones.url.public {
        own = own.route("/v1/phone/pair", post(pair));
    }
    let own = own
        .route("/v1/phone", get(me))
        .route("/v1/phone/challenge", post(challenge))
        .route("/v1/phone/unlock", post(unlock))
        .route("/v1/phone/lock", post(lock))
        .route("/v1/phone/sign-out", post(sign_out))
        .route("/v1/phone/push", get(push_standing).post(push_on).delete(push_off))
        .route("/v1/phone/push/test", post(push_test))
        .route("/v1/phone/stream", get(stream));
    let served = own
        .with_state(phones.clone())
        .merge(cockpit.with_state(phones.state.clone()))
        .merge(page::router())
        .method_not_allowed_fallback(|| async {
            Failure::new(
                StatusCode::METHOD_NOT_ALLOWED,
                "method_not_allowed",
                "That path does not take this method.",
            )
        })
        .fallback(|| async { Failure::not_found("that path") })
        .layer(DefaultBodyLimit::max(MAX_BODY));
    // Around the whole of it: a router puts `allow` on the answer for a path it has, also on one
    // of a layer of its own, and that tells a stranger which paths there are.
    Router::new()
        .fallback_service(served)
        .layer(middleware::from_fn_with_state(phones, guard))
}

/// Lets a request through to the API's own handler, as the phone it is from: when the page is
/// open, and with a fingerprint where the route takes one. One that brings a fingerprint has it
/// checked, whatever the route takes, and the handler is told.
async fn gate(
    State((phones, on_phone)): State<(Phones, OnPhone)>,
    request: Request,
    next: Next,
) -> Result<Response, Failure> {
    let (mut parts, body) = request.into_parts();
    let Open(mut phone) = Open::from_request_parts(&mut parts, &phones).await?;
    let mut body = body;
    if parts.headers.contains_key(FINGERPRINT) {
        let name = header::HeaderName::from_static(FINGERPRINT);
        let signed: Signed = only(&parts.headers, name)
            .and_then(|text| serde_json::from_str(text).ok())
            .ok_or_else(Failure::fingerprint)?;
        let Ok(bytes) = axum::body::to_bytes(body, MAX_BODY).await else {
            return Err(Failure::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "too_large",
                "That is more than the phone page takes.",
            ));
        };
        let path = parts.uri.path_and_query().map_or("", |path| path.as_str());
        let asked_for = For::change(parts.method.as_str(), path, &bytes);
        phones.fingerprint(&phone.id, signed, asked_for).await?;
        phone.fingerprint = true;
        body = bytes.into();
    } else if on_phone == OnPhone::Fingerprint {
        return Err(Failure::fingerprint());
    }
    parts.extensions.insert(phone);
    Ok(next.run(Request::from_parts(parts, body)).await)
}

async fn guard(State(phones): State<Phones>, request: Request, next: Next) -> Response {
    let (mut parts, body) = request.into_parts();
    if let Some(nothing) = phones.nothing_for(&mut parts).await {
        return nothing;
    }
    if phones.url.public
        && let Some(place) = parts.extensions.get::<Place>()
    {
        place.own();
    }
    let request = Request::from_parts(parts, body);
    let mut response = match phones.stray(&request) {
        Some(failure) => failure.into_response(),
        None => next.run(request).await,
    };
    for (name, value) in [
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
    ] {
        response.headers_mut().insert(name, HeaderValue::from_static(value));
    }
    // The page's own files bring theirs.
    let nothing = HeaderValue::from_static("default-src 'none'; frame-ancestors 'none'");
    response.headers_mut().entry(header::CONTENT_SECURITY_POLICY).or_insert(nothing);
    response
}

/// Serves the phone page's address on `address` until the host stops.
pub async fn listen(address: SocketAddr, phones: Phones) {
    let state = phones.state.clone();
    let off = Off { kind: "phone.off", lost: "the phone page is not served" };
    let Some(bound) = listener::bind(address, &state, off).await else {
        return;
    };
    // Only now is a link to it worth making.
    let (served, now) = (phones.url.clone(), state.now());
    if let Err(error) = state.db.write(move |tx| now_served(tx, &served, now)).await {
        eprintln!("codescope-bots: keeping where the phone page is: {error:#}");
        if phones.url.public {
            eprintln!("codescope-bots: so the phone page is not served, as it would be public");
            return;
        }
    }
    state.set_phone((*phones.url).clone());
    let (url, public) = (phones.url.origin().to_string(), phones.url.public);
    let to = if public { ", to the internet" } else { "" };
    eprintln!("codescope-bots: the phone page is served on http://{address}, as {url}{to}");
    let on = json!({ "address": address, "url": url, "public": public });
    listener::note(&state, "phone.on", on).await;
    let stopping = state.stopping();
    listener::serve(bound, router(phones), LIMITS, stopping).await;
}

/// The session a request's cookies hold, if they hold one.
fn session(headers: &HeaderMap) -> Option<String> {
    let mut found = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .filter(|(name, _)| *name == COOKIE)
        .map(|(_, value)| value.to_string());
    let session = found.next()?;
    found.next().is_none().then_some(session)
}

fn cookie(session: &str, age: u32) -> String {
    format!("{COOKIE}={session}; Path=/; Max-Age={age}; Secure; HttpOnly; SameSite=Strict")
}

/// A paired phone, by the session in its cookie, and its lock.
struct Session(Device, Lock);

/// A paired phone whose page is open.
struct Open(Device);

impl FromRequestParts<Phones> for Open {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, phones: &Phones) -> Result<Self, Failure> {
        let Session(device, lock) = Session::from_request_parts(parts, phones).await?;
        if !lock.is_open(phones.state.now()) {
            return Err(Failure::new(
                StatusCode::FORBIDDEN,
                "closed",
                "Open the page with your fingerprint or screen lock.",
            ));
        }
        Ok(Open(device))
    }
}

impl FromRequestParts<Phones> for Session {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, phones: &Phones) -> Result<Self, Failure> {
        let unpaired = || {
            Failure::new(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "This phone is not paired with the host.",
            )
        };
        let session = session(&parts.headers).ok_or_else(unpaired)?;
        let state = &phones.state;
        let (device, lock) = state
            .db
            .read(move |conn| {
                let device = devices::by_session(conn, &session)?;
                let lock = match &device {
                    Some(device) => devices::lock(conn, &device.id)?,
                    None => None,
                };
                Ok(device.map(|device| (device, lock)))
            })
            .await?
            .ok_or_else(unpaired)?;
        let Some(lock) = lock.filter(|_| !device.revoked) else {
            return Err(Failure::new(
                StatusCode::UNAUTHORIZED,
                "revoked",
                "The host signed this phone out. Pair it again.",
            ));
        };
        let now = state.now();
        if device.last_used_at.is_none_or(|at| now - at >= MINUTE) {
            let id = device.id.clone();
            state.db.write(move |tx| devices::touch(tx, &id, now)).await?;
        }
        Ok(Session(device, lock))
    }
}

/// Whose page it is, which phone asks, and until when it is open.
#[derive(Serialize)]
struct Me {
    host: String,
    device: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    open_until: Option<String>,
    /// Whether the internet reaches the page, so some things stay at the desk.
    public: bool,
}

async fn me(Session(device, lock): Session, State(phones): State<Phones>) -> Json<Me> {
    let now = phones.state.now();
    Json(Me {
        host: phones.state.repo().host.name.clone(),
        device: device.id,
        name: device.name,
        open_until: lock.open_until.filter(|until| now < *until).map(rfc3339),
        public: phones.url.public,
    })
}

/// What a fingerprint is asked for: opening the page, or the one request `change` is.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChallengeRequest {
    #[serde(default)]
    change: Option<Change>,
}

/// A request as the page is about to send it, to the byte.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    method: String,
    path: String,
    #[serde(default)]
    body: String,
}

async fn challenge(
    Session(device, lock): Session,
    State(phones): State<Phones>,
    Body(request): Body<ChallengeRequest>,
) -> Result<Json<Value>, Failure> {
    let Some(passkey) = lock.passkey else {
        return Err(Failure::new(
            StatusCode::FORBIDDEN,
            "no_passkey",
            "This phone was paired without a passkey. Pair it again.",
        ));
    };
    let asked_for = match request.change {
        Some(Change { method, path, body }) => For::change(&method, &path, body.as_bytes()),
        None => For::Opening,
    };
    let bytes = phones.challenge(&device.id, asked_for)?;
    Ok(Json(json!({ "challenge": passkey::encode(&bytes), "passkey": passkey.id })))
}

async fn unlock(
    Session(device, _): Session,
    State(phones): State<Phones>,
    Body(signed): Body<Signed>,
) -> Result<Json<Value>, Failure> {
    let until = phones.fingerprint(&device.id, signed, For::Opening).await?;
    Ok(Json(json!({ "open_until": until.map(rfc3339) })))
}

/// What a phone pairs with: the code of its link, and the passkey it made over that code.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PairPhone {
    code: String,
    #[serde(default)]
    device: String,
    #[serde(default)]
    platform: String,
    passkey: Made,
}

/// What a passkey signs while it is made. The code is what vouches for the phone, so that is
/// what its passkey is bound to.
fn pairing_challenge(code: &str) -> Vec<u8> {
    format!("codescope-bots pair {}", pairing_code(code).unwrap_or_default()).into_bytes()
}

async fn pair(
    State(phones): State<Phones>,
    headers: HeaderMap,
    Body(request): Body<PairPhone>,
) -> Result<Response, Failure> {
    // Before the code is looked at: a browser that cannot make a passkey does not use it up, and
    // whether a code is right stays unsaid.
    let over = pairing_challenge(&request.code);
    let passkey = passkey::register(&request.passkey, &over, phones.url.site())
        .map_err(|why| Failure::bad(format!("That passkey does not do: {why}.")))?;
    let request = PairRequest {
        code: request.code,
        device: request.device,
        platform: request.platform,
        app_version: String::new(),
    };
    let state = &phones.state;
    let (now, host) = (state.now(), state.repo().host.name.clone());
    let before = session(&headers);
    let paired = state
        .db
        .write(move |tx| {
            let Some(paired) = devices::redeem_phone(tx, &request, &host, now)? else {
                return Ok(None);
            };
            // The new session takes the place of the one this browser had, which nobody holds
            // from here on.
            let before = match before {
                Some(session) => devices::by_session(tx, &session)?,
                None => None,
            };
            if let Some(before) = before {
                devices::revoke(tx, &before.id, now)?;
            }
            devices::keep_passkey(tx, &paired.device_id, &passkey)?;
            // Making the passkey took the fingerprint just now.
            devices::open_phone(tx, &paired.device_id, now + OPEN_FOR, now)?;
            Ok(Some(paired))
        })
        .await?;
    let Some(paired) = paired else {
        return Err(Failure::new(
            StatusCode::FORBIDDEN,
            "pair_refused",
            "That link is wrong, used or expired. Make a new one in CodeScope.",
        ));
    };
    let name = json!({ "host": paired.host_name, "device": paired.device_id });
    Ok(([(header::SET_COOKIE, cookie(&paired.token, COOKIE_AGE))], Json(name)).into_response())
}

/// Closes the page before its half hour is over.
async fn lock(
    Session(device, _): Session,
    State(phones): State<Phones>,
) -> Result<StatusCode, Failure> {
    let now = phones.state.now();
    phones.state.db.write(move |tx| devices::close_phone(tx, &device.id, now)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn sign_out(
    Session(device, _): Session,
    State(phones): State<Phones>,
) -> Result<Response, Failure> {
    let now = phones.state.now();
    phones.state.db.write(move |tx| devices::revoke(tx, &device.id, now)).await?;
    Ok((StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie("", 0))]).into_response())
}

/// How this phone's notifications are, and the key its browser subscribes under.
async fn push_standing(
    Open(device): Open,
    State(phones): State<Phones>,
) -> Result<Json<Standing>, Failure> {
    let repo = phones.state.repo();
    let read = move |tx: &Connection| push::standing(tx, &repo, &device.id);
    Ok(Json(phones.state.db.write(move |tx| read(tx)).await?))
}

async fn push_on(
    Open(device): Open,
    State(phones): State<Phones>,
    Body(subscription): Body<Subscription>,
) -> Result<StatusCode, Failure> {
    let line = subscription.check(&device.id).map_err(Failure::bad)?;
    phones.push.keep(line).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn push_off(
    Open(device): Open,
    State(phones): State<Phones>,
) -> Result<StatusCode, Failure> {
    let now = phones.state.now();
    phones.state.db.write(move |tx| push::drop_line(tx, &device.id, now)).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Sends this phone a notification at once, so its owner sees that it works, or why not.
async fn push_test(
    Open(device): Open,
    State(phones): State<Phones>,
) -> Result<StatusCode, Failure> {
    phones
        .push
        .test(&device.id)
        .await?
        .map_err(|why| Failure::new(StatusCode::BAD_GATEWAY, "push_failed", why))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn stream(
    Open(device): Open,
    State(phones): State<Phones>,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Result<Response, Failure> {
    let upgrade = upgrade.map_err(|rejection| Failure::bad(rejection.body_text()))?;
    let Ok(place) = phones.streams.clone().try_acquire_owned() else {
        return Err(Failure::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "busy",
            "Too many phone pages are open; close one.",
        ));
    };
    let state = phones.state.clone();
    Ok(upgrade
        .max_message_size(4096)
        .on_upgrade(move |socket| run(socket, state, device, place)))
}

async fn run(mut socket: WebSocket, state: AppState, phone: Device, _place: OwnedSemaphorePermit) {
    let _open = state.stream_opened();
    let closing = match pump(&mut socket, &state, &phone.id).await {
        Ok(closing) => closing,
        Err(error) => {
            eprintln!("codescope-bots: the phone stream of {}: {error:#}", phone.id);
            Some((1011, "the host failed"))
        }
    };
    if let Some((code, reason)) = closing {
        let frame = CloseFrame { code, reason: reason.into() };
        let _ = socket.send(Message::Close(Some(frame))).await;
    }
}

/// What changed, by name alone: the page reads it again over the routes it may read.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
struct Touched {
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    cases: BTreeSet<String>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    asks: BTreeSet<String>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    bots: BTreeSet<String>,
    /// Whether the plan's usage or a connector changed, which the page shows of the host.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    host: bool,
}

impl Touched {
    /// The cases, asks and bots `entries` of the log name. Nothing else of an entry gets out.
    fn by(conn: &Connection, entries: &[LogEntry]) -> Result<Self> {
        let mut touched = Touched::default();
        let named = |data: &Value, field: &str, prefix: &str| {
            let name = data[field].as_str()?;
            parse_ref(prefix, name).map(|_| name.to_string())
        };
        for LogEntry { kind, data, .. } in entries {
            touched.host |= kind.starts_with("usage.") || kind.starts_with("connector.");
            touched.cases.extend(named(data, "case", "c"));
            touched.asks.extend(named(data, "ask", "a"));
            let bot = data["bot"].as_str().filter(|b| *b == config::HOST || config::is_bot_id(b));
            touched.bots.extend(bot.map(str::to_string));
            // A proposal that was checked, or is no longer good, changes the ask it is on.
            if let Some(proposal) = data["proposal"].as_str().and_then(|p| parse_ref("p", p)) {
                let sql = "SELECT ask_id FROM proposals WHERE id = ?1";
                touched.asks.extend(store::optional_i64(conn, sql, [proposal])?.map(ask_ref));
            }
        }
        Ok(touched)
    }

    fn is_empty(&self) -> bool {
        self.cases.is_empty() && self.asks.is_empty() && self.bots.is_empty() && !self.host
    }
}

type Closing = Option<(u16, &'static str)>;

const SIGNED_OUT: Closing = Some((REVOKED, "the host signed this phone out"));
const PAGE_CLOSED: Closing = Some((CLOSED, "the page closed"));
const STOPPING: Closing = Some((1001, "the host is stopping"));

async fn pump(socket: &mut WebSocket, state: &AppState, phone: &str) -> Result<Closing> {
    let mut changes = state.db.changes();
    changes.borrow_and_update();
    let mut stopping = state.stopping();
    // The cursor first: a sign-out after it is in the log the loop reads.
    let mut cursor = state.db.read(store::last_seq).await?;
    let mut until = match open_until(state, phone).await? {
        Ok(until) => until,
        Err(closing) => return Ok(closing),
    };
    // What changed before this is in what the page reads once it has this.
    if !send(socket, &json!({ "ready": true })).await {
        return Ok(None);
    }
    let mut heard = Instant::now();
    let mut ping = tokio::time::interval(PING);
    ping.tick().await;
    loop {
        changes.borrow_and_update();
        let (from, id) = (cursor, phone.to_string());
        let (last, full, revoked, closed, touched) = state
            .db
            .read(move |conn| {
                let entries = store::log_after(conn, from, BATCH)?;
                let says = |kind: &str| {
                    entries.iter().any(|e| e.kind == kind && e.data["device"] == id.as_str())
                };
                let (revoked, closed) = (says("device.revoked"), says("phone.closed"));
                let last = entries.last().map_or(from, |e| e.seq);
                let full = entries.len() == BATCH;
                Ok((last, full, revoked, closed, Touched::by(conn, &entries)?))
            })
            .await?;
        cursor = last;
        if revoked {
            return Ok(SIGNED_OUT);
        }
        // By the host's clock, as for a request: a timer stands still while the machine sleeps.
        // The page may also have been opened again for longer.
        if closed || state.now() >= until {
            until = match open_until(state, phone).await? {
                Ok(until) => until,
                Err(closing) => return Ok(closing),
            };
        }
        if !touched.is_empty() && !send(socket, &touched).await {
            return Ok(None);
        }
        if full {
            continue;
        }
        let left = Duration::from_millis(u64::try_from(until - state.now()).unwrap_or_default());
        tokio::select! {
            changed = changes.changed() => {
                if changed.is_err() {
                    return Ok(STOPPING);
                }
            }
            () = async { let _ = stopping.wait_for(|stop| *stop).await; } => return Ok(STOPPING),
            _ = tokio::time::sleep(left) => {}
            _ = ping.tick() => {
                let gone = heard.elapsed() > SILENT;
                if gone || socket.send(Message::Ping(Default::default())).await.is_err() {
                    return Ok(None);
                }
            }
            incoming = socket.recv() => {
                if matches!(incoming, None | Some(Err(_)) | Some(Ok(Message::Close(_)))) {
                    return Ok(None);
                }
                heard = Instant::now();
            }
        }
    }
}

/// Until when the page on `phone` is open, or how its stream closes.
async fn open_until(state: &AppState, phone: &str) -> Result<Result<Millis, Closing>> {
    let (id, now) = (phone.to_string(), state.now());
    let Some(lock) = state.db.read(move |conn| devices::lock(conn, &id)).await? else {
        return Ok(Err(SIGNED_OUT));
    };
    Ok(lock.open_until.filter(|until| now < *until).ok_or(PAGE_CLOSED))
}

async fn send(socket: &mut WebSocket, what: &impl Serialize) -> bool {
    match serde_json::to_string(what) {
        Ok(text) => socket.send(Message::Text(text.into())).await.is_ok(),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests;
