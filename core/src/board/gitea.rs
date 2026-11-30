//! A Gitea project board, Gitea 28 and later, read and written through `gt api` as a `gt`
//! account (ADR-0029, ADR-0036). Ids that leave this module: a board is its API path, an item the API URL of
//! the issue on that board, an issue or pull request its `html_url`; times are UTC.

use std::collections::HashMap;
use std::io::Write as _;
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result, anyhow, bail};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};

use super::answers::Comment;
use super::dispatch::StatusChange;
use super::dispatch_settings::ReviewRequest;
use super::host::{
    BeforePosting, BoardHost, ColumnMove, ItemDetails, NewComment, TriggerReads, Viewer,
};
use super::pull_request::{
    Checks, FailedCheck, Health, LinkedPullRequest, Mergeable, PullRequest, PullRequestComment,
    PullRequestHead, PullRequestState,
};
use super::turn::OpenPullRequest;
use super::{Board, BoardItem, Column, ItemKind, ItemState};
use crate::process::no_window_command;
use crate::time::{iso8601_from_unix_secs, now_iso8601, parse_iso8601_secs};

const PAGE_SIZE: usize = 50;
const MAX_PAGES_PER_READ: usize = 10;
const FIRST_VERSION: u32 = 28;
const WORKFLOW_VERSION: u32 = 29;
const MERGE_CHECK_SECS: f64 = 120.0;
const LAST_COMMENTS: usize = 50;
const MAX_LINKED: usize = 10;

/// An account `gt` keeps on a Gitea instance, as `gt auth status` lists it. A board's settings
/// keep it as `gitea`; a board added through `tea` kept `tea` with the login's name besides, which
/// reads as the same account (ADR-0036).
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct GiteaAccount {
    /// The instance's base URL, sub-path included: what `gt --host` takes.
    pub url: String,
    /// The Gitea user the account signs in as: what `gt --user` takes. Empty leaves the choice to
    /// `gt`, which takes the instance's active account.
    pub user: String,
}

impl GiteaAccount {
    /// Whether `url` lies on this account's instance.
    pub fn covers(&self, url: &str) -> bool {
        after_base(url, &self.url).is_some()
    }

    /// The `gt` flags that pick this account, as words of a command line.
    fn flags(&self) -> Vec<&str> {
        let mut flags = vec!["--host", self.url.as_str()];
        if !self.user.is_empty() {
            flags.extend(["--user", self.user.as_str()]);
        }
        flags
    }
}

/// The accounts `gt` can sign in with.
pub fn gt_accounts() -> Result<Vec<GiteaAccount>> {
    let output = gt_command()
        .args(["auth", "status", "--no-input", "--json", "host,user,active,credential_available"])
        .stdin(Stdio::null())
        .output()
        .map_err(gt_not_run)?;
    if !output.status.success() {
        bail!("{}", first_line(&output.stderr, "gt auth status failed"));
    }
    parse_gt_accounts(&String::from_utf8_lossy(&output.stdout))
}

/// Parse `gt auth status --json host,user,active,credential_available`, keeping the accounts
/// whose credential `gt` has, an instance's active account first.
pub fn parse_gt_accounts(json: &str) -> Result<Vec<GiteaAccount>> {
    #[derive(Deserialize)]
    struct Row {
        host: String,
        #[serde(default)]
        user: String,
        #[serde(default)]
        active: bool,
        #[serde(default)]
        credential_available: bool,
    }
    let rows: Option<Vec<Row>> =
        serde_json::from_str(json).context("parse gt's list of accounts")?;
    let mut rows = rows.unwrap_or_default();
    rows.sort_by_key(|row| !row.active);
    Ok(rows
        .into_iter()
        .filter(|row| row.credential_available)
        .map(|row| GiteaAccount {
            url: row.host.trim_end_matches('/').to_string(),
            user: row.user,
        })
        .collect())
}

/// `gt`, with its colour and error format pinned so its stderr reads the same everywhere.
fn gt_command() -> std::process::Command {
    let mut command = no_window_command("gt");
    command.env("NO_COLOR", "1").env("GITEA_CLI_ERROR_FORMAT", "text");
    command
}

fn gt_not_run(err: std::io::Error) -> anyhow::Error {
    match err.kind() {
        std::io::ErrorKind::NotFound => anyhow!(
            "the Gitea CLI (gt) is not installed, or not on CodeScope's PATH; CodeScope no longer \
             uses tea, which is archived"
        ),
        _ => anyhow!(err).context("run gt"),
    }
}

/// A Gitea board as its URL names it: `{base}/{owner}/{repo}/projects/{id}` for a repository's
/// board, `{base}/{owner}/-/projects/{id}` for an organisation's or a user's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GiteaBoard {
    pub owner: String,
    /// `None` for an organisation's or a user's board.
    pub repo: Option<String>,
    pub id: u64,
}

impl GiteaBoard {
    /// Accepts a board URL on the instance at `base`, with or without scheme, query or trailing
    /// slash.
    pub fn parse(url: &str, base: &str) -> Option<GiteaBoard> {
        let path = after_base(url, base)?.split(['?', '#']).next()?;
        let mut parts = path.trim_end_matches('/').split('/');
        let owner = parts.next().filter(|owner| is_name(owner))?;
        let repo = match parts.next()? {
            "-" => None,
            repo if is_name(repo) => Some(repo.to_string()),
            _ => return None,
        };
        if parts.next()? != "projects" {
            return None;
        }
        let id = parts.next()?.parse::<u64>().ok().filter(|id| *id > 0)?;
        parts.next().is_none().then(|| GiteaBoard {
            owner: owner.to_string(),
            repo,
            id,
        })
    }

    /// The board's URL on the instance at `base`, as settings keep it.
    pub fn url(&self, base: &str) -> String {
        let base = base.trim_end_matches('/');
        let repo = self.repo.as_deref().unwrap_or("-");
        format!("{base}/{}/{repo}/projects/{}", self.owner, self.id)
    }
}

fn is_name(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn without_scheme(url: &str) -> &str {
    ["https://", "http://"]
        .iter()
        .find_map(|scheme| url.strip_prefix(scheme))
        .unwrap_or(url)
}

fn after_base<'a>(url: &'a str, base: &str) -> Option<&'a str> {
    let url = without_scheme(url.trim());
    let base = without_scheme(base.trim()).trim_end_matches('/');
    let head = url.get(..base.len())?;
    (!base.is_empty() && head.eq_ignore_ascii_case(base)).then_some(())?;
    url.get(base.len()..)?.strip_prefix('/')
}

/// What qualifies a repository on the instance at `base`: its host in lower case and its
/// sub-path, without scheme or port, as in `git.example.com/gitea`.
pub fn host_key(base: &str) -> String {
    let rest = without_scheme(base.trim()).trim_end_matches('/');
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    let host = host.split(':').next().unwrap_or(host).to_ascii_lowercase();
    if path.is_empty() { host } else { format!("{host}/{path}") }
}

/// `owner/name` of `repository` when it lives on the instance `host_key` names.
pub fn owner_name<'a>(repository: &'a str, host_key: &str) -> Option<&'a str> {
    let head = repository.get(..host_key.len())?;
    head.eq_ignore_ascii_case(host_key).then_some(())?;
    repository.get(host_key.len()..)?.strip_prefix('/').filter(|rest| rest.contains('/'))
}

/// `owner/name` and number of the issue or pull request at `url`, read from its last four path
/// segments.
pub fn issue_path(url: &str) -> Option<(String, u32)> {
    let path = url.split(['?', '#']).next()?.trim_end_matches('/');
    let mut parts = path.rsplit('/');
    let number = parts.next()?.parse::<u32>().ok()?;
    if !matches!(parts.next()?, "issues" | "pulls") {
        return None;
    }
    let name = parts.next()?;
    let owner = parts.next()?;
    Some((format!("{owner}/{name}"), number))
}

fn is_pull_url(url: &str) -> bool {
    url.split(['?', '#'])
        .next()
        .is_some_and(|path| path.trim_end_matches('/').rsplit('/').nth(1) == Some("pulls"))
}

/// `at` in UTC as `YYYY-MM-DDTHH:MM:SSZ`; Gitea writes times in its own zone, such as
/// `2026-11-29T10:00:00+01:00`. `None` when `at` isn't such a time.
pub fn utc(at: &str) -> Option<String> {
    let at = at.trim();
    let (local, offset) = match at.strip_suffix('Z') {
        Some(local) => (local, 0),
        None => {
            let (local, zone) = at.split_at_checked(at.len().checked_sub(6)?)?;
            let sign = match zone.as_bytes().first()? {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let (hours, minutes) = zone[1..].split_once(':')?;
            let hours: i64 = hours.parse().ok()?;
            let minutes: i64 = minutes.parse().ok()?;
            (local, sign * (hours * 3_600 + minutes * 60))
        }
    };
    let secs = parse_iso8601_secs(local)?;
    Some(iso8601_from_unix_secs(secs.floor() as i64 - offset))
}

fn utc_or(at: &str) -> String {
    utc(at).unwrap_or_else(|| at.to_string())
}

/// The major version of a Gitea that CodeScope works with; the reason it doesn't otherwise.
pub fn supported_version(version: &str) -> Result<u32> {
    if version.contains("+gitea") {
        bail!("this is Forgejo {version}, which has no API for moving cards between columns");
    }
    let major = version
        .trim()
        .trim_start_matches('v')
        .split(['.', '+', '-'])
        .next()
        .and_then(|major| major.parse::<u32>().ok())
        .ok_or_else(|| anyhow!("Gitea reports version {version:?}, which CodeScope can't read"))?;
    if major < FIRST_VERSION {
        bail!("this is Gitea {version}; boards need Gitea {FIRST_VERSION} or later");
    }
    Ok(major)
}

/// What one call to the Gitea API answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub status: u16,
    pub body: String,
}

/// How the adapter reaches the API: `gt api`, or a fake in tests.
pub trait Transport: Send + Sync {
    /// Call `path` under `/api/v1/` with a JSON `body`; `Err` when the call never got an answer.
    fn send(&self, method: &str, path: &str, body: Option<String>) -> Result<Reply>;
}

/// `gt api` as one account.
pub struct GtApi {
    pub account: GiteaAccount,
}

impl Transport for GtApi {
    fn send(&self, method: &str, path: &str, body: Option<String>) -> Result<Reply> {
        let mut command = gt_command();
        command.arg("api").args(self.account.flags());
        command.args(["--no-input", "--include", "--method", method]);
        if body.is_some() {
            command.args(["--input", "-"]);
        }
        command.arg(path);
        let mut child = command
            .stdin(if body.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(gt_not_run)?;
        let writer = match (body, child.stdin.take()) {
            (Some(body), Some(mut stdin)) => {
                Some(std::thread::spawn(move || stdin.write_all(body.as_bytes())))
            }
            _ => None,
        };
        let output = child.wait_with_output().context("wait for gt")?;
        let written = writer.map(std::thread::JoinHandle::join);
        let reply = gt_reply(output.status.success(), &output.stdout, &output.stderr)?;
        if let Some(written) = written {
            written.map_err(|_| anyhow!("writing to gt panicked"))?.context("write to gt")?;
        }
        Ok(reply)
    }
}

/// What `gt api --include` printed: the status line and headers on stderr, the body on stdout. It
/// exits 1 on an answer outside 2xx, with both printed, so a status line is an answer whatever
/// the exit code; without one, `gt` failed before Gitea answered, such as for want of an account
/// (exit 4).
pub fn gt_reply(exited_ok: bool, stdout: &[u8], stderr: &[u8]) -> Result<Reply> {
    let text = String::from_utf8_lossy(stderr);
    let status = text.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        let proto = words.next()?;
        proto.starts_with("HTTP/").then_some(())?;
        words.next()?.parse::<u16>().ok()
    });
    let Some(status) = status else {
        if exited_ok {
            bail!("gt printed no HTTP status");
        }
        bail!("{}", first_line(stderr, "gt failed"));
    };
    let body =
        String::from_utf8(stdout.to_vec()).context("gt printed something other than UTF-8")?;
    Ok(Reply { status, body })
}

fn first_line(stderr: &[u8], fallback: &str) -> String {
    let stderr = String::from_utf8_lossy(stderr);
    let line = stderr.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or(fallback);
    line.strip_prefix("Error: ").unwrap_or(line).to_string()
}

fn refusal(reply: &Reply) -> anyhow::Error {
    #[derive(Deserialize)]
    struct Message {
        message: Option<String>,
    }
    let message = serde_json::from_str::<Message>(&reply.body)
        .ok()
        .and_then(|m| m.message)
        .filter(|m| !m.trim().is_empty());
    match message {
        Some(message) => anyhow!("Gitea answered HTTP {}: {}", reply.status, message.trim()),
        None => anyhow!("Gitea answered HTTP {}", reply.status),
    }
}

static VERSIONS: OnceLock<Mutex<HashMap<String, u32>>> = OnceLock::new();
static BOARD_PATHS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();

/// A Gitea instance as one `gt` account sees it.
pub struct Gitea {
    base: String,
    host_key: String,
    transport: Box<dyn Transport>,
    viewer: OnceLock<Viewer>,
    now: fn() -> String,
}

impl Gitea {
    /// The instance `account` signs in to, through `gt api` as that account.
    pub fn new(account: &GiteaAccount) -> Gitea {
        Gitea::with_transport(
            &account.url,
            Box::new(GtApi {
                account: account.clone(),
            }),
        )
    }

    /// The instance at `base` through `transport`.
    pub fn with_transport(base: &str, transport: Box<dyn Transport>) -> Gitea {
        let base = base.trim().trim_end_matches('/').to_string();
        Gitea {
            host_key: host_key(&base),
            base,
            transport,
            viewer: OnceLock::new(),
            now: now_iso8601,
        }
    }

    fn call(&self, method: &str, path: &str, body: Option<serde_json::Value>) -> Result<Reply> {
        let reply = self.transport.send(method, path, body.map(|b| b.to_string()))?;
        if reply.status >= 400 {
            return Err(refusal(&reply));
        }
        Ok(reply)
    }

    fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let reply = self.call("GET", path, None)?;
        serde_json::from_str(&reply.body).with_context(|| format!("parse Gitea's {path}"))
    }

    fn get_unless_missing<T: DeserializeOwned>(&self, path: &str) -> Result<Option<T>> {
        let reply = self.transport.send("GET", path, None)?;
        match reply.status {
            404 => Ok(None),
            400.. => Err(refusal(&reply)),
            _ => serde_json::from_str(&reply.body)
                .map(Some)
                .with_context(|| format!("parse Gitea's {path}")),
        }
    }

    fn list<T: DeserializeOwned>(&self, path: &str) -> Result<Vec<T>> {
        let rows: Option<Vec<Option<T>>> = self.get(path)?;
        Ok(rows.into_iter().flatten().flatten().collect())
    }

    fn pages<T: DeserializeOwned>(&self, path: &str, max_pages: usize) -> Result<(Vec<T>, bool)> {
        let separator = if path.contains('?') { '&' } else { '?' };
        let mut all = Vec::new();
        for page in 1..=max_pages {
            let path = format!("{path}{separator}page={page}&limit={PAGE_SIZE}");
            let rows: Option<Vec<Option<T>>> = self.get(&path)?;
            let rows = rows.unwrap_or_default();
            let full = rows.len() >= PAGE_SIZE;
            all.extend(rows.into_iter().flatten());
            if !full {
                return Ok((all, false));
            }
        }
        Ok((all, true))
    }

    fn version(&self) -> Result<u32> {
        let versions = VERSIONS.get_or_init(Mutex::default);
        if let Some(major) = versions.lock().ok().and_then(|v| v.get(&self.base).copied()) {
            return Ok(major);
        }
        #[derive(Deserialize)]
        struct Version {
            version: String,
        }
        let version: Version = self.get("version")?;
        let major = supported_version(&version.version)?;
        if let Ok(mut versions) = versions.lock() {
            versions.insert(self.base.clone(), major);
        }
        Ok(major)
    }

    fn board_path(&self, board: &GiteaBoard) -> Result<String> {
        if let Some(repo) = &board.repo {
            return Ok(format!("repos/{}/{repo}/projects/{}", board.owner, board.id));
        }
        let key = board.url(&self.base);
        let paths = BOARD_PATHS.get_or_init(Mutex::default);
        if let Some(path) = paths.lock().ok().and_then(|p| p.get(&key).cloned()) {
            return Ok(path);
        }
        let org: Option<serde_json::Value> =
            self.get_unless_missing(&format!("orgs/{}", board.owner))?;
        let path = if org.is_some() {
            format!("orgs/{}/projects/{}", board.owner, board.id)
        } else if self.viewer()?.login.eq_ignore_ascii_case(&board.owner) {
            format!("user/projects/{}", board.id)
        } else {
            bail!(
                "{} is no organisation you can see, and Gitea shows a user's boards only to that \
                 user",
                board.owner
            );
        };
        if let Ok(mut paths) = paths.lock() {
            paths.insert(key, path.clone());
        }
        Ok(path)
    }

    fn item(&self, board_path: &str, column_id: i64, issue: ApiIssue) -> BoardItem {
        let state = match (issue.state.as_str(), &issue.pull_request) {
            ("open", _) => ItemState::Open,
            (_, Some(pull)) if pull.merged => ItemState::Merged,
            _ => ItemState::Closed,
        };
        BoardItem {
            id: format!("{}/api/v1/{board_path}/issues/{}", self.base, issue.id),
            kind: match issue.pull_request {
                Some(_) => ItemKind::PullRequest,
                None => ItemKind::Issue,
            },
            number: Some(issue.number),
            title: issue.title,
            repository: issue.repository.map(|r| format!("{}/{}", self.host_key, r.full_name)),
            content_id: Some(issue.html_url.clone()),
            url: Some(issue.html_url),
            assignees: issue.assignees.into_iter().map(|a| a.login).collect(),
            state,
            column_id: Some(column_id.to_string()),
            column_set_at: None,
            updated_at: utc_or(&issue.updated_at),
        }
    }

    fn item_path<'a>(&self, item_id: &'a str) -> Result<(&'a str, &'a str)> {
        item_id
            .strip_prefix(&format!("{}/api/v1/", self.base))
            .and_then(|rest| rest.rsplit_once("/issues/"))
            .ok_or_else(|| anyhow!("{item_id} is no item on a board of {}", self.base))
    }

    fn timeline(&self, repo: &str, number: u32) -> Result<Vec<ApiEvent>> {
        let path = format!("repos/{repo}/issues/{number}/timeline");
        Ok(self.pages(&path, MAX_PAGES_PER_READ)?.0)
    }

    fn comments_of(&self, repo: &str, number: u32) -> Result<Vec<ApiComment>> {
        let mut comments: Vec<ApiComment> =
            self.list(&format!("repos/{repo}/issues/{number}/comments"))?;
        let skip = comments.len().saturating_sub(LAST_COMMENTS);
        comments.drain(..skip);
        Ok(comments)
    }

    fn pull(&self, repo: &str, number: u32) -> Result<ApiPull> {
        self.get(&format!("repos/{repo}/pulls/{number}"))
    }

    fn reviews(&self, repo: &str, number: u32) -> Result<Vec<ApiReview>> {
        Ok(self.pages(&format!("repos/{repo}/pulls/{number}/reviews"), 2)?.0)
    }

    fn status(&self, repo: &str, sha: &str) -> Result<ApiCombinedStatus> {
        self.get(&format!("repos/{repo}/commits/{sha}/status"))
    }

    fn open_pull_request(&self, repo: &str, pull: &ApiPull) -> Result<OpenPullRequest> {
        let status = self.status(repo, &pull.head.sha)?;
        let reviews = self.reviews(repo, pull.number)?;
        let owner = repo.split('/').next().unwrap_or(repo);
        let author = pull.user.as_ref().map(|u| u.login.as_str());
        Ok(OpenPullRequest {
            number: pull.number,
            is_draft: pull.draft,
            checks: checks(&status).0,
            conflicting: mergeable(pull, &(self.now)()) == Mergeable::Conflicts,
            requested: pull
                .requested_reviewers
                .iter()
                .map(|user| user.login.clone())
                .chain(pull.requested_reviewers_teams.iter().map(|t| format!("{owner}/{}", t.name)))
                .collect(),
            head_at: None,
            reviewed_at: submitted(&reviews)
                .filter(|review| review.user.as_ref().map(|u| u.login.as_str()) != author)
                .filter_map(|review| review.submitted_at.as_deref().and_then(utc))
                .max(),
        })
    }

    fn pull_request_of(&self, repo: &str, pull: ApiPull) -> Result<PullRequest> {
        let status = self.status(repo, &pull.head.sha)?;
        let reviews = self.reviews(repo, pull.number)?;
        let comments = self.comments_of(repo, pull.number)?;
        let viewer = self.viewer()?;
        let (checks, failed_checks, checks_running) = checks(&status);
        Ok(PullRequest {
            id: pull.html_url.clone(),
            number: pull.number,
            url: pull.html_url.clone(),
            author: pull.user.as_ref().and_then(login),
            state: if pull.merged {
                PullRequestState::Merged
            } else {
                PullRequestState::Open
            },
            is_draft: pull.draft,
            checks,
            head_oid: pull.head.sha.clone(),
            health: Health {
                base: pull.base.name.clone(),
                mergeable: mergeable(&pull, &(self.now)()),
                behind: false,
                reviewed: submitted(&reviews).next().is_some(),
                failed_checks,
                checks_running,
            },
            comments: comments
                .into_iter()
                .map(|comment| {
                    let author = comment.user.as_ref().and_then(login);
                    PullRequestComment {
                        by_viewer: author.as_deref() == Some(viewer.login.as_str()),
                        url: comment.html_url,
                        author,
                        created_at: utc_or(&comment.created_at),
                    }
                })
                .collect(),
        })
    }

    fn closing_pulls(&self, timeline: &[ApiEvent]) -> Result<Vec<(String, ApiPull)>> {
        let mut pulls = Vec::new();
        for (repo, number) in closing_pull_requests(timeline).into_iter().take(MAX_LINKED) {
            let path = format!("repos/{repo}/pulls/{number}");
            if let Some(pull) = self.get_unless_missing::<ApiPull>(&path)? {
                pulls.push((repo, pull));
            }
        }
        Ok(pulls)
    }

    fn linked(&self, timeline: &[ApiEvent]) -> Result<Vec<LinkedPullRequest>> {
        let pulls = self.closing_pulls(timeline)?;
        Ok(pulls
            .into_iter()
            .map(|(_, pull)| LinkedPullRequest {
                number: pull.number,
                open: pull.state == "open",
                head_ref_name: pull.head.name.clone(),
                is_cross_repository: is_cross_repository(&pull),
                created_at: utc_or(&pull.created_at),
                closed_at: pull.closed_at.as_deref().map(utc_or),
            })
            .collect())
    }

    fn head(&self, pull: &ApiPull) -> PullRequestHead {
        PullRequestHead {
            branch: pull.head.name.clone(),
            is_cross_repository: is_cross_repository(pull),
            repository: pull
                .head
                .repo
                .as_ref()
                .map(|repo| format!("{}/{}", self.host_key, repo.full_name)),
            maintainer_can_modify: pull.allow_maintainer_edit,
        }
    }

    fn column_of(&self, board_path: &str, issue_id: &str) -> Result<Option<String>> {
        let (columns, _) = self.pages::<ApiColumn>(&format!("{board_path}/columns"), 2)?;
        for column in columns {
            let path = format!("{board_path}/columns/{}/issues", column.id);
            let (issues, _) = self.pages::<ApiIssue>(&path, MAX_PAGES_PER_READ)?;
            if issues.iter().any(|issue| issue.id.to_string() == issue_id) {
                return Ok(Some(column.id.to_string()));
            }
        }
        Ok(None)
    }

    fn repository<'a>(&self, repository: &'a str) -> Result<&'a str> {
        owner_name(repository, &self.host_key)
            .ok_or_else(|| anyhow!("{repository} is no repository on {}", self.base))
    }

    fn subject(&self, url: &str) -> Result<(String, u32)> {
        issue_path(url).ok_or_else(|| anyhow!("{url} is no Gitea issue or pull request"))
    }
}

impl BoardHost for Gitea {
    fn viewer(&self) -> Result<Viewer> {
        if let Some(viewer) = self.viewer.get() {
            return Ok(viewer.clone());
        }
        self.version()?;
        let user: ApiUser = self.get("user")?;
        let viewer = Viewer {
            login: user.login,
            id: user.id.to_string(),
        };
        Ok(self.viewer.get_or_init(|| viewer).clone())
    }

    fn read_board(&self, url: &str) -> Result<Board> {
        let board = GiteaBoard::parse(url, &self.base)
            .ok_or_else(|| anyhow!("this is not a board URL on {}", self.base))?;
        self.version()?;
        let path = self.board_path(&board)?;
        let project: ApiProject = self.get(&path)?;
        let (mut columns, _) = self.pages::<ApiColumn>(&format!("{path}/columns"), 2)?;
        columns.sort_by_key(|column| (column.sorting, column.id));
        let mut items = Vec::new();
        let mut truncated = false;
        for column in &columns {
            let issues = format!("{path}/columns/{}/issues", column.id);
            let (issues, cut) = self.pages::<ApiIssue>(&issues, MAX_PAGES_PER_READ)?;
            truncated |= cut;
            items.extend(issues.into_iter().map(|issue| self.item(&path, column.id, issue)));
        }
        Ok(Board {
            id: path,
            status_field_id: String::new(),
            title: project.title,
            url: board.url(&self.base),
            closed: project.is_closed,
            columns: columns
                .into_iter()
                .map(|column| Column {
                    id: column.id.to_string(),
                    name: column.title,
                })
                .collect(),
            items,
            truncated,
        })
    }

    fn trigger_reads(&self, board: &Board, content_ids: &[String]) -> Result<TriggerReads> {
        let project_id = project_id(&board.id)?;
        let by_workflow = self.version()? >= WORKFLOW_VERSION;
        let (columns, _) = self.pages::<ApiColumn>(&format!("{}/columns", board.id), 2)?;
        let default_column = columns.iter().find(|c| c.default).map(|c| c.id.to_string());
        let mut reads = TriggerReads::default();
        for content_id in content_ids {
            let Some(item) = board.items.iter().find(|i| i.content_id.as_ref() == Some(content_id))
            else {
                continue;
            };
            let (repo, number) = self.subject(content_id)?;
            let timeline = self.timeline(&repo, number)?;
            let column = item
                .column_id
                .as_deref()
                .filter(|id| default_column.as_deref() != Some(*id))
                .and_then(|id| board.column(id));
            if let Some(column) = column
                && let Some(change) = person_move(&timeline, project_id, &column.name, by_workflow)
            {
                reads.changes.insert(content_id.clone(), change);
            }
            match item.kind {
                ItemKind::PullRequest => {
                    let pull = self.pull(&repo, number)?;
                    reads.heads.insert(content_id.clone(), self.head(&pull));
                }
                ItemKind::Issue => {
                    reads.linked.insert(content_id.clone(), self.linked(&timeline)?);
                }
                ItemKind::Draft => {}
            }
        }
        Ok(reads)
    }

    fn turn_reads(
        &self,
        content_ids: &[String],
    ) -> Result<HashMap<String, Option<OpenPullRequest>>> {
        let mut reads = HashMap::new();
        for content_id in content_ids {
            let (repo, number) = self.subject(content_id)?;
            let open = if is_pull_url(content_id) {
                Some((repo.clone(), self.pull(&repo, number)?))
                    .filter(|(_, pull)| pull.state == "open")
            } else {
                let timeline = self.timeline(&repo, number)?;
                self.closing_pulls(&timeline)?
                    .into_iter()
                    .filter(|(_, pull)| pull.state == "open")
                    .max_by(|(_, a), (_, b)| secs(&a.created_at).total_cmp(&secs(&b.created_at)))
            };
            let open = open
                .map(|(repo, pull)| self.open_pull_request(&repo, &pull))
                .transpose()?;
            reads.insert(content_id.clone(), open);
        }
        Ok(reads)
    }

    fn enabled_workflows(&self, _url: &str) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    fn can_write(&self, repository: &str, login: &str) -> Result<bool> {
        let repo = self.repository(repository)?;
        let path = format!("repos/{repo}/collaborators/{login}/permission");
        let reply = self.transport.send("GET", &path, None)?;
        match reply.status {
            404 => Ok(false),
            403 => bail!("Gitea tells only repository admins what {login} may do on {repo}"),
            400.. => Err(refusal(&reply)),
            _ => {
                #[derive(Deserialize)]
                struct Permission {
                    permission: String,
                }
                let permission: Permission =
                    serde_json::from_str(&reply.body).context("parse Gitea's permission")?;
                Ok(matches!(permission.permission.as_str(), "write" | "admin" | "owner"))
            }
        }
    }

    fn comments(&self, content_ids: &[String]) -> Result<HashMap<String, Vec<Comment>>> {
        let mut all = HashMap::new();
        for content_id in content_ids {
            let (repo, number) = self.subject(content_id)?;
            let comments = self.comments_of(&repo, number)?.into_iter().map(comment).collect();
            all.insert(content_id.clone(), comments);
        }
        Ok(all)
    }

    fn item_details(
        &self,
        board_id: &str,
        content_id: &str,
        pull_request: Option<(&str, u32)>,
    ) -> Result<ItemDetails> {
        let project_id = project_id(board_id)?;
        let by_workflow = self.version()? >= WORKFLOW_VERSION;
        let (repo, number) = self.subject(content_id)?;
        let moves = self
            .timeline(&repo, number)?
            .into_iter()
            .filter(|event| event.kind == "project_board" && event.project_id == project_id)
            .map(|event| ColumnMove {
                from: None,
                to: None,
                actor: event.user.as_ref().and_then(login),
                was_automated: by_workflow,
                at: utc_or(&event.created_at),
            })
            .collect();
        let comments = self.comments_of(&repo, number)?.into_iter().map(comment).collect();
        let pull_request_body = match pull_request {
            Some((repository, number)) => {
                let pull = self.pull(self.repository(repository)?, number)?;
                Some(pull.body)
            }
            None => None,
        };
        Ok(ItemDetails {
            moves,
            comments,
            pull_request_body,
            unnamed_moves: true,
        })
    }

    fn pull_requests(&self, repository: &str, branch: &str) -> Result<Vec<PullRequest>> {
        let repo = self.repository(repository)?;
        let path = format!("repos/{repo}/pulls?state=all&sort=recentupdate");
        let (pulls, _) = self.pages::<ApiPull>(&path, 2)?;
        let mut ours: Vec<ApiPull> = pulls
            .into_iter()
            .filter(|pull| pull.head.name == branch && !is_cross_repository(pull))
            .filter(|pull| pull.state == "open" || pull.merged)
            .collect();
        ours.sort_by(|a, b| secs(&b.created_at).total_cmp(&secs(&a.created_at)));
        ours.truncate(5);
        ours.into_iter().map(|pull| self.pull_request_of(repo, pull)).collect()
    }

    fn pull_request(&self, id: &str) -> Result<Option<PullRequest>> {
        let (repo, number) = self.subject(id)?;
        let pull = self.pull(&repo, number)?;
        if pull.state != "open" && !pull.merged {
            return Ok(None);
        }
        self.pull_request_of(&repo, pull).map(Some)
    }

    fn last_thread_reply(&self, pull_request_id: &str) -> Result<Option<String>> {
        let (repo, number) = self.subject(pull_request_id)?;
        let viewer = self.viewer()?;
        let mut last: Option<String> = None;
        for review in self.reviews(&repo, number)? {
            let path = format!("repos/{repo}/pulls/{number}/reviews/{}/comments", review.id);
            let comments: Vec<ApiComment> = self.list(&path)?;
            let replies = comments.into_iter().filter(|comment| {
                comment.user.as_ref().is_some_and(|u| u.login == viewer.login)
            });
            for reply in replies {
                let at = utc_or(&reply.created_at);
                if last.as_deref().is_none_or(|last| secs(&at) > secs(last)) {
                    last = Some(at);
                }
            }
        }
        Ok(last)
    }

    fn before_posting(
        &self,
        item_id: &str,
        subject_id: &str,
        since: &str,
        body: &str,
    ) -> Result<BeforePosting> {
        let (board_path, issue_id) = self.item_path(item_id)?;
        let column_id = self.column_of(board_path, issue_id)?;
        let (repo, number) = self.subject(subject_id)?;
        let viewer = self.viewer()?;
        let same = |posted: &str| posted.replace("\r\n", "\n").trim_end() == body.trim_end();
        let posted = self
            .comments_of(&repo, number)?
            .into_iter()
            .filter(|c| c.user.as_ref().is_some_and(|u| u.login == viewer.login))
            .filter(|c| secs(&c.created_at) > secs(since))
            .rfind(|c| same(&c.body))
            .map(|c| c.html_url);
        Ok(BeforePosting { column_id, posted })
    }

    fn item_column(&self, item_id: &str) -> Result<Option<String>> {
        let (board_path, issue_id) = self.item_path(item_id)?;
        self.column_of(board_path, issue_id)
    }

    fn move_item(&self, board: &Board, item_id: &str, column_id: &str) -> Result<()> {
        let (board_path, issue_id) = self.item_path(item_id)?;
        if board_path != board.id {
            bail!("{item_id} is no item on {}", board.url);
        }
        let column_id: i64 = column_id.parse().context("a Gitea column id is a number")?;
        let path = format!("{board_path}/issues/{issue_id}/move");
        self.call("POST", &path, Some(serde_json::json!({ "column_id": column_id })))?;
        Ok(())
    }

    fn assign(&self, content_id: &str, viewer: &Viewer) -> Result<()> {
        let (repo, number) = self.subject(content_id)?;
        let path = format!("repos/{repo}/issues/{number}/assignees");
        self.call("POST", &path, Some(serde_json::json!({ "assignees": [viewer.login] })))?;
        Ok(())
    }

    fn add_comment(&self, subject_id: &str, body: &str) -> Result<NewComment> {
        let (repo, number) = self.subject(subject_id)?;
        let path = format!("repos/{repo}/issues/{number}/comments");
        let reply = self.call("POST", &path, Some(serde_json::json!({ "body": body })))?;
        let posted: ApiComment =
            serde_json::from_str(&reply.body).context("parse Gitea's new comment")?;
        Ok(NewComment {
            url: posted.html_url,
            created_at: utc_or(&posted.created_at),
        })
    }

    fn links_branches(&self) -> bool {
        false
    }

    fn create_linked_branch(&self, _issue_id: &str, _oid: &str, branch: &str) -> Result<()> {
        bail!("Gitea links no branch to an issue, so {branch} is not linked")
    }

    fn mark_ready(&self, pull_request_id: &str) -> Result<()> {
        let (repo, number) = self.subject(pull_request_id)?;
        let pull = self.pull(&repo, number)?;
        let title = without_draft_prefix(&pull.title);
        let path = format!("repos/{repo}/pulls/{number}");
        self.call("PATCH", &path, Some(serde_json::json!({ "title": title })))?;
        if self.pull(&repo, number)?.draft {
            bail!(
                "this Gitea marks drafts with a title prefix other than `WIP:` or `[WIP]`; take it \
                 off the title of #{number}"
            );
        }
        Ok(())
    }

    fn request_reviews(
        &self,
        repository: &str,
        number: u32,
        request: &ReviewRequest,
    ) -> Result<()> {
        let repo = self.repository(repository)?;
        let teams: Vec<&str> = request
            .teams
            .iter()
            .map(|team| team.split_once('/').map_or(team.as_str(), |(_, name)| name))
            .collect();
        let path = format!("repos/{repo}/pulls/{number}/requested_reviewers");
        let body = serde_json::json!({ "reviewers": request.users, "team_reviewers": teams });
        self.call("POST", &path, Some(body))?;
        Ok(())
    }
}

/// The last move of an item on board `project_id` as a person's move into the column named
/// `status`: Gitea's timeline says who moved it and when, not where to. `None` when the timeline
/// has no move on that board, or the item was taken off or put on the board after it.
fn person_move(
    timeline: &[ApiEvent],
    project_id: i64,
    status: &str,
    by_workflow: bool,
) -> Option<StatusChange> {
    let on_board = |event: &ApiEvent| {
        event.project_id == project_id || event.old_project_id == project_id
    };
    let last = timeline
        .iter()
        .rposition(|event| event.kind == "project_board" && event.project_id == project_id)?;
    let reboarded = timeline[last + 1..]
        .iter()
        .any(|event| event.kind == "project" && on_board(event));
    if reboarded {
        return None;
    }
    let event = &timeline[last];
    Some(StatusChange {
        actor: event.user.as_ref().and_then(login),
        was_automated: by_workflow,
        status: status.to_string(),
        created_at: utc_or(&event.created_at),
    })
}

/// The pull requests whose text closes the issue whose timeline this is, as `owner/name` and
/// number, oldest reference first.
fn closing_pull_requests(timeline: &[ApiEvent]) -> Vec<(String, u32)> {
    let mut found: Vec<(String, u32)> = Vec::new();
    for event in timeline {
        let closing = event.kind == "pull_ref" && event.ref_action == "closes";
        let Some(pull) = event.ref_issue.as_ref().filter(|_| closing) else {
            continue;
        };
        if let Some(found_pull) = issue_path(&pull.html_url)
            && !found.contains(&found_pull)
        {
            found.push(found_pull);
        }
    }
    found
}

/// The checks on a commit from its combined status: the overall result, the statuses that
/// failed, and whether one is still pending.
fn checks(status: &ApiCombinedStatus) -> (Checks, Vec<FailedCheck>, bool) {
    let overall = match status.state.as_str() {
        "" => Checks::None,
        "pending" => Checks::Running,
        "failure" | "error" => Checks::Failing,
        _ => Checks::Passing,
    };
    let failed = status
        .statuses
        .iter()
        .filter(|s| matches!(s.status.as_str(), "failure" | "error"))
        .map(|s| FailedCheck {
            name: s.context.clone(),
            url: s.target_url.clone(),
        })
        .collect();
    let running = status.statuses.iter().any(|s| s.status == "pending");
    (overall, failed, running)
}

/// Whether Gitea can merge `pull` at `now`. Gitea says "not mergeable" for every draft and while
/// it checks for conflicts, so that reads as a conflict only on a pull request that isn't a draft
/// and wasn't touched for two minutes.
fn mergeable(pull: &ApiPull, now: &str) -> Mergeable {
    let settled = parse_iso8601_secs(now)
        .zip(parse_iso8601_secs(&utc_or(&pull.updated_at)))
        .is_some_and(|(now, updated)| now - updated >= MERGE_CHECK_SECS);
    match (pull.draft, pull.mergeable, settled) {
        (true, ..) => Mergeable::Unknown,
        (false, true, _) => Mergeable::Yes,
        (false, false, true) => Mergeable::Conflicts,
        (false, false, false) => Mergeable::Unknown,
    }
}

/// `title` without the `WIP:` or `[WIP]` that makes a Gitea pull request a draft.
fn without_draft_prefix(title: &str) -> String {
    let mut rest = title.trim_start();
    loop {
        let lower = rest.to_ascii_lowercase();
        let prefix = ["wip:", "[wip]"].into_iter().find(|p| lower.starts_with(p));
        match prefix {
            Some(prefix) => rest = rest[prefix.len()..].trim_start(),
            None => return rest.to_string(),
        }
    }
}

fn submitted(reviews: &[ApiReview]) -> impl Iterator<Item = &ApiReview> {
    reviews.iter().filter(|review| {
        matches!(review.state.as_str(), "APPROVED" | "REQUEST_CHANGES" | "COMMENT")
    })
}

fn is_cross_repository(pull: &ApiPull) -> bool {
    let id = |branch: &ApiBranch| branch.repo.as_ref().map(|repo| repo.id);
    id(&pull.head) != id(&pull.base)
}

fn project_id(board_id: &str) -> Result<i64> {
    board_id
        .rsplit('/')
        .next()
        .and_then(|id| id.parse().ok())
        .ok_or_else(|| anyhow!("{board_id} is no Gitea board"))
}

fn secs(at: &str) -> f64 {
    parse_iso8601_secs(&utc_or(at)).unwrap_or(f64::MIN)
}

fn login(user: &ApiUser) -> Option<String> {
    (user.id > 0 && !user.login.is_empty()).then(|| user.login.clone())
}

fn comment(comment: ApiComment) -> Comment {
    Comment {
        url: comment.html_url,
        author: comment.user.as_ref().and_then(login),
        body: comment.body,
        created_at: utc_or(&comment.created_at),
    }
}

fn list<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Clone, Deserialize)]
struct ApiUser {
    #[serde(default)]
    id: i64,
    #[serde(default)]
    login: String,
}

#[derive(Debug, Deserialize)]
struct ApiProject {
    title: String,
    #[serde(default)]
    is_closed: bool,
}

#[derive(Debug, Deserialize)]
struct ApiColumn {
    id: i64,
    title: String,
    #[serde(default)]
    default: bool,
    #[serde(default)]
    sorting: i64,
}

#[derive(Debug, Clone, Deserialize)]
struct ApiIssue {
    id: i64,
    number: u32,
    title: String,
    html_url: String,
    state: String,
    #[serde(default, deserialize_with = "list")]
    assignees: Vec<ApiUser>,
    pull_request: Option<ApiPullMeta>,
    repository: Option<ApiRepositoryMeta>,
    #[serde(default)]
    updated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
struct ApiPullMeta {
    #[serde(default)]
    merged: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct ApiRepositoryMeta {
    full_name: String,
}

#[derive(Debug, Clone, Deserialize)]
struct ApiEvent {
    #[serde(rename = "type", default)]
    kind: String,
    user: Option<ApiUser>,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    project_id: i64,
    #[serde(default)]
    old_project_id: i64,
    #[serde(default)]
    ref_action: String,
    ref_issue: Option<ApiIssue>,
}

#[derive(Debug, Clone, Deserialize)]
struct ApiPull {
    number: u32,
    html_url: String,
    #[serde(default)]
    title: String,
    state: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    mergeable: bool,
    #[serde(default)]
    merged: bool,
    user: Option<ApiUser>,
    #[serde(default, deserialize_with = "nullable")]
    body: String,
    head: ApiBranch,
    base: ApiBranch,
    #[serde(default)]
    allow_maintainer_edit: bool,
    #[serde(default, deserialize_with = "list")]
    requested_reviewers: Vec<ApiUser>,
    #[serde(default, deserialize_with = "list")]
    requested_reviewers_teams: Vec<ApiTeam>,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
    closed_at: Option<String>,
}

fn nullable<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Clone, Deserialize)]
struct ApiBranch {
    #[serde(rename = "ref", default)]
    name: String,
    #[serde(default)]
    sha: String,
    repo: Option<ApiRepository>,
}

#[derive(Debug, Clone, Deserialize)]
struct ApiRepository {
    id: i64,
    full_name: String,
}

#[derive(Debug, Clone, Deserialize)]
struct ApiTeam {
    name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct ApiCombinedStatus {
    #[serde(default)]
    state: String,
    #[serde(default, deserialize_with = "list")]
    statuses: Vec<ApiStatus>,
}

#[derive(Debug, Clone, Deserialize)]
struct ApiStatus {
    #[serde(default)]
    status: String,
    #[serde(default)]
    context: String,
    #[serde(default, deserialize_with = "nullable")]
    target_url: String,
}

#[derive(Debug, Clone, Deserialize)]
struct ApiReview {
    #[serde(default)]
    id: i64,
    user: Option<ApiUser>,
    #[serde(default)]
    state: String,
    submitted_at: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct ApiComment {
    #[serde(default)]
    html_url: String,
    user: Option<ApiUser>,
    #[serde(default, deserialize_with = "nullable")]
    body: String,
    #[serde(default)]
    created_at: String,
}


#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::{Value, json};

    use super::*;

    #[derive(Default)]
    struct Fake {
        replies: Mutex<HashMap<(String, String), (u16, String)>>,
        sent: Mutex<Vec<(String, String, Option<String>)>>,
    }

    impl Fake {
        fn on(&self, method: &str, path: &str, status: u16, body: Value) -> &Fake {
            let key = (method.to_string(), path.to_string());
            self.replies.lock().unwrap().insert(key, (status, body.to_string()));
            self
        }

        fn writes(&self) -> Vec<(String, String, Option<String>)> {
            let sent = self.sent.lock().unwrap();
            sent.iter().filter(|(method, ..)| method != "GET").cloned().collect()
        }
    }

    impl Transport for Arc<Fake> {
        fn send(&self, method: &str, path: &str, body: Option<String>) -> Result<Reply> {
            self.sent.lock().unwrap().push((method.to_string(), path.to_string(), body));
            let key = (method.to_string(), path.to_string());
            let (status, body) = self
                .replies
                .lock()
                .unwrap()
                .get(&key)
                .cloned()
                .unwrap_or((404, r#"{"message":"not found"}"#.to_string()));
            Ok(Reply { status, body })
        }
    }

    fn instance(base: &str, version: &str) -> (Gitea, Arc<Fake>) {
        let fake = Arc::new(Fake::default());
        fake.on("GET", "version", 200, json!({ "version": version }));
        fake.on("GET", "user", 200, json!({ "id": 7, "login": "dev" }));
        let mut gitea = Gitea::with_transport(base, Box::new(fake.clone()));
        gitea.now = || "2026-11-29T12:00:00Z".to_string();
        (gitea, fake)
    }

    fn page(path: &str) -> String {
        let separator = if path.contains('?') { '&' } else { '?' };
        format!("{path}{separator}page=1&limit=50")
    }

    fn user(login: &str) -> Value {
        json!({ "id": 3, "login": login })
    }

    fn issue(id: i64, number: u32, kind: &str, state: &str) -> Value {
        let mut issue = json!({
            "id": id,
            "number": number,
            "title": format!("Item {number}"),
            "html_url": format!("http://git.test/acme/app/{kind}/{number}"),
            "state": state,
            "assignees": null,
            "pull_request": null,
            "repository": { "full_name": "acme/app" },
            "updated_at": "2026-11-29T10:00:00+01:00"
        });
        if kind == "pulls" {
            issue["pull_request"] = json!({ "merged": state == "closed", "draft": false });
        }
        issue
    }

    fn event(kind: &str, project_id: i64, at: &str) -> Value {
        json!({ "type": kind, "user": user("lead"), "created_at": at, "project_id": project_id })
    }

    fn events(values: Vec<Value>) -> Vec<ApiEvent> {
        serde_json::from_value(Value::Array(values)).unwrap()
    }

    fn pull(number: u32, branch: &str, state: &str) -> Value {
        json!({
            "number": number,
            "html_url": format!("http://git.test/acme/app/pulls/{number}"),
            "title": "WIP: Fix it",
            "state": state,
            "draft": false,
            "mergeable": true,
            "merged": false,
            "user": user("dev"),
            "body": "Closes #1",
            "head": { "ref": branch, "sha": "abc", "repo": { "id": 1, "full_name": "acme/app" } },
            "base": { "ref": "main", "sha": "def", "repo": { "id": 1, "full_name": "acme/app" } },
            "allow_maintainer_edit": true,
            "requested_reviewers": [user("ana")],
            "requested_reviewers_teams": [{ "name": "web" }],
            "created_at": format!("2026-11-2{number}T10:00:00+01:00"),
            "updated_at": "2026-11-29T10:00:00+01:00",
            "closed_at": null
        })
    }

    #[test]
    fn gt_accounts_with_a_credential_come_from_its_json_list() {
        let json = r#"[{"host":"https://git.example.com/","user":"bot","active":false,
                "credential_available":true},
            {"host":"https://git.example.com/","user":"dev","active":true,
                "credential_available":true},
            {"host":"https://other.example.com","user":"gone","active":true,
                "credential_available":false}]"#;
        let account = |user: &str| GiteaAccount {
            url: "https://git.example.com".into(),
            user: user.into(),
        };
        assert_eq!(parse_gt_accounts(json).unwrap(), vec![account("dev"), account("bot")]);
        assert_eq!(parse_gt_accounts("null").unwrap(), Vec::new());
        assert_eq!(parse_gt_accounts("[]").unwrap(), Vec::new());
    }

    #[test]
    fn a_tea_login_reads_as_the_account_of_its_url_and_user() {
        let login = r#"{"name":"work","url":"https://git.example.com","user":"dev"}"#;
        let account: GiteaAccount = serde_json::from_str(login).unwrap();
        assert_eq!(
            account,
            GiteaAccount {
                url: "https://git.example.com".into(),
                user: "dev".into(),
            }
        );
    }

    #[test]
    fn an_account_picks_its_host_and_user_unless_it_has_none() {
        let account = GiteaAccount {
            url: "https://git.example.com/gitea".into(),
            user: "dev".into(),
        };
        assert_eq!(
            account.flags(),
            ["--host", "https://git.example.com/gitea", "--user", "dev"]
        );
        let active = GiteaAccount {
            user: String::new(),
            ..account
        };
        assert_eq!(active.flags(), ["--host", "https://git.example.com/gitea"]);
    }

    #[test]
    fn an_account_covers_the_urls_under_its_base() {
        let account = GiteaAccount {
            url: "https://git.example.com/gitea".into(),
            user: "dev".into(),
        };
        assert!(account.covers("https://Git.Example.com/gitea/acme/-/projects/3"));
        assert!(!account.covers("https://git.example.com/gitea2/acme/-/projects/3"));
        assert!(!account.covers("https://github.com/orgs/acme/projects/3"));
    }

    #[test]
    fn board_urls_name_a_repository_board_or_an_owner_board() {
        let base = "https://git.example.com/gitea/";
        let parse = |url: &str| GiteaBoard::parse(url, base);
        assert_eq!(
            parse("https://git.example.com/gitea/acme/app/projects/4?type=all"),
            Some(GiteaBoard {
                owner: "acme".into(),
                repo: Some("app".into()),
                id: 4,
            })
        );
        let owner = parse("git.example.com/gitea/acme/-/projects/12/").unwrap();
        assert_eq!(owner.repo, None);
        assert_eq!(owner.url(base), "https://git.example.com/gitea/acme/-/projects/12");
        assert_eq!(parse("https://git.example.com/gitea/acme/app"), None);
        assert_eq!(parse("https://git.example.com/acme/-/projects/1"), None);
        assert_eq!(parse("https://git.example.com/gitea/acme/-/projects/0"), None);
        assert_eq!(parse("https://git.example.com/gitea/acme/-/projects/1/columns"), None);
    }

    #[test]
    fn a_host_key_keeps_the_host_and_sub_path_without_scheme_or_port() {
        assert_eq!(host_key("http://localhost:3000/"), "localhost");
        assert_eq!(host_key("https://Git.Example.com/gitea"), "git.example.com/gitea");
        let key = "git.example.com/gitea";
        assert_eq!(owner_name("git.example.com/gitea/acme/app", key), Some("acme/app"));
        assert_eq!(owner_name("acme/app", "localhost"), None);
        assert_eq!(owner_name("localhostx/acme/app", "localhost"), None);
    }

    #[test]
    fn issue_and_pull_request_urls_give_their_repository_and_number() {
        assert_eq!(
            issue_path("http://git.test/sub/acme/app/issues/5"),
            Some(("acme/app".to_string(), 5))
        );
        assert_eq!(
            issue_path("http://git.test/acme/app/pulls/9#c"),
            Some(("acme/app".to_string(), 9))
        );
        assert_eq!(issue_path("http://git.test/acme/app/projects/9"), None);
        assert!(is_pull_url("http://git.test/acme/app/pulls/9"));
        assert!(!is_pull_url("http://git.test/acme/app/issues/9"));
    }

    #[test]
    fn times_in_the_server_zone_become_utc() {
        assert_eq!(utc("2026-11-29T10:00:00+01:00").as_deref(), Some("2026-11-29T09:00:00Z"));
        assert_eq!(utc("2026-11-29T00:30:00+02:00").as_deref(), Some("2026-11-28T22:30:00Z"));
        assert_eq!(utc("2026-11-29T20:00:00-05:30").as_deref(), Some("2026-11-30T01:30:00Z"));
        assert_eq!(utc("2026-11-29T10:00:00Z").as_deref(), Some("2026-11-29T10:00:00Z"));
        assert_eq!(utc("yesterday"), None);
    }

    #[test]
    fn gitea_28_and_later_is_supported_and_forgejo_is_not() {
        assert_eq!(supported_version("28.4.0").unwrap(), 28);
        assert_eq!(supported_version("29.0.0+dev-12-gabc").unwrap(), 29);
        let old = supported_version("1.27.3").unwrap_err().to_string();
        assert!(old.contains("Gitea 28 or later"), "{old}");
        let forgejo = supported_version("11.0.1+gitea-1.22.0").unwrap_err().to_string();
        assert!(forgejo.contains("Forgejo"), "{forgejo}");
    }

    #[test]
    fn gt_reports_the_http_status_on_stderr_and_an_answer_outside_2xx_is_no_failure() {
        // As gt 2.0.0 printed them against Gitea 28.4.0.
        let ok = b"HTTP/2.0 200 OK\nContent-Type: application/json;charset=utf-8\n\n";
        let reply = gt_reply(true, br#"{"version":"28.4.0"}"#, ok).unwrap();
        assert_eq!(reply.status, 200);
        assert_eq!(reply.body, r#"{"version":"28.4.0"}"#);
        let missing = b"HTTP/2.0 404 Not Found\nContent-Length: 72\n\n\
            Error: not found (HTTP 404 GET /api/v1/orgs/acme)\n";
        let reply = gt_reply(false, br#"{"message":"not found"}"#, missing).unwrap();
        assert_eq!(
            reply,
            Reply {
                status: 404,
                body: r#"{"message":"not found"}"#.into(),
            }
        );
        let signed_out = b"Error: account \"dev\" is not logged in on https://git.example.com \
            (accounts: lead)\n";
        let err = gt_reply(false, b"", signed_out).unwrap_err();
        assert_eq!(
            err.to_string(),
            "account \"dev\" is not logged in on https://git.example.com (accounts: lead)"
        );
        assert!(gt_reply(true, b"{}", b"").is_err());
    }

    #[test]
    fn the_last_move_on_the_board_is_a_move_into_the_current_column() {
        let timeline = events(vec![
            event("project_board", 4, "2026-11-29T09:00:00+01:00"),
            event("project_board", 9, "2026-11-29T09:30:00+01:00"),
            event("comment", 0, "2026-11-29T09:40:00+01:00"),
        ]);
        assert_eq!(
            person_move(&timeline, 4, "Ready", false),
            Some(StatusChange {
                actor: Some("lead".into()),
                was_automated: false,
                status: "Ready".into(),
                created_at: "2026-11-29T08:00:00Z".into(),
            })
        );
        assert_eq!(person_move(&timeline, 5, "Ready", false), None);
        assert!(person_move(&timeline, 4, "Ready", true).unwrap().was_automated);
    }

    #[test]
    fn putting_an_item_on_or_off_the_board_after_its_last_move_is_no_move() {
        let moved = event("project_board", 4, "2026-11-29T09:00:00+01:00");
        let readded = event("project", 4, "2026-11-29T09:10:00+01:00");
        let timeline = events(vec![moved.clone(), readded]);
        assert_eq!(person_move(&timeline, 4, "Ready", false), None);
        let mut removed = event("project", 0, "2026-11-29T09:10:00+01:00");
        removed["old_project_id"] = json!(4);
        let timeline = events(vec![moved, removed]);
        assert_eq!(person_move(&timeline, 4, "Ready", false), None);
    }

    #[test]
    fn only_closing_references_link_a_pull_request() {
        let reference = |action: &str, number: u32| {
            json!({
                "type": "pull_ref",
                "created_at": "2026-11-29T09:00:00+01:00",
                "ref_action": action,
                "ref_issue": issue(100 + i64::from(number), number, "pulls", "open"),
            })
        };
        let timeline = events(vec![
            reference("closes", 7),
            reference("none", 8),
            reference("neutered", 9),
            reference("closes", 7),
            reference("closes", 10),
        ]);
        assert_eq!(
            closing_pull_requests(&timeline),
            vec![("acme/app".to_string(), 7), ("acme/app".to_string(), 10)]
        );
    }

    #[test]
    fn the_combined_status_gives_the_checks() {
        let status: ApiCombinedStatus = serde_json::from_value(json!({
            "state": "failure",
            "statuses": [
                { "status": "failure", "context": "ci/test", "target_url": "http://ci/1" },
                { "status": "pending", "context": "ci/lint", "target_url": null },
                { "status": "success", "context": "ci/build", "target_url": "" },
            ]
        }))
        .unwrap();
        let (overall, failed, running) = checks(&status);
        assert_eq!(overall, Checks::Failing);
        assert_eq!(
            failed,
            vec![FailedCheck {
                name: "ci/test".into(),
                url: "http://ci/1".into(),
            }]
        );
        assert!(running);
        let none: ApiCombinedStatus =
            serde_json::from_value(json!({ "state": "", "statuses": null })).unwrap();
        assert_eq!(checks(&none).0, Checks::None);
        let warning: ApiCombinedStatus =
            serde_json::from_value(json!({ "state": "warning", "statuses": [] })).unwrap();
        assert_eq!(checks(&warning).0, Checks::Passing);
    }

    #[test]
    fn not_mergeable_is_a_conflict_only_on_a_settled_pull_request_that_is_no_draft() {
        let at = |draft: bool, mergeable: bool, updated: &str| {
            let mut value = pull(1, "b", "open");
            value["draft"] = json!(draft);
            value["mergeable"] = json!(mergeable);
            value["updated_at"] = json!(updated);
            let pull: ApiPull = serde_json::from_value(value).unwrap();
            super::mergeable(&pull, "2026-11-29T12:00:00Z")
        };
        assert_eq!(at(false, false, "2026-11-29T12:57:00+01:00"), Mergeable::Conflicts);
        assert_eq!(at(false, false, "2026-11-29T12:59:00+01:00"), Mergeable::Unknown);
        assert_eq!(at(true, false, "2026-11-29T10:00:00+01:00"), Mergeable::Unknown);
        assert_eq!(at(false, true, "2026-11-29T12:59:00+01:00"), Mergeable::Yes);
    }

    #[test]
    fn a_draft_prefix_comes_off_the_title() {
        assert_eq!(without_draft_prefix("WIP: Fix it"), "Fix it");
        assert_eq!(without_draft_prefix("[wip] wip: Fix it"), "Fix it");
        assert_eq!(without_draft_prefix("Fix WIP: later"), "Fix WIP: later");
    }

    fn org_board(fake: &Fake) {
        let path = "orgs/acme/projects/4";
        fake.on("GET", "orgs/acme", 200, json!({ "id": 1, "username": "acme" }));
        fake.on("GET", path, 200, json!({ "id": 4, "title": "Work", "is_closed": false }));
        fake.on(
            "GET",
            &page(&format!("{path}/columns")),
            200,
            json!([
                { "id": 12, "title": "Ready", "default": false, "sorting": 2 },
                { "id": 11, "title": "Todo", "default": true, "sorting": 1 },
                { "id": 13, "title": "Done", "default": false, "sorting": 3 },
            ]),
        );
        fake.on("GET", &page(&format!("{path}/columns/13/issues")), 200, json!(null));
        let mut assigned = issue(201, 1, "issues", "open");
        assigned["assignees"] = json!([user("dev")]);
        let todo = json!([issue(200, 2, "issues", "open")]);
        fake.on("GET", &page(&format!("{path}/columns/11/issues")), 200, todo);
        let ready = json!([assigned, issue(202, 3, "pulls", "closed")]);
        fake.on("GET", &page(&format!("{path}/columns/12/issues")), 200, ready);
    }

    #[test]
    fn an_organisation_board_reads_its_columns_in_order_and_their_items() {
        let (gitea, fake) = instance("http://git.test/", "28.4.0");
        org_board(&fake);
        let board = gitea.read_board("http://git.test/acme/-/projects/4").unwrap();
        assert_eq!(board.id, "orgs/acme/projects/4");
        assert_eq!(board.url, "http://git.test/acme/-/projects/4");
        assert_eq!(board.title, "Work");
        let names: Vec<&str> = board.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["Todo", "Ready", "Done"]);
        assert_eq!(board.items.len(), 3);
        let item = &board.items[1];
        assert_eq!(item.id, "http://git.test/api/v1/orgs/acme/projects/4/issues/201");
        assert_eq!(item.content_id.as_deref(), Some("http://git.test/acme/app/issues/1"));
        assert_eq!(item.repository.as_deref(), Some("git.test/acme/app"));
        assert_eq!(item.assignees, ["dev"]);
        assert_eq!(item.column_id.as_deref(), Some("12"));
        assert_eq!(item.updated_at, "2026-11-29T09:00:00Z");
        let merged = &board.items[2];
        assert_eq!((merged.kind, merged.state), (ItemKind::PullRequest, ItemState::Merged));
        assert!(!board.truncated);
    }

    #[test]
    fn another_users_board_and_forgejo_are_refused() {
        let (gitea, _) = instance("http://other-user.test", "28.4.0");
        let err = gitea.read_board("http://other-user.test/ana/-/projects/4").unwrap_err();
        assert!(err.to_string().contains("only to that user"), "{err}");
        let (forgejo, _) = instance("http://forgejo.test", "11.0.1+gitea-1.22.0");
        let err = forgejo.read_board("http://forgejo.test/acme/app/projects/1").unwrap_err();
        assert!(err.to_string().contains("Forgejo"), "{err}");
    }

    #[test]
    fn trigger_reads_take_the_column_from_the_board_and_hold_the_default_column() {
        let (gitea, fake) = instance("http://git.test", "28.4.0");
        org_board(&fake);
        let board = gitea.read_board("http://git.test/acme/-/projects/4").unwrap();
        let moved = json!([event("project_board", 4, "2026-11-29T11:00:00+01:00")]);
        for number in [1, 2] {
            let timeline = page(&format!("repos/acme/app/issues/{number}/timeline"));
            fake.on("GET", &timeline, 200, moved.clone());
        }
        fake.on("GET", &page("repos/acme/app/issues/3/timeline"), 200, json!([]));
        fake.on("GET", "repos/acme/app/pulls/3", 200, pull(3, "fix", "closed"));
        let ids: Vec<String> = board.items.iter().filter_map(|i| i.content_id.clone()).collect();
        let reads = gitea.trigger_reads(&board, &ids).unwrap();
        let ready = &reads.changes["http://git.test/acme/app/issues/1"];
        assert_eq!(ready.status, "Ready");
        assert_eq!(ready.created_at, "2026-11-29T10:00:00Z");
        assert!(!reads.changes.contains_key("http://git.test/acme/app/issues/2"));
        assert_eq!(reads.linked["http://git.test/acme/app/issues/1"], []);
        let head = &reads.heads["http://git.test/acme/app/pulls/3"];
        assert_eq!(head.repository.as_deref(), Some("git.test/acme/app"));
        assert!(head.maintainer_can_modify && !head.is_cross_repository);
    }

    #[test]
    fn on_gitea_29_every_move_may_be_a_workflows() {
        let (gitea, fake) = instance("http://git29.test", "29.0.0");
        org_board(&fake);
        let board = gitea.read_board("http://git29.test/acme/-/projects/4").unwrap();
        let moved = json!([event("project_board", 4, "2026-11-29T11:00:00+01:00")]);
        fake.on("GET", &page("repos/acme/app/issues/1/timeline"), 200, moved);
        let id = "http://git.test/acme/app/issues/1".to_string();
        let reads = gitea.trigger_reads(&board, std::slice::from_ref(&id)).unwrap();
        assert!(reads.changes[&id].was_automated);
    }

    #[test]
    fn write_access_is_unknown_when_gitea_refuses_to_say() {
        let (gitea, fake) = instance("http://git.test", "28.4.0");
        let path = "repos/acme/app/collaborators/lead/permission";
        fake.on("GET", path, 403, json!({ "message": "forbidden" }));
        assert!(gitea.can_write("git.test/acme/app", "lead").is_err());
        fake.on("GET", path, 200, json!({ "permission": "owner" }));
        assert!(gitea.can_write("git.test/acme/app", "lead").unwrap());
        fake.on("GET", path, 200, json!({ "permission": "read" }));
        assert!(!gitea.can_write("git.test/acme/app", "lead").unwrap());
        assert!(gitea.can_write("github.com/acme/app", "lead").is_err());
    }

    #[test]
    fn writes_move_assign_and_comment_through_the_rest_api() {
        let (gitea, fake) = instance("http://git.test", "28.4.0");
        org_board(&fake);
        let board = gitea.read_board("http://git.test/acme/-/projects/4").unwrap();
        fake.on("POST", "orgs/acme/projects/4/issues/201/move", 204, json!(null));
        fake.on("POST", "repos/acme/app/issues/1/assignees", 201, json!({}));
        let comment = json!({
            "html_url": "http://git.test/acme/app/issues/1#issuecomment-5",
            "user": user("dev"),
            "body": "Hi",
            "created_at": "2026-11-29T13:00:00+01:00",
        });
        fake.on("POST", "repos/acme/app/issues/1/comments", 201, comment);
        gitea.move_item(&board, &board.items[1].id, "11").unwrap();
        let viewer = gitea.viewer().unwrap();
        gitea.assign("http://git.test/acme/app/issues/1", &viewer).unwrap();
        let posted = gitea.add_comment("http://git.test/acme/app/issues/1", "Hi").unwrap();
        assert_eq!(posted.created_at, "2026-11-29T12:00:00Z");
        let writes = fake.writes();
        assert_eq!(writes[0].2.as_deref(), Some(r#"{"column_id":11}"#));
        assert_eq!(writes[1].2.as_deref(), Some(r#"{"assignees":["dev"]}"#));
        assert_eq!(writes[2].2.as_deref(), Some(r#"{"body":"Hi"}"#));
    }

    #[test]
    fn marking_ready_edits_the_draft_prefix_off_the_title() {
        let (gitea, fake) = instance("http://git.test", "28.4.0");
        fake.on("GET", "repos/acme/app/pulls/4", 200, pull(4, "fix", "open"));
        fake.on("PATCH", "repos/acme/app/pulls/4", 201, json!({}));
        gitea.mark_ready("http://git.test/acme/app/pulls/4").unwrap();
        assert_eq!(fake.writes()[0].2.as_deref(), Some(r#"{"title":"Fix it"}"#));
        let mut still_draft = pull(4, "fix", "open");
        still_draft["draft"] = json!(true);
        fake.on("GET", "repos/acme/app/pulls/4", 200, still_draft);
        assert!(gitea.mark_ready("http://git.test/acme/app/pulls/4").is_err());
    }

    #[test]
    fn before_posting_finds_the_column_and_a_comment_posted_this_round() {
        let (gitea, fake) = instance("http://git.test", "28.4.0");
        org_board(&fake);
        let comments = json!([
            { "html_url": "http://c/1", "user": user("dev"), "body": "Findings\r\n",
              "created_at": "2026-11-29T09:00:00+01:00" },
            { "html_url": "http://c/2", "user": user("dev"), "body": "Findings",
              "created_at": "2026-11-29T11:00:00+01:00" },
        ]);
        fake.on("GET", "repos/acme/app/issues/1/comments", 200, comments);
        let item = "http://git.test/api/v1/orgs/acme/projects/4/issues/201";
        let subject = "http://git.test/acme/app/issues/1";
        let found = gitea
            .before_posting(item, subject, "2026-11-29T09:30:00Z", "Findings")
            .unwrap();
        assert_eq!(found.column_id.as_deref(), Some("12"));
        assert_eq!(found.posted.as_deref(), Some("http://c/2"));
    }

    #[test]
    fn an_item_is_in_the_column_that_lists_it_and_in_none_off_the_board() {
        let (gitea, fake) = instance("http://git.test", "28.4.0");
        org_board(&fake);
        let listed = "http://git.test/api/v1/orgs/acme/projects/4/issues/201";
        assert_eq!(gitea.item_column(listed).unwrap().as_deref(), Some("12"));
        let off = "http://git.test/api/v1/orgs/acme/projects/4/issues/999";
        assert_eq!(gitea.item_column(off).unwrap(), None);
        let elsewhere = "http://other.test/api/v1/orgs/acme/projects/4/issues/201";
        assert!(gitea.item_column(elsewhere).is_err());
    }

    #[test]
    fn the_pull_requests_of_a_branch_are_its_own_open_or_merged_ones_newest_first() {
        let (gitea, fake) = instance("http://git.test", "28.4.0");
        let mut fork = pull(5, "fix", "open");
        fork["head"]["repo"] = json!({ "id": 2, "full_name": "ana/app" });
        let mut merged = pull(3, "fix", "closed");
        merged["merged"] = json!(true);
        let closed = pull(2, "fix", "closed");
        let pulls = json!([closed, merged, fork, pull(4, "fix", "open"), pull(6, "x", "open")]);
        let list = page("repos/acme/app/pulls?state=all&sort=recentupdate");
        fake.on("GET", &list, 200, pulls);
        for number in [3, 4] {
            let reviews = page(&format!("repos/acme/app/pulls/{number}/reviews"));
            fake.on("GET", &reviews, 200, json!([]));
            let comments = format!("repos/acme/app/issues/{number}/comments");
            fake.on("GET", &comments, 200, json!([]));
        }
        let status = json!({ "state": "pending", "statuses": [] });
        fake.on("GET", "repos/acme/app/commits/abc/status", 200, status);
        let found = gitea.pull_requests("git.test/acme/app", "fix").unwrap();
        let numbers: Vec<u32> = found.iter().map(|pr| pr.number).collect();
        assert_eq!(numbers, [4, 3]);
        assert_eq!(found[0].checks, Checks::Running);
        assert_eq!(found[1].state, PullRequestState::Merged);
    }

    #[test]
    fn a_turn_read_of_an_issue_reads_its_newest_open_closing_pull_request() {
        let (gitea, fake) = instance("http://git.test", "28.4.0");
        let reference = |number: u32| {
            json!({
                "type": "pull_ref",
                "ref_action": "closes",
                "created_at": "2026-11-29T09:00:00Z",
                "ref_issue": issue(100 + i64::from(number), number, "pulls", "open"),
            })
        };
        let timeline = json!([reference(2), reference(3)]);
        fake.on("GET", &page("repos/acme/app/issues/1/timeline"), 200, timeline);
        fake.on("GET", "repos/acme/app/pulls/2", 200, pull(2, "a", "open"));
        fake.on("GET", "repos/acme/app/pulls/3", 200, pull(3, "b", "open"));
        let status = json!({ "state": "success" });
        fake.on("GET", "repos/acme/app/commits/abc/status", 200, status);
        let reviews = json!([
            { "id": 1, "user": user("ana"), "state": "APPROVED",
              "submitted_at": "2026-11-29T11:00:00+01:00" },
            { "id": 2, "user": user("dev"), "state": "COMMENT",
              "submitted_at": "2026-11-29T11:30:00+01:00" },
            { "id": 3, "user": user("bob"), "state": "PENDING",
              "submitted_at": "0001-01-01T00:00:00Z" },
        ]);
        fake.on("GET", &page("repos/acme/app/pulls/3/reviews"), 200, reviews);
        let id = "http://git.test/acme/app/issues/1".to_string();
        let reads = gitea.turn_reads(std::slice::from_ref(&id)).unwrap();
        let open = reads[&id].clone().unwrap();
        assert_eq!(open.number, 3);
        assert_eq!(open.checks, Checks::Passing);
        assert_eq!(open.requested, ["ana", "acme/web"]);
        assert_eq!(open.reviewed_at.as_deref(), Some("2026-11-29T10:00:00Z"));
    }
}
