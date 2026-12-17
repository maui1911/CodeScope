//! The board's events: the host follows each issue `board.file` filed, and each one a bot had its
//! case follow, until it is closed, and every five minutes reads its new comments, the pull
//! requests that name it, and its close. Each becomes an event on the issue's subject, which
//! every case that filed or follows it holds. See `docs/bots/connectors.md` §13.

use std::collections::BTreeSet;

use anyhow::{Result, anyhow, bail};
use codescope_bots_proto::Event;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use super::{Api, Failed, repo_parts};
use crate::api::AppState;
use crate::connectors::{Board, GitKind};
use crate::hooks;
use crate::router::{self, Routed};
use crate::time::{Millis, parse_rfc3339, rfc3339};

/// The kind of identity the board reports: `<host>:<login>`, such as `github:ann`.
pub const IDENTITY: &str = "git";
/// A comment on the issue.
pub const COMMENTED: &str = "issue.commented";
/// A pull request that names the issue.
pub const PULL_REQUEST: &str = "issue.pull_request";
/// That pull request, merged.
pub const MERGED: &str = "issue.pull_request_merged";
/// The issue, closed; the host follows it no further.
pub const CLOSED: &str = "issue.closed";
/// How many issues one round reads, those read longest ago first.
const FOLLOWED_A_ROUND: usize = 50;
/// The most of a comment an event carries, in characters.
const TEXT_MAX: usize = 4000;
/// How many pages of an issue's comments, and of its timeline, a round reads.
const PAGES: u32 = 5;

/// An issue the host follows.
#[derive(Debug, Clone)]
struct Followed {
    id: i64,
    repo: String,
    number: u64,
    /// When a case last came to follow it, as the round read it.
    followed_at: Millis,
    /// Comments updated from this time on are read, RFC 3339.
    since: String,
}

/// Reads the issues board `name` follows and routes what is new; a failure is its health.
pub async fn reconcile(state: &AppState, secrets: &std::path::Path, name: &str, board: &Board) {
    let outcome = reconcile_once(state, secrets, name, board).await;
    hooks::reconciled(state, name, outcome).await;
}

async fn reconcile_once(
    state: &AppState,
    secrets: &std::path::Path,
    name: &str,
    board: &Board,
) -> Result<(Vec<String>, usize)> {
    let owned = name.to_string();
    let followed = state.db.read(move |conn| followed(conn, &owned)).await?;
    let mut apis: Vec<(String, Account)> = Vec::new();
    let (mut reported, mut failures) = (Vec::new(), Vec::new());
    for issue in followed {
        let named = format!("{}#{}", issue.repo, issue.number);
        // Read or not, the issue goes to the back of the line, so one that keeps failing
        // starves none behind it.
        let (id, now) = (issue.id, state.now());
        state.db.write(move |tx| tried(tx, id, now)).await?;
        let Some((host_name, owner, repo)) = repo_parts(&issue.repo) else {
            failures.push(format!("{named} is no <host>/<owner>/<repo>"));
            continue;
        };
        if !apis.iter().any(|(name, _)| name == host_name) {
            let api = account(board, secrets, host_name).await;
            apis.push((host_name.to_string(), api));
        }
        let Some((_, api)) = apis.iter().find(|(name, _)| name == host_name) else {
            continue;
        };
        let (api, login) = match api {
            Ok(api) => (&api.0, api.1.as_str()),
            Err(why) => {
                failures.push(format!("{named}: {why}"));
                continue;
            }
        };
        let at = Place { connector: name, host: host_name, owner, repo, login };
        match read(api, &at, &issue).await {
            Ok(read) => {
                let (repo, now, issue) = (state.repo(), state.now(), issue.clone());
                let connector = name.to_string();
                let shown = state
                    .db
                    .write(move |tx| keep(tx, &repo, &connector, &issue, read, now))
                    .await?;
                reported.extend(shown);
            }
            Err(error) => failures.push(format!("{named}: {error:#}")),
        }
    }
    if !failures.is_empty() {
        bail!("the board could not read {}", failures.join("; "));
    }
    Ok((reported, 0))
}

/// A Git host's API as the host's own account, with the account's login; or why there is none.
type Account = std::result::Result<(Api, String), String>;

/// The API of Git host `name` as the host's own account, and the account's login.
async fn account(board: &Board, secrets: &std::path::Path, name: &str) -> Account {
    let host = board.hosts.get(name).ok_or_else(|| format!("hosts names no {name}"))?;
    let token = hooks::secret(secrets, &host.token.secret)?;
    let api = Api::new(host, token).map_err(|e| format!("{e:#}"))?;
    let login = api.login().await.map_err(|e| e.to_string())?;
    Ok((api, login))
}

/// Has the host read issue `number` of `repo`, which is open now, until it is closed. One it
/// reads already goes on from where it was, less a round under way, which may have read an
/// earlier close; one that was closed is read from now on, as it was opened again since.
pub fn start(
    conn: &Connection,
    connector: &str,
    repo: &str,
    number: u64,
    now: Millis,
) -> Result<()> {
    conn.execute(
        "INSERT INTO followed (subject, connector, repo, number, followed_at, comments_since)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (subject) DO UPDATE SET followed_at = excluded.followed_at,
             comments_since = CASE WHEN closed_at IS NULL THEN comments_since
                                   ELSE excluded.comments_since END,
             closed_at = NULL",
        params![
            super::subject(connector, repo, number),
            connector,
            repo,
            number as i64,
            now,
            rfc3339(now)
        ],
    )?;
    Ok(())
}

/// When the host read that the issue with `subject` was closed; `None` while it reads it, and
/// for one it never followed.
pub fn closed_at(conn: &Connection, subject: &str) -> Result<Option<Millis>> {
    let sql = "SELECT closed_at FROM followed WHERE subject = ?1";
    let closed = conn.query_row(sql, [subject], |row| row.get::<_, Option<Millis>>(0));
    Ok(closed.optional()?.flatten())
}

/// How many issues that are open, as far as the host read, case `case` holds.
pub fn open_on(conn: &Connection, case: i64) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COUNT(*) FROM case_subjects s JOIN followed f ON f.subject = s.subject
         WHERE s.case_id = ?1 AND s.until IS NULL AND f.closed_at IS NULL",
        [case],
        |row| row.get(0),
    )?)
}

fn tried(conn: &Connection, id: i64, now: Millis) -> Result<()> {
    conn.execute("UPDATE followed SET polled_at = ?2 WHERE id = ?1", params![id, now])?;
    Ok(())
}

fn followed(conn: &Connection, connector: &str) -> Result<Vec<Followed>> {
    let mut query = conn.prepare(
        "SELECT id, repo, number, followed_at, comments_since FROM followed
         WHERE connector = ?1 AND closed_at IS NULL
         ORDER BY COALESCE(polled_at, 0), id LIMIT ?2",
    )?;
    let rows = query.query_map(params![connector, FOLLOWED_A_ROUND as i64], |row| {
        Ok(Followed {
            id: row.get(0)?,
            repo: row.get(1)?,
            number: u64::try_from(row.get::<_, i64>(2)?).unwrap_or_default(),
            followed_at: row.get(3)?,
            since: row.get(4)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Where an issue is: the board connector, the Git host's name, the repository, and the login
/// of the host's own account there.
struct Place<'a> {
    connector: &'a str,
    host: &'a str,
    owner: &'a str,
    repo: &'a str,
    login: &'a str,
}

impl Place<'_> {
    fn subject(&self, number: u64) -> String {
        format!("{}:{}#{number}", self.connector, self.key())
    }

    fn key(&self) -> String {
        format!("{}/{}/{}", self.host, self.owner, self.repo)
    }

    fn actor(&self, login: Option<&str>) -> Option<Value> {
        login.filter(|l| !l.is_empty()).map(|l| json!({ IDENTITY: format!("{}:{l}", self.host) }))
    }
}

/// What a round read of one issue.
struct Read {
    events: Vec<Event>,
    since: String,
    closed: bool,
    /// Why the issue is gone from a repository the host still reads, if it is.
    gone: Option<String>,
}

/// Every page of `path`, a list, up to [`PAGES`]; `path` has a query already. True with them
/// when the last page read was full, so that more may be left.
async fn pages(api: &Api, path: &str) -> Result<(Vec<Value>, bool)> {
    let size = if api.kind == GitKind::GitHub { 100 } else { 50 };
    let field = if api.kind == GitKind::GitHub { "per_page" } else { "limit" };
    let (mut all, mut full) = (Vec::new(), false);
    for page in 1..=PAGES {
        let read = api.get(&format!("{path}&{field}={size}&page={page}")).await?;
        let read = read.as_array().cloned().unwrap_or_default();
        full = read.len() >= size;
        all.extend(read);
        if !full {
            break;
        }
    }
    Ok((all, full))
}

async fn read(api: &Api, at: &Place<'_>, issue: &Followed) -> Result<Read> {
    let (owner, repo, number) = (at.owner, at.repo, issue.number);
    let base = format!("repos/{owner}/{repo}/issues/{number}");
    let now = match api.get(&base).await {
        Ok(now) => now,
        // A repository the host still reads, without the issue: it was deleted, or moved.
        Err(Failed::Missing(why)) if api.get(&format!("repos/{owner}/{repo}")).await.is_ok() => {
            let since = issue.since.clone();
            return Ok(Read { events: Vec::new(), since, closed: true, gone: Some(why) });
        }
        Err(failed) => return Err(failed.into()),
    };
    // Gitea writes times with the server's offset, so the cursor is a time, not a text.
    let since = parse_rfc3339(&issue.since).unwrap_or_default();
    let path = format!("{base}/comments?since={}", rfc3339(since));
    let (comments, more) = pages(api, &path).await?;
    let (timeline, _) = pages(api, &format!("{base}/timeline?")).await?;
    let edited = edited_by_others(api, at, &comments).await?;
    let subject = at.subject(number);
    let named = format!("{}#{number}", at.key());
    let mut events = Vec::new();
    let mut newest = since;
    for comment in &comments {
        let updated = comment["updated_at"].as_str().and_then(parse_rfc3339);
        newest = newest.max(updated.unwrap_or_default());
        let login = comment["user"]["login"].as_str();
        let (Some(id), Some(login)) = (comment["id"].as_u64(), login) else { continue };
        if login.eq_ignore_ascii_case(at.login) {
            continue;
        }
        let text = comment["body"].as_str().unwrap_or_default();
        let others = edited.contains(&id);
        let said = match others {
            true => format!("{login}'s comment on {named}, which someone else may have edited"),
            false => format!("{login} commented on {named}"),
        };
        events.push(Event {
            id: format!("{named}/comment/{id}"),
            connector: at.connector.to_string(),
            kind: COMMENTED.to_string(),
            subject: subject.clone(),
            // Under the owner's name, whatever someone else made of it would steer the bot.
            actor: at.actor((!others).then_some(login)),
            to: None,
            occurred_at: comment["created_at"].as_str().unwrap_or_default().to_string(),
            title: line(&said),
            body: crate::reads::clip(text, TEXT_MAX).to_string(),
            data: json!({ "issue": named, "url": comment["html_url"] }),
        });
    }
    // Both hosts list comments in the order they were written. With pages left, every comment
    // not read was written at or after the last one read, so the cursor goes no further: an old
    // comment edited since would otherwise carry it past them.
    let last = comments.last().and_then(|c| c["created_at"].as_str().and_then(parse_rfc3339));
    let cursor = if more { last.map_or(since, |last| last.max(since)) } else { newest };
    for (pull, merged, named_by, at_time) in pulls(api.kind, &timeline) {
        let url = pull["html_url"].as_str().unwrap_or_default();
        let Some((pull_owner, pull_repo, pull_number)) = pull_name(url) else { continue };
        let pull_named = format!("{pull_owner}/{pull_repo}#{pull_number}");
        // The merge is whoever merged it, on the pull request's own page; unknown, outside.
        let merged_by = if merged {
            let path = format!("repos/{pull_owner}/{pull_repo}/pulls/{pull_number}");
            let page = api.get(&path).await.ok();
            page.and_then(|p| p["merged_by"]["login"].as_str().map(str::to_string))
        } else {
            None
        };
        let data = json!({ "issue": named, "pull": pull_named, "url": url, "merged": merged });
        let event = |id: String, kind: &str, said: String, by: Option<&str>| Event {
            id,
            connector: at.connector.to_string(),
            kind: kind.to_string(),
            subject: subject.clone(),
            actor: at.actor(by),
            to: None,
            occurred_at: at_time.clone(),
            title: line(&said),
            // Not its title: anyone who can write there can change it, and under the name of
            // the owner who merged it, an outsider's words would read as the owner's.
            body: String::new(),
            data: data.clone(),
        };
        let said = format!("Pull request {pull_named} names {named}");
        let id = format!("{named}/pr/{pull_named}");
        events.push(event(id, PULL_REQUEST, said, named_by.as_deref()));
        if merged {
            let said = format!("Pull request {pull_named}, which names {named}, was merged");
            let id = format!("{named}/pr-merged/{pull_named}");
            events.push(event(id, MERGED, said, merged_by.as_deref()));
        }
    }
    // A close waits until every comment before it is read, as it ends the reading. A cursor that
    // did not move would read the same pages again, so it waits for nothing.
    let closed = now["state"].as_str() == Some("closed") && !(more && cursor > since);
    if closed {
        let closed_at = now["closed_at"].as_str().unwrap_or_default().to_string();
        let by = match api.kind {
            GitKind::GitHub => now["closed_by"]["login"].as_str().map(str::to_string),
            GitKind::Gitea => timeline
                .iter()
                .rev()
                .find(|e| e["type"].as_str() == Some("close"))
                .and_then(|e| e["user"]["login"].as_str().map(str::to_string)),
        };
        let reason = now["state_reason"].as_str().filter(|r| !r.is_empty());
        let said = match reason {
            Some(reason) => format!("{named} was closed ({})", reason.replace('_', " ")),
            None => format!("{named} was closed"),
        };
        events.push(Event {
            id: format!("{named}/closed/{closed_at}"),
            connector: at.connector.to_string(),
            kind: CLOSED.to_string(),
            subject: subject.clone(),
            actor: at.actor(by.as_deref()),
            to: None,
            occurred_at: closed_at,
            title: line(&said),
            body: String::new(),
            data: json!({ "issue": named, "url": now["html_url"], "reason": reason }),
        });
    }
    Ok(Read { events, since: rfc3339(cursor), closed, gone: None })
}

/// The ids of the `comments` whose text someone other than their author may have edited, as
/// anyone with write access can. GitHub names the editors, and is asked of every comment but the
/// host's own: an edit within the second a comment was written leaves its times equal. Gitea has
/// only those times, so there every comment that changed later is one.
async fn edited_by_others(
    api: &Api,
    at: &Place<'_>,
    comments: &[Value],
) -> Result<BTreeSet<u64>> {
    if api.kind == GitKind::Gitea {
        let time = |comment: &Value, field: &str| comment[field].as_str().and_then(parse_rfc3339);
        let changed = comments.iter().filter(|c| {
            let created = time(c, "created_at");
            created.is_none() || created != time(c, "updated_at")
        });
        return Ok(changed.filter_map(|c| c["id"].as_u64()).collect());
    }
    let own = |c: &Value| {
        c["user"]["login"].as_str().is_some_and(|login| login.eq_ignore_ascii_case(at.login))
    };
    let others: Vec<&Value> = comments.iter().filter(|c| !own(c)).collect();
    let mut edited = BTreeSet::new();
    for asked in others.chunks(100) {
        let query = "query($ids: [ID!]!) { nodes(ids: $ids) { ... on IssueComment {
            id lastEditedAt
            userContentEdits(first: 100) { totalCount nodes { editor { login } } } } } }";
        let ids: Vec<&Value> = asked.iter().map(|c| &c["node_id"]).collect();
        let said = api.graphql(query, json!({ "ids": ids })).await?;
        let nodes = said["nodes"].as_array().map(Vec::as_slice).unwrap_or_default();
        for comment in asked {
            let node = nodes.iter().find(|n| n["id"].is_string() && n["id"] == comment["node_id"]);
            let author = comment["user"]["login"].as_str().unwrap_or_default();
            if !node.is_some_and(|node| is_authors_own(node, author)) {
                edited.extend(comment["id"].as_u64());
            }
        }
    }
    Ok(edited)
}

/// Whether GitHub's `comment` was never edited, or by `author` alone. An edit it does not show,
/// or whose editor is gone, is someone else's, and an answer without the fields proves nothing.
fn is_authors_own(comment: &Value, author: &str) -> bool {
    if comment.get("lastEditedAt") == Some(&Value::Null) {
        return true;
    }
    let edits = &comment["userContentEdits"];
    let shown = edits["nodes"].as_array().map(Vec::as_slice).unwrap_or_default();
    let by_author = |edit: &Value| {
        edit["editor"]["login"].as_str().is_some_and(|login| login.eq_ignore_ascii_case(author))
    };
    !shown.is_empty()
        && edits["totalCount"].as_u64() == Some(shown.len() as u64)
        && shown.iter().all(by_author)
}

/// The pull requests `timeline` says name the issue: each with whether it was merged, who named
/// the issue, and when.
fn pulls(kind: GitKind, timeline: &[Value]) -> Vec<(Value, bool, Option<String>, String)> {
    let mut found: Vec<(Value, bool, Option<String>, String)> = Vec::new();
    for event in timeline {
        let (pull, merged) = match kind {
            GitKind::GitHub if event["event"].as_str() == Some("cross-referenced") => {
                let pull = &event["source"]["issue"];
                (pull, pull["pull_request"]["merged_at"].is_string())
            }
            GitKind::Gitea if event["type"].as_str() == Some("pull_ref") => {
                let pull = &event["ref_issue"];
                (pull, pull["pull_request"]["merged"].as_bool() == Some(true))
            }
            _ => continue,
        };
        if !pull["pull_request"].is_object() {
            continue;
        }
        let url = pull["html_url"].as_str().unwrap_or_default();
        if found.iter().any(|(seen, ..)| seen["html_url"].as_str() == Some(url)) {
            continue;
        }
        let by = match kind {
            GitKind::GitHub => &event["actor"]["login"],
            GitKind::Gitea => &event["user"]["login"],
        };
        let author = by.as_str().map(str::to_string);
        let at = event["created_at"].as_str().unwrap_or_default().to_string();
        found.push((pull.clone(), merged, author, at));
    }
    found
}

/// Owner, repository and number from a pull request's page,
/// `https://<host>/<owner>/<repo>/pull(s)/<n>`.
fn pull_name(url: &str) -> Option<(String, String, u64)> {
    let parts: Vec<&str> = url.trim_end_matches('/').rsplit('/').take(4).collect();
    let [number, "pull" | "pulls", repo, owner] = parts.as_slice() else {
        return None;
    };
    // The parts go into the address the merge is read at, so each is a name and no more.
    if !super::is_part(owner) || !super::is_part(repo) {
        return None;
    }
    Some((owner.to_string(), repo.to_string(), number.parse().ok()?))
}

fn line(text: &str) -> String {
    let one: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    crate::reads::clip(one.trim(), 200).to_string()
}

/// Routes what a round read, and keeps how far it read and whether the issue closed. Nothing of
/// it counts when a case came to follow the issue since the round began: the issue was open
/// then, so a close the round read may be an earlier one. The next round reads it anew.
fn keep(
    conn: &Connection,
    repo: &crate::config::Repo,
    connector: &str,
    issue: &Followed,
    read: Read,
    now: Millis,
) -> Result<Vec<String>> {
    let followed_at: Option<Millis> = conn
        .query_row("SELECT followed_at FROM followed WHERE id = ?1", [issue.id], |row| row.get(0))
        .optional()?;
    if followed_at.is_some_and(|at| at != issue.followed_at) {
        return Ok(Vec::new());
    }
    let mut shown = Vec::new();
    for event in &read.events {
        let routed = router::route(conn, repo, event, Some(IDENTITY), now)?;
        if !matches!(routed, Routed::Duplicate) {
            shown.push(format!("{} {}", event.subject, event.id));
        }
    }
    let changed = conn.execute(
        "UPDATE followed SET polled_at = ?2, comments_since = ?3,
                             closed_at = CASE WHEN ?4 THEN ?2 ELSE closed_at END
         WHERE id = ?1",
        params![issue.id, now, read.since, read.closed],
    )?;
    if changed != 1 {
        return Err(anyhow!("followed issue {} is gone", issue.id));
    }
    let named = format!("{}#{}", issue.repo, issue.number);
    let subject = format!("{connector}:{named}");
    if let Some(why) = read.gone {
        let data = json!({ "issue": named, "gone": true, "why": crate::reads::clip(&why, 300) });
        for case in crate::cases::that_held(conn, &subject)? {
            crate::cases::timeline(conn, case, "handoff", data.clone(), now)?;
        }
    }
    if read.closed {
        for case in crate::cases::that_held(conn, &subject)? {
            crate::talks::unfollowed(conn, case, now)?;
        }
    }
    Ok(shown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    /// The owner opens an issue again while a round that read its close is under way, and a case
    /// follows it: that close is not the one the case waits for.
    #[test]
    fn a_round_that_read_a_close_before_a_case_followed_the_issue_counts_for_nothing() {
        let dir = tempfile::tempdir().unwrap();
        crate::config::tests::write_repo(dir.path());
        let repo = crate::config::Repo::load(dir.path()).unwrap();
        let store = Store::in_memory().unwrap();
        let conn = store.conn();
        start(conn, "board", "github/acme/portal", 11, 5).unwrap();
        let round = followed(conn, "board").unwrap().remove(0);
        start(conn, "board", "github/acme/portal", 11, 9).unwrap();
        let read = || Read { events: Vec::new(), since: rfc3339(7), closed: true, gone: None };
        keep(conn, &repo, "board", &round, read(), 10).unwrap();
        let next = followed(conn, "board").unwrap().remove(0);
        assert_eq!(next.since, rfc3339(5), "what was read before is read again");
        keep(conn, &repo, "board", &next, read(), 20).unwrap();
        assert!(followed(conn, "board").unwrap().is_empty());
    }

    /// No word of a close comes for an issue that was deleted, so nothing wakes the bot.
    #[test]
    fn a_case_that_answers_another_bot_closes_with_the_issue_that_is_gone() {
        use crate::cases::{self, NewCase};
        use codescope_bots_proto::{CaseKind, CaseStatus, Priority};

        let dir = tempfile::tempdir().unwrap();
        crate::config::tests::write_repo(dir.path());
        let repo = crate::config::Repo::load(dir.path()).unwrap();
        let store = Store::in_memory().unwrap();
        let conn = store.conn();
        let subject = "board:github/acme/portal#11";
        let open = |on: &str| {
            let new = NewCase {
                bot: "sentinel",
                kind: CaseKind::Chat,
                title: "Known?",
                priority: Priority::Normal,
                subject: on,
                follows: None,
            };
            let case = cases::open(conn, &new, 1).unwrap();
            cases::hold_subject(conn, case, subject, 2).unwrap();
            case
        };
        let (asking, answering) = (open("desk:ticket/7"), open("host:talk/1"));
        conn.execute(
            "INSERT INTO talks (id, asking, asker, answering, bot, open, priority)
             VALUES (1, ?1, 'support', ?2, 'sentinel', 0, 'normal')",
            [asking, answering],
        )
        .unwrap();
        start(conn, "board", "github/acme/portal", 11, 5).unwrap();
        let round = followed(conn, "board").unwrap().remove(0);
        let gone = |closed: bool| Read {
            events: Vec::new(),
            since: rfc3339(7),
            closed,
            gone: closed.then(|| "404".to_string()),
        };
        let status = |case| cases::get(conn, case).unwrap().unwrap().status;
        keep(conn, &repo, "board", &round, gone(false), 10).unwrap();
        assert_eq!(status(answering), CaseStatus::Open);
        keep(conn, &repo, "board", &round, gone(true), 20).unwrap();
        assert_eq!(status(answering), CaseStatus::Resolved);
        assert_eq!(status(asking), CaseStatus::Open, "it is the owner's to close");
    }
}
