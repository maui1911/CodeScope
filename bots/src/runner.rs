//! Runs wakes: starts what the scheduler lets run, prepares each wake's folder, opens its door,
//! starts its agent through a launcher, reads what the agent says, stops it when it asks or runs
//! out of time, and ends the wake. See `docs/bots/README.md` §5.3 and §5.10 and
//! `agent-backends.md` §2.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;
use tokio::sync::{mpsc, oneshot};

use crate::api::AppState;
use crate::cases;
use crate::claude::{self, BACKEND, Ending, Invocation, Said, Session};
use crate::config::{Bot, Repo};
use crate::connection::working;
use crate::door;
use crate::egress;
use crate::governor::{self, Stopped};
use crate::evidence;
use crate::files;
use crate::git::Git;
use crate::memory::nightly;
use crate::memory::tidy::{self, Tidied};
use crate::instructions::{self, Facts};
use crate::paths::HostPaths;
use crate::policy::Policy;
use crate::reads::clip;
use crate::store::{self, case_ref, wake_ref};
use crate::sync;
use crate::time::Millis;
use crate::wakes::{self, Outcome, Started};
use crate::written;

/// The longest stream-json line the host reads; a longer one, a tool's whole output, is skipped.
pub const MAX_LINE: usize = 8 << 20;

/// What `/work` and `/bot` may not hold at any depth: what an agent CLI loads by itself, and a
/// git folder, whose config can run commands.
pub const NOT_IN_WORK: [&str; 7] = [
    "CLAUDE.md",
    "CLAUDE.local.md",
    "AGENTS.md",
    ".claude",
    ".mcp.json",
    ".codex",
    ".git",
];

const REASON_MAX: usize = 600;
const MESSAGE_MAX: usize = 20_000;
const TICK: Duration = Duration::from_secs(1);
/// A tidy-up answers in one turn; the second is room for a model that thinks aloud first.
const TIDY_TURNS: u32 = 2;

/// Starts a wake's agent inside its sandbox.
pub trait Launcher: Send + Sync {
    /// Starts the agent of `wake` with `invocation`; the sandbox mounts the wake's folders.
    fn launch(&self, wake: &Prepared, invocation: &Invocation) -> Result<Agent>;

    /// Whether a wake could start now.
    fn has_room(&self) -> bool {
        true
    }

    /// Takes a sandbox for a wake on `case`; blocks until one is free and no other holds the
    /// case's files.
    fn seat(&self, _case: i64) -> Result<Box<dyn Seat>> {
        Ok(Box::new(AsIs))
    }

    /// Refuses to run wakes on a sandbox the host is not built for.
    fn check(&self) -> Result<()> {
        Ok(())
    }

    /// Removes what is left of the sandbox of `wake` once its agent has ended.
    fn ended(&self, _wake: &Prepared) {}

    /// Starts the agent of the owner's attached session `wake` with a terminal and leaves it
    /// running; returns the command, run on the host, that joins it.
    fn start_attached(&self, _wake: &Prepared, _invocation: &Invocation) -> Result<Vec<String>> {
        bail!("this host's sandbox cannot attach")
    }

    /// Blocks until the attached agent of `wake` has ended, or its sandbox is gone.
    fn wait_attached(&self, _wake: &Prepared) {}
}

/// A sandbox taken for one wake, until this goes.
pub trait Seat: Send + Sync {
    /// Puts the wake's folders where the sandbox mounts them, and says where that is.
    fn fill(&self, wake: Prepared) -> Result<Prepared> {
        Ok(wake)
    }
}

/// Where no sandbox can be.
#[cfg(not(unix))]
pub struct NoSandbox;

#[cfg(not(unix))]
impl Launcher for NoSandbox {
    fn launch(&self, _wake: &Prepared, _invocation: &Invocation) -> Result<Agent> {
        bail!("wakes run on Linux only")
    }
}

struct AsIs;

impl Seat for AsIs {}

/// A wake's folders on the host, as its sandbox mounts them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    /// Row id; `w_<id>` outside.
    pub wake: i64,
    /// The case.
    pub case: i64,
    /// The bot.
    pub bot: String,
    /// `/wake`: the instructions, the MCP configuration, the sockets and the SSH files.
    pub dir: PathBuf,
    /// `/bot`: the bot's folder, exported from the commit the host follows.
    pub home: PathBuf,
    /// `/work`: the case's scratch folder.
    pub work: PathBuf,
    /// `/agent`: the agent CLI's own folder for the bot on this case.
    pub agent: PathBuf,
}

/// How the host stops an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// SIGINT: the agent ends its turn.
    Interrupt,
    /// SIGTERM: the agent ends now.
    Terminate,
    /// SIGKILL: the agent is gone, whatever it does.
    Kill,
}

/// How an agent's process ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Exit {
    /// Its exit code; none when a signal ended it.
    pub code: Option<i32>,
    /// The last of what it wrote to stderr.
    pub stderr: String,
}

/// A running agent: its stdout by line, its end, and how to stop it.
pub struct Agent {
    lines: mpsc::Receiver<String>,
    exit: oneshot::Receiver<Exit>,
    stop: Box<dyn Fn(Stop) + Send + Sync>,
}

impl Agent {
    /// An agent that is not a process of the host's: lines and the end come from its owner.
    pub fn new(
        lines: mpsc::Receiver<String>,
        exit: oneshot::Receiver<Exit>,
        stop: impl Fn(Stop) + Send + Sync + 'static,
    ) -> Self {
        Agent {
            lines,
            exit,
            stop: Box::new(stop),
        }
    }

    #[cfg(all(test, unix))]
    pub(crate) async fn line(&mut self) -> Option<String> {
        self.lines.recv().await
    }

    #[cfg(all(test, unix))]
    pub(crate) async fn exit(self) -> Exit {
        self.exit.await.unwrap()
    }

    #[cfg(all(test, unix))]
    pub(crate) fn stop(&self, how: Stop) {
        (self.stop)(how);
    }
}

/// What the runner needs of the host.
#[derive(Clone)]
pub struct Host {
    /// The server's state: the database, the bots repo, the clock.
    pub state: AppState,
    /// The host's folders.
    pub paths: HostPaths,
    /// What starts a wake's agent.
    pub launcher: Arc<dyn Launcher>,
    /// How long a minute of a bot's `wake_minutes` lasts; one minute, shorter in tests.
    pub minute: Duration,
}

impl Host {
    fn grace(&self) -> Duration {
        self.minute / 2
    }

    fn retrying_for(&self) -> Duration {
        self.minute * 2
    }
}

/// Starts the wakes the scheduler lets run, each in a task of its own, until `until` is done;
/// then it drops every wake it started, waits until each has let go, and returns.
pub async fn serve_wakes(host: Host, until: impl Future<Output = ()>) {
    let mut tick = tokio::time::interval(TICK);
    let mut running = tokio::task::JoinSet::new();
    tokio::pin!(until);
    loop {
        tokio::select! {
            () = &mut until => {
                running.shutdown().await;
                return;
            }
            _ = tick.tick() => {}
            Some(_) = running.join_next(), if !running.is_empty() => continue,
        }
        while host.launcher.has_room() {
            let repo = host.state.repo();
            let now = host.state.now();
            let token_at = governor::token_written(&host.paths.secrets_dir());
            let next = host
                .state
                .db
                .write(move |tx| {
                    governor::tend(tx, &repo, token_at, now)?;
                    wakes::start_next(tx, &repo, &|_| true, now)
                })
                .await;
            match next {
                Ok(Some(started)) => {
                    let host = host.clone();
                    running.spawn(async move {
                        let wake = started.wake;
                        if let Err(error) = run(&host, started).await {
                            eprintln!("codescope-bots: {}: {error:#}", wake_ref(wake));
                        }
                    });
                }
                Ok(None) => break,
                Err(error) => {
                    eprintln!("codescope-bots: starting a wake: {error:#}");
                    break;
                }
            }
        }
    }
}

/// Runs one started wake to its end and records how it ended.
pub async fn run(host: &Host, started: Started) -> Result<()> {
    let ended = match drive(host, &started).await {
        Ok(ended) => ended,
        Err(error) => Ended::failed(format!("{error:#}")),
    };
    let dir = host.paths.wake_dir(&wake_ref(started.wake));
    match std::fs::remove_dir_all(&dir) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            eprintln!("codescope-bots: removing {}: {error}", dir.display());
        }
        _ => {}
    }
    let now = host.state.now();
    let (wake, case, bot) = (started.wake, started.case, started.bot.clone());
    host.state
        .db
        .write(move |tx| record_end(tx, wake, case, &bot, &ended, now))
        .await?;
    host.state.read_plan_now();
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
struct Ended {
    outcome: Outcome,
    message: Option<String>,
    refused: Option<String>,
    forget_session: bool,
    /// The plan stopped it: the wake waits for the governor, if the plan governs its backend.
    plan: Option<Stopped>,
    /// What the CLI says the wake cost, in US dollars, and how many turns it took.
    spent: (Option<f64>, Option<u64>),
    /// What a tidy-up came to, and the newest memory commit of what it was shown.
    tidied: Option<(Tidied, Option<String>)>,
}

impl Ended {
    fn new(outcome: Outcome) -> Self {
        Ended {
            outcome,
            message: None,
            refused: None,
            forget_session: false,
            plan: None,
            spent: (None, None),
            tidied: None,
        }
    }

    fn failed(why: String) -> Self {
        Ended::new(Outcome::Failed(clip(&why, REASON_MAX)))
    }

    fn stopped(why: String, plan: Stopped) -> Self {
        Ended {
            plan: Some(plan),
            ..Ended::failed(why)
        }
    }

    fn screened(mut self, leaked: bool) -> Self {
        let Some(text) = self.message.take() else {
            return self;
        };
        let checked = if leaked {
            Err("The last message holds a secret of the host's".to_string())
        } else {
            written::message(&text, "The last message", MESSAGE_MAX)
        };
        match checked {
            Ok(()) => self.message = Some(text),
            Err(why) => self.refused = Some(clip(&why, REASON_MAX)),
        }
        self
    }
}

/// A wake made ready to run: its folders, its doors, and how its agent starts.
struct Ready {
    repo: Arc<Repo>,
    bot: Bot,
    session: Session,
    prepared: Prepared,
    invocation: Invocation,
    door: Arc<door::Wake>,
    on_key: bool,
    /// The commit a tidy-up was shown.
    shown: Option<String>,
    /// The door, the egress and the gateway, open while this lives, then the sandbox.
    _open: Vec<Box<dyn Send>>,
}

async fn drive(host: &Host, started: &Started) -> Result<Ended> {
    let ready = ready(host, started, false).await?;
    let agent = host.launcher.launch(&ready.prepared, &ready.invocation)?;
    let budget = host.minute * ready.bot.config.budgets.wake_minutes;
    let (session, prepared) = (&ready.session, &ready.prepared);
    let how = Watching { tidy: started.tidy, on_plan: !ready.on_key };
    let mut ended = watch(host, agent, &ready.door, budget, session, prepared, how).await;
    if ready.on_key {
        ended.plan = None;
    }
    if ready.door.policy.is_working_out() {
        // It talks to no one; what it says last is for no timeline.
        ended.message = None;
    }
    if let Some(shown) = &ready.shown {
        ended = tidy_up(host, &ready.repo, &ready.bot, shown, ended).await?;
    }
    let (launcher, gone) = (host.launcher.clone(), ready.prepared.clone());
    tokio::task::spawn_blocking(move || launcher.ended(&gone)).await?;
    Ok(ended)
}

/// Prepares `started`'s folders, opens its doors and builds its invocation; for `attach`, the
/// invocation of an interactive session.
async fn ready(host: &Host, started: &Started, attach: bool) -> Result<Ready> {
    let repo = host.state.repo();
    let Some(bot) = repo.bots.get(&started.bot).cloned() else {
        bail!("{} is no longer in the bots repo", started.bot);
    };
    let Some(backend) = governor::backend_of(&bot, started.on_fallback) else {
        bail!("{} has no fallback backend in its bot.json", bot.id);
    };
    if backend != BACKEND && backend != claude::API_BACKEND {
        bail!(
            "the {backend:?} backend cannot run wakes yet; only {BACKEND:?} and {:?} can",
            claude::API_BACKEND
        );
    }
    let on_key = !governor::governs(&repo, backend);
    let effort = claude::checked_effort(bot.config.backend.effort.as_deref())?;
    let secrets = read_secrets(&host.paths.secrets_dir())?;
    let (secret, what) = if on_key {
        (claude::API_KEY_SECRET, "an Anthropic API key")
    } else {
        (claude::TOKEN_SECRET, "the Claude token `claude setup-token` prints")
    };
    let Some(token) = secrets
        .iter()
        .find(|(name, _)| name == secret)
        .map(|(_, value)| value.trim().to_string())
    else {
        bail!(
            "the host has no secret {secret}: put {what} in {}",
            host.paths.secrets_dir().join(secret).display()
        );
    };
    let (wake, case) = (started.wake, started.case);
    if attach && !host.launcher.has_room() {
        bail!("every sandbox is busy; try again when a wake has ended");
    }
    // Before the folders are read: an earlier wake's sandbox may still hold them.
    let launcher = host.launcher.clone();
    let seat = tokio::task::spawn_blocking(move || launcher.seat(case)).await??;
    let events = started.events.clone();
    let bot_id = bot.id.clone();
    let (facts, known, working) = host
        .state
        .db
        .read(move |conn| {
            let facts = instructions::facts(conn, wake, case, &events)?;
            Ok((facts, session_of(conn, case, &bot_id)?, working::of_case(conn, case)?))
        })
        .await?;
    let works_out = working.is_some();
    if attach && works_out {
        bail!("the host works a connection out on {}, which is no session to join", case_ref(case));
    }
    // A tidy-up starts afresh each night: it reads memory, not the case's talk.
    let session = match known {
        Some(id) if !started.tidy => Session::Resume(id),
        _ => Session::New(claude::new_session()?),
    };
    let nonce = instructions::nonce()?;
    let line = match started.tidy {
        true => nightly::wake_line(wake, case, &nonce),
        false if works_out => working::wake_line(wake, case, &nonce),
        false => instructions::wake_line(wake, &nonce, &facts),
    };
    let (paths, of_bot) = (host.paths.clone(), bot.clone());
    let of_repo = repo.clone();
    let tidy = started.tidy;
    // The commit a tidy-up is shown, so the host knows what it read.
    let shown = match tidy {
        true => Some(Git::new(&repo.root).head()?),
        false => None,
    };
    let of_shown = shown.clone();
    let (prepared, seat) = tokio::task::spawn_blocking(move || {
        let wake = match working {
            Some(working) => prepare_working(&paths, &working, &facts, wake, &nonce)?,
            None => {
                let shown = of_shown.as_deref();
                prepare(&paths, &of_repo, &facts, &of_bot, wake, &nonce, shown)?
            }
        };
        if attach {
            answer_first_run(&wake.agent)?;
        }
        anyhow::Ok((seat.fill(wake)?, seat))
    })
    .await??;
    let wake_token = match on_key {
        true => Some(instructions::nonce()? + &instructions::nonce()?),
        false => None,
    };
    let mut values: Vec<String> = secrets.into_iter().map(|(_, value)| value).collect();
    values.extend(wake_token.clone());
    let policy = match works_out {
        true => Policy::works_out(&values),
        false => Policy::new(&bot, &repo, &values),
    };
    let door_wake = door::Wake::new(wake, case, bot.id.clone(), policy);
    let door_wake = Arc::new(door_wake.with_files(prepared.dir.join(files::FOLDER)));
    let door = open_door(host, &prepared, door_wake.clone())?;
    // It reads the web through the host, so its sandbox reaches no more than the model.
    let no_reach = crate::config::BotReach::default();
    let reach = if works_out { &no_reach } else { &bot.config.reach };
    let allowed = egress::Allowed::for_bot(reach);
    let egress = open_egress(host, &prepared, allowed)?;
    let gateway = match &wake_token {
        Some(wake_token) => Some(open_gateway(&prepared, wake_token, &token)?),
        None => None,
    };
    let credential = match &wake_token {
        Some(wake_token) => claude::Credential::Gateway(wake_token),
        None => claude::Credential::Subscription(&token),
    };
    let turns = match tidy {
        true => TIDY_TURNS,
        false if works_out => working::TURNS,
        false => bot.config.budgets.turns,
    };
    let mut invocation = claude::invocation(&session, turns, effort, &line, credential);
    if tidy {
        invocation = claude::without_tools(invocation);
    }
    if works_out {
        invocation = claude::searching(invocation);
    }
    if attach {
        invocation = claude::interactive(invocation);
    }
    let mut open: Vec<Box<dyn Send>> = vec![Box::new(door), Box::new(egress)];
    open.extend(gateway.map(|gateway| Box::new(gateway) as Box<dyn Send>));
    open.push(Box::new(NoMoreFiles(door_wake.files.clone())));
    // Last, as it clears the folders the others have their sockets in.
    open.push(Box::new(seat));
    Ok(Ready {
        repo,
        bot,
        session,
        prepared,
        invocation,
        door: door_wake,
        on_key,
        shown,
        _open: open,
    })
}

/// Closes a wake's files when the wake is over: a mail still being read then must not end up in
/// the folder of the sandbox's next wake.
struct NoMoreFiles(Arc<files::Files>);

impl Drop for NoMoreFiles {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// How long the owner's attached session lasts without a message, and at most, in the host's
/// minutes (README §5.8).
pub const ATTACH_IDLE_MINUTES: u32 = 30;
pub const ATTACH_MOST_MINUTES: u32 = 4 * 60;

/// Runs the owner's attached session `started`: sends `joined` the command that joins it, or why
/// it cannot start, and ends it when its agent ends, when `gone` says why (the owner's `attach`
/// went away, or the host stops), after [`ATTACH_IDLE_MINUTES`] without a message, or after
/// [`ATTACH_MOST_MINUTES`].
pub async fn attach(
    host: &Host,
    started: Started,
    joined: tokio::sync::oneshot::Sender<Result<Vec<String>, String>>,
    gone: impl std::future::Future<Output = &'static str>,
) -> Result<()> {
    let why = match attached(host, &started, joined, gone).await {
        Ok(why) => why.to_string(),
        Err(error) => clip(&format!("it failed: {error:#}"), REASON_MAX),
    };
    let dir = host.paths.wake_dir(&wake_ref(started.wake));
    match std::fs::remove_dir_all(&dir) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            eprintln!("codescope-bots: removing {}: {error}", dir.display());
        }
        _ => {}
    }
    let (wake, now) = (started.wake, host.state.now());
    host.state
        .db
        .write(move |tx| wakes::end_attach(tx, wake, &why, now))
        .await
}

async fn attached(
    host: &Host,
    started: &Started,
    joined: tokio::sync::oneshot::Sender<Result<Vec<String>, String>>,
    gone: impl std::future::Future<Output = &'static str>,
) -> Result<&'static str> {
    let ready = match ready(host, started, true).await {
        Ok(ready) => ready,
        Err(error) => {
            let _ = joined.send(Err(format!("{error:#}")));
            return Err(error);
        }
    };
    let (launcher, prepared) = (host.launcher.clone(), ready.prepared.clone());
    let invocation = ready.invocation.clone();
    let started = tokio::task::spawn_blocking(move || {
        launcher.start_attached(&prepared, &invocation)
    })
    .await?;
    let why = match started {
        Ok(join) => {
            let _ = joined.send(Ok(join));
            stay_attached(host, &ready.prepared, gone).await
        }
        Err(error) => {
            let _ = joined.send(Err(format!("{error:#}")));
            Err(error)
        }
    };
    if let Session::New(id) = &ready.session
        && holds_transcript(&ready.prepared.agent, id)
    {
        keep_session(host, &ready.prepared, id).await;
    }
    let (launcher, gone) = (host.launcher.clone(), ready.prepared.clone());
    tokio::task::spawn_blocking(move || launcher.ended(&gone)).await?;
    why
}

async fn stay_attached(
    host: &Host,
    prepared: &Prepared,
    gone: impl std::future::Future<Output = &'static str>,
) -> Result<&'static str> {
    let (launcher, waits) = (host.launcher.clone(), prepared.clone());
    let mut ended = tokio::task::spawn_blocking(move || launcher.wait_attached(&waits));
    tokio::pin!(gone);
    let idle = host.minute * ATTACH_IDLE_MINUTES;
    let most = host.minute * ATTACH_MOST_MINUTES;
    let since = tokio::time::Instant::now();
    let (mut active, mut seen) = (since, last_change(&prepared.agent));
    let check = host.minute.min(idle);
    Ok(loop {
        tokio::select! {
            _ = &mut ended => break "the session ended",
            why = &mut gone => break why,
            _ = tokio::time::sleep(check) => {
                let changed = last_change(&prepared.agent);
                if changed != seen {
                    (active, seen) = (tokio::time::Instant::now(), changed);
                }
                if since.elapsed() >= most {
                    break "it reached its four hours";
                }
                if active.elapsed() >= idle {
                    break "thirty minutes passed without a message";
                }
            }
        }
    })
}

/// When a file under `dir` last changed: the agent writes its transcript there on every message.
fn last_change(dir: &Path) -> Option<std::time::SystemTime> {
    let mut newest = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let Ok(kind) = entry.file_type() else { continue };
        let changed = match kind.is_dir() {
            true => last_change(&entry.path()),
            false => entry.metadata().and_then(|meta| meta.modified()).ok(),
        };
        newest = newest.max(changed);
    }
    newest
}

/// Whether the agent wrote a transcript for session `id` under `dir`.
fn holds_transcript(dir: &Path, id: &str) -> bool {
    let name = format!("{id}.jsonl");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        // Not through a link: the agent made what is here.
        match entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            true => holds_transcript(&entry.path(), id),
            false => entry.file_name().to_string_lossy() == name,
        }
    })
}

/// Holds the plan in a finished tidy-up's last message to the limits and commits it; the
/// message itself goes on no timeline.
async fn tidy_up(
    host: &Host,
    repo: &Repo,
    bot: &Bot,
    shown: &str,
    mut ended: Ended,
) -> Result<Ended> {
    if ended.outcome != Outcome::Done {
        return Ok(ended);
    }
    let text = ended.message.take().unwrap_or_default();
    let git = Git::new(&repo.root);
    let (id, name, now) = (bot.id.clone(), bot.config.name.clone(), host.state.now());
    let shown = shown.to_string();
    let tidied = tokio::task::spawn_blocking(move || -> Result<(Tidied, Option<String>)> {
        let tidied = match nightly::plan_of(&text) {
            Ok(plan) => tidy::apply(&git, &id, &name, &plan, now)?,
            Err(why) => Tidied::Refused(why),
        };
        Ok((tidied, nightly::newest_at(&git, &shown, &id)?))
    })
    .await??;
    ended.tidied = Some(tidied);
    Ok(ended)
}

#[cfg(unix)]
fn open_door(host: &Host, prepared: &Prepared, wake: Arc<door::Wake>) -> Result<door::Door> {
    door::open(&prepared.dir.join("host.sock"), host.state.clone(), wake)
}

#[cfg(unix)]
fn open_egress(
    host: &Host,
    prepared: &Prepared,
    allowed: egress::Allowed,
) -> Result<egress::Egress> {
    let path = prepared.dir.join(egress::SOCKET_NAME);
    egress::open(&path, allowed, host.state.clone(), prepared.wake)
}

#[cfg(unix)]
fn open_gateway(
    prepared: &Prepared,
    wake_token: &str,
    key: &str,
) -> Result<crate::gateway::Gateway> {
    use crate::gateway::{Keys, SOCKET_NAME, UPSTREAM, open};
    let keys = Keys {
        token: wake_token.to_string(),
        key: key.to_string(),
        upstream: UPSTREAM.to_string(),
    };
    open(&prepared.dir.join(SOCKET_NAME), keys)
}

#[cfg(not(unix))]
fn open_gateway(_prepared: &Prepared, _wake_token: &str, _key: &str) -> Result<NoDoor> {
    bail!("a wake's API gateway is a Unix socket, so wakes run on Linux only")
}

#[cfg(not(unix))]
struct NoDoor;

#[cfg(not(unix))]
fn open_door(_host: &Host, _prepared: &Prepared, _wake: Arc<door::Wake>) -> Result<NoDoor> {
    bail!("a wake's door is a Unix socket, so wakes run on Linux only")
}

#[cfg(not(unix))]
fn open_egress(_host: &Host, _prepared: &Prepared, _allowed: egress::Allowed) -> Result<NoDoor> {
    bail!("a wake's egress is a Unix socket, so wakes run on Linux only")
}

/// The host's secrets by name, from `dir`; no folder is no secrets.
pub(crate) fn read_secrets(dir: &Path) -> Result<Vec<(String, String)>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        // No folder, or a file where it would be, is no skills; it fails no wake.
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(vec![]);
        }
        Err(error) => return Err(error).with_context(|| format!("reading {}", dir.display())),
    };
    let mut secrets = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let value = std::fs::read_to_string(entry.path())
            .with_context(|| format!("reading {}", entry.path().display()))?;
        let value = value.trim();
        if !value.is_empty() {
            secrets.push((
                entry.file_name().to_string_lossy().into_owned(),
                value.to_string(),
            ));
        }
    }
    secrets.sort();
    Ok(secrets)
}

fn session_of(conn: &Connection, case: i64, bot: &str) -> Result<Option<String>> {
    let id: Option<String> = conn
        .query_row(
            "SELECT session_id FROM sessions WHERE case_id = ?1 AND bot = ?2 AND backend = ?3",
            params![case, bot, BACKEND],
            |row| row.get(0),
        )
        .optional()?;
    Ok(id.filter(|id| claude::is_session_id(id)))
}

fn prepare(
    paths: &HostPaths,
    repo: &Repo,
    facts: &Facts,
    bot: &Bot,
    wake: i64,
    nonce: &str,
    tidy: Option<&str>,
) -> Result<Prepared> {
    let dir = fresh_wake_dir(paths, wake)?;
    let git = Git::new(&repo.root);
    let head = git.head()?;
    let home = dir.join("bot");
    export_bot(&git, repo.commit.as_deref().unwrap_or(&head), &head, &bot.id, &home)?;
    check_tree(
        &home,
        "/bot",
        "until it is gone from the bot's folder in the bots repo",
    )?;
    let soul = read_if_there(&home.join("SOUL.md"))?;
    let interview = if soul.trim().is_empty() {
        crate::newborn::interview(repo, &bot.id)
    } else {
        String::new()
    };
    let memory = read_if_there(&home.join("MEMORY.md"))?;
    let skills = skills_of(&home.join("skills"))?;
    let reads: Vec<(String, String)> = bot
        .config
        .reach
        .reads
        .iter()
        .filter_map(|id| Some((id.clone(), repo.reads.get(id)?.display())))
        .collect();
    let look_ups: Vec<(String, String)> = bot
        .config
        .reach
        .reads
        .iter()
        .filter_map(|id| Some((id.clone(), crate::connection::told(repo.look_ups.get(id)?))))
        .collect();
    let actions: Vec<(String, String)> = bot
        .config
        .actions
        .iter()
        .filter_map(|id| Some((id.clone(), crate::connection::told(repo.actions.get(id)?))))
        .collect();
    let bots: Vec<(String, String)> = crate::talks::may_ask(repo, bot)
        .into_iter()
        .map(|other| {
            (other.id.clone(), format!("{}. {}", other.config.name, other.config.purpose))
        })
        .collect();
    let text = if let Some(shown) = tidy {
        nightly::instructions(&git, shown, &bot.id, &bot.config.name, nonce)?
    } else {
        instructions::compose(
            &instructions::Wake {
                wake,
                name: &bot.config.name,
                nonce,
                soul: &soul,
                interview: &interview,
                memory: &memory,
                watches: &bot.watches,
                reads: &reads,
                look_ups: &look_ups,
                reach: &bot.config.reach,
                skills: &skills,
                actions: &actions,
                bots: &bots,
                by_default: crate::chief::is(repo, &bot.id),
            },
            facts,
        )
    };
    std::fs::write(dir.join("instructions.md"), text)?;
    std::fs::write(dir.join("mcp.json"), claude::mcp_config(false))?;
    if !bot.config.reach.ssh.is_empty() {
        copy_ssh_files(paths, &dir.join("ssh"))?;
    }
    seated(paths, dir, home, wake, facts.case.id, &bot.id)
}

/// [`prepare`] for a wake that works `working` out: an empty home, no memory, no keys, and
/// instructions of its own. What it reads comes from outside, so nothing of the bot's is there.
fn prepare_working(
    paths: &HostPaths,
    working: &working::Working,
    facts: &Facts,
    wake: i64,
    nonce: &str,
) -> Result<Prepared> {
    let dir = fresh_wake_dir(paths, wake)?;
    let home = dir.join("bot");
    std::fs::create_dir(&home).with_context(|| format!("creating {}", home.display()))?;
    std::fs::write(dir.join("instructions.md"), working::instructions(working, facts, nonce))?;
    std::fs::write(dir.join("mcp.json"), claude::mcp_config(true))?;
    seated(paths, dir, home, wake, facts.case.id, &working.bot)
}

/// The empty folder of `wake`.
fn fresh_wake_dir(paths: &HostPaths, wake: i64) -> Result<PathBuf> {
    let dir = paths.wake_dir(&wake_ref(wake));
    match std::fs::remove_dir_all(&dir) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(error).with_context(|| format!("clearing {}", dir.display()));
        }
        _ => {}
    }
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir)
}

/// The folders of `wake`, with those its case keeps from one wake to the next.
fn seated(
    paths: &HostPaths,
    dir: PathBuf,
    home: PathBuf,
    wake: i64,
    case: i64,
    bot: &str,
) -> Result<Prepared> {
    let files = dir.join(files::FOLDER);
    std::fs::create_dir(&files).with_context(|| format!("creating {}", files.display()))?;
    let work = paths.work_dir(&case_ref(case));
    std::fs::create_dir_all(&work).with_context(|| format!("creating {}", work.display()))?;
    check_work(&work)?;
    let agent = paths.agent_dir(BACKEND, bot, &case_ref(case));
    std::fs::create_dir_all(&agent).with_context(|| format!("creating {}", agent.display()))?;
    check_agent(&agent)?;
    Ok(Prepared {
        wake,
        case,
        bot: bot.to_string(),
        dir,
        home,
        work,
        agent,
    })
}

/// The skills in a bot's exported `skills` folder, by name: each folder with a `SKILL.md`, and
/// what it says it is for.
fn skills_of(folder: &Path) -> Result<Vec<(String, String)>> {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        // No folder, or a file where it would be, is no skills; it fails no wake.
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(vec![]);
        }
        Err(error) => return Err(error).with_context(|| format!("reading {}", folder.display())),
    };
    let mut skills = Vec::new();
    for entry in entries {
        let entry = entry?;
        let file = entry.path().join("SKILL.md");
        if !entry.file_type()?.is_dir() || !file.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        skills.push((name, instructions::skill_description(&read_if_there(&file)?)));
    }
    skills.sort();
    Ok(skills)
}

fn export_bot(git: &Git, served: &str, head: &str, bot: &str, home: &Path) -> Result<()> {
    let folder = format!("bots/{bot}/");
    git.export(served, folder.trim_end_matches('/'), home)?;
    if served == head {
        return Ok(());
    }
    for path in git.differ(served, head)? {
        let Some(inside) = path.strip_prefix(&folder).filter(|_| sync::is_memory(&path)) else {
            continue;
        };
        let file = home.join(inside);
        match git.read(head, &path)? {
            Some(text) => {
                if let Some(parent) = file.parent() {
                    std::fs::create_dir_all(parent)
                        .with_context(|| format!("creating {}", parent.display()))?;
                }
                std::fs::write(&file, text).with_context(|| format!("writing {}", file.display()))?;
            }
            None => match std::fs::remove_file(&file) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(error).with_context(|| format!("removing {}", file.display()));
                }
                _ => {}
            },
        }
    }
    Ok(())
}

fn copy_ssh_files(paths: &HostPaths, into: &Path) -> Result<()> {
    std::fs::create_dir(into).with_context(|| format!("creating {}", into.display()))?;
    for (from, name) in [
        (paths.reader_key_file(), "key"),
        (paths.known_hosts_file(), "known_hosts"),
    ] {
        let bytes = std::fs::read(&from).with_context(|| {
            format!(
                "reading {}, which a bot whose reach names servers needs",
                from.display()
            )
        })?;
        owner_only_file(&into.join(name), &bytes)?;
    }
    Ok(())
}

#[cfg(unix)]
fn owner_only_file(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut file| file.write_all(bytes))
        .with_context(|| format!("writing {}", path.display()))
}

#[cfg(not(unix))]
fn owner_only_file(path: &Path, bytes: &[u8]) -> Result<()> {
    std::fs::write(path, bytes).with_context(|| format!("writing {}", path.display()))
}

fn read_if_there(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

/// Refuses a `/work` that holds, at any depth, a name of [`NOT_IN_WORK`], in any case.
pub fn check_work(work: &Path) -> Result<()> {
    check_tree(work, "/work", "on this case until it is gone")
}

fn check_tree(root: &Path, shown_as: &str, until: &str) -> Result<()> {
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in
            std::fs::read_dir(&folder).with_context(|| format!("reading {}", folder.display()))?
        {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if NOT_IN_WORK.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
                let inside = entry.path();
                let shown = inside.strip_prefix(root).unwrap_or(&inside);
                bail!(
                    "{shown_as}/{} is there, which an agent would load or git would run; the \
                     host starts no wake {until}",
                    shown.display()
                );
            }
            if entry.file_type()?.is_dir() {
                folders.push(entry.path());
            }
        }
    }
    Ok(())
}

/// Writes the bot's agent `settings.json` when it is missing, and refuses a folder whose
/// settings changed or that holds what Claude Code would load by itself; a link counts as there.
pub fn check_agent(agent: &Path) -> Result<()> {
    let settings = agent.join("settings.json");
    let as_written = match kind_of(&settings)? {
        None => {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&settings)
                .with_context(|| format!("creating {}", settings.display()))?;
            std::io::Write::write_all(&mut file, claude::SETTINGS.as_bytes())?;
            true
        }
        Some(kind) if kind.is_file() => std::fs::read_to_string(&settings)? == claude::SETTINGS,
        Some(_) => false,
    };
    if !as_written {
        bail!(
            "{} is not what the host wrote; the host starts no wake of this bot until it is",
            settings.display()
        );
    }
    for name in claude::LOADED {
        let path = agent.join(name);
        let Some(kind) = kind_of(&path)? else {
            continue;
        };
        if name == "plugins" && kind.is_dir() && holds_only_plugins_own(&path)? {
            continue;
        }
        bail!(
            "{} is there, which Claude Code would load by itself; the host starts no wake of \
             this bot until it is gone",
            path.display()
        );
    }
    Ok(())
}

/// Answers the CLI's first-run questions in the agent's folder, for a session the owner sees.
fn answer_first_run(agent: &Path) -> Result<()> {
    let file = agent.join(".claude.json");
    let left = match kind_of(&file)? {
        Some(kind) if kind.is_file() => Some(std::fs::read_to_string(&file)?),
        Some(_) => bail!("{} is not a file", file.display()),
        None => None,
    };
    std::fs::write(&file, claude::past_first_run(left.as_deref()))
        .with_context(|| format!("writing {}", file.display()))
}

fn kind_of(path: &Path) -> Result<Option<std::fs::FileType>> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta.file_type())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

fn holds_only_plugins_own(plugins: &Path) -> Result<bool> {
    for entry in
        std::fs::read_dir(plugins).with_context(|| format!("reading {}", plugins.display()))?
    {
        let entry = entry?;
        if entry.file_name() != claude::PLUGINS_OWN || !entry.file_type()?.is_dir() {
            return Ok(false);
        }
    }
    Ok(true)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Why {
    Asked,
    Overran,
    SignedOut,
    NoHostTools,
    KeptRetrying,
}

struct Stopping {
    why: Option<Why>,
    sent: Option<Stop>,
}

impl Stopping {
    fn harder(&mut self, stop: &(dyn Fn(Stop) + Send + Sync)) -> bool {
        let next = match self.sent {
            None => Stop::Interrupt,
            Some(Stop::Interrupt) => Stop::Terminate,
            Some(Stop::Terminate) => Stop::Kill,
            Some(Stop::Kill) => return false,
        };
        stop(next);
        self.sent = Some(next);
        true
    }
}

/// What kind of wake [`watch`] watches.
#[derive(Debug, Clone, Copy)]
struct Watching {
    /// A memory tidy-up: no host tools, no session kept.
    tidy: bool,
    /// On the subscription, so what the plan says of its windows is the plan's (an API key's
    /// limits are not).
    on_plan: bool,
}

async fn watch(
    host: &Host,
    mut agent: Agent,
    wake: &door::Wake,
    budget: Duration,
    session: &Session,
    prepared: &Prepared,
    how: Watching,
) -> Ended {
    let Watching { tidy, on_plan } = how;
    let deadline = tokio::time::sleep(budget);
    let grace = tokio::time::sleep(budget);
    tokio::pin!(deadline, grace);
    let mut stopping = Stopping {
        why: None,
        sent: None,
    };
    let mut ending: Option<Ending> = None;
    let mut retrying_since: Option<tokio::time::Instant> = None;
    loop {
        let calm = stopping.why.is_none();
        let pressing = stopping.sent.is_some();
        let why = tokio::select! {
            line = agent.lines.recv() => {
                let Some(line) = line else { break };
                let mut why = None;
                for said in claude::parse(&line) {
                    match said {
                        // A tidy-up has no host tools, and keeps no session for its case.
                        Said::Started { .. } if tidy => {}
                        Said::Started { session: id, host: connected } => {
                            if !connected {
                                why = Some(Why::NoHostTools);
                            } else if let Session::New(ours) = session
                                && id == *ours
                            {
                                keep_session(host, prepared, ours).await;
                            }
                        }
                        Said::Text(_) | Said::Call { .. } => retrying_since = None,
                        Said::Returned { id, text, failed } => {
                            keep_output(host, wake, id, &text, failed).await;
                        }
                        Said::Retrying { category } if category == "authentication_failed" => {
                            why = Some(Why::SignedOut);
                        }
                        Said::Retrying { .. } => {
                            let since =
                                *retrying_since.get_or_insert_with(tokio::time::Instant::now);
                            if since.elapsed() >= host.retrying_for() {
                                why = Some(Why::KeptRetrying);
                            }
                        }
                        Said::PlanSays { status, resets_at } if on_plan => {
                            plan_says(host, status, resets_at).await;
                        }
                        Said::PlanSays { .. } => {}
                        Said::Result(result) => ending = Some(result),
                    }
                }
                why
            }
            () = &mut deadline, if calm => Some(Why::Overran),
            () = wake.asked.notified(), if calm => Some(Why::Asked),
            () = &mut grace, if pressing => {
                if !stopping.harder(&*agent.stop) {
                    break;
                }
                grace.as_mut().reset(tokio::time::Instant::now() + host.grace());
                None
            }
        };
        if let Some(why) = why
            && stopping.why.is_none()
        {
            stopping.why = Some(why);
            stopping.harder(&*agent.stop);
            grace.as_mut().reset(tokio::time::Instant::now() + host.grace());
        }
    }
    let exit = loop {
        if let Ok(exit) = tokio::time::timeout(host.grace(), &mut agent.exit).await {
            break exit.unwrap_or_default();
        }
        if !stopping.harder(&*agent.stop) {
            break Exit::default();
        }
    };
    let policy = &wake.policy;
    let leaked = ending
        .as_ref()
        .is_some_and(|ending| policy.holds_secret(&json!(ending.text)));
    let ending = ending.map(|ending| Ending {
        text: policy.redact(&ending.text),
        ..ending
    });
    let exit = Exit {
        stderr: policy.redact(&exit.stderr),
        ..exit
    };
    let spent = ending.as_ref().map_or((None, None), |ending| (ending.cost, ending.turns));
    Ended {
        spent,
        ..decide(stopping.why, ending, &exit).screened(leaked)
    }
}

/// Keeps what a read of the wake returned, without the host's secrets, for its evidence. A
/// failure to keep it costs only that evidence, so the wake goes on.
async fn keep_output(host: &Host, wake: &door::Wake, call: String, text: &str, failed: bool) {
    let output = evidence::without_secret_shapes(&wake.policy.redact(text));
    let (id, now) = (wake.wake, host.state.now());
    let kept = host
        .state
        .db
        .write(move |tx| evidence::returned(tx, id, &call, &output, failed, now))
        .await;
    if let Err(error) = kept {
        eprintln!("codescope-bots: keeping a read's output of {}: {error:#}", wake_ref(id));
    }
}

async fn plan_says(host: &Host, status: String, resets_at: Option<Millis>) {
    let now = host.state.now();
    let heard = host
        .state
        .db
        .write(move |tx| crate::governor::heard(tx, &status, resets_at, now))
        .await;
    if let Err(error) = heard {
        eprintln!("codescope-bots: what the plan said: {error:#}");
    }
}

async fn keep_session(host: &Host, prepared: &Prepared, id: &str) {
    let (case, bot, id) = (prepared.case, prepared.bot.clone(), id.to_string());
    let now = host.state.now();
    let kept = host
        .state
        .db
        .write(move |tx| {
            tx.execute(
                "INSERT OR REPLACE INTO sessions (case_id, bot, backend, session_id, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![case, bot, BACKEND, id, now],
            )?;
            Ok(())
        })
        .await;
    if let Err(error) = kept {
        eprintln!(
            "codescope-bots: keeping the session of {}: {error:#}",
            wake_ref(prepared.wake)
        );
    }
}

fn decide(why: Option<Why>, ending: Option<Ending>, exit: &Exit) -> Ended {
    let failed = Ended::failed;
    match why {
        Some(Why::Asked) => return Ended::new(Outcome::Done),
        Some(Why::Overran) => return Ended::new(Outcome::Overran),
        Some(Why::SignedOut) => return Ended::stopped(signed_out(), Stopped::SignedOut),
        Some(Why::NoHostTools) => return failed("the host's tools did not connect".into()),
        Some(Why::KeptRetrying) => return failed("the API kept failing; the host stopped".into()),
        None => {}
    }
    let lost = |text: &str| text.contains("No conversation found");
    let Some(ending) = ending else {
        let code = exit.code.map_or("a signal".to_string(), |c| c.to_string());
        let mut ended = failed(format!(
            "the agent ended without a result, with {code}: {}",
            clip(&exit.stderr, 400)
        ));
        ended.forget_session = lost(&exit.stderr);
        return ended;
    };
    if ending.signed_out() {
        return Ended::stopped(signed_out(), Stopped::SignedOut);
    }
    if ending.hit_a_limit() {
        let why = format!("a plan limit: {}", clip(&ending.text, 300));
        return Ended::stopped(why, Stopped::Limit);
    }
    if ending.subtype == "error_max_turns" {
        return Ended::new(Outcome::Overran);
    }
    if ending.is_error || ending.subtype != "success" {
        let mut ended = failed(format!("{}: {}", ending.subtype, clip(&ending.text, 300)));
        ended.forget_session = lost(&ending.text) || lost(&exit.stderr);
        return ended;
    }
    // A last line of NO_REPLY is dropped, and only a message with nothing else stays quiet:
    // Phase 2's run saw a warning of phishing end on NO_REPLY and never reach the owner.
    let text = ending.text.trim();
    let text = match text.rsplit_once('\n') {
        Some((above, last)) if last.trim() == "NO_REPLY" => above.trim_end(),
        None if text == "NO_REPLY" => "",
        _ => text,
    };
    let mut ended = Ended::new(Outcome::Done);
    ended.message = (!text.is_empty()).then(|| text.to_string());
    ended
}

fn signed_out() -> String {
    format!(
        "Claude Code is signed out; put a new token from `claude setup-token` in the host's \
         secret {}",
        claude::TOKEN_SECRET
    )
}

fn record_end(
    conn: &Connection,
    wake: i64,
    case: i64,
    bot: &str,
    ended: &Ended,
    now: Millis,
) -> Result<()> {
    if ended.forget_session {
        conn.execute(
            "DELETE FROM sessions WHERE case_id = ?1 AND bot = ?2 AND backend = ?3",
            params![case, bot, BACKEND],
        )?;
    }
    // A wake that wrote to the owner with reply has said its piece: its last message, most
    // often the same words again, stays out of the case (Phase 2's run).
    let replied: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM timeline WHERE case_id = ?1 AND kind = 'message'
                        AND json_extract(data, '$.wake') = ?2)",
        params![case, wake_ref(wake)],
        |row| row.get(0),
    )?;
    // To a question of another bot's it is the answer, when the wake gave none.
    let answered = match &ended.message {
        Some(text) if ended.outcome == Outcome::Done => {
            crate::talks::last_words(conn, wake, case, text, now)?
        }
        _ => false,
    };
    // The bot that got the chat meanwhile is the one who speaks there.
    let moved = crate::cases::get(conn, case)?.is_some_and(|case| case.bot != bot);
    if let Some(text) = ended.message.as_ref().filter(|_| !replied && !answered && !moved) {
        cases::timeline(
            conn,
            case,
            "message",
            json!({ "from": bot, "channel": "codescope", "text": text,
                    "wake": wake_ref(wake), "last": true }),
            now,
        )?;
    }
    if let Some(why) = &ended.refused {
        store::log(
            conn,
            now,
            "wake.message_refused",
            json!({ "wake": wake_ref(wake), "case": case_ref(case), "bot": bot, "reason": why }),
        )?;
    }
    let outcome = match (ended.plan, &ended.outcome) {
        (Some(plan), Outcome::Failed(why)) => {
            governor::stopped(conn, plan, now)?;
            Outcome::Waits(why.clone())
        }
        _ => ended.outcome.clone(),
    };
    if let Some((tidied, newest)) = &ended.tidied {
        nightly::record(conn, wake, case, bot, tidied, newest.as_deref(), now)?;
    }
    let (cost, turns) = ended.spent;
    if cost.is_some() || turns.is_some() {
        conn.execute(
            "UPDATE wakes SET cost_usd = coalesce(cost_usd, 0) + coalesce(?2, 0),
                 turns = coalesce(turns, 0) + coalesce(?3, 0)
             WHERE id = ?1",
            params![wake, cost, turns.map(|t| i64::try_from(t).unwrap_or(i64::MAX))],
        )?;
    }
    wakes::finish(conn, wake, &outcome, now)
}

#[cfg(all(test, unix))]
mod tests;

#[cfg(test)]
mod skills_tests {
    use super::skills_of;

    #[test]
    fn skills_are_folders_with_a_skill_md_and_a_file_named_skills_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("skills");
        assert!(skills_of(&folder).unwrap().is_empty());
        std::fs::write(&folder, "not a folder").unwrap();
        assert!(skills_of(&folder).unwrap().is_empty());
        std::fs::remove_file(&folder).unwrap();
        let skills = [("b-disk", "# Check the disk"), ("a-api", "---\ndescription: x\n---")];
        for (name, text) in skills {
            std::fs::create_dir_all(folder.join(name)).unwrap();
            std::fs::write(folder.join(name).join("SKILL.md"), text).unwrap();
        }
        std::fs::create_dir_all(folder.join("notes")).unwrap();
        std::fs::write(folder.join("stray.md"), "x").unwrap();
        let names = skills_of(&folder).unwrap();
        assert_eq!(
            names,
            [("a-api".to_string(), "x".to_string()), ("b-disk".into(), "Check the disk".into())]
        );
    }
}
