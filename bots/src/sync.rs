//! The bots repo's sync with the remote it follows: fetching and fast-forwarding, pushing the
//! host's commits, rebasing them when the remote moved on, and reading the configuration again at
//! each new commit. See `docs/bots/README.md` §4.4.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use codescope_bots_proto::{AskOption, AskStatus, Event};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;
use tokio::sync::watch;

use crate::api::AppState;
use crate::cases::{self, Asker, HostPurpose, NewAsk};
use crate::config::Repo;
use crate::git::{Author, COMMITTER_EMAIL, Change, CommitInfo, Git, Merged};
use crate::newborn;
use crate::publish::{self, Refused, Tried};
use crate::remote::{self, Access, Env};
use crate::router;
use crate::runner::read_secrets;
use crate::store::{self, ask_ref};
use crate::time::{Millis, rfc3339};
use crate::written;

const ROUND: Duration = Duration::from_secs(60);
/// How often a change is put on top of a remote that moved on.
const TRIES: usize = 3;
const DIFF_MAX: usize = 64 * 1024;
const POLICY_FILES: [&str; 5] = [
    "actions.json",
    "reads.json",
    "owner.json",
    "connectors.json",
    "host.json",
];
const STOP_ASK: &str = "sync_ask";
const STOPPED_AT: &str = "sync_stopped_at";
const ACCEPTED: &str = "repo_accepted";
const DESCRIBED: &str = "repo_described";

/// Whether a change of `path` is a change of policy: what bots may do, and for whom.
pub fn is_policy(path: &str) -> bool {
    POLICY_FILES.contains(&path)
        || path
            .strip_prefix("bots/")
            .and_then(|rest| rest.strip_suffix("/bot.json"))
            .is_some_and(|bot| !bot.is_empty() && !bot.contains('/'))
}

/// Whether `path` is a bot's memory: its `MEMORY.md`, or a topic file right in its `memory/`.
pub fn is_memory(path: &str) -> bool {
    let Some((bot, file)) = path.strip_prefix("bots/").and_then(|p| p.split_once('/')) else {
        return false;
    };
    !bot.is_empty()
        && (file == "MEMORY.md"
            || file
                .strip_prefix("memory/")
                .is_some_and(|topic| topic.ends_with(".md") && !topic.contains('/')))
}

/// The branch of a remote the clone follows, and the way to reach it.
#[derive(Clone, PartialEq, Eq)]
pub struct Upstream {
    /// The remote's name in the clone's config.
    pub remote: String,
    /// The branch on the remote.
    pub branch: String,
    env: Env,
}

/// Without what git signs in with.
impl std::fmt::Debug for Upstream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Upstream({}/{})", self.remote, self.branch)
    }
}

impl Upstream {
    /// What the branch `HEAD` is on follows, as the clone's own config says: its remote, or
    /// `origin`, and its branch there, or the same name. Git signs in there with `access`, or
    /// over SSH without a key with `core.sshCommand` or `ssh`; it never asks and gives up on a
    /// silent remote. `Err` says why there is nothing to follow.
    pub fn of(git: &Git, access: &Access) -> Result<std::result::Result<Self, String>> {
        let Some(branch) = git.branch()? else {
            return Ok(Err("the clone's HEAD is on no branch".into()));
        };
        let remote = git
            .config(&format!("branch.{branch}.remote"))?
            .unwrap_or_else(|| "origin".into());
        let Some(url) = git.config(&format!("remote.{remote}.url"))? else {
            return Ok(Err(format!("the clone has no remote {remote:?} to follow")));
        };
        let merge = git.config(&format!("branch.{branch}.merge"))?;
        let theirs = merge
            .as_deref()
            .and_then(|merge| merge.strip_prefix("refs/heads/"))
            .map_or(branch.clone(), str::to_string);
        let own = git.config("core.sshCommand")?;
        Ok(access.env(&url, own.as_deref())?.map(|env| Upstream {
            remote,
            branch: theirs,
            env,
        }))
    }

    /// Pushes `commit` to the branch, never by force.
    pub(crate) fn push(&self, git: &Git, commit: &str) -> Result<()> {
        git.push(&self.remote, &self.branch, commit, &self.env())
    }

    fn env(&self) -> Vec<(&str, &str)> {
        remote::borrowed(&self.env)
    }

    fn tracking(&self) -> String {
        format!("refs/remotes/{}/{}", self.remote, self.branch)
    }
}

/// What one round of the sync did to the clone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Round {
    /// `HEAD` before the round.
    pub from: String,
    /// `HEAD` after it.
    pub head: String,
    /// The remote's commits `HEAD` took in, oldest first.
    pub arrived: Vec<String>,
    /// How many of the host's commits went on top of them again.
    pub rebased: usize,
    /// The clone's commits it left out on the owner's word, oldest first.
    pub dropped: Vec<String>,
    /// The commit it pushed.
    pub pushed: Option<String>,
    /// Why the push failed; the next round tries again.
    pub push_failed: Option<String>,
    /// Why syncing stopped until the owner answers; `HEAD` stays where it was.
    pub stopped: Option<Stop>,
}

/// A commit of the clone's that the sync cannot put on top of the remote's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stop {
    /// That commit.
    pub commit: String,
    /// Its message's first line.
    pub title: String,
    /// Why, as a clause.
    pub why: String,
    /// The commits the clone holds and the remote lacks, oldest first, each with its first line:
    /// what taking the remote's drops.
    pub local: Vec<String>,
}

/// Fetches the remote's branch, then fast-forwards to it, puts the host's commits on top of it,
/// or pushes them. With `drop_up_to`, the commit `HEAD` was at when syncing stopped, the clone's
/// commits up to it that the remote lacks are dropped instead, on the owner's word.
pub fn exchange(git: &Git, upstream: &Upstream, drop_up_to: Option<&str>) -> Result<Round> {
    let env = upstream.env();
    let theirs = git.fetch(&upstream.remote, &upstream.branch, &env)?;
    let tracking = upstream.tracking();
    let had = git.resolve(&tracking)?;
    let mut round = {
        let _writing = git.writing();
        settle_head(git, &theirs, had.as_deref(), drop_up_to)?
    };
    if round.stopped.is_some() {
        return Ok(round);
    }
    git.set_ref(&tracking, &theirs)?;
    if theirs == round.head {
        return Ok(round);
    }
    match git.push(&upstream.remote, &upstream.branch, &round.head, &env) {
        Ok(()) => round.pushed = Some(round.head.clone()),
        Err(error) => round.push_failed = Some(format!("{error:#}")),
    }
    Ok(round)
}

struct Own {
    commit: String,
    path: String,
    info: CommitInfo,
}

fn settle_head(
    git: &Git,
    theirs: &str,
    had: Option<&str>,
    drop_up_to: Option<&str>,
) -> Result<Round> {
    let head = git.head()?;
    let mut round = Round {
        from: head.clone(),
        head: head.clone(),
        ..Round::default()
    };
    let local = git.between(&[theirs], &head)?;
    let keep = match drop_up_to {
        Some(at) => git.between(&[theirs, at], &head)?,
        None => local.clone(),
    };
    let gone: BTreeSet<String> = match had {
        Some(had) => git.between(&[theirs], had)?.into_iter().collect(),
        None => BTreeSet::new(),
    };
    let mut own = Vec::new();
    for commit in &keep {
        match own_commit(git, commit, &gone)? {
            Ok(memory) => own.push(memory),
            Err(why) => {
                round.stopped = Some(stop(git, commit, why, &local)?);
                return Ok(round);
            }
        }
    }
    let dropped: Vec<String> = local.iter().filter(|c| !keep.contains(c)).cloned().collect();
    let tip = if own.is_empty() {
        theirs.to_string()
    } else if dropped.is_empty() && git.is_ancestor(theirs, &head)? {
        head.clone()
    } else {
        match rebase(git, &own, theirs)? {
            Ok((tip, rebased)) => {
                round.rebased = rebased;
                tip
            }
            Err((commit, why)) => {
                round.stopped = Some(stop(git, &commit, why, &local)?);
                return Ok(round);
            }
        }
    };
    round.dropped = dropped;
    round.arrived = git.between(&[&head], theirs)?;
    if tip != head {
        git.move_head(&head, &tip)?;
        round.head = tip;
    }
    Ok(round)
}

fn own_commit(
    git: &Git,
    commit: &str,
    gone: &BTreeSet<String>,
) -> Result<std::result::Result<Own, String>> {
    if gone.contains(commit) {
        return Ok(Err(
            "the remote held it before and lacks it now, as after a force push".into(),
        ));
    }
    let info = git.info(commit)?;
    let changed = git.changed(commit)?;
    let by_the_host = info.committer_email == COMMITTER_EMAIL && info.parents == 1;
    Ok(match changed.as_slice() {
        [path] if by_the_host && is_memory(path) => Ok(Own {
            commit: commit.to_string(),
            path: path.clone(),
            info,
        }),
        _ => Err("it is no memory commit of the host's, and the remote lacks it".into()),
    })
}

fn rebase(
    git: &Git,
    own: &[Own],
    onto: &str,
) -> Result<std::result::Result<(String, usize), (String, String)>> {
    let mut tip = onto.to_string();
    let mut rebased = 0;
    for Own { commit, path, info } in own {
        // Memory of a bot that the remote no longer has would bring its folder back.
        let bot = path.split('/').nth(1).unwrap_or_default();
        if git.read(onto, &format!("bots/{bot}/bot.json"))?.is_none() {
            continue;
        }
        let Some(mine) = git.read(commit, path)? else {
            return Ok(Err((commit.clone(), format!("it removes {path}"))));
        };
        let base = git.read(&format!("{commit}^"), path)?.unwrap_or_default();
        let theirs = git.read(&tip, path)?;
        let content = match git.merge3(&base, theirs.as_deref().unwrap_or_default(), &mine)? {
            Merged::Clean(content) => content,
            Merged::Conflict => {
                let why = format!("it and the remote changed the same lines of {path}");
                return Ok(Err((commit.clone(), why)));
            }
        };
        if theirs.as_deref() == Some(content.as_str()) {
            continue;
        }
        tip = git.commit_tree(&Change {
            parent: &tip,
            path,
            content: &content,
            author: Author {
                name: &info.author_name,
                email: &info.author_email,
            },
            message: &info.message,
            at: info.at,
        })?;
        rebased += 1;
    }
    Ok(Ok((tip, rebased)))
}

fn stop(git: &Git, commit: &str, why: String, local: &[String]) -> Result<Stop> {
    let local = local
        .iter()
        .map(|c| Ok(format!("{} \"{}\"", short(c), title(git, c)?)))
        .collect::<Result<_>>()?;
    Ok(Stop {
        commit: commit.to_string(),
        title: title(git, commit)?,
        why,
        local,
    })
}

fn title(git: &Git, commit: &str) -> Result<String> {
    let info = git.info(commit)?;
    Ok(info.message.lines().next().unwrap_or_default().to_string())
}

fn short(commit: &str) -> &str {
    &commit[..commit.len().min(12)]
}

/// An event for each commit from `from` to `to` that changes policy: its author, the policy files
/// it changes, and their diff with the host's secrets and secret-shaped lines left out. When `to`
/// is not built on `from`, one more for the policy files that differ between them. What git
/// cannot describe is an event that says so.
pub fn describe(git: &Git, from: &str, to: &str, secrets: &[String], now: Millis) -> Vec<Event> {
    let span = format!("{from}..{to}");
    let shown_span = format!("{}..{}", short(from), short(to));
    let commits = match git.between(&[from], to) {
        Ok(commits) => commits,
        Err(error) => return vec![undescribed(&span, &shown_span, &error, secrets, now)],
    };
    let mut events: Vec<Event> = commits
        .iter()
        .filter_map(|commit| match policy_event(git, commit, secrets) {
            Ok(event) => event,
            Err(error) => Some(undescribed(commit, short(commit), &error, secrets, now)),
        })
        .collect();
    match rewritten(git, from, to, secrets, now) {
        Ok(event) => events.extend(event),
        Err(error) => events.push(undescribed(&span, &shown_span, &error, secrets, now)),
    }
    events
}

fn policy_event(git: &Git, commit: &str, secrets: &[String]) -> Result<Option<Event>> {
    let files: Vec<String> = git
        .changed(commit)?
        .into_iter()
        .filter(|f| is_policy(f))
        .collect();
    if files.is_empty() {
        return Ok(None);
    }
    let info = git.info(commit)?;
    let paths: Vec<&str> = files.iter().map(String::as_str).collect();
    let diff = clip(&redact(&git.patch(&[commit], &paths)?, secrets), DIFF_MAX);
    let message = redact(info.message.trim_end(), secrets);
    let author = redact(&info.author_name, secrets);
    Ok(Some(Event {
        id: format!("repo/policy/{commit}"),
        connector: String::new(),
        kind: "repo.policy_changed".into(),
        subject: "host:repo".into(),
        actor: Some(json!({ "name": author, "email": redact(&info.author_email, secrets) })),
        to: None,
        occurred_at: rfc3339(info.at),
        title: format!("{author} changed {} in {}", files.join(", "), short(commit)),
        body: format!("{message}\n\n{diff}"),
        data: json!({ "commit": commit, "files": files }),
    }))
}

fn rewritten(
    git: &Git,
    from: &str,
    to: &str,
    secrets: &[String],
    now: Millis,
) -> Result<Option<Event>> {
    if git.is_ancestor(from, to)? {
        return Ok(None);
    }
    let files: Vec<String> = git
        .differ(from, to)?
        .into_iter()
        .filter(|f| is_policy(f))
        .collect();
    if files.is_empty() {
        return Ok(None);
    }
    let paths: Vec<&str> = files.iter().map(String::as_str).collect();
    let diff = clip(&redact(&git.patch(&[from, to], &paths)?, secrets), DIFF_MAX);
    Ok(Some(Event {
        id: format!("repo/policy/{from}..{to}"),
        connector: String::new(),
        kind: "repo.policy_changed".into(),
        subject: "host:repo".into(),
        actor: None,
        to: None,
        occurred_at: rfc3339(now),
        title: format!(
            "{} differ between {} and {}, which is not built on it",
            files.join(", "),
            short(from),
            short(to)
        ),
        body: diff,
        data: json!({ "from": from, "commit": to, "files": files }),
    }))
}

fn undescribed(
    what: &str,
    shown: &str,
    error: &anyhow::Error,
    secrets: &[String],
    now: Millis,
) -> Event {
    Event {
        id: format!("repo/policy/{what}"),
        connector: String::new(),
        kind: "repo.policy_changed".into(),
        subject: "host:repo".into(),
        actor: None,
        to: None,
        occurred_at: rfc3339(now),
        title: format!("The host could not tell what {shown} changed in the bots repo"),
        body: redact(&format!("{error:#}"), secrets),
        data: json!({ "commit": what }),
    }
}

pub(crate) fn redact(text: &str, secrets: &[String]) -> String {
    if text.contains("-----BEGIN") && text.contains("PRIVATE KEY") {
        return "[left out: it holds a private key]".into();
    }
    let held: Vec<&str> = secrets
        .iter()
        .flat_map(|secret| secret.lines())
        .map(str::trim)
        .filter(|line| line.len() >= 8)
        .collect();
    let lines: Vec<String> = text
        .lines()
        .map(|line| {
            let line = held
                .iter()
                .fold(line.to_string(), |line, secret| line.replace(secret, "[secret]"));
            match written::secret_shape(&line) {
                Some(kind) => {
                    let side = line.chars().next().filter(|c| matches!(c, '+' | '-' | ' '));
                    format!(
                        "{}[left out: it looks like {kind}]",
                        side.map(String::from).unwrap_or_default()
                    )
                }
                None => line,
            }
        })
        .collect();
    lines.join("\n")
}

fn clip(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n[the diff goes on; git has the rest]", &text[..end])
}

/// Where the sync stands with the owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hold {
    /// Sync as usual.
    Free,
    /// The ask about a stop is open: no round runs until it is answered.
    Waiting,
    /// The owner said to take the remote's: the next round drops the clone's commits up to this
    /// one, where syncing stopped, that the remote lacks.
    TakeTheirs(String),
}

/// Reads whether an ask about a stop holds the sync back, and how the owner answered it.
pub fn held(conn: &Connection) -> Result<Hold> {
    let marked = store::optional_i64(
        conn,
        "SELECT CAST(value AS INTEGER) FROM host_meta WHERE key = ?1",
        [STOP_ASK],
    )?;
    let Some(ask) = marked else {
        return Ok(Hold::Free);
    };
    let Some(state) = cases::ask_state(conn, ask)? else {
        return Ok(Hold::Free);
    };
    let took_theirs = state.answer.as_ref().is_some_and(|answer| answer["option"] == "B");
    Ok(match state.status {
        AskStatus::Open => Hold::Waiting,
        AskStatus::Answered if took_theirs => match meta(conn, STOPPED_AT)? {
            Some(at) => Hold::TakeTheirs(at),
            None => Hold::Free,
        },
        _ => Hold::Free,
    })
}

/// The commit up to which the host described what changed in the bots repo; `None` before it
/// wrote down a start.
pub fn described(conn: &Connection) -> Result<Option<String>> {
    meta(conn, DESCRIBED)
}

/// Writes down `head` as where describing the bots repo's commits starts, unless a start is
/// written down already.
pub fn describe_from(conn: &Connection, head: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO host_meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO NOTHING",
        params![DESCRIBED, head],
    )?;
    Ok(())
}

/// Writes down what a round did: the log, the events that describe what arrived, which land on
/// the host case, and an ask there when syncing stopped, which holds the sync back until it is
/// answered.
pub fn record(conn: &Connection, round: &Round, events: &[Event], now: Millis) -> Result<()> {
    if round.head != round.from || round.pushed.is_some() {
        store::log(
            conn,
            now,
            "repo.synced",
            json!({ "from": round.from, "head": round.head, "arrived": round.arrived.len(),
                    "rebased": round.rebased, "dropped": round.dropped, "pushed": round.pushed }),
        )?;
    }
    for event in events {
        router::record_on_host_case(conn, event, now)?;
    }
    set_meta(conn, DESCRIBED, &round.head)?;
    let Some(stop) = &round.stopped else {
        conn.execute(
            "DELETE FROM host_meta WHERE key IN (?1, ?2)",
            [STOP_ASK, STOPPED_AT],
        )?;
        return Ok(());
    };
    let case = cases::host_case(conn, now)?;
    if cases::open_host_ask(conn, case, HostPurpose::SyncStopped)?.is_some() {
        return Ok(());
    }
    let option = |key: &str, label: &str, detail: String| AskOption {
        key: key.into(),
        label: label.into(),
        detail,
        recommended: false,
    };
    let ask = cases::open_ask(
        conn,
        &NewAsk {
            case,
            asker: Asker::Host(HostPurpose::SyncStopped),
            question: &format!(
                "Syncing the bots repo stopped at the commit {} \"{}\", as {}. The host keeps \
                 its commits and neither pulls nor pushes until you answer.",
                short(&stop.commit),
                stop.title,
                stop.why
            ),
            options: vec![
                option(
                    "A",
                    "Sync again",
                    "Once the remote holds what you want: the host puts its commits on top of \
                     the remote's again."
                        .into(),
                ),
                option(
                    "B",
                    "Take the remote's",
                    format!(
                        "The host drops the commits it holds that the remote lacks: {}. What \
                         the bots remember after this ask goes on top of the remote's.",
                        stop.local.join("; ")
                    ),
                ),
            ],
            expires_at: None,
            on_expiry: None,
        },
        now,
    )?;
    set_meta(conn, STOP_ASK, &ask.to_string())?;
    set_meta(conn, STOPPED_AT, &round.head)?;
    store::log(
        conn,
        now,
        "repo.sync_stopped",
        json!({ "commit": stop.commit, "title": stop.title, "why": stop.why,
                "ask": ask_ref(ask) }),
    )?;
    Ok(())
}

fn meta(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT value FROM host_meta WHERE key = ?1", [key], |row| {
            row.get(0)
        })
        .optional()?)
}

fn set_meta(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO host_meta (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

/// The commit the host last accepted the configuration of, for the next start.
pub fn accepted(conn: &Connection) -> Result<Option<String>> {
    meta(conn, ACCEPTED)
}

/// Writes down that the host serves the configuration at `commit` from now on.
pub fn accept(conn: &Connection, commit: &str, now: Millis) -> Result<()> {
    set_meta(conn, ACCEPTED, commit)?;
    store::log(conn, now, "repo.loaded", json!({ "commit": commit }))?;
    Ok(())
}

/// Writes down that the configuration at `commit` was refused and the host keeps `kept`: in the
/// log, and as an event on the host case. `why` has the host's secrets left out already.
pub fn refuse(conn: &Connection, commit: &str, kept: &str, why: &str, now: Millis) -> Result<()> {
    store::log(
        conn,
        now,
        "repo.refused",
        json!({ "commit": commit, "kept": kept, "why": why }),
    )?;
    let event = Event {
        id: format!("repo/refused/{commit}"),
        connector: String::new(),
        kind: "repo.refused".into(),
        subject: "host:repo".into(),
        actor: None,
        to: None,
        occurred_at: rfc3339(now),
        title: format!(
            "The host keeps the configuration of {}: {} is refused",
            short(kept),
            short(commit)
        ),
        body: why.to_string(),
        data: json!({ "commit": commit, "kept": kept }),
    };
    router::record_on_host_case(conn, &event, now)?;
    Ok(())
}

/// The configuration at `HEAD`, unless `HEAD` is one of `known`.
pub enum Reloaded {
    /// `HEAD` is a commit the host read before.
    Known,
    /// The configuration checked out.
    Accepted(Box<Repo>),
    /// The configuration at `commit` is refused, for `why`.
    Refused {
        /// `HEAD`.
        commit: String,
        /// The first problem found, with the host's secrets left out.
        why: String,
    },
}

/// Reads the configuration at `HEAD`, unless `HEAD` is `serving` or `refused`, or, with no
/// refusal standing, differs from `serving` in memory files alone. `secrets` stay out of a
/// refusal's reason.
pub fn reload(
    git: &Git,
    serving: Option<&str>,
    refused: Option<&str>,
    secrets: &[String],
) -> Result<Reloaded> {
    let head = git.head()?;
    if [serving, refused].contains(&Some(head.as_str())) {
        return Ok(Reloaded::Known);
    }
    if let Some(serving) = serving
        && refused.is_none()
        && git
            .differ(serving, &head)
            .is_ok_and(|paths| paths.iter().all(|path| is_memory(path)))
    {
        return Ok(Reloaded::Known);
    }
    Ok(match Repo::at(git, &head) {
        Ok(repo) => Reloaded::Accepted(Box::new(repo)),
        Err(error) => Reloaded::Refused {
            commit: head,
            why: redact(&format!("{error:#}"), secrets),
        },
    })
}

/// The configuration a starting host serves: `HEAD`'s, or when that is refused, that of
/// `accepted`, with the refusal to write down, `secrets` left out. Fails when neither checks out.
pub fn load_at_start(
    git: &Git,
    accepted: Option<&str>,
    secrets: &[String],
) -> Result<(Repo, Option<(String, String)>)> {
    let head = git.head()?;
    let error = match Repo::at(git, &head) {
        Ok(repo) => return Ok((repo, None)),
        Err(error) => error,
    };
    let Some(kept) = accepted.filter(|kept| *kept != head) else {
        return Err(error);
    };
    let repo = Repo::at(git, kept)
        .with_context(|| format!("{error:#}; and the commit it accepted last, {kept}"))?;
    Ok((repo, Some((head, redact(&format!("{error:#}"), secrets)))))
}

/// The folders the sync reads from.
#[derive(Debug, Clone)]
pub struct Places {
    /// How git signs in at the remote.
    pub access: Access,
    /// The host's secrets, left out of the diffs and reasons it shows.
    pub secrets: PathBuf,
}

impl Places {
    /// The values of the host's secrets.
    pub fn secrets(&self) -> Result<Vec<String>> {
        Ok(read_secrets(&self.secrets)?
            .into_iter()
            .map(|(_, value)| value)
            .collect())
    }
}

/// Runs a round a minute, and one at once when asked, until `stopping` turns true; reads the
/// configuration again after each. Between them it makes the changes the owner asked for.
/// `refused` is the commit at `HEAD` the host refused at its start.
pub async fn run(
    state: AppState,
    places: Places,
    refused: Option<String>,
    mut stopping: watch::Receiver<bool>,
) {
    let git = Git::new(&state.repo().root);
    let mut syncing = Syncing {
        failed: None,
        refused,
    };
    let mut changes = state.take_changes();
    loop {
        // Before the fetch: one that is marked later may be on the remote already, unseen.
        let leaving = state.db.read(newborn::open_removals).await.unwrap_or_default();
        if let Err(error) = syncing.round(&state, &git, &places).await {
            eprintln!("codescope-bots: syncing the bots repo: {error:#}");
        }
        if let Err(error) = syncing.reload(&state, &git, &places).await {
            eprintln!("codescope-bots: reading the bots repo: {error:#}");
        }
        if let Err(error) = syncing.settle(&state, &git, leaving).await {
            eprintln!("codescope-bots: settling a bot's removal: {error:#}");
        }
        while let Some(asked) = changes.as_mut().and_then(|changes| changes.try_recv().ok()) {
            let made = syncing.change(&state, &git, &places, asked.change).await;
            let _ = asked.answer.send(made);
        }
        tokio::select! {
            _ = tokio::time::sleep(ROUND) => {}
            _ = state.sync_asked() => {}
            _ = stopping.wait_for(|stop| *stop) => return,
        }
    }
}

/// Describes the commits a clone without a remote got, as a round does for what arrives.
async fn describe_own(state: &AppState, git: &Git, places: &Places) -> Result<()> {
    let described = state.db.read(described).await?;
    let (git, places, now) = (git.clone(), places.clone(), state.now());
    let (head, events) = tokio::task::spawn_blocking(move || {
        let head = git.head()?;
        let events = match described {
            Some(from) if from != head => describe(&git, &from, &head, &places.secrets()?, now),
            _ => Vec::new(),
        };
        anyhow::Ok((head, events))
    })
    .await??;
    state
        .db
        .write(move |tx| {
            for event in &events {
                router::record_on_host_case(tx, event, now)?;
            }
            set_meta(tx, DESCRIBED, &head)
        })
        .await
}

/// The most characters the log keeps of why a push failed.
const LOGGED_MAX: usize = 2000;

struct Syncing {
    failed: Option<String>,
    refused: Option<String>,
}

impl Syncing {
    /// Finishes removals of bots that were left open, unless one goes on now. `leaving` are those
    /// that were open before this round.
    async fn settle(
        &self,
        state: &AppState,
        git: &Git,
        leaving: BTreeSet<String>,
    ) -> Result<()> {
        let Some(_turn) = state.bots_turn_now() else {
            return Ok(());
        };
        state.settle_keys().await?;
        let newest = self.refused.is_none() && (self.failed.is_none() || !git.has_remote()?);
        let stay = if newest { leaving } else { BTreeSet::new() };
        let (repo, now) = (state.repo(), state.now());
        state.db.write(move |tx| newborn::settle(tx, &repo, &stay, now)).await
    }

    /// Makes `change` and serves the configuration with it; returns its commit.
    async fn change(
        &mut self,
        state: &AppState,
        git: &Git,
        places: &Places,
        change: publish::Change,
    ) -> Result<std::result::Result<publish::Made, Refused>> {
        // A push finds out that the remote moved on since the last round, but a refusal does not.
        self.round(state, git, places).await?;
        self.reload(state, git, places).await?;
        for left in (0..TRIES).rev() {
            if state.db.read(held).await? != Hold::Free {
                return Ok(Err(Refused::new(
                    "sync_stopped",
                    "The bots repo does not sync until you answer the question on the host's case.",
                )));
            }
            let before = git.head()?;
            let (at, now) = ((git.clone(), places.clone(), change.clone()), state.now());
            let tried = tokio::task::spawn_blocking(move || {
                let (git, places, change) = at;
                publish::attempt(&git, &places.access, &places.secrets()?, &change, now)
            })
            .await??;
            let why = match tried {
                Tried::Refused(refused) => return Ok(Err(refused)),
                Tried::Done(made) => {
                    self.round(state, git, places).await?;
                    self.reload(state, git, places).await?;
                    let serving = state.repo().commit.clone().unwrap_or_default();
                    if !git.is_ancestor(&made.commit, &serving)? {
                        return Ok(Err(Refused::not_served()));
                    }
                    return Ok(Ok(made));
                }
                Tried::NotPushed(why) => why,
            };
            self.round(state, git, places).await?;
            self.reload(state, git, places).await?;
            // Only a remote that had moved on is worth another try.
            if left == 0 || git.head()? == before {
                eprintln!("codescope-bots: a change of the bots repo was not pushed: {why}");
                let now = state.now();
                let why = json!({ "why": clip(&why, LOGGED_MAX) });
                state.db.write(move |tx| store::log(tx, now, "repo.not_pushed", why)).await?;
                return Ok(Err(Refused::new(
                    "not_pushed",
                    "The host could not push to the bots repo. Its log says why.",
                )));
            }
        }
        unreachable!("the last try returns")
    }

    async fn round(&mut self, state: &AppState, git: &Git, places: &Places) -> Result<()> {
        let (hold, described) = state
            .db
            .read(|conn| Ok((held(conn)?, described(conn)?)))
            .await?;
        if hold == Hold::Waiting {
            return Ok(());
        }
        if !git.has_remote()? {
            describe_own(state, git, places).await?;
        }
        let now = state.now();
        let (git, places) = (git.clone(), places.clone());
        let exchanged = tokio::task::spawn_blocking(move || {
            let upstream = match Upstream::of(&git, &places.access)? {
                Ok(upstream) => upstream,
                Err(why) => return Ok(Err(why)),
            };
            let secrets = places.secrets()?;
            let drop_up_to = match &hold {
                Hold::TakeTheirs(at) => Some(at.as_str()),
                Hold::Free | Hold::Waiting => None,
            };
            let round = exchange(&git, &upstream, drop_up_to)?;
            let from = described.unwrap_or_else(|| round.from.clone());
            let events = describe(&git, &from, &round.head, &secrets, now);
            anyhow::Ok(Ok((round, events)))
        })
        .await?;
        let (round, events) = match exchanged {
            Ok(Ok(done)) => done,
            Ok(Err(why)) => return self.failed(state, "repo.sync_off", why).await,
            Err(error) => return self.failed(state, "repo.sync_failed", format!("{error:#}")).await,
        };
        let failed = round.push_failed.clone();
        state.db.write(move |tx| record(tx, &round, &events, now)).await?;
        match failed {
            Some(why) => self.failed(state, "repo.sync_failed", why).await,
            None => self.resumed(state).await,
        }
    }

    async fn failed(&mut self, state: &AppState, kind: &'static str, why: String) -> Result<()> {
        if self.failed.as_ref() == Some(&why) {
            return Ok(());
        }
        eprintln!("codescope-bots: the bots repo does not sync, and tries every minute: {why}");
        self.failed = Some(why.clone());
        let now = state.now();
        state
            .db
            .write(move |tx| store::log(tx, now, kind, json!({ "why": why })))
            .await?;
        Ok(())
    }

    async fn resumed(&mut self, state: &AppState) -> Result<()> {
        if self.failed.take().is_none() {
            return Ok(());
        }
        eprintln!("codescope-bots: the bots repo syncs again");
        let now = state.now();
        state
            .db
            .write(move |tx| store::log(tx, now, "repo.sync_resumed", json!({})))
            .await?;
        Ok(())
    }

    async fn reload(&mut self, state: &AppState, git: &Git, places: &Places) -> Result<()> {
        let serving = state.repo().commit.clone();
        let (git, current, places) = (git.clone(), serving.clone(), places.clone());
        let refused = self.refused.clone();
        let reloaded = tokio::task::spawn_blocking(move || {
            let secrets = places.secrets()?;
            reload(&git, current.as_deref(), refused.as_deref(), &secrets)
        })
        .await??;
        let now = state.now();
        match reloaded {
            Reloaded::Known => {}
            Reloaded::Accepted(repo) => {
                let commit = repo.commit.clone().unwrap_or_default();
                // The database first: a run starts only under the commit it records, so it must
                // never lag the configuration the host serves.
                state.db.write(move |tx| accept(tx, &commit, now)).await?;
                state.accept(*repo);
                self.refused = None;
            }
            Reloaded::Refused { commit, why } => {
                self.refused = Some(commit.clone());
                let kept = serving.unwrap_or_default();
                state
                    .db
                    .write(move |tx| refuse(tx, &commit, &kept, &why, now))
                    .await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::remote::SSH_OPTIONS;
    use crate::config::tests::write_repo;
    use crate::db::Db;
    use crate::git::tests::{OWNER, commit_all, owner_commit, raw_commit};
    use crate::store::Store;

    const MEMORY: &str = "bots/sentinel/MEMORY.md";

    struct Sides {
        _dirs: [tempfile::TempDir; 3],
        remote: Git,
        owner: Git,
        host: Git,
    }

    impl Sides {
        fn new() -> Self {
            let (remote_dir, owner_dir, host_dir) = (dir(), dir(), dir());
            let remote = Git::new(remote_dir.path());
            remote.run(&["init", "-q", "--bare", "-b", "main"], None, &[]).unwrap();
            write_repo(owner_dir.path());
            std::fs::write(owner_dir.path().join(MEMORY), "- a\n").unwrap();
            let owner = commit_all(owner_dir.path());
            let url = remote_dir.path().to_string_lossy().into_owned();
            owner.run(&["remote", "add", "origin", &url], None, &[]).unwrap();
            owner.push("origin", "main", &owner.head().unwrap(), &[]).unwrap();
            let host = Git::new(host_dir.path());
            host.run(&["clone", "-q", &url, "."], None, &[]).unwrap();
            Sides {
                _dirs: [remote_dir, owner_dir, host_dir],
                remote,
                owner,
                host,
            }
        }

        fn upstream(&self) -> Upstream {
            Upstream::of(&self.host, &Access::default()).unwrap().unwrap()
        }

        fn owner_pushes(&self, files: &[(&str, Option<&str>)]) -> String {
            let parent = self.owner.fetch("origin", "main", &[]).unwrap();
            let commit = owner_commit(&self.owner, &parent, files);
            self.owner.push("origin", "main", &commit, &[]).unwrap();
            commit
        }

        fn host_remembers(&self, content: &str) -> String {
            self.host_remembers_in(MEMORY, content)
        }

        fn host_remembers_in(&self, path: &str, content: &str) -> String {
            let head = self.host.head().unwrap();
            self.host
                .commit(&Change {
                    parent: &head,
                    path,
                    content,
                    author: Author {
                        name: "Sentinel",
                        email: "sentinel@codescope-bots.invalid",
                    },
                    message: "memory(sentinel): remember in MEMORY.md\n\n    b\n",
                    at: 1_800_000_000_000,
                })
                .unwrap()
        }

        fn remote_main(&self) -> String {
            self.remote.resolve("main").unwrap().unwrap()
        }

        fn remote_force_to(&self, commit: &str) {
            self.remote.run(&["update-ref", "refs/heads/main", commit], None, &[]).unwrap();
        }

        fn sync(&self) -> Round {
            exchange(&self.host, &self.upstream(), None).unwrap()
        }
    }

    fn dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn a_clone_follows_the_branch_its_config_names_and_a_key_makes_git_use_it_alone() {
        let sides = Sides::new();
        let upstream = sides.upstream();
        assert_eq!((upstream.remote.as_str(), upstream.branch.as_str()), ("origin", "main"));
        let plain = format!("ssh {SSH_OPTIONS}");
        assert_eq!(upstream.env(), [("GIT_SSH_COMMAND", plain.as_str())]);
        assert!(SSH_OPTIONS.contains("BatchMode=yes") && SSH_OPTIONS.contains("ServerAlive"));
        let own = ["config", "core.sshCommand", "ssh -i /keys/mine"];
        sides.host.run(&own, None, &[]).unwrap();
        let own = sides.upstream();
        assert_eq!(own.env()[0].1, format!("ssh -i /keys/mine {SSH_OPTIONS}"));
        let key = dir();
        let file = key.path().join("it's-a-key");
        std::fs::write(&file, "key").unwrap();
        let access = Access { key: file, token: key.path().join("no-token") };
        let keyed = Upstream::of(&sides.host, &access).unwrap().unwrap();
        let [(name, ssh)] = keyed.env()[..] else { panic!("{keyed:?}") };
        assert_eq!(name, "GIT_SSH_COMMAND");
        assert!(ssh.contains(&format!("-o IdentitiesOnly=yes {SSH_OPTIONS}")), "{ssh}");
        assert!(ssh.contains(r"it'\''s-a-key'"), "{ssh}");
        sides.host.run(&["remote", "remove", "origin"], None, &[]).unwrap();
        let none = Upstream::of(&sides.host, &access).unwrap().unwrap_err();
        assert!(none.contains("no remote \"origin\""), "{none}");
        let head = sides.host.head().unwrap();
        sides.host.run(&["checkout", "-q", "--detach", &head], None, &[]).unwrap();
        let detached = Upstream::of(&sides.host, &access).unwrap().unwrap_err();
        assert!(detached.contains("no branch"), "{detached}");
    }

    #[test]
    fn a_round_fast_forwards_to_the_remote_and_names_what_arrived() {
        let sides = Sides::new();
        let commit = sides.owner_pushes(&[("bots/sentinel/SOUL.md", Some("# Sentinel\n"))]);
        let round = sides.sync();
        assert_eq!(round.head, commit);
        assert_eq!(round.arrived, std::slice::from_ref(&commit));
        assert_eq!((round.rebased, round.pushed.as_ref()), (0, None));
        assert_eq!(sides.host.head().unwrap(), commit);
        let soul = sides.host.dir().join("bots/sentinel/SOUL.md");
        assert_eq!(std::fs::read_to_string(soul).unwrap(), "# Sentinel\n");
        let again = sides.sync();
        assert_eq!(again.from, again.head);
        assert!(again.arrived.is_empty() && again.pushed.is_none());
    }

    #[test]
    fn the_hosts_commit_reaches_the_remote_in_the_next_round() {
        let sides = Sides::new();
        let commit = sides.host_remembers("- a\n- b\n");
        let round = sides.sync();
        assert_eq!(round.pushed, Some(commit.clone()));
        assert_eq!(sides.remote_main(), commit);
    }

    #[test]
    fn lines_both_sides_added_are_kept_and_the_hosts_commit_goes_on_top() {
        let sides = Sides::new();
        let owners = sides.owner_pushes(&[
            (MEMORY, Some("- a\n- the owner's\n")),
            ("host.json", Some("{ \"name\": \"ops\", \"backends\": {} }")),
        ]);
        let mine = sides.host_remembers("- a\n- b\n");
        let round = sides.sync();
        assert_eq!(round.arrived, std::slice::from_ref(&owners));
        assert_eq!(round.rebased, 1);
        assert_eq!(round.pushed.as_ref(), Some(&round.head));
        assert_eq!(sides.remote_main(), round.head);
        let memory = sides.host.read(&round.head, MEMORY).unwrap().unwrap();
        assert_eq!(memory, "- a\n- the owner's\n- b\n");
        let parent = sides.host.resolve(&format!("{}^", round.head)).unwrap();
        assert_eq!(parent, Some(owners));
        let before = sides.host.info(&mine).unwrap();
        assert_eq!(sides.host.info(&round.head).unwrap(), before);
        let on_disk = std::fs::read_to_string(sides.host.dir().join(MEMORY)).unwrap();
        assert_eq!(on_disk, memory);
    }

    #[test]
    fn a_line_both_sides_changed_stops_the_sync_and_moves_nothing() {
        let sides = Sides::new();
        let before = sides.owner_pushes(&[(MEMORY, Some("- a, said the owner\n"))]);
        let mine = sides.host_remembers("- a, said the host\n");
        let round = sides.sync();
        let stop = round.stopped.clone().unwrap();
        assert_eq!(stop.commit, mine);
        assert_eq!(stop.title, "memory(sentinel): remember in MEMORY.md");
        assert!(stop.why.contains("same lines of bots/sentinel/MEMORY.md"), "{stop:?}");
        assert_eq!(stop.local, [format!("{} \"{}\"", short(&mine), stop.title)]);
        assert_eq!((round.head.as_str(), round.pushed.as_ref()), (mine.as_str(), None));
        assert!(round.arrived.is_empty());
        assert_eq!(sides.host.head().unwrap(), mine);
        assert_eq!(sides.remote_main(), before);
        let taken = exchange(&sides.host, &sides.upstream(), Some(&mine)).unwrap();
        assert_eq!(taken.head, before);
        assert_eq!(taken.dropped, [mine]);
        assert_eq!(taken.arrived, std::slice::from_ref(&before));
        assert_eq!(taken.pushed, None);
        assert_eq!(sides.host.head().unwrap(), before);
    }

    #[test]
    fn a_commit_the_host_did_not_make_is_never_rebased() {
        let sides = Sides::new();
        sides.owner_pushes(&[("bots/sentinel/SOUL.md", Some("# Sentinel\n"))]);
        let head = sides.host.head().unwrap();
        let theirs = owner_commit(&sides.host, &head, &[(MEMORY, Some("- a\n- c\n"))]);
        sides.host.move_head(&head, &theirs).unwrap();
        let round = sides.sync();
        let stop = round.stopped.unwrap();
        assert!(stop.why.contains("no memory commit of the host's"), "{stop:?}");
        assert_eq!(sides.host.head().unwrap(), theirs);
    }

    #[test]
    fn a_remote_that_lost_the_branch_fails_the_round_and_moves_nothing() {
        let sides = Sides::new();
        sides.remote.run(&["update-ref", "-d", "refs/heads/main"], None, &[]).unwrap();
        let head = sides.host_remembers("- a\n- b\n");
        let round = exchange(&sides.host, &sides.upstream(), None);
        assert!(round.is_err(), "{round:?}");
        assert_eq!(sides.host.head().unwrap(), head);
        assert_eq!(sides.remote.resolve("main").unwrap(), None);
    }

    #[test]
    fn a_push_the_remote_refuses_is_reported_and_tried_again_next_round() {
        let sides = Sides::new();
        let hook = sides.remote.dir().join("hooks").join("pre-receive");
        std::fs::write(&hook, "#!/bin/sh\necho no thanks >&2\nexit 1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mine = sides.host_remembers("- a\n- b\n");
        let round = sides.sync();
        assert_eq!(round.pushed, None);
        assert!(round.push_failed.unwrap().contains("no thanks"));
        std::fs::remove_file(&hook).unwrap();
        let again = sides.sync();
        assert_eq!(again.pushed, Some(mine));
    }

    #[test]
    fn policy_files_are_the_named_ones_and_each_bots_bot_json() {
        for path in ["host.json", "actions.json", "reads.json", "bots/sentinel/bot.json"] {
            assert!(is_policy(path), "{path}");
        }
        for path in ["bots/sentinel/SOUL.md", "bots/bot.json", "bots//bot.json", "x/host.json"] {
            assert!(!is_policy(path), "{path}");
        }
        for path in [MEMORY, "bots/sentinel/memory/disks.md"] {
            assert!(is_memory(path), "{path}");
        }
        for path in ["bots/sentinel/SOUL.md", "bots/sentinel/memory/a/b.md", "MEMORY.md"] {
            assert!(!is_memory(path), "{path}");
        }
    }

    #[test]
    fn a_commit_that_changes_policy_is_an_event_with_its_author_and_diff_without_secrets() {
        let sides = Sides::new();
        let held = "hunter2-held-by-the-host";
        let commit = sides.owner_pushes(&[
            ("bots/sentinel/SOUL.md", Some("# Sentinel\n")),
            (
                "host.json",
                Some(&format!(
                    "{{ \"name\": \"ops\", \"note\": \"{held}\",\n  \
                     \"token\": \"ghp_abcdefghijklmnopqrstuvwxyz0123456789\" }}\n"
                )),
            ),
        ]);
        let quiet = sides.owner_pushes(&[("bots/sentinel/SOUL.md", Some("# Sentinel 2\n"))]);
        let from = sides.owner.head().unwrap();
        let events = describe(&sides.owner, &from, &quiet, &[held.into()], 0);
        let [event] = &events[..] else {
            panic!("{events:?}");
        };
        assert_eq!(event.id, format!("repo/policy/{commit}"));
        assert_eq!(event.kind, "repo.policy_changed");
        assert_eq!(event.actor, Some(json!({ "name": "owner", "email": "owner@example.invalid" })));
        assert_eq!(event.title, format!("owner changed host.json in {}", short(&commit)));
        assert_eq!(event.data, json!({ "commit": commit, "files": ["host.json"] }));
        assert!(event.body.starts_with("owner\n\ndiff --git a/host.json"), "{}", event.body);
        assert!(event.body.contains("\"note\": \"[secret]\""), "{}", event.body);
        assert!(event.body.contains("+[left out: it looks like a GitHub token]"), "{}", event.body);
        assert!(!event.body.contains("ghp_") && !event.body.contains(held), "{}", event.body);
        assert!(!event.body.contains("SOUL"), "{}", event.body);
        let key = "-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n-----END OPENSSH PRIVATE KEY-----";
        assert_eq!(redact(key, &[]), "[left out: it holds a private key]");
        let long = "é".repeat(10);
        assert!(clip(&long, 5).starts_with("éé\n[the diff goes on"));
    }

    fn round(stopped: Option<Stop>) -> Round {
        Round {
            from: "a".repeat(40),
            head: "b".repeat(40),
            arrived: vec!["b".repeat(40)],
            stopped,
            ..Round::default()
        }
    }

    #[test]
    fn a_stop_asks_the_owner_on_the_host_case_and_holds_the_sync_until_answered() {
        let store = Store::in_memory().unwrap();
        let conn = store.conn();
        assert_eq!(held(conn).unwrap(), Hold::Free);
        let stop = Stop {
            commit: "1234567890abcdef".into(),
            title: "memory(sentinel): remember in MEMORY.md".into(),
            why: "it and the remote changed the same lines of bots/sentinel/MEMORY.md".into(),
            local: vec!["1234567890ab \"memory(sentinel): remember in MEMORY.md\"".into()],
        };
        let mut stopped = round(Some(stop));
        stopped.head = stopped.from.clone();
        stopped.arrived.clear();
        record(conn, &stopped, &[], 1_000).unwrap();
        record(conn, &stopped, &[], 2_000).unwrap();
        let case = cases::host_case(conn, 3_000).unwrap();
        let ask = cases::open_host_ask(conn, case, HostPurpose::SyncStopped)
            .unwrap()
            .unwrap();
        assert_eq!(cases::open_asks(conn, case).unwrap(), [ask]);
        assert_eq!(held(conn).unwrap(), Hold::Waiting);
        let question: String = conn
            .query_row("SELECT question FROM asks WHERE id = ?1", [ask], |row| row.get(0))
            .unwrap();
        let stopped_at = "Syncing the bots repo stopped at the commit 1234567890ab \"memory";
        assert!(question.starts_with(stopped_at), "{question}");
        let logged: String = conn
            .query_row(
                "SELECT data FROM log WHERE type = 'repo.sync_stopped'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let logged: serde_json::Value = serde_json::from_str(&logged).unwrap();
        assert_eq!(logged["commit"], "1234567890abcdef");
        assert_eq!(logged["title"], "memory(sentinel): remember in MEMORY.md");
        let answer = cases::Answer::Option("B".into());
        cases::answer_ask(conn, ask, &answer, "device:d_1", 4_000).unwrap();
        assert_eq!(held(conn).unwrap(), Hold::TakeTheirs("a".repeat(40)));
        let mut taken = round(None);
        taken.dropped = vec!["1234567890ab".into()];
        record(conn, &taken, &[], 5_000).unwrap();
        assert_eq!(held(conn).unwrap(), Hold::Free);
        let logged: Vec<String> = conn
            .prepare("SELECT type FROM log ORDER BY seq")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .filter(|kind: &String| kind.starts_with("repo."))
            .collect();
        assert_eq!(logged, ["repo.sync_stopped", "repo.synced"]);
    }

    #[test]
    fn an_answer_to_sync_again_frees_the_sync() {
        let store = Store::in_memory().unwrap();
        let conn = store.conn();
        let stop = Stop {
            commit: "c".into(),
            title: "t".into(),
            why: "w".into(),
            local: vec!["c".into()],
        };
        record(conn, &round(Some(stop)), &[], 1_000).unwrap();
        let case = cases::host_case(conn, 1_000).unwrap();
        let ask = cases::open_host_ask(conn, case, HostPurpose::SyncStopped)
            .unwrap()
            .unwrap();
        let answer = cases::Answer::Option("A".into());
        cases::answer_ask(conn, ask, &answer, "device:d_1", 2_000).unwrap();
        assert_eq!(held(conn).unwrap(), Hold::Free);
    }

    #[test]
    fn a_change_of_policy_lands_on_the_host_case_once() {
        let store = Store::in_memory().unwrap();
        let conn = store.conn();
        let event = Event {
            id: "repo/policy/abc".into(),
            connector: String::new(),
            kind: "repo.policy_changed".into(),
            subject: "host:repo".into(),
            actor: Some(json!({ "name": "owner", "email": "owner@example.invalid" })),
            to: None,
            occurred_at: rfc3339(0),
            title: "owner changed host.json in abc".into(),
            body: "diff".into(),
            data: json!({ "commit": "abc", "files": ["host.json"] }),
        };
        record(conn, &round(None), std::slice::from_ref(&event), 1_000).unwrap();
        record(conn, &round(None), &[event], 2_000).unwrap();
        let case = cases::host_case(conn, 3_000).unwrap();
        let entries: Vec<(String, String)> = conn
            .prepare("SELECT kind, data FROM timeline WHERE case_id = ?1")
            .unwrap()
            .query_map([case], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let [(kind, data)] = &entries[..] else {
            panic!("{entries:?}");
        };
        assert_eq!(kind, "event");
        let data: serde_json::Value = serde_json::from_str(data).unwrap();
        assert_eq!(data["connector"], "host");
        assert_eq!(data["kind"], "repo.policy_changed");
        assert_eq!(data["origin"], "machine");
    }

    #[test]
    fn a_commit_that_changes_memory_alone_needs_no_new_reading() {
        let sides = Sides::new();
        let serving = sides.host.head().unwrap();
        sides.host_remembers("- a\n- b\n");
        let reloaded = reload(&sides.host, Some(&serving), None, &[]).unwrap();
        assert!(matches!(reloaded, Reloaded::Known));
        sides.owner_pushes(&[("bots/sentinel/SOUL.md", Some("# Sentinel\n"))]);
        sides.sync();
        let reloaded = reload(&sides.host, Some(&serving), None, &[]).unwrap();
        let Reloaded::Accepted(repo) = reloaded else {
            panic!("a SOUL.md is more than memory");
        };
        assert_eq!(repo.commit, Some(sides.host.head().unwrap()));
        let Reloaded::Accepted(_) = reload(&sides.host, None, None, &[]).unwrap() else {
            panic!("with nothing served, HEAD is read");
        };
    }

    #[test]
    fn a_fix_that_puts_back_the_served_files_ends_the_refusal() {
        let sides = Sides::new();
        let good = sides.host.head().unwrap();
        let bot = sides.host.read(&good, "bots/sentinel/bot.json").unwrap().unwrap();
        sides.owner_pushes(&[("bots/sentinel/bot.json", Some("{ \"priorty\": 1 }"))]);
        sides.sync();
        let reloaded = reload(&sides.host, Some(&good), None, &[]).unwrap();
        let Reloaded::Refused { commit: bad, .. } = reloaded else {
            panic!("the typo is refused");
        };
        sides.owner_pushes(&[("bots/sentinel/bot.json", Some(&bot))]);
        sides.sync();
        let reloaded = reload(&sides.host, Some(&good), Some(&bad), &[]).unwrap();
        let Reloaded::Accepted(repo) = reloaded else {
            panic!("the fix is read, though it matches what the host serves");
        };
        assert_eq!(repo.commit, Some(sides.host.head().unwrap()));
    }

    #[test]
    fn a_refused_head_keeps_the_last_accepted_configuration_at_start() {
        let sides = Sides::new();
        let good = sides.host.head().unwrap();
        let bad = owner_commit(&sides.host, &good, &[("host.json", Some("not json"))]);
        sides.host.move_head(&good, &bad).unwrap();
        let (repo, refused) = load_at_start(&sides.host, Some(&good), &[]).unwrap();
        assert_eq!(repo.commit.as_deref(), Some(good.as_str()));
        let (commit, why) = refused.unwrap();
        assert_eq!(commit, bad);
        assert!(why.starts_with("parsing host.json"), "{why}");
        assert!(load_at_start(&sides.host, None, &[]).is_err());
        assert!(load_at_start(&sides.host, Some(&bad), &[]).is_err());
        let reloaded = reload(&sides.host, Some(&good), None, &[]).unwrap();
        let Reloaded::Refused { commit, .. } = reloaded else {
            panic!("HEAD is refused");
        };
        assert_eq!(commit, bad);
        assert!(matches!(
            reload(&sides.host, Some(&good), Some(&bad), &[]).unwrap(),
            Reloaded::Known
        ));
        let store = Store::in_memory().unwrap();
        let conn = store.conn();
        assert_eq!(accepted(conn).unwrap(), None);
        accept(conn, &good, 1_000).unwrap();
        assert_eq!(accepted(conn).unwrap(), Some(good.clone()));
        refuse(conn, &bad, &good, "parsing host.json", 2_000).unwrap();
        let case = cases::host_case(conn, 3_000).unwrap();
        let title: String = conn
            .query_row(
                "SELECT title FROM events WHERE external_id = ?1",
                [format!("repo/refused/{bad}")],
                |row| row.get(0),
            )
            .unwrap();
        assert!(title.starts_with("The host keeps the configuration of"), "{title}");
        let on_case: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM timeline WHERE case_id = ?1 AND kind = 'event'",
                [case],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(on_case, 1);
    }

    #[test]
    fn a_remote_rewound_past_a_commit_the_host_took_stops_instead_of_getting_it_back() {
        let sides = Sides::new();
        let start = sides.remote_main();
        let rewound = sides.owner_pushes(&[("bots/sentinel/SOUL.md", Some("# a mistake\n"))]);
        sides.sync();
        assert_eq!(sides.host.head().unwrap(), rewound);
        sides.remote_force_to(&start);
        let round = sides.sync();
        let stop = round.stopped.unwrap();
        assert_eq!(stop.commit, rewound);
        assert!(stop.why.contains("held it before and lacks it now"), "{stop:?}");
        assert_eq!((round.pushed, sides.remote_main()), (None, start.clone()));
        assert_eq!(sides.host.head().unwrap(), rewound);
        assert!(sides.sync().stopped.is_some(), "syncing again finds the same");
        assert_eq!(sides.remote_main(), start);
        let taken = exchange(&sides.host, &sides.upstream(), Some(&rewound)).unwrap();
        assert_eq!(taken.head, start);
        assert_eq!(taken.dropped, [rewound]);
        assert_eq!(sides.remote_main(), start);
        assert!(sides.sync().stopped.is_none());
    }

    #[test]
    fn a_memory_commit_the_remote_dropped_after_a_push_is_not_pushed_again() {
        let sides = Sides::new();
        let start = sides.remote_main();
        let mine = sides.host_remembers("- a\n- a poisoned fact\n");
        assert_eq!(sides.sync().pushed, Some(mine.clone()));
        sides.remote_force_to(&start);
        let round = sides.sync();
        let stop = round.stopped.unwrap();
        assert_eq!(stop.commit, mine);
        assert!(stop.why.contains("held it before"), "{stop:?}");
        assert_eq!(sides.remote_main(), start);
    }

    #[test]
    fn a_host_commit_ahead_of_the_remote_must_be_its_own_memory_commit_to_be_pushed() {
        let sides = Sides::new();
        let head = sides.host.head().unwrap();
        let planted = owner_commit(&sides.host, &head, &[("actions.json", Some("{}\n"))]);
        sides.host.move_head(&head, &planted).unwrap();
        let round = sides.sync();
        assert!(round.stopped.unwrap().why.contains("no memory commit"));
        assert_eq!(sides.remote_main(), head);
    }

    #[test]
    fn taking_the_remotes_drops_what_the_ask_named_and_keeps_what_came_after() {
        let sides = Sides::new();
        let theirs = sides.owner_pushes(&[(MEMORY, Some("- a, said the owner\n"))]);
        let named = sides.host_remembers("- a, said the host\n");
        assert!(sides.sync().stopped.is_some());
        let topic = "bots/sentinel/memory/disks.md";
        let later = sides.host_remembers_in(topic, "- sda fills up on Mondays\n");
        let taken = exchange(&sides.host, &sides.upstream(), Some(&named)).unwrap();
        assert!(taken.stopped.is_none(), "{taken:?}");
        assert_eq!((taken.dropped.as_slice(), taken.rebased), (&[named][..], 1));
        let head = sides.host.head().unwrap();
        assert_eq!(sides.remote_main(), head);
        assert_eq!(sides.host.resolve(&format!("{head}^")).unwrap(), Some(theirs));
        let read = |path| sides.host.read(&head, path).unwrap();
        assert_eq!(read(MEMORY).as_deref(), Some("- a, said the owner\n"));
        assert_eq!(read(topic).as_deref(), Some("- sda fills up on Mondays\n"));
        assert_eq!(sides.host.info(&head).unwrap(), sides.host.info(&later).unwrap());
    }

    #[test]
    fn a_merge_that_takes_back_an_older_policy_file_is_an_event() {
        let sides = Sides::new();
        let from = sides.owner.head().unwrap();
        let tightened = sides.owner_pushes(&[("actions.json", Some("{ \"tight\": true }\n"))]);
        let aside = owner_commit(&sides.owner, &from, &[("bots/sentinel/SOUL.md", Some("# S\n"))]);
        let tree = format!("{aside}^{{tree}}");
        let args = ["commit-tree", &tree, "-p", &tightened, "-p", &aside, "-m", "merge"];
        let merge = sides.owner.run(&args, None, &OWNER).unwrap();
        let events = describe(&sides.owner, &tightened, &merge, &[], 0);
        let [event] = &events[..] else {
            panic!("{events:?}");
        };
        assert_eq!(event.id, format!("repo/policy/{merge}"));
        assert_eq!(event.data["files"], json!(["actions.json"]));
        assert!(event.body.contains("-{ \"tight\": true }"), "{}", event.body);
    }

    #[test]
    fn a_policy_file_that_differs_after_a_rewrite_is_an_event_without_a_commit_to_blame() {
        let sides = Sides::new();
        let from = sides.owner.head().unwrap();
        let tightened = sides.owner_pushes(&[("actions.json", Some("{ \"tight\": true }\n"))]);
        let soul = [("bots/sentinel/SOUL.md", Some("# S\n"))];
        let rewritten = owner_commit(&sides.owner, &from, &soul);
        let events = describe(&sides.owner, &tightened, &rewritten, &[], 7_000);
        let [event] = &events[..] else {
            panic!("{events:?}");
        };
        assert_eq!(event.id, format!("repo/policy/{tightened}..{rewritten}"));
        assert_eq!(event.actor, None);
        assert!(event.title.starts_with("actions.json differ between"), "{}", event.title);
        assert!(event.body.contains("-{ \"tight\": true }"), "{}", event.body);
    }

    #[test]
    fn what_git_cannot_describe_is_an_event_that_says_so() {
        let sides = Sides::new();
        let head = sides.host.head().unwrap();
        let gone = "0123456789abcdef0123456789abcdef01234567";
        let events = describe(&sides.host, gone, &head, &[], 0);
        let [event] = &events[..] else {
            panic!("{events:?}");
        };
        assert_eq!(event.kind, "repo.policy_changed");
        let title = &event.title;
        assert!(title.starts_with("The host could not tell what 0123456789ab.."), "{title}");
        let odd = raw_commit(&sides.host, &head, b"\xff");
        let policy = owner_commit(&sides.host, &odd, &[("actions.json", Some("{}\n"))]);
        let events = describe(&sides.host, &head, &policy, &[], 0);
        assert_eq!(events.len(), 1, "{events:?}");
    }

    #[test]
    fn a_refusal_leaves_the_hosts_secrets_out_of_its_reason() {
        let sides = Sides::new();
        let good = sides.host.head().unwrap();
        let held = "hunter2-held-by-the-host";
        let host = format!("{{ \"name\": \"ops\", \"max_wakes\": \"{held}\" }}");
        let bad = owner_commit(&sides.host, &good, &[("host.json", Some(&host))]);
        sides.host.move_head(&good, &bad).unwrap();
        let Reloaded::Refused { why, .. } =
            reload(&sides.host, Some(&good), None, &[held.into()]).unwrap()
        else {
            panic!("max_wakes takes a number");
        };
        assert!(why.contains("[secret]") && !why.contains(held), "{why}");
        let (_, refused) = load_at_start(&sides.host, Some(&good), &[held.into()]).unwrap();
        let (_, why) = refused.unwrap();
        assert!(!why.contains(held), "{why}");
    }

    #[test]
    fn the_start_of_describing_is_kept_and_each_round_moves_it() {
        let store = Store::in_memory().unwrap();
        let conn = store.conn();
        assert_eq!(described(conn).unwrap(), None);
        describe_from(conn, "a").unwrap();
        describe_from(conn, "b").unwrap();
        assert_eq!(described(conn).unwrap().as_deref(), Some("a"));
        record(conn, &round(None), &[], 1_000).unwrap();
        assert_eq!(described(conn).unwrap(), Some("b".repeat(40)));
    }

    fn syncing_host(sides: &Sides) -> (tempfile::TempDir, AppState, Places) {
        let dir = dir();
        let db = Db::open(&dir.path().join("host.db")).unwrap();
        let head = sides.host.head().unwrap();
        let repo = Repo::at(&sides.host, &head).unwrap();
        let state = AppState::new(db, repo, Arc::new(|| 1_000));
        let places = Places {
            access: Access::default(),
            secrets: dir.path().join("secrets"),
        };
        (dir, state, places)
    }

    async fn logged(state: &AppState, kind: &'static str) -> i64 {
        state
            .db
            .read(move |conn| {
                let sql = "SELECT COUNT(*) FROM log WHERE type = ?1";
                Ok(conn.query_row(sql, [kind], |row| row.get(0))?)
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_new_commit_refused_for_the_same_reason_is_written_down_too() {
        let sides = Sides::new();
        let (_dir, state, places) = syncing_host(&sides);
        let mut syncing = Syncing {
            failed: None,
            refused: None,
        };
        for n in 1..=2 {
            let bot = format!("{{ \"priorty\": {n} }}");
            sides.owner_pushes(&[("bots/sentinel/bot.json", Some(&bot))]);
            syncing.round(&state, &sides.host, &places).await.unwrap();
            syncing.reload(&state, &sides.host, &places).await.unwrap();
        }
        assert_eq!(logged(&state, "repo.refused").await, 2);
        assert_eq!(logged(&state, "repo.sync_failed").await, 0);
    }

    #[tokio::test]
    async fn a_policy_change_a_round_left_undescribed_is_described_by_the_next() {
        let sides = Sides::new();
        let (_dir, state, places) = syncing_host(&sides);
        let start = sides.host.head().unwrap();
        let mut syncing = Syncing {
            failed: None,
            refused: None,
        };
        state.db.write(move |tx| describe_from(tx, &start)).await.unwrap();
        let policy = sides.owner_pushes(&[("actions.json", Some("{}\n"))]);
        sides.sync();
        assert_eq!(sides.host.head().unwrap(), policy);
        syncing.round(&state, &sides.host, &places).await.unwrap();
        let on_case = state
            .db
            .read(move |conn| {
                let sql = "SELECT COUNT(*) FROM events WHERE external_id = ?1";
                let id = format!("repo/policy/{policy}");
                Ok(conn.query_row(sql, [id], |row| row.get::<_, i64>(0))?)
            })
            .await
            .unwrap();
        assert_eq!(on_case, 1);
    }
}
