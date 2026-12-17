//! The connectors `connectors.json` names: Uptime Kuma, generic webhooks, mailboxes, FreeScout
//! and the bots repo's push webhook. See `docs/bots/connectors.md`.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use anyhow::{Result, bail};
use serde::Deserialize;

use crate::time::Millis;
use crate::{claude, paths, webhook};

/// The names no connector may take: the host's own events and the CodeScope channel use them.
pub const RESERVED: [&str; 2] = [crate::config::HOST, "codescope"];

/// The secrets the host keeps for itself, which no connector may name.
pub const HOST_SECRETS: [&str; 7] = [
    claude::TOKEN_SECRET,
    claude::API_KEY_SECRET,
    paths::DEPLOY_KEY,
    paths::REPO_TOKEN,
    paths::READER_KEY,
    paths::ACTOR_KEY,
    paths::ANSIBLE_KEY,
];

/// Whether the host keeps the secret `name` for itself, whether it is there yet or not.
pub fn is_hosts_own(name: &str) -> bool {
    // `repo-<name>-key` signs in at a repository of `repos.json`.
    HOST_SECRETS.contains(&name) || name.starts_with("repo-") && name.ends_with("-key")
}

/// The header a signature comes in when `connectors.json` names none; GitHub, Gitea and
/// Forgejo all send it.
pub const SIGNATURE_HEADER: &str = "X-Hub-Signature-256";

/// One connector of `connectors.json`, which names it by its key there.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Connector {
    /// Uptime Kuma: its webhook notification, and a reconcile from its `/metrics`.
    Kuma(Kuma),
    /// Anything that can POST JSON, mapped to an event by JSON pointers.
    Webhook(Webhook),
    /// The bots repo's push webhook: a reason to fetch at once, and no event.
    RepoPush(RepoPush),
    /// A mailbox the host reads over IMAP: no hook, each new message an event.
    Mail(Mailbox),
    /// FreeScout: its signed webhook, a reconcile from its API, and notes and replies.
    #[serde(rename = "freescout")]
    FreeScout(FreeScout),
    /// The board: issues filed on GitHub or Gitea with an account of the host's own.
    Board(Board),
    /// A connection: a service with an HTTP API, described by its requests.
    Api(crate::connection::Connection),
}

/// The board's settings: the Git hosts the host files issues on, and the repositories
/// `board.file` may file in, each with the board its issues go on.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Board {
    /// Each Git host, by a name the owner picks, which starts a repository's name.
    pub hosts: BTreeMap<String, GitHost>,
    /// Each repository, by `<host>/<owner>/<repo>`.
    pub repos: BTreeMap<String, BoardRepo>,
}

/// A Git host and the host's own account there.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHost {
    /// `github` or `gitea`.
    pub kind: GitKind,
    /// Where its API answers. For GitHub `https://api.github.com` unless given; for Gitea the
    /// server's address, `https://git.example.com`, its API under `api/v1/`.
    #[serde(default)]
    pub url: Option<String>,
    /// The token of the host's own account there, never the owner's.
    pub token: SecretRef,
}

impl GitHost {
    /// Where its API answers.
    pub fn api(&self) -> String {
        let url = match (self.kind, &self.url) {
            (_, Some(url)) => url.as_str(),
            (GitKind::GitHub, None) => "https://api.github.com",
            (GitKind::Gitea, None) => "",
        };
        url.trim_end_matches('/').to_string()
    }

    /// Where its pages and its repositories are.
    pub fn web(&self) -> String {
        let api = self.api();
        match self.kind {
            GitKind::GitHub if api == "https://api.github.com" => "https://github.com".into(),
            GitKind::GitHub => api.strip_suffix("/api/v3").unwrap_or(&api).to_string(),
            GitKind::Gitea => api,
        }
    }
}

/// Which Git host it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum GitKind {
    /// GitHub, or GitHub Enterprise Server by its `url`.
    #[serde(rename = "github")]
    GitHub,
    /// Gitea 28 or later.
    #[serde(rename = "gitea")]
    Gitea,
}

/// A repository `board.file` may file in.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoardRepo {
    /// The board its issues go on, by the address of its page.
    pub board: String,
}

/// A secret in the host's secret store, by its file name there.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretRef {
    /// The file name in the secret store.
    pub secret: String,
}

/// An HMAC-SHA256 of the request body, keyed with a secret, as hex in a header; a `sha256=`
/// before it is allowed.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signature {
    /// The key's file name in the secret store.
    pub secret: String,
    /// The header that carries it; `X-Hub-Signature-256` by default.
    #[serde(default = "signature_header")]
    pub header: String,
}

fn signature_header() -> String {
    SIGNATURE_HEADER.to_string()
}

/// Uptime Kuma's settings.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Kuma {
    /// Where Kuma answers, `http://kuma.lan:3001`; the host reads `/metrics` there.
    pub url: String,
    /// The bearer token Kuma sends through its *Additional Headers*.
    pub token: SecretRef,
    /// The Kuma API key `/metrics` takes as basic auth with an empty user.
    pub metrics_key: SecretRef,
    /// The monitors the host takes news of; every one when absent.
    #[serde(default)]
    pub monitors: Option<Vec<Picked>>,
}

impl Kuma {
    /// Whether the host takes news of the monitor `id`, which Kuma names `name`.
    pub fn follows(&self, id: u64, name: &str) -> bool {
        self.monitors
            .as_ref()
            .is_none_or(|picked| picked.iter().any(|picked| picked.is(id, name)))
    }
}

/// One of Kuma's monitors, as `connectors.json` picks it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged, expecting = "a monitor is its name in Kuma or its number there")]
pub enum Picked {
    /// Its number, the last part of its page's address in Kuma.
    Id(u64),
    /// Its name, whole.
    Name(String),
}

impl Picked {
    /// Whether this is the monitor `id`, which Kuma names `name`.
    pub fn is(&self, id: u64, name: &str) -> bool {
        match self {
            Picked::Id(picked) => *picked == id,
            Picked::Name(picked) => picked == name,
        }
    }
}

impl std::fmt::Display for Picked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Picked::Id(id) => write!(f, "{id}"),
            Picked::Name(name) => write!(f, "{name:?}"),
        }
    }
}

/// FreeScout's settings: its API, the user the host posts as, and the webhook's secret.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FreeScout {
    /// Where FreeScout answers, `https://help.example.com`; its API is under `api/` there.
    pub url: String,
    /// The id of the FreeScout user a note or a reply is posted as: one of the host's own.
    pub user: u64,
    /// That user's API key, sent in `X-FreeScout-API-Key`.
    pub api_key: SecretRef,
    /// The key FreeScout signs its webhook with (*Manage » API & Webhooks*).
    pub webhook_secret: SecretRef,
}

/// A generic webhook's settings: a bearer token, a signature or both.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Webhook {
    /// The token the sender puts in `Authorization: Bearer`.
    #[serde(default)]
    pub token: Option<SecretRef>,
    /// The signature the sender puts in a header.
    #[serde(default)]
    pub signature: Option<Signature>,
    /// Where the event's fields come from in the body.
    pub map: Mapping,
    /// Whether the hook carries what someone outside wrote, such as a form; its events then
    /// taint their case. False by default: a machine of the owner's posts.
    #[serde(default)]
    pub outside: bool,
}

/// Each of an event's fields as a JSON pointer into the body (`/event`), or as fixed text.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mapping {
    /// The event's kind: letters, digits, `.`, `_` and `-`.
    pub kind: String,
    /// The subject after the connector's name and a colon.
    pub subject: String,
    /// One line; the kind when absent.
    #[serde(default)]
    pub title: Option<String>,
    /// A pointer to the sender's own ID for the event; without one, a hash of the body
    /// deduplicates for a day.
    #[serde(default)]
    pub id: Option<String>,
}

/// The bots repo's push webhook settings: a bearer token, a signature or both.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepoPush {
    /// The token the sender puts in `Authorization: Bearer`.
    #[serde(default)]
    pub token: Option<SecretRef>,
    /// The signature the sender puts in a header.
    #[serde(default)]
    pub signature: Option<Signature>,
}

/// A mailbox: where the host reads it and whose server vouches for its senders.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mailbox {
    /// The IMAP server.
    pub imap: Imap,
    /// The user the host logs in as.
    pub user: String,
    /// The address a reply goes out from; a draft needs it.
    #[serde(default)]
    pub address: Option<String>,
    /// The SMTP server a reply is sent through; `mail.send` needs it.
    #[serde(default)]
    pub smtp: Option<Smtp>,
    /// That user's password, or an app password.
    pub password: SecretRef,
    /// The authserv-id the owner's receiving server writes into `Authentication-Results`; only
    /// its topmost header counts (`security.md` §3). Without it nobody vouches for a sender, so
    /// each mail is from outside.
    #[serde(default)]
    pub authserv_id: Option<String>,
    /// The folder read; `INBOX` by default.
    #[serde(default = "inbox")]
    pub folder: String,
}

fn inbox() -> String {
    "INBOX".to_string()
}

/// An IMAP server: TLS from the first byte, on 993 unless `port` says otherwise.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Imap {
    pub host: String,
    #[serde(default)]
    pub port: Option<u16>,
    /// False only for a server on this machine's loopback, where a lab runs one without TLS.
    #[serde(default = "yes")]
    pub tls: bool,
}

fn yes() -> bool {
    true
}

impl Imap {
    /// The port: the one named, else 993 with TLS and 143 without.
    pub fn port(&self) -> u16 {
        self.port.unwrap_or(if self.tls { 993 } else { 143 })
    }
}

/// An SMTP server: TLS from the first byte (RFC 8314), on 465 unless `port` says otherwise, or
/// with `starttls` before anything else is said, on 587. The host logs in with the mailbox's user
/// and password.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Smtp {
    pub host: String,
    #[serde(default)]
    pub port: Option<u16>,
    /// False only for a server on this machine's loopback, where a lab runs one without TLS.
    #[serde(default = "yes")]
    pub tls: bool,
    /// The server starts without TLS and turns it on when asked (RFC 3207). The host sends
    /// nothing, and no password, to one that does not.
    #[serde(default)]
    pub starttls: bool,
}

impl Smtp {
    /// The port: the one named, else 465 with TLS, 587 with STARTTLS and 25 without either.
    pub fn port(&self) -> u16 {
        self.port.unwrap_or(match (self.tls, self.starttls) {
            (true, false) => 465,
            (true, true) => 587,
            (false, _) => 25,
        })
    }
}

/// How a hook proves it comes from its sender; every part named must hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Auth<'a> {
    /// The bearer token's secret.
    pub token: Option<&'a SecretRef>,
    /// The signature's secret and header.
    pub signature: Option<&'a Signature>,
    /// FreeScout's key: an HMAC-SHA1 of the body, base64, in `X-FreeScout-Signature`.
    pub freescout: Option<&'a SecretRef>,
}

impl Connector {
    /// What its hook asks of a request.
    pub fn auth(&self) -> Auth<'_> {
        match self {
            Connector::Kuma(kuma) => Auth {
                token: Some(&kuma.token),
                signature: None,
                freescout: None,
            },
            Connector::Webhook(hook) => Auth {
                token: hook.token.as_ref(),
                signature: hook.signature.as_ref(),
                freescout: None,
            },
            Connector::RepoPush(push) => Auth {
                token: push.token.as_ref(),
                signature: push.signature.as_ref(),
                freescout: None,
            },
            Connector::Mail(_) | Connector::Board(_) | Connector::Api(_) => Auth {
                token: None,
                signature: None,
                freescout: None,
            },
            Connector::FreeScout(freescout) => Auth {
                token: None,
                signature: None,
                freescout: Some(&freescout.webhook_secret),
            },
        }
    }

    /// Whether the host reads its service's state every five minutes: Kuma, FreeScout, and the
    /// issues the board filed.
    pub fn reconciles(&self) -> bool {
        matches!(self, Connector::Kuma(_) | Connector::FreeScout(_) | Connector::Board(_))
    }

    /// Whether it is heard on a hook; a mailbox is read, never posted to, the board is only
    /// written to, and a connection is only asked.
    pub fn has_hook(&self) -> bool {
        !matches!(self, Connector::Mail(_) | Connector::Board(_) | Connector::Api(_))
    }

    /// The events it can report; `None` for a webhook, whose sender names them.
    pub fn events(&self) -> Option<&'static [&'static str]> {
        match self {
            Connector::Kuma(_) => Some(&crate::kuma::EVENTS),
            Connector::Mail(_) => Some(&["mail.received"]),
            Connector::FreeScout(_) => Some(&crate::freescout::EVENTS),
            // A push only has the bots repo synced, and an issue reaches the cases that follow it.
            // A connection only answers.
            Connector::RepoPush(_) | Connector::Board(_) | Connector::Api(_) => Some(&[]),
            Connector::Webhook(_) => None,
        }
    }

    /// The `type` it has in `connectors.json`.
    pub fn kind(&self) -> &'static str {
        match self {
            Connector::Kuma(_) => "kuma",
            Connector::Webhook(_) => "webhook",
            Connector::RepoPush(_) => "repo-push",
            Connector::Mail(_) => "mail",
            Connector::FreeScout(_) => "freescout",
            Connector::Board(_) => "board",
            Connector::Api(_) => "api",
        }
    }

    pub(crate) fn secrets(&self) -> Vec<&str> {
        let mut names = Vec::new();
        let auth = self.auth();
        names.extend(auth.token.map(|t| t.secret.as_str()));
        names.extend(auth.signature.map(|s| s.secret.as_str()));
        names.extend(auth.freescout.map(|s| s.secret.as_str()));
        match self {
            Connector::Kuma(kuma) => names.push(&kuma.metrics_key.secret),
            Connector::Mail(mailbox) => names.push(&mailbox.password.secret),
            Connector::FreeScout(freescout) => names.push(&freescout.api_key.secret),
            Connector::Board(board) => {
                names.extend(board.hosts.values().map(|host| host.token.secret.as_str()));
            }
            Connector::Api(connection) => {
                names.extend(connection.sign_in.iter().map(|how| how.key().secret.as_str()));
            }
            _ => {}
        }
        names
    }
}

/// Which side of a connector a problem is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Part {
    /// Checking what its service posts.
    Hook,
    /// Reading its service's state.
    Reconcile,
    /// The monitors `connectors.json` picks from a Kuma.
    Monitors,
    /// Reading a mailbox.
    Intake,
    /// Making a connection's requests.
    Calls,
}

impl Part {
    /// The name logged with a problem.
    pub fn as_str(self) -> &'static str {
        match self {
            Part::Hook => "hook",
            Part::Reconcile => "reconcile",
            Part::Monitors => "monitors",
            Part::Intake => "intake",
            Part::Calls => "calls",
        }
    }
}

/// What the host knows of one connector's health.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    /// The problem on each part that has one; none is healthy.
    pub problems: BTreeMap<Part, String>,
    /// When the last reconcile finished.
    pub reconciled_at: Option<Millis>,
}

/// The connectors' health, kept in memory; a restart starts healthy and finds out again.
#[derive(Debug, Default)]
pub struct Health(Mutex<BTreeMap<String, Status>>);

impl Health {
    /// Records `why` against `part` of `connector`; true when that is news.
    pub fn fail(&self, connector: &str, part: Part, why: &str) -> bool {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let problems = &mut all.entry(connector.to_string()).or_default().problems;
        problems.insert(part, why.to_string()).as_deref() != Some(why)
    }

    /// Clears the problem of `part` of `connector`; true when there was one.
    pub fn heal(&self, connector: &str, part: Part) -> bool {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.get_mut(connector)
            .is_some_and(|status| status.problems.remove(&part).is_some())
    }

    /// Records that a reconcile of `connector` finished at `at`.
    pub fn reconciled(&self, connector: &str, at: Millis) {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.entry(connector.to_string()).or_default().reconciled_at = Some(at);
    }

    /// Forgets what no longer holds for `connectors`, which follow `before`: a connector gone,
    /// the reconcile of one that no longer reconciles, and what was wrong with the monitors a
    /// Kuma picked before its settings changed.
    pub fn keep(
        &self,
        before: &BTreeMap<String, Connector>,
        connectors: &BTreeMap<String, Connector>,
    ) {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|name, status| match connectors.get(name) {
            None => false,
            Some(connector) => {
                // Only the parts a connector of its type has stay: one renamed to another type
                // keeps no problem it cannot have.
                if !connector.reconciles() {
                    status.problems.remove(&Part::Reconcile);
                    status.reconciled_at = None;
                }
                if before.get(name) != Some(connector) {
                    status.problems.remove(&Part::Monitors);
                }
                if !matches!(connector, Connector::Mail(_)) {
                    status.problems.remove(&Part::Intake);
                }
                if !matches!(connector, Connector::Api(_)) {
                    status.problems.remove(&Part::Calls);
                }
                if !connector.has_hook() {
                    status.problems.remove(&Part::Hook);
                }
                true
            }
        });
    }

    /// What is known of `connector`.
    pub fn of(&self, connector: &str) -> Status {
        let all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.get(connector).cloned().unwrap_or_default()
    }
}

/// Reads `connectors.json` at `root`, none when the file is absent; the first problem fails it.
pub fn load(root: &Path) -> Result<BTreeMap<String, Connector>> {
    if !root.join("connectors.json").exists() {
        return Ok(BTreeMap::new());
    }
    let connectors: BTreeMap<String, Connector> =
        crate::config::read_json(root, "connectors.json")?;
    for (name, connector) in &connectors {
        let at = format!("connectors.json: {name}");
        if !is_name(name) || RESERVED.contains(&name.as_str()) {
            bail!(
                "{at}: a connector's name takes lowercase letters, digits and '-', starts with a \
                 letter, is at most 32 long, and is not {:?} or {:?}",
                RESERVED[0],
                RESERVED[1]
            );
        }
        for secret in connector.secrets() {
            if !is_secret_name(secret) {
                bail!(
                    "{at}: secret {secret:?} is no file name in the secret store: lowercase \
                     letters, digits, '.', '_' and '-', not starting or ending with '.'"
                );
            }
            if is_hosts_own(secret) {
                bail!("{at}: {secret:?} is the host's own secret, which no connector may use");
            }
        }
        if let Some(signature) = connector.auth().signature
            && !is_header_name(&signature.header)
        {
            bail!("{at}: {:?} is no header name", signature.header);
        }
        match connector {
            Connector::Kuma(kuma) => {
                check_url(&at, &kuma.url)?;
                if kuma.monitors.as_ref().is_some_and(Vec::is_empty) {
                    bail!("{at}: monitors picks none; leave it out to follow every monitor");
                }
            }
            Connector::Webhook(hook) => check_mapping(&at, &hook.map)?,
            Connector::RepoPush(_) => {}
            Connector::Mail(mailbox) => check_mailbox(&at, mailbox)?,
            Connector::FreeScout(freescout) => check_freescout(&at, freescout)?,
            Connector::Board(board) => check_board(&at, board)?,
            Connector::Api(connection) => check_connection(&at, connection)?,
        }
        let auth = connector.auth();
        let unsigned = auth.token.is_none() && auth.signature.is_none() && auth.freescout.is_none();
        if connector.has_hook() && unsigned {
            bail!("{at}: a hook needs a token, a signature or both");
        }
    }
    let boards: Vec<&str> = connectors
        .iter()
        .filter(|(_, c)| matches!(c, Connector::Board(_)))
        .map(|(name, _)| name.as_str())
        .collect();
    if boards.len() > 1 {
        bail!("connectors.json: {} are each a board; the host has one", boards.join(" and "));
    }
    Ok(connectors)
}

/// Whether `field` of a webhook's map is a JSON pointer into the body rather than fixed text.
pub fn is_pointer(field: &str) -> bool {
    field.starts_with('/')
}

/// Whether `kind` may be an event's kind: letters, digits, `.`, `_` and `-`, at most 64.
pub fn is_kind(kind: &str) -> bool {
    !kind.is_empty()
        && kind.len() <= 64
        && kind
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn check_mapping(at: &str, map: &Mapping) -> Result<()> {
    let fields = [
        ("kind", Some(&map.kind)),
        ("subject", Some(&map.subject)),
        ("title", map.title.as_ref()),
        ("id", map.id.as_ref()),
    ];
    for (field, value) in fields {
        let Some(value) = value else { continue };
        if is_pointer(value) {
            if !is_pointer_syntax(value) {
                bail!("{at}: map.{field} {value:?} is no JSON pointer: '~' goes before 0 or 1");
            }
        } else if value.trim().is_empty() {
            bail!("{at}: map.{field} is empty");
        }
    }
    if !is_pointer(&map.kind) && !is_kind(&map.kind) {
        bail!(
            "{at}: map.kind {:?} takes letters, digits, '.', '_' and '-', or a JSON pointer",
            map.kind
        );
    }
    if let Some(id) = &map.id
        && !is_pointer(id)
    {
        bail!("{at}: map.id is a JSON pointer such as \"/id\", never fixed text");
    }
    let subject = &map.subject;
    if !is_pointer(subject) && subject.chars().any(char::is_control) {
        bail!("{at}: map.subject holds a control character");
    }
    if !is_pointer(subject) && subject.chars().count() > webhook::FIELD_MAX {
        bail!("{at}: map.subject is longer than {} characters", webhook::FIELD_MAX);
    }
    Ok(())
}

fn plain(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| c.is_ascii_graphic())
}

fn check_server(at: &str, kind: &str, host: &str, tls: bool, port: Option<u16>) -> Result<()> {
    let colon = host.contains(':') && host.parse::<std::net::Ipv6Addr>().is_err();
    if !plain(host) || host.contains(['/', '@']) || colon {
        bail!("{at}: {kind}.host {host:?} is no host name such as \"{kind}.example.com\"");
    }
    if !tls && !is_loopback(host) {
        bail!(
            "{at}: {kind}.tls is false for {host:?}: a password goes in the clear only to a \
             server on this machine (localhost, 127.0.0.1 or ::1)"
        );
    }
    if port == Some(0) {
        bail!("{at}: {kind}.port 0 is no port");
    }
    Ok(())
}

pub(crate) fn check_mailbox(at: &str, mailbox: &Mailbox) -> Result<()> {
    let imap = &mailbox.imap;
    check_server(at, "imap", &imap.host, imap.tls, imap.port)?;
    if let Some(smtp) = &mailbox.smtp {
        check_server(at, "smtp", &smtp.host, smtp.tls, smtp.port)?;
        if smtp.starttls && !smtp.tls {
            bail!("{at}: smtp.starttls turns TLS on, so smtp.tls can't be false beside it");
        }
    }
    if mailbox.user.is_empty() || mailbox.user.chars().any(char::is_control) {
        bail!("{at}: user is empty or holds a control character");
    }
    if let Some(address) = &mailbox.address
        && address.parse::<lettre::Address>().is_err()
    {
        bail!("{at}: address {address:?} is no mail address such as \"support@example.com\"");
    }
    if let Some(id) = &mailbox.authserv_id
        && (!plain(id) || id.contains([';', '(', ')', '"']))
    {
        bail!(
            "{at}: authserv_id {id:?} is no authserv-id: the name your receiving server writes \
             first in Authentication-Results, such as \"mx.example.com\"",
        );
    }
    let folder = &mailbox.folder;
    if folder.is_empty() || folder.chars().any(|c| c.is_control() || c == '"' || c == '\\') {
        bail!("{at}: folder {folder:?} is empty or holds a quote, backslash or control character");
    }
    Ok(())
}

fn check_board(at: &str, board: &Board) -> Result<()> {
    for (name, host) in &board.hosts {
        if !is_name(name) {
            bail!(
                "{at}: Git host {name:?}: a name takes lowercase letters, digits and '-', starts \
                 with a letter, and is at most 32 long"
            );
        }
        if host.kind == GitKind::Gitea && host.url.is_none() {
            bail!(
                "{at}: Git host {name}: a Gitea host needs its url, such as \
                 \"https://git.example.com\""
            );
        }
        let api = host.api();
        check_url(at, &api)?;
        let url = reqwest::Url::parse(&api)?;
        if url.scheme() != "https" && !url.host_str().is_some_and(is_loopback) {
            bail!(
                "{at}: Git host {name}: url {api:?} is http, and its token goes in a header: use \
                 https, or http only to a server on this machine"
            );
        }
    }
    if board.repos.is_empty() {
        bail!("{at}: repos names no repository to file in");
    }
    for (key, repo) in &board.repos {
        let Some((host, owner, name)) = crate::board::repo_parts(key) else {
            bail!(
                "{at}: repos: {key:?} is no <host>/<owner>/<repo>, such as \"github/acme/portal\""
            );
        };
        let Some(git) = board.hosts.get(host) else {
            bail!("{at}: repos: {key} is on {host:?}, which hosts does not name");
        };
        let Some(on) = crate::board::board_at(git, &repo.board) else {
            let like = match git.kind {
                GitKind::GitHub => "https://github.com/orgs/acme/projects/1".to_string(),
                GitKind::Gitea => format!("{}/acme/-/projects/1", git.api()),
            };
            bail!(
                "{at}: repos: {key}: board {:?} is no board's address, such as {like:?}",
                repo.board
            );
        };
        if let crate::board::BoardAt::Gitea { owner: of, repo: Some(only), .. } = &on
            && !(of.eq_ignore_ascii_case(owner) && only.eq_ignore_ascii_case(name))
        {
            bail!(
                "{at}: repos: {key}: board {:?} is another repository's, which holds only its \
                 own issues",
                repo.board
            );
        }
    }
    Ok(())
}

fn check_freescout(at: &str, freescout: &FreeScout) -> Result<()> {
    check_url(at, &freescout.url)?;
    let url = reqwest::Url::parse(&freescout.url)?;
    if url.scheme() != "https" && !url.host_str().is_some_and(is_loopback) {
        bail!(
            "{at}: url {:?} is http: the API key goes in the clear only to a FreeScout on this \
             machine (localhost, 127.0.0.1 or ::1)",
            freescout.url
        );
    }
    if freescout.user == 0 {
        bail!("{at}: user 0 is no FreeScout user; it is the id of the user the host posts as");
    }
    Ok(())
}

/// Checks `connection`, all of it but its key's name; `at` says where it is.
pub(crate) fn check_connection(
    at: &str,
    connection: &crate::connection::Connection,
) -> Result<()> {
    check_service_url(at, &connection.url)?;
    connection.check().map_err(|why| anyhow::anyhow!("{at}: {why}"))
}

/// Checks that `url` is an address a key may go to.
pub(crate) fn check_service_url(at: &str, address: &str) -> Result<()> {
    check_url(at, address)?;
    let url = reqwest::Url::parse(address)?;
    if url.scheme() != "https" && !url.host_str().is_some_and(is_loopback) {
        bail!(
            "{at}: url {:?} is http: a key goes in the clear only to a service on this machine \
             (localhost, 127.0.0.1 or ::1)",
            address
        );
    }
    Ok(())
}

/// Whether `host` names this machine's loopback.
pub fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

fn check_url(at: &str, url: &str) -> Result<()> {
    let parsed = reqwest::Url::parse(url);
    let fine = parsed.as_ref().is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    });
    if !fine {
        bail!(
            "{at}: url {url:?} is no address such as \"http://kuma.lan:3001\": http or https, a \
             host, no user, query or fragment"
        );
    }
    Ok(())
}

pub(crate) fn is_name(name: &str) -> bool {
    name.len() <= 32
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub(crate) fn is_secret_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && !name.ends_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

pub(crate) fn is_header_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

fn is_pointer_syntax(pointer: &str) -> bool {
    let bytes = pointer.as_bytes();
    bytes
        .iter()
        .enumerate()
        .all(|(at, &b)| b != b'~' || matches!(bytes.get(at + 1), Some(b'0' | b'1')))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn load_text(text: &str) -> Result<BTreeMap<String, Connector>> {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("connectors.json"), text).unwrap();
        load(dir.path())
    }

    fn refusal(text: &str) -> String {
        format!("{:#}", load_text(text).unwrap_err())
    }

    pub(crate) const CONNECTORS: &str = r#"{
      "kuma": { "type": "kuma", "url": "http://kuma.lan:3001",
                "token": { "secret": "kuma-hook" }, "metrics_key": { "secret": "kuma-metrics" } },
      "backups": { "type": "webhook", "token": { "secret": "backup-hook" },
                   "signature": { "secret": "backup-hmac" },
                   "map": { "kind": "/event", "subject": "/job", "title": "/message",
                            "id": "/run" } },
      "bots-repo": { "type": "repo-push",
                     "signature": { "secret": "repo-hook", "header": "X-Gitea-Signature" } }
    }"#;

    #[test]
    fn the_three_kinds_load_with_their_secrets_by_name() {
        let connectors = load_text(CONNECTORS).unwrap();
        let Connector::Kuma(kuma) = &connectors["kuma"] else {
            panic!("{:?}", connectors["kuma"])
        };
        assert_eq!(kuma.url, "http://kuma.lan:3001");
        assert_eq!(kuma.metrics_key.secret, "kuma-metrics");
        let Connector::Webhook(hook) = &connectors["backups"] else {
            panic!("{:?}", connectors["backups"])
        };
        assert_eq!(hook.map.id.as_deref(), Some("/run"));
        assert!(!hook.outside);
        let auth = connectors["backups"].auth();
        assert_eq!(auth.signature.unwrap().header, "X-Hub-Signature-256");
        assert_eq!(auth.token.unwrap().secret, "backup-hook");
        let push = connectors["bots-repo"].auth();
        assert_eq!(push.signature.unwrap().header, "X-Gitea-Signature");
        assert_eq!(push.token, None);
        assert_eq!(connectors["bots-repo"].kind(), "repo-push");
    }

    #[test]
    fn a_mailbox_loads_without_a_hook_and_sends_its_password_only_over_tls_or_loopback() {
        let mailbox = r#"{ "support": { "type": "mail", "imap": { "host": "imap.example.com" },
                           "user": "support@example.com", "password": { "secret": "mail-pw" },
                           "authserv_id": "mx.example.com" } }"#;
        let connectors = load_text(mailbox).unwrap();
        let Connector::Mail(read) = &connectors["support"] else {
            panic!("{connectors:?}")
        };
        assert_eq!((read.imap.port(), read.imap.tls, read.folder.as_str()), (993, true, "INBOX"));
        assert_eq!(connectors["support"].secrets(), ["mail-pw"]);
        assert!(!connectors["support"].has_hook());

        let (tls, plain) = (r#""imap.example.com" }"#, r#""imap.example.com", "tls": false }"#);
        let plain = mailbox.replace(tls, plain);
        assert!(refusal(&plain).contains("in the clear only to a server on this machine"));
        for local in ["localhost", "127.0.0.1", "::1"] {
            let lab = plain.replace("imap.example.com", local);
            let connectors = load_text(&lab).unwrap();
            let Connector::Mail(read) = &connectors["support"] else { panic!() };
            assert_eq!(read.imap.port(), 143);
        }
        let bad = [
            ("\"mx.example.com\"", "\"mx.example.com; dmarc=pass\""),
            ("\"mx.example.com\"", "\"\""),
            ("\"imap.example.com\"", "\"imap.example.com/x\""),
        ];
        for (from, to) in bad {
            let refused = load_text(&mailbox.replace(from, to));
            assert!(refused.is_err(), "{to}");
        }
        let odd = mailbox.replace("\"authserv_id\"", "\"folder\": \"a\\\"b\", \"authserv_id\"");
        assert!(refusal(&odd).contains("folder"), "{odd}");
    }

    #[test]
    fn a_mailbox_sends_through_its_smtp_server_over_tls_unless_it_is_a_lab_on_loopback() {
        let mailbox = |smtp: &str| {
            format!(
                r#"{{ "support": {{ "type": "mail", "imap": {{ "host": "imap.example.com" }},
                     "smtp": {smtp}, "user": "support@example.com",
                     "password": {{ "secret": "mail-pw" }}, "address": "support@example.com",
                     "authserv_id": "mx.example.com" }} }}"#
            )
        };
        let smtp_of = |text: &str| {
            let connectors = load_text(text).unwrap();
            let Connector::Mail(read) = &connectors["support"] else { panic!() };
            read.smtp.clone().unwrap()
        };
        let sending = smtp_of(&mailbox(r#"{ "host": "smtp.example.com" }"#));
        assert_eq!((sending.port(), sending.tls), (465, true));
        let lab = smtp_of(&mailbox(r#"{ "host": "127.0.0.1", "port": 1025, "tls": false }"#));
        assert_eq!((lab.port(), lab.tls), (1025, false));
        assert_eq!(smtp_of(&mailbox(r#"{ "host": "::1", "tls": false }"#)).port(), 25);

        let clear = mailbox(r#"{ "host": "smtp.example.com", "tls": false }"#);
        assert!(refusal(&clear).contains("smtp.tls is false"), "{}", refusal(&clear));
        let odd = mailbox(r#"{ "host": "smtp.example.com:465" }"#);
        assert!(refusal(&odd).contains("smtp.host"), "{}", refusal(&odd));
        let zero = mailbox(r#"{ "host": "smtp.example.com", "port": 0 }"#);
        assert!(refusal(&zero).contains("smtp.port 0"), "{}", refusal(&zero));
        let later = smtp_of(&mailbox(r#"{ "host": "smtp.example.com", "starttls": true }"#));
        assert_eq!((later.port(), later.tls, later.starttls), (587, true, true));
        let never = mailbox(r#"{ "host": "::1", "tls": false, "starttls": true }"#);
        assert!(refusal(&never).contains("smtp.starttls turns TLS on"), "{}", refusal(&never));
    }

    #[test]
    fn a_freescout_posts_its_signed_hook_and_takes_its_api_key_only_over_https_or_loopback() {
        let freescout = r#"{ "freescout": { "type": "freescout", "url": "https://help.example.com",
                             "user": 7, "api_key": { "secret": "freescout-key" },
                             "webhook_secret": { "secret": "freescout-hook" } } }"#;
        let connectors = load_text(freescout).unwrap();
        let Connector::FreeScout(read) = &connectors["freescout"] else {
            panic!("{connectors:?}")
        };
        assert_eq!((read.url.as_str(), read.user), ("https://help.example.com", 7));
        let connector = &connectors["freescout"];
        assert_eq!(connector.secrets(), ["freescout-hook", "freescout-key"]);
        assert_eq!(connector.auth().freescout.unwrap().secret, "freescout-hook");
        assert!(connector.auth().token.is_none() && connector.auth().signature.is_none());
        assert!(connector.has_hook());
        assert_eq!(connector.kind(), "freescout");

        let plain = freescout.replace("https://help.example.com", "http://help.example.com");
        assert!(refusal(&plain).contains("only to a FreeScout on this machine"), "{plain}");
        let lab = freescout.replace("https://help.example.com", "http://127.0.0.1:8080/help");
        assert!(load_text(&lab).is_ok());
        let bad = [
            ("\"user\": 7", "\"user\": 0"),
            ("\"user\": 7", "\"user\": \"7\""),
            ("https://help.example.com", "https://me:pw@help.example.com"),
            ("https://help.example.com", "https://help.example.com/?x=1"),
        ];
        for (from, to) in bad {
            assert!(load_text(&freescout.replace(from, to)).is_err(), "{to}");
        }
        let host_key = freescout.replace("freescout-key", crate::paths::DEPLOY_KEY);
        assert!(refusal(&host_key).contains("the host's own secret"), "{host_key}");
    }

    #[test]
    fn no_file_is_no_connector() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load(dir.path()).unwrap().is_empty());
    }

    #[test]
    fn a_hook_without_a_token_or_a_signature_is_refused() {
        let error = refusal(r#"{ "deploys": { "type": "webhook", "map": { "kind": "deploy",
                                "subject": "/service" } } }"#);
        assert!(error.contains("needs a token, a signature or both"), "{error}");
        let error = refusal(r#"{ "repo": { "type": "repo-push" } }"#);
        assert!(error.contains("needs a token"), "{error}");
        let error = refusal(r#"{ "kuma": { "type": "kuma", "url": "http://k:3001",
                                "metrics_key": { "secret": "m" } } }"#);
        assert!(error.contains("token"), "{error}");
    }

    #[test]
    fn a_field_the_host_does_not_know_is_refused() {
        let error = refusal(r#"{ "repo": { "type": "repo-push", "token": { "secret": "t" },
                                "branch": "main" } }"#);
        assert!(error.contains("unknown field `branch`"), "{error}");
        let error = refusal(r#"{ "repo": { "type": "gitlab", "token": { "secret": "t" } } }"#);
        assert!(error.contains("unknown variant `gitlab`"), "{error}");
        let error = refusal(r#"{ "repo": { "type": "repo-push", "token": { "name": "t" } } }"#);
        assert!(error.contains("unknown field `name`"), "{error}");
    }

    #[test]
    fn names_and_secrets_are_checked() {
        let hook = |name: &str, secret: &str| {
            let token = format!(r#"{{ "secret": "{secret}" }}"#);
            format!(r#"{{ "{name}": {{ "type": "repo-push", "token": {token} }} }}"#)
        };
        for name in ["Kuma", "1kuma", "host", "codescope", "k_uma", &"k".repeat(33)] {
            let error = refusal(&hook(name, "t"));
            assert!(error.contains("a connector's name takes"), "{name}: {error}");
        }
        for secret in ["../etc/shadow", ".hidden", "a/b", "", "a b", "Claude-OAuth-Token", "x."] {
            let error = refusal(&hook("repo", secret));
            assert!(error.contains("no file name in the secret store"), "{secret}: {error}");
        }
        for secret in ["claude-oauth-token", "bots-repo-key", "bots-repo-token", "bot-reader-key"] {
            let error = refusal(&hook("repo", secret));
            assert!(error.contains("the host's own secret"), "{secret}: {error}");
        }
        assert!(load_text(&hook("ops-2", "hook_1.key")).is_ok());
    }

    #[test]
    fn a_kuma_url_is_an_address_without_a_user() {
        let kuma = |url: &str| {
            format!(
                r#"{{ "kuma": {{ "type": "kuma", "url": "{url}", "token": {{ "secret": "t" }},
                     "metrics_key": {{ "secret": "m" }} }} }}"#
            )
        };
        for url in ["kuma.lan:3001", "ftp://kuma.lan", "http://u:p@kuma.lan", "http://k/?a=1"] {
            let error = refusal(&kuma(url));
            assert!(error.contains("is no address"), "{url}: {error}");
        }
        assert!(load_text(&kuma("https://status.example.com/kuma")).is_ok());
    }

    #[test]
    fn a_kuma_follows_the_monitors_it_picks_by_name_or_number() {
        let kuma = |monitors: &str| {
            let text = format!(
                r#"{{ "kuma": {{ "type": "kuma", "url": "http://kuma.lan",
                     "token": {{ "secret": "t" }}, "metrics_key": {{ "secret": "m" }}
                     {monitors} }} }}"#
            );
            load_text(&text).map(|connectors| match &connectors["kuma"] {
                Connector::Kuma(kuma) => kuma.clone(),
                other => panic!("{other:?}"),
            })
        };
        let every = kuma("").unwrap();
        assert!(every.follows(1, "web-1 https"));
        let some = kuma(r#", "monitors": ["web-1 https", 13]"#).unwrap();
        assert!(some.follows(12, "web-1 https"));
        assert!(some.follows(13, "renamed since"));
        assert!(!some.follows(14, "web-1"), "a name is picked whole");
        assert!(!some.follows(14, "13"), "a number is no name");
        let error = format!("{:#}", kuma(r#", "monitors": []"#).unwrap_err());
        assert!(error.contains("picks none"), "{error}");
        let error = format!("{:#}", kuma(r#", "monitors": [1.5]"#).unwrap_err());
        assert!(error.contains("its name in Kuma or its number"), "{error}");
    }

    #[test]
    fn a_webhook_map_takes_pointers_or_fixed_text() {
        let hook = |map: &str| {
            let token = r#"{ "secret": "t" }"#;
            format!(r#"{{ "h": {{ "type": "webhook", "token": {token}, "map": {map} }} }}"#)
        };
        let fixed = load_text(&hook(r#"{ "kind": "backup.done", "subject": "nightly" }"#));
        assert!(fixed.is_ok(), "{fixed:?}");
        for (map, says) in [
            (r#"{ "kind": "backup done", "subject": "/a" }"#, "map.kind"),
            (r#"{ "kind": "/a~2", "subject": "/a" }"#, "no JSON pointer"),
            (r#"{ "kind": "/a", "subject": " " }"#, "map.subject is empty"),
            (r#"{ "kind": "/a", "subject": "a\tb" }"#, "map.subject holds a control"),
            (r#"{ "kind": "/a", "subject": "/a", "id": "fixed" }"#, "map.id is a JSON pointer"),
            (r#"{ "kind": "/a" }"#, "missing field `subject`"),
        ] {
            let error = refusal(&hook(map));
            assert!(error.contains(says), "{map}: {error}");
        }
    }

    #[test]
    fn health_is_news_only_when_it_changes() {
        let health = Health::default();
        assert!(health.fail("kuma", Part::Reconcile, "no /metrics"));
        assert!(!health.fail("kuma", Part::Reconcile, "no /metrics"));
        assert!(health.fail("kuma", Part::Reconcile, "401"));
        assert!(health.fail("kuma", Part::Hook, "no secret"));
        assert!(health.heal("kuma", Part::Hook));
        assert!(!health.heal("kuma", Part::Hook));
        assert!(!health.heal("other", Part::Hook));
        health.reconciled("kuma", 7);
        let status = health.of("kuma");
        assert_eq!(status.reconciled_at, Some(7));
        assert_eq!(status.problems[&Part::Reconcile], "401");
        assert_eq!(status.problems.len(), 1);
        assert_eq!(health.of("other"), Status::default());
        health.fail("gone", Part::Hook, "no secret");
        let now = load_text(r#"{ "kuma": { "type": "repo-push", "token": { "secret": "t" } } }"#);
        health.keep(&BTreeMap::new(), &now.unwrap());
        assert_eq!(health.of("gone"), Status::default(), "a connector gone is forgotten");
        assert_eq!(health.of("kuma"), Status::default(), "a repo-push does not reconcile");

        // A mailbox that became a hook, and a hook that became a mailbox, under one name.
        health.fail("inbox", Part::Intake, "login refused");
        health.fail("hooked", Part::Hook, "no secret");
        let now = load_text(
            r#"{ "inbox": { "type": "repo-push", "token": { "secret": "t" } },
                 "hooked": { "type": "mail", "imap": { "host": "imap.example.com" }, "user": "u",
                             "password": { "secret": "p" }, "authserv_id": "mx.example.com" } }"#,
        );
        health.keep(&BTreeMap::new(), &now.unwrap());
        assert_eq!(health.of("inbox"), Status::default(), "a hook has no intake");
        assert_eq!(health.of("hooked"), Status::default(), "a mailbox has no hook");
    }

    #[test]
    fn a_signature_header_is_a_header_name() {
        let error = refusal(
            r#"{ "repo": { "type": "repo-push",
                           "signature": { "secret": "s", "header": "X Sig" } } }"#,
        );
        assert!(error.contains("no header name"), "{error}");
    }
}
