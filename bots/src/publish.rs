//! Changes of the bots repo that the owner asked for and the host commits, such as a new bot. Each
//! goes on the remote's newest commit, must load as a configuration, and counts only once the
//! remote has it, so none ever waits in the clone. The bots repo's sync carries them out between
//! its rounds. See `docs/bots/new-bot.md` §7.

use std::sync::Arc;

use anyhow::Result;
use tokio::sync::oneshot;

use crate::config::Repo;
use crate::git::{Author, Files, Git};
use crate::reads::clip;
use crate::remote::Access;
use crate::sync::{Upstream, redact};
use crate::time::Millis;

/// The most characters a refusal quotes of an error.
const WHY_MAX: usize = 500;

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

/// Works a change out for the commit it goes on. Asked again when the remote moved on.
pub type Change = Arc<dyn Fn(&Git, &str) -> Result<Result<Edit, Refused>> + Send + Sync>;

/// What a change does to one commit.
pub struct Edit {
    /// The files it writes or takes away; none when that commit has the change already.
    pub files: Files,
    /// Whose commit it is: a bot's name and id.
    pub bot: (String, String),
    /// The whole commit message.
    pub message: String,
}

/// A change that was made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Made {
    /// The commit that has it.
    pub commit: String,
    /// The id of the bot it is about.
    pub bot: String,
}

pub(crate) struct Asked {
    pub change: Change,
    pub answer: oneshot::Sender<Result<Result<Made, Refused>>>,
}

/// How one try came out.
pub(crate) enum Tried {
    /// The remote has it.
    Done(Made),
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
    let edit = match change(git, &head)? {
        Ok(edit) => edit,
        Err(refused) => return Ok(Tried::Refused(refused)),
    };
    let (name, id) = &edit.bot;
    if edit.files.is_empty() {
        return Ok(Tried::Done(Made { commit: head, bot: id.clone() }));
    }
    let email = format!("{id}@codescope-bots.invalid");
    let author = Author { name, email: &email };
    let commit = git.commit_files(&head, &edit.files, author, &edit.message, now)?;
    if let Err(error) = Repo::at(git, &commit) {
        return Ok(Tried::Refused(Refused::new(
            "repo_refused",
            format!(
                "The bots repo would not load with this change: {}.",
                clip(&redact(&format!("{error:#}"), secrets), WHY_MAX)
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
    Ok(Tried::Done(Made { commit, bot: id.clone() }))
}
