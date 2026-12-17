//! The board: `board.file` opens an issue with a case's evidence in a private repository on
//! GitHub or Gitea, as an account of the host's own, and puts it on the board in *Todo*. Moving it
//! on is the owner's: *Todo* starts nothing. See `docs/bots/connectors.md` §13.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use reqwest::{Method, StatusCode};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use crate::actions::BOARD_FILE;
use crate::api::AppState;
use crate::connectors::{Board, Connector, GitHost, GitKind};
use crate::runs::{Ran, Runner, Started, run_ref};
use crate::store::case_ref;
use crate::time::Millis;

pub mod follow;
pub mod issues;

/// How long one call to a Git host may take.
const PATIENCE: Duration = Duration::from_secs(30);
/// The most a Git host's answer may hold.
const ANSWER_MAX: usize = 4 * 1024 * 1024;
/// How many of its account's newest issues a run reads for one it filed already.
const LOOK_BACK: u32 = 50;
/// How long a run waits before it looks a second time for an issue whose answer was lost.
const SETTLE_PAUSE: Duration = Duration::from_secs(2);

/// A board, as the address of its page names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoardAt {
    /// A GitHub project, `https://github.com/{orgs|users}/<login>/projects/<number>`.
    GitHub {
        /// Whether an organisation owns it, not a user.
        org: bool,
        /// Its owner.
        login: String,
        /// Its number.
        number: u64,
    },
    /// A Gitea project: `<url>/<owner>/<repo>/projects/<id>` for a repository's,
    /// `<url>/<owner>/-/projects/<id>` for an organisation's or a user's.
    Gitea {
        /// Its owner.
        owner: String,
        /// The repository it belongs to, for a repository's.
        repo: Option<String>,
        /// Its id.
        id: u64,
    },
}

/// The board `url` names on `host`; `None` when it names none there.
pub fn board_at(host: &GitHost, url: &str) -> Option<BoardAt> {
    let url = url.split(['?', '#']).next()?.trim_end_matches('/');
    let number = |text: &str| text.parse::<u64>().ok().filter(|n| *n > 0);
    match host.kind {
        GitKind::GitHub => {
            let rest = url.strip_prefix("https://github.com/")?;
            let parts: Vec<&str> = rest.split('/').collect();
            let [owner_kind, login, "projects", n] = parts.as_slice() else {
                return None;
            };
            let org = match *owner_kind {
                "orgs" => true,
                "users" => false,
                _ => return None,
            };
            is_part(login).then_some(())?;
            Some(BoardAt::GitHub { org, login: login.to_string(), number: number(n)? })
        }
        GitKind::Gitea => {
            let base = host.api();
            let head = url.get(..base.len())?;
            if !head.eq_ignore_ascii_case(&base) {
                return None;
            }
            let rest = url[base.len()..].strip_prefix('/')?;
            let parts: Vec<&str> = rest.split('/').collect();
            let [owner, repo, "projects", id] = parts.as_slice() else {
                return None;
            };
            is_part(owner).then_some(())?;
            let repo = match *repo {
                "-" => None,
                repo if is_part(repo) => Some(repo.to_string()),
                _ => return None,
            };
            Some(BoardAt::Gitea { owner: owner.to_string(), repo, id: number(id)? })
        }
    }
}

/// `<host>/<owner>/<repo>` split in three, when it is one.
pub fn repo_parts(key: &str) -> Option<(&str, &str, &str)> {
    let mut parts = key.split('/');
    let (host, owner, repo) = (parts.next()?, parts.next()?, parts.next()?);
    let fine = parts.next().is_none() && !host.is_empty() && is_part(owner) && is_part(repo);
    fine.then_some((host, owner, repo))
}

/// An owner's or a repository's name: letters, digits, `-`, `_` and `.`, not starting with `.`.
fn is_part(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('.')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

/// Whether a column or a status by this name is *Todo*: `Todo`, `To do` or `Backlog`, its case,
/// punctuation and emoji aside.
pub fn is_todo(name: &str) -> bool {
    let plain: String = name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    matches!(plain.as_str(), "todo" | "backlog")
}

/// The subject of issue `number` of repository `key` on the board connector `connector`.
pub fn subject(connector: &str, key: &str, number: u64) -> String {
    format!("{connector}:{key}#{number}")
}

/// What went wrong talking to a Git host.
#[derive(Debug)]
enum Failed {
    /// It refused, or the request never reached it.
    Refused(String),
    /// The request went out and no answer said what became of it.
    Unknown(String),
    /// A read answered 404 or 410: what it asked for is not there, or the account cannot see it.
    Missing(String),
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failed::Refused(why) | Failed::Unknown(why) | Failed::Missing(why) => {
                f.write_str(why)
            }
        }
    }
}

/// An issue the host filed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Issue {
    /// Its number in its repository.
    number: u64,
    /// GitHub's node id, or Gitea's issue id: what a board takes it by.
    id: String,
    /// Its page.
    url: String,
}

/// A Git host's API, as the host's own account.
struct Api {
    kind: GitKind,
    base: String,
    token: String,
    client: reqwest::Client,
}

impl Api {
    fn new(host: &GitHost, token: String) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(PATIENCE)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("codescope-bots")
            .build()?;
        Ok(Api { kind: host.kind, base: host.api(), token, client })
    }

    fn url(&self, path: &str) -> String {
        match self.kind {
            GitKind::GitHub => format!("{}/{path}", self.base),
            GitKind::Gitea => format!("{}/api/v1/{path}", self.base),
        }
    }

    fn graphql_url(&self) -> String {
        match self.base.strip_suffix("/api/v3") {
            // GitHub Enterprise Server answers GraphQL beside its REST API, not under it.
            Some(server) => format!("{server}/api/graphql"),
            None => format!("{}/graphql", self.base),
        }
    }

    fn place(&self, url: &str) -> String {
        let shown = url.split('?').next().unwrap_or(url);
        let host = match self.kind {
            GitKind::GitHub => "GitHub",
            GitKind::Gitea => "Gitea",
        };
        format!("{host} at {shown}")
    }

    async fn call(&self, method: Method, url: &str, body: Option<&Value>) -> Result<Value, Failed> {
        let auth = match self.kind {
            GitKind::GitHub => format!("Bearer {}", self.token),
            GitKind::Gitea => format!("token {}", self.token),
        };
        let mut request = self
            .client
            .request(method.clone(), url)
            .header(reqwest::header::AUTHORIZATION, auth)
            .header(reqwest::header::ACCEPT, "application/json");
        if self.kind == GitKind::GitHub {
            request = request.header("X-GitHub-Api-Version", "2022-11-28");
        }
        if let Some(body) = body {
            request = request
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.to_string());
        }
        let at = self.place(url);
        let response = match request.send().await {
            Ok(response) => response,
            Err(error) if error.is_connect() || method == Method::GET => {
                return Err(Failed::Refused(format!("reaching {at}: {error}")));
            }
            Err(error) => return Err(Failed::Unknown(format!("{at}: {error}"))),
        };
        let status = response.status();
        let answer = answer_of(response).await;
        if status.is_success() {
            return answer.map_err(|error| Failed::Unknown(format!("{at}: {error:#}")));
        }
        let said = answer.ok().and_then(|a| a["message"].as_str().map(str::to_string));
        let said = said.map(|m| format!(": {}", crate::reads::clip(&m, 200))).unwrap_or_default();
        let why = match status {
            StatusCode::UNAUTHORIZED => format!("{at} refuses the token ({status}){said}"),
            StatusCode::NOT_FOUND => {
                format!("{at} answers 404{said}: it is not there, or the account cannot see it")
            }
            _ => format!("{at} answers {status}{said}"),
        };
        if status.is_server_error() && method != Method::GET {
            return Err(Failed::Unknown(why));
        }
        if matches!(status, StatusCode::NOT_FOUND | StatusCode::GONE) && method == Method::GET {
            return Err(Failed::Missing(why));
        }
        Err(Failed::Refused(why))
    }

    async fn get(&self, path: &str) -> Result<Value, Failed> {
        self.call(Method::GET, &self.url(path), None).await
    }

    async fn graphql(&self, query: &str, variables: Value) -> Result<Value, Failed> {
        let body = json!({ "query": query, "variables": variables });
        let answer = self.call(Method::POST, &self.graphql_url(), Some(&body)).await?;
        if let Some(errors) = answer["errors"].as_array().filter(|e| !e.is_empty()) {
            let said: Vec<&str> = errors.iter().filter_map(|e| e["message"].as_str()).collect();
            let said = crate::reads::clip(&said.join("; "), 300);
            let at = self.place(&self.graphql_url());
            return Err(Failed::Refused(format!("{at} says: {said}")));
        }
        Ok(answer["data"].clone())
    }

    /// The login of the host's own account.
    async fn login(&self) -> Result<String, Failed> {
        let user = self.get("user").await?;
        let login = user["login"].as_str().filter(|l| !l.is_empty());
        login.map(str::to_string).ok_or_else(|| Failed::Refused("the account has no login".into()))
    }

    /// Why `owner/repo` is no place for a customer's words, when it is not private.
    async fn private(&self, owner: &str, repo: &str) -> Result<Option<String>, Failed> {
        let found = self.get(&format!("repos/{owner}/{repo}")).await?;
        let private = found["private"].as_bool() == Some(true);
        let internal = found["internal"].as_bool() == Some(true)
            || found["visibility"].as_str().is_some_and(|v| v != "private");
        Ok(match (private, internal) {
            (true, false) => None,
            (true, true) => {
                Some(format!("{owner}/{repo} is internal, open to everyone on its host"))
            }
            (false, _) => Some(format!("{owner}/{repo} is public")),
        })
    }

    /// The issue `login` opened in `owner/repo` with `marker` in its text, among its newest.
    async fn filed_before(
        &self,
        owner: &str,
        repo: &str,
        login: &str,
        marker: &str,
    ) -> Result<Option<Issue>, Failed> {
        let path = match self.kind {
            GitKind::GitHub => format!(
                "repos/{owner}/{repo}/issues?creator={login}&state=all&sort=created&\
                 direction=desc&per_page={LOOK_BACK}"
            ),
            GitKind::Gitea => format!(
                "repos/{owner}/{repo}/issues?type=issues&state=all&created_by={login}&\
                 limit={LOOK_BACK}"
            ),
        };
        let listed = self.get(&path).await?;
        let issues = listed.as_array().map(Vec::as_slice).unwrap_or_default();
        let mine = issues.iter().find(|issue| {
            issue["pull_request"].is_null()
                // Only at the end, which the host writes: the bot's text, a customer's words
                // in it, comes before and could carry any run's marker.
                && issue["body"].as_str().is_some_and(|body| body.trim_end().ends_with(marker))
        });
        Ok(mine.and_then(|issue| self.issue(issue)))
    }

    fn issue(&self, issue: &Value) -> Option<Issue> {
        let id = match self.kind {
            GitKind::GitHub => issue["node_id"].as_str()?.to_string(),
            GitKind::Gitea => issue["id"].as_u64()?.to_string(),
        };
        Some(Issue {
            number: issue["number"].as_u64()?,
            id,
            url: issue["html_url"].as_str().unwrap_or_default().to_string(),
        })
    }

    async fn open(
        &self,
        owner: &str,
        repo: &str,
        title: &str,
        body: &str,
    ) -> Result<Issue, Failed> {
        let url = self.url(&format!("repos/{owner}/{repo}/issues"));
        let asked = json!({ "title": title, "body": body });
        let made = self.call(Method::POST, &url, Some(&asked)).await?;
        self.issue(&made).ok_or_else(|| {
            Failed::Unknown(format!("{} answered with no issue", self.place(&url)))
        })
    }

    /// Whether `issue` of `owner/repo` is on `board` already, in whatever column.
    async fn on_board(
        &self,
        board: &BoardAt,
        issue: &Issue,
        owner: &str,
        repo: &str,
    ) -> Result<bool> {
        match board {
            BoardAt::GitHub { org, login, number } => {
                let (project, _, _) = self.github_board(*org, login, *number).await?;
                let query = "query($issue: ID!) { node(id: $issue) { ... on Issue {
                    projectItems(first: 50) { nodes { project { id } } } } } }";
                let found = self.graphql(query, json!({ "issue": issue.id })).await?;
                let nodes = found["node"]["projectItems"]["nodes"].as_array();
                let nodes = nodes.map(Vec::as_slice).unwrap_or_default();
                Ok(nodes.iter().any(|n| n["project"]["id"].as_str() == Some(project.as_str())))
            }
            BoardAt::Gitea { id, .. } => {
                let number = issue.number;
                let path = format!("repos/{owner}/{repo}/issues/{number}/timeline?limit=50");
                let events = self.get(&path).await?;
                let events = events.as_array().map(Vec::as_slice).unwrap_or_default();
                Ok(events.iter().any(|e| {
                    matches!(e["type"].as_str(), Some("project" | "project_board"))
                        && e["project_id"].as_u64() == Some(*id)
                }))
            }
        }
    }

    /// Puts `issue` on `board` in its *Todo*; answers the column's name.
    async fn put_on(&self, board: &BoardAt, issue: &Issue, login: &str) -> Result<String> {
        match board {
            BoardAt::GitHub { org, login: owner, number } => {
                self.put_on_github(*org, owner, *number, issue).await
            }
            BoardAt::Gitea { owner, repo, id } => {
                let path = match repo {
                    Some(repo) => format!("repos/{owner}/{repo}/projects/{id}"),
                    None if self.get(&format!("orgs/{owner}")).await.is_ok() => {
                        format!("orgs/{owner}/projects/{id}")
                    }
                    None if owner.eq_ignore_ascii_case(login) => format!("user/projects/{id}"),
                    None => bail!(
                        "the board is {owner}'s, a user's, and Gitea shows a user's board only to \
                         that user: put it on an organisation or on the repository"
                    ),
                };
                let columns = self.get(&format!("{path}/columns?limit=50")).await?;
                let columns = columns.as_array().map(Vec::as_slice).unwrap_or_default();
                let todo = columns
                    .iter()
                    .find(|c| c["title"].as_str().is_some_and(is_todo))
                    .ok_or_else(|| anyhow!("the board has no column Todo, To do or Backlog"))?;
                let (column, name) = (todo["id"].as_u64().unwrap_or_default(), &todo["title"]);
                let url = self.url(&format!("{path}/columns/{column}/issues/{}", issue.id));
                self.call(Method::POST, &url, None).await?;
                Ok(name.as_str().unwrap_or("Todo").to_string())
            }
        }
    }

    /// GitHub board `number` of `owner`: its id, its Status field's id, and the Todo option.
    async fn github_board(
        &self,
        org: bool,
        owner: &str,
        number: u64,
    ) -> Result<(String, String, Value)> {
        let owner_field = if org { "organization" } else { "user" };
        let query = format!(
            "query($login: String!, $number: Int!) {{ owner: {owner_field}(login: $login) {{
               projectV2(number: $number) {{ id field(name: \"Status\") {{
                 ... on ProjectV2SingleSelectField {{ id options {{ id name }} }} }} }} }} }}"
        );
        let found = self.graphql(&query, json!({ "login": owner, "number": number })).await?;
        let project = &found["owner"]["projectV2"];
        let project_id = project["id"].as_str().context("the account cannot see the board")?;
        let field = &project["field"];
        let field_id = field["id"].as_str().context("the board has no single-select Status")?;
        let options = field["options"].as_array().map(Vec::as_slice).unwrap_or_default();
        let todo = options
            .iter()
            .find(|o| o["name"].as_str().is_some_and(is_todo))
            .context("the board's Status has no Todo, To do or Backlog")?;
        Ok((project_id.to_string(), field_id.to_string(), todo.clone()))
    }

    async fn put_on_github(
        &self,
        org: bool,
        owner: &str,
        number: u64,
        issue: &Issue,
    ) -> Result<String> {
        let (project_id, field_id, todo) = self.github_board(org, owner, number).await?;
        let add = "mutation($project: ID!, $content: ID!) {
            addProjectV2ItemById(input: { projectId: $project, contentId: $content }) {
              item { id } } }";
        let added = self.graphql(add, json!({ "project": project_id, "content": issue.id })).await?;
        let item = added["addProjectV2ItemById"]["item"]["id"].as_str();
        let item = item.context("the board answered with no item")?;
        let set = "mutation($project: ID!, $item: ID!, $field: ID!, $option: String!) {
            updateProjectV2ItemFieldValue(input: { projectId: $project, itemId: $item,
              fieldId: $field, value: { singleSelectOptionId: $option } }) { clientMutationId } }";
        let option = todo["id"].as_str().unwrap_or_default();
        let variables =
            json!({ "project": project_id, "item": item, "field": field_id, "option": option });
        self.graphql(set, variables).await?;
        Ok(todo["name"].as_str().unwrap_or("Todo").to_string())
    }
}

impl From<Failed> for anyhow::Error {
    fn from(failed: Failed) -> Self {
        anyhow!("{failed}")
    }
}

async fn answer_of(mut response: reqwest::Response) -> Result<Value> {
    if response.content_length().is_some_and(|length| length > ANSWER_MAX as u64) {
        bail!("its answer is over 4 MiB");
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if bytes.len() + chunk.len() > ANSWER_MAX {
            bail!("its answer is over 4 MiB");
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&bytes).context("its answer is no JSON")
}

/// The runner of the board's action.
pub struct BoardHands {
    /// The host's state.
    pub state: AppState,
    /// The folder of named secrets.
    pub secrets: PathBuf,
}

impl Runner for BoardHands {
    fn run(&self, started: Started) -> Pin<Box<dyn Future<Output = Ran> + Send>> {
        let (state, secrets) = (self.state.clone(), self.secrets.clone());
        Box::pin(async move { run(&state, &secrets, &started).await })
    }
}

fn failed(why: String) -> Ran {
    Ran { error: Some(why), ..Ran::default() }
}

/// The board connector of `connectors`, by name.
pub(crate) fn the_board(
    connectors: &std::collections::BTreeMap<String, Connector>,
) -> Option<(&str, &Board)> {
    connectors.iter().find_map(|(name, connector)| match connector {
        Connector::Board(board) => Some((name.as_str(), board)),
        _ => None,
    })
}

/// The line a filed issue's text ends with, by which a run finds the issue it filed before. It
/// names the host's install, as a host installed afresh counts its cases and runs from 1 again.
pub fn marker(host: &str, case: i64, run: i64) -> String {
    format!("<!-- codescope-bots host={host} case={} run={} -->", case_ref(case), run_ref(run))
}

async fn run(state: &AppState, secrets: &Path, started: &Started) -> Ran {
    if started.body["action"].as_str() != Some(BOARD_FILE) {
        return failed(format!("the board runner has no action {:?}", started.body["action"]));
    }
    let input = |name: &str| started.body["input"][name].as_str().unwrap_or_default().to_string();
    let (key, title, text) = (input("repo"), input("title"), input("text"));
    let repo = state.repo();
    let Some((connector, board)) = the_board(&repo.connectors) else {
        return failed("connectors.json has no board".into());
    };
    let (Some(_), Some((host_name, owner, name))) = (board.repos.get(&key), repo_parts(&key)) else {
        return failed(format!("{key} is no repository the board files in; nothing was filed"));
    };
    let host = &board.hosts[host_name];
    let Some(on) = board_at(host, &board.repos[&key].board) else {
        return failed(format!("the board of {key} is no board's address; nothing was filed"));
    };
    let token = match crate::hooks::secret(secrets, &host.token.secret) {
        Ok(token) => token,
        Err(why) => return failed(format!("{why}; nothing was filed")),
    };
    let api = match Api::new(host, token) {
        Ok(api) => api,
        Err(error) => return failed(format!("{error:#}; nothing was filed")),
    };
    let (case, run) = (started.case, started.id);
    let known = state
        .db
        .write(move |tx| {
            let bot = crate::cases::get(tx, case)?.map(|c| c.bot);
            Ok((crate::devices::host_id(tx)?, bot))
        })
        .await;
    let (host_id, bot) = match known {
        Ok(known) => known,
        Err(error) => return failed(format!("reading the host's id: {error:#}; nothing was filed")),
    };
    let bot = bot.unwrap_or_else(|| "a bot".to_string());
    let marker = marker(&host_id, case, run);
    let body = format!(
        "{}\n\n---\nFiled by the bot {bot} from case {} on its bots host.\n{marker}\n",
        text.trim_end(),
        case_ref(case)
    );
    let refused = |failed: Failed| self::failed(format!("{failed}; nothing was filed"));
    let login = match api.login().await {
        Ok(login) => login,
        Err(why) => return refused(why),
    };
    let kept = state.db.read(move |conn| kept(conn, run)).await;
    let kept = match kept {
        Ok(kept) => kept,
        Err(error) => return failed(format!("reading what the run filed: {error:#}")),
    };
    if let Some((issue, column)) = kept {
        // A run retried after a restart, its issue kept: the issue may be past the newest the
        // look-back reads, and on the board where the owner moved it since.
        let key = key.clone();
        let settling = Settle { key, title, on, owner, name, login, issue, column };
        return settle(state, &api, settling).await;
    }
    match api.private(owner, name).await {
        Ok(None) => {}
        Ok(Some(why)) => {
            return failed(format!(
                "{why}, and a case's words go only in a private repository; nothing was filed"
            ));
        }
        Err(why) => return refused(why),
    }
    let earlier = match api.filed_before(owner, name, &login, &marker).await {
        Ok(earlier) => earlier,
        Err(why) => return refused(why),
    };
    let again = earlier.is_some();
    let issue = match earlier {
        Some(issue) => issue,
        None => match api.open(owner, name, &title, &body).await {
            Ok(issue) => issue,
            Err(Failed::Refused(why) | Failed::Missing(why)) => {
                return failed(format!("{why}; nothing was filed"));
            }
            // A failed run is not run again, and the bot's next try is a run of its own with
            // another marker: so the run settles here whether its issue is there.
            Err(Failed::Unknown(why)) => match look_again(&api, owner, name, &login, &marker)
                .await
            {
                Ok(Some(issue)) => issue,
                Ok(None) => {
                    return failed(format!(
                        "{why}, after the request went out, and no issue of this run is in \
                         {owner}/{name}: nothing was filed"
                    ));
                }
                Err(looking) => {
                    return Ran {
                        error: Some(format!(
                            "{why}, after the request went out, and looking for the issue \
                             failed ({looking}): whether the issue was filed is unknown"
                        )),
                        uncertain: true,
                        ..Ran::default()
                    };
                }
            },
        },
    };
    let named = format!("{key}#{}", issue.number);
    let filed = Filed {
        case,
        run,
        connector: connector.to_string(),
        repo: key.clone(),
        number: i64::try_from(issue.number).unwrap_or(i64::MAX),
        issue_id: issue.id.clone(),
        url: issue.url.clone(),
        title: title.clone(),
    };
    let now = state.now();
    let held = state.db.write(move |tx| record(tx, &filed, now)).await;
    if let Err(error) = held {
        return failed(format!("filed {named}, but the host could not keep it: {error:#}"));
    }
    if again {
        let (key, column) = (key.clone(), None);
        let settling = Settle { key, title, on, owner, name, login, issue, column };
        return settle(state, &api, settling).await;
    }
    let placed = api.put_on(&on, &issue, &login).await;
    let (number, now) = (i64::try_from(issue.number).unwrap_or(i64::MAX), state.now());
    let outcome = placed.as_ref().map(String::clone).map_err(|e| format!("{e:#}"));
    let key_kept = key.clone();
    let _ = state
        .db
        .write(move |tx| placement(tx, &key_kept, number, &outcome, now))
        .await;
    let filed = format!("Filed {named}");
    let output = match placed {
        Ok(column) => format!(
            "{filed}: {title:?}, {}. It is on the board in {column}; moving it on is the owner's.",
            issue.url
        ),
        Err(error) => format!(
            "{filed}: {title:?}, {}. Putting it on the board failed: {error:#}. The issue is \
             there; the owner can add it to the board.",
            issue.url
        ),
    };
    Ran { exit_code: Some(0), output, ..Ran::default() }
}

/// The issue `run` filed and the host kept, with the column it went into.
fn kept(conn: &Connection, run: i64) -> Result<Option<(Issue, Option<String>)>> {
    let row = conn
        .query_row(
            "SELECT number, issue_id, url, column_name FROM filed WHERE run_id = ?1",
            [run],
            |row| {
                let number: i64 = row.get(0)?;
                let issue = Issue {
                    number: u64::try_from(number).unwrap_or_default(),
                    id: row.get(1)?,
                    url: row.get(2)?,
                };
                Ok((issue, row.get(3)?))
            },
        )
        .optional()?;
    Ok(row)
}

/// Looks for the run's issue after the answer to filing it was lost, a second time after a
/// pause when it is not there at once.
async fn look_again(
    api: &Api,
    owner: &str,
    repo: &str,
    login: &str,
    marker: &str,
) -> Result<Option<Issue>, Failed> {
    if let Some(issue) = api.filed_before(owner, repo, login, marker).await? {
        return Ok(Some(issue));
    }
    tokio::time::sleep(SETTLE_PAUSE).await;
    api.filed_before(owner, repo, login, marker).await
}

/// A run that found the issue it filed before: what it reports, and the board step only when
/// the issue is on no board yet.
struct Settle<'a> {
    key: String,
    title: String,
    on: BoardAt,
    owner: &'a str,
    name: &'a str,
    login: String,
    issue: Issue,
    column: Option<String>,
}

async fn settle(state: &AppState, api: &Api, settle: Settle<'_>) -> Ran {
    let Settle { key, title, on, owner, name, login, issue, column } = settle;
    let filed = format!(
        "{key}#{} was filed already, by this run before the host stopped: {title:?}, {}.",
        issue.number, issue.url
    );
    let output = match column {
        Some(column) => format!("{filed} It went on the board in {column} then."),
        None => match api.on_board(&on, &issue, owner, name).await {
            Ok(true) => format!(
                "{filed} It is on the board already; the host left it where it is, as the owner \
                 may have moved it."
            ),
            Ok(false) => {
                let placed = api.put_on(&on, &issue, &login).await;
                let outcome = placed.as_ref().map(String::clone).map_err(|e| format!("{e:#}"));
                let number = i64::try_from(issue.number).unwrap_or(i64::MAX);
                let (kept_key, now) = (key.clone(), state.now());
                let _ = state
                    .db
                    .write(move |tx| placement(tx, &kept_key, number, &outcome, now))
                    .await;
                match placed {
                    Ok(column) => format!("{filed} It is on the board in {column} now."),
                    Err(error) => format!("{filed} Putting it on the board failed: {error:#}."),
                }
            }
            Err(error) => format!(
                "{filed} Whether it is on the board could not be read ({error:#}), so the host \
                 left the board alone."
            ),
        },
    };
    Ran { exit_code: Some(0), output, ..Ran::default() }
}

/// An issue a run filed.
struct Filed {
    case: i64,
    run: i64,
    connector: String,
    repo: String,
    number: i64,
    issue_id: String,
    url: String,
    title: String,
}

/// Keeps `filed`, has its case hold the issue's subject, and notes the handoff on the case.
fn record(conn: &Connection, filed: &Filed, now: Millis) -> Result<()> {
    let inserted = conn.execute(
        "INSERT INTO filed (case_id, run_id, connector, repo, number, issue_id, url, title,
                            filed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) ON CONFLICT (repo, number) DO NOTHING",
        params![
            filed.case,
            filed.run,
            filed.connector,
            filed.repo,
            filed.number,
            filed.issue_id,
            filed.url,
            filed.title,
            now
        ],
    )?;
    let number = u64::try_from(filed.number)?;
    let subject = subject(&filed.connector, &filed.repo, number);
    crate::cases::hold_subject(conn, filed.case, &subject, now)?;
    if inserted == 1 {
        follow::start(conn, &filed.connector, &filed.repo, number, now)?;
        let entry = json!({ "to": "board", "issue": format!("{}#{}", filed.repo, filed.number),
                            "url": filed.url, "title": filed.title, "run": run_ref(filed.run) });
        crate::cases::timeline(conn, filed.case, "handoff", entry, now)?;
    }
    Ok(())
}

fn placement(
    conn: &Connection,
    repo: &str,
    number: i64,
    outcome: &std::result::Result<String, String>,
    now: Millis,
) -> Result<()> {
    let (column, error) = match outcome {
        Ok(column) => (Some(column.as_str()), None),
        Err(error) => (None, Some(error.as_str())),
    };
    conn.execute(
        "UPDATE filed SET column_name = ?3, placed_at = CASE WHEN ?3 IS NULL THEN NULL ELSE ?5 END,
                          place_error = ?4
         WHERE repo = ?1 AND number = ?2",
        params![repo, number, column, error, now],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests;
