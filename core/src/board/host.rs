//! The seam between dispatch and the host a board lives on (ADR-0027). Ids that cross it (board,
//! item, column, content, pull request) are opaque strings only their host reads.

use std::collections::HashMap;

use anyhow::Result;
use serde::Deserialize;

use super::answers::Comment;
use super::dispatch::StatusChange;
use super::dispatch_settings::ReviewRequest;
use super::pull_request::{LinkedPullRequest, PullRequest, PullRequestHead};
use super::turn::OpenPullRequest;
use super::{Board, BoardRef, BoardSettings};

/// Where a board lives, and as whom CodeScope works there.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Host {
    /// github.com, through `gh`.
    GitHub,
}

impl Host {
    /// The host of the board `settings` names; `None` when its URL is no board CodeScope knows.
    pub fn of(settings: &BoardSettings) -> Option<Host> {
        Host::of_url(&settings.url)
    }

    /// The host a board URL names on its own; `None` when it needs the board's settings too.
    pub fn of_url(url: &str) -> Option<Host> {
        BoardRef::parse_url(url).map(|_| Host::GitHub)
    }

    /// The host of the board at `url` among `boards`, else the one its URL names on its own.
    pub fn of_board(url: &str, boards: &[BoardSettings]) -> Option<Host> {
        boards
            .iter()
            .find(|b| b.url == url)
            .and_then(Host::of)
            .or_else(|| Host::of_url(url))
    }

    /// The adapter that reads and writes this host.
    pub fn api(&self) -> Box<dyn BoardHost> {
        match self {
            Host::GitHub => Box::new(super::github::GitHub),
        }
    }

    /// The command line the agent uses on this host.
    pub fn cli(&self) -> AgentCli {
        match self {
            Host::GitHub => AgentCli::Gh,
        }
    }
}

/// The command line an agent reads and writes the host with; its methods give the commands a
/// task file names, without backticks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentCli {
    /// The GitHub CLI.
    Gh,
}

impl AgentCli {
    /// Read issue or pull request `number` of `repository`, at `url`, with its comments.
    pub fn read_item(&self, url: &str, is_pull_request: bool) -> String {
        match self {
            AgentCli::Gh if is_pull_request => {
                format!("gh pr view {url} --json title,body,author,comments")
            }
            AgentCli::Gh => format!("gh issue view {url} --json title,body,author,comments"),
        }
    }

    /// The fields of a comment that say who wrote it and when.
    pub fn comment_fields(&self) -> (&'static str, &'static str) {
        match self {
            AgentCli::Gh => ("author", "createdAt"),
        }
    }

    /// Read the conversation comments of the pull request at `url`.
    pub fn read_pull_request_comments(&self, url: &str) -> String {
        match self {
            AgentCli::Gh => format!("gh pr view {url} --comments"),
        }
    }

    /// Read the review threads of pull request `number` of `repository`.
    pub fn read_review_threads(&self, repository: &str, number: &str) -> String {
        match self {
            AgentCli::Gh => {
                format!("gh api --hostname github.com repos/{repository}/pulls/{number}/comments")
            }
        }
    }

    /// Reply in a review thread of pull request `number` of `repository`.
    pub fn reply_in_thread(&self, repository: &str, number: &str) -> String {
        match self {
            AgentCli::Gh => format!(
                "gh api --hostname github.com repos/{repository}/pulls/{number}/comments/<id>/\
                 replies -f body=<reply>"
            ),
        }
    }

    /// Open a pull request on `repository`, assigned to the user.
    pub fn create_pull_request(&self, repository: &str) -> String {
        match self {
            AgentCli::Gh => format!("gh pr create --repo github.com/{repository} --assignee @me"),
        }
    }

    /// The command that opens a pull request, without its arguments.
    pub fn pull_request_command(&self) -> &'static str {
        match self {
            AgentCli::Gh => "gh pr create",
        }
    }

    /// Read what `<login>` may do on `repository`, and the answers that mean write access.
    pub fn permission(&self, repository: &str) -> (String, &'static str) {
        match self {
            AgentCli::Gh => (
                format!(
                    "gh api --hostname github.com repos/{repository}/collaborators/<login>/\
                     permission"
                ),
                "admin, maintain or write",
            ),
        }
    }

    /// Where the agent finds the failed checks of the pull request at `url`, as a sentence.
    pub fn failed_checks(&self, url: &str) -> String {
        match self {
            AgentCli::Gh => format!(
                "See them with `gh pr checks {url}`, and the log of a failed run with \
                 `gh run view <run id> --log-failed`."
            ),
        }
    }

    /// The host's name in a sentence.
    pub fn host_name(&self) -> &'static str {
        match self {
            AgentCli::Gh => "GitHub",
        }
    }
}

/// Who is signed in to a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Viewer {
    pub login: String,
    /// The host's id for the user, which assigning needs.
    pub id: String,
}

/// What the board poll reads about the issues and pull requests in trigger columns, by content
/// id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TriggerReads {
    /// The last status change on the board; items without one are left out.
    pub changes: HashMap<String, StatusChange>,
    /// Each issue's linked pull requests, open or not, up to ten.
    pub linked: HashMap<String, Vec<LinkedPullRequest>>,
    /// The branch each pull request merges from.
    pub heads: HashMap<String, PullRequestHead>,
}

/// One move of an item between the columns of a board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnMove {
    /// The column it left; `None` when it had none or the host doesn't say.
    pub from: Option<String>,
    /// The column it moved into; `None` when its status was cleared or the host doesn't say.
    pub to: Option<String>,
    /// Login of who moved it; `None` for a deleted account and for some workflows.
    pub actor: Option<String>,
    /// Set when one of the board's workflows moved it, GitHub's built-in ones too.
    pub was_automated: bool,
    /// ISO 8601 in UTC.
    pub at: String,
}

/// What the item drawer reads about an item when it opens.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemDetails {
    /// Its moves on the board, oldest first, among its last 100 moves on any board.
    pub moves: Vec<ColumnMove>,
    /// Its last 50 comments, oldest first.
    pub comments: Vec<Comment>,
    /// The body of the pull request asked for; `None` when none was asked for or found.
    pub pull_request_body: Option<String>,
}

/// A comment [`BoardHost::add_comment`] posted.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewComment {
    pub url: String,
    /// ISO 8601 in UTC, by the host's clock.
    pub created_at: String,
}

/// What posting a research round's findings checks on the host first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BeforePosting {
    /// The column the item is in now; `None` without a status or off the board.
    pub column_id: Option<String>,
    /// The URL of this very comment, when the signed-in user already posted it this round.
    pub posted: Option<String>,
}

/// Reading and writing a board and the issues and pull requests on it. Every call blocks, so
/// it runs off the UI thread.
pub trait BoardHost: Send + Sync {
    /// Who is signed in.
    fn viewer(&self) -> Result<Viewer>;

    /// The board at `url`, its columns and items.
    fn read_board(&self, url: &str) -> Result<Board>;

    /// The last move on `board` of each issue or pull request in `content_ids`, the linked pull
    /// requests of each issue, and the branch of each pull request.
    fn trigger_reads(&self, board: &Board, content_ids: &[String]) -> Result<TriggerReads>;

    /// The open pull request each issue or pull request in `content_ids` waits on, by content id.
    fn turn_reads(&self, content_ids: &[String])
    -> Result<HashMap<String, Option<OpenPullRequest>>>;

    /// The names of the board's workflows that are on; empty on a host without them.
    fn enabled_workflows(&self, url: &str) -> Result<Vec<String>>;

    /// Whether `login` can push to `repository`; false too when the host won't say.
    fn can_write(&self, repository: &str, login: &str) -> Result<bool>;

    /// The last 50 comments of each issue or pull request in `content_ids`, oldest first.
    fn comments(&self, content_ids: &[String]) -> Result<HashMap<String, Vec<Comment>>>;

    /// The moves on board `board_id` and the comments of `content_id`, with the body of pull
    /// request `number` of `repository` when one is given.
    fn item_details(
        &self,
        board_id: &str,
        content_id: &str,
        pull_request: Option<(&str, u32)>,
    ) -> Result<ItemDetails>;

    /// The open and merged pull requests from `branch` of `repository` itself, newest first.
    fn pull_requests(&self, repository: &str, branch: &str) -> Result<Vec<PullRequest>>;

    /// The pull request with id `id`; `None` when it was closed without a merge.
    fn pull_request(&self, id: &str) -> Result<Option<PullRequest>>;

    /// When the signed-in user last commented in a review thread of the pull request.
    fn last_thread_reply(&self, pull_request_id: &str) -> Result<Option<String>>;

    /// The item's column now, and `body` if the signed-in user posted it on `subject_id` after
    /// `since`.
    fn before_posting(
        &self,
        item_id: &str,
        subject_id: &str,
        since: &str,
        body: &str,
    ) -> Result<BeforePosting>;

    /// The id of the column board item `item_id` is in now; `None` without a column, archived
    /// or off the board.
    fn item_column(&self, item_id: &str) -> Result<Option<String>>;

    /// Put item `item_id` of `board` in column `column_id`.
    fn move_item(&self, board: &Board, item_id: &str, column_id: &str) -> Result<()>;

    /// Assign the issue or pull request to `viewer`.
    fn assign(&self, content_id: &str, viewer: &Viewer) -> Result<()>;

    /// Comment on an issue or pull request.
    fn add_comment(&self, subject_id: &str, body: &str) -> Result<NewComment>;

    /// Whether the host links a branch to an issue, so a pull request from it closes the issue.
    fn links_branches(&self) -> bool;

    /// Create `branch` at commit `oid` on the issue's repository, linked to issue `issue_id`.
    fn create_linked_branch(&self, issue_id: &str, oid: &str, branch: &str) -> Result<()>;

    /// Mark a draft pull request ready for review.
    fn mark_ready(&self, pull_request_id: &str) -> Result<()>;

    /// Ask for a review of pull request `number` of `repository`.
    fn request_reviews(&self, repository: &str, number: u32, request: &ReviewRequest)
    -> Result<()>;
}
