//! The setup command (ADR-0027): a dispatch's new worktree runs the repository's own setup
//! script, as the remote's default branch has it, or else the project's setup command, before
//! its session gets the task. A pool worktree (ADR-0033) runs it again only once what it
//! depends on changed. Its counterpart, the teardown, runs the same way right before a worktree
//! where a setup ran is removed (ADR-0037).

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};

use super::dispatch::{
    exclude_handover_files, fetch_branch_head, linked_part, remote_default_branch,
};
use crate::git::run_git;
use crate::process::no_window_command;

/// The setup script this OS runs, relative to the repository.
#[cfg(windows)]
pub const SETUP_SCRIPT: &str = ".codescope/setup.ps1";
/// The setup script this OS runs, relative to the repository.
#[cfg(not(windows))]
pub const SETUP_SCRIPT: &str = ".codescope/setup.sh";
/// Where the setup's output goes, relative to the worktree.
pub const SETUP_LOG: &str = ".codescope/setup.log";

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
const TEARDOWN_COPY: &str = ".codescope/.teardown.ps1";
#[cfg(not(windows))]
const TEARDOWN_COPY: &str = ".codescope/.teardown.sh";
// Windows PowerShell 5.1 reads a script without a BOM in the ANSI code page.
#[cfg(windows)]
const COMMAND_ENCODING_MARK: &str = "\u{feff}";
#[cfg(not(windows))]
const COMMAND_ENCODING_MARK: &str = "";
const SETUP_DONE: &str = "codescope-setup-done";
const SETUP_REMOTE: &str = "codescope-setup-remote";
const TORN_DOWN: &str = "codescope-torn-down";
const SETUP_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const TEARDOWN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const SETUP_POLL: Duration = Duration::from_millis(200);
const TAIL_LINES: usize = 2;
const TAIL_LINE_CHARS: usize = 200;
const TAIL_BYTES: u64 = 64 * 1024;

static RUNNING: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Run the setup script of `remote`'s default branch in the new `worktree` of `repo`, or the
/// project's `command` when that branch has none, with the output in [`SETUP_LOG`]; nothing when
/// neither is there or this worktree already ran that same one at its current commit. An error
/// says why it failed.
pub fn run_setup(repo: &Path, worktree: &Path, remote: &str, command: Option<&str>) -> Result<()> {
    run_setup_within(repo, worktree, remote, command, None, SETUP_TIMEOUT)
}

/// What a setup in a pool worktree (ADR-0033) depends on.
#[derive(Debug, Clone, Copy)]
pub struct PoolSetup<'a> {
    /// The pool worktree's number, which the script gets as `CODESCOPE_POOL_INDEX`.
    pub index: u32,
    /// Files and folders, relative to the repository, whose change at the worktree's commit
    /// runs the setup again.
    pub inputs: &'a [String],
}

/// Run the setup as [`run_setup`] does, in a pool worktree: again only once the script, the
/// command or one of `pool`'s inputs at the worktree's commit changed, or the last one failed.
pub fn run_pool_setup(
    repo: &Path,
    worktree: &Path,
    remote: &str,
    command: Option<&str>,
    pool: PoolSetup<'_>,
) -> Result<()> {
    run_setup_within(repo, worktree, remote, command, Some(pool), SETUP_TIMEOUT)
}

/// What a teardown goes by besides its worktree; each part may be left out.
#[derive(Debug, Clone, Copy, Default)]
pub struct Teardown<'a> {
    /// The remote whose default branch has the script; left out, the one the setup ran from.
    pub remote: Option<&'a str>,
    /// The project's teardown command, for a default branch without a teardown script.
    pub command: Option<&'a str>,
    /// The pool worktree's number (ADR-0033), which the script gets as `CODESCOPE_POOL_INDEX`.
    pub pool_index: Option<u32>,
}

/// Run the teardown script of the remote's default branch in `worktree` of `repo` before it is
/// removed, or the project's command when that branch has none, with the output in
/// [`TEARDOWN_LOG`]; nothing in a worktree where no setup ran. Out of reach, the remote's
/// default branch as last fetched counts. Afterwards the worktree counts as not set up, so a
/// setup runs there again. Stopped after 5 minutes; an error says why it failed.
pub fn run_teardown(repo: &Path, worktree: &Path, teardown: Teardown<'_>) -> Result<()> {
    run_teardown_within(repo, worktree, teardown, TEARDOWN_TIMEOUT)
}

/// Stop every setup or teardown still running, with all it started; for when CodeScope quits.
pub fn stop_running_setups() {
    let running = std::mem::take(&mut *RUNNING.lock().unwrap_or_else(PoisonError::into_inner));
    for pid in running {
        stop_tree_of(pid);
    }
}

/// The files of the setup or the teardown.
struct Hook {
    script: &'static str,
    copy: &'static str,
    log: &'static str,
    command: &'static str,
    /// Whether the log is still there to read once it ran; a teardown's goes with its worktree.
    log_stays: bool,
}

const SETUP: Hook = Hook {
    script: SETUP_SCRIPT,
    copy: SETUP_COPY,
    log: SETUP_LOG,
    command: "the setup command",
    log_stays: true,
};

const TEARDOWN: Hook = Hook {
    script: TEARDOWN_SCRIPT,
    copy: TEARDOWN_COPY,
    log: TEARDOWN_LOG,
    command: "the teardown command",
    log_stays: false,
};

enum Source {
    Script { blob: String },
    Command(String),
}

impl Source {
    /// The script `hook` has on the default branch at `base`, or else `command`; `None` when
    /// neither is there.
    fn at(repo: &Path, base: &str, hook: &Hook, command: Option<&str>) -> Result<Option<Self>> {
        let command = command.map(str::trim).filter(|command| !command.is_empty());
        Ok(match (script_at(repo, base, hook.script)?, command) {
            (Some(blob), _) => Some(Source::Script { blob }),
            (None, Some(command)) => Some(Source::Command(command.to_string())),
            (None, None) => None,
        })
    }

    fn name(&self, hook: &Hook) -> &'static str {
        match self {
            Source::Script { .. } => hook.script,
            Source::Command(_) => hook.command,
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

fn run_setup_within(
    repo: &Path,
    worktree: &Path,
    remote: &str,
    command: Option<&str>,
    pool: Option<PoolSetup<'_>>,
    limit: Duration,
) -> Result<()> {
    let default_branch = remote_default_branch(repo, remote)?;
    let base = fetch_branch_head(repo, remote, &default_branch)?;
    let Some(setup) = Source::at(repo, &base, &SETUP, command)? else {
        return Ok(());
    };
    let git_dir = git_dir(worktree)?;
    let done = git_dir.join(SETUP_DONE);
    let ran_for = match pool {
        Some(pool) => setup.ran_for(&inputs_at_head(worktree, pool.inputs)),
        None => {
            let head = run_git(worktree, &["rev-parse", "HEAD"])?.stdout;
            setup.ran_for(String::from_utf8_lossy(&head).trim())
        }
    };
    if std::fs::read_to_string(&done).is_ok_and(|ran| ran.trim() == ran_for) {
        return Ok(());
    }
    // The teardown takes its script from this remote too, and runs again after this setup.
    let _ = std::fs::write(git_dir.join(SETUP_REMOTE), remote);
    let _ = std::fs::remove_file(git_dir.join(TORN_DOWN));
    run_hook(repo, worktree, &setup, &SETUP, pool.map(|pool| pool.index), limit)?;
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
    let Some(source) = Source::at(repo, &base, &TEARDOWN, teardown.command)? else {
        return Ok(());
    };
    // A worktree set up by an older build excludes the setup's files but not these.
    exclude_handover_files(worktree)?;
    let _ = std::fs::remove_file(git_dir.join(SETUP_DONE));
    // Once, whatever it did: a removal that fails after it doesn't run it again on each retry.
    let ran = run_hook(repo, worktree, &source, &TEARDOWN, teardown.pool_index, limit);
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

/// Run `source` in `worktree` from a copy at `hook`'s copy path, with the output in its log.
fn run_hook(
    repo: &Path,
    worktree: &Path,
    source: &Source,
    hook: &Hook,
    pool_index: Option<u32>,
    limit: Duration,
) -> Result<()> {
    let script = source.text(repo)?;
    let (copy, mut file) = create_fresh(worktree, hook.copy)?;
    let written = file
        .write_all(&script)
        .with_context(|| format!("write {}", copy.display()));
    drop(file);
    let name = source.name(hook);
    let ran = written
        .and_then(|()| run_script(repo, worktree, &copy, hook.log, name, pool_index, limit));
    let _ = std::fs::remove_file(&copy);
    match ran? {
        Ran::Exited(status) if status.success() => Ok(()),
        Ran::Exited(status) => Err(failed(worktree, hook, name, &exit_text(status))),
        Ran::Stopped => {
            let what = format!("was stopped after {}", duration(limit));
            Err(failed(worktree, hook, name, &what))
        }
    }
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
    pool_index: Option<u32>,
    limit: Duration,
) -> Result<Ran> {
    let (_, output) = create_fresh(worktree, log)?;
    let mut child = spawn_script(script, name, |command| {
        if let Some(index) = pool_index {
            command.env("CODESCOPE_POOL_INDEX", index.to_string());
        }
        command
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

fn failed(worktree: &Path, hook: &Hook, name: &str, what: &str) -> anyhow::Error {
    let log = match linked_part(worktree, hook.log) {
        Some(_) => String::new(),
        None => log_tail(&worktree.join(hook.log)),
    };
    let lines: Vec<String> = log
        .lines()
        .map(|line| plain(line).trim().to_string())
        .filter(|line| !line.is_empty())
        .map(|line| shortened(&line))
        .collect();
    let tail = lines[lines.len().saturating_sub(TAIL_LINES)..].join(" · ");
    let tail = if tail.is_empty() { String::new() } else { format!(": {tail}") };
    let name = sentence(name);
    let see = if hook.log_stays { format!(" (see {})", hook.log) } else { String::new() };
    anyhow!("{name} {what}{tail}{see}")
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
        run_setup(&repos.repo, &repos.worktree, "origin", None).unwrap();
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
        run_setup(&repos.repo, &repos.worktree, "origin", None).unwrap();
        assert!(ran(&repos, "ran.txt").is_some());
    }

    #[test]
    fn a_worktree_path_with_quotes_runs_only_the_script() {
        let Some(repos) = repos_in("462-x’; Set-Content hacked.txt 1; ’'") else {
            return;
        };
        let (powershell, shell) = writes("ran.txt");
        write_setup(&repos.upstream, &powershell, &shell);
        run_setup(&repos.repo, &repos.worktree, "origin", None).unwrap();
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
        run_setup(&repos.repo, &repos.worktree, "origin", None).unwrap();
        git(&repos.upstream, &["commit", "--allow-empty", "-m", "later", "-q"]);
        git(&repos.worktree, &["fetch", "-q", "origin"]);
        git(&repos.worktree, &["merge", "-q", "--ff-only", "origin/main"]);
        run_setup(&repos.repo, &repos.worktree, "origin", None).unwrap();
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
        let err = run_setup(&repos.repo, &repos.worktree, "origin", None).unwrap_err();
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
        let err = run_setup(&repos.repo, &repos.worktree, "origin", None).unwrap_err();
        assert!(format!("{err:#}").contains("is a link"), "{err:#}");
        assert!(!repos.worktree.join(SETUP_LOG).exists());
    }

    #[test]
    fn a_failing_command_fails_the_setup_without_an_exit() {
        let Some(repos) = repos() else { return };
        let powershell = "Get-Item no-such-file\nSet-Content -Path ran.txt -Value x\n";
        let shell = "ls no-such-file\necho x > ran.txt\n";
        write_setup(&repos.upstream, powershell, shell);
        let err = run_setup(&repos.repo, &repos.worktree, "origin", None).unwrap_err();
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
        assert!(run_setup(&repos.repo, &repos.worktree, "origin", None).is_err());
    }

    #[test]
    fn a_setup_that_succeeded_runs_again_only_for_a_changed_script() {
        let Some(repos) = repos() else { return };
        let once = ("Add-Content -Path count.txt -Value one\n", "echo one >> count.txt\n");
        write_setup(&repos.upstream, once.0, once.1);
        run_setup(&repos.repo, &repos.worktree, "origin", None).unwrap();
        run_setup(&repos.repo, &repos.worktree, "origin", None).unwrap();
        assert_eq!(lines_in(&repos, "count.txt"), 1);
        let changed = ("Add-Content -Path count.txt -Value two\n", "echo two >> count.txt\n");
        write_setup(&repos.upstream, changed.0, changed.1);
        run_setup(&repos.repo, &repos.worktree, "origin", None).unwrap();
        assert_eq!(lines_in(&repos, "count.txt"), 2);
    }

    #[test]
    fn a_pool_worktree_runs_its_setup_again_only_for_a_changed_input_or_script() {
        let Some(repos) = repos_in("pool-2") else { return };
        let counts = (
            "Add-Content -Path count.txt -Value $env:CODESCOPE_POOL_INDEX\n",
            "echo \"$CODESCOPE_POOL_INDEX\" >> count.txt\n",
        );
        write_setup(&repos.upstream, counts.0, counts.1);
        let inputs = ["Cargo.lock".to_string(), "schema/".to_string()];
        let pool = PoolSetup {
            index: 2,
            inputs: &inputs,
        };
        let commit = |file: &str, text: &str| {
            let path = repos.worktree.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            git(&repos.worktree, &["add", file]);
            git(&repos.worktree, &["commit", "-q", "-m", file]);
        };
        let set_up = || run_pool_setup(&repos.repo, &repos.worktree, "origin", None, pool);

        set_up().unwrap();
        assert_eq!(ran(&repos, "count.txt").unwrap().trim(), "2");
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

    #[test]
    fn a_setup_outside_a_pool_gets_no_pool_index() {
        let Some(repos) = repos() else { return };
        let writes_index = (
            "Set-Content -Path index.txt -Value \"[$env:CODESCOPE_POOL_INDEX]\"\n",
            "echo \"[$CODESCOPE_POOL_INDEX]\" > index.txt\n",
        );
        write_setup(&repos.upstream, writes_index.0, writes_index.1);
        run_setup(&repos.repo, &repos.worktree, "origin", None).unwrap();
        assert_eq!(ran(&repos, "index.txt").unwrap().trim(), "[]");
    }

    #[test]
    fn a_long_log_line_is_cut_short_in_the_error() {
        let Some(repos) = repos() else { return };
        let powershell = "Write-Output ('x' * 5000)\nexit 1\n";
        let shell = "awk 'BEGIN { while (n++ < 5000) printf \"x\"; print \"\" }'\nexit 1\n";
        write_setup(&repos.upstream, powershell, shell);
        let err = run_setup(&repos.repo, &repos.worktree, "origin", None).unwrap_err();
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
        run_setup(&repos.repo, &repos.worktree, "origin", None).unwrap();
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
        run_setup(&repos.repo, &repos.worktree, "origin", Some(command)).unwrap();
        let project = repos.repo.to_string_lossy();
        assert_eq!(ran(&repos, "ran.txt").as_deref(), Some(project.as_ref()));
        assert!(!repos.worktree.join(SETUP_COPY).exists(), "its copy is gone");
    }

    #[test]
    fn a_command_runs_again_only_once_it_changed() {
        let Some(repos) = repos() else { return };
        let one = this_os("Add-Content -Path count.txt -Value one", "echo one >> count.txt");
        run_setup(&repos.repo, &repos.worktree, "origin", Some(one)).unwrap();
        run_setup(&repos.repo, &repos.worktree, "origin", Some(one)).unwrap();
        assert_eq!(lines_in(&repos, "count.txt"), 1);
        let two = this_os("Add-Content -Path count.txt -Value two", "echo two >> count.txt");
        run_setup(&repos.repo, &repos.worktree, "origin", Some(two)).unwrap();
        assert_eq!(lines_in(&repos, "count.txt"), 2);
    }

    #[test]
    fn the_default_branch_s_script_runs_instead_of_the_command() {
        let Some(repos) = repos() else { return };
        let (powershell, shell) = writes("script.txt");
        write_setup(&repos.upstream, &powershell, &shell);
        let (powershell, shell) = writes("command.txt");
        let command = this_os(&powershell, &shell);
        run_setup(&repos.repo, &repos.worktree, "origin", Some(command)).unwrap();
        assert!(ran(&repos, "script.txt").is_some());
        assert_eq!(ran(&repos, "command.txt"), None);
    }

    #[test]
    fn a_failed_command_says_it_was_the_command() {
        let Some(repos) = repos() else { return };
        let command = this_os("Write-Output 'no node here'; exit 4", "echo 'no node here'; exit 4");
        let err = run_setup(&repos.repo, &repos.worktree, "origin", Some(command)).unwrap_err();
        let message = format!("{err:#}");
        let expected = "The setup command exited with 4: no node here";
        assert!(message.starts_with(expected), "{message}");
    }

    #[test]
    fn a_blank_command_runs_nothing() {
        let Some(repos) = repos() else { return };
        run_setup(&repos.repo, &repos.worktree, "origin", Some(" \n ")).unwrap();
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
        run_setup(&repos.repo, &repos.worktree, "origin", None).unwrap();
        assert!(!repos.worktree.join(SETUP_LOG).exists());
    }

    #[test]
    fn a_failed_setup_says_why_with_the_end_of_its_log() {
        let Some(repos) = repos() else { return };
        let powershell = "Write-Output 'installing'\nWrite-Output 'no node here'\nexit 3\n";
        let shell = "echo installing\necho 'no node here'\nexit 3\n";
        write_setup(&repos.upstream, powershell, shell);
        let err = run_setup(&repos.repo, &repos.worktree, "origin", None).unwrap_err();
        let message = format!("{err:#}");
        assert!(message.contains("exited with 3"), "{message}");
        assert!(message.contains("installing · no node here"), "{message}");
        assert!(message.contains(SETUP_LOG), "{message}");
        assert!(run_setup(&repos.repo, &repos.worktree, "origin", None).is_err(), "it runs again");
        let (powershell, shell) = writes("ran.txt");
        write_setup(&repos.upstream, &powershell, &shell);
        run_setup(&repos.repo, &repos.worktree, "origin", None).unwrap();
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
        run_setup(&repos.repo, &repos.worktree, "origin", None).unwrap();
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
        run_setup(&repos.repo, &repos.worktree, "origin", Some(this_os(&powershell, &shell)))
            .unwrap();
        let command =
            this_os("Set-Content -Path ../torn.txt -Value x", "echo x > ../torn.txt");
        let teardown = Teardown {
            command: Some(command),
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
        run_setup(&repos.repo, &repos.worktree, "origin", None).unwrap();
        let err = run_teardown(&repos.repo, &repos.worktree, no_teardown()).unwrap_err();
        let message = format!("{err:#}");
        assert!(message.starts_with(".codescope/teardown."), "{message}");
        assert!(message.contains("exited with 3: compose down failed"), "{message}");
        assert!(!message.contains("(see"), "its log goes with the worktree: {message}");
        run_setup(&repos.repo, &repos.worktree, "origin", None).unwrap();
        let count = std::fs::read_to_string(repos.worktree.with_file_name("count.txt")).unwrap();
        assert_eq!(count.lines().count(), 2, "a torn-down worktree isn't set up anymore");
    }

    #[test]
    fn a_pool_worktree_s_teardown_gets_its_pool_index() {
        let Some(repos) = repos() else { return };
        write_setup(&repos.upstream, "Set-Content -Path ran.txt -Value x\n", "echo x > ran.txt\n");
        write_teardown(
            &repos.upstream,
            "Set-Content -NoNewline -Path ../torn.txt -Value $env:CODESCOPE_POOL_INDEX\n",
            "printf '%s' \"$CODESCOPE_POOL_INDEX\" > ../torn.txt\n",
        );
        let pool = PoolSetup { index: 2, inputs: &[] };
        run_pool_setup(&repos.repo, &repos.worktree, "origin", None, pool).unwrap();
        let teardown = Teardown {
            pool_index: Some(2),
            ..Teardown::default()
        };
        run_teardown(&repos.repo, &repos.worktree, teardown).unwrap();
        assert_eq!(torn(&repos).as_deref(), Some("2"));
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
        run_setup(&repos.repo, &repos.worktree, "origin", None).unwrap();
        run_teardown(&repos.repo, &repos.worktree, no_teardown()).unwrap();
        run_teardown(&repos.repo, &repos.worktree, no_teardown()).unwrap();
        assert_eq!(torn(&repos).unwrap().lines().count(), 1, "a retried removal");
        run_setup(&repos.repo, &repos.worktree, "origin", None).unwrap();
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
        run_setup(&repos.repo, &repos.worktree, "origin", None).unwrap();
        run_teardown(&repos.repo, &repos.worktree, no_teardown()).unwrap();
        run_setup(&repos.repo, &repos.worktree, "origin", None).unwrap();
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
        run_setup(&repos.repo, &repos.worktree, "origin", None).unwrap();
        let started = Instant::now();
        let limit = Duration::from_secs(3);
        let err = run_teardown_within(&repos.repo, &repos.worktree, no_teardown(), limit)
            .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(30));
        let message = format!("{err:#}");
        assert!(message.contains("was stopped after 3 s"), "{message}");
    }
}
