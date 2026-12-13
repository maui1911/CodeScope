//! Watches with a schedule (`docs/bots/README.md` §5.2). Every few seconds the host asks which
//! schedules came due. The latest occurrence since the last one it handled runs once if it is
//! within the watch's grace (12 hours by default); an older one is missed and logged, never
//! run late. A schedule the host sees for the first time starts from now, and a paused or
//! removed watch forgets where it was, so pausing never saves a run for later. Before a due
//! schedule wakes its bot, its precheck runs, outside the database: an HTTP GET, a TCP connect
//! or a command from the bots repo. Only the result the watch `expect`s wakes the bot; any
//! other costs no tokens. A precheck that cannot run at all wakes the bot and says so, as a
//! broken check must not keep a look from happening.

use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use crate::api::AppState;
use crate::config::{Expect, Precheck, Repo, Watch};
use crate::cron::When;
use crate::git::Git;
use crate::router::{self, Delivery, DueEvent};
use crate::store;
use crate::time::{self, HOUR, Millis};

/// How long after an occurrence it still runs, unless the schedule says otherwise.
pub const GRACE: Millis = 12 * HOUR;
/// How often the host looks for schedules that came due.
pub const TICK: Duration = Duration::from_secs(15);
/// How long a precheck may take.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a precheck command may run.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
/// How much of a precheck's output the bot gets.
const OUTPUT_MAX: usize = 2000;

/// A schedule that came due.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Due {
    /// The bot.
    pub bot: String,
    /// Its watch.
    pub watch: String,
    /// The occurrence.
    pub at: Millis,
    /// The watch as it read when the schedule came due; a precheck's result settles it only
    /// while the watch still reads so.
    pub reads: String,
}

/// What a precheck found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    /// The watch has no precheck.
    None,
    /// The probe succeeded, as this says.
    Ok(String),
    /// The probe failed, as this says.
    Fail(String),
    /// The probe could not run.
    Broken(String),
}

impl Probe {
    /// Whether this result wakes a watch that expects `expect`.
    pub fn wakes(&self, expect: Option<Expect>) -> bool {
        matches!(
            (self, expect),
            (Probe::None | Probe::Broken(_), _)
                | (Probe::Ok(_), Some(Expect::Ok))
                | (Probe::Fail(_), Some(Expect::Fail))
        )
    }

    fn sentence(&self) -> String {
        match self {
            Probe::None => "It has no precheck.".into(),
            Probe::Ok(what) => format!("Its precheck succeeded: {what}."),
            Probe::Fail(what) => format!("Its precheck failed: {what}."),
            Probe::Broken(why) => {
                format!("Its precheck could not run ({why}), so the host woke you to look anyway.")
            }
        }
    }

    fn data(&self) -> Value {
        match self {
            Probe::None => Value::Null,
            Probe::Ok(what) => json!({ "result": "ok", "said": what }),
            Probe::Fail(what) => json!({ "result": "fail", "said": what }),
            Probe::Broken(why) => json!({ "result": "broken", "said": why }),
        }
    }
}

/// What became of a due schedule.
#[derive(Debug, Clone, PartialEq)]
pub enum Fired {
    /// The bot was woken, or its case took the event.
    Woke(Delivery),
    /// The precheck said nothing is wrong.
    Skipped,
    /// The watch changed or went while the precheck ran, or the occurrence came before.
    Gone,
}

fn scheduled(repo: &Repo) -> impl Iterator<Item = (&str, &Watch, When, Millis)> {
    repo.bots.iter().flat_map(|(bot, config)| {
        config.watches.iter().filter(|w| !w.paused).filter_map(move |watch| {
            let schedule = watch.schedule.as_ref()?;
            let when = When::parse(&schedule.cron, &schedule.tz).ok()?;
            let grace = schedule.grace.as_deref().and_then(time::parse_duration).unwrap_or(GRACE);
            Some((bot.as_str(), watch, when, grace))
        })
    })
}

fn last_due(conn: &Connection, bot: &str, watch: &str) -> Result<Option<Millis>> {
    Ok(conn
        .query_row(
            "SELECT last_due FROM schedules WHERE bot = ?1 AND watch = ?2",
            params![bot, watch],
            |row| row.get(0),
        )
        .optional()?)
}

pub(crate) fn mark(
    conn: &Connection,
    bot: &str,
    watch: &str,
    due: Millis,
    next: Option<Millis>,
    outcome: Option<&str>,
    now: Millis,
) -> Result<()> {
    conn.execute(
        "INSERT INTO schedules (bot, watch, last_due, next_due, last_outcome, last_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (bot, watch) DO UPDATE SET last_due = ?3, next_due = ?4,
             last_outcome = coalesce(?5, last_outcome),
             last_at = CASE WHEN ?5 IS NULL THEN last_at ELSE ?6 END",
        params![bot, watch, due, next, outcome, now],
    )?;
    Ok(())
}

/// The schedules of `repo` that came due by `now`, after marking those it missed and starting
/// those it sees for the first time; forgets the paused and removed ones.
pub fn due(conn: &Connection, repo: &Repo, now: Millis) -> Result<Vec<Due>> {
    let mut known = Vec::new();
    let mut due = Vec::new();
    for (bot, watch, when, grace) in scheduled(repo) {
        known.push((bot.to_string(), watch.id.clone()));
        if let Some(at) = come_due(conn, bot, &watch.id, &when, grace, now)? {
            due.push(Due {
                bot: bot.to_string(),
                watch: watch.id.clone(),
                at,
                reads: serde_json::to_string(watch)?,
            });
        }
    }
    // The host's own schedules, such as the nightly tidy-up (`~tidy`), are no watch's.
    let mut rows = conn.prepare("SELECT bot, watch FROM schedules WHERE watch NOT LIKE '~%'")?;
    let stored: Vec<(String, String)> = rows
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for row in stored.into_iter().filter(|row| !known.contains(row)) {
        conn.execute(
            "DELETE FROM schedules WHERE bot = ?1 AND watch = ?2",
            params![row.0, row.1],
        )?;
    }
    Ok(due)
}

/// The occurrence of schedule `key` of `bot` that is due by `now`, if one is: a schedule seen
/// for the first time starts from now, and one past its `grace` is marked missed and logged.
pub(crate) fn come_due(
    conn: &Connection,
    bot: &str,
    key: &str,
    when: &When,
    grace: Millis,
    now: Millis,
) -> Result<Option<Millis>> {
    let next = when.next_after(now);
    let Some(last) = last_due(conn, bot, key)? else {
        mark(conn, bot, key, now, next, None, now)?;
        return Ok(None);
    };
    match when.last_by(last + 1, now) {
        None => mark(conn, bot, key, last, next, None, now)?,
        Some(at) if now - at > grace => {
            mark(conn, bot, key, at, next, Some("missed"), now)?;
            store::log(
                conn,
                now,
                "schedule.missed",
                json!({ "bot": bot, "watch": key, "due": at, "grace": grace }),
            )?;
        }
        Some(at) => return Ok(Some(at)),
    }
    Ok(None)
}

/// Settles `due` with what its precheck found: wakes the bot through the watch, or skips.
pub fn fired(
    conn: &Connection,
    repo: &Repo,
    due: &Due,
    probe: &Probe,
    now: Millis,
) -> Result<Fired> {
    let found = scheduled(repo).find(|(bot, watch, ..)| *bot == due.bot && watch.id == due.watch);
    let Some((bot, watch, when, _)) = found else {
        return Ok(Fired::Gone);
    };
    if serde_json::to_string(watch)? != due.reads {
        return Ok(Fired::Gone);
    }
    if last_due(conn, bot, &watch.id)?.is_none_or(|last| last >= due.at) {
        return Ok(Fired::Gone);
    }
    let expect = watch.precheck.as_ref().map(|p| match p {
        Precheck::Http { expect, .. }
        | Precheck::Tcp { expect, .. }
        | Precheck::Command { expect, .. } => *expect,
    });
    let next = when.next_after(now);
    let data = json!({ "bot": bot, "watch": watch.id, "due": due.at, "precheck": probe.data() });
    if !probe.wakes(expect) {
        mark(conn, bot, &watch.id, due.at, next, Some("skipped"), now)?;
        store::log(conn, now, "schedule.skipped", data)?;
        return Ok(Fired::Skipped);
    }
    mark(conn, bot, &watch.id, due.at, next, Some("woke"), now)?;
    let event = DueEvent {
        bot,
        watch,
        due: due.at,
        body: probe.sentence(),
        data: data.clone(),
    };
    let Some(delivery) = router::route_schedule(conn, repo, &event, now)? else {
        return Ok(Fired::Gone);
    };
    let mut data = data;
    data["case"] = json!(delivery.case);
    store::log(conn, now, "schedule.fired", data)?;
    Ok(Fired::Woke(delivery))
}

fn clip(text: &str) -> String {
    let text = text.trim();
    if text.len() <= OUTPUT_MAX {
        return text.to_string();
    }
    let mut end = OUTPUT_MAX;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// Runs `precheck`. A command is taken from the bots repo at `commit` of `git`'s clone.
pub async fn probe(
    precheck: &Precheck,
    client: &reqwest::Client,
    git: &Git,
    commit: Option<&str>,
) -> Probe {
    match precheck {
        Precheck::Http { url, .. } => match client.get(url).send().await {
            Ok(answer) if answer.status().is_success() => {
                Probe::Ok(format!("{url} answers {}", answer.status()))
            }
            Ok(answer) => Probe::Fail(format!("{url} answers {}", answer.status())),
            Err(error) => Probe::Fail(format!("{url}: {}", error.without_url())),
        },
        Precheck::Tcp { address, .. } => {
            let connect = tokio::net::TcpStream::connect(address.as_str());
            match tokio::time::timeout(PROBE_TIMEOUT, connect).await {
                Ok(Ok(_)) => Probe::Ok(format!("{address} accepts a connection")),
                Ok(Err(error)) => Probe::Fail(format!("{address}: {error}")),
                Err(_) => Probe::Fail(format!(
                    "{address} gives no connection within {} s",
                    PROBE_TIMEOUT.as_secs()
                )),
            }
        }
        Precheck::Command { path, .. } => command(git, commit, path).await,
    }
}

async fn command(git: &Git, commit: Option<&str>, path: &str) -> Probe {
    let Some(commit) = commit else {
        return Probe::Broken("the host reads the bots repo at no commit".into());
    };
    let (git, commit, script) = (git.clone(), commit.to_string(), path.to_string());
    let exported = tokio::task::spawn_blocking(move || export(&git, &commit, &script)).await;
    let folder = match exported {
        Ok(Ok(folder)) => folder,
        Ok(Err(error)) => return Probe::Broken(format!("{error:#}")),
        Err(error) => return Probe::Broken(error.to_string()),
    };
    let probe = run(&folder, path).await;
    let _ = std::fs::remove_dir_all(&folder);
    probe
}

fn export(git: &Git, commit: &str, path: &str) -> Result<std::path::PathBuf> {
    let folder = git.scratch("precheck")?;
    git.export(commit, "", &folder)?;
    let script = folder.join(path);
    if !script.is_file() {
        let _ = std::fs::remove_dir_all(&folder);
        anyhow::bail!("{path} is not in the bots repo at {commit}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(folder)
}

async fn run(folder: &Path, path: &str) -> Probe {
    let mut command = tokio::process::Command::new(folder.join(path));
    command
        .current_dir(folder)
        .env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("HOME", folder)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = match tokio::time::timeout(COMMAND_TIMEOUT, command.output()).await {
        Err(_) => {
            return Probe::Broken(format!("{path} ran past {} s", COMMAND_TIMEOUT.as_secs()));
        }
        Ok(Err(error)) => return Probe::Broken(format!("{path}: {error}")),
        Ok(Ok(output)) => output,
    };
    let said = clip(&format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ));
    let said = if said.is_empty() { String::new() } else { format!(", saying: {said}") };
    match output.status.code() {
        Some(0) => Probe::Ok(format!("{path} exits 0{said}")),
        Some(code) => Probe::Fail(format!("{path} exits {code}{said}")),
        None => Probe::Broken(format!("{path} was stopped by a signal")),
    }
}

/// The client prechecks ask over HTTP with.
pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(PROBE_TIMEOUT)
        .redirect(reqwest::redirect::Policy::limited(5))
        .user_agent(concat!("codescope-bots/", env!("CARGO_PKG_VERSION")))
        .build()
        .unwrap_or_default()
}

/// Looks for due schedules every `tick` until the host stops, runs their prechecks, and wakes
/// their bots.
pub async fn serve(state: AppState, git: Git, tick: Duration) {
    let mut stopping = state.stopping();
    let client = client();
    loop {
        if let Err(error) = round(&state, &git, &client).await {
            eprintln!("codescope-bots: running the schedules: {error:#}");
        }
        tokio::select! {
            () = tokio::time::sleep(tick) => {}
            _ = stopping.changed() => return,
        }
    }
}

/// One look: the schedules due now, each settled with its precheck.
pub async fn round(state: &AppState, git: &Git, client: &reqwest::Client) -> Result<Vec<Fired>> {
    let repo = state.repo();
    let now = state.now();
    let looked = repo.clone();
    let due = state.db.write(move |tx| due(tx, &looked, now)).await?;
    let mut settled = Vec::new();
    for due in due {
        let precheck = scheduled(&repo)
            .find(|(bot, watch, ..)| *bot == due.bot && watch.id == due.watch)
            .and_then(|(_, watch, ..)| watch.precheck.clone());
        let probe = match &precheck {
            None => Probe::None,
            Some(precheck) => probe(precheck, client, git, repo.commit.as_deref()).await,
        };
        let repo = state.repo();
        let now = state.now();
        settled.push(state.db.write(move |tx| fired(tx, &repo, &due, &probe, now)).await?);
    }
    let (repo, git, now) = (state.repo(), git.clone(), state.now());
    state.db.write(move |tx| crate::memory::nightly::due(tx, &repo, &git, now)).await?;
    Ok(settled)
}

#[cfg(test)]
mod tests;
