//! The bots repo's configuration files, read from a folder exported at one commit.
//! See `docs/bots/README.md` §4.3.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use codescope_bots_proto::{CaseKind, Priority};
use serde::Deserialize;

use crate::time::{DAY, Millis, parse_duration};

/// The name no bot may take: the host's own case and log entries use it.
pub const HOST: &str = "host";

/// `host.json`: settings of the host itself.
#[derive(Debug, Clone, Deserialize)]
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
}

fn default_max_wakes() -> usize {
    2
}

fn default_audit_days() -> u32 {
    365
}

/// One identity, or several, on one channel.
#[derive(Debug, Clone, Deserialize)]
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
#[derive(Debug, Clone, Default, Deserialize)]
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
#[derive(Debug, Clone, Default, Deserialize)]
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
}

/// Quiet hours, in the host's local time.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Quiet {
    /// `HH:MM`.
    pub from: String,
    /// `HH:MM`; before `from` means the next day.
    pub to: String,
    /// The priority that still gets through.
    #[serde(default)]
    pub except: Option<Priority>,
}

/// `bot.json`: what one bot is and may do.
#[derive(Debug, Clone, Deserialize)]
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
#[derive(Debug, Clone, Deserialize)]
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
#[derive(Debug, Clone, Deserialize)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SandboxKind {
    /// A container per wake.
    Container,
}

/// What a bot's reads may reach.
#[derive(Debug, Clone, Default, Deserialize)]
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
}

/// A bot's limits.
#[derive(Debug, Clone, Deserialize)]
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
}

impl Default for Budgets {
    fn default() -> Self {
        Budgets {
            wake_minutes: default_wake_minutes(),
            wakes_per_hour: default_wakes_per_hour(),
            parallel_wakes: default_parallel_wakes(),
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

/// One entry of a bot's `watches.json`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Watch {
    /// Unique within the bot.
    pub id: String,
    /// The events it matches; a watch has this or `schedule`.
    #[serde(default)]
    pub on: Option<Trigger>,
    /// When it fires by itself; a watch has this or `on`.
    #[serde(default)]
    pub schedule: Option<serde_json::Value>,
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
    pub precheck: Option<serde_json::Value>,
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
        self.on.as_ref().is_some_and(|on| {
            on.connector == connector && on.kind.as_deref().is_none_or(|k| k == kind)
        })
    }
}

/// The events a watch matches.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trigger {
    /// The connector's name in `connectors.json`.
    pub connector: String,
    /// The event kind; every kind of the connector when absent.
    #[serde(default)]
    pub kind: Option<String>,
}

/// What a watch does with an event no open case takes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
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
}

/// Everything the host reads from the bots repo at one commit.
#[derive(Debug, Clone)]
pub struct Repo {
    /// `host.json`.
    pub host: HostConfig,
    /// `owner.json`.
    pub owner: OwnerConfig,
    /// Bots by id.
    pub bots: BTreeMap<String, Bot>,
}

impl Repo {
    /// Reads and checks the repo exported at `root`; the first problem fails it, naming the file.
    pub fn load(root: &Path) -> Result<Self> {
        let host: HostConfig = read_json(&root.join("host.json"))?;
        if host.max_wakes == 0 {
            bail!("host.json: max_wakes must be at least 1");
        }
        let owner: OwnerConfig = read_json(&root.join("owner.json"))?;
        check_owner(&owner)?;
        let mut bots = BTreeMap::new();
        let bots_dir = root.join("bots");
        if bots_dir.is_dir() {
            let mut entries: Vec<_> = std::fs::read_dir(&bots_dir)
                .with_context(|| format!("reading {}", bots_dir.display()))?
                .collect::<std::io::Result<_>>()?;
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                if !entry.file_type()?.is_dir() {
                    continue;
                }
                let id = entry.file_name().to_string_lossy().into_owned();
                let bot = load_bot(&id, &entry.path())?;
                bots.insert(id, bot);
            }
        }
        if let Some(default) = &owner.default_bot
            && !bots.contains_key(default)
        {
            bail!("owner.json: default_bot {default:?} is not a bot");
        }
        Ok(Repo { host, owner, bots })
    }
}

fn load_bot(id: &str, dir: &Path) -> Result<Bot> {
    if !is_bot_id(id) {
        bail!(
            "bots/{id}: a bot's folder name takes lowercase letters, digits and '-', \
             and is not {HOST:?}"
        );
    }
    let config: BotConfig = read_json(&dir.join("bot.json"))?;
    if config.budgets.parallel_wakes == 0 {
        bail!("bots/{id}/bot.json: parallel_wakes must be at least 1");
    }
    let watches_file = dir.join("watches.json");
    let watches: Vec<Watch> = if watches_file.exists() {
        read_json(&watches_file)?
    } else {
        Vec::new()
    };
    let mut seen = std::collections::BTreeSet::new();
    for watch in &watches {
        let at = format!("bots/{id}/watches.json: watch {:?}", watch.id);
        if !seen.insert(watch.id.as_str()) {
            bail!("{at} appears twice");
        }
        if watch.on.is_some() == watch.schedule.is_some() {
            bail!("{at} needs exactly one of \"on\" and \"schedule\"");
        }
        if let Some(text) = &watch.reopen_within
            && parse_duration(text).is_none()
        {
            bail!("{at}: reopen_within {text:?} is not a duration like 24h");
        }
        if watch.kind == CaseKind::Host {
            bail!("{at}: only the host opens a host case");
        }
    }
    Ok(Bot {
        id: id.to_string(),
        config,
        watches,
    })
}

fn check_owner(owner: &OwnerConfig) -> Result<()> {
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

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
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
        "priority": "background", "prompt": "Look around." }
    ]"#;

    pub(crate) fn write_repo(root: &Path) {
        fs::write(root.join("host.json"), r#"{ "name": "ops" }"#).unwrap();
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
            r#"[{ "id": "x", "prompt": "p", "on": { "connector": "kuma" }, "schedule": {} }]"#,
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
