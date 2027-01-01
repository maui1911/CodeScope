//! Project / Worktree / Session models — Rust port of
//! `legacy:CodeScope.Core/Models/{Project,Session,Worktree,ProjectsConfig}.cs`.
//!
//! Field names match the C# build's JSON 1:1 so a `projects.json`
//! written by the v0.x C# binary can be read by this build (and vice
//! versa, once the Rust port stabilises). The schema is deliberately
//! tolerant: every field except the bare minimum is optional in serde,
//! so partial files survive and forward-compat fields don't break us.
//!
//! Identifiers are stable strings (typically UUIDs in the C# build but
//! we don't enforce a format — anything unique is fine). The `id`
//! belongs to the project / worktree / session, not its disk path,
//! because users can rename or relocate a worktree without breaking
//! cross-references.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::board::dispatch::WorktreeDispatch;
use crate::board::dispatch_settings::DispatchSettings;
use crate::board::pool::ParkedDispatch;
use crate::git::WorktreeInfo;
use crate::paths::AppPaths;

/// Latest schema version we write. Bump when the on-disk shape needs
/// a non-additive migration. Additive changes (new optional fields)
/// stay at the same version.
pub const CURRENT_VERSION: u32 = 1;

/// What a sidebar project *is*. Almost everything is a `Local` git
/// checkout; `RemoteShell` is the escape hatch for "I work on a box
/// over SSH and just want a tab that runs `ssh host -t claude`" —
/// no path, no worktrees, no git pollers, no telemetry (#323).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProjectKind {
    /// A local directory (normally a git repository).
    #[default]
    Local,
    /// A saved command line, run in a fresh local shell with no
    /// working directory. The `Project::command` field carries it.
    RemoteShell,
}

/// One git repository (or remote-shell command) as it appears in the
/// sidebar.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    /// Stable id used by sessions to refer to this project.
    pub id: String,
    /// Display name in the sidebar. Usually the folder leaf.
    pub name: String,
    /// Absolute path to the primary working tree. Empty for
    /// [`ProjectKind::RemoteShell`] projects.
    pub path: String,
    /// See [`ProjectKind`]. Missing in files written before #323 —
    /// those are all `Local`.
    #[serde(default)]
    pub kind: ProjectKind,
    /// Command line to run for [`ProjectKind::RemoteShell`] projects
    /// (e.g. `ssh dev`). `None` for local projects. When
    /// [`Self::remote_agent_id`] is set, the agent's launch command is
    /// appended as `<command> -t <agent>` so the tab lands straight in
    /// the agent on the far end.
    #[serde(default)]
    pub command: Option<String>,
    /// Agent profile id to launch on the remote for a
    /// [`ProjectKind::RemoteShell`] project (#323). `None` = run the
    /// command as-is (a bare remote shell). The id is resolved against
    /// the live `AgentRegistry` at spawn time, so an id whose profile
    /// no longer exists degrades gracefully to the raw command.
    #[serde(default)]
    pub remote_agent_id: Option<String>,
    /// Default branch — used as the base when creating new worktrees.
    #[serde(default = "default_branch", alias = "default_branch")]
    pub default_branch: String,
    /// Where new worktrees go. `None` = `"{path}.worktrees"`.
    #[serde(default, alias = "worktree_root")]
    pub worktree_root: Option<String>,
    /// Per-project agent override. `None` = use the global default.
    #[serde(default, alias = "default_agent_id")]
    pub default_agent_id: Option<String>,
    /// Sessions persisted across restarts.
    #[serde(default)]
    pub sessions: Vec<Session>,
    /// Tracked worktrees. Includes the primary worktree at `path`
    /// (the one with `is_primary: true`) as an explicit row;
    /// `Project::new` seeds it on creation, and
    /// [`ProjectsConfig::migrate`] back-fills it for legacy configs
    /// that don't have one yet.
    #[serde(default)]
    pub worktrees: Vec<Worktree>,
    /// Id of the [`ProjectGroup`] this project sits in, `None` for the
    /// fixed "Other" section (#374). An id naming no existing group is
    /// treated as `None` — see [`crate::project_groups::sidebar_sections`].
    #[serde(default)]
    pub group_id: Option<String>,
    /// What the project sets for board dispatches on it (ADR-0027); empty by default.
    #[serde(
        default,
        skip_serializing_if = "DispatchSettings::is_empty",
        deserialize_with = "crate::board::dispatch_settings::or_default"
    )]
    pub dispatch: DispatchSettings,
    /// The dispatches whose worktree went to another item or is gone (ADR-0038); one this build
    /// can't read is left out.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "crate::board::pool::parked_or_skipped"
    )]
    pub parked: Vec<ParkedDispatch>,
    /// Ids of the projects its agents may reach without asking the user (#728).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub may_reach: Vec<String>,
}

fn default_branch() -> String { "main".to_string() }

impl Project {
    /// Build a fresh project pointing at `path`. Name defaults to the
    /// folder leaf (or `"project"` if the path has no leaf for some
    /// reason), id is a fresh UUIDv4. The default branch is `"main"`
    /// — callers can override by mutating the returned struct before
    /// saving. No validation that `path` is actually a git repo: the
    /// sidebar lists everything the user adds; bad paths surface when
    /// the worktree code tries to use them.
    pub fn new(path: String) -> Self {
        let name = std::path::Path::new(&path)
            .file_name()
            .and_then(|s| s.to_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "project".to_string());
        // Seed a primary worktree row so the sidebar has a child row
        // to bind to immediately. Mirrors C# `SessionStore.AddProjectAsync`,
        // which synthesises the same primary entry — without it the
        // newly-added project renders as an empty shell. Branch is
        // left None; the dirty / git-status pollers fill it in on the
        // first tick.
        let primary = Worktree {
            id: "primary".to_owned(),
            path: path.clone(),
            branch: None,
            is_primary: true,
            dispatch: None,
            pool: None,
        };
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            name,
            path,
            kind: ProjectKind::Local,
            command: None,
            remote_agent_id: None,
            default_branch: default_branch(),
            worktree_root: None,
            default_agent_id: None,
            sessions: Vec::new(),
            worktrees: vec![primary],
            group_id: None,
            dispatch: DispatchSettings::default(),
            parked: Vec::new(),
            may_reach: Vec::new(),
        }
    }

    /// Build a [`ProjectKind::RemoteShell`] project: a named command
    /// line with no path and no worktrees, optionally launching
    /// `agent_id` on the far end. `name`/`command` are trimmed; the
    /// caller is expected to have rejected empty values already (see
    /// [`is_valid_remote_shell_command`]). `agent_id` `None` runs the
    /// command as a bare remote shell.
    pub fn new_remote_shell(name: String, command: String, agent_id: Option<String>) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            name: name.trim().to_string(),
            path: String::new(),
            kind: ProjectKind::RemoteShell,
            command: Some(command.trim().to_string()),
            remote_agent_id: agent_id.filter(|s| !s.trim().is_empty()),
            default_branch: default_branch(),
            worktree_root: None,
            default_agent_id: None,
            sessions: Vec::new(),
            worktrees: Vec::new(),
            group_id: None,
            dispatch: DispatchSettings::default(),
            parked: Vec::new(),
            may_reach: Vec::new(),
        }
    }

    /// `true` for [`ProjectKind::RemoteShell`] projects. Callers use
    /// this to skip every path-shaped feature (git pollers, worktree
    /// menus, reveal-in-explorer, telemetry) — the only thing such a
    /// project can do is open a tab running its command.
    pub fn is_remote_shell(&self) -> bool {
        self.kind == ProjectKind::RemoteShell
    }

    /// The saved command for a remote-shell project, if it has one.
    /// `None` for local projects and for malformed rows (kind says
    /// remote but the command is missing or blank).
    pub fn remote_shell_command(&self) -> Option<&str> {
        if !self.is_remote_shell() {
            return None;
        }
        self.command
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
    }
}

/// Validation for the Add-project dialog's remote-shell mode: the
/// command must be non-blank and single-line. Anything else is the
/// user's business — we hand the string to `pwsh -Command` verbatim.
pub fn is_valid_remote_shell_command(command: &str) -> bool {
    let trimmed = command.trim();
    !trimmed.is_empty() && !trimmed.contains(['\n', '\r'])
}

/// Assemble the command a remote-shell tab actually runs (#323).
/// `command` is the user's base line (e.g. `ssh dev`); `agent_launch`
/// is the agent's own invocation on the far end (e.g. `claude`), or
/// `None` for a bare remote shell.
///
/// When an agent is present the result is
/// `<command> -t '$SHELL -lic "<agent>"'`. Three things matter here:
///
/// - `-t` forces a pty so the interactive CLI renders.
/// - `$SHELL -lic` runs the agent through the remote user's **login +
///   interactive** shell. A bare `ssh host -t claude` runs `claude`
///   in ssh's non-login command shell, whose `PATH` is the stock
///   `/usr/bin:/bin` — agents installed under `~/.local/bin`, nvm,
///   Homebrew, etc. (the common case) are not found and the launch
///   silently fails. Sourcing the login + rc files fixes the `PATH`.
///   `$SHELL` (not a hard-coded `bash`) generalises to zsh on macOS.
/// - The single-quote wrapper keeps `$SHELL` from being expanded
///   locally: it survives both the Windows `pwsh -Command "& { … }"`
///   boot and the macOS/Linux auto-type-into-login-shell path
///   unchanged, and only expands on the far end. The agent is
///   double-quoted inside so an agent invocation with args stays one
///   `-c` string.
///
/// Deliberately ssh-shaped — the agent field only makes sense for an
/// ssh (or ssh-like) base command, which is the whole point of a
/// remote-shell project. A blank `agent_launch` is treated as absent.
pub fn remote_command_with_agent(command: &str, agent_launch: Option<&str>) -> String {
    let base = command.trim();
    match agent_launch.map(str::trim).filter(|a| !a.is_empty()) {
        Some(agent) => format!("{base} -t '$SHELL -lic \"{agent}\"'"),
        None => base.to_string(),
    }
}

impl Project {
    /// Effective worktree root for this project. Mirrors the C# rule
    /// in `NewWorktreeDialog`: explicit `worktree_root` wins, otherwise
    /// fall back to `"{path}.worktrees"` next to the primary tree.
    pub fn worktree_root_path(&self) -> String {
        self.worktree_root
            .clone()
            .unwrap_or_else(|| format!("{}.worktrees", self.path))
    }

    /// Append a non-primary row for each entry of `found` worth
    /// tracking. Skips the primary tree (the project's own row), a
    /// prunable one (its folder is gone, so the row could never
    /// open), and any whose normalised path is already in `tracked`.
    /// Adopted paths join `tracked`, so an entry listed twice lands
    /// once. Returns the number of rows added.
    fn adopt_worktrees(&mut self, found: &[WorktreeInfo], tracked: &mut HashSet<String>) -> usize {
        let mut added = 0;
        for info in found {
            if info.is_primary
                || info.prunable
                || !tracked.insert(normalise_project_path(&info.path))
            {
                continue;
            }
            self.worktrees.push(Worktree {
                id: uuid::Uuid::new_v4().to_string(),
                path: info.path.clone(),
                branch: info.branch.clone(),
                is_primary: false,
                dispatch: None,
                pool: None,
            });
            added += 1;
        }
        added
    }
}

/// Rename a project's display name. Mirrors C# `SessionStore.RenameProjectAsync`
/// — trims whitespace, rejects an empty result, and no-ops when the trimmed
/// value matches the current name. Returns `Ok(true)` when the name actually
/// changed (callers should persist), `Ok(false)` for a no-op, and `Err` when
/// the id is unknown or the trimmed input is empty.
pub fn rename_project(
    cfg: &mut ProjectsConfig,
    project_id: &str,
    new_name: &str,
) -> Result<bool> {
    let trimmed = new_name.trim();
    if trimmed.is_empty() {
        anyhow::bail!("project name cannot be empty");
    }
    let project = cfg
        .projects
        .iter_mut()
        .find(|p| p.id == project_id)
        .ok_or_else(|| anyhow::anyhow!("project '{project_id}' not found"))?;
    if project.name == trimmed {
        return Ok(false);
    }
    project.name = trimmed.to_string();
    Ok(true)
}

/// Update a remote-shell project's stored base command (#327). Trims
/// whitespace, validates through [`is_valid_remote_shell_command`]
/// (non-empty, single-line), and refuses non-remote-shell projects —
/// a local project's `command` slot is meaningless and writing it
/// would only confuse a later migration. Returns `Ok(true)` when the
/// command actually changed (callers should persist), `Ok(false)` for
/// a no-op, and `Err` for an unknown id, invalid command, or a
/// project of the wrong kind.
///
/// Tabs already running keep their old command — the edit applies to
/// the next session opened from the sidebar row, same as editing the
/// command by remove + re-add did before this existed.
pub fn set_remote_shell_command(
    cfg: &mut ProjectsConfig,
    project_id: &str,
    new_command: &str,
) -> Result<bool> {
    let trimmed = new_command.trim();
    // Split the two `is_valid_remote_shell_command` conditions so the
    // surfaced error names the actual problem — a multi-line paste
    // shouldn't be told it's "empty".
    if trimmed.is_empty() {
        anyhow::bail!("command cannot be empty");
    }
    if !is_valid_remote_shell_command(trimmed) {
        anyhow::bail!("command must be a single line");
    }
    let project = cfg
        .projects
        .iter_mut()
        .find(|p| p.id == project_id)
        .ok_or_else(|| anyhow::anyhow!("project '{project_id}' not found"))?;
    if !project.is_remote_shell() {
        anyhow::bail!("project '{project_id}' is not a remote-shell project");
    }
    if project.command.as_deref() == Some(trimmed) {
        return Ok(false);
    }
    project.command = Some(trimmed.to_string());
    Ok(true)
}

/// One git worktree under a [`Project`]. Every project carries an
/// explicit primary row (`is_primary: true`) pointing at
/// `Project::path` plus zero or more additional worktrees with
/// `is_primary: false`. The primary row is seeded by `Project::new`
/// and back-filled by [`ProjectsConfig::migrate`] for legacy
/// configs that predate that rule.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Worktree {
    pub id: String,
    pub path: String,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default, alias = "is_primary")]
    pub is_primary: bool,
    /// The board item this worktree was dispatched for; `None` for one the user made, and for a
    /// record this build can't read.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "dispatch_or_none"
    )]
    pub dispatch: Option<WorktreeDispatch>,
    /// Set once a dispatch took it as a pool worktree (ADR-0038), so cleanup never removes it;
    /// its place in the project's list then, a number so 0.9.1's cleanup keeps it too.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::board::dispatch_settings::or_default"
    )]
    pub pool: Option<u32>,
}

fn dispatch_or_none<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<WorktreeDispatch>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

/// A persisted tab. Live pty / process state lives in the runtime
/// session manager, not here — this is the "what should be restored
/// at launch" record.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub id: String,
    #[serde(alias = "worktree_path")]
    pub worktree_path: String,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default, alias = "agent_id")]
    pub agent_id: Option<String>,
    #[serde(default, alias = "display_name")]
    pub display_name: Option<String>,
    #[serde(default, alias = "worktree_id")]
    pub worktree_id: Option<String>,
    /// ISO 8601 UTC.
    #[serde(default, alias = "last_opened")]
    pub last_opened: Option<String>,
    #[serde(default, alias = "agent_session_id")]
    pub agent_session_id: Option<String>,
    #[serde(default, alias = "closed_at")]
    pub closed_at: Option<String>,
    /// Content title the agent gave the session (or its first prompt —
    /// see [`crate::session_title`]), kept so closed history rows and a
    /// restored tab still say what the session was about. Distinct from
    /// `display_name`, the user's own rename, which always wins.
    #[serde(default)]
    pub title: Option<String>,
    /// The board item whose dispatch opened the tab; `None` for a tab a person opened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
}

/// Root object persisted to `%APPDATA%\CodeScope\projects.json`.
///
/// `agents` is round-tripped opaquely via [`serde_json::Value`]: the C#
/// build persists per-user `AgentProfile` overrides here, and the Rust
/// port doesn't consume them yet but must not erase them. Once the
/// Rust port grows its own agent registry the field can be replaced
/// with a typed `Vec<AgentProfile>` mirror — until then "preserve
/// what's there, write back what was read" is the safe behaviour.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProjectsConfig {
    pub version: u32,
    pub agents: Vec<serde_json::Value>,
    pub projects: Vec<Project>,
    /// User-defined sidebar groups, in display order (#374). Empty =
    /// the flat, headerless sidebar. Additive field: files without it
    /// load with no groups.
    pub project_groups: Vec<ProjectGroup>,
}

impl Default for ProjectsConfig {
    fn default() -> Self {
        Self {
            version: CURRENT_VERSION,
            agents: Vec::new(),
            projects: Vec::new(),
            project_groups: Vec::new(),
        }
    }
}

/// A named sidebar group of projects (#374). Membership lives on
/// [`Project::group_id`]; order is the position in
/// [`ProjectsConfig::project_groups`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectGroup {
    pub id: String,
    pub name: String,
}

impl ProjectsConfig {
    pub fn load(paths: &AppPaths) -> Result<Self> {
        Self::load_from(&paths.projects_file())
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        let mut config: Self = match std::fs::read(path) {
            Ok(bytes) if bytes.is_empty() => Self::default(),
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("parse {}", path.display()))?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(err) => return Err(err).with_context(|| format!("read {}", path.display())),
        };
        config.migrate();
        Ok(config)
    }

    /// Apply schema migrations to an in-memory config. Idempotent —
    /// rerunning is a no-op once every rule has converged. Mirrors
    /// C# `ProjectStore.Migrate`.
    ///
    /// **Rule 1 — primary worktree synthesis.** Every project with a
    /// non-empty `path` and *no* worktree marked `is_primary: true`
    /// gets a synthetic `Worktree { id: "primary", path,
    /// is_primary: true, branch: None }`. Without this, the sidebar
    /// can't render a row for the project's own checkout and the
    /// branch the user is currently on stays invisible.
    ///
    /// We key on the `is_primary` flag rather than "list is empty"
    /// because legacy `projects.json` files written by the Rust UI
    /// before this rule landed could have one or more *non-primary*
    /// rows added later but still no primary entry — hitting only
    /// the empty-list case would leave those projects in the broken
    /// state. The `WorktreeStatusPoller` fills in the branch on its
    /// first tick.
    ///
    /// **Rule 2 — named pool worktrees.** A pool of N from 0.9.1
    /// names no worktrees: it gets the project's numbered pool
    /// worktrees in their order (ADR-0038), and goes when it made none.
    pub fn migrate(&mut self) {
        for p in &mut self.projects {
            if p.path.is_empty() {
                continue;
            }
            let has_primary = p.worktrees.iter().any(|wt| wt.is_primary);
            if !has_primary {
                p.worktrees.insert(
                    0,
                    Worktree {
                        id: "primary".to_owned(),
                        path: p.path.clone(),
                        branch: None,
                        is_primary: true,
                        dispatch: None,
                        pool: None,
                    },
                );
            }
            name_the_pool_worktrees(p);
        }
    }

    pub fn save(&self, paths: &AppPaths) -> Result<()> {
        paths.ensure_dirs()?;
        self.save_to(&paths.projects_file())
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create {}", parent.display()))?;
        }
        let mut json = serde_json::to_string_pretty(self)
            .context("serialise projects.json")?;
        json.push('\n');
        crate::atomic_write::write_atomic(path, json.as_bytes())
            .with_context(|| format!("write {}", path.display()))?;
        Ok(())
    }

    /// Reload-then-mutate in one step: read `projects.json` fresh,
    /// apply `edit` to that copy, and save it when `edit` returns
    /// `Ok(true)`. AppShell and the sidebar each hold their own copy
    /// of the config and neither mirrors every write of the other, so
    /// saving an edit of one's own copy can drop a change the other
    /// made meanwhile (#391).
    ///
    /// Returns the fresh config — edited or not, it is newer than the
    /// caller's copy, so the caller should adopt it — and whether it
    /// was saved. When the read, `edit` or the save fails, nothing is
    /// written and the error comes back; the caller keeps its copy.
    pub fn reload_and_edit(
        paths: &AppPaths,
        edit: impl FnOnce(&mut Self) -> Result<bool>,
    ) -> Result<(Self, bool)> {
        paths.ensure_dirs()?;
        Self::reload_and_edit_at(&paths.projects_file(), edit)
    }

    /// [`Self::reload_and_edit`] against an explicit file.
    pub fn reload_and_edit_at(
        path: &Path,
        edit: impl FnOnce(&mut Self) -> Result<bool>,
    ) -> Result<(Self, bool)> {
        let mut config = Self::load_from(path)?;
        let changed = edit(&mut config)?;
        if changed {
            config.save_to(path)?;
        }
        Ok((config, changed))
    }

    /// Look up a project by its stable id. `None` if unknown.
    pub fn project(&self, id: &str) -> Option<&Project> {
        self.projects.iter().find(|p| p.id == id)
    }

    /// Every non-empty path a project tracks, as its root or as one of
    /// its worktrees. These are the paths a discovery scan probes
    /// ([`PathOnDisk::probe`]) before calling [`Self::sync_worktrees`].
    pub fn stored_paths(&self) -> HashSet<String> {
        self.projects
            .iter()
            .flat_map(|p| {
                std::iter::once(p.path.clone())
                    .chain(p.worktrees.iter().map(|wt| wt.path.clone()))
            })
            .filter(|path| !path.is_empty())
            .collect()
    }

    /// Bring project `project_id`'s worktree rows in line with
    /// `listed` (one `git worktree list` run against it), so worktrees
    /// created or removed outside CodeScope (a terminal, an agent,
    /// another tool) show up or go away without re-adding the
    /// project. The sidebar's discovery poll feeds this every few
    /// seconds and once at startup. `on_disk` is what that scan found
    /// at each stored path; a path it doesn't cover counts as present
    /// under its stored spelling.
    ///
    /// **Adds** a row for each listed worktree that isn't the primary,
    /// isn't prunable (folder gone), and isn't tracked by *any*
    /// project yet, as a root or as a worktree. Paths compare both
    /// normalised and by resolved real path, because git lists paths
    /// with symlinks resolved. A worktree the user added as a project
    /// of its own therefore doesn't also appear under its parent repo.
    ///
    /// **Drops** a non-primary row only when git no longer lists it at
    /// all (not even as prunable) *and* the scan confirmed its folder
    /// is gone: what `git worktree remove` or a prune outside the app
    /// leaves behind. Such a row can't open, and the in-app delete
    /// can't clear it either (git rejects a path it doesn't know). The
    /// edit matches that delete: the row goes, its sessions stay. A
    /// dispatch on it is parked with its branch, so its item goes on.
    ///
    /// Unknown ids and remote-shell projects are left alone.
    pub fn sync_worktrees(
        &mut self,
        project_id: &str,
        listed: &[WorktreeInfo],
        on_disk: &HashMap<String, PathOnDisk>,
    ) -> WorktreeSync {
        let mut tracked: HashSet<String> = self
            .stored_paths()
            .iter()
            .flat_map(|path| path_keys(path, on_disk.get(path)))
            .collect();
        let Some(project) = self.projects.iter_mut().find(|p| p.id == project_id) else {
            return WorktreeSync::default();
        };
        if project.is_remote_shell() {
            return WorktreeSync::default();
        }
        let (kept, gone): (Vec<Worktree>, Vec<Worktree>) =
            std::mem::take(&mut project.worktrees).into_iter().partition(|wt| {
                let disk = on_disk.get(&wt.path);
                wt.is_primary
                    || !disk.is_some_and(|d| d.missing)
                    || worktree_is_listed(listed, &wt.path, disk)
            });
        project.worktrees = kept;
        let dropped = gone.len();
        for row in gone {
            if let (Some(dispatch), Some(branch)) = (row.dispatch, row.branch) {
                project.parked.retain(|parked| {
                    parked.dispatch.board_url != dispatch.board_url
                        || parked.dispatch.item_id != dispatch.item_id
                });
                project.parked.push(ParkedDispatch {
                    branch,
                    worktree: Some(row.path),
                    dispatch,
                });
            }
        }
        let added = project.adopt_worktrees(listed, &mut tracked);
        WorktreeSync { added, dropped }
    }

    /// Return the index of the first project whose path normalises to
    /// the same value as `path`. Used by the "Add project" dialog to
    /// reject duplicates before mutating state. The match is path-
    /// normalised (trailing separators stripped, Windows backslashes
    /// folded to `/`, case-insensitive) so the same folder reached
    /// via different spellings is treated as already added. Mirrors
    /// the C# `SessionStore.AddProjectAsync` duplicate check, which
    /// runs against `Path.GetFullPath` of both sides.
    pub fn find_project_index_by_path(&self, path: &str) -> Option<usize> {
        let needle = normalise_project_path(path);
        if needle.is_empty() {
            return None;
        }
        self.projects
            .iter()
            .position(|p| normalise_project_path(&p.path) == needle)
    }
}

impl ProjectsConfig {
    /// Name of the project that owns `path`: the project's own folder or
    /// any of its worktrees, matched path-normalised like
    /// [`Self::find_project_index_by_path`]. `None` for an unknown path
    /// (a stray shell tab) and for an empty one.
    pub fn project_name_for_path(&self, path: &str) -> Option<&str> {
        let needle = normalise_project_path(path);
        if needle.is_empty() {
            return None;
        }
        self.projects
            .iter()
            .find(|p| {
                normalise_project_path(&p.path) == needle
                    || p.worktrees.iter().any(|w| normalise_project_path(&w.path) == needle)
            })
            .map(|p| p.name.as_str())
    }
}

fn name_the_pool_worktrees(project: &mut Project) {
    let Some(pool) = project.dispatch.pool.as_mut() else {
        return;
    };
    if !pool.worktrees.is_empty() {
        return;
    }
    let mut numbered: Vec<&Worktree> =
        project.worktrees.iter().filter(|wt| wt.pool.is_some() && !wt.is_primary).collect();
    numbered.sort_by_key(|wt| wt.pool);
    pool.worktrees = numbered.into_iter().map(|wt| wt.path.clone()).collect();
    if pool.worktrees.is_empty() {
        project.dispatch.pool = None;
    }
}

/// Rows one [`ProjectsConfig::sync_worktrees`] call added and dropped.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorktreeSync {
    pub added: usize,
    pub dropped: usize,
}

impl WorktreeSync {
    pub fn changed(&self) -> bool {
        self.added > 0 || self.dropped > 0
    }
}

/// What the discovery scan found at one stored worktree path.
/// Gathered off the UI thread by [`PathOnDisk::probe`] so that
/// [`ProjectsConfig::sync_worktrees`] itself does no I/O.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PathOnDisk {
    /// The path with symlinks, junctions and `subst` drives resolved,
    /// which is how `git worktree list` spells it. For a folder that
    /// is gone, this is its nearest existing ancestor resolved, with
    /// the rest appended. That way a checkout deleted from under a
    /// symlinked parent still matches the prunable entry git keeps for
    /// it. `None` when not even an ancestor resolves.
    pub real: Option<String>,
    /// `true` only when the folder is confirmed gone. A path the probe
    /// couldn't check (permissions, I/O error) counts as present, so a
    /// row is never dropped on a guess.
    pub missing: bool,
}

impl PathOnDisk {
    pub fn probe(path: &str) -> Self {
        let path = Path::new(path);
        Self {
            real: resolve_real(path).map(|real| strip_verbatim_prefix(&real.to_string_lossy())),
            missing: matches!(path.try_exists(), Ok(false)),
        }
    }
}

/// `path` with links resolved, like `realpath -m`: when `path` itself
/// doesn't resolve, resolve its nearest ancestor that does and append
/// the remaining components unchanged.
fn resolve_real(path: &Path) -> Option<std::path::PathBuf> {
    let mut rest = Vec::new();
    let mut cursor = path;
    loop {
        if let Ok(real) = std::fs::canonicalize(cursor) {
            return Some(rest.iter().rev().fold(real, |acc, name| acc.join(name)));
        }
        rest.push(cursor.file_name()?);
        cursor = cursor.parent()?;
    }
}

/// Whether `listed` (one `git worktree list`) names the worktree
/// stored at `path`, prunable entries included. Compares normalised
/// paths and, when `on_disk` resolved one, the real path, since git
/// lists paths with symlinks resolved. Shared by
/// [`ProjectsConfig::sync_worktrees`] and the in-app delete, which
/// uses it to tell "git refused" from "git has already forgotten it".
pub fn worktree_is_listed(
    listed: &[WorktreeInfo],
    path: &str,
    on_disk: Option<&PathOnDisk>,
) -> bool {
    let keys: Vec<String> = path_keys(path, on_disk).collect();
    listed
        .iter()
        .any(|info| keys.contains(&normalise_project_path(&info.path)))
}

/// Every normalised spelling a stored path answers to: as stored, and
/// as resolved on disk when the scan could resolve it.
fn path_keys(path: &str, on_disk: Option<&PathOnDisk>) -> impl Iterator<Item = String> {
    let real = on_disk.and_then(|d| d.real.as_deref());
    std::iter::once(normalise_project_path(path)).chain(real.map(normalise_project_path))
}

/// `std::fs::canonicalize` returns verbatim paths on Windows
/// (`\\?\C:\src`, `\\?\UNC\host\share`) where git prints the plain
/// form. Strip the prefix so the two compare equal; other paths pass
/// through unchanged.
fn strip_verbatim_prefix(path: &str) -> String {
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(local) = path.strip_prefix(r"\\?\") {
        local.to_string()
    } else {
        path.to_string()
    }
}

/// Normalise a project path for duplicate-detection. Trims trailing
/// path separators, folds backslashes to forward slashes, and lower-
/// cases on Windows (Win32 paths are case-insensitive). Pure helper —
/// extracted so the dialog and the tests can call it directly.
pub fn normalise_project_path(path: &str) -> String {
    let trimmed = path.trim().trim_end_matches(['\\', '/']);
    let unified: String = trimmed.chars().map(|c| if c == '\\' { '/' } else { c }).collect();
    if cfg!(windows) {
        unified.to_lowercase()
    } else {
        unified
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::no_window_command;

    #[test]
    fn a_project_keeps_its_dispatch_settings_and_writes_none_it_doesn_t_have() {
        let project = Project::new("/src/repo".into());
        let json = serde_json::to_value(&project).unwrap();
        assert!(json.get("dispatch").is_none(), "{json}");
        let mut set = project.clone();
        set.dispatch.setup_command = Some("npm ci".into());
        let json = serde_json::to_string(&set).unwrap();
        let back: Project = serde_json::from_str(&json).unwrap();
        assert_eq!(back.dispatch.setup_command.as_deref(), Some("npm ci"));
    }

    #[test]
    fn dispatch_settings_this_build_can_t_read_leave_the_rest_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projects.json");
        let project = |id: &str, dispatch: &str| {
            format!(r#"{{"id":"{id}","name":"{id}","path":"/{id}","dispatch":{dispatch}}}"#)
        };
        let projects = [
            project(
                "fields",
                r#"{"setupCommand":["npm ci"],"skills":{"research":5,"implement":"build-it"}}"#,
            ),
            project("skills", r#"{"skills":"dig","setupCommand":"npm ci"}"#),
            project("null", "null"),
            project("list", r#"["npm ci"]"#),
        ];
        let file = format!(r#"{{"version":1,"projects":[{}]}}"#, projects.join(","));
        std::fs::write(&path, file).unwrap();
        let loaded = ProjectsConfig::load_from(&path).unwrap();
        let dispatch_of = |id: &str| loaded.project(id).unwrap().dispatch.clone();
        let fields = dispatch_of("fields");
        assert_eq!(fields.setup_command, None);
        assert_eq!(fields.skills.research, None);
        assert_eq!(fields.skills.implement.as_deref(), Some("build-it"));
        let skills = dispatch_of("skills");
        assert!(skills.skills.is_empty());
        assert_eq!(skills.setup_command.as_deref(), Some("npm ci"));
        assert!(dispatch_of("null").is_empty());
        assert!(dispatch_of("list").is_empty());
    }

    /// Skip-aware test helper — initialises a real git repo under a
    /// tempdir and runs an empty seed commit so HEAD is real. Returns
    /// `None` when `git` isn't on PATH so a CI image without git in
    /// scope still goes green (same convention as `core::git::tests`).
    fn init_repo_with_commit() -> Option<(tempfile::TempDir, std::path::PathBuf)> {
        if no_window_command("git").arg("--version").output().is_err() {
            eprintln!("skipping: `git` not on PATH");
            return None;
        }
        let dir = tempfile::tempdir().ok()?;
        let repo = dir.path().join("repo");
        // Pre-create the default worktree root so `git worktree add`
        // doesn't have to (it errors on a missing parent dir).
        let worktrees_root = dir.path().join("repo.worktrees");
        std::fs::create_dir_all(&repo).ok()?;
        std::fs::create_dir_all(&worktrees_root).ok()?;
        for args in [
            &["-c", "init.defaultBranch=main", "init", "-q"][..],
            &["config", "user.email", "test@example.invalid"][..],
            &["config", "user.name", "Test"][..],
            &["commit", "--allow-empty", "-m", "init", "-q"][..],
        ] {
            let out = no_window_command("git")
                .args(args)
                .current_dir(&repo)
                .output()
                .ok()?;
            if !out.status.success() {
                return None;
            }
        }
        Some((dir, repo))
    }



    /// A `git worktree list` row, for the pure `sync_worktrees` tests.
    fn listed(path: &str, branch: Option<&str>) -> WorktreeInfo {
        WorktreeInfo {
            path: path.into(),
            head: "abc1234".into(),
            branch: branch.map(Into::into),
            is_primary: false,
            locked: false,
            prunable: false,
        }
    }

    fn primary_listed(path: &str) -> WorktreeInfo {
        WorktreeInfo { is_primary: true, ..listed(path, Some("main")) }
    }

    fn config_of(projects: Vec<Project>) -> ProjectsConfig {
        ProjectsConfig { version: CURRENT_VERSION, agents: Vec::new(), projects, project_groups: Vec::new() }
    }

    fn row(id: &str, path: &str) -> Worktree {
        Worktree {
            id: id.into(),
            path: path.into(),
            branch: None,
            is_primary: false,
            dispatch: None,
            pool: None,
        }
    }

    fn gone() -> PathOnDisk {
        PathOnDisk { real: None, missing: true }
    }

    fn no_disk_facts() -> HashMap<String, PathOnDisk> {
        HashMap::new()
    }

    #[test]
    fn sync_worktrees_adds_untracked_rows_to_the_named_project() {
        let mut cfg = config_of(vec![Project::new("/src/repo".into())]);
        let id = cfg.projects[0].id.clone();
        let found = [
            primary_listed("/src/repo"),
            listed("/src/repo.worktrees/feat-x", Some("feat/x")),
            listed("/elsewhere/spike", None),
        ];

        let sync = cfg.sync_worktrees(&id, &found, &no_disk_facts());
        assert_eq!(sync, WorktreeSync { added: 2, dropped: 0 });
        let wts = &cfg.projects[0].worktrees;
        assert_eq!(wts.len(), 3, "primary + two adopted");
        assert_eq!(wts[1].path, "/src/repo.worktrees/feat-x");
        assert_eq!(wts[1].branch.as_deref(), Some("feat/x"));
        assert!(!wts[1].is_primary);
        // Detached HEAD carries no branch; the git-status poll labels it.
        assert_eq!(wts[2].path, "/elsewhere/spike");
        assert_eq!(wts[2].branch, None);
        assert_ne!(wts[1].id, wts[2].id, "each row gets its own id");
        assert!(wts[1..].iter().all(|wt| wt.id != "primary"));

        // Idempotent: the same listing again changes nothing.
        let again = cfg.sync_worktrees(&id, &found, &no_disk_facts());
        assert!(!again.changed());
        assert_eq!(cfg.projects[0].worktrees.len(), 3);
    }

    #[test]
    fn sync_worktrees_matches_tracked_paths_across_spellings() {
        // The New-worktree dialog stores the typed (backslash) path;
        // git lists the same folder with forward slashes and, here, a
        // trailing separator. Same folder, so no second row.
        let mut project = Project::new("C:\\src\\repo".into());
        project.worktrees.push(row("wt-1", "C:\\src\\repo.worktrees\\feat-x"));
        let mut cfg = config_of(vec![project]);
        let id = cfg.projects[0].id.clone();
        let found = [
            primary_listed("C:/src/repo"),
            listed("C:/src/repo.worktrees/feat-x/", Some("feat/x")),
        ];

        assert!(!cfg.sync_worktrees(&id, &found, &no_disk_facts()).changed());
        assert_eq!(cfg.projects[0].worktrees.len(), 2);
    }

    #[test]
    fn sync_worktrees_matches_a_symlinked_row_by_its_real_path() {
        // The row was created through a symlinked folder; git resolves
        // symlinks and lists the real path. The scan's resolved path
        // ties the two together, so no duplicate row.
        let mut project = Project::new("/link/repo".into());
        project.worktrees.push(row("wt-1", "/link/repo.worktrees/x"));
        let mut cfg = config_of(vec![project]);
        let id = cfg.projects[0].id.clone();
        let on_disk = HashMap::from([
            ("/link/repo".to_string(), PathOnDisk {
                real: Some("/real/repo".into()),
                missing: false,
            }),
            ("/link/repo.worktrees/x".to_string(), PathOnDisk {
                real: Some("/real/repo.worktrees/x".into()),
                missing: false,
            }),
        ]);
        let found = [primary_listed("/real/repo"), listed("/real/repo.worktrees/x", Some("x"))];

        assert!(!cfg.sync_worktrees(&id, &found, &on_disk).changed());
        assert_eq!(cfg.projects[0].worktrees.len(), 2);
    }

    #[test]
    fn sync_worktrees_does_not_adopt_a_project_that_is_itself_a_worktree() {
        // The project is one of the repo's linked worktrees, added
        // through a symlinked path. Git lists it under its real path
        // as a non-primary entry; it must not come back as a second
        // row of its own project.
        let mut cfg = config_of(vec![Project::new("/link/repo.worktrees/feat".into())]);
        let id = cfg.projects[0].id.clone();
        let on_disk = HashMap::from([(
            "/link/repo.worktrees/feat".to_string(),
            PathOnDisk { real: Some("/real/repo.worktrees/feat".into()), missing: false },
        )]);
        let found = [
            primary_listed("/real/repo"),
            listed("/real/repo.worktrees/feat", Some("feat")),
            listed("/real/repo.worktrees/other", Some("other")),
        ];

        assert_eq!(cfg.sync_worktrees(&id, &found, &on_disk).added, 1);
        let paths: Vec<&str> =
            cfg.projects[0].worktrees.iter().map(|wt| wt.path.as_str()).collect();
        assert_eq!(paths, ["/link/repo.worktrees/feat", "/real/repo.worktrees/other"]);
    }

    #[test]
    fn stored_paths_lists_every_root_and_worktree_once() {
        let mut repo = Project::new("/src/repo".into());
        repo.worktrees.push(row("wt-1", "/src/repo.worktrees/a"));
        let shell = Project::new_remote_shell("box".into(), "ssh box".into(), None);
        let cfg = config_of(vec![repo, shell]);
        let mut paths: Vec<String> = cfg.stored_paths().into_iter().collect();
        paths.sort();
        assert_eq!(paths, ["/src/repo", "/src/repo.worktrees/a"]);
    }

    #[test]
    fn sync_worktrees_skips_prunable_and_repeated_entries() {
        let mut cfg = config_of(vec![Project::new("/src/repo".into())]);
        let id = cfg.projects[0].id.clone();
        let found = [
            primary_listed("/src/repo"),
            // Folder deleted by hand, never `git worktree prune`d:
            // adopting it would add a row that can't open.
            WorktreeInfo { prunable: true, ..listed("/src/repo.worktrees/gone", Some("gone")) },
            listed("/src/repo.worktrees/twice", Some("twice")),
            listed("/src/repo.worktrees/twice/", Some("twice")),
        ];

        assert_eq!(cfg.sync_worktrees(&id, &found, &no_disk_facts()).added, 1);
        let paths: Vec<&str> =
            cfg.projects[0].worktrees.iter().map(|wt| wt.path.as_str()).collect();
        assert_eq!(paths, ["/src/repo", "/src/repo.worktrees/twice"]);
    }

    #[test]
    fn sync_worktrees_leaves_paths_another_project_tracks() {
        // The user added one of the repo's worktrees as a project of
        // its own, and another project already tracks a second one.
        // Neither may reappear under the repo project.
        let repo = Project::new("/src/repo".into());
        let own = Project::new("/src/repo.worktrees/own".into());
        let mut other = Project::new("/src/other".into());
        other.worktrees.push(row("wt-o", "/src/repo.worktrees/claimed"));
        let mut cfg = config_of(vec![repo, own, other]);
        let id = cfg.projects[0].id.clone();
        let found = [
            primary_listed("/src/repo"),
            listed("/src/repo.worktrees/own", Some("own")),
            listed("/src/repo.worktrees/claimed", Some("claimed")),
            listed("/src/repo.worktrees/new", Some("new")),
        ];

        assert_eq!(cfg.sync_worktrees(&id, &found, &no_disk_facts()).added, 1);
        let wts = &cfg.projects[0].worktrees;
        assert_eq!(wts.len(), 2);
        assert_eq!(wts[1].path, "/src/repo.worktrees/new");
    }

    #[test]
    fn sync_worktrees_drops_only_rows_git_forgot_whose_folder_is_gone() {
        let mut project = Project::new("/src/repo".into());
        for (id, path) in [
            ("removed", "/src/repo.worktrees/removed"),
            ("unlisted-but-present", "/src/repo.worktrees/present"),
            ("prunable", "/src/repo.worktrees/prunable"),
            ("unprobed", "/src/repo.worktrees/unprobed"),
        ] {
            project.worktrees.push(row(id, path));
        }
        let mut cfg = config_of(vec![project]);
        let id = cfg.projects[0].id.clone();
        let found = [
            primary_listed("/src/repo"),
            WorktreeInfo { prunable: true, ..listed("/src/repo.worktrees/prunable", None) },
        ];
        let on_disk = HashMap::from([
            // Primary gone and unlisted by spelling: still never dropped.
            ("/src/repo".to_string(), gone()),
            // `git worktree remove` ran outside the app.
            ("/src/repo.worktrees/removed".to_string(), gone()),
            // Git doesn't know it, but the folder is still there.
            ("/src/repo.worktrees/present".to_string(), PathOnDisk::default()),
            // Folder gone, git still lists it (unplugged drive?).
            ("/src/repo.worktrees/prunable".to_string(), gone()),
            // "unprobed": created after the scan, no facts → present.
        ]);

        let sync = cfg.sync_worktrees(&id, &found, &on_disk);
        assert_eq!(sync, WorktreeSync { added: 0, dropped: 1 });
        let ids: Vec<&str> = cfg.projects[0].worktrees.iter().map(|wt| wt.id.as_str()).collect();
        assert_eq!(ids, ["primary", "unlisted-but-present", "prunable", "unprobed"]);
    }

    fn dispatch_of(item_id: &str) -> WorktreeDispatch {
        serde_json::from_value(serde_json::json!({
            "boardUrl": "https://github.com/users/maui1911/projects/3",
            "itemId": item_id,
            "contentId": "I_589",
            "repository": "maui1911/CodeScope",
            "number": 589,
            "title": "Named worktrees",
            "url": "https://github.com/maui1911/CodeScope/issues/589",
            "round": "research",
            "triggerAt": "2026-11-30T09:00:00Z",
        }))
        .unwrap()
    }

    #[test]
    fn sync_worktrees_parks_the_dispatch_of_a_row_it_drops() {
        let mut project = Project::new("/src/repo".into());
        project.worktrees.push(Worktree {
            branch: Some("589-named".into()),
            dispatch: Some(dispatch_of("PVTI_1")),
            pool: Some(1),
            ..row("tool-a", "/src/tool-a")
        });
        project.worktrees.push(Worktree {
            dispatch: Some(dispatch_of("PVTI_2")),
            ..row("no-branch", "/src/no-branch")
        });
        let mut cfg = config_of(vec![project]);
        let id = cfg.projects[0].id.clone();
        let on_disk = HashMap::from([
            ("/src/tool-a".to_string(), gone()),
            ("/src/no-branch".to_string(), gone()),
        ]);

        let sync = cfg.sync_worktrees(&id, &[primary_listed("/src/repo")], &on_disk);
        assert_eq!(sync, WorktreeSync { added: 0, dropped: 2 });
        let project = &cfg.projects[0];
        assert_eq!(project.worktrees.len(), 1);
        assert_eq!(project.parked.len(), 1, "a row without a branch has nothing to check out");
        let parked = &project.parked[0];
        assert_eq!(parked.branch, "589-named");
        assert_eq!(parked.worktree.as_deref(), Some("/src/tool-a"));
        assert_eq!(parked.dispatch.item_id, "PVTI_1");
    }

    #[test]
    fn sync_worktrees_ignores_unknown_ids_and_remote_shells() {
        let mut cfg = config_of(vec![Project::new_remote_shell(
            "dev box".into(),
            "ssh dev".into(),
            None,
        )]);
        let id = cfg.projects[0].id.clone();
        let found = [listed("/src/repo.worktrees/feat-x", Some("feat/x"))];

        assert!(!cfg.sync_worktrees("no-such-project", &found, &no_disk_facts()).changed());
        assert!(!cfg.sync_worktrees(&id, &found, &no_disk_facts()).changed());
        assert!(cfg.projects[0].worktrees.is_empty());
    }

    #[test]
    fn worktree_is_listed_includes_prunable_and_real_paths() {
        let found = [
            primary_listed("/real/repo"),
            WorktreeInfo { prunable: true, ..listed("/real/repo.worktrees/gone", None) },
        ];
        assert!(worktree_is_listed(&found, "/real/repo.worktrees/gone/", None));
        assert!(!worktree_is_listed(&found, "/link/repo.worktrees/gone", None));
        let resolved =
            PathOnDisk { real: Some("/real/repo.worktrees/gone".into()), missing: false };
        assert!(worktree_is_listed(&found, "/link/repo.worktrees/gone", Some(&resolved)));
        assert!(!worktree_is_listed(&found, "/real/repo.worktrees/other", None));
    }

    #[test]
    fn strip_verbatim_prefix_yields_the_path_git_prints() {
        assert_eq!(strip_verbatim_prefix(r"\\?\C:\src\repo"), r"C:\src\repo");
        assert_eq!(strip_verbatim_prefix(r"\\?\UNC\host\share\repo"), r"\\host\share\repo");
        assert_eq!(strip_verbatim_prefix("/home/me/repo"), "/home/me/repo");
        assert_eq!(strip_verbatim_prefix(r"C:\src\repo"), r"C:\src\repo");
    }

    #[test]
    fn path_on_disk_probe_resolves_and_detects_missing() {
        let dir = tempfile::tempdir().unwrap();
        let here = dir.path().to_string_lossy().to_string();
        let probe = PathOnDisk::probe(&here);
        assert!(!probe.missing);
        let real = probe.real.expect("an existing folder resolves");
        assert_eq!(
            normalise_project_path(&real),
            normalise_project_path(&strip_verbatim_prefix(
                &std::fs::canonicalize(dir.path()).unwrap().to_string_lossy()
            ))
        );

        // A missing folder still resolves through its parent.
        let absent = dir.path().join("absent").to_string_lossy().to_string();
        let expected = std::path::Path::new(&real).join("absent");
        assert_eq!(
            PathOnDisk::probe(&absent),
            PathOnDisk { real: Some(expected.to_string_lossy().into()), missing: true }
        );
    }

    /// Probe every stored path the way the sidebar's scan does.
    fn probe_all(cfg: &ProjectsConfig) -> HashMap<String, PathOnDisk> {
        cfg.projects
            .iter()
            .flat_map(|p| {
                std::iter::once(p.path.clone()).chain(p.worktrees.iter().map(|wt| wt.path.clone()))
            })
            .map(|path| {
                let disk = PathOnDisk::probe(&path);
                (path, disk)
            })
            .collect()
    }

    #[test]
    fn sync_worktrees_follows_worktrees_made_and_removed_outside_the_app() {
        // End to end against real git: the project exists first, then
        // worktrees are created and removed outside CodeScope.
        let Some((_guard, repo)) = init_repo_with_commit() else {
            return;
        };
        let mut cfg = config_of(vec![Project::new(repo.to_string_lossy().to_string())]);
        let id = cfg.projects[0].id.clone();
        let list = || crate::git::list_worktrees(&repo).expect("git worktree list");
        let sync = |cfg: &mut ProjectsConfig| {
            let on_disk = probe_all(cfg);
            cfg.sync_worktrees(&id, &list(), &on_disk)
        };
        assert!(!sync(&mut cfg).changed(), "nothing to adopt yet");

        let root = repo.parent().unwrap().join("repo.worktrees");
        crate::git::add_worktree(&repo, &root.join("outside"), "outside", None)
            .expect("git worktree add succeeds");
        assert_eq!(sync(&mut cfg), WorktreeSync { added: 1, dropped: 0 });
        let adopted = &cfg.projects[0].worktrees[1];
        assert!(adopted.path.ends_with("outside"), "path: {}", adopted.path);
        assert_eq!(adopted.branch.as_deref(), Some("outside"));

        // Folder deleted by hand without a prune: git calls it
        // prunable, so it is neither adopted nor, once adopted, dropped.
        crate::git::add_worktree(&repo, &root.join("by-hand"), "by-hand", None)
            .expect("git worktree add succeeds");
        std::fs::remove_dir_all(root.join("by-hand")).expect("delete worktree folder");
        assert!(list().iter().any(|wt| wt.prunable), "git lists it as prunable");
        assert!(!sync(&mut cfg).changed(), "prunable worktree stays out");

        crate::git::remove_worktree(&repo, &root.join("outside"), false)
            .expect("git worktree remove succeeds");
        assert_eq!(sync(&mut cfg), WorktreeSync { added: 0, dropped: 1 });
        assert_eq!(cfg.projects[0].worktrees.len(), 1, "back to the primary row");
    }

    #[test]
    fn worktree_is_listed_tells_a_forgotten_worktree_from_a_refused_one() {
        // What the in-app delete leans on when `git worktree remove`
        // fails: a dirty worktree is refused but still listed (the
        // force retry applies), one removed outside the app is gone
        // from the list (only the row is left to drop).
        let Some((_guard, repo)) = init_repo_with_commit() else {
            return;
        };
        let root = repo.parent().unwrap().join("repo.worktrees");
        let listed_now = |path: &std::path::Path| {
            let listed = crate::git::list_worktrees(&repo).expect("git worktree list");
            let path = path.to_string_lossy();
            worktree_is_listed(&listed, &path, Some(&PathOnDisk::probe(&path)))
        };

        let dirty = root.join("dirty");
        crate::git::add_worktree(&repo, &dirty, "dirty", None).expect("git worktree add");
        std::fs::write(dirty.join("scratch.txt"), "wip").expect("write untracked file");
        assert!(crate::git::remove_worktree(&repo, &dirty, false).is_err(), "dirty is refused");
        assert!(listed_now(&dirty), "refused worktree is still listed");

        let outside = root.join("outside");
        crate::git::add_worktree(&repo, &outside, "outside", None).expect("git worktree add");
        crate::git::remove_worktree(&repo, &outside, false).expect("removed outside the app");
        assert!(crate::git::remove_worktree(&repo, &outside, true).is_err(), "even --force");
        assert!(!listed_now(&outside), "git has forgotten it");
    }

    #[cfg(unix)]
    #[test]
    fn probe_resolves_a_missing_folder_through_its_existing_parent() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let gone = link.join("repo.worktrees").join("x");
        let probe = PathOnDisk::probe(&gone.to_string_lossy());
        assert!(probe.missing);
        let expected = std::fs::canonicalize(&real).unwrap().join("repo.worktrees").join("x");
        assert_eq!(probe.real.as_deref(), Some(expected.to_string_lossy().as_ref()));
    }

    #[cfg(unix)]
    #[test]
    fn sync_worktrees_keeps_a_symlinked_worktree_deleted_by_hand() {
        // Stored through a symlinked parent, folder then deleted by
        // hand without a prune. Git still lists it (prunable) under
        // its real path; that must count as listed, so the row stays
        // and the in-app delete doesn't take it for forgotten.
        let Some((guard, repo)) = init_repo_with_commit() else {
            return;
        };
        let link = guard.path().join("link");
        std::os::unix::fs::symlink(guard.path(), &link).expect("symlink");
        let linked_repo = link.join("repo");
        let linked_wt = link.join("repo.worktrees").join("by-hand");
        crate::git::add_worktree(&linked_repo, &linked_wt, "by-hand", None)
            .expect("git worktree add succeeds");
        let stored = linked_wt.to_string_lossy().to_string();
        let mut project = Project::new(linked_repo.to_string_lossy().to_string());
        project.worktrees.push(row("dialog", &stored));
        let mut cfg = config_of(vec![project]);
        let id = cfg.projects[0].id.clone();

        std::fs::remove_dir_all(&linked_wt).expect("delete worktree folder");
        let found = crate::git::list_worktrees(&repo).expect("git worktree list");
        assert!(found.iter().any(|wt| wt.prunable), "git lists it as prunable");

        let on_disk = probe_all(&cfg);
        assert!(on_disk[&stored].missing);
        assert!(worktree_is_listed(&found, &stored, on_disk.get(&stored)));
        assert!(!cfg.sync_worktrees(&id, &found, &on_disk).changed());
        assert_eq!(cfg.projects[0].worktrees.len(), 2, "row stays");
    }

    #[cfg(unix)]
    #[test]
    fn sync_worktrees_does_not_duplicate_a_worktree_made_through_a_symlink() {
        let Some((guard, repo)) = init_repo_with_commit() else {
            return;
        };
        // Reach the repo through a symlinked parent, the way the
        // project and the New-worktree dialog would store it.
        let link = guard.path().join("link");
        std::os::unix::fs::symlink(guard.path(), &link).expect("symlink");
        let linked_repo = link.join("repo");
        let linked_wt = link.join("repo.worktrees").join("via-link");
        crate::git::add_worktree(&linked_repo, &linked_wt, "via-link", None)
            .expect("git worktree add succeeds");
        let mut project = Project::new(linked_repo.to_string_lossy().to_string());
        project.worktrees.push(row("dialog", &linked_wt.to_string_lossy()));
        let mut cfg = config_of(vec![project]);
        let id = cfg.projects[0].id.clone();
        let found = crate::git::list_worktrees(&repo).expect("git worktree list");
        assert!(
            !found.iter().any(|wt| wt.path.contains("/link/")),
            "git lists symlink-free paths: {found:?}"
        );

        let on_disk = probe_all(&cfg);
        assert!(!cfg.sync_worktrees(&id, &found, &on_disk).changed());
        assert_eq!(cfg.projects[0].worktrees.len(), 2);
    }

    #[test]
    fn missing_file_yields_empty_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nope.json");
        let cfg = ProjectsConfig::load_from(&path).unwrap();
        assert_eq!(cfg.version, CURRENT_VERSION);
        assert!(cfg.projects.is_empty());
    }

    #[test]
    fn round_trip_preserves_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projects.json");
        let cfg = ProjectsConfig {
            version: CURRENT_VERSION,
            agents: Vec::new(),
            projects: vec![Project {
                id: "p1".into(),
                name: "Repo".into(),
                path: "C:\\repos\\repo".into(),
                default_branch: "main".into(),
                worktree_root: Some("C:\\repos\\repo.worktrees".into()),
                kind: ProjectKind::Local,
                command: None,
                remote_agent_id: None,
                default_agent_id: Some("claude-code".into()),
                sessions: vec![Session {
                    id: "s1".into(),
                    worktree_path: "C:\\repos\\repo".into(),
                    branch: Some("main".into()),
                    agent_id: Some("claude-code".into()),
                    display_name: None,
                    worktree_id: Some("w-primary".into()),
                    last_opened: None,
                    agent_session_id: None,
                    closed_at: None,
                    title: None,
                    item: None,
                }],
                worktrees: vec![Worktree {
                    id: "w-primary".into(),
                    path: "C:\\repos\\repo".into(),
                    branch: Some("main".into()),
                    is_primary: true,
                    dispatch: None,
                    pool: None,
                }],
                group_id: None,
                dispatch: DispatchSettings::default(),
                parked: Vec::new(),
                may_reach: Vec::new(),
            }],
            project_groups: Vec::new(),
        };
        cfg.save_to(&path).unwrap();
        let loaded = ProjectsConfig::load_from(&path).unwrap();
        assert_eq!(loaded.projects.len(), 1);
        let p = &loaded.projects[0];
        assert_eq!(p.id, "p1");
        assert_eq!(p.sessions.len(), 1);
        assert_eq!(p.worktrees.len(), 1);
        assert!(p.worktrees[0].is_primary);
    }

    #[test]
    fn project_groups_round_trip_and_older_files_load_without_them() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projects.json");
        let mut p = Project::new("/dev/acme".into());
        p.group_id = Some("g1".into());
        let cfg = ProjectsConfig {
            projects: vec![p],
            project_groups: vec![ProjectGroup { id: "g1".into(), name: "Code".into() }],
            ..ProjectsConfig::default()
        };
        cfg.save_to(&path).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("\"projectGroups\"") && raw.contains("\"groupId\""), "{raw}");
        let loaded = ProjectsConfig::load_from(&path).unwrap();
        assert_eq!(loaded.project_groups, cfg.project_groups);
        assert_eq!(loaded.projects[0].group_id.as_deref(), Some("g1"));

        // A file written before #374 has neither field.
        std::fs::write(&path, r#"{"version":1,"projects":[{"id":"p","name":"p","path":"/p"}]}"#)
            .unwrap();
        let old = ProjectsConfig::load_from(&path).unwrap();
        assert!(old.project_groups.is_empty());
        assert_eq!(old.projects[0].group_id, None);
    }

    #[test]
    fn a_dispatch_record_this_build_cant_read_leaves_the_rest_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projects.json");
        let dispatch = |round: &str| {
            format!(
                r#"{{"boardUrl":"https://github.com/users/o/projects/1","itemId":"PVTI_1",
                "contentId":"I_1","repository":"o/n","number":1,"title":"t",
                "url":"https://github.com/o/n/issues/1","round":"{round}",
                "triggerAt":"2026-11-25T10:00:00Z"}}"#
            )
        };
        let worktree = |id: &str, dispatch: &str| {
            format!(r#"{{"id":"{id}","path":"/p/{id}","branch":"{id}","dispatch":{dispatch}}}"#)
        };
        let worktrees = [
            worktree("known", &dispatch("implementation")),
            worktree("newer", &dispatch("repair")),
            worktree("partial", r#"{"boardUrl":"https://github.com/users/o/projects/1"}"#),
        ];
        std::fs::write(
            &path,
            format!(
                r#"{{"version":1,"projects":[{{"id":"p","name":"p","path":"/p",
                "worktrees":[{}]}}]}}"#,
                worktrees.join(",")
            ),
        )
        .unwrap();
        let loaded = ProjectsConfig::load_from(&path).unwrap();
        let dispatch_of = |id: &str| {
            let rows = &loaded.projects[0].worktrees;
            rows.iter().find(|w| w.id == id).unwrap().dispatch.clone()
        };
        assert!(dispatch_of("known").is_some());
        assert_eq!(dispatch_of("newer"), None);
        assert_eq!(dispatch_of("partial"), None);
    }

    /// The sidebar edits while AppShell has written since the sidebar
    /// last read the file (#391): the edit lands on what is on disk,
    /// so the other writer's change survives it.
    #[test]
    fn reload_and_edit_keeps_a_concurrent_writers_change() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projects.json");
        let mut seed = Project::new("/repo/alpha".into());
        seed.worktrees.push(Worktree {
            id: "w-feat".into(),
            path: "/repo/alpha-feat".into(),
            branch: Some("feat".into()),
            is_primary: false,
            dispatch: None,
            pool: None,
        });
        let pid = seed.id.clone();
        ProjectsConfig { projects: vec![seed], ..ProjectsConfig::default() }
            .save_to(&path)
            .unwrap();
        // Another writer saves a change the caller has not seen.
        let mut other = ProjectsConfig::load_from(&path).unwrap();
        rename_project(&mut other, &pid, "renamed").unwrap();
        other.save_to(&path).unwrap();

        let (fresh, saved) = ProjectsConfig::reload_and_edit_at(&path, |cfg| {
            let project = cfg.projects.iter_mut().find(|p| p.id == pid).unwrap();
            project.worktrees.retain(|wt| wt.id != "w-feat");
            Ok(true)
        })
        .unwrap();
        assert!(saved);
        let on_disk = ProjectsConfig::load_from(&path).unwrap();
        for cfg in [&fresh, &on_disk] {
            assert_eq!(cfg.projects[0].name, "renamed");
            assert!(cfg.projects[0].worktrees.iter().all(|wt| wt.id != "w-feat"));
        }
    }

    #[test]
    fn reload_and_edit_without_a_change_does_not_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projects.json");
        let body = r#"{"version":1,"projects":[{"id":"p","name":"p","path":"/p"}]}"#;
        std::fs::write(&path, body).unwrap();
        let (fresh, saved) = ProjectsConfig::reload_and_edit_at(&path, |_| Ok(false)).unwrap();
        assert!(!saved);
        assert_eq!(fresh.projects[0].id, "p");
        // Still the compact hand-written body, not a pretty re-save.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
    }

    #[test]
    fn reload_and_edit_writes_nothing_when_the_edit_or_the_read_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projects.json");
        let body = r#"{"version":1,"projects":[{"id":"p","name":"p","path":"/p"}]}"#;
        std::fs::write(&path, body).unwrap();
        let err = ProjectsConfig::reload_and_edit_at(&path, |cfg| {
            cfg.projects.clear();
            anyhow::bail!("rejected")
        })
        .unwrap_err();
        assert_eq!(err.to_string(), "rejected");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body);

        // A file that doesn't parse is never replaced by an edit of
        // an empty config.
        std::fs::write(&path, "{ invalid").unwrap();
        let mut ran = false;
        assert!(
            ProjectsConfig::reload_and_edit_at(&path, |_| {
                ran = true;
                Ok(true)
            })
            .is_err()
        );
        assert!(!ran);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ invalid");
    }

    #[test]
    fn new_project_uses_folder_leaf_as_name() {
        let p = Project::new("/home/me/codescope".into());
        assert_eq!(p.name, "codescope");
        assert_eq!(p.default_branch, "main");
        // UUIDv4 is 36 chars including the dashes.
        assert_eq!(p.id.len(), 36);
    }

    #[test]
    fn new_project_seeds_a_primary_worktree() {
        let p = Project::new("/home/me/codescope".into());
        assert_eq!(p.worktrees.len(), 1);
        let wt = &p.worktrees[0];
        assert_eq!(wt.id, "primary");
        assert_eq!(wt.path, "/home/me/codescope");
        assert!(wt.is_primary);
        assert!(wt.branch.is_none());
    }

    #[test]
    fn migrate_synthesises_primary_for_legacy_projects_without_worktrees() {
        // Old projects.json from before the seed-on-create rule:
        // a project entry with no `worktrees` field. The migration
        // should add a primary so the sidebar isn't blank for it.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projects.json");
        std::fs::write(
            &path,
            r#"{"version":1,"projects":[{"id":"p1","name":"Repo","path":"C:\\repos\\repo","defaultBranch":"main"}]}"#,
        )
        .unwrap();

        let cfg = ProjectsConfig::load_from(&path).unwrap();
        let p = &cfg.projects[0];
        assert_eq!(p.worktrees.len(), 1, "primary should be synthesised");
        assert!(p.worktrees[0].is_primary);
        assert_eq!(p.worktrees[0].path, "C:\\repos\\repo");
        assert_eq!(p.worktrees[0].id, "primary");
    }

    #[test]
    fn migrate_back_fills_primary_when_only_secondary_worktrees_exist() {
        // Legacy projects.json from a Rust UI that had no
        // primary-seeding rule but did support adding secondary
        // worktrees via "New worktree from branch…". The user could
        // end up with a project that has secondaries but no primary,
        // which the original empty-list-only migration would skip.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projects.json");
        std::fs::write(
            &path,
            r#"{
              "version": 1,
              "projects": [
                {
                  "id": "p1",
                  "name": "Repo",
                  "path": "C:\\repos\\repo",
                  "defaultBranch": "main",
                  "worktrees": [
                    { "id": "feat-x", "path": "C:\\repos\\repo.worktrees\\feat-x", "branch": "feat/x", "isPrimary": false }
                  ]
                }
              ]
            }"#,
        )
        .unwrap();

        let cfg = ProjectsConfig::load_from(&path).unwrap();
        let p = &cfg.projects[0];
        assert_eq!(p.worktrees.len(), 2, "primary back-filled in addition to existing secondary");
        assert!(p.worktrees[0].is_primary, "primary inserted at index 0");
        assert_eq!(p.worktrees[0].id, "primary");
        assert_eq!(p.worktrees[0].path, "C:\\repos\\repo");
        assert!(!p.worktrees[1].is_primary, "secondary preserved");
        assert_eq!(p.worktrees[1].id, "feat-x");
    }

    #[test]
    fn migrate_names_the_worktrees_of_a_pool_of_n() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projects.json");
        std::fs::write(
            &path,
            r#"{
              "version": 1,
              "projects": [
                {
                  "id": "pooled", "name": "Pooled", "path": "/r", "defaultBranch": "main",
                  "dispatch": { "pool": { "size": 3, "setupInputs": ["Cargo.lock"] } },
                  "worktrees": [
                    { "id": "two", "path": "/r.worktrees/pool-2", "pool": 2 },
                    { "id": "mine", "path": "/r.worktrees/mine" },
                    { "id": "one", "path": "/r.worktrees/pool-1", "pool": 1 }
                  ]
                },
                {
                  "id": "unmade", "name": "Unmade", "path": "/u", "defaultBranch": "main",
                  "dispatch": { "pool": { "size": 2 } }
                },
                {
                  "id": "named", "name": "Named", "path": "/n", "defaultBranch": "main",
                  "dispatch": { "pool": { "worktrees": ["/n-tool"] } },
                  "worktrees": [{ "id": "old", "path": "/n.worktrees/pool-1", "pool": 1 }]
                }
              ]
            }"#,
        )
        .unwrap();

        let cfg = ProjectsConfig::load_from(&path).unwrap();
        let pool = cfg.projects[0].dispatch.pool.as_ref().unwrap();
        assert_eq!(pool.worktrees, ["/r.worktrees/pool-1", "/r.worktrees/pool-2"]);
        assert_eq!(pool.setup_inputs, ["Cargo.lock"]);
        assert_eq!(cfg.projects[1].dispatch.pool, None, "a pool that made no worktree yet");
        let named = cfg.projects[2].dispatch.pool.as_ref().unwrap();
        assert_eq!(named.worktrees, ["/n-tool"], "a pool that names its worktrees stays");
    }

    #[test]
    fn migrate_is_idempotent_on_already_migrated_config() {
        // Project that already has a primary should *not* get a
        // second one. Migration is idempotent.
        let mut cfg = ProjectsConfig {
            version: CURRENT_VERSION,
            agents: Vec::new(),
            projects: vec![Project::new("/home/me/repo".into())],
            project_groups: Vec::new(),
        };
        let before_len = cfg.projects[0].worktrees.len();
        cfg.migrate();
        cfg.migrate();
        assert_eq!(cfg.projects[0].worktrees.len(), before_len);
    }

    #[test]
    fn migrate_skips_projects_with_empty_path() {
        // No path = no checkout to bind the primary to. Don't
        // synthesise a worktree pointing at "" — that would render
        // a broken row in the sidebar.
        let mut cfg = ProjectsConfig {
            version: CURRENT_VERSION,
            agents: Vec::new(),
            projects: vec![Project {
                id: "p1".into(),
                name: "Empty".into(),
                path: String::new(),
                default_branch: "main".into(),
                worktree_root: None,
                kind: ProjectKind::Local,
                command: None,
                remote_agent_id: None,
                default_agent_id: None,
                sessions: Vec::new(),
                worktrees: Vec::new(),
                group_id: None,
                dispatch: DispatchSettings::default(),
                parked: Vec::new(),
                may_reach: Vec::new(),
            }],
            project_groups: Vec::new(),
        };
        cfg.migrate();
        assert!(cfg.projects[0].worktrees.is_empty());
    }

    #[test]
    fn remote_shell_project_has_no_path_and_no_worktrees() {
        let p = Project::new_remote_shell("  devbox ".into(), " ssh dev@box -t claude ".into(), None);
        assert_eq!(p.name, "devbox");
        assert_eq!(p.path, "");
        assert_eq!(p.kind, ProjectKind::RemoteShell);
        assert!(p.is_remote_shell());
        assert_eq!(p.remote_shell_command(), Some("ssh dev@box -t claude"));
        assert!(p.worktrees.is_empty());
        assert!(p.sessions.is_empty());
    }

    #[test]
    fn local_project_never_reports_a_remote_shell_command() {
        let mut p = Project::new("C:/repo".into());
        assert!(!p.is_remote_shell());
        assert_eq!(p.remote_shell_command(), None);
        // Even a stray `command` on a local row is ignored — `kind`
        // is the discriminator, not the presence of the string.
        p.command = Some("ssh somewhere".into());
        assert_eq!(p.remote_shell_command(), None);
    }

    #[test]
    fn remote_shell_with_blank_command_is_treated_as_missing() {
        let mut p = Project::new_remote_shell("x".into(), "ssh box".into(), None);
        p.command = Some("   ".into());
        assert_eq!(p.remote_shell_command(), None);
        p.command = None;
        assert_eq!(p.remote_shell_command(), None);
    }

    #[test]
    fn set_remote_shell_command_updates_and_reports_change() {
        let p = Project::new_remote_shell("dev".into(), "ssh old".into(), None);
        let id = p.id.clone();
        let mut cfg = ProjectsConfig { version: 1, agents: vec![], projects: vec![p], project_groups: Vec::new() };

        assert!(set_remote_shell_command(&mut cfg, &id, "  ssh new-box  ").expect("update"));
        assert_eq!(cfg.projects[0].remote_shell_command(), Some("ssh new-box"));
        // Same trimmed value again → no-op.
        assert!(!set_remote_shell_command(&mut cfg, &id, "ssh new-box").expect("no-op"));
    }

    #[test]
    fn set_remote_shell_command_rejects_empty_unknown_and_local() {
        let remote = Project::new_remote_shell("dev".into(), "ssh box".into(), None);
        let remote_id = remote.id.clone();
        let local = Project::new("C:\\repo".into());
        let local_id = local.id.clone();
        let mut cfg =
            ProjectsConfig { version: 1, agents: vec![], projects: vec![remote, local], project_groups: Vec::new() };

        // Each rejection names its actual cause — a multi-line paste
        // must not be reported as "empty".
        let empty_err = set_remote_shell_command(&mut cfg, &remote_id, "   ")
            .expect_err("blank command must be rejected");
        assert!(format!("{empty_err:#}").contains("empty"), "{empty_err:#}");
        let multiline_err = set_remote_shell_command(&mut cfg, &remote_id, "ssh a\nssh b")
            .expect_err("multi-line command must be rejected");
        assert!(
            format!("{multiline_err:#}").contains("single line"),
            "{multiline_err:#}"
        );
        assert!(set_remote_shell_command(&mut cfg, "nope", "ssh x").is_err());
        assert!(set_remote_shell_command(&mut cfg, &local_id, "ssh x").is_err());
        // Nothing was mutated by the failed calls.
        assert_eq!(cfg.projects[0].remote_shell_command(), Some("ssh box"));
        assert_eq!(cfg.projects[1].command, None);
    }

    #[test]
    fn remote_command_with_agent_wraps_in_login_shell() {
        // The agent runs through the remote login+interactive shell so
        // it inherits the user's real PATH (`~/.local/bin`, nvm, …) —
        // a bare `-t claude` would miss it. See the fn doc for why.
        assert_eq!(
            remote_command_with_agent("ssh dev", Some("claude")),
            "ssh dev -t '$SHELL -lic \"claude\"'"
        );
        // Trims both sides before joining.
        assert_eq!(
            remote_command_with_agent("  ssh dev  ", Some("  claude  ")),
            "ssh dev -t '$SHELL -lic \"claude\"'"
        );
    }

    #[test]
    fn remote_command_with_agent_keeps_agent_args_in_one_c_string() {
        // Double-quoting the agent inside keeps a multi-token launch
        // (`claude --resume x`) as a single `-c` argument on the far
        // end rather than splitting into positional params.
        assert_eq!(
            remote_command_with_agent("ssh dev", Some("claude --resume x")),
            "ssh dev -t '$SHELL -lic \"claude --resume x\"'"
        );
    }

    #[test]
    fn remote_command_with_agent_no_agent_is_verbatim_trimmed() {
        assert_eq!(remote_command_with_agent("ssh dev", None), "ssh dev");
        assert_eq!(remote_command_with_agent("ssh dev", Some("   ")), "ssh dev");
        assert_eq!(remote_command_with_agent("  ssh dev ", None), "ssh dev");
    }

    #[test]
    fn new_remote_shell_stores_and_blank_agent_becomes_none() {
        let p = Project::new_remote_shell("dev".into(), "ssh dev".into(), Some("claude".into()));
        assert_eq!(p.remote_agent_id.as_deref(), Some("claude"));
        let p2 = Project::new_remote_shell("dev".into(), "ssh dev".into(), Some("  ".into()));
        assert_eq!(p2.remote_agent_id, None);
    }

    #[test]
    fn remote_shell_command_validation() {
        assert!(is_valid_remote_shell_command("ssh dev@box -t claude"));
        assert!(is_valid_remote_shell_command("  wsl.exe -d Ubuntu  "));
        assert!(!is_valid_remote_shell_command(""));
        assert!(!is_valid_remote_shell_command("   \t "));
        assert!(!is_valid_remote_shell_command("ssh box\nrm -rf /"));
        assert!(!is_valid_remote_shell_command("ssh box\r\nclaude"));
    }

    #[test]
    fn migrate_leaves_remote_shell_projects_without_a_primary() {
        // A remote-shell project has an empty path, so `migrate`
        // must not synthesise a primary worktree for it — that row
        // would point at "" and the pollers would shell out to git
        // against it every tick.
        let mut cfg = ProjectsConfig {
            version: CURRENT_VERSION,
            agents: Vec::new(),
            projects: vec![Project::new_remote_shell("box".into(), "ssh box".into(), None)],
            project_groups: Vec::new(),
        };
        cfg.migrate();
        assert!(cfg.projects[0].worktrees.is_empty());
        assert!(cfg.projects[0].is_remote_shell());
    }


    #[test]
    fn remote_shell_project_round_trips_with_camelcase_kind() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projects.json");
        let cfg = ProjectsConfig {
            version: CURRENT_VERSION,
            agents: Vec::new(),
            projects: vec![Project::new_remote_shell("box".into(), "ssh box -t claude".into(), None)],
            project_groups: Vec::new(),
        };
        cfg.save_to(&path).unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("\"kind\": \"remoteShell\""), "{written}");
        assert!(written.contains("\"command\": \"ssh box -t claude\""), "{written}");

        let loaded = ProjectsConfig::load_from(&path).unwrap();
        let p = &loaded.projects[0];
        assert_eq!(p.kind, ProjectKind::RemoteShell);
        assert_eq!(p.remote_shell_command(), Some("ssh box -t claude"));
        assert!(p.worktrees.is_empty(), "migrate must not add a primary");
    }

    #[test]
    fn project_without_kind_field_loads_as_local() {
        // Every projects.json written before #323 lacks `kind`; those
        // rows are all local checkouts and must keep behaving as such.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projects.json");
        std::fs::write(
            &path,
            r#"{"version":1,"projects":[{"id":"p1","name":"Repo","path":"C:/repo"}]}"#,
        )
        .unwrap();
        let loaded = ProjectsConfig::load_from(&path).unwrap();
        let p = &loaded.projects[0];
        assert_eq!(p.kind, ProjectKind::Local);
        assert_eq!(p.command, None);
        assert!(!p.is_remote_shell());
        assert!(p.worktrees.iter().any(|wt| wt.is_primary), "migrate still seeds the primary");
    }

    #[test]
    fn new_project_falls_back_when_path_has_no_leaf() {
        let p = Project::new("/".into());
        assert_eq!(p.name, "project");
    }

    #[test]
    fn forward_compatible_unknown_field_survives_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projects.json");
        std::fs::write(
            &path,
            r#"{ "version": 1, "projects": [], "future_field": "ok" }"#,
        )
        .unwrap();
        // Unknown root-level fields are tolerated thanks to serde's
        // default behaviour (no `deny_unknown_fields`).
        let cfg = ProjectsConfig::load_from(&path).unwrap();
        assert_eq!(cfg.version, 1);
    }

    /// Real-shape fixture matching what the C# build's `ProjectStore`
    /// writes (camelCase keys, top-level `agents`, nested
    /// `defaultBranch` / `worktreePath` / `isPrimary` / etc.). If this
    /// stops parsing cleanly the data-loss footgun from session 33 is
    /// back: the Rust port would default to an empty config and the
    /// next mutation would overwrite the user's file.
    #[test]
    fn loads_csharp_shape_fixture_without_data_loss() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projects.json");
        let csharp_json = r#"{
          "version": 1,
          "agents": [
            { "id": "claude", "displayName": "Claude Code", "command": "claude", "isDefault": true }
          ],
          "projects": [
            {
              "id": "p1",
              "name": "Repo",
              "path": "C:\\repos\\repo",
              "defaultBranch": "main",
              "worktreeRoot": "C:\\repos\\repo.worktrees",
              "defaultAgentId": "claude",
              "sessions": [
                {
                  "id": "s1",
                  "worktreePath": "C:\\repos\\repo",
                  "branch": "main",
                  "agentId": "claude",
                  "worktreeId": "primary",
                  "agentSessionId": "abc-123",
                  "lastOpened": "2026-05-09T10:00:00+00:00"
                }
              ],
              "worktrees": [
                { "id": "primary", "path": "C:\\repos\\repo", "branch": "main", "isPrimary": true },
                { "id": "feat-x",  "path": "C:\\repos\\repo.worktrees\\feat-x", "branch": "feat/x", "isPrimary": false }
              ]
            }
          ]
        }"#;
        std::fs::write(&path, csharp_json).unwrap();

        let cfg = ProjectsConfig::load_from(&path).unwrap();
        assert_eq!(cfg.version, 1);
        assert_eq!(cfg.agents.len(), 1, "agent overrides must survive load");
        let p = &cfg.projects[0];
        assert_eq!(p.default_branch, "main");
        assert_eq!(p.worktree_root.as_deref(), Some("C:\\repos\\repo.worktrees"));
        assert_eq!(p.default_agent_id.as_deref(), Some("claude"));
        assert_eq!(p.sessions.len(), 1);
        let s = &p.sessions[0];
        assert_eq!(s.worktree_path, "C:\\repos\\repo");
        assert_eq!(s.agent_id.as_deref(), Some("claude"));
        assert_eq!(s.worktree_id.as_deref(), Some("primary"));
        assert_eq!(s.agent_session_id.as_deref(), Some("abc-123"));
        assert!(s.last_opened.is_some());
        assert_eq!(p.worktrees.len(), 2);
        assert!(p.worktrees[0].is_primary);
        assert!(!p.worktrees[1].is_primary);
    }

    #[test]
    fn save_uses_camelcase_keys_matching_csharp_build() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projects.json");
        let cfg = ProjectsConfig {
            version: CURRENT_VERSION,
            agents: Vec::new(),
            projects: vec![Project {
                id: "p1".into(),
                name: "Repo".into(),
                path: "C:\\repo".into(),
                default_branch: "main".into(),
                worktree_root: Some("C:\\repo.worktrees".into()),
                kind: ProjectKind::Local,
                command: None,
                remote_agent_id: None,
                default_agent_id: Some("claude".into()),
                sessions: vec![Session {
                    id: "s1".into(),
                    worktree_path: "C:\\repo".into(),
                    branch: None,
                    agent_id: None,
                    display_name: None,
                    worktree_id: Some("primary".into()),
                    last_opened: None,
                    agent_session_id: None,
                    closed_at: None,
                    title: None,
                    item: None,
                }],
                worktrees: vec![Worktree {
                    id: "primary".into(),
                    path: "C:\\repo".into(),
                    branch: None,
                    is_primary: true,
                    dispatch: None,
                    pool: None,
                }],
                group_id: None,
                dispatch: DispatchSettings::default(),
                parked: Vec::new(),
                may_reach: Vec::new(),
            }],
            project_groups: Vec::new(),
        };
        cfg.save_to(&path).unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        // Spot-check the keys that diverge between snake_case (what
        // serde writes by default) and the C# build's camelCase. If
        // any of these flip back to snake_case we'd silently fail to
        // round-trip with the installed C# binary.
        assert!(written.contains("\"defaultBranch\""), "{written}");
        assert!(written.contains("\"worktreeRoot\""), "{written}");
        assert!(written.contains("\"defaultAgentId\""), "{written}");
        assert!(written.contains("\"worktreePath\""), "{written}");
        assert!(written.contains("\"worktreeId\""), "{written}");
        assert!(written.contains("\"isPrimary\""), "{written}");
        assert!(!written.contains("\"default_branch\""), "{written}");
        assert!(!written.contains("\"worktree_path\""), "{written}");
    }

    /// Pre-PR-58 the Rust port wrote snake_case keys. A `projects.json`
    /// produced by that older binary must still load cleanly after
    /// flipping to camelCase, otherwise users running the dev build
    /// would see all renamed fields silently default to their zero
    /// values and the next save would overwrite the file with the
    /// defaults — exactly the data-loss footgun this PR is closing.
    /// `#[serde(alias = "...")]` on each renamed field accepts both
    /// shapes during deserialization; saves still write camelCase.
    #[test]
    fn loads_legacy_snake_case_fixture_without_data_loss() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projects.json");
        let snake_json = r#"{
          "version": 1,
          "projects": [
            {
              "id": "p1",
              "name": "Repo",
              "path": "C:\\repos\\repo",
              "default_branch": "develop",
              "worktree_root": "C:\\repos\\repo.worktrees",
              "default_agent_id": "claude",
              "sessions": [
                {
                  "id": "s1",
                  "worktree_path": "C:\\repos\\repo",
                  "branch": "develop",
                  "agent_id": "claude",
                  "display_name": "main shell",
                  "worktree_id": "primary",
                  "last_opened": "2026-04-01T10:00:00+00:00",
                  "agent_session_id": "abc-123",
                  "closed_at": null
                }
              ],
              "worktrees": [
                { "id": "primary", "path": "C:\\repos\\repo", "branch": "develop", "is_primary": true }
              ]
            }
          ]
        }"#;
        std::fs::write(&path, snake_json).unwrap();

        let cfg = ProjectsConfig::load_from(&path).unwrap();
        let p = &cfg.projects[0];
        assert_eq!(p.default_branch, "develop", "default_branch must survive");
        assert_eq!(
            p.worktree_root.as_deref(),
            Some("C:\\repos\\repo.worktrees"),
            "worktree_root must survive"
        );
        assert_eq!(p.default_agent_id.as_deref(), Some("claude"));
        let s = &p.sessions[0];
        assert_eq!(s.worktree_path, "C:\\repos\\repo", "worktree_path must survive");
        assert_eq!(s.agent_id.as_deref(), Some("claude"));
        assert_eq!(s.display_name.as_deref(), Some("main shell"));
        assert_eq!(s.worktree_id.as_deref(), Some("primary"));
        assert_eq!(s.last_opened.as_deref(), Some("2026-04-01T10:00:00+00:00"));
        assert_eq!(s.agent_session_id.as_deref(), Some("abc-123"));
        assert!(p.worktrees[0].is_primary, "is_primary must survive");
    }

    #[test]
    fn normalise_project_path_handles_trailing_separators_and_backslashes() {
        let canonical = normalise_project_path("C:\\repos\\repo");
        assert_eq!(normalise_project_path("C:\\repos\\repo\\"), canonical);
        assert_eq!(normalise_project_path("C:/repos/repo"), canonical);
        assert_eq!(normalise_project_path("  C:\\repos\\repo  "), canonical);
    }

    #[test]
    fn find_project_index_by_path_dedups_across_spellings() {
        let cfg = ProjectsConfig {
            version: CURRENT_VERSION,
            agents: Vec::new(),
            projects: vec![Project::new("C:\\repos\\repo".into())],
            project_groups: Vec::new(),
        };
        // Trailing slash and forward-slash variants resolve to the
        // same project; case-insensitive on Windows.
        assert_eq!(cfg.find_project_index_by_path("C:\\repos\\repo"), Some(0));
        assert_eq!(cfg.find_project_index_by_path("C:\\repos\\repo\\"), Some(0));
        assert_eq!(cfg.find_project_index_by_path("C:/repos/repo"), Some(0));
        if cfg!(windows) {
            assert_eq!(cfg.find_project_index_by_path("c:\\REPOS\\repo"), Some(0));
        }
        assert_eq!(cfg.find_project_index_by_path("C:\\repos\\other"), None);
        assert_eq!(cfg.find_project_index_by_path(""), None);
    }

    #[test]
    fn project_name_for_path_matches_project_and_worktrees() {
        let mut project = Project::new(r"C:\repos\repo".into());
        project.name = "repo".into();
        project.worktrees.push(Worktree {
            id: "w1".into(),
            path: r"C:\repos\repo-feature".into(),
            branch: Some("feature".into()),
            is_primary: false,
            dispatch: None,
            pool: None,
        });
        let cfg = ProjectsConfig {
            version: CURRENT_VERSION,
            agents: Vec::new(),
            projects: vec![project],
            project_groups: Vec::new(),
        };
        assert_eq!(cfg.project_name_for_path("C:/repos/repo/"), Some("repo"));
        assert_eq!(cfg.project_name_for_path(r"C:\repos\repo-feature"), Some("repo"));
        assert_eq!(cfg.project_name_for_path(r"C:\repos\other"), None);
        assert_eq!(cfg.project_name_for_path(""), None);
    }

    /// Load a file containing agent overrides → mutate projects → save
    /// → reload. The agent array must come back identical. This is the
    /// regression net for the data-loss class from session 33.
    #[test]
    fn round_trip_preserves_unknown_agents() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projects.json");
        std::fs::write(
            &path,
            r#"{
              "version": 1,
              "agents": [
                { "id": "claude", "displayName": "Claude Code", "command": "claude" },
                { "id": "codex",  "displayName": "Codex",       "command": "codex" }
              ],
              "projects": []
            }"#,
        )
        .unwrap();

        let mut cfg = ProjectsConfig::load_from(&path).unwrap();
        assert_eq!(cfg.agents.len(), 2);
        cfg.projects.push(Project::new("C:\\new".into()));
        cfg.save_to(&path).unwrap();

        let reloaded = ProjectsConfig::load_from(&path).unwrap();
        assert_eq!(reloaded.agents.len(), 2);
        assert_eq!(reloaded.agents[0]["id"], "claude");
        assert_eq!(reloaded.agents[1]["id"], "codex");
        assert_eq!(reloaded.projects.len(), 1);
    }

    #[test]
    fn rename_project_updates_name_and_reports_change() {
        let mut cfg = ProjectsConfig::default();
        let project = Project::new("C:\\repos\\foo".into());
        let id = project.id.clone();
        cfg.projects.push(project);

        let changed = rename_project(&mut cfg, &id, "  Renamed  ").unwrap();
        assert!(changed);
        assert_eq!(cfg.projects[0].name, "Renamed");
    }

    #[test]
    fn rename_project_is_noop_when_name_unchanged() {
        let mut cfg = ProjectsConfig::default();
        let mut project = Project::new("C:\\repos\\foo".into());
        project.name = "Stable".into();
        let id = project.id.clone();
        cfg.projects.push(project);

        let changed = rename_project(&mut cfg, &id, "Stable").unwrap();
        assert!(!changed);
        // Trim still applies to the comparison.
        let changed = rename_project(&mut cfg, &id, "  Stable  ").unwrap();
        assert!(!changed);
    }

    #[test]
    fn rename_project_rejects_empty_or_whitespace_name() {
        let mut cfg = ProjectsConfig::default();
        let project = Project::new("C:\\repos\\foo".into());
        let id = project.id.clone();
        cfg.projects.push(project);

        assert!(rename_project(&mut cfg, &id, "").is_err());
        assert!(rename_project(&mut cfg, &id, "   ").is_err());
    }

    #[test]
    fn rename_project_errors_on_unknown_id() {
        let mut cfg = ProjectsConfig::default();
        cfg.projects.push(Project::new("C:\\repos\\foo".into()));

        let err = rename_project(&mut cfg, "ghost", "New").unwrap_err();
        assert!(err.to_string().contains("ghost"));
    }
}
