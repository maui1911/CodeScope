//! The seam between dispatch and the host a board lives on (ADR-0027). Ids that cross it (board,
//! item, column, content, pull request) are opaque strings only their host reads.

use std::collections::HashMap;

use anyhow::Result;
use serde::Deserialize;

use super::answers::Comment;
use super::dispatch::StatusChange;
use super::dispatch_settings::ReviewRequest;
use super::gitea::{Gitea, GiteaAccount, GiteaBoard, host_key, issue_path, owner_name};
use super::pull_request::{LinkedPullRequest, PullRequest, PullRequestHead};
use super::turn::OpenPullRequest;
use super::{Board, BoardRef, BoardSettings};

/// Where a board lives, and as whom CodeScope works there.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Host {
    /// github.com, through `gh`.
    GitHub,
    /// A Gitea instance, through `gt` as this account.
    Gitea(GiteaAccount),
}

impl Host {
    /// The host of the board `settings` names; `None` when its URL is no board CodeScope knows.
    pub fn of(settings: &BoardSettings) -> Option<Host> {
        match &settings.gitea {
            Some(account) => GiteaBoard::parse(&settings.url, &account.url)
                .map(|_| Host::Gitea(account.clone())),
            None => Host::of_url(&settings.url),
        }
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

    /// The board a pasted URL names, on github.com or on the instance of one of `accounts`: its
    /// host, and its URL as settings keep it. Of several accounts, the one with the longest base
    /// URL wins, and of those the first.
    pub fn board_at(url: &str, accounts: &[GiteaAccount]) -> Option<(Host, String)> {
        if let Some(board) = BoardRef::parse_url(url) {
            return Some((Host::GitHub, board.url()));
        }
        let mut found: Option<(&GiteaAccount, GiteaBoard)> = None;
        for account in accounts {
            let longer =
                found.as_ref().is_none_or(|(best, _)| account.url.len() > best.url.len());
            if let Some(board) = GiteaBoard::parse(url, &account.url).filter(|_| longer) {
                found = Some((account, board));
            }
        }
        found.map(|(account, board)| (Host::Gitea(account.clone()), board.url(&account.url)))
    }

    /// The adapter that reads and writes this host.
    pub fn api(&self) -> Box<dyn BoardHost> {
        match self {
            Host::GitHub => Box::new(super::github::GitHub),
            Host::Gitea(account) => Box::new(Gitea::new(account)),
        }
    }

    /// The host's name in a sentence.
    pub fn name(&self) -> &'static str {
        match self {
            Host::GitHub => "GitHub",
            Host::Gitea(_) => "Gitea",
        }
    }

    /// The HTTPS URL to clone `repository` from, spelled as a board item spells it.
    pub fn clone_url(&self, repository: &str) -> String {
        match self {
            Host::GitHub => format!("https://github.com/{repository}.git"),
            Host::Gitea(account) => {
                let repo =
                    owner_name(repository, &host_key(&account.url)).unwrap_or(repository);
                format!("{}/{repo}.git", account.url.trim_end_matches('/'))
            }
        }
    }

    /// The command line the agent uses on this host.
    pub fn cli(&self) -> AgentCli {
        match self {
            Host::GitHub => AgentCli::Gh,
            Host::Gitea(account) => AgentCli::Gt {
                url: account.url.clone(),
                host_key: host_key(&account.url),
                user: account.user.clone(),
            },
        }
    }
}

/// The command line an agent reads and writes the host with; its methods give the commands a
/// task file names, in backticks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentCli {
    /// The GitHub CLI.
    Gh,
    /// The Gitea CLI, `gt`, signed in to the instance at `url` as `user`; an empty `user` is the
    /// instance's active account.
    Gt {
        url: String,
        /// What qualifies the instance's repositories, as [`host_key`] gives it.
        host_key: String,
        user: String,
    },
}

impl AgentCli {
    /// Read the issue or pull request at `url` with its comments.
    pub fn read_item(&self, url: &str, is_pull_request: bool) -> String {
        match self {
            AgentCli::Gh if is_pull_request => {
                format!("`gh pr view {url} --json title,body,author,comments`")
            }
            AgentCli::Gh => format!("`gh issue view {url} --json title,body,author,comments`"),
            AgentCli::Gt { .. } => {
                let (repo, number) = numbered(url);
                let api = self.gt_api();
                format!(
                    "`{api} repos/{repo}/issues/{number}` and \
                     `{api} repos/{repo}/issues/{number}/comments`"
                )
            }
        }
    }

    /// The fields of a comment that say who wrote it and when.
    pub fn comment_fields(&self) -> (&'static str, &'static str) {
        match self {
            AgentCli::Gh => ("author", "createdAt"),
            AgentCli::Gt { .. } => ("user", "created_at"),
        }
    }

    /// Read the conversation comments and reviews of the pull request at `url`.
    pub fn read_pull_request_comments(&self, url: &str) -> String {
        match self {
            AgentCli::Gh => format!("`gh pr view {url} --comments`"),
            AgentCli::Gt { .. } => {
                let (repo, number) = numbered(url);
                let api = self.gt_api();
                format!(
                    "`{api} repos/{repo}/issues/{number}/comments` and \
                     `{api} repos/{repo}/pulls/{number}/reviews`"
                )
            }
        }
    }

    /// Read the review threads of pull request `number` of `repository`.
    pub fn read_review_threads(&self, repository: &str, number: &str) -> String {
        match self {
            AgentCli::Gh => format!(
                "`gh api --hostname github.com repos/{repository}/pulls/{number}/comments`"
            ),
            AgentCli::Gt { .. } => format!(
                "`{api} repos/{repo}/pulls/{number}/reviews/<review id>/comments` for each \
                 review",
                api = self.gt_api(),
                repo = self.repo(repository),
            ),
        }
    }

    /// Reply in a review thread of pull request `number` of `repository`.
    pub fn reply_in_thread(&self, repository: &str, number: &str) -> String {
        match self {
            AgentCli::Gh => format!(
                "`gh api --hostname github.com repos/{repository}/pulls/{number}/comments/<id>/\
                 replies -f body=<reply>`"
            ),
            AgentCli::Gt { .. } => format!(
                "`{api} -X POST repos/{repo}/pulls/{number}/comments/<id>/replies \
                 -f body=<reply>`",
                api = self.gt_api(),
                repo = self.repo(repository),
            ),
        }
    }

    /// Open a pull request on `repository`, assigned to the user.
    pub fn create_pull_request(&self, repository: &str) -> String {
        match self {
            AgentCli::Gh => {
                format!("`gh pr create --repo github.com/{repository} --assignee @me`")
            }
            AgentCli::Gt { .. } => format!(
                "`gt pr create {account} --repo {repo} --assignee @me`",
                account = self.gt_account(),
                repo = self.repo(repository),
            ),
        }
    }

    /// The command that opens a pull request, without its arguments.
    pub fn pull_request_command(&self) -> &'static str {
        match self {
            AgentCli::Gh => "`gh pr create`",
            AgentCli::Gt { .. } => "`gt pr create`",
        }
    }

    /// Read what `<login>` may do on `repository`, and the answers that mean write access.
    pub fn permission(&self, repository: &str) -> (String, &'static str) {
        match self {
            AgentCli::Gh => (
                format!(
                    "`gh api --hostname github.com repos/{repository}/collaborators/<login>/\
                     permission`"
                ),
                "admin, maintain or write",
            ),
            AgentCli::Gt { .. } => (
                format!(
                    "`{api} repos/{repo}/collaborators/<login>/permission`",
                    api = self.gt_api(),
                    repo = self.repo(repository),
                ),
                "owner, admin or write",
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
            AgentCli::Gt { .. } => {
                let (repo, _) = numbered(url);
                format!(
                    "See them with `{api} repos/{repo}/commits/<head commit>/status`; each \
                     failed status links its log as `target_url`.",
                    api = self.gt_api(),
                )
            }
        }
    }

    /// The host's name in a sentence.
    pub fn host_name(&self) -> &'static str {
        match self {
            AgentCli::Gh => "GitHub",
            AgentCli::Gt { .. } => "Gitea",
        }
    }

    fn repo<'a>(&self, repository: &'a str) -> &'a str {
        match self {
            AgentCli::Gt { host_key, .. } => {
                owner_name(repository, host_key).unwrap_or(repository)
            }
            AgentCli::Gh => repository,
        }
    }

    /// `--host <url> --user <user>`, which pick the account; without a user, only the host.
    fn gt_account(&self) -> String {
        match self {
            AgentCli::Gt { url, user, .. } if user.is_empty() => format!("--host {url}"),
            AgentCli::Gt { url, user, .. } => format!("--host {url} --user {user}"),
            AgentCli::Gh => String::new(),
        }
    }

    /// `gt api` as the account.
    fn gt_api(&self) -> String {
        format!("gt api {}", self.gt_account())
    }
}

fn numbered(url: &str) -> (String, String) {
    issue_path(url).map_or_else(
        || ("<owner>/<name>".to_string(), "<number>".to_string()),
        |(repo, number)| (repo, number.to_string()),
    )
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
    /// Set when the host says who moved the item and when, but not between which columns, so
    /// `from` and `to` of every move are `None`.
    pub unnamed_moves: bool,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn account() -> GiteaAccount {
        GiteaAccount {
            url: "https://git.example.com/gitea".into(),
            user: "dev".into(),
        }
    }

    #[test]
    fn a_board_with_a_gt_account_lives_on_gitea_when_its_url_is_under_the_account() {
        let mut settings = BoardSettings {
            url: "https://git.example.com/gitea/acme/-/projects/3".into(),
            gitea: Some(account()),
            ..BoardSettings::default()
        };
        assert_eq!(Host::of(&settings), Some(Host::Gitea(account())));
        settings.url = "https://other.example.com/acme/-/projects/3".into();
        assert_eq!(Host::of(&settings), None);
        settings.gitea = None;
        settings.url = "https://github.com/orgs/acme/projects/3".into();
        assert_eq!(Host::of(&settings), Some(Host::GitHub));
        assert_eq!(Host::of_url("https://git.example.com/gitea/acme/-/projects/3"), None);
    }

    #[test]
    fn gt_commands_name_the_account_and_the_repository_without_its_host() {
        let cli = Host::Gitea(account()).cli();
        let repository = "git.example.com/gitea/acme/app";
        let issue = "https://git.example.com/gitea/acme/app/issues/5";
        let api = "gt api --host https://git.example.com/gitea --user dev";
        assert_eq!(
            cli.read_item(issue, false),
            format!("`{api} repos/acme/app/issues/5` and `{api} repos/acme/app/issues/5/comments`")
        );
        assert_eq!(cli.comment_fields(), ("user", "created_at"));
        assert_eq!(
            cli.create_pull_request(repository),
            "`gt pr create --host https://git.example.com/gitea --user dev --repo acme/app \
             --assignee @me`"
        );
        assert_eq!(cli.pull_request_command(), "`gt pr create`");
        assert_eq!(
            cli.reply_in_thread(repository, "7"),
            format!("`{api} -X POST repos/acme/app/pulls/7/comments/<id>/replies -f body=<reply>`")
        );
        let (check, writes) = cli.permission(repository);
        assert_eq!(check, format!("`{api} repos/acme/app/collaborators/<login>/permission`"));
        assert_eq!(writes, "owner, admin or write");
        assert_eq!(cli.host_name(), "Gitea");
    }

    #[test]
    fn without_a_user_gt_commands_take_the_instance_s_active_account() {
        let active = GiteaAccount {
            user: String::new(),
            ..account()
        };
        let cli = Host::Gitea(active).cli();
        assert_eq!(
            cli.create_pull_request("git.example.com/gitea/acme/app"),
            "`gt pr create --host https://git.example.com/gitea --repo acme/app --assignee @me`"
        );
    }

    #[test]
    fn a_pasted_url_names_a_github_board_or_a_board_under_a_gt_account() {
        let root = GiteaAccount {
            url: "https://git.example.com".into(),
            user: "dev".into(),
        };
        let accounts = [root.clone(), account()];
        assert_eq!(
            Host::board_at("git.example.com/gitea/acme/-/projects/3/", &accounts),
            Some((
                Host::Gitea(account()),
                "https://git.example.com/gitea/acme/-/projects/3".to_string()
            ))
        );
        assert_eq!(
            Host::board_at("https://git.example.com/acme/app/projects/2", &accounts),
            Some((Host::Gitea(root), "https://git.example.com/acme/app/projects/2".to_string()))
        );
        assert_eq!(
            Host::board_at("github.com/orgs/acme/projects/7/views/1", &[]),
            Some((Host::GitHub, "https://github.com/orgs/acme/projects/7".to_string()))
        );
        assert_eq!(
            Host::board_at("https://other.example.com/acme/-/projects/3", &accounts),
            None
        );
    }

    #[test]
    fn a_repository_clones_from_its_host() {
        assert_eq!(
            Host::Gitea(account()).clone_url("git.example.com/gitea/acme/app"),
            "https://git.example.com/gitea/acme/app.git"
        );
        assert_eq!(
            Host::GitHub.clone_url("maui1911/notes-sync"),
            "https://github.com/maui1911/notes-sync.git"
        );
    }
}
