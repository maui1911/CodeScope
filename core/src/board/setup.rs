//! The setup, take, leave and teardown commands (ADR-0027, ADR-0037, ADR-0038). A dispatch's new
//! worktree runs the repository's own setup script, as the remote's default branch has it, or else
//! the project's setup command, before its session gets the task; a pool worktree runs it again
//! only once what it depends on changed. The take runs each time an item takes a worktree, after
//! its branch is checked out, and the leave before the next item takes it or at cleanup, so the
//! repository's tooling can start and stop what runs there. The setup's counterpart, the
//! teardown, runs the same way right before a worktree where a setup ran is removed.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use super::dispatch::{
    Round, exclude_handover_files, fetch_branch_head, linked_part, remote_default_branch,
};
use crate::git::run_git;
use crate::process::no_window_command;

/// The setup script this OS runs, relative to the repository.
#[cfg(windows)]
pub const SETUP_SCRIPT: &str = ".codescope/setup.ps1";
/// The setup script this OS runs, relative to the repository.
#[cfg(not(windows))]
pub const SETUP_SCRIPT: &str = ".codescope/setup.sh";
/// The take script this OS runs, relative to the repository.
#[cfg(windows)]
pub const TAKE_SCRIPT: &str = ".codescope/take.ps1";
/// The take script this OS runs, relative to the repository.
#[cfg(not(windows))]
pub const TAKE_SCRIPT: &str = ".codescope/take.sh";
/// The leave script this OS runs, relative to the repository.
#[cfg(windows)]
pub const LEAVE_SCRIPT: &str = ".codescope/leave.ps1";
/// The leave script this OS runs, relative to the repository.
#[cfg(not(windows))]
pub const LEAVE_SCRIPT: &str = ".codescope/leave.sh";
/// Where the setup's output goes, relative to the worktree.
pub const SETUP_LOG: &str = ".codescope/setup.log";
/// Where the take's output goes, relative to the worktree.
pub const TAKE_LOG: &str = ".codescope/take.log";
/// Where the leave's output goes, relative to the worktree.
pub const LEAVE_LOG: &str = ".codescope/leave.log";
/// The teardown script this OS runs, relative to the repository.
#[cfg(windows)]
pub const TEARDOWN_SCRIPT: &str = ".codescope/teardown.ps1";
/// The teardown script this OS runs, relative to the repository.
#[cfg(not(windows))]
pub const TEARDOWN_SCRIPT: &str = ".codescope/teardown.sh";
/// Where the teardown's output goes, relative to the worktree.
pub const TEARDOWN_LOG: &str = ".codescope/teardown.log";

#[cfg(windows)]
const SETUP_COPY: &str = ".codescope/.setup.ps1";
#[cfg(not(windows))]
const SETUP_COPY: &str = ".codescope/.setup.sh";
#[cfg(windows)]
const TAKE_COPY: &str = ".codescope/.take.ps1";
#[cfg(not(windows))]
const TAKE_COPY: &str = ".codescope/.take.sh";
#[cfg(windows)]
const LEAVE_COPY: &str = ".codescope/.leave.ps1";
#[cfg(not(windows))]
const LEAVE_COPY: &str = ".codescope/.leave.sh";
#[cfg(windows)]
const TEARDOWN_COPY: &str = ".codescope/.teardown.ps1";
#[cfg(not(windows))]
const TEARDOWN_COPY: &str = ".codescope/.teardown.sh";
// Windows PowerShell 5.1 reads a script without a BOM in the ANSI code page.
#[cfg(windows)]
const COMMAND_ENCODING_MARK: &str = "\u{feff}";
#[cfg(not(windows))]
const COMMAND_ENCODING_MARK: &str = "";
const SETUP_DONE: &str = "codescope-setup-done";
const TAKEN: &str = "codescope-taken";
const SETUP_REMOTE: &str = "codescope-setup-remote";
const TORN_DOWN: &str = "codescope-torn-down";
const TEARDOWN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const SETUP_POLL: Duration = Duration::from_millis(200);
const TAIL_LINES: usize = 2;
const TAIL_LINE_CHARS: usize = 200;
const TAIL_BYTES: u64 = 64 * 1024;

static RUNNING: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// A setup, take, leave or teardown that ran and failed. Shows the message that says why.
#[derive(Debug)]
pub struct ScriptFailed {
    /// What failed, with the last lines of its log.
    pub message: String,
    /// Its log, while that is there to read: a teardown's goes with its worktree.
    pub log: Option<PathBuf>,
}

impl ScriptFailed {
    /// The log of the script whose failure `err` tells of; `None` for any other error.
    pub fn log_of(err: &anyhow::Error) -> Option<&Path> {
        err.downcast_ref::<ScriptFailed>()?.log.as_deref()
    }
}

impl std::fmt::Display for ScriptFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ScriptFailed {}

/// Run the setup script of `remote`'s default branch in the new `worktree` of `repo`, or the
/// project's `command` when that branch has none, with the output in [`SETUP_LOG`], for at most
/// `limit`; nothing when neither is there or this worktree already ran that same one at its
/// current commit. An error says why it failed.
pub fn run_setup(
    repo: &Path,
    worktree: &Path,
    remote: &str,
    command: Option<&str>,
    limit: Duration,
) -> Result<()> {
    run_setup_within(repo, worktree, remote, command, None, limit)
}

/// Run the setup as [`run_setup`] does, in a pool worktree: again only once the script, the
/// command or one of the `inputs` (files and folders relative to the repository) at the
/// worktree's commit changed, or the last one failed.
pub fn run_pool_setup(
    repo: &Path,
    worktree: &Path,
    remote: &str,
    command: Option<&str>,
    inputs: &[String],
    limit: Duration,
) -> Result<()> {
    run_setup_within(repo, worktree, remote, command, Some(inputs), limit)
}

/// What a teardown goes by besides its worktree; each part may be left out.
#[derive(Debug, Clone, Copy, Default)]
pub struct Teardown<'a> {
    /// The remote whose default branch has the script; left out, the one the setup ran from.
    pub remote: Option<&'a str>,
    /// The project's teardown command, for a default branch without a teardown script.
    pub command: Option<&'a str>,
}

/// Run the teardown script of the remote's default branch in `worktree` of `repo` before it is
/// removed, or the project's command when that branch has none, with the output in
/// [`TEARDOWN_LOG`]; nothing in a worktree where no setup ran. Out of reach, the remote's
/// default branch as last fetched counts. Afterwards the worktree counts as not set up, so a
/// setup runs there again. Stopped after 5 minutes; an error says why it failed.
pub fn run_teardown(repo: &Path, worktree: &Path, teardown: Teardown<'_>) -> Result<()> {
    run_teardown_within(repo, worktree, teardown, TEARDOWN_TIMEOUT)
}

/// Stop every setup, take, leave and teardown still running, with all it started; for when
/// CodeScope quits.
pub fn stop_running_setups() {
    let running = std::mem::take(&mut *RUNNING.lock().unwrap_or_else(PoisonError::into_inner));
    for pid in running {
        stop_tree_of(pid);
    }
}

/// The take and leave commands a project sets (ADR-0038), for a repository whose default branch
/// has no take or leave script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakeLeave {
    /// Runs each time an item takes a worktree, after its branch is checked out.
    pub take: Option<String>,
    /// Runs before another item takes the worktree, and at cleanup.
    pub leave: Option<String>,
    /// How long the setup, the take and the leave may each run.
    pub limit: Duration,
}

/// An item as the take and leave commands get it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeItem {
    /// Its issue or pull request number: `CODESCOPE_ITEM`.
    pub number: u32,
    /// Its issue or pull request: `CODESCOPE_ITEM_URL`.
    pub url: String,
    /// The local branch it works on: `CODESCOPE_BRANCH`.
    pub branch: String,
}

/// Run the take in `worktree` for `item`, whose branch is checked out there for a `round`: the
/// take script of `remote`'s default branch, or else `take_leave.take`, with the output in
/// [`TAKE_LOG`]. Nothing runs when its take ran well there already, so the next round of the same
/// item runs none. An error says why it failed, and the next call for `item` runs it again.
pub fn run_take(
    repo: &Path,
    worktree: &Path,
    remote: &str,
    take_leave: &TakeLeave,
    item: &WorktreeItem,
    round: Round,
) -> Result<()> {
    let stamp = read_stamp(worktree)?;
    let last = match stamp {
        Some(stamp) if stamp.item == *item && stamp.state == Holding::Taken => return Ok(()),
        Some(stamp) if stamp.item == *item => stamp.last,
        Some(stamp) => Some(stamp.item),
        None => None,
    };
    let source = source_of(repo, remote, Step::Take, take_leave.take.as_deref())?;
    let mut stamp = Stamp {
        state: Holding::Taking,
        item: item.clone(),
        last,
    };
    write_stamp(worktree, &stamp)?;
    if let Some(source) = source {
        let last = stamp.last.as_ref();
        let mut env = item_env(item);
        env.extend([
            ("CODESCOPE_ROUND", round_name(round).to_string()),
            ("CODESCOPE_LAST_ITEM", last.map(|last| last.number.to_string()).unwrap_or_default()),
            ("CODESCOPE_LAST_BRANCH", last.map(|last| last.branch.clone()).unwrap_or_default()),
        ]);
        run_source(repo, worktree, Step::Take, &source, &env, take_leave.limit)?;
    }
    stamp.state = Holding::Taken;
    write_stamp(worktree, &stamp)
}

/// Run the leave in `worktree` for the item whose take ran there last, before `next` takes it, or
/// at cleanup when `next` is `None`: the leave script of `remote`'s default branch, or else
/// `take_leave.leave`, with the output in [`LEAVE_LOG`]. Nothing runs when no take ran there since
/// the last leave, when that take was `next`'s own, or when `worktree` is gone. An error says why
/// it failed, and the next call runs it again.
pub fn run_leave(
    repo: &Path,
    worktree: &Path,
    remote: &str,
    take_leave: &TakeLeave,
    next: Option<&WorktreeItem>,
) -> Result<()> {
    if !worktree.join(".git").exists() {
        return Ok(());
    }
    let Some(stamp) = read_stamp(worktree)? else {
        return Ok(());
    };
    if stamp.state == Holding::Left || next == Some(&stamp.item) {
        return Ok(());
    }
    if let Some(source) = source_of(repo, remote, Step::Leave, take_leave.leave.as_deref())? {
        let mut env = item_env(&stamp.item);
        let next = next.map(|next| next.number.to_string()).unwrap_or_default();
        env.push(("CODESCOPE_NEXT_ITEM", next));
        run_source(repo, worktree, Step::Leave, &source, &env, take_leave.limit)?;
    }
    let left = Stamp {
        state: Holding::Left,
        item: stamp.item,
        last: None,
    };
    write_stamp(worktree, &left)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Holding {
    Taking,
    Taken,
    Left,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stamp {
    state: Holding,
    item: WorktreeItem,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last: Option<WorktreeItem>,
}

fn read_stamp(worktree: &Path) -> Result<Option<Stamp>> {
    let text = std::fs::read_to_string(git_dir(worktree)?.join(TAKEN)).unwrap_or_default();
    Ok(serde_json::from_str(&text).ok())
}

fn write_stamp(worktree: &Path, stamp: &Stamp) -> Result<()> {
    let path = git_dir(worktree)?.join(TAKEN);
    let text = serde_json::to_string(stamp)?;
    std::fs::write(&path, text).with_context(|| format!("write {}", path.display()))
}

fn item_env(item: &WorktreeItem) -> Vec<(&'static str, String)> {
    vec![
        ("CODESCOPE_ITEM", item.number.to_string()),
        ("CODESCOPE_ITEM_URL", item.url.clone()),
        ("CODESCOPE_BRANCH", item.branch.clone()),
    ]
}

fn round_name(round: Round) -> &'static str {
    match round {
        Round::Research => "research",
        Round::Implementation => "implementation",
        Round::Review => "review",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Setup,
    Take,
    Leave,
    Teardown,
}

impl Step {
    fn script(self) -> &'static str {
        match self {
            Step::Setup => SETUP_SCRIPT,
            Step::Take => TAKE_SCRIPT,
            Step::Leave => LEAVE_SCRIPT,
            Step::Teardown => TEARDOWN_SCRIPT,
        }
    }

    fn copy(self) -> &'static str {
        match self {
            Step::Setup => SETUP_COPY,
            Step::Take => TAKE_COPY,
            Step::Leave => LEAVE_COPY,
            Step::Teardown => TEARDOWN_COPY,
        }
    }

    fn log(self) -> &'static str {
        match self {
            Step::Setup => SETUP_LOG,
            Step::Take => TAKE_LOG,
            Step::Leave => LEAVE_LOG,
            Step::Teardown => TEARDOWN_LOG,
        }
    }

    fn command(self) -> &'static str {
        match self {
            Step::Setup => "the setup command",
            Step::Take => "the take command",
            Step::Leave => "the leave command",
            Step::Teardown => "the teardown command",
        }
    }

    /// Whether the log is still there to read once it ran; a teardown's goes with its worktree.
    fn log_stays(self) -> bool {
        self != Step::Teardown
    }
}

enum Source {
    Script { blob: String },
    Command(String),
}

impl Source {
    fn name(&self, step: Step) -> &'static str {
        match self {
            Source::Script { .. } => step.script(),
            Source::Command(_) => step.command(),
        }
    }

    fn ran_for(&self, head: &str) -> String {
        match self {
            Source::Script { blob } => format!("{blob} {head}"),
            Source::Command(command) => format!("{head} {command}"),
        }
    }

    fn text(&self, repo: &Path) -> Result<Vec<u8>> {
        match self {
            Source::Script { blob } => Ok(run_git(repo, &["cat-file", "blob", blob])?.stdout),
            Source::Command(command) => {
                Ok(format!("{COMMAND_ENCODING_MARK}{command}").into_bytes())
            }
        }
    }
}

fn source_of(
    repo: &Path,
    remote: &str,
    step: Step,
    command: Option<&str>,
) -> Result<Option<Source>> {
    let default_branch = remote_default_branch(repo, remote)?;
    let base = fetch_branch_head(repo, remote, &default_branch)?;
    source_at(repo, &base, step, command)
}

/// The script `step` has on the default branch at `base`, or else `command`; `None` when neither
/// is there.
fn source_at(repo: &Path, base: &str, step: Step, command: Option<&str>) -> Result<Option<Source>> {
    let command = command.map(str::trim).filter(|command| !command.is_empty());
    Ok(match (script_at(repo, base, step.script())?, command) {
        (Some(blob), _) => Some(Source::Script { blob }),
        (None, Some(command)) => Some(Source::Command(command.to_string())),
        (None, None) => None,
    })
}

fn run_source(
    repo: &Path,
    worktree: &Path,
    step: Step,
    source: &Source,
    env: &[(&str, String)],
    limit: Duration,
) -> Result<()> {
    let script = source.text(repo)?;
    let (copy, mut file) = create_fresh(worktree, step.copy())?;
    let written = file
        .write_all(&script)
        .with_context(|| format!("write {}", copy.display()));
    drop(file);
    let name = source.name(step);
    let log = step.log();
    let ran = written.and_then(|()| run_script(repo, worktree, &copy, log, name, env, limit));
    let _ = std::fs::remove_file(&copy);
    match ran? {
        Ran::Exited(status) if status.success() => Ok(()),
        Ran::Exited(status) => Err(failed(worktree, step, name, &exit_text(status))),
        Ran::Stopped => {
            Err(failed(worktree, step, name, &format!("was stopped after {}", duration(limit))))
        }
    }
}

fn run_setup_within(
    repo: &Path,
    worktree: &Path,
    remote: &str,
    command: Option<&str>,
    inputs: Option<&[String]>,
    limit: Duration,
) -> Result<()> {
    let Some(source) = source_of(repo, remote, Step::Setup, command)? else {
        return Ok(());
    };
    let git_dir = git_dir(worktree)?;
    let done = git_dir.join(SETUP_DONE);
    let ran_for = match inputs {
        Some(inputs) => source.ran_for(&inputs_at_head(worktree, inputs)),
        None => {
            let head = run_git(worktree, &["rev-parse", "HEAD"])?.stdout;
            source.ran_for(String::from_utf8_lossy(&head).trim())
        }
    };
    if std::fs::read_to_string(&done).is_ok_and(|ran| ran.trim() == ran_for) {
        return Ok(());
    }
    // The teardown takes its script from this remote too, and runs again after this setup.
    let _ = std::fs::write(git_dir.join(SETUP_REMOTE), remote);
    let _ = std::fs::remove_file(git_dir.join(TORN_DOWN));
    run_source(repo, worktree, Step::Setup, &source, &[], limit)?;
    let _ = std::fs::write(&done, &ran_for);
    Ok(())
}

fn run_teardown_within(
    repo: &Path,
    worktree: &Path,
    teardown: Teardown<'_>,
    limit: Duration,
) -> Result<()> {
    if linked_part(worktree, SETUP_LOG).is_some() || !worktree.join(SETUP_LOG).is_file() {
        return Ok(());
    }
    // A folder git let go of, or one inside another repository, is no worktree to tear down.
    let Some(git_dir) = own_git_dir(worktree) else {
        return Ok(());
    };
    let torn_down = git_dir.join(TORN_DOWN);
    if torn_down.exists() {
        return Ok(());
    }
    let remote = match teardown.remote {
        Some(remote) => remote.to_string(),
        None => setup_remote(repo, &git_dir)?,
    };
    let base = default_branch_head(repo, &remote)?;
    let Some(source) = source_at(repo, &base, Step::Teardown, teardown.command)? else {
        return Ok(());
    };
    // A worktree set up by an older build excludes the setup's files but not these.
    exclude_handover_files(worktree)?;
    let _ = std::fs::remove_file(git_dir.join(SETUP_DONE));
    // Once, whatever it did: a removal that fails after it doesn't run it again on each retry.
    let ran = run_source(repo, worktree, Step::Teardown, &source, &[], limit);
    let _ = std::fs::write(&torn_down, "");
    ran
}

/// The git folder of `worktree` when git knows it as a worktree at that very path.
fn own_git_dir(worktree: &Path) -> Option<PathBuf> {
    let top = run_git(worktree, &["rev-parse", "--show-toplevel"]).ok()?;
    let top = String::from_utf8_lossy(&top.stdout).trim().to_string();
    let worktree_text = worktree.to_string_lossy();
    crate::path_canon::paths_match(&top, &worktree_text).then_some(())?;
    git_dir(worktree).ok()
}

/// The remote a setup in the worktree of `git_dir` ran from, while the repository still has it;
/// for one set up before CodeScope kept that, the repository's only remote, or else `origin`.
fn setup_remote(repo: &Path, git_dir: &Path) -> Result<String> {
    let listed = run_git(repo, &["remote"])?;
    let text = String::from_utf8_lossy(&listed.stdout);
    let remotes: Vec<&str> = text.lines().map(str::trim).filter(|r| !r.is_empty()).collect();
    let kept = std::fs::read_to_string(git_dir.join(SETUP_REMOTE)).unwrap_or_default();
    if remotes.contains(&kept.trim()) {
        return Ok(kept.trim().to_string());
    }
    match remotes.as_slice() {
        [only] => Ok(only.to_string()),
        _ if remotes.contains(&"origin") => Ok("origin".to_string()),
        _ => bail!("can't tell which remote's default branch has the teardown script"),
    }
}

/// The head of `remote`'s default branch, fetched now; out of reach, as last fetched.
fn default_branch_head(repo: &Path, remote: &str) -> Result<String> {
    let fetched = remote_default_branch(repo, remote)
        .and_then(|branch| fetch_branch_head(repo, remote, &branch));
    fetched.or_else(|err| {
        let known = format!("refs/remotes/{remote}/HEAD");
        match run_git(repo, &["rev-parse", "--verify", "--quiet", &known]) {
            Ok(output) => Ok(String::from_utf8_lossy(&output.stdout).trim().to_string()),
            Err(_) => Err(err),
        }
    })
}

fn inputs_at_head(worktree: &Path, inputs: &[String]) -> String {
    let ids: Vec<String> = inputs
        .iter()
        .map(|input| input.trim().trim_matches('/'))
        .filter(|input| !input.is_empty())
        .map(|input| {
            let at_head = format!("HEAD:{input}");
            let id = run_git(worktree, &["rev-parse", "--verify", "--quiet", &at_head])
                .map_or_else(
                    |_| "-".to_string(),
                    |output| String::from_utf8_lossy(&output.stdout).trim().to_string(),
                );
            format!("{input}={id}")
        })
        .collect();
    format!("pool {}", ids.join(" "))
}

fn script_at(repo: &Path, base: &str, script: &str) -> Result<Option<String>> {
    let listed = run_git(repo, &["ls-tree", base, "--", script])?;
    let listing = String::from_utf8_lossy(&listed.stdout);
    let mut fields = listing.split_whitespace();
    let (Some(mode), Some(blob)) = (fields.next(), fields.nth(1)) else {
        return Ok(None);
    };
    match mode {
        "100644" | "100755" => Ok(Some(blob.to_string())),
        "120000" => bail!("{script} on the default branch is a link; make it the script"),
        _ => bail!("{script} on the default branch isn't a file"),
    }
}

fn git_dir(worktree: &Path) -> Result<PathBuf> {
    let output = run_git(worktree, &["rev-parse", "--absolute-git-dir"])?;
    Ok(PathBuf::from(String::from_utf8_lossy(&output.stdout).trim()))
}

fn create_fresh(worktree: &Path, relative: &str) -> Result<(PathBuf, File)> {
    if let Some(part) = linked_part(worktree, relative) {
        bail!("{} is a link", part.display());
    }
    let path = worktree.join(relative);
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder).with_context(|| format!("create {}", folder.display()))?;
    }
    match std::fs::remove_file(&path) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
            return Err(err).with_context(|| format!("remove {}", path.display()));
        }
        _ => {}
    }
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .with_context(|| format!("create {}", path.display()))?;
    Ok((path, file))
}

enum Ran {
    Exited(ExitStatus),
    Stopped,
}

struct Running(u32);

impl Running {
    fn new(pid: u32) -> Self {
        RUNNING.lock().unwrap_or_else(PoisonError::into_inner).push(pid);
        Self(pid)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let mut running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
        running.retain(|pid| *pid != self.0);
    }
}

fn run_script(
    repo: &Path,
    worktree: &Path,
    script: &Path,
    log: &str,
    name: &str,
    env: &[(&str, String)],
    limit: Duration,
) -> Result<Ran> {
    let (_, output) = create_fresh(worktree, log)?;
    let mut child = spawn_script(script, name, |command| {
        command
            .envs(env.iter().map(|(key, value)| (*key, value)))
            .current_dir(worktree)
            .env("CODESCOPE_PROJECT", repo)
            .env("CODESCOPE_WORKTREE", worktree)
            .stdin(Stdio::null())
            .stdout(output.try_clone()?)
            .stderr(output.try_clone()?);
        Ok(())
    })?;
    drop(output);
    let _running = Running::new(child.id());
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Ran::Exited(status));
        }
        if started.elapsed() >= limit {
            stop_tree(&mut child);
            return Ok(Ran::Stopped);
        }
        std::thread::sleep(SETUP_POLL);
    }
}

#[cfg(windows)]
fn spawn_script(
    script: &Path,
    name: &str,
    prepare: impl Fn(&mut Command) -> Result<()>,
) -> Result<Child> {
    let run = "$ErrorActionPreference = 'Stop'; $PSNativeCommandUseErrorActionPreference = $true; \
               if ($PSStyle) { $PSStyle.OutputRendering = 'PlainText' }; \
               & $env:CODESCOPE_SETUP_SCRIPT; \
               if (Test-Path variable:LASTEXITCODE) { exit $LASTEXITCODE }";
    let options = ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command"];
    for program in ["pwsh", "powershell"] {
        let mut command = no_window_command(program);
        command.args(options).arg(run).env("CODESCOPE_SETUP_SCRIPT", script);
        prepare(&mut command)?;
        match command.spawn() {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            spawned => return spawned.with_context(|| format!("run {name} with {program}")),
        }
    }
    let name = sentence(name);
    Err(anyhow!("{name} needs PowerShell, and neither pwsh nor powershell is on PATH"))
}

#[cfg(not(windows))]
fn spawn_script(
    script: &Path,
    name: &str,
    prepare: impl Fn(&mut Command) -> Result<()>,
) -> Result<Child> {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::CommandExt;
    let text = std::fs::read(script).with_context(|| format!("read {}", script.display()))?;
    let shebang = text.starts_with(b"#!");
    let mut command = if shebang {
        let executable = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(script, executable)
            .with_context(|| format!("make {} executable", script.display()))?;
        no_window_command(script)
    } else {
        let mut command = no_window_command("sh");
        command.arg("-e").arg(script);
        command
    };
    command.process_group(0);
    prepare(&mut command)?;
    command.spawn().map_err(|err| {
        if shebang && err.kind() == std::io::ErrorKind::NotFound {
            let first = text.split(|byte| *byte == b'\n').next().unwrap_or_default();
            let first = String::from_utf8_lossy(first);
            let name = sentence(name);
            anyhow!(
                "{name} starts with {first:?}, a program that isn't there (or the file has \
                 Windows line endings)"
            )
        } else {
            anyhow::Error::new(err).context(format!("run {name}"))
        }
    })
}

fn stop_tree(child: &mut Child) {
    stop_tree_of(child.id());
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(windows)]
fn stop_tree_of(pid: u32) {
    let pid = pid.to_string();
    let _ = no_window_command("taskkill").args(["/T", "/F", "/PID", &pid]).output();
}

#[cfg(not(windows))]
fn stop_tree_of(pid: u32) {
    let group = format!("-{pid}");
    let _ = no_window_command("kill").args(["-s", "KILL", "--", &group]).output();
}

fn exit_text(status: ExitStatus) -> String {
    status.code().map_or_else(
        || "was stopped by a signal".to_string(),
        |code| format!("exited with {code}"),
    )
}

fn duration(limit: Duration) -> String {
    match limit.as_secs() {
        seconds if seconds >= 60 => format!("{} minutes", seconds / 60),
        seconds => format!("{seconds} s"),
    }
}

fn sentence(name: &str) -> String {
    let mut chars = name.chars();
    chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
}

fn failed(worktree: &Path, step: Step, name: &str, what: &str) -> anyhow::Error {
    let log = step.log();
    let text = match linked_part(worktree, log) {
        Some(_) => String::new(),
        None => log_tail(&worktree.join(log)),
    };
    let lines: Vec<String> = text
        .lines()
        .map(|line| plain(line).trim().to_string())
        .filter(|line| !line.is_empty())
        .map(|line| shortened(&line))
        .collect();
    let tail = lines[lines.len().saturating_sub(TAIL_LINES)..].join(" · ");
    let tail = if tail.is_empty() { String::new() } else { format!(": {tail}") };
    let name = sentence(name);
    let see = if step.log_stays() { format!(" (see {log})") } else { String::new() };
    let log_path = Path::new(log).components().collect::<PathBuf>();
    anyhow::Error::new(ScriptFailed {
        message: format!("{name} {what}{tail}{see}"),
        log: step.log_stays().then(|| worktree.join(log_path)),
    })
}

fn log_tail(path: &Path) -> String {
    let mut bytes = Vec::new();
    let start = File::open(path).and_then(|mut file| {
        let start = file.metadata()?.len().saturating_sub(TAIL_BYTES);
        file.seek(SeekFrom::Start(start))?;
        file.read_to_end(&mut bytes)?;
        Ok(start)
    });
    let text = String::from_utf8_lossy(&bytes);
    match (start, text.split_once('\n')) {
        (Ok(start), Some((_, rest))) if start > 0 => rest.to_string(),
        _ => text.into_owned(),
    }
}

fn plain(line: &str) -> String {
    let mut kept = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            kept.push(c);
        } else if chars.next() == Some('[') {
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
        }
    }
    kept
}

fn shortened(line: &str) -> String {
    match line.char_indices().nth(TAIL_LINE_CHARS) {
        Some((cut, _)) => format!("{}…", &line[..cut]),
        None => line.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Instant;

    use super::*;
    use crate::board::dispatch::exclude_handover_files;
    use crate::process::no_window_command;

    const LIMIT: Duration = Duration::from_secs(30 * 60);

    fn git(cwd: &Path, args: &[&str]) -> String {
        let output = no_window_command("git")
            .args(args)
            .current_dir(cwd)
            .output()
            .expect("spawn git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    struct Repos {
        _dir: tempfile::TempDir,
        upstream: PathBuf,
        repo: PathBuf,
        worktree: PathBuf,
    }

    fn repos() -> Option<Repos> {
        repos_in("462-setup")
    }

    fn repos_in(folder: &str) -> Option<Repos> {
        no_window_command("git").arg("--version").output().ok()?;
        let dir = tempfile::tempdir().unwrap();
        let upstream = dir.path().join("upstream");
        std::fs::create_dir_all(&upstream).unwrap();
        git(&upstream, &["-c", "init.defaultBranch=main", "init", "-q"]);
        git(&upstream, &["config", "user.email", "test@example.invalid"]);
        git(&upstream, &["config", "user.name", "Test"]);
        git(&upstream, &["commit", "--allow-empty", "-m", "one", "-q"]);
        git(dir.path(), &["clone", "-q", "upstream", "repo"]);
        let repo = dir.path().join("repo");
        git(&repo, &["config", "user.email", "test@example.invalid"]);
        git(&repo, &["config", "user.name", "Test"]);
        let worktree = dir.path().join("repo.worktrees").join(folder);
        let path = worktree.to_string_lossy().to_string();
        git(&repo, &["worktree", "add", "-q", "-b", "462-setup", &path, "origin/main"]);
        Some(Repos {
            _dir: dir,
            upstream,
            repo,
            worktree,
        })
    }

    fn write_setup(folder: &Path, powershell: &str, shell: &str) {
        let scripts = folder.join(".codescope");
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::write(scripts.join("setup.ps1"), powershell).unwrap();
        std::fs::write(scripts.join("setup.sh"), shell).unwrap();
        git(folder, &["add", ".codescope"]);
        git(folder, &["commit", "-q", "-m", "setup"]);
    }

    fn ran(repos: &Repos, file: &str) -> Option<String> {
        std::fs::read_to_string(repos.worktree.join(file)).ok()
    }

    fn writes(file: &str) -> (String, String) {
        let project = "$env:CODESCOPE_PROJECT";
        let powershell = format!("Set-Content -NoNewline -Path {file} -Value {project}\n");
        let shell = format!("printf '%s' \"$CODESCOPE_PROJECT\" > {file}\n");
        (powershell, shell)
    }

    fn link_folder(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        #[cfg(windows)]
        {
            let made = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .output()
                .unwrap();
            assert!(made.status.success(), "{made:?}");
        }
    }

    fn lines_in(repos: &Repos, file: &str) -> usize {
        ran(repos, file).map_or(0, |text| text.lines().count())
    }

    #[test]
    fn a_new_worktree_runs_the_default_branch_s_setup_in_itself() {
        let Some(repos) = repos() else { return };
        let (powershell, shell) = writes("ran.txt");
        write_setup(&repos.upstream, &powershell, &shell);
        exclude_handover_files(&repos.worktree).unwrap();
        run_setup(&repos.repo, &repos.worktree, "origin", None, LIMIT).unwrap();
        let project = repos.repo.to_string_lossy();
        assert_eq!(ran(&repos, "ran.txt").as_deref(), Some(project.as_ref()));
        assert!(repos.worktree.join(SETUP_LOG).exists());
        let status = git(&repos.worktree, &["status", "--porcelain", "--untracked-files=all"]);
        assert_eq!(status, "?? ran.txt", "the log stays out of git");
        let left: Vec<_> = std::fs::read_dir(repos.worktree.join(".codescope"))
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left, ["setup.log"], "its copy of the script is gone");
    }

    #[test]
    fn the_script_finds_the_worktree_next_to_itself() {
        let Some(repos) = repos() else { return };
        let powershell = "Set-Content -Path (Join-Path (Split-Path $PSScriptRoot) 'ran.txt') \
                          -Value x\n";
        let shell = "cd \"$(dirname \"$0\")/..\" && echo x > ran.txt\n";
        write_setup(&repos.upstream, powershell, shell);
        run_setup(&repos.repo, &repos.worktree, "origin", None, LIMIT).unwrap();
        assert!(ran(&repos, "ran.txt").is_some());
    }

    #[test]
    fn a_worktree_path_with_quotes_runs_only_the_script() {
        let Some(repos) = repos_in("462-x’; Set-Content hacked.txt 1; ’'") else {
            return;
        };
        let (powershell, shell) = writes("ran.txt");
        write_setup(&repos.upstream, &powershell, &shell);
        run_setup(&repos.repo, &repos.worktree, "origin", None, LIMIT).unwrap();
        assert!(ran(&repos, "ran.txt").is_some());
        assert!(ran(&repos, "hacked.txt").is_none());
    }

    #[test]
    fn a_setup_runs_again_once_the_worktree_moved_on() {
        let Some(repos) = repos() else { return };
        let once = ("Add-Content -Path count.txt -Value one\n", "echo one >> count.txt\n");
        write_setup(&repos.upstream, once.0, once.1);
        git(&repos.worktree, &["fetch", "-q", "origin"]);
        git(&repos.worktree, &["merge", "-q", "--ff-only", "origin/main"]);
        run_setup(&repos.repo, &repos.worktree, "origin", None, LIMIT).unwrap();
        git(&repos.upstream, &["commit", "--allow-empty", "-m", "later", "-q"]);
        git(&repos.worktree, &["fetch", "-q", "origin"]);
        git(&repos.worktree, &["merge", "-q", "--ff-only", "origin/main"]);
        run_setup(&repos.repo, &repos.worktree, "origin", None, LIMIT).unwrap();
        assert_eq!(lines_in(&repos, "count.txt"), 2);
    }

    #[test]
    fn only_the_end_of_a_big_log_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("setup.log");
        std::fs::write(&log, "short\nlog\n").unwrap();
        assert_eq!(log_tail(&log), "short\nlog\n");
        let big = format!("{}\nsecond to last\nlast\n", "y".repeat(200_000));
        std::fs::write(&log, big).unwrap();
        assert_eq!(log_tail(&log), "second to last\nlast\n");
    }

    #[test]
    fn a_linked_codescope_folder_is_refused_and_nothing_lands_outside() {
        let Some(repos) = repos() else { return };
        let (powershell, shell) = writes("ran.txt");
        write_setup(&repos.upstream, &powershell, &shell);
        let outside = repos.repo.with_file_name("outside");
        std::fs::create_dir_all(&outside).unwrap();
        link_folder(&outside, &repos.worktree.join(".codescope"));
        let err = run_setup(&repos.repo, &repos.worktree, "origin", None, LIMIT).unwrap_err();
        assert!(format!("{err:#}").contains("is a link"), "{err:#}");
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
        assert!(ran(&repos, "ran.txt").is_none());
    }

    #[test]
    fn a_linked_setup_script_on_the_default_branch_is_refused() {
        let Some(repos) = repos() else { return };
        std::fs::write(repos.upstream.join("link-text"), "../scripts/setup").unwrap();
        let blob = git(&repos.upstream, &["hash-object", "-w", "link-text"]);
        for name in [".codescope/setup.ps1", ".codescope/setup.sh"] {
            let entry = format!("120000,{blob},{name}");
            git(&repos.upstream, &["update-index", "--add", "--cacheinfo", &entry]);
        }
        git(&repos.upstream, &["commit", "-q", "-m", "linked setup"]);
        let err = run_setup(&repos.repo, &repos.worktree, "origin", None, LIMIT).unwrap_err();
        assert!(format!("{err:#}").contains("is a link"), "{err:#}");
        assert!(!repos.worktree.join(SETUP_LOG).exists());
    }

    #[test]
    fn a_failing_command_fails_the_setup_without_an_exit() {
        let Some(repos) = repos() else { return };
        let powershell = "Get-Item no-such-file\nSet-Content -Path ran.txt -Value x\n";
        let shell = "ls no-such-file\necho x > ran.txt\n";
        write_setup(&repos.upstream, powershell, shell);
        let err = run_setup(&repos.repo, &repos.worktree, "origin", None, LIMIT).unwrap_err();
        assert!(ran(&repos, "ran.txt").is_none(), "it stops at the failing command");
        let message = format!("{err:#}");
        assert!(message.contains("no-such-file") && !message.contains('\u{1b}'), "{message:?}");
    }

    #[test]
    fn a_failing_program_fails_the_setup_without_an_exit() {
        let Some(repos) = repos() else { return };
        let fails = "git rev-parse --verify --quiet no-such-ref";
        let powershell = format!("{fails}\nSet-Content -Path ran.txt -Value x\n");
        let shell = format!("{fails}\necho x > ran.txt\n");
        write_setup(&repos.upstream, &powershell, &shell);
        assert!(run_setup(&repos.repo, &repos.worktree, "origin", None, LIMIT).is_err());
    }

    #[test]
    fn a_setup_that_succeeded_runs_again_only_for_a_changed_script() {
        let Some(repos) = repos() else { return };
        let once = ("Add-Content -Path count.txt -Value one\n", "echo one >> count.txt\n");
        write_setup(&repos.upstream, once.0, once.1);
        run_setup(&repos.repo, &repos.worktree, "origin", None, LIMIT).unwrap();
        run_setup(&repos.repo, &repos.worktree, "origin", None, LIMIT).unwrap();
        assert_eq!(lines_in(&repos, "count.txt"), 1);
        let changed = ("Add-Content -Path count.txt -Value two\n", "echo two >> count.txt\n");
        write_setup(&repos.upstream, changed.0, changed.1);
        run_setup(&repos.repo, &repos.worktree, "origin", None, LIMIT).unwrap();
        assert_eq!(lines_in(&repos, "count.txt"), 2);
    }

    #[test]
    fn a_pool_worktree_runs_its_setup_again_only_for_a_changed_input_or_script() {
        let Some(repos) = repos_in("tool-a") else { return };
        let counts = ("Add-Content -Path count.txt -Value one\n", "echo one >> count.txt\n");
        write_setup(&repos.upstream, counts.0, counts.1);
        let inputs = ["Cargo.lock".to_string(), "schema/".to_string()];
        let commit = |file: &str, text: &str| {
            let path = repos.worktree.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            git(&repos.worktree, &["add", file]);
            git(&repos.worktree, &["commit", "-q", "-m", file]);
        };
        let set_up = || run_pool_setup(&repos.repo, &repos.worktree, "origin", None, &inputs, LIMIT);

        set_up().unwrap();
        assert_eq!(lines_in(&repos, "count.txt"), 1);
        commit("src/next-item.rs", "fn main() {}");
        set_up().unwrap();
        assert_eq!(lines_in(&repos, "count.txt"), 1, "a new commit alone runs nothing");
        commit("Cargo.lock", "version = 4");
        set_up().unwrap();
        assert_eq!(lines_in(&repos, "count.txt"), 2, "an input appeared");
        commit("schema/one.sql", "create table one;");
        set_up().unwrap();
        assert_eq!(lines_in(&repos, "count.txt"), 3, "a folder that is an input changed");
        set_up().unwrap();
        assert_eq!(lines_in(&repos, "count.txt"), 3);
        let changed = ("Add-Content -Path count.txt -Value again\n", "echo again >> count.txt\n");
        write_setup(&repos.upstream, changed.0, changed.1);
        set_up().unwrap();
        assert_eq!(lines_in(&repos, "count.txt"), 4, "the script changed");
    }

    fn item(number: u32, branch: &str) -> WorktreeItem {
        WorktreeItem {
            number,
            url: format!("https://github.com/maui1911/CodeScope/issues/{number}"),
            branch: branch.into(),
        }
    }

    fn take_leave(take: Option<String>, leave: Option<String>) -> TakeLeave {
        TakeLeave {
            take,
            leave,
            limit: LIMIT,
        }
    }

    fn logs_to(file: &Path, step: &str) -> String {
        let file = file.display();
        if cfg!(windows) {
            let line = format!(
                "{step} $env:CODESCOPE_ITEM $env:CODESCOPE_BRANCH $on \
                 last=$env:CODESCOPE_LAST_ITEM/$env:CODESCOPE_LAST_BRANCH \
                 next=$env:CODESCOPE_NEXT_ITEM round=$env:CODESCOPE_ROUND \
                 url=$env:CODESCOPE_ITEM_URL"
            );
            format!("$on = git branch --show-current; Add-Content -Path '{file}' -Value \"{line}\"")
        } else {
            let line = format!(
                "{step} $CODESCOPE_ITEM $CODESCOPE_BRANCH $(git branch --show-current) \
                 last=$CODESCOPE_LAST_ITEM/$CODESCOPE_LAST_BRANCH \
                 next=$CODESCOPE_NEXT_ITEM round=$CODESCOPE_ROUND url=$CODESCOPE_ITEM_URL"
            );
            format!("echo \"{line}\" >> '{file}'")
        }
    }

    fn lines_of(path: &Path) -> Vec<String> {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        text.lines().map(str::to_string).collect()
    }

    #[test]
    fn the_take_and_the_leave_run_once_per_item_with_its_branch_checked_out() {
        let Some(repos) = repos() else { return };
        exclude_handover_files(&repos.worktree).unwrap();
        let log = repos.repo.with_file_name("hooks.txt");
        let hooks = take_leave(Some(logs_to(&log, "take")), Some(logs_to(&log, "leave")));
        let (repo, worktree) = (&repos.repo, &repos.worktree);
        let (first, second) = (item(1, "462-setup"), item(2, "2-second"));

        run_leave(repo, worktree, "origin", &hooks, Some(&first)).unwrap();
        run_take(repo, worktree, "origin", &hooks, &first, Round::Research).unwrap();
        run_take(repo, worktree, "origin", &hooks, &first, Round::Implementation).unwrap();
        run_leave(repo, worktree, "origin", &hooks, Some(&first)).unwrap();
        run_leave(repo, worktree, "origin", &hooks, Some(&second)).unwrap();
        git(worktree, &["switch", "-q", "-c", "2-second"]);
        run_take(repo, worktree, "origin", &hooks, &second, Round::Implementation).unwrap();
        run_leave(repo, worktree, "origin", &hooks, None).unwrap();
        run_leave(repo, worktree, "origin", &hooks, None).unwrap();

        let url = |number: u32| format!("url={}", item(number, "").url);
        let expected = [
            format!("take 1 462-setup 462-setup last=/ next= round=research {}", url(1)),
            format!("leave 1 462-setup 462-setup last=/ next=2 round= {}", url(1)),
            format!("take 2 2-second 2-second last=1/462-setup next= round=implementation {}", url(2)),
            format!("leave 2 2-second 2-second last=/ next= round= {}", url(2)),
        ];
        assert_eq!(lines_of(&log), expected);
        let status = git(worktree, &["status", "--porcelain", "--untracked-files=all"]);
        assert_eq!(status, "", "the logs stay out of git and the stamp is in the git dir");
        let gone = repo.with_file_name("gone");
        run_leave(repo, &gone, "origin", &hooks, None).unwrap();
    }

    #[test]
    fn a_failed_take_or_leave_says_why_and_runs_again() {
        let Some(repos) = repos() else { return };
        let fails = this_os("Write-Output 'port in use'; exit 3", "echo 'port in use'; exit 3");
        let log = repos.repo.with_file_name("hooks.txt");
        let (repo, worktree, first) = (&repos.repo, &repos.worktree, item(1, "462-setup"));

        let failing = take_leave(Some(fails.into()), None);
        let err = run_take(repo, worktree, "origin", &failing, &first, Round::Research).unwrap_err();
        let expected = "The take command exited with 3: port in use (see .codescope/take.log)";
        assert_eq!(format!("{err:#}"), expected);
        let take_log = worktree.join(".codescope").join("take.log");
        assert_eq!(ScriptFailed::log_of(&err), Some(take_log.as_path()));
        let fixed = take_leave(Some(logs_to(&log, "take")), Some(fails.into()));
        run_take(repo, worktree, "origin", &fixed, &first, Round::Research).unwrap();
        assert_eq!(lines_of(&log).len(), 1, "the failed take runs again");

        let err = run_leave(repo, worktree, "origin", &fixed, None).unwrap_err();
        let expected = "The leave command exited with 3: port in use (see .codescope/leave.log)";
        assert_eq!(format!("{err:#}"), expected);
        let leave_log = worktree.join(".codescope").join("leave.log");
        assert_eq!(ScriptFailed::log_of(&err), Some(leave_log.as_path()));
        let fixed = take_leave(None, Some(logs_to(&log, "leave")));
        run_leave(repo, worktree, "origin", &fixed, None).unwrap();
        assert_eq!(lines_of(&log).len(), 2, "the failed leave runs again");
    }

    #[test]
    fn a_take_that_hangs_is_stopped_after_the_project_s_limit() {
        let Some(repos) = repos() else { return };
        let hooks = TakeLeave {
            take: Some(this_os("Start-Sleep -Seconds 60", "sleep 60").into()),
            leave: None,
            limit: Duration::from_secs(3),
        };
        let started = Instant::now();
        let first = item(1, "462-setup");
        let taken = run_take(&repos.repo, &repos.worktree, "origin", &hooks, &first, Round::Review);
        assert!(started.elapsed() < Duration::from_secs(30));
        let message = format!("{:#}", taken.unwrap_err());
        assert!(message.contains("was stopped after 3 s"), "{message}");
    }

    #[test]
    fn the_take_script_of_the_default_branch_runs_instead_of_the_command() {
        let Some(repos) = repos() else { return };
        let scripts = repos.upstream.join(".codescope");
        std::fs::create_dir_all(&scripts).unwrap();
        let (powershell, shell) = writes("script.txt");
        std::fs::write(scripts.join("take.ps1"), powershell).unwrap();
        std::fs::write(scripts.join("take.sh"), shell).unwrap();
        git(&repos.upstream, &["add", ".codescope"]);
        git(&repos.upstream, &["commit", "-q", "-m", "take"]);
        let (powershell, shell) = writes("command.txt");
        let hooks = take_leave(Some(this_os(&powershell, &shell).into()), None);
        let first = item(1, "462-setup");
        run_take(&repos.repo, &repos.worktree, "origin", &hooks, &first, Round::Research).unwrap();
        assert!(ran(&repos, "script.txt").is_some());
        assert_eq!(ran(&repos, "command.txt"), None);
    }

    #[test]
    fn a_long_log_line_is_cut_short_in_the_error() {
        let Some(repos) = repos() else { return };
        let powershell = "Write-Output ('x' * 5000)\nexit 1\n";
        let shell = "awk 'BEGIN { while (n++ < 5000) printf \"x\"; print \"\" }'\nexit 1\n";
        write_setup(&repos.upstream, powershell, shell);
        let err = run_setup(&repos.repo, &repos.worktree, "origin", None, LIMIT).unwrap_err();
        let message = format!("{err:#}");
        assert!(message.chars().count() < 400, "{} chars", message.chars().count());
        assert!(message.contains("x…"), "{message}");
    }

    #[test]
    fn the_setup_comes_from_the_default_branch_not_the_item_s_branch() {
        let Some(repos) = repos() else { return };
        let (powershell, shell) = writes("ran.txt");
        write_setup(&repos.upstream, &powershell, &shell);
        let (powershell, shell) = writes("branch.txt");
        write_setup(&repos.worktree, &powershell, &shell);
        run_setup(&repos.repo, &repos.worktree, "origin", None, LIMIT).unwrap();
        assert!(ran(&repos, "ran.txt").is_some());
        assert!(ran(&repos, "branch.txt").is_none());
    }

    fn this_os<'a>(powershell: &'a str, shell: &'a str) -> &'a str {
        if cfg!(windows) { powershell } else { shell }
    }

    #[test]
    fn without_a_setup_script_the_project_s_command_runs() {
        let Some(repos) = repos() else { return };
        let (powershell, shell) = writes("ran.txt");
        let command = this_os(&powershell, &shell);
        run_setup(&repos.repo, &repos.worktree, "origin", Some(command), LIMIT).unwrap();
        let project = repos.repo.to_string_lossy();
        assert_eq!(ran(&repos, "ran.txt").as_deref(), Some(project.as_ref()));
        assert!(!repos.worktree.join(SETUP_COPY).exists(), "its copy is gone");
    }

    #[test]
    fn a_command_runs_again_only_once_it_changed() {
        let Some(repos) = repos() else { return };
        let one = this_os("Add-Content -Path count.txt -Value one", "echo one >> count.txt");
        run_setup(&repos.repo, &repos.worktree, "origin", Some(one), LIMIT).unwrap();
        run_setup(&repos.repo, &repos.worktree, "origin", Some(one), LIMIT).unwrap();
        assert_eq!(lines_in(&repos, "count.txt"), 1);
        let two = this_os("Add-Content -Path count.txt -Value two", "echo two >> count.txt");
        run_setup(&repos.repo, &repos.worktree, "origin", Some(two), LIMIT).unwrap();
        assert_eq!(lines_in(&repos, "count.txt"), 2);
    }

    #[test]
    fn the_default_branch_s_script_runs_instead_of_the_command() {
        let Some(repos) = repos() else { return };
        let (powershell, shell) = writes("script.txt");
        write_setup(&repos.upstream, &powershell, &shell);
        let (powershell, shell) = writes("command.txt");
        let command = this_os(&powershell, &shell);
        run_setup(&repos.repo, &repos.worktree, "origin", Some(command), LIMIT).unwrap();
        assert!(ran(&repos, "script.txt").is_some());
        assert_eq!(ran(&repos, "command.txt"), None);
    }

    #[test]
    fn a_failed_command_says_it_was_the_command() {
        let Some(repos) = repos() else { return };
        let command = this_os("Write-Output 'no node here'; exit 4", "echo 'no node here'; exit 4");
        let err = run_setup(&repos.repo, &repos.worktree, "origin", Some(command), LIMIT).unwrap_err();
        let message = format!("{err:#}");
        let expected = "The setup command exited with 4: no node here";
        assert!(message.starts_with(expected), "{message}");
    }

    #[test]
    fn a_blank_command_runs_nothing() {
        let Some(repos) = repos() else { return };
        run_setup(&repos.repo, &repos.worktree, "origin", Some(" \n "), LIMIT).unwrap();
        assert!(!repos.worktree.join(SETUP_LOG).exists());
    }

    #[cfg(windows)]
    #[test]
    fn a_command_tells_windows_powershell_it_is_utf_8() {
        let command = Source::Command("Write-Output 'José'".into());
        let text = command.text(Path::new(".")).unwrap();
        assert_eq!(text, "\u{feff}Write-Output 'José'".as_bytes());
    }

    #[test]
    fn without_a_setup_script_nothing_runs() {
        let Some(repos) = repos() else { return };
        run_setup(&repos.repo, &repos.worktree, "origin", None, LIMIT).unwrap();
        assert!(!repos.worktree.join(SETUP_LOG).exists());
    }

    #[test]
    fn a_failed_setup_says_why_with_the_end_of_its_log() {
        let Some(repos) = repos() else { return };
        let powershell = "Write-Output 'installing'\nWrite-Output 'no node here'\nexit 3\n";
        let shell = "echo installing\necho 'no node here'\nexit 3\n";
        write_setup(&repos.upstream, powershell, shell);
        let err = run_setup(&repos.repo, &repos.worktree, "origin", None, LIMIT).unwrap_err();
        let message = format!("{err:#}");
        assert!(message.contains("exited with 3"), "{message}");
        assert!(message.contains("installing · no node here"), "{message}");
        assert!(message.contains(SETUP_LOG), "{message}");
        let setup_log = repos.worktree.join(".codescope").join("setup.log");
        assert_eq!(ScriptFailed::log_of(&err), Some(setup_log.as_path()));
        assert!(run_setup(&repos.repo, &repos.worktree, "origin", None, LIMIT).is_err(), "it runs again");
        let (powershell, shell) = writes("ran.txt");
        write_setup(&repos.upstream, &powershell, &shell);
        run_setup(&repos.repo, &repos.worktree, "origin", None, LIMIT).unwrap();
        assert!(ran(&repos, "ran.txt").is_some(), "the fixed setup runs on the next try");
    }

    #[test]
    fn a_setup_that_hangs_is_stopped() {
        let Some(repos) = repos() else { return };
        write_setup(&repos.upstream, "Start-Sleep -Seconds 60\n", "sleep 60\n");
        let started = Instant::now();
        let limit = Duration::from_secs(3);
        let err =
            run_setup_within(&repos.repo, &repos.worktree, "origin", None, None, limit).unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(30));
        let message = format!("{err:#}");
        assert!(message.contains("was stopped after 3 s"), "{message}");
    }

    fn write_teardown(folder: &Path, powershell: &str, shell: &str) {
        let scripts = folder.join(".codescope");
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::write(scripts.join("teardown.ps1"), powershell).unwrap();
        std::fs::write(scripts.join("teardown.sh"), shell).unwrap();
        git(folder, &["add", ".codescope"]);
        git(folder, &["commit", "-q", "-m", "teardown"]);
    }

    /// A setup that writes `.env`, and a teardown that copies it to `torn.txt` next to the
    /// worktree, with the worktree's path after it.
    fn set_up_with_teardown(repos: &Repos) {
        write_setup(
            &repos.upstream,
            "Set-Content -NoNewline -Path .env -Value stack\n",
            "printf stack > .env\n",
        );
        write_teardown(
            &repos.upstream,
            "Set-Content -NoNewline -Path ../torn.txt \
             -Value ((Get-Content -Raw .env) + ' ' + $env:CODESCOPE_WORKTREE)\n",
            "printf '%s %s' \"$(cat .env)\" \"$CODESCOPE_WORKTREE\" > ../torn.txt\n",
        );
        exclude_handover_files(&repos.worktree).unwrap();
        run_setup(&repos.repo, &repos.worktree, "origin", None, LIMIT).unwrap();
    }

    fn torn(repos: &Repos) -> Option<String> {
        std::fs::read_to_string(repos.worktree.with_file_name("torn.txt")).ok()
    }

    fn no_teardown() -> Teardown<'static> {
        Teardown::default()
    }

    #[test]
    fn a_teardown_runs_the_default_branch_s_script_in_the_worktree() {
        let Some(repos) = repos() else { return };
        set_up_with_teardown(&repos);
        run_teardown(&repos.repo, &repos.worktree, no_teardown()).unwrap();
        let worktree = repos.worktree.to_string_lossy();
        assert_eq!(torn(&repos), Some(format!("stack {worktree}")), "it read the worktree's .env");
        assert!(repos.worktree.join(TEARDOWN_LOG).exists());
        let status = git(&repos.worktree, &["status", "--porcelain", "--untracked-files=all"]);
        assert_eq!(status, "?? .env", "the log stays out of git");
        assert!(!repos.worktree.join(TEARDOWN_COPY).exists(), "its copy is gone");
    }

    #[test]
    fn a_worktree_where_no_setup_ran_gets_no_teardown() {
        let Some(repos) = repos() else { return };
        write_teardown(&repos.upstream, "Set-Content -Path ../torn.txt -Value x\n", "echo x > ../torn.txt\n");
        run_teardown(&repos.repo, &repos.worktree, no_teardown()).unwrap();
        assert_eq!(torn(&repos), None);
        assert!(!repos.worktree.join(TEARDOWN_LOG).exists());
    }

    #[test]
    fn without_a_teardown_script_the_project_s_command_runs() {
        let Some(repos) = repos() else { return };
        let (powershell, shell) = writes("ran.txt");
        let command = this_os(&powershell, &shell);
        run_setup(&repos.repo, &repos.worktree, "origin", Some(command), LIMIT).unwrap();
        let teardown_command =
            this_os("Set-Content -Path ../torn.txt -Value x", "echo x > ../torn.txt");
        let teardown = Teardown {
            command: Some(teardown_command),
            ..Teardown::default()
        };
        run_teardown(&repos.repo, &repos.worktree, teardown).unwrap();
        assert!(torn(&repos).is_some());
    }

    #[test]
    fn a_worktree_set_up_before_its_remote_was_kept_tears_down_from_origin() {
        let Some(repos) = repos() else { return };
        set_up_with_teardown(&repos);
        let git_dir = git_dir(&repos.worktree).unwrap();
        std::fs::remove_file(git_dir.join(SETUP_REMOTE)).unwrap();
        run_teardown(&repos.repo, &repos.worktree, no_teardown()).unwrap();
        assert!(torn(&repos).is_some());
    }

    #[test]
    fn a_teardown_with_the_remote_out_of_reach_runs_the_script_last_fetched() {
        let Some(repos) = repos() else { return };
        set_up_with_teardown(&repos);
        std::fs::rename(&repos.upstream, repos.upstream.with_file_name("gone")).unwrap();
        run_teardown(&repos.repo, &repos.worktree, no_teardown()).unwrap();
        assert!(torn(&repos).is_some());
    }

    #[test]
    fn a_failed_teardown_says_why_and_the_next_setup_runs_again() {
        let Some(repos) = repos() else { return };
        write_setup(
            &repos.upstream,
            "Add-Content -Path ../count.txt -Value one\n",
            "echo one >> ../count.txt\n",
        );
        write_teardown(&repos.upstream, "Write-Output 'compose down failed'\nexit 3\n", "echo 'compose down failed'\nexit 3\n");
        git(&repos.worktree, &["fetch", "-q", "origin"]);
        git(&repos.worktree, &["merge", "-q", "--ff-only", "origin/main"]);
        run_setup(&repos.repo, &repos.worktree, "origin", None, LIMIT).unwrap();
        let err = run_teardown(&repos.repo, &repos.worktree, no_teardown()).unwrap_err();
        let message = format!("{err:#}");
        assert!(message.starts_with(".codescope/teardown."), "{message}");
        assert!(message.contains("exited with 3: compose down failed"), "{message}");
        assert!(!message.contains("(see"), "its log goes with the worktree: {message}");
        assert!(err.downcast_ref::<ScriptFailed>().is_some_and(|failed| failed.log.is_none()));
        run_setup(&repos.repo, &repos.worktree, "origin", None, LIMIT).unwrap();
        let count = std::fs::read_to_string(repos.worktree.with_file_name("count.txt")).unwrap();
        assert_eq!(count.lines().count(), 2, "a torn-down worktree isn't set up anymore");
    }

    #[test]
    fn a_teardown_runs_once_until_the_next_setup() {
        let Some(repos) = repos() else { return };
        write_setup(&repos.upstream, "Set-Content -Path ran.txt -Value x\n", "echo x > ran.txt\n");
        write_teardown(
            &repos.upstream,
            "Add-Content -Path ../torn.txt -Value down\n",
            "echo down >> ../torn.txt\n",
        );
        run_setup(&repos.repo, &repos.worktree, "origin", None, LIMIT).unwrap();
        run_teardown(&repos.repo, &repos.worktree, no_teardown()).unwrap();
        run_teardown(&repos.repo, &repos.worktree, no_teardown()).unwrap();
        assert_eq!(torn(&repos).unwrap().lines().count(), 1, "a retried removal");
        run_setup(&repos.repo, &repos.worktree, "origin", None, LIMIT).unwrap();
        run_teardown(&repos.repo, &repos.worktree, no_teardown()).unwrap();
        assert_eq!(torn(&repos).unwrap().lines().count(), 2);
    }

    #[test]
    fn without_a_teardown_the_worktree_stays_set_up() {
        let Some(repos) = repos() else { return };
        write_setup(
            &repos.upstream,
            "Add-Content -Path ../count.txt -Value one\n",
            "echo one >> ../count.txt\n",
        );
        run_setup(&repos.repo, &repos.worktree, "origin", None, LIMIT).unwrap();
        run_teardown(&repos.repo, &repos.worktree, no_teardown()).unwrap();
        run_setup(&repos.repo, &repos.worktree, "origin", None, LIMIT).unwrap();
        let count = std::fs::read_to_string(repos.worktree.with_file_name("count.txt")).unwrap();
        assert_eq!(count.lines().count(), 1);
    }

    #[test]
    fn a_kept_remote_the_repository_doesn_t_have_counts_for_nothing() {
        let Some(repos) = repos() else { return };
        set_up_with_teardown(&repos);
        let git_dir = git_dir(&repos.worktree).unwrap();
        std::fs::write(git_dir.join(SETUP_REMOTE), "--upload-pack=evil").unwrap();
        run_teardown(&repos.repo, &repos.worktree, no_teardown()).unwrap();
        assert!(torn(&repos).is_some(), "it tore down from origin");
    }

    #[test]
    fn a_folder_that_is_no_worktree_gets_no_teardown() {
        let Some(repos) = repos() else { return };
        set_up_with_teardown(&repos);
        let folder = repos.repo.with_file_name("plain");
        std::fs::create_dir_all(folder.join(".codescope")).unwrap();
        std::fs::write(folder.join(SETUP_LOG), "set up").unwrap();
        run_teardown(&repos.repo, &folder, no_teardown()).unwrap();
        let inside = repos.repo.join("inside");
        std::fs::create_dir_all(inside.join(".codescope")).unwrap();
        std::fs::write(inside.join(SETUP_LOG), "set up").unwrap();
        run_teardown(&repos.repo, &inside, no_teardown()).unwrap();
        assert_eq!(torn(&repos), None);
        assert!(!repos.repo.with_file_name("torn.txt").exists());
    }

    #[test]
    fn a_teardown_that_hangs_is_stopped() {
        let Some(repos) = repos() else { return };
        write_setup(&repos.upstream, "Set-Content -Path ran.txt -Value x\n", "echo x > ran.txt\n");
        write_teardown(&repos.upstream, "Start-Sleep -Seconds 60\n", "sleep 60\n");
        run_setup(&repos.repo, &repos.worktree, "origin", None, LIMIT).unwrap();
        let started = Instant::now();
        let limit = Duration::from_secs(3);
        let err = run_teardown_within(&repos.repo, &repos.worktree, no_teardown(), limit)
            .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(30));
        let message = format!("{err:#}");
        assert!(message.contains("was stopped after 3 s"), "{message}");
    }
}
