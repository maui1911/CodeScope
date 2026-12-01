//! Why a dispatch's round couldn't start (#549): the line its card shows, the whole message for
//! its drawer, and whether the failure may pass on its own.

use std::fmt;
use std::path::PathBuf;

use super::setup::ScriptFailed;

/// A failed step that talks to a remote, so it may pass once the network is back. Shows the
/// error it wraps, as it is.
#[derive(Debug)]
pub struct Unreachable(anyhow::Error);

impl Unreachable {
    /// `err`, marked as a failure to reach a remote.
    pub fn mark(err: anyhow::Error) -> anyhow::Error {
        anyhow::Error::new(Unreachable(err))
    }
}

impl fmt::Display for Unreachable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

impl std::error::Error for Unreachable {}

/// Why a start failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartFailure {
    /// The line that says what went wrong, for the card and the toast.
    pub line: String,
    /// The whole message, for the item drawer.
    pub full: String,
    /// Set when the failed step may pass on its own: reaching a remote, or a create of the same
    /// worktree still in flight.
    pub transient: bool,
    /// The log of the setup, take or leave that failed.
    pub log: Option<PathBuf>,
}

impl StartFailure {
    /// A failure that needs a person.
    pub fn new(full: impl Into<String>) -> Self {
        let full = full.into();
        Self {
            line: failure_line(&full),
            full,
            transient: false,
            log: None,
        }
    }

    /// A failure that may pass on its own.
    pub fn transient(full: impl Into<String>) -> Self {
        Self {
            transient: true,
            ..Self::new(full)
        }
    }

    /// The failure `err` describes; transient when a step in it is [`Unreachable`].
    pub fn of(err: &anyhow::Error) -> Self {
        Self {
            transient: err.downcast_ref::<Unreachable>().is_some(),
            log: ScriptFailed::log_of(err).map(PathBuf::from),
            ..Self::new(format!("{err:#}"))
        }
    }
}

/// The line of `message` that says what went wrong. Of a failed git command that is the git
/// command and the last `fatal:` line of its output, or else its last `error:` or other line.
/// Any other message keeps its last line.
pub fn failure_line(message: &str) -> String {
    let Some((before, command, output)) = git_failure(message) else {
        return last_line(message).to_string();
    };
    let said = said_line(output);
    let line = if said.is_empty() { command } else { format!("{command}: {said}") };
    format!("{before}{line}")
}

/// What comes before a failed git command in `message`, the command's name with its
/// subcommand, and its output.
fn git_failure(message: &str) -> Option<(&str, String, &str)> {
    let start = git_command_start(message)?;
    let rest = &message[start..];
    let exited = rest.find(" exited ")?;
    let after = &rest[exited + " exited ".len()..];
    let code_end = after.find(": ").filter(|&end| is_exit_code(&after[..end]))?;
    let output = &after[code_end + 2..];
    Some((&message[..start], command_name(&rest[..exited]), output))
}

fn git_command_start(message: &str) -> Option<usize> {
    let first = message.lines().next()?;
    if first.starts_with("git ") {
        return Some(0);
    }
    first.find(": git ").map(|at| at + 2)
}

fn is_exit_code(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
}

/// `git` and up to two words of its subcommand, before its options and arguments.
fn command_name(command: &str) -> String {
    let subcommand = command
        .split_whitespace()
        .skip(1)
        .take_while(|word| {
            !word.starts_with('-') && word.chars().all(|c| c.is_ascii_lowercase() || c == '-')
        })
        .take(2);
    std::iter::once("git").chain(subcommand).collect::<Vec<_>>().join(" ")
}

fn said_line(output: &str) -> &str {
    let lines: Vec<&str> = output.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let last_with = |prefix: &str| lines.iter().rev().find_map(|line| line.strip_prefix(prefix));
    last_with("fatal: ")
        .or_else(|| last_with("error: "))
        .or_else(|| lines.last().copied())
        .unwrap_or_default()
}

fn last_line(message: &str) -> &str {
    message
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use anyhow::anyhow;

    use super::*;

    #[test]
    fn a_failed_checkout_shows_git_s_fatal_line_after_the_command() {
        let message = "git worktree add --no-track -B 523-gitea D:\\Dev\\x.worktrees\\523-gitea \
                       refs/remotes/origin/main exited 128: Preparing worktree (resetting branch \
                       '523-gitea'; was at 1a2b3c4)\n\
                       error: unable to create file src/app.rs: No space left on device\n\
                       error: unable to create file src/main.rs: No space left on device\n\
                       fatal: cannot create directory at 'src/app': No space left on device";
        assert_eq!(
            failure_line(message),
            "git worktree add: cannot create directory at 'src/app': No space left on device"
        );
    }

    #[test]
    fn git_s_last_error_line_stands_in_when_it_says_nothing_fatal() {
        let message = "git fetch --quiet origin +refs/heads/x:refs/remotes/origin/x exited 1: \
                       error: first\nerror: second\nhint: try again";
        assert_eq!(failure_line(message), "git fetch: second");
        let plain = "git merge --ff-only --quiet origin/main exited 1: Not possible to \
                     fast-forward";
        assert_eq!(failure_line(plain), "git merge: Not possible to fast-forward");
    }

    #[test]
    fn what_comes_before_the_git_command_stays() {
        let message = "bring D:\\x up to origin/main: git merge --ff-only --quiet origin/main \
                       exited 128: fatal: Not possible to fast-forward, aborting.";
        assert_eq!(
            failure_line(message),
            "bring D:\\x up to origin/main: git merge: Not possible to fast-forward, aborting."
        );
    }

    #[test]
    fn a_git_command_that_said_nothing_shows_only_the_command() {
        assert_eq!(failure_line("git config branch.x.remote origin exited 255: "), "git config");
        assert_eq!(failure_line("git ls-remote --symref origin HEAD exited -1: "), "git ls-remote");
    }

    #[test]
    fn any_other_message_keeps_its_last_line() {
        let setup = ".codescope/setup.ps1 exited with code 1: npm ERR! a · npm ERR! b (see \
                     .codescope/setup.log)";
        assert_eq!(failure_line(setup), setup);
        assert_eq!(failure_line("first\n\nlast\n"), "last");
        assert_eq!(failure_line("a git remote exited badly"), "a git remote exited badly");
    }

    #[test]
    fn a_step_that_couldn_t_reach_its_remote_may_pass() {
        let fetch = anyhow!("git fetch --quiet origin x exited 128: fatal: unable to access");
        let failure = StartFailure::of(&Unreachable::mark(fetch).context("set up the worktree"));
        assert!(failure.transient);
        assert_eq!(
            failure.full,
            "set up the worktree: git fetch --quiet origin x exited 128: fatal: unable to access"
        );
        assert_eq!(failure.line, "set up the worktree: git fetch: unable to access");
    }

    #[test]
    fn a_failed_script_s_start_failure_keeps_the_path_of_its_log() {
        let log = PathBuf::from("D:\\x\\.codescope\\take.log");
        let take = ScriptFailed {
            message: "The take command exited with 1: boom (see .codescope/take.log)".into(),
            log: Some(log.clone()),
        };
        let failure = StartFailure::of(&anyhow::Error::new(take).context("set up the worktree"));
        assert_eq!(failure.log, Some(log));
        let full = "set up the worktree: The take command exited with 1: boom (see \
                    .codescope/take.log)";
        assert_eq!(failure.full, full);
        assert_eq!(StartFailure::of(&anyhow!("D:\\x already exists")).log, None);
        assert_eq!(StartFailure::new("refused").log, None);
    }

    #[test]
    fn any_other_failed_step_needs_a_person() {
        let failure = StartFailure::of(&anyhow!("D:\\x already exists"));
        assert!(!failure.transient);
        assert_eq!(failure.line, "D:\\x already exists");
        assert!(StartFailure::transient("in flight").transient);
        assert!(!StartFailure::new("refused").transient);
    }
}
