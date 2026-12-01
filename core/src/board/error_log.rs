//! `board.log` (#607): a line for each error the board shows, so it can still be read once its
//! toast is gone or CodeScope restarted.

use std::fs::OpenOptions;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

/// How many bytes `board.log` holds before it moves to `board.prev.log`.
pub const SIZE_CAP: u64 = 1024 * 1024;

/// An error the board shows, as `board.log` keeps it.
#[derive(Debug, Clone, Copy)]
pub struct BoardError<'a> {
    /// The board's URL; the host's for an error that is no one board's, and the item's id for an
    /// item whose board is gone.
    pub board: &'a str,
    /// The item's number; `None` for an error of the board itself.
    pub number: Option<u32>,
    /// What failed, as the toast's title or the card's line says it.
    pub what: &'a str,
    /// The whole message, not the excerpt a card or a toast shows.
    pub message: &'a str,
    /// The log of the setup, take, leave or teardown that failed, while it is there to read.
    pub log: Option<&'a Path>,
}

impl BoardError<'_> {
    /// Its line in `board.log`, stamped `at`, newline included.
    pub fn line(&self, at: &str) -> String {
        let mut line = format!("{at} {}", self.board);
        if let Some(number) = self.number {
            line.push_str(&format!(" #{number}"));
        }
        line.push(' ');
        line.push_str(self.what);
        let message = one_line(self.message);
        if !message.is_empty() {
            line.push_str(": ");
            line.push_str(&message);
        }
        if let Some(log) = self.log {
            line.push_str(&format!(" · log: {}", log.display()));
        }
        line.push('\n');
        line
    }
}

/// How a read CodeScope repeats changed, for `board.log`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadChange<'a> {
    /// It failed after it read well, with this message.
    Failing(&'a str),
    /// It read well after it failed.
    ReadsAgain,
}

/// The change from a read that `failed_before` to its result `now`; `None` while it keeps
/// failing or keeps reading well.
pub fn read_change(failed_before: bool, now: Result<(), &str>) -> Option<ReadChange<'_>> {
    match now {
        Err(message) if !failed_before => Some(ReadChange::Failing(message)),
        Ok(()) if failed_before => Some(ReadChange::ReadsAgain),
        _ => None,
    }
}

fn one_line(message: &str) -> String {
    let lines: Vec<&str> =
        message.split(['\r', '\n']).map(str::trim).filter(|line| !line.is_empty()).collect();
    lines.join(" · ")
}

/// Append `error` to the log at `path`, stamped now in UTC, under [`SIZE_CAP`].
pub fn write(path: &Path, error: &BoardError<'_>) -> io::Result<()> {
    append(path, &error.line(&crate::time::now_iso8601()), SIZE_CAP)
}

/// Append `line` to the log at `path`, making its folder. A log of `cap` bytes or more moves to
/// [`previous`] first, in place of the one there.
pub fn append(path: &Path, line: &str, cap: u64) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    if std::fs::metadata(path).is_ok_and(|meta| meta.len() >= cap) {
        let _ = std::fs::rename(path, previous(path));
    }
    options().create(true).append(true).open(path)?.write_all(line.as_bytes())
}

/// Where the log at `path` moves once it reached its cap: `board.prev.log` beside `board.log`.
pub fn previous(path: &Path) -> PathBuf {
    path.with_extension("prev.log")
}

#[cfg(unix)]
fn options() -> OpenOptions {
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut options = OpenOptions::new();
    options.mode(0o600);
    options
}

#[cfg(not(unix))]
fn options() -> OpenOptions {
    OpenOptions::new()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use tempfile::TempDir;

    use super::*;

    fn take_failed<'a>(log: Option<&'a Path>) -> BoardError<'a> {
        BoardError {
            board: "https://github.com/orgs/acme/projects/9",
            number: Some(605),
            what: "Couldn't start #605",
            message: "The take command exited with 1: | ~~~~ (see .codescope/take.log)",
            log,
        }
    }

    #[test]
    fn a_line_says_when_which_board_which_item_what_failed_and_the_whole_message() {
        assert_eq!(
            take_failed(None).line("2026-12-01T15:11:46Z"),
            "2026-12-01T15:11:46Z https://github.com/orgs/acme/projects/9 #605 Couldn't start \
             #605: The take command exited with 1: | ~~~~ (see .codescope/take.log)\n"
        );
    }

    #[test]
    fn a_failed_script_s_line_ends_with_the_path_of_its_log() {
        let log = PathBuf::from("D:/x.worktrees/605-a/.codescope/take.log");
        let line = take_failed(Some(&log)).line("2026-12-01T15:11:46Z");
        let end = "(see .codescope/take.log) · log: D:/x.worktrees/605-a/.codescope/take.log\n";
        assert!(line.ends_with(end), "{line}");
    }

    #[test]
    fn an_error_of_the_board_itself_has_no_item_number() {
        let error = BoardError {
            board: "https://github.com/users/me/projects/2",
            number: None,
            what: "Couldn't read the board",
            message: "gh: HTTP 502",
            log: None,
        };
        assert_eq!(
            error.line("2026-12-01T15:11:46Z"),
            "2026-12-01T15:11:46Z https://github.com/users/me/projects/2 Couldn't read the \
             board: gh: HTTP 502\n"
        );
    }

    #[test]
    fn a_message_of_several_lines_stays_on_one() {
        let error = BoardError {
            message: "git fetch exited 128:\r\n  error: first\n\n\rfatal: second  \n",
            ..take_failed(None)
        };
        let line = error.line("2026-12-01T15:11:46Z");
        let end = "#605: git fetch exited 128: · error: first · fatal: second\n";
        assert!(line.ends_with(end), "{line}");
        assert_eq!(line.matches('\n').count(), 1);
    }

    #[test]
    fn an_error_without_a_message_says_only_what_failed() {
        let error = BoardError {
            message: " \n",
            ..take_failed(None)
        };
        let line = error.line("2026-12-01T15:11:46Z");
        assert!(line.ends_with("#605 Couldn't start #605\n"), "{line}");
    }

    #[test]
    fn a_read_is_logged_when_it_starts_failing_and_when_it_reads_again() {
        assert_eq!(read_change(false, Err("HTTP 502")), Some(ReadChange::Failing("HTTP 502")));
        assert_eq!(read_change(true, Err("HTTP 401")), None, "not on every poll");
        assert_eq!(read_change(true, Ok(())), Some(ReadChange::ReadsAgain));
        assert_eq!(read_change(false, Ok(())), None);
    }

    #[test]
    fn lines_are_appended_to_the_log_and_its_folder_is_made() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("state").join("board.log");
        append(&path, "first\n", 1024).unwrap();
        append(&path, "second\n", 1024).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first\nsecond\n");
        assert!(!previous(&path).exists());
    }

    #[test]
    fn a_log_that_reached_its_cap_moves_to_board_prev_log_and_starts_again() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("board.log");
        let prev = dir.path().join("board.prev.log");
        assert_eq!(previous(&path), prev);
        std::fs::write(&prev, "oldest\n").unwrap();
        append(&path, "0123456789\n", 12).unwrap();
        append(&path, "under\n", 12).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "0123456789\nunder\n");
        append(&path, "over\n", 12).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "over\n");
        assert_eq!(std::fs::read_to_string(&prev).unwrap(), "0123456789\nunder\n");
    }
}
