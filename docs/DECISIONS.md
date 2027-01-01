# Architecture Decision Records

Format: one section per decision. Lightweight ADR.

---

## ADR-0001 — Target .NET 10 / C# 14

**Date:** 2026-04-21
**Status:** Accepted

.NET 10 is LTS (released Nov 11 2025). C# 14 adds `field` keyword, extension members, ref-readonly improvements. No reason to use .NET 8 or earlier.

**Consequences:** users must install .NET 10 SDK to build. Runtime deployment uses `win-x64` single-file publish with `PublishReadyToRun=true`.

---

## ADR-0002 — WPF, not WinUI 3 / MAUI / Avalonia

**Date:** 2026-04-21
**Status:** Accepted

WPF has the lowest memory floor, the most stable HWND hosting story (critical for `EasyWindowsTerminalControl`), and 20 years of ecosystem stability. WinUI 3 and MAUI still have HWND-interop quirks. Avalonia would force cross-platform abstractions we don't need — Windows-only is the product.

**Consequences:** no Fluent-by-default controls — we layer `Wpf.Ui` on top. No XAML Islands / WinUI.

---

## ADR-0003 — `EasyWindowsTerminalControl`, not xterm.js + WebView2

**Date:** 2026-04-21
**Status:** Accepted

`EasyWindowsTerminalControl` wraps Windows Terminal's official renderer (DirectX atlas engine). It is native WPF, HWND-composable, and matches the product's "native Windows" positioning. The alternative (xterm.js in a WebView2) would add 100–150 MB of Chromium per window and cross a JS interop boundary for every keystroke.

**Caveat:** package targets `net6.0`. Forward-compatible with `net10.0-windows`. If build fails or rendering is broken on .NET 10, plan B is fork to `/vendor/EasyWindowsTerminalControl` and retarget.

---

## ADR-0004 — Wpf.Ui (`WPF-UI` 4.2.0) for Fluent chrome

**Date:** 2026-04-21
**Status:** Accepted

Provides Fluent styles, dark mode, Mica backdrop, and Win11-native title bar on WPF. Actively maintained. Package targets `net8.0` — forward-compatible with `net10.0-windows`.

**Consequences:** accept the package's style surface; theme tweaks go through its `ApplicationThemeManager` API.

---

## ADR-0005 — Shell out to `git`, not LibGit2Sharp

**Date:** 2026-04-21
**Status:** Accepted

`git` on PATH is guaranteed on the target developer machine. LibGit2Sharp lags behind modern git features (worktree UX, partial clones, commit graph) and bundles a native DLL we'd rather not ship. All git operations are IO-bound anyway — Process.Start overhead is negligible.

---

## ADR-0006 — `System.Text.Json` for config, not Newtonsoft

**Date:** 2026-04-21
**Status:** Accepted

Built-in, zero-dep, fast, source-gen friendly. Newtonsoft only wins on exotic scenarios we don't have.

---

## ADR-0007 — Single-instance app (named mutex), for Fase 1

**Date:** 2026-04-21
**Status:** Provisional — revisit in Fase 2

Simpler state model and no surprises when two windows race to write `projects.json`. Can be lifted when multi-window support lands.

---

## ADR-0008 — xUnit + FluentAssertions + NSubstitute

**Date:** 2026-04-21
**Status:** Accepted

Team-default combo. No UI tests in Fase 1 (would require a heavy harness for WPF + HWND-hosted terminal control).

---

## ADR-0009 — Config schema versioning from v1

**Date:** 2026-04-21
**Status:** Accepted

`projects.json` always writes a `version` field. Load path checks version, runs migrations in order, writes back upgraded file. Unknown fields are preserved on roundtrip so downgrades don't lose data.

---

## ADR-0010 — Default theme: Mica dark with system accent

**Date:** 2026-04-21
**Status:** Accepted

Dark-first aesthetic consistent with the rest of the IDE-class tools our users already live in (VS Code, Rider). Users can switch later through Wpf.Ui's theme manager (wired in Phase 2 settings).

---

## ADR-0012 — Design system reference: `figma` DESIGN.md via getdesign.md

**Date:** 2026-04-21
**Status:** Accepted — design overhaul tracked as Fase 7

A project-wide `docs/DESIGN.md` was installed via `npx getdesign@latest add figma --out ./docs/DESIGN.md`. This is a curated DESIGN.md derived from Figma's marketing / product UI language (variable fonts, pill/circle geometry, black-and-white chrome with colorful product content).

**Why:** CodeScope's current Fluent/Mica look is functional but generic. Picking an opinionated style guide up front gives any future UI work a concrete reference — colors, spacing, type weights, component geometry — so agent-authored UI changes converge on one aesthetic instead of drifting. The Figma system in particular emphasizes typography-driven hierarchy, which plays well with a dev-tool density.

**Consequences:**
- Any Fase 7 UI pass should read `docs/DESIGN.md` first and mirror its color tokens and geometry rules in the Wpf.Ui theme.
- Not every element of the Figma system is portable (custom variable font license, web-specific effects); Fase 7 scope must include a "what we're keeping vs adapting vs dropping" table.
- DESIGN.md is a reference, not a contract — if the system conflicts with Windows platform conventions (e.g. keyboard shortcuts, Mica backdrop), Windows convention wins.

---

## ADR-0011 — `net10.0-windows` monikers, `PerMonitorV2` DPI awareness

**Date:** 2026-04-21
**Status:** Accepted

Per-monitor v2 is required for the app to look correct on mixed-DPI setups. Declared via `app.manifest`.

**Consequences:** `CodeScope.App.csproj` references an `app.manifest`; all child windows inherit.

---

## ADR-0012 — Partial-class split threshold for ObservableObject view-models

**Date:** 2026-04-22
**Status:** Accepted

ViewModels backed by `ObservableObject` split into `<Name>.cs` (state + constructor),
`<Name>.Commands.cs` (`[RelayCommand]` surface), and `<Name>.StoreSync.cs` (event-projection
into observable collections) when the single file crosses ~400 LOC or mixes three distinct
responsibilities. Below that threshold, keep the single file.

Applied to: `SidebarViewModel` (was 640 LOC). Not yet applied to: `MainViewModel` (964 LOC),
which is scheduled to follow the same split once the layout-persistence code moves out of
the VM into `LayoutStore` directly. Tracking under the mid_level_elegance review cluster.

**Consequences:**
- Fresh contributors grep for `<Name>.Commands.cs` to find a context-menu action; this is the convention.
- Reviewers should not flag a single-file VM under the threshold as "inconsistent with the split" — size matters.

---

## ADR-0013 — Auto-resume on `New session` removed; per-worktree history is the explicit surface

**Date:** 2026-04-26
**Status:** Accepted

`MainViewModel.NewSessionAsync` previously matched any soft-closed session for
`(worktree, agent)` and restored it transparently in place of minting a fresh
session. The implicit behaviour shipped because there was no UI to see closed
sessions. Side-effect: a second closed conversation on the same worktree was
shadowed by `FirstOrDefault`.

**Decision:** Drop the auto-resume block. *New session* always mints fresh. Reopening a
closed session is an explicit action driven by the per-worktree history
surface (sidebar disclosure under each worktree + a "Reopen most recent
closed session" item in the worktree context menu).

**Consequences:**
- Returning users learn one new affordance (history disclosure) and the
  one-keystroke worktree-context-menu shortcut for the most-recent-closed
  case.
- The `TryRestoreSessionAsync` helper stays as the implementation of explicit
  reopen.
- The drag-between-groups path (`MoveTabToGroup`) is unaffected — it never
  routed through the auto-resume block.
- `projects.json` now accumulates `Session` entries for closed shells too;
  pre-this-change, shells were always hard-removed on close so `projects.json`
  never carried shell rows.

---

## ADR-0014 — Shared `SessionTabView` host pool for cross-group drag

**Date:** 2026-04-26
**Status:** Accepted

Dragging a session tab between editor groups used to respawn the underlying
ConPTY child. Root cause was a WPF lifecycle interaction, not a terminal-control
limitation: each `EditorGroupView` bound an `ItemsControl` to
`EditorGroupViewModel.Tabs` with a `DataTemplate` for `SessionTabViewModel`. A
cross-group VM move destroyed the source `ContentPresenter`, which unloaded
`SessionTabView`, which destroyed the inner `EasyTerminalControl` HwndHost,
which killed pwsh / claude / codex along with the scrollback.

**Decision:** Introduce `ISessionViewHostPool` (UI-singleton) that owns one
`SessionTabView` per session id. Each `EditorGroupView` is a single
`ContentControl` whose `Content` is resolved from the pool keyed by
`SelectedTab.Descriptor.Id`. Reparenting the *same* `SessionTabView` between
two `ContentControl`s preserves the inner HwndHost (WPF documents this:
"removed HwndHost is not destroyed, just reparented under a non-visible
window"). The pool calls a renamed `SessionTabView.Teardown()` on `Release`
(close / restart / cascade) — we removed the `Unloaded` teardown hook because
it fires on every reparent, which is the exact bug we were fixing.

**Decision considered and rejected:**
- *TermPTY-only transfer* (`DisconnectConPTYTerm` → assign to a fresh
  `EasyTerminalControl`'s `ConPTYTerm` property): preserves the process and
  agent state but the renderer's scrollback lives in the
  `Microsoft.Terminal.Wpf` HWND, not in TermPTY. The new HWND boots empty. A
  replay buffer would be approximate at best for full-screen TUIs.
- *Win32 `SetParent` on the inner ConPTY HWND*: HwndHost has no supported way
  to swap its child HWND between two host instances. Workarounds are fragile
  across `Microsoft.Terminal.Wpf` versions.

**Consequences:**
- `MoveTabToGroup` lost ~25 lines of agent-resume / telemetry-rebind plumbing
  that existed to mask the respawn — no respawn now, no need to mask.
- `SessionTabView` is no longer free to manage its own ConPTY lifecycle; the
  pool is the single owner. Any new code path that closes a session must call
  `pool.Release(id)` (otherwise pwsh lingers and locks its cwd, breaking
  `git worktree remove`).
- Pool is UI-only (lives in `CodeScope.Ui.Services`); `Core` knows nothing
  about it. Dispatcher-affined, no locking.
- Spec: `docs/superpowers/specs/2026-04-26-cross-group-terminal-drag-design.md`
- Plan: `docs/superpowers/plans/2026-04-26-cross-group-terminal-drag.md`

---

## ADR-0015 — Closed-session retention policy: 100 per worktree, 90-day TTL

**Date:** 2026-05-01
**Status:** Accepted
**Issue:** #33

Soft-closed sessions accumulate in `projects.json` and in the sidebar History
disclosure for the lifetime of an install. Without a bound, long-running
installs grew hundreds of closed sessions per worktree, slowing config load
and growing the sidebar tree. ADR-0013 introduced the explicit history surface
but deliberately deferred the retention policy.

**Decision:** Two complementary cuts, applied per-worktree on every prune sweep:

1. **TTL** — sessions whose `ClosedAt` is older than 90 days are dropped.
2. **Cap** — if the per-worktree closed count is still above 100, the oldest
   entries beyond the cap are dropped (newest-first ordering preserved).

Pruning runs on `LoadAsync` (one-time migration of pre-policy state) and on
every `SoftCloseSessionAsync` (so the cap stays enforced as new closes arrive).
Each pruned row emits `SessionStoreChange.SessionRemoved` so VM History rows
disappear in lockstep. Live sessions (`ClosedAt is null`) are never touched.

**Decision considered and rejected:**
- *Manual purge only* (per-worktree "Clear history" action): accumulates
  silently between user actions and never bounds the long tail. Useful as a
  complementary affordance but not a sufficient policy on its own.
- *Per-project retention* instead of per-worktree: a project with one busy
  worktree would crowd out the closed-session history of its quieter siblings.

**Consequences:**
- Constants live in `SessionRetentionPolicy` (`MaxPerWorktree = 100`,
  `MaxAge = 90 days`). Bumping them requires a code change + new ADR amendment;
  not user-configurable for now.
- Behaviour change: on first launch after this lands, any pre-existing closed
  session older than 90 days OR beyond the cap-100 of its worktree is
  irrecoverably dropped. The migration is logged as a warning if persistence
  fails so the user can re-run.
- Live sessions, sessions with `ClosedAt = null`, and orphan sessions
  (`WorktreeId = null`) are still bounded — orphans collapse into a single
  "no-worktree" bucket so the cap still bounds them.
- A future "Clear history" UX (mentioned as a complementary action in #33)
  doesn't conflict with this policy; it'd just be a manual variant of the
  automatic sweep.

---

## ADR-0016 — Diff panel removed entirely

**Date:** 2026-05-01
**Status:** Accepted

The bottom-docked diff panel (`Ctrl+D`) was never used in practice — every
real review surface (status bar git stats, sidebar dirty markers, in-terminal
`git diff`, the agent CLI's own diff view) covers the same ground better. The
panel had a known memory issue (#32: triples large patches in memory + bursts
duplicate work on every selection change) that we'd otherwise have had to fix.
Cheaper to drop than to maintain.

**Removed:**
- `DiffPanelViewModel`, `DiffPanelView` (`.xaml` + `.xaml.cs`)
- `IGitService.GetDiffAsync` + the `git diff --no-color HEAD` runner in
  `GitService` (no other consumers)
- DI registration in `App.xaml.cs`, the `MainViewModel.Diff` property +
  `AttachDiffPanel` + `ToggleDiffPanel` command
- `MainWindow.xaml`: `Ctrl+D` `KeyBinding`, the `GridSplitter` + panel mount,
  the now-unused `BoolVisible` window-resource converter (other Views
  redeclare it locally), and the `WorkspaceLayer` Grid's row definitions
  (single child, no rows needed)
- `SidebarViewModel.WorktreeSelected` event (only consumer was the
  diff-panel bridge)
- Command palette entry "Toggle diff panel"
- `README.md` `Ctrl+D` row
- `docs/design/html/CodeScope - Diff Panel.html`

**Decision considered and rejected:**
- *Keep the panel and fix #32*: investment without a user; the panel was
  never integrated into anyone's actual review flow.
- *Replace with an inline diff-on-hover affordance*: out of scope; no
  current demand and would re-introduce the same per-selection work.

**Consequences:**
- Closes #37 (this ADR) and supersedes #32 (the perf fix is moot once the
  feature is gone).
- One fewer `IGitService` surface for tests/mocks to track.
- `Ctrl+D` is now free for future bindings.

---

## ADR-0017 — Bundle Microsoft Visual C++ runtime DLLs app-local

**Date:** 2026-05-04
**Status:** Accepted

A fresh-install user reported a black workspace and no terminals ever
initialising. Root cause: `EasyWindowsTerminalControl` →
`Microsoft.Terminal.Wpf.dll` → `Microsoft.Terminal.Control.dll` (in
`runtimes/win-x64/native/`) is a native binary built with MSVC. It depends on
`vcruntime140.dll`, `vcruntime140_1.dll`, and `msvcp140.dll`. On a Windows
box without the Visual C++ 2015–2022 Redistributable installed, the native
DLL silently fails to load — the `HwndHost` stays empty and every terminal
tab is a black rectangle. Velopack does not bundle VCRedist.

**Decision:** ship the three DLLs **app-local**, beside `CodeScope.exe`.
App-local DLL resolution wins over `System32`, so the bundle works whether
or not the user has VCRedist installed, and never interferes with the
system-wide install for other apps.

**Implementation:**
- DLLs committed under `src/CodeScope.App/native/vcredist/` (~709 KB total —
  `msvcp140.dll` 541 KB, `vcruntime140.dll` 121 KB, `vcruntime140_1.dll`
  47 KB). Source: System32 on a developer box where the latest VCRedist is
  installed (bit-identical to the redist payload).
- `CodeScope.App.csproj` Content glob copies them to output + publish, in
  the same style as the existing `conpty.dll` glob (ADR notes / PR #27).
- `tools/refresh-vcruntime.ps1` re-pulls from `%SystemRoot%\System32` and
  prints fresh versions + SHA-256s for `NOTICE.md`.
- `VcRuntimeBundleTests` (4 tests) guards both the source DLLs in the repo
  and the copied DLLs in the build output — silent regression if anyone
  removes the Content glob is now a build break.
- `NOTICE.md` next to the DLLs documents version, SHA-256, source, and the
  Microsoft redistribution license terms.

**Decisions considered and rejected:**
- *Startup-probe + friendly download dialog*: shifts the work to the user,
  doesn't help offline installs, and a black workspace is a brutal first
  impression even with a dialog. Kept on the shelf as a possible additional
  safety net but not needed once the runtime is bundled.
- *Velopack prerequisite stage that installs VCRedist*: requires admin,
  re-runs Microsoft's installer, ~25 MB download per fresh install, and
  ties our installer flow to a third-party MSI. The bundled DLLs are
  ~3% of that size, run with no admin, work offline.
- *Pull DLLs from a NuGet package at build time*: no official Microsoft
  package ships these for app-local redistribution; community packages
  exist but are unmaintained. Committing the binaries is more honest about
  what we depend on.

**Consequences:**
- Repo grows by ~709 KB of binary content. Acceptable — same order of
  magnitude as the icon set, smaller than several screenshot assets.
- The DLL versions need a manual refresh when Microsoft ships an important
  security update to the VC runtime. The refresh script + NOTICE table
  make this a 30-second operation.
- Velopack installer payload grows by ~709 KB.

---

## ADR-0018 — Rust port adds an in-app Settings dialog (forced deviation)

**Date:** 2026-05-11
**Status:** Accepted

The C# build configures the equivalent fields via hand-edited `settings.json`
(plus a handful of `App.config` entries); there is no in-product Settings UI on
that side. The Rust port adds one — `Ctrl+,` opens a centered modal that
surfaces the existing [`codescope_core::Settings`] fields (theme, default agent,
font family / size / line-height, scrollback, cursor shape + blink) through
form controls. This is a one-way deviation from the C# build: nothing about
the on-disk schema changes, the dialog merely renders the existing struct.

**Why deviate:** hand-editing JSON is a poor first-run experience and the
Rust port has no separate `App.config` surface to fall back on. The visual
idiom mirrors the in-app modals (`new_project_dialog.rs`,
`new_worktree_dialog.rs`) so the chrome stays consistent.

**Consequences:**
- The Rust port ships `src/settings_dialog.rs` with no C# counterpart.
- The dialog has a page per section, picked in a left column, after the
  *Settings* design of ADR-0027: *Appearance* (theme, font, scrollback,
  cursor), *Agents* (default agent, an agent's extra arguments and
  Claude Code's permission mode, ADR-0031) and *Boards* (how `gh` is
  signed in, each board with *Map columns* and *Remove*, the dispatch
  limit, and which board events notify), and *Bot hosts* (the paired bot
  hosts, ADR-0039). A section appears once it has a setting,
  so the design's *General* and *Updates* aren't there yet. *Bot hosts*
  has none in `settings.json`: a device token belongs to one machine and
  one build, so the pairings live in `bot_hosts.json` in the state
  folder and change at once, without *Save*, like a board's *Remove*. The design's
  *Project for draft issues* is left out: a draft issue is not
  dispatched (ADR-0027), so there is nothing for it to pick.
- Saves go through [`Settings::update`]: the dialog writes its own fields
  onto the file as it is at Save, so a board added, mapped or removed
  while the dialog is open stays. `apply_settings` is also called inline
  so the swap is instant.
- The dialog can preview the theme live as the user clicks through the
  list; Cancel puts back the theme of the settings in use, reverting any
  in-flight preview (the file-watch poller cannot do this on its own
  because `settings.json` is untouched during a preview). Font +
  scrollback edits only take effect for
  newly-spawned tabs (running terminals keep their baked-in palette /
  scrollback); the dialog surfaces a small "Applies to new tabs only."
  hint to make this explicit.
- The dialog edits what `Settings` holds; a page grows only when the
  struct does (`notify` came with the *Boards* page). Anything not yet
  representable (e.g. per-theme overrides for an external theme bundle)
  stays out of reach until then.

---

## ADR-0019 — Rust port uses cargo-dist + Velopack-rs for its own release pipeline

**Date:** 2026-05-12
**Status:** Accepted (PR #154)

The Rust port (`codescope-rs/`) now ships through a separate
`rs--release.yml` workflow built on [cargo-dist][cargo-dist] +
[velopack-rs][vrs], running alongside the existing C# `release.yml`.
Both pipelines target the same GitHub repository and the same product
brand — the split is purely build-system.

[cargo-dist]: https://opensource.axo.dev/cargo-dist/
[vrs]: https://crates.io/crates/velopack

**Why deviate from the single-pipeline default?**

- **Different toolchains**: the C# `release.yml` shells out to `vpk`
  (the .NET CLI) which orchestrates MSBuild, Velopack's
  `dotnet publish` wrapper, and the Velopack uploader in one pass.
  Trying to run cargo-dist *inside* that workflow would mean pulling
  Rust + cargo-dist + MSI tooling into the .NET pipeline just to ship
  an artifact that's independent of the C# build.
- **Independent release cadence**: the Rust port is still pre-feature-
  parity in places (cross-platform, code signing, full Velopack
  channels). A combined pipeline would force both ports to rev tags
  together, which doesn't make sense yet.
- **Tag-namespace separation** (`rs-` prefix vs. `v` prefix). Both
  pipelines run `git describe --tags --match v*` so the C# build's
  informational version (and the Rust build's `CODESCOPE_VERSION_DISPLAY`)
  only ever see product-version tags, never the Rust-pipeline-internal
  `rs-vX.Y.Z` tags. Without that `--match`, `git describe` would pick
  whichever tag is closest in commit-distance regardless of prefix —
  exactly the failure mode Copilot caught on PR #162. See
  `Directory.Build.targets` and `codescope-rs/build.rs`.

**Consequences:**

- Two release-pipeline files live in `.github/workflows/`. The C#
  `release.yml` is unchanged; the Rust file is `rs--release.yml`.
- Two parallel release flows for the user:
  - `git tag v0.2.6 && git push --tags` → C# release (existing).
  - `git tag rs-v0.0.2 && git push --tags` → Rust release (new).
- The Rust pipeline ships **multiplatform** artifacts as of the
  multiplatform-release-pipeline PR: `x86_64-pc-windows-msvc` (MSI +
  zip), `aarch64-apple-darwin` + `x86_64-apple-darwin` (`.tar.xz`),
  and `x86_64-unknown-linux-gnu` (`.tar.xz`). The original
  cross-compile-from-Windows blocker (ring's build.rs needing
  `cc` / `clang` / `zig`) is sidestepped by running native builds
  on the GH Actions matrix (`windows-2022`, `macos-14`,
  `macos-15-intel`, `ubuntu-22.04`). Code signing / SmartScreen /
  Gatekeeper remain follow-ups on every platform.
- `velopack` crate replaces a hand-rolled apply path. The
  `codescope_core::update_check` module (which polls the GitHub
  releases endpoint and emits an `UpdateStatus::Available`) keeps
  its existing role; the bin-side `velopack_bridge.rs` consumes that
  signal and either auto-applies (Velopack-install path) or surfaces
  the URL (cargo-dist MSI / `cargo run` path).
- `dist-workspace.toml` carries `allow-dirty = ["ci"]` so the
  hand-edited "tag-push only" trigger in `rs--release.yml` survives
  future `dist generate` runs.

---

## ADR-0020 — Rust empty-state "Clone from Git URL" CTA is interactive (forced deviation)

**Date:** 2026-05-13
**Status:** Accepted

The C# `EmptyStateView` renders the "Clone from Git URL" button as
`IsEnabled="False"` with a tooltip `"Clone from Git URL (coming soon)"` —
the WPF clone flow was never wired up there.

The Rust New Project dialog already implements the full
`git clone <url> <parent>/<name>` flow via `DialogMode::Clone` (see
`codescope-rs/src/new_project_dialog.rs`). Leaving the empty-state
ghost disabled in the Rust port would be a strictly worse UX than the
underlying capability already supports.

**Decision:** the Rust empty-state Clone CTA is interactive. Clicking
it opens the New Project dialog already switched to the Clone tab via
`AppShell::open_new_project_dialog_clone`. Same `git clone` flow the
sidebar's "+ New Project → Clone from URL" tab uses today.

**Consequences:**

- The Rust empty-state hero diverges visually from the C# spec: where
  C# shows a faded disabled-looking ghost, Rust shows an enabled
  ghost button with hover state.
- One additional entry point (`open_new_project_dialog_clone` on
  `AppShell`) routes through the existing
  `Sidebar::set_new_project_mode` switch, so the divergence is
  isolated to one helper — no fork of the dialog state machine.
- If/when the C# build wires its clone flow, both ports converge
  on the same affordance.

## ADR-0021 — Rust rehydrate is driven by `projects.json`, not `layout.json`

**Date:** 2026-05-14
**Status:** Accepted

Until this ADR the Rust port had two sources of truth for "which
sessions are open across a restart": `projects.json` carried the live
`Session` rows (with `closed_at = None`), and `layout.json` carried a
parallel `open_tabs: Vec<RestoreTab>` that the cold-start path
(`AppShell::rehydrate_or_cold_start`) actually read. Any divergence
between the two — a crash before `save_layout` fired after a spawn, a
manual file edit, a partially-restored backup — left "live" rows in
`projects.json` that were invisible to the user because they weren't
in `layout.json`.

The C# build doesn't have this problem: `LayoutStore.Layout` carries
only `GroupCount`, `FocusedGroupIndex`, `Dictionary<string, int>
SessionToGroup` and `GroupWidths`. `MainViewModel.HydrateFromLoaded`
iterates every `Session` with `ClosedAt is null` and uses
`SessionToGroup[s.Id]` purely to decide *where* the tab lands, not
whether it lands at all.

**Decision:** mirror the C# split. `LayoutState.session_placements:
Vec<SessionPlacement>` replaces `open_tabs` as the placement record;
each entry binds a `Session.id` to its group index and an
`active_in_group` flag. The legacy `open_tabs` field stays
deserialise-only and is migrated in place on first load, then dropped
on next save. `rehydrate_or_cold_start` walks `self.projects.projects[].sessions`
where `closed_at.is_none()` and falls back to group 0 / non-active for
sessions without a placement.

**Consequences:**

- A session opened via `Ctrl+T` is durable from the moment
  `SessionManager::open` writes `projects.json` — even a process kill
  before the next `save_layout` keeps the tab on next launch (it just
  comes back in group 0 if the placement wasn't captured yet).
- `Tab.auto_type` is no longer persisted as separate state; the
  resume command line is rebuilt at rehydrate time from
  `Session.agent_id` + `Session.agent_session_id` via
  `build_resume_auto_type`, matching the C# hydrate path.
- Free-floating tabs (no project context at spawn time → no row in
  `projects.json`) no longer survive a restart. This matches C#'s
  invariant that every session belongs to a project (the "unsorted"
  bucket is the catch-all; `AppShell` already routes there via the
  Add Project flow).
- One-shot migration: pre-ADR `layout.json` files keep their tab
  groups via the `open_tabs → session_placements` conversion in
  `LayoutState::migrate`; entries without `session_id` are dropped
  (those predate resume-by-id and had no `projects.json` link
  anyway).

---

## ADR-0022 — Rust port becomes canonical CodeScope; C# build retired

**Date:** 2026-05-14
**Status:** Accepted

The Rust port (`codescope-rs/`) has matched the C# build's feature set
since `rs-v0.3.0-rc.5` (session 41) and has been the sole daily driver
since rc.4. The last twenty merged PRs are all `(rs)`-namespaced; the
C# tree under `src/CodeScope.{App,Core,Ui}/` has been untouched for
weeks. Carrying both implementations costs: duplicated release
pipelines, divergent build settings, a parity audit doc that goes
stale within days, and a "where is the canonical answer for X"
question on every change.

The Rust port is also platform-portable in a way WPF is not. Velopack
feeds now ship for Windows, macOS arm64/x64, and Linux x64 from one
pipeline ([ADR-0019](#adr-0019--rust-port-uses-cargo-dist--velopack-rs-for-its-own-release-pipeline), [PRs #201 / #202](https://github.com/maui1911/CodeScope/pulls)).

Earlier ADRs in this file describe the C# stack as canonical
(ADR-0001 .NET 10, ADR-0002 WPF, ADR-0003 EasyWindowsTerminalControl,
ADR-0004 Wpf.Ui, ADR-0006 CommunityToolkit.Mvvm, etc.). Those decisions
remain historically accurate for the `v0.2.X` line and are kept as
written. From this ADR onward, the Rust + GPUI stack is the active
record:

* GPUI for the application shell (was: WPF + `Wpf.Ui`).
* `codescope-terminal` (GPUI-native ConPTY/PTY) for terminal hosting
  (was: `EasyWindowsTerminalControl`).
* Cargo workspace at `codescope-rs/Cargo.toml` for builds (was:
  `CodeScope.sln` + `Directory.Build.{props,targets}`).
* `velopack-rs` for auto-update (was: Velopack .NET); pack id stays
  `codescope-rs` through cutover-2 and is renamed to `codescope` in
  cutover-3.
* `serde_json` for `projects.json` / `layout.json` (was:
  `System.Text.Json`). Same JSON shape — see
  [docs/MIGRATION-csharp-to-rust.md](MIGRATION-csharp-to-rust.md).

**Consequences:**

* The "mirror C# implementation 1:1" workflow rule (introduced in
  session 33 after PR #56 invented a non-existent UX) is retired
  together with the C# code. Future deviations from the v0.2.6
  behavior are normal product work, not parity violations.
* `docs/PARITY-AUDIT.md` was closed-stamped historical, then deleted
  on 2026-08-16 once every gap it listed had shipped — it survives in
  git history.
* The last commit where the C# source tree builds is tagged
  `legacy/v0.2.6-final` on the cutover-1 merge commit. The C# code is
  fully removed in cutover-2; the workspace is flattened and the
  Velopack pack id is renamed to `codescope` in cutover-3.
* Historical `v0.2.X` GitHub releases stay published; the
  `update_check` floor filter (see [ADR-0020](#adr-0020--rust-empty-state-clone-from-git-url-cta-is-interactive-forced-deviation) and PR #206)
  keeps them out of the live update flow.
* Solo dogfooding: no preflight migration release is shipped. Users
  (= the developer) reinstall once between the `codescope-rs` and
  `codescope` Velopack pack ids; `%APPDATA%\CodeScope\projects.json`
  carries across unchanged.


---

## ADR-0023 — Bots inbox is a read-only view of the lab control plane

**Date:** 2026-09-13
**Status:** Being superseded by ADR-0039 (proposed); its Phase 0 removed the inbox

`labs/agent-bots` runs unattended coding bots against this repository.
Its state lives in a control plane directory
(`labs/agent-bots/.state/`: task files, an append-only `board.md`,
handoffs), written by the lab's runner scripts only. Until now the only
way to see what the bots did was reading those files by hand. The lab's
README §7.4 calls the next step "Stage 2 — the inbox".

**Decision:** CodeScope gets a **Bots inbox** panel that *reads* the
control plane of the selected project and never writes to it.

* **Where the data comes from:** `<project>/labs/agent-bots/.state`,
  found per selected project (`codescope_core::bots::lab_control_plane`).
  No settings, no product-level path, no AppPaths entry — the lab is
  still an experiment, and a project without that directory simply has
  no inbox (the footer button is hidden).
* **Slot:** the work-area slot shared with the Overview and the diff
  viewer; opening one closes the others. Entry points follow the
  Overview: a sidebar footer "Bots" button (with a count of tasks that
  are blocked or need review), `Ctrl+Shift+I`, and a palette command.
  `Ctrl+Shift+B` was the first choice but already toggles the sidebar.
* **Actions are navigation only:** open the handoff file, reveal a
  worktree that still exists, copy the branch name. Dispatching,
  approving memory notes and stopping runs stay with the runner
  scripts, so the runner remains the single writer of the control
  plane.
* **Refresh:** a poll loop re-reads on the background executor every
  2 s while the panel is visible and every 5 s otherwise (for the
  badge). The plane is a few dozen small files; no file watcher.

**Consequences:**

* The mockup's "Open diff" action is not built: the diff viewer shows
  a working tree against `HEAD`, not a bot branch against its base,
  and a finished run's worktree is already cleaned up.
* The inbox parser (`core/src/bots.rs`) follows the runner's formats
  rather than a schema of its own; a format change in the lab needs a
  matching change there.
* Moving the control plane out of `labs/` (a product path or a setting)
  is a later decision, when the bots graduate from the lab.

## ADR-0024 — Sidebar worktree rows follow `git worktree list`

**Date:** 2026-09-24
**Status:** Accepted

Worktree rows used to change only through the app: "Add project"
adopted what `git worktree list` showed at that moment, "New worktree"
added a row, "Delete worktree" dropped one. A worktree created
afterwards in a terminal, by an agent (Claude Code `--worktree`,
subagent isolation) or by the bots lab never showed up, not even after
a restart. A worktree removed outside the app left a row behind that
the in-app delete couldn't clear either: git answers
`is not a working tree`, and `--force` too.

**Decision:** the sidebar runs a discovery poll that keeps each
repository project's rows in step with git
(`ProjectsConfig::sync_worktrees`, driven by
`Sidebar::start_worktree_discovery_poll`).

* **Cadence:** first tick at launch, then every 5 s, the same interval
  as the dirty and git-status polls. One `git worktree list` per
  repository project, plus a stat of each stored path, all on the
  background executor. No file watcher, same as the other pollers.
* **Adding:** a listed worktree gets a row unless it is the primary,
  is prunable (folder deleted by hand, never pruned), or any project
  already tracks the path, whether as its root or as a worktree. Paths
  compare normalised *and* by resolved real path, because git lists
  paths with symlinks resolved and the New-worktree dialog stores what
  was typed. A folder that is gone resolves through its nearest
  existing ancestor, so it still matches its prunable entry.
* **Dropping:** a non-primary row goes only when git no longer lists
  it at all (a prunable entry still counts as listed, for an unplugged
  drive) *and* its folder is confirmed gone. That is the same edit the
  in-app delete makes: the row goes, and its session history stays in
  `projects.json`.
* **Add project:** runs the same sync once, synchronously, instead of
  its own adoption, so the same rules apply. A worktree another
  project already owns, or the new project's own path reached through
  a symlink, is not adopted a second time.
* **Writes:** a tick that changes nothing does not touch disk. A tick
  that does reloads `projects.json` first, the rule AppShell already
  follows, because the sidebar's copy can lag AppShell's session
  writes.
* **In-app delete:** when `git worktree remove` fails and git has
  already forgotten the worktree, the row is dropped without a force
  prompt. A folder still at that path is left alone.

**Consequences:**

* Short-lived agent and bot worktrees show up as rows while they
  exist, then disappear.
* An in-app add or delete that lands during a scan throws that scan
  away (`Sidebar::worktree_edits`). Otherwise a list taken before the
  delete finished would put the deleted row straight back.
* Stored paths stay as git prints them (forward slashes on Windows),
  as the add-time adoption already did. Consumers that need native
  separators convert them, as with the reveal helper (#298).

## ADR-0025 — Read OpenCode's `opencode.db` with `rusqlite` (bundled)

**Date:** 2026-10-30
**Status:** Accepted

OpenCode 1.x stopped writing one JSON file per message under
`storage/.../message/<sid>/` and keeps sessions, messages and message
parts in a WAL-mode SQLite database, `~/.local/share/opencode/opencode.db`.
The reader still walked the old layout, so OpenCode tabs got no
adoption, no status dot, no tokens and no title (#381). Every other
agent CodeScope tails writes plain files; this is the first one that
needs SQLite.

**Decision:** read the database in-process with `rusqlite`, `bundled`
feature, in `codescope-core` (`agents::opencode::db`).

* **Why not the `sqlite3` CLI:** shelling out is how CodeScope talks to
  `git`, but `git` is a prerequisite and `sqlite3` is not: most
  machines don't have it (Windows never ships it). A missing binary
  would silently disable OpenCode support. Spawning a process per
  query would also blow the poll budget below.
* **Why `bundled`:** no system SQLite to find or version-match on any
  of the three platforms; the library is compiled into the binary.
  The readers need WAL and the JSON functions, both in the bundled
  build.
* **Read-only, never blocking:** connections open with
  `SQLITE_OPEN_READ_ONLY` (no create, no URI parsing) and a zero busy
  timeout. `SQLITE_BUSY` / `SQLITE_LOCKED` and a missing database both
  mean "nothing new this tick"; a busy read is retried on the next
  tick, on the same connection. CodeScope never writes database pages.
  It does touch the side files the way any WAL reader does: it records
  read marks in `opencode.db-shm`, and if `-wal` / `-shm` are absent
  (OpenCode not running, its last connection closed) opening the
  database creates them and may run WAL recovery into `-shm`.
* **`data_version` before query:** both the adoption scan (every
  ~350 ms per OpenCode tab) and the session tail (250 ms – 2 s) keep a
  connection open and ask it for `PRAGMA data_version`, which changes
  whenever another connection commits. It reads the WAL-index header,
  not table pages: a few µs. Only a changed value runs the queries.
  File stats were tried first and miss commits: after an automatic
  checkpoint SQLite rewrites the WAL from offset 0, so its length stops
  changing, and on Windows consecutive commits often share an mtime.
  Discovery caches the session list per database path, shared by all
  tabs; each tail keeps its own connection.
* **One stat per tick, for identity only:** each probe also checks that
  `opencode.db` exists and, on Unix, that it is the same inode, and
  reopens if it was replaced. The stat is shared by every tab polled in
  the same tick (50 ms reuse window). On Windows an open connection
  stops OpenCode from deleting or renaming the file (sharing violation,
  error 32). Tails close their connection with their tab, but the
  discovery cache keeps its connection until CodeScope exits, so once
  an OpenCode tab has been open, deleting `opencode.db` (an OpenCode
  reset) fails until CodeScope is closed.
* **Adoption recency:** there is no per-session file to stat, so
  discovery returns the session's `time_updated` and the adoption tick
  compares candidates by it.

**Consequences:**

* `codescope-core` gains its first C dependency (`libsqlite3-sys`
  builds SQLite with the platform C compiler, which the GPUI build
  already requires).
* The reader follows OpenCode's schema (`session`, `message`, `part`
  and the JSON inside `data`), not a published API. A schema change in
  OpenCode reads as "no data" and is logged once (repeats of the same
  error are not printed), not a crash, and needs a matching change in
  `agents::opencode`.
* OpenCode versions older than the database (the JSON-file layout) are
  no longer read; that reader was removed.

## ADR-0026 — Restart Claude tabs onto a new Claude Code build in place

**Date:** 2026-11-17
**Status:** Accepted

A Claude Code update used to mean restarting CodeScope. The native
installer already swaps `~/.local/bin/claude.exe` while tabs still run
it: it renames the in-use image to `claude.exe.old.<ts>.<pid>`, which
Windows allows for a running executable. So the update lands, but every
`claude` that was already running keeps the old build ("Update
installed · Restart to update"). Closing all of CodeScope was the
blunt way to restart them all.

**Decision:** CodeScope restarts the tabs, not itself
(`src/app/claude_update.rs`, `agents::claude::{version, restart}`).

* **Detecting:** every 5 minutes (first check 30 s after launch)
  `claude --version` gives the installed build (20 s timeout). Each
  Claude tab's process reports its own build and `idle`/`busy` status
  in `~/.claude/sessions/<pid>.json`, which adoption already reads. A
  tab is outdated when its build is older. Outdated tabs get a `↑` in
  the tab strip and a "Restart on new Claude version" row in the tab
  menu. While any tab is outdated it is re-read every 15 s.
* **Restarting on its own:** an outdated tab is restarted without
  asking once it is idle, the user hasn't typed into it since their
  last Enter (a draft would be wiped), and it isn't the visible tab of
  a group in a focused window (the screen would redraw under them). A
  first version of this PR asked with a toast button; that was dropped
  as noise — the restart is invisible when done this way. Each tab gets
  one automatic attempt per installed build: a relaunch that comes
  back still outdated (its shell resolves `claude` to another install
  than CodeScope's PATH does) or a `claude` that won't exit is not
  retried every tick. The tab menu can always retry.
* **The sequence:** Ctrl+C (clears a draft, or just shows "press again
  to exit"), then `/exit` + Enter on the empty prompt, which shuts
  Claude Code down cleanly with no double-press timing involved. Then
  `claude --resume <session id>` is typed at the `pwsh -NoExit` prompt
  left behind. Before every keystroke the state is re-read: the
  process must still be under the tab's shell (a failed or empty
  process snapshot aborts, it never reads as "exited"), its pid file
  must still say idle, and the user must not have started typing. A
  session nobody sent a prompt in has an id but no transcript, so it
  gets a plain `claude` instead. "No transcript" requires both a
  missing file and no adoption of that id, so a missed path lookup
  can't swap a conversation for a blank one. The session id must be
  UUID-shaped before it is typed into a shell.
* **Three Ctrl+C instead of `/exit`:** tried first. It needs the
  presses inside Claude Code's double-press window, and a spare one
  can cut an already-running shutdown short.
* **Not installing updates ourselves:** Claude Code's own updater
  already handles the locked binary. Doing the swap ourselves would
  duplicate it and drift from it.
* **Not launching from `versions/<v>`:** running each tab from the
  versioned file would keep `bin/claude.exe` unlocked, but those files
  have no `.exe` extension (pwsh can't run them as a command) and it
  would change the launch path for every agent profile.

**Consequences:**

* A restart from the tab menu wipes a draft prompt, the same as
  pressing Ctrl+C by hand. Automatic restarts skip tabs that may have
  one. "Typed since the last Enter" is conservative: an arrow key
  counts too, so such a tab waits until its next prompt is sent.
* Whatever the idle `claude` owns dies with it: MCP servers come back
  with `--resume`, background shells or dev servers its tools started
  do not. A tab in a modal state that still reports `idle` (a dialog,
  an external editor) gets Ctrl+C and `/exit` typed into that, and the
  restart gives up after 10 s.
* The relaunch uses the registry's `claude` profile, like reopening a
  session, so extra flags the tab was started with are not repeated.
* Relies on undocumented Claude Code details: the pid file's
  `version`/`status` keys and `/exit`. If the keys change, tabs read as
  "not outdated" or "not idle" and are left alone. If `/exit` stops
  exiting, the restart gives up with one error toast per tab and
  build. Nothing is killed by CodeScope either way.

## ADR-0027 — A board on the host drives dispatch

**Date:** 2026-11-25
**Status:** Accepted

A project is a local folder, and work on it starts when the user opens
a tab. To move towards a software factory, work should come from a
board on the host, and CodeScope should carry it out as far as it can
on its own, in tabs the user can open and steer at any time. The terms
below (board, board item, trigger and progress column, dispatch,
phase, round, findings, decision point, needs you, turn, review round,
repair, board protocol) are defined in [GLOSSARY.md](../GLOSSARY.md).

**Decision:** a GitHub Projects board is CodeScope's control panel.
The user moves items into trigger columns; CodeScope dispatches them
and reports progress back on the board. Several people can share one
board, each with their own CodeScope or another tool that follows the
[board protocol](board-protocol.md).

* **Board, not repository, is the intake.** A board is its own
  concept, added by pasting its URL, not a property of a project: one
  board spans several repositories, and one repository can sit on
  several boards. An item finds its project through its repository; a
  project belongs to every repository any of its remotes points to
  (`origin` is often a fork, the issues live on `upstream`). When
  several projects match, the user picks once per board. When none
  does, the item *needs you*: *Clone and start* clones the repository
  as a new project, and the next board read starts the round. A draft issue
  is not dispatched: it has no repository and no timeline that says
  who moved it. It waits, with that reason shown on it in the board
  panel, until a person converts it to an issue and moves it again.
* **Columns.** Two trigger columns, *Research* and *Ready*, are queues
  the user fills. CodeScope moves an item out of the queue into a
  progress column when it starts: *Researching*, *Needs decision*,
  *In progress*, *In review*. *Done* is left to GitHub's built-in
  workflows (item closed, pull request merged), which are on by
  default on a new board. Columns take their roles by name, the way
  the board protocol matches them; a board that no other tool works on
  can map other names in CodeScope's settings. Research is optional: an
  item moved straight to *Ready* skips it. The board panel names every
  role that has no column yet; the user adds it on GitHub, because
  rewriting the options of the status field through the API can
  regenerate their ids.
* **Writing rule.** CodeScope moves an item on its own in two ways
  only: out of a trigger column into the progress column of the round
  a person's move started, and on from the progress column CodeScope
  moved it into (*Researching* to *Needs decision*, *In progress* to
  *In review*), once per round. A person's move into a trigger column
  hands the item to CodeScope again; a move to any other column ends
  CodeScope's moves for that round. A move the user makes through
  CodeScope, such as *Ready* in the needs-you dialog or *Move back to
  Todo* in the item drawer, is the user's own move. An item GitHub has
  moved to *Done* is left alone.
  Setting up a round's worktree can take minutes, so once it is set up
  CodeScope reads the item's column on GitHub again (#560). When a
  person has moved the item out of the trigger column meanwhile, it
  stays there, the session gets no task, and the card says so; the
  worktree stays for the next move. GitHub has no conditional update,
  so a short window remains: a person's move between that read and
  CodeScope's move to the progress column, a second or two in which
  the session gets its task and the item is assigned, is still
  overwritten.
  If a board has the older "Pull request linked to
  issue" workflow on, the board panel warns: it can move *In review*
  back to *In progress*, and CodeScope then leaves it there. GitHub
  shows a board's workflows only to whoever may change them, so only
  they, who can also turn it off, see the warning.
* **Several people, one board.** Each person's CodeScope works only
  for that person. Whatever others need to see lives on GitHub; only
  sessions and worktrees stay local. The assignee says who works on an
  item: on dispatch CodeScope assigns the issue or pull request to its
  user if nobody is, and the agent opens its pull request assigned to
  the user, so another person's tool leaves it alone. It never
  dispatches an item assigned only to others. With several assignees,
  only the tool of the assignee who moved the item starts; a move by
  anyone else waits, with that reason shown. A person runs one tool
  per board: two CodeScopes of the same person (on two computers, or
  an installed and a dev build) would both take the same moves,
  because GitHub shows both as that person. Another tool shares the
  board by following the same rules. The
  [board protocol](board-protocol.md) describes what a tool does to
  share a board: column roles, the assignee, the comment marker (named
  after no tool), draft PR means testing by hand, the linked branch.
  CodeScope reads the results of any tool that writes that marker.
* **Who starts a dispatch.** An automatic dispatch on a person's
  CodeScope starts only when the `ProjectV2ItemStatusChangedEvent` on
  the item's issue or pull request is not `wasAutomated` and either
  names that person as actor, or names someone with write access to
  the repository while the item is assigned to that person alone (a
  lead hands out work by assigning it and moving it to *Ready*). Only
  moves made after the board was added count: an item that already
  sits in a trigger column then waits until it is moved again, or
  started with *Start*. Anything else waits in its column with the
  reason shown; it *needs you* only when a choice of the user's is all
  that is missing, such as which of several projects. A dispatch hands
  issue text to an agent that can push and post as the user; a
  workflow or an outsider must not be able to start one.
  Where who moved the item, or when, is all that keeps it waiting (a
  move by someone else or by a workflow, or one made before the board
  was added or before its column was remapped), its card and the item
  drawer offer *Start*. Start is the user's consent: it counts that
  move, and no later one, as the user's own, so the item is dispatched
  as the user's own move into that column would dispatch it, with the
  same round, dispatch limit, project pick and other holds. It is not
  offered where an own move would not start the item either, such as
  an issue with an open pull request from elsewhere. The item only
  waits; it does not *need you*, and nothing rings for it. Start is
  never offered for a draft issue, an item assigned only to others, or
  a fork's pull request, which has a confirm of its own. So a workflow
  or an outsider still starts nothing: the user's own move or Start
  does.
* **One item, one worktree, two phases.** *Research* ends when the
  agent has written its findings to `.codescope/findings.md` in the
  worktree and the session is idle. CodeScope adds that file to
  `.git/info/exclude`, as it does for attachments, so it neither makes
  the worktree dirty nor ends up in a commit. CodeScope checks that
  the findings have the expected sections, tells the session what is
  missing if they don't, and posts them itself: a comment with a
  marker and a closing *Next step* line, on the issue or, for a pull
  request item, on the PR. Open choices are *decision points* (B1, B2,
  …, each with lettered options and the agent's advice). Posted
  findings move the item to *Needs decision*: the user answers the
  decision points, if there are any, and decides whether it goes to
  *Ready*. For an issue, the *implementation* phase starts with the
  implementation round, which ends when the agent's pull request is
  open; for a pull request item it starts with a review round. It goes
  on through review rounds, and repairs on a pull request the dispatch
  opened, until the pull request is merged or closed. Moving an item
  to *Ready* after research starts the next round in the same session,
  resumed if its tab was closed. A new session starts in the same
  worktree from the findings when the session is lost, or when the
  user chose a different CLI for implementation. That holds for Claude
  Code and Codex. The dispatch keeps the session each round was handed
  to. The round is typed where its agent waits for a prompt. When the
  agent quit, the round is typed with its resume line
  (`claude --resume <id>`, `codex resume <id>`) at the shell it left.
  When the tab was closed, the session is reopened in a new tab. A
  session is lost when its transcript is gone. Other CLIs start a new
  session. Repairs and forwarded comments reach the session the same
  way.
* **What a move starts.** A pull request item that one of the user's
  dispatches opened starts nothing in either trigger column: that
  dispatch already works on it, and its issue is the item to move.
  Otherwise a move into *Research* starts the research round, on an
  issue or a pull request, and a move into *Ready* starts the round
  that fits the item:
  * an issue without an open pull request: the *implementation round*
    (`implement`), which ends when the agent's pull request is open;
  * an issue whose open pull request this dispatch opened, or a pull
    request item that no dispatch of the user's opened: a *review
    round* (`address-review`) on that pull request, which ends when
    the agent has handled the review and its session is idle: it has
    pushed, replied in the review threads it handles, or written a
    reply to `.codescope/reply.md`, which CodeScope excludes from git
    as it does the findings; when the round ends, CodeScope posts that
    reply on the pull request, with the marker, and removes the file;
  * an issue with an open pull request from elsewhere: nothing starts,
    and the item waits with that pull request shown until it is moved
    again. To work on that pull request, a person adds it to the board
    and moves it to *Ready*.

  Both rounds move the item to *In progress* when they start, and on
  to *In review* once their pull request is ready: when the round ends
  with a ready pull request, or when its draft is marked ready later,
  by anyone. That is the round's one move on. A round that stops
  without its result (findings, a pull request, a push, a reply)
  leaves its session idle, and the dispatch *needs you* until the user
  steers it in the tab. Each stop rings once. A research round whose
  tab is closed without findings needs you too; that rings only when
  the stop before it didn't, so closing the tab after a ring stays
  quiet.
* **Answers.** The needs-you dialog shows decision points as choices
  with the advice selected. The answer is posted as a comment where
  the findings are ("B1 A, B2 B"), and the dialog can move the item to
  *Ready* afterwards. A conversation comment there after the findings,
  by anyone with write access to the repository, is an answer too, so
  a designer or a teammate can answer from GitHub. The findings and
  the answers reach the session with the prompt of the round that
  *Ready* starts, which lists each answer and who gave it. While the
  item waits in *Needs decision* the session gets nothing, so it does
  not start implementing before *Ready*. Comments by others start
  nothing, and CodeScope doesn't show their text, since it comes from
  outside the repository. The item drawer counts the ones on the issue
  or pull request since the round started ("2 comments by others") and
  links to the first of them on GitHub.
* **Manual testing decides what comes after the PR.** When the agent
  could test everything automatically, it opens a ready pull request
  and the item moves to *In review*. When something needs testing by
  hand (UI, another OS), it opens a draft with a test instruction in
  the body; the item stays in *In progress* and needs the user. *Ready
  for review* in the item drawer marks the PR ready; the item then
  moves to *In review* as it does for any draft marked ready. When
  CodeScope moves an item on to *In review*, it asks the reviewers from
  the project's settings to review the pull request the dispatch
  opened: people by login, and teams as `org/team` of the organisation
  that owns the repository, since GitHub would take a team of another
  one for the owner's team of the same name. The pull request's author
  is never asked; GitHub refuses that. That happens each time a round
  moves it there, so a review round asks them again, the way GitHub's
  *Re-request review* does. A person who moves the item there asks whom
  they like.
* **Turn.** Every dispatched item shows whose turn it is and since
  when, worked out from what is on GitHub alone, so it is the same on
  every teammate's screen: an agent (and whose), CI, a person (*you*,
  or a GitHub login), the reviewers, or nobody. *Needs you* adds what
  only the user's own CodeScope knows, such as a session waiting for
  input, so it shows only to them. The board panel filters on *Mine*,
  *All* or *Needs you*, and the *Board* button and the status bar
  count what needs the user on every board; the toast and the bell
  fire only for the user's own dispatches.
* **Branch and link.** The branch is `<number>-<slug>`, the `gh issue
  develop` default. Research uses it as a local branch. When
  implementation starts, CodeScope creates it on GitHub as a linked
  branch on the same commit
  (`createLinkedBranch`), so the PR links to the issue and merging it
  into the default branch closes the issue. GitHub ignores the link
  and `Closes #N` for a pull request into any other branch, so a
  stacked pull request leaves its issue open, and the item waits in
  *In review* until a person closes it. The worktree row in
  `projects.json` also records the item, so CodeScope knows the link
  without a query and after GitHub drops the branch link once the PR
  exists. A pull request item is worked on in a worktree on its own
  branch.
* **Skills, not prompt files.** Each round (the research round, the
  implementation round, a review round, a repair) runs a skill, named
  per project and by default
  `research`, `implement`, `address-review` and `repair`, in the open
  Agent Skills format (`SKILL.md`) that Claude Code, Codex, Gemini CLI,
  OpenCode and Copilot read. The agent finds it the way it finds any
  skill: in the worktree's repository skills, or in the user's
  personal skills for repositories that are not the user's to commit
  to. Without one, CodeScope's built-in prompt runs. A team shares how
  it researches and implements through its skills, whichever tool
  starts the session. CodeScope always appends its own handover rules
  (where the findings go, the decision-point format, when to open a
  draft, `Closes #N` and the user as assignee in the pull request, and
  no comments of the agent's own on the issue or the pull request,
  because CodeScope posts what a round produces; in a review round
  the agent may reply in the review threads it handles, and writes any
  other reply to `.codescope/reply.md`, as it does its answer to a
  forwarded comment), so a skill describes the work
  and cannot break the handover.
  CodeScope sets no agent per phase: agent definitions in the
  repository (such as `.claude/agents/`) reach the session through the
  worktree, as skills do, so a skill can hand work to them. The CLI
  per phase stays local, because it depends on what the user has
  installed: a project can set one CLI for research and one for
  implementation, which also runs the review rounds and the repairs,
  and each defaults to the project's agent. A round keeps the agent it
  started with, so a changed setting applies from the next round. A
  handover passes over a tab started with another agent once nothing
  works or waits there, so the first round of a phase with another CLI
  starts a new session in the same worktree, from the findings, and the
  earlier session stays as it is. While that tab still works, the round
  waits for it; a CLI whose turns CodeScope can't read counts as working
  until its tab is closed.
* **Setup command.** A worktree the dispatch creates first runs the
  repository's setup script, before the session gets its task:
  `.codescope/setup.ps1` on Windows (with PowerShell) and
  `.codescope/setup.sh` on macOS and Linux, one per OS so each is
  written for its own shell. The script comes from the remote's default
  branch, never from the item's branch, so a pull request cannot change
  what runs; a link there is refused. A copy of it runs from
  `.codescope/` in the worktree, so it finds the worktree next to
  itself, with `CODESCOPE_PROJECT` and `CODESCOPE_WORKTREE` set, and
  its output goes to `.codescope/setup.log`; both stay out of git like
  the handover files. PowerShell runs it with
  `$ErrorActionPreference = 'Stop'` and
  `$PSNativeCommandUseErrorActionPreference`, so pwsh 7.4 and later
  stop at the first failing command or program; Windows PowerShell 5.1
  and older pwsh stop at a failing command, but see a failing program
  only when it is the last to run. A script without a shebang runs
  with `sh -e`; one with a shebang decides that itself. What the script
  makes should be ignored by git, or cleanup keeps the worktree for it.
  A setup that fails, or runs longer than 30 minutes, stops the round,
  with its exit and the end of its log on the card; the worktree stays,
  and the next move runs the setup again. A worktree that already ran
  the same script successfully at the same commit doesn't run it again.
  A reused worktree is first brought up to what was just fetched,
  unless it has changes of its own, which it keeps. A repository
  without a script can get a setup command in the project's settings
  instead. It runs the same way, but only in that user's CodeScope, and
  runs again once it changes. When the default branch has a script, the
  script runs and the command doesn't, so one user's command never
  replaces a team's setup.
* **Project settings.** *Project settings…* in a repository project's
  context menu holds what one user's CodeScope sets for that project:
  the setup command, the CLI per phase, the name of each round's skill
  and the reviewers. The CLIs to choose from are the agents CodeScope
  can hand a task to; one that is gone, or can no longer be handed a
  task, runs the project's agent. They live in `projects.json` with the
  project, not in the repository: the CLIs depend on what the user has
  installed, and the reviewers are whom this user asks. A build from
  before these settings drops them when it saves that file. The dialog
  refuses a name that isn't a skill name (lowercase letters, digits and
  single hyphens), or a reviewer that isn't a GitHub login or
  `org/team`; such a value written into `projects.json` by hand gets
  the default, or is left out.
* **Skills come from the item's branch.** The agent loads skills and
  `CLAUDE.md` from the worktree, so a branch can change them for its
  own dispatch. A pull request item from a fork therefore needs the
  user before it is dispatched.
* **Polling, not push.** Each board is read every 30 s while the app
  runs, panel open or not, with a hand-written `gh api graphql` query
  (about 1 point per 100 items). The latest comments, mergeability and
  check status are read only for dispatched items: asking them for
  every item makes the query several times as expensive.
  `gh project item-list` fetches every field value
  and costs about 101 points per 100 items, so polling it once a
  minute would exceed the 5,000-point hourly limit. There is no push
  for a desktop app: the `projects_v2_item` webhook is organisation
  only, in preview, and needs a public URL. Triggers made while
  CodeScope is closed are dispatched at the next launch.
* **Limits and attention.** At most three of a user's dispatches run at
  once (a setting); the rest wait in their trigger column. The existing OS
  toast (`idle_notifier`) and an entry in the in-app bell fire when
  findings are ready, when a dispatch *needs you*, and when a session
  waits, or may be waiting, on the user. Each of the three can be
  turned off in *Settings → Boards* (`notify`). A choice before a round
  can start rings once per move. `notify_rust` cannot route a click on
  a Windows toast, so the bell entry is what opens the tab, or, while
  there is no tab yet or no more, the item's card on the board.
  Claude Code writes a question or a permission prompt to its transcript only once
  it is answered, so while it waits the session reads as busy, not as
  in a pending tool call, and its transcript cannot tell it apart from
  a long tool call, a long think or a subagent at work
  (`agents::claude::telemetry`, `agents::codex::telemetry`). The board
  reads a session mid-turn in this order (`board::attention`, #530):

  1. A Claude Code session's terminal title, from the same watch the
     bell keeps
     ([ADR-0028](#adr-0028--claude-codes-terminal-title-tells-when-it-waits-on-the-user)),
     so the two can't disagree. While it spins the session works, a
     subagent or a long tool call included, and nothing rings. Once it
     has said `✳` for 2 s of a turn that goes on, the session *is
     waiting*, and its card and the bell say so at once. The tab's own
     *Needs attention* raises the OS notification for that stop, so
     the board adds only its bell entry.
  2. When the title says nothing about the turn, a write to one of the
     session's subagent transcripts
     (`<session-id>/subagents/agent-*.jsonl`) is something new, as a
     write to its own transcript is. That covers a terminal without
     the title (tmux, screen, zellij,
     `CLAUDE_CODE_DISABLE_TERMINAL_TITLE`), and a background subagent
     that works on after the main turn ended: the title then says `✳`
     and isn't read (#284). Claude Code v2.1.332 runs every subagent
     in the background, so this is the case of #530.
  3. A session that has gone three minutes mid-turn with nothing new
     *may be waiting*. This is the rule for other CLIs, and for a
     Claude Code session without a title to read.

  The permission mode comes from the phase's agent profile; CodeScope
  does not override it.
* **Repair.** On a red check, a merge conflict, or a base branch the
  pull request must catch up with, CodeScope sends the repair skill
  into the session. A repair handles only that and leaves review
  comments alone. At most two attempts in a row; a comment by someone
  else with write access starts the count again. The session stops and
  the dispatch *needs you* when a conflict involves a functional
  choice, or when the
  failure does not come from its branch (the base is red too, a flaky
  test). Repairs run only while the pull request has no submitted
  review, because a push after a review invalidates approvals.
* **After review.** Review comments are the user's to handle in the
  tab, or to hand back by moving the item to *Ready*, which starts a
  review round in the same session; it repairs whatever is red or
  conflicting as well. Until the first review is submitted, a
  conversation comment on the agent's pull request by someone else
  with write access is sent into the session. After that, every
  comment waits for *Ready*, because a push after a review invalidates
  approvals. "Someone else" leaves out the user: the agent posts as
  them, and they steer their own session in its tab. Repairs and
  forwarded comments are only for the pull request the dispatch
  opened: a pull request item that no dispatch of the user's opened is
  worked on only in the rounds a person's move starts.
* **Cleanup.** Once the pull request is merged, or the issue is closed
  without that, and no tab on the worktree works or holds typed text:
  its tabs close, so the session goes to the history
  ([ADR-0015](#adr-0015--closed-session-retention-policy-100-per-worktree-90-day-ttl)),
  and the worktree and its local branch are removed. That happens only
  when nothing there is its own: no uncommitted changes, and no commits,
  on the branch or where the worktree stands, that neither the merged
  head nor the remote's default branch holds. Otherwise nothing is
  removed, and the row is marked with the reason. The branch CodeScope
  linked on GitHub goes too while nothing was pushed to it; once
  something was, it is left to the pull request. When GitHub refuses
  that, the toast says the branch stays there. A worktree the user
  removes by hand keeps both branches, as any removed worktree does.
  When git refuses the removal, the card says why and the tabs are not
  closed again. Moved by the user to a column that is not a trigger
  column: no round starts, nothing more is sent into the session and
  nothing is removed; what the round already produced is still
  posted. CodeScope never stops an agent that is working. A tab running
  a program whose turns CodeScope can't read, such as an agent CLI
  without telemetry, counts as working until the user closes it; the
  card asks for that.
* **GitHub first, other hosts behind one seam.** The first version
  supports GitHub through `gh` only. Board access (read a board, move
  an item, link an item to a branch) sits behind one seam that does
  not assume GitHub's *Done* workflow, linked branches, or a status
  field with option ids. Gitea 28 and later has a REST API for boards
  at repository, organisation and user level
  ([release notes](https://blog.gitea.com/release-of-28.0.0/)).
  Forgejo has no board API in a release yet. GitLab CE boards are
  label lists. Gitea became the second host in
  [ADR-0029](#adr-0029--gitea-is-a-second-board-host-through-tea).

**Consequences:**

* CodeScope writes to GitHub for the first time: statuses, assignees,
  linked branches, findings, answers to decision points, the comment
  that reports a pull request, a review round's reply on the pull
  request, marking a draft ready, and asking the reviewers. Pull
  requests and pushes come from the agent, so implementation needs an
  agent that can run `gh`; research works with any agent that can
  write a file.
* A repository's skills steer every dispatch on it, for everyone on
  the board, whichever tool starts the session.
* Tools share a board safely as long as each follows the board
  protocol, so working together with another tool starts with
  agreeing on it.
* Linked branches are in public preview. If they change, the worktree
  row still holds the link, and the pull request says `Closes #N`
  anyway, which other hosts understand as well. Either way only a
  merge into the default branch closes the issue.
* Every added board costs one GraphQL call per 30 s for as long as the
  app runs.
* The Bots inbox
  ([ADR-0023](#adr-0023--bots-inbox-is-a-read-only-view-of-the-lab-control-plane))
  stays as it is and is not part of this; a bot that takes board items
  would be a decision of its own.
* Screens are designed before any of this is built.

## ADR-0028 — Claude Code's terminal title tells when it waits on the user

**Date:** 2026-11-28
**Status:** Accepted

CodeScope reads a session's activity from its transcript. Claude Code
(v2.1.332) doesn't always write a question to its transcript before it
is answered: seen in auto mode after a tool call, the transcript stops
at an `api-request` line, so the session reads as busy for as long as
the question is open (#505). And every tool call is a pending tool
call there, so the bell's *Needs attention* rang for a build running in
a background tab, but not for that question.

**Decision:** for a Claude Code tab, its terminal title decides a turn
that its transcript says goes on (`agents::claude::title`,
`apply_activity_notifications`).

* Claude Code leads its title with `◐`/`◑` while it works, a running
  tool included, and with `✳` once it stops: at the end of a turn, at a
  question, at a permission prompt.
* A busy session or a pending tool call whose title has said `✳` for
  2 s of that turn waits on the user: the bell's *Needs attention*
  rings for it, and while CodeScope isn't the active window an OS
  notification does too. While the title spins it works, and nothing
  rings. The 2 s pass over the end of a turn whose transcript hasn't
  been read yet. They count from when the turn goes on, so a prompt
  sent while `✳` is still up doesn't ring.
* A question the transcript does have (the idle of #293) waits on the
  user the same way, so both kinds ring alike. Its dot stays idle.
* The title counts once it has spun in that session: inside tmux,
  screen or zellij Claude Code leads with `✳` while it works too. It
  doesn't count while only background agents work after the turn
  ended (#284).
* Other agents, and a title without one of these glyphs, keep the
  transcript's state. Only their end of turn raises an OS
  notification, because their pending tool call is every tool call.

**Alternatives:**

* *OSC 7501*, Claude Code's program-status sequence
  (`state=working|blocked|…`): Claude Code sends it only to a terminal
  that answers `OSC 7501 ; ?`. Under Windows' ConPTY that answer never
  reaches it (`programStatus=no (probe: no reply to OSC 7501 ; ?)` in
  its debug log), while CSI and DCS answers do.
* *BEL:* with `preferredNotifChannel` at its default `auto`, Claude
  Code sends nothing to a terminal it doesn't know. Changing that
  setting is the user's, not CodeScope's, and `terminal_bell` would
  ring at the end of every turn too.
* *Busy with nothing new for some minutes*, like the board's *may be
  waiting*: rings for every long build or long think, and minutes late.
* *Reading the screen* for "Do you want to proceed?": text that changes
  with Claude Code's releases.

**Consequences:**

* Relies on undocumented Claude Code details: the glyphs, and that it
  titles its terminal at all (`CLAUDE_CODE_DISABLE_TERMINAL_TITLE`
  turns that off). If they change, the title reads as unknown and the
  bell falls back to the transcript: a question it doesn't have rings
  nothing again, and every tool call rings.
* *Needs attention* rings 2 s later than before for a permission
  prompt.
* A question the transcript doesn't have still shows a busy dot.
* The board reads the same watch (ADR-0027, #530): a dispatched
  session whose title stopped mid-turn *is waiting* at once, and one
  whose title spins isn't, however long its transcript stays quiet.
  Its three-minute rule is left for sessions without a title to read.

## ADR-0029 — Gitea is a second board host, through `tea`

**Date:** 2026-11-29
**Status:** Accepted; the transport (B1) is superseded by
[ADR-0036](#adr-0036--gitea-is-reached-through-gt-not-the-archived-tea):
CodeScope and the agent reach Gitea through `gt`, not `tea`. The rest
holds.

ADR-0027 put board access behind one seam so a second host could
follow GitHub. Gitea 28 has a REST API for project boards at
repository, organisation and user level; the research for #522 read
Gitea 28.4.0 and `tea` 0.16.0 to see what it gives and what it lacks.
The decision points of that research (B1 to B5) were answered A.

**Decision:** a Gitea 28 board is a board CodeScope dispatches from,
through the `BoardHost` seam (`board::host`) and its Gitea adapter
(`board::gitea`).

* **Sign-in (B1).** CodeScope calls the API with `tea api --login
  <name>`, one process per call, as it calls `gh api` for GitHub. The
  user signs in with `tea login add`; the board's settings keep the
  login's name, URL and user (`BoardSettings.tea`), never a token. A
  pasted board URL belongs to the login whose URL it starts with. The
  agent works with the same login: `tea pr create --login <name>`, and
  `tea api` for comments, reviews and permissions.
* **Who moved an item (B2).** Gitea's timeline says who moved an item
  on which board and when (`project_board`), not into which column. A
  move is the newest `project_board` comment on that board, into the
  column the board read finds the item in. There is none while the
  item is in the board's default column, where Gitea puts items
  without a comment, or when a `project` comment (put on or taken off
  the board) is newer. Gitea 29's workflows will post their moves as
  the person who triggered them, so on 29 and later every move counts
  as a workflow's and starts nothing.
* **Write access (B3).** Gitea tells only repository admins what
  another user may do. Its refusal is an unknown, so a teammate's move
  waits as *access unknown*, and their answers and comments are not
  read, unless the user is an admin of the repository.
* **Done (B4).** Gitea 28 moves nothing to Done; a person does. The
  panel says so, and cleanup goes by the item's state, as it does on
  GitHub.
* **Versions (B5).** Gitea 28.0 and later. Forgejo, which has no API
  for columns, and Gitea before 28 are refused with that reason.
* **Ids.** A board is its API path (`orgs/<org>/projects/<id>`), an
  item the API URL of its issue on that board, an issue or pull
  request its web URL. A repository is `host/owner/name`, so a project
  is found by a remote on that host whose path ends in `owner/name`.
* **Times.** Gitea writes times in its own zone; the adapter turns
  every one into UTC, or comparing them as text fails.
* **Pull requests.** A draft is a title that starts with `WIP:` or
  `[WIP]`; *mark ready* takes that off. Gitea says "not mergeable"
  for every draft and while it checks, so that is a conflict only on a
  pull request that is no draft and was not touched for two minutes.
  Checks are the commit's combined status. *Behind* is never set:
  Gitea shows the branch protection that asks for it to admins only.
  Gitea links no branch to an issue, so the worktree row is the only
  link, and `Closes #N` closes the issue on a merge into any branch.

**Alternatives:**

* *`reqwest` in-process with the token from `tea`'s `config.yml`*
  (B1 B): faster, but needs a YAML parser and the system's
  certificates, and fails for OAuth logins. It can replace the
  transport later without touching the seam.
* *A token of CodeScope's own in the OS credential store* (B1 C): a
  second sign-in, and the agent still needs `tea`.
* *Count a move only when CodeScope saw the item outside that column
  first* (B2 B): safer against silent moves, but a move made while
  CodeScope was closed would never start, unlike on GitHub.
* *Wait until Gitea names the column in the timeline* (B2 C): a small
  upstream change, but Gitea support would wait for a release with it.
* *A list of trusted logins per board* (B3 B), and *anyone who can be
  assigned* (B3 C), which in an organisation includes teams that can
  only read.
* *CodeScope moves its items to Done* (B4 B): a third kind of move in
  the writing rule, for one host.

**Consequences:**

* A Gitea board costs one call per column (per 50 items) every 30 s,
  plus a timeline read per item in a trigger column and about four
  calls per dispatched pull request, each a `tea` process.
* On Gitea 29 nothing dispatches until CodeScope reads its project
  workflows and holds only moves into columns a workflow fills.
* A pull request from a fork can't be pushed to: forks are matched for
  github.com remotes only.
* None of this was run against a live Gitea yet; the adapter is tested
  against recorded API shapes from the 28.4.0 source.

## ADR-0030 — Dev builds carry line tables, dependencies no debug info

**Date:** 2026-11-29
**Status:** Accepted

Every dispatch worktree builds its own `target`, and with the default
dev profile (`debug = 2` for every crate) a debug build of this
repository took 8 to 9 GB. Three parallel dispatches with their live
tests filled drive D: and broke dispatch starts and builds (#549,
#550). Half of each target was debug info: `libgpui` alone is 220 MB
with it and 45 MB without, and the incremental caches of the three
workspace crates are full of it too.

**Decision:** `[profile.dev]` has `debug = "line-tables-only"`, and
`[profile.dev.package."*"]` has `debug = false`. Incremental builds
stay on.

Measured on Windows (#550), `cargo build --bin codescope` plus
`cargo test --workspace --no-run` from an empty target:

| Dev profile | Cold time | Size | Rebuild after an edit in `src/` / `core/` |
|---|---|---|---|
| `debug = 2` everywhere | 6:46 | 5.7 GB | 16 s / 79 s |
| This decision | 5:10 | 2.8 GB | 10 s / 60 s |
| `debug = false` everywhere | 5:00 | 2.6 GB | 13 s / 59 s |

**Alternatives:**

* *No debug info at all:* 0.2 GB smaller, but a panic's backtrace loses
  the file and line in our own code.
* *Full debug info in the workspace only:* 3.7 GB.
* *No incremental builds:* saves another 0.9 GB per worktree after a
  cold build, and more as the caches grow, but a rebuild after an edit
  takes 30 to 50 s longer, and a dispatch session builds 5 to 13 times.
* *sccache:* each worktree still holds its own copy of every rlib, so
  it can't shrink `target`; it only saves time.
* *One shared `build.build-dir`:* cargo locks it per build, so parallel
  dispatches would wait for each other.

**Consequences:**

* A debugger shows no local variables. A backtrace keeps file and line
  for our own frames, and for generic code that our crates instantiate;
  code compiled inside a dependency shows its name only. Release and
  `dist` builds have profiles of their own and don't change.
* A `CARGO_PROFILE_DEV_*` variable or `--config profile…` on one
  command gives the crates new hashes, so cargo builds them again next
  to the first copy. `CLAUDE.md` says to leave the profile to
  `Cargo.toml`.

## ADR-0031 — Settings keeps per-agent overrides beside the profiles

**Date:** 2026-11-29
**Status:** Accepted

ADR-0027 leaves a round's permission mode to the phase's agent profile,
but nothing in CodeScope could set it (#529). `settings.agents` held
whole `AgentProfile`s that replaced every built-in profile as soon as
it held one, so passing `--permission-mode` meant writing out all six,
and a fix to a built-in profile no longer reached that user. A resume
never got `newSessionArgs`, so a resumed session lost the flag.

**Decision:** *Settings → Agents* writes what the user changes per
agent id to a root key of its own, `agentOverrides`
(`{ "<id>": { "args": [...], "permissionMode": "<mode>" } }`), and
`AgentRegistry::from_settings` lays it over the profiles.

* `agents` merges by id: a profile with a built-in id replaces that
  built-in, one with a new id is a custom agent next to them. An old
  full list loads to the same profiles.
* An override becomes the profile's `launch_args`: its `args`, then
  `--permission-mode <mode>` when the profile's program is Claude Code.
  Both command builders append `launch_args`, after the resume tokens
  and the id on a resume, so every launch site carries them.
* `newSessionArgs` stays new-session-only: a custom agent's init
  arguments must not reach a resume.
* An `isDefault` flag in the user's own `agents` list beats a
  `defaultAgent` that the list leaves out, which is what an older
  build did when the list replaced the built-ins. Picking a default in
  the dialog clears the other flags in that list.
* *Not set* passes no flag, so Claude Code's own `defaultMode` applies.
  The chips offer `default`, `acceptEdits`, `auto`, `plan` and
  `bypassPermissions`; Claude Code 2.1.332 lists `manual` and `dontAsk`
  too, and still takes `default`.

**Alternatives:**

* *Partial entries in `agents`* (only `id` and the changed fields):
  one list, but an older build can't parse such an entry, starts on
  default settings without its boards, and `Settings::update` then
  refuses to save. The dogfood slot runs builds from branches that can
  be older than the file they read.
* *The overrides written onto the profiles in `agents`*: that pins
  every other field of a built-in profile again, and an older build
  drops a field it doesn't know from a nested profile when it saves
  anything; only the root, the boards and `notify` keep unknown keys.
  `launchArgs` is a profile field for a hand-written profile; the
  dialog never writes it.
* *Reading the mode back out of free-text arguments*: fragile, and
  can't tell *Not set* from a mode the user typed.

**Consequences:**

* A hand-written list that names only some agents now shows the
  built-in ones it left out as well.
* A list that still repeats `--permission-mode` and a mode picked in
  Settings give Claude Code the flag twice; the guide says to remove
  the list.
* The extra arguments are typed into the shell as they are, so quotes
  follow the shell's rules (PowerShell on Windows, `sh` elsewhere).

## ADR-0032 — Status bar shows Claude plan usage from the CLI's OAuth endpoint

**Date:** 2026-11-18
**Status:** Accepted

The status bar gains three segments: the active tab's project name, the
Claude plan windows (5-hour session, 7-day week, and the monthly extra
usage when it is enabled), and CodeScope's own memory. They sit next to
the context-window readout that was already there. The idea and the
first implementation come from a fork, `mhensen/CodeScope` (branch
`feat/status-bar-usage`). That branch also had a tokens-per-second
readout, which was left out (it was wrong in live sessions, see below),
and two sidebar rows that launch Claude with
`--dangerously-skip-permissions`, which auto mode makes unnecessary.

The plan windows are the only segment that talks to the network. Plan
limits are counted server-side and include use from other machines and
claude.ai, so the local transcripts cannot produce them.

**Decision:** `codescope_core::usage` reads the OAuth access token
that Claude Code keeps in `~/.claude/.credentials.json` (honouring
`CLAUDE_CONFIG_DIR`) and calls `GET https://api.anthropic.com/api/oauth/usage`,
the endpoint behind the CLI's own `/usage` view, every 2 minutes on the
background executor.

* **Read-only token use:** the token is never refreshed or written. An
  expired one (`expiresAt` in the past) skips the call; Claude Code
  refreshes it on its next run. The token goes only to
  `api.anthropic.com`, which already receives it from the CLI.
* **Tolerant of an undocumented API:** every field is optional. A
  missing or reshaped window hides that window; a body that is not a
  JSON object hides the whole cluster. Errors are logged once per
  distinct message, not every poll.
* **No stale numbers:** a failed poll keeps the last good reading, so
  a blip does not make the segment flicker. A reading that has not been
  refreshed for 10 minutes is dropped instead of being shown as
  current.
* **No tokens per second:** the fork timed each assistant entry from
  the entry before it. Claude Code writes one reply as one entry per
  content block, each repeating the reply's final `output_tokens`, and
  can run a tool while the rest of the reply streams, so a tool result
  lands between two blocks of one reply. On a real session that read a
  median of 200 t/s with spikes past 3000. Timing per reply
  (`message.id`) from the request fixes it (95 t/s median), but needs
  extra state carried across polls in the Claude parser. The plan and
  context windows matter more, so the rate was dropped for now.

**Consequences:**

* On macOS Claude Code keeps its credentials in the login Keychain,
  not in the file, so the plan windows stay hidden there. Reading the
  Keychain was left out.
* API-key users and machines without a Claude login see no plan
  windows; the rest of the status bar is unaffected.
* An endpoint change reads as "no plan windows" plus one log line, not
  a crash, and needs a matching change in `usage`.
* `codescope-core` depends on `reqwest` (blocking, rustls). The
  binary crate already used it with the same features, so no new crate
  enters the lockfile.

## ADR-0033 — A project's dispatches can take turns in a pool of worktrees

**Date:** 2026-11-30
**Status:** Superseded in part by ADR-0038

ADR-0027 gives every dispatch a new worktree of its own and removes it
at cleanup. In a repository whose build takes many minutes from
nothing, every round then starts cold, and the build output of all
those worktrees fills the disk (#578). A project can now keep a pool
of worktrees instead; the answers to the research on #578 (B1–B7)
settle how it behaves.

**Decision:** *Project settings…* chooses per project between *A new
worktree per item*, the default, and *A pool of N* (`dispatch.pool` in
`projects.json`).

* **Made when needed:** a round that finds no free pool worktree makes
  `pool-<n>` under the worktree root, while there are fewer than N.
  N starts at the dispatch limit; the two are separate, so a round
  needs a place under the limit and a free pool worktree, and the card
  says which one it waits for (*Waits for a free worktree*).
* **Choosing:** a round takes the worktree its item holds; else the
  free one its item held last, so its session goes on; else the free
  one with the lowest number; else a new one. A pool worktree is free
  once no round of its holder runs (the holder no longer counts
  towards the dispatch limit, so a draft for testing by hand keeps it),
  every tab on it is free and the last poll saw no uncommitted
  changes. A worktree is freed after each round, not after the merge.
* **Every tab on a pool worktree belongs to the item that holds it.**
  Taking it closes the last holder's tabs first, so the path-keyed code
  for tabs, sessions and telemetry stays as it is. A session resumes
  only in the folder it ran in, because agents keep their transcripts
  per folder.
* **Hand-over:** the worktree must have no uncommitted changes or
  untracked files (B4: it stays with its item otherwise). The last
  holder's findings go aside under the common git dir, the handover
  files go, and the new item's local branch is checked out as it is,
  or a new branch made from the default branch; then `git clean -fd`.
  What git ignores, such as `target`, stays.
* **The record of an item whose pool worktree went to another item is
  parked** on its project (`parked` in `projects.json`) with its branch
  and the number of the worktree it left. The worktree row keeps
  meaning "the item this worktree holds", so projects without a pool
  write `projects.json` exactly as before. A repair or forwarded
  comment for a parked item takes a pool worktree back first.
* **Setup:** a pool worktree's stamp is the setup script (or command)
  plus the ids, at `HEAD`, of the files and folders named under *Set
  up again when these change* (B2). The next item in a warm worktree
  runs no setup. The script gets `CODESCOPE_POOL_INDEX` (B1).
* **Cleanup:** an ended item's branch goes and its pool worktree
  stays, detached, for the next item. A parked item only loses its
  branch.

**Consequences:**

* The research also suggested moving every record into one list on
  the project. Parking only the records that lost their worktree does
  the same with a smaller change, and an older build that reads a
  project without a pool sees nothing new.
* Worktrees made by hand stay out of the pool. Adding existing
  worktrees to the pool, prepare and release hooks, and sharing
  worktrees with another tool's slot tooling (B8–B11) were left for a
  later change.
* A smaller N removes nothing: the pool only takes the lowest numbers
  from then on, and a worktree above N stays on disk until it is
  removed by hand.
* Switching a project to a pool leaves the worktrees of running
  dispatches as they are until those items are cleaned up.

## ADR-0034 — The update check reads github.com's release redirect, not the API

**Date:** 2026-11-30
**Status:** Accepted

On the morning v0.9.0 came out, the installed v0.8.1 reported that its
update check failed with a 403 (#577). The check listed releases through
`self_update`'s `ReleaseList`, which asks `api.github.com` without a
token. Calls without a token share 60 per hour per IP address, so other
people behind the same NAT had used them up. Each check cost 2 of them
(42 releases, 30 per page), the download through the API's asset URL
cost another, and `self_update` drops the response headers, so CodeScope
could not tell when the limit would lift. It tried again 3 hours later.

**Decision:** `codescope_core::update_check` asks GitHub through its own
`reqwest` client, website first:

* **Website route:** `GET github.com/<owner>/<repo>/releases/latest`
  without following the redirect gives the newest stable tag in its
  `Location`. A `HEAD` on `releases/download/<tag>/<archive>` tells
  whether this platform's archive is published (a redirect) or not yet
  (404). Neither counts against the API's limit. The archive name comes
  from the tag, because `dist-manifest.json` lists only cargo-dist's
  tarballs, not the Windows zip.
* **API fallback:** when the website route fails, the API's
  `releases/latest` (1 call) answers instead. A 403 or 429 with
  `X-RateLimit-Remaining: 0` or `Retry-After` becomes a rate limit with
  the second it lifts; with both routes limited, the earliest wins.
* **Download from the website:** `ReleaseInfo::archive_url` is the
  `releases/download` URL, so an install does not touch the API either.
* **Retry after the reset:** the poll thread waits a minute past the
  reset, at most the usual 3 hours, and the toast says *Trying again at
  09:46.* *Check for updates* in the command palette wakes the thread at
  once.
* `self_update` stays in the binary crate for `Extract` and
  `self_replace`; detection no longer uses it.

`gh auth token` would have raised the API limit to 5000 per hour, but
only where `gh` is signed in, and it would put the user's token in the
updater. The website route needs neither.

**Consequences:**

* Pre-release builds compare against the newest stable release only:
  `releases/latest` skips pre-releases. No pre-release has been published
  since `v0.3.0-rc.14`; bring back the full list for pre-release builds
  if that changes.
* The check depends on the website's URLs, which are not a versioned
  API. If the redirect changes, the API fallback keeps updates working,
  and `update.log` names the route each check took and why the website
  failed.
* GitHub also limits requests to github.com without sign-in, with
  unpublished numbers. That is a different budget from the API's 60, a
  check sends at most two requests to it, and a `Retry-After` from it is
  read like the API's headers.

## ADR-0035 — A dispatch's tab starts hidden; a hidden tab stays in its group

**Date:** 2026-11-30
**Status:** Accepted

Each dispatch opened its session in a tab of the focused group, so three
rounds at once filled the tab strip next to your own work. Closing such a
tab was the only way to clear the strip, and closing ends the agent and
the round with it (#579).

**Decision:** a tab can be out of view while its terminal runs on.

* `Tab::hidden` is a flag on a tab that stays in its `Group`. Every path
  that follows a session (adoption and telemetry, the handover of the
  next round's task, *Waits: quit what runs…*, cleanup closing the tabs,
  the sidebar's session rows, the bell) walks `groups[*].tabs`, so a
  hidden tab keeps all of them without a change. A separate list of
  hidden tabs would need each of them to learn about it.
* Only the strip's index code looks at the flag: the tabs it draws,
  next/previous tab, Ctrl+Shift+1..9, the drop slot of a dragged tab,
  *Close other tabs* and *Close tabs to the right* (which leave hidden
  tabs running), and `Group::active`, which never returns a hidden tab.
  The index math is `codescope_core::tab_strip`.
* `activate_tab` shows a hidden tab. *Open tab* in the drawer, a bell
  entry, the sidebar's session row, the command palette, the overview
  and the status bar's list all end there, so each is a way back.
* `deliver` hides a tab it opens for a round, a forwarded review or a
  repair. A tab it types into keeps whatever it was. Opening a tab with
  *Open tab* shows it.
* *Hide tab* in the tab menu hides any tab. A group that shows no tab
  keeps its place in the layout; it collapses, handing its hidden tabs to
  the group that takes focus, when its last shown tab closes or moves.
* `SessionPlacement::hidden` keeps the flag across a restart.
* *N out of view* in the status bar opens a list of the hidden tabs with
  their busy or idle dot. A hidden tab comes back only on a click: a
  session that waits on you rings the bell as before.

**Consequences:**

* A hidden terminal is never drawn, so it never resizes: a dispatch's
  terminal runs at its 100×30 spawn size until it is shown, the same as
  any tab that was never in front.
* A tab you hide and forget keeps its program running. The status bar's
  count is there so that it isn't forgotten.

## ADR-0036 — Gitea is reached through `gt`, not the archived `tea`

**Date:** 2026-11-30
**Status:** Accepted

ADR-0029 reached Gitea with `tea api --login <name>`. `gitea/tea` was
archived on 2026-10-29; its replacement is `gt`
([gitea.com/gitea/cli](https://gitea.com/gitea/cli)), whose 2.0.0 of
2026-11-18 is the official Gitea CLI and needs Gitea 28, the floor of
ADR-0029 B5. Whoever installs a Gitea CLI today gets `gt`, and a `tea`
before 0.12 has no `tea api` at all (#594).

**Decision:** the Gitea adapter, the add-board dialog and the agent's
task use `gt` alone; `tea` is not a fallback.

* **Transport.** `gt api --host <url> [--user <user>] --no-input
  --include --method <m> [--input -] <path>`, one process per call as
  before, with `NO_COLOR=1` and `GITEA_CLI_ERROR_FORMAT=text` so its
  stderr reads the same whatever the user's environment sets. Checked
  against gt 2.0.0 on Gitea 28.4.0: the status line (`HTTP/2.0 200 OK`)
  and headers go to stderr, the body to stdout. Unlike `tea`, an answer
  outside 2xx exits 1 with both printed, so a status line is an answer
  whatever the exit code. Without one, `gt` failed before Gitea
  answered, as for an account it hasn't got (exit 4), and its `Error:`
  line is the reason.
* **Accounts.** A board's settings keep the instance URL and user
  (`BoardSettings.gitea`, a `GiteaAccount`), never a token; `gt` keeps
  the credential in the OS keyring. *+ Add board* reads `gt auth status
  --json host,user,active,credential_available`, drops accounts without
  a credential and puts an instance's active account first. An empty
  user leaves the choice to `gt`, which takes the active account.
* **Boards added through `tea`.** `BoardSettings.tea` (name, URL, user)
  reads as the same account through a serde alias: the URL and user
  carry over, the login's name is dropped, and the next save writes
  `gitea`. Once `gt` is signed in to that instance as that user, the
  board reads on; until then it shows `gt`'s reason.
* **Agent.** The task names `gt api --host <url> --user <user> …` for
  reads, replies and the permission check, and `gt pr create --host
  <url> --user <user> --repo <owner/name> --assignee @me` for the pull
  request.

**Alternatives:**

* *Keep `tea` while it is installed:* two transports to test, and
  `tea`'s reply differs (exit 0 on every status). There is no new `tea`
  to wait for.
* *`reqwest` with the token `gt` keeps:* the token is in the keyring, a
  second sign-in path to maintain; ADR-0029's reasons still hold.
* *Use `gt`'s own commands (`gt issue view`, `gt pr checks`) in the
  task:* shorter for the agent, but the adapter's recorded API shapes
  would no longer describe what the agent reads. `gt api` keeps them
  one.

**Consequences:**

* A machine with only `tea` can't read a Gitea board; the board says
  that `gt` is missing and that `tea` is no longer used.
* `gt` has to be on CodeScope's `PATH` when CodeScope starts: its
  installer adds itself to the user `PATH`, which a running CodeScope
  and the sessions it started don't see until it restarts.
* A build before this one finds no `tea` key on a board saved since,
  so it can't read that board; it keeps the `gitea` key in the file
  among the keys it doesn't know, and this build reads it again.
* Moves, comments, permissions and pull requests through `gt` are
  tested against the recorded API shapes as before; on a live Gitea
  only the transport was run (version, viewer, a 404, a POST with a
  body, a paged read and a missing account), since no board existed
  there to dispatch from.

## ADR-0037 — A worktree where a setup ran is torn down before it goes

**Date:** 2026-11-30
**Status:** Superseded in part by ADR-0038

The setup of ADR-0027 can start things that live outside the worktree:
a Docker Compose stack with its container, network and volume, a dev
server, a local service. Cleanup removes the folder, but what the setup
started keeps running and holding disk space, and a repository had no
way to say how to stop it. A repository worked around it by pruning
stacks whose folder was gone at the start of its next setup: garbage
collection on the next dispatch, never when no dispatch came (#598).

**Decision:** a teardown, the setup's counterpart, runs right before
CodeScope removes a worktree where a setup ran.

* **Source.** `.codescope/teardown.ps1` on Windows and
  `.codescope/teardown.sh` elsewhere, from the remote's default branch
  as the setup script is, or else the project's *Teardown command*
  (`teardownCommand`). It runs the same way: a copy in `.codescope/`,
  `CODESCOPE_PROJECT`, `CODESCOPE_WORKTREE` and, in a pool worktree,
  `CODESCOPE_POOL_INDEX` set, the output in `.codescope/teardown.log`,
  and the worktree still on disk so the script can read its `.env`.
* **Which remote.** Cleanup passes the dispatch's remote. *Remove
  worktree…* doesn't know it, so the setup now keeps the remote it ran
  from in the worktree's git folder (`codescope-setup-remote`), used
  only while the repository still has a remote of that name; a
  worktree set up by an older build falls back to the repository's
  only remote, else `origin`. Out of reach, the default branch as last
  fetched counts, so an offline removal still tears down.
* **Only in a worktree git knows.** A folder git let go of, or one
  inside another repository, gets no teardown.
* **Where a setup ran** means `.codescope/setup.log` is there, failed
  setups included, since a failed setup may have started half a stack.
  A worktree you made yourself has none and gets no teardown.
* **When.** Cleanup (ADR-0027) once nothing in the worktree is its own,
  and *Remove worktree…* in the sidebar: before the first remove when
  the worktree is clean, before the forced remove otherwise. Not when a
  pool worktree (ADR-0033) goes to the next item, whose stack is meant
  to stay warm, and not when a project is removed, which leaves every
  folder on disk. CodeScope never removes a pool worktree by itself, so
  *Remove worktree…* is how a pool worktree's stack ends.
* **Never in the way.** A teardown that fails, or runs past 5 minutes,
  is stopped and the removal goes on. Cleanup rings the *A dispatch
  needs you* bell, *The teardown of #N failed*, with the end of the
  log, since the log goes with the worktree, and the *Cleaned up #N*
  toast says it too, for whoever turned that bell off; *Remove
  worktree…* toasts it.
* **Once per setup.** A teardown that ran, whatever it did, leaves
  `codescope-torn-down` in the git folder and the worktree no longer
  counts as set up, so a removal that keeps failing doesn't run it on
  every retry, and a worktree that stays runs its setup again on its
  next round, which runs the teardown again later. Without a teardown
  the worktree stays set up.

**Consequences:**

* A teardown that leaves an untracked file that git doesn't ignore, or
  changes a tracked one, makes the remove without `--force` refuse, and
  cleanup keeps the worktree for those changes.
* A failed teardown isn't tried again before the next setup: the bell
  or the toast is the one chance to notice.
* *Remove worktree…* can now take up to 5 minutes before git runs, with
  nothing on the row to say so.
* The teardown's own log is gone once the worktree is; only the two
  last lines reach the bell or the toast.

## ADR-0038 — Dispatches take turns in worktrees the person names, with take and leave

**Date:** 2026-11-30
**Status:** Accepted

ADR-0033 let a project's dispatches take turns in `pool-<n>` worktrees
that CodeScope made itself. A repository whose worktrees come from its
own tooling, each with its own ports, data folder or test environment,
could not use them: CodeScope made new, bare folders, and the setup was
the only command it ran, so the database and the services of one item
stayed while the next item took the worktree (#589). The answers to the
research on #589 (B1–B3) settle how it behaves.

**Decision:** a project either makes a new worktree per item, or takes
turns in existing worktrees the person names in *Project settings…*
(`dispatch.pool.worktrees` in `projects.json`, in the order checked).

* **No pool CodeScope makes.** `pool-<n>`, the pool's size and
  `CODESCOPE_POOL_INDEX` go. `migrate` turns a pool of N into the list
  of its `pool-<n>` worktrees that exist, so they stay warm. All named
  worktrees have the same setup: CodeScope knows nothing of what tells
  them apart, the tooling knows them by `CODESCOPE_WORKTREE`.
* **Choosing** keys a worktree by its path: the one the item holds;
  else the free one it held last; else the first free one in the list;
  else *Waits for a free worktree*. A parked item remembers the path.
* **Free** adds what a person's own use of the worktree needs: every
  tab on it was opened by its holder's dispatch (`Session::item`), and
  no Claude Code runs there that CodeScope didn't start (a live pid in
  `~/.claude/sessions/*.json` with that `cwd`, outside every tab's
  process tree). A tab the person opened keeps it busy and is never
  closed or typed into: in a named worktree, only the holder's tabs
  count as the round's.
* **Take and leave** (B2), each the default branch's
  `.codescope/take|leave.ps1|.sh`, or else the project's command, with
  the item in `CODESCOPE_ITEM`, `_ITEM_URL`, `_BRANCH`, and for the
  take `_ROUND`, `_LAST_ITEM`, `_LAST_BRANCH`, for the leave
  `_NEXT_ITEM`. They run in every dispatch worktree, a new one per item
  included, so there is one rule. A stamp in the worktree's git dir
  names the item that took it: the take runs once per item and again
  after a failure; the leave runs only after a take, and gets its item
  from the stamp, so a failed leave runs again at the next hand-over.
* **The leave runs only when the next item takes the worktree, and at
  cleanup** (B1), not after each round: a draft for testing by hand and
  the next round of the same item find the programs running. On a
  hand-over: close the holder's tabs, leave, the git hand-over of
  ADR-0033, setup when its stamp changed, take.
* **Minutes** (B3): `setupMinutes` per project, default 30, limits the
  setup, the take and the leave each.
* **The teardown** of ADR-0037 runs after the leave when cleanup
  removes a worktree, so the item's leave still finds what the setup
  started. It keeps its own 5 minutes and, like the setup, gets no
  `CODESCOPE_POOL_INDEX`. CodeScope never removes a named worktree, so
  only *Remove worktree…* tears one down.
* **The list changes:** a worktree taken off the list goes back to the
  person once its holder's round ended: the holder's tabs close, so no
  orphan tab keeps it busy when it is named again, the leave runs
  without a next item, the holder is parked and the row loses its mark.
  Nothing is switched, so the parked item's cleanup leaves its branch
  while that worktree has it checked out. A worktree whose folder is
  gone parks its item in `sync_worktrees`, and one made again at that
  path is taken like a new one.

**Consequences:**

* Cleanup never removes a row marked as a pool worktree. The mark
  stays a number, so 0.9.1's cleanup keeps those rows too; 0.9.1 reads
  a pool without a size as *A new worktree per item*.
* Tabs that a build before this one opened carry no item. On a named
  worktree, those count as the holder's only when they are the holder's
  own session; any other keeps the worktree busy until it is closed.
* The outside Claude Code check trusts a pid that is alive. A stale
  session file whose pid was reused keeps a worktree busy until that
  process ends.
* Codex, an editor or a terminal outside CodeScope isn't seen, unless
  it left changes.

## ADR-0039 — Bots run on a bot host; CodeScope is their cockpit

**Date:** 2026-12-09
**Status:** Proposed

The `labs/agent-bots` prototype (ADR-0023) gave CodeScope coding bots
driven by a bash runner. It hardened that runner through 52 findings and
never got a way to wake a bot or talk to one; the coding half of the
idea landed instead as the board (ADR-0027). Bots are for a different
job: running a small business's infrastructure and support, woken by
alerts, mail, tickets and messages, reachable from CodeScope and later
from a phone, through the agent CLI their owner already uses. Orca
ships bots of that shape on the desktop; reading its code settled what to
borrow and what does not fit a business that has to stay up. The full
design is in [docs/bots/](bots/README.md).

**Decision:**

* **A bot host runs the bots**, on a machine the owner controls and keeps
  on. CodeScope pairs with it and is the cockpit: chat, cases, asks,
  memory, the Control room. CodeScope keeps no bot state of its own.
* **Only the owner steers the bots.** Anyone else — a customer who mails,
  a ticket's author — is outside: their text can open or join a case, and
  taints it, but cannot talk to a bot, answer an ask or approve anything.
* **A bot is a folder in a git repository** — `SOUL.md`, `MEMORY.md`,
  `skills/`, `bot.json`, `watches.json`. What bots *are* changes by
  commit, and a wake sees its bot's folder read-only, at the commit the
  host follows. What *happened* lives in the host's SQLite; a wake's work
  lives in a sandbox. The lab's three planes.
* **The host's state is SQLite, an exception to the JSON rule.** It is a
  queue and a log written by one process, with transactions, which JSON
  files cannot give. `rusqlite` with its bundled SQLite is the crate
  ADR-0025 brought in to read OpenCode's database; the host reads and
  writes with it. Configuration stays JSON, through `serde_json`.
* **Bots think; the host acts.** A bot reads through a read-only reach and
  the host's MCP tools. Everything that changes the world is an action in
  `actions.json`, usable only by bots whose `bot.json` lists it, run by
  the host under a policy (`auto`, `ask`, `never`), with credentials the
  bot never sees, approved by the hash of its exact input, recorded as
  intent and result, and verified afterwards.
* **The host enforces; the prompt explains.** A `PreToolUse` hook from the
  runtime image's managed settings vetoes every tool call and fails
  closed. Shell reads are argv templates with typed slots, checked by the
  hook and again by a forced-command wrapper on each server. The router
  checks every message against the owner's identities; outside text is
  fenced and labelled from IDs the host resolved; a case with outside
  text is tainted, so its facts wait for the owner and its `auto` actions
  ask.
* **Connectors and agent backends are plugins** behind one protocol each:
  Uptime Kuma, a generic webhook and the CodeScope channel first; mail,
  tickets, Telegram, Signal and WhatsApp later; Claude Code first, Codex
  once it can be vetoed per call.
* **Claude Code runs on the owner's subscription** through a
  `setup-token`, for the owner alone; an `api_key` mode, with the key
  held by the host's proxy, exists from the start. A usage governor keeps background wakes from eating the
  plan the owner also codes on.
* **Code work goes to the board.** A bot files an issue in *Todo* with a
  Git-host account of its own and never writes code itself. Only the
  owner's move into *Research* or *Ready* dispatches it, as ADR-0027
  requires.
* **The host is a new workspace member** (`bots`, binary
  `codescope-bots`) with its own runtime (`tokio`, `axum`) and its own
  `paths` module with dev slots; a `bots-proto` crate holds the types both
  sides share. The desktop app depends on the proto crate only. The
  `bots` crate builds on every platform, so the workspace's clippy and
  tests keep running on Windows, and ships for Linux only.

**Consequences:**

* The host is built and shipped for Linux on its own, with a container
  image, under `bots-v…` tags that are never marked latest, so the
  desktop's update check (ADR-0034) keeps reading its own releases; if
  that cannot be guaranteed, the host moves to a repository of its own.
  The desktop installer is unchanged.
* Anthropic's terms say subscription OAuth is for *ordinary use*, that
  products and services should use an API key, that plan credentials may
  not be routed on behalf of other users, and that an end user may sign
  the unmodified Claude Code binary in with their own subscription. An
  owner-only host is built to stay on that last side. The terms do not
  name unattended wakes, so whoever runs a host decides that for
  themselves: subscription mode is the default, and switching a backend
  to `api_key` is a line in `host.json`.
* The bots repo becomes a CodeScope project like any other, so a skill or
  a soul can be improved through the board. Push access to the branch the
  host follows is power over the bots, and the host shows every policy
  change it pulls.
* When Phase 0 lands, this supersedes ADR-0023: the lab's Bots inbox
  panel and `core/src/bots.rs` go, and the `labs/*` branches and their
  pull requests (#346, #366) are closed.
* The glossary gains *bot*, *bot host*, *soul*, *memory*, *skill*,
  *connector*, *channel*, *event*, *watch*, *case*, *tainted*, *wake*,
  *ask*, *action*, *proposal* and *evidence* when this is accepted, and
  *needs you* widens to a case with an open ask. The bots documents call
  the glossary's *host* the *Git host*.
* Each phase that adds a screen, a bell or a setting updates the user
  guide in the same pull request.

---

## ADR-0040 — Mail on the bot host: mail-parser, async-imap and lettre

**Date:** 2026-12-13
**Status:** Accepted

Phase 2 of the bots (ADR-0039) reads a mailbox over IMAP IDLE, appends
drafts to it, and sends over SMTP ([connectors.md §7](bots/connectors.md#7-mail)).
Mail is the one channel where a sender is easy to forge, so whether a
mail is the owner's rests on reading its headers exactly
([security.md §3](bots/security.md#3-who-can-ask)).

**Decision:**

* **`mail-parser`** reads a message: headers, the thread's ids, the text
  of a multipart or HTML-only mail. Pure Rust, no unsafe C, and it keeps
  each header's raw text, which the `Authentication-Results` rule needs.
  The host pins 0.11: 1.0 needs a newer Rust than the workspace's.
* **`async-imap` on `tokio-rustls`** for IMAP: `IDLE`, `UID FETCH` and
  `APPEND` with the `\Drafts` attribute. The host already runs on tokio
  and has rustls through `reqwest`.
* **`lettre`** with tokio and rustls for SMTP.
* The host parses `Authentication-Results` itself: the topmost header in
  the owner's server's name counts, comments and quoted strings are read
  as RFC 8601 has them, and a DKIM pass counts only when its `header.d`
  is the From domain itself.
* Username and password, or an app password, first. OAuth (`XOAUTH2`)
  for Gmail and Microsoft 365 is a later part.

**Alternatives:**

* An IMAP client of our own on `tokio-rustls`: fewer crates, more
  protocol to get right and keep right. Not chosen.
* `imap` (sync) on a blocking thread per mailbox: a thread per connector
  next to an async host. Not chosen.

**Consequences:**

* Three crates, and their trees, on the bot host only; CodeScope itself
  links none of them.
* Mail threading and identity are tested on raw messages, without a
  server; the IMAP and SMTP parts are tested against a local server in
  the lab.

## ADR-0041 — The bot host files on the board over HTTP, not through gh and gt

**Date:** 2026-12-14
**Status:** Accepted

The bots' board connector ([connectors.md §13](bots/connectors.md#13-the-board))
files an issue in a private repository and puts it on the board in
*Todo*, on GitHub and on Gitea. The design had it call `gh` and `gt`
(ADR-0036), as CodeScope does, with tokens from the host's secret store,
and left open how `gt` 2.x takes a token on a server with no keyring.

**Decision:** the host speaks GitHub's REST and GraphQL APIs and
Gitea's REST API itself, through the `reqwest` client it already has,
with the token in a header. It makes six kinds of call: who the account
is, the repository's privacy, the account's newest issues, a new issue,
the board's *Todo*, and the issue onto the board.

**Alternatives:**

* `gh` and `gt` as child processes: two more programs to install and
  keep current on the server, a token in an environment variable or a
  config file per call, and `gt`'s token handling without a keyring
  still to verify. Not chosen.
* Linking `core`'s board adapters: they work through `gh` and `gt` for
  the same reasons, and the host does not link CodeScope's `core`.

**Consequences:**

* The host is tested against fakes of both APIs on loopback, and
  against a real Gitea 28.4.0 in the lab. GitHub's side is tested only
  against the fake until it files with a real account.
* CodeScope and its agents still reach the board through `gh` and `gt`;
  this concerns the bot host alone.

## ADR-0042 — The phone gets a page the bot host serves, not a messenger

**Date:** 2026-12-15
**Status:** Accepted

Phase 3 of the bots (ADR-0039) brings asks to the owner's phone. The plan
had Telegram first, as it has buttons and needs no public address. Built
on it, every customer mail and draft an ask shows would pass through
Telegram, whose bot chats are not end-to-end encrypted, and a proposal
over 4096 characters could not be approved there. A phone's VPN is often
off to save its battery, so a notification has to arrive without it.

**Decision:** the bot host serves a small web page for the phone, which
goes on the home screen and gets notifications. The design is in
[docs/bots/phone.md](bots/phone.md).

* **An address of its own**, on loopback behind a TLS proxy, with a fixed
  list of the API's routes.
* **The phone does what CodeScope does**, but for pairing a device and
  the terminal. The private network and the fingerprint carry that.
* **A phone is a paired device** with a session of its own. Opening the
  page takes a passkey, so the fingerprint or the screen lock, and holds
  for 30 minutes. An approval, `irreversible` too, and a change to memory
  or files take it again, over a challenge tied to that exact request.
* **Web push** for notifications, encrypted to the phone. It arrives with
  Tailscale off; opening the page then needs it on.
* **Public through Tailscale Funnel is a switch that is off.** It is the
  last part, and has a security review of its own before it is merged.
  While it is on, `irreversible`, memory and files stay at the desk.
* **Plain HTML, CSS and JavaScript in the host's binary**: no framework,
  no build step. CodeScope itself stays GPUI; this page is the host's,
  for a device CodeScope does not run on.
* **Crates:** `web-push-native` (MIT or Apache-2.0) encrypts a push. It
  brings in no OpenSSL. `web-push`, the better-known one, needs it to
  build. The part that adds a crate looks at its whole tree first.
* **The host checks passkeys itself**, on `ring`, which it already has
  for TLS (changed 2026-12-15). This decision named `webauthn-rs`
  (MPL-2.0). Its tree turned out to add 82 crates to the host, most of
  them a second set of cryptography. What the page needs of WebAuthn is
  small: one site, one kind of key (ES256), no attestation, and a
  signature of which each field is compared. That is
  `bots/src/passkey.rs`.

**Alternatives:**

* **Telegram first**: works anywhere with nothing to install or open, at
  the price above. It stays in the catalog as a later channel. Not
  chosen as the first.
* **An Android app**: a second codebase and a store or sideloading, for
  little a page cannot do here. Not chosen.
* **A relay of our own in the cloud**: one more server to run and to
  trust. Not chosen.

**Consequences:**

* The host serves a user interface, and has to defend it as one: cookies,
  origins, a content policy, text from strangers on screen.
* With Funnel on, that code faces the internet with nothing in front.
* Phase 3 no longer starts with the external connector protocol. That,
  Telegram, Matrix, Signal and WhatsApp come when someone wants them.
* Nothing is sent to Apple's or a store's review, and an update of the
  host updates the page.

## ADR-0043 — The bot host runs in containers that stand ready, with no say over Docker

**Date:** 2026-12-15
**Status:** Accepted

The host (ADR-0039) was a root service that started a container per wake
with `docker run`. Installing it took root, systemd and a machine of its
own to feel safe about it. Putting that host in a container would have
changed nothing: it needs the Docker socket to start others, and whoever
has the socket can mount the machine's disk.

**Decision:** one `docker compose up` starts the host and a fixed number
of sandboxes, and nothing in it has a right on the machine.

* **The sandboxes stand ready.** Each is a container without a network,
  a capability for the agent, or a mount but its own folders. Its root
  process connects to the host over a Unix socket, takes one job, runs
  the agent as another user, and ends. Docker starts the container again,
  so each wake still gets an empty one.
* **The host moves files, not mounts.** A wake's files go into the
  sandbox's folders and home again, within one volume, so a sandbox sees
  one case at a time.
* **It replaces the root service**, with its installer, its restore
  script and its release workflow, which were never released. One way to
  run the host is one to secure and to test.
* **The bots repo over HTTPS with a token** too, as not every git server
  has SSH.
* **Crates:** `nix` (MIT) and `libc` (MIT or Apache-2.0), on Unix only,
  for the terminal of an attached session and for ending a job's
  processes. Both were in the tree already.

**Alternatives:**

* **The Docker socket in the host's container**: one wake, one `docker
  run`, as many as wanted, at the price of root on the machine. Not
  chosen.
* **bubblewrap or Landlock in one container**: no fixed number, but it
  needs user namespaces, which Docker's default profile and several
  distributions keep from containers, or it cannot take the network away.
  Not chosen.
* **A virtual machine**: the strongest wall, and more than someone who
  wants to try a bot will set up. It remains a fine place to run this.

**Consequences:**

* How many wakes run at once is set in the compose file, up to eight.
* It takes Docker Engine 26, for mounting a folder of a volume.
* The sandboxes share the machine's kernel, as the containers before did.
* The host's image holds nothing of Anthropic's and could be published;
  the sandbox's is built on the owner's machine.

## ADR-0044 — A bot is made in a conversation, and proposes its own soul

**Date:** 2026-12-16
**Status:** Accepted

A bot is a folder in the bots repo (ADR-0039), and so far someone writes
that folder by hand: a soul, skills, a schedule and the names of what it
may reach. That takes knowing the files, and a person who only wants help
with their mail or their bookkeeping stops there.

**Decision:** a new bot starts empty and interviews its owner. It then
proposes its soul, its skills, its schedule and the rights it would like,
and the host commits what the owner approves
([new-bot.md](bots/new-bot.md)).

* **The bot writes its character, the owner gives the rights.** Each
  right has a tick of its own, none ticked beforehand, and only what the
  host has can be asked for.
* **Changing a bot goes the same way**, so there is one road to a soul
  besides git.
* **Only in a chat the owner started, without outside text.** A soul is
  trusted in every later wake, so a mail must never get a line into it.
* **The host builds the files** from the fields the bot gives, and pushes
  the commit before it counts.
* **A connection is made in the conversation too.** It is data: one
  address, a way to sign in, and the requests that may be made. A separate
  wake works it out from the service's documentation, and the owner types
  the key in a form. No connector has to be written for a service first.
* **No finished bots.** *New bot* shows sentences to begin with.

**Alternatives:**

* **A form with fields**: predictable, but a person has to know what a
  good soul says before they have met the bot. Not chosen.
* **One helper that makes all bots**: the owner would not talk to the bot
  they get. Chief does point to a bot or propose a new one, and the new
  bot does its own interview.
* **Ready-made bots** for common jobs, such as a bookkeeper: they fit
  nobody exactly, and each needs its own connector written and kept up to
  date. Not chosen.
* **A bot that writes connector code**: it could reach anything, and the
  owner would have to judge a program. Not chosen.

**Consequences:**

* The host writes policy files to the bots repo, which only a person did
  before. Its token or key could already push.
* A bot can ask for more than it needs. The owner reads the list.
* A service without an HTTP API, mail or SSH stays out of reach.
* Documentation can be wrong or hostile, so a connection has one address,
  which the owner sees, and each change it makes asks first.

---

## ADR-0045 — Bots ask each other through the host, each on a case of its own

**Date:** 2026-12-17
**Status:** Accepted

A customer's technical question comes in at the support bot, and the
answer is with the bot that knows the product: it can look in the code and
file an issue. The design only had a handoff, in which the case moves to
the other bot. The customer's thread, and who answers it, would move too.

**Decision:** a bot puts a question to another one with `ask_bot` and goes
on. The other bot gets it on a case of its own, answers with `answer_bot`,
and that answer wakes the first bot on the case it asked from
([README §5.8](bots/README.md#58-handing-off)).

* **Words go along, rights do not.** Each bot works with its own reach and
  its own policies. Which bots a bot may ask is a right the owner ticks.
* **Outside text stays outside text.** Taint goes along with a question and
  comes back with an answer, and so does who wrote on the asking case, so
  nobody gets at a bot with more reach by way of one with less.
* **An answer is owed, and can come twice.** The host takes a wake's last
  message for the answer when the tool was not used, and tells the bot that
  asked when none comes. News later, such as a closed issue, is one more
  answer.
* **It ends.** A bot cannot ask a bot whose question it is working on, and
  two bots send each other 20 messages on one case in a day at most.
* **The owner sees it** on the timeline of both cases.

**Alternatives:**

* **Moving the case**: right when a chat started at the wrong bot, which
  Chief will do. Not for a question, whose answer has to come back.
* **The other bot answers within the same wake**, as a subagent does: it
  would hold a wake open for as long as the other one waits for its owner
  or for an issue. Not chosen.
* **A chat room for bots**: everyone hears everything, and nobody owes an
  answer. Not chosen.
* **Every bot may ask every bot**: simpler, but the bot customers write to
  would reach all that the others know. Not chosen.

**Consequences:**

* A question costs at least two more wakes.
* Names and facts a bot puts in a question reach the other bot's session
  and can end in its memory, after the owner accepted them there.

---

## ADR-0046 — A bot looks in source code through the host's own copy

**Status:** Accepted (2026-12-17)

**Context:** A bot that answers for a product has to see how it works. In a
wake it has the `Read` tool on three folders and the read commands of
`reads.json`, and no network.

**Decision:** one host tool, `code`, that searches, reads a file or lists a
folder. The host keeps a bare copy of the newest commit and has `git grep`,
`git ls-tree` and `git cat-file` do it
([README §5.3](bots/README.md#source-code)).

* **The repositories are those the host knows already**: the board's, with
  the board's token, and `host.json`'s `repos`. Each is a right of its own,
  `reach.code`.
* **The newest commit alone.** It keeps the copy small. A bot sees no
  history, and is told that what it sees need not be what runs.
* **Code is outside text.** A look taints the case.

**Alternatives:**

* **The Git host's API**, as a connection a bot works out: it needs no new
  tool, but each host searches code in its own way or not at all, and a
  path with a slash does not go into a request's slot.
* **A checkout in the sandbox**: the bot then needs `Grep` and `Glob`, which
  the hook refuses today, every wake waits for the files, and a repository
  can hold links and a `CLAUDE.md` that an agent loads by itself.
* **A read command in `reads.json`** that runs `git` on a server: it works
  today for who has such a server, and stays possible.

**Consequences:**

* The host holds copies of private code in its state folder, as large as
  the repositories are: it sets no limit on what the owner lets a bot read.
* Looking is slower for the first bot that asks for a large repository.

---

## ADR-0047 — Chief moves a chat or proposes a bot, and does nothing else

**Status:** Accepted (2026-12-18)

**Context:** An owner with several bots has to know which one to ask, and an
owner without any has to know that a bot is what they want. `owner.json`
has a `default_bot` that takes what names no bot, without a way to pass it
on.

**Decision:** Chief is the `default_bot`, made like any other bot, with three
host tools the others lack: `bots`, `hand_over` and `propose_bot`
([new-bot.md §6](bots/new-bot.md#6-chief)).

* **The tools go with the role.** The host gives them to the bot that
  `owner.json` names, whatever it is called. There is no right to tick, as
  none of the three reaches anything or does anything outside the host.
* **A hand-over moves the case**, and copies nothing: one timeline, one
  place to answer, and taint and what was read stay where they were. The
  new bot has a session of its own, with the owner's last messages and the
  note.
* **The note leaves a clean chat clean**, unlike a question from another bot
  (ADR-0045). Chief had nothing in that chat but the owner's words, what
  `bots` shows and what its own memory holds, and text from outside gets in
  none of these without the owner. Otherwise no bot could propose a change
  of itself in a chat that was moved to it for that.
* **A bot is made by the owner's yes to exact words**, with the same scope,
  fingerprint and hash as a bot's proposal of itself, and starts with
  nothing. Chief passes on what the owner said, and the new bot asks the
  rest.
* **One commit makes the bot and names it in `owner.json`**, so there is no
  moment where one is true and the other is not.

**Alternatives:**

* **Chief routes by itself before any bot sees a message**: an extra wake on
  every message, and a wrong guess costs the owner the chat. CodeScope lets
  the owner pick a bot. Not chosen.
* **A new case at the other bot, with a summary**: the owner's words would
  reach it through Chief only, and taint would have to be copied. Not
  chosen.
* **Chief interviews the owner for the new bot**: the owner would get to
  know Chief instead of the bot, and the bot would hear it second-hand. Not
  chosen.
* **Chief may change the other bots**: one bot with the rights of all. Not
  chosen.

**Consequences:**

* A moved chat costs one wake more, and the other bot starts without what
  Chief answered before. The note has to say what matters of that.
* `default_bot` can't be removed. To replace it, edit `owner.json`.

---

## ADR-0048 — The bot host is released as an image and a package, with CodeScope's major and minor version

**Date:** 2026-12-18
**Status:** Accepted

**Context:** A bot host could only be built from a checkout, which takes a
Rust build on the owner's machine and has no versions to go back to. Its
host image holds nothing of others' and may be published; the sandbox's
holds Claude Code, which is not ours to hand out (ADR-0043). The host gives
no work to a sandbox of another build than its own.

**Decision:** a tag `bots-v0.11.0` publishes
`ghcr.io/maui1911/codescope-bots-host:0.11.0` for x64 and arm64, and a GitHub
release with a package: the compose file, a Dockerfile, the script for the
machine, the example repo and the servers' wrappers.

* **The sandbox is built by the owner, on the published image.** It copies
  our program from there, so the two are always of one build, and nothing is
  compiled.
* **One source for both ways to run it.** `bots/package.sh` makes the
  package's Dockerfile and compose file from the checkout's, and fails when
  they no longer fit. CI starts both on each pull request.
* **The package names the image by its digest**, so an owner runs the bytes
  the release was made with. A version is published once, and there is no
  `latest` tag.
* **What is published is what was tried**: the image goes to the registry
  as the test jobs saved it, and is not built again.
* **The major and minor version are CodeScope's; a patch is its own.** Each
  new minor version of CodeScope comes with one of the host, also when
  nothing in it changed. The number is for people: CodeScope still asks the
  host what it can do (`api_version`, `features`).
* **The host's release comes first and is never marked *latest***, which
  CodeScope's update check follows (ADR-0034).
* **What an owner adds goes in `.env` and `compose.override.yaml`**, which an
  update leaves alone.

**Alternatives:**

* **A version of its own**: an owner would have to look up which host goes
  with which CodeScope, and the two change in the same pull requests. Not
  chosen.
* **One tag for both**: a newer Debian package or Claude Code in the host
  would take a release of CodeScope. Not chosen.
* **Claude Code installed when a sandbox starts**: it has no network, and a
  wake would depend on npm. Not chosen.
* **A host that updates itself**: it would need a say over Docker
  (ADR-0043). Not chosen.

**Consequences:**

* A newer Claude Code, or a fix in the Debian packages of the host's image,
  reaches an owner only through a release of the host, and only when they
  update. The sandbox's Debian packages are those of the day it was built.
* CodeScope doesn't say yet that a host is behind.
* Each version leaves three tags in the registry: its own, and one for each
  architecture.

---

## ADR-0049 — Agents reach each other by project; CodeScope gives the address, Claude Code carries the message

**Date:** 2027-01-01
**Status:** Accepted

Agents in different projects ask each other things, such as an app's agent
that has the infrastructure's agent check a query. Claude Code sessions can
message each other, but by the session's name (#728). That name comes from
the conversation, so it doesn't say which project a session is in, and it
changes after the first prompt: a message to the old one fails. A session
that isn't open can't be reached at all.

**Decision:** an agent asks CodeScope for a *project* and gets the address
of a session there (`codescope_core::agent_link`, `src/app/agent_link.rs`).

* **The address is Claude Code's inbox**, `messagingSocketPath` in
  `~/.claude/sessions/<pid>.json`, which `SendMessage` takes as
  `uds:<path>`. Measured on 2.1.358: it stays through a rename and
  `/clear`, and only a restart of the process changes it.
* **CodeScope never carries or sees a message.** The receiver sees that an
  agent wrote, and Claude Code's rules for messages between sessions hold.
* **An MCP server on stdio**, `codescope agent-mcp`, with `list_agents` and
  `open_agent`. Its instructions tell Claude when to use it, so a prompt
  doesn't have to.
* **It asks the running CodeScope over loopback**, with a port and a token
  that are new each run, in a file only the user can read. A tab's
  environment names that file and the tab, which gives the asking project.
* **An open session first**, an idle one before the one used last, and only
  in the project's own folder: one in a worktree works on an item. With none
  open a new one starts, behind the tab in view. Calls that come in while it
  starts wait for the same one.
* **The user decides per pair of projects, the first time**, in a toast. Not
  in a dialog: that takes the focus, and an Enter meant for a terminal would
  answer it. *Always allow* is kept as `mayReach` on the asking project.
* **Off until it is turned on** in *Settings → Agents*, as it adds tools to
  each session. The flag is `--mcp-config=<file>` with `=`: after a bare
  `--mcp-config` Claude Code reads a dispatch's prompt as one more file.

**Alternatives:**

* **Fixed names with `claude -n`**: a named session gets no generated title,
  so the tabs lose theirs, and two sessions in a project still need telling
  apart. Not chosen.
* **A message store of our own, delivered by typing into the tab**: it
  copies what Claude Code does, and what is typed reads as the user's words.
  Left for agents that have no way to take a message.
* **A new session for every question**: the user often has one session
  answer several others. Not chosen.
* **Groups as the border**, free within one and closed between two: an app
  and the infrastructure it runs on are often in different groups. Not
  chosen.
* **A named pipe or Unix socket instead of loopback**: no port and no token,
  but two implementations, and Windows' needs its own access list. Not
  chosen for now.

**Consequences:**

* Relies on undocumented Claude Code details: `messagingSocketPath`,
  `statusUpdatedAt`, and `SendMessage` taking an address it didn't list
  itself. Without an inbox in the file the tool says that the session takes
  no messages.
* The question guards the way through CodeScope, not the sessions. An agent
  can still message an open session by its name, and any program of the user
  can read the token.
* Only Claude Code can ask and be asked. Codex has `codex queue`, which
  could deliver to it later.
* `codescope` also runs as a child of each Claude Code that has the setting
  on, from the same file as the app.
