//! Left-rail PROJECTS sidebar.
//!
//! Single-purpose view: lists every entry in the loaded
//! [`codescope_core::ProjectsConfig`] and lets the user select one.
//! The `+` button kicks off a directory picker and, on success,
//! appends a new project and persists `projects.json`. Right-click on
//! a project opens a context menu mirroring the C# build's
//! `BuildProjectMenu` — Reveal / Copy path / Open in Windows
//! Terminal / Remove project today, with `New worktree from branch…`
//! landing once the input dialog primitive exists.
//!
//! Layout (240 px wide):
//!
//! ```text
//! ┌───────────────┐
//! │ PROJECTS    + │ ← heading + add (file picker)
//! ├───────────────┤
//! │ filter…       │ ← (placeholder, wired later)
//! ├───────────────┤
//! │ ▍ project A   │ ← active = accent rail + frost bg
//! │   project B   │
//! │   project C   │
//! └───────────────┘
//! ```

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use codescope_core::{
    AgentProfile, AgentRegistry, AppPaths, LayoutState, Project, ProjectGroup, ProjectsConfig,
    SessionDot, Theme,
};
use codescope_core::git::{GitStatus, WorktreeInfo};
use codescope_core::layout::OTHER_PROJECT_GROUP_KEY;
use codescope_core::project_groups::{self, OTHER_SECTION_LABEL, ProjectDropTarget};
use codescope_core::projects::{PathOnDisk, WorktreeSync, worktree_is_listed};
use codescope_core::worktree_create::PendingWorktrees;
use codescope_core::pr::{CiStatus, PullRequestInfo};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    Animation, AnimationExt, AppContext, ClipboardItem, Context, Corner, EventEmitter,
    ExternalPaths, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, ParentElement, Pixels, Point, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, anchored, deferred, div, point, px,
};

use crate::dialogs::confirm::ConfirmSpec;
use crate::dialogs::new_project::NewProjectDialogState;
use crate::dialogs::new_worktree::NewWorktreeDialogState;
use crate::theme;

/// How often the dirty-state poller wakes up. 5 s is well under
/// the user's reaction-to-edit window (most workflows save +
/// glance at the sidebar within 1-2 seconds), and well over the
/// per-call I/O budget of `git status --porcelain` even on
/// thousand-file repos. Mirrors the C# build's
/// `WorktreePoller.Interval`.
const DIRTY_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// How long a "not a git working tree" verdict in
/// `Sidebar::non_repo_paths` stands before the git-status poller
/// probes the path again. Long enough that a plain folder costs one
/// `rev-parse` a minute instead of two `git` spawns every 5 s; short
/// enough that a `git init` in that folder shows up without a
/// restart (#338).
const NON_REPO_REPROBE: Duration = Duration::from_secs(60);

/// How often the worktree-discovery poller asks git for each
/// project's worktree list. Same 5 s cadence as the dirty and
/// git-status polls, so a worktree created or removed outside the app
/// (`git worktree add` / `remove` in a terminal, an agent, another
/// tool) shows up or goes away about as fast as an edit gets its
/// dirty dot. One `git worktree list` per repository project per
/// tick, against the three calls per *worktree* the git-status poll
/// already makes.
const WORKTREE_DISCOVERY_INTERVAL: Duration = Duration::from_secs(5);

/// How often the PR-status poller wakes up. 60 s matches the C# build's
/// `PullRequestStatusPoller.Interval` baseline (the C# build then layers
/// per-worktree exponential backoff up to 5 minutes; the Rust port
/// doesn't model backoff yet, but `gh` failures cache as
/// `Resolved { info: None }` so they don't retry hot anyway).
const PR_POLL_INTERVAL: Duration = Duration::from_secs(60);

/// Default sidebar width when none is persisted in `layout.json`.
/// Mirrors the C# build's initial 240 px. The actual rendered width
/// is owned by `AppShell` and threaded through a parent wrapper —
/// drag-resize + collapse live there so the sidebar entity itself
/// doesn't have to know about its own chrome.
pub const SIDEBAR_DEFAULT_WIDTH: f32 = 240.0;
pub const SIDEBAR_MIN_WIDTH: f32 = 160.0;
pub const SIDEBAR_MAX_WIDTH: f32 = 600.0;

/// Vertical pixel offset of the "New session ▸" row inside the
/// **project** context menu, measured from the menu's top-left.
///
/// Layout: header (`py_2` = 16 px) + 11 px mono line + 10 px sans line +
/// `my_1` divider gap (≈ 8 px) ≈ 45 px. Used to anchor the
/// "New session ▸" submenu vertically aligned with its parent row.
/// Kept as a constant so the layout math stays explicit and the
/// `submenu_open_position` unit test has a stable input.
const NEW_SESSION_ROW_OFFSET_PROJECT: f32 = 45.0;

/// Vertical pixel offset of the "New session ▸" row inside the
/// **worktree** context menu. Same header + divider layout as the
/// project menu, so the row top lands at the same offset. Kept as a
/// distinct constant in case the worktree header grows extra rows
/// (e.g. PR badge) in a future iteration.
const NEW_SESSION_ROW_OFFSET_WORKTREE: f32 = NEW_SESSION_ROW_OFFSET_PROJECT;

/// Vertical offset of the "Move to group ▸" row inside the project
/// context menus (#374): it sits directly under the 28 px
/// "New session ▸" row.
const MOVE_TO_GROUP_ROW_OFFSET: f32 = NEW_SESSION_ROW_OFFSET_PROJECT + 28.0;

/// Same row in the remote-shell project menu, which puts it under its
/// two 28 px "Open session" / "New session" rows.
const MOVE_TO_GROUP_ROW_OFFSET_REMOTE: f32 = NEW_SESSION_ROW_OFFSET_PROJECT + 56.0;

/// Most session dots a collapsed group / project row shows before the
/// rest fold into a "+N" label (#374). Six 6 px dots plus gaps fit the
/// 160 px minimum sidebar width next to a short name.
const MAX_SESSION_DOTS: usize = 6;

/// One project's snapshot for the sidebar list: index into
/// `ProjectsConfig::projects`, id, display name (shared + owned), and
/// its worktree rows.
type ProjectRowData = (usize, String, SharedString, String, Vec<WorktreeRowData>);

/// What the sidebar list renders, top to bottom (#374): project rows,
/// preceded by a header per section once the user has made groups.
enum SidebarListItem {
    GroupHeader(GroupHeaderData),
    Project(ProjectRowData),
}

/// Snapshot of one section header (a user group, or "Other").
struct GroupHeaderData {
    /// Group id, or `None` for "Other".
    group_id: Option<String>,
    name: SharedString,
    project_count: usize,
    collapsed: bool,
    /// Live-session dots, only filled while collapsed.
    dots: Vec<SessionDot>,
}

/// Drag payload: a project row being dragged (#374).
#[derive(Clone, Debug)]
struct ProjectDrag {
    project_id: String,
}

/// Drag payload: a user group's header being dragged (#374).
#[derive(Clone, Debug)]
struct GroupDrag {
    group_id: String,
}

/// Where the in-flight sidebar drag would land, for the drop
/// indicator. Set by `on_drag_move`, consumed by `on_drop`.
#[derive(Clone, Debug, PartialEq, Eq)]
enum DropHover {
    /// A project drag over a project block: above or below it.
    Project { project_id: String, after: bool },
    /// A drag over a section header, keyed like
    /// `collapsed_project_groups`. A project drag (`group_drag: false`)
    /// lands in that section; a group drag lands before that group —
    /// or, on "Other", after the last one.
    Header { key: String, group_drag: bool },
}

/// The chip that follows the cursor while dragging a sidebar row.
struct SidebarDragChip {
    label: SharedString,
    theme: Arc<Theme>,
}

impl Render for SidebarDragChip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::accent(&self.theme);
        div()
            .h(px(28.0))
            .min_w(px(120.0))
            .max_w(px(220.0))
            .px_3()
            .flex()
            .items_center()
            .bg(theme::elevated(&self.theme))
            .border_1()
            .border_color(accent)
            .rounded_md()
            .shadow_lg()
            .text_size(px(13.0))
            .text_color(theme::ink(&self.theme))
            .font(theme::font_sans())
            .child(div().truncate().child(self.label.clone()))
    }
}

impl GroupHeaderData {
    /// Key in `Sidebar::collapsed_project_groups` / `layout.json`.
    fn collapse_key(&self) -> String {
        self.group_id.clone().unwrap_or_else(|| OTHER_PROJECT_GROUP_KEY.to_owned())
    }
}

/// Compute where a submenu's top-left should anchor in window coords.
///
/// `parent_pos` is the parent menu's anchored top-left (already in
/// window coords). `parent_width` is the parent menu's `min_w` —
/// adding it places the submenu *just past* the parent's right edge,
/// with a 2 px breathing gap. `parent_row_top` is the vertical offset
/// of the row that owns the submenu, measured from `parent_pos.y`, so
/// the submenu's top aligns with the row that opened it.
///
/// Pure function over its inputs — exercised by the
/// `submenu_open_position_*` unit tests below.
fn submenu_open_position(
    parent_pos: Point<Pixels>,
    parent_width: Pixels,
    parent_row_top: Pixels,
) -> Point<Pixels> {
    // No gap between parent and submenu — the submenu's left edge sits
    // flush against the parent's right edge so a mouse moving from
    // parent row to submenu doesn't pass through an empty corridor
    // that would briefly drop both `hovering_parent` and
    // `hovering_submenu` (and close the submenu prematurely). The
    // visible 1 px border of each menu already provides separation.
    Point {
        x: parent_pos.x + parent_width,
        y: parent_pos.y + parent_row_top,
    }
}

/// Open right-click context menu state. `None` when no menu is
/// showing. The position is in window coordinates so we can hand it
/// straight to [`anchored`] without recomputing on render.
///
/// One enum across project + worktree menus rather than two `Option`
/// fields so opening one always implicitly closes the other — the user
/// can never see two menus at once and we don't have to reconcile two
/// "did the row I anchor to disappear?" code paths on render.
enum OpenMenu {
    Project { project_idx: usize, position: Point<Pixels> },
    Worktree {
        project_idx: usize,
        /// Stable id of the right-clicked worktree. Looked up in
        /// `project.worktrees` at action time so a concurrent
        /// `projects.json` rewrite (or a primary worktree slipping
        /// into the list) can't shift the row underneath us. Indexing
        /// would break here because the sidebar enumerates *only*
        /// non-primary rows for display, while the action handlers
        /// search the full list — using the id sidesteps both axes.
        worktree_id: String,
        position: Point<Pixels>,
    },
    /// Right-click on a closed-session history row. The menu is tiny
    /// (Rename… + Reopen) — broken out as a third variant so the
    /// project/worktree rendering paths stay unchanged.
    History {
        session_id: String,
        /// Display label snapshotted at right-click time so the dialog
        /// pre-fills with the same text the user just clicked.
        label: String,
        position: Point<Pixels>,
    },
    /// Right-click on a user group's section header (#374): Rename…,
    /// Delete. "Other" has no menu — it can't be renamed or removed.
    ProjectGroup { group_id: String, position: Point<Pixels> },
}

/// One-of submenu identifier. The parent context menu opens at most one
/// nested submenu at a time (a "New session ▸" agent picker today;
/// future submenus add variants). Tracked on
/// [`Sidebar::open_submenu`] alongside hover state so the render path
/// knows whether to keep the overlay alive.
///
/// Mirrors the WPF `MenuItem` submenu behaviour from `BuildAgentChoices`
/// in `SidebarView.xaml.cs`; gpui has no native submenu widget so we
/// model it as a sibling anchored overlay that opens on hover/click of
/// the parent row and dismisses when both parent + submenu lose hover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SubmenuKind {
    /// Project / worktree "New session ▸" picker — rows are
    /// `agent_registry.get_all()` with the default first. Mirrors C#
    /// `BuildAgentChoices`.
    NewSession,
    /// Project "Move to group ▸" picker (#374) — every group, "Other",
    /// then "New group…".
    MoveToGroup,
}

/// Live submenu state. Position is derived from the parent menu's
/// geometry at render time, not stored here — that way a window
/// resize between open + render doesn't pin the submenu to a stale
/// window coord.
#[derive(Debug, Clone)]
struct OpenSubmenu {
    kind: SubmenuKind,
    /// Whether the cursor is currently inside the submenu itself.
    /// Combined with `hovering_parent` so leaving the parent row but
    /// drifting onto the submenu keeps it open.
    hovering_submenu: bool,
    /// Whether the cursor is currently inside the parent row that
    /// owns this submenu.
    hovering_parent: bool,
}

/// Per-worktree state for the lazy `gh pr list` lookup. `Pending`
/// flips to `Resolved` once the background task lands; the resolved
/// value carries the branch it ran against so a subsequent open with
/// a *different* branch invalidates the cache and triggers a refetch
/// (the C# build's poller does the same — branch is the cache key on
/// its end).
#[derive(Debug, Clone, PartialEq, Eq)]
enum PrLookup {
    /// A `fetch_for_branch` task is already in flight for this
    /// worktree. Records the branch the call was launched against so
    /// the completion handler can detect a branch-switch-during-fetch
    /// and drop the now-stale result instead of caching it.
    Pending { branch: String },
    /// The most recent lookup completed against `branch` and resolved
    /// to `info` (`None` for "no open PR / call failed / gh not
    /// installed"). Carries the full [`PullRequestInfo`] when present
    /// so the sidebar can render the badge + CI glyph and surface
    /// "Open PR in browser" / "Copy PR URL" menu rows without
    /// re-fetching.
    Resolved {
        branch: String,
        info: Option<PullRequestInfo>,
    },
}

/// Click handler for a context-menu row. Boxed so we can stash it in
/// the closure passed to `cx.listener` without leaking the helper's
/// generic-over-fn shape into every menu-row construction site.
/// Receives the active window so a row that opens a follow-on dialog
/// (e.g. "New worktree…") can focus the dialog inline.
type MenuItemAction = Box<dyn Fn(&mut Sidebar, &mut Window, &mut Context<Sidebar>) + 'static>;

/// What the sidebar shows of the paired bot hosts. See [`crate::bots`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BotsSidebar {
    /// One section per paired host, in pairing order; none hides the *Control room* button too.
    pub hosts: Vec<SidebarHost>,
    /// The Control room is on stage.
    pub control_room_open: bool,
    /// The bot whose page is on stage: its host's key and its id.
    pub open_bot: Option<(String, String)>,
    /// The open asks of every host.
    pub needs_you: usize,
}

/// A paired host's section under the projects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarHost {
    /// This device's id on the host, unique per paired host.
    pub key: String,
    /// The host's name.
    pub name: String,
    /// What keeps its bots from being current: connecting, signed out, unreachable.
    pub note: Option<String>,
    /// In id order; empty until its lists are read.
    pub bots: Vec<SidebarBot>,
    /// This pairing may make bots there, which *New bot* does.
    pub can_make: bool,
}

/// A bot's row in the sidebar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarBot {
    /// Its id on the host, unique among the host's bots.
    pub id: String,
    /// Its display name.
    pub name: String,
    /// Two letters for its badge.
    pub initials: String,
    /// What its dot says.
    pub dot: BotDot,
    /// The asks it has open.
    pub asks: usize,
    /// It has no soul yet: its first conversation isn't finished.
    pub new: bool,
}

/// A bot's state as its dot shows it, the first that holds in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotDot {
    /// It asks you something: red, pulsing.
    NeedsYou,
    /// Its wakes are paused: grey.
    Paused,
    /// A wake of it runs: blue.
    Working,
    /// Nothing runs: green.
    Quiet,
}

/// Events the sidebar emits up to its host (`AppShell`). Today there
/// is just one — "open a session at this path" — fired when the user
/// clicks a worktree row or right after the new-worktree dialog
/// successfully creates one. Keeping the surface in an enum so adding
/// more events (e.g. `OpenProjectFolder`) doesn't require changing
/// the trait wiring.
#[derive(Debug, Clone)]
pub enum SidebarEvent {
    /// Open a session for `working_directory`, using `title` for the
    /// tab strip — the structured parts (project, branch or folder
    /// label, qualifier) the host renders and later updates, so a
    /// branch change or a session label never has to re-parse the
    /// display text (#370).
    ///
    /// Default semantics are *focus-or-open*: the host activates an
    /// existing tab whose working directory matches and only spawns a
    /// new one when nothing matches. Set `force_new: true` to always
    /// spawn (used by the explicit "New session" / "New Claude
    /// session" rows in the project context menu and the worktree
    /// menu's "New Claude session" row).
    OpenSession {
        working_directory: PathBuf,
        title: codescope_core::TabTitle,
        /// Optional command to auto-type at the shell prompt once the
        /// pty has come up. Used by the agent-launch rows ("New
        /// Claude session", and any future agent variants) to fire
        /// the agent inline; `None` just opens a plain shell. The
        /// host adds the trailing CR.
        auto_type: Option<SharedString>,
        /// Agent profile id to stamp on the persisted `Session` row
        /// when this event spawns a fresh tab. Denormalised
        /// alongside `auto_type` so the host doesn't have to
        /// re-resolve the registry from the command string —
        /// emitters that resolve the profile already have the id at
        /// hand (`AgentProfile.id`). When `Some`, `reopen_session`
        /// can later rebuild the same auto_type for that row by
        /// looking the id up in the registry, instead of falling
        /// back to a plain shell because the closed row was
        /// stored with `agent_id: None`. `None` is the correct value
        /// for plain-shell spawns ("Open session" with no agent,
        /// new-worktree dialog's bare spawn) and the
        /// no-default-agent fallback in the project menu.
        agent_id: Option<SharedString>,
        /// When `true`, the host always spawns a fresh tab — used by
        /// the project menu's "New session" / "New Claude session"
        /// rows, the worktree menu's "New Claude session" row, and
        /// the new-worktree dialog's auto-spawn. When `false`, the
        /// host activates an existing tab whose `working_directory`
        /// matches and only spawns a new one if no match is found —
        /// the desired behaviour for a plain worktree row click and
        /// the worktree menu's "Open session" row, both of which
        /// would otherwise pile up a duplicate tab on every click.
        force_new: bool,
        /// When `true`, AppShell must spawn a plain shell tab — skip
        /// the `(agent_id=None, auto_type=None) → default_agent_launch_for`
        /// fallback in the `OpenSession` handler. Used by the
        /// submenu's explicit "Shell" row so a user with a default
        /// agent configured still gets a bare terminal when they
        /// click Shell. Implicit-shell paths (`force_new: false`
        /// row clicks, new-worktree dialog auto-spawn, no-default-
        /// agent parent-row fallback) leave this `false` so they
        /// keep the historical "let AppShell pick a sensible
        /// default" behaviour.
        force_shell: bool,
    },
    /// Surface a status notification to the user. The sidebar emits
    /// these from menu actions (pull / fetch / open remote / discard)
    /// so the AppShell's toast layer can render them; without this
    /// channel sidebar errors would only land in stderr where the
    /// user can't see them. Severity drives the toast colour stripe
    /// and lifetime.
    Toast { kind: ToastSeverity, title: SharedString, detail: Option<SharedString> },
    /// User clicked the sidebar's "Overview" footer button. The C#
    /// build maps Ctrl+Shift+O / this button to a full-window
    /// `OverviewView` that replaces the workspace layer. The Rust
    /// port doesn't have that view yet — AppShell currently surfaces
    /// a "coming soon" toast — so this event is a placeholder hook
    /// the host can wire up to the real Overview once it lands.
    OpenOverview,
    /// User clicked the footer *Control room* button; the host toggles the Control room.
    ToggleControlRoom,
    /// User clicked a bot; the host shows its page. `host` is this device's id on the bot's
    /// host, `bot` the bot's id.
    OpenBot { host: String, bot: String },
    /// User clicked *New bot* under the host this device is `host` on; the host asks its name.
    NewBot { host: String },
    /// User clicked the footer "Board" button; the host toggles the board panel.
    OpenBoard,
    /// User clicked the item chip of a worktree a board dispatch made; the host opens the item's
    /// card on its board.
    OpenBoardItem { board_url: String, item_id: String },
    /// User picked "View changes" in a worktree's context menu. The
    /// host opens the full-pane diff viewer for that worktree —
    /// same panel `Ctrl+Shift+D` opens for the focused tab.
    OpenDiff { worktree_path: PathBuf },
    /// Reopen a soft-closed session by id. AppShell looks up the row,
    /// calls `SessionManager::reopen`, then spawns a tab pinned to
    /// the persisted `worktree_path` + `agent_id`. Mirrors C#
    /// `MainViewModel.ReopenClosedSessionAsync`.
    ReopenSession { session_id: String },
    /// Click on a live session row: bring that tab to the front.
    /// `tab_id` is `Tab::id` from the [`LiveSessionRow`] AppShell
    /// pushed; a tab that closed in the meantime is ignored.
    FocusTab { tab_id: u64 },
    /// User picked "Rename project…" / "Rename session…" from a
    /// context menu. AppShell owns the rename dialog state and the
    /// rename persistence path; the sidebar fires the request and
    /// passes the current value so the dialog opens pre-populated.
    /// Mirrors C# `Dialogs.RenameDialog.Prompt(current, title)`
    /// invocation pattern from `SidebarViewModel.Commands.cs`.
    OpenRenameDialog { target: RenameRequest, current_name: String },
    /// User picked "Settings…" from the sidebar project context
    /// menu. AppShell opens the in-app Settings dialog — same entry
    /// point Ctrl+Shift+, and the status-bar gear left-click use.
    /// No payload: the dialog edits global `settings.json`, not
    /// per-project state, so the row is identical for every project.
    OpenSettings,
    /// "Project settings…" in a repository project's context menu: what the project sets for
    /// board dispatches, in a dialog AppShell owns.
    OpenProjectSettings { project_id: String },
    /// User asked for a destructive (or otherwise confirm-gated)
    /// sidebar action. AppShell opens its themed [`ConfirmDialog`],
    /// awaits the result, and — on confirm — dispatches the carried
    /// [`ConfirmAction`] back to the sidebar via
    /// [`Sidebar::execute_confirm_action`]. Replaces the previous
    /// `window.prompt(...)` OS-native modals so destructive sidebar
    /// flows share visual chrome with the rest of the app's modals.
    ///
    /// `ConfirmDialog`: [`crate::dialogs::confirm::ConfirmDialog`]
    OpenConfirmDialog { spec: ConfirmSpec, action: ConfirmAction },
    /// The live branch for a worktree has changed (the user ran
    /// `git checkout` inside its pty, the `start_git_status_poll`
    /// loop picked it up). AppShell uses this to rewrite the title
    /// of every tab pinned to `path` so the strip stays consistent
    /// with reality. Mirrors C#
    /// `MainViewModel.RefreshTabTitlesForWorktree` (driven by the
    /// `SessionStoreChange.WorktreeStatusUpdated` event).
    WorktreeBranchChanged { path: PathBuf, branch: String },
    /// Open a tab for a [`codescope_core::ProjectKind::RemoteShell`]
    /// project (#323). The host looks the project up by id, runs its
    /// saved command in a fresh local shell with no working directory,
    /// and persists the session under that project. `force_new: false`
    /// is focus-or-open (double-click on the row); `true` always
    /// spawns another tab (the context menu's "New session" row).
    OpenRemoteShell { project_id: String, force_new: bool },
}

impl SidebarEvent {
    /// True when the host answers with a tab in front, so the board, the Overview and the bots
    /// inbox give the work area back to it.
    pub(crate) fn shows_tab(&self) -> bool {
        match self {
            Self::OpenSession { .. }
            | Self::OpenRemoteShell { .. }
            | Self::ReopenSession { .. }
            | Self::FocusTab { .. } => true,
            Self::Toast { .. }
            | Self::OpenOverview
            | Self::ToggleControlRoom
            | Self::OpenBot { .. }
            | Self::NewBot { .. }
            | Self::OpenBoard
            | Self::OpenBoardItem { .. }
            | Self::OpenDiff { .. }
            | Self::OpenRenameDialog { .. }
            | Self::OpenSettings
            | Self::OpenProjectSettings { .. }
            | Self::OpenConfirmDialog { .. }
            | Self::WorktreeBranchChanged { .. } => false,
        }
    }
}

/// What `SidebarEvent::OpenConfirmDialog` is asking to do after the
/// user confirms. Keeps the dialog-host (AppShell) decoupled from the
/// per-action sidebar mutation paths — AppShell only needs to fire
/// the matching [`Sidebar::execute_confirm_action`] dispatch when the
/// dialog's receiver resolves to `true`. Each variant carries the
/// stable identifiers (project id, worktree id, session id) it needs
/// so a `projects.json` reorder between emit-and-confirm doesn't pin
/// the wrong row.
#[derive(Debug, Clone)]
pub enum ConfirmAction {
    /// Drop a project from the sidebar list. Mirrors C#
    /// `SidebarViewModel.RemoveProjectCommand`.
    RemoveProject { project_id: String },
    /// `git reset --hard HEAD` + `git clean -fd` in the named
    /// worktree's directory. Mirrors C# `DiscardChangesCommand`.
    DiscardWorktreeChanges { project_id: String, worktree_id: String },
    /// `git worktree remove` (force=false), with a follow-up
    /// force-retry confirm if the first attempt fails. Mirrors C#
    /// `RemoveWorktreeCommand`.
    RemoveWorktree { project_id: String, worktree_id: String },
    /// `git worktree remove --force`. Fired by the
    /// `RemoveWorktreeForce` retry confirm after the non-force
    /// attempt rejects. Mirrors the C# retry path in
    /// `RemoveWorktreeCommand`.
    RemoveWorktreeForce { project_id: String, worktree_id: String },
    /// Forget a closed (history) session. Mirrors C#
    /// `RemoveSessionFromHistoryCommand`.
    RemoveSessionFromHistory { session_id: String },
}

/// What `SidebarEvent::OpenRenameDialog` is asking to rename. Held by
/// the dialog state until submit / cancel. Worktree-as-target is
/// intentionally absent — the C# build renames the on-disk worktree
/// directory (`SessionStore.RenameWorktreeAsync`), which is heavier
/// than a display-name flip and depends on closing every open tab
/// pinned to that worktree first. We keep parity with the C# UI by
/// hiding the row entirely on the Rust side until that flow lands.
/// See `docs/DECISIONS.md` for the deviation note.
#[derive(Debug, Clone)]
pub enum RenameRequest {
    /// Rename a project's display name. Mirrors C# `RenameProjectCommand`.
    Project { project_id: String },
    /// Rename a session's display-name override (live or closed).
    /// Mirrors C# `RenameSessionCommand`.
    Session { session_id: String },
    /// Edit a remote-shell project's stored base command (#327).
    /// Reuses the rename dialog as the single-input editor; submit
    /// goes through `codescope_core::projects::set_remote_shell_command`.
    RemoteCommand { project_id: String },
    /// Rename a sidebar project group (#374).
    ProjectGroup { group_id: String },
    /// Name a new sidebar project group (#374) and, when `project_id`
    /// is set, move that project into it — the project menu's
    /// "Move to group ▸ New group…" row.
    NewProjectGroup { project_id: Option<String> },
}

/// Toast severity emitted by the sidebar. AppShell maps these to its
/// own `ToastKind` (the indirection keeps `Sidebar` from importing
/// `app.rs` types).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // `Info` is reserved for future non-error notices.
pub enum ToastSeverity {
    Ok,
    Err,
    Info,
}

/// Owned snapshot of one non-primary worktree, captured before render
/// loops over the project list, so each row's listener closure can
/// `move` it without taking an outliving borrow on `self.projects`.
#[derive(Clone)]
struct WorktreeRowData {
    id: String,
    path: String,
    /// Cached canonical form of `path`
    /// (`codescope_core::path_canon::canonicalize_path`). Stored once
    /// per row build so the per-row + per-project busy/active lookups
    /// don't allocate a fresh `String` every render frame — the busy
    /// halo animation requests a per-frame redraw, and a project
    /// with many worktrees would otherwise turn into a steady
    /// allocation hotspot (Copilot review on PR #136).
    canonical_path: String,
    branch: Option<String>,
    /// Closed sessions belonging to this worktree, newest-first
    /// (matches `SessionManager::closed`'s sort). Already capped by
    /// the retention sweep, so we render every row here without a
    /// per-render slice. Used to drive the per-worktree history
    /// disclosure in the sidebar — mirrors C#
    /// `WorktreeViewModel.History`.
    closed_sessions: Vec<ClosedSessionRow>,
    item: Option<WorktreeItem>,
}

/// The board item a dispatch made a worktree for.
#[derive(Clone)]
struct WorktreeItem {
    board_url: String,
    item_id: String,
    number: u32,
}

/// Resolve a persisted `Session.agent_id` to the display name the
/// sidebar's closed-session history row should show ("Claude Code",
/// "Copilot CLI", …). Routed through [`codescope_core::AgentRegistry`]
/// so the registry stays the single source of truth — no hard-coded
/// id → label map drifts out of sync when an agent is renamed.
///
/// Normalises the id before lookup so legacy / loosely-spelled values
/// resolve too:
/// - ASCII-lowercase (registry lookup is already case-insensitive,
///   this just lets us split on a known case).
/// - First `-` / `_` / whitespace-delimited token, so `"claude-code"`
///   (an alias the C# build round-trips in some configs) maps to
///   `"claude"`.
///
/// Returns `None` for unknown / empty ids; the caller falls back to
/// `"shell"` so plain pty tabs still render with a friendly label.
fn history_agent_display_name(agent_id: &str) -> Option<&'static str> {
    use std::sync::OnceLock;
    static REGISTRY: OnceLock<codescope_core::AgentRegistry> = OnceLock::new();
    let registry = REGISTRY.get_or_init(codescope_core::AgentRegistry::with_built_ins);

    let normalized = agent_id.to_ascii_lowercase();
    let first_token = normalized
        .split(|c: char| c == '-' || c == '_' || c.is_whitespace())
        .find(|s| !s.is_empty())?;
    let profile = registry.get_by_id(first_token)?;
    // Match the agent id back to a `&'static str` literal so the
    // closed-row label can stay a non-allocating return type — the
    // built-in defaults are stable strings, and any custom
    // override would arrive via a different code path.
    Some(match profile.id.as_str() {
        "claude" => "Claude Code",
        "copilot" => "Copilot CLI",
        "opencode" => "OpenCode",
        "pi" => "Pi",
        "codex" => "Codex",
        "gemini" => "Gemini CLI",
        _ => return None,
    })
}

/// One open tab, as the sidebar lists it under its worktree row.
/// Built by AppShell (which owns the tabs and their telemetry) and
/// pushed through [`Sidebar::set_live_sessions`].
#[derive(Debug, Clone, PartialEq)]
pub struct LiveSessionRow {
    /// `Tab::id` — what a click hands back in [`SidebarEvent::FocusTab`].
    pub tab_id: u64,
    /// Rename, else content title, else agent name, else `"shell"`.
    pub label: SharedString,
    /// Agent activity; `None` for a tab with no adopted agent session
    /// (a plain shell, or an agent that hasn't written yet).
    pub dot: Option<SessionDot>,
    /// The tab the user is looking at right now.
    pub focused: bool,
}

/// Display data for a single closed-session row inside a worktree's
/// history disclosure. Snapshotted at render time so the per-row
/// listener closure can hold an owned `session_id` without keeping
/// a borrow on `self.projects`.
#[derive(Clone)]
struct ClosedSessionRow {
    session_id: String,
    label: SharedString,
    closed_at: Option<String>,
}

pub struct Sidebar {
    projects: ProjectsConfig,
    /// Index of the currently-selected project. `None` when no
    /// projects exist yet.
    selected: Option<usize>,
    theme: Arc<Theme>,
    /// Where `projects.json` and `layout.json` live. Threaded in so
    /// add/remove + selection changes can persist without re-detecting
    /// the env.
    paths: Arc<AppPaths>,
    /// In-memory copy of `layout.json` — kept in sync as the user
    /// changes selection so a save-on-change writes out the full
    /// (correct) struct, not just the field we touched.
    layout: LayoutState,
    /// Currently-open project context menu, if any.
    menu: Option<OpenMenu>,
    /// Currently-open nested submenu, if any. Always pairs with an
    /// open [`Self::menu`]; closing the parent menu also closes this.
    /// Mirrors WPF's at-most-one-open submenu pairing — the
    /// MenuItem.IsSubmenuOpen flag on the parent row.
    open_submenu: Option<OpenSubmenu>,
    /// Currently-open "New worktree from branch…" dialog, if any.
    /// At most one dialog at a time — opening another would race
    /// against an in-flight `git worktree add` call from the first.
    dialog: Option<NewWorktreeDialogState>,
    /// Currently-open "Add project" dialog, if any. Mutually
    /// exclusive with `dialog`: the "+" button only opens this one
    /// when no other dialog is showing.
    new_project_dialog: Option<NewProjectDialogState>,
    /// Per-worktree clean/dirty state, keyed by absolute path.
    /// Updated by the background poller spawned via
    /// `start_dirty_poll`, which `AppShell::new` calls from inside
    /// the `cx.new(|cx| { … })` closure that builds the Sidebar
    /// entity (we can't call it from `Sidebar::new` itself because
    /// that signature has no `Context<Sidebar>`). `None` = unknown
    /// (still loading), `Some(true)` = dirty, `Some(false)` =
    /// clean. The render loop maps that to a tiny status dot next
    /// to each worktree row. Mirrors the C# build's
    /// `WorktreePoller` cache.
    dirty_state: HashMap<String, bool>,
    /// Ids of remote-shell projects (#323) that currently have at
    /// least one live tab. Drives the accent rail + green dot on the
    /// command row — the path-keyed `active_paths` set can't carry
    /// them because those tabs have no working directory.
    remote_live_project_ids: HashSet<String>,
    /// Rich per-worktree git status: branch, numstat diff, and
    /// ahead/behind counts. Keyed by absolute path, populated by
    /// `start_git_status_poll` (also every 5 s). `None` while the
    /// first poll tick hasn't completed yet; callers should treat
    /// absence as "unknown / loading" and fall back to cached
    /// `dirty_state` for the dirty dot. Mirrors the intent of the
    /// C# build's `WorktreePoller` but adds the richer data the
    /// status bar needs.
    git_status: HashMap<String, GitStatus>,
    /// Worktree paths git has told us are *not* inside a working
    /// tree, with the time of that verdict. A project added on a home
    /// directory or a sync folder (repos nested a level down, or none
    /// at all) has nothing for the git pollers, the worktree menus,
    /// or the branch labels to work with — this map gates all of
    /// them. Runtime only, never persisted: the user can `git init`
    /// later, so the git-status poller re-probes entries older than
    /// [`NON_REPO_REPROBE`] and drops them once git says yes (#338).
    non_repo_paths: HashMap<String, Instant>,
    /// Bumped each time an in-app flow adds or drops a worktree row
    /// ("New worktree", "Delete worktree"). The discovery poll reads
    /// it before scanning and throws the scan away if it moved: a list
    /// taken while `git worktree remove` was still running can name
    /// the tree the user just deleted (adopting it would put the row
    /// straight back), and a row created mid-scan has no disk facts
    /// yet to match git's spelling of its path against.
    worktree_edits: u64,
    /// "New worktree" creations whose `git worktree add` is still
    /// running on the background executor (#342). Each renders a
    /// "creating…" row under its project, and the discovery poll skips
    /// that project (and that path) until it lands: git lists a
    /// half-made worktree before its checkout is done.
    pending_worktrees: PendingWorktrees,
    /// Cached "open PR URL for this worktree" lookup, keyed by the
    /// worktree's absolute path. The value tracks both the branch
    /// the lookup ran against (so a branch switch invalidates the
    /// cache) and an in-flight `Pending` marker (so a rapid double-
    /// click on the worktree row can't spawn two concurrent `gh pr
    /// list` processes). A missing key means we haven't asked yet;
    /// opening the menu kicks off a fetch when the branch is known.
    /// Mirrors the cached `WorktreeViewModel.PullRequest` slot the
    /// C# build's `PullRequestStatusPoller` writes into. Cache is
    /// per-process, in-memory only — no on-disk persistence, since
    /// the URL can shift if the PR is closed and re-opened.
    pr_urls: HashMap<String, PrLookup>,
    /// Project ids the user has explicitly collapsed. Projects start
    /// expanded by default; toggling the chevron adds/removes the id
    /// here. Mirrors the C# `TreeViewItem.IsExpanded` state per
    /// project — except the C# build hangs that off WPF's tree
    /// control, while we keep an explicit `HashSet<String>` so the
    /// render loop can decide visibility without per-row state.
    /// Hydrated from `layout.collapsed_projects` on construction and
    /// flushed back via `save_layout` whenever the user toggles a
    /// chevron, so the disclosure state survives a restart.
    collapsed_projects: HashSet<String>,
    /// Section headers the user has collapsed (#374): group ids, plus
    /// [`OTHER_PROJECT_GROUP_KEY`] for "Other". Persisted to
    /// `layout.collapsed_project_groups` like `collapsed_projects`.
    collapsed_project_groups: HashSet<String>,
    /// One dot per live adopted session, keyed by canonicalised
    /// worktree path, in tab order. Feeds the dots on collapsed group
    /// and project rows (#374). Pushed with `busy_paths` /
    /// `active_paths` by [`Sidebar::set_session_paths`].
    session_dots: HashMap<String, Vec<SessionDot>>,
    /// Open tabs per canonicalised worktree path, in tab order — one
    /// row each under the worktree row. Pushed by
    /// [`Sidebar::set_live_sessions`].
    live_sessions: HashMap<String, Vec<LiveSessionRow>>,
    /// Drop slot under the cursor during a project / group drag
    /// (#374). Stale once the drag ends without a drop — render only
    /// trusts it while `cx.has_active_drag()`.
    drop_hover: Option<DropHover>,
    /// Worktree rows whose closed-session history disclosure is
    /// expanded. Keyed by `"{project_id}/{worktree_id}"` so primary
    /// rows from different projects don't collide. Defaults to
    /// collapsed; toggling the chevron flips the entry. Process-local
    /// only — mirrors `WorktreeViewModel.IsExpanded` in the C# build,
    /// which is also a per-process flag (WPF tree-view state).
    expanded_worktrees: HashSet<String>,
    /// Canonicalised paths (via [`codescope_core::path_canon::canonicalize_path`])
    /// whose adopted agent session is currently in `Busy` or
    /// `PendingToolUse` state. Drives the red `busy` dot on the
    /// worktree row plus the red propagation dot on a collapsed
    /// project row. Pushed by [`Sidebar::set_session_paths`] from
    /// `AppShell::start_telemetry_poll`. Mirrors the C# build's
    /// `WorktreeViewModel.HasBusySession`/`DotState` derived state.
    busy_paths: HashSet<String>,
    /// Canonicalised paths that have at least one live adopted
    /// session (regardless of busy/idle). Drives the left-edge accent
    /// rail on worktree rows and the idle (green) dot state. Mirrors
    /// the C# `WorktreeViewModel.HasActiveSession` boolean — same
    /// 2 px rail trigger on the sidebar row chrome.
    active_paths: HashSet<String>,
    /// Canonicalised worktree path of the *currently focused* tab (the
    /// active tab in the focused group), or `None` when no tab is
    /// focused or it has no working directory. The path is stored as-is;
    /// if it doesn't match any tracked worktree row (e.g. a tab opened
    /// in an unrelated directory) it simply highlights nothing — the
    /// render does the matching, so no up-front filtering is needed.
    /// Distinct from `active_paths`, which marks *every* worktree with a
    /// live session:
    /// this marks the single row the user is looking at right now.
    /// Drives the accent-tinted "active context" wash on the matching
    /// worktree row and a fainter wash on its parent project row (so a
    /// collapsed project still shows the active tab is inside it). Pushed
    /// by `AppShell::push_sidebar_active_context` (issue #248). A new
    /// Rust behaviour — the C# build never followed the focused tab.
    active_context_path: Option<String>,
    /// Whether the Overview panel is currently on stage. Pushed by
    /// `AppShell::set_show_overview`; drives the footer "Overview"
    /// button's active look (accent rail + accent foreground) so the
    /// user can see at a glance which mode the workspace is in.
    /// Mirrors the C# `Sidebar.OverviewButton`'s `IsOverviewVisible`
    /// DataTrigger.
    overview_visible: bool,
    board_visible: bool,
    /// Items on the boards that need the user, pushed by `AppShell`'s board poll.
    board_needs_you: usize,
    bots: BotsSidebar,
    /// Registry of agent profiles (claude / codex / opencode / copilot
    /// / pi by default, plus any `settings.agents` overrides). Threaded
    /// in from `AppShell` so the worktree + project context menus can
    /// render one "New {DisplayName} session" row per profile and pick
    /// the user-flagged default. Mirrors C# `SidebarViewModel.AvailableAgents`
    /// driving `BuildAgentChoices` in `SidebarView.xaml.cs`.
    agent_registry: AgentRegistry,
    /// Case-insensitive substring filter applied to project and
    /// worktree rows (matched against project name, worktree branch,
    /// and folder leaf). Empty → no filtering. Lives in memory only;
    /// not persisted to `layout.json` because a stale filter on next
    /// launch would just look like the projects vanished. Mirrors C#
    /// `SidebarViewModel.FilterText` (process-local).
    filter: String,
    /// Focus handle for the filter input so on_key_down fires only
    /// when the user has clicked into the search box. Without it, the
    /// sidebar would swallow every keystroke globally.
    filter_focus: FocusHandle,
    /// Global blink phase for the sidebar-owned dialog input carets.
    /// Flipped on a 530 ms cadence by [`Self::start_text_blink`].
    /// Mirrors `AppShell::text_blink_phase`; the two ticks are
    /// independent timers but on the same 530 ms grid so adjacent
    /// inputs across the two entities flip in step.
    pub(crate) text_blink_phase: bool,
}

impl Sidebar {
    pub fn new(
        projects: ProjectsConfig,
        layout: LayoutState,
        theme: Arc<Theme>,
        paths: Arc<AppPaths>,
        agent_registry: AgentRegistry,
        filter_focus: FocusHandle,
    ) -> Self {
        // Restore last-opened project if it still exists. Falls back
        // to the first project when the saved id is gone (project
        // removed between sessions) or absent (first launch).
        let selected = match layout.selected_project_id.as_deref() {
            Some(id) => projects.projects.iter().position(|p| p.id == id),
            None => None,
        }
        .or_else(|| (!projects.projects.is_empty()).then_some(0));
        // Restore collapsed-project ids from disk, dropping any ids
        // that no longer match a known project so a removed-then-
        // re-added project doesn't inherit a stale collapsed flag.
        // Mirror the filtered set back into `layout.collapsed_projects`
        // (sorted) so any later `save_layout()` (selection change,
        // add/remove project) doesn't resurrect the stale ids we
        // dropped here.
        let live: HashSet<&str> =
            projects.projects.iter().map(|p| p.id.as_str()).collect();
        let collapsed_projects: HashSet<String> = layout
            .collapsed_projects
            .iter()
            .filter(|id| live.contains(id.as_str()))
            .cloned()
            .collect();
        let mut layout = layout;
        let mut filtered: Vec<String> = collapsed_projects.iter().cloned().collect();
        filtered.sort();
        layout.collapsed_projects = filtered;
        // Same restore-and-prune for collapsed section headers (#374).
        let collapsed_project_groups: HashSet<String> = layout
            .collapsed_project_groups
            .iter()
            .filter(|key| is_live_group_key(&projects, key))
            .cloned()
            .collect();
        let mut filtered: Vec<String> = collapsed_project_groups.iter().cloned().collect();
        filtered.sort();
        layout.collapsed_project_groups = filtered;
        Self {
            projects,
            selected,
            theme,
            paths,
            layout,
            menu: None,
            open_submenu: None,
            dialog: None,
            new_project_dialog: None,
            dirty_state: HashMap::new(),
            remote_live_project_ids: HashSet::new(),
            git_status: HashMap::new(),
            non_repo_paths: HashMap::new(),
            worktree_edits: 0,
            pending_worktrees: PendingWorktrees::default(),
            pr_urls: HashMap::new(),
            collapsed_projects,
            collapsed_project_groups,
            session_dots: HashMap::new(),
            live_sessions: HashMap::new(),
            drop_hover: None,
            expanded_worktrees: HashSet::new(),
            busy_paths: HashSet::new(),
            active_paths: HashSet::new(),
            active_context_path: None,
            overview_visible: false,
            board_visible: false,
            board_needs_you: 0,
            bots: BotsSidebar::default(),
            agent_registry,
            filter: String::new(),
            filter_focus,
            text_blink_phase: true,
        }
    }

    /// `true` when a sidebar-owned text input is on screen — the
    /// "Add project" or "New worktree from branch" dialog. The
    /// blink timer uses this to skip `cx.notify()` on idle ticks so
    /// the sidebar doesn't redraw twice a second when nothing's
    /// open.
    fn any_text_input_visible(&self) -> bool {
        self.dialog.is_some() || self.new_project_dialog.is_some()
    }

    /// Drive the caret blink for the sidebar-owned dialogs
    /// ("Add project", "New worktree from branch"; rename, settings
    /// and command palette live on AppShell with their own timer).
    /// Shares the [`crate::app::TEXT_BLINK_PERIOD`] cadence so paired
    /// inputs across the two entities flip in lockstep — two timers
    /// on the same ms-grid drift by at most one tick across a
    /// session, imperceptible to the eye. Notify is gated on
    /// [`any_text_input_visible`] so an idle sidebar doesn't repaint
    /// for nothing.
    pub fn start_text_blink(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(crate::app::TEXT_BLINK_PERIOD)
                    .await;
                if this.upgrade().is_none() {
                    break;
                }
                let _ = this.update(cx, |this, cx| {
                    this.text_blink_phase = !this.text_blink_phase;
                    if this.any_text_input_visible() {
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    /// Reset the caret to "visible" right now — called from every
    /// dialog key handler that mutates an input buffer.
    pub fn wake_text_blink(&mut self, cx: &mut Context<Self>) {
        if !self.text_blink_phase {
            self.text_blink_phase = true;
            cx.notify();
        }
    }

    /// Push the current Overview-panel visibility into the sidebar so
    /// the footer "Overview" button renders the right active look.
    /// Called by `AppShell::set_show_overview` so the indicator stays
    /// in lockstep with the panel state. No-op when the flag is
    /// unchanged so we don't notify on idle ticks.
    pub fn set_overview_visible(&mut self, value: bool, cx: &mut Context<Self>) {
        if self.overview_visible == value {
            return;
        }
        self.overview_visible = value;
        cx.notify();
    }

    pub fn set_board_visible(&mut self, value: bool, cx: &mut Context<Self>) {
        if self.board_visible != value {
            self.board_visible = value;
            cx.notify();
        }
    }

    /// Set how many items on the boards need the user, which the footer "Board" button shows
    /// while it is more than none.
    pub fn set_board_needs_you(&mut self, value: usize, cx: &mut Context<Self>) {
        if self.board_needs_you != value {
            self.board_needs_you = value;
            cx.notify();
        }
    }

    /// Show the bots of the paired hosts; a value equal to the shown one re-renders nothing.
    pub fn set_bots(&mut self, value: BotsSidebar, cx: &mut Context<Self>) {
        if self.bots == value {
            return;
        }
        self.bots = value;
        cx.notify();
    }

    /// Refresh the per-path agent activity snapshot used to colour
    /// the worktree-row state dot and surface the busy-child marker
    /// on collapsed project rows. Inputs are already canonicalised by
    /// the caller (see `codescope_core::path_canon::canonicalize_path`)
    /// — folding two paths to the same key here would either duplicate
    /// the work on every poll or hide subtle bugs where the caller
    /// forgot to canonicalise. No-op + no notify when neither set
    /// changed, so the 250 ms busy-poll doesn't trigger a redraw on
    /// every tick.
    ///
    /// Mirrors the implicit data flow the C# build gets for free:
    /// `WorktreeViewModel` listens to its child `SessionTabViewModel`s'
    /// `Status` changes and republishes `DotState` / `HasBusySession`.
    /// The Rust port doesn't have per-VM observable bindings, so
    /// `AppShell::start_telemetry_poll` recomputes both sets after
    /// each poll and pushes them down here.
    pub fn set_session_paths(
        &mut self,
        busy: HashSet<String>,
        active: HashSet<String>,
        dots: HashMap<String, Vec<SessionDot>>,
        cx: &mut Context<Self>,
    ) {
        if busy == self.busy_paths && active == self.active_paths && dots == self.session_dots {
            return;
        }
        self.busy_paths = busy;
        self.active_paths = active;
        self.session_dots = dots;
        cx.notify();
    }

    /// Replace the open-tab rows listed under each worktree. No-op +
    /// no notify when unchanged, same as [`Self::set_session_paths`].
    pub fn set_live_sessions(
        &mut self,
        rows: HashMap<String, Vec<LiveSessionRow>>,
        cx: &mut Context<Self>,
    ) {
        if rows == self.live_sessions {
            return;
        }
        self.live_sessions = rows;
        cx.notify();
    }

    /// Set which remote-shell projects (#323) currently have a live
    /// tab. No-op + no notify when unchanged, same as
    /// [`Self::set_session_paths`].
    pub fn set_remote_live_project_ids(&mut self, ids: HashSet<String>, cx: &mut Context<Self>) {
        if ids == self.remote_live_project_ids {
            return;
        }
        self.remote_live_project_ids = ids;
        cx.notify();
    }

    /// Set the focused tab's worktree path (canonicalised by the
    /// caller) so the matching sidebar row gets the accent-tinted
    /// "active context" wash. `None` clears it (e.g. the last tab in
    /// the workspace was closed). No-op + no notify when unchanged, so
    /// re-pushing the same context on a redraw is free. Issue #248.
    pub fn set_active_context(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        if self.active_context_path == path {
            return;
        }
        self.active_context_path = path;
        cx.notify();
    }

    /// Flip the expand / collapse state for a worktree's history
    /// disclosure. Default is collapsed. Re-renders via `cx.notify`.
    fn toggle_worktree_expanded(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.expanded_worktrees.contains(key) {
            self.expanded_worktrees.remove(key);
        } else {
            self.expanded_worktrees.insert(key.to_owned());
        }
        cx.notify();
    }

    /// Flip the collapse / expand state for the project at `id`.
    /// Default is expanded; toggling for the first time collapses,
    /// next toggle expands. Re-renders via `cx.notify`.
    fn toggle_project_collapsed(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.collapsed_projects.contains(id) {
            self.collapsed_projects.remove(id);
        } else {
            self.collapsed_projects.insert(id.to_owned());
        }
        self.sync_layout_collapsed_projects();
        self.save_layout();
        cx.notify();
    }

    /// Mirror the in-memory `collapsed_projects` set onto the in-memory
    /// `LayoutState` copy so the next `save_layout` writes the current
    /// disclosure state. Sorted for stable on-disk ordering — handy
    /// for diffs and hand-edits.
    fn sync_layout_collapsed_projects(&mut self) {
        let mut ids: Vec<String> = self.collapsed_projects.iter().cloned().collect();
        ids.sort();
        self.layout.collapsed_projects = ids;
        let mut keys: Vec<String> = self.collapsed_project_groups.iter().cloned().collect();
        keys.sort();
        self.layout.collapsed_project_groups = keys;
    }

    /// Flip a section header's collapse state (#374). `key` is the
    /// group id or [`OTHER_PROJECT_GROUP_KEY`].
    fn toggle_project_group_collapsed(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.collapsed_project_groups.remove(key) {
            self.collapsed_project_groups.insert(key.to_owned());
        }
        self.sync_layout_collapsed_projects();
        self.save_layout();
        cx.notify();
    }

    /// Drop any `collapsed_projects` entries that no longer exist in
    /// the current `projects.projects` list. Called after every
    /// mutation that removes or replaces project rows so the set
    /// can't grow monotonically across a long-running session
    /// (project removed → its id sat there forever; same id later
    /// re-added would inherit the stale collapsed flag).
    fn prune_collapsed_projects(&mut self) {
        if self.collapsed_projects.is_empty() && self.collapsed_project_groups.is_empty() {
            return;
        }
        let live: HashSet<&str> = self.projects.projects.iter().map(|p| p.id.as_str()).collect();
        let before = self.collapsed_projects.len() + self.collapsed_project_groups.len();
        self.collapsed_projects.retain(|id| live.contains(id.as_str()));
        let projects = &self.projects;
        self.collapsed_project_groups.retain(|key| is_live_group_key(projects, key));
        if self.collapsed_projects.len() + self.collapsed_project_groups.len() != before {
            // Pruning ran before persistence existed, so callers got
            // away with leaving the on-disk copy alone. Now that we
            // persist, mirror the cleaned set back into `layout` so
            // the next save reflects reality. Caller decides whether
            // to flush — keeping it lockstep with the existing
            // `replace_projects` / `remove_project` write order is
            // their job.
            self.sync_layout_collapsed_projects();
        }
    }

    /// Spawn the dirty-state polling loop. Runs every
    /// `DIRTY_POLL_INTERVAL` and walks every known worktree path,
    /// running `git status --porcelain`. Per-call latency is in the
    /// 10–50 ms range on small repos, low single-digit seconds on
    /// large ones — both well below the poll interval. The loop
    /// dies when the entity drops (`update` returns Err). Mirrors
    /// the C# build's `WorktreePoller`.
    ///
    /// Called from `AppShell::new` after the entity is constructed;
    /// can't run inside `Sidebar::new` itself because we don't have
    /// `cx.spawn` access until we're past the constructor.
    pub fn start_dirty_poll(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(DIRTY_POLL_INTERVAL).await;
                if this.upgrade().is_none() {
                    break;
                }
                // Snapshot every worktree path under each project
                // into a `HashSet` so duplicates (primary worktree
                // also listed under `worktrees`, two projects sharing
                // a path, …) only run `git status` once per tick.
                let paths: HashSet<String> = match this.update(cx, |this, _| {
                    this.projects
                        .projects
                        .iter()
                        .flat_map(|p| {
                            // Primary path counts too — the Sidebar
                            // only renders non-primary worktrees, but
                            // we still want the dirty-state cache
                            // populated for the project row's
                            // worktree. Remote-shell projects have an
                            // empty path and no worktrees — the
                            // `is_empty` filter keeps them out so we
                            // never shell out to git against "".
                            // Paths git has already ruled out as
                            // working trees are skipped too — the
                            // git-status poller owns the slow
                            // re-probe (#338).
                            std::iter::once(p.path.clone())
                                .chain(p.worktrees.iter().map(|wt| wt.path.clone()))
                                .filter(|path| !path.is_empty())
                                .filter(|path| !this.non_repo_paths.contains_key(path))
                        })
                        .collect()
                }) {
                    Ok(p) => p,
                    Err(_) => break,
                };
                let known: HashSet<String> = paths.clone();
                let updates: Vec<(String, bool)> = cx
                    .background_spawn(async move {
                        paths
                            .into_iter()
                            .filter_map(|p| {
                                let path = std::path::PathBuf::from(&p);
                                codescope_core::git::is_dirty(&path)
                                    .ok()
                                    .map(|dirty| (p, dirty))
                            })
                            .collect()
                    })
                    .await;
                if this
                    .update(cx, |this, cx| {
                        let mut changed = false;
                        // Prune cache entries for paths that no longer
                        // exist in the current project list — projects
                        // / worktrees can be removed between ticks and
                        // the map would otherwise grow stale.
                        let prev_len = this.dirty_state.len();
                        this.dirty_state.retain(|path, _| known.contains(path));
                        if this.dirty_state.len() != prev_len {
                            changed = true;
                        }
                        // Same prune for the PR URL cache — paths that
                        // are no longer in any project must drop their
                        // cached `Resolved` / `Pending` entries.
                        this.pr_urls.retain(|path, _| known.contains(path));
                        for (path, dirty) in updates {
                            let prev = this.dirty_state.insert(path, dirty);
                            if prev != Some(dirty) {
                                changed = true;
                            }
                        }
                        if changed {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    /// Spawn the git-status polling loop. Runs every
    /// [`DIRTY_POLL_INTERVAL`] (shared constant with the dirty poll —
    /// same 5 s cadence) and walks every known worktree path, running
    /// three git queries per path: `symbolic-ref`, `diff --numstat`, and
    /// `rev-list --left-right --count`. Results are cached in
    /// `self.git_status` and exposed via [`Self::git_status_for`].
    ///
    /// Called from `AppShell::new` alongside `start_dirty_poll`;
    /// both loops share the same interval so the two polls run
    /// roughly in sync (within the same 5 s window) without
    /// coordinating with each other.
    pub fn start_git_status_poll(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            // The first tick runs without waiting so a freshly
            // launched window learns which projects aren't
            // repositories (and every branch label) right away
            // instead of after a 5 s blank; later ticks keep the
            // shared cadence.
            let mut first_tick = true;
            loop {
                if !first_tick {
                    cx.background_executor().timer(DIRTY_POLL_INTERVAL).await;
                }
                first_tick = false;
                if this.upgrade().is_none() {
                    break;
                }
                // Snapshot every worktree path into a de-duplicated set
                // (same de-dup + empty-path rationale as
                // start_dirty_poll). `known` is the full set — it
                // prunes the caches — while `paths` drops non-repo
                // verdicts younger than `NON_REPO_REPROBE` so a plain
                // folder costs one probe a minute, not one per tick.
                let (known, paths): (HashSet<String>, HashSet<String>) =
                    match this.update(cx, |this, _| {
                        let now = Instant::now();
                        let known: HashSet<String> = this
                            .projects
                            .projects
                            .iter()
                            .flat_map(|p| {
                                std::iter::once(p.path.clone())
                                    .chain(p.worktrees.iter().map(|wt| wt.path.clone()))
                                    .filter(|path| !path.is_empty())
                            })
                            .collect();
                        let paths: HashSet<String> = known
                            .iter()
                            .filter(|path| {
                                this.non_repo_paths.get(*path).is_none_or(|probed| {
                                    now.duration_since(*probed) >= NON_REPO_REPROBE
                                })
                            })
                            .cloned()
                            .collect();
                        (known, paths)
                    }) {
                        Ok(p) => p,
                        Err(_) => break,
                    };
                let updates: Vec<(String, Option<GitStatus>)> = cx
                    .background_spawn(async move {
                        paths
                            .into_iter()
                            .filter_map(|p| {
                                // Fail-soft on I/O errors (git binary
                                // missing): skip the entry, the next
                                // tick retries. `Ok(None)` — "not a
                                // worktree" — is a real answer and is
                                // carried through so the path lands in
                                // `non_repo_paths` (#338).
                                codescope_core::git::git_status(std::path::Path::new(&p))
                                    .ok()
                                    .map(|s| (p, s))
                            })
                            .collect()
                    })
                    .await;
                if this
                    .update(cx, |this, cx| {
                        let mut changed = false;
                        // Branches that flipped this tick. Emitted as
                        // `WorktreeBranchChanged` so AppShell can
                        // rewrite the title of every tab pinned to
                        // the worktree path — `git checkout other`
                        // inside the pty has to be reflected in the
                        // tab strip, mirroring C#
                        // `RefreshTabTitlesForWorktree`.
                        let mut branch_changes: Vec<(String, String)> = Vec::new();
                        // Prune stale paths (removed projects / worktrees).
                        let prev_len = this.git_status.len();
                        this.git_status.retain(|path, _| known.contains(path));
                        if this.git_status.len() != prev_len {
                            changed = true;
                        }
                        let prev_len = this.non_repo_paths.len();
                        this.non_repo_paths.retain(|path, _| known.contains(path));
                        if this.non_repo_paths.len() != prev_len {
                            changed = true;
                        }
                        for (path, status) in updates {
                            let Some(status) = status else {
                                // Not a working tree. Record (or
                                // refresh) the verdict and drop any
                                // status a previous life of this path
                                // left behind — `git init` undone, a
                                // `.git` moved away.
                                let fresh = this
                                    .non_repo_paths
                                    .insert(path.clone(), Instant::now())
                                    .is_none();
                                if fresh || this.git_status.remove(&path).is_some() {
                                    changed = true;
                                }
                                continue;
                            };
                            // A path git now recognises again — the
                            // user ran `git init` since the last
                            // verdict — leaves the non-repo set.
                            if this.non_repo_paths.remove(&path).is_some() {
                                changed = true;
                            }
                            // Single hash lookup: `insert` returns the
                            // prior value (if any), which we both
                            // compare for change-detection and read
                            // the previous branch from. A pre-`insert`
                            // `get` would mean two hash lookups per
                            // worktree per 5 s tick — cheap individually
                            // but worth avoiding at the typical
                            // worktree count.
                            let prev = this.git_status.insert(path.clone(), status.clone());
                            // Emit only when the branch slot itself
                            // changed — a numstat-only delta (lines
                            // edited but same HEAD branch) shouldn't
                            // trigger a tab re-title. Also catches
                            // first-time observation: prev is None
                            // until the first tick lands, so a tab
                            // spawned with a spawn-time branch hint
                            // gets confirmed / corrected on the first
                            // poll.
                            // `branch_name()` (not the raw `branch`
                            // field) so a detached HEAD — whose slot
                            // holds the short-SHA stand-in — never
                            // retitles tabs to a hex string (#319);
                            // the tab keeps its last real title until
                            // a branch is checked out again.
                            let prev_branch = prev.as_ref().and_then(|s| s.branch_name());
                            if let Some(name) = status.branch_name()
                                && prev_branch != Some(name)
                                && !name.is_empty()
                            {
                                branch_changes.push((path.clone(), name.to_string()));
                            }
                            if prev.as_ref() != Some(&status) {
                                changed = true;
                            }
                        }
                        for (path, branch) in branch_changes {
                            cx.emit(SidebarEvent::WorktreeBranchChanged {
                                path: PathBuf::from(path),
                                branch,
                            });
                        }
                        if changed {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    /// Spawn the PR-status polling loop. Runs every
    /// [`PR_POLL_INTERVAL`] (60 s) and walks every worktree whose live
    /// branch is known, shelling out to `gh pr list` once per
    /// (path, branch) pair. Results land in `self.pr_urls` as
    /// `Resolved { info: Some(_) | None }` — `None` covers "no open
    /// PR / gh not installed / call failed" and stays cached so the
    /// next tick doesn't re-spawn until the branch changes.
    ///
    /// Network work is dispatched through `cx.background_spawn` so
    /// the UI thread never blocks on `gh`. Mirrors the C# build's
    /// `PullRequestStatusPoller` minus the per-worktree exponential
    /// backoff (which only kicks in on persistent failures; the
    /// uniform 60 s cadence is cheap enough at the typical worktree
    /// count to justify deferring backoff to a follow-up).
    ///
    /// Called from `AppShell::new` alongside `start_dirty_poll` and
    /// `start_git_status_poll`. Same lifetime — dies when the entity
    /// drops.
    pub fn start_pr_poll(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(PR_POLL_INTERVAL).await;
                if this.upgrade().is_none() {
                    break;
                }
                // Snapshot every (path, branch) pair we should poll.
                // A worktree without a live branch (no git_status tick
                // yet and no persisted branch) is skipped — the next
                // tick will pick it up once the git-status poller
                // populates the cache. Pairs are de-duplicated by
                // path to avoid double-polling when the same path is
                // listed under multiple projects.
                let targets: Vec<(String, String)> = match this
                    .update(cx, |this, _| {
                        let mut seen: HashSet<String> = HashSet::new();
                        let mut out: Vec<(String, String)> = Vec::new();
                        for project in &this.projects.projects {
                            // No path, no branch, no PR — skip
                            // remote-shell projects outright.
                            if project.is_remote_shell() {
                                continue;
                            }
                            let entries = std::iter::once((
                                project.path.clone(),
                                None::<String>,
                            ))
                            .chain(
                                project.worktrees.iter().map(|wt| {
                                    (wt.path.clone(), wt.branch.clone())
                                }),
                            );
                            for (path, persisted_branch) in entries {
                                if !seen.insert(path.clone()) {
                                    continue;
                                }
                                let branch = this
                                    .git_status
                                    .get(&path)
                                    .and_then(|s| s.branch_name().map(str::to_string))
                                    .or(persisted_branch);
                                if let Some(branch) = branch
                                    && !branch.is_empty()
                                {
                                    out.push((path, branch));
                                }
                            }
                        }
                        out
                    }) {
                    Ok(v) => v,
                    Err(_) => break,
                };

                if targets.is_empty() {
                    continue;
                }

                // Run all `gh` calls sequentially on the background
                // executor. Per-call latency is the dominant cost
                // here (network + auth), but gh's own concurrency
                // story is best-effort and we'd rather not fan out
                // and hammer the API — at worst a 60 s tick walks N
                // worktrees serially and finishes well inside the
                // next tick window. Each result records the branch
                // it was fetched against so the apply step below can
                // detect a branch switch between dispatch and
                // completion (rare but possible).
                let results: Vec<(String, String, Option<PullRequestInfo>)> = cx
                    .background_spawn(async move {
                        targets
                            .into_iter()
                            .map(|(path, branch)| {
                                let info = codescope_core::pr::fetch_for_branch(
                                    std::path::Path::new(&path),
                                    &branch,
                                );
                                (path, branch, info)
                            })
                            .collect()
                    })
                    .await;

                if this
                    .update(cx, |this, cx| {
                        let mut changed = false;
                        for (path, branch, info) in results {
                            // Drop the result if the worktree was
                            // removed or its branch shifted while gh
                            // was running. The lazy `open_worktree_menu`
                            // fetch + the next tick will reconverge.
                            let live_branch = this
                                .git_status
                                .get(&path)
                                .and_then(|s| s.branch_name().map(str::to_string))
                                .or_else(|| {
                                    this.projects
                                        .projects
                                        .iter()
                                        .flat_map(|p| {
                                            std::iter::once((p.path.clone(), None))
                                                .chain(p.worktrees.iter().map(|wt| {
                                                    (wt.path.clone(), wt.branch.clone())
                                                }))
                                        })
                                        .find(|(p, _)| p == &path)
                                        .and_then(|(_, b)| b)
                                });
                            if live_branch.as_deref() != Some(branch.as_str()) {
                                continue;
                            }
                            // A `Pending` against a different branch
                            // means a fresher lazy fetch is in flight;
                            // don't clobber it with this poll's stale
                            // answer.
                            if matches!(
                                this.pr_urls.get(&path),
                                Some(PrLookup::Pending { branch: b }) if b != &branch
                            ) {
                                continue;
                            }
                            let next = PrLookup::Resolved {
                                branch: branch.clone(),
                                info,
                            };
                            let prev = this.pr_urls.insert(path, next.clone());
                            if prev.as_ref() != Some(&next) {
                                changed = true;
                            }
                        }
                        if changed {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    /// Spawn the worktree-discovery loop. Every
    /// [`WORKTREE_DISCOVERY_INTERVAL`] it runs `git worktree list`
    /// for each repository project, probes every stored path on disk,
    /// and syncs the rows with what it found (see
    /// [`ProjectsConfig::sync_worktrees`]): a worktree created outside
    /// the app gets a row, and one removed outside the app loses its
    /// row once git has forgotten it and its folder is gone. The first
    /// tick runs straight away, which covers changes made while the
    /// app was closed.
    ///
    /// Called from `AppShell::new` alongside the other pollers. Same
    /// lifetime — dies when the entity drops.
    pub fn start_worktree_discovery_poll(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut first_tick = true;
            loop {
                if !first_tick {
                    cx.background_executor()
                        .timer(WORKTREE_DISCOVERY_INTERVAL)
                        .await;
                }
                first_tick = false;
                if this.upgrade().is_none() {
                    break;
                }
                // `targets` is (project id, repo path) for every
                // project that can have worktrees: remote-shell
                // projects have no path, plain folders (#338) nothing
                // to list. `stored` is every path any project tracks,
                // probed below for the sync's disk facts.
                let snapshot = this.update(cx, |this, _| {
                    let targets: Vec<(String, String)> = this
                        .projects
                        .projects
                        .iter()
                        .filter(|p| !p.is_remote_shell() && !p.path.is_empty())
                        .filter(|p| !this.non_repo_paths.contains_key(&p.path))
                        .map(|p| (p.id.clone(), p.path.clone()))
                        .collect();
                    (this.worktree_edits, targets, this.projects.stored_paths())
                });
                let Ok((edits, targets, stored)) = snapshot else {
                    break;
                };
                if targets.is_empty() {
                    continue;
                }
                let (listed, on_disk) = cx
                    .background_spawn(async move {
                        let listed: Vec<(String, Vec<WorktreeInfo>)> = targets
                            .into_iter()
                            .filter_map(|(id, path)| {
                                // Fail-soft: `git` missing or the path
                                // no longer a repo skips the project
                                // (nothing added, nothing dropped); the
                                // next tick retries.
                                codescope_core::git::list_worktrees(std::path::Path::new(&path))
                                    .ok()
                                    .map(|wts| (id, wts))
                            })
                            .collect();
                        let on_disk: HashMap<String, PathOnDisk> = stored
                            .into_iter()
                            .map(|path| {
                                let disk = PathOnDisk::probe(&path);
                                (path, disk)
                            })
                            .collect();
                        (listed, on_disk)
                    })
                    .await;
                if this
                    .update(cx, |this, cx| {
                        this.sync_discovered_worktrees(edits, &listed, &on_disk, cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    /// Apply one discovery scan. `edits` is the
    /// [`Self::worktree_edits`] value read before the scan started.
    fn sync_discovered_worktrees(
        &mut self,
        edits: u64,
        listed: &[(String, Vec<WorktreeInfo>)],
        on_disk: &HashMap<String, PathOnDisk>,
        cx: &mut Context<Self>,
    ) {
        if edits != self.worktree_edits {
            // A worktree was added or deleted in-app while the scan
            // ran, so it may be stale. The next tick scans afresh.
            return;
        }
        // A "New worktree" still checking out is already listed by
        // git, so adopting it now would race the in-app create for the
        // row: its project sits this scan out, and no other project
        // gets offered its path (see `discovery_view`). Everything
        // else syncs as usual. The create's completion bumps
        // `worktree_edits`, voiding any scan that straddled it.
        let held_back;
        let listed = if self.pending_worktrees.is_empty() {
            listed
        } else {
            held_back = self.pending_worktrees.discovery_view(listed);
            &held_back[..]
        };
        let sync = |cfg: &mut ProjectsConfig| {
            let mut total = WorktreeSync::default();
            for (project_id, wts) in listed {
                let one = cfg.sync_worktrees(project_id, wts, on_disk);
                total.added += one.added;
                total.dropped += one.dropped;
            }
            total
        };
        // Dry run on a copy of what we hold: nearly every tick finds
        // nothing to change, and those must not touch disk.
        if !sync(&mut self.projects.clone()).changed() {
            return;
        }
        // Something changed. Redo it on a fresh read of
        // `projects.json`: AppShell writes that file too (session
        // rows, agent session ids) without mirroring every write
        // here, so saving our copy could drop its changes. Same
        // reload-then-mutate rule AppShell follows.
        let mut next = match ProjectsConfig::load(&self.paths) {
            Ok(cfg) => cfg,
            Err(err) => {
                eprintln!(
                    "warning: failed to reload projects.json before syncing worktrees: {err:#}"
                );
                return;
            }
        };
        let total = sync(&mut next);
        if total.changed() {
            if let Err(err) = next.save(&self.paths) {
                eprintln!("warning: failed to save projects.json after syncing worktrees: {err:#}");
                return;
            }
            eprintln!(
                "info: synced worktrees changed outside CodeScope: {} added, {} dropped",
                total.added, total.dropped
            );
        }
        // Commit the fresh read even when it already matched: it is
        // newer than our copy, and keeping ours would repeat this
        // reload every tick.
        self.replace_projects(next);
        cx.notify();
    }

    /// Record that an in-app flow added or dropped a worktree row, so
    /// an in-flight discovery scan is discarded (see
    /// [`Self::worktree_edits`]).
    pub(crate) fn note_worktree_edit(&mut self) {
        self.worktree_edits += 1;
    }

    /// Return the cached [`GitStatus`] for the given worktree path.
    /// Returns `None` while the first poll tick has not completed yet,
    /// or for paths that are not git repos. Callers should treat `None`
    /// as "loading" and fall back to a neutral display (e.g. no branch
    /// label, no ahead/behind count).
    ///
    /// `allow(dead_code)` until the status-bar integration PR wires
    /// the consumer — the cache itself is populated by the polling
    /// loop and remains useful for the next consumer to pick up.
    #[allow(dead_code)]
    /// Whether the worktree at `path` had uncommitted changes or untracked files at the last
    /// poll; `None` before one saw it.
    pub fn is_dirty(&self, path: &str) -> Option<bool> {
        self.dirty_state.get(path).copied()
    }

    pub fn git_status_for(&self, path: &str) -> Option<&GitStatus> {
        self.git_status.get(path)
    }

    /// `true` when git has told us `path` is not inside a working
    /// tree — a project added on a plain folder. Callers use it to
    /// drop git-only UI (branch suffixes, diff viewer) for that path;
    /// the sidebar's own menus and pollers read the map directly.
    /// `false` while the verdict is still unknown (#338).
    pub(crate) fn is_non_repo(&self, path: &str) -> bool {
        self.non_repo_paths.contains_key(path)
    }

    /// Resolve the cached "open PR URL" for the worktree rooted at
    /// `path`. Returns `Some(url)` only when the cached `gh pr list`
    /// lookup landed on a `Resolved { info: Some(_) }` whose branch
    /// still matches the live branch (live `git_status` first, with
    /// the persisted worktree branch as a fallback). Mirrors the same
    /// gate the sidebar's "Open PR in browser" row uses — so a
    /// branch-switch-since-fetch hides the row rather than opening a
    /// stale URL.
    ///
    /// Returns `None` for paths we don't track, paths with no PR
    /// cache entry yet (poller hasn't landed), `Pending` entries, and
    /// `Resolved` entries with `info: None` (gh said "no open PR for
    /// this branch") or a mismatched cached branch.
    pub(crate) fn pr_url_for_path(&self, path: &str) -> Option<String> {
        let live = self
            .git_status
            .get(path)
            .and_then(|s| s.branch_name().map(str::to_string))
            .or_else(|| {
                self.projects
                    .projects
                    .iter()
                    .flat_map(|p| p.worktrees.iter())
                    .find(|wt| wt.path == path)
                    .and_then(|wt| wt.branch.clone())
            })?;
        match self.pr_urls.get(path)? {
            PrLookup::Resolved { branch, info: Some(info) } if *branch == live => {
                Some(info.url.clone())
            }
            _ => None,
        }
    }

    /// Whether `path` matches a tracked worktree (primary or
    /// secondary) on any project. Used by the tab right-click menu
    /// to decide whether the "Open remote in browser" row makes
    /// sense — tabs spawned in a plain shell with no project context
    /// hide the row entirely. The actual "is there a git remote"
    /// check still runs lazily inside `spawn_open_remote_in_browser`
    /// (no `origin` → log + no-op), same gating the sidebar row
    /// uses.
    pub(crate) fn path_is_tracked_worktree(&self, path: &str) -> bool {
        self.projects
            .projects
            .iter()
            .flat_map(|p| p.worktrees.iter())
            .any(|wt| wt.path == path)
    }

    /// Open the remote (`origin`) for the worktree rooted at `path`
    /// in the user's default browser. Looks up which project owns the
    /// path and dispatches to the same async helper the sidebar
    /// worktree-menu row uses. No-ops + logs when the path doesn't
    /// match a tracked worktree, when `origin` isn't set, or when
    /// the URL shape isn't recognised. Used by the tab right-click
    /// menu and the command palette.
    pub(crate) fn open_remote_in_browser_for_path(
        &mut self,
        path: String,
        cx: &mut Context<Self>,
    ) {
        if self.non_repo_paths.contains_key(&path) {
            // Plain folder: there is no `origin` to resolve (#338).
            return;
        }
        let project_path = self
            .projects
            .projects
            .iter()
            .find(|p| p.worktrees.iter().any(|wt| wt.path == path))
            .map(|p| std::path::PathBuf::from(&p.path));
        let Some(project_path) = project_path else {
            return;
        };
        cx.spawn(async move |_, cx| {
            spawn_open_remote_in_browser(project_path, cx).await;
        })
        .detach();
    }

    /// Open the cached PR URL for the worktree rooted at `path` in
    /// the user's default browser. No-ops when [`Self::pr_url_for_path`]
    /// returns `None` (no cache entry, mismatched branch, or no open
    /// PR). Used by the tab right-click menu and the command palette
    /// — mirrors the gating the sidebar worktree menu uses.
    pub(crate) fn open_pr_in_browser_for_path(
        &mut self,
        path: String,
        _cx: &mut Context<Self>,
    ) {
        if let Some(url) = self.pr_url_for_path(&path) {
            open_url_in_browser(&url);
        }
    }

    /// Read-only handle to the in-memory project list. Exposed so the
    /// dialog module can read project metadata without re-borrowing
    /// every private field individually.
    pub(crate) fn projects(&self) -> &ProjectsConfig {
        &self.projects
    }

    /// The cached agent registry — used by the Add-project dialog's
    /// remote-shell agent picker (#323).
    pub(crate) fn agent_registry(&self) -> &AgentRegistry {
        &self.agent_registry
    }

    /// Same as [`Self::projects`] for the path bundle. Used by the
    /// dialog to persist `projects.json` after a successful create.
    pub(crate) fn paths_ref(&self) -> &AppPaths {
        &self.paths
    }

    /// Workspace-wide worktree counts for the status bar's right
    /// cluster. Returns `(total, dirty)`:
    /// - `total` — every distinct worktree path across every project
    ///   (primary trees included), de-duplicated so a path that
    ///   appears in two projects (or as both primary and an explicit
    ///   `worktrees[]` entry) is only counted once.
    /// - `dirty` — number of those paths whose `dirty_state` entry
    ///   is `true`. `dirty_state` is a `HashMap<String, bool>`
    ///   keyed by absolute path: a missing key means the first poll
    ///   tick has not landed yet ("unknown"), `false` means
    ///   confirmed clean, and `true` means dirty. Both unknown and
    ///   clean paths are excluded from the count.
    pub(crate) fn worktree_counts(&self) -> (usize, usize) {
        let mut paths: HashSet<&str> =
            HashSet::new();
        for project in &self.projects.projects {
            // Skip empty paths — remote-shell projects (#323) have
            // `path == ""` and no worktrees; counting "" would report
            // a phantom worktree in the status bar. Same non-empty
            // filter the dirty / git-status pollers apply.
            if !project.path.is_empty() {
                paths.insert(project.path.as_str());
            }
            for wt in &project.worktrees {
                if !wt.path.is_empty() {
                    paths.insert(wt.path.as_str());
                }
            }
        }
        // A plain folder isn't a worktree either (#338).
        paths.retain(|p| !self.non_repo_paths.contains_key(*p));
        let total = paths.len();
        let dirty = paths
            .iter()
            .filter(|p| self.dirty_state.get(**p).copied().unwrap_or(false))
            .count();
        (total, dirty)
    }

    /// Commit a freshly-built `ProjectsConfig` into in-memory state
    /// after the dialog has already saved it to disk. Save-then-commit
    /// ordering matches `add_project` / `remove_project`.
    pub(crate) fn replace_projects(&mut self, next: ProjectsConfig) {
        self.projects = next;
        let prev_collapsed = self.layout.collapsed_projects.clone();
        let prev_collapsed_groups = self.layout.collapsed_project_groups.clone();
        self.prune_collapsed_projects();
        // Indices may have moved (a group change reorders projects);
        // the selection follows the id.
        self.reselect_by_id();
        if self.layout.collapsed_projects != prev_collapsed
            || self.layout.collapsed_project_groups != prev_collapsed_groups
        {
            self.save_layout();
        }
    }

    /// Re-point `selected` at the project `layout.selected_project_id`
    /// names. Needed after anything that reorders
    /// `ProjectsConfig::projects` — moving a project between groups
    /// moves its row (#374).
    fn reselect_by_id(&mut self) {
        if let Some(id) = self.layout.selected_project_id.as_deref()
            && let Some(idx) = self.projects.projects.iter().position(|p| p.id == id)
        {
            self.selected = Some(idx);
        }
    }

    /// Commit a group edit made by `edit` on a fresh read of
    /// `projects.json` (reload-then-mutate, #391): save first, swap in
    /// only on success, then re-resolve the selection. Errors surface
    /// as a toast and leave our copy as it was.
    fn commit_projects_edit(
        &mut self,
        failure_title: &'static str,
        edit: impl FnOnce(&mut ProjectsConfig) -> anyhow::Result<bool>,
        cx: &mut Context<Self>,
    ) {
        match ProjectsConfig::reload_and_edit(&self.paths, edit) {
            Ok((next, _)) => {
                self.replace_projects(next);
                cx.notify();
            }
            Err(err) => Self::report_save_failure(failure_title, &err, cx),
        }
    }

    /// Log a failed `projects.json` edit and toast it: the user's
    /// action did not happen, and an unreadable file would otherwise
    /// make it fail silently (#391).
    fn report_save_failure(title: &'static str, err: &anyhow::Error, cx: &mut Context<Self>) {
        eprintln!("warning: {title}: {err:#}");
        cx.emit(SidebarEvent::Toast {
            kind: ToastSeverity::Err,
            title: title.into(),
            detail: Some(format!("{err:#}").into()),
        });
    }

    /// Move a project into `group_id` (`None` = "Other") — the
    /// "Move to group ▸" submenu (#374).
    fn move_project_to_group(
        &mut self,
        project_id: &str,
        group_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.close_menu(cx);
        self.commit_projects_edit(
            "Could not move project",
            |cfg| project_groups::move_project_to_group(cfg, project_id, group_id.as_deref()),
            cx,
        );
    }

    /// Delete a group; its projects fall back to "Other" (#374). No
    /// confirmation: nothing is lost.
    fn delete_project_group(&mut self, group_id: &str, cx: &mut Context<Self>) {
        self.close_menu(cx);
        self.commit_projects_edit(
            "Could not delete group",
            |cfg| project_groups::delete_group(cfg, group_id).map(|()| true),
            cx,
        );
    }

    /// Dialog accessors used by the dialog module's helpers. Kept
    /// `pub(crate)` so the dialog can mutate state without us having
    /// to expose the full struct.
    pub(crate) fn dialog(&self) -> Option<&NewWorktreeDialogState> {
        self.dialog.as_ref()
    }
    pub(crate) fn dialog_mut(&mut self) -> Option<&mut NewWorktreeDialogState> {
        self.dialog.as_mut()
    }
    pub(crate) fn set_dialog(&mut self, dialog: Option<NewWorktreeDialogState>) {
        self.dialog = dialog;
    }
    pub(crate) fn take_dialog(&mut self) -> Option<NewWorktreeDialogState> {
        self.dialog.take()
    }
    /// In-flight "New worktree" creations (#342), for the dialog
    /// module's submit / completion path.
    pub(crate) fn pending_worktrees_mut(&mut self) -> &mut PendingWorktrees {
        &mut self.pending_worktrees
    }

    /// Add-project dialog accessors. Mutually exclusive with the
    /// new-worktree dialog — both render via `deferred(anchored(...))`
    /// at the same priority and we'd rather not have to decide which
    /// one wins on a frame. The "+" button gates open on
    /// `new_project_dialog().is_none() && dialog().is_none()`.
    pub(crate) fn new_project_dialog(&self) -> Option<&NewProjectDialogState> {
        self.new_project_dialog.as_ref()
    }
    pub(crate) fn new_project_dialog_mut(&mut self) -> Option<&mut NewProjectDialogState> {
        self.new_project_dialog.as_mut()
    }
    pub(crate) fn set_new_project_dialog(&mut self, dialog: Option<NewProjectDialogState>) {
        self.new_project_dialog = dialog;
    }
    pub(crate) fn take_new_project_dialog(&mut self) -> Option<NewProjectDialogState> {
        self.new_project_dialog.take()
    }

    /// Drop the open context menu without notifying — the caller is
    /// already going to call `cx.notify()` for a different reason.
    pub(crate) fn close_menu_no_notify(&mut self) {
        self.menu = None;
        self.open_submenu = None;
    }

    pub fn select(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx >= self.projects.projects.len() || self.selected == Some(idx) {
            // Out-of-range or re-clicking the active row — no-op,
            // skip the synchronous `layout.json` write.
            return;
        }
        self.selected = Some(idx);
        self.layout.selected_project_id =
            Some(self.projects.projects[idx].id.clone());
        self.save_layout();
        cx.notify();
    }

    /// Persist `layout.json` after a project-selection change.
    /// After PR #75 only `selected_project_id` is sidebar-owned —
    /// visibility and width moved to `AppShell`, so the sidebar
    /// entity doesn't have to know about its own chrome. A naive
    /// write of `self.layout` would clobber AppShell-owned fields
    /// (`group_weights`, `focused_group_index`, `sidebar_visible`,
    /// `sidebar_width`), so we reload from disk, overwrite only
    /// our slot, and save. Mirrors AppShell's `save_layout` to
    /// keep the merge-on-write story consistent.
    fn save_layout(&self) {
        let mut on_disk = match LayoutState::load(&self.paths) {
            Ok(state) => state,
            Err(err) => {
                eprintln!(
                    "warning: failed to read layout.json before save \
                     (using in-memory copy as base): {err:#}"
                );
                self.layout.clone()
            }
        };
        on_disk.selected_project_id = self.layout.selected_project_id.clone();
        on_disk.collapsed_projects = self.layout.collapsed_projects.clone();
        on_disk.collapsed_project_groups = self.layout.collapsed_project_groups.clone();
        if let Err(err) = on_disk.save(&self.paths) {
            eprintln!("warning: failed to save layout.json: {err:#}");
        }
    }

    /// The project the user currently has selected, if any. AppShell
    /// reads this when spawning a new tab so the terminal lands in
    /// the right cwd.
    pub fn active_project(&self) -> Option<&Project> {
        self.selected.and_then(|idx| self.projects.projects.get(idx))
    }

    /// Apply a fresh theme snapshot. Called by the AppShell when the
    /// user changes themes — the sidebar redraws on the next frame.
    pub fn apply_theme(&mut self, theme: Arc<Theme>, cx: &mut Context<Self>) {
        self.theme = theme;
        cx.notify();
    }

    /// Replace the cached `AgentRegistry`. AppShell calls this from
    /// `apply_settings` after the user saves a new `default_agent` so
    /// the worktree menu's "New session ▸" default-row, the project
    /// menu, and any other registry consumer here render the freshly-
    /// chosen default instead of the stale one captured at
    /// construction time.
    pub fn apply_agent_registry(
        &mut self,
        agent_registry: AgentRegistry,
        cx: &mut Context<Self>,
    ) {
        self.agent_registry = agent_registry;
        cx.notify();
    }

    /// Resolve the registry's default agent into a paired
    /// `(agent_id, auto_type)` launch spec — used by the
    /// `SidebarEvent::OpenSession` emission sites that want a fresh
    /// tab pinned to the user's configured default agent. The id is
    /// the bare profile identifier (e.g. `"claude"`) and the
    /// auto_type is the command string (`"claude"`, or
    /// `"my-cli --init fresh"` for a custom profile with
    /// `new_session_args`). Both pieces are needed: `auto_type`
    /// drives what gets typed into the freshly-spawned pty, and
    /// `agent_id` is persisted on the `Session` row so a later
    /// `reopen_session` can rebuild the same auto_type without
    /// having to re-guess from the command string.
    ///
    /// Returns `None` only when the registry has no default agent at
    /// all. Returns `Some((id, None))` when a default agent exists
    /// but its `command` is empty / whitespace — record the id so
    /// reopen can still surface the right profile name, but skip
    /// auto-typing to avoid feeding a leading-space argv to the pty.
    /// Mirrors `default_agent_launch_for` in app.rs (same registry
    /// shape, kept in lockstep by `apply_agent_registry`).
    fn default_agent_launch(&self) -> Option<(SharedString, Option<SharedString>)> {
        let profile = self.agent_registry.get_default()?;
        let id: SharedString = profile.id.clone().into();
        let auto_type = codescope_core::build_new_session_auto_type(profile).map(SharedString::from);
        Some((id, auto_type))
    }

    /// Open the project context menu at `position` (window coords)
    /// for the project at `idx`. No-op if the index is out of range.
    fn open_project_menu(
        &mut self,
        idx: usize,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if idx >= self.projects.projects.len() {
            return;
        }
        self.menu = Some(OpenMenu::Project { project_idx: idx, position });
        self.open_submenu = None;
        cx.notify();
    }

    /// Open the worktree context menu at `position` for the worktree
    /// identified by `worktree_id` inside `project_idx`. No-op when
    /// either has shifted out from under the click (rare but possible
    /// if the projects file was rewritten between the right-click
    /// event being queued and us getting around to handling it).
    fn open_worktree_menu(
        &mut self,
        project_idx: usize,
        worktree_id: String,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.projects.projects.get(project_idx) else { return };
        let Some(worktree) = project.worktrees.iter().find(|wt| wt.id == worktree_id) else {
            return;
        };
        // Resolve the live branch: the polled `git_status` cache is
        // authoritative (a `git switch` in another window will land
        // there long before anyone touches `projects.json`), the
        // persisted `worktree.branch` is the fallback. For a primary
        // worktree the persisted field is `None` — without the
        // git-status fallback we'd permanently suppress PR detection
        // on the primary row.
        let live_branch = self
            .git_status
            .get(&worktree.path)
            .and_then(|s| s.branch_name().map(str::to_string))
            .or_else(|| worktree.branch.clone());

        // Kick off a one-shot `gh pr list` lookup the first time we
        // see a (path, branch) pair. Subsequent opens read the cache.
        // If the branch is currently unknown (no git_status tick yet
        // and no persisted branch), skip insertion entirely so the
        // next menu open can retry once data lands.
        if let Some(branch) = live_branch {
            let needs_fetch = match self.pr_urls.get(&worktree.path) {
                None => true,
                // An in-flight lookup against the *same* branch is
                // fine — let it complete. If the branch under the
                // pending fetch differs from the live branch, the
                // user switched mid-fetch; we'll spawn a fresh task
                // and the older one will be discarded on completion.
                Some(PrLookup::Pending { branch: pending }) => pending != &branch,
                // Branch switched out from under the cached lookup —
                // refetch. This fixes the "user switched branches and
                // the menu still shows the old PR / no PR" race.
                Some(PrLookup::Resolved { branch: cached, .. }) => cached != &branch,
            };
            if needs_fetch {
                self.pr_urls.insert(
                    worktree.path.clone(),
                    PrLookup::Pending { branch: branch.clone() },
                );
                let path = worktree.path.clone();
                let path_for_task = std::path::PathBuf::from(&path);
                let branch_for_task = branch.clone();
                cx.spawn(async move |this, cx| {
                    let info = cx
                        .background_spawn(async move {
                            codescope_core::pr::fetch_for_branch(
                                &path_for_task,
                                &branch_for_task,
                            )
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        // Branch may have shifted while the gh call
                        // was running. If the slot we wrote `Pending`
                        // into has been taken over by another lookup
                        // (or by a `Resolved` with a different
                        // branch), drop our result on the floor — the
                        // newer task will produce a fresher answer.
                        let still_ours = matches!(
                            this.pr_urls.get(&path),
                            Some(PrLookup::Pending { branch: b }) if b == &branch
                        );
                        if still_ours {
                            this.pr_urls.insert(
                                path,
                                PrLookup::Resolved { branch: branch.clone(), info },
                            );
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
        }

        self.menu = Some(OpenMenu::Worktree { project_idx, worktree_id, position });
        self.open_submenu = None;
        cx.notify();
    }

    /// Open the closed-history row context menu. Snapshots the row's
    /// current display label so the rename dialog opens pre-filled,
    /// even if the underlying `display_name` resolves through a
    /// fallback chain (display_name → branch → id) at render time.
    fn open_history_menu(
        &mut self,
        session_id: String,
        label: String,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.menu = Some(OpenMenu::History { session_id, label, position });
        self.open_submenu = None;
        cx.notify();
    }

    fn close_menu(&mut self, cx: &mut Context<Self>) {
        let had = self.menu.take().is_some() | self.open_submenu.take().is_some();
        if had {
            cx.notify();
        }
    }

    /// Open / replace the active submenu. Closes any previously-open
    /// submenu — at most one is visible at a time. Mirrors WPF's
    /// "hover the parent row to expand" behaviour; we model the
    /// submenu as a sibling overlay since gpui has no native primitive.
    fn open_submenu(&mut self, kind: SubmenuKind, cx: &mut Context<Self>) {
        if let Some(sub) = self.open_submenu.as_mut()
            && sub.kind == kind
        {
            sub.hovering_parent = true;
            return;
        }
        self.open_submenu = Some(OpenSubmenu {
            kind,
            hovering_submenu: false,
            hovering_parent: true,
        });
        cx.notify();
    }

    /// Mark whether the parent row that owns the current submenu is
    /// being hovered. When both `hovering_parent` and `hovering_submenu`
    /// go false, the submenu closes.
    fn set_submenu_parent_hover(
        &mut self,
        kind: SubmenuKind,
        hovering: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(sub) = self.open_submenu.as_mut() else { return };
        if sub.kind != kind || sub.hovering_parent == hovering {
            return;
        }
        sub.hovering_parent = hovering;
        let should_close = !sub.hovering_parent && !sub.hovering_submenu;
        if should_close {
            self.open_submenu = None;
        }
        cx.notify();
    }

    /// Mark whether the submenu overlay itself is being hovered.
    fn set_submenu_self_hover(&mut self, hovering: bool, cx: &mut Context<Self>) {
        let Some(sub) = self.open_submenu.as_mut() else { return };
        if sub.hovering_submenu == hovering {
            return;
        }
        sub.hovering_submenu = hovering;
        let should_close = !sub.hovering_parent && !sub.hovering_submenu;
        if should_close {
            self.open_submenu = None;
        }
        cx.notify();
    }

    /// Reveal the project's working tree in the OS file browser.
    /// Mirrors the C# `RevealInExplorerCommand`.
    fn reveal_in_explorer(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(project) = self.projects.projects.get(idx) else { return };
        reveal_path_in_file_browser(&project.path);
        self.close_menu(cx);
    }

    /// `wt -d <path>` — opens Windows Terminal with its starting
    /// directory pinned to the project root. Mirrors C#'s
    /// `OpenInWindowsTerminalCommand`. No-op on non-Windows.
    fn open_in_windows_terminal(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(project) = self.projects.projects.get(idx) else { return };
        open_path_in_windows_terminal(&project.path);
        self.close_menu(cx);
    }

    /// Copy the project's absolute path to the system clipboard.
    /// Mirrors C#'s `CopyPathCommand` (Ctrl+Alt+C in the C# build —
    /// keybinding wiring lands when the global shortcut layer does).
    fn copy_path(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(project) = self.projects.projects.get(idx) else { return };
        cx.write_to_clipboard(ClipboardItem::new_string(project.path.clone()));
        self.close_menu(cx);
    }

    /// Reveal a non-primary worktree in the OS file browser. Same
    /// platform fan-out as the project version — kept as a separate
    /// method so the menu wiring stays symmetric and future per-row
    /// behavior (e.g. selecting the worktree's branch dot in Explorer)
    /// has a place to land.
    fn reveal_worktree_in_explorer(
        &mut self,
        project_idx: usize,
        worktree_id: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(path) = self.worktree_path(project_idx, worktree_id) {
            reveal_path_in_file_browser(&path);
        }
        self.close_menu(cx);
    }

    fn open_worktree_in_windows_terminal(
        &mut self,
        project_idx: usize,
        worktree_id: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(path) = self.worktree_path(project_idx, worktree_id) {
            open_path_in_windows_terminal(&path);
        }
        self.close_menu(cx);
    }

    fn copy_worktree_path(
        &mut self,
        project_idx: usize,
        worktree_id: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(path) = self.worktree_path(project_idx, worktree_id) {
            cx.write_to_clipboard(ClipboardItem::new_string(path));
        }
        self.close_menu(cx);
    }

    /// Copy the worktree's branch name to the system clipboard. The
    /// menu row gates itself on `branch.is_some()` so this only
    /// surfaces when the worktree has a tracked branch (detached
    /// worktrees skip the row), but we double-check inside in case
    /// the row is reused from a future entry point. Mirrors C#'s
    /// `CopyBranchCommand`.
    fn copy_worktree_branch(
        &mut self,
        project_idx: usize,
        worktree_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.projects.projects.get(project_idx) else {
            self.close_menu(cx);
            return;
        };
        let branch = project
            .worktrees
            .iter()
            .find(|wt| wt.id == worktree_id)
            .and_then(|wt| wt.branch.clone());
        if let Some(branch) = branch {
            cx.write_to_clipboard(ClipboardItem::new_string(branch));
        }
        self.close_menu(cx);
    }

    /// Copy the cached PR URL for the worktree to the system
    /// clipboard, then surface a toast confirming the action. The
    /// menu row that drives this is gated on the cache holding a
    /// `Some(url)` value, so this is normally infallible by the time
    /// it runs — the inner `if let` is defensive against the cache
    /// being evicted between render and click. Mirrors C#'s
    /// `SidebarViewModel.CopyPullRequestUrlCommand`.
    fn copy_worktree_pr_url(
        &mut self,
        project_idx: usize,
        worktree_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.worktree_path(project_idx, worktree_id) else {
            self.close_menu(cx);
            return;
        };
        // Re-derive the live branch and only copy when the cached
        // `Resolved.branch` still matches — if the user switched
        // branches between render and click the row is about to
        // disappear on the next open anyway, but a click that already
        // landed shouldn't paste the wrong URL.
        let live_branch = self
            .git_status
            .get(&path)
            .map(|s| s.branch.clone())
            .or_else(|| {
                self.projects
                    .projects
                    .get(project_idx)
                    .and_then(|p| p.worktrees.iter().find(|wt| wt.id == worktree_id))
                    .and_then(|wt| wt.branch.clone())
            });
        if let (Some(live), Some(PrLookup::Resolved { branch, info: Some(info) })) =
            (live_branch.as_ref(), self.pr_urls.get(&path))
            && branch == live
        {
            let url = info.url.clone();
            cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
            cx.emit(SidebarEvent::Toast {
                kind: ToastSeverity::Ok,
                title: "PR URL copied".into(),
                detail: Some(url.into()),
            });
        }
        self.close_menu(cx);
    }

    /// Open the cached PR URL for the worktree in the user's default
    /// browser. The menu row that drives this is gated on the cache
    /// holding a `Some(info)` value for the *current* branch — same
    /// guard as `copy_worktree_pr_url`. Mirrors C#'s
    /// `WorktreeViewModel.OpenPullRequestCommand`.
    fn open_worktree_pr_in_browser(
        &mut self,
        project_idx: usize,
        worktree_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.worktree_path(project_idx, worktree_id) else {
            self.close_menu(cx);
            return;
        };
        let live_branch = self
            .git_status
            .get(&path)
            .map(|s| s.branch.clone())
            .or_else(|| {
                self.projects
                    .projects
                    .get(project_idx)
                    .and_then(|p| p.worktrees.iter().find(|wt| wt.id == worktree_id))
                    .and_then(|wt| wt.branch.clone())
            });
        if let (Some(live), Some(PrLookup::Resolved { branch, info: Some(info) })) =
            (live_branch.as_ref(), self.pr_urls.get(&path))
            && branch == live
        {
            let url = info.url.clone();
            open_url_in_browser(&url);
        }
        self.close_menu(cx);
    }

    /// Run `git pull --ff-only` on the worktree's path. Spawned on
    /// the background executor so the UI thread doesn't block on
    /// network I/O. Result surfaces as a toast — Ok on success, Err
    /// with stderr-derived detail on failure.
    fn pull_worktree(
        &mut self,
        project_idx: usize,
        worktree_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.worktree_path(project_idx, worktree_id) else {
            self.close_menu(cx);
            return;
        };
        let label = self
            .worktree_display_label(project_idx, worktree_id)
            .unwrap_or_else(|| "this worktree".into());
        self.close_menu(cx);
        let path = std::path::PathBuf::from(path);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { codescope_core::git::pull_ff_only(&path) })
                .await;
            let _ = this.update(cx, |_, cx| match result {
                Ok(_) => cx.emit(SidebarEvent::Toast {
                    kind: ToastSeverity::Ok,
                    title: format!("Pulled '{label}'").into(),
                    detail: None,
                }),
                Err(err) => cx.emit(SidebarEvent::Toast {
                    kind: ToastSeverity::Err,
                    title: format!("Pull failed for '{label}'").into(),
                    detail: Some(format!("{err:#}").into()),
                }),
            });
        })
        .detach();
    }

    /// `git rebase origin/<project-default-branch>` on the worktree's
    /// path. Spawned on the background executor so the UI doesn't
    /// block on the rebase. Result surfaces as a toast — Ok on
    /// success, Err with stderr-derived detail on conflict /
    /// failure (typical case is conflicts the user has to resolve
    /// manually). Mirrors C# `SidebarViewModel.RebaseOntoDefaultAsync`.
    fn rebase_worktree_onto_default(
        &mut self,
        project_idx: usize,
        worktree_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.projects.projects.get(project_idx) else {
            self.close_menu(cx);
            return;
        };
        let default_branch = project.default_branch.clone();
        let base_ref = format!("origin/{default_branch}");
        let Some(path) = self.worktree_path(project_idx, worktree_id) else {
            self.close_menu(cx);
            return;
        };
        let label = self
            .worktree_display_label(project_idx, worktree_id)
            .unwrap_or_else(|| "this worktree".into());
        self.close_menu(cx);
        let path = std::path::PathBuf::from(path);
        let base_ref_for_task = base_ref.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    codescope_core::git::rebase_onto(&path, &base_ref_for_task)
                })
                .await;
            let _ = this.update(cx, |_, cx| match result {
                Ok(stdout) => {
                    // Surface the trimmed `git rebase` stdout in the
                    // toast detail when it has anything to show
                    // ("Successfully rebased and updated <ref>." or
                    // a list of cherry-picked commit summaries) —
                    // gives the user a one-glance confirmation
                    // beyond just the title. Empty stdout (rare,
                    // happens when the branch was already up to
                    // date) drops the detail line.
                    let detail = if stdout.is_empty() {
                        None
                    } else {
                        Some(stdout.into())
                    };
                    cx.emit(SidebarEvent::Toast {
                        kind: ToastSeverity::Ok,
                        title: format!("Rebased '{label}' onto {base_ref}").into(),
                        detail,
                    });
                }
                Err(err) => cx.emit(SidebarEvent::Toast {
                    kind: ToastSeverity::Err,
                    title: format!("Rebase failed for '{label}'").into(),
                    detail: Some(format!("{err:#}").into()),
                }),
            });
        })
        .detach();
    }

    /// Resolve the worktree's project remote URL, normalise it to
    /// a browser URL, and open it via the OS handler.
    ///
    /// **No-op when there's no `origin` remote** — we log to stderr
    /// and silently return; the menu row stays visible so the user
    /// gets a friendly explanation rather than a hidden affordance
    /// that flickers based on async probe state. The C# build
    /// gates the row up-front via `HasOriginRemote`; doing the
    /// equivalent here would require a sync `.git/config` scan on
    /// every render. We can revisit when there's a project-level
    /// "git capabilities" cache to back it. Mirrors C#'s
    /// `OpenRemoteRepositoryCommand`.
    fn open_worktree_remote_in_browser(
        &mut self,
        project_idx: usize,
        worktree_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.projects.projects.get(project_idx) else {
            self.close_menu(cx);
            return;
        };
        // The worktree row's project is the project we look up the
        // origin URL from — different worktrees of the same project
        // share the same remote. We could also walk the worktree's
        // own .git but it's a `gitdir:` reference back to the
        // primary repo, so this is equivalent and faster.
        let _ = worktree_id; // silence unused: kept for API symmetry
        let project_path = std::path::PathBuf::from(&project.path);
        self.close_menu(cx);
        cx.spawn(async move |_, cx| {
            spawn_open_remote_in_browser(project_path, cx).await;
        })
        .detach();
    }

    /// Look up the on-disk path for a worktree by `worktree_id`.
    /// Returns `None` if the project / worktree has shifted out from
    /// under us (race with `add_project` / `remove_project` / external
    /// `projects.json` rewrite, or simply a stale id from a closed
    /// menu). Callers should silently no-op on `None` — the user will
    /// see the menu close and re-open with fresh data on the next
    /// click.
    fn worktree_path(&self, project_idx: usize, worktree_id: &str) -> Option<String> {
        self.projects
            .projects
            .get(project_idx)
            .and_then(|p| p.worktrees.iter().find(|wt| wt.id == worktree_id))
            .map(|wt| wt.path.clone())
    }

    /// Snapshot the metadata the "Remove worktree…" flow needs before
    /// we hand control off to an async task. Returning the values
    /// up-front means we don't have to re-borrow `self.projects` after
    /// the await point — the worktree may have moved or vanished by
    /// then.
    /// Friendly user-facing label for a worktree — branch name when
    /// tracked, otherwise the folder leaf. Used by every prompt /
    /// confirm dialog that names a worktree (Remove, Discard, …)
    /// so the strings stay consistent across actions.
    fn worktree_display_label(&self, project_idx: usize, worktree_id: &str) -> Option<String> {
        let wt = self
            .projects
            .projects
            .get(project_idx)?
            .worktrees
            .iter()
            .find(|wt| wt.id == worktree_id)?;
        Some(wt.branch.clone().unwrap_or_else(|| {
            std::path::Path::new(&wt.path)
                .file_name()
                .and_then(|s| s.to_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| wt.path.clone())
        }))
    }

    fn worktree_remove_context(
        &self,
        project_idx: usize,
        worktree_id: &str,
    ) -> Option<WorktreeRemoveContext> {
        let project = self.projects.projects.get(project_idx)?;
        let wt = project.worktrees.iter().find(|wt| wt.id == worktree_id)?;
        if wt.is_primary {
            return None;
        }
        let display_label = self
            .worktree_display_label(project_idx, worktree_id)
            .unwrap_or_else(|| wt.path.clone());
        Some(WorktreeRemoveContext {
            project_id: project.id.clone(),
            worktree_id: wt.id.clone(),
            project_path: project.path.clone(),
            worktree_path: wt.path.clone(),
            display_label,
            teardown_command: project.dispatch.teardown_command.clone(),
        })
    }

    /// Open the themed confirm dialog for "Discard all changes" in a
    /// worktree. The actual `git reset --hard HEAD` / `git clean -fd`
    /// kicks off in [`Self::perform_discard_worktree_changes`] once
    /// AppShell resolves the dialog to `true`. Mirrors C#
    /// `DiscardChangesCommand` (which composes a destructive
    /// `ConfirmDialog.Destructive(...)`).
    fn request_discard_worktree_changes(
        &mut self,
        project_idx: usize,
        worktree_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.worktree_path(project_idx, worktree_id) else {
            self.close_menu(cx);
            return;
        };
        let label = self
            .worktree_display_label(project_idx, worktree_id)
            .unwrap_or_else(|| "this worktree".into());
        let Some(project) = self.projects.projects.get(project_idx) else {
            self.close_menu(cx);
            return;
        };
        let project_id = project.id.clone();
        self.close_menu(cx);

        let spec = ConfirmSpec::destructive(
            format!("Discard ALL local changes in '{label}'?"),
            "This runs `git reset --hard HEAD` followed by `git clean -fd`. \
             Untracked files and modifications to tracked files will be \
             lost — there's no undo.",
        )
        .with_detail(SharedString::from(format!("Path: {path}")))
        .with_confirm_label("Discard");
        cx.emit(SidebarEvent::OpenConfirmDialog {
            spec,
            action: ConfirmAction::DiscardWorktreeChanges {
                project_id,
                worktree_id: worktree_id.to_string(),
            },
        });
    }

    /// Perform the discard now that the user has confirmed. Looks up
    /// the worktree by stable id so a reorder between request and
    /// confirm can't pin the wrong row.
    fn perform_discard_worktree_changes(
        &mut self,
        project_id: &str,
        worktree_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(project_idx) =
            self.projects.projects.iter().position(|p| p.id == project_id)
        else {
            return;
        };
        let Some(path) = self.worktree_path(project_idx, worktree_id) else {
            return;
        };
        let label = self
            .worktree_display_label(project_idx, worktree_id)
            .unwrap_or_else(|| "this worktree".into());
        let path = std::path::PathBuf::from(path);
        let label_for_toast = label;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(
                    async move { codescope_core::git::discard_all_changes(&path) },
                )
                .await;
            let _ = this.update(cx, |_, cx| match result {
                Ok(_) => cx.emit(SidebarEvent::Toast {
                    kind: ToastSeverity::Ok,
                    title: format!("Discarded changes in '{label_for_toast}'").into(),
                    detail: None,
                }),
                Err(err) => cx.emit(SidebarEvent::Toast {
                    kind: ToastSeverity::Err,
                    title: format!("Discard failed for '{label_for_toast}'").into(),
                    detail: Some(format!("{err:#}").into()),
                }),
            });
        })
        .detach();
    }

    /// Open the themed "Delete worktree" confirm dialog. The actual
    /// `git worktree remove` runs from
    /// [`Self::perform_remove_worktree_initial`] once AppShell
    /// resolves the dialog. Mirrors C# `RemoveWorktreeAsync` (which
    /// fronts the action with a destructive `ConfirmDialog`).
    fn request_remove_worktree(
        &mut self,
        project_idx: usize,
        worktree_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(ctx) = self.worktree_remove_context(project_idx, worktree_id) else {
            self.close_menu(cx);
            return;
        };
        self.close_menu(cx);

        let spec = ConfirmSpec::destructive(
            format!("Delete worktree '{}'?", ctx.display_label),
            "Open sessions stay running but lose their working directory. \
             Unpushed commits stay on the branch.",
        )
        .with_detail(SharedString::from(format!("Path: {}", ctx.worktree_path)))
        .with_confirm_label("Delete");
        cx.emit(SidebarEvent::OpenConfirmDialog {
            spec,
            action: ConfirmAction::RemoveWorktree {
                project_id: ctx.project_id.clone(),
                worktree_id: ctx.worktree_id.clone(),
            },
        });
    }

    /// First-attempt `git worktree remove` (force=false). On failure,
    /// fires a follow-up [`SidebarEvent::OpenConfirmDialog`] with
    /// [`ConfirmAction::RemoveWorktreeForce`] so the user can opt in
    /// to `--force`. On success, rewrites `projects.json`. Mirrors
    /// the first half of `SidebarViewModel.RemoveWorktreeAsync`.
    fn perform_remove_worktree_initial(
        &mut self,
        project_id: &str,
        worktree_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(project_idx) =
            self.projects.projects.iter().position(|p| p.id == project_id)
        else {
            return;
        };
        let Some(ctx) = self.worktree_remove_context(project_idx, worktree_id) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            run_remove_worktree_flow(this, ctx, cx).await;
        })
        .detach();
    }

    /// Force-remove path. Called after the user confirms the retry
    /// dialog that `run_remove_worktree_flow` raises on the first
    /// attempt's failure. Mirrors the retry-with-force branch in
    /// `SidebarViewModel.RemoveWorktreeAsync`.
    fn perform_remove_worktree_force(
        &mut self,
        project_id: &str,
        worktree_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(project_idx) =
            self.projects.projects.iter().position(|p| p.id == project_id)
        else {
            return;
        };
        let Some(ctx) = self.worktree_remove_context(project_idx, worktree_id) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            run_remove_worktree_force_flow(this, ctx, cx).await;
        })
        .detach();
    }

    /// Run `git fetch --all --prune` against the project's primary
    /// repo. Spawned on the background executor so the UI thread
    /// doesn't block on network I/O. Mirrors C#'s `FetchAllCommand`.
    fn fetch_all_for_project(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(project) = self.projects.projects.get(idx) else {
            self.close_menu(cx);
            return;
        };
        let project_name = project.name.clone();
        let repo = std::path::PathBuf::from(&project.path);
        self.close_menu(cx);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { codescope_core::git::fetch_all_prune(&repo) })
                .await;
            let _ = this.update(cx, |_, cx| match result {
                Ok(_) => cx.emit(SidebarEvent::Toast {
                    kind: ToastSeverity::Ok,
                    title: format!("Fetched '{project_name}'").into(),
                    detail: None,
                }),
                Err(err) => cx.emit(SidebarEvent::Toast {
                    kind: ToastSeverity::Err,
                    title: format!("Fetch failed for '{project_name}'").into(),
                    detail: Some(format!("{err:#}").into()),
                }),
            });
        })
        .detach();
    }

    /// Resolve the project's `remote.origin.url` and open the
    /// browser-shape URL via the OS handler. Same plumbing as
    /// `open_worktree_remote_in_browser` but at project scope.
    /// No-op + log when no origin is configured. Mirrors C#'s
    /// `OpenRemoteRepositoryCommand` (project scope).
    fn open_project_remote_in_browser(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(project) = self.projects.projects.get(idx) else {
            self.close_menu(cx);
            return;
        };
        let project_path = std::path::PathBuf::from(&project.path);
        self.close_menu(cx);
        cx.spawn(async move |_, cx| {
            spawn_open_remote_in_browser(project_path, cx).await;
        })
        .detach();
    }

    /// Open the themed confirm dialog for "Remove session from
    /// history". On confirm the AppShell-side handler dispatches
    /// [`ConfirmAction::RemoveSessionFromHistory`] back to itself
    /// (since session removal goes through the AppShell-owned
    /// `SessionManager::hard_remove`). Mirrors C#
    /// `RemoveSessionFromHistoryCommand`.
    fn request_remove_session_from_history(
        &mut self,
        session_id: String,
        label: String,
        cx: &mut Context<Self>,
    ) {
        self.close_menu(cx);
        let spec = ConfirmSpec::destructive(
            format!("Remove session '{label}' from history?"),
            "The closed-session row is forgotten. Its agent transcript on \
             disk (if any) is left untouched.",
        )
        .with_confirm_label("Remove");
        cx.emit(SidebarEvent::OpenConfirmDialog {
            spec,
            action: ConfirmAction::RemoveSessionFromHistory { session_id },
        });
    }

    /// Dispatch a confirmed [`ConfirmAction`] to the matching sidebar
    /// mutation path. Called by AppShell when the themed
    /// [`crate::dialogs::confirm::ConfirmDialog`] resolves to `true`.
    /// Variants that need AppShell state (the session-history one)
    /// are handled on the AppShell side and never reach this match.
    pub fn execute_confirm_action(
        &mut self,
        action: ConfirmAction,
        cx: &mut Context<Self>,
    ) {
        match action {
            ConfirmAction::RemoveProject { project_id } => {
                self.remove_project_by_id(&project_id, cx);
            }
            ConfirmAction::DiscardWorktreeChanges { project_id, worktree_id } => {
                self.perform_discard_worktree_changes(&project_id, &worktree_id, cx);
            }
            ConfirmAction::RemoveWorktree { project_id, worktree_id } => {
                self.perform_remove_worktree_initial(&project_id, &worktree_id, cx);
            }
            ConfirmAction::RemoveWorktreeForce { project_id, worktree_id } => {
                self.perform_remove_worktree_force(&project_id, &worktree_id, cx);
            }
            ConfirmAction::RemoveSessionFromHistory { .. } => {
                // Handled by AppShell — the session store lives there.
                // Hitting this branch would mean a routing bug; the
                // log line keeps the failure visible without crashing.
                eprintln!(
                    "warning: RemoveSessionFromHistory routed to Sidebar; AppShell should handle this action"
                );
            }
        }
    }

    /// Open the themed confirm dialog for "Remove project". On confirm
    /// the AppShell-side handler dispatches
    /// [`ConfirmAction::RemoveProject`] back to
    /// [`Self::execute_confirm_action`], which calls
    /// [`Self::remove_project_by_id`]. We snapshot the project's id
    /// (not the index) so a `projects.json` reorder between
    /// emit-and-confirm can't pin the wrong row.
    fn request_remove_project(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(project) = self.projects.projects.get(idx) else {
            self.close_menu(cx);
            return;
        };
        let project_id = project.id.clone();
        let project_name = project.name.clone();
        let project_path = project.path.clone();
        self.close_menu(cx);
        let spec = ConfirmSpec::destructive(
            format!("Remove project '{project_name}' from CodeScope?"),
            "The folder on disk stays untouched; only this app's record is removed.",
        )
        .with_detail(SharedString::from(project_path))
        .with_confirm_label("Remove");
        cx.emit(SidebarEvent::OpenConfirmDialog {
            spec,
            action: ConfirmAction::RemoveProject { project_id },
        });
    }

    /// Drop a project from the sidebar list and persist `projects.json`.
    /// Does **not** touch anything on disk — the working tree stays
    /// where it is; the user just removes it from CodeScope's view.
    /// Save-then-commit ordering matches `add_project` so a write
    /// failure leaves both disk and UI in their previous state.
    ///
    /// Stable-id variant of [`Self::remove_project`] — resolves the
    /// row by `project_id` so the action survives a reorder between
    /// dialog-open and dialog-confirm.
    fn remove_project_by_id(&mut self, project_id: &str, cx: &mut Context<Self>) {
        let Some(idx) = self.projects.projects.iter().position(|p| p.id == project_id)
        else {
            return;
        };
        self.remove_project(idx, cx);
    }

    fn remove_project(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx >= self.projects.projects.len() {
            return;
        }
        let prev_selected_id = self.layout.selected_project_id.clone();
        let prev_collapsed = self.layout.collapsed_projects.clone();
        let prev_collapsed_groups = self.layout.collapsed_project_groups.clone();
        // Remove by id from a fresh read (#391), not from our copy:
        // AppShell may have saved session rows since we last looked.
        // A row already gone on disk is fine — we just catch up.
        let project_id = self.projects.projects[idx].id.clone();
        let selected_id =
            self.selected.and_then(|i| self.projects.projects.get(i)).map(|p| p.id.clone());
        let result = ProjectsConfig::reload_and_edit(&self.paths, |cfg| {
            let before = cfg.projects.len();
            cfg.projects.retain(|p| p.id != project_id);
            Ok(cfg.projects.len() != before)
        });
        let next = match result {
            Ok((next, _)) => next,
            Err(err) => {
                Self::report_save_failure("Could not remove project", &err, cx);
                return;
            }
        };
        self.projects = next;
        self.prune_collapsed_projects();
        // Selection housekeeping, by id: the fresh read's indices
        // need not match our copy's. If we just removed the selected
        // project, fall back to the row now at its position (the
        // previous row when it was last), or `None` when the list is
        // empty. Otherwise keep pointing at the same project.
        let len = self.projects.projects.len();
        self.selected = match selected_id {
            Some(id) if id == project_id => (len > 0).then(|| idx.min(len - 1)),
            Some(id) => self.projects.projects.iter().position(|p| p.id == id),
            None => None,
        };
        self.layout.selected_project_id =
            self.selected.and_then(|i| self.projects.projects.get(i).map(|p| p.id.clone()));
        // Persist layout when either the persisted id or the
        // collapsed-projects list actually changed — removing the
        // active row rewrites the id, and removing a collapsed row
        // prunes its entry. Removing an unrelated, expanded row
        // leaves both intact and skips the write.
        if self.layout.selected_project_id != prev_selected_id
            || self.layout.collapsed_projects != prev_collapsed
            || self.layout.collapsed_project_groups != prev_collapsed_groups
        {
            self.save_layout();
        }
        self.close_menu(cx);
    }

    /// Append a project at `path` and persist. Newly-added project
    /// becomes the selection — the user just chose it, so dropping
    /// them straight into it is what they expect.
    ///
    /// Save-then-commit ordering: we build a candidate `ProjectsConfig`,
    /// write it to disk, and only swap it into `self.projects` (and
    /// touch `selected` / `layout.json`) once the write succeeds. A
    /// failed write therefore leaves both disk and UI in their
    /// previous consistent state, instead of producing an in-memory
    /// row that disappears on relaunch — and (worse) a `layout.json`
    /// pointing at a project id that never made it to `projects.json`.
    /// `group_id` places the new project in that group (the "+" on a
    /// section header, #374); `None` — or a group deleted meanwhile —
    /// lands it at the bottom of "Other".
    pub fn add_project(&mut self, path: String, group_id: Option<String>, cx: &mut Context<Self>) {
        // Refuse duplicates. Normalising-aware lookup (slash style,
        // trailing separators, ASCII case) so different spellings of
        // the same folder route to the same existing row instead of
        // piling up duplicate entries — same rule the New Project
        // dialog applies. Drag-dropping a folder with a trailing
        // slash after it was added via the picker would otherwise
        // create a parallel row that points at the same directory.
        if let Some(idx) = self.projects.find_project_index_by_path(&path) {
            self.select(idx, cx);
            return;
        }
        let mut project = Project::new(path);
        project.group_id = self.existing_group(group_id);
        // Probe once, synchronously, so the new row renders with its
        // `no git` slug and trimmed menu immediately instead of after
        // the poller's next tick. One `rev-parse`, a few ms; an
        // `Err` (git missing) leaves the verdict to the poller (#338).
        // Runs before the worktree adoption below so a plain folder
        // doesn't also pay for a `git worktree list` that can only
        // fail.
        let non_repo_path = matches!(
            codescope_core::git::is_work_tree(std::path::Path::new(&project.path)),
            Ok(false)
        )
        .then(|| project.path.clone());
        let new_id = project.id.clone();
        // If the user already has worktrees on disk for this repo
        // (typical for anyone who adds a project they've been working
        // in for a while), pull them in now so they show up at once
        // rather than on the discovery poll's next tick. Same sync
        // and same rules as that poll, so a worktree another project
        // already tracks, or the project's own symlinked spelling,
        // isn't adopted twice. Errors (missing `git`, permissions)
        // just land the project with its primary row alone.
        let listed = if non_repo_path.is_none() {
            codescope_core::git::list_worktrees(std::path::Path::new(&project.path)).ok()
        } else {
            None
        };
        // Reload-then-mutate (#391): append to a fresh read so session
        // rows AppShell saved meanwhile survive. Save-then-commit:
        // failure leaves `self.projects` untouched.
        let result = ProjectsConfig::reload_and_edit(&self.paths, |next| {
            next.projects.push(project);
            if let Some(listed) = &listed {
                let on_disk: HashMap<String, PathOnDisk> = next
                    .stored_paths()
                    .into_iter()
                    .map(|path| {
                        let disk = PathOnDisk::probe(&path);
                        (path, disk)
                    })
                    .collect();
                next.sync_worktrees(&new_id, listed, &on_disk);
            }
            Ok(true)
        });
        let next = match result {
            Ok((next, _)) => next,
            Err(err) => {
                Self::report_save_failure("Could not add project", &err, cx);
                return;
            }
        };
        // Disk is committed; now mirror the change in memory. The new
        // rows had no disk facts in any scan already running.
        self.projects = next;
        self.note_worktree_edit();
        if let Some(path) = non_repo_path {
            self.non_repo_paths.insert(path, Instant::now());
        }
        let new_idx = self.projects.projects.len() - 1;
        self.selected = Some(new_idx);
        self.layout.selected_project_id = Some(new_id);
        self.save_layout();
        cx.notify();
    }

    /// `group_id` if it still names a group, else `None` ("Other").
    fn existing_group(&self, group_id: Option<String>) -> Option<String> {
        group_id.filter(|gid| self.projects.project_groups.iter().any(|g| &g.id == gid))
    }

    /// Add a [`codescope_core::ProjectKind::RemoteShell`] project
    /// (#323). Same reload-then-mutate, save-then-commit discipline as
    /// [`Self::add_project`]; no path dedup because there is no path —
    /// the dialog rejects a duplicate *name* before it gets here.
    pub fn add_remote_shell_project(
        &mut self,
        name: String,
        command: String,
        agent_id: Option<String>,
        group_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let mut project = Project::new_remote_shell(name, command, agent_id);
        project.group_id = self.existing_group(group_id);
        let new_id = project.id.clone();
        let result = ProjectsConfig::reload_and_edit(&self.paths, |next| {
            next.projects.push(project);
            Ok(true)
        });
        let next = match result {
            Ok((next, _)) => next,
            Err(err) => {
                Self::report_save_failure("Could not add project", &err, cx);
                return;
            }
        };
        self.projects = next;
        let new_idx = self.projects.projects.len() - 1;
        self.selected = Some(new_idx);
        self.layout.selected_project_id = Some(new_id);
        self.save_layout();
        cx.notify();
    }
}

impl EventEmitter<SidebarEvent> for Sidebar {}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let selected = self.selected;
        // Snapshot project + worktree metadata (every worktree,
        // primary included — see the per-project comment below for
        // why) up front so each row's `cx.listener` closure can hold
        // owned values without overlapping the immutable borrow
        // `iter()` would otherwise extend across the rest of
        // `render`.
        let rows: Vec<(usize, String, SharedString, String, Vec<WorktreeRowData>)> = self
            .projects
            .projects
            .iter()
            .enumerate()
            .map(|(idx, p)| {
                // Render every worktree, primary included. The C#
                // sidebar template is keyed off the same flat
                // `Worktrees` list and shows the primary row too so
                // the user sees the branch they're currently on. The
                // earlier `!wt.is_primary` filter was a porting
                // mistake — it hid the primary checkout and made a
                // perfectly normal "single repo on main" project
                // render with the misleading "(no worktrees)"
                // placeholder from #101.
                // Pre-bucket the project's closed sessions by
                // worktree id so each `WorktreeRowData` carries its
                // own already-sorted history slice. The bucket key
                // matches the retention sweep's
                // `s.worktree_id.unwrap_or_default()` so primary
                // rows whose worktree id was never written collapse
                // cleanly into the orphan bucket.
                let mut closed_by_wt: HashMap<String, Vec<ClosedSessionRow>> = HashMap::new();
                for s in &p.sessions {
                    if s.closed_at.is_none() {
                        continue;
                    }
                    let key = s.worktree_id.clone().unwrap_or_default();
                    // History rows show the agent type that was
                    // running — "Claude Code", "Copilot CLI",
                    // "OpenCode", "Pi", "Codex", or "shell" for a
                    // plain pty tab. Custom `display_name` (set by
                    // explicit rename) still wins so a user-chosen
                    // label survives, but the bare session UUID is
                    // never the visible label anymore.
                    let agent_label = s
                        .agent_id
                        .as_deref()
                        .and_then(history_agent_display_name);
                    // The content title the session ran under sits
                    // between the two, so history says what it was about.
                    let label: SharedString = codescope_core::session_label(
                        s.display_name.as_deref(),
                        s.title.as_deref(),
                        agent_label,
                    )
                    .into();
                    closed_by_wt
                        .entry(key)
                        .or_default()
                        .push(ClosedSessionRow {
                            session_id: s.id.clone(),
                            label,
                            closed_at: s.closed_at.clone(),
                        });
                }
                // Newest-first by `closed_at` — mirrors
                // `SessionManager::closed` so the sidebar disclosure
                // shows the most recently closed row at the top.
                for bucket in closed_by_wt.values_mut() {
                    bucket.sort_by(|a, b| {
                        let ka = a
                            .closed_at
                            .as_deref()
                            .and_then(codescope_core::time::parse_iso8601_secs);
                        let kb = b
                            .closed_at
                            .as_deref()
                            .and_then(codescope_core::time::parse_iso8601_secs);
                        kb.partial_cmp(&ka).unwrap_or(std::cmp::Ordering::Equal)
                    });
                }
                let mut worktrees: Vec<WorktreeRowData> = p
                    .worktrees
                    .iter()
                    .map(|wt| {
                        let closed_sessions = closed_by_wt.remove(&wt.id).unwrap_or_default();
                        WorktreeRowData {
                            id: wt.id.clone(),
                            canonical_path:
                                codescope_core::path_canon::canonicalize_path(&wt.path),
                            path: wt.path.clone(),
                            branch: wt.branch.clone(),
                            closed_sessions,
                            item: wt.dispatch.as_ref().map(|dispatch| WorktreeItem {
                                board_url: dispatch.board_url.clone(),
                                item_id: dispatch.item_id.clone(),
                                number: dispatch.number,
                            }),
                        }
                    })
                    .collect();
                // Orphan / stale-worktree closed sessions — rows
                // whose `worktree_id` is `None` (collapses to "")
                // or refers to a worktree that no longer exists in
                // `p.worktrees` would otherwise drop off the UI
                // entirely (Copilot review on PR #127). Fold them
                // into the primary worktree's bucket so the user
                // can still reopen them; re-sort so the merged set
                // stays newest-first.
                if !closed_by_wt.is_empty() {
                    let leftover: Vec<ClosedSessionRow> = closed_by_wt
                        .into_values()
                        .flatten()
                        .collect();
                    // Resolve the target index in two steps so the
                    // primary lookup and the `first_mut` fallback
                    // don't both hold a `&mut` to `worktrees`.
                    let target_idx = worktrees
                        .iter()
                        .position(|w| w.id == "primary")
                        .or_else(|| (!worktrees.is_empty()).then_some(0));
                    if let Some(idx) = target_idx {
                        let target = &mut worktrees[idx];
                        target.closed_sessions.extend(leftover);
                        target.closed_sessions.sort_by(|a, b| {
                            let ka = a
                                .closed_at
                                .as_deref()
                                .and_then(codescope_core::time::parse_iso8601_secs);
                            let kb = b
                                .closed_at
                                .as_deref()
                                .and_then(codescope_core::time::parse_iso8601_secs);
                            kb.partial_cmp(&ka).unwrap_or(std::cmp::Ordering::Equal)
                        });
                    }
                    // If the project has zero worktrees the leftover
                    // rows still vanish — but that's a malformed
                    // projects.json (every project gets a synthetic
                    // primary at migration time), so we don't carve
                    // out a separate orphan disclosure for it.
                }
                (
                    idx,
                    p.id.clone(),
                    SharedString::from(p.name.clone()),
                    p.name.clone(),
                    worktrees,
                )
            })
            .collect();

        // Apply the filter input (case-insensitive substring match).
        // A project is kept when its name matches; an unmatched
        // project is still kept when at least one of its worktrees
        // matches by branch or folder leaf, in which case its
        // worktree list narrows to the matching subset. Empty filter
        // is the identity transform. Mirrors C#
        // `SidebarViewModel.FilterText` filtering — project hits keep
        // every worktree, worktree hits hoist the parent project.
        let rows: Vec<(usize, String, SharedString, String, Vec<WorktreeRowData>)> = {
            let needle = self.filter.trim().to_ascii_lowercase();
            if needle.is_empty() {
                rows
            } else {
                rows.into_iter()
                    .filter_map(|(idx, id, name, project_name, worktrees)| {
                        let project_match =
                            project_name.to_ascii_lowercase().contains(&needle);
                        if project_match {
                            return Some((idx, id, name, project_name, worktrees));
                        }
                        let kept: Vec<WorktreeRowData> = worktrees
                            .into_iter()
                            .filter(|wt| worktree_row_matches(wt, &needle))
                            .collect();
                        if kept.is_empty() {
                            None
                        } else {
                            Some((idx, id, name, project_name, kept))
                        }
                    })
                    .collect()
            }
        };

        let heading = div()
            .h(px(40.0))
            .flex()
            .flex_row()
            .items_center()
            .px_3()
            .text_size(px(11.0))
            // C# `SidebarView.xaml` paints PROJECTS with `Text.Faint`
            // (#FF606060), not `Text.Secondary`.
            .text_color(theme::text_faint())
            .child(div().flex_grow().child("PROJECTS"))
            .child(
                div()
                    .id("sidebar-add")
                    .w(px(20.0))
                    .h(px(20.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_sm()
                    .text_color(theme::ink_ghost(&theme))
                    .cursor_pointer()
                    .hover({
                        let frost = theme::frost_10(&theme);
                        let ink = theme::ink(&theme);
                        move |s| s.bg(frost).text_color(ink)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.open_new_project_dialog(window, cx);
                        }),
                    )
                    .child("+"),
            );

        let empty_state = if self.projects.projects.is_empty() {
            Some(
                div()
                    .px_3()
                    .py_4()
                    // C# `SidebarView.xaml` dashed-box hint uses
                    // `FontSize="11.5"` for its body copy.
                    .text_size(px(11.5))
                    .text_color(theme::ink_ghost(&theme))
                    .child("No projects yet. Click + to add one."),
            )
        } else {
            None
        };

        // Each project expands to one project row + zero or more
        // worktree child rows. We collect a flat `Vec<AnyElement>`
        // rather than a single iterator because the project + child
        // rows are different element shapes and need to be flattened
        // into a single `.children(...)` call.
        let items = self.sidebar_list_items(rows);
        // Only trust the drop slot while a drag is actually running; a
        // drag released outside every target leaves it behind.
        let drop_hover = if cx.has_active_drag() { self.drop_hover.clone() } else { None };
        let mut project_and_worktree_rows: Vec<gpui::AnyElement> = Vec::new();
        // Each project's rows (project, worktrees, history) are wrapped
        // into one block once the next item starts, so the whole block
        // is a single drop target (#374). `(first row index, id)`.
        let mut open_block: Option<(usize, String)> = None;
        for item in items {
            if let Some((start, project_id)) = open_block.take() {
                let block_rows: Vec<gpui::AnyElement> =
                    project_and_worktree_rows.drain(start..).collect();
                project_and_worktree_rows.push(self.render_project_block(
                    project_id,
                    block_rows,
                    drop_hover.as_ref(),
                    &theme,
                    cx,
                ));
            }
            let (idx, id, name, project_name, worktrees) = match item {
                SidebarListItem::GroupHeader(header) => {
                    project_and_worktree_rows.push(self.render_group_header(
                        header,
                        drop_hover.as_ref(),
                        &theme,
                        cx,
                    ));
                    continue;
                }
                SidebarListItem::Project(row) => row,
            };
            open_block = Some((project_and_worktree_rows.len(), id.clone()));
            let active = selected == Some(idx);
            // Issue #248: does the currently focused tab live in one of
            // this project's worktrees? If so the project row carries a
            // faint accent wash — which is the *only* active-context cue
            // when the project is collapsed and its child worktree row
            // is hidden. Compared against the same per-row cached
            // `canonical_path` as `any_busy_child`.
            let is_active_context_project = self.active_context_path.as_ref().is_some_and(|p| {
                worktrees
                    .iter()
                    .any(|wt| !wt.canonical_path.is_empty() && &wt.canonical_path == p)
            });
            // Sidebar row hover / selection fill — `#141414`
            // (Surface.Color.Elev). C# `SidebarView.xaml` hard-codes
            // `#141414` on both `IsMouseOver` and `IsSelected` triggers,
            // so both states resolve to this single colour instead of
            // the `frost_10` overlay we used before.
            let bg = if active {
                theme::surface_elev(&theme)
            } else if is_active_context_project {
                // Faint accent wash — distinct from the solid grey
                // selection fill above. Selection wins when a project is
                // both selected and the active context; the child
                // worktree row still carries the stronger wash.
                theme::active_context_wash_dim(&theme)
            } else {
                gpui::transparent_black()
            };
            let rail = if active {
                theme::accent(&theme)
            } else {
                gpui::transparent_black()
            };
            // Project name colour stays `Text.Primary` (white) in C#
            // `SidebarView.xaml` regardless of selection state — only
            // the row background + accent rail switch on active. Mirror
            // that: ink always; ink_dim was a previous Rust-side
            // departure we're rolling back for parity.
            let text_color = theme::ink(&theme);
            let frost_hover = theme::surface_elev(&theme);
            let ink_hover = theme::ink(&theme);

            let collapsed = self.collapsed_projects.contains(&id);
            // Chevron — points right when the project is collapsed,
            // down when expanded. Mirrors the C# `TreeViewItem`
            // chevron template (RotateTransform 0°/90° driven by
            // `IsExpanded`). Click toggles; the click handler stops
            // propagation so the chevron doesn't double-fire `select`.
            let chevron_glyph = if collapsed { "\u{25B8}" } else { "\u{25BE}" };
            let id_for_toggle = id.clone();
            // 24×24 hit target with a 14 px glyph — the C# `SidebarView.xaml`
            // chevron Path is 10×10 with a much smaller hit-box, which
            // user testing flagged as fiddly to land on. Bumping the
            // hit-box to a comfortable 24 px keeps the visual indent
            // identical (the 6 px right margin still sits between the
            // chevron column and the project name) but makes the click
            // target forgiving without enlarging the visible glyph too
            // far past the C# baseline.
            let chevron = div()
                .id(("project-chevron", id_hash(&id)))
                .w(px(24.0))
                .h(px(24.0))
                .mr(px(6.0))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(14.0))
                // Chevron stroke — `Text.Secondary` (ink_muted) in C#
                // `SidebarView.xaml` (`Stroke="{DynamicResource Text.Secondary}"`).
                .text_color(theme::ink_muted(&theme))
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_project_collapsed(&id_for_toggle, cx);
                    }),
                )
                .child(chevron_glyph);

            // Drag source (#374): the row drags a chip with the
            // project's name; the drop lands via its block / headers.
            let drag_payload = ProjectDrag { project_id: id.clone() };
            let drag_label = name.clone();
            let drag_theme = theme.clone();
            let project_row = div()
                .id(("project", id_hash(&id)))
                .on_drag(drag_payload, move |_payload, _offset, _window, cx| {
                    let label = drag_label.clone();
                    let theme = drag_theme.clone();
                    cx.new(|_| SidebarDragChip { label, theme })
                })
                .h(px(32.0))
                .flex()
                .flex_row()
                .items_center()
                .pr_3()
                .border_l_2()
                .border_color(rail)
                // 4 px row inset; the chevron (14 px wide + 6 px right
                // margin) sits between the rail and the project name.
                // This is a small rightward shift versus the pre-chevron
                // 10 px inset (project name now starts ~14 px further
                // right), matching the C# TreeViewItem template's
                // disclosure indent rather than trying to claw the name
                // back to its old origin.
                .pl(px(4.0))
                .bg(bg)
                .text_color(text_color)
                .text_size(px(13.0))
                .cursor_pointer()
                .hover(move |s| {
                    if active { s } else { s.bg(frost_hover).text_color(ink_hover) }
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.select(idx, cx)),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        this.open_project_menu(idx, event.position, cx);
                    }),
                )
                .child(chevron)
                .child(div().flex_grow().truncate().child(name));
            // A collapsed project shows one dot per live session (red
            // busy, green idle), in worktree-row order, so the hidden
            // rows still report "3 working, 1 done" (#374). Expanded,
            // the worktree rows carry their own dots, so the project
            // row stays bare. This replaced the single busy dot the C#
            // template showed regardless of collapse state.
            let collapsed_dots = if collapsed {
                self.project_session_dots(&id, &worktrees)
            } else {
                Vec::new()
            };
            let project_row = match render_session_dots(collapsed_dots, &theme) {
                Some(dots) => project_row.child(dots),
                None => project_row,
            };
            project_and_worktree_rows.push(project_row.into_any_element());

            // Skip rendering the worktree children + placeholder
            // entirely when the user has collapsed the project.
            // The chevron icon flipping right is the only visible
            // change in that case.
            if collapsed {
                continue;
            }

            // Empty-state placeholder when a project has no non-primary
            // worktrees. Mirrors the `(no worktrees)` row C# renders
            // under an expanded project with empty `Worktrees`. Single
            // dim row, indented to align with the worktree children
            // that *would* live here.
            // Remote-shell projects (#323) have no worktrees by
            // construction. Instead of the "(no worktrees)" placeholder
            // they get a single child row showing the saved command;
            // double-click opens (or focuses) the tab, right-click
            // opens the trimmed project menu. Same row geometry as a
            // worktree row so the tree reads consistently.
            let remote_command: Option<String> = self
                .projects
                .projects
                .get(idx)
                .filter(|p| p.remote_shell_command().is_some())
                .map(|p| self.agent_registry.assemble_remote_command(p));
            if let Some(command) = remote_command {
                let frost_hover = theme::surface_elev(&theme);
                let ink_hover = theme::ink(&theme);
                let project_id_for_open = id.clone();
                let project_idx_for_menu = idx;
                let has_live_tab = self.remote_live_project_ids.contains(&id);
                let rail_color = if has_live_tab {
                    theme::accent(&theme)
                } else {
                    gpui::transparent_black()
                };
                let dot_color = if has_live_tab {
                    theme::signal_ok()
                } else {
                    theme::ink_ghost(&theme)
                };
                let command_label: SharedString = command.into();
                let remote_row = div()
                    .id(("remote-shell", id_hash(&id)))
                    .h(px(28.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .border_l_2()
                    .border_color(rail_color)
                    .pl(px(32.0))
                    .pr_3()
                    .gap_2()
                    .text_color(theme::ink_muted(&theme))
                    .text_size(px(11.5))
                    .cursor_pointer()
                    .hover(move |s| s.bg(frost_hover).text_color(ink_hover))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            if is_double_click(event.click_count) {
                                cx.emit(SidebarEvent::OpenRemoteShell {
                                    project_id: project_id_for_open.clone(),
                                    force_new: false,
                                });
                            } else {
                                this.select(project_idx_for_menu, cx);
                            }
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            this.open_project_menu(project_idx_for_menu, event.position, cx);
                        }),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .w(px(6.0))
                            .h(px(6.0))
                            .rounded_full()
                            .bg(dot_color),
                    )
                    .child(
                        div()
                            .flex_grow()
                            .truncate()
                            .font(theme::font_mono())
                            .child(command_label),
                    );
                project_and_worktree_rows.push(remote_row.into_any_element());
                continue;
            }
            let has_pending = self.pending_worktrees.for_project(&id).next().is_some();
            if worktrees.is_empty() && !has_pending {
                // Stable id keyed off the project id (same hash
                // strategy `project_row` and `wt_row` use) so gpui
                // can track this placeholder across renders without
                // confusing it with a real worktree child when the
                // user adds the project's first worktree.
                let placeholder = div()
                    .id(("worktree-placeholder", id_hash(&id)))
                    .h(px(28.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .pl(px(34.0))
                    .pr_3()
                    .text_color(theme::ink_ghost(&theme))
                    .text_size(px(11.5))
                    .child("(no worktrees)");
                project_and_worktree_rows.push(placeholder.into_any_element());
            }
            // Non-primary worktree rows. Indented to make the parent /
            // child relationship obvious; click emits `OpenSession`
            // which the AppShell catches to spawn a tab pinned to the
            // worktree's path. Right-click opens the worktree context
            // menu (Reveal / Open in WT / Copy path / Remove…).
            for wt in worktrees.into_iter() {
                // Prefer the live branch from `git_status` over the
                // persisted `worktree.branch` — primary worktrees in
                // `projects.json` carry `branch: None` (the migration
                // synthesises them without a branch label) and the
                // git poller fills in the real value within a few
                // seconds of launch. Falling back to the persisted
                // branch then to the folder leaf keeps the row
                // useful while the first poll is still in flight.
                // `branch_name()` skips the detached-HEAD short-SHA
                // stand-in — a detached worktree falls through to the
                // persisted branch / folder leaf instead of rendering
                // a random-looking hex label (#319).
                let wt_label: SharedString = self
                    .git_status
                    .get(&wt.path)
                    .and_then(|g| g.branch_name().map(str::to_string))
                    .or_else(|| wt.branch.clone())
                    .unwrap_or_else(|| {
                        std::path::Path::new(&wt.path)
                            .file_name()
                            .and_then(|s| s.to_str())
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| wt.path.clone())
                    })
                    .into();
                let wt_path_for_event = wt.path.clone();
                let project_idx_for_menu = idx;
                // The right-click handler captures the worktree id by
                // clone — looking up by id at action time makes the
                // menu robust against `projects.json` rewrites that
                // shift indices, and avoids the bug where enumerating
                // the *filtered* (non-primary) view here would mis-map
                // to the unfiltered `project.worktrees` later.
                let wt_id_for_menu = wt.id.clone();
                // Renders `{project} · {branch}`, matching the C#
                // build's `$"{project.Name} · {branch}"` convention in
                // `MainViewModel.RefreshTabTitlesForWorktree`.
                let title_label = codescope_core::TabTitle::worktree(
                    project_name.to_string(),
                    wt_label.to_string(),
                );
                // Worktree row hover — same `#141414` fill as project rows.
                let frost_hover = theme::surface_elev(&theme);
                let ink_hover = theme::ink(&theme);
                // Resolve agent-state for this worktree's 6 px dot.
                // Mirrors C# `WorktreeViewModel.DotState`:
                //   * `busy` — at least one adopted session is in
                //     `Busy` / `PendingToolUse` → `signal_warn` (red)
                //     plus a pulsing halo behind the dot.
                //   * `idle` — at least one adopted session live but
                //     none busy → `signal_ok` (green).
                //   * `rest` — no live sessions for this path → dim
                //     `#2A2A2A` grey (C# WPF DataTemplate constant;
                //     `ink_ghost` is the closest themeable analogue).
                // Dirty state intentionally does *not* feed the dot
                // colour any more — that lives in the right-aligned
                // `chg` status slug already. The old dirty colouring
                // was a porting mistake; see PR #133 / docs handoff.
                // Reuse the canonical form cached on `WorktreeRowData`
                // — see `any_busy_child` above for why we don't
                // canonicalise here per render frame.
                let wt_canon = wt.canonical_path.as_str();
                let has_active_session =
                    !wt_canon.is_empty() && self.active_paths.contains(wt_canon);
                let has_busy_session =
                    !wt_canon.is_empty() && self.busy_paths.contains(wt_canon);
                // Issue #248: is this the worktree of the currently
                // focused tab? Exactly one row matches at a time (the
                // active tab in the focused group). Gets the stronger
                // accent wash — distinct from the thin `has_active_session`
                // rail (which marks *any* worktree with a live session).
                let is_active_context = !wt_canon.is_empty()
                    && self.active_context_path.as_deref() == Some(wt_canon);
                let dot_color = if has_busy_session {
                    theme::signal_warn()
                } else if has_active_session {
                    theme::signal_ok()
                } else {
                    theme::ink_ghost(&theme)
                };
                // Element id is keyed off `(project.id, worktree.id)`
                // so primary rows from different projects (which all
                // share `wt.id == "primary"`) don't collide in gpui's
                // id-based element reuse table.
                let wt_row_id = format!("{}/{}", id, wt.id);
                // 2 px accent rail on the left edge when the worktree
                // has a live session. Mirrors C# `SidebarView.xaml`
                // lines 308-334 — the Rectangle in column 0 of the
                // worktree DataTemplate whose Opacity flips to 1 on
                // `HasActiveSession`. There is no worktree-row
                // selection state in the Rust port yet, so the
                // `IsSelected` half of the WPF trigger is a no-op
                // here; if/when that lands, OR it in alongside
                // `has_active_session`.
                let rail_color = if has_active_session {
                    theme::accent(&theme)
                } else {
                    gpui::transparent_black()
                };
                // Base row fill — accent wash for the focused tab's
                // worktree (#248), transparent otherwise. The `.hover`
                // fill below overrides it on pointer-over, which is the
                // intended momentary feedback.
                let active_context_bg = if is_active_context {
                    theme::active_context_wash(&theme)
                } else {
                    gpui::transparent_black()
                };
                let wt_row = div()
                    .id(("worktree", id_hash(&wt_row_id)))
                    .h(px(28.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .border_l_2()
                    .border_color(rail_color)
                    .bg(active_context_bg)
                    // 32 px content inset (was 34 before the 2 px rail
                    // was added) so the dot sits at the same column as
                    // before. Border lives outside `pl` in gpui's box
                    // model, so total left offset is still 34 px.
                    .pl(px(32.0))
                    .pr_3()
                    .gap_2()
                    // Branch label default — `Text.Secondary` =
                    // `Fig.Color.InkMuted` (#A6A6A6) per the C# template.
                    // Selected-row override (white + Medium) is a TODO —
                    // tracking row selection lands with #133 follow-up.
                    .text_color(theme::ink_muted(&theme))
                    // Worktree row text size — mirrors `FontSize="11.5"` on
                    // the `DisplayBranch` TextBlock in `SidebarView.xaml`.
                    .text_size(px(11.5))
                    .cursor_pointer()
                    .hover(move |s| s.bg(frost_hover).text_color(ink_hover))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            // Single-click selects (highlights the owning
                            // project, mirroring C# `OnTreeSelectionChanged`
                            // setting `SelectedWorktree` / `SelectedProject`).
                            // Double-click is the explicit "open session"
                            // gesture — same semantics as C#
                            // `OnTreeDoubleClick`: focus an existing tab for
                            // this worktree, or spawn one if none exists.
                            // The worktree context menu's "Open session" /
                            // "New <agent> session" rows remain the keyboard /
                            // right-click paths.
                            if is_double_click(event.click_count) {
                                // Resolve the default agent so the
                                // worktree double-click lands the user
                                // in their configured agent (Claude /
                                // Codex / …), not a plain shell. The
                                // sidebar's `agent_registry` is kept in
                                // lockstep with `Settings.default_agent`
                                // via `apply_agent_registry` on save —
                                // so a freshly-saved default takes
                                // effect on the very next double-click.
                                let (agent_id, auto_type) = match this.default_agent_launch() {
                                    Some((id, at)) => (Some(id), at),
                                    None => (None, None),
                                };
                                cx.emit(SidebarEvent::OpenSession {
                                    working_directory: PathBuf::from(&wt_path_for_event),
                                    title: title_label.clone(),
                                    auto_type,
                                    agent_id,
                                    force_new: false,
                                    force_shell: false,
                                });
                            } else {
                                this.select(project_idx_for_menu, cx);
                            }
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener({
                            let id_for_menu = wt_id_for_menu.clone();
                            move |this, event: &MouseDownEvent, _, cx| {
                                this.open_worktree_menu(
                                    project_idx_for_menu,
                                    id_for_menu.clone(),
                                    event.position,
                                    cx,
                                );
                            }
                        }),
                    )
                    // Dot + halo container. The dot is always 6 px;
                    // the halo is a larger ellipse rendered *behind*
                    // it via absolute positioning, animating opacity
                    // from 0.55→0 on a 1.4 s repeat. Mirrors the WPF
                    // Storyboard in `SidebarView.xaml` lines 339-401
                    // — gpui doesn't ship a `ScaleTransform`-style
                    // transform on `div`, so we fix the halo at a
                    // bigger diameter (12 px) and animate opacity
                    // only. Visually it reads the same: a soft red
                    // pulse that radiates and fades. Per-frame
                    // redraws only run while at least one busy row
                    // is on-screen — `AnimationExt::with_animation`
                    // calls `window.request_animation_frame()` only
                    // for the duration of the animation.
                    .child({
                        let dot = div()
                            .w(px(6.0))
                            .h(px(6.0))
                            .rounded_full()
                            .bg(dot_color);
                        let container = div()
                            .relative()
                            .flex_shrink_0()
                            .w(px(14.0))
                            .h(px(14.0))
                            .flex()
                            .items_center()
                            .justify_center();
                        if has_busy_session {
                            // Halo: 12 px circle, signal_warn, faded.
                            // Absolute-positioned so it overlaps the
                            // 6 px dot rather than displacing it in
                            // the flex row. Animation id is keyed off
                            // the worktree row id so multiple busy
                            // rows animate independently.
                            let halo_id = ("worktree-halo", id_hash(&wt_row_id));
                            let halo = div()
                                .absolute()
                                // Centre the 12 px halo inside the
                                // 14 px container so it overlaps the
                                // 6 px dot in the middle. Without
                                // explicit top/left offsets gpui
                                // defaults to (0,0), pinning the
                                // halo to the corner — Copilot
                                // review on PR #136.
                                .top(px(1.0))
                                .left(px(1.0))
                                .w(px(12.0))
                                .h(px(12.0))
                                .rounded_full()
                                .bg(theme::signal_warn())
                                .with_animation(
                                    halo_id,
                                    Animation::new(Duration::from_millis(1400)).repeat(),
                                    |this, delta| {
                                        // Match the WPF keyframe shape:
                                        // 0.0s → 0.55, 1.0s → 0, hold
                                        // until 1.4s. Convert the 0..1
                                        // animation delta accordingly.
                                        let pulse_end = 1.0_f32 / 1.4_f32; // ≈ 0.7143
                                        let opacity = if delta < pulse_end {
                                            0.55_f32 * (1.0_f32 - delta / pulse_end)
                                        } else {
                                            0.0_f32
                                        };
                                        this.opacity(opacity)
                                    },
                                );
                            container.child(halo).child(dot)
                        } else {
                            container.child(dot)
                        }
                    })
                    // Branch label — mono, mirrors `Fig.Font.Mono` on
                    // the `DisplayBranch` TextBlock in
                    // `SidebarView.xaml` (worktree DataTemplate).
                    .child(
                        div()
                            .flex_grow()
                            .truncate()
                            .font(theme::font_mono())
                            .child(wt_label),
                    )
                    .children(wt.item.as_ref().map(|item| {
                        let board_url = item.board_url.clone();
                        let item_id = item.item_id.clone();
                        div()
                            .id(("worktree-item", id_hash(&wt_row_id)))
                            .flex_shrink_0()
                            .px(px(4.0))
                            .border_1()
                            .border_color(theme::divider(&theme))
                            .rounded(px(4.0))
                            .text_size(px(10.0))
                            .text_color(theme::ink_muted(&theme))
                            .font(theme::font_mono())
                            .cursor_pointer()
                            .hover(move |s| s.text_color(ink_hover))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |_, _, _, cx| {
                                    cx.stop_propagation();
                                    cx.emit(SidebarEvent::OpenBoardItem {
                                        board_url: board_url.clone(),
                                        item_id: item_id.clone(),
                                    });
                                }),
                            )
                            .child(SharedString::from(format!("#{}", item.number)))
                    }));
                // Resolve the PR cache for this worktree (matched on
                // the *current* branch, same logic the menu uses) so
                // both the status slug and the badge can read from a
                // single source. `pr_info` is `Some` only when the
                // cached `Resolved.branch` still matches the live one
                // — a branch switch invalidates the cached view until
                // the next poll lands.
                let pr_info: Option<&PullRequestInfo> = {
                    let live_branch = self
                        .git_status
                        .get(&wt.path)
                        .and_then(|s| s.branch_name().map(str::to_string))
                        .or_else(|| wt.branch.clone());
                    match (live_branch.as_ref(), self.pr_urls.get(&wt.path)) {
                        (
                            Some(live),
                            Some(PrLookup::Resolved { branch, info: Some(info) }),
                        ) if branch == live => Some(info),
                        _ => None,
                    }
                };
                let ci_status = pr_info.map(|i| i.ci_status).unwrap_or(CiStatus::None);

                // Right-aligned status slug — `chg` / `↑N ↓N` / `idle`
                // computed by `worktree_status_label_with_ci` from the
                // cached `git_status` snapshot + the PR's CI rollup.
                // Renders the same information the C#
                // `WorktreeViewModel.StatusLabel` slot shows, in
                // `Fig.Font.Mono` at 10 pt with a dim `ink_ghost`
                // foreground. `busy` (active agent) is still TODO —
                // the Rust port has no per-tab session model yet.
                // A plain folder gets a `no git` slug in the same slot
                // — the one visible cue that this project has no
                // branch, diff, or worktrees to offer (#338).
                let status_slug = if self.non_repo_paths.contains_key(&wt.path) {
                    "no git".to_string()
                } else {
                    self.git_status
                        .get(&wt.path)
                        .map(|s| {
                            codescope_core::git::worktree_status_label_with_ci(s, ci_status)
                        })
                        .unwrap_or_default()
                };
                let wt_row = if status_slug.is_empty() {
                    wt_row
                } else {
                    wt_row.child(
                        div()
                            .ml(px(8.0))
                            .mr(px(4.0))
                            .text_size(px(10.0))
                            // Status slug — `Text.Faint` (#606060) in
                            // the C# `WorktreeViewModel.StatusLabel`
                            // TextBlock, mono. The `ci!` slug stays in
                            // `text_faint` (matches the C# binding) —
                            // the dedicated CI glyph in the PR badge
                            // is where the failure colour lives.
                            .text_color(theme::text_faint())
                            .font(theme::font_mono())
                            .child(status_slug),
                    )
                };

                // PR badge — `#42 ✓` style, rendered to the right of
                // the status slug. Hidden when no PR is cached for
                // this worktree (lazy fetch in `open_worktree_menu` +
                // 60 s `start_pr_poll` warmup means the badge appears
                // within a minute of the worktree being visible). The
                // CI glyph colour shifts with the rollup:
                //   ✓ success  → `signal_ok`
                //   ✗ failure  → `signal_warn`
                //   ◐ pending  → `text_faint` (no signal colour yet)
                //   ·  none    → `text_faint`
                // Mirrors C# `WorktreeViewModel.PrBadgeText` +
                // `CiGlyph` on the sidebar's `BadgeBox` template.
                let wt_row = if let Some(info) = pr_info {
                    let glyph_color = match info.ci_status {
                        CiStatus::Success => theme::signal_ok(),
                        CiStatus::Failure => theme::signal_warn(),
                        CiStatus::Pending | CiStatus::None => theme::text_faint(),
                    };
                    let glyph: &'static str = match info.ci_status {
                        CiStatus::Success => "\u{2713}", // ✓
                        CiStatus::Pending => "\u{25D0}", // ◐
                        CiStatus::Failure => "\u{2717}", // ✗
                        CiStatus::None => "\u{00B7}",    // ·
                    };
                    let pr_number_label = format!("#{}", info.number);
                    wt_row
                        .child(
                            div()
                                .ml(px(6.0))
                                .text_size(px(10.0))
                                .text_color(theme::text_faint())
                                .font(theme::font_mono())
                                .child(pr_number_label),
                        )
                        .child(
                            div()
                                .ml(px(3.0))
                                .mr(px(4.0))
                                .text_size(px(10.0))
                                .text_color(glyph_color)
                                .font(theme::font_mono())
                                .child(glyph),
                        )
                } else {
                    wt_row
                };
                // History disclosure chevron — only when the worktree
                // has any closed-session rows. Mirrors C# `SidebarView`'s
                // chevron Border which is gated on `HasHistory`.
                // ▸ collapsed, ▾ expanded; click flips
                // `expanded_worktrees`. The C# Path is 8×8 (`SidebarView.xaml`
                // history chevron); user testing flagged it as too small
                // to hit comfortably. Hit-target is a 20×20 box around a
                // 12 px glyph — keeps the visual delta from the project
                // chevron (which is bigger again at 14 px / 24×24) so the
                // hierarchy reads correctly, while staying clickable
                // without precision targeting.
                let wt_key = wt_row_id.clone();
                let has_history = !wt.closed_sessions.is_empty();
                let history_expanded = self.expanded_worktrees.contains(&wt_key);
                let wt_row = if has_history {
                    let glyph = if history_expanded { "\u{25BE}" } else { "\u{25B8}" };
                    let key_for_toggle = wt_key.clone();
                    wt_row.child(
                        div()
                            .id(("worktree-history-chevron", id_hash(&wt_key)))
                            .w(px(20.0))
                            .h(px(20.0))
                            .ml(px(4.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(12.0))
                            // History chevron — `Stroke="{DynamicResource Text.Faint}"`
                            // in `SidebarView.xaml`.
                            .text_color(theme::text_faint())
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_worktree_expanded(&key_for_toggle, cx);
                                }),
                            )
                            .child(glyph),
                    )
                } else {
                    wt_row
                };
                project_and_worktree_rows.push(wt_row.into_any_element());

                // Live session rows — one per open tab in this worktree,
                // always shown, so two sessions in one worktree read as
                // two rows. Click brings the tab to the front.
                if let Some(live) = self.live_sessions.get(&wt.canonical_path) {
                    let frost_hover = theme::surface_elev(&theme);
                    let ink_hover = theme::ink(&theme);
                    for row in live {
                        let tab_id = row.tab_id;
                        let dot_color = match row.dot {
                            Some(SessionDot::Busy) => theme::signal_warn(),
                            Some(SessionDot::Idle) => theme::signal_ok(),
                            None => theme::text_faint(),
                        };
                        let label_color = if row.focused {
                            theme::ink(&theme)
                        } else {
                            theme::ink_muted(&theme)
                        };
                        let live_row = div()
                            .id(("live-session", tab_id))
                            .h(px(24.0))
                            .flex()
                            .flex_row()
                            .items_center()
                            .pl(px(46.0)) // same indent as the history rows
                            .pr_3()
                            .gap_2()
                            .text_size(px(11.0))
                            .cursor_pointer()
                            .when(row.focused, |s| s.bg(theme::active_context_wash_dim(&theme)))
                            .hover(move |s| s.bg(frost_hover).text_color(ink_hover))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |_, _, _, cx| {
                                    cx.stop_propagation();
                                    cx.emit(SidebarEvent::FocusTab { tab_id });
                                }),
                            )
                            .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(dot_color))
                            .child(
                                div()
                                    .flex_grow()
                                    .truncate()
                                    .text_color(label_color)
                                    .child(row.label.clone()),
                            );
                        project_and_worktree_rows.push(live_row.into_any_element());
                    }
                }

                // Closed-session history rows. Hidden unless the user
                // has expanded this worktree's chevron. Each row is dim
                // (mirrors C#'s `Opacity=0.55` data template) with a
                // hollow outline dot, the session label in mono, and a
                // right-aligned relative-time stamp. Click emits
                // `ReopenSession` so AppShell can run
                // `SessionManager::reopen` and spawn a fresh tab.
                if has_history && history_expanded {
                    let now_iso = codescope_core::session::now_iso8601();
                    // Outline dot stroke + timestamp share `Text.Faint`
                    // in the C# `SessionTabViewModel` history template
                    // (`Stroke="{DynamicResource Text.Faint}"` and
                    // `Foreground="{DynamicResource Text.Faint}"`).
                    // Label foreground is `Text.Secondary` (ink_muted).
                    let outline_color = theme::text_faint();
                    let label_color = theme::ink_muted(&theme);
                    let ts_color = theme::text_faint();
                    // History row hover — same `#141414` fill as
                    // every other row in the sidebar tree.
                    let frost_hover = theme::surface_elev(&theme);
                    let ink_hover = theme::ink(&theme);
                    for row in wt.closed_sessions.into_iter() {
                        let session_id = row.session_id.clone();
                        let id_for_click = session_id.clone();
                        let relative = codescope_core::session::format_closed_at_relative(
                            row.closed_at.as_deref(),
                            &now_iso,
                        );
                        let history_id = format!("{}/{}", wt_key, session_id);
                        let history_row = div()
                            .id(("history", id_hash(&history_id)))
                            .h(px(24.0))
                            .flex()
                            .flex_row()
                            .items_center()
                            .pl(px(46.0)) // indent under the parent worktree's branch label
                            .pr_3()
                            .gap_2()
                            .text_size(px(11.0))
                            .cursor_pointer()
                            .hover(move |s| s.bg(frost_hover).text_color(ink_hover))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |_, event: &MouseDownEvent, _, cx| {
                                    // Single-click is select-only (the
                                    // hover/selection highlight gives feedback
                                    // that the row was hit). Double-click is
                                    // the explicit reopen gesture, mirroring
                                    // C# `OnTreeDoubleClick`'s
                                    // `ReopenClosedSessionCommand` branch.
                                    if is_double_click(event.click_count) {
                                        cx.emit(SidebarEvent::ReopenSession {
                                            session_id: id_for_click.clone(),
                                        });
                                    }
                                }),
                            )
                            // Right-click opens the closed-history
                            // context menu (Reopen + Rename…). Mirrors
                            // the C# `SessionTabViewModel` template's
                            // right-click affordance on history rows.
                            .on_mouse_down(MouseButton::Right, {
                                let id_for_ctx = session_id.clone();
                                let label_for_ctx = row.label.to_string();
                                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.open_history_menu(
                                        id_for_ctx.clone(),
                                        label_for_ctx.clone(),
                                        event.position,
                                        cx,
                                    );
                                })
                            })
                            // Hollow outline dot — `border_1` + transparent
                            // bg matches the WPF `Stroke=Text.Faint`
                            // ellipse on the closed-row template, marking
                            // the row as inactive at a glance.
                            .child(
                                div()
                                    .w(px(6.0))
                                    .h(px(6.0))
                                    .rounded_full()
                                    .border_1()
                                    .border_color(outline_color),
                            )
                            // Dim label — `Opacity=0.55` on the C#
                            // history DataTemplate, approximated here
                            // by `text_color = ink_dim`. No
                            // strikethrough in the WPF reference, so
                            // we don't add one.
                            .child(
                                div()
                                    .flex_grow()
                                    .truncate()
                                    .font(theme::font_mono())
                                    .text_color(label_color)
                                    .child(row.label.clone()),
                            )
                            .child(
                                div()
                                    .ml(px(8.0))
                                    .text_size(px(10.0))
                                    .text_color(ts_color)
                                    .font(theme::font_mono())
                                    .child(relative),
                            );
                        project_and_worktree_rows.push(history_row.into_any_element());
                    }
                }
            }
            // Worktrees whose `git worktree add` is still running
            // (#342): same row geometry as a real worktree, with an
            // accent pulse in the dot slot and a `creating…` slug where
            // the status slug goes. Inert — there is nothing to open
            // or right-click until git is done; then the real row
            // replaces it.
            for pending in self.pending_worktrees.for_project(&id) {
                let pending_row = div()
                    .id(("worktree-creating", pending.id))
                    .h(px(28.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .border_l_2()
                    .border_color(gpui::transparent_black())
                    .pl(px(32.0))
                    .pr_3()
                    .gap_2()
                    .text_color(theme::ink_ghost(&theme))
                    .text_size(px(11.5))
                    .child(creating_pulse(
                        ("worktree-creating-pulse", pending.id),
                        theme::accent(&theme),
                    ))
                    .child(
                        div()
                            .flex_grow()
                            .truncate()
                            .font(theme::font_mono())
                            .child(SharedString::from(pending.branch.clone())),
                    )
                    .child(
                        div()
                            .ml(px(8.0))
                            .mr(px(4.0))
                            .text_size(px(10.0))
                            .text_color(theme::text_faint())
                            .font(theme::font_mono())
                            .child("creating…"),
                    );
                project_and_worktree_rows.push(pending_row.into_any_element());
            }
        }
        if let Some((start, project_id)) = open_block.take() {
            let block_rows: Vec<gpui::AnyElement> =
                project_and_worktree_rows.drain(start..).collect();
            project_and_worktree_rows.push(self.render_project_block(
                project_id,
                block_rows,
                drop_hover.as_ref(),
                &theme,
                cx,
            ));
        }

        // `flex_grow` + `min_h(0)` + `overflow_y_scroll` so the
        // project/worktree tree absorbs remaining height in the
        // sidebar's flex column and clips + scrolls instead of
        // pushing the footer off the bottom edge with a long
        // project list. Same pattern AppShell's notifications panel
        // uses; without `min_h(0)` flex children default to their
        // content's intrinsic size and the column overflows.
        let mut body = div()
            .id("sidebar-body")
            .flex()
            .flex_col()
            .flex_grow()
            .overflow_y_scroll()
            .py_1()
            .children(project_and_worktree_rows);
        body.style().min_size.height = Some(gpui::Length::Definite(px(0.0).into()));
        if let Some(es) = empty_state {
            body = body.child(es);
        }
        body = body.children(self.render_bots(&theme, cx));

        // ── Footer: Overview + New Project, stacked, separated from
        //    the tree by a 1 px divider. Mirrors the bottom block in
        //    `legacy:CodeScope.Ui/Views/SidebarView.xaml`:
        //
        //    <Border BorderThickness="0,1,0,0" Padding="8">
        //      <StackPanel>
        //        <Button (Sidebar.OverviewButton, h=36)>
        //          <Grid> Overview | ⌃⇧O keycap </Grid>
        //        </Button>
        //        <Button (Sidebar.NewProjectButton, h=40, mt=6)
        //                BorderThickness="2,0,0,0" /* accent rail */>
        //          <StackPanel> + | New Project </StackPanel>
        //        </Button>
        //      </StackPanel>
        //    </Border>
        //
        //    Overview: emits `SidebarEvent::OpenOverview`. The C#
        //    Overview view isn't ported yet, so AppShell catches the
        //    event and surfaces a "coming soon" toast — wiring stays
        //    correct for the future port.
        //    New Project: routes to `open_new_project_dialog`, the
        //    same entry point the `+` glyph in the heading uses (PR
        //    #124). The function itself enforces the
        //    `new_project_dialog().is_none() && dialog().is_none()`
        //    gate so both call sites share one source of truth and
        //    neither can stack a second modal on top of an open one.
        let footer = {
            let frost_hover = theme::frost_10(&theme);
            let ink_hover = theme::ink(&theme);
            let elev = theme::elevated(&theme);
            let divider = theme::divider(&theme);
            let ink_dim = theme::ink_dim(&theme);
            let accent = theme::accent(&theme);

            // Overview button — 36 px tall, dim text, mono ⌃⇧O keycap
            // on the right inside a 1 px outlined pill. Mirrors
            // `Sidebar.OverviewButton` in `SidebarView.xaml`. When the
            // Overview panel is on stage (`overview_visible == true`)
            // the row picks up the accent palette (accent foreground,
            // 2 px accent rail on the left edge) — same DataTrigger
            // the C# `IsOverviewVisible` binding fires for the WPF
            // button.
            let overview_active = self.overview_visible;
            let overview_btn = div()
                .id("sidebar-footer-overview")
                .h(px(36.0))
                .px_3()
                .flex()
                .flex_row()
                .items_center()
                .rounded(px(6.0))
                .bg(elev)
                .text_size(px(12.0))
                .when(overview_active, |s| {
                    s.border_l_2()
                        .border_color(accent)
                        .text_color(accent)
                })
                .when(!overview_active, |s| s.text_color(ink_dim))
                .cursor_pointer()
                .hover(move |s| s.bg(frost_hover).text_color(ink_hover))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_, _, _, cx| {
                        cx.emit(SidebarEvent::OpenOverview);
                    }),
                )
                .child(div().flex_grow().child("Overview"))
                .child(
                    // Overview keycap — `Foreground="{DynamicResource Text.Faint}"`
                    // on the inner TextBlock in `SidebarView.xaml`,
                    // mono.
                    div()
                        .px(px(5.0))
                        .py(px(1.0))
                        .border_1()
                        .border_color(divider)
                        .rounded(px(3.0))
                        .text_size(px(10.0))
                        .text_color(theme::text_faint())
                        .font(theme::font_mono())
                        .child("⌃⇧ O"),
                );

            // New Project — 40 px tall signature CTA. Flush-left 2 px
            // accent rail, accent-coloured `+` glyph, sans-serif label.
            // Mirrors `Sidebar.NewProjectButton` in `SidebarView.xaml`.
            // `mt(px(6.0))` reproduces the StackPanel's `Margin="0,6,0,0"`
            // gap between the two buttons.
            let new_project_btn = div()
                .id("sidebar-footer-newproject")
                .mt(px(6.0))
                .h(px(40.0))
                .pl(px(12.0))
                .pr(px(12.0))
                .flex()
                .flex_row()
                .items_center()
                .border_l_2()
                .border_color(accent)
                .rounded(px(6.0))
                .bg(elev)
                .text_color(ink_dim)
                .text_size(px(13.0))
                .cursor_pointer()
                .hover(move |s| s.bg(frost_hover).text_color(ink_hover))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        this.open_new_project_dialog(window, cx);
                    }),
                )
                .child(
                    div()
                        .text_size(px(14.0))
                        .text_color(accent)
                        .font(theme::font_mono())
                        .child("+"),
                )
                .child(
                    div()
                        .ml(px(8.0))
                        .child("New Project"),
                );

            let board_active = self.board_visible;
            let board_btn = div()
                .id("sidebar-footer-board")
                .mt(px(4.0))
                .h(px(36.0))
                .px_3()
                .flex()
                .flex_row()
                .items_center()
                .rounded(px(6.0))
                .bg(elev)
                .text_size(px(12.0))
                .when(board_active, |s| s.border_l_2().border_color(accent).text_color(accent))
                .when(!board_active, |s| s.text_color(ink_dim))
                .cursor_pointer()
                .hover(move |s| s.bg(frost_hover).text_color(ink_hover))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_, _, _, cx| cx.emit(SidebarEvent::OpenBoard)),
                )
                .child(div().flex_grow().child("Board"))
                .when(self.board_needs_you > 0, |s| {
                    s.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(11.0))
                            .text_color(theme::signal_review())
                            .font(theme::font_mono())
                            .child(div().size(px(6.0)).rounded_full().bg(theme::signal_review()))
                            .child(SharedString::from(self.board_needs_you.to_string())),
                    )
                });

            let bots = &self.bots;
            let control_room_btn = (!bots.hosts.is_empty()).then(|| {
                div()
                    .id("sidebar-footer-control-room")
                    .mt(px(4.0))
                    .h(px(36.0))
                    .px_3()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .rounded(px(6.0))
                    .bg(elev)
                    .text_size(px(12.0))
                    .when(bots.control_room_open, |s| {
                        s.border_l_2()
                            .border_color(accent)
                            .text_color(accent)
                    })
                    .when(!bots.control_room_open, |s| s.text_color(ink_dim))
                    .cursor_pointer()
                    .hover(move |s| s.bg(frost_hover).text_color(ink_hover))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_, _, _, cx| {
                            cx.emit(SidebarEvent::ToggleControlRoom);
                        }),
                    )
                    .child(div().flex_grow().child("Control room"))
                    .when(bots.needs_you > 0, |s| {
                        s.child(count_pill(bots.needs_you, &theme))
                    })
                    .child(
                        div()
                            .px(px(5.0))
                            .py(px(1.0))
                            .border_1()
                            .border_color(divider)
                            .rounded(px(3.0))
                            .text_size(px(10.0))
                            .text_color(theme::text_faint())
                            .font(theme::font_mono())
                            .child("⌃⇧ I"),
                    )
            });

            div()
                .flex()
                .flex_col()
                .border_t_1()
                .border_color(divider)
                .p_2()
                .child(overview_btn)
                .children(control_room_btn)
                .child(board_btn)
                .child(new_project_btn)
        };

        // Filter input — text field above the project tree that
        // hides rows whose project name / worktree branch / folder
        // leaf don't match (case-insensitive substring). Mirrors C#
        // `SidebarViewModel.FilterText`; the empty filter shows every
        // row.
        let filter_input = self.render_filter_input(&theme, window, cx);

        // Width is set by the parent wrapper in `AppShell` so the
        // sidebar can be drag-resized + collapsed at the shell level.
        // We just fill what we're given.
        let mut root = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::elevated(&theme))
            .border_r_1()
            .border_color(theme::divider(&theme))
            // Mirror the C# build's `Fig.Font.Sans` default for the
            // sidebar — TextElement.FontFamily on `SidebarView` (see
            // `legacy:CodeScope.Ui/Views/SidebarView.xaml`). Branch labels
            // and status slugs override this with `theme::font_mono()`
            // on their own `div`, matching the per-element
            // `Fig.Font.Mono` overrides on those XAML nodes.
            .font(theme::font_sans())
            // Drag-a-folder onto the sidebar adds it as a project —
            // mirrors C# `SidebarView.xaml.cs::OnDrop`. gpui translates
            // the OS file-drop into an internal drag with an
            // `ExternalPaths` payload; we receive it via `on_drop` and
            // dispatch each existing directory through the same
            // `add_project` entry point the `+ New Project` button uses.
            // Files / non-existent paths are silently skipped — matches
            // C# `PayloadFolders` filtering on `Directory.Exists`.
            // Dropped on a section header or a project block instead,
            // the folder joins that section (#374) — those targets stop
            // propagation, so this only sees drops elsewhere ("Other").
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                this.add_dropped_folders(paths, None, cx);
            }))
            .child(heading)
            .child(filter_input)
            .child(div().h_px().bg(theme::divider(&theme)))
            .child(body)
            .child(footer);

        // Build whichever context menu is open (project / worktree /
        // none). Snapshot indices + position up-front so the closure-
        // borrow on `self.menu` doesn't outlast the render helper
        // calls below.
        //
        // Submenu offsets — the y-position of the "New session ▸" row
        // inside each parent menu, measured from the parent menu's
        // top-left. Both menus put the header at the top, then a
        // divider, so the row lands at roughly the same offset for
        // both. Kept as constants to make the parity intent explicit
        // and to give the submenu_open_position helper test a stable
        // input.
        const PROJECT_MENU_WIDTH_PX: f32 = 220.0;
        const WORKTREE_MENU_WIDTH_PX: f32 = 240.0;
        // Worktree menu has an extra "Open session" row before the
        // "New session ▸" row; project menu jumps straight to it.
        let project_row_top = px(NEW_SESSION_ROW_OFFSET_PROJECT);
        let worktree_row_top = px(NEW_SESSION_ROW_OFFSET_WORKTREE);
        match self.menu.as_ref() {
            Some(OpenMenu::Project { project_idx, position }) => {
                let project_pos = *position;
                if let Some(project) = self.projects.projects.get(*project_idx).cloned() {
                    let project_path = project.path.clone();
                    let project_title = codescope_core::TabTitle::project(project.name.clone());
                    let overlay = if project.is_remote_shell() {
                        self.render_remote_project_menu(*project_idx, project_pos, &project, &theme, cx)
                            .into_any_element()
                    } else {
                        self.render_project_menu(*project_idx, project_pos, &project, &theme, cx)
                            .into_any_element()
                    };
                    root = root.child(overlay);
                    if let Some(sub) = self.open_submenu.as_ref()
                        && sub.kind == SubmenuKind::MoveToGroup
                    {
                        let row_top = if project.is_remote_shell() {
                            MOVE_TO_GROUP_ROW_OFFSET_REMOTE
                        } else {
                            MOVE_TO_GROUP_ROW_OFFSET
                        };
                        let submenu_pos = submenu_open_position(
                            project_pos,
                            px(PROJECT_MENU_WIDTH_PX),
                            px(row_top),
                        );
                        let body = self.render_move_to_group_submenu(&project, cx);
                        root = root.child(
                            deferred(
                                anchored()
                                    .position(submenu_pos)
                                    .anchor(Corner::TopLeft)
                                    .snap_to_window_with_margin(px(8.0))
                                    .child(body),
                            )
                            .into_any_element(),
                        );
                    }
                    if let Some(sub) = self.open_submenu.as_ref()
                        && sub.kind == SubmenuKind::NewSession
                    {
                        let submenu_pos = submenu_open_position(
                            project_pos,
                            px(PROJECT_MENU_WIDTH_PX),
                            project_row_top,
                        );
                        let body = self.render_new_session_submenu(
                            &project_path,
                            project_title,
                            cx,
                        );
                        root = root.child(
                            deferred(
                                anchored()
                                    .position(submenu_pos)
                                    .anchor(Corner::TopLeft)
                                    .snap_to_window_with_margin(px(8.0))
                                    .child(body),
                            )
                            .into_any_element(),
                        );
                    }
                }
            }
            Some(OpenMenu::Worktree { project_idx, worktree_id, position }) => {
                let wt_pos = *position;
                if let Some(project) = self.projects.projects.get(*project_idx).cloned()
                    && let Some(wt) =
                        project.worktrees.iter().find(|w| &w.id == worktree_id).cloned()
                {
                    let branch_label = wt.branch.clone().unwrap_or_else(|| {
                        std::path::Path::new(&wt.path)
                            .file_name()
                            .and_then(|s| s.to_str())
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| wt.path.clone())
                    });
                    let session_title =
                        codescope_core::TabTitle::worktree(project.name.clone(), branch_label);
                    let wt_path = wt.path.clone();
                    let overlay = self
                        .render_worktree_menu(
                            *project_idx,
                            worktree_id.clone(),
                            wt_pos,
                            &project,
                            &wt,
                            &theme,
                            cx,
                        )
                        .into_any_element();
                    root = root.child(overlay);
                    if let Some(sub) = self.open_submenu.as_ref()
                        && sub.kind == SubmenuKind::NewSession
                    {
                        let submenu_pos = submenu_open_position(
                            wt_pos,
                            px(WORKTREE_MENU_WIDTH_PX),
                            worktree_row_top,
                        );
                        let body = self.render_new_session_submenu(
                            &wt_path,
                            session_title,
                            cx,
                        );
                        root = root.child(
                            deferred(
                                anchored()
                                    .position(submenu_pos)
                                    .anchor(Corner::TopLeft)
                                    .snap_to_window_with_margin(px(8.0))
                                    .child(body),
                            )
                            .into_any_element(),
                        );
                    }
                }
            }
            Some(OpenMenu::History { session_id, label, position }) => {
                let overlay = self
                    .render_history_menu(
                        session_id.clone(),
                        label.clone(),
                        *position,
                        &theme,
                        cx,
                    )
                    .into_any_element();
                root = root.child(overlay);
            }
            Some(OpenMenu::ProjectGroup { group_id, position }) => {
                if let Some(group) =
                    self.projects.project_groups.iter().find(|g| &g.id == group_id).cloned()
                {
                    let overlay = self
                        .render_project_group_menu(&group, *position, &theme, cx)
                        .into_any_element();
                    root = root.child(overlay);
                }
            }
            None => {}
        }
        if let Some(overlay) = self.render_new_worktree_dialog(window, &theme, cx) {
            root = root.child(overlay);
        }
        if let Some(overlay) = self.render_new_project_dialog(window, &theme, cx) {
            root = root.child(overlay);
        }
        root
    }
}

impl Sidebar {
    /// Render the worktree menu's "New {DisplayName} session" rows —
    /// one per agent in `agent_registry`. Default agent first
    /// (matches C# `BuildAgentChoices`'s "Default" entry pinned to the
    /// top), then the rest in registration order. The default row gets
    /// a subtle accent dot to mirror the C# `Tag = "primary"` styling.
    ///
    /// Each row emits the same `OpenSession` event the legacy single
    /// "New Claude session" row emitted, but with the agent's argv
    /// (joined by spaces) as `auto_type` and a per-agent suffix on the
    /// tab title (` · claude`, ` · codex`, …) so multiple agents on
    /// the same worktree stay distinguishable in the tab strip.
    ///
    /// `id_prefix` is used to derive stable gpui ids per row
    /// (`"{id_prefix}-{agent_id}"`); pick a prefix that's unique
    /// inside its parent menu so multiple invocations on the same
    /// frame don't collide.
    /// Build the "New session ▸" parent row that opens the agent
    /// picker submenu. Mirrors the WPF `MenuItem { Header = "New
    /// session", ... }` with the inline `BuildAgentChoices` submenu —
    /// gpui has no native submenu primitive so we model it as a sibling
    /// anchored overlay that opens on hover/click of this row. The
    /// chevron (`▸`) on the right gives users the visual cue that
    /// there's a sub-list.
    ///
    /// Clicking the parent row directly fires the *default* agent —
    /// matches WPF's "click the header = trigger the default" muscle
    /// memory for an opened-via-keyboard menu and the C# code's
    /// `Tag = "primary"` `Default` entry inside `BuildAgentChoices`.
    ///
    /// `parent_menu_position` is where the *parent* menu was anchored
    /// (window coords). The submenu position is computed from this
    /// plus the parent menu's width + the row offset so the submenu
    /// sits to the right of the parent row.
    fn build_new_session_parent_row(
        &self,
        worktree_path: &str,
        title_prefix: &codescope_core::TabTitle,
        id_prefix: &'static str,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = self.theme.clone();
        let ink = theme::ink(&theme);
        let ink_dim = theme::ink_dim(&theme);
        let ink_ghost = theme::ink_ghost(&theme);
        let frost = theme::frost_10(&theme);

        // Default agent — the row's primary click target (and the row
        // the submenu's "Default" entry highlights). Uses the shared
        // core helper so the parent-row click matches the submenu's
        // "Default" entry, `Sidebar::default_agent_launch`, and
        // `default_agent_launch_for` byte-for-byte. Pairs the
        // resolved `(agent_id, auto_type)` so the
        // `SidebarEvent::OpenSession` emission below can persist the
        // id on the session row — without it `reopen_session` would
        // see `agent_id: None` and fall back to a plain shell.
        let (default_id, default_cmd): (Option<String>, Option<String>) = match self
            .agent_registry
            .get_default()
        {
            Some(profile) => (
                Some(profile.id.clone()),
                codescope_core::build_new_session_auto_type(profile),
            ),
            None => (None, None),
        };

        let path = PathBuf::from(worktree_path);
        let title = title_prefix.clone();
        let row_id = SharedString::from(format!("{id_prefix}-new-session"));

        let frost_hover = frost;
        div()
            .id(row_id)
            .h(px(28.0))
            .px_3()
            .flex()
            .flex_row()
            .items_center()
            .text_size(px(12.5))
            .text_color(ink_dim)
            .cursor_pointer()
            .hover(move |s| s.bg(frost_hover).text_color(ink))
            .on_hover(cx.listener(|this, hovering, _window, cx| {
                this.set_submenu_parent_hover(
                    SubmenuKind::NewSession,
                    *hovering,
                    cx,
                );
                if *hovering && this.open_submenu.is_none() {
                    // Open the submenu on hover-enter, mirroring WPF's
                    // hover-to-expand behaviour. The render path
                    // computes the anchor position from the parent
                    // menu's geometry on the next frame.
                    this.open_submenu(SubmenuKind::NewSession, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    // Click on the parent row fires the default agent
                    // directly — matches WPF's `Tag = "primary"`
                    // "Default" inside the submenu being the default
                    // header action.
                    if let Some(cmd) = default_cmd.clone() {
                        cx.emit(SidebarEvent::OpenSession {
                            working_directory: path.clone(),
                            title: title.clone(),
                            auto_type: Some(cmd.into()),
                            agent_id: default_id.clone().map(SharedString::from),
                            force_new: true,
                            force_shell: false,
                        });
                        this.close_menu(cx);
                    } else {
                        // No default agent → fall back to a plain
                        // shell. Same behaviour as the WPF "Default"
                        // entry when no project-/global-default is set.
                        cx.emit(SidebarEvent::OpenSession {
                            working_directory: path.clone(),
                            title: title.clone(),
                            auto_type: None,
                            agent_id: None,
                            force_new: true,
                            force_shell: false,
                        });
                        this.close_menu(cx);
                    }
                }),
            )
            .child(div().flex_grow().child("New session"))
            // Submenu chevron — dimmed to `text_faint` per the design
            // spec; the parent row's hover state lifts the ink colour
            // separately so the chevron stays subtle.
            .child(
                div()
                    .ml(px(8.0))
                    .text_size(px(12.0))
                    .text_color(ink_ghost)
                    .child("▸"),
            )
            .into_any_element()
    }

    /// Build the "New session ▸" submenu body. Default agent first
    /// (highlighted with an accent dot), a divider, then the rest in
    /// registry order. Mirrors C# `BuildAgentChoices`.
    fn render_new_session_submenu(
        &self,
        worktree_path: &str,
        title_prefix: codescope_core::TabTitle,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = self.theme.clone();
        let elevated = theme::elevated(&theme);
        let divider = theme::divider(&theme);
        let ink = theme::ink(&theme);
        let ink_dim = theme::ink_dim(&theme);
        let frost = theme::frost_10(&theme);
        let accent = theme::accent(&theme);

        let default_id = self.agent_registry.get_default().map(|a| a.id.clone());
        let mut profiles: Vec<&AgentProfile> = Vec::new();
        if let Some(def_id) = default_id.as_deref()
            && let Some(def) = self.agent_registry.get_by_id(def_id)
        {
            profiles.push(def);
        }
        for a in self.agent_registry.get_all() {
            if Some(a.id.as_str()) == default_id.as_deref() {
                continue;
            }
            profiles.push(a);
        }

        let mut body = div()
            .id("submenu-new-session")
            .flex()
            .flex_col()
            .py_1()
            .min_w(px(200.0))
            .bg(elevated)
            .border_1()
            .border_color(divider)
            .rounded_md()
            .shadow_lg()
            .font(theme::font_sans())
            // Track cursor enter/leave on the submenu itself so the
            // dismiss heuristic stays right — leaving the parent row
            // while still inside the submenu keeps the submenu open.
            .on_hover(cx.listener(|this, hovering, _window, cx| {
                this.set_submenu_self_hover(*hovering, cx);
            }))
            // Stop click bubbling into the parent menu's `on_mouse_down_out`
            // (which would close the whole menu). Each row's `on_mouse_down`
            // already does its own `stop_propagation`; this catches drags
            // inside the gap between rows.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            );

        let mut first = true;
        for profile in profiles {
            let is_default = Some(profile.id.as_str()) == default_id.as_deref();
            let label = SharedString::from(format!("New {} session", profile.display_name));
            let row_id = SharedString::from(format!("submenu-new-{}", profile.id));
            let path = PathBuf::from(worktree_path);
            let title = title_prefix.clone().with_suffix(profile.id.clone());
            // Shared helper keeps the new-session command shape in
            // sync with the double-click handler and Ctrl+Shift+T.
            // Preserves the `Option` semantics: a profile with an
            // empty `command` flows through as `auto_type: None` so
            // the session manager falls back to a plain shell prompt
            // (matching the parent-row's no-default-agent path) —
            // emitting `Some("")` would auto-type a `-Command "& {  }"`
            // scriptblock on Windows pwsh, which is *not* "no command".
            let cmd = codescope_core::build_new_session_auto_type(profile);
            let agent_id_str: SharedString = profile.id.clone().into();
            let frost_hover = frost;
            let base_color = if is_default { ink } else { ink_dim };
            let hover_color = ink;

            let mut row = div()
                .id(row_id)
                .h(px(28.0))
                .px_3()
                .flex()
                .flex_row()
                .items_center()
                .text_size(px(12.5))
                .text_color(base_color)
                .cursor_pointer()
                .hover(move |s| s.bg(frost_hover).text_color(hover_color))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        cx.emit(SidebarEvent::OpenSession {
                            working_directory: path.clone(),
                            title: title.clone(),
                            auto_type: cmd.clone().map(SharedString::from),
                            agent_id: Some(agent_id_str.clone()),
                            force_new: true,
                            force_shell: false,
                        });
                        this.close_menu(cx);
                    }),
                )
                .child(div().flex_grow().child(label));
            if is_default {
                row = row.child(
                    div()
                        .ml(px(6.0))
                        .w(px(6.0))
                        .h(px(6.0))
                        .rounded_full()
                        .bg(accent),
                );
            }

            // Divider after the default agent — same pattern as the
            // WPF submenu's `Separator` between Default and the
            // per-agent rows.
            if first && is_default && self.agent_registry.get_all().len() > 1 {
                body = body.child(row).child(div().h_px().bg(divider).my_1());
            } else {
                body = body.child(row);
            }
            first = false;
        }

        // Plain-shell fallback row. Agents above are the primary
        // actions; this row is for "I just want a terminal here, no
        // agent." Separated by a divider so the visual grouping
        // matches: default → other agents → shell.
        //
        // Pre-cutover the only way to reach a plain shell from this
        // menu was clicking the parent row with no default agent
        // configured (`build_new_session_parent_row`'s `None` branch
        // emits `auto_type: None`). Users with a default agent had
        // no surfaced path. Explicit row removes the trap.
        let shell_path = PathBuf::from(worktree_path);
        let shell_title = title_prefix.with_suffix("shell");
        let frost_hover = frost;
        let shell_row = div()
            .id(SharedString::from("submenu-new-shell"))
            .h(px(28.0))
            .px_3()
            .flex()
            .flex_row()
            .items_center()
            .text_size(px(12.5))
            .text_color(ink_dim)
            .cursor_pointer()
            .hover(move |s| s.bg(frost_hover).text_color(ink))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    cx.emit(SidebarEvent::OpenSession {
                        working_directory: shell_path.clone(),
                        title: shell_title.clone(),
                        auto_type: None,
                        agent_id: None,
                        force_new: true,
                        // Explicit shell intent — bypass AppShell's
                        // `(None, None) → default_agent_launch_for`
                        // fallback so a user with a default agent
                        // configured still gets a bare terminal.
                        force_shell: true,
                    });
                    this.close_menu(cx);
                }),
            )
            .child(div().flex_grow().child("Shell"));
        body = body.child(div().h_px().bg(divider).my_1()).child(shell_row);

        body.into_any_element()
    }

    /// The filter text box that lives between the "PROJECTS" header
    /// and the project tree. Single-line, in-place editing — click to
    /// focus, then characters / backspace / escape edit the value.
    /// Esc clears the filter (mirrors the C# behaviour of the
    /// `FilterText` clear button). Empty filter renders dim
    /// placeholder text.
    fn render_filter_input(
        &self,
        theme: &Arc<Theme>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let elevated = theme::elevated(theme);
        let divider = theme::divider(theme);
        let ink = theme::ink(theme);
        let ink_ghost = theme::ink_ghost(theme);
        let focused = self.filter_focus.is_focused(window);
        let border_color = if focused { theme::accent(theme) } else { divider };

        let (value_text, text_color): (SharedString, _) = if self.filter.is_empty() {
            ("Filter…".into(), ink_ghost)
        } else {
            (SharedString::from(self.filter.clone()), ink)
        };

        let filter_focus = self.filter_focus.clone();
        div()
            .id("sidebar-filter")
            .mx_2()
            .my_1()
            .h(px(24.0))
            .px(px(8.0))
            .flex()
            .flex_row()
            .items_center()
            .rounded(px(4.0))
            .bg(elevated)
            .border_1()
            .border_color(border_color)
            .text_size(px(11.5))
            .text_color(text_color)
            .cursor_pointer()
            .track_focus(&self.filter_focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |_, _, window, cx| {
                    filter_focus.focus(window);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_key_down(cx.listener(handle_filter_key_down))
            .child(value_text)
    }

    /// Build the floating project context menu. Anchored to the
    /// click position and `deferred` so it paints over the rest of
    /// the chrome instead of being clipped by the sidebar's bounds.
    /// Click outside (anywhere in the window) dismisses via
    /// `on_mouse_down_out`.
    /// Context menu for a remote-shell project (#323). Deliberately a
    /// separate, much shorter menu than [`Self::render_project_menu`]:
    /// every git / worktree / path row would be a no-op here, so we
    /// only offer Open session, New session, Copy command, Rename and
    /// Remove. Same chrome as the regular project menu.
    fn render_remote_project_menu(
        &self,
        idx: usize,
        position: Point<Pixels>,
        project: &Project,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let header_label: SharedString = project.name.clone().into();
        let elevated = theme::elevated(theme);
        let divider = theme::divider(theme);
        let ink = theme::ink(theme);
        let ink_dim = theme::ink_dim(theme);
        let ink_ghost = theme::ink_ghost(theme);
        let frost = theme::frost_10(theme);
        let danger = theme::danger();
        // Built before `item` borrows `cx` (#374).
        let move_to_group_row = self.build_move_to_group_parent_row(cx);

        let item = |id: &'static str,
                    label: &'static str,
                    danger_row: bool,
                    on_click: MenuItemAction|
         -> gpui::Stateful<gpui::Div> {
            let base_color = if danger_row { danger } else { ink_dim };
            let hover_color = if danger_row { danger } else { ink };
            let frost_hover = frost;
            div()
                .id(id)
                .h(px(28.0))
                .px_3()
                .flex()
                .flex_row()
                .items_center()
                .text_size(px(12.5))
                .text_color(base_color)
                .cursor_pointer()
                .hover(move |s| s.bg(frost_hover).text_color(hover_color))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        on_click(this, window, cx);
                    }),
                )
                .child(label)
        };

        let project_id_open = project.id.clone();
        let project_id_new = project.id.clone();
        let command_for_copy = self.agent_registry.assemble_remote_command(project);
        let project_id_rename = project.id.clone();
        let current_name = project.name.clone();
        // Edit pre-fills with the stored *base* command (`ssh dev`),
        // not the assembled one with the agent wrapper — the wrapper
        // is derived and would get double-applied if saved back.
        let project_id_edit = project.id.clone();
        let current_command = project
            .remote_shell_command()
            .unwrap_or_default()
            .to_string();

        let menu_body = div()
            .flex()
            .flex_col()
            .py_1()
            .min_w(px(220.0))
            .bg(elevated)
            .border_1()
            .border_color(divider)
            .rounded_md()
            .shadow_lg()
            .font(theme::font_sans())
            .child(
                div()
                    .px_3()
                    .py_2()
                    .text_size(px(10.0))
                    .text_color(ink_ghost)
                    .child(
                        div()
                            .text_color(ink)
                            .font(theme::font_mono())
                            .text_size(px(11.0))
                            .truncate()
                            .child(header_label),
                    )
                    .child(div().child("remote shell")),
            )
            .child(div().h_px().bg(divider).my_1())
            .child(item(
                "remote-menu-open",
                "Open session",
                false,
                Box::new(move |this, _window, cx| {
                    cx.emit(SidebarEvent::OpenRemoteShell {
                        project_id: project_id_open.clone(),
                        force_new: false,
                    });
                    this.close_menu(cx);
                }),
            ))
            .child(item(
                "remote-menu-new",
                "New session",
                false,
                Box::new(move |this, _window, cx| {
                    cx.emit(SidebarEvent::OpenRemoteShell {
                        project_id: project_id_new.clone(),
                        force_new: true,
                    });
                    this.close_menu(cx);
                }),
            ))
            .child(move_to_group_row)
            .child(div().h_px().bg(divider).my_1())
            .child(item(
                "remote-menu-copy-command",
                "Copy command",
                false,
                Box::new(move |this, _window, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(command_for_copy.clone()));
                    this.close_menu(cx);
                }),
            ))
            // "Edit command…" — change the stored base command without
            // remove + re-add (#327). Reuses the rename dialog as the
            // single-input editor; running tabs keep their old
            // command, the next opened session uses the new one.
            .child(item(
                "remote-menu-edit-command",
                "Edit command…",
                false,
                Box::new(move |this, _window, cx| {
                    cx.emit(SidebarEvent::OpenRenameDialog {
                        target: RenameRequest::RemoteCommand {
                            project_id: project_id_edit.clone(),
                        },
                        current_name: current_command.clone(),
                    });
                    this.close_menu(cx);
                }),
            ))
            .child(div().h_px().bg(divider).my_1())
            .child(item(
                "remote-menu-rename",
                "Rename project…",
                false,
                Box::new(move |this, _window, cx| {
                    cx.emit(SidebarEvent::OpenRenameDialog {
                        target: RenameRequest::Project {
                            project_id: project_id_rename.clone(),
                        },
                        current_name: current_name.clone(),
                    });
                    this.close_menu(cx);
                }),
            ))
            .child(item(
                "remote-menu-remove",
                "Remove project",
                true,
                Box::new(move |this, _window, cx| this.request_remove_project(idx, cx)),
            ))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_menu(cx)));

        deferred(
            anchored()
                .position(point(position.x, position.y))
                .anchor(Corner::TopLeft)
                .snap_to_window_with_margin(px(8.0))
                .child(menu_body),
        )
    }

    fn render_project_menu(
        &self,
        idx: usize,
        position: Point<Pixels>,
        project: &Project,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let header_label: SharedString = project.name.clone().into();
        let elevated = theme::elevated(theme);
        let divider = theme::divider(theme);
        let ink = theme::ink(theme);
        let ink_dim = theme::ink_dim(theme);
        let ink_ghost = theme::ink_ghost(theme);
        let frost = theme::frost_10(theme);
        let danger = theme::danger();
        let is_repo = !self.non_repo_paths.contains_key(&project.path);

        // Precompute the "New session ▸" parent row before the menu
        // chain — the `item` closure below holds an immutable borrow
        // on `cx` (via `cx.listener`), so we can't call a method that
        // mutably borrows `cx` mid-chain.
        let new_session_parent_row = self.build_new_session_parent_row(
            &project.path,
            &codescope_core::TabTitle::project(project.name.clone()),
            "proj-menu-new-session",
            cx,
        );
        let move_to_group_row = self.build_move_to_group_parent_row(cx);

        let item = |id: &'static str,
                    label: &'static str,
                    danger_row: bool,
                    on_click: MenuItemAction|
         -> gpui::Stateful<gpui::Div> {
            let base_color = if danger_row { danger } else { ink_dim };
            let hover_color = if danger_row { danger } else { ink };
            let frost_hover = frost;
            div()
                .id(id)
                .h(px(28.0))
                .px_3()
                .flex()
                .flex_row()
                .items_center()
                // Context-menu items: `FontSize="12.5"` (Fig.Font.Sans)
                // per `ContextMenuStyles.xaml` default MenuItem style.
                .text_size(px(12.5))
                .text_color(base_color)
                .cursor_pointer()
                .hover(move |s| s.bg(frost_hover).text_color(hover_color))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        on_click(this, window, cx);
                    }),
                )
                .child(label)
        };

        let menu_body = div()
            .flex()
            .flex_col()
            .py_1()
            .min_w(px(220.0))
            .bg(elevated)
            .border_1()
            .border_color(divider)
            .rounded_md()
            .shadow_lg()
            // Default MenuItem `FontFamily="Fig.Font.Sans"` from
            // `ContextMenuStyles.xaml`. Per-row overrides (mono title
            // in the header) re-apply `font_mono` themselves.
            .font(theme::font_sans())
            // Header — non-interactive, mirrors the C# `BuildContextHeader`
            // (`ContextMenuFactory.cs`): mono title at 11 px on the
            // first line, sans subtitle at 10 px on the second.
            .child(
                div()
                    .px_3()
                    .py_2()
                    .text_size(px(10.0))
                    .text_color(ink_ghost)
                    .child(
                        div()
                            .text_color(ink)
                            .font(theme::font_mono())
                            .text_size(px(11.0))
                            .truncate()
                            .child(header_label),
                    )
                    .child(div().child("project")),
            )
            .child(div().h_px().bg(divider).my_1())
            // "New session ▸" parent row — opens the agent picker
            // submenu. Mirrors the WPF `BuildAgentChoices` flow at the
            // project scope. Clicking the parent fires the default
            // agent on the project's primary worktree path.
            .child(new_session_parent_row)
            // "Move to group ▸" (#374) — directly under "New session ▸"
            // so the submenu anchor is one row lower
            // (`MOVE_TO_GROUP_ROW_OFFSET`).
            .child(move_to_group_row)
            // Worktree + Git rows only make sense on a repository; a
            // plain-folder project (#338) goes straight to Reveal.
            .when(is_repo, |menu| {
                menu.child(div().h_px().bg(divider).my_1())
                    .child(item(
                        "menu-new-worktree",
                        "New worktree from branch…",
                        false,
                        Box::new(move |this, window, cx| {
                            this.open_new_worktree_dialog(idx, window, cx);
                        }),
                    ))
                    // ── Git ─────────────────────────────────────
                    // Fetch + Open remote. Mirrors C# BuildProjectMenu
                    // Git section. "Set default agent" submenu lands
                    // when we have a submenu primitive.
                    .child(div().h_px().bg(divider).my_1())
                    .child(item(
                        "menu-fetch-all",
                        "Fetch all (prune)",
                        false,
                        Box::new(move |this, _window, cx| this.fetch_all_for_project(idx, cx)),
                    ))
                    .child(item(
                        "menu-open-remote",
                        "Open remote in browser",
                        false,
                        Box::new(move |this, _window, cx| {
                            this.open_project_remote_in_browser(idx, cx);
                        }),
                    ))
            })
            // ── Reveal ──────────────────────────────────────────
            .child(div().h_px().bg(divider).my_1())
            .child(item(
                "menu-reveal",
                reveal_in_file_browser_label(),
                false,
                Box::new(move |this, _window, cx| this.reveal_in_explorer(idx, cx)),
            ))
            // "Open in Windows Terminal" is genuinely Windows-only —
            // `wt.exe` doesn't exist on macOS / Linux. Hide the row
            // entirely on other platforms instead of shipping a
            // misleading no-op. `.children(Option<_>)` yields 0 or 1
            // child without splitting the chain.
            .children(cfg!(target_os = "windows").then(|| {
                item(
                    "menu-wt",
                    "Open in Windows Terminal",
                    false,
                    Box::new(move |this, _window, cx| this.open_in_windows_terminal(idx, cx)),
                )
            }))
            .child(item(
                "menu-copy-path",
                "Copy path",
                false,
                Box::new(move |this, _window, cx| this.copy_path(idx, cx)),
            ))
            .child(div().h_px().bg(divider).my_1())
            // "Settings…" — opens the in-app Settings dialog. The
            // status-bar gear left-clicks straight to the same dialog
            // (no menu), so this row is the discoverable, labelled
            // entry point that lives alongside the rest of the
            // project-scoped actions. Edits global `settings.json`,
            // not per-project state — the row is identical on every
            // project.
            .child(item(
                "menu-open-settings",
                "Settings…",
                false,
                Box::new(move |this, _window, cx| {
                    cx.emit(SidebarEvent::OpenSettings);
                    this.close_menu(cx);
                }),
            ))
            .child(div().h_px().bg(divider).my_1())
            // "Rename project…" — fires a `SidebarEvent::OpenRenameDialog`
            // so AppShell opens the modal. Mirrors C#
            // `SidebarViewModel.RenameProjectCommand` (currently
            // unbound on the C# side at the project scope but the
            // store API exists; the Rust port wires the row).
            .child({
                let project_id = project.id.clone();
                let current_name = project.name.clone();
                item(
                    "menu-rename-project",
                    "Rename project…",
                    false,
                    Box::new(move |this, _window, cx| {
                        cx.emit(SidebarEvent::OpenRenameDialog {
                            target: RenameRequest::Project {
                                project_id: project_id.clone(),
                            },
                            current_name: current_name.clone(),
                        });
                        this.close_menu(cx);
                    }),
                )
            })
            // What a project may reach is taken back there, so one without git needs it then too.
            .when(is_repo || !project.may_reach.is_empty(), |menu| {
                let project_id = project.id.clone();
                menu.child(item(
                    "menu-project-settings",
                    "Project settings…",
                    false,
                    Box::new(move |this, _window, cx| {
                        cx.emit(SidebarEvent::OpenProjectSettings {
                            project_id: project_id.clone(),
                        });
                        this.close_menu(cx);
                    }),
                ))
            })
            .child(item(
                "menu-remove",
                "Remove project",
                true,
                Box::new(move |this, _window, cx| this.request_remove_project(idx, cx)),
            ))
            // Click on the menu itself shouldn't bubble out and trigger
            // the dismiss handler we install below.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_menu(cx)));

        // `deferred` paints the menu after the rest of the frame so it
        // overlays the tab strip / terminal area instead of being
        // clipped to the 240 px sidebar column. `anchored` snaps it
        // to a window edge if the click happens close to one.
        deferred(
            anchored()
                .position(point(position.x, position.y))
                .anchor(Corner::TopLeft)
                .snap_to_window_with_margin(px(8.0))
                .child(menu_body),
        )
    }

    /// Worktree row context menu — mirrors the C# `BuildWorktreeMenu`
    /// in scope minus the git/PR rows that depend on subsystems we
    /// haven't ported yet (rebase, pull, PR detection, dirty-state
    /// dot). Today: Open session (default), Reveal, Open in WT,
    /// Copy path, Remove worktree…
    #[allow(clippy::too_many_arguments)]
    fn render_worktree_menu(
        &self,
        project_idx: usize,
        worktree_id: String,
        position: Point<Pixels>,
        project: &Project,
        worktree: &codescope_core::projects::Worktree,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // Header: branch (or folder leaf when branch is unknown)
        // dimmed, project name as the qualifier on the second line —
        // mirrors the C# header pattern (label + scope tag).
        let branch_label: SharedString = worktree
            .branch
            .clone()
            .unwrap_or_else(|| {
                std::path::Path::new(&worktree.path)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| worktree.path.clone())
            })
            .into();
        let project_label: SharedString = project.name.clone().into();
        // Snapshot the open-session payload so the menu row's listener
        // can `move` the values without keeping a borrow on `project`.
        let open_session_path = PathBuf::from(&worktree.path);
        let open_session_title =
            codescope_core::TabTitle::worktree(project.name.clone(), branch_label.to_string());
        let is_primary = worktree.is_primary;
        let is_repo = !self.non_repo_paths.contains_key(&worktree.path);

        // Precompute the "New session ▸" parent row up-front so we
        // don't try to re-borrow `cx` mutably inside the menu_body
        // chain (the `item` closure below captures `cx.listener`,
        // which holds an immutable borrow). The chevron-bearing
        // parent row opens a nested submenu on hover/click — gpui
        // has no native submenu primitive, so we model that as a
        // sibling anchored overlay tracked via `Sidebar::open_submenu`
        // and rendered in the main render path.
        let new_session_parent_row = self.build_new_session_parent_row(
            &worktree.path,
            &open_session_title,
            "wt-menu-new-session",
            cx,
        );

        let elevated = theme::elevated(theme);
        let divider = theme::divider(theme);
        let ink = theme::ink(theme);
        let ink_dim = theme::ink_dim(theme);
        let ink_ghost = theme::ink_ghost(theme);
        let frost = theme::frost_10(theme);
        let danger = theme::danger();

        let item = |id: &'static str,
                    label: &'static str,
                    danger_row: bool,
                    on_click: MenuItemAction|
         -> gpui::Stateful<gpui::Div> {
            let base_color = if danger_row { danger } else { ink_dim };
            let hover_color = if danger_row { danger } else { ink };
            let frost_hover = frost;
            div()
                .id(id)
                .h(px(28.0))
                .px_3()
                .flex()
                .flex_row()
                .items_center()
                // Context-menu items: `FontSize="12.5"` (Fig.Font.Sans)
                // per `ContextMenuStyles.xaml` default MenuItem style.
                .text_size(px(12.5))
                .text_color(base_color)
                .cursor_pointer()
                .hover(move |s| s.bg(frost_hover).text_color(hover_color))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        on_click(this, window, cx);
                    }),
                )
                .child(label)
        };

        let menu_body = div()
            .flex()
            .flex_col()
            .py_1()
            .min_w(px(240.0))
            .bg(elevated)
            .border_1()
            .border_color(divider)
            .rounded_md()
            .shadow_lg()
            // Same default MenuItem sans family as the project menu.
            .font(theme::font_sans())
            .child(
                // Same `BuildContextHeader` layout as the project menu:
                // mono title @ 11 px (branch / leaf), 10 px subtitle.
                div()
                    .px_3()
                    .py_2()
                    .text_size(px(10.0))
                    .text_color(ink_ghost)
                    .child(
                        div()
                            .text_color(ink)
                            .font(theme::font_mono())
                            .text_size(px(11.0))
                            .truncate()
                            .child(branch_label),
                    )
                    .child(div().truncate().child(project_label)),
            )
            .child(div().h_px().bg(divider).my_1())
            // "New session ▸" parent row — opens the agent picker
            // submenu on hover/click. Mirrors the WPF `MenuItem` with
            // an inline `BuildAgentChoices` submenu; gpui has no
            // native submenu so we render the nested overlay as a
            // sibling of this menu via `Sidebar::open_submenu` state.
            //
            // Placed *above* "Open session" to match the C#
            // `BuildWorktreeMenu` order — the spawn / pick-agent flow
            // is the more common action, so it lands first.
            //
            // Title derives from `open_session_title`
            // (`{project} · {branch}`) plus a per-agent suffix so
            // multiple worktrees stay distinguishable in the tab strip
            // when the user has agents running in several of them.
            .child(new_session_parent_row)
            .child({
                let path_for_open = open_session_path.clone();
                let title_for_open = open_session_title.clone();
                item(
                    "wt-menu-open",
                    "Open session",
                    false,
                    Box::new(move |this, _window, cx| {
                        // The worktree menu's "Open session" row is a
                        // synonym for clicking the row itself —
                        // focus-or-open rather than always-spawn —
                        // so a user already running a session for
                        // this worktree gets routed to it instead of
                        // accidentally piling up duplicates. When
                        // the host falls through to a fresh spawn
                        // (no open tab, no closed-history hit) it
                        // resolves the default agent itself, so we
                        // can leave `auto_type` / `agent_id` empty
                        // here — same shape as a plain worktree row
                        // click before the double-click branch
                        // resolves the registry.
                        cx.emit(SidebarEvent::OpenSession {
                            working_directory: path_for_open.clone(),
                            title: title_for_open.clone(),
                            auto_type: None,
                            agent_id: None,
                            force_new: false,
                            force_shell: false,
                        });
                        this.close_menu(cx);
                    }),
                )
            })
            // ── Git ─────────────────────────────────────────────
            // View changes / Pull / Copy branch / Open remote in
            // browser. The dirty-state aware Rebase + Discard rows
            // from the C# build land when the worktree polling infra
            // does; these are stateless enough to ship now.
            // Every row in this section is hidden for a plain-folder
            // project (#338) — the branch-gated ones fall out on
            // their own (no branch), these two need the explicit
            // `is_repo` gate.
            .when(is_repo, |menu| {
                menu.child(div().h_px().bg(divider).my_1())
                    .child({
                        let path_for_diff = PathBuf::from(&worktree.path);
                        item(
                            "wt-menu-view-changes",
                            "View changes",
                            false,
                            Box::new(move |this, _window, cx| {
                                cx.emit(SidebarEvent::OpenDiff {
                                    worktree_path: path_for_diff.clone(),
                                });
                                this.close_menu(cx);
                            }),
                        )
                    })
                    .child({
                        let id_for_pull = worktree_id.clone();
                        item(
                            "wt-menu-pull",
                            "Pull (fast-forward)",
                            false,
                            Box::new(move |this, _window, cx| {
                                this.pull_worktree(project_idx, &id_for_pull, cx);
                            }),
                        )
                    })
            })
            // "Rebase onto origin/<default>" — mirrors the C#
            // `RebaseOntoDefaultCommand` row. Visible only when the
            // worktree is currently checked out on a named branch
            // that isn't the project default: detached HEAD
            // (`branch is None`) would fail the rebase outright,
            // and rebasing `main` onto `origin/main` is just a
            // fancy pull. The C# build also confirms via a prompt
            // before rebasing — we ship the simpler immediate form
            // here, so no trailing ellipsis on the label (which
            // elsewhere implies a follow-up dialog). Plumbing a
            // `Window` into the handler so we can prompt is a
            // separate follow-up.
            //
            // Built inline rather than through the `item` helper
            // because the label is dynamic (the default branch can
            // shift via `projects.json` edits) and the helper
            // takes a `&'static str` to avoid per-render
            // allocations on the more common rows.
            .children({
                let show_rebase = worktree
                    .branch
                    .as_ref()
                    .is_some_and(|b| b != &project.default_branch);
                show_rebase.then(|| {
                    let id_for_rebase = worktree_id.clone();
                    let label: SharedString = format!(
                        "Rebase onto origin/{}",
                        project.default_branch
                    )
                    .into();
                    let frost_hover = frost;
                    div()
                        .id("wt-menu-rebase-default")
                        .h(px(28.0))
                        .px_3()
                        .flex()
                        .flex_row()
                        .items_center()
                        // Same 12.5 px parity as the `item` helper above.
                        .text_size(px(12.5))
                        .text_color(ink_dim)
                        .cursor_pointer()
                        .hover(move |s| s.bg(frost_hover).text_color(ink))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.rebase_worktree_onto_default(
                                    project_idx,
                                    &id_for_rebase,
                                    cx,
                                );
                            }),
                        )
                        .child(label)
                })
            })
            .children(worktree.branch.is_some().then(|| {
                let id_for_copy_branch = worktree_id.clone();
                item(
                    "wt-menu-copy-branch",
                    "Copy branch name",
                    false,
                    Box::new(move |this, _window, cx| {
                        this.copy_worktree_branch(project_idx, &id_for_copy_branch, cx);
                    }),
                )
            }))
            // "Open PR in browser" + "Copy PR URL" — only when the
            // cached `gh pr list` lookup resolved to an open PR for
            // this worktree's *current* branch (live `git_status`
            // first, persisted `branch` fallback — same logic
            // `open_worktree_menu` uses to decide whether to refetch).
            // The fetch is kicked off in `open_worktree_menu` (lazy)
            // and warmed by the 60 s `start_pr_poll` loop; until
            // either lands the rows stay hidden so a half-loaded menu
            // doesn't flash unusable entries. A stale `Resolved` from
            // a prior branch is also hidden until the refetch lands.
            // Mirrors C#'s `wt.HasPullRequest`-gated
            // `OpenPullRequestCommand` + `CopyPullRequestUrlCommand`
            // pair.
            .children({
                let live_branch = self
                    .git_status
                    .get(&worktree.path)
                    .map(|s| s.branch.clone())
                    .or_else(|| worktree.branch.clone());
                let has_pr = live_branch
                    .as_ref()
                    .map(|live| {
                        matches!(
                            self.pr_urls.get(&worktree.path),
                            Some(PrLookup::Resolved { branch, info: Some(_) })
                                if branch == live
                        )
                    })
                    .unwrap_or(false);
                let mut rows: Vec<gpui::AnyElement> = Vec::new();
                if has_pr {
                    let id_for_open_pr = worktree_id.clone();
                    rows.push(
                        item(
                            "wt-menu-open-pr",
                            "Open PR in browser",
                            false,
                            Box::new(move |this, _window, cx| {
                                this.open_worktree_pr_in_browser(
                                    project_idx,
                                    &id_for_open_pr,
                                    cx,
                                );
                            }),
                        )
                        .into_any_element(),
                    );
                    let id_for_copy_pr = worktree_id.clone();
                    rows.push(
                        item(
                            "wt-menu-copy-pr-url",
                            "Copy PR URL",
                            false,
                            Box::new(move |this, _window, cx| {
                                this.copy_worktree_pr_url(project_idx, &id_for_copy_pr, cx);
                            }),
                        )
                        .into_any_element(),
                    );
                }
                rows
            })
            .when(is_repo, |menu| {
                let id_for_remote = worktree_id.clone();
                menu.child(item(
                    "wt-menu-open-remote",
                    "Open remote in browser",
                    false,
                    Box::new(move |this, _window, cx| {
                        this.open_worktree_remote_in_browser(project_idx, &id_for_remote, cx);
                    }),
                ))
            })
            // "Discard changes…" — only surface when the dirty
            // poller has flagged this worktree as having changes;
            // for clean / unknown worktrees the action would be a
            // no-op + scary prompt, so hide the row entirely.
            .children(
                self.dirty_state
                    .get(&worktree.path)
                    .copied()
                    .unwrap_or(false)
                    .then(|| {
                        let id_for_discard = worktree_id.clone();
                        item(
                            "wt-menu-discard",
                            "Discard changes…",
                            true,
                            Box::new(move |this, _window, cx| {
                                this.request_discard_worktree_changes(
                                    project_idx,
                                    &id_for_discard,
                                    cx,
                                );
                            }),
                        )
                    }),
            )
            // ── Reveal ──────────────────────────────────────────
            .child(div().h_px().bg(divider).my_1())
            .child({
                let id_for_reveal = worktree_id.clone();
                item(
                    "wt-menu-reveal",
                    reveal_in_file_browser_label(),
                    false,
                    Box::new(move |this, _window, cx| {
                        this.reveal_worktree_in_explorer(project_idx, &id_for_reveal, cx);
                    }),
                )
            })
            .children(cfg!(target_os = "windows").then(|| {
                let id_for_wt = worktree_id.clone();
                item(
                    "wt-menu-wt",
                    "Open in Windows Terminal",
                    false,
                    Box::new(move |this, _window, cx| {
                        this.open_worktree_in_windows_terminal(project_idx, &id_for_wt, cx);
                    }),
                )
            }))
            .child({
                let id_for_copy = worktree_id.clone();
                item(
                    "wt-menu-copy-path",
                    "Copy path",
                    false,
                    Box::new(move |this, _window, cx| {
                        this.copy_worktree_path(project_idx, &id_for_copy, cx);
                    }),
                )
            })
            // Primary worktrees are tracked by the project row itself —
            // there's nothing to "remove" without removing the project
            // (which has its own destructive flow). Hide the row
            // entirely on the primary so the menu stays a list of
            // things that actually do something.
            .children((!is_primary).then(|| {
                let id_for_remove = worktree_id.clone();
                div().child(div().h_px().bg(divider).my_1()).child(item(
                    "wt-menu-remove",
                    "Remove worktree…",
                    true,
                    Box::new(move |this, _window, cx| {
                        this.request_remove_worktree(project_idx, &id_for_remove, cx);
                    }),
                ))
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_menu(cx)));

        deferred(
            anchored()
                .position(point(position.x, position.y))
                .anchor(Corner::TopLeft)
                .snap_to_window_with_margin(px(8.0))
                .child(menu_body),
        )
    }

    /// Closed-history row context menu — tiny by design (Reopen +
    /// Rename…). Triggered by a right-click on a row inside the
    /// per-worktree history disclosure. Mirrors the C# build's
    /// `SessionTabViewModel` history template right-click affordance,
    /// scoped down to the two actions we support today.
    fn render_history_menu(
        &self,
        session_id: String,
        label: String,
        position: Point<Pixels>,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let elevated = theme::elevated(theme);
        let divider = theme::divider(theme);
        let ink = theme::ink(theme);
        let ink_dim = theme::ink_dim(theme);
        let ink_ghost = theme::ink_ghost(theme);
        let frost = theme::frost_10(theme);
        let danger = theme::danger();

        let header_label: SharedString = label.clone().into();

        // Row builder with `primary` + `danger` styling flags. Primary
        // rows render at full ink + an accent leading dot; danger rows
        // render in the destructive palette. Mirrors C# `Tag="primary"`
        // / `Tag="danger"` styling hooks in `ContextMenuStyles.xaml`.
        let item = |id: &'static str,
                    text: &'static str,
                    primary: bool,
                    danger_row: bool,
                    on_click: MenuItemAction|
         -> gpui::Stateful<gpui::Div> {
            let frost_hover = frost;
            let base_color = if danger_row {
                danger
            } else if primary {
                ink
            } else {
                ink_dim
            };
            let hover_color = if danger_row { danger } else { ink };
            div()
                .id(id)
                .h(px(28.0))
                .px_3()
                .flex()
                .flex_row()
                .items_center()
                .text_size(px(12.5))
                .text_color(base_color)
                .cursor_pointer()
                .hover(move |s| s.bg(frost_hover).text_color(hover_color))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        on_click(this, window, cx);
                    }),
                )
                .child(text)
        };

        let reopen_session_id = session_id.clone();
        let rename_session_id = session_id.clone();
        let rename_current = label.clone();
        let remove_session_id = session_id.clone();
        let remove_label = label.clone();

        let menu_body = div()
            .flex()
            .flex_col()
            .py_1()
            .min_w(px(200.0))
            .bg(elevated)
            .border_1()
            .border_color(divider)
            .rounded_md()
            .shadow_lg()
            .font(theme::font_sans())
            .child(
                div()
                    .px_3()
                    .py_2()
                    .text_size(px(10.0))
                    .text_color(ink_ghost)
                    .child(
                        div()
                            .text_color(ink)
                            .font(theme::font_mono())
                            .text_size(px(11.0))
                            .truncate()
                            .child(header_label),
                    )
                    .child(div().child("closed session")),
            )
            .child(div().h_px().bg(divider).my_1())
            .child(item(
                "hist-menu-reopen",
                "Reopen session",
                true,
                false,
                Box::new(move |this, _window, cx| {
                    cx.emit(SidebarEvent::ReopenSession {
                        session_id: reopen_session_id.clone(),
                    });
                    this.close_menu(cx);
                }),
            ))
            .child(item(
                "hist-menu-rename",
                "Rename session…",
                false,
                false,
                Box::new(move |this, _window, cx| {
                    cx.emit(SidebarEvent::OpenRenameDialog {
                        target: RenameRequest::Session {
                            session_id: rename_session_id.clone(),
                        },
                        current_name: rename_current.clone(),
                    });
                    this.close_menu(cx);
                }),
            ))
            .child(div().h_px().bg(divider).my_1())
            .child(item(
                "hist-menu-remove",
                "Remove from history",
                false,
                true,
                Box::new(move |this, _window, cx| {
                    this.request_remove_session_from_history(
                        remove_session_id.clone(),
                        remove_label.clone(),
                        cx,
                    );
                }),
            ))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_menu(cx)));

        deferred(
            anchored()
                .position(point(position.x, position.y))
                .anchor(Corner::TopLeft)
                .snap_to_window_with_margin(px(8.0))
                .child(menu_body),
        )
    }
}

/// Snapshot of everything `remove_worktree` needs after the user
/// confirms the prompt. Captured up front so the async task that runs
/// the `git worktree remove` (and the follow-up `projects.json`
/// rewrite) doesn't have to re-borrow the sidebar — by the time it
/// resumes, indices may have shifted under it.
struct WorktreeRemoveContext {
    project_id: String,
    worktree_id: String,
    project_path: String,
    worktree_path: String,
    /// Branch (or folder leaf) shown in toasts/error messages.
    display_label: String,
    /// The project's teardown command, for a default branch without a teardown script.
    teardown_command: Option<String>,
}

/// Remove the empty folder git can leave behind when Windows still holds it, as it can right
/// after a teardown wrote in it; a warning when it stays.
async fn remove_left_folder(ctx: &WorktreeRemoveContext, cx: &mut gpui::AsyncApp) {
    let wt_path = std::path::PathBuf::from(&ctx.worktree_path);
    let removed = cx
        .background_spawn(async move {
            codescope_core::board::cleanup::remove_left_folder(&wt_path)
        })
        .await;
    if let Err(err) = removed {
        eprintln!("warning: {err:#}");
    }
}

/// Run the teardown in the worktree of `ctx` before it is removed (ADR-0037), when a setup ran
/// there; a failure is toasted and doesn't stop the removal. With `unless_dirty`, nothing runs
/// in a worktree with changes, which the remove without `--force` refuses anyway.
async fn tear_down_before_removal(
    this: &gpui::WeakEntity<Sidebar>,
    ctx: &WorktreeRemoveContext,
    unless_dirty: bool,
    cx: &mut gpui::AsyncApp,
) {
    use codescope_core::board::setup::{Teardown, run_teardown};

    let repo = std::path::PathBuf::from(&ctx.project_path);
    let wt_path = std::path::PathBuf::from(&ctx.worktree_path);
    let command = ctx.teardown_command.clone();
    let torn_down = cx
        .background_spawn(async move {
            if unless_dirty && codescope_core::git::is_dirty(&wt_path).unwrap_or(true) {
                return Ok(());
            }
            let teardown = Teardown {
                remote: None,
                command: command.as_deref(),
            };
            run_teardown(&repo, &wt_path, teardown)
        })
        .await;
    if let Err(err) = torn_down {
        let title = format!("The teardown in {} failed", ctx.display_label);
        let detail = format!("{err:#}. What its setup started may still run.");
        let _ = this.update(cx, |_, cx| {
            cx.emit(SidebarEvent::Toast {
                kind: ToastSeverity::Err,
                title: title.into(),
                detail: Some(detail.into()),
            });
        });
    }
}

/// Run the post-confirm initial `git worktree remove` (force=false).
/// On success, rewrites `projects.json`. On failure, fires a follow-
/// up [`SidebarEvent::OpenConfirmDialog`] with
/// [`ConfirmAction::RemoveWorktreeForce`] so the user can opt in
/// to `--force` — unless git has already forgotten the worktree
/// (removed outside the app), in which case the row just goes.
/// Lives outside the `Sidebar` impl because the `cx.spawn` task gets
/// a `WeakEntity<Sidebar>`, not `&mut Sidebar` — keeping the borrow
/// shape explicit.
async fn run_remove_worktree_flow(
    this: gpui::WeakEntity<Sidebar>,
    ctx: WorktreeRemoveContext,
    cx: &mut gpui::AsyncApp,
) {
    use codescope_core::git;

    let repo = std::path::PathBuf::from(&ctx.project_path);
    let wt_path = std::path::PathBuf::from(&ctx.worktree_path);

    tear_down_before_removal(&this, &ctx, true, cx).await;
    // First attempt without --force, mirroring the C# flow. The
    // background_executor lets us off the UI thread while git runs.
    let first_attempt = {
        let repo = repo.clone();
        let wt_path = wt_path.clone();
        cx.background_spawn(async move { git::remove_worktree(&repo, &wt_path, false) })
            .await
    };

    match first_attempt {
        Ok(()) => {
            remove_left_folder(&ctx, cx).await;
            commit_worktree_removal(this, &ctx, cx).await;
        }
        Err(_) if git_has_forgotten(&ctx, cx).await => {
            // Removed or pruned outside the app: git rejects the path
            // ("is not a working tree") and `--force` would too. Only
            // the row is left to remove.
            commit_worktree_removal(this, &ctx, cx).await;
        }
        Err(err) => {
            // Raise the themed force-retry confirm. Same wording
            // shape as the C# dialog: show the underlying git error
            // so the user sees *why* the normal remove failed before
            // deciding to force.
            let project_id = ctx.project_id.clone();
            let worktree_id = ctx.worktree_id.clone();
            let detail = format!(
                "{}\n\nForce remove will discard uncommitted changes and untracked files in the worktree.",
                err
            );
            let _ = this.update(cx, |_, cx| {
                let spec = crate::dialogs::confirm::ConfirmSpec::destructive(
                    "Couldn't remove worktree — force?",
                    "",
                )
                .with_detail(SharedString::from(detail))
                .with_confirm_label("Force remove");
                cx.emit(SidebarEvent::OpenConfirmDialog {
                    spec,
                    action: ConfirmAction::RemoveWorktreeForce {
                        project_id,
                        worktree_id,
                    },
                });
            });
        }
    }
}

/// Run `git worktree remove --force`, fired after the user confirms
/// the retry dialog. Same finish-up as the non-force path.
async fn run_remove_worktree_force_flow(
    this: gpui::WeakEntity<Sidebar>,
    ctx: WorktreeRemoveContext,
    cx: &mut gpui::AsyncApp,
) {
    use codescope_core::git;

    let repo = std::path::PathBuf::from(&ctx.project_path);
    let wt_path = std::path::PathBuf::from(&ctx.worktree_path);

    tear_down_before_removal(&this, &ctx, false, cx).await;
    let forced = {
        let repo = repo.clone();
        let wt_path = wt_path.clone();
        cx.background_spawn(async move { git::remove_worktree(&repo, &wt_path, true) })
            .await
    };
    let removed = forced.is_ok();
    if let Err(err) = forced
        && !git_has_forgotten(&ctx, cx).await
    {
        eprintln!(
            "warning: force-remove of worktree '{}' failed: {err:#}",
            ctx.display_label
        );
        return;
    }
    if removed {
        remove_left_folder(&ctx, cx).await;
    }
    commit_worktree_removal(this, &ctx, cx).await;
}

/// After `git worktree remove` failed: `true` when git no longer
/// lists the worktree at all, i.e. it was removed or pruned outside
/// the app, so there is nothing left for git to do and only the row
/// should go. A folder still at the path is no worktree any more and
/// is left alone. `false` while git still lists it (dirty, locked:
/// the force retry applies) or when the listing itself fails.
async fn git_has_forgotten(ctx: &WorktreeRemoveContext, cx: &mut gpui::AsyncApp) -> bool {
    let repo = std::path::PathBuf::from(&ctx.project_path);
    let worktree = ctx.worktree_path.clone();
    cx.background_spawn(async move {
        let Ok(listed) = codescope_core::git::list_worktrees(&repo) else {
            return false;
        };
        let disk = PathOnDisk::probe(&worktree);
        !worktree_is_listed(&listed, &worktree, Some(&disk))
    })
    .await
}

/// Rewrite `projects.json` to drop the just-removed worktree. Shared
/// by the non-force and force flows. Matches by (project id,
/// worktree id) so a concurrent edit that reordered the list still
/// hits the right row. If the project / worktree is already gone
/// (e.g. another window beat us to it), the rewrite is a no-op.
/// Edits a fresh read of the file, not our copy: AppShell may have
/// saved session rows since we last looked (#391).
async fn commit_worktree_removal(
    this: gpui::WeakEntity<Sidebar>,
    ctx: &WorktreeRemoveContext,
    cx: &mut gpui::AsyncApp,
) {
    let _ = this.update(cx, |this, cx| {
        // Git no longer lists the tree; void any discovery scan that
        // listed it before the remove landed.
        this.note_worktree_edit();
        let result = ProjectsConfig::reload_and_edit(this.paths.as_ref(), |cfg| {
            let Some(project) = cfg.projects.iter_mut().find(|p| p.id == ctx.project_id)
            else {
                return Ok(false);
            };
            let before = project.worktrees.len();
            project.worktrees.retain(|wt| wt.id != ctx.worktree_id);
            // Unchanged: nothing to persist, the row was already gone.
            Ok(project.worktrees.len() != before)
        });
        match result {
            Ok((next, _)) => {
                this.replace_projects(next);
                cx.notify();
            }
            Err(err) => {
                Sidebar::report_save_failure("Could not update the worktree list", &err, cx);
            }
        }
    });

    // Note: `git worktree remove` already deletes the worktree
    // directory on success. If the directory lingers (rare, typically
    // antivirus holding a handle), it stays as a flat empty folder the
    // user can remove manually. We deliberately don't retry on the
    // Rust side — the C# build's `RemoveWorktreeResidualDirPrefix`
    // path also just surfaces the message rather than attempting
    // another delete from app code.
}

/// OS-spawn shared by project + worktree "Reveal" rows. Detached so a
/// slow shell extension can't stall the UI thread, and we ignore exit
/// status since the user sees the result on their desktop. Also called
/// from the tab right-click menu in `app.rs`.
pub(crate) fn reveal_path_in_file_browser(path: &str) {
    // explorer.exe silently opens the Documents folder when handed a
    // path with forward slashes — which is exactly what `git worktree
    // list --porcelain` emits on Windows, and what
    // the worktree sync stores verbatim (issue #292).
    #[cfg(target_os = "windows")]
    let result = Command::new("explorer.exe")
        .arg(path.replace('/', "\\"))
        .spawn();
    #[cfg(target_os = "macos")]
    let result = Command::new("open").arg(path).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let result = Command::new("xdg-open").arg(path).spawn();
    if let Err(err) = result {
        eprintln!("warning: failed to reveal {path}: {err:#}");
    }
}

/// Resolve `remote.origin.url` for `repo`, normalise it to a
/// browser URL, and open it via the OS handler. Shared by the
/// project menu and the worktree menu — both ultimately read
/// `origin` from the project's primary repo (worktrees inherit
/// via their `gitdir:` pointer). No-op + log when there's no
/// origin or the URL shape isn't recognised.
async fn spawn_open_remote_in_browser(
    repo: std::path::PathBuf,
    cx: &mut gpui::AsyncApp,
) {
    let url_result = cx
        .background_spawn(async move { codescope_core::git::remote_origin_url(&repo) })
        .await;
    let url = match url_result {
        Ok(Some(u)) => u,
        Ok(None) => {
            eprintln!("info: no remote.origin.url configured");
            return;
        }
        Err(err) => {
            eprintln!("warning: failed to read remote.origin.url: {err:#}");
            return;
        }
    };
    let browser_url = match codescope_core::git::remote_url_to_browser(&url) {
        Some(u) => u,
        None => {
            eprintln!("info: remote URL not a recognised browser shape: {url}");
            return;
        }
    };
    open_url_in_browser(&browser_url);
}

/// Open an HTTP(S) URL in the user's default browser. On Windows
/// we route through `ShellExecuteW` (via `win32_titlebar::shell_open_url`)
/// rather than `cmd /C start` — the latter would let any `&` / `|`
/// in the URL be interpreted as command separators by `cmd.exe`,
/// which is a command-injection risk for a URL we got out of
/// `git config`. macOS uses `open`, Linux uses `xdg-open`; both
/// pass arguments verbatim without shell parsing.
pub(crate) fn open_url_in_browser(url: &str) {
    if !is_web_url(url) {
        eprintln!("warning: not opening {url}: only http and https URLs open in the browser");
        return;
    }
    #[cfg(target_os = "windows")]
    {
        crate::win32_titlebar::shell_open_url(url);
    }
    #[cfg(target_os = "macos")]
    {
        if let Err(err) = Command::new("open").arg(url).spawn() {
            eprintln!("warning: failed to open URL in browser: {err:#}");
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Err(err) = Command::new("xdg-open").arg(url).spawn() {
            eprintln!("warning: failed to open URL in browser: {err:#}");
        }
    }
}

fn is_web_url(url: &str) -> bool {
    let scheme = url.split_once("://").map(|(scheme, _)| scheme.to_ascii_lowercase());
    matches!(scheme.as_deref(), Some("http" | "https"))
}

/// `wt -d <path>` — Windows-only. Logs a friendly warning on other
/// platforms; the menu row is hidden there but the helper itself stays
/// safe to call so the call sites don't need their own `cfg!` guards.
/// Also called from the tab right-click menu in `app.rs`.
pub(crate) fn open_path_in_windows_terminal(path: &str) {
    #[cfg(target_os = "windows")]
    {
        if let Err(err) = Command::new("wt").args(["-d", path]).spawn() {
            eprintln!("warning: failed to launch Windows Terminal: {err:#}");
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = path;
        eprintln!("info: 'Open in Windows Terminal' is Windows-only");
    }
}

/// Sidebar filter input keystroke handler. Mirrors the
/// `new_project_dialog::handle_key_down` pattern: backspace pops a
/// char, escape clears the field, printable characters append. No
/// "submit" key — filtering is live as the user types.
///
/// Chords with Ctrl / Cmd (= `platform` on gpui) / Alt held are
/// intentionally *not* consumed. App-level shortcuts
/// (Ctrl+Shift+B to toggle sidebar, Ctrl+Shift+T to spawn a tab,
/// …) keep working while
/// the filter has focus — without this gate `stop_propagation()`
/// would swallow the chord at the filter and the shortcut would
/// silently turn into a stray `b` / `t` in the filter buffer.
fn handle_filter_key_down(
    sidebar: &mut Sidebar,
    event: &KeyDownEvent,
    _window: &mut Window,
    cx: &mut Context<Sidebar>,
) {
    let mods = &event.keystroke.modifiers;
    let app_chord = mods.control || mods.platform || mods.alt;
    let key = event.keystroke.key.as_str();
    match key {
        "escape" => {
            if app_chord {
                return;
            }
            if !sidebar.filter.is_empty() {
                sidebar.filter.clear();
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        "backspace" => {
            if app_chord {
                return;
            }
            if sidebar.filter.pop().is_some() {
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        _ => {}
    }
    if app_chord {
        // Let app-level handlers (e.g. Ctrl+Shift+B / Ctrl+Shift+T
        // in `AppShell::on_key_down`) see the chord.
        return;
    }
    let Some(key_char) = event.keystroke.key_char.as_deref() else {
        return;
    };
    if key_char.is_empty() {
        return;
    }
    let mut changed = false;
    for ch in key_char.chars() {
        if !ch.is_control() {
            sidebar.filter.push(ch);
            changed = true;
        }
    }
    if changed {
        cx.stop_propagation();
        cx.notify();
    }
}

/// Does a worktree row match the lowercased filter needle? Matches
/// the branch (when set) and the folder leaf (always). Caller has
/// Whether a `MouseDownEvent::click_count` value should be treated
/// as a double-click for the purposes of opening / reopening a
/// session from a sidebar row. gpui's `ClickState` bumps this
/// counter on each press inside the platform's
/// double-click time + distance threshold (~400 ms on Windows),
/// so anything `>= 2` is the platform-blessed "double click" gesture.
/// Mirrors the WPF default `MouseDoubleClick` semantics used by
/// `SidebarView.OnTreeDoubleClick` in the C# build — single-click
/// selects, double-click opens.
fn is_double_click(click_count: usize) -> bool {
    click_count >= 2
}

/// already lowercased `needle` and confirmed the project name didn't
/// match.
fn worktree_row_matches(wt: &WorktreeRowData, needle: &str) -> bool {
    if let Some(branch) = wt.branch.as_deref()
        && branch.to_ascii_lowercase().contains(needle)
    {
        return true;
    }
    let leaf = std::path::Path::new(&wt.path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    leaf.to_ascii_lowercase().contains(needle)
}

/// Platform-appropriate label for the "Reveal in <native file browser>"
/// menu row. Mirrors the underlying spawn target in
/// [`Sidebar::reveal_in_explorer`] (`explorer.exe` / `open` /
/// `xdg-open`) so the UI matches what actually happens. The C# build
/// is Windows-only and uses "Reveal in File Explorer" verbatim — we
/// keep that string on Windows and pick a native equivalent
/// elsewhere instead of shipping a Windows-centric label on macOS /
/// Linux.
pub(crate) fn reveal_in_file_browser_label() -> &'static str {
    if cfg!(target_os = "windows") {
        "Reveal in File Explorer"
    } else if cfg!(target_os = "macos") {
        "Reveal in Finder"
    } else {
        "Reveal in File Manager"
    }
}

/// Whether a `collapsed_project_groups` key still names something:
/// "Other" always does, a group id only while that group exists.
fn is_live_group_key(projects: &ProjectsConfig, key: &str) -> bool {
    key == OTHER_PROJECT_GROUP_KEY || projects.project_groups.iter().any(|g| g.id == key)
}

/// The 2 px accent insert line for a sidebar drag (#374), laid over
/// the top (`at_bottom: false`) or bottom edge of a `relative()` parent
/// so showing it never shifts the rows under the cursor.
fn drop_line(theme: &Arc<Theme>, at_bottom: bool) -> gpui::Div {
    let line = div().absolute().left_0().right_0().h(px(2.0)).bg(theme::accent(theme));
    if at_bottom { line.bottom(px(-1.0)) } else { line.top(px(-1.0)) }
}

/// A row of session dots (red busy, green idle), capped at
/// [`MAX_SESSION_DOTS`] with a "+N" tail (#374). `None` for no dots.
fn render_session_dots(dots: Vec<SessionDot>, theme: &Arc<Theme>) -> Option<gpui::Div> {
    if dots.is_empty() {
        return None;
    }
    let (shown, overflow) = project_groups::cap_dots(dots, MAX_SESSION_DOTS);
    let row = div()
        .flex_shrink_0()
        .ml(px(6.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(3.0))
        .children(shown.into_iter().map(|dot| {
            let color = match dot {
                SessionDot::Busy => theme::signal_warn(),
                SessionDot::Idle => theme::signal_ok(),
            };
            div().w(px(6.0)).h(px(6.0)).rounded_full().bg(color)
        }))
        .when(overflow > 0, |row| {
            row.child(
                div()
                    .ml(px(2.0))
                    .text_size(px(10.0))
                    .text_color(theme::ink_ghost(theme))
                    .child(format!("+{overflow}")),
            )
        });
    Some(row)
}

impl Sidebar {
    /// Order the (already filtered) project rows into sections (#374).
    /// Without groups this is the plain list, untouched. With groups
    /// every section gets a header; a collapsed section contributes
    /// only its header. While the filter has text, sections without a
    /// match are dropped and the rest render expanded, so a match is
    /// never hidden behind a collapsed header.
    fn sidebar_list_items(&self, rows: Vec<ProjectRowData>) -> Vec<SidebarListItem> {
        if self.projects.project_groups.is_empty() {
            return rows.into_iter().map(SidebarListItem::Project).collect();
        }
        let filtering = !self.filter.trim().is_empty();
        let mut by_idx: HashMap<usize, ProjectRowData> =
            rows.into_iter().map(|row| (row.0, row)).collect();
        let mut items = Vec::new();
        for section in project_groups::sidebar_sections(&self.projects) {
            let project_count = section.projects.len();
            let section_rows: Vec<ProjectRowData> =
                section.projects.iter().filter_map(|idx| by_idx.remove(idx)).collect();
            if filtering && section_rows.is_empty() {
                continue;
            }
            let group_id = section.group.map(|g| g.id.clone());
            let key = group_id.clone().unwrap_or_else(|| OTHER_PROJECT_GROUP_KEY.to_owned());
            let collapsed = !filtering && self.collapsed_project_groups.contains(&key);
            let dots = if collapsed {
                section_rows
                    .iter()
                    .flat_map(|(_, id, _, _, worktrees)| self.project_session_dots(id, worktrees))
                    .collect()
            } else {
                Vec::new()
            };
            let name: SharedString = section
                .group
                .map_or(OTHER_SECTION_LABEL, |g| g.name.as_str())
                .to_owned()
                .into();
            items.push(SidebarListItem::GroupHeader(GroupHeaderData {
                group_id,
                name,
                project_count,
                collapsed,
                dots,
            }));
            if !collapsed {
                items.extend(section_rows.into_iter().map(SidebarListItem::Project));
            }
        }
        items
    }

    /// Live-session dots for one project, in worktree-row order (#374).
    /// A remote-shell project has no paths; its live tab counts as one
    /// idle dot (there is no remote telemetry to say "busy").
    fn project_session_dots(&self, project_id: &str, worktrees: &[WorktreeRowData]) -> Vec<SessionDot> {
        if self.remote_live_project_ids.contains(project_id) {
            return vec![SessionDot::Idle];
        }
        project_groups::collect_session_dots(
            worktrees.iter().map(|wt| wt.canonical_path.as_str()),
            &self.session_dots,
        )
    }

    /// One section header: chevron, name, project count, the session
    /// dots while collapsed, and a hover "+" that adds a project into
    /// this section. Right-click opens the group menu (not on "Other").
    fn render_group_header(
        &self,
        header: GroupHeaderData,
        drop_hover: Option<&DropHover>,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let key = header.collapse_key();
        // A project drag over a header means "into this section" → wash
        // the header; a group drag means "before this group" → a line
        // above it (on "Other": after the last group).
        let (project_into_here, group_before_here) = match drop_hover {
            Some(DropHover::Header { key: k, group_drag }) if *k == key => {
                (!group_drag, *group_drag)
            }
            _ => (false, false),
        };
        let key_for_move = key.clone();
        let key_for_drop = key.clone();
        let group_for_project_drop = header.group_id.clone();
        let group_for_group_drop = header.group_id.clone();
        let group_for_paths = header.group_id.clone();
        let drag_source = header.group_id.clone().map(|group_id| {
            (GroupDrag { group_id }, header.name.clone(), self.theme.clone())
        });
        let hover_group = SharedString::from(format!("group-header-{key}"));
        let chevron_glyph = if header.collapsed { "\u{25B8}" } else { "\u{25BE}" };
        let key_for_toggle = key.clone();
        let group_for_add = header.group_id.clone();
        let group_for_menu = header.group_id.clone();
        let ink = theme::ink(theme);
        let ink_ghost = theme::ink_ghost(theme);
        let frost = theme::frost_10(theme);

        let add_button = div()
            .id(("group-add", id_hash(&key)))
            .flex_shrink_0()
            .ml(px(4.0))
            .w(px(20.0))
            .h(px(20.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded_sm()
            // Invisible until the header is hovered, so a stack of
            // headers doesn't read as a column of "+" glyphs.
            .text_color(gpui::transparent_black())
            .group_hover(hover_group.clone(), move |s| s.text_color(ink_ghost))
            .hover(move |s| s.bg(frost).text_color(ink))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.open_new_project_dialog_in_group(group_for_add.clone(), window, cx);
                }),
            )
            .child("+");

        let mut header_row = div()
            .id(("group-header", id_hash(&key)))
            .group(hover_group)
            .relative()
            .h(px(28.0))
            .mt(px(4.0))
            .flex()
            .flex_row()
            .items_center()
            .pl(px(4.0))
            .pr_3()
            .text_size(px(11.0))
            .text_color(theme::ink_muted(theme))
            .when(project_into_here, |s| s.bg(theme::active_context_wash_dim(theme)))
            .cursor_pointer()
            // Click, not mouse-down: a press that turns into a header
            // drag must not also toggle the section.
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_project_group_collapsed(&key_for_toggle, cx);
            }))
            .on_drag_move(cx.listener(
                move |this, event: &gpui::DragMoveEvent<ProjectDrag>, _, cx| {
                    if event.bounds.contains(&event.event.position) {
                        let key = key_for_move.clone();
                        this.set_drop_hover(Some(DropHover::Header { key, group_drag: false }), cx);
                    }
                },
            ))
            .on_drag_move(cx.listener({
                let key = key_for_drop.clone();
                move |this, event: &gpui::DragMoveEvent<GroupDrag>, _, cx| {
                    if event.bounds.contains(&event.event.position) {
                        let key = key.clone();
                        this.set_drop_hover(Some(DropHover::Header { key, group_drag: true }), cx);
                    }
                }
            }))
            .on_drop(cx.listener(move |this, payload: &ProjectDrag, _, cx| {
                cx.stop_propagation();
                let target = ProjectDropTarget::IntoGroup(group_for_project_drop.clone());
                this.drop_project(&payload.project_id, target, cx);
            }))
            .on_drop(cx.listener(move |this, payload: &GroupDrag, _, cx| {
                cx.stop_propagation();
                this.drop_group(&payload.group_id, group_for_group_drop.clone(), cx);
            }))
            .on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                cx.stop_propagation();
                this.add_dropped_folders(paths, group_for_paths.clone(), cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    if let Some(group_id) = group_for_menu.clone() {
                        this.menu = Some(OpenMenu::ProjectGroup {
                            group_id,
                            position: event.position,
                        });
                        this.open_submenu = None;
                        cx.notify();
                    }
                }),
            )
            .child(
                div()
                    .w(px(24.0))
                    .h(px(24.0))
                    .mr(px(6.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.0))
                    .child(chevron_glyph),
            )
            .child(div().flex_shrink().truncate().child(header.name))
            .child(
                div()
                    .flex_shrink_0()
                    .ml(px(6.0))
                    .text_color(ink_ghost)
                    .child(header.project_count.to_string()),
            )
            .child(div().flex_grow())
            .child(add_button)
            // Dots last, so they sit flush right like the dots on a
            // collapsed project row below.
            .children(render_session_dots(header.dots, theme));
        if let Some((payload, label, chip_theme)) = drag_source {
            header_row = header_row.on_drag(payload, move |_payload, _offset, _window, cx| {
                let label = label.clone();
                let theme = chip_theme.clone();
                cx.new(|_| SidebarDragChip { label, theme })
            });
        }
        if group_before_here {
            header_row = header_row.child(drop_line(theme, false));
        }
        header_row.into_any_element()
    }

    /// Wrap one project's rows (project row, worktree rows, history)
    /// into a block that is a single drop target (#374): the top half
    /// of the project row means "above this project", anything lower
    /// "below it". An OS folder dropped on it joins this project's
    /// section.
    fn render_project_block(
        &self,
        project_id: String,
        rows: Vec<gpui::AnyElement>,
        drop_hover: Option<&DropHover>,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let line = match drop_hover {
            Some(DropHover::Project { project_id: p, after }) if *p == project_id => Some(*after),
            _ => None,
        };
        let group = self
            .projects
            .project(&project_id)
            .and_then(|p| self.existing_group(p.group_id.clone()));
        let id_for_move = project_id.clone();
        let id_for_drop = project_id.clone();
        div()
            .id(("project-block", id_hash(&project_id)))
            .relative()
            .flex()
            .flex_col()
            .on_drag_move(cx.listener(
                move |this, event: &gpui::DragMoveEvent<ProjectDrag>, _, cx| {
                    let pos = event.event.position;
                    if !event.bounds.contains(&pos) {
                        return;
                    }
                    // Half of the 32 px project row.
                    let after = pos.y > event.bounds.origin.y + px(16.0);
                    let project_id = id_for_move.clone();
                    this.set_drop_hover(Some(DropHover::Project { project_id, after }), cx);
                },
            ))
            .on_drop(cx.listener(move |this, payload: &ProjectDrag, _, cx| {
                cx.stop_propagation();
                // The hover from the last move says above or below;
                // with none (no move event landed here) go below.
                let after = !matches!(
                    &this.drop_hover,
                    Some(DropHover::Project { project_id, after: false }) if *project_id == id_for_drop
                );
                let anchor = id_for_drop.clone();
                let target = if after {
                    ProjectDropTarget::After(anchor)
                } else {
                    ProjectDropTarget::Before(anchor)
                };
                this.drop_project(&payload.project_id, target, cx);
            }))
            .on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                cx.stop_propagation();
                this.add_dropped_folders(paths, group.clone(), cx);
            }))
            .children(rows)
            .children(line.map(|after| drop_line(theme, after)))
            .into_any_element()
    }

    fn set_drop_hover(&mut self, hover: Option<DropHover>, cx: &mut Context<Self>) {
        if self.drop_hover != hover {
            self.drop_hover = hover;
            cx.notify();
        }
    }

    /// Finish a project drag (#374).
    fn drop_project(&mut self, project_id: &str, target: ProjectDropTarget, cx: &mut Context<Self>) {
        self.drop_hover = None;
        self.commit_projects_edit(
            "Could not move project",
            |cfg| project_groups::move_project(cfg, project_id, &target),
            cx,
        );
        cx.notify();
    }

    /// Finish a group-header drag (#374): dropped on another group's
    /// header it lands before that group; on "Other" (`None`) it goes
    /// last.
    fn drop_group(&mut self, group_id: &str, before: Option<String>, cx: &mut Context<Self>) {
        self.drop_hover = None;
        self.commit_projects_edit(
            "Could not move group",
            |cfg| project_groups::move_group(cfg, group_id, before.as_deref()),
            cx,
        );
        cx.notify();
    }

    /// Add every directory in an OS drop as a project in `group`.
    fn add_dropped_folders(&mut self, paths: &ExternalPaths, group: Option<String>, cx: &mut Context<Self>) {
        for path in paths.paths() {
            if path.is_dir() {
                self.add_project(path.to_string_lossy().into_owned(), group.clone(), cx);
            }
        }
    }

    /// Right-click menu on a user group's header (#374).
    fn render_project_group_menu(
        &self,
        group: &ProjectGroup,
        position: Point<Pixels>,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let elevated = theme::elevated(theme);
        let divider = theme::divider(theme);
        let ink = theme::ink(theme);
        let ink_dim = theme::ink_dim(theme);
        let ink_ghost = theme::ink_ghost(theme);
        let frost = theme::frost_10(theme);
        let danger = theme::danger();

        let item = |id: &'static str, label: &'static str, danger_row: bool, on_click: MenuItemAction| {
            let base_color = if danger_row { danger } else { ink_dim };
            let hover_color = if danger_row { danger } else { ink };
            div()
                .id(id)
                .h(px(28.0))
                .px_3()
                .flex()
                .flex_row()
                .items_center()
                .text_size(px(12.5))
                .text_color(base_color)
                .cursor_pointer()
                .hover(move |s| s.bg(frost).text_color(hover_color))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        on_click(this, window, cx);
                    }),
                )
                .child(label)
        };

        let rename_id = group.id.clone();
        let rename_name = group.name.clone();
        let delete_id = group.id.clone();
        let menu_body = div()
            .flex()
            .flex_col()
            .py_1()
            .min_w(px(200.0))
            .bg(elevated)
            .border_1()
            .border_color(divider)
            .rounded_md()
            .shadow_lg()
            .font(theme::font_sans())
            .child(
                div()
                    .px_3()
                    .py_2()
                    .text_size(px(10.0))
                    .text_color(ink_ghost)
                    .child(
                        div()
                            .text_color(ink)
                            .font(theme::font_mono())
                            .text_size(px(11.0))
                            .truncate()
                            .child(SharedString::from(group.name.clone())),
                    )
                    .child(div().child("group")),
            )
            .child(div().h_px().bg(divider).my_1())
            .child(item(
                "group-menu-rename",
                "Rename group…",
                false,
                Box::new(move |this, _window, cx| {
                    cx.emit(SidebarEvent::OpenRenameDialog {
                        target: RenameRequest::ProjectGroup { group_id: rename_id.clone() },
                        current_name: rename_name.clone(),
                    });
                    this.close_menu(cx);
                }),
            ))
            // No confirmation: deleting only ungroups — every project
            // and session stays (#374).
            .child(item(
                "group-menu-delete",
                "Delete group",
                true,
                Box::new(move |this, _window, cx| this.delete_project_group(&delete_id, cx)),
            ))
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.stop_propagation()))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_menu(cx)));

        deferred(
            anchored()
                .position(point(position.x, position.y))
                .anchor(Corner::TopLeft)
                .snap_to_window_with_margin(px(8.0))
                .child(menu_body),
        )
    }

    /// "Move to group ▸" parent row for the project menus (#374).
    /// Hover opens the submenu; there is no click action of its own.
    fn build_move_to_group_parent_row(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = self.theme.clone();
        let ink = theme::ink(&theme);
        let ink_dim = theme::ink_dim(&theme);
        let ink_ghost = theme::ink_ghost(&theme);
        let frost = theme::frost_10(&theme);
        div()
            .id("proj-menu-move-to-group")
            .h(px(28.0))
            .px_3()
            .flex()
            .flex_row()
            .items_center()
            .text_size(px(12.5))
            .text_color(ink_dim)
            .cursor_pointer()
            .hover(move |s| s.bg(frost).text_color(ink))
            .on_hover(cx.listener(|this, hovering, _window, cx| {
                this.set_submenu_parent_hover(SubmenuKind::MoveToGroup, *hovering, cx);
                if *hovering {
                    this.open_submenu(SubmenuKind::MoveToGroup, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.open_submenu(SubmenuKind::MoveToGroup, cx);
                }),
            )
            .child(div().flex_grow().child("Move to group"))
            .child(div().ml(px(8.0)).text_size(px(12.0)).text_color(ink_ghost).child("▸"))
            .into_any_element()
    }

    /// The "Move to group ▸" submenu: every group, "Other" (once any
    /// group exists), then "New group…". The project's current section
    /// is marked and inert.
    fn render_move_to_group_submenu(&self, project: &Project, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = self.theme.clone();
        let elevated = theme::elevated(&theme);
        let divider = theme::divider(&theme);
        let ink = theme::ink(&theme);
        let ink_dim = theme::ink_dim(&theme);
        let ink_ghost = theme::ink_ghost(&theme);
        let frost = theme::frost_10(&theme);
        let accent = theme::accent(&theme);
        let current = self.existing_group(project.group_id.clone());

        let mut targets: Vec<(Option<String>, String)> = self
            .projects
            .project_groups
            .iter()
            .map(|g| (Some(g.id.clone()), g.name.clone()))
            .collect();
        if !targets.is_empty() {
            targets.push((None, OTHER_SECTION_LABEL.to_owned()));
        }

        let mut body = div()
            .id("submenu-move-to-group")
            .flex()
            .flex_col()
            .py_1()
            .min_w(px(180.0))
            .bg(elevated)
            .border_1()
            .border_color(divider)
            .rounded_md()
            .shadow_lg()
            .font(theme::font_sans())
            .on_hover(cx.listener(|this, hovering, _window, cx| {
                this.set_submenu_self_hover(*hovering, cx);
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.stop_propagation()));

        let has_targets = !targets.is_empty();
        for (group_id, name) in targets {
            let is_current = group_id == current;
            let row_key = group_id.clone().unwrap_or_else(|| OTHER_PROJECT_GROUP_KEY.to_owned());
            let mut row = div()
                .id(("submenu-move-group", id_hash(&row_key)))
                .h(px(28.0))
                .px_3()
                .flex()
                .flex_row()
                .items_center()
                .text_size(px(12.5))
                .text_color(if is_current { ink_ghost } else { ink_dim })
                .child(div().flex_grow().truncate().child(name));
            if is_current {
                row = row.child(div().ml(px(6.0)).w(px(6.0)).h(px(6.0)).rounded_full().bg(accent));
            } else {
                let project_id = project.id.clone();
                row = row
                    .cursor_pointer()
                    .hover(move |s| s.bg(frost).text_color(ink))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.move_project_to_group(&project_id, group_id.clone(), cx);
                        }),
                    );
            }
            body = body.child(row);
        }
        if has_targets {
            body = body.child(div().h_px().bg(divider).my_1());
        }
        let project_id = project.id.clone();
        body.child(
            div()
                .id("submenu-new-group")
                .h(px(28.0))
                .px_3()
                .flex()
                .flex_row()
                .items_center()
                .text_size(px(12.5))
                .text_color(ink_dim)
                .cursor_pointer()
                .hover(move |s| s.bg(frost).text_color(ink))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        cx.emit(SidebarEvent::OpenRenameDialog {
                            target: RenameRequest::NewProjectGroup {
                                project_id: Some(project_id.clone()),
                            },
                            current_name: String::new(),
                        });
                        this.close_menu(cx);
                    }),
                )
                .child("New group…"),
        )
        .into_any_element()
    }
}

impl Sidebar {
    fn render_bots(&self, theme: &Arc<Theme>, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        let mut rows = Vec::new();
        for host in &self.bots.hosts {
            rows.push(
                div()
                    .h(px(40.0))
                    .px_3()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(5.0))
                    .text_size(px(11.0))
                    .text_color(theme::text_faint())
                    .child("BOTS")
                    .child("·")
                    .child(
                        div()
                            .min_w(px(0.0))
                            .truncate()
                            .text_color(theme::accent(theme))
                            .child(SharedString::from(host.name.to_uppercase())),
                    )
                    .into_any_element(),
            );
            if let Some(note) = &host.note {
                rows.push(
                    div()
                        .px_3()
                        .pb(px(6.0))
                        .text_size(px(11.0))
                        .text_color(theme::text_faint())
                        .font(theme::font_mono())
                        .child(SharedString::from(note.clone()))
                        .into_any_element(),
                );
            }
            for bot in &host.bots {
                let id = id_hash(&format!("{}/{}", host.key, bot.id));
                rows.push(self.render_bot(id, &host.key, bot, theme, cx));
            }
            if host.can_make {
                rows.push(new_bot_row(&host.key, theme, cx));
            }
        }
        rows
    }

    fn render_bot(
        &self,
        id: u64,
        host: &str,
        bot: &SidebarBot,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let open_bot = self.bots.open_bot.as_ref();
        let open = open_bot.is_some_and(|(on, open)| on == host && *open == bot.id);
        let (host, bot_id) = (host.to_string(), bot.id.clone());
        let frost_hover = theme::frost_10(theme);
        let ink_hover = theme::ink(theme);
        let color = match bot.dot {
            BotDot::NeedsYou => theme::signal_warn(),
            BotDot::Paused => theme::text_faint(),
            BotDot::Working => theme::accent(theme),
            BotDot::Quiet => theme::signal_ok(),
        };
        let dot = if bot.dot == BotDot::NeedsYou {
            creating_pulse(("sidebar-bot-pulse", id), color)
        } else {
            div()
                .flex_shrink_0()
                .w(px(14.0))
                .h(px(14.0))
                .flex()
                .items_center()
                .justify_center()
                .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(color))
        };
        let paused = bot.dot == BotDot::Paused;
        div()
            .id(("sidebar-bot", id))
            .h(px(30.0))
            .px_3()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .text_size(px(13.0))
            .text_color(if paused { theme::ink_dim(theme) } else { theme::ink(theme) })
            .cursor_pointer()
            .when(open, |s| s.bg(frost_hover))
            .hover(move |s| s.bg(frost_hover).text_color(ink_hover))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |_, _, _, cx| {
                    let (host, bot) = (host.clone(), bot_id.clone());
                    cx.emit(SidebarEvent::OpenBot { host, bot });
                }),
            )
            .child(dot)
            .child(
                div()
                    .flex_shrink_0()
                    .px(px(3.0))
                    .rounded(px(3.0))
                    .bg(theme::frost_10(theme))
                    .text_size(px(9.0))
                    .font(theme::font_mono())
                    .text_color(theme::ink_dim(theme))
                    .child(SharedString::from(bot.initials.clone())),
            )
            .child(
                div()
                    .flex_grow()
                    .min_w(px(0.0))
                    .truncate()
                    .child(SharedString::from(bot.name.clone())),
            )
            .when(bot.asks > 0, |s| s.child(count_pill(bot.asks, theme)))
            .when(paused, |s| {
                s.child(div().text_size(px(11.0)).text_color(theme::text_faint()).child("paused"))
            })
            .when(bot.new && !paused, |s| {
                let said = "not finished";
                s.child(div().text_size(px(11.0)).text_color(theme::text_faint()).child(said))
            })
            .into_any_element()
    }
}

fn new_bot_row(
    host: &str,
    theme: &Arc<Theme>,
    cx: &mut Context<Sidebar>,
) -> gpui::AnyElement {
    let (frost_hover, ink_hover) = (theme::frost_10(theme), theme::ink(theme));
    let key = host.to_string();
    div()
        .id(("sidebar-new-bot", id_hash(host)))
        .h(px(28.0))
        .px_3()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .text_size(px(12.5))
        .text_color(theme::text_faint())
        .cursor_pointer()
        .hover(move |s| s.bg(frost_hover).text_color(ink_hover))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |_, _, _, cx| cx.emit(SidebarEvent::NewBot { host: key.clone() })),
        )
        .child(div().w(px(14.0)).flex().justify_center().child("+"))
        .child("New bot")
        .into_any_element()
}

fn count_pill(count: usize, theme: &Arc<Theme>) -> gpui::Div {
    div()
        .px(px(6.0))
        .rounded_full()
        .bg(theme::signal_warn())
        .text_size(px(10.0))
        .text_color(theme::canvas(theme))
        .font(theme::font_mono())
        .child(SharedString::from(count.to_string()))
}

/// 14 px dot slot with a pulsing halo: the "something is running"
/// marker for a worktree still being created (#342), in the sidebar
/// row and the dialog footer. Same geometry and 1.4 s keyframes as
/// the busy-session halo on worktree rows, in `color` instead of
/// `signal_warn`. `id` must be unique per visible pulse so each
/// animates on its own clock.
pub(crate) fn creating_pulse(id: impl Into<gpui::ElementId>, color: gpui::Hsla) -> gpui::Div {
    let halo = div()
        .absolute()
        .top(px(1.0))
        .left(px(1.0))
        .w(px(12.0))
        .h(px(12.0))
        .rounded_full()
        .bg(color)
        .with_animation(
            id,
            Animation::new(Duration::from_millis(1400)).repeat(),
            |this, delta| {
                let pulse_end = 1.0_f32 / 1.4_f32;
                let opacity = if delta < pulse_end {
                    0.55_f32 * (1.0_f32 - delta / pulse_end)
                } else {
                    0.0_f32
                };
                this.opacity(opacity)
            },
        );
    div()
        .relative()
        .flex_shrink_0()
        .w(px(14.0))
        .h(px(14.0))
        .flex()
        .items_center()
        .justify_center()
        .child(halo)
        .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(color))
}

/// Cheap hash for use as a gpui element id derived from a string id.
/// `id` itself isn't `Hash` for gpui's id needs but `(static_str, u64)`
/// is — so we shrink the project id to a u64.
fn id_hash(id: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    id.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_that_activate_reopen_or_open_a_tab_show_a_tab() {
        let open = |force_new| SidebarEvent::OpenSession {
            working_directory: PathBuf::from("C:/repo"),
            title: codescope_core::TabTitle::project("repo"),
            auto_type: None,
            agent_id: None,
            force_new,
            force_shell: false,
        };
        for event in [
            SidebarEvent::FocusTab { tab_id: 7 },
            SidebarEvent::ReopenSession { session_id: "s1".into() },
            open(false),
            open(true),
            SidebarEvent::OpenRemoteShell { project_id: "p1".into(), force_new: false },
            SidebarEvent::OpenRemoteShell { project_id: "p1".into(), force_new: true },
        ] {
            assert!(event.shows_tab(), "{event:?}");
        }
    }

    #[test]
    fn events_that_open_no_tab_show_none() {
        for event in [
            SidebarEvent::Toast { kind: ToastSeverity::Ok, title: "t".into(), detail: None },
            SidebarEvent::OpenOverview,
            SidebarEvent::ToggleControlRoom,
            SidebarEvent::OpenBot { host: "d_1".into(), bot: "sentinel".into() },
            SidebarEvent::OpenBoard,
            SidebarEvent::OpenBoardItem { board_url: "u".into(), item_id: "i".into() },
            SidebarEvent::OpenDiff { worktree_path: PathBuf::from("C:/repo") },
            SidebarEvent::OpenRenameDialog {
                target: RenameRequest::Project { project_id: "p1".into() },
                current_name: "repo".into(),
            },
            SidebarEvent::OpenSettings,
            SidebarEvent::OpenProjectSettings { project_id: "p1".into() },
            SidebarEvent::OpenConfirmDialog {
                spec: ConfirmSpec::destructive("t", "m"),
                action: ConfirmAction::RemoveProject { project_id: "p1".into() },
            },
            SidebarEvent::WorktreeBranchChanged {
                path: PathBuf::from("C:/repo"),
                branch: "main".into(),
            },
        ] {
            assert!(!event.shows_tab(), "{event:?}");
        }
    }

    #[test]
    fn only_http_and_https_urls_open_in_the_browser() {
        assert!(is_web_url("https://github.com/users/maui1911/projects/3"));
        assert!(is_web_url("HTTP://example.com"));
        for url in [
            "",
            "C:\\Windows\\System32\\calc.exe",
            "file:///C:/Windows",
            "javascript:alert(1)",
            "github.com/users/maui1911/projects/3",
        ] {
            assert!(!is_web_url(url), "{url}");
        }
    }

    #[test]
    fn history_agent_label_resolves_built_in_ids() {
        assert_eq!(history_agent_display_name("claude"), Some("Claude Code"));
        assert_eq!(history_agent_display_name("copilot"), Some("Copilot CLI"));
        assert_eq!(history_agent_display_name("opencode"), Some("OpenCode"));
        assert_eq!(history_agent_display_name("pi"), Some("Pi"));
        assert_eq!(history_agent_display_name("codex"), Some("Codex"));
    }

    #[test]
    fn history_agent_label_is_case_insensitive() {
        assert_eq!(history_agent_display_name("Claude"), Some("Claude Code"));
        assert_eq!(history_agent_display_name("CLAUDE"), Some("Claude Code"));
        assert_eq!(history_agent_display_name("Copilot"), Some("Copilot CLI"));
    }

    #[test]
    fn history_agent_label_normalizes_legacy_aliases() {
        // `claude-code` and similar dash/underscore variants resolve
        // to the canonical first-token id used by the registry.
        assert_eq!(history_agent_display_name("claude-code"), Some("Claude Code"));
        assert_eq!(history_agent_display_name("claude_code"), Some("Claude Code"));
        assert_eq!(history_agent_display_name("copilot-cli"), Some("Copilot CLI"));
    }

    #[test]
    fn history_agent_label_unknown_returns_none() {
        assert_eq!(history_agent_display_name(""), None);
        assert_eq!(history_agent_display_name("bard"), None);
        assert_eq!(history_agent_display_name("-"), None);
    }

    #[test]
    fn history_agent_label_gemini_resolves() {
        assert_eq!(history_agent_display_name("gemini"), Some("Gemini CLI"));
    }

    #[test]
    fn submenu_open_position_offsets_by_parent_width_and_row_top() {
        // Anchor a 240 px wide parent menu at (100, 200) with the
        // submenu-owning row at y-offset 45 from the parent top. The
        // submenu should open flush against the parent's right edge,
        // vertically aligned with that row.
        let pos = submenu_open_position(
            Point { x: px(100.0), y: px(200.0) },
            px(240.0),
            px(45.0),
        );
        assert_eq!(pos.x, px(340.0));
        assert_eq!(pos.y, px(245.0));
    }

    #[test]
    fn submenu_open_position_zero_row_top_aligns_with_parent_top() {
        // Edge case — row at the very top of the parent menu (no
        // header). Submenu top should match parent top.
        let pos = submenu_open_position(
            Point { x: px(50.0), y: px(75.0) },
            px(200.0),
            px(0.0),
        );
        assert_eq!(pos.x, px(250.0));
        assert_eq!(pos.y, px(75.0));
    }

    #[test]
    fn submenu_open_position_origin_anchors_at_parent_right_edge() {
        // Parent menu at window origin — the submenu's left edge sits
        // flush against the parent's right edge (parent_width on x)
        // and the submenu's top aligns with the row top (no header
        // contributes to y when parent_pos.y == 0).
        let pos = submenu_open_position(
            Point { x: px(0.0), y: px(0.0) },
            px(220.0),
            px(45.0),
        );
        assert_eq!(pos.x, px(220.0));
        assert_eq!(pos.y, px(45.0));
    }

    fn row(branch: Option<&str>, path: &str) -> WorktreeRowData {
        WorktreeRowData {
            id: "test".into(),
            canonical_path: path.into(),
            path: path.into(),
            branch: branch.map(|s| s.to_string()),
            closed_sessions: Vec::new(),
            item: None,
        }
    }

    #[test]
    fn filter_matches_branch_case_insensitively() {
        // `worktree_row_matches` expects the caller to lowercase the
        // needle (the render-side caller does — `self.filter.to_ascii_lowercase()`).
        let r = row(Some("Feat/Foo"), "/repos/bar");
        assert!(worktree_row_matches(&r, "feat"));
        assert!(worktree_row_matches(&r, "foo"));
    }

    #[test]
    fn filter_matches_folder_leaf() {
        // Cross-platform path — `/` works as a separator on Windows
        // and Unix, so `Path::file_name` yields `my-proj` on both.
        let r = row(None, "/repos/my-proj");
        assert!(worktree_row_matches(&r, "my-proj"));
        assert!(worktree_row_matches(&r, "proj"));
        // "repos" is part of the parent path, not the leaf — must
        // NOT match.
        assert!(!worktree_row_matches(&r, "repos"));
    }

    #[test]
    fn filter_no_match_returns_false() {
        let r = row(Some("main"), "/repos/bar");
        assert!(!worktree_row_matches(&r, "missing"));
    }

    #[test]
    fn is_double_click_treats_count_one_as_single() {
        // First press in a chain — gpui populates `click_count = 1`
        // for a plain single click. Sidebar rows must treat this as
        // "select-only" so we don't auto-open sessions on a stray
        // tap (the bug this commit fixes).
        assert!(!is_double_click(1));
    }

    #[test]
    fn is_double_click_recognises_count_two() {
        // Two presses inside the platform's double-click window —
        // gpui's `ClickState` bumps `click_count` to 2. This is the
        // gesture the sidebar treats as "open / reopen session".
        assert!(is_double_click(2));
    }

    #[test]
    fn is_double_click_accepts_higher_click_counts() {
        // Triple- and quad-clicks should also fall through the
        // double-click gate — once the user has clearly committed to
        // opening the session, holding down for a triple-click should
        // still open (not silently reselect on the third press). The
        // emitter side is idempotent for an already-open session, so
        // this is the safer fallthrough.
        assert!(is_double_click(3));
        assert!(is_double_click(4));
    }

    #[test]
    fn is_double_click_rejects_zero() {
        // Defensive guard — gpui shouldn't fire `MouseDownEvent` with
        // `click_count = 0`, but if a future refactor synthesises one
        // (e.g. for keyboard-driven `Enter` reuse) it must not be
        // treated as a double-click.
        assert!(!is_double_click(0));
    }
}
