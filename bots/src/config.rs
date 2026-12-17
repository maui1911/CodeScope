//! The bots repo's configuration files, read from a folder exported at one commit.
//! See `docs/bots/README.md` §4.3.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use codescope_bots_proto::{CaseKind, Priority};
use serde::{Deserialize, Serialize};

use crate::actions::{self, Action};
use crate::connectors::{self, Connector};
use crate::git::Git;
use crate::hooks;
use crate::phone;
use crate::reads::{self, ReadTemplate};
use crate::time::{DAY, Millis, parse_duration};

/// The name no bot may take: the host's own case and log entries use it.
pub const HOST: &str = "host";

/// `host.json`: settings of the host itself.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HostConfig {
    /// Shown in CodeScope next to the host's bots.
    pub name: String,
    /// The most wakes that run at once, over all bots; default 2.
    #[serde(default = "default_max_wakes")]
    pub max_wakes: usize,
    /// How many days the audit log keeps; default 365.
    #[serde(default = "default_audit_days")]
    pub audit_days: u32,
    /// The agent backends bots may name, by name; read by the backend, not checked here.
    #[serde(default)]
    pub backends: BTreeMap<String, serde_json::Value>,
    /// Where hooks are heard besides the API's port; read when the host starts.
    #[serde(default)]
    pub hooks: Option<HooksConfig>,
    /// Where the phone page is served; off when absent, and read when the host starts.
    #[serde(default)]
    pub phone: Option<PhoneConfig>,
    /// The repositories an `ansible` action runs from, by the name its `runner.repo` gives.
    #[serde(default)]
    pub repos: BTreeMap<String, RepoSource>,
    /// When each bot's memory is tidied; 03:30 UTC every night when absent.
    #[serde(default)]
    pub tidy: Option<Schedule>,
    /// Whether background work runs when the host has no reading of the plan, as on a setup
    /// token (README §5.6): then it waits only while a wake's warning holds.
    #[serde(default)]
    pub background_without_reading: bool,
}

/// One of `host.json`'s `repos`: where the host fetches it, with the key `repo-<name>-key` of
/// its secret store when there is one.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RepoSource {
    /// What `git fetch` takes: `git@github.com:me/infra.git`, or a path.
    pub url: String,
    /// The branch the host runs from; default `main`.
    #[serde(default = "default_branch")]
    pub branch: String,
}

fn default_branch() -> String {
    "main".into()
}

/// Whether `name` may name one of `host.json`'s `repos`: lowercase letters, digits and `-`,
/// a letter first, and not `bots`, which a proposal's `commits` gives the bots repo's commit.
pub fn is_repo_name(name: &str) -> bool {
    name != "bots"
        && name.len() <= 64
        && name.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn check_repos(host: &HostConfig) -> Result<()> {
    for (name, source) in &host.repos {
        if !is_repo_name(name) {
            bail!("host.json: repos {name:?} is no repository name");
        }
        let url = &source.url;
        if url.is_empty() || url.starts_with('-') || url.chars().any(char::is_control) {
            bail!("host.json: repos.{name}.url {url:?} is no place to fetch from");
        }
        let branch = &source.branch;
        let fits = branch
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'));
        if branch.is_empty() || branch.starts_with(['-', '/']) || branch.contains("..") || !fits
        {
            bail!("host.json: repos.{name}.branch {branch:?} is no branch name");
        }
    }
    Ok(())
}

/// `host.json`'s `hooks`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HooksConfig {
    /// A private address and a port, `10.0.0.5:7342`, served with the hooks alone.
    pub listen: String,
}

/// `host.json`'s `phone`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PhoneConfig {
    /// A loopback address and a port, `127.0.0.1:7343`, for the proxy that brings TLS.
    pub listen: String,
    /// The one address phones open the page at, `https://bots.example.ts.net:8443`.
    pub url: String,
    /// Whether the internet reaches the proxy, as with Tailscale Funnel.
    #[serde(default)]
    pub public: bool,
}

fn default_max_wakes() -> usize {
    2
}

fn default_audit_days() -> u32 {
    365
}

/// One identity, or several, on one channel.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub enum Ids {
    /// A single identity.
    One(String),
    /// Several identities on the same channel.
    Many(Vec<String>),
}

impl Ids {
    /// Whether `value` is one of these identities; e-mail addresses compare without case.
    pub fn contains(&self, value: &str, ignore_case: bool) -> bool {
        let same = |id: &String| {
            if ignore_case {
                id.eq_ignore_ascii_case(value)
            } else {
                id == value
            }
        };
        match self {
            Ids::One(id) => same(id),
            Ids::Many(ids) => ids.iter().any(same),
        }
    }
}

/// `owner.json`: who the owner is on each channel, and how to reach them.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerConfig {
    /// The owner's identity per channel kind (`telegram`, `email`, …); CodeScope needs none.
    #[serde(default)]
    pub ids: BTreeMap<String, Ids>,
    /// The bot that takes a phone message that names no bot and answers no case.
    #[serde(default)]
    pub default_bot: Option<String>,
    /// Channels in the order an ask tries them, quiet hours and escalation.
    #[serde(default)]
    pub reach: Reach,
}

/// How the owner is reached.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Reach {
    /// Channel names, first tried first.
    #[serde(default)]
    pub order: Vec<String>,
    /// How long an ask of that priority waits on one channel before the next; `5m`, `4h`.
    #[serde(default)]
    pub escalate_after: BTreeMap<Priority, String>,
    /// Hours in which only the excepted priority reaches the owner.
    #[serde(default)]
    pub quiet: Option<Quiet>,
    /// Whether a notification holds the question; without it, only who asks. A bot writes its
    /// question itself and can quote a customer in it, and a locked screen shows it to anyone.
    #[serde(default)]
    pub preview: bool,
}

/// Quiet hours.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Quiet {
    /// `HH:MM`.
    pub from: String,
    /// `HH:MM`; before `from` means the next day.
    pub to: String,
    /// The priority that still gets through, with any more urgent one.
    #[serde(default)]
    pub except: Option<Priority>,
    /// The IANA time zone they are in, `Europe/Amsterdam`; the machine's own without it.
    #[serde(default)]
    pub tz: Option<String>,
}

/// `bot.json`: what one bot is and may do.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BotConfig {
    /// Display name; the folder name is the bot's id.
    pub name: String,
    /// One line shown in CodeScope.
    pub purpose: String,
    /// The agent backend and its fallback.
    pub backend: BackendChoice,
    /// The sandbox a wake runs in.
    #[serde(default)]
    pub sandbox: Sandbox,
    /// What the bot's reads may reach.
    #[serde(default)]
    pub reach: BotReach,
    /// The actions this bot may act on or propose; none by default.
    #[serde(default)]
    pub actions: Vec<String>,
    /// The priority of a wake its watch names none for; normal by default.
    #[serde(default = "normal")]
    pub priority: Priority,
    /// Limits per wake and per hour.
    #[serde(default)]
    pub budgets: Budgets,
}

fn normal() -> Priority {
    Priority::Normal
}

/// Which backend a bot runs on.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BackendChoice {
    /// A backend named in `host.json`.
    pub agent: String,
    /// The backend an urgent wake falls back to when the first cannot run.
    #[serde(default)]
    pub fallback: Option<String>,
    /// Passed to the agent as its effort; the backend checks the value.
    #[serde(default)]
    pub effort: Option<String>,
}

/// The kind of sandbox a wake runs in.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Sandbox {
    /// Only `container` exists.
    pub kind: SandboxKind,
}

impl Default for Sandbox {
    fn default() -> Self {
        Sandbox {
            kind: SandboxKind::Container,
        }
    }
}

/// The sandboxes the host knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SandboxKind {
    /// A container per wake.
    Container,
}

/// What a bot's reads may reach.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BotReach {
    /// SSH host patterns.
    #[serde(default)]
    pub ssh: Vec<String>,
    /// HTTP host patterns.
    #[serde(default)]
    pub http: Vec<String>,
    /// Names of read templates in `reads.json`.
    #[serde(default)]
    pub reads: Vec<String>,
    /// The bots it may put a question to, by id. One that is not there any more is passed over,
    /// so that removing a bot touches no other.
    #[serde(default)]
    pub bots: Vec<String>,
    /// The repositories whose code it may read, by a name of [`crate::code::sources`].
    #[serde(default)]
    pub code: Vec<String>,
}

/// A bot's limits.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Budgets {
    /// Wall-clock minutes a wake may run; default 15.
    #[serde(default = "default_wake_minutes")]
    pub wake_minutes: u32,
    /// Wakes the bot may start in an hour; default 12.
    #[serde(default = "default_wakes_per_hour")]
    pub wakes_per_hour: u32,
    /// Wakes of this bot that run at once, on different cases; default 1.
    #[serde(default = "default_parallel_wakes")]
    pub parallel_wakes: usize,
    /// The agent's turns in one wake; default 40.
    #[serde(default = "default_turns")]
    pub turns: u32,
}

impl Default for Budgets {
    fn default() -> Self {
        Budgets {
            wake_minutes: default_wake_minutes(),
            wakes_per_hour: default_wakes_per_hour(),
            parallel_wakes: default_parallel_wakes(),
            turns: default_turns(),
        }
    }
}

fn default_wake_minutes() -> u32 {
    15
}

fn default_wakes_per_hour() -> u32 {
    12
}

fn default_parallel_wakes() -> usize {
    1
}

fn default_turns() -> u32 {
    40
}

/// One entry of a bot's `watches.json`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Watch {
    /// Unique within the bot.
    pub id: String,
    /// The events it matches; a watch has this or `schedule`.
    #[serde(default)]
    pub on: Option<Trigger>,
    /// When it fires by itself; a watch has this or `on`.
    #[serde(default)]
    pub schedule: Option<Schedule>,
    /// What a matching event does when no case of its subject is open.
    #[serde(default)]
    pub case: CaseMode,
    /// The kind of case it opens; incident by default.
    #[serde(default = "incident")]
    pub kind: CaseKind,
    /// The wake's priority; the bot's when absent.
    #[serde(default)]
    pub priority: Option<Priority>,
    /// What the bot is told this watch is for.
    pub prompt: String,
    /// How long after resolving a case an event of its subject reopens it; `24h` by default.
    #[serde(default)]
    pub reopen_within: Option<String>,
    /// A probe that must say something is wrong before a schedule wakes the bot.
    #[serde(default)]
    pub precheck: Option<Precheck>,
    /// A paused watch matches no event and its schedule never comes due.
    #[serde(default)]
    pub paused: bool,
    /// Whether a matching event wakes the bot; `false` only puts it on the open case, for the
    /// next wake to read. True by default.
    #[serde(default = "wakes")]
    pub wake: bool,
}

fn wakes() -> bool {
    true
}

/// When a scheduled watch fires.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    /// Five-field cron: minute, hour, day of month, month, day of week.
    pub cron: String,
    /// The IANA time zone the cron is read in, such as `Europe/Amsterdam`.
    pub tz: String,
    /// How long after a missed run it still runs once; `12h` by default.
    #[serde(default)]
    pub grace: Option<String>,
}

/// A probe that runs before a scheduled wake; the wake runs only when it gives `expect`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum Precheck {
    /// An HTTP GET; it fails without a 2xx answer.
    Http {
        /// The URL.
        url: String,
        /// The result that wakes the bot.
        expect: Expect,
    },
    /// A TCP connect to `host:port`.
    Tcp {
        /// `host:port`.
        address: String,
        /// The result that wakes the bot.
        expect: Expect,
    },
    /// A script from the bots repo; exit 0 is ok.
    Command {
        /// Its path inside the bots repo.
        path: String,
        /// The result that wakes the bot.
        expect: Expect,
    },
}

/// The probe result that wakes the bot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Expect {
    /// Wake when the probe succeeds.
    Ok,
    /// Wake when the probe fails.
    Fail,
}

fn incident() -> CaseKind {
    CaseKind::Incident
}

impl Watch {
    /// `reopen_within` in milliseconds.
    pub fn reopen_window(&self) -> Millis {
        self.reopen_within
            .as_deref()
            .and_then(parse_duration)
            .unwrap_or(DAY)
    }

    /// Whether an event of this connector and kind matches.
    pub fn matches(&self, connector: &str, kind: &str) -> bool {
        if self.paused {
            return false;
        }
        self.on.as_ref().is_some_and(|on| {
            on.connector == connector && on.kind.as_deref().is_none_or(|k| k == kind)
        })
    }
}

/// The events a watch matches.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Trigger {
    /// The connector's name in `connectors.json`.
    pub connector: String,
    /// The event kind; every kind of the connector when absent.
    #[serde(default)]
    pub kind: Option<String>,
}

/// What a watch does with an event no open case takes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CaseMode {
    /// Opens a case.
    #[default]
    Open,
    /// Joins an open case only, never reopens one; drops the event otherwise.
    Attach,
}

/// One bot as read from its folder.
#[derive(Debug, Clone)]
pub struct Bot {
    /// The folder name: lowercase letters, digits and `-`.
    pub id: String,
    /// `bot.json`.
    pub config: BotConfig,
    /// `watches.json`, in file order; the first that matches an event wins.
    pub watches: Vec<Watch>,
    /// Whether it has a `SOUL.md` with something in it. A bot without one is new, and a chat with
    /// its owner is its interview.
    pub soul: bool,
}

/// Everything the host reads from the bots repo at one commit.
#[derive(Debug, Clone)]
pub struct Repo {
    /// The host's clone.
    pub root: PathBuf,
    /// The commit it was read from; `None` for a folder read as it lies.
    pub commit: Option<String>,
    /// `host.json`.
    pub host: HostConfig,
    /// `owner.json`.
    pub owner: OwnerConfig,
    /// Bots by id.
    pub bots: BTreeMap<String, Bot>,
    /// `reads.json`: the read commands, by id; a bot runs those its `reach.reads` names.
    pub reads: BTreeMap<String, ReadTemplate>,
    /// The requests of the connections in `connectors.json` that read, by id; a bot makes those
    /// its `reach.reads` names.
    pub look_ups: BTreeMap<String, Action>,
    /// `connectors.json`: the connectors, by name.
    pub connectors: BTreeMap<String, Connector>,
    /// `actions.json`: the action catalog, by id; a bot runs those its `actions` names.
    pub actions: BTreeMap<String, Action>,
}

impl Repo {
    /// Reads and checks the repo at `commit` of the clone `git`; the working tree plays no part.
    pub fn at(git: &Git, commit: &str) -> Result<Self> {
        let tree = git.scratch("tree")?;
        let loaded = git.export(commit, "", &tree).and_then(|_| Repo::load(&tree));
        let _ = std::fs::remove_dir_all(&tree);
        let mut repo = loaded?;
        repo.root = git.dir().to_path_buf();
        repo.commit = Some(commit.to_string());
        Ok(repo)
    }

    /// Reads and checks the repo laid out at `root`; the first problem fails it, naming the file.
    pub fn load(root: &Path) -> Result<Self> {
        let host: HostConfig = read_json(root, "host.json")?;
        if host.max_wakes == 0 {
            bail!("host.json: max_wakes must be at least 1");
        }
        if let Some(tidy) = &host.tidy {
            check_schedule("host.json: tidy", tidy)?;
        }
        hooks::address(&host)?;
        phone::address(&host)?;
        check_repos(&host)?;
        let owner: OwnerConfig = read_json(root, "owner.json")?;
        check_owner(&owner)?;
        let backends: Vec<&str> = host.backends.keys().map(String::as_str).collect();
        let reads = reads::load(root)?;
        let connectors = connectors::load(root)?;
        let look_ups = crate::connection::reads(&connectors);
        let code = crate::code::sources(&host, &connectors);
        if let Some(twice) = look_ups.keys().find(|id| reads.contains_key(*id)) {
            bail!("reads.json: {twice:?} is a read of a connection in connectors.json already");
        }
        let actions = actions::load(root, &connectors)?;
        for action in actions.values() {
            if let actions::Runner::Ansible { repo, .. } = &action.runner
                && !host.repos.contains_key(repo)
            {
                bail!(
                    "actions.json: {}: runner.repo {repo:?} is not one of host.json's repos",
                    action.id
                );
            }
        }
        let mut bots = BTreeMap::new();
        let bots_dir = root.join("bots");
        if bots_dir.is_dir() {
            let mut entries: Vec<_> = std::fs::read_dir(&bots_dir)
                .context("reading bots")?
                .collect::<std::io::Result<_>>()?;
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                if !entry.file_type()?.is_dir() {
                    continue;
                }
                let id = entry.file_name().to_string_lossy().into_owned();
                let bot = load_bot(&id, root, &backends)?;
                if let Some(missing) = bot
                    .config
                    .reach
                    .reads
                    .iter()
                    .find(|r| !reads.contains_key(*r) && !look_ups.contains_key(*r))
                {
                    bail!(
                        "bots/{id}/bot.json: reach.reads names {missing:?}, which reads.json \
                         lacks, and no connection has"
                    );
                }
                if let Some(missing) = bot
                    .config
                    .actions
                    .iter()
                    .find(|a| !actions.contains_key(*a))
                {
                    bail!(
                        "bots/{id}/bot.json: actions names {missing:?}, which actions.json lacks"
                    );
                }
                let reach = &bot.config.reach;
                if let Some(missing) = reach.code.iter().find(|name| !code.contains_key(*name)) {
                    bail!(
                        "bots/{id}/bot.json: reach.code names {missing:?}, which is neither a \
                         repository of the board in connectors.json nor one of host.json's repos"
                    );
                }
                for (field, patterns) in [("ssh", &reach.ssh), ("http", &reach.http)] {
                    if let Some(bad) = patterns.iter().find(|p| !reads::is_host_pattern(p)) {
                        bail!(
                            "bots/{id}/bot.json: reach.{field} holds {bad:?}; a host pattern is a \
                             lowercase name whose first label alone may hold * or ?"
                        );
                    }
                }
                bots.insert(id, bot);
            }
        }
        if let Some(default) = &owner.default_bot
            && !bots.contains_key(default)
        {
            bail!("owner.json: default_bot {default:?} is not a bot");
        }
        Ok(Repo {
            root: root.to_path_buf(),
            commit: None,
            host,
            owner,
            bots,
            reads,
            look_ups,
            connectors,
            actions,
        })
    }
}

fn load_bot(id: &str, root: &Path, backends: &[&str]) -> Result<Bot> {
    if !is_bot_id(id) {
        bail!(
            "bots/{id}: a bot's folder name takes lowercase letters, digits and '-', \
             and is not {HOST:?}"
        );
    }
    let config: BotConfig = read_json(root, &format!("bots/{id}/bot.json"))?;
    if config.budgets.parallel_wakes == 0 {
        bail!("bots/{id}/bot.json: budgets.parallel_wakes must be at least 1");
    }
    if config.budgets.turns == 0 || config.budgets.wake_minutes == 0 {
        bail!("bots/{id}/bot.json: budgets.turns and budgets.wake_minutes must be at least 1");
    }
    if let Some(bad) = config.reach.bots.iter().find(|other| !is_bot_id(other) || *other == id) {
        bail!("bots/{id}/bot.json: reach.bots holds {bad:?}, which is not the id of another bot");
    }
    let named = std::iter::once(&config.backend.agent).chain(config.backend.fallback.as_ref());
    for backend in named {
        if !backends.contains(&backend.as_str()) {
            bail!("bots/{id}/bot.json: backend {backend:?} is not in host.json's backends");
        }
    }
    let watches_file = format!("bots/{id}/watches.json");
    let watches: Vec<Watch> = if root.join(&watches_file).exists() {
        read_json(root, &watches_file)?
    } else {
        Vec::new()
    };
    let mut seen = std::collections::BTreeSet::new();
    for watch in &watches {
        let at = format!("bots/{id}/watches.json: watch {:?}", watch.id);
        if !seen.insert(watch.id.as_str()) {
            bail!("{at} appears twice");
        }
        if watch.id.starts_with('~') {
            bail!("{at}: an id that starts with ~ is the host's");
        }
        if watch.on.is_some() == watch.schedule.is_some() {
            bail!("{at} needs exactly one of \"on\" and \"schedule\"");
        }
        if let Some(text) = &watch.reopen_within
            && parse_duration(text).is_none()
        {
            bail!("{at}: reopen_within {text:?} is not a duration like 24h");
        }
        if !watch.wake && (watch.case != CaseMode::Attach || watch.schedule.is_some()) {
            bail!(
                "{at}: \"wake\": false only puts an event on a case that is open already, \
                 so it takes \"case\": \"attach\" and an \"on\""
            );
        }
        if watch.kind == CaseKind::Host {
            bail!("{at}: only the host opens a host case");
        }
        if let Some(schedule) = &watch.schedule {
            check_schedule(&at, schedule)?;
        }
        match &watch.precheck {
            Some(_) if watch.schedule.is_none() => bail!("{at}: only a schedule has a precheck"),
            Some(Precheck::Command { path, .. }) if crate::sync::is_memory(path) => {
                bail!("{at}: a precheck command is no memory file, which a bot can write")
            }
            Some(Precheck::Command { path, .. }) if !is_repo_path(path) => {
                bail!("{at}: a precheck command is a relative path inside the bots repo")
            }
            _ => {}
        }
    }
    Ok(Bot {
        id: id.to_string(),
        config,
        watches,
        soul: std::fs::read_to_string(root.join(format!("bots/{id}/SOUL.md")))
            .is_ok_and(|soul| !soul.trim().is_empty()),
    })
}

fn check_schedule(at: &str, schedule: &Schedule) -> Result<()> {
    if schedule.tz.trim().is_empty() {
        bail!("{at}: a schedule names its time zone");
    }
    if let Err(error) = crate::cron::When::parse(&schedule.cron, &schedule.tz) {
        bail!("{at}: {error:#}");
    }
    if let Some(grace) = &schedule.grace
        && parse_duration(grace).is_none()
    {
        bail!("{at}: grace {grace:?} is not a duration like 12h");
    }
    Ok(())
}

fn is_repo_path(path: &str) -> bool {
    let path = Path::new(path);
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
}

fn check_owner(owner: &OwnerConfig) -> Result<()> {
    for kind in owner.ids.keys() {
        if kind == "codescope" || !crate::origin::IDENTITY_KINDS.contains(&kind.as_str()) {
            bail!(
                "owner.json: ids.{kind} is not a channel with identities; \
                 use email, freescout, git, matrix, signal, telegram or whatsapp"
            );
        }
    }
    for (priority, text) in &owner.reach.escalate_after {
        if parse_duration(text).is_none() {
            bail!(
                "owner.json: escalate_after.{} {text:?} is not a duration like 5m",
                priority.as_str()
            );
        }
    }
    if let Some(quiet) = &owner.reach.quiet {
        for time in [&quiet.from, &quiet.to] {
            if parse_clock(time).is_none() {
                bail!("owner.json: quiet hours take HH:MM, not {time:?}");
            }
        }
        if let Some(name) = &quiet.tz {
            crate::reach::zone(name).context("owner.json: reach.quiet.tz")?;
        }
    }
    Ok(())
}

/// Minutes after midnight for `HH:MM`.
pub fn parse_clock(text: &str) -> Option<u32> {
    let (h, m) = text.split_once(':')?;
    if h.len() != 2 || m.len() != 2 {
        return None;
    }
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

/// Whether `id` can name a bot.
pub fn is_bot_id(id: &str) -> bool {
    !id.is_empty()
        && id != HOST
        && id.len() <= 32
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub(crate) fn read_json<T: serde::de::DeserializeOwned>(root: &Path, name: &str) -> Result<T> {
    let text =
        std::fs::read_to_string(root.join(name)).with_context(|| format!("reading {name}"))?;
    serde_json::from_str(&text).with_context(|| format!("parsing {name}"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;

    pub(crate) const SENTINEL_WATCHES: &str = r#"[
      { "id": "monitor-down", "on": { "connector": "kuma", "kind": "monitor.down" },
        "case": "open", "priority": "urgent", "prompt": "Diagnose." },
      { "id": "monitor-up", "on": { "connector": "kuma", "kind": "monitor.up" },
        "case": "attach", "prompt": "Check it holds." },
      { "id": "nightly-look", "schedule": { "cron": "30 2 * * *", "tz": "Europe/Amsterdam" },
        "precheck": { "kind": "http", "url": "https://status.example.com/api/health",
                      "expect": "fail" },
        "priority": "background", "prompt": "Look around." }
    ]"#;

    pub(crate) fn write_repo(root: &Path) {
        fs::write(
            root.join("host.json"),
            r#"{ "name": "ops",
                 "backends": { "claude": { "auth": "subscription" },
                               "claude-api": { "auth": "api_key" } } }"#,
        )
        .unwrap();
        fs::write(
            root.join("owner.json"),
            r#"{ "ids": { "telegram": "123456789", "email": ["me@example.com"] },
                 "default_bot": "sentinel",
                 "reach": { "order": ["codescope", "telegram"],
                            "escalate_after": { "urgent": "5m", "normal": "4h" },
                            "quiet": { "from": "22:30", "to": "07:00", "except": "urgent" } } }"#,
        )
        .unwrap();
        let bot = root.join("bots").join("sentinel");
        fs::create_dir_all(&bot).unwrap();
        fs::write(
            bot.join("bot.json"),
            r#"{ "name": "Sentinel", "purpose": "Watches uptime.",
                 "backend": { "agent": "claude", "fallback": "claude-api", "effort": "high" },
                 "sandbox": { "kind": "container" },
                 "reach": { "ssh": ["web-*"], "http": ["*.example.com"], "reads": ["docker-ps"] },
                 "actions": [], "priority": "urgent",
                 "budgets": { "wake_minutes": 15, "wakes_per_hour": 12 } }"#,
        )
        .unwrap();
        fs::write(bot.join("watches.json"), SENTINEL_WATCHES).unwrap();
        fs::write(
            root.join("reads.json"),
            r#"[ { "id": "docker-ps", "argv": ["ssh", "{host}", "docker", "ps"] } ]"#,
        )
        .unwrap();
    }

    #[test]
    fn a_repo_is_read_from_a_commit_and_the_working_tree_plays_no_part() {
        let dir = tempfile::tempdir().unwrap();
        write_repo(dir.path());
        let git = crate::git::tests::commit_all(dir.path());
        let head = git.head().unwrap();
        fs::write(dir.path().join("host.json"), "not json").unwrap();
        let repo = Repo::at(&git, &head).unwrap();
        assert_eq!(repo.commit.as_deref(), Some(head.as_str()));
        assert_eq!(repo.root, dir.path());
        assert_eq!(repo.host.name, "ops");
        assert!(repo.bots.contains_key("sentinel"));
        let broken = crate::git::tests::owner_commit(
            &git,
            &head,
            &[("bots/sentinel/bot.json", Some("{ \"name\": 1 }"))],
        );
        let error = format!("{:#}", Repo::at(&git, &broken).unwrap_err());
        assert!(error.starts_with("parsing bots/sentinel/bot.json"), "{error}");
        let git_dir = git.run(&["rev-parse", "--absolute-git-dir"], None, &[]).unwrap();
        let left = fs::read_dir(git_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("codescope-bots-"))
            .count();
        assert_eq!(left, 0, "the exported tree is removed");
    }

    #[test]
    fn a_bot_that_may_be_asked_can_go_without_stopping_the_repo_from_loading() {
        let dir = tempfile::tempdir().unwrap();
        write_repo(dir.path());
        let with = |bots: &str| {
            let text = format!(
                r#"{{ "name": "Pam", "purpose": "P", "backend": {{ "agent": "claude" }},
                      "reach": {{ "bots": {bots} }} }}"#
            );
            fs::create_dir_all(dir.path().join("bots/product")).unwrap();
            fs::write(dir.path().join("bots/product/bot.json"), text).unwrap();
            Repo::load(dir.path()).map(|_| ()).map_err(|error| format!("{error:#}"))
        };
        assert_eq!(with(r#"["sentinel", "gone"]"#), Ok(()));
        for bad in [r#"["product"]"#, r#"["Sentinel"]"#, r#"["host"]"#] {
            let error = with(bad).unwrap_err();
            assert!(error.contains("which is not the id of another bot"), "{error}");
        }
    }

    #[test]
    fn the_design_examples_load() {
        let dir = tempfile::tempdir().unwrap();
        write_repo(dir.path());
        let repo = Repo::load(dir.path()).unwrap();
        assert_eq!(repo.host.max_wakes, 2);
        let sentinel = &repo.bots["sentinel"];
        assert_eq!(sentinel.config.priority, Priority::Urgent);
        assert_eq!(sentinel.config.budgets.parallel_wakes, 1);
        assert_eq!(sentinel.watches.len(), 3);
        assert!(sentinel.watches[0].matches("kuma", "monitor.down"));
        assert!(!sentinel.watches[0].matches("kuma", "monitor.up"));
        assert_eq!(sentinel.watches[1].case, CaseMode::Attach);
        assert_eq!(sentinel.watches[0].reopen_window(), DAY);
        assert!(repo.owner.ids["email"].contains("ME@example.com", true));
    }

    fn documented_json(doc: &str, after: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../docs/bots")
            .join(doc);
        let text = fs::read_to_string(path).unwrap().replace("\r\n", "\n");
        let from = text.find(after).unwrap();
        let start = text[..from].rfind("```json\n").unwrap() + "```json\n".len();
        let end = start + text[start..].find("```").unwrap();
        text[start..end].to_string()
    }

    #[test]
    fn the_example_repo_loads_and_its_sentinel_is_the_documented_one() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("example-repo");
        let repo = Repo::load(&root).unwrap();
        let sentinel = &repo.bots["sentinel"];
        assert!(sentinel.config.actions.is_empty(), "Sentinel starts read-only");
        assert_eq!(repo.owner.default_bot.as_deref(), Some("sentinel"));
        assert!(repo.connectors.contains_key("kuma"));
        let value = |text: &str| serde_json::from_str::<serde_json::Value>(text).unwrap();
        let file = |path: &str| fs::read_to_string(root.join(path)).unwrap();
        for (path, doc, after) in [
            ("reads.json", "security.md", r#"{ "id": "docker-ps""#),
            ("bots/sentinel/bot.json", "README.md", r#""name": "Sentinel","#),
            ("connectors.json", "README.md", r#"{ "kuma": { "type": "kuma""#),
        ] {
            let documented = value(&documented_json(doc, after));
            let example = value(&file(path));
            if path == "connectors.json" {
                assert_eq!(example["kuma"], documented["kuma"], "{path}");
            } else {
                assert_eq!(example, documented, "{path} differs from {doc}");
            }
        }
        let soul = file("bots/sentinel/SOUL.md");
        assert!(soul.contains("\n## Never\n"), "the soul says it changes nothing");
        let skill = file("bots/sentinel/skills/diagnose-container/SKILL.md");
        assert!(crate::instructions::skill_description(&skill).starts_with("Find out why"));
        let herald = &repo.bots["herald"];
        assert!(herald.config.actions.is_empty(), "Herald starts read-only");
        assert_eq!(herald.watches.len(), 2);
        for watch in &herald.watches {
            assert!(watch.schedule.is_some() && watch.paused, "{} starts paused", watch.id);
        }
        assert!(file("bots/herald/SOUL.md").contains("\n## Never\n"));
    }

    fn copy_tree(from: &Path, to: &Path) {
        for entry in fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                fs::create_dir_all(&target).unwrap();
                copy_tree(&entry.path(), &target);
            } else {
                fs::copy(entry.path(), target).unwrap();
            }
        }
    }

    /// Concierge starts read-only, and stays quiet in a copy of the example: its watches name
    /// the front desk's connectors, which the example leaves out. With the connectors as
    /// connectors.md documents them, it takes every action the front desk brings.
    #[test]
    fn the_example_concierge_starts_read_only_and_takes_the_front_desks_actions() {
        let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("example-repo");
        let repo = Repo::load(&example).unwrap();
        let concierge = &repo.bots["concierge"];
        assert!(concierge.config.actions.is_empty(), "Concierge starts read-only");
        let named: std::collections::BTreeSet<&str> = concierge
            .watches
            .iter()
            .filter_map(|w| w.on.as_ref().map(|on| on.connector.as_str()))
            .collect();
        assert_eq!(named, ["board", "freescout", "support"].into());
        assert!(named.iter().all(|name| !repo.connectors.contains_key(*name)));
        let soul = fs::read_to_string(example.join("bots/concierge/SOUL.md")).unwrap();
        assert!(soul.contains("\n## Never\n"));
        let skills = ["answer-a-customer", "file-a-bug"].map(|skill| {
            let file = example.join(format!("bots/concierge/skills/{skill}/SKILL.md"));
            crate::instructions::skill_description(&fs::read_to_string(file).unwrap())
        });
        assert!(skills.iter().all(|description| !description.is_empty()), "{skills:?}");

        let dir = tempfile::tempdir().unwrap();
        copy_tree(&example, dir.path());
        let mut connectors: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.path().join("connectors.json")).unwrap())
                .unwrap();
        let documented = |after: &str| {
            let text = documented_json("connectors.md", after);
            // The board's block is documented as a member, without the braces around it.
            let whole = text.trim_start().starts_with('{');
            let text = if whole { text } else { format!("{{{text}}}") };
            serde_json::from_str::<serde_json::Value>(&text).unwrap()
        };
        for (name, after) in [
            ("support", r#""type": "mail","#),
            ("freescout", r#""freescout": { "type": "freescout""#),
            ("board", r#""type": "board","#),
        ] {
            connectors[name] = documented(after)[name].clone();
        }
        fs::write(dir.path().join("connectors.json"), connectors.to_string()).unwrap();
        let bot = dir.path().join("bots/concierge/bot.json");
        let all = r#""actions": ["mail.draft", "mail.send", "ticket.note", "ticket.reply",
                                "board.file"]"#;
        let text = fs::read_to_string(&bot).unwrap().replace(r#""actions": []"#, all);
        fs::write(&bot, text).unwrap();
        let repo = Repo::load(dir.path()).unwrap();
        assert_eq!(repo.bots["concierge"].config.actions.len(), 5);
    }

    #[test]
    fn the_documented_reads_fit_the_documented_bot() {
        let dir = tempfile::tempdir().unwrap();
        write_repo(dir.path());
        let reads = documented_json("security.md", r#"{ "id": "docker-ps""#);
        fs::write(dir.path().join("reads.json"), reads).unwrap();
        let bot = documented_json("README.md", r#""name": "Sentinel","#);
        fs::write(dir.path().join("bots/sentinel/bot.json"), bot).unwrap();
        let repo = Repo::load(dir.path()).unwrap();
        assert_eq!(repo.bots["sentinel"].config.reach.reads.len(), 7);
    }

    fn load_with_watches(watches: &str) -> Result<Repo> {
        let dir = tempfile::tempdir().unwrap();
        write_repo(dir.path());
        fs::write(dir.path().join("bots/sentinel/watches.json"), watches).unwrap();
        Repo::load(dir.path())
    }

    #[test]
    fn a_watch_needs_exactly_one_trigger() {
        let neither = load_with_watches(r#"[{ "id": "x", "prompt": "p" }]"#).unwrap_err();
        assert!(neither.to_string().contains("exactly one"), "{neither}");
        let both = load_with_watches(
            r#"[{ "id": "x", "prompt": "p", "on": { "connector": "kuma" },
                  "schedule": { "cron": "0 * * * *", "tz": "UTC" } }]"#,
        )
        .unwrap_err();
        assert!(both.to_string().contains("exactly one"), "{both}");
    }

    #[test]
    fn a_misspelt_field_is_refused() {
        let error = load_with_watches(
            r#"[{ "id": "x", "prompt": "p", "on": { "connector": "kuma" }, "priorty": "urgent" }]"#,
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("priorty"), "{error:#}");
    }

    #[test]
    fn duplicate_watches_and_bad_durations_are_refused() {
        let twice = load_with_watches(
            r#"[{ "id": "x", "prompt": "p", "on": { "connector": "kuma" } },
                { "id": "x", "prompt": "p", "on": { "connector": "kuma" } }]"#,
        )
        .unwrap_err();
        assert!(twice.to_string().contains("twice"), "{twice}");
        let duration = load_with_watches(
            r#"[{ "id": "x", "prompt": "p", "on": { "connector": "kuma" },
                  "reopen_within": "1 day" }]"#,
        )
        .unwrap_err();
        assert!(duration.to_string().contains("reopen_within"), "{duration}");
    }

    #[test]
    fn a_bot_folder_cannot_be_named_host() {
        let dir = tempfile::tempdir().unwrap();
        write_repo(dir.path());
        fs::rename(
            dir.path().join("bots/sentinel"),
            dir.path().join("bots/host"),
        )
        .unwrap();
        let text = r#"{ "name": "ops" }"#;
        fs::write(dir.path().join("owner.json"), "{}").unwrap();
        fs::write(dir.path().join("host.json"), text).unwrap();
        assert!(Repo::load(dir.path()).is_err());
    }

    #[test]
    fn an_ansible_action_runs_only_from_a_repository_host_json_names() {
        let catalog = r#"[{ "id": "infra.apply", "description": "Apply.",
            "runner": { "kind": "ansible", "repo": "infra", "playbook": "site.yml",
                        "args": ["--limit", "{host}"] },
            "input": { "host": "host" }, "hosts": ["web-*"], "effect": "change",
            "policy": { "default": "ask" } }]"#;
        let with_repos = |repos: &str| {
            let repos = repos.to_string();
            load_error(move |root| {
                std::fs::write(root.join("actions.json"), catalog).unwrap();
                let host = std::fs::read_to_string(root.join("host.json")).unwrap();
                let mut host: serde_json::Value = serde_json::from_str(&host).unwrap();
                host["repos"] = serde_json::from_str(&repos).unwrap();
                std::fs::write(root.join("host.json"), host.to_string()).unwrap();
            })
        };
        let error = with_repos("{}");
        assert!(error.contains("runner.repo \"infra\" is not one of host.json's repos"), "{error}");
        for (repos, says) in [
            (r#"{ "bots": { "url": "x" } }"#, "no repository name"),
            (r#"{ "infra": { "url": "-oProxyCommand=x" } }"#, "no place to fetch from"),
            (r#"{ "infra": { "url": "x", "branch": "../main" } }"#, "no branch name"),
            (r#"{ "infra": { "url": "x", "branch": "-f" } }"#, "no branch name"),
            (r#"{ "infra": { "url": "x", "ref": "main" } }"#, "unknown field"),
        ] {
            let error = with_repos(repos);
            assert!(error.contains(says), "{repos}: {error}");
        }
    }

    fn load_error(change: impl FnOnce(&Path)) -> String {
        let dir = tempfile::tempdir().unwrap();
        write_repo(dir.path());
        change(dir.path());
        format!("{:#}", Repo::load(dir.path()).unwrap_err())
    }

    #[test]
    fn a_bot_runs_only_read_commands_reads_json_has() {
        let error = load_error(|root| fs::remove_file(root.join("reads.json")).unwrap());
        assert!(
            error.contains("\"docker-ps\", which reads.json lacks"),
            "{error}"
        );
        let error = load_error(|root| {
            fs::write(
                root.join("reads.json"),
                r#"[ { "id": "docker-ps", "argv": ["{host}"] } ]"#,
            )
            .unwrap()
        });
        assert!(error.contains("starts with a slot"), "{error}");
    }

    #[test]
    fn a_bot_lists_only_actions_actions_json_has() {
        let list = |root: &Path| {
            let bot = root.join("bots/sentinel/bot.json");
            let text = fs::read_to_string(&bot).unwrap();
            let listed = text.replace("\"actions\": []", "\"actions\": [\"docker.restart\"]");
            fs::write(bot, listed).unwrap();
        };
        let error = load_error(list);
        assert!(
            error.contains("actions names \"docker.restart\", which actions.json lacks"),
            "{error}"
        );
        let dir = tempfile::tempdir().unwrap();
        write_repo(dir.path());
        list(dir.path());
        fs::write(
            dir.path().join("actions.json"),
            r#"[ { "id": "docker.restart",
                   "runner": { "kind": "ssh-exec", "host": "web-1",
                               "argv": ["docker", "restart", "{container}"] },
                   "input": { "container": "container" },
                   "effect": "change", "policy": { "default": "ask" } } ]"#,
        )
        .unwrap();
        let repo = Repo::load(dir.path()).unwrap();
        assert_eq!(repo.bots["sentinel"].config.actions, ["docker.restart"]);
        assert!(repo.actions.contains_key("docker.restart"));
    }

    #[test]
    fn a_reach_pattern_holds_wildcards_in_its_first_label_only() {
        let error = load_error(|root| {
            let bot = root.join("bots/sentinel/bot.json");
            let text = fs::read_to_string(&bot)
                .unwrap()
                .replace(r#""web-*""#, r#""web.*""#);
            fs::write(bot, text).unwrap();
        });
        assert!(error.contains(r#"reach.ssh holds "web.*""#), "{error}");
    }

    #[test]
    fn an_owner_id_on_an_unknown_channel_is_refused() {
        for ids in [
            r#"{ "Telegram": "1" }"#,
            r#"{ "telegarm": "1" }"#,
            r#"{ "codescope": "d" }"#,
        ] {
            let error = load_error(|root| {
                fs::write(root.join("owner.json"), format!(r#"{{ "ids": {ids} }}"#)).unwrap();
            });
            assert!(error.contains("not a channel"), "{ids}: {error}");
        }
    }

    #[test]
    fn schedules_and_prechecks_are_read_strictly() {
        let cases = [
            (
                r#"{ "cron": "30 2 * * *", "tz": "UTC", "corn": "x" }"#,
                None,
                "corn",
            ),
            (
                r#"{ "cron": "30 2 * *", "tz": "UTC" }"#,
                None,
                "five fields",
            ),
            (
                r#"{ "cron": "30 2 * * *", "tz": "UTC", "grace": "soon" }"#,
                None,
                "grace",
            ),
            (r#"{ "cron": "30 2 * * *" }"#, None, "tz"),
            (r#"{ "cron": "61 2 * * *", "tz": "UTC" }"#, None, "outside 0 to 59"),
            (r#"{ "cron": "30 2 * * *", "tz": "Mars/Olympus" }"#, None, "IANA time zone"),
            (
                r#"{ "cron": "30 2 * * *", "tz": "UTC" }"#,
                Some(r#"{ "kind": "command", "path": "bots/x/MEMORY.md", "expect": "fail" }"#),
                "no memory file",
            ),
            (
                r#"{ "cron": "30 2 * * *", "tz": "UTC" }"#,
                Some(r#"{ "kind": "ping", "url": "x", "expect": "fail" }"#),
                "ping",
            ),
            (
                r#"{ "cron": "30 2 * * *", "tz": "UTC" }"#,
                Some(r#"{ "kind": "http", "url": "x", "expect": "fail", "timeout": 5 }"#),
                "timeout",
            ),
            (
                r#"{ "cron": "30 2 * * *", "tz": "UTC" }"#,
                Some(r#"{ "kind": "command", "path": "../escape.sh", "expect": "fail" }"#),
                "inside the bots repo",
            ),
        ];
        for (schedule, precheck, expected) in cases {
            let precheck = precheck
                .map(|p| format!(r#", "precheck": {p}"#))
                .unwrap_or_default();
            let watches =
                format!(r#"[{{ "id": "x", "prompt": "p", "schedule": {schedule}{precheck} }}]"#);
            let error = load_error(|root| {
                fs::write(root.join("bots/sentinel/watches.json"), &watches).unwrap();
            });
            assert!(error.contains(expected), "{watches}: {error}");
        }
    }

    #[test]
    fn a_precheck_belongs_to_a_schedule() {
        let error = load_error(|root| {
            fs::write(
                root.join("bots/sentinel/watches.json"),
                r#"[{ "id": "x", "prompt": "p", "on": { "connector": "kuma" },
                      "precheck": { "kind": "tcp", "address": "db:5432", "expect": "fail" } }]"#,
            )
            .unwrap();
        });
        assert!(error.contains("only a schedule"), "{error}");
    }

    #[test]
    fn a_bot_names_only_backends_the_host_has() {
        let error = load_error(|root| {
            let bot = root.join("bots/sentinel/bot.json");
            let text = fs::read_to_string(&bot)
                .unwrap()
                .replace("claude-api", "cluade-api");
            fs::write(bot, text).unwrap();
        });
        assert!(error.contains("cluade-api"), "{error}");
    }

    #[test]
    fn the_default_bot_must_exist() {
        let dir = tempfile::tempdir().unwrap();
        write_repo(dir.path());
        fs::write(
            dir.path().join("owner.json"),
            r#"{ "default_bot": "chief" }"#,
        )
        .unwrap();
        assert!(
            Repo::load(dir.path())
                .unwrap_err()
                .to_string()
                .contains("chief")
        );
    }

    #[test]
    fn clock_times_are_checked() {
        assert_eq!(parse_clock("22:30"), Some(22 * 60 + 30));
        assert_eq!(parse_clock("07:00"), Some(420));
        for bad in ["24:00", "7:00", "07:60", "0700", "aa:bb"] {
            assert_eq!(parse_clock(bad), None, "{bad}");
        }
    }

    #[test]
    fn bot_ids_are_plain() {
        assert!(is_bot_id("sentinel"));
        assert!(is_bot_id("ops-2"));
        for bad in ["", "host", "Sentinel", "a/b", "a b", "..", &"x".repeat(33)] {
            assert!(!is_bot_id(bad), "{bad}");
        }
    }
}
