//! The phone page's address: a list of routes of its own, behind a TLS proxy on the same machine,
//! for phones paired with a code of their own. See `docs/bots/phone.md` §2 and §3.

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::Arc;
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
use codescope_bots_proto::api::PairRequest;
use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::api::{AppState, Body, Failure};
use crate::config::{self, HostConfig};
use crate::devices::{self, Device};
use crate::listener::{self, Limits, Off};
use crate::store::{self, LogEntry, ask_ref, parse_ref};
use crate::stream::REVOKED;
use crate::time::MINUTE;

/// The cookie a phone's session is in. With this prefix a browser takes it only over TLS, for
/// this name alone, and from no page but ours.
pub const COOKIE: &str = "__Host-codescope-bots";

/// How long a browser keeps the session, in seconds: the 400 days it keeps any cookie at most.
const COOKIE_AGE: u32 = 400 * 24 * 60 * 60;

/// The largest body the address takes, in bytes.
pub const MAX_BODY: usize = 64 * 1024;

const STREAMS: usize = 32;
const BATCH: usize = 500;
const PING: Duration = Duration::from_secs(30);
/// A browser answers every ping, so one that sent nothing for this long is gone.
const SILENT: Duration = Duration::from_secs(75);

const LIMITS: Limits = Limits {
    connections: 256,
    headers_within: Duration::from_secs(10),
    answered_within: Duration::from_secs(60),
};

/// The page's one address, `phone.url` in `host.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhoneUrl {
    origin: String,
    host: String,
    /// The same with the port its scheme has anyway, which a proxy may write out.
    host_with_port: String,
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
        Ok(PhoneUrl { origin: format!("{scheme}://{host}"), host, host_with_port })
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
    if phone.public {
        bail!("host.json: phone.public: this host does not serve the phone page in public yet");
    }
    Ok(Some((address, PhoneUrl::parse(&phone.url)?)))
}

/// Writes down where the running host serves the phone page, for `ctl`, which has no other way
/// to know: the bots repo can name another address by now, which takes a restart.
pub fn keep_served(conn: &Connection, url: Option<&PhoneUrl>) -> Result<()> {
    match url {
        Some(url) => conn.execute(
            "INSERT INTO host_meta (key, value) VALUES ('phone_url', ?1)
             ON CONFLICT (key) DO UPDATE SET value = ?1",
            [url.origin()],
        )?,
        None => conn.execute("DELETE FROM host_meta WHERE key = 'phone_url'", [])?,
    };
    Ok(())
}

/// Where the host serves the phone page, as [`keep_served`] wrote it.
pub fn served(conn: &Connection) -> Result<Option<PhoneUrl>> {
    let url: Option<String> = conn
        .query_row("SELECT value FROM host_meta WHERE key = 'phone_url'", [], |row| row.get(0))
        .optional()?;
    url.map(|url| PhoneUrl::parse(&url)).transpose()
}

/// What the address needs: the host's state and the one name it answers to.
#[derive(Clone)]
pub struct Phones {
    state: AppState,
    url: Arc<PhoneUrl>,
    streams: Arc<Semaphore>,
}

impl Phones {
    /// The page of the host `state` is of, at `url`.
    pub fn new(state: AppState, url: PhoneUrl) -> Self {
        Phones { state, url: Arc::new(url), streams: Arc::new(Semaphore::new(STREAMS)) }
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

/// The value of a header that is there once.
fn only(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    value.to_str().ok()
}

/// Every route a phone reaches. One that is not here is 404, whatever the API has.
pub fn router(phones: Phones) -> Router {
    Router::new()
        .route("/v1/phone", get(me))
        .route("/v1/phone/pair", post(pair))
        .route("/v1/phone/sign-out", post(sign_out))
        .route("/v1/phone/stream", get(stream))
        .method_not_allowed_fallback(|| async {
            Failure::new(
                StatusCode::METHOD_NOT_ALLOWED,
                "method_not_allowed",
                "That path does not take this method.",
            )
        })
        .fallback(|| async { Failure::not_found("that path") })
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .layer(middleware::from_fn_with_state(phones.clone(), guard))
        .with_state(phones)
}

async fn guard(State(phones): State<Phones>, request: Request, next: Next) -> Response {
    let mut response = match phones.stray(&request) {
        Some(failure) => failure.into_response(),
        None => next.run(request).await,
    };
    for (name, value) in [
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::CONTENT_SECURITY_POLICY, "default-src 'none'; frame-ancestors 'none'"),
    ] {
        response.headers_mut().insert(name, HeaderValue::from_static(value));
    }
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
    let served = phones.url.clone();
    if let Err(error) = state.db.write(move |tx| keep_served(tx, Some(&served))).await {
        eprintln!("codescope-bots: keeping where the phone page is: {error:#}");
    }
    state.set_phone((*phones.url).clone());
    let url = phones.url.origin().to_string();
    eprintln!("codescope-bots: the phone page is served on http://{address}, as {url}");
    listener::note(&state, "phone.on", json!({ "address": address, "url": url })).await;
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

/// A paired phone, by the session in its cookie.
struct Session(Device);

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
        let device = state
            .db
            .read(move |conn| devices::by_session(conn, &session))
            .await?
            .ok_or_else(unpaired)?;
        if device.revoked {
            return Err(Failure::new(
                StatusCode::UNAUTHORIZED,
                "revoked",
                "The host signed this phone out. Pair it again.",
            ));
        }
        let now = state.now();
        if device.last_used_at.is_none_or(|at| now - at >= MINUTE) {
            let id = device.id.clone();
            state.db.write(move |tx| devices::touch(tx, &id, now)).await?;
        }
        Ok(Session(device))
    }
}

/// Whose page it is, and which phone asks.
#[derive(Serialize)]
struct Me {
    host: String,
    device: String,
    name: String,
}

async fn me(Session(device): Session, State(phones): State<Phones>) -> Json<Me> {
    Json(Me {
        host: phones.state.repo().host.name.clone(),
        device: device.id,
        name: device.name,
    })
}

async fn pair(
    State(phones): State<Phones>,
    headers: HeaderMap,
    Body(request): Body<PairRequest>,
) -> Result<Response, Failure> {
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

async fn sign_out(
    Session(device): Session,
    State(phones): State<Phones>,
) -> Result<Response, Failure> {
    let now = phones.state.now();
    phones.state.db.write(move |tx| devices::revoke(tx, &device.id, now)).await?;
    Ok((StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie("", 0))]).into_response())
}

async fn stream(
    Session(device): Session,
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
}

impl Touched {
    /// The cases, asks and bots `entries` of the log name. Nothing else of an entry gets out.
    fn by(conn: &Connection, entries: &[LogEntry]) -> Result<Self> {
        let mut touched = Touched::default();
        let named = |data: &Value, field: &str, prefix: &str| {
            let name = data[field].as_str()?;
            parse_ref(prefix, name).map(|_| name.to_string())
        };
        for LogEntry { data, .. } in entries {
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
        self.cases.is_empty() && self.asks.is_empty() && self.bots.is_empty()
    }
}

type Closing = Option<(u16, &'static str)>;

const SIGNED_OUT: Closing = Some((REVOKED, "the host signed this phone out"));
const STOPPING: Closing = Some((1001, "the host is stopping"));

async fn pump(socket: &mut WebSocket, state: &AppState, phone: &str) -> Result<Closing> {
    let mut changes = state.db.changes();
    changes.borrow_and_update();
    let mut stopping = state.stopping();
    let id = phone.to_string();
    let (mut cursor, revoked) = state
        .db
        .read(move |conn| {
            // The cursor first: a sign-out after it is in the log the loop reads.
            let last = store::last_seq(conn)?;
            let revoked = store::optional_i64(
                conn,
                "SELECT 1 FROM devices WHERE id = ?1 AND revoked_at IS NOT NULL",
                [&id],
            )?;
            Ok((last, revoked.is_some()))
        })
        .await?;
    if revoked {
        return Ok(SIGNED_OUT);
    }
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
        let (last, full, revoked, touched) = state
            .db
            .read(move |conn| {
                let entries = store::log_after(conn, from, BATCH)?;
                let revoked = entries
                    .iter()
                    .any(|e| e.kind == "device.revoked" && e.data["device"] == id.as_str());
                let last = entries.last().map_or(from, |e| e.seq);
                Ok((last, entries.len() == BATCH, revoked, Touched::by(conn, &entries)?))
            })
            .await?;
        cursor = last;
        if revoked {
            return Ok(SIGNED_OUT);
        }
        if !touched.is_empty() && !send(socket, &touched).await {
            return Ok(None);
        }
        if full {
            continue;
        }
        tokio::select! {
            changed = changes.changed() => {
                if changed.is_err() {
                    return Ok(STOPPING);
                }
            }
            () = async { let _ = stopping.wait_for(|stop| *stop).await; } => return Ok(STOPPING),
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

async fn send(socket: &mut WebSocket, what: &impl Serialize) -> bool {
    match serde_json::to_string(what) {
        Ok(text) => socket.send(Message::Text(text.into())).await.is_ok(),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests;
