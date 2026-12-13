//! The tidy-up of a bot's memory (`docs/bots/README.md` §5.7): a wake without tools proposes a
//! plan of merges and retirements, and the host holds it to hard limits before it commits it. A
//! plan touches no line the owner wrote and drops a fifth of the facts at most (a merge of three
//! drops two); a merged fact passes what a remembered one does; a retired fact moves to
//! `memory/archive.md`, kept for the record and counted as no fact. Nothing starts a tidy-up yet:
//! a nightly one needs the schedules of Phase 1's part 9.

use anyhow::Result;
use serde::Deserialize;

use super::{FACT_MAX, SOURCE, check, file, parse};
use crate::git::{Author, Change, Git};
use crate::time::{self, Millis};

/// Where retired facts go, in a bot's folder.
pub const ARCHIVE: &str = "memory/archive.md";

/// What a tidy-up proposes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    /// Facts that say one thing, each group as one fact.
    #[serde(default)]
    pub merge: Vec<Merge>,
    /// Facts that no longer hold.
    #[serde(default)]
    pub retire: Vec<Retire>,
}

/// Facts of one file, merged into one.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Merge {
    /// `MEMORY.md` or `memory/<topic>.md`.
    pub file: String,
    /// The facts, two or more, as they read.
    pub facts: Vec<String>,
    /// The one fact they become.
    pub into: String,
}

/// A fact that no longer holds.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Retire {
    /// `MEMORY.md` or `memory/<topic>.md`.
    pub file: String,
    /// The fact, as it reads.
    pub fact: String,
}

/// What a tidy-up came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tidied {
    /// Committed, as these commits: one per file it changed.
    Done(Vec<String>),
    /// The plan proposed nothing.
    Nothing,
    /// The plan broke a limit, so none of it was committed.
    Refused(String),
}

/// The topic a plan's `file` names, checked as `remember` checks one.
fn topic_of(name: &str) -> Result<Option<&str>, String> {
    if name == "MEMORY.md" {
        return Ok(None);
    }
    let topic = name
        .strip_prefix("memory/")
        .and_then(|rest| rest.strip_suffix(".md"))
        .ok_or_else(|| format!("{name:?} is no memory file"))?;
    file(Some(topic))?;
    Ok(Some(topic))
}

/// One file of the plan: its lines as they stand and as the plan leaves them.
struct Edited {
    path: String,
    lines: Vec<String>,
    gone: Vec<bool>,
}

/// Holds `plan` to the limits and commits it as `bot`, named `name`: all of it or none.
pub fn apply(git: &Git, bot: &str, name: &str, plan: &Plan, now: Millis) -> Result<Tidied> {
    if plan.merge.is_empty() && plan.retire.is_empty() {
        return Ok(Tidied::Nothing);
    }
    let _writing = git.writing();
    let head = git.head()?;
    let mut facts = 0;
    for path in memory_files(git, &head, bot)? {
        let content = git.read(&head, &path)?.unwrap_or_default();
        facts += content.lines().filter_map(parse).count();
    }
    let limit = facts / 5;
    let mut files: Vec<Edited> = Vec::new();
    let mut dropped = 0;
    let mut archived = Vec::new();
    let today = &time::rfc3339(now)[..10];
    let find = |files: &mut Vec<Edited>, name: &str, fact: &str| -> Result<(usize, usize)> {
        let at = match files.iter().position(|f| f.path.ends_with(&format!("/{name}"))) {
            Some(at) => at,
            None => {
                let path = format!("bots/{bot}/{name}");
                let content = git.read(&head, &path)?.unwrap_or_default();
                let lines: Vec<String> = content.lines().map(str::to_string).collect();
                let gone = vec![false; lines.len()];
                files.push(Edited { path, lines, gone });
                files.len() - 1
            }
        };
        let edited = &files[at];
        let line = edited.lines.iter().enumerate().position(|(index, line)| {
            !edited.gone[index] && parse(line).is_some_and(|f| f.text == fact.trim())
        });
        Ok((at, line.unwrap_or(usize::MAX)))
    };
    for merge in &plan.merge {
        if let Err(why) = topic_of(&merge.file) {
            return Ok(Tidied::Refused(why));
        }
        if merge.facts.len() < 2 {
            return Ok(Tidied::Refused("a merge takes two facts or more".into()));
        }
        let into = merge.into.trim();
        if let Err(why) = check(into) {
            return Ok(Tidied::Refused(why.replace("The fact", "A merged fact")));
        }
        let mut first = None;
        let mut source = None;
        for fact in &merge.facts {
            let (at, line) = find(&mut files, &merge.file, fact)?;
            let Some(stands) = files[at].lines.get(line).map(String::as_str) else {
                return Ok(Tidied::Refused(missing(&merge.file, fact)));
            };
            let Some(parsed) = parse(stands) else {
                return Ok(Tidied::Refused(missing(&merge.file, fact)));
            };
            if !parsed.from_a_case() {
                return Ok(Tidied::Refused(owners(fact)));
            }
            source = parsed.source.map(str::to_string);
            files[at].gone[line] = true;
            dropped += 1;
            first.get_or_insert((at, line));
        }
        let Some((at, line)) = first else {
            continue;
        };
        let source = source.unwrap_or_default();
        files[at].lines[line] = format!("- {into} · {today}{SOURCE}{source}");
        files[at].gone[line] = false;
        dropped -= 1;
    }
    for retire in &plan.retire {
        if let Err(why) = topic_of(&retire.file) {
            return Ok(Tidied::Refused(why));
        }
        let (at, line) = find(&mut files, &retire.file, &retire.fact)?;
        let Some(stands) = files[at].lines.get(line).cloned() else {
            return Ok(Tidied::Refused(missing(&retire.file, &retire.fact)));
        };
        if !parse(&stands).is_some_and(|f| f.from_a_case()) {
            return Ok(Tidied::Refused(owners(&retire.fact)));
        }
        files[at].gone[line] = true;
        dropped += 1;
        archived.push(stands);
    }
    if dropped > limit {
        return Ok(Tidied::Refused(format!(
            "the plan drops {dropped} of {facts} facts; a tidy-up drops a fifth at most, {limit}"
        )));
    }
    let message = format!(
        "memory({bot}): tidy-up\n\n    merged {} into {}, retired {}\n\nTidy: {today}\n",
        plan.merge.iter().map(|m| m.facts.len()).sum::<usize>(),
        plan.merge.len(),
        plan.retire.len()
    );
    let mut changes: Vec<(String, String)> = files
        .iter()
        .map(|edited| {
            let kept: Vec<&str> = edited
                .lines
                .iter()
                .zip(&edited.gone)
                .filter(|(_, gone)| !**gone)
                .map(|(line, _)| line.as_str())
                .collect();
            (edited.path.clone(), joined(&kept))
        })
        .collect();
    if !archived.is_empty() {
        let path = format!("bots/{bot}/{ARCHIVE}");
        let mut archive = git.read(&head, &path)?.unwrap_or_default();
        if archive.is_empty() {
            archive.push_str("# Retired facts\n\n");
        } else if !archive.ends_with('\n') {
            archive.push('\n');
        }
        for line in &archived {
            archive.push_str(line);
            archive.push('\n');
        }
        changes.push((path, archive));
    }
    let email = format!("{bot}@codescope-bots.invalid");
    let author = Author { name, email: &email };
    let mut parent = head;
    let mut commits = Vec::new();
    for (path, content) in &changes {
        if git.read(&parent, path)?.as_deref() == Some(content.as_str()) {
            continue;
        }
        parent = git.commit(&Change {
            parent: &parent,
            path,
            content,
            author,
            message: &message,
            at: now,
        })?;
        commits.push(parent.clone());
    }
    Ok(Tidied::Done(commits))
}

/// The memory files of `bot` at `commit` whose facts a wake loads: the archive is not one.
fn memory_files(git: &Git, commit: &str, bot: &str) -> Result<Vec<String>> {
    let archive = format!("bots/{bot}/{ARCHIVE}");
    let mut paths = vec![format!("bots/{bot}/MEMORY.md")];
    paths.extend(
        git.files(commit, &format!("bots/{bot}/memory"))?
            .into_iter()
            .filter(|path| crate::sync::is_memory(path) && *path != archive),
    );
    Ok(paths)
}

fn joined(lines: &[&str]) -> String {
    let mut content = lines.join("\n");
    if !content.is_empty() {
        content.push('\n');
    }
    content
}

fn missing(file: &str, fact: &str) -> String {
    let shown: String = fact.chars().take(FACT_MAX).collect();
    format!("{file} has no fact that reads {shown:?}")
}

fn owners(fact: &str) -> String {
    let shown: String = fact.chars().take(80).collect();
    format!("the owner wrote {shown:?}, and a tidy-up leaves the owner's lines alone")
}

#[cfg(test)]
mod tests;
