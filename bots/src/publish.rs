//! Changes of the bots repo that the owner asked for and the host commits, such as a new bot. Each
//! goes on the remote's newest commit, must load as a configuration, and counts only once the
//! remote has it, so none ever waits in the clone. The bots repo's sync carries them out between
//! its rounds. See `docs/bots/new-bot.md` §7.

use std::sync::Arc;

use anyhow::Result;
use tokio::sync::oneshot;

use crate::config::Repo;
use crate::git::{Author, Files, Git};
use crate::remote::Access;
use crate::sync::{Upstream, redact};
use crate::time::Millis;

/// Why a change was not made, or is not served.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    /// The API's error code.
    pub code: &'static str,
    /// Why, in a sentence for the owner.
    pub why: String,
}

impl Refused {
    /// `code` with its sentence.
    pub fn new(code: &'static str, why: impl Into<String>) -> Self {
        Refused { code, why: why.into() }
    }

    /// For a change that the remote took and the host does not serve.
    pub fn not_served() -> Self {
        Refused::new(
            "not_served",
            "The bots repo has the change, and the host does not serve it: a later commit undid \
             it, or the host could not read the repo again. Its log says which.",
        )
    }
}

/// The files a change writes at a commit, or takes away; none when that commit has it already.
/// Asked again when the remote moved on.
pub type Build = Arc<dyn Fn(&Git, &str) -> Result<Result<Files, Refused>> + Send + Sync>;

/// A change, as the sync's queue holds it.
pub struct Change {
    /// What it writes.
    pub build: Build,
    /// Whose commit it is: a bot's name and id.
    pub bot: (String, String),
    /// The whole commit message.
    pub message: String,
}

pub(crate) struct Asked {
    pub change: Change,
    pub answer: oneshot::Sender<Result<Result<String, Refused>>>,
}

/// How one try came out.
pub(crate) enum Tried {
    /// The remote has it at this commit.
    Done(String),
    Refused(Refused),
    /// The push failed, as when the remote moved on since the last fetch.
    NotPushed(String),
}

/// Commits `change` on `HEAD` and pushes it; a clone without a remote only moves on to it.
/// `secrets` stay out of a refusal.
pub(crate) fn attempt(
    git: &Git,
    access: &Access,
    secrets: &[String],
    change: &Change,
    now: Millis,
) -> Result<Tried> {
    let head = git.head()?;
    let files = match (change.build)(git, &head)? {
        Ok(files) if files.is_empty() => return Ok(Tried::Done(head)),
        Ok(files) => files,
        Err(refused) => return Ok(Tried::Refused(refused)),
    };
    let (name, id) = &change.bot;
    let email = format!("{id}@codescope-bots.invalid");
    let author = Author { name, email: &email };
    let commit = git.commit_files(&head, &files, author, &change.message, now)?;
    if let Err(error) = Repo::at(git, &commit) {
        return Ok(Tried::Refused(Refused::new(
            "repo_refused",
            format!(
                "The bots repo would not load with this change: {}.",
                redact(&format!("{error:#}"), secrets)
            ),
        )));
    }
    if git.has_remote()? {
        let upstream = match Upstream::of(git, access)? {
            Ok(upstream) => upstream,
            Err(why) => return Ok(Tried::NotPushed(why)),
        };
        if let Err(error) = upstream.push(git, &commit) {
            return Ok(Tried::NotPushed(redact(&format!("{error:#}"), secrets)));
        }
    }
    let _writing = git.writing();
    // A memory commit that came in between goes on top of this one in the sync's next round.
    if git.head()? == head {
        git.move_head(&head, &commit)?;
    } else if !git.has_remote()? {
        return Ok(Tried::NotPushed("the bots repo moved on".into()));
    }
    Ok(Tried::Done(commit))
}
