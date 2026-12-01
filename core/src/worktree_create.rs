//! In-flight "New worktree" creations (#342).
//!
//! `git worktree add` on a big repository checks out the whole tree
//! and can take a long time, so the sidebar runs it on the background
//! executor and shows a "creating…" row while it does. This module
//! holds the pure bookkeeping behind that row, away from gpui so it
//! can be unit-tested:
//!
//! - [`PendingWorktrees`] tracks what is being created right now. It
//!   refuses a second creation of the same folder, or of the same
//!   branch in the same project, while the first is still running.
//! - [`record_created_worktree`] adds the finished worktree's row to a
//!   freshly reloaded [`ProjectsConfig`], matching the project by id
//!   (indices can shift while git runs) and never adding a second row
//!   for a path some project already tracks.
//!
//! Nothing here is persisted: a creation cut short by closing the app
//! leaves no trace in `projects.json`, and the worktree discovery poll
//! adopts whatever git finished on disk at the next launch.

use crate::board::dispatch::{PostedFindings, Round, WorktreeDispatch};
use crate::board::pool::ParkedDispatch;
use crate::git::WorktreeInfo;
use crate::projects::{Project, ProjectsConfig, Worktree, normalise_project_path};

/// Handle for one in-flight creation, unique for the life of a
/// [`PendingWorktrees`].
pub type PendingId = u64;

/// One worktree being created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingWorktree {
    pub id: PendingId,
    /// Stable id of the owning project (not its index).
    pub project_id: String,
    /// Folder `git worktree add` is creating, as the user entered it.
    pub path: String,
    /// Branch being created with `-b`.
    pub branch: String,
}

/// Why [`PendingWorktrees::begin`] refused a creation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeginError {
    /// The same folder is already being created.
    PathInFlight { path: String },
    /// The same branch is already being created in this project.
    BranchInFlight { branch: String },
}

impl std::fmt::Display for BeginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PathInFlight { path } => {
                write!(f, "a worktree is already being created at {path}")
            }
            Self::BranchInFlight { branch } => {
                write!(f, "a worktree for branch '{branch}' is already being created")
            }
        }
    }
}

/// The set of creations currently running.
#[derive(Debug, Default)]
pub struct PendingWorktrees {
    next_id: PendingId,
    items: Vec<PendingWorktree>,
}

impl PendingWorktrees {
    /// Register a creation about to start. Fails when the same folder
    /// (compared normalised, so `C:\a\b` and `c:/a/b/` match on
    /// Windows) or the same branch in the same project is already in
    /// flight: the second `git worktree add` could only fail, and two
    /// "creating…" rows for one folder would be confusing.
    pub fn begin(
        &mut self,
        project_id: &str,
        path: &str,
        branch: &str,
    ) -> Result<PendingId, BeginError> {
        let key = normalise_project_path(path);
        for item in &self.items {
            if normalise_project_path(&item.path) == key {
                return Err(BeginError::PathInFlight { path: path.to_string() });
            }
            if item.project_id == project_id && item.branch == branch {
                return Err(BeginError::BranchInFlight { branch: branch.to_string() });
            }
        }
        self.next_id += 1;
        let id = self.next_id;
        self.items.push(PendingWorktree {
            id,
            project_id: project_id.to_string(),
            path: path.to_string(),
            branch: branch.to_string(),
        });
        Ok(id)
    }

    /// Forget creation `id` once it has finished, either way. Returns
    /// what was registered, or `None` for an unknown or already
    /// finished id.
    pub fn finish(&mut self, id: PendingId) -> Option<PendingWorktree> {
        let pos = self.items.iter().position(|p| p.id == id)?;
        Some(self.items.remove(pos))
    }

    /// Look up an in-flight creation.
    pub fn get(&self, id: PendingId) -> Option<&PendingWorktree> {
        self.items.iter().find(|p| p.id == id)
    }

    /// `true` when nothing is being created.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// In-flight creations for one project, oldest first.
    pub fn for_project<'a>(
        &'a self,
        project_id: &'a str,
    ) -> impl Iterator<Item = &'a PendingWorktree> + 'a {
        self.items.iter().filter(move |p| p.project_id == project_id)
    }

    /// What of one discovery scan (`(project id, git worktree list)`
    /// per project) may be synced while creations are in flight. Git
    /// lists a worktree as soon as `git worktree add` registers it,
    /// long before its checkout is done, so adopting from such a list
    /// would race the in-app create for the row. A project with a
    /// create in flight sits the scan out entirely; every other
    /// project is synced, minus any listed path being created (another
    /// checkout of the same repository lists it too).
    pub fn discovery_view(
        &self,
        listed: &[(String, Vec<WorktreeInfo>)],
    ) -> Vec<(String, Vec<WorktreeInfo>)> {
        let in_flight: Vec<String> =
            self.items.iter().map(|p| normalise_project_path(&p.path)).collect();
        listed
            .iter()
            .filter(|(project_id, _)| self.for_project(project_id).next().is_none())
            .map(|(project_id, wts)| {
                let wts = wts
                    .iter()
                    .filter(|w| !in_flight.contains(&normalise_project_path(&w.path)))
                    .cloned()
                    .collect();
                (project_id.clone(), wts)
            })
            .collect()
    }
}

/// What [`record_created_worktree`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordOutcome {
    /// A new row was appended; the caller should save.
    Added,
    /// Some project already tracks this path, as its root or as a
    /// worktree (for example the discovery poll adopted it first).
    /// Nothing changed.
    AlreadyTracked,
    /// The project was removed while git ran. Nothing changed.
    ProjectGone,
}

impl RecordOutcome {
    /// Whether the "open a session in the new worktree" toggle may
    /// still be honoured. Not for [`Self::ProjectGone`]: no project
    /// owns the folder any more, so the tab would belong to nothing.
    pub fn may_open_session(self) -> bool {
        !matches!(self, Self::ProjectGone)
    }
}

/// Append a row for a worktree `git worktree add` just created at
/// `path` on `branch` to project `project_id`. Meant to run on a
/// config reloaded from disk right before saving it (the
/// reload-then-mutate rule every `projects.json` writer follows).
pub fn record_created_worktree(
    cfg: &mut ProjectsConfig,
    project_id: &str,
    path: &str,
    branch: &str,
) -> RecordOutcome {
    let key = normalise_project_path(path);
    if cfg.stored_paths().iter().any(|p| normalise_project_path(p) == key) {
        return RecordOutcome::AlreadyTracked;
    }
    let Some(project) = cfg.projects.iter_mut().find(|p| p.id == project_id) else {
        return RecordOutcome::ProjectGone;
    };
    project.worktrees.push(Worktree {
        id: uuid::Uuid::new_v4().to_string(),
        path: path.to_string(),
        branch: Some(branch.to_string()),
        is_primary: false,
        dispatch: None,
        pool: None,
    });
    RecordOutcome::Added
}

/// Keep `dispatch` on project `project_id`'s worktree row at `path`, on `branch`, first adding the
/// row for a worktree git just created; the item's parked dispatch goes. `false` when the project
/// has no row there.
pub fn record_dispatch(
    cfg: &mut ProjectsConfig,
    project_id: &str,
    path: &str,
    branch: &str,
    dispatch: WorktreeDispatch,
) -> bool {
    record_created_worktree(cfg, project_id, path, branch);
    let Some(project) = cfg.projects.iter_mut().find(|p| p.id == project_id) else {
        return false;
    };
    project.parked.retain(|parked| !same_item(&parked.dispatch, &dispatch));
    match row_at(project, path) {
        Some(row) => {
            row.branch = Some(branch.to_string());
            row.dispatch = Some(dispatch);
            true
        }
        None => false,
    }
}

/// Mark project `project_id`'s row at `path` as a pool worktree, `index` its place in the
/// project's list from 1, first adding the row when sync didn't yet. `false` when the project
/// has no row there.
pub fn record_pool_worktree(
    cfg: &mut ProjectsConfig,
    project_id: &str,
    path: &str,
    branch: &str,
    index: u32,
) -> bool {
    record_created_worktree(cfg, project_id, path, branch);
    let row = cfg.projects.iter_mut().find(|p| p.id == project_id).and_then(|p| row_at(p, path));
    match row {
        Some(row) => {
            row.pool = Some(index);
            true
        }
        None => false,
    }
}

/// Move the dispatch on project `project_id`'s pool worktree at `path` to the project's parked
/// dispatches, on `branch`, as another item takes that worktree. `false` when the row holds none.
pub fn park_dispatch(cfg: &mut ProjectsConfig, project_id: &str, path: &str, branch: &str) -> bool {
    let Some(project) = cfg.projects.iter_mut().find(|p| p.id == project_id) else {
        return false;
    };
    let Some(row) = row_at(project, path) else {
        return false;
    };
    let worktree = Some(row.path.clone());
    let Some(dispatch) = row.dispatch.take() else {
        return false;
    };
    project.parked.retain(|parked| !same_item(&parked.dispatch, &dispatch));
    project.parked.push(ParkedDispatch {
        branch: branch.to_string(),
        worktree,
        dispatch,
    });
    true
}

/// Give project `project_id`'s pool worktree at `path` back once the project's list no longer
/// names it: its dispatch is parked on the row's branch and the row loses its mark. A dispatch
/// with no branch to park on keeps the row and its mark. `false` when nothing changed.
pub fn give_back(cfg: &mut ProjectsConfig, project_id: &str, path: &str) -> bool {
    let project = cfg.projects.iter_mut().find(|p| p.id == project_id);
    let Some(row) = project.and_then(|p| row_at(p, path)) else {
        return false;
    };
    let branch = row.branch.clone();
    let parked = branch.is_some_and(|branch| park_dispatch(cfg, project_id, path, &branch));
    let project = cfg.projects.iter_mut().find(|p| p.id == project_id);
    let Some(row) = project.and_then(|p| row_at(p, path)) else {
        return parked;
    };
    let unmarked = row.dispatch.is_none() && row.pool.take().is_some();
    parked || unmarked
}

/// Keep `dispatch` among project `project_id`'s parked dispatches, in place of the item's own;
/// `false` when the item has none parked there.
pub fn record_parked(cfg: &mut ProjectsConfig, project_id: &str, dispatch: WorktreeDispatch) -> bool {
    let parked = cfg
        .projects
        .iter_mut()
        .find(|p| p.id == project_id)
        .and_then(|p| p.parked.iter_mut().find(|parked| same_item(&parked.dispatch, &dispatch)));
    match parked {
        Some(parked) => {
            parked.dispatch = dispatch;
            true
        }
        None => false,
    }
}

/// Drop what project `project_id` keeps of `dispatch`'s item once its work ended: its parked
/// dispatch, or else the dispatch on its pool worktree, whose row stays. `false` when there is
/// neither.
pub fn forget_pool_dispatch(
    cfg: &mut ProjectsConfig,
    project_id: &str,
    dispatch: &WorktreeDispatch,
) -> bool {
    let Some(project) = cfg.projects.iter_mut().find(|p| p.id == project_id) else {
        return false;
    };
    let before = project.parked.len();
    project.parked.retain(|parked| !same_item(&parked.dispatch, dispatch));
    if project.parked.len() != before {
        return true;
    }
    let row = project
        .worktrees
        .iter_mut()
        .filter(|wt| wt.pool.is_some())
        .find(|wt| wt.dispatch.as_ref().is_some_and(|held| same_item(held, dispatch)));
    row.and_then(|row| row.dispatch.take()).is_some()
}

fn row_at<'a>(project: &'a mut Project, path: &str) -> Option<&'a mut Worktree> {
    let key = normalise_project_path(path);
    project.worktrees.iter_mut().find(|wt| normalise_project_path(&wt.path) == key)
}

fn same_item(a: &WorktreeDispatch, b: &WorktreeDispatch) -> bool {
    a.board_url == b.board_url && a.item_id == b.item_id
}

/// Note `findings` on the row whose dispatch is still the research round of board item `item_id`
/// that the move at `trigger_at` started; `false` when no row holds that round any more.
pub fn record_posted_findings(
    cfg: &mut ProjectsConfig,
    item_id: &str,
    trigger_at: &str,
    findings: PostedFindings,
) -> bool {
    let round = cfg
        .projects
        .iter_mut()
        .flat_map(|p| p.worktrees.iter_mut())
        .filter_map(|wt| wt.dispatch.as_mut())
        .find(|d| d.item_id == item_id && d.trigger_at == trigger_at && d.round == Round::Research);
    match round {
        Some(dispatch) => {
            dispatch.findings = Some(findings);
            true
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projects::Project;

    #[test]
    fn begin_hands_out_distinct_ids_and_lists_per_project() {
        let mut pending = PendingWorktrees::default();
        assert!(pending.is_empty());
        let a = pending.begin("p1", "/repo.worktrees/a", "a").unwrap();
        let b = pending.begin("p1", "/repo.worktrees/b", "b").unwrap();
        let c = pending.begin("p2", "/other.worktrees/c", "c").unwrap();
        assert!(a != b && b != c && a != c);
        assert!(!pending.is_empty());
        let p1: Vec<&str> = pending.for_project("p1").map(|p| p.branch.as_str()).collect();
        assert_eq!(p1, vec!["a", "b"]);
        assert_eq!(pending.for_project("p2").count(), 1);
        assert_eq!(pending.for_project("nope").count(), 0);
        assert_eq!(pending.get(c).map(|p| p.project_id.as_str()), Some("p2"));
    }

    #[test]
    fn begin_refuses_a_folder_already_in_flight() {
        let mut pending = PendingWorktrees::default();
        pending.begin("p1", "/repo.worktrees/feat", "feat").unwrap();
        let err = pending.begin("p2", "/repo.worktrees/feat/", "other").unwrap_err();
        assert_eq!(err, BeginError::PathInFlight { path: "/repo.worktrees/feat/".into() });
    }

    #[cfg(windows)]
    #[test]
    fn begin_compares_folders_like_windows_does() {
        let mut pending = PendingWorktrees::default();
        pending.begin("p1", r"C:\repo.worktrees\Feat", "feat").unwrap();
        assert!(pending.begin("p1", "c:/repo.worktrees/feat", "x").is_err());
    }

    #[test]
    fn begin_refuses_the_same_branch_twice_in_one_project_only() {
        let mut pending = PendingWorktrees::default();
        pending.begin("p1", "/repo.worktrees/one", "feat").unwrap();
        let err = pending.begin("p1", "/repo.worktrees/two", "feat").unwrap_err();
        assert_eq!(err, BeginError::BranchInFlight { branch: "feat".into() });
        // Another project is another repository: same name is fine.
        assert!(pending.begin("p2", "/other.worktrees/one", "feat").is_ok());
    }

    fn listed(path: &str) -> WorktreeInfo {
        WorktreeInfo {
            path: path.into(),
            head: "abc".into(),
            branch: None,
            is_primary: false,
            locked: false,
            prunable: false,
        }
    }

    #[test]
    fn discovery_holds_back_only_projects_with_a_create_in_flight() {
        let mut pending = PendingWorktrees::default();
        pending.begin("a", "/a.worktrees/feat", "feat").unwrap();
        let scan = vec![
            ("a".to_string(), vec![listed("/a"), listed("/a.worktrees/feat")]),
            ("b".to_string(), vec![listed("/b"), listed("/b.worktrees/x")]),
        ];
        let kept = pending.discovery_view(&scan);
        let ids: Vec<&str> = kept.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, vec!["b"], "project a sits this scan out");
        assert_eq!(kept[0].1.len(), 2, "project b is synced in full");
    }

    #[test]
    fn discovery_never_offers_a_half_made_worktree_to_another_project() {
        // Project `c` is another checkout of the same repository (a
        // worktree added as a project of its own), so its listing
        // names the tree `a` is still creating.
        let mut pending = PendingWorktrees::default();
        pending.begin("a", "/a.worktrees/feat", "feat").unwrap();
        let scan = vec![(
            "c".to_string(),
            vec![listed("/a"), listed("/a.worktrees/feat/"), listed("/a.worktrees/old")],
        )];
        let kept = pending.discovery_view(&scan);
        let paths: Vec<&str> = kept[0].1.iter().map(|w| w.path.as_str()).collect();
        assert_eq!(paths, vec!["/a", "/a.worktrees/old"]);
    }

    #[test]
    fn discovery_passes_everything_through_when_nothing_is_pending() {
        let pending = PendingWorktrees::default();
        let scan = vec![("a".to_string(), vec![listed("/a"), listed("/a.worktrees/x")])];
        assert_eq!(pending.discovery_view(&scan), scan);
    }

    #[test]
    fn finish_frees_the_slot_once() {
        let mut pending = PendingWorktrees::default();
        let id = pending.begin("p1", "/repo.worktrees/feat", "feat").unwrap();
        let done = pending.finish(id).expect("registered");
        assert_eq!(done.path, "/repo.worktrees/feat");
        assert!(pending.is_empty());
        assert!(pending.finish(id).is_none(), "second finish is a no-op");
        assert!(pending.get(id).is_none());
        // The folder can be retried once the first attempt is over,
        // and the retry gets a fresh id.
        let retry = pending.begin("p1", "/repo.worktrees/feat", "feat").unwrap();
        assert_ne!(retry, id);
    }

    fn config_with_project(path: &str) -> (ProjectsConfig, String) {
        let mut cfg = ProjectsConfig::default();
        let project = Project::new(path.to_string());
        let id = project.id.clone();
        cfg.projects.push(project);
        (cfg, id)
    }

    #[test]
    fn record_appends_a_secondary_row_with_the_branch() {
        let (mut cfg, id) = config_with_project("/repo");
        let outcome = record_created_worktree(&mut cfg, &id, "/repo.worktrees/feat", "feat");
        assert_eq!(outcome, RecordOutcome::Added);
        let wts = &cfg.projects[0].worktrees;
        assert_eq!(wts.len(), 2, "primary + new row");
        let row = &wts[1];
        assert_eq!(row.path, "/repo.worktrees/feat");
        assert_eq!(row.branch.as_deref(), Some("feat"));
        assert!(!row.is_primary);
        assert!(!row.id.is_empty() && row.id != "primary");
    }

    #[test]
    fn record_finds_the_project_by_id_after_a_reorder() {
        let (mut cfg, id) = config_with_project("/repo");
        cfg.projects.insert(0, Project::new("/first".to_string()));
        assert_eq!(
            record_created_worktree(&mut cfg, &id, "/repo.worktrees/feat", "feat"),
            RecordOutcome::Added
        );
        assert_eq!(cfg.projects[0].worktrees.len(), 1, "other project untouched");
        assert_eq!(cfg.projects[1].worktrees.len(), 2);
    }

    #[test]
    fn record_skips_a_path_already_tracked_anywhere() {
        let (mut cfg, id) = config_with_project("/repo");
        // Adopted by the discovery poll under another spelling.
        cfg.projects[0].worktrees.push(Worktree {
            id: "adopted".into(),
            path: "/repo.worktrees/feat/".into(),
            branch: Some("feat".into()),
            is_primary: false,
            dispatch: None,
            pool: None,
        });
        assert_eq!(
            record_created_worktree(&mut cfg, &id, "/repo.worktrees/feat", "feat"),
            RecordOutcome::AlreadyTracked
        );
        assert_eq!(cfg.projects[0].worktrees.len(), 2);
        // A folder another project has as its root counts too.
        cfg.projects.push(Project::new("/repo.worktrees/solo".to_string()));
        assert_eq!(
            record_created_worktree(&mut cfg, &id, "/repo.worktrees/solo", "solo"),
            RecordOutcome::AlreadyTracked
        );
    }

    #[test]
    fn record_dispatch_adds_the_row_once_and_then_updates_it() {
        use crate::board::dispatch::Round;
        let (mut cfg, id) = config_with_project("/repo");
        let research = WorktreeDispatch {
            board_url: "https://github.com/users/maui1911/projects/3".into(),
            item_id: "PVTI_1".into(),
            content_id: "I_411".into(),
            kind: crate::board::ItemKind::Issue,
            repository: "maui1911/CodeScope".into(),
            number: 411,
            title: "Fuzzy paths".into(),
            url: "https://github.com/maui1911/CodeScope/issues/411".into(),
            round: Round::Research,
            trigger_at: "2026-11-25T10:00:00Z".into(),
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
        };
        let path = "/repo.worktrees/411-fuzzy-paths";
        assert!(record_dispatch(&mut cfg, &id, path, "411-fuzzy-paths", research.clone()));
        let implementation = WorktreeDispatch {
            round: Round::Implementation,
            trigger_at: "2026-11-25T11:00:00Z".into(),
            ..research
        };
        assert!(record_dispatch(
            &mut cfg,
            &id,
            path,
            "411-fuzzy-paths",
            implementation.clone()
        ));
        let rows = &cfg.projects[0].worktrees;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].dispatch, Some(implementation.clone()));
        assert!(!record_dispatch(&mut cfg, "gone", path, "411-fuzzy-paths", implementation));
    }

    fn dispatch_of(item_id: &str, number: u32) -> WorktreeDispatch {
        WorktreeDispatch {
            board_url: "https://github.com/users/maui1911/projects/3".into(),
            item_id: item_id.into(),
            content_id: format!("I_{number}"),
            kind: crate::board::ItemKind::Issue,
            repository: "maui1911/CodeScope".into(),
            number,
            title: "Pool".into(),
            url: format!("https://github.com/maui1911/CodeScope/issues/{number}"),
            round: Round::Research,
            trigger_at: "2026-11-30T10:00:00Z".into(),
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

    #[test]
    fn a_pool_worktree_passes_from_one_item_to_the_next_and_back() {
        let (mut cfg, id) = config_with_project("/repo");
        let pool = "/tool-a";
        let (first, second) = (dispatch_of("PVTI_1", 1), dispatch_of("PVTI_2", 2));
        assert!(record_pool_worktree(&mut cfg, &id, pool, "1-first", 1));
        assert!(record_dispatch(&mut cfg, &id, pool, "1-first", first.clone()));
        assert_eq!(cfg.projects[0].worktrees[1].pool, Some(1));

        assert!(park_dispatch(&mut cfg, &id, pool, "1-first"));
        assert!(!park_dispatch(&mut cfg, &id, pool, "1-first"), "it holds none now");
        assert!(record_dispatch(&mut cfg, &id, pool, "2-second", second.clone()));
        let project = &cfg.projects[0];
        assert_eq!(project.worktrees.len(), 2);
        assert_eq!(project.worktrees[1].dispatch, Some(second.clone()));
        assert_eq!(project.worktrees[1].branch.as_deref(), Some("2-second"));
        assert_eq!(project.parked.len(), 1);
        assert_eq!(project.parked[0].branch, "1-first");
        assert_eq!(project.parked[0].worktree.as_deref(), Some(pool));
        assert_eq!(project.parked[0].dispatch, first);

        let kept = WorktreeDispatch {
            kept: Some(crate::board::cleanup::Kept::OwnCommits),
            ..first.clone()
        };
        assert!(record_parked(&mut cfg, &id, kept.clone()));
        assert!(!record_parked(&mut cfg, &id, dispatch_of("PVTI_3", 3)));
        assert_eq!(cfg.projects[0].parked[0].dispatch, kept);

        assert!(park_dispatch(&mut cfg, &id, pool, "2-second"));
        assert!(record_dispatch(&mut cfg, &id, pool, "1-first", first.clone()));
        let project = &cfg.projects[0];
        assert_eq!(project.parked.len(), 1, "the first item's parked dispatch went");
        assert_eq!(project.parked[0].dispatch, second);
    }

    #[test]
    fn a_pool_dispatch_whose_work_ended_is_forgotten_but_its_worktree_stays() {
        let (mut cfg, id) = config_with_project("/repo");
        let pool = "/tool-a";
        let (first, second) = (dispatch_of("PVTI_1", 1), dispatch_of("PVTI_2", 2));
        record_pool_worktree(&mut cfg, &id, pool, "1-first", 1);
        record_dispatch(&mut cfg, &id, pool, "1-first", first.clone());
        park_dispatch(&mut cfg, &id, pool, "1-first");
        record_dispatch(&mut cfg, &id, pool, "2-second", second.clone());

        assert!(forget_pool_dispatch(&mut cfg, &id, &first));
        assert!(cfg.projects[0].parked.is_empty());
        assert!(forget_pool_dispatch(&mut cfg, &id, &second));
        let row = &cfg.projects[0].worktrees[1];
        assert_eq!((row.dispatch.as_ref(), row.pool), (None, Some(1)));
        assert!(!forget_pool_dispatch(&mut cfg, &id, &second));
    }

    #[test]
    fn a_worktree_taken_off_the_list_goes_back_with_its_holder_parked() {
        let (mut cfg, id) = config_with_project("/repo");
        let tool = "/tool-a";
        let first = dispatch_of("PVTI_1", 1);
        record_pool_worktree(&mut cfg, &id, tool, "1-first", 1);
        record_dispatch(&mut cfg, &id, tool, "1-first", first.clone());

        assert!(give_back(&mut cfg, &id, tool));
        let project = &cfg.projects[0];
        let row = &project.worktrees[1];
        assert_eq!((row.dispatch.as_ref(), row.pool), (None, None));
        assert_eq!(project.parked.len(), 1);
        assert_eq!(project.parked[0].branch, "1-first");
        assert_eq!(project.parked[0].dispatch, first);
        assert!(!give_back(&mut cfg, &id, tool), "nothing left to give back");
        assert!(!give_back(&mut cfg, &id, "/elsewhere"));
    }

    #[test]
    fn posted_findings_land_only_on_the_round_they_came_from() {
        use crate::board::dispatch::PostedFindings;
        use crate::board::findings::Outcome;
        let (mut cfg, id) = config_with_project("/repo");
        let research = WorktreeDispatch {
            board_url: "https://github.com/users/maui1911/projects/3".into(),
            item_id: "PVTI_1".into(),
            content_id: "I_411".into(),
            kind: crate::board::ItemKind::Issue,
            repository: "maui1911/CodeScope".into(),
            number: 411,
            title: "Fuzzy paths".into(),
            url: "https://github.com/maui1911/CodeScope/issues/411".into(),
            round: Round::Research,
            trigger_at: "2026-11-25T10:00:00Z".into(),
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
        };
        let path = "/repo.worktrees/411-fuzzy-paths";
        assert!(record_dispatch(&mut cfg, &id, path, "411-fuzzy-paths", research.clone()));
        let posted = PostedFindings {
            outcome: Outcome::Findings,
            comment_url: "https://github.com/maui1911/CodeScope/issues/411#issuecomment-1".into(),
        };
        let other_round = "2026-11-25T09:00:00Z";
        assert!(!record_posted_findings(&mut cfg, "PVTI_1", other_round, posted.clone()));
        assert!(record_posted_findings(&mut cfg, "PVTI_1", &research.trigger_at, posted.clone()));
        let row = |cfg: &ProjectsConfig| cfg.projects[0].worktrees[1].dispatch.clone();
        assert_eq!(row(&cfg).unwrap().findings, Some(posted.clone()));

        let implementation = WorktreeDispatch {
            round: Round::Implementation,
            trigger_at: "2026-11-25T11:00:00Z".into(),
            findings: None,
            ..research.clone()
        };
        assert!(record_dispatch(&mut cfg, &id, path, "411-fuzzy-paths", implementation.clone()));
        assert!(!record_posted_findings(&mut cfg, "PVTI_1", &research.trigger_at, posted));
        assert_eq!(row(&cfg), Some(implementation));
        assert_eq!(cfg.projects[0].worktrees.len(), 2, "no row is added");
    }

    #[test]
    fn record_reports_a_project_removed_meanwhile() {
        let (mut cfg, _) = config_with_project("/repo");
        assert_eq!(
            record_created_worktree(&mut cfg, "gone", "/repo.worktrees/feat", "feat"),
            RecordOutcome::ProjectGone
        );
        assert_eq!(cfg.projects[0].worktrees.len(), 1);
    }

    #[test]
    fn only_a_worktree_some_project_owns_may_open_a_session() {
        assert!(RecordOutcome::Added.may_open_session());
        assert!(RecordOutcome::AlreadyTracked.may_open_session());
        // No project tracks the folder: a tab there would belong to
        // nothing in the sidebar.
        assert!(!RecordOutcome::ProjectGone.may_open_session());
    }
}
