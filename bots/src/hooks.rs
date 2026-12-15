//! `POST /hooks/{name}`: what a connector's service posts to the host, checked against its
//! token or signature. See `docs/bots/connectors.md` §5 and §6.

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};
use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use hmac::{Hmac, Mac};
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use rusqlite::{Connection, params};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::api::{AppState, Failure, Segment};
use crate::config::{HostConfig, Repo};
use crate::connectors::{Auth, Connector, Part};
use crate::router::{self, Routed};
use crate::reads::clip;
use crate::{freescout, kuma, store};
use crate::time::{DAY, Millis};
use crate::webhook::{self, Draft, Once};

/// The largest body a hook takes, in bytes; a FreeScout's takes as much as its API answers with.
pub const MAX_BODY: usize = 1024 * 1024;

const RETRY: Duration = Duration::from_secs(60);

const EVENT_SHOWN: usize = 100;

/// What the hooks need: the host's state and its secret store.
#[derive(Clone)]
pub struct Hooks {
    /// The host's state.
    pub state: AppState,
    /// The folder of named secrets, one file each.
    pub secrets: PathBuf,
}

/// The hooks' route, to merge into the API or to serve on its own.
pub fn router(hooks: Hooks) -> Router {
    Router::new()
        .route("/hooks/{name}", post(receive))
        .with_state(hooks)
}

/// Where `host.json` has the hooks listen besides the API's own port: a private address and a
/// port, or none. Refuses an address that is not private.
pub fn address(host: &HostConfig) -> Result<Option<SocketAddr>> {
    let Some(hooks) = &host.hooks else {
        return Ok(None);
    };
    let Ok(address) = hooks.listen.parse::<SocketAddr>() else {
        bail!(
            "host.json: hooks.listen {:?} is no address and port such as \"10.0.0.5:7342\"",
            hooks.listen
        );
    };
    if !is_private(address.ip()) {
        bail!(
            "host.json: hooks.listen {address} is not a private address; hooks listen on \
             loopback, 10/8, 172.16/12, 192.168/16, 100.64/10 or fc00::/7 only"
        );
    }
    Ok(Some(address))
}

/// Whether `ip` is on a private network: loopback, RFC 1918, shared CGNAT space (Tailscale), or
/// an IPv6 unique local address.
pub fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            ip.is_loopback() || ip.is_private() || (a == 100 && (64..128).contains(&b))
        }
        IpAddr::V6(ip) => ip.is_loopback() || (ip.segments()[0] & 0xfe00) == 0xfc00,
    }
}

/// Serves the hooks alone on `address` until the host stops; while the address cannot be
/// bound, says why in the log and tries again every minute.
pub async fn listen(address: SocketAddr, hooks: Hooks) {
    let state = hooks.state.clone();
    let mut stopping = state.stopping();
    let mut off: Option<String> = None;
    let listener = loop {
        match tokio::net::TcpListener::bind(address).await {
            Ok(listener) => break listener,
            Err(error) => {
                let why = format!("listening on {address}: {error}");
                if off.as_ref() != Some(&why) {
                    eprintln!("codescope-bots: no hook is heard on {address}: {why}");
                    note(&state, "hooks.off", json!({ "address": address, "why": why })).await;
                    off = Some(why);
                }
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(RETRY) => {}
            _ = stopping.wait_for(|stop| *stop) => return,
        }
    };
    eprintln!("codescope-bots: hooks are heard on http://{address}");
    note(&state, "hooks.on", json!({ "address": address })).await;
    let app = router(hooks).fallback(|| async { Failure::not_found("that path") });
    serve(listener, app, LIMITS, stopping).await;
}

#[derive(Debug, Clone, Copy)]
struct Limits {
    connections: usize,
    headers_within: Duration,
    answered_within: Duration,
}

const LIMITS: Limits = Limits {
    connections: 256,
    headers_within: Duration::from_secs(10),
    answered_within: Duration::from_secs(2 * kuma::PATIENCE.as_secs()),
};

async fn serve(
    listener: tokio::net::TcpListener,
    app: Router,
    limits: Limits,
    mut stopping: tokio::sync::watch::Receiver<bool>,
) {
    let permits = Arc::new(tokio::sync::Semaphore::new(limits.connections));
    let service = TowerToHyperService::new(app);
    loop {
        let permit = tokio::select! {
            permit = permits.clone().acquire_owned() => permit,
            _ = stopping.wait_for(|stop| *stop) => return,
        };
        let Ok(permit) = permit else { return };
        let accepted = tokio::select! {
            accepted = listener.accept() => accepted,
            _ = stopping.wait_for(|stop| *stop) => return,
        };
        let stream = match accepted {
            Ok((stream, _)) => stream,
            Err(error) => {
                eprintln!("codescope-bots: accepting a hook's connection: {error}");
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        let service = service.clone();
        tokio::spawn(async move {
            let _held = permit;
            let connection = hyper::server::conn::http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(limits.headers_within)
                .keep_alive(false)
                .serve_connection(TokioIo::new(stream), service);
            let _ = tokio::time::timeout(limits.answered_within, connection).await;
        });
    }
}

async fn receive(
    State(hooks): State<Hooks>,
    Segment(name): Segment,
    headers: HeaderMap,
    sent: Body,
) -> Result<Response, Failure> {
    let repo = hooks.state.repo();
    // A mailbox has no hook: it is read, and a post in its name is no mail.
    let Some(connector) = repo.connectors.get(&name).filter(|c| c.has_hook()) else {
        return Err(Failure::not_found("hook of that name"));
    };
    let most = match connector {
        Connector::FreeScout(_) => freescout::ANSWER_MAX,
        _ => MAX_BODY,
    };
    let Ok(body) = axum::body::to_bytes(sent, most).await else {
        return Err(Failure::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
            "The body is larger than this hook takes.",
        ));
    };
    let keys = match keys(&hooks.secrets, connector.auth()) {
        Ok(keys) => keys,
        Err(why) => {
            health(&hooks.state, &name, Part::Hook, Some(why)).await;
            return Err(Failure::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "The host cannot check this hook now; its log says why.",
            ));
        }
    };
    if !keys.admit(&headers, &body) {
        return Err(Failure::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "This hook needs its token or its signature.",
        ));
    }
    health(&hooks.state, &name, Part::Hook, None).await;
    let now = hooks.state.now();
    let draft = match connector {
        Connector::RepoPush(_) => {
            hooks.state.sync_now();
            return Ok(StatusCode::ACCEPTED.into_response());
        }
        Connector::Webhook(hook) => webhook::event(&name, hook, &body, now),
        Connector::Kuma(kuma) => {
            match kuma::draft(&hooks.state, &hooks.secrets, &name, kuma, &body).await {
                Ok(kuma::Heard::Event(draft)) => Ok(*draft),
                Ok(kuma::Heard::Ignored(event, why)) => {
                    return Ok(ignored(&hooks.state, &name, Some(event), &why).await);
                }
                Err(why) => Err(why),
            }
        }
        Connector::Mail(_) | Connector::Board(_) => {
            return Err(Failure::not_found("hook of that name"));
        }
        Connector::FreeScout(service) => {
            let event = headers.get(freescout::EVENT_HEADER).and_then(|v| v.to_str().ok());
            match freescout::read(&name, service.user, event, &body, now) {
                Ok(freescout::Heard::Event(draft)) => {
                    let routed = hooks
                        .state
                        .db
                        .write(move |tx| freescout::store(tx, &repo, *draft, now))
                        .await?;
                    let stored = !matches!(routed, Routed::Duplicate);
                    return Ok(axum::Json(json!({ "stored": stored })).into_response());
                }
                Ok(freescout::Heard::Ignored(why)) => {
                    let event = event.map(|event| clip(event, EVENT_SHOWN));
                    return Ok(ignored(&hooks.state, &name, event, why).await);
                }
                Err(why) => Err(why),
            }
        }
    };
    let draft = draft.map_err(|why| {
        Failure::new(StatusCode::UNPROCESSABLE_ENTITY, "unprocessable", why)
    })?;
    let routed = hooks
        .state
        .db
        .write(move |tx| store(tx, &repo, draft, now))
        .await?;
    let stored = !matches!(routed, Routed::Duplicate);
    Ok(axum::Json(json!({ "stored": stored })).into_response())
}

/// The answer to a delivery of `connector` the host takes no event from, with `why` in its log.
async fn ignored(
    state: &AppState,
    connector: &str,
    event: Option<String>,
    why: &str,
) -> axum::response::Response {
    let data = json!({ "connector": connector, "event": event, "why": why });
    note(state, "hook.ignored", data).await;
    let answer = json!({ "stored": false, "followed": false });
    (StatusCode::ACCEPTED, axum::Json(answer)).into_response()
}

/// Stores and routes a hook's event, unless it was delivered before: by its own ID, or by its
/// body within a day.
pub fn store(conn: &Connection, repo: &Repo, draft: Draft, now: Millis) -> Result<Routed> {
    let mut event = draft.event;
    if let Once::Body(hash) = draft.once {
        let seen: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM events WHERE connector = ?1
                 AND external_id GLOB ?2 AND received_at > ?3)",
            params![event.connector, format!("body/{hash}/*"), now - DAY],
            |row| row.get(0),
        )?;
        if seen {
            return Ok(Routed::Duplicate);
        }
        event.id = format!("body/{hash}/{now}");
    }
    router::route(conn, repo, &event, None, now)
}

struct Keys {
    token: Option<String>,
    signature: Option<(String, String)>,
    freescout: Option<String>,
}

impl Keys {
    fn admit(&self, headers: &HeaderMap, body: &[u8]) -> bool {
        let token = self.token.as_ref().is_none_or(|token| {
            headers
                .get(header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .and_then(bearer)
                .is_some_and(|sent| same(sent, token))
        });
        let signed = self.signature.as_ref().is_none_or(|(header, key)| {
            headers
                .get(header.as_str())
                .and_then(|value| value.to_str().ok())
                .and_then(|value| unhex(value.trim().trim_start_matches("sha256=")))
                .is_some_and(|sent| signs(key, body, &sent))
        });
        let freescout = self.freescout.as_ref().is_none_or(|key| {
            headers
                .get(freescout::SIGNATURE_HEADER)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|sent| freescout::signs(key, body, sent))
        });
        token && signed && freescout
    }
}

/// At once and then every five minutes, until `stopping`: checks each connector's secrets and
/// reconciles each Kuma and FreeScout, and the board's issues.
pub async fn watch(hooks: Hooks, mut stopping: tokio::sync::watch::Receiver<bool>) {
    loop {
        check(&hooks).await;
        let repo = hooks.state.repo();
        for (name, connector) in &repo.connectors {
            match connector {
                Connector::Kuma(kuma) => {
                    kuma::reconcile(&hooks.state, &hooks.secrets, name, kuma).await;
                }
                Connector::FreeScout(freescout) => {
                    freescout::reconcile(&hooks.state, &hooks.secrets, name, freescout).await;
                }
                Connector::Board(board) => {
                    crate::board::follow::reconcile(&hooks.state, &hooks.secrets, name, board)
                        .await;
                }
                _ => {}
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(kuma::RECONCILE_EVERY) => {}
            _ = stopping.wait_for(|stop| *stop) => return,
        }
    }
}

/// Whether the secret store has each connector's hook secrets, as its health, so a key that
/// is missing shows before a post is refused for it.
pub async fn check(hooks: &Hooks) {
    let repo = hooks.state.repo();
    for (name, connector) in repo.connectors.iter().filter(|(_, c)| c.has_hook()) {
        let problem = keys(&hooks.secrets, connector.auth()).err();
        health(&hooks.state, name, Part::Hook, problem).await;
    }
}

fn keys(dir: &Path, auth: Auth<'_>) -> Result<Keys, String> {
    let token = auth.token.map(|t| secret(dir, &t.secret)).transpose()?;
    let signature = auth
        .signature
        .map(|s| Ok::<_, String>((s.header.clone(), secret(dir, &s.secret)?)))
        .transpose()?;
    let freescout = auth.freescout.map(|s| secret(dir, &s.secret)).transpose()?;
    Ok(Keys { token, signature, freescout })
}

/// The secret `name` from the store at `dir`, trimmed; why it cannot be had otherwise.
pub(crate) fn secret(dir: &Path, name: &str) -> Result<String, String> {
    let path = dir.join(name);
    match std::fs::read_to_string(&path) {
        Ok(text) if !text.trim().is_empty() => Ok(text.trim().to_string()),
        Ok(_) => Err(format!("the secret store's {name} is empty")),
        Err(error) => Err(format!("reading the secret store's {name}: {error}")),
    }
}

fn bearer(value: &str) -> Option<&str> {
    let (scheme, token) = value.trim().split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

fn same(sent: &str, secret: &str) -> bool {
    let (sent, secret) = (Sha256::digest(sent), Sha256::digest(secret));
    sent.iter().zip(secret.iter()).fold(0, |acc, (a, b)| acc | (a ^ b)) == 0
}

fn signs(key: &str, body: &[u8], sent: &[u8]) -> bool {
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(key.as_bytes()) else {
        return false;
    };
    mac.update(body);
    mac.verify_slice(sent).is_ok()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(text.get(at..at + 2)?, 16).ok())
        .collect()
}

/// Records the `problem` on `part` of connector `name`, or that it has none; logged when that
/// is news.
pub(crate) async fn health(state: &AppState, name: &str, part: Part, problem: Option<String>) {
    let (kind, data) = match problem {
        Some(why) if state.connectors.fail(name, part, &why) => {
            eprintln!("codescope-bots: connector {name}: {why}");
            let data = json!({ "connector": name, "part": part.as_str(), "why": why });
            ("connector.failing", data)
        }
        None if state.connectors.heal(name, part) => {
            let data = json!({ "connector": name, "part": part.as_str() });
            ("connector.ok", data)
        }
        _ => return,
    };
    note(state, kind, data).await;
}

/// Records how a reconcile of connector `name` went: what it `reported` and how much it `held`
/// for its next round, or why it failed, as its health; logged when that is news.
pub(crate) async fn reconciled(
    state: &AppState,
    name: &str,
    outcome: Result<(Vec<String>, usize)>,
) {
    let now = state.now();
    let (kind, data) = match outcome {
        Ok((reported, held)) => {
            state.connectors.reconciled(name, now);
            if state.connectors.heal(name, Part::Reconcile) {
                let data = json!({ "connector": name, "part": Part::Reconcile.as_str() });
                note(state, "connector.ok", data).await;
            }
            if reported.is_empty() && held == 0 {
                return;
            }
            let mut data = json!({ "connector": name, "reported": reported });
            if held > 0 {
                data["held"] = json!(held);
            }
            ("connector.reconciled", data)
        }
        Err(error) => {
            let why = format!("{error:#}");
            if !state.connectors.fail(name, Part::Reconcile, &why) {
                return;
            }
            eprintln!("codescope-bots: connector {name}: {why}");
            let data = json!({ "connector": name, "part": Part::Reconcile.as_str(), "why": why });
            ("connector.failing", data)
        }
    };
    note(state, kind, data).await;
}

/// Writes `kind` with `data` to the host's log, and says on stderr when that fails.
pub(crate) async fn note(state: &AppState, kind: &'static str, data: serde_json::Value) {
    let now = state.now();
    let logged = state
        .db
        .write(move |tx| store::log(tx, now, kind, data))
        .await;
    if let Err(error) = logged {
        eprintln!("codescope-bots: logging {kind}: {error:#}");
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};

    use axum::body::Body;
    use axum::http::Request;
    use serde_json::Value;
    use tempfile::TempDir;
    use tower::ServiceExt;

    use super::*;
    use crate::config::tests::write_repo;
    use crate::db::Db;

    const CONNECTORS: &str = r#"{
      "backups": { "type": "webhook", "token": { "secret": "backup-hook" },
                   "map": { "kind": "/event", "subject": "/job" } },
      "deploys": { "type": "webhook", "signature": { "secret": "deploy-hmac" },
                   "map": { "kind": "deploy.done", "subject": "/app", "id": "/run" } },
      "both": { "type": "webhook", "token": { "secret": "backup-hook" },
                "signature": { "secret": "deploy-hmac", "header": "X-Gitea-Signature" },
                "map": { "kind": "k", "subject": "s" } },
      "bots-repo": { "type": "repo-push", "signature": { "secret": "deploy-hmac" } },
      "lost": { "type": "webhook", "token": { "secret": "not-there" },
                "map": { "kind": "k", "subject": "s" } },
      "support": { "type": "mail", "imap": { "host": "imap.example.com" }, "user": "u",
                   "password": { "secret": "backup-hook" }, "authserv_id": "mx.example.com" },
      "freescout": { "type": "freescout", "url": "https://help.example.com", "user": 7,
                     "api_key": { "secret": "backup-hook" },
                     "webhook_secret": { "secret": "deploy-hmac" } }
    }"#;

    struct Host {
        dir: TempDir,
        hooks: Hooks,
        clock: Arc<AtomicI64>,
    }

    impl Host {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let repo_dir = dir.path().join("repo");
            std::fs::create_dir_all(&repo_dir).unwrap();
            write_repo(&repo_dir);
            std::fs::write(repo_dir.join("connectors.json"), CONNECTORS).unwrap();
            let secrets = dir.path().join("secrets");
            std::fs::create_dir_all(&secrets).unwrap();
            std::fs::write(secrets.join("backup-hook"), "tok-1\n").unwrap();
            std::fs::write(secrets.join("deploy-hmac"), "key-2").unwrap();
            let repo = Repo::load(&repo_dir).unwrap();
            let db = Db::open(&dir.path().join("host.db")).unwrap();
            let clock = Arc::new(AtomicI64::new(10 * DAY));
            let reading = clock.clone();
            let state = AppState::new(db, repo, Arc::new(move || reading.load(Ordering::SeqCst)));
            Host {
                dir,
                hooks: Hooks { state, secrets },
                clock,
            }
        }

        async fn post(&self, path: &str, headers: &[(&str, &str)], body: &str) -> (u16, Value) {
            let mut request = Request::builder().method("POST").uri(path);
            for (name, value) in headers {
                request = request.header(*name, *value);
            }
            let request = request.body(Body::from(body.to_string())).unwrap();
            let response = router(self.hooks.clone()).oneshot(request).await.unwrap();
            let status = response.status().as_u16();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
            (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
        }

        async fn logged(&self, kind: &'static str) -> Vec<Value> {
            self.hooks
                .state
                .db
                .read(move |conn| {
                    let mut query = conn.prepare("SELECT data FROM log WHERE type = ?1")?;
                    let rows = query.query_map([kind], |row| row.get::<_, String>(0))?;
                    Ok(rows
                        .map(|row| serde_json::from_str(&row.unwrap()).unwrap())
                        .collect())
                })
                .await
                .unwrap()
        }

        async fn events(&self) -> Vec<(String, String, String)> {
            self.hooks
                .state
                .db
                .read(|conn| {
                    let mut query = conn
                        .prepare("SELECT external_id, kind, subject FROM events ORDER BY id")?;
                    let rows =
                        query.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
                    Ok(rows.map(Result::unwrap).collect())
                })
                .await
                .unwrap()
        }
    }

    fn signature(key: &str, body: &str) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).unwrap();
        mac.update(body.as_bytes());
        mac.finalize()
            .into_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    const BACKUP: &str = r#"{ "event": "backup.failed", "job": "nightly" }"#;

    fn freescout_signature(key: &str, body: &str) -> String {
        use base64::Engine;
        let mut mac = Hmac::<sha1::Sha1>::new_from_slice(key.as_bytes()).unwrap();
        mac.update(body.as_bytes());
        base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes())
    }

    #[tokio::test]
    async fn a_freescout_hook_needs_its_signature_and_a_retried_delivery_is_stored_once() {
        let host = Host::new();
        let body = crate::freescout::tests::conversation().to_string();
        let reply = ("x-freescout-event", "convo.customer.reply.created");
        assert_eq!(host.post("/hooks/freescout", &[reply], &body).await.0, 401);
        let forged = freescout_signature("other-key", &body);
        let headers = [reply, ("x-freescout-signature", forged.as_str())];
        assert_eq!(host.post("/hooks/freescout", &headers, &body).await.0, 401);
        let hex = signature("key-2", &body);
        let headers = [reply, ("x-freescout-signature", hex.as_str())];
        assert_eq!(host.post("/hooks/freescout", &headers, &body).await.0, 401, "not hex");

        let signed = freescout_signature("key-2", &body);
        let headers = [reply, ("x-freescout-signature", signed.as_str())];
        let first = host.post("/hooks/freescout", &headers, &body).await;
        assert_eq!(first, (200, json!({ "stored": true })));
        let retried = host.post("/hooks/freescout", &headers, &body).await;
        assert_eq!(retried, (200, json!({ "stored": false })));
        let stored = ("thread/902".into(), "ticket.customer_reply".into(),
                      "freescout:conversation/481".into());
        assert_eq!(host.events().await, [stored]);
        let origin = host.hooks.state.db.read(|conn| {
            Ok(conn.query_row("SELECT origin FROM events", [], |row| row.get::<_, String>(0))?)
        });
        assert_eq!(origin.await.unwrap(), "outsider", "a customer wrote it");

        let assigned = [("x-freescout-event", "convo.assigned"), headers[1]];
        let ignored = host.post("/hooks/freescout", &assigned, &body).await;
        assert_eq!(ignored, (202, json!({ "stored": false, "followed": false })));
        let logged = host.logged("hook.ignored").await;
        let why = "the host does not follow this event";
        assert_eq!(logged, [json!({ "connector": "freescout", "event": "convo.assigned",
                                    "why": why })]);

        let note = [("x-freescout-event", "convo.note.created"), headers[1]];
        let (status, refused) = host.post("/hooks/freescout", &note, &body).await;
        assert_eq!(status, 422, "{refused}");
        assert!(refused.to_string().contains("holds no note thread"), "{refused}");
        assert_eq!(host.events().await.len(), 1);

        let conversation = crate::freescout::tests::conversation();
        let echo = crate::freescout::tests::with_thread(conversation, 903, "note", "Checked.");
        let echo = echo.to_string();
        let signed = freescout_signature("key-2", &echo);
        let own = [("x-freescout-event", "convo.note.created"),
                   ("x-freescout-signature", signed.as_str())];
        let ignored = host.post("/hooks/freescout", &own, &echo).await;
        assert_eq!(ignored, (202, json!({ "stored": false, "followed": false })));
        assert_eq!(host.events().await.len(), 1, "the host's own note came back");
    }

    #[tokio::test]
    async fn a_freescout_hook_takes_a_conversation_larger_than_other_hooks_take() {
        let host = Host::new();
        let mut long = crate::freescout::tests::conversation();
        long["_embedded"]["threads"][0]["body"] = json!("word ".repeat(MAX_BODY / 4));
        let body = long.to_string();
        assert!(body.len() > MAX_BODY);
        let signed = freescout_signature("key-2", &body);
        let headers = [("x-freescout-event", "convo.customer.reply.created"),
                       ("x-freescout-signature", signed.as_str())];
        assert_eq!(host.post("/hooks/freescout", &headers, &body).await.0, 200);
        let huge = "x".repeat(crate::freescout::ANSWER_MAX + 1);
        let signed = freescout_signature("key-2", &huge);
        let headers = [headers[0], ("x-freescout-signature", signed.as_str())];
        assert_eq!(host.post("/hooks/freescout", &headers, &huge).await.0, 413);
    }

    #[tokio::test]
    async fn a_hook_with_its_token_stores_its_event_and_one_without_is_refused() {
        let host = Host::new();
        let (status, _) = host.post("/hooks/backups", &[], BACKUP).await;
        assert_eq!(status, 401);
        let wrong = [("authorization", "Bearer tok-2")];
        assert_eq!(host.post("/hooks/backups", &wrong, BACKUP).await.0, 401);
        assert!(host.events().await.is_empty());
        let right = [("authorization", "bearer  tok-1")];
        let (status, answer) = host.post("/hooks/backups", &right, BACKUP).await;
        assert_eq!((status, answer), (200, json!({ "stored": true })));
        let events = host.events().await;
        assert_eq!(events.len(), 1);
        assert!(events[0].0.starts_with("body/"), "{events:?}");
        assert_eq!(events[0].1, "backup.failed");
        assert_eq!(events[0].2, "backups:nightly");
        assert_eq!(host.logged("event.received").await[0]["origin"], "machine");
        assert_eq!(host.post("/hooks/nothing", &right, BACKUP).await.0, 404);
        // A mailbox is read, never posted to: no token opens a hook it does not have.
        assert_eq!(host.post("/hooks/support", &[], BACKUP).await.0, 404);
        assert_eq!(host.post("/hooks/support", &right, BACKUP).await.0, 404);
    }

    #[tokio::test]
    async fn the_same_body_counts_once_a_day_and_the_same_id_once() {
        let host = Host::new();
        let right = [("authorization", "Bearer tok-1")];
        host.post("/hooks/backups", &right, BACKUP).await;
        let (_, again) = host.post("/hooks/backups", &right, BACKUP).await;
        assert_eq!(again, json!({ "stored": false }));
        host.clock.fetch_add(DAY + 1, Ordering::SeqCst);
        let (_, next_day) = host.post("/hooks/backups", &right, BACKUP).await;
        assert_eq!(next_day, json!({ "stored": true }));
        let body = r#"{ "app": "web", "run": 41 }"#;
        let signed = signature("key-2", body);
        let headers = [("x-hub-signature-256", signed.as_str())];
        assert_eq!(host.post("/hooks/deploys", &headers, body).await.1["stored"], true);
        let reworded = r#"{"app": "web", "run": 41}"#;
        let signed = signature("key-2", reworded);
        let headers = [("x-hub-signature-256", signed.as_str())];
        assert_eq!(host.post("/hooks/deploys", &headers, reworded).await.1["stored"], false);
        assert_eq!(host.events().await.len(), 3);
    }

    #[tokio::test]
    async fn a_signature_is_of_the_body_and_every_part_named_must_hold() {
        let host = Host::new();
        let body = r#"{ "app": "web", "run": 7 }"#;
        let prefixed = format!("sha256={}", signature("key-2", body));
        let headers = [("X-Hub-Signature-256", prefixed.as_str())];
        assert_eq!(host.post("/hooks/deploys", &headers, body).await.0, 200);
        let other = r#"{ "app": "web", "run": 8 }"#;
        assert_eq!(host.post("/hooks/deploys", &headers, other).await.0, 401);
        let wrong_key = signature("key-3", other);
        let headers = [("X-Hub-Signature-256", wrong_key.as_str())];
        assert_eq!(host.post("/hooks/deploys", &headers, other).await.0, 401);
        let garbled = [("X-Hub-Signature-256", "sha256=zz")];
        assert_eq!(host.post("/hooks/deploys", &garbled, other).await.0, 401);
        let signed = signature("key-2", "{}");
        let token_only = [("authorization", "Bearer tok-1")];
        assert_eq!(host.post("/hooks/both", &token_only, "{}").await.0, 401);
        let signature_only = [("x-gitea-signature", signed.as_str())];
        assert_eq!(host.post("/hooks/both", &signature_only, "{}").await.0, 401);
        let both = [token_only[0], signature_only[0]];
        assert_eq!(host.post("/hooks/both", &both, "{}").await.0, 200);
    }

    #[tokio::test]
    async fn a_missing_secret_is_logged_once_and_its_return_too() {
        let host = Host::new();
        let token = [("authorization", "Bearer x")];
        let (status, answer) = host.post("/hooks/lost", &token, "{}").await;
        assert_eq!(status, 503, "{answer}");
        assert!(!answer.to_string().contains("not-there"), "{answer}");
        host.post("/hooks/lost", &token, "{}").await;
        let failing = host.logged("connector.failing").await;
        assert_eq!(failing.len(), 1, "{failing:?}");
        assert_eq!(failing[0]["connector"], "lost");
        assert_eq!(failing[0]["part"], "hook");
        assert!(failing[0]["why"].as_str().unwrap().contains("not-there"));
        std::fs::write(host.hooks.secrets.join("not-there"), "x").unwrap();
        assert_eq!(host.post("/hooks/lost", &token, "{}").await.0, 200);
        assert_eq!(host.logged("connector.ok").await.len(), 1);
        assert!(host.hooks.state.connectors.of("lost").problems.is_empty());
        host.post("/hooks/lost", &token, "{}").await;
        assert_eq!(host.logged("connector.ok").await.len(), 1);
    }

    #[tokio::test]
    async fn a_missing_secret_shows_before_anything_posts() {
        let host = Host::new();
        check(&host.hooks).await;
        let failing = host.logged("connector.failing").await;
        assert_eq!(failing.len(), 1, "{failing:?}");
        assert_eq!(failing[0]["connector"], "lost");
        check(&host.hooks).await;
        assert_eq!(host.logged("connector.failing").await.len(), 1, "once");
        std::fs::write(host.hooks.secrets.join("not-there"), "x").unwrap();
        check(&host.hooks).await;
        assert_eq!(host.logged("connector.ok").await.len(), 1);
        assert!(host.hooks.state.connectors.of("lost").problems.is_empty());
    }

    #[tokio::test]
    async fn the_repos_push_hook_has_the_sync_run_a_round_now() {
        let host = Host::new();
        let asked = tokio::spawn({
            let state = host.hooks.state.clone();
            async move { state.sync_asked().await }
        });
        tokio::task::yield_now().await;
        let body = r#"{ "ref": "refs/heads/main" }"#;
        let signed = signature("key-2", body);
        let headers = [("x-hub-signature-256", signed.as_str())];
        assert_eq!(host.post("/hooks/bots-repo", &headers, body).await.0, 202);
        tokio::time::timeout(Duration::from_secs(5), asked).await.unwrap().unwrap();
        assert!(host.events().await.is_empty());
    }

    #[tokio::test]
    async fn a_body_that_does_not_fit_is_unprocessable_and_a_huge_one_too_large() {
        let host = Host::new();
        let right = [("authorization", "Bearer tok-1")];
        let (status, answer) = host.post("/hooks/backups", &right, r#"{ "job": "x" }"#).await;
        assert_eq!(status, 422);
        assert!(answer.to_string().contains("nothing at /event"), "{answer}");
        let huge = format!(r#"{{ "event": "e", "job": "{}" }}"#, "x".repeat(MAX_BODY));
        assert_eq!(host.post("/hooks/backups", &right, &huge).await.0, 413);
    }

    #[test]
    fn hooks_listen_on_a_private_address_only() {
        let host = |listen: &str| {
            let text = format!(r#"{{ "name": "ops", "hooks": {{ "listen": "{listen}" }} }}"#);
            address(&serde_json::from_str(&text).unwrap())
        };
        for fine in ["127.0.0.1:7342", "10.1.2.3:80", "172.31.0.1:1", "192.168.1.5:7342",
                     "100.101.102.103:7342", "[fd7a:115c:a1e0::1]:7342", "[::1]:7342"] {
            assert!(host(fine).unwrap().is_some(), "{fine}");
        }
        for public in ["0.0.0.0:7342", "8.8.8.8:80", "100.128.0.1:1", "172.32.0.1:1",
                       "[::]:7342", "[2001:db8::1]:7342", "169.254.1.1:80"] {
            let error = host(public).unwrap_err().to_string();
            assert!(error.contains("not a private address"), "{public}: {error}");
        }
        let error = host("kuma.lan:7342").unwrap_err().to_string();
        assert!(error.contains("no address and port"), "{error}");
        let none: HostConfig = serde_json::from_str(r#"{ "name": "ops" }"#).unwrap();
        assert_eq!(address(&none).unwrap(), None);
    }

    #[tokio::test]
    async fn the_listener_serves_the_hooks_alone_and_says_when_it_cannot() {
        let host = Host::new();
        let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let taken = busy.local_addr().unwrap();
        let waiting = tokio::spawn(listen(taken, host.hooks.clone()));
        for _ in 0..100 {
            if !host.logged("hooks.off").await.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let off = host.logged("hooks.off").await;
        assert_eq!(off.len(), 1, "{off:?}");
        assert_eq!(off[0]["address"], taken.to_string());
        let free = {
            let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            probe.local_addr().unwrap()
        };
        let serving = tokio::spawn(listen(free, host.hooks.clone()));
        let mut answered = None;
        for _ in 0..100 {
            if let Ok(mut stream) = tokio::net::TcpStream::connect(free).await {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let request = format!(
                    "GET /v1/host HTTP/1.1\r\nhost: {free}\r\nconnection: close\r\n\r\n"
                );
                stream.write_all(request.as_bytes()).await.unwrap();
                let mut reply = String::new();
                stream.read_to_string(&mut reply).await.unwrap();
                answered = Some(reply);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let reply = answered.expect("the listener answers");
        assert!(reply.starts_with("HTTP/1.1 404"), "{reply}");
        assert_eq!(host.logged("hooks.on").await.len(), 1);
        host.hooks.state.stop();
        tokio::time::timeout(Duration::from_secs(5), serving).await.unwrap().unwrap();
        tokio::time::timeout(Duration::from_secs(5), waiting).await.unwrap().unwrap();
        drop(busy);
        drop(host.dir);
    }

    #[tokio::test]
    async fn the_listener_drops_a_slow_connection_and_holds_only_so_many() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let host = Host::new();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let limits = Limits {
            connections: 1,
            headers_within: Duration::from_millis(300),
            answered_within: Duration::from_millis(600),
        };
        let app = router(host.hooks.clone());
        tokio::spawn(serve(listener, app, limits, host.hooks.state.stopping()));
        let closed = |mut stream: tokio::net::TcpStream| async move {
            let mut rest = Vec::new();
            tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut rest)).await
        };
        let started = tokio::time::Instant::now();
        let idle = tokio::net::TcpStream::connect(at).await.unwrap();
        let mut waiting = tokio::net::TcpStream::connect(at).await.unwrap();
        let head = |length: usize| {
            format!("POST /hooks/none HTTP/1.1\r\nhost: {at}\r\ncontent-length: {length}\r\n\r\n")
        };
        let request = head(0);
        waiting.write_all(request.as_bytes()).await.unwrap();
        assert!(closed(idle).await.is_ok(), "an idle connection is dropped");
        let mut reply = String::new();
        waiting.read_to_string(&mut reply).await.unwrap();
        assert!(reply.starts_with("HTTP/1.1 404"), "{reply}");
        assert!(started.elapsed() >= Duration::from_millis(250), "it waited for the idle one");
        let mut slow = tokio::net::TcpStream::connect(at).await.unwrap();
        slow.write_all(head(99).as_bytes()).await.unwrap();
        slow.write_all(b"{").await.unwrap();
        assert!(closed(slow).await.is_ok(), "a body that never ends is dropped");
        host.hooks.state.stop();
    }
}
