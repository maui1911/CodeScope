//! The bot hosts this CodeScope is paired with, kept with their device tokens in
//! `bot_hosts.json`, and the requests that pair and check them (`docs/bots/host-api.md` §2).

use std::fmt;
use std::io::Read as _;
use std::net::IpAddr;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, Result};
use codescope_bots_proto::API_VERSION;
use codescope_bots_proto::api::{
    AnswerRequest, ApiError, AskList, AskView, BotList, BotMade, BotView, CaseDetail, CasePage,
    CaseView, ConnectorList, ConnectorView, HostInfo, MemoryHistory, MemoryView, NewBot, NewChat,
    NewMessage, PairRequest, Paired, PendingRequest, PendingResult, PendingResults, PhoneCode,
    PhoneCodeRequest, PhoneList, PhoneView, Posted, RevertRequest, ReviseRequest, ScheduleList,
    ScheduleView, Scope, Usage,
};
pub use codescope_bots_proto::api::Typed;
use reqwest::blocking::{Client, ClientBuilder, RequestBuilder};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, LOCATION};
use reqwest::{StatusCode, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::atomic_write::write_atomic_private;

pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(20);
/// For what the host answers only once its git remote has a commit: each step of that has a
/// minute there, and a change waits for the one before it.
const CHANGE_TIMEOUT: Duration = Duration::from_secs(180);

/// The largest answer CodeScope reads from a host, in bytes.
pub const ANSWER_MAX: u64 = 1024 * 1024;

/// A device token, `csb_…`; its `Debug` hides the value.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Token(String);

impl Token {
    /// The value sent as `Authorization: Bearer`.
    pub fn secret(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(…)")
    }
}

/// A host this CodeScope paired with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotHost {
    /// Where the API answers, as [`host_url`] wrote it.
    pub url: String,
    /// Stays the same for the host's database; a second pairing with it replaces the first.
    pub host_id: String,
    /// `name` from the host's `host.json`, as it was at pairing.
    pub host_name: String,
    /// `d_…`, what `codescope-bots ctl devices revoke` takes.
    pub device_id: String,
    /// The device token.
    pub token: Token,
    /// What this device may do, of the scopes this build knows.
    #[serde(deserialize_with = "known_scopes")]
    pub scopes: Vec<Scope>,
    /// RFC 3339, UTC.
    pub paired_at: String,
    /// What `ssh` reaches the host as, such as an alias of `~/.ssh/config`, for *Open in
    /// terminal*; the host of `url` when absent. Set by hand in `bot_hosts.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh: Option<String>,
}

impl BotHost {
    /// What `ssh` reaches the host as: `ssh`, or else the host name of the API's URL.
    pub fn ssh_target(&self) -> Option<String> {
        if let Some(ssh) = &self.ssh {
            return Some(ssh.trim().to_string()).filter(|ssh| is_ssh_target(ssh));
        }
        let rest = self.url.split_once("://").map_or(self.url.as_str(), |(_, rest)| rest);
        let authority = rest.split('/').next().unwrap_or_default();
        let host = match authority.strip_prefix('[') {
            Some(v6) => v6.split(']').next().unwrap_or_default(),
            None => authority.split(':').next().unwrap_or_default(),
        };
        Some(host.to_string()).filter(|host| is_ssh_target(host))
    }

    /// The command that opens `bot`'s case `case` (`c_41`) in a terminal on this host
    /// (`docs/bots/README.md` §5.8); `None` for a name that would not pass as one word.
    pub fn attach_command(&self, bot: &str, case: &str) -> Option<String> {
        let target = self.ssh_target()?;
        let word = |text: &str| {
            !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
        };
        let number = case.strip_prefix("c_").unwrap_or_default();
        let case_ok = !number.is_empty() && number.chars().all(|c| c.is_ascii_digit());
        let command = format!("ssh {target} -t codescope-bots attach {bot} {case}");
        (word(bot) && case_ok).then_some(command)
    }
}

/// Whether `text` passes as an `ssh` destination in one word: no space, quote or shell sign.
fn is_ssh_target(text: &str) -> bool {
    !text.is_empty()
        && !text.starts_with('-')
        && text.chars().all(|c| c.is_ascii_alphanumeric() || "-_.@:%".contains(c))
}

fn known_scopes<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Scope>, D::Error> {
    let names = Vec::<String>::deserialize(deserializer)?;
    Ok(names.iter().filter_map(|name| Scope::parse(name)).collect())
}

/// `bot_hosts.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotHosts {
    /// In the order they were first paired.
    #[serde(default)]
    pub hosts: Vec<BotHost>,
}

impl BotHosts {
    /// Reads the file; a missing one holds no hosts.
    pub fn load_from(path: &Path) -> Result<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
        };
        serde_json::from_str(&text).with_context(|| format!("reading {}", path.display()))
    }

    /// Writes the file so that on Unix only this user can read it.
    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let mut text = serde_json::to_string_pretty(self)?;
        text.push('\n');
        write_atomic_private(path, text.as_bytes())
            .with_context(|| format!("writing {}", path.display()))
    }

    /// Reads the file again, applies `edit` and saves it; returns what it saved.
    pub fn update(path: &Path, edit: impl FnOnce(&mut Self)) -> Result<Self> {
        let mut hosts = Self::load_from(path)?;
        edit(&mut hosts);
        hosts.save_to(path)?;
        Ok(hosts)
    }

    /// Keeps `host` in the place of an earlier pairing with the same host, or of `replaces`: the
    /// pairing *Pair again* started from, whose host may have a new id since.
    pub fn add(&mut self, mut host: BotHost, replaces: Option<&str>) {
        let id = host.host_id.clone();
        let earlier = |known: &BotHost| known.host_id == id || replaces == Some(&known.host_id);
        let at = self.hosts.iter().position(earlier);
        // A new pairing keeps the `ssh` set by hand for the host it replaces.
        if host.ssh.is_none() {
            host.ssh = at.and_then(|at| self.hosts[at].ssh.clone());
        }
        self.hosts.retain(|known| !earlier(known));
        match at {
            Some(at) => self.hosts.insert(at, host),
            None => self.hosts.push(host),
        }
    }

    /// Drops the pairing with `host_id`; `false` when there was none.
    pub fn forget(&mut self, host_id: &str) -> bool {
        let before = self.hosts.len();
        self.hosts.retain(|host| host.host_id != host_id);
        self.hosts.len() != before
    }
}

/// The host's base URL as `bot_hosts.json` keeps it, or why `input` is refused. Plain `http` is
/// for a host on this machine only; without a scheme, loopback gets `http` and the rest `https`.
pub fn host_url(input: &str) -> Result<String, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("Type the host's address.".to_string());
    }
    let unreadable = || format!("{input} isn't an address CodeScope can read.");
    let url = if input.contains("://") {
        Url::parse(input).map_err(|_| unreadable())?
    } else {
        let plain = Url::parse(&format!("http://{input}")).map_err(|_| unreadable())?;
        if is_loopback(&plain) {
            plain
        } else {
            Url::parse(&format!("https://{input}")).map_err(|_| unreadable())?
        }
    };
    match url.scheme() {
        "https" => {}
        "http" if is_loopback(&url) => {}
        "http" => {
            return Err("Plain http is only for a host on this machine. Use https:// through \
                        the proxy or tunnel in front of the host."
                .to_string());
        }
        other => return Err(format!("A host answers on https://, not {other}://.")),
    }
    if url.host().is_none() {
        return Err(unreadable());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Leave the user name and password out of the address.".to_string());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("Leave the ? and # parts out of the address.".to_string());
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}

fn is_loopback(url: &Url) -> bool {
    let Some(host) = url.host_str() else { return false };
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || bare.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Why a request to a host failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostError {
    /// The host ended this device: its token was revoked or is unknown.
    SignedOut,
    /// The host refused the pairing code, in its words.
    Refused(String),
    /// No answer came: the address, the network, a proxy or TLS, with the cause.
    Unreachable(String),
    /// The host speaks this API version, newer than this build reads.
    NeedsNewerApp(u32),
    /// Another answer, in the host's words when it gave some.
    Failed(String),
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HostError::SignedOut => f.write_str("Signed out by the host. Pair again."),
            HostError::Refused(why) | HostError::Failed(why) => f.write_str(why),
            HostError::Unreachable(why) => write!(f, "No answer: {why}"),
            HostError::NeedsNewerApp(version) => write!(
                f,
                "Speaks API v{version}, newer than this CodeScope reads. Update CodeScope."
            ),
        }
    }
}

impl std::error::Error for HostError {}

/// Redeems a code from `codescope-bots ctl pair` at the host at `url`, which [`host_url`] wrote.
/// `device` names this CodeScope in the host's device list unless `ctl pair` named it.
pub fn pair(url: &str, code: &str, device: &str, app_version: &str) -> Result<BotHost, HostError> {
    let request = PairRequest {
        code: code.trim().to_string(),
        device: device.to_string(),
        platform: std::env::consts::OS.to_string(),
        app_version: app_version.to_string(),
    };
    let body = serde_json::to_vec(&request).map_err(|err| HostError::Failed(err.to_string()))?;
    let answer = send(
        connect(Client::builder(), url, app_version)?
            .post(format!("{url}/v1/pair"))
            .header(CONTENT_TYPE, "application/json")
            .body(body),
    )?;
    let mut answer: Value = read(&answer)?;
    if let Some(Value::Array(scopes)) = answer.get_mut("scopes") {
        scopes.retain(|scope| scope.as_str().and_then(Scope::parse).is_some());
    }
    let paired: Paired = serde_json::from_value(answer).map_err(unreadable)?;
    Ok(BotHost {
        url: url.to_string(),
        host_id: paired.host_id,
        host_name: paired.host_name,
        device_id: paired.device_id,
        token: Token(paired.token),
        ssh: None,
        scopes: paired.scopes,
        paired_at: crate::time::now_iso8601(),
    })
}

/// Asks the host who it is, which also proves the token still works. A host whose API is newer
/// than this build reads is [`HostError::NeedsNewerApp`], whatever else its answer holds.
pub fn check(host: &BotHost, app_version: &str) -> Result<HostInfo, HostError> {
    check_with(Client::builder(), host, app_version)
}

fn check_with(
    builder: ClientBuilder,
    host: &BotHost,
    app_version: &str,
) -> Result<HostInfo, HostError> {
    read_host(&connect(builder, &host.url, app_version)?, host)
}

fn read_host(client: &Client, host: &BotHost) -> Result<HostInfo, HostError> {
    let answer = send(signed(client.get(format!("{}/v1/host", host.url)), host))?;
    let version = read::<Value>(&answer)?.get("api_version").and_then(Value::as_u64);
    if let Some(version) = version.filter(|v| *v > u64::from(API_VERSION)) {
        return Err(HostError::NeedsNewerApp(u32::try_from(version).unwrap_or(u32::MAX)));
    }
    read(&answer)
}

/// What the Control room shows of one host.
#[derive(Debug, Clone, PartialEq)]
pub struct HostLists {
    /// Who the host is.
    pub host: HostInfo,
    /// Every bot, in id order.
    pub bots: Vec<BotView>,
    /// The cases that are open or need you, newest first, at most 200.
    pub cases: Vec<CaseView>,
    /// The open asks, newest first, at most 500.
    pub asks: Vec<AskView>,
    /// Each connector and its health, in name order; none from a host that offers no connectors.
    pub connectors: Vec<ConnectorView>,
    /// The usage governor's view of the plan; none from a host that offers no usage.
    pub usage: Option<Usage>,
    /// Every watch with a schedule; none from a host that offers no schedules.
    pub schedules: Vec<ScheduleView>,
}

/// Reads the host, then its bots, open cases, open asks and, when it offers them, connectors and
/// usage. A host whose API is newer than this build reads stops at [`HostError::NeedsNewerApp`].
pub fn lists(host: &BotHost, app_version: &str) -> Result<HostLists, HostError> {
    let client = connect(Client::builder(), &host.url, app_version)?;
    let info = read_host(&client, host)?;
    let get = |path: &str| send(signed(client.get(format!("{}{path}", host.url)), host));
    let bots: BotList = read(&get("/v1/bots")?)?;
    let cases: CasePage = read(&get("/v1/cases?status=open,needs_you&limit=200")?)?;
    let asks: AskList = read(&get("/v1/asks?limit=500")?)?;
    let offers = |feature: &str| info.features.iter().any(|f| f == feature);
    let connectors = if offers("connectors") {
        read::<ConnectorList>(&get("/v1/connectors")?)?.connectors
    } else {
        Vec::new()
    };
    let usage = if offers("usage") { Some(read::<Usage>(&get("/v1/usage")?)?) } else { None };
    let schedules = if offers("schedules") {
        read::<ScheduleList>(&get("/v1/schedules")?)?.schedules
    } else {
        Vec::new()
    };
    Ok(HostLists {
        host: info,
        bots: bots.bots,
        cases: cases.cases,
        asks: asks.asks,
        connectors,
        usage,
        schedules,
    })
}

/// What choosing an option that carries a proposal sends along: the hash shown, so only what
/// was shown is approved, and for an `irreversible` one the PIN set at pairing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Approval {
    /// The proposal's `hash`, as the ask showed it.
    pub hash: String,
    /// The device's PIN, for an `irreversible` proposal.
    pub pin: Option<String>,
    /// The rights the owner ticked, for one on which a bot proposes itself; `Some` of none gives
    /// none.
    pub rights: Option<Vec<String>>,
    /// The numbers of the items the owner left ticked, from 1, for a list.
    pub items: Option<Vec<usize>>,
    /// The key the owner typed, for one that connects a service.
    pub key: Option<Typed>,
}

/// Answers the ask `ask` with the option `key`, which wakes its bot; `approval` for an option
/// that carries a proposal.
pub fn answer(
    host: &BotHost,
    app_version: &str,
    ask: &str,
    key: &str,
    approval: Option<&Approval>,
) -> Result<(), HostError> {
    let request = AnswerRequest {
        option: Some(key.to_string()),
        text: None,
        hash: approval.map(|approval| approval.hash.clone()),
        rights: approval.and_then(|approval| approval.rights.clone()),
        items: approval.and_then(|approval| approval.items.clone()),
        pin: approval.and_then(|approval| approval.pin.clone()),
        key: approval.and_then(|approval| approval.key.clone()),
    };
    let body = serde_json::to_vec(&request).map_err(|err| HostError::Failed(err.to_string()))?;
    let client = connect(Client::builder(), &host.url, app_version)?;
    let endpoint = endpoint(host, &["v1", "asks", ask, "answer"])?;
    let mut asked = signed(client.post(endpoint), host);
    // The host may try a service and commit before it answers.
    if approval.is_some() {
        asked = asked.timeout(CHANGE_TIMEOUT);
    }
    send(asked.header(CONTENT_TYPE, "application/json").body(body))?;
    Ok(())
}

/// Makes a bot called `name`, which then speaks first in a chat of its own; `note` is what the
/// owner wants of it, if they said, and `by_default` whether it takes what they send to no other
/// bot, for a host that has the feature. The same `client_id` again makes no second one.
pub fn make_bot(
    host: &BotHost,
    app_version: &str,
    name: &str,
    note: Option<&str>,
    by_default: bool,
    client_id: &str,
) -> Result<BotMade, HostError> {
    let request = NewBot {
        name: name.to_string(),
        note: note.map(str::to_string),
        client_id: Some(client_id.to_string()),
        by_default,
    };
    let body = serde_json::to_vec(&request).map_err(|err| HostError::Failed(err.to_string()))?;
    let client = connect(Client::builder(), &host.url, app_version)?;
    let asked = signed(client.post(endpoint(host, &["v1", "bots"])?), host);
    let asked = asked.timeout(CHANGE_TIMEOUT).header(CONTENT_TYPE, "application/json");
    read(&send(asked.body(body))?)
}

/// Takes bot `bot` out of the host's bots repo.
pub fn remove_bot(host: &BotHost, app_version: &str, bot: &str) -> Result<(), HostError> {
    let client = connect(Client::builder(), &host.url, app_version)?;
    let asked = signed(client.delete(endpoint(host, &["v1", "bots", bot])?), host);
    send(asked.timeout(CHANGE_TIMEOUT))?;
    Ok(())
}

/// Puts the owner's edit `input` of the proposal on ask `ask` in its place; returns the new
/// proposal, with its own hash, as the ask shows it.
pub fn revise(
    host: &BotHost,
    app_version: &str,
    ask: &str,
    input: &Value,
) -> Result<Value, HostError> {
    revise_with(host, app_version, ask, ReviseRequest { input: input.clone(), text: None })
}

/// Proposes the owner's `text` as the draft the `mail.send` on ask `ask` sends: the host keeps
/// it as the case's next draft and answers the new proposal on the ask.
pub fn revise_draft(
    host: &BotHost,
    app_version: &str,
    ask: &str,
    text: &str,
) -> Result<Value, HostError> {
    let request = ReviseRequest { input: Value::Null, text: Some(text.to_string()) };
    revise_with(host, app_version, ask, request)
}

fn revise_with(
    host: &BotHost,
    app_version: &str,
    ask: &str,
    request: ReviseRequest,
) -> Result<Value, HostError> {
    let body = serde_json::to_vec(&request).map_err(|err| HostError::Failed(err.to_string()))?;
    let client = connect(Client::builder(), &host.url, app_version)?;
    let endpoint = endpoint(host, &["v1", "asks", ask, "revise"])?;
    let revised: Value = read(&send(
        signed(client.post(endpoint), host).header(CONTENT_TYPE, "application/json").body(body),
    )?)?;
    Ok(revised.get("proposal").cloned().unwrap_or_default())
}

/// Bot `bot`'s memory: its files with their facts, and the changes waiting for the owner.
pub fn memory(host: &BotHost, app_version: &str, bot: &str) -> Result<MemoryView, HostError> {
    let client = connect(Client::builder(), &host.url, app_version)?;
    let url = endpoint(host, &["v1", "bots", bot, "memory"])?;
    read(&send(signed(client.get(url), host))?)
}

/// The newest commits that changed bot `bot`'s memory, newest first.
pub fn memory_history(
    host: &BotHost,
    app_version: &str,
    bot: &str,
) -> Result<MemoryHistory, HostError> {
    let client = connect(Client::builder(), &host.url, app_version)?;
    let url = endpoint(host, &["v1", "bots", bot, "memory", "history"])?;
    read(&send(signed(client.get(url), host))?)
}

/// Reverts memory commit `commit` of bot `bot`; the revert's commit, none when it was undone
/// already.
pub fn revert_memory(
    host: &BotHost,
    app_version: &str,
    bot: &str,
    commit: &str,
) -> Result<Option<String>, HostError> {
    let request = RevertRequest { commit: commit.to_string() };
    let path = ["v1", "bots", bot, "memory", "revert"];
    let reverted: Value = post(host, app_version, &path, &request)?;
    Ok(reverted.get("commit").and_then(Value::as_str).map(str::to_string))
}

/// Accepts (`accept`) or rejects the held memory changes `pending` of bot `bot`.
pub fn settle_memory(
    host: &BotHost,
    app_version: &str,
    bot: &str,
    pending: &[String],
    accept: bool,
) -> Result<Vec<PendingResult>, HostError> {
    let verb = if accept { "accept" } else { "reject" };
    let request = PendingRequest { pending: pending.to_vec() };
    let results: PendingResults =
        post(host, app_version, &["v1", "bots", bot, "memory", verb], &request)?;
    Ok(results.results)
}

/// The cases of bot `bot`, newest first and whatever their status, at most 200.
pub fn cases(host: &BotHost, app_version: &str, bot: &str) -> Result<Vec<CaseView>, HostError> {
    let client = connect(Client::builder(), &host.url, app_version)?;
    let mut url = endpoint(host, &["v1", "cases"])?;
    url.query_pairs_mut().append_pair("bot", bot).append_pair("limit", "200");
    let page: CasePage = read(&send(signed(client.get(url), host))?)?;
    Ok(page.cases)
}

/// How many timeline entries one read of a case takes.
const TIMELINE_PAGE: &str = "200";

/// Case `case` with the newest page of its timeline, or the page before entry `before`.
pub fn case(
    host: &BotHost,
    app_version: &str,
    case: &str,
    before: Option<i64>,
) -> Result<CaseDetail, HostError> {
    let client = connect(Client::builder(), &host.url, app_version)?;
    let mut url = endpoint(host, &["v1", "cases", case])?;
    url.query_pairs_mut().append_pair("limit", TIMELINE_PAGE);
    if let Some(before) = before {
        url.query_pairs_mut().append_pair("before", &before.to_string());
    }
    read(&send(signed(client.get(url), host))?)
}

/// Starts a conversation with bot `bot`: a new case of kind `chat`, which wakes it. Sending again
/// with the same `client_id` changes nothing.
pub fn start_chat(
    host: &BotHost,
    app_version: &str,
    bot: &str,
    text: &str,
    client_id: &str,
) -> Result<Posted, HostError> {
    let request = NewChat {
        bot: bot.to_string(),
        text: text.to_string(),
        client_id: Some(client_id.to_string()),
    };
    post(host, app_version, &["v1", "cases"], &request)
}

/// Writes `text` on case `case`, which wakes its bot. The case that took it may be a new one that
/// follows a case resolved long ago. Sending again with the same `client_id` changes nothing.
pub fn write(
    host: &BotHost,
    app_version: &str,
    case: &str,
    text: &str,
    client_id: &str,
) -> Result<Posted, HostError> {
    let request = NewMessage {
        text: text.to_string(),
        client_id: Some(client_id.to_string()),
    };
    post(host, app_version, &["v1", "cases", case, "messages"], &request)
}

/// One of the owner's own moves on a case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaseMove {
    Resolve,
    Reopen,
}

/// Resolves or reopens case `case`.
pub fn move_case(
    host: &BotHost,
    app_version: &str,
    case: &str,
    to: CaseMove,
) -> Result<(), HostError> {
    let verb = match to {
        CaseMove::Resolve => "resolve",
        CaseMove::Reopen => "reopen",
    };
    let client = connect(Client::builder(), &host.url, app_version)?;
    let url = endpoint(host, &["v1", "cases", case, verb])?;
    send(signed(client.post(url), host))?;
    Ok(())
}

/// The phones that are signed in on the host, oldest first.
pub fn phones(host: &BotHost, app_version: &str) -> Result<Vec<PhoneView>, HostError> {
    let client = connect(Client::builder(), &host.url, app_version)?;
    let list: PhoneList =
        read(&send(signed(client.get(endpoint(host, &["v1", "phones"])?), host))?)?;
    Ok(list.phones)
}

/// Asks for a link that pairs one phone, once, under `name` or the phone's own. It takes this
/// device's PIN, as a phone approves irreversible actions with its fingerprint.
pub fn phone_code(
    host: &BotHost,
    app_version: &str,
    name: Option<String>,
    pin: String,
) -> Result<PhoneCode, HostError> {
    let request = PhoneCodeRequest { device: name, pin: Some(pin) };
    post(host, app_version, &["v1", "phones", "code"], &request)
}

/// Ends the session of phone `phone`, and its notifications.
pub fn sign_out_phone(host: &BotHost, app_version: &str, phone: &str) -> Result<(), HostError> {
    let client = connect(Client::builder(), &host.url, app_version)?;
    let url = endpoint(host, &["v1", "phones", phone, "sign-out"])?;
    send(signed(client.post(url), host))?;
    Ok(())
}

fn post<T: DeserializeOwned>(
    host: &BotHost,
    app_version: &str,
    segments: &[&str],
    request: &impl Serialize,
) -> Result<T, HostError> {
    let body = serde_json::to_vec(request).map_err(|err| HostError::Failed(err.to_string()))?;
    let client = connect(Client::builder(), &host.url, app_version)?;
    let url = endpoint(host, segments)?;
    let answer =
        send(signed(client.post(url), host).header(CONTENT_TYPE, "application/json").body(body))?;
    read(&answer)
}

pub(crate) fn endpoint(host: &BotHost, segments: &[&str]) -> Result<Url, HostError> {
    let mut url = Url::parse(&host.url).map_err(|err| HostError::Failed(err.to_string()))?;
    url.path_segments_mut()
        .map_err(|()| HostError::Failed(format!("{} has no path.", host.url)))?
        .pop_if_empty()
        .extend(segments);
    Ok(url)
}

fn signed(request: RequestBuilder, host: &BotHost) -> RequestBuilder {
    request.header(AUTHORIZATION, format!("Bearer {}", host.token.secret()))
}

/// This machine's name, for the host's device list.
pub fn computer_name() -> Option<String> {
    let name = if cfg!(windows) {
        std::env::var("COMPUTERNAME").ok()?
    } else {
        let output = std::process::Command::new("hostname").output().ok()?;
        String::from_utf8(output.stdout).ok()?
    };
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_string())
}

fn connect(builder: ClientBuilder, url: &str, app_version: &str) -> Result<Client, HostError> {
    let on_loopback = Url::parse(url).is_ok_and(|url| is_loopback(&url));
    // reqwest sends loopback through HTTP_PROXY or ALL_PROXY too, and the token in plain http.
    let builder = if on_loopback { builder.no_proxy() } else { builder };
    builder
        .user_agent(format!("CodeScope/{app_version}"))
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(ANSWER_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|err| HostError::Failed(root_cause(&err)))
}

fn send(request: RequestBuilder) -> Result<Vec<u8>, HostError> {
    let response = request.send().map_err(|err| HostError::Unreachable(root_cause(&err)))?;
    let status = response.status();
    let location = response
        .headers()
        .get(LOCATION)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let too_long = || HostError::Failed("The host's answer is larger than 1 MiB.".to_string());
    if response.content_length().is_some_and(|length| length > ANSWER_MAX) {
        return Err(too_long());
    }
    let mut body = Vec::new();
    response
        .take(ANSWER_MAX + 1)
        .read_to_end(&mut body)
        .map_err(|err| HostError::Unreachable(err.to_string()))?;
    if body.len() as u64 > ANSWER_MAX {
        return Err(too_long());
    }
    if status.is_success() {
        return Ok(body);
    }
    Err(refusal(status, location, &body))
}

pub(crate) fn refusal(status: StatusCode, location: Option<String>, body: &[u8]) -> HostError {
    let said = serde_json::from_slice::<ApiError>(body).ok().map(|api| api.error);
    match (status, said) {
        (StatusCode::UNAUTHORIZED, Some(said))
            if said.code == "revoked" || said.code == "unauthorized" =>
        {
            HostError::SignedOut
        }
        (StatusCode::FORBIDDEN, Some(said)) if said.code == "pair_refused" => {
            HostError::Refused(said.message)
        }
        (_, Some(said)) => HostError::Failed(said.message),
        (_, None) if status.is_redirection() => HostError::Failed(match location {
            Some(to) => format!("The host answered {status} and points to {to}. Use that address."),
            None => format!("The host answered {status}."),
        }),
        (_, None) => HostError::Failed(format!("The host answered {status}.")),
    }
}

fn read<T: DeserializeOwned>(body: &[u8]) -> Result<T, HostError> {
    serde_json::from_slice(body).map_err(unreadable)
}

pub(crate) fn unreadable(err: serde_json::Error) -> HostError {
    HostError::Failed(format!("The host's answer can't be read: {err}"))
}

fn root_cause(err: &reqwest::Error) -> String {
    let mut deepest: &dyn std::error::Error = err;
    while let Some(cause) = deepest.source() {
        deepest = cause;
    }
    deepest.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    const HOST_INFO: &str = r#"{"name":"ops","version":"0.0.1","api_version":1,"features":[],
        "backends":["claude"]}"#;
    const HOST_WITH_CONNECTORS: &str = r#"{"name":"ops","version":"0.0.1","api_version":1,
        "features":["connectors"],"backends":["claude"]}"#;

    fn ops(host_id: &str, token: &str) -> BotHost {
        BotHost {
            url: "https://ops.example.com".into(),
            host_id: host_id.into(),
            host_name: "ops".into(),
            device_id: "d_1".into(),
            token: Token(token.into()),
            scopes: vec![Scope::Read, Scope::Chat],
            paired_at: "2026-12-12T10:00:00Z".into(),
            ssh: None,
        }
    }

    #[test]
    fn open_in_terminal_runs_attach_over_ssh_to_the_host() {
        let host = ops("h_1", "csb_a");
        let command = host.attach_command("sentinel", "c_41").unwrap();
        assert_eq!(command, "ssh ops.example.com -t codescope-bots attach sentinel c_41");
        let lab = BotHost { url: "https://10.0.0.5:8443/bots".into(), ..ops("h_1", "csb_a") };
        assert_eq!(lab.ssh_target().as_deref(), Some("10.0.0.5"));
        let v6 = BotHost { url: "https://[fd00::5]:8443".into(), ..ops("h_1", "csb_a") };
        assert_eq!(v6.ssh_target().as_deref(), Some("fd00::5"));
        let alias = BotHost { ssh: Some("ops@lab".into()), ..ops("h_1", "csb_a") };
        assert!(alias.attach_command("sentinel", "c_41").unwrap().starts_with("ssh ops@lab -t"));
        for (ssh, bot, case) in [
            ("lab; rm -rf ~", "sentinel", "c_41"),
            ("-oProxyCommand=x", "sentinel", "c_41"),
            ("lab", "sen tinel", "c_41"),
            ("lab", "sentinel", "c_41; x"),
            ("lab", "sentinel", "c_"),
        ] {
            let host = BotHost { ssh: Some(ssh.into()), ..ops("h_1", "csb_a") };
            assert_eq!(host.attach_command(bot, case), None, "{ssh} {bot} {case}");
        }
    }

    #[test]
    fn a_new_pairing_keeps_the_ssh_set_by_hand() {
        let mut hosts = BotHosts::default();
        hosts.add(BotHost { ssh: Some("lab".into()), ..ops("h_1", "csb_a") }, None);
        hosts.add(ops("h_1", "csb_b"), None);
        assert_eq!(hosts.hosts[0].ssh.as_deref(), Some("lab"));
        let json = serde_json::to_string(&ops("h_2", "csb_c")).unwrap();
        assert!(!json.contains("ssh"), "absent until set: {json}");
    }

    #[test]
    fn an_address_is_kept_without_its_trailing_slash_and_in_lower_case() {
        let cases = [
            ("https://ops.example.com/", "https://ops.example.com"),
            ("  HTTPS://Ops.Example.com:8443/bots/ ", "https://ops.example.com:8443/bots"),
            ("ops.example.com", "https://ops.example.com"),
            ("127.0.0.1:7341", "http://127.0.0.1:7341"),
            ("localhost:7341", "http://localhost:7341"),
            ("http://[::1]:7341", "http://[::1]:7341"),
            ("https://100.64.0.7:7341", "https://100.64.0.7:7341"),
        ];
        for (input, kept) in cases {
            assert_eq!(host_url(input).as_deref(), Ok(kept), "{input}");
        }
    }

    #[test]
    fn plain_http_is_refused_for_a_host_on_another_machine() {
        for input in [
            "http://ops.example.com",
            "http://10.0.0.5:7341",
            "http://127.0.0.1.example.com",
            "http://localhost.example.com:7341",
        ] {
            let err = host_url(input).unwrap_err();
            assert!(err.starts_with("Plain http is only for a host on this machine"), "{input}");
        }
    }

    #[test]
    fn an_address_with_credentials_a_query_or_another_scheme_is_refused() {
        for input in [
            "",
            "   ",
            "ftp://ops.example.com",
            "https://me:pw@ops.example.com",
            "https://ops.example.com/?debug=1",
            "https://ops.example.com/#x",
            "https://",
        ] {
            assert!(host_url(input).is_err(), "{input:?}");
        }
    }

    #[test]
    fn a_token_never_shows_in_debug_output() {
        let shown = format!("{:?}", ops("h_1", "csb_secret"));
        assert!(!shown.contains("csb_secret"), "{shown}");
        assert!(shown.contains("Token(…)"), "{shown}");
    }

    #[test]
    fn a_missing_file_holds_no_hosts_and_a_saved_one_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state").join("bot_hosts.json");
        assert_eq!(BotHosts::load_from(&path).unwrap(), BotHosts::default());
        let saved = BotHosts::update(&path, |hosts| hosts.add(ops("h_1", "csb_a"), None)).unwrap();
        assert_eq!(BotHosts::load_from(&path).unwrap(), saved);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains(r#""token": "csb_a""#), "{text}");
        assert!(text.contains(r#""scopes": ["#), "{text}");
    }

    #[cfg(unix)]
    #[test]
    fn the_file_is_for_this_user_alone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bot_hosts.json");
        BotHosts::update(&path, |hosts| hosts.add(ops("h_1", "csb_a"), None)).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn pairing_again_with_a_host_replaces_its_pairing_in_place() {
        let mut hosts = BotHosts::default();
        hosts.add(ops("h_1", "csb_a"), None);
        hosts.add(ops("h_2", "csb_b"), None);
        hosts.add(ops("h_1", "csb_c"), None);
        let tokens: Vec<_> = hosts.hosts.iter().map(|h| h.token.secret()).collect();
        assert_eq!(tokens, ["csb_c", "csb_b"]);
        assert!(hosts.forget("h_1"));
        assert!(!hosts.forget("h_1"));
        assert_eq!(hosts.hosts.len(), 1);
    }

    #[test]
    fn pairing_again_from_a_row_replaces_it_even_when_the_host_has_a_new_id() {
        let mut hosts = BotHosts::default();
        hosts.add(ops("h_1", "csb_a"), None);
        hosts.add(ops("h_2", "csb_b"), None);
        hosts.add(ops("h_9", "csb_c"), Some("h_1"));
        let ids: Vec<_> = hosts.hosts.iter().map(|h| h.host_id.as_str()).collect();
        assert_eq!(ids, ["h_9", "h_2"]);
    }

    #[test]
    fn a_scope_this_build_does_not_know_is_left_out_of_a_kept_pairing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bot_hosts.json");
        let one = BotHosts { hosts: vec![ops("h_1", "csb_a")] };
        let mut text = serde_json::to_string(&one).unwrap();
        text = text.replace(r#""scopes":["read","chat"]"#, r#""scopes":["read","admin"]"#);
        std::fs::write(&path, text).unwrap();
        let hosts = BotHosts::load_from(&path).unwrap();
        assert_eq!(hosts.hosts[0].scopes, [Scope::Read]);
    }

    #[test]
    fn a_file_that_cannot_be_read_is_an_error_and_not_an_empty_list() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bot_hosts.json");
        std::fs::write(&path, "{ not json").unwrap();
        let err = format!("{:#}", BotHosts::load_from(&path).unwrap_err());
        assert!(err.contains("bot_hosts.json"), "{err}");
    }

    struct Heard {
        request_line: String,
        authorization: Option<String>,
        user_agent: Option<String>,
        body: String,
    }

    fn reply(status: &str, headers: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn json(status: &str, body: &str) -> String {
        reply(status, "Content-Type: application/json\r\n", body)
    }

    fn answer_once(reply: String) -> (String, mpsc::Receiver<Heard>) {
        answer_in_turn(vec![reply])
    }

    fn answer_in_turn(replies: Vec<String>) -> (String, mpsc::Receiver<Heard>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for reply in replies {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                let (mut length, mut authorization, mut user_agent) = (0, None, None);
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    let (name, value) = line.split_once(':').unwrap();
                    match name.to_ascii_lowercase().as_str() {
                        "content-length" => length = value.trim().parse().unwrap(),
                        "authorization" => authorization = Some(value.trim().to_string()),
                        "user-agent" => user_agent = Some(value.trim().to_string()),
                        _ => {}
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let _ = stream.write_all(reply.as_bytes());
                let heard = Heard {
                    request_line: request_line.trim().to_string(),
                    authorization,
                    user_agent,
                    body: String::from_utf8(body).unwrap(),
                };
                let _ = tx.send(heard);
            }
        });
        (url, rx)
    }

    #[test]
    fn pairing_posts_the_code_and_this_machine_and_keeps_what_the_host_gave() {
        let (url, heard) = answer_once(json(
            "200 OK",
            r#"{"host_id":"h_3f","host_name":"ops","device_id":"d_91","token":"csb_new",
                "scopes":["read","chat","approve"]}"#,
        ));
        let host = pair(&url, " 7KQ-4HX-29P ", "DESK [dev]", "0.9.5").unwrap();
        assert_eq!(host.url, url);
        assert_eq!(
            (host.host_id.as_str(), host.host_name.as_str(), host.device_id.as_str()),
            ("h_3f", "ops", "d_91")
        );
        assert_eq!(host.token.secret(), "csb_new");
        assert_eq!(host.scopes, [Scope::Read, Scope::Chat, Scope::Approve]);
        let heard = heard.recv().unwrap();
        assert_eq!(heard.request_line, "POST /v1/pair HTTP/1.1");
        assert_eq!(heard.authorization, None);
        assert_eq!(heard.user_agent.as_deref(), Some("CodeScope/0.9.5"));
        let sent: PairRequest = serde_json::from_str(&heard.body).unwrap();
        assert_eq!(sent.code, "7KQ-4HX-29P");
        assert_eq!(sent.device, "DESK [dev]");
        assert_eq!(sent.platform, std::env::consts::OS);
        assert_eq!(sent.app_version, "0.9.5");
    }

    #[test]
    fn a_scope_this_build_does_not_know_is_left_out_and_the_pairing_kept() {
        let (url, _) = answer_once(json(
            "200 OK",
            r#"{"host_id":"h_3f","host_name":"ops","device_id":"d_91","token":"csb_new",
                "scopes":["read","admin"]}"#,
        ));
        let host = pair(&url, "7KQ-4HX-29P", "DESK", "0.9.5").unwrap();
        assert_eq!(host.scopes, [Scope::Read]);
    }

    #[test]
    fn a_refused_code_reads_as_the_hosts_own_words() {
        let (url, _) = answer_once(json(
            "403 Forbidden",
            r#"{"error":{"code":"pair_refused","message":"That code is wrong or used."}}"#,
        ));
        let err = pair(&url, "x", "", "").unwrap_err();
        assert_eq!(err, HostError::Refused("That code is wrong or used.".into()));
    }

    #[test]
    fn a_check_sends_the_token_and_reads_the_host() {
        let (url, heard) = answer_once(json("200 OK", HOST_INFO));
        let host = BotHost { url, ..ops("h_1", "csb_a") };
        let info = check(&host, "0.9.5").unwrap();
        assert_eq!((info.name.as_str(), info.api_version), ("ops", 1));
        let heard = heard.recv().unwrap();
        assert_eq!(heard.request_line, "GET /v1/host HTTP/1.1");
        assert_eq!(heard.authorization.as_deref(), Some("Bearer csb_a"));
        assert_eq!(heard.user_agent.as_deref(), Some("CodeScope/0.9.5"));
    }

    #[test]
    fn a_host_with_a_newer_api_says_so_whatever_else_its_answer_holds() {
        let newer = API_VERSION + 1;
        let answer = format!(r#"{{"api_version":{newer},"name":5}}"#);
        let (url, _) = answer_once(json("200 OK", &answer));
        let err = check(&BotHost { url, ..ops("h_1", "csb_a") }, "0.9.5").unwrap_err();
        assert_eq!(err, HostError::NeedsNewerApp(newer));
        assert_eq!(
            err.to_string(),
            format!("Speaks API v{newer}, newer than this CodeScope reads. Update CodeScope.")
        );
    }

    #[test]
    fn a_loopback_host_is_reached_past_a_proxy_and_a_remote_one_through_it() {
        let (proxy, proxied) = answer_once(json("200 OK", HOST_INFO));
        let through = || Client::builder().proxy(reqwest::Proxy::all(&proxy).unwrap());
        let (url, heard) = answer_once(json("200 OK", HOST_INFO));
        check_with(through(), &BotHost { url, ..ops("h_1", "csb_a") }, "0.9.5").unwrap();
        assert_eq!(heard.recv().unwrap().request_line, "GET /v1/host HTTP/1.1");
        assert!(proxied.recv_timeout(Duration::from_millis(300)).is_err());
        let remote = BotHost { url: "http://ops.example.com".into(), ..ops("h_1", "csb_a") };
        check_with(through(), &remote, "0.9.5").unwrap();
        let heard = proxied.recv().unwrap();
        assert_eq!(heard.request_line, "GET http://ops.example.com/v1/host HTTP/1.1");
    }

    #[test]
    fn an_answer_past_its_size_is_refused_and_read_no_further() {
        let too_long = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            ANSWER_MAX + 1
        );
        let (url, _) = answer_once(too_long);
        let err = check(&BotHost { url, ..ops("h_1", "csb_a") }, "0.9.5").unwrap_err();
        assert_eq!(err, HostError::Failed("The host's answer is larger than 1 MiB.".into()));
        let without_length = format!(
            "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{}",
            " ".repeat(ANSWER_MAX as usize + 10)
        );
        let (url, _) = answer_once(without_length);
        let err = check(&BotHost { url, ..ops("h_1", "csb_a") }, "0.9.5").unwrap_err();
        assert_eq!(err, HostError::Failed("The host's answer is larger than 1 MiB.".into()));
    }

    #[test]
    fn the_lists_read_the_host_then_its_bots_open_cases_open_asks_and_connectors() {
        let bots = r#"{"bots":[{"id":"sentinel","name":"Sentinel","purpose":"Watches.",
            "paused":false,"working":true,"open_cases":1,"needs_you":1}]}"#;
        let cases = r#"{"cases":[{"id":"c_4","bot":"sentinel","kind":"incident",
            "title":"api down","status":"needs_you","priority":"urgent","tainted":false,
            "subjects":[],"summary":"","opened_at":"2026-12-12T03:12:41Z",
            "updated_at":"2026-12-12T03:14:05Z","open_asks":["a_7"]}]}"#;
        let asks = r#"{"asks":[{"id":"a_7","case":"c_4","asker":"sentinel","question":"Restart?",
            "options":[{"key":"A","label":"Restart"}],"status":"open",
            "opened_at":"2026-12-12T03:14:05Z"}]}"#;
        let connectors = r#"{"connectors":[{"name":"kuma","type":"kuma","ok":true}]}"#;
        let usage = r#"{"five_hour":{"percent":42.0,"resets_at":"2026-12-12T05:00:00Z"},
            "fresh":true,"held":[{"wake":"w_9","case":"c_4","bot":"sentinel",
            "priority":"background","why":"ceiling"}]}"#;
        let schedules = r#"{"schedules":[{"bot":"herald","watch":"weekday-briefing",
            "cron":"0 7 * * 1-5","tz":"Europe/Amsterdam","paused":false,"precheck":null,
            "next_due":"2026-12-14T06:00:00Z","last_due":null,"last_outcome":null}]}"#;
        let features = r#"["connectors","usage","schedules"]"#;
        let host = HOST_WITH_CONNECTORS.replace(r#"["connectors"]"#, features);
        let (url, heard) = answer_in_turn(
            [host.as_str(), bots, cases, asks, connectors, usage, schedules]
                .map(|body| json("200 OK", body))
                .to_vec(),
        );
        let lists = lists(&BotHost { url, ..ops("h_1", "csb_a") }, "0.9.5").unwrap();
        assert_eq!(lists.host.name, "ops");
        assert!(lists.bots[0].working);
        assert_eq!(lists.cases[0].open_asks, ["a_7"]);
        assert_eq!(lists.asks[0].options[0].label, "Restart");
        assert!(lists.connectors[0].ok);
        let usage = lists.usage.unwrap();
        assert_eq!(usage.five_hour.unwrap().percent, 42.0);
        assert_eq!(usage.held[0].why, "ceiling");
        assert_eq!(lists.schedules[0].next_due.as_deref(), Some("2026-12-14T06:00:00Z"));
        let heard: Vec<_> = heard.iter().take(7).collect();
        let lines: Vec<_> = heard.iter().map(|h| h.request_line.as_str()).collect();
        assert_eq!(
            lines,
            [
                "GET /v1/host HTTP/1.1",
                "GET /v1/bots HTTP/1.1",
                "GET /v1/cases?status=open,needs_you&limit=200 HTTP/1.1",
                "GET /v1/asks?limit=500 HTTP/1.1",
                "GET /v1/connectors HTTP/1.1",
                "GET /v1/usage HTTP/1.1",
                "GET /v1/schedules HTTP/1.1",
            ]
        );
        assert!(heard.iter().all(|h| h.authorization.as_deref() == Some("Bearer csb_a")));
    }

    #[test]
    fn a_host_that_offers_no_connectors_is_not_asked_for_them() {
        let (url, heard) = answer_in_turn(
            [HOST_INFO, r#"{"bots":[]}"#, r#"{"cases":[]}"#, r#"{"asks":[]}"#]
                .map(|body| json("200 OK", body))
                .to_vec(),
        );
        let lists = lists(&BotHost { url, ..ops("h_1", "csb_a") }, "0.9.5").unwrap();
        assert!(lists.connectors.is_empty());
        assert_eq!(lists.usage, None);
        assert!(lists.schedules.is_empty());
        let asked: Vec<String> = heard.iter().take(4).map(|h| h.request_line).collect();
        assert_eq!(asked.last().unwrap(), "GET /v1/asks?limit=500 HTTP/1.1");
    }

    #[test]
    fn the_lists_of_a_host_with_a_newer_api_stop_at_the_host() {
        let answer = format!(r#"{{"api_version":{}}}"#, API_VERSION + 1);
        let (url, _) = answer_once(json("200 OK", &answer));
        let err = lists(&BotHost { url, ..ops("h_1", "csb_a") }, "0.9.5").unwrap_err();
        assert_eq!(err, HostError::NeedsNewerApp(API_VERSION + 1));
    }

    #[test]
    fn an_answer_posts_the_option_with_the_token() {
        let (url, heard) = answer_once(reply("204 No Content", "", ""));
        answer(&BotHost { url, ..ops("h_1", "csb_a") }, "0.9.5", "a_7", "B", None).unwrap();
        let heard = heard.recv().unwrap();
        assert_eq!(heard.request_line, "POST /v1/asks/a_7/answer HTTP/1.1");
        assert_eq!(heard.authorization.as_deref(), Some("Bearer csb_a"));
        assert_eq!(heard.body, r#"{"option":"B"}"#);
    }

    #[test]
    fn an_approval_sends_the_hash_shown_and_the_pin() {
        let (url, heard) = answer_once(reply("204 No Content", "", ""));
        let pin = Some("482913".into());
        let approval = Approval { hash: "sha256:ab".into(), pin, ..Default::default() };
        let host = BotHost { url, ..ops("h_1", "csb_a") };
        answer(&host, "0.9.5", "a_7", "A", Some(&approval)).unwrap();
        let heard = heard.recv().unwrap();
        assert_eq!(heard.body, r#"{"option":"A","hash":"sha256:ab","pin":"482913"}"#);
    }

    #[test]
    fn an_approval_of_a_bot_names_the_rights_ticked_and_none_as_an_empty_list() {
        for (ticked, sent) in [
            (vec!["read:docker-ps".to_string()], r#"["read:docker-ps"]"#),
            (Vec::new(), "[]"),
        ] {
            let (url, heard) = answer_once(reply("204 No Content", "", ""));
            let rights = Some(ticked);
            let approval = Approval { hash: "sha256:ab".into(), rights, ..Default::default() };
            let host = BotHost { url, ..ops("h_1", "csb_a") };
            answer(&host, "0.9.5", "a_7", "A", Some(&approval)).unwrap();
            let body = heard.recv().unwrap().body;
            assert_eq!(body, format!(r#"{{"option":"A","hash":"sha256:ab","rights":{sent}}}"#));
        }
    }

    #[test]
    fn a_bot_is_made_and_removed_on_its_routes_and_a_refusal_says_why() {
        let (url, heard) = answer_once(json("201 Created", r#"{"bot":"penny-2","case":"c_4"}"#));
        let host = BotHost { url, ..ops("h_1", "csb_a") };
        let made = make_bot(&host, "0.9.5", "Penny", None, false, "b_1").unwrap();
        assert_eq!((made.bot.as_str(), made.case.as_str()), ("penny-2", "c_4"));
        let heard = heard.recv().unwrap();
        assert_eq!(heard.request_line, "POST /v1/bots HTTP/1.1");
        assert_eq!(heard.authorization.as_deref(), Some("Bearer csb_a"));
        assert_eq!(heard.body, r#"{"name":"Penny","client_id":"b_1"}"#);

        let (url, heard) = answer_once(json("201 Created", r#"{"bot":"penny","case":"c_5"}"#));
        let host = BotHost { url, ..ops("h_1", "csb_a") };
        make_bot(&host, "0.9.5", "Penny", Some("Do my filing."), false, "b_2").unwrap();
        let body = heard.recv().unwrap().body;
        assert_eq!(body, r#"{"name":"Penny","note":"Do my filing.","client_id":"b_2"}"#);

        let (url, heard) = answer_once(json("201 Created", r#"{"bot":"chief","case":"c_6"}"#));
        let host = BotHost { url, ..ops("h_1", "csb_a") };
        make_bot(&host, "0.9.5", "Chief", None, true, "b_3").unwrap();
        let body = heard.recv().unwrap().body;
        assert_eq!(body, r#"{"name":"Chief","client_id":"b_3","by_default":true}"#);

        let (url, heard) = answer_once(reply("204 No Content", "", ""));
        remove_bot(&BotHost { url, ..ops("h_1", "csb_a") }, "0.9.5", "penny-2").unwrap();
        assert_eq!(heard.recv().unwrap().request_line, "DELETE /v1/bots/penny-2 HTTP/1.1");

        let why = r#"{"error":{"code":"bot_working","message":"The bot is working now."}}"#;
        let (url, _) = answer_once(json("409 Conflict", why));
        let refused = remove_bot(&BotHost { url, ..ops("h_1", "csb_a") }, "0.9.5", "penny-2");
        assert!(refused.unwrap_err().to_string().contains("The bot is working now."));
    }

    #[test]
    fn a_revision_posts_the_input_and_reads_the_new_proposal() {
        let (url, heard) = answer_once(json(
            "200 OK",
            r#"{"proposal":{"id":"p_2","hash":"sha256:cd","status":"open"}}"#,
        ));
        let host = BotHost { url, ..ops("h_1", "csb_a") };
        let input = serde_json::json!({ "container": "web" });
        let proposal = revise(&host, "0.9.5", "a_7", &input).unwrap();
        assert_eq!(proposal["id"], "p_2");
        let heard = heard.recv().unwrap();
        assert_eq!(heard.request_line, "POST /v1/asks/a_7/revise HTTP/1.1");
        assert_eq!(heard.body, r#"{"input":{"container":"web"}}"#);
    }

    #[test]
    fn a_memory_is_read_and_its_changes_post_to_the_bots_routes() {
        let view = r#"{"files":[{"file":"MEMORY.md","lines":3,
            "facts":[{"text":"api runs on web-1","date":"2026-11-02","source":"owner"}]}],
            "pending":[{"id":"m_3","change":"remember","file":"MEMORY.md","fact":"x",
            "case":"c_4","wake":"w_9","at":"2026-12-12T03:12:41Z"}]}"#;
        let (url, heard) = answer_once(json("200 OK", view));
        let host = BotHost { url, ..ops("h_1", "csb_a") };
        let read = memory(&host, "0.9.5", "sentinel").unwrap();
        assert_eq!(read.files[0].facts[0].source.as_deref(), Some("owner"));
        assert_eq!(read.pending[0].id, "m_3");
        let heard = heard.recv().unwrap();
        assert_eq!(heard.request_line, "GET /v1/bots/sentinel/memory HTTP/1.1");

        let (url, heard) = answer_once(json("200 OK", r#"{"commit":"abc123"}"#));
        let host = BotHost { url, ..ops("h_1", "csb_a") };
        let commit = revert_memory(&host, "0.9.5", "sentinel", "def456").unwrap();
        assert_eq!(commit.as_deref(), Some("abc123"));
        let heard = heard.recv().unwrap();
        assert_eq!(heard.request_line, "POST /v1/bots/sentinel/memory/revert HTTP/1.1");
        assert_eq!(heard.body, r#"{"commit":"def456"}"#);

        let results = r#"{"results":[{"id":"m_3","outcome":"refused","why":"gone"}]}"#;
        let (url, heard) = answer_once(json("200 OK", results));
        let host = BotHost { url, ..ops("h_1", "csb_a") };
        let pending = ["m_3".to_string()];
        let settled = settle_memory(&host, "0.9.5", "sentinel", &pending, false).unwrap();
        assert_eq!(settled[0].outcome, "refused");
        assert_eq!(settled[0].why.as_deref(), Some("gone"));
        let heard = heard.recv().unwrap();
        assert_eq!(heard.request_line, "POST /v1/bots/sentinel/memory/reject HTTP/1.1");
        assert_eq!(heard.body, r#"{"pending":["m_3"]}"#);
    }

    #[test]
    fn an_answer_to_a_closed_ask_reads_as_the_hosts_own_words() {
        let (url, _) = answer_once(json(
            "409 Conflict",
            r#"{"error":{"code":"ask_closed","message":"That ask was answered already."}}"#,
        ));
        let host = BotHost { url, ..ops("h_1", "csb_a") };
        let err = answer(&host, "0.9.5", "a_7", "B", None).unwrap_err();
        assert_eq!(err, HostError::Failed("That ask was answered already.".into()));
    }

    #[test]
    fn an_ask_id_stays_one_segment_of_the_path() {
        let (url, heard) = answer_once(reply("204 No Content", "", ""));
        answer(&BotHost { url, ..ops("h_1", "csb_a") }, "0.9.5", "a_7/../x?y", "B", None).unwrap();
        let heard = heard.recv().unwrap();
        assert_eq!(heard.request_line, "POST /v1/asks/a_7%2F..%2Fx%3Fy/answer HTTP/1.1");
    }

    const CASE: &str = r#"{"id":"c_4","bot":"sentinel","kind":"chat","title":"disk?",
        "status":"open","priority":"normal","tainted":false,"subjects":[],"summary":"",
        "opened_at":"2026-12-12T03:12:41Z","updated_at":"2026-12-12T03:14:05Z","open_asks":[]}"#;

    #[test]
    fn a_bots_cases_are_read_newest_first_whatever_their_status() {
        let (url, heard) = answer_once(json("200 OK", &format!(r#"{{"cases":[{CASE}]}}"#)));
        let cases = cases(&BotHost { url, ..ops("h_1", "csb_a") }, "0.9.5", "sen tinel&x").unwrap();
        assert_eq!(cases[0].id, "c_4");
        let heard = heard.recv().unwrap();
        assert_eq!(heard.request_line, "GET /v1/cases?bot=sen+tinel%26x&limit=200 HTTP/1.1");
        assert_eq!(heard.authorization.as_deref(), Some("Bearer csb_a"));
    }

    #[test]
    fn a_case_is_read_with_its_timeline() {
        let detail = CASE.replace(
            r#""open_asks":[]}"#,
            r#""open_asks":[],"timeline":[{"id":1,"at":"2026-12-12T03:12:41Z","kind":"event",
                "data":{"body":"disk?"}}]}"#,
        );
        let (url, heard) = answer_once(json("200 OK", &detail));
        let detail = case(&BotHost { url, ..ops("h_1", "csb_a") }, "0.9.5", "c_4", None).unwrap();
        assert_eq!(detail.case.title, "disk?");
        assert_eq!(detail.timeline[0].data["body"], "disk?");
        assert_eq!(heard.recv().unwrap().request_line, "GET /v1/cases/c_4?limit=200 HTTP/1.1");
        let empty = CASE.replace(r#""open_asks":[]}"#, r#""open_asks":[],"timeline":[]}"#);
        let (url, heard) = answer_once(json("200 OK", &empty));
        case(&BotHost { url, ..ops("h_1", "csb_a") }, "0.9.5", "c_4", Some(7)).unwrap();
        let line = heard.recv().unwrap().request_line;
        assert_eq!(line, "GET /v1/cases/c_4?limit=200&before=7 HTTP/1.1");
    }

    #[test]
    fn a_new_conversation_posts_the_bot_the_text_and_its_id() {
        let (url, heard) = answer_once(json("201 Created", r#"{"case":"c_5","wake":"w_9"}"#));
        let host = BotHost { url, ..ops("h_1", "csb_a") };
        let posted = start_chat(&host, "0.9.5", "sentinel", "Is disk ok?", "m_1").unwrap();
        assert_eq!((posted.case.as_str(), posted.wake.as_deref()), ("c_5", Some("w_9")));
        let heard = heard.recv().unwrap();
        assert_eq!(heard.request_line, "POST /v1/cases HTTP/1.1");
        assert_eq!(heard.authorization.as_deref(), Some("Bearer csb_a"));
        let sent: NewChat = serde_json::from_str(&heard.body).unwrap();
        assert_eq!(
            (sent.bot.as_str(), sent.text.as_str(), sent.client_id.as_deref()),
            ("sentinel", "Is disk ok?", Some("m_1"))
        );
    }

    #[test]
    fn a_message_posts_to_its_case_and_says_which_case_took_it() {
        let (url, heard) = answer_once(json("202 Accepted", r#"{"case":"c_6"}"#));
        let host = BotHost { url, ..ops("h_1", "csb_a") };
        let posted = write(&host, "0.9.5", "c_4", "And now?", "m_2").unwrap();
        assert_eq!((posted.case.as_str(), posted.wake), ("c_6", None));
        let heard = heard.recv().unwrap();
        assert_eq!(heard.request_line, "POST /v1/cases/c_4/messages HTTP/1.1");
        let sent: NewMessage = serde_json::from_str(&heard.body).unwrap();
        assert_eq!((sent.text.as_str(), sent.client_id.as_deref()), ("And now?", Some("m_2")));
    }

    #[test]
    fn a_case_is_resolved_and_reopened_by_the_owner() {
        let (url, heard) = answer_in_turn(vec![
            reply("204 No Content", "", ""),
            reply("204 No Content", "", ""),
        ]);
        let host = BotHost { url, ..ops("h_1", "csb_a") };
        move_case(&host, "0.9.5", "c_4", CaseMove::Resolve).unwrap();
        move_case(&host, "0.9.5", "c_4", CaseMove::Reopen).unwrap();
        let lines: Vec<String> = heard.iter().take(2).map(|h| h.request_line).collect();
        assert_eq!(
            lines,
            ["POST /v1/cases/c_4/resolve HTTP/1.1", "POST /v1/cases/c_4/reopen HTTP/1.1"]
        );
    }

    #[test]
    fn a_phone_is_listed_paired_with_the_pin_and_signed_out() {
        let phone = r#"{"id":"d_2","name":"Pixel","platform":"android",
                        "paired_at":"2026-12-10T09:30:00Z"}"#;
        let link = "https://bots.example.ts.net:8443/#pair=7KQ-4HX-29P";
        let code = format!(r#"{{"link":"{link}","expires_at":"2026-12-10T09:40:00Z"}}"#);
        let (url, heard) = answer_in_turn(vec![
            json("200 OK", &format!(r#"{{"phones":[{phone}]}}"#)),
            json("200 OK", &code),
            reply("204 No Content", "", ""),
        ]);
        let host = BotHost { url, ..ops("h_1", "csb_a") };
        assert_eq!(phones(&host, "0.9.5").unwrap()[0].name, "Pixel");
        let made = phone_code(&host, "0.9.5", Some("Ann".into()), "482913".into()).unwrap();
        assert_eq!(made.link, link);
        sign_out_phone(&host, "0.9.5", "d_2").unwrap();
        assert_eq!(heard.recv().unwrap().request_line, "GET /v1/phones HTTP/1.1");
        let asked = heard.recv().unwrap();
        assert_eq!(asked.request_line, "POST /v1/phones/code HTTP/1.1");
        assert_eq!(asked.body, r#"{"device":"Ann","pin":"482913"}"#);
        let ended = heard.recv().unwrap().request_line;
        assert_eq!(ended, "POST /v1/phones/d_2/sign-out HTTP/1.1");
    }

    #[test]
    fn the_hosts_own_case_refuses_to_resolve_in_its_words() {
        let (url, _) = answer_once(json(
            "409 Conflict",
            r#"{"error":{"code":"host_case","message":"The host's own case never closes."}}"#,
        ));
        let host = BotHost { url, ..ops("h_1", "csb_a") };
        let err = move_case(&host, "0.9.5", "c_1", CaseMove::Resolve).unwrap_err();
        assert_eq!(err, HostError::Failed("The host's own case never closes.".into()));
    }

    #[test]
    fn a_revoked_device_is_signed_out_and_a_proxys_401_is_not() {
        let (url, _) = answer_once(json(
            "401 Unauthorized",
            r#"{"error":{"code":"revoked","message":"This device was signed out."}}"#,
        ));
        let err = check(&BotHost { url, ..ops("h_1", "csb_a") }, "0.9.5").unwrap_err();
        assert_eq!(err, HostError::SignedOut);
        let (url, _) =
            answer_once(reply("401 Unauthorized", "WWW-Authenticate: Basic\r\n", ""));
        let err = check(&BotHost { url, ..ops("h_1", "csb_a") }, "0.9.5").unwrap_err();
        assert_eq!(err, HostError::Failed("The host answered 401 Unauthorized.".into()));
    }

    #[test]
    fn a_redirect_is_not_followed_with_the_token_and_names_where_it_points() {
        let (url, _) = answer_once(reply(
            "301 Moved Permanently",
            "Location: https://ops.example.com/v1/host\r\n",
            "",
        ));
        let err = check(&BotHost { url, ..ops("h_1", "csb_a") }, "0.9.5").unwrap_err();
        assert_eq!(
            err.to_string(),
            "The host answered 301 Moved Permanently and points to \
             https://ops.example.com/v1/host. Use that address."
        );
    }

    #[test]
    fn a_host_that_does_not_answer_is_unreachable() {
        let url = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}", listener.local_addr().unwrap())
        };
        let err = check(&BotHost { url, ..ops("h_1", "csb_a") }, "0.9.5").unwrap_err();
        assert!(matches!(err, HostError::Unreachable(_)), "{err:?}");
        let said = err.to_string();
        assert!(said.starts_with("No answer: "), "{said}");
        assert!(!said.contains("error sending request"), "{said}");
        assert!(!said.contains("127.0.0.1"), "{said}");
    }
}
