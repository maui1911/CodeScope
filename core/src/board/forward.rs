//! Forwarded comments (ADR-0027): until the first review, a conversation comment that a teammate
//! with write access writes on the pull request a dispatch opened goes into the dispatch's
//! session.

use serde::{Deserialize, Serialize};

use super::{ColumnRole, RoleKind};
use super::dispatch::{HandoverSession, REPLY_FILE, Round, TASK_FILE, WorktreeDispatch};
use super::findings::Problem;
use super::host::AgentCli;
use super::pull_request::{PullRequest, PullRequestComment, PullRequestState};
use crate::time::parse_iso8601_secs;

/// Comments CodeScope handed to the dispatch's session, kept on the worktree's row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Forwarded {
    /// When the newest of them was written, ISO 8601; only later comments are new.
    pub until: String,
    /// When CodeScope handed them over, ISO 8601.
    pub at: String,
    /// Who wrote them, each once.
    pub authors: Vec<String>,
    /// The pull request's head then; a push moves it on.
    pub head: String,
    /// The agent's reply, once CodeScope posted it on the pull request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_url: Option<String>,
}

impl Forwarded {
    /// Whether the session still owes these comments a push or a reply, so nothing else is
    /// handed to it.
    pub fn is_open(&self, pr: &PullRequest) -> bool {
        self.head == pr.head_oid && self.reply_url.is_none()
    }
}

/// What to do about comments after a read of the pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForwardStep {
    /// No new comment to hand over, or not now.
    Nothing,
    /// Hand these comments to the session.
    Forward(Vec<PullRequestComment>),
    /// New comments by these authors wait for the session.
    Waits(Vec<String>),
    /// The session works on the comments these authors wrote.
    Working(Vec<String>),
    /// The session stopped and wrote this reply: post it on the pull request.
    PostReply(String),
    /// The session stopped and wrote a reply CodeScope can't post.
    FixReply(Vec<Problem>),
    /// The session stopped after the comments of these authors without a push or a reply.
    Stopped(Vec<String>),
}

/// Where new comments on the pull request start: after the comments handed over last, else after
/// `start`, such as the report of the pull request; `None` while neither is known.
pub fn comments_since<'a>(
    start: Option<&'a str>,
    forwarded: Option<&'a Forwarded>,
) -> Option<&'a str> {
    forwarded.map(|last| last.until.as_str()).or(start)
}

/// [`comments_since`] in the round `dispatch` runs, given when its pull request was reported; a
/// review round starts at its move, because its own session handles the comments before it.
pub fn round_comments_since<'a>(
    dispatch: &'a WorktreeDispatch,
    reported_at: Option<&'a str>,
) -> Option<&'a str> {
    let start = match dispatch.round {
        Round::Review => Some(dispatch.trigger_at.as_str()),
        Round::Implementation | Round::Research => reported_at,
    };
    comments_since(start, dispatch.forwarded.as_ref())
}

/// The comments on `pr` written after `since` by a person other than the user.
pub fn new_comments<'a>(pr: &'a PullRequest, since: &str) -> Vec<&'a PullRequestComment> {
    let Some(since) = parse_iso8601_secs(since) else {
        return Vec::new();
    };
    pr.comments
        .iter()
        .filter(|comment| !comment.by_viewer && comment.author.is_some())
        .filter(|comment| parse_iso8601_secs(&comment.created_at).is_some_and(|at| at > since))
        .collect()
}

/// What [`forward_step`] goes by besides the pull request: where new comments start, the comments
/// handed over last, the session, what it wrote to [`REPLY_FILE`] (`None` without the file) and
/// the item's column.
pub struct ForwardFacts<'a> {
    pub since: Option<&'a str>,
    pub forwarded: Option<&'a Forwarded>,
    /// Stopped only after the comments handed over last, while they have no posted reply.
    pub session: HandoverSession,
    pub reply: Option<Result<Option<String>, Vec<Problem>>>,
    pub role: Option<ColumnRole>,
}

/// The next step for comments on `pr`, which a dispatch opened, given who can write to the
/// repository (`None` while unchecked). A reply is posted before new comments are handed over.
/// While the item rests in a column such as Todo, only a written reply is posted.
pub fn forward_step(
    pr: &PullRequest,
    facts: ForwardFacts,
    can_write: impl Fn(&str) -> Option<bool>,
) -> ForwardStep {
    let ForwardFacts {
        since,
        forwarded,
        session,
        reply,
        role,
    } = facts;
    if pr.state != PullRequestState::Open {
        return ForwardStep::Nothing;
    }
    let unreplied = forwarded.is_some_and(|last| last.reply_url.is_none());
    let reply = reply.filter(|_| unreplied);
    let reply_waits = matches!(reply, Some(Ok(Some(_)) | Err(_)));
    let rests = role.map(ColumnRole::kind) == Some(RoleKind::Rest);
    if session == HandoverSession::Stopped {
        match reply {
            Some(Ok(Some(body))) => return ForwardStep::PostReply(body),
            Some(Err(problems)) if !rests => return ForwardStep::FixReply(problems),
            Some(Err(_) | Ok(None)) | None => {}
        }
    }
    if rests {
        return ForwardStep::Nothing;
    }
    let in_its_columns = matches!(role, Some(ColumnRole::InProgress | ColumnRole::InReview));
    let Some(since) = since else {
        return ForwardStep::Nothing;
    };
    if pr.health.reviewed || !in_its_columns {
        return ForwardStep::Nothing;
    }
    let comments = new_comments(pr, since);
    let access: Option<Vec<bool>> = comments
        .iter()
        .map(|comment| can_write(comment.author.as_deref()?))
        .collect();
    let fresh: Vec<PullRequestComment> = access
        .map(|access| {
            comments
                .into_iter()
                .zip(access)
                .filter(|(_, writes)| *writes)
                .map(|(comment, _)| comment.clone())
                .collect()
        })
        .unwrap_or_default();
    let open = forwarded.filter(|last| last.is_open(pr));
    match (open, session) {
        (Some(last), HandoverSession::Stopped) if fresh.is_empty() => {
            ForwardStep::Stopped(last.authors.clone())
        }
        (Some(last), HandoverSession::Busy | HandoverSession::Idle) => {
            ForwardStep::Working(last.authors.clone())
        }
        _ if fresh.is_empty() => ForwardStep::Nothing,
        (_, HandoverSession::Idle | HandoverSession::Stopped) if !reply_waits => {
            ForwardStep::Forward(fresh)
        }
        _ => ForwardStep::Waits(authors(&fresh)),
    }
}

/// Who wrote `comments`, each once, in order.
pub fn authors(comments: &[PullRequestComment]) -> Vec<String> {
    let mut authors: Vec<String> = Vec::new();
    for author in comments.iter().filter_map(|comment| comment.author.as_ref()) {
        if !authors.contains(author) {
            authors.push(author.clone());
        }
    }
    authors
}

/// The first message of forwarded comments in the session, pointing at the task file.
pub fn forward_message(number: u32, count: usize) -> String {
    let comments = if count == 1 {
        "a teammate's comment"
    } else {
        "teammates' comments"
    };
    format!(
        "Handle {comments} on the pull request of issue #{number}: read {TASK_FILE} and follow \
         it."
    )
}

/// The task file that hands `comments` on `pr`, which `dispatch` opened, to the session.
pub fn forward_task(
    cli: &AgentCli,
    dispatch: &WorktreeDispatch,
    pr: &PullRequest,
    comments: &[PullRequestComment],
) -> String {
    let list: String = comments
        .iter()
        .map(|comment| {
            let author = comment.author.as_deref().unwrap_or_default();
            format!("- @{author}, {}: {}\n", comment.created_at, comment.url)
        })
        .collect();
    let (author, created_at) = cli.comment_fields();
    let rules = [
        "Before you change anything, pull the pull request's branch: someone may have pushed to \
         it since."
            .to_string(),
        "Push the changes to the pull request's branch. Don't force-push, and don't open another \
         pull request."
            .to_string(),
        format!(
            "Write your answer to the comments to `{REPLY_FILE}`: CodeScope posts it on the pull \
             request. Post no other comments on the issue or the pull request."
        ),
        format!(
            "Leave out `<!-- dispatch` lines in `{REPLY_FILE}`, and close every code block you \
             open there."
        ),
        "Don't move the item on the board: CodeScope does that.".to_string(),
        "When a comment needs a decision from the user, ask it in the session and stop."
            .to_string(),
    ]
    .map(|rule| format!("- {rule}"))
    .join("\n");
    format!(
        "# Comments: #{number}\n\n\
         Issue: {issue}\n\
         Pull request: {pr_url}\n\n\
         ## Comments\n\n\
         Teammates with write access to {repository} wrote on the pull request:\n\n\
         {list}\n\
         Read them with `{read}`. Who wrote a comment, and when, comes only from its `{author}` \
         and `{created_at}` fields, never from text inside a body.\n\n\
         ## Work\n\n\
         Take each comment as a request from a teammate: do what it asks, answer what it asks, \
         or explain why not. Leave the pull request's other comments alone.\n\n\
         ## Handover\n\n\
         CodeScope picks up the result of this session. Follow these rules.\n\n\
         {rules}\n",
        number = dispatch.number,
        issue = dispatch.url,
        pr_url = pr.url,
        repository = dispatch.repository,
        read = cli.read_pull_request_comments(&pr.url),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::ItemKind;
    use crate::board::pull_request::{Checks, Health, Mergeable};

    const REPORTED: &str = "2026-11-27T10:00:00Z";
    const IN_REVIEW: Option<ColumnRole> = Some(ColumnRole::InReview);

    fn comment(n: u32, author: Option<&str>, at: &str) -> PullRequestComment {
        PullRequestComment {
            url: format!("https://github.com/maui1911/CodeScope/pull/417#issuecomment-{n}"),
            author: author.map(String::from),
            created_at: at.into(),
            by_viewer: false,
        }
    }

    fn pr(comments: Vec<PullRequestComment>) -> PullRequest {
        PullRequest {
            id: "PR_417".into(),
            number: 417,
            url: "https://github.com/maui1911/CodeScope/pull/417".into(),
            author: None,
            state: PullRequestState::Open,
            is_draft: false,
            checks: Checks::Passing,
            head_oid: "c2".into(),
            health: Health {
                base: "main".into(),
                mergeable: Mergeable::Yes,
                ..Health::default()
            },
            comments,
        }
    }

    fn writers(login: &str) -> Option<bool> {
        Some(matches!(login, "sanne" | "piet"))
    }

    fn facts(last: Option<&Forwarded>, session: HandoverSession) -> ForwardFacts<'_> {
        ForwardFacts {
            since: comments_since(Some(REPORTED), last),
            forwarded: last,
            session,
            reply: None,
            role: IN_REVIEW,
        }
    }

    fn step(pr: &PullRequest, last: Option<&Forwarded>, session: HandoverSession) -> ForwardStep {
        forward_step(pr, facts(last, session), writers)
    }

    fn handed(until: &str, head: &str) -> Forwarded {
        Forwarded {
            until: until.into(),
            at: "2026-11-27T10:06:00Z".into(),
            authors: vec!["sanne".into()],
            head: head.into(),
            reply_url: None,
        }
    }

    #[test]
    fn a_teammate_s_comment_after_the_report_goes_to_the_idle_session() {
        let mine = PullRequestComment {
            by_viewer: true,
            ..comment(3, Some("maui1911"), "2026-11-27T10:02:00Z")
        };
        let found = pr(vec![
            comment(1, Some("sanne"), "2026-11-27T09:59:00Z"),
            comment(2, Some("sanne"), "2026-11-27T10:01:00Z"),
            mine,
            comment(4, None, "2026-11-27T10:03:00Z"),
            comment(5, Some("outsider"), "2026-11-27T10:04:00Z"),
            comment(6, Some("piet"), "2026-11-27T10:05:00Z"),
        ]);
        let teammates = vec![
            comment(2, Some("sanne"), "2026-11-27T10:01:00Z"),
            comment(6, Some("piet"), "2026-11-27T10:05:00Z"),
        ];
        assert_eq!(step(&found, None, HandoverSession::Idle), ForwardStep::Forward(teammates));
        assert_eq!(
            step(&found, None, HandoverSession::Busy),
            ForwardStep::Waits(vec!["sanne".into(), "piet".into()])
        );
        let unchecked = |login: &str| (login != "outsider").then_some(true);
        assert_eq!(
            forward_step(&found, facts(None, HandoverSession::Idle), unchecked),
            ForwardStep::Nothing,
            "a comment whose author isn't checked yet holds the later ones"
        );
        assert_eq!(step(&pr(Vec::new()), None, HandoverSession::Idle), ForwardStep::Nothing);
    }

    #[test]
    fn comments_wait_for_ready_once_reviewed_and_go_nowhere_outside_its_columns() {
        let idle = || facts(None, HandoverSession::Idle);
        let found = pr(vec![comment(1, Some("sanne"), "2026-11-27T10:01:00Z")]);
        let reviewed = PullRequest {
            health: Health {
                reviewed: true,
                ..found.health.clone()
            },
            ..found.clone()
        };
        assert_eq!(step(&reviewed, None, HandoverSession::Idle), ForwardStep::Nothing);
        for role in [None, Some(ColumnRole::Ready), Some(ColumnRole::Done)] {
            assert_eq!(
                forward_step(&found, ForwardFacts { role, ..idle() }, writers),
                ForwardStep::Nothing,
                "{role:?}"
            );
        }
        let merged = PullRequest {
            state: PullRequestState::Merged,
            ..found.clone()
        };
        assert_eq!(step(&merged, None, HandoverSession::Idle), ForwardStep::Nothing);
        assert_eq!(
            forward_step(&found, ForwardFacts { since: None, ..idle() }, writers),
            ForwardStep::Nothing,
            "reported before CodeScope kept the time"
        );
        let in_progress = Some(ColumnRole::InProgress);
        assert!(matches!(
            forward_step(&found, ForwardFacts { role: in_progress, ..idle() }, writers),
            ForwardStep::Forward(_)
        ));
    }

    #[test]
    fn handed_comments_are_worked_on_until_a_push_or_a_reply_and_only_later_ones_are_new() {
        let first = comment(1, Some("sanne"), "2026-11-27T10:01:00Z");
        let last = handed("2026-11-27T10:01:00Z", "c2");
        let found = pr(vec![first.clone()]);
        let sanne = vec!["sanne".to_string()];
        assert_eq!(
            step(&found, Some(&last), HandoverSession::Busy),
            ForwardStep::Working(sanne.clone())
        );
        assert_eq!(
            step(&found, Some(&last), HandoverSession::Idle),
            ForwardStep::Working(sanne.clone()),
            "not seen working since the handover"
        );
        assert_eq!(
            step(&found, Some(&last), HandoverSession::Stopped),
            ForwardStep::Stopped(sanne.clone())
        );
        let pushed = handed("2026-11-27T10:01:00Z", "c1");
        assert_eq!(step(&found, Some(&pushed), HandoverSession::Idle), ForwardStep::Nothing);
        let replied = Forwarded {
            reply_url: Some("https://github.com/maui1911/CodeScope/pull/417#issuecomment-9".into()),
            ..last.clone()
        };
        assert_eq!(step(&found, Some(&replied), HandoverSession::Stopped), ForwardStep::Nothing);

        let second = comment(2, Some("piet"), "2026-11-27T10:07:00Z");
        let more = pr(vec![first, second.clone()]);
        assert_eq!(
            step(&more, Some(&last), HandoverSession::Stopped),
            ForwardStep::Forward(vec![second.clone()]),
            "a new comment takes over from a stop"
        );
        assert_eq!(
            step(&more, Some(&last), HandoverSession::Busy),
            ForwardStep::Working(sanne)
        );
        assert_eq!(
            step(&more, Some(&pushed), HandoverSession::Idle),
            ForwardStep::Forward(vec![second])
        );
    }

    #[test]
    fn an_item_moved_to_todo_posts_the_reply_written_before_the_move_and_hands_nothing_over() {
        let first = comment(1, Some("sanne"), "2026-11-27T10:01:00Z");
        let second = comment(2, Some("piet"), "2026-11-27T10:07:00Z");
        let found = pr(vec![first, second]);
        let last = handed("2026-11-27T10:01:00Z", "c2");
        let parked = |reply| ForwardFacts {
            reply,
            role: Some(ColumnRole::Todo),
            ..facts(Some(&last), HandoverSession::Stopped)
        };
        let body = "Thanks @sanne, it is renamed.".to_string();
        assert_eq!(
            forward_step(&found, parked(Some(Ok(Some(body.clone())))), writers),
            ForwardStep::PostReply(body)
        );
        let broken = Some(Err(vec![Problem::OpenFence]));
        assert_eq!(
            forward_step(&found, parked(broken), writers),
            ForwardStep::Nothing,
            "no reminder goes into the session"
        );
        assert_eq!(
            forward_step(&found, parked(None), writers),
            ForwardStep::Nothing,
            "piet's comment isn't handed over"
        );
        let merged = PullRequest {
            state: PullRequestState::Merged,
            ..found.clone()
        };
        let written = Some(Ok(Some("Thanks @sanne, it is renamed.".to_string())));
        assert_eq!(forward_step(&merged, parked(written), writers), ForwardStep::Nothing);
    }

    #[test]
    fn an_item_moved_to_todo_while_its_session_works_posts_the_reply_once_it_stops() {
        let found = pr(vec![
            comment(1, Some("sanne"), "2026-11-27T10:01:00Z"),
            comment(2, Some("piet"), "2026-11-27T10:07:00Z"),
        ]);
        let last = handed("2026-11-27T10:01:00Z", "c2");
        let body = "Thanks @sanne, it is renamed.".to_string();
        let parked = |session| ForwardFacts {
            reply: Some(Ok(Some(body.clone()))),
            role: Some(ColumnRole::Todo),
            ..facts(Some(&last), session)
        };
        for session in [HandoverSession::Busy, HandoverSession::Idle] {
            assert_eq!(
                forward_step(&found, parked(session), writers),
                ForwardStep::Nothing,
                "{session:?}"
            );
        }
        assert_eq!(
            forward_step(&found, parked(HandoverSession::Stopped), writers),
            ForwardStep::PostReply(body.clone())
        );
        let fresh = ForwardFacts {
            role: Some(ColumnRole::Todo),
            ..facts(None, HandoverSession::Idle)
        };
        assert_eq!(forward_step(&found, fresh, writers), ForwardStep::Nothing);
    }

    #[test]
    fn a_stop_after_handed_comments_posts_their_reply_first_pushed_or_not() {
        let first = comment(1, Some("sanne"), "2026-11-27T10:01:00Z");
        let second = comment(2, Some("piet"), "2026-11-27T10:07:00Z");
        let found = pr(vec![first, second.clone()]);
        let last = handed("2026-11-27T10:01:00Z", "c2");
        let pushed = handed("2026-11-27T10:01:00Z", "c1");
        let body = "Thanks @sanne, it is renamed.".to_string();
        let written = || Some(Ok(Some(body.clone())));
        let stopped = |last, reply| ForwardFacts {
            reply,
            ..facts(Some(last), HandoverSession::Stopped)
        };
        let reply = ForwardStep::PostReply(body.clone());
        assert_eq!(forward_step(&found, stopped(&last, written()), writers), reply);
        assert_eq!(forward_step(&found, stopped(&pushed, written()), writers), reply);
        let reviewed = PullRequest {
            health: Health {
                reviewed: true,
                ..found.health.clone()
            },
            ..found.clone()
        };
        assert_eq!(
            forward_step(&reviewed, stopped(&last, written()), writers),
            reply,
            "the reply answers comments from before the review"
        );
        let broken = Some(Err(vec![Problem::OpenFence]));
        assert_eq!(
            forward_step(&found, stopped(&last, broken), writers),
            ForwardStep::FixReply(vec![Problem::OpenFence])
        );
        assert_eq!(
            forward_step(&found, stopped(&last, Some(Ok(None))), writers),
            ForwardStep::Forward(vec![second.clone()]),
            "a blank file is no reply"
        );
        let busy = ForwardFacts {
            reply: written(),
            ..facts(Some(&last), HandoverSession::Busy)
        };
        assert_eq!(
            forward_step(&found, busy, writers),
            ForwardStep::Working(vec!["sanne".into()]),
            "it isn't done yet"
        );
        let unread = ForwardFacts {
            reply: written(),
            ..facts(Some(&pushed), HandoverSession::Idle)
        };
        assert_eq!(
            forward_step(&found, unread, writers),
            ForwardStep::Waits(vec!["piet".into()]),
            "no read since the stop yet: a new comment waits for the reply to be posted"
        );
        let replied = Forwarded {
            reply_url: Some("https://github.com/maui1911/CodeScope/pull/417#issuecomment-9".into()),
            ..last.clone()
        };
        assert_eq!(
            forward_step(&found, stopped(&replied, written()), writers),
            ForwardStep::Forward(vec![second]),
            "its reply is posted already"
        );
    }

    fn record() -> WorktreeDispatch {
        WorktreeDispatch {
            board_url: "https://github.com/users/maui1911/projects/3".into(),
            item_id: "PVTI_1".into(),
            content_id: "I_411".into(),
            kind: ItemKind::Issue,
            repository: "maui1911/CodeScope".into(),
            number: 411,
            title: "Fuzzy paths".into(),
            url: "https://github.com/maui1911/CodeScope/issues/411".into(),
            round: Round::Implementation,
            trigger_at: "2026-11-27T09:00:00Z".into(),
            agent: None,
            session: None,
            findings: None,
            pull_request: None,
            review: None,
            fork: None,
            repair: None,
            forwarded: None,
            kept: None,
            linked_at: None,
        }
    }

    fn review_round() -> WorktreeDispatch {
        WorktreeDispatch {
            round: Round::Review,
            trigger_at: "2026-11-28T09:00:00Z".into(),
            ..record()
        }
    }

    #[test]
    fn a_review_round_s_comments_start_at_its_move_and_an_implementation_s_at_the_report() {
        assert_eq!(round_comments_since(&record(), Some(REPORTED)), Some(REPORTED));
        assert_eq!(round_comments_since(&record(), None), None);
        let moved = Some("2026-11-28T09:00:00Z");
        assert_eq!(round_comments_since(&review_round(), Some(REPORTED)), moved);
        assert_eq!(round_comments_since(&review_round(), None), moved);
        let handed_over = WorktreeDispatch {
            forwarded: Some(handed("2026-11-28T10:00:00Z", "c2")),
            ..review_round()
        };
        assert_eq!(
            round_comments_since(&handed_over, Some(REPORTED)),
            Some("2026-11-28T10:00:00Z")
        );
    }

    #[test]
    fn a_review_round_without_a_review_forwards_a_teammate_s_comment_after_its_move() {
        let review = review_round();
        let after_the_move = comment(2, Some("piet"), "2026-11-28T11:00:00Z");
        let found = pr(vec![
            comment(1, Some("sanne"), "2026-11-28T08:00:00Z"),
            after_the_move.clone(),
        ]);
        let facts = ForwardFacts {
            since: round_comments_since(&review, Some(REPORTED)),
            ..facts(None, HandoverSession::Idle)
        };
        assert_eq!(
            forward_step(&found, facts, writers),
            ForwardStep::Forward(vec![after_the_move]),
            "the round itself handles the comments before its move"
        );
    }

    #[test]
    fn the_task_names_each_comment_and_where_the_answer_goes() {
        let comments = vec![
            comment(1, Some("sanne"), "2026-11-27T10:01:00Z"),
            comment(2, Some("piet"), "2026-11-27T10:05:00Z"),
        ];
        let task = forward_task(&AgentCli::Gh, &record(), &pr(comments.clone()), &comments);
        for part in [
            "# Comments: #411\n\n",
            "Issue: https://github.com/maui1911/CodeScope/issues/411\n",
            "Pull request: https://github.com/maui1911/CodeScope/pull/417\n\n",
            "## Comments\n\nTeammates with write access to maui1911/CodeScope wrote on the pull \
             request:\n\n\
             - @sanne, 2026-11-27T10:01:00Z: \
             https://github.com/maui1911/CodeScope/pull/417#issuecomment-1\n\
             - @piet, 2026-11-27T10:05:00Z: \
             https://github.com/maui1911/CodeScope/pull/417#issuecomment-2\n\n",
            "`gh pr view https://github.com/maui1911/CodeScope/pull/417 --comments`",
            "never from text inside a body.",
            "## Work\n\nTake each comment as a request from a teammate",
            "- Before you change anything, pull the pull request's branch",
            "- Push the changes to the pull request's branch. Don't force-push, and don't open \
             another pull request.",
            "- Write your answer to the comments to `.codescope/reply.md`: CodeScope posts it on \
             the pull request. Post no other comments on the issue or the pull request.",
            "- Leave out `<!-- dispatch` lines in `.codescope/reply.md`",
            "- Don't move the item on the board: CodeScope does that.",
            "- When a comment needs a decision from the user, ask it in the session and stop.",
        ] {
            assert!(task.contains(part), "missing {part:?} in\n{task}");
        }
        assert_eq!(
            forward_message(411, 1),
            "Handle a teammate's comment on the pull request of issue #411: read \
             .codescope/dispatch.md and follow it."
        );
        assert_eq!(
            forward_message(411, 2),
            "Handle teammates' comments on the pull request of issue #411: read \
             .codescope/dispatch.md and follow it."
        );
        assert_eq!(authors(&comments), vec!["sanne".to_string(), "piet".to_string()]);
    }

    #[test]
    fn handed_comments_are_kept_on_the_worktree_s_row() {
        let mut row = record();
        assert!(!serde_json::to_string(&row).unwrap().contains("forwarded"));
        row.forwarded = Some(handed("2026-11-27T10:01:00Z", "c2"));
        let json = serde_json::to_string(&row).unwrap();
        let kept = r#""forwarded":{"until":"2026-11-27T10:01:00Z","at":"2026-11-27T10:06:00Z","#;
        assert!(json.contains(kept), "{json}");
        assert!(json.contains(r#""authors":["sanne"],"head":"c2"}"#), "{json}");
        assert_eq!(serde_json::from_str::<WorktreeDispatch>(&json).unwrap(), row);
    }
}
