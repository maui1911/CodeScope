//! The host API over HTTP: requests, the devices that make them, and one error shape. See
//! `docs/bots/host-api.md` §1 to §3.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

use axum::Json;
use axum::Router;
use axum::extract::{FromRequest, FromRequestParts, Path, Query, Request, State};
use axum::http::request::Parts;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, delete, get, post};
use codescope_bots_proto::api::{
    MemoryHistory, MemoryView, PendingRequest, PendingResults, RevertRequest,
    AnswerRequest, ApiError, AskList, BotDetail, BotList, CaseDetail, CasePage, ConnectorList,
    ConnectorView, ErrorBody, HostInfo, LogPage, NewChat, NewMessage, PairRequest, Paired,
    PhoneCode, PhoneCodeRequest, PhoneList, PhoneView, Posted, Scope, WakeView, Usage, UsageShare,
    HeldWake, BotMade, NewBot,
};
use codescope_bots_proto::{API_VERSION, AskStatus, CaseKind, CaseStatus, Event};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use tokio::sync::{Notify, mpsc, oneshot, watch};

use crate::actions::Effect;
use crate::cases::{self, Answer};
use crate::config::Repo;
use crate::connection::{keys, mailbox};
use crate::connection::working::{self, Tried};
use crate::connectors::{Connector, Health, Part};
use crate::db::Db;
use crate::devices::{self, Device, Kind};
use crate::git::Git;
use crate::memory::{self, owner::Reverted};
use crate::newborn::{self, Newborn};
use crate::phone::PhoneUrl;
use crate::proposals;
use crate::router::{self, Routed, codescope_subject};
use crate::store::{self, case_ref, parse_ref, wake_ref};
use crate::time::{MINUTE, Millis, rfc3339};
use crate::views::{self, AskFilter, CaseFilter};
use crate::{character, chief, publish, stream, wakes};

/// The longest message the API takes, in characters.
pub const MAX_TEXT: usize = codescope_bots_proto::api::MESSAGE_MAX;

const FEATURES: [&str; 13] = [
    "bots",
    "cases",
    "asks",
    "wakes",
    "log",
    "stream",
    "pause",
    "connectors",
    "usage",
    "schedules",
    "new-bots",
    "bot-proposals",
    "default-bot",
];

/// The wall clock, or a test's.
pub type Clock = Arc<dyn Fn() -> Millis + Send + Sync>;

/// What every request handler shares.
#[derive(Clone)]
pub struct AppState(Arc<Shared>);

/// The server's state behind [`AppState`].
pub struct Shared {
    /// The database.
    pub db: Db,
    repo: RwLock<Arc<Repo>>,
    /// The time.
    pub clock: Clock,
    stopping: watch::Sender<bool>,
    streams: AtomicUsize,
    sync: Notify,
    /// Changes of the bots repo the owner asked for, until the sync takes them.
    changes: mpsc::UnboundedSender<publish::Asked>,
    changes_asked: std::sync::Mutex<Option<mpsc::UnboundedReceiver<publish::Asked>>>,
    /// Held while a bot is made or removed, from the look at what is there to the last write.
    bots: tokio::sync::Mutex<()>,
    plan: Notify,
    /// The connectors' health.
    pub connectors: Health,
    /// The secret store, once `serve` names it: what a handler that reaches a service needs.
    secrets: std::sync::OnceLock<std::path::PathBuf>,
    /// The host's copies of the code bots may read.
    copies: crate::code::Copies,
    /// Where phones open the phone page, once `serve` serves it.
    phone: std::sync::OnceLock<PhoneUrl>,
    /// Held while a draft's copy goes into Drafts or a sent draft's copies come out.
    drafts: tokio::sync::Mutex<()>,
    /// The keys given for a connection that did not work yet, by its row in `workings`.
    keys: std::sync::Mutex<std::collections::HashMap<i64, HeldKey>>,
}

/// A key that waits for its connection to be mended; it is in no file yet.
struct HeldKey {
    /// Where it may go.
    url: String,
    key: Option<String>,
    /// Whether the service did not take it, or did not answer.
    failed: bool,
}

impl AppState {
    /// The state of a server on `db`, serving `repo`.
    pub fn new(db: Db, repo: Repo, clock: Clock) -> Self {
        let (changes, asked) = mpsc::unbounded_channel();
        AppState(Arc::new(Shared {
            db,
            repo: RwLock::new(Arc::new(repo)),
            clock,
            stopping: watch::Sender::new(false),
            streams: AtomicUsize::new(0),
            sync: Notify::new(),
            changes,
            changes_asked: std::sync::Mutex::new(Some(asked)),
            bots: tokio::sync::Mutex::new(()),
            plan: Notify::new(),
            connectors: Health::default(),
            secrets: std::sync::OnceLock::new(),
            copies: crate::code::Copies::default(),
            phone: std::sync::OnceLock::new(),
            drafts: tokio::sync::Mutex::new(()),
            keys: std::sync::Mutex::default(),
        }))
    }

    /// Names the secret store, once.
    pub fn set_secrets_dir(&self, dir: std::path::PathBuf) {
        let _ = self.0.secrets.set(dir);
    }

    /// The host's copies of the code bots may read.
    pub fn copies(&self) -> &crate::code::Copies {
        &self.0.copies
    }

    /// Names where this host serves the phone page, once.
    pub fn set_phone(&self, url: PhoneUrl) {
        let _ = self.0.phone.set(url);
    }

    /// The host's turn at a mailbox's Drafts: one copy goes in, or a sent draft's come out, at
    /// a time.
    pub async fn drafts_turn(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.0.drafts.lock().await
    }

    /// The secret store, if `serve` named it.
    pub fn secrets_dir(&self) -> Option<std::path::PathBuf> {
        self.0.secrets.get().cloned()
    }

    /// The bots repo as the host last accepted it; whoever holds one keeps it as it was.
    pub fn repo(&self) -> Arc<Repo> {
        self.0.repo.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Serves `repo` from now on, in place of the one accepted before.
    pub fn accept(&self, repo: Repo) {
        self.0.connectors.keep(&self.repo().connectors, &repo.connectors);
        *self.0.repo.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(repo);
    }

    /// Has the bots repo's sync run a round now rather than at its next minute.
    pub fn sync_now(&self) {
        self.0.sync.notify_one();
    }

    /// Has the sync commit and push `change`, and serve the configuration with it. Returns
    /// what was made, or why it was not.
    pub(crate) async fn change_repo(
        &self,
        change: publish::Change,
    ) -> anyhow::Result<Result<publish::Made, publish::Refused>> {
        let (answer, made) = oneshot::channel();
        let asked = self.0.changes.send(publish::Asked { change, answer });
        self.sync_now();
        match (asked, made.await) {
            (Ok(()), Ok(made)) => made,
            _ => Ok(Err(publish::Refused::new(
                "stopping",
                "The host is stopping. Look again when it is back whether the change was made.",
            ))),
        }
    }

    /// The turn to make or remove a bot; `None` while another has it.
    pub(crate) fn bots_turn_now(&self) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        self.0.bots.try_lock().ok()
    }

    pub(crate) fn take_changes(&self) -> Option<mpsc::UnboundedReceiver<publish::Asked>> {
        self.0.changes_asked.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    pub(crate) async fn sync_asked(&self) {
        self.0.sync.notified().await;
    }

    /// Has the usage governor read the plan now rather than at its next turn.
    pub fn read_plan_now(&self) {
        self.0.plan.notify_one();
    }

    pub(crate) async fn plan_asked(&self) {
        self.0.plan.notified().await;
    }

    /// The time now, by the state's clock.
    pub fn now(&self) -> Millis {
        (self.0.clock)()
    }

    /// Tells every open stream that the host is stopping; each closes with 1001.
    pub fn stop(&self) {
        self.0.stopping.send_replace(true);
    }

    /// How many streams are open now.
    pub fn open_streams(&self) -> usize {
        self.0.streams.load(Ordering::SeqCst)
    }

    pub(crate) fn stopping(&self) -> watch::Receiver<bool> {
        self.0.stopping.subscribe()
    }

    pub(crate) fn stream_opened(&self) -> OpenStream {
        self.0.streams.fetch_add(1, Ordering::SeqCst);
        OpenStream(self.clone())
    }
}

/// Counts a stream as open until it is dropped.
pub(crate) struct OpenStream(AppState);

impl Drop for OpenStream {
    fn drop(&mut self) {
        self.0.0.streams.fetch_sub(1, Ordering::SeqCst);
    }
}

impl std::ops::Deref for AppState {
    type Target = Shared;

    fn deref(&self) -> &Shared {
        &self.0
    }
}

/// What a phone may do with a route, on the phone page's address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OnPhone {
    /// Nothing: the route is not there.
    Never,
    /// Use it while the page is open.
    Open,
    /// Use it with a fingerprint for this very request.
    Fingerprint,
}

/// Every route of the API, and what a phone may do with it.
pub(crate) fn routes() -> Vec<(&'static str, MethodRouter<AppState>, OnPhone)> {
    vec![
        ("/v1/pair", post(pair), OnPhone::Never),
        // The phone has `GET /v1/phone` for what it needs of this.
        ("/v1/host", get(host), OnPhone::Never),
        ("/v1/bots", get(bots), OnPhone::Open),
        ("/v1/bots", post(new_bot), OnPhone::Fingerprint),
        ("/v1/bots/{bot}", get(bot), OnPhone::Open),
        ("/v1/bots/{bot}", delete(remove_bot), OnPhone::Fingerprint),
        ("/v1/bots/{bot}/pause", post(pause), OnPhone::Open),
        ("/v1/bots/{bot}/resume", post(resume), OnPhone::Open),
        ("/v1/bots/{bot}/memory", get(memory_view), OnPhone::Open),
        ("/v1/bots/{bot}/memory/history", get(memory_history), OnPhone::Open),
        ("/v1/bots/{bot}/memory/revert", post(memory_revert), OnPhone::Fingerprint),
        ("/v1/bots/{bot}/memory/accept", post(memory_accept), OnPhone::Fingerprint),
        ("/v1/bots/{bot}/memory/reject", post(memory_reject), OnPhone::Fingerprint),
        ("/v1/cases", get(list_cases).post(new_chat), OnPhone::Open),
        ("/v1/cases/{case}", get(case), OnPhone::Open),
        ("/v1/cases/{case}/messages", post(message), OnPhone::Open),
        ("/v1/cases/{case}/resolve", post(resolve), OnPhone::Open),
        ("/v1/cases/{case}/reopen", post(reopen), OnPhone::Open),
        ("/v1/asks", get(asks), OnPhone::Open),
        // The handler asks for a fingerprint itself: whether it takes one is in the ask.
        ("/v1/asks/{ask}/answer", post(answer), OnPhone::Open),
        ("/v1/asks/{ask}/revise", post(revise), OnPhone::Fingerprint),
        ("/v1/wakes/{wake}", get(wake), OnPhone::Open),
        ("/v1/connectors", get(connectors), OnPhone::Open),
        ("/v1/phones", get(phones), OnPhone::Never),
        ("/v1/phones/code", post(phone_code), OnPhone::Never),
        ("/v1/phones/{device}/sign-out", post(sign_phone_out), OnPhone::Never),
        ("/v1/usage", get(usage), OnPhone::Open),
        ("/v1/schedules", get(schedules), OnPhone::Open),
        ("/v1/log", get(log), OnPhone::Open),
        ("/v1/stream", get(stream::upgrade), OnPhone::Never),
    ]
}

/// The API, for CodeScope.
pub fn router(state: AppState) -> Router {
    routes()
        .into_iter()
        .fold(Router::new(), |router, (path, how, _)| router.route(path, how))
        .method_not_allowed_fallback(|| async {
            Failure::new(
                StatusCode::METHOD_NOT_ALLOWED,
                "method_not_allowed",
                "That path does not take this method.",
            )
        })
        .fallback(|| async { Failure::not_found("that path") })
        .with_state(state)
}

/// An error as the API answers it: `{"error": {"code", "message"}}`.
#[derive(Debug)]
pub struct Failure {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl Failure {
    pub(crate) fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Failure {
            status,
            code,
            message: message.into(),
        }
    }

    pub(crate) fn is(&self, status: StatusCode) -> bool {
        self.status == status
    }

    pub(crate) fn not_found(what: &str) -> Self {
        Failure::new(
            StatusCode::NOT_FOUND,
            "not_found",
            format!("The host has no {what}."),
        )
    }

    pub(crate) fn bad(message: impl Into<String>) -> Self {
        Failure::new(StatusCode::BAD_REQUEST, "bad_request", message)
    }

    /// A change of the bots repo that was not made.
    fn refused(refused: publish::Refused) -> Self {
        Failure::conflict(refused.code, refused.why)
    }

    /// For a case whose bot the owner removed: it can be read and no more.
    fn bot_gone() -> Self {
        Failure::conflict("bot_gone", "The bot of this case was removed. You can still read it.")
    }

    fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Failure::new(StatusCode::CONFLICT, code, message)
    }

    /// What the phone page takes as its sign to ask for a fingerprint and send this again.
    pub(crate) fn fingerprint() -> Self {
        Failure::new(
            StatusCode::FORBIDDEN,
            "fingerprint",
            "That takes your fingerprint or screen lock. Nothing was changed.",
        )
    }

    fn signed_out() -> Self {
        Failure::new(
            StatusCode::UNAUTHORIZED,
            "revoked",
            "The host signed this device out. Pair it again.",
        )
    }

    fn unauthorized() -> Self {
        Failure::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "This request needs the token of a paired device.",
        )
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let body = ApiError {
            error: ErrorBody {
                code: self.code.to_string(),
                message: self.message,
            },
        };
        (self.status, Json(body)).into_response()
    }
}

impl From<anyhow::Error> for Failure {
    fn from(error: anyhow::Error) -> Self {
        eprintln!("codescope-bots: {error:#}");
        Failure::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "The host could not do that; its log says why.",
        )
    }
}

type Answered<T> = Result<T, Failure>;

/// A JSON body; a body that does not parse is a `bad_request` in the API's error shape.
pub struct Body<T>(pub T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for Body<T> {
    type Rejection = Failure;

    async fn from_request(request: Request, state: &S) -> Answered<Self> {
        match Json::<T>::from_request(request, state).await {
            Ok(Json(value)) => Ok(Body(value)),
            Err(rejection) => Err(Failure::bad(rejection.body_text())),
        }
    }
}

/// One segment of the path, such as `c_41`; one that does not decode is a `bad_request`.
pub struct Segment(pub String);

impl<S: Send + Sync> FromRequestParts<S> for Segment {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Answered<Self> {
        match Path::<String>::from_request_parts(parts, state).await {
            Ok(Path(value)) => Ok(Segment(value)),
            Err(rejection) => Err(Failure::bad(rejection.body_text())),
        }
    }
}

/// A query string; one that does not parse is a `bad_request` in the API's error shape.
pub struct Params<T>(pub T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequestParts<S> for Params<T> {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Answered<Self> {
        match Query::<T>::from_request_parts(parts, state).await {
            Ok(Query(value)) => Ok(Params(value)),
            Err(rejection) => Err(Failure::bad(rejection.body_text())),
        }
    }
}

impl FromRequestParts<AppState> for Device {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Answered<Self> {
        // Only the phone page's own gate puts one here, once it knows the phone.
        if let Some(phone) = parts.extensions.get::<Device>() {
            return Ok(phone.clone());
        }
        let token = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .map(|token| token.trim().to_string())
            .ok_or_else(Failure::unauthorized)?;
        let device = state
            .db
            .read(move |conn| devices::by_token(conn, &token))
            .await?
            .ok_or_else(Failure::unauthorized)?;
        if device.revoked {
            return Err(Failure::signed_out());
        }
        let now = state.now();
        if device.last_used_at.is_none_or(|at| now - at >= MINUTE) {
            let id = device.id.clone();
            state
                .db
                .write(move |tx| devices::touch(tx, &id, now))
                .await?;
        }
        Ok(device)
    }
}

/// Refuses a device paired without `scope`.
pub fn allow(device: &Device, scope: Scope) -> Answered<()> {
    if device.scopes.contains(&scope) {
        return Ok(());
    }
    Err(Failure::new(
        StatusCode::FORBIDDEN,
        "scope",
        format!(
            "This device was paired without the {} scope.",
            scope.as_str()
        ),
    ))
}

async fn pair(
    State(state): State<AppState>,
    Body(request): Body<PairRequest>,
) -> Answered<Json<Paired>> {
    let now = state.now();
    let host_name = state.repo().host.name.clone();
    let paired = state
        .db
        .write(move |tx| devices::redeem(tx, &request, &host_name, now))
        .await?;
    paired.map(Json).ok_or_else(|| {
        Failure::new(
            StatusCode::FORBIDDEN,
            "pair_refused",
            "That code is wrong, used or expired. Make a new one with ctl pair on the host.",
        )
    })
}

async fn host(device: Device, State(state): State<AppState>) -> Answered<Json<HostInfo>> {
    allow(&device, Scope::Read)?;
    Ok(Json(HostInfo {
        name: state.repo().host.name.clone(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        api_version: API_VERSION,
        features: FEATURES
            .iter()
            .copied()
            .chain(state.0.phone.get().map(|_| "phones"))
            .chain(state.0.phone.get().filter(|url| url.is_public()).map(|_| "phones_public"))
            .map(str::to_string)
            .collect(),
        backends: state.repo().host.backends.keys().cloned().collect(),
    }))
}

async fn phones(device: Device, State(state): State<AppState>) -> Answered<Json<PhoneList>> {
    allow(&device, Scope::Read)?;
    let rows = state.db.read(devices::list).await?;
    let phones = rows
        .into_iter()
        .filter(|d| d.kind == Kind::Phone.as_str() && d.revoked_at.is_none())
        .map(|d| PhoneView {
            id: d.id,
            name: d.name,
            platform: d.platform,
            paired_at: rfc3339(d.paired_at),
            last_used_at: d.last_used_at.map(rfc3339),
        })
        .collect();
    Ok(Json(PhoneList { phones }))
}

/// Why no link is made while the internet reaches the phone page.
pub(crate) const PAIR_AT_HOME: &str =
    "The phone page is public, and no phone pairs with it then. Set phone.public in host.json to \
     false, restart the host, pair the phone, and set it back.";

async fn phone_code(
    device: Device,
    State(state): State<AppState>,
    Body(request): Body<PhoneCodeRequest>,
) -> Answered<Json<PhoneCode>> {
    allow(&device, Scope::Approve)?;
    let Some(url) = state.0.phone.get() else {
        return Err(Failure::conflict(
            "no_phone_page",
            "This host serves no phone page; host.json's phone turns it on when the host starts.",
        ));
    };
    if url.is_public() {
        return Err(Failure::conflict("phone_page_public", PAIR_AT_HOME));
    }
    let now = state.now();
    // A phone approves irreversible actions with its passkey, so pairing one takes what approving
    // one here does.
    let made = state
        .db
        .write(move |tx| {
            Ok(match devices::check_pin(tx, &device.id, request.pin.as_deref(), now)? {
                devices::Pin::Right => {
                    Ok(devices::create_phone_code(tx, request.device.as_deref(), now)?)
                }
                other => Err(other),
            })
        })
        .await?;
    let code = made.map_err(|pin| {
        let none = "No link was made; ctl pair --phone on the server makes one too.";
        pin_refused(pin, "A phone is paired", none)
    })?;
    Ok(Json(PhoneCode {
        link: url.pairing_link(&code),
        expires_at: rfc3339(now + devices::CODE_LIFETIME),
    }))
}

async fn sign_phone_out(
    device: Device,
    State(state): State<AppState>,
    Segment(id): Segment,
) -> Answered<StatusCode> {
    allow(&device, Scope::Chat)?;
    let (now, phone) = (state.now(), id.clone());
    let known = state
        .db
        .write(move |tx| {
            let known = devices::list(tx)?
                .iter()
                .any(|d| d.id == phone && d.kind == Kind::Phone.as_str());
            if known {
                devices::revoke(tx, &phone, now)?;
            }
            Ok(known)
        })
        .await?;
    if !known {
        return Err(Failure::not_found(&format!("phone {id}")));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn bots(device: Device, State(state): State<AppState>) -> Answered<Json<BotList>> {
    allow(&device, Scope::Read)?;
    let repo = state.repo();
    let bots = state.db.read(move |conn| views::bots(conn, &repo)).await?;
    Ok(Json(BotList { bots }))
}

async fn schedules(
    device: Device,
    State(state): State<AppState>,
) -> Answered<Json<codescope_bots_proto::api::ScheduleList>> {
    allow(&device, Scope::Read)?;
    let repo = state.repo();
    let schedules = state.db.read(move |conn| views::schedules(conn, &repo)).await?;
    Ok(Json(codescope_bots_proto::api::ScheduleList { schedules }))
}

async fn usage(device: Device, State(state): State<AppState>) -> Answered<Json<Usage>> {
    allow(&device, Scope::Read)?;
    let now = state.now();
    let without_reading = state.repo().host.background_without_reading;
    let usage = state
        .db
        .read(move |conn| {
            let governor = crate::governor::load(conn)?;
            let view = crate::governor::view(&governor, now);
            let mut usage: Usage = serde_json::from_value(view)?;
            usage.background_without_reading = without_reading;
            usage.bots = crate::governor::shares(conn, governor.reading.as_ref())?
                .into_iter()
                .map(|(bot, five_hour, seven_day)| UsageShare { bot, five_hour, seven_day })
                .collect();
            usage.held = crate::governor::held(conn)?
                .into_iter()
                .map(|held| HeldWake {
                    wake: wake_ref(held.wake),
                    case: case_ref(held.case),
                    bot: held.bot,
                    priority: held.priority,
                    why: held.why,
                })
                .collect();
            Ok(usage)
        })
        .await?;
    Ok(Json(usage))
}

async fn connectors(
    device: Device,
    State(state): State<AppState>,
) -> Answered<Json<ConnectorList>> {
    allow(&device, Scope::Read)?;
    let repo = state.repo();
    let last = state.db.read(views::last_events).await?;
    let connectors = repo
        .connectors
        .iter()
        .map(|(name, connector)| {
            let status = state.connectors.of(name);
            let reconciles = connector.reconciles();
            let problems: BTreeMap<String, String> = status
                .problems
                .iter()
                .filter(|(part, _)| reconciles || **part != Part::Reconcile)
                .map(|(part, why)| (part.as_str().to_string(), why.clone()))
                .collect();
            ConnectorView {
                name: name.clone(),
                kind: connector.kind().to_string(),
                ok: problems.is_empty(),
                problems,
                last_event_at: last.get(name).map(|at| rfc3339(*at)),
                reconciled_at: status.reconciled_at.filter(|_| reconciles).map(rfc3339),
            }
        })
        .collect();
    Ok(Json(ConnectorList { connectors }))
}

async fn bot(
    device: Device,
    State(state): State<AppState>,
    Segment(id): Segment,
) -> Answered<Json<BotDetail>> {
    allow(&device, Scope::Read)?;
    let repo = state.repo();
    let lookup = id.clone();
    state
        .db
        .read(move |conn| views::bot_detail(conn, &repo, &lookup))
        .await?
        .map(Json)
        .ok_or_else(|| Failure::not_found(&format!("bot {id}")))
}

async fn pause(device: Device, state: State<AppState>, id: Segment) -> Answered<StatusCode> {
    set_paused(device, state, id, true).await
}

async fn resume(device: Device, state: State<AppState>, id: Segment) -> Answered<StatusCode> {
    set_paused(device, state, id, false).await
}

async fn set_paused(
    device: Device,
    State(state): State<AppState>,
    Segment(id): Segment,
    paused: bool,
) -> Answered<StatusCode> {
    allow(&device, Scope::Chat)?;
    if !state.repo().bots.contains_key(&id) {
        return Err(Failure::not_found(&format!("bot {id}")));
    }
    let now = state.now();
    state
        .db
        .write(move |tx| wakes::set_paused(tx, &id, paused, now))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn new_bot(
    device: Device,
    State(state): State<AppState>,
    Body(asked): Body<NewBot>,
) -> Answered<(StatusCode, Json<BotMade>)> {
    allow(&device, Scope::Approve)?;
    let name = newborn::name(&asked.name).map_err(|why| Failure::bad(format!("{why}.")))?;
    let note = match asked.note.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(note) => Some(message_text(note)?),
    };
    let request = message_id(&device, asked.client_id.as_deref())?;
    let born = Newborn { name, purpose: None, by_default: asked.by_default };
    to_the_end(make_bot(device, state, born, note, request)).await
}

/// Runs `work` to its end, also when the device that asked for it hangs up halfway.
async fn to_the_end<T: Send + 'static>(
    work: impl Future<Output = Answered<T>> + Send + 'static,
) -> Answered<T> {
    tokio::spawn(work).await.map_err(|error| Failure::from(anyhow::Error::from(error)))?
}

async fn make_bot(
    device: Device,
    state: AppState,
    born: Newborn,
    note: Option<String>,
    request: String,
) -> Answered<(StatusCode, Json<BotMade>)> {
    let _turn = state.bots.lock().await;
    let (repo, made) = (state.repo(), router::made_id(&request));
    let (before, taken) = state
        .db
        .read(move |conn| Ok((views::made_bot(conn, &made)?, newborn::taken(conn, &repo)?)))
        .await?;
    if let Some(before) = before {
        return Ok((StatusCode::CREATED, Json(before)));
    }
    let change = newborn::make(born, taken, &by(&device), &request);
    let id = state.change_repo(change).await?.map_err(Failure::refused)?.bot;
    let (repo, now) = (state.repo(), state.now());
    let Some(bot) = repo.bots.get(&id) else {
        return Err(Failure::refused(publish::Refused::not_served()));
    };
    let name = bot.config.name.clone();
    let made = router::made_id(&request);
    let subject = format!("codescope:{made}");
    let first = note.map(|note| {
        owner_message(&device, made, subject.clone(), Some(id.clone()), note, now)
    });
    let made = state
        .db
        .write(move |tx| {
            router::introduce(tx, &repo, &id, &name, &request, &subject, "", now)?;
            if let Some(first) = &first {
                router::route(tx, &repo, first, Some("codescope"), now)?;
            }
            views::made_bot(tx, &router::made_id(&request))
        })
        .await?
        .ok_or_else(|| Failure::from(anyhow::anyhow!("the new bot has no chat")))?;
    Ok((StatusCode::CREATED, Json(made)))
}

async fn remove_bot(
    device: Device,
    State(state): State<AppState>,
    Segment(id): Segment,
) -> Answered<StatusCode> {
    allow(&device, Scope::Approve)?;
    to_the_end(take_away(device, state, id)).await
}

async fn take_away(device: Device, state: AppState, id: String) -> Answered<StatusCode> {
    let _turn = state.bots.lock().await;
    let repo = state.repo();
    let Some(bot) = repo.bots.get(&id) else {
        return Err(Failure::not_found(&format!("bot {id}")));
    };
    if repo.owner.default_bot.as_ref() == Some(&id) {
        return Err(Failure::conflict(
            "default_bot",
            format!(
                "{} takes the messages that name no bot. Name another in owner.json first.",
                bot.config.name
            ),
        ));
    }
    let by = by(&device);
    let (held, whose) = (id.clone(), by.clone());
    state
        .db
        .write(move |tx| newborn::hold(tx, &held, &whose))
        .await?
        .map_err(Failure::refused)?;
    let removed = state.change_repo(newborn::remove(&id, &bot.config.name, &by)).await;
    let (now, there) = (state.now(), state.repo().bots.contains_key(&id));
    // Whether a push that failed came through, the sync finds out.
    let stays = there && !matches!(&removed, Ok(Err(refused)) if refused.code == "not_served");
    state
        .db
        .write(move |tx| match (there, stays) {
            (false, _) => newborn::gone(tx, &id, &by, now),
            (true, true) => newborn::let_go(tx, &id),
            (true, false) => Ok(()),
        })
        .await?;
    removed?.map_err(Failure::refused)?;
    if there {
        return Err(Failure::refused(publish::Refused::not_served()));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CaseQuery {
    bot: Option<String>,
    status: Option<String>,
    before: Option<String>,
    limit: Option<usize>,
}

async fn list_cases(
    device: Device,
    State(state): State<AppState>,
    Params(query): Params<CaseQuery>,
) -> Answered<Json<CasePage>> {
    allow(&device, Scope::Read)?;
    let mut statuses = Vec::new();
    for name in query.status.iter().flat_map(|s| s.split(',')) {
        let status = CaseStatus::parse(name.trim())
            .ok_or_else(|| Failure::bad(format!("{name:?} is not a case status")))?;
        statuses.push(status);
    }
    let before = match query.before.as_deref() {
        None => None,
        Some(text) => Some(
            parse_ref("c", text).ok_or_else(|| Failure::bad(format!("{text:?} is not a case")))?,
        ),
    };
    let filter = CaseFilter {
        bot: query.bot,
        statuses,
        before,
        limit: query.limit.unwrap_or(50).clamp(1, 200),
    };
    let page = state
        .db
        .read(move |conn| views::cases(conn, &filter))
        .await?;
    Ok(Json(page))
}

fn case_id(text: &str) -> Answered<i64> {
    parse_ref("c", text).ok_or_else(|| Failure::not_found(&format!("case {text}")))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TimelineQuery {
    before: Option<String>,
    limit: Option<usize>,
}

async fn case(
    device: Device,
    State(state): State<AppState>,
    Segment(text): Segment,
    Params(query): Params<TimelineQuery>,
) -> Answered<Json<CaseDetail>> {
    allow(&device, Scope::Read)?;
    let id = case_id(&text)?;
    let before = match query.before.as_deref() {
        None => None,
        Some(text) => Some(
            text.parse::<i64>()
                .map_err(|_| Failure::bad(format!("{text:?} is not a timeline entry")))?,
        ),
    };
    let limit = query.limit.unwrap_or(200).clamp(1, 1_000);
    let detail = state
        .db
        .read(move |conn| {
            let Some(case) = views::case(conn, id)? else {
                return Ok(None);
            };
            let (timeline, older) = views::timeline(conn, id, before, limit)?;
            Ok(Some(CaseDetail { case, timeline, older }))
        })
        .await?;
    detail
        .map(Json)
        .ok_or_else(|| Failure::not_found(&format!("case {text}")))
}

fn message_text(text: &str) -> Answered<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(Failure::bad("A message needs some text."));
    }
    if trimmed.chars().count() > MAX_TEXT {
        return Err(Failure::bad(format!(
            "A message is at most {MAX_TEXT} characters."
        )));
    }
    Ok(trimmed.to_string())
}

fn message_id(device: &Device, client_id: Option<&str>) -> Answered<String> {
    let own = match client_id {
        Some(id) => {
            let fits = !id.is_empty()
                && id.len() <= 100
                && id.bytes().all(|b| b.is_ascii_graphic() && b != b'/');
            if !fits {
                return Err(Failure::bad(
                    "client_id is 1 to 100 printable ASCII characters without /.",
                ));
            }
            id.to_string()
        }
        None => devices::random_hex(8)?,
    };
    Ok(format!("{}/{own}", device.id))
}

fn owner_message(
    device: &Device,
    id: String,
    subject: String,
    to: Option<String>,
    text: String,
    now: Millis,
) -> Event {
    Event {
        id,
        connector: "codescope".into(),
        kind: "message".into(),
        subject,
        actor: Some(json!({ "codescope": device.id, "device": device.name })),
        to,
        occurred_at: rfc3339(now),
        title: String::new(),
        body: text,
        data: json!({}),
    }
}

fn posted(conn: &Connection, event: &Event, routed: Routed, now: Millis) -> anyhow::Result<Posted> {
    let (case, wake) = match routed {
        Routed::Unmatched { case, .. } => (case, None),
        Routed::Delivered { deliveries, .. } => {
            let first = deliveries.into_iter().find_map(|d| Some((d.case?, d.wake)));
            first.ok_or_else(|| anyhow::anyhow!("an owner's message found no case"))?
        }
        Routed::Duplicate => {
            let earlier = store::optional_i64(
                conn,
                "SELECT ce.case_id FROM case_events ce JOIN events e ON e.id = ce.event_id
                 WHERE e.connector = ?1 AND e.external_id = ?2 ORDER BY ce.case_id LIMIT 1",
                params![event.connector, event.id],
            )?;
            let case = match earlier {
                Some(case) => case,
                None => cases::host_case(conn, now)?,
            };
            (case, None)
        }
    };
    Ok(Posted {
        case: case_ref(case),
        wake: wake.map(wake_ref),
    })
}

async fn new_chat(
    device: Device,
    State(state): State<AppState>,
    Body(chat): Body<NewChat>,
) -> Answered<(StatusCode, Json<Posted>)> {
    allow(&device, Scope::Chat)?;
    if !state.repo().bots.contains_key(&chat.bot) {
        return Err(Failure::not_found(&format!("bot {}", chat.bot)));
    }
    let text = message_text(&chat.text)?;
    let id = message_id(&device, chat.client_id.as_deref())?;
    let now = state.now();
    let event = owner_message(
        &device,
        id.clone(),
        format!("codescope:chat/{id}"),
        Some(chat.bot),
        text,
        now,
    );
    let repo = state.repo();
    let posted = state
        .db
        .write(move |tx| {
            let routed = router::route(tx, &repo, &event, Some("codescope"), now)?;
            posted(tx, &event, routed, now)
        })
        .await?;
    Ok((StatusCode::CREATED, Json(posted)))
}

async fn message(
    device: Device,
    State(state): State<AppState>,
    Segment(text): Segment,
    Body(message): Body<NewMessage>,
) -> Answered<(StatusCode, Json<Posted>)> {
    allow(&device, Scope::Chat)?;
    let case = case_id(&text)?;
    let body = message_text(&message.text)?;
    let id = message_id(&device, message.client_id.as_deref())?;
    let now = state.now();
    let event = owner_message(&device, id, codescope_subject(case), None, body, now);
    let repo = state.repo();
    let posted = state
        .db
        .write(move |tx| {
            let Some(found) = cases::get(tx, case)? else {
                return Ok(Err(Failure::not_found(&format!("case {text}"))));
            };
            if is_gone(&repo, &found) {
                return Ok(Err(Failure::bot_gone()));
            }
            let routed = router::route(tx, &repo, &event, Some("codescope"), now)?;
            posted(tx, &event, routed, now).map(Ok)
        })
        .await??;
    Ok((StatusCode::ACCEPTED, Json(posted)))
}

/// Why a PIN did not do. `what` happens only with one, and `so` says what did not now.
fn pin_refused(pin: devices::Pin, what: &str, so: &str) -> Failure {
    let (code, why) = match pin {
        devices::Pin::SignedOut => return Failure::signed_out(),
        devices::Pin::NotSet => (
            "pin",
            format!(
                "{what} only with a PIN, and this device was paired without one: pair it again \
                 with ctl pair --pin."
            ),
        ),
        devices::Pin::Locked => (
            "pin_locked",
            "Too many wrong PINs: this device approves nothing irreversible until it is paired \
             again."
                .to_string(),
        ),
        devices::Pin::Right | devices::Pin::Wrong(_) => {
            let left = if let devices::Pin::Wrong(left) = pin { left } else { 0 };
            (
                "pin_wrong",
                format!(
                    "That is not this device's PIN; {left} more wrong and it approves nothing \
                     irreversible until it is paired again."
                ),
            )
        }
    };
    Failure::new(StatusCode::FORBIDDEN, code, format!("{why} {so}"))
}

fn by(device: &Device) -> String {
    format!("{}:{}", device.kind.as_str(), device.id)
}

async fn resolve(
    device: Device,
    State(state): State<AppState>,
    Segment(text): Segment,
) -> Answered<StatusCode> {
    allow(&device, Scope::Chat)?;
    let id = case_id(&text)?;
    let (by, now) = (by(&device), state.now());
    let kind = state
        .db
        .write(move |tx| {
            let Some(case) = cases::get(tx, id)? else {
                return Ok(None);
            };
            if case.kind != CaseKind::Host {
                cases::resolve(tx, id, &by, now)?;
            }
            Ok(Some(case.kind))
        })
        .await?;
    match kind {
        None => Err(Failure::not_found(&format!("case {text}"))),
        Some(CaseKind::Host) => Err(Failure::conflict(
            "host_case",
            "The host's own case never closes.",
        )),
        Some(_) => Ok(StatusCode::NO_CONTENT),
    }
}

async fn reopen(
    device: Device,
    State(state): State<AppState>,
    Segment(text): Segment,
) -> Answered<StatusCode> {
    allow(&device, Scope::Chat)?;
    let id = case_id(&text)?;
    let (by, now, repo) = (by(&device), state.now(), state.repo());
    state
        .db
        .write(move |tx| {
            let Some(found) = cases::get(tx, id)? else {
                return Ok(Err(Failure::not_found(&format!("case {text}"))));
            };
            if is_gone(&repo, &found) {
                return Ok(Err(Failure::bot_gone()));
            }
            cases::reopen(tx, id, &by, now)?;
            Ok(Ok(StatusCode::NO_CONTENT))
        })
        .await?
}

/// Whether the bot of `case` is no longer in the bots repo.
fn is_gone(repo: &Repo, case: &cases::Case) -> bool {
    case.kind != CaseKind::Host && !repo.bots.contains_key(&case.bot)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AskQuery {
    status: Option<String>,
    case: Option<String>,
    before: Option<String>,
    limit: Option<usize>,
}

async fn asks(
    device: Device,
    State(state): State<AppState>,
    Params(query): Params<AskQuery>,
) -> Answered<Json<AskList>> {
    allow(&device, Scope::Read)?;
    let status = match query.status.as_deref() {
        None => Some(AskStatus::Open),
        Some("all") => None,
        Some(name) => Some(
            AskStatus::parse(name)
                .ok_or_else(|| Failure::bad(format!("{name:?} is not an ask status")))?,
        ),
    };
    let case = match query.case.as_deref() {
        None => None,
        Some(text) => Some(case_id(text)?),
    };
    let before = match query.before.as_deref() {
        None => None,
        Some(text) => Some(
            parse_ref("a", text).ok_or_else(|| Failure::bad(format!("{text:?} is not an ask")))?,
        ),
    };
    let filter = AskFilter {
        status,
        case,
        before,
        limit: query.limit.unwrap_or(100).clamp(1, 500),
    };
    let asks: AskList = state
        .db
        .read(move |conn| views::asks(conn, &filter))
        .await?;
    Ok(Json(asks))
}

enum Answering {
    Done,
    Missing,
    Closed(String),
    UnknownOption,
    NeedsApprove,
    NeedsFingerprint,
    AtDesk,
    NotShown,
    Pin(devices::Pin),
    Expired(String),
    Connect(Box<Connecting>),
    /// A key came for what takes none.
    NoKey,
    Unready(String, String),
    /// The host is committing what the bot proposed to be.
    Applying,
    /// The approval says nothing of the rights the bot asks for.
    Unticked,
    /// It names a right that the proposal does not ask for, or the option takes none.
    OtherRight(String),
    /// The proposal is a list of so many, and the approval does not say which of them, or names
    /// one that is not there.
    WhichItems(usize),
    /// The answer picks items of what is no list.
    NoList,
    /// The owner approved who the bot is; the host commits that next.
    Become(Box<Becoming>),
    /// The owner approved a new bot; the host makes it next.
    Make(Box<Becoming>),
}

/// An approval of a form that connects a service, with the key that was typed.
struct Connecting {
    ask: i64,
    proposal: proposals::Open,
    body: serde_json::Value,
    key: Option<String>,
    answer: Answer,
    channel: &'static str,
    via: String,
}

/// An approval of who a bot is, or of a new one, on its way into the bots repo.
struct Becoming {
    ask: i64,
    proposal: proposals::Open,
    body: serde_json::Value,
    ticked: std::collections::BTreeSet<String>,
    answer: Answer,
    channel: &'static str,
    via: String,
}

enum Revising {
    /// The proposal as the ask shows it, and the owner's draft to copy into Drafts, if any.
    Done(serde_json::Value, Option<Box<Mirror>>),
    Missing,
    Closed(String),
    NoProposal,
    Settled(String, String),
    Gone(String),
    Refused(String),
}

/// A draft the owner edited, for its copy in the mailbox's Drafts folder.
struct Mirror {
    mailbox: crate::connectors::Mailbox,
    case: i64,
    version: i64,
    bytes: Vec<u8>,
}

/// The owner's edit of the proposal on an ask: a new proposal on the same option, with its own
/// hash, checked again for an `ansible` action, in place of the old one. For a `mail.send`, the
/// edit is the draft's text: the host keeps it as the case's next draft and proposes sending it.
async fn revise(
    device: Device,
    State(state): State<AppState>,
    Segment(text): Segment,
    Body(request): Body<codescope_bots_proto::api::ReviseRequest>,
) -> Answered<Json<serde_json::Value>> {
    allow(&device, Scope::Approve)?;
    let id = parse_ref("a", &text).ok_or_else(|| Failure::not_found(&format!("ask {text}")))?;
    if request.text.is_some() && !request.input.is_null() {
        return Err(Failure::bad("An edit takes a draft's text or a proposal's input, not both."));
    }
    let (repo, via, now) = (state.repo(), by(&device), state.now());
    let outcome = state
        .db
        .write(move |tx| {
            let Some(asked) = cases::ask_state(tx, id)? else {
                return Ok(Revising::Missing);
            };
            if asked.status != AskStatus::Open {
                return Ok(Revising::Closed(asked.status.as_str().to_string()));
            }
            let Some((old, option, action_id, status)) = proposals::newest(tx, id)? else {
                return Ok(Revising::NoProposal);
            };
            let name = proposals::proposal_ref(old);
            if !matches!(status.as_str(), "open" | "checking" | "check_failed") {
                return Ok(Revising::Settled(name, status));
            }
            let body = proposals::body(tx, old)?;
            if proposals::items_in(&body).is_some() {
                return Ok(Revising::Refused(
                    "a list is not edited: leave out what is wrong, and tell the bot".to_string(),
                ));
            }
            let Some(action) = repo.actions.get(&action_id) else {
                return Ok(Revising::Gone(action_id));
            };
            let sends = matches!(
                action.runner,
                crate::actions::Runner::Mail { op: crate::actions::MailOp::Send }
            );
            if request.text.is_some() && !sends {
                return Ok(Revising::Refused(format!(
                    "a text edits only the draft a mail.send sends; edit the input of {action_id}"
                )));
            }
            if sends && request.text.is_none() {
                return Ok(Revising::Refused(
                    "a mail.send sends the case's draft: edit its text".to_string(),
                ));
            }
            // A send's input is empty: what it sends is the draft, which the text replaces.
            let input = if sends { json!({}) } else { request.input.clone() };
            let resolved = match action.resolve(&input) {
                Ok(resolved) => resolved,
                Err(why) => return Ok(Revising::Refused(why)),
            };
            let case_id: i64 =
                tx.query_row("SELECT case_id FROM asks WHERE id = ?1", [id], |r| r.get(0))?;
            let Some(case) = cases::get(tx, case_id)? else {
                return Ok(Revising::Missing);
            };
            let Some(bot) = repo.bots.get(&case.bot) else {
                return Ok(Revising::Refused(format!("the bots repo has no bot {}", case.bot)));
            };
            let decision = crate::actions::decide(&bot.config, action, &resolved, case.tainted);
            if decision.policy == crate::actions::Policy::Never {
                return Ok(Revising::Refused(format!("{}, so it never runs", decision.why)));
            }
            let made =
                crate::connection::call::made_before(tx, action, &resolved, case.id, now)?;
            if let Err(why) = made {
                return Ok(Revising::Refused(why));
            }
            let mut mirror = None;
            if let Some(draft) = &request.text {
                if let Err(why) = crate::actions::check_text(draft) {
                    return Ok(Revising::Refused(format!("the draft {why}")));
                }
                let shown: Option<i64> = tx.query_row(
                    "SELECT json_extract(body, '$.mail.draft') FROM proposals WHERE id = ?1",
                    [old],
                    |r| r.get(0),
                )?;
                let Some(shown) = shown else {
                    return Ok(Revising::Refused(format!("{name} shows no draft to edit")));
                };
                // A refusal after this takes the edit back: only a proposal makes it the draft.
                tx.execute_batch("SAVEPOINT draft_edit")?;
                let (saved, mailbox, bytes) =
                    match crate::drafts::edit(tx, &repo, case.id, shown, draft, now)? {
                        Ok(edited) => edited,
                        Err(why) => return Ok(Revising::Refused(why)),
                    };
                let version = saved.version;
                mirror = Some(Box::new(Mirror { mailbox, case: case.id, version, bytes }));
            }
            let undo = |why: String| -> anyhow::Result<Revising> {
                if mirror.is_some() {
                    tx.execute_batch("ROLLBACK TO draft_edit; RELEASE draft_edit")?;
                }
                Ok(Revising::Refused(why))
            };
            let mail = match crate::tools::mail_of(tx, &repo, action, case.id, now)? {
                Ok(mail) => mail,
                Err(why) => return undo(why),
            };
            let ticket = match crate::tools::ticket_of(tx, &repo, action, &resolved, case.id)? {
                Ok(ticket) => ticket,
                Err(why) => return undo(why),
            };
            if mirror.is_some() {
                tx.execute_batch("RELEASE draft_edit")?;
            }
            let proposed = crate::tools::Proposed {
                option,
                action,
                resolved: crate::tools::What::One(Box::new(resolved)),
                bots_commit: repo.commit.as_deref(),
                source: crate::tools::source_of(&repo, action).map(|(n, s, _)| (n, s)),
                mail,
                ticket,
            };
            let put = crate::tools::put_proposal(tx, id, case.id, &case.bot, None, &proposed, now)?;
            proposals::revise(tx, old, put.proposal, &via, now)?;
            cases::timeline(
                tx,
                case.id,
                "revision",
                json!({ "ask": store::ask_ref(id), "from": name,
                        "to": proposals::proposal_ref(put.proposal), "via": via,
                        "input": input, "draft": mirror.as_ref().map(|m| m.version) }),
                now,
            )?;
            Ok(Revising::Done(proposals::of_ask(tx, id)?.unwrap_or_default(), mirror))
        })
        .await?;
    match outcome {
        Revising::Done(proposal, mirror) => {
            state.sync_now();
            if let Some(mirror) = mirror {
                tokio::spawn(mirror_draft(state.clone(), mirror));
            }
            Ok(Json(json!({ "proposal": proposal })))
        }
        Revising::Missing => Err(Failure::not_found(&format!("ask {text}"))),
        Revising::Closed(status) => Err(Failure::conflict(
            "ask_closed",
            format!("Ask {text} is {status} already."),
        )),
        Revising::NoProposal => Err(Failure::conflict(
            "no_proposal",
            format!("Ask {text} carries no proposal to edit."),
        )),
        Revising::Settled(name, status) => Err(Failure::conflict(
            "proposal_settled",
            format!("{name} is {status}; only an open proposal can be edited."),
        )),
        Revising::Gone(action) => Err(Failure::conflict(
            "action_gone",
            format!("actions.json no longer has {action}, so the proposal cannot be edited."),
        )),
        Revising::Refused(why) => Err(Failure::bad(format!("That edit cannot run: {why}."))),
    }
}

/// Copies the owner's draft into the mailbox's Drafts folder, in place of the one before, and
/// records how that went; a failed copy leaves the draft as it is.
async fn mirror_draft(state: AppState, mirror: Box<Mirror>) {
    let Mirror { mailbox, case, version, bytes } = *mirror;
    let error = match state.secrets_dir() {
        Some(secrets) => {
            let copy = crate::drafts::mirror_current(
                &state, &secrets, &mailbox, case, version, &bytes,
            );
            // None: replaced or sent before its turn, so it has no copy to keep.
            match copy.await {
                Some(copy) => copy.err().map(|error| format!("{error:#}")),
                None => return,
            }
        }
        None => Some("the host has no secret store to log in with".to_string()),
    };
    if let Some(why) = &error {
        // Nobody waits on the copy: the owner's edit is saved and sends without it.
        eprintln!("codescope-bots: c_{case}'s draft {version} is not in Drafts: {why}");
    }
    let now = state.now();
    let recorded = state
        .db
        .write(move |tx| crate::drafts::mirrored(tx, case, version, error.as_deref(), now))
        .await;
    if let Err(error) = recorded {
        eprintln!("codescope-bots: recording a draft's copy: {error:#}");
    }
}

/// The bot `id` of the accepted bots repo, or a 404.
fn memory_bot(state: &AppState, id: &str) -> Result<(Arc<Repo>, String), Failure> {
    let repo = state.repo();
    let Some(bot) = repo.bots.get(id) else {
        return Err(Failure::not_found(&format!("bot {id}")));
    };
    let name = bot.config.name.clone();
    Ok((repo, name))
}

async fn memory_view(
    device: Device,
    State(state): State<AppState>,
    Segment(id): Segment,
) -> Answered<Json<MemoryView>> {
    allow(&device, Scope::Read)?;
    let (repo, _) = memory_bot(&state, &id)?;
    let view = state
        .db
        .read(move |conn| memory::owner::view(conn, &Git::new(&repo.root), &id))
        .await?;
    Ok(Json(view))
}

async fn memory_history(
    device: Device,
    State(state): State<AppState>,
    Segment(id): Segment,
) -> Answered<Json<MemoryHistory>> {
    allow(&device, Scope::Read)?;
    let (repo, _) = memory_bot(&state, &id)?;
    let history = state
        .db
        .read(move |_| memory::owner::history(&Git::new(&repo.root), &id))
        .await?;
    Ok(Json(history))
}

async fn memory_revert(
    device: Device,
    State(state): State<AppState>,
    Segment(id): Segment,
    Body(request): Body<RevertRequest>,
) -> Answered<Json<serde_json::Value>> {
    allow(&device, Scope::Approve)?;
    let (repo, _) = memory_bot(&state, &id)?;
    let (via, now, bot) = (by(&device), state.now(), id.clone());
    let asked = request.commit.clone();
    let reverted = state
        .db
        .write(move |tx| {
            let git = Git::new(&repo.root);
            let reverted = memory::owner::revert(&git, &bot, &asked, &via, now)?;
            if let Reverted::Done(commit) = &reverted {
                store::log(
                    tx,
                    now,
                    "memory.reverted",
                    json!({ "bot": bot, "reverts": asked, "commit": commit, "via": via }),
                )?;
            }
            Ok(reverted)
        })
        .await?;
    let commit: String = request.commit.chars().take(12).collect();
    match reverted {
        Reverted::Done(done) => {
            state.sync_now();
            Ok(Json(json!({ "commit": done })))
        }
        Reverted::Unchanged => Ok(Json(json!({ "commit": null }))),
        Reverted::Missing => Err(Failure::not_found(&format!("memory commit {commit}"))),
        Reverted::NotMemory => Err(Failure::conflict(
            "not_memory",
            format!("{commit} changes more than {id}'s memory, or is a merge; revert it in git."),
        )),
        Reverted::Touched(line) => Err(Failure::conflict(
            "changed_since",
            format!(
                "A later commit changed a line {commit} added, so undoing it alone would undo \
                 that too: {:?}",
                line.strip_prefix("- ").unwrap_or(&line)
            ),
        )),
    }
}

async fn memory_accept(
    device: Device,
    state: State<AppState>,
    id: Segment,
    request: Body<PendingRequest>,
) -> Answered<Json<PendingResults>> {
    settle_pending(device, state, id, request, true).await
}

async fn memory_reject(
    device: Device,
    state: State<AppState>,
    id: Segment,
    request: Body<PendingRequest>,
) -> Answered<Json<PendingResults>> {
    settle_pending(device, state, id, request, false).await
}

/// The most changes one accept or reject names.
const PENDING_MAX: usize = 50;

async fn settle_pending(
    device: Device,
    State(state): State<AppState>,
    Segment(id): Segment,
    Body(request): Body<PendingRequest>,
    accept: bool,
) -> Answered<Json<PendingResults>> {
    allow(&device, Scope::Approve)?;
    if request.pending.is_empty() || request.pending.len() > PENDING_MAX {
        return Err(Failure::bad(format!("Name 1 to {PENDING_MAX} pending changes.")));
    }
    let (repo, name) = memory_bot(&state, &id)?;
    let (via, now) = (by(&device), state.now());
    // One transaction per change: an accepted one is a commit in git at once, so a later one
    // that fails must not roll back the record of it.
    let mut results = Vec::new();
    for pending in request.pending {
        let (repo, id, name, via) = (repo.clone(), id.clone(), name.clone(), via.clone());
        let result = state
            .db
            .write(move |tx| {
                let git = Git::new(&repo.root);
                memory::owner::settle(tx, &git, &id, &name, &pending, accept, &via, now)
            })
            .await?;
        results.push(result);
    }
    if results.iter().any(|r| r.commit.is_some()) {
        state.sync_now();
    }
    Ok(Json(PendingResults { results }))
}

async fn answer(
    device: Device,
    State(state): State<AppState>,
    Segment(text): Segment,
    Body(request): Body<AnswerRequest>,
) -> Answered<StatusCode> {
    allow(&device, Scope::Chat)?;
    // All of it: between holding a proposal and carrying it out, no one else would let it go.
    to_the_end(give_answer(device, state, text, request)).await
}

/// The numbers of the items an answer ticks of a list of `of`, in order; `None` when it names
/// none, one twice, or one that is not there.
fn ticked_items(items: Option<Vec<usize>>, of: usize) -> Option<Vec<usize>> {
    let mut items = items.filter(|items| !items.is_empty())?;
    items.sort_unstable();
    let once = items.windows(2).all(|two| two[0] != two[1]);
    (once && items.iter().all(|number| (1..=of).contains(number))).then_some(items)
}

async fn give_answer(
    device: Device,
    state: AppState,
    text: String,
    request: AnswerRequest,
) -> Answered<StatusCode> {
    let id = parse_ref("a", &text).ok_or_else(|| Failure::not_found(&format!("ask {text}")))?;
    let (hash, approves) = (request.hash, device.scopes.contains(&Scope::Approve));
    let (rights, items) = (request.rights, request.items);
    let typed_key = request.key.map(|typed| typed.0);
    let (pin, device_id) = (request.pin, device.id.clone());
    let (on_phone, fingerprint) = (device.kind == Kind::Phone, device.fingerprint);
    // What cannot be taken back, who a bot is and what it is connected to are not answered over a
    // page the internet reaches.
    let in_public = on_phone && state.0.phone.get().is_some_and(PhoneUrl::is_public);
    let repo = state.repo();
    let answer = match (request.option, request.text) {
        (Some(key), None) => Answer::Option(key),
        (None, Some(words)) => Answer::Text(message_text(&words)?),
        _ => return Err(Failure::bad("Answer with either option or text.")),
    };
    let (via, now) = (by(&device), state.now());
    let channel = device.kind.as_str();
    let outcome = state
        .db
        .write(move |tx| {
            let row = tx
                .query_row(
                    "SELECT status, options FROM asks WHERE id = ?1",
                    [id],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()?;
            let Some((status, options)) = row else {
                return Ok(Answering::Missing);
            };
            if status != AskStatus::Open.as_str() {
                return Ok(Answering::Closed(status));
            }
            if proposals::is_applying(tx, id)? {
                return Ok(Answering::Applying);
            }
            if let Answer::Option(key) = &answer {
                let options: Vec<codescope_bots_proto::AskOption> = serde_json::from_str(&options)?;
                if !options.iter().any(|o| &o.key == key) {
                    return Ok(Answering::UnknownOption);
                }
                if on_phone && (in_public || !fingerprint) && cases::throws_away(tx, id, key)? {
                    return Ok(match in_public {
                        true => Answering::AtDesk,
                        false => Answering::NeedsFingerprint,
                    });
                }
                // A proposal still being checked, or whose check failed, approves nothing, and
                // choosing its option does not answer the ask either.
                if let Some((proposal, status)) = proposals::unready(tx, id, key)? {
                    return Ok(Answering::Unready(proposals::proposal_ref(proposal), status));
                }
                // Choosing an option that carries a proposal approves it: only with the approve
                // scope, and only the bytes whose hash the device was shown.
                if let Some(proposal) = proposals::on_option(tx, id, key)? {
                    if !approves {
                        return Ok(Answering::NeedsApprove);
                    }
                    if hash.as_deref() != Some(proposal.hash.as_str()) {
                        return Ok(Answering::NotShown);
                    }
                    let body = proposals::body(tx, proposal.id)?;
                    let makes_a_bot = body["action"] == character::ACTION;
                    let is_form = crate::connection::is_form(&body["action"]);
                    let asks_for_one = body["action"] == chief::ACTION;
                    let for_the_desk = makes_a_bot || asks_for_one || is_form;
                    if in_public && (for_the_desk || proposal.effect == Effect::Irreversible) {
                        return Ok(Answering::AtDesk);
                    }
                    if on_phone && !fingerprint {
                        return Ok(Answering::NeedsFingerprint);
                    }
                    // On a phone the passkey stands in for the PIN.
                    if !on_phone && proposal.effect == Effect::Irreversible {
                        match devices::check_pin(tx, &device_id, pin.as_deref(), now)? {
                            devices::Pin::Right => {}
                            other => return Ok(Answering::Pin(other)),
                        }
                    }
                    let name = proposals::proposal_ref(proposal.id);
                    if now > proposal.valid_until {
                        proposals::expire(tx, &proposal, now)?;
                        let note = json!({ "expired": name });
                        cases::answer_ask_noting(tx, id, &answer, Some(note), &via, now)?;
                        return Ok(Answering::Expired(name));
                    }
                    if typed_key.is_some() && !is_form {
                        return Ok(Answering::NoKey);
                    }
                    let of = proposals::items_in(&body);
                    let ticked = match (of, items) {
                        (None, None) => None,
                        (None, Some(_)) => return Ok(Answering::NoList),
                        (Some(of), items) => match ticked_items(items, of) {
                            Some(ticked) => Some(ticked),
                            None => return Ok(Answering::WhichItems(of)),
                        },
                    };
                    if makes_a_bot {
                        let Some(rights) = &rights else {
                            return Ok(Answering::Unticked);
                        };
                        let ticked = match character::ticked(&body, rights) {
                            Ok(ticked) => ticked,
                            Err(other) => return Ok(Answering::OtherRight(other)),
                        };
                        proposals::start_applying(tx, proposal.id)?;
                        return Ok(Answering::Become(Box::new(Becoming {
                            ask: id,
                            proposal,
                            body,
                            ticked,
                            answer,
                            channel,
                            via,
                        })));
                    }
                    if asks_for_one && rights.is_none() {
                        proposals::start_applying(tx, proposal.id)?;
                        return Ok(Answering::Make(Box::new(Becoming {
                            ask: id,
                            proposal,
                            body,
                            ticked: Default::default(),
                            answer,
                            channel,
                            via,
                        })));
                    }
                    if is_form && rights.is_none() {
                        proposals::start_applying(tx, proposal.id)?;
                        return Ok(Answering::Connect(Box::new(Connecting {
                            ask: id,
                            proposal,
                            body,
                            key: typed_key,
                            answer,
                            channel,
                            via,
                        })));
                    }
                    if let Some(rights) = &rights {
                        let named = rights.first().cloned().unwrap_or_default();
                        return Ok(Answering::OtherRight(named));
                    }
                    let picked = ticked.as_deref().zip(of);
                    proposals::approve_items(tx, &proposal, picked, channel, &via, now)?;
                    let action = body["action"].as_str().and_then(|id| repo.actions.get(id));
                    let (runner, idempotent) =
                        action.map_or(("unknown", false), |a| (a.runner.kind(), a.idempotent));
                    let (case, bot): (i64, String) = tx.query_row(
                        "SELECT cases.id, cases.bot FROM asks JOIN cases ON cases.id = asks.case_id
                         WHERE asks.id = ?1",
                        [id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )?;
                    let queue = |body: &serde_json::Value| {
                        let proposal = Some(proposal.id);
                        let run = crate::runs::queue(
                            tx, case, &bot, None, proposal, body, runner, idempotent, now,
                        )?;
                        Ok::<_, anyhow::Error>(crate::runs::run_ref(run))
                    };
                    let mut note = match picked {
                        None => json!({ "approved": name, "run": queue(&body)? }),
                        Some((ticked, of)) => {
                            let runs = proposals::runs_of(&body, ticked);
                            let runs = runs.iter().map(queue).collect::<anyhow::Result<Vec<_>>>()?;
                            let left: Vec<usize> =
                                (1..=of).filter(|number| !ticked.contains(number)).collect();
                            json!({ "approved": name, "items": ticked, "runs": runs,
                                    "left_out": left })
                        }
                    };
                    // What the owner approved after an edit is their words: the bot is told
                    // which of its proposals they edited, so it does not take the result for
                    // something of its own.
                    let edited: Option<i64> = tx
                        .query_row(
                            "SELECT id FROM proposals WHERE ask_id = ?1 AND option = ?2
                             AND status = 'revised' ORDER BY id LIMIT 1",
                            params![id, key],
                            |row| row.get(0),
                        )
                        .optional()?;
                    if let Some(edited) = edited {
                        note["owner_edited"] = json!(proposals::proposal_ref(edited));
                        if let Some(draft) = body["mail"]["draft"].as_i64() {
                            note["draft"] = json!(draft);
                        }
                    }
                    cases::answer_ask_noting(tx, id, &answer, Some(note), &via, now)?;
                    return Ok(Answering::Done);
                }
            }
            if typed_key.is_some() {
                return Ok(Answering::NoKey);
            }
            if items.is_some() {
                return Ok(Answering::NoList);
            }
            cases::answer_ask(tx, id, &answer, &via, now)?;
            Ok(Answering::Done)
        })
        .await?;
    match outcome {
        Answering::Done => {
            state.drop_keys().await?;
            state.sync_now();
            Ok(StatusCode::NO_CONTENT)
        }
        Answering::Connect(connecting) => connect_it(state, *connecting).await,
        Answering::NoKey => Err(Failure::bad("That answer takes no key; nothing was changed.")),
        Answering::Become(becoming) => become_it(state, *becoming).await,
        Answering::Make(wanted) => make_it(state, *wanted).await,
        Answering::Applying => Err(Failure::conflict(
            "proposal_applying",
            format!("The host is carrying out the answer to ask {text} already."),
        )),
        Answering::Unticked => Err(Failure::bad(
            "That option gives a bot rights, so the answer says which in rights: an empty list \
             gives none.",
        )),
        Answering::WhichItems(of) => Err(Failure::bad(format!(
            "That option approves a list, so the answer says which of it in items: the number of \
             each, from 1 to {of}, once and at least one. Nothing was approved."
        ))),
        Answering::NoList => Err(Failure::bad("That answer takes no items; nothing was changed.")),
        Answering::OtherRight(right) => Err(Failure::bad(format!(
            "The proposal on ask {text} does not ask for the right {right:?}."
        ))),
        Answering::Missing => Err(Failure::not_found(&format!("ask {text}"))),
        Answering::Unready(name, status) if status == "checking" => Err(Failure::conflict(
            "proposal_checking",
            format!("The host is still checking {name}; its ask shows the check when it is done."),
        )),
        Answering::Unready(name, _) => Err(Failure::conflict(
            "proposal_check_failed",
            format!("The check of {name} failed, so it cannot be approved; the bot was told."),
        )),
        Answering::Closed(status) => Err(Failure::conflict(
            "ask_closed",
            format!("Ask {text} is {status} already."),
        )),
        Answering::UnknownOption => Err(Failure::bad(format!(
            "That is not one of the options of ask {text}."
        ))),
        Answering::NeedsApprove => Err(Failure::new(
            StatusCode::FORBIDDEN,
            "scope",
            "That option approves a proposal, and this device was paired without the approve \
             scope.",
        )),
        Answering::NeedsFingerprint => Err(Failure::fingerprint()),
        Answering::AtDesk => Err(Failure::new(
            StatusCode::FORBIDDEN,
            "at_desk",
            "That is answered in CodeScope while the internet reaches this page. Nothing was \
             changed.",
        )),
        Answering::NotShown => Err(Failure::conflict(
            "proposal_changed",
            format!(
                "That option approves a proposal; the answer must name the hash shown, and the \
                 proposal on ask {text} has another. Load the ask again."
            ),
        )),
        Answering::Pin(pin) => {
            Err(pin_refused(pin, "An irreversible action is approved", "Nothing was approved."))
        }
        Answering::Expired(name) => {
            state.sync_now();
            Err(Failure::conflict(
                "proposal_expired",
                format!(
                    "{name} could no longer be approved, so nothing runs; the bot is told and \
                     looks again."
                ),
            ))
        }
    }
}

/// Commits who the bot is, as the owner approved it, and answers its ask once the remote has the
/// commit. When that fails the ask stays open; when the bot's files changed since it asked, the
/// bot is told and looks again.
async fn become_it(state: AppState, it: Becoming) -> Answered<StatusCode> {
    let _turn = state.bots.lock().await;
    let name = proposals::proposal_ref(it.proposal.id);
    let change = character::change(it.body.clone(), it.ticked.clone(), &name, &it.via);
    let made = state.change_repo(change).await;
    let outdated = matches!(&made, Ok(Err(refused)) if refused.code == character::OUTDATED);
    let (done, now) = (matches!(&made, Ok(Ok(_))), state.now());
    state
        .db
        .write(move |tx| {
            if !done {
                proposals::stop_applying(tx, it.proposal.id)?;
            }
            if !done && !outdated {
                return Ok(());
            }
            let note = if done {
                proposals::approve(tx, &it.proposal, it.channel, &it.via, now)?;
                json!({ "approved": name, "rights": it.ticked,
                        "not_given": character::not_given(&it.body, &it.ticked) })
            } else {
                proposals::expire(tx, &it.proposal, now)?;
                json!({ "outdated": name })
            };
            answer_if_open(tx, it.ask, &it.answer, note, &it.via, now)
        })
        .await?;
    made?.map_err(Failure::refused)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Makes the bot another one proposed, as the owner approved it, opens its chat and answers the
/// ask. When that fails the ask stays open, and approving it again makes no second one; when a
/// bot of that name came meanwhile, the bot that asked is told.
async fn make_it(state: AppState, it: Becoming) -> Answered<StatusCode> {
    let _turn = state.bots.lock().await;
    let name = proposals::proposal_ref(it.proposal.id);
    // With its hash, as a new database of the host's counts from `p_1` again.
    let request = format!("proposal/{name}/{}", it.proposal.hash);
    let made = make_proposed(&state, &it, &request).await;
    let outdated = matches!(&made, Ok(Err(refused)) if refused.code == "bot_exists");
    let id = made.as_ref().ok().and_then(|made| made.as_ref().ok()).cloned();
    let (repo, now) = (state.repo(), state.now());
    state
        .db
        .write(move |tx| {
            let note = if let Some((id, called)) = id {
                let subject = format!("codescope:{}", router::made_id(&request));
                let told = chief::told(&repo, &it.body);
                router::introduce(tx, &repo, &id, &called, &request, &subject, &told, now)?;
                let made = views::made_bot(tx, &router::made_id(&request))?;
                proposals::approve(tx, &it.proposal, it.channel, &it.via, now)?;
                json!({ "approved": name, "made": made })
            } else {
                proposals::stop_applying(tx, it.proposal.id)?;
                if !outdated {
                    return Ok(());
                }
                proposals::expire(tx, &it.proposal, now)?;
                json!({ "outdated": name })
            };
            answer_if_open(tx, it.ask, &it.answer, note, &it.via, now)
        })
        .await?;
    made?.map_err(Failure::refused)?;
    Ok(StatusCode::NO_CONTENT)
}

/// The commit of [`make_it`]: the new bot's id and name.
async fn make_proposed(
    state: &AppState,
    it: &Becoming,
    request: &str,
) -> anyhow::Result<Result<(String, String), publish::Refused>> {
    let text = |key: &str| it.body[key].as_str().unwrap_or_default().to_string();
    let born =
        Newborn { name: text("name"), purpose: Some(text("purpose")), by_default: false };
    let repo = state.repo();
    let taken = state.db.read(move |conn| newborn::taken(conn, &repo)).await?;
    let change = newborn::make(born, taken, &it.via, request);
    let id = match state.change_repo(change).await? {
        Ok(made) => made.bot,
        Err(refused) => return Ok(Err(refused)),
    };
    let called = state.repo().bots.get(&id).map(|bot| bot.config.name.clone());
    Ok(called.map(|called| (id, called)).ok_or_else(publish::Refused::not_served))
}

impl AppState {
    /// The key to try on the connection in row `id` of `workings`: the one `typed`, or else the
    /// one given for it before, when it goes to the same place. Beside it, whether that very key
    /// failed there before.
    fn key_to_try(
        &self,
        id: i64,
        connection: &crate::connection::Connection,
        typed: Option<&str>,
    ) -> Result<(Option<String>, bool), String> {
        let origin = |url: &str| reqwest::Url::parse(url).ok().map(|url| url.origin());
        let keys = self.0.keys.lock().unwrap_or_else(PoisonError::into_inner);
        let held = keys.get(&id).filter(|held| origin(&held.url) == origin(&connection.url));
        let key = match (&connection.sign_in, typed, held) {
            (None, None, _) => None,
            (None, Some(_), _) => return Err("This service takes no key.".into()),
            (Some(_), Some(typed), _) => Some(working::checked_key(typed)?),
            (Some(_), None, Some(HeldKey { key: Some(key), .. })) => Some(key.clone()),
            (Some(_), None, _) => return Err("The form needs the key of this service.".into()),
        };
        let before = held.is_some_and(|held| held.failed && held.key == key);
        Ok((key, before))
    }

    fn hold_key(&self, id: i64, held: Option<HeldKey>) {
        let mut keys = self.0.keys.lock().unwrap_or_else(PoisonError::into_inner);
        match held {
            Some(held) => keys.insert(id, held),
            None => keys.remove(&id),
        };
    }

    /// How many keys wait in memory for their connection to be mended.
    #[cfg(test)]
    pub(crate) fn keys_held(&self) -> usize {
        self.0.keys.lock().unwrap().len()
    }

    /// Forgets the keys of what is no longer worked out.
    async fn drop_keys(&self) -> anyhow::Result<()> {
        if self.0.keys.lock().unwrap_or_else(PoisonError::into_inner).is_empty() {
            return Ok(());
        }
        let open = self.db.read(working::open).await?;
        let mut keys = self.0.keys.lock().unwrap_or_else(PoisonError::into_inner);
        keys.retain(|id, _| open.contains(id));
        Ok(())
    }

    /// Gives each key its name once its connection is there, and forgets those of what stopped.
    pub(crate) async fn settle_keys(&self) -> anyhow::Result<()> {
        if let Some(store) = self.secrets_dir() {
            keys::settle(&store, &self.repo(), self.now());
        }
        self.drop_keys().await
    }
}

/// Connects the service of an approved form: tries its reads with the key, and only when they
/// work keeps the key, commits the connection and answers the ask. A key the service does not
/// take, or no answer, leaves the form open; a request that is wrong goes back to be mended.
async fn connect_it(state: AppState, it: Connecting) -> Answered<StatusCode> {
    if it.body["action"] == mailbox::ACTION {
        return connect_mailbox(state, it).await;
    }
    let (ask, proposal) = (it.ask, it.proposal.id);
    let connection = working::connection_of(&it.body)?;
    let id = state.db.read(move |conn| working::of_ask(conn, ask)).await?.map(|it| it.id);
    let to_try = match id {
        Some(id) => state.key_to_try(id, &connection, it.key.as_deref()).map(|key| (id, key)),
        None => Err("The host no longer works this out.".into()),
    };
    let (id, (key, failed_before)) = match to_try {
        Ok(found) => found,
        Err(why) => {
            state.db.write(move |tx| proposals::stop_applying(tx, proposal)).await?;
            return Err(Failure::bad(why));
        }
    };
    let held = |failed| HeldKey { url: connection.url.clone(), key: key.clone(), failed };
    let title = &connection.title;
    let (code, says, why) = match working::try_reads(&it.body, &connection, key.as_deref()).await {
        Tried::Works(tried) => {
            let name = proposals::proposal_ref(proposal);
            let told = working::told(&it.body, &name, tried);
            let connector = Connector::Api(connection);
            return keep_it(state, it, Some(id), &connector, key, told).await;
        }
        Tried::Wrong(reads) => {
            state.hold_key(id, Some(held(false)));
            return mend_it(state, it, id, reads).await;
        }
        Tried::KeyRefused(why) => {
            ("key_refused", format!("{title} does not take this key. Check it and try again."), why)
        }
        Tried::Silent(why) => {
            ("no_answer", format!("{title} gives no answer. Try again in a while."), why)
        }
    };
    let (service, plain, now) = (title.clone(), why.plain, state.now());
    let note =
        move |tx: &rusqlite::Transaction<'_>| working::failed(tx, ask, &service, &plain, now);
    if failed_before {
        // The same key twice: the owner is sure of it, so it is the connection that is wrong.
        state.hold_key(id, Some(held(false)));
        state.db.write(note).await?;
        return mend_it(state, it, id, json!({ "all": why.full })).await;
    }
    state.hold_key(id, Some(held(true)));
    state
        .db
        .write(move |tx| {
            proposals::stop_applying(tx, proposal)?;
            note(tx)
        })
        .await?;
    Err(Failure::conflict(
        code,
        format!(
            "{says} When the same key fails once more, the host looks again at how this service \
             works. ({})",
            why.full
        ),
    ))
}

/// Connects the mailbox of an approved form: signs in with the password, and only when that works
/// keeps it, commits the mailbox and answers the ask. Otherwise the form stays open.
async fn connect_mailbox(state: AppState, it: Connecting) -> Answered<StatusCode> {
    let proposal = it.proposal.id;
    let its = mailbox::of(&it.body)?;
    let (code, why) = match mailbox::checked_password(it.key.as_deref()) {
        Err(why) => {
            state.db.write(move |tx| proposals::stop_applying(tx, proposal)).await?;
            return Err(Failure::bad(why));
        }
        Ok(password) => {
            let sends = it.body["sends"] == true;
            match mailbox::try_it(&its, &password, sends).await {
                mailbox::Tried::Works => {
                    let told = mailbox::told(&it.body, &proposals::proposal_ref(proposal));
                    let connector = Connector::Mail(its);
                    return keep_it(state, it, None, &connector, Some(password), told).await;
                }
                mailbox::Tried::Refused(why) => ("key_refused", why),
                mailbox::Tried::Silent(why) => ("no_answer", why),
            }
        }
    };
    let (ask, now) = (it.ask, state.now());
    let what = format!("The mailbox {}", it.body["title"].as_str().unwrap_or_default());
    state
        .db
        .write(move |tx| {
            proposals::stop_applying(tx, proposal)?;
            working::failed(tx, ask, &what, &why.plain, now)
        })
        .await?;
    Err(Failure::conflict(code, why.full))
}

/// Keeps `key` and commits what `it` connects as `connector`, which works, and tells the bot
/// `told`. `id` is its row in `workings`, for one that was worked out.
async fn keep_it(
    state: AppState,
    it: Connecting,
    id: Option<i64>,
    connector: &Connector,
    key: Option<String>,
    told: serde_json::Value,
) -> Answered<StatusCode> {
    let _turn = state.bots.lock().await;
    let name = proposals::proposal_ref(it.proposal.id);
    let (ask, proposal) = (it.ask, it.proposal.id);
    let waits = state.db.read(move |conn| {
        let open = cases::ask_state(conn, ask)?.is_some_and(|ask| ask.status == AskStatus::Open);
        Ok(open && (id.is_none() || working::is_asked(conn, ask)?))
    });
    if !waits.await? {
        return stopped(&state, proposal, id).await;
    }
    let store = state.secrets_dir();
    let called = it.body["name"].as_str().unwrap_or_default();
    let aside = match (&key, &store) {
        (None, _) => Ok(()),
        (Some(_), None) => Err("The host has no secret store".into()),
        (Some(key), Some(store)) => {
            keys::set_aside(store, &name, (called, connector), key, state.now())
        }
    };
    if let Err(why) = aside {
        state.db.write(move |tx| proposals::stop_applying(tx, proposal)).await?;
        let why = format!("{why}. Nothing is connected.");
        return Err(Failure::conflict("key_not_kept", why));
    }
    let made = state.change_repo(working::change(it.body.clone(), &name, &it.via)).await;
    let outdated = matches!(&made, Ok(Err(refused)) if refused.code == character::OUTDATED);
    let (done, now) = (matches!(&made, Ok(Ok(_))), state.now());
    // After any other failure the remote may have the commit: then the key waits for it.
    if let Some(store) = store.as_ref().filter(|_| outdated) {
        keys::drop(store, &name);
    }
    state.settle_keys().await?;
    let lacks = match (&key, &store, keys::goes_to(connector)) {
        (Some(key), Some(store), Some((_, secret))) if done => {
            (!keys::is_kept(store, connector, key)).then_some(secret)
        }
        _ => None,
    };
    let title = it.body["title"].as_str().unwrap_or_default().to_string();
    state
        .db
        .write(move |tx| {
            if !done {
                proposals::stop_applying(tx, it.proposal.id)?;
            }
            if !done && !outdated {
                return Ok(());
            }
            let note = if done {
                proposals::approve(tx, &it.proposal, it.channel, &it.via, now)?;
                working::connected(tx, it.ask, now)?;
                told
            } else {
                proposals::expire(tx, &it.proposal, now)?;
                json!({ "outdated": name })
            };
            answer_if_open(tx, it.ask, &it.answer, note, &it.via, now)
        })
        .await?;
    if let Some(id) = id.filter(|_| done || outdated) {
        state.hold_key(id, None);
    }
    made?.map_err(Failure::refused)?;
    if let Some(secret) = lacks {
        let why = format!(
            "{} is connected, but the host could not keep its key as the secret {secret}. Put it \
             there with ctl secret.",
            title
        );
        return Err(Failure::conflict("key_not_kept", why));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// The answer when the chat was closed while the host tried it: nothing is connected.
async fn stopped(state: &AppState, proposal: i64, id: Option<i64>) -> Answered<StatusCode> {
    if let Some(id) = id {
        state.hold_key(id, None);
    }
    state.db.write(move |tx| proposals::stop_applying(tx, proposal)).await?;
    let why = "It was closed while the host tried it, so nothing is connected.";
    Err(Failure::conflict("ask_closed", why))
}

/// Sends the connection of `it` back to the wake that found it, with what its `reads` came to.
async fn mend_it(
    state: AppState,
    it: Connecting,
    id: i64,
    reads: serde_json::Value,
) -> Answered<StatusCode> {
    let (ask, proposal, now) = (it.ask, it.proposal.id, state.now());
    let mends = state
        .db
        .write(move |tx| {
            if !working::is_asked(tx, ask)? {
                return Ok(false);
            }
            proposals::stop_applying(tx, it.proposal.id)?;
            proposals::expire(tx, &it.proposal, now)?;
            working::mend(tx, it.ask, &reads, now)?;
            let note = json!({ "mending": proposals::proposal_ref(it.proposal.id),
                               "why": "The host tried the reads, and not all of them work yet. \
                                       It looks again by itself and then asks again here." });
            answer_if_open(tx, it.ask, &it.answer, note, &it.via, now)?;
            Ok(true)
        })
        .await?;
    if mends { Ok(StatusCode::NO_CONTENT) } else { stopped(&state, proposal, Some(id)).await }
}

/// Answers `ask` with `note`, unless its case was closed meanwhile, which withdrew it.
fn answer_if_open(
    tx: &rusqlite::Connection,
    ask: i64,
    answer: &Answer,
    note: serde_json::Value,
    via: &str,
    now: Millis,
) -> anyhow::Result<()> {
    if cases::ask_state(tx, ask)?.is_some_and(|ask| ask.status == AskStatus::Open) {
        cases::answer_ask_noting(tx, ask, answer, Some(note), via, now)?;
    }
    Ok(())
}

async fn wake(
    device: Device,
    State(state): State<AppState>,
    Segment(text): Segment,
) -> Answered<Json<WakeView>> {
    allow(&device, Scope::Read)?;
    let missing = || Failure::not_found(&format!("wake {text}"));
    let id = parse_ref("w", &text).ok_or_else(missing)?;
    state
        .db
        .read(move |conn| views::wake(conn, id))
        .await?
        .map(Json)
        .ok_or_else(missing)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LogQuery {
    after: Option<i64>,
    /// `newest`: newest first, and paged with `before`.
    order: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
}

async fn log(
    device: Device,
    State(state): State<AppState>,
    Params(query): Params<LogQuery>,
) -> Answered<Json<LogPage>> {
    allow(&device, Scope::Read)?;
    let limit = query.limit.unwrap_or(200).clamp(1, 1_000);
    let (after, before) = (query.after, query.before);
    let page = match (query.order.as_deref(), after, before) {
        (None, _, None) => {
            state.db.read(move |conn| views::log(conn, after.unwrap_or(0), limit)).await?
        }
        (Some("newest"), None, _) => {
            state.db.read(move |conn| views::log_newest(conn, before, limit)).await?
        }
        _ => return Err(Failure::bad("Page the log with after, or with order=newest and before.")),
    };
    Ok(Json(page))
}
