//! The owner's side of a bot's memory (`docs/bots/README.md` §5.7, `host-api.md` §3): what it
//! holds, the commits that changed it, the revert of one, and the changes a tainted case left
//! waiting, accepted or rejected.

use anyhow::Result;
use codescope_bots_proto::api::{
    MemoryCommit, MemoryFact, MemoryFile, MemoryHistory, MemoryView, PendingChange, PendingResult,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;

use super::{Kind, Outcome, Writer, parse, pending_ref};
use crate::cases;
use crate::git::{Author, Change, Git};
use crate::store::{self, case_ref, parse_ref, wake_ref};
use crate::time::{Millis, rfc3339};

/// The most commits the history lists.
pub const HISTORY_MAX: usize = 50;

/// The most diff lines a commit of the history shows.
const DIFF_LINES: usize = 40;

/// The paths of a bot's memory in the bots repo: `MEMORY.md` and the folder `memory`.
fn paths(bot: &str) -> [String; 2] {
    [format!("bots/{bot}/MEMORY.md"), format!("bots/{bot}/memory")]
}

/// Whether `path`, from the repo's root, is one of `bot`'s memory files, as the bots repo's sync
/// takes a commit of the host's: so a revert the host commits syncs like any memory commit.
fn is_memory(bot: &str, path: &str) -> bool {
    crate::sync::is_memory(path) && path.starts_with(&format!("bots/{bot}/"))
}

/// A bot's memory files at `HEAD` and the changes held for the owner.
pub fn view(conn: &Connection, git: &Git, bot: &str) -> Result<MemoryView> {
    let head = git.head()?;
    let [main, folder] = paths(bot);
    let mut topics: Vec<String> = git
        .files(&head, &folder)?
        .into_iter()
        .filter(|path| {
            path.strip_prefix(&format!("{folder}/"))
                .is_some_and(|name| !name.contains('/') && name.ends_with(".md"))
        })
        .collect();
    topics.sort();
    let mut files = Vec::new();
    for path in std::iter::once(main).chain(topics) {
        let Some(content) = git.read(&head, &path)? else {
            continue;
        };
        let facts = content
            .lines()
            .filter_map(parse)
            .map(|fact| MemoryFact {
                text: fact.text.to_string(),
                date: fact.date.map(str::to_string),
                source: fact.source.map(str::to_string),
            })
            .collect();
        let file = path.strip_prefix(&format!("bots/{bot}/")).unwrap_or(&path).to_string();
        files.push(MemoryFile { file, facts, lines: content.lines().count() });
    }
    let mut statement = conn.prepare(
        "SELECT id, change, file, fact, case_id, wake_id, at FROM memory_pending
         WHERE bot = ?1 AND status = 'pending' ORDER BY id",
    )?;
    let pending = statement
        .query_map([bot], |row| {
            Ok(PendingChange {
                id: pending_ref(row.get(0)?),
                change: row.get(1)?,
                file: row.get(2)?,
                fact: row.get(3)?,
                case: case_ref(row.get(4)?),
                wake: wake_ref(row.get(5)?),
                at: rfc3339(row.get(6)?),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(MemoryView { files, pending })
}

/// The value of the message line `key: value`, if `message` has one.
fn trailer(message: &str, key: &str) -> Option<String> {
    message.lines().find_map(|line| {
        line.strip_prefix(key)?.strip_prefix(": ").map(|value| value.trim().to_string())
    })
}

/// The newest commits that changed a bot's memory, each with its lines added and removed.
pub fn history(git: &Git, bot: &str) -> Result<MemoryHistory> {
    let head = git.head()?;
    let [main, folder] = paths(bot);
    let watched = [main.as_str(), folder.as_str()];
    let mut commits = Vec::new();
    for commit in git.log(&head, &watched, HISTORY_MAX)? {
        let info = git.info(&commit)?;
        let patch = git.patch(&[&commit], &watched)?;
        let diff = patch
            .lines()
            .filter(|line| {
                let changed = (line.starts_with('+') && !line.starts_with("+++"))
                    || (line.starts_with('-') && !line.starts_with("---"));
                changed && !line[1..].trim().is_empty()
            })
            .take(DIFF_LINES)
            .map(str::to_string)
            .collect();
        let message = &info.message;
        let changed = git.changed(&commit)?;
        let revertible = info.parents == 1 && changed.iter().all(|path| is_memory(bot, path));
        commits.push(MemoryCommit {
            commit,
            at: rfc3339(info.at),
            author: info.author_name.clone(),
            subject: message.lines().next().unwrap_or_default().to_string(),
            case: trailer(message, "Case"),
            wake: trailer(message, "Wake"),
            by: trailer(message, "By").or_else(|| trailer(message, "Accepted-By")),
            reverts: trailer(message, "Reverts"),
            reverted_by: None,
            revertible,
            diff,
        });
    }
    let reverts: Vec<(String, String)> = commits
        .iter()
        .filter_map(|c| c.reverts.clone().map(|reverted| (reverted, c.commit.clone())))
        .collect();
    for (reverted, by) in reverts {
        if let Some(commit) = commits.iter_mut().find(|c| c.commit == reverted) {
            commit.reverted_by = Some(by);
        }
    }
    Ok(MemoryHistory { commits })
}

/// What reverting a memory commit came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reverted {
    /// Committed, as this commit.
    Done(String),
    /// No such commit up to `HEAD`.
    Missing,
    /// It is a merge, or changes more than this bot's memory.
    NotMemory,
    /// A later commit changed this line, which the revert would drop.
    Touched(String),
    /// Memory already is as it was before that commit.
    Unchanged,
}

/// `text` as lines without their ends.
fn lines(text: &str) -> Vec<&str> {
    text.lines().collect()
}

/// The lines `after` holds and `before` does not, and those `before` held and `after` does not,
/// counted: a line twice in `after` and once in `before` is added once.
fn line_changes<'a>(before: &[&'a str], after: &[&'a str]) -> (Vec<&'a str>, Vec<&'a str>) {
    let mut left = before.to_vec();
    let mut added = Vec::new();
    for line in after {
        match left.iter().position(|l| l == line) {
            Some(at) => {
                left.remove(at);
            }
            None => added.push(*line),
        }
    }
    (added, left)
}

/// Reverts memory commit `commit` of `bot` on top of `HEAD`: the lines it added go, the lines it
/// dropped come back at the end of their file. Refuses when a later commit changed a line it
/// added, so no later change is undone with it.
pub fn revert(git: &Git, bot: &str, commit: &str, via: &str, now: Millis) -> Result<Reverted> {
    let named = (7..=64).contains(&commit.len()) && commit.bytes().all(|b| b.is_ascii_hexdigit());
    if !named {
        return Ok(Reverted::Missing);
    }
    let _writing = git.writing();
    let head = git.head()?;
    let Some(full) = git.resolve(commit)? else {
        return Ok(Reverted::Missing);
    };
    if !git.is_ancestor(&full, &head)? {
        return Ok(Reverted::Missing);
    }
    let info = git.info(&full)?;
    let changed = git.changed(&full)?;
    if info.parents != 1 || changed.is_empty() || !changed.iter().all(|p| is_memory(bot, p)) {
        return Ok(Reverted::NotMemory);
    }
    if git.find(&format!("Reverts: {full}"))?.is_some() {
        return Ok(Reverted::Unchanged);
    }
    let parent = format!("{full}^");
    let mut edits = Vec::new();
    for path in &changed {
        let before = git.read(&parent, path)?.unwrap_or_default();
        let after = git.read(&full, path)?.unwrap_or_default();
        let current = git.read(&head, path)?.unwrap_or_default();
        let (added, dropped) = line_changes(&lines(&before), &lines(&after));
        let mut kept = lines(&current);
        for line in added {
            let Some(at) = kept.iter().position(|l| *l == line) else {
                return Ok(Reverted::Touched(line.to_string()));
            };
            kept.remove(at);
        }
        for line in dropped {
            if !kept.contains(&line) {
                kept.push(line);
            }
        }
        if kept != lines(&current) {
            let mut content = kept.join("\n");
            if !content.is_empty() {
                content.push('\n');
            }
            edits.push((path.clone(), content));
        }
    }
    if edits.is_empty() {
        return Ok(Reverted::Unchanged);
    }
    let subject = info.message.lines().next().unwrap_or_default();
    let message = format!(
        "memory({bot}): revert {}\n\n    {subject}\n\nReverts: {full}\nBy: {via}\n",
        &full[..12]
    );
    let author = Author { name: "Owner", email: "owner@codescope-bots.invalid" };
    let mut parent = head;
    for (path, content) in &edits {
        parent = git.commit(&Change {
            parent: &parent,
            path,
            content,
            author,
            message: &message,
            at: now,
        })?;
    }
    Ok(Reverted::Done(parent))
}

/// Accepts (`accept`) or rejects the held changes `ids` of `bot`, named `name`, as device `via`.
/// An accepted change is committed as its bot's, noting who accepted it; one memory refuses now
/// stays held.
#[allow(clippy::too_many_arguments)]
pub fn settle(
    conn: &Connection,
    git: &Git,
    bot: &str,
    name: &str,
    ids: &[String],
    accept: bool,
    via: &str,
    now: Millis,
) -> Result<Vec<PendingResult>> {
    let mut results = Vec::new();
    for id in ids {
        let result = |outcome: &str| PendingResult {
            id: id.clone(),
            outcome: outcome.to_string(),
            commit: None,
            why: None,
        };
        let row = match parse_ref("m", id) {
            Some(pending) => conn
                .query_row(
                    "SELECT id, case_id, wake_id, change, file, fact FROM memory_pending
                     WHERE id = ?1 AND bot = ?2 AND status = 'pending'",
                    params![pending, bot],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, String>(4)?,
                            row.get::<_, String>(5)?,
                        ))
                    },
                )
                .optional()?,
            None => None,
        };
        let Some((pending, case, wake, change, file, fact)) = row else {
            results.push(result("gone"));
            continue;
        };
        let entry = |accepted: bool, commit: Option<&str>| {
            json!({ "pending": pending_ref(pending), "change": change, "file": file,
                    "fact": fact, "accepted": accepted, "via": via, "commit": commit })
        };
        if !accept {
            conn.execute("UPDATE memory_pending SET status = 'rejected' WHERE id = ?1", [pending])?;
            cases::timeline(conn, case, "memory", entry(false, None), now)?;
            let logged = json!({ "bot": bot, "pending": id, "via": via });
            store::log(conn, now, "memory.rejected", logged)?;
            results.push(result("rejected"));
            continue;
        }
        // Accepted first, so the file's count of held facts no longer counts this one.
        conn.execute("UPDATE memory_pending SET status = 'accepted' WHERE id = ?1", [pending])?;
        let topic = file.strip_prefix("memory/").and_then(|name| name.strip_suffix(".md"));
        let writer =
            Writer { bot, name, case, wake, tainted: false, call: None, owner: Some(via) };
        let kind = if change == "forget" { Kind::Forget } else { Kind::Remember };
        let outcome = match kind {
            Kind::Remember => super::remember(conn, git, &writer, topic, &fact, now)?,
            Kind::Forget => super::forget(conn, git, &writer, topic, &fact, now)?,
        };
        match outcome {
            Outcome::Committed(commit) => {
                cases::timeline(conn, case, "memory", entry(true, Some(&commit)), now)?;
                results.push(PendingResult { commit: Some(commit), ..result("committed") });
            }
            Outcome::Unchanged => {
                cases::timeline(conn, case, "memory", entry(true, None), now)?;
                results.push(result("unchanged"));
            }
            Outcome::Refused(why) => {
                conn.execute(
                    "UPDATE memory_pending SET status = 'pending' WHERE id = ?1",
                    [pending],
                )?;
                results.push(PendingResult { why: Some(why), ..result("refused") });
            }
            Outcome::Held(_) => {
                conn.execute(
                    "UPDATE memory_pending SET status = 'pending' WHERE id = ?1",
                    [pending],
                )?;
                let why = "the host held it again; nothing changed".to_string();
                results.push(PendingResult { why: Some(why), ..result("refused") });
            }
        }
    }
    Ok(results)
}

#[cfg(test)]
mod tests;
