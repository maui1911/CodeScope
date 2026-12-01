//! Cleanup (ADR-0027): once the work of a dispatch ended and its session is done, its tabs close,
//! its leave runs and its worktree and branch go, unless something there is its own; then the row
//! says why. A pool worktree (ADR-0038) stays for the next item; only the branch goes, and only
//! the tabs its dispatch opened close.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use codescope_core::board::ItemKind;
use codescope_core::board::cleanup::{
    Dispatched, Ended, Kept, branch_left, clean_up, clean_up_in_pool, ended, kept,
    remove_linked_branch,
};
use codescope_core::board::attention::Attention;
use codescope_core::board::dispatch::{Hold, WorktreeDispatch, projects_for_repository};
use codescope_core::board::error_log::BoardError;
use codescope_core::board::setup::{ScriptFailed, Teardown, run_leave, run_teardown};
use codescope_core::path_canon::paths_match;
use codescope_core::process_tree;
use codescope_core::projects::ProjectsConfig;
use codescope_core::worktree_create::{forget_pool_dispatch, give_back};
use gpui::{App, AppContext as _, AsyncApp, Context, Window};

use crate::guide::CardState;
use crate::notifications::{NotificationKind, NotificationTarget};

use super::{
    AppShell, CardNote, NoteTone, RoundKey, TabAtHandover, ToastKind, Turn, round_key, tab_free,
};

const CHECK_EVERY: Duration = Duration::from_secs(60);
const CHECK_OWN_COMMITS_EVERY: Duration = Duration::from_secs(600);
const EXIT_WAIT: Duration = Duration::from_secs(20);
const EXIT_POLL: Duration = Duration::from_millis(250);

#[derive(Default)]
pub(super) struct Cleanup {
    running: bool,
    removable: bool,
    checked_at: Option<Instant>,
    failed: Option<(Instant, String)>,
    refused: bool,
    told: Option<String>,
    waits_on: Option<String>,
}

enum InTheWay {
    Nothing,
    Working,
    Unreadable(String),
}

struct Target {
    project_id: String,
    dispatched: Dispatched,
    pool: Option<InPool>,
    teardown_command: Option<String>,
}

/// How a dispatch in a pool (ADR-0038) is cleaned up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InPool {
    /// It holds the pool worktree at the target's path, which stays.
    Holds,
    /// Its pool worktree went to another item; the target's path is the project's own folder,
    /// which cleanup doesn't touch.
    Parked,
}

struct Swept {
    target: Target,
    found: anyhow::Result<Option<Kept>>,
    on_remote: anyhow::Result<()>,
    branch_left: bool,
    torn_down: anyhow::Result<()>,
}

impl AppShell {
    pub(crate) fn run_cleanups(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for (project_id, path, branch, record) in self.dispatch_records(cx) {
            let path = path.as_deref();
            let target = branch
                .and_then(|branch| self.cleanup_target(project_id, path, branch, &record, cx))
                .filter(|target| target.dispatched.path.exists())
                .filter(|_| !self.round_to_come(&record.item_id));
            let Some((target, ended)) = target.zip(self.dispatch_ended(&record)) else {
                self.board.dispatch.cleanups.remove(&record.item_id);
                continue;
            };
            self.clean_up_dispatch(target, &record, ended, window, cx);
        }
        self.give_back_worktrees(window, cx);
    }

    /// Give back each worktree a dispatch took as a pool worktree that its project no longer
    /// names, once no round of its holder runs and nothing works in that dispatch's tabs: those
    /// tabs close, the leave runs, the holder is parked and the row loses its mark (ADR-0038). A
    /// failed leave tries again after a minute.
    fn give_back_worktrees(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = &self.board.dispatch;
        let mut due = Vec::new();
        for project in &self.current_projects(cx).projects {
            let named = project.dispatch.pool.as_ref().map_or(&[][..], |pool| &pool.worktrees);
            for wt in project.worktrees.iter().filter(|wt| wt.pool.is_some()) {
                let listed = named.iter().any(|named| paths_match(named, &wt.path));
                let waiting = state.giving_back.get(&wt.path).is_some_and(|failed| {
                    failed.is_none_or(|at| at.elapsed() < CHECK_EVERY)
                });
                let busy = wt.dispatch.as_ref().is_some_and(|record| self.round_runs(record));
                if listed || waiting || busy || !self.tabs_out_of_the_way(Path::new(&wt.path), cx)
                {
                    continue;
                }
                let remote = wt.dispatch.as_ref().and_then(|record| {
                    let (_, remote) = projects_for_repository(&state.remotes, &record.repository)
                        .into_iter()
                        .find(|(remotes, _)| remotes.project_id == project.id)?;
                    Some((remote.to_string(), (record.board_url.clone(), record.number)))
                });
                let take_leave = project.dispatch.take_leave();
                let repo = PathBuf::from(&project.path);
                due.push((project.id.clone(), repo, wt.path.clone(), remote, take_leave));
            }
        }
        for (project_id, repo, path, remote, take_leave) in due {
            let told = self.board.dispatch.giving_back.insert(path.clone(), None).is_some();
            let worktree = PathBuf::from(&path);
            let processes = self.tab_processes(&worktree, cx);
            self.close_tabs_on(&worktree, window, cx);
            let (remote, item) = remote.unzip();
            cx.spawn(async move |this, cx| {
                wait_for_exit(processes, cx).await;
                let left = match remote {
                    Some(remote) => {
                        cx.background_spawn(async move {
                            run_leave(&repo, &worktree, &remote, &take_leave, None)
                        })
                        .await
                    }
                    None => Ok(()),
                };
                let _ = this.update(cx, |this, cx| {
                    if let Err(err) = left {
                        this.board.dispatch.giving_back.insert(path.clone(), Some(Instant::now()));
                        if !told {
                            let title = format!("Couldn't give back {path}");
                            let message = format!("{err:#}");
                            let (board, number) = match &item {
                                Some((board_url, number)) => (board_url.as_str(), Some(*number)),
                                None => (path.as_str(), None),
                            };
                            this.log_board_error(BoardError {
                                board,
                                number,
                                what: &title,
                                message: &message,
                                log: ScriptFailed::log_of(&err),
                            });
                            this.push_toast(ToastKind::Err, title, Some(message.into()), cx);
                        }
                        return;
                    }
                    this.board.dispatch.giving_back.remove(&path);
                    let given = this.edit_projects(
                        |config: &mut ProjectsConfig| Ok(give_back(config, &project_id, &path)),
                        cx,
                    );

                    if let Err(err) = given {
                        eprintln!("warning: couldn't give back {path}: {err}");
                    }
                });
            })
            .detach();
        }
    }

    fn cleanup_target(
        &self,
        project_id: String,
        path: Option<&Path>,
        branch: String,
        record: &WorktreeDispatch,
        cx: &App,
    ) -> Option<Target> {
        let project = self.current_projects(cx).project(&project_id)?;
        let pool = match path {
            Some(path) if paths_match(&project.path, &path.to_string_lossy()) => return None,
            Some(path) => self.pool_holder_at(path, cx).map(|_| InPool::Holds),
            None => Some(InPool::Parked),
        };
        let path = path.map_or_else(|| PathBuf::from(&project.path), Path::to_path_buf);
        let remote = projects_for_repository(&self.board.dispatch.remotes, &record.repository)
            .into_iter()
            .find(|(remotes, _)| remotes.project_id == project_id)
            .map(|(_, remote)| remote.to_string())?;
        let dispatched = Dispatched {
            repo: project.path.clone().into(),
            path,
            branch,
            remote,
            linked_at: record.linked_at.clone(),
            take_leave: project.dispatch.take_leave(),
        };
        Some(Target {
            project_id,
            dispatched,
            pool,
            teardown_command: project.dispatch.teardown_command.clone(),
        })
    }

    fn round_to_come(&self, item_id: &str) -> bool {
        let state = &self.board.dispatch;
        let held = state.holds.get(item_id);
        state.starting.contains_key(item_id) || held.is_some_and(Hold::starts_later)
    }

    fn dispatch_ended(&self, record: &WorktreeDispatch) -> Option<Ended> {
        let (board, _) = self.board_and_mapping(&record.board_url)?;
        let item = board.items.iter().find(|item| item.id == record.item_id)?;
        let watch = self.board.dispatch.watches.get(&record.item_id);
        let own = match record.kind {
            ItemKind::PullRequest => Some(record.number),
            ItemKind::Issue | ItemKind::Draft => record
                .pull_request
                .as_ref()
                .or(watch.and_then(|watch| watch.reported.as_ref()))
                .map(|posted| posted.number),
        };
        let read = watch
            .filter(|watch| watch.read_ok_at.is_some())
            .map(|watch| watch.pull_request.as_ref());
        ended(item.state, own, read)
    }

    fn clean_up_dispatch(
        &mut self,
        target: Target,
        record: &WorktreeDispatch,
        ended: Ended,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = target.dispatched.path.clone();
        let parked = target.pool == Some(InPool::Parked);
        let tabs_open = !parked && !self.dispatch_tabs(&path, cx).is_empty();
        let in_the_way = if parked { InTheWay::Nothing } else { self.tabs_in_the_way(&path, cx) };
        let every = match record.kept {
            Some(Kept::OwnCommits) => CHECK_OWN_COMMITS_EVERY,
            _ => CHECK_EVERY,
        };
        let state = self.board.dispatch.cleanups.entry(record.item_id.clone()).or_default();
        let waits_on = match in_the_way {
            InTheWay::Unreadable(ref tab) => Some(tab.clone()),
            InTheWay::Nothing | InTheWay::Working => None,
        };
        if state.waits_on != waits_on {
            state.waits_on = waits_on;
            cx.notify();
        }
        if !matches!(in_the_way, InTheWay::Nothing) {
            state.removable = false;
            return;
        }
        let lately =
            |at: Option<Instant>, every: Duration| at.is_some_and(|at| at.elapsed() < every);
        let failed_at = state.failed.as_ref().map(|(at, _)| *at);
        let removable = state.removable || parked;
        if state.running
            || lately(failed_at, CHECK_EVERY)
            || (!removable && lately(state.checked_at, every))
            || (removable && state.refused && tabs_open)
        {
            return;
        }
        state.running = true;
        let processes = if removable && !parked {
            let processes = self.tab_processes(&path, cx);
            self.close_tabs_on(&path, window, cx);
            processes
        } else {
            Vec::new()
        };
        cx.notify();
        let item_id = record.item_id.clone();
        let round = round_key(record);
        cx.spawn(async move |this, cx| {
            wait_for_exit(processes, cx).await;
            let found = cx
                .background_spawn(async move {
                    let d = &target.dispatched;
                    let mut torn_down = Ok(());
                    let found = match (removable, target.pool) {
                        (true, Some(pool)) => clean_up_in_pool(d, &ended, pool == InPool::Holds),
                        (true, None) => clean_up(d, &ended, || {
                            let teardown = Teardown {
                                remote: Some(&d.remote),
                                command: target.teardown_command.as_deref(),
                            };
                            torn_down = run_teardown(&d.repo, &d.path, teardown);
                        }),
                        (false, _) => kept(d, &ended),
                    };
                    let on_remote = match found {
                        Ok(None) if removable => remove_linked_branch(d),
                        _ => Ok(()),
                    };
                    let cleaned = removable && matches!(found, Ok(None));
                    let branch_left = cleaned && branch_left(d).unwrap_or(false);
                    Swept { target, found, on_remote, branch_left, torn_down }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.finish_cleanup(&item_id, &round, removable, found, cx);
            });
        })
        .detach();
    }

    /// Whether every tab a dispatch counts on `path` is free: a shell, or an agent whose turn
    /// ended.
    pub(super) fn tabs_out_of_the_way(&self, path: &Path, cx: &App) -> bool {
        matches!(self.tabs_in_the_way(path, cx), InTheWay::Nothing)
    }

    fn tabs_in_the_way(&self, path: &Path, cx: &App) -> InTheWay {
        let tabs = self.dispatch_tabs(path, cx);
        let states = self.tab_states(&tabs, path, cx);
        let probed: Vec<(TabAtHandover, Turn, bool)> = tabs
            .iter()
            .zip(states)
            .map(|(tab, state)| {
                (state, self.turn(tab), tab.terminal.read(cx).typed_since_submit())
            })
            .collect();
        if tabs_free(&probed) {
            return InTheWay::Nothing;
        }
        match unreadable_tab(&probed) {
            Some(index) => {
                let tab = tabs[index];
                let profile = tab.agent_profile_id.as_deref();
                let agent = profile.and_then(|id| self.agent_registry.get_by_id(id));
                let name = agent.map(|agent| agent.display_name.clone());
                InTheWay::Unreadable(name.unwrap_or_else(|| tab.title.to_string()))
            }
            None => InTheWay::Working,
        }
    }

    pub(super) fn tab_processes(&self, path: &Path, cx: &App) -> Vec<u32> {
        let table = process_tree::process_table();
        self.dispatch_tabs(path, cx)
            .iter()
            .filter_map(|tab| tab.terminal.read(cx).child_pid())
            .flat_map(|shell| {
                let mut tree = process_tree::descendants(shell, &table);
                tree.push(shell);
                tree
            })
            .collect()
    }

    pub(super) fn close_tabs_on(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let closing: HashSet<u64> =
            self.dispatch_tabs(path, cx).into_iter().map(|tab| tab.id).collect();
        let mut open = Vec::new();
        for (group_idx, group) in self.groups.iter().enumerate() {
            for (tab_idx, tab) in group.tabs.iter().enumerate() {
                if closing.contains(&tab.id) {
                    open.push((group_idx, tab_idx));
                }
            }
        }
        for (group_idx, tab_idx) in open.into_iter().rev() {
            self.close_tab(group_idx, tab_idx, window, cx);
        }
    }

    fn finish_cleanup(
        &mut self,
        item_id: &str,
        round: &RoundKey,
        removed: bool,
        Swept { target, found: result, on_remote, branch_left, torn_down }: Swept,
        cx: &mut Context<Self>,
    ) {
        let current = self.dispatch_record(item_id, cx).map(|(_, _, _, record)| record);
        let Some(record) = current.filter(|record| round_key(record) == *round) else {
            self.board.dispatch.cleanups.remove(item_id);
            return;
        };
        let number = record.number;
        let state = self.board.dispatch.cleanups.entry(item_id.to_string()).or_default();
        state.running = false;
        state.checked_at = Some(Instant::now());
        cx.notify();
        let found = match result {
            Ok(found) => found,
            Err(err) => {
                let message = format!("{err:#}");
                state.failed = Some((Instant::now(), message.clone()));
                state.refused |= removed;
                state.removable = false;
                if state.told.as_ref() == Some(&message) {
                    return;
                }
                state.told = Some(message.clone());
                let title = format!("Couldn't clean up #{number}");
                self.log_board_error(BoardError {
                    board: &record.board_url,
                    number: Some(number),
                    what: &title,
                    message: &message,
                    log: ScriptFailed::log_of(&err),
                });
                self.push_toast(ToastKind::Err, title, Some(message.into()), cx);
                return;
            }
        };
        if !state.refused {
            state.failed = None;
        }
        match found {
            None if !removed => state.removable = true,
            None => {
                self.board.dispatch.cleanups.remove(item_id);
                let title = format!("Cleaned up #{number}");
                let (branch, remote) = (&target.dispatched.branch, &target.dispatched.remote);
                let done = match target.pool {
                    None => {
                        self.forget_worktree(&target, cx);
                        format!("Removed its worktree and the branch {branch}")
                    }
                    Some(pool) => {
                        self.forget_pool_record(&target, &record, cx);
                        match pool {
                            InPool::Holds => {
                                format!("Removed the branch {branch}; its pool worktree stays")
                            }
                            InPool::Parked if branch_left => {
                                format!("Its branch {branch} stays: a worktree has it checked out")
                            }
                            InPool::Parked => format!("Removed the branch {branch}"),

                        }
                    }
                };
                let (kind, detail) = match on_remote {
                    Ok(()) => (ToastKind::Ok, format!("{done}.")),
                    Err(err) => (
                        ToastKind::Info,
                        format!("{done} here; it stays on {remote}: {err:#}"),
                    ),
                };
                // Said in the toast too, which shows when that bell is turned off.
                let (kind, detail) = match &torn_down {
                    Ok(()) => (kind, detail),
                    Err(_) => (ToastKind::Err, format!("{detail} Its teardown failed.")),
                };
                self.push_toast(kind, title, Some(detail.into()), cx);
                if let Err(err) = torn_down {
                    let (title, detail) = teardown_bell(number, &err);
                    let message = format!("{err:#}");
                    self.log_item_error((&record.board_url, number), &title, &message);
                    let card = NotificationTarget::BoardItem {
                        board_url: record.board_url.clone(),
                        item_id: record.item_id.clone(),
                    };
                    let kind = NotificationKind::SessionWaiting;
                    self.ring_away(Attention::NeedsYou, kind, title, detail, Some(card), cx);
                }
            }
            Some(kept) => {
                state.removable = false;
                state.refused = false;
                state.failed = None;
                if record.kept == Some(kept) {
                    return;
                }
                let d = &target.dispatched;
                let marked = WorktreeDispatch {
                    kept: Some(kept),
                    ..record
                };
                let held = (target.pool != Some(InPool::Parked)).then_some(d.path.as_path());
                let saved = self.save_any_record(&target.project_id, held, &d.branch, marked, cx);
                if let Err(err) = saved {
                    eprintln!("warning: couldn't mark the worktree of #{number} as kept: {err}");
                }
                let title = format!("Kept the worktree of #{number}");
                self.push_toast(ToastKind::Info, title, Some(kept_reason(kept).into()), cx);
            }
        }
    }

    fn forget_worktree(&mut self, target: &Target, cx: &mut Context<Self>) {
        let path = target.dispatched.path.to_string_lossy().to_string();
        let result = ProjectsConfig::reload_and_edit(self.paths.as_ref(), |config| {
            let Some(project) = config.projects.iter_mut().find(|p| p.id == target.project_id)
            else {
                return Ok(false);
            };
            let before = project.worktrees.len();
            project.worktrees.retain(|worktree| !paths_match(&worktree.path, &path));
            Ok(project.worktrees.len() != before)
        });
        match result {
            Ok((next, _)) => {
                self.projects = next.clone();
                self.sidebar.update(cx, |sidebar, cx| {
                    sidebar.note_worktree_edit();
                    sidebar.replace_projects(next);
                    cx.notify();
                });
            }
            Err(err) => eprintln!("warning: couldn't drop the row of {path}: {err:#}"),
        }
    }

    fn forget_pool_record(
        &mut self,
        target: &Target,
        record: &WorktreeDispatch,
        cx: &mut Context<Self>,
    ) {
        let project_id = target.project_id.as_str();
        let forget =
            |config: &mut ProjectsConfig| Ok(forget_pool_dispatch(config, project_id, record));
        let forgot = self.edit_projects(forget, cx);
        if let Err(err) = forgot {
            eprintln!("warning: couldn't forget the dispatch of #{}: {err}", record.number);
        }
    }

    pub(super) fn cleanup_card(&self, record: &WorktreeDispatch) -> Option<CardNote> {
        cleanup_note(record.kept, self.board.dispatch.cleanups.get(&record.item_id))
    }
}

fn tabs_free(tabs: &[(TabAtHandover, Turn, bool)]) -> bool {
    tabs.iter().all(|&(state, turn, typed)| tab_free(state, turn, typed))
}

fn unreadable_tab(tabs: &[(TabAtHandover, Turn, bool)]) -> Option<usize> {
    tabs.iter().position(|&(state, turn, typed)| {
        !typed && state == TabAtHandover::Other && turn == Turn::Unknown
    })
}

pub(super) async fn wait_for_exit(processes: Vec<u32>, cx: &mut AsyncApp) {
    let started = Instant::now();
    while !processes.is_empty() && started.elapsed() < EXIT_WAIT {
        let pids = processes.clone();
        let alive = cx
            .background_spawn(async move {
                let table = process_tree::process_table();
                pids.iter().any(|pid| table.iter().any(|&(alive, _)| alive == *pid))
            })
            .await;
        if !alive {
            return;
        }
        cx.background_executor().timer(EXIT_POLL).await;
    }
}

/// The bell after cleanup removed the worktree of #`number` although its teardown failed.
fn teardown_bell(number: u32, err: &anyhow::Error) -> (String, String) {
    let title = format!("The teardown of #{number} failed");
    let detail = format!("{err:#}. What its setup started may still run.");
    (title, detail)
}

fn kept_reason(kept: Kept) -> &'static str {
    match kept {
        Kept::Changes => "It has uncommitted changes.",
        Kept::OwnCommits => {
            "Its branch has commits that neither the merge nor the default branch holds."
        }
    }
}

fn cleanup_note(kept: Option<Kept>, state: Option<&Cleanup>) -> Option<CardNote> {
    if let Some((_, message)) = state.and_then(|state| state.failed.as_ref()) {
        let text = format!("Couldn't clean up: {message}");
        return Some(CardNote::new(CardState::CouldntCleanUp, text, NoteTone::Failed));
    }
    if state.is_some_and(|state| state.removable) {
        return Some(CardNote::new(CardState::CleaningUp, "Cleaning up…", NoteTone::Working));
    }
    let (card, text) = match kept {
        Some(Kept::Changes) => {
            (CardState::KeptWorktree, "Kept its worktree · uncommitted changes".to_string())
        }
        Some(Kept::OwnCommits) => {
            (CardState::KeptWorktree, "Kept its worktree · commits of its own".to_string())
        }
        None => (
            CardState::CloseTabToCleanUp,
            format!("Close the {} tab to clean up", state?.waits_on.as_deref()?),
        ),
    };
    Some(CardNote::new(card, text, NoteTone::Waiting))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_teardown_rings_with_its_reason() {
        let err = anyhow::anyhow!(".codescope/teardown.ps1 exited with 1: no such service");
        let (title, detail) = teardown_bell(598, &err);
        assert_eq!(title, "The teardown of #598 failed");
        assert_eq!(
            detail,
            ".codescope/teardown.ps1 exited with 1: no such service. What its setup started may \
             still run."
        );
    }

    #[test]
    fn a_cleanup_s_card_says_what_it_does_and_why_it_kept_the_worktree() {
        assert!(cleanup_note(None, None).is_none());
        assert!(cleanup_note(None, Some(&Cleanup::default())).is_none(), "still checking");
        let kept = cleanup_note(Some(Kept::Changes), None).unwrap();
        assert_eq!(kept.text.as_ref(), "Kept its worktree · uncommitted changes");
        assert!(kept.tone == NoteTone::Waiting);
        let own = cleanup_note(Some(Kept::OwnCommits), None).unwrap();
        assert_eq!(own.text.as_ref(), "Kept its worktree · commits of its own");
        let removing = Cleanup {
            removable: true,
            ..Cleanup::default()
        };
        let note = cleanup_note(Some(Kept::Changes), Some(&removing)).unwrap();
        assert_eq!(note.text.as_ref(), "Cleaning up…", "the changes are gone since");
        let failed = Cleanup {
            failed: Some((Instant::now(), "the folder is in use".into())),
            ..Cleanup::default()
        };
        let note = cleanup_note(None, Some(&failed)).unwrap();
        assert_eq!(note.text.as_ref(), "Couldn't clean up: the folder is in use");
        assert!(note.tone == NoteTone::Failed);
    }

    #[test]
    fn cleanup_closes_only_tabs_where_nothing_works_or_waits_for_enter() {
        use TabAtHandover::{Busy, Draft, Idle, Other, Shell, Stopped};
        assert!(tabs_free(&[]));
        assert!(tabs_free(&[(Shell, Turn::Unknown, false), (Idle, Turn::Ended, false)]));
        assert!(tabs_free(&[(Other, Turn::Ended, false)]), "an agent whose turn ended");
        assert!(!tabs_free(&[(Shell, Turn::Unknown, true)]), "a command typed in a shell");
        assert!(!tabs_free(&[(Draft, Turn::Ended, true)]), "a prompt not sent yet");
        assert!(!tabs_free(&[(Other, Turn::Ended, true)]));
        assert!(!tabs_free(&[(Other, Turn::Unknown, false)]), "a program it can't read");
        assert!(!tabs_free(&[(Other, Turn::Quiet, false)]));
        assert!(!tabs_free(&[(Busy, Turn::Running, false)]));
        assert!(!tabs_free(&[(Stopped, Turn::Ended, false)]));
        assert!(!tabs_free(&[(Idle, Turn::Ended, false), (Busy, Turn::Running, false)]));
    }

    #[test]
    fn only_a_program_it_can_t_read_waits_for_the_user_to_close_it() {
        use TabAtHandover::{Busy, Idle, Other};
        assert_eq!(unreadable_tab(&[(Busy, Turn::Running, false)]), None, "ends by itself");
        assert_eq!(unreadable_tab(&[(Other, Turn::Unknown, true)]), None, "the user is there");
        assert_eq!(unreadable_tab(&[(Other, Turn::Quiet, false)]), None);
        let tabs = [(Idle, Turn::Ended, false), (Other, Turn::Unknown, false)];
        assert_eq!(unreadable_tab(&tabs), Some(1));
        let waiting = Cleanup {
            waits_on: Some("Copilot CLI".into()),
            ..Cleanup::default()
        };
        let note = cleanup_note(None, Some(&waiting)).unwrap();
        assert_eq!(note.text.as_ref(), "Close the Copilot CLI tab to clean up");
        assert!(note.tone == NoteTone::Waiting);
        let kept = cleanup_note(Some(Kept::Changes), Some(&waiting)).unwrap();
        assert_eq!(kept.text.as_ref(), "Kept its worktree · uncommitted changes");
    }
}
