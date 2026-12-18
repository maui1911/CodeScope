# CodeScope

**A native command center for AI coding agents.**

CodeScope runs Claude Code, Codex, Copilot, OpenCode, Pi, Gemini CLI and any other CLI agent as parallel, worktree-isolated sessions inside a single window — with tabbed terminals, split editor groups, a live git overview, and a keyboard-first command palette. Ships on Windows, macOS (Apple Silicon + Intel), and Linux x64.

![CodeScope main window](docs/screenshots/hero.png)

---

## Why

Agents are fast enough that one at a time is now the bottleneck. Running five parallel `claude` sessions from a plain terminal means juggling five shells, five branches, and five mental stacks. CodeScope gives each agent its own git worktree, its own tab, its own notification status, and surfaces the state of every session at a glance:

- **Worktree isolation** — right-click a project → *New worktree from branch…* runs `git worktree add -b` under `<repo>.worktrees/`, and every worktree gets its own sessions, so agents never step on each other's branches. Worktrees made outside the app (a terminal, Claude Code's `--worktree`) show up in the sidebar on their own.
- **Native** — Rust + [GPUI](https://www.gpui.rs/) chrome, ConPTY/PTY-backed terminals via the in-tree `codescope-terminal` crate. No Electron, no WebView2.
- **Bring your own agent** — six built-ins (`claude`, `codex`, `copilot`, `opencode`, `pi`, `gemini`), any other CLI on `PATH` through an `agents` list in `settings.json` (it replaces the built-in list), or a raw `pwsh` / `bash` tab. Zero translation layer.

## Features

### Split editor groups

Split the focused group to the right with `Ctrl+Shift+\`, then drag a tab across (or right-click it → *Move to new group*). Two agents, side by side, each with their own terminal and tab strip.

![Two editor groups side by side](docs/screenshots/split-groups.png)

### Sidebar

Projects → Worktrees → Sessions.

- **One row per live session**, with a busy / idle dot, titled by its content rather than the agent's name: a name you gave it, else the title the agent generated, else the topic the agent puts in its terminal title, else your first prompt (Claude, Copilot, Pi). Click a row to jump to its tab. Tabs read `<project> · <title>`.
- **Worktrees follow `git worktree list`** — polled every 5 s, so worktrees created or removed outside CodeScope appear and disappear on their own.
- **Project groups** — right-click a project → *Move to group ▸*, or drag projects and group headers to reorder them. Collapsed groups and projects show one dot per live session.
- **Session history** — closed sessions stay under their worktree; reopening one resumes the same conversation for Claude, Copilot, OpenCode and Pi. A closed row whose agent transcript is gone is dropped.
- Drop a folder from the file manager onto the sidebar to add it as a project; rename and the rest live on each row's right-click menu.

### Remote-shell and plain-folder projects

Not every project is a local git repository. *Add project* has three modes: an existing folder, clone from a Git URL, or a **remote shell** — a saved command line (typically `ssh host -t claude`) that opens in a tab, with no git, worktrees or agent status. A **plain folder** that isn't a repository works too: its row shows `no git`, and the worktree, pull and remote menu items and the diff viewer are left out for it.

### Command palette

`Ctrl+Shift+P` opens the palette: fuzzy search across projects, worktrees, agents, themes and app commands, with each command's chord shown next to it.

![Command palette](docs/screenshots/command-palette.png)

### Overview

`Ctrl+Shift+O` (or the sidebar's *Overview* button) flips the work area into a grid of cards, one per open session across every project: project · branch, agent, state dot, model, tokens and last-turn duration. A click on a card jumps straight to its tab.

![Overview grid](docs/screenshots/overview.png)

### Board (experimental)

*Board* in the sidebar footer, or *Toggle board* in the palette, opens a GitHub Projects board, or a Gitea 28 project board, that hands out work. Paste its URL, and CodeScope reads it every 30 s through the GitHub CLI (`gh`), or Gitea's `gt`, and lays its columns out by role. Moving an issue into *Research* or *Ready* yourself starts a dispatch: a worktree of its own, the issue assigned to you and moved on, and an agent session with the task.

![The board panel with cards in Todo, Research, Implementation and Done](docs/screenshots/board.png)

When a research session is done, CodeScope posts its `.codescope/findings.md` on the issue as you, with mentions, slash commands, HTML and images shown as plain text, and moves the item to *Needs decision*. When it can't post them yet, it tells an idle Claude Code session on the worktree what to fix, or you otherwise. When implementation starts on an issue, its branch is created on GitHub, linked to the issue, so the issue lists it under *Development* before the pull request exists.

A worktree the dispatch creates first runs the repository's `.codescope/setup.ps1` (Windows) or `.codescope/setup.sh`, as the default branch has it, or else the setup command from *Project settings…* in the project's context menu, so dependencies are in place before the agent starts. Its counterpart, `.codescope/teardown.ps1` or `.codescope/teardown.sh` (or a teardown command), runs right before such a worktree is removed, to stop what the setup started ([ADR-0037](docs/DECISIONS.md#adr-0037--a-worktree-where-a-setup-ran-is-torn-down-before-it-goes)). In the same dialog you can pick another agent CLI for research or for implementation, which then starts in a new tab in the same worktree, and rename the skill each round tells the agent to use: `research`, `implement`, `address-review` or `repair` by default, and name the reviewers CodeScope asks for the pull request each time it moves the item on to *In review*.

*Project settings…* can also have the project's items take turns in worktrees you already have, made by `git worktree add` or your own tooling, instead of a new one per item. Each one is free again after a round, so build output and installed packages stay warm, and the setup runs again only when a file you named under *Set up again when these change* has changed. A tab you opened there, or a Claude Code you started, keeps it busy. The repository's `.codescope/take` and `.codescope/leave` scripts, or the take and leave commands, run when an item takes a worktree and before the next one does, with the item in `CODESCOPE_ITEM` and `CODESCOPE_BRANCH` ([ADR-0038](docs/DECISIONS.md#adr-0038--dispatches-take-turns-in-worktrees-the-person-names-with-take-and-leave)).

At most three run at once (`dispatchLimit` in `settings.json`; research whose findings are posted no longer counts), and a start waits while its worktree's drive has less than 5 GB free (`dispatchFreeSpaceGb`); `gh` needs the `project` scope ([ADR-0027](docs/DECISIONS.md#adr-0027--a-board-on-the-host-drives-dispatch)), and a Gitea board a `gt auth login` ([ADR-0036](docs/DECISIONS.md#adr-0036--gitea-is-reached-through-gt-not-the-archived-tea)). The [board guide](docs/guide/README.md) explains every column, card line, bell and setting.

### Bots on your own server

A bot is an agent that keeps working while your machine is off. It runs on a bot host, `codescope-bots`, which you start on a Linux machine of your own with `docker compose up`, and CodeScope is where you follow it: the sidebar lists your bots under the projects, and the Control room (`Ctrl+Shift+I`) shows what they ask you, their open cases, and how the host stands ([ADR-0039](docs/DECISIONS.md#adr-0039--bots-run-on-a-bot-host-codescope-is-their-cockpit)).

- **You make one by talking to it** — *New bot* starts an empty one that asks what you want from it, proposes who it will be, and gets the rights you tick. It can connect a mailbox or a service with an HTTP API in that same chat. Start with Chief, who takes what you send to no other bot: it answers, moves the chat to the bot it belongs with, or proposes a new one ([make a bot](docs/guide/how-to/make-a-bot.md)).
- **It wakes when something happens** — Uptime Kuma, a mailbox, FreeScout, your board, a webhook or a schedule opens a case; the bot reads what it may read, and reports with the readings as evidence.
- **It only does what you let it** — a bot reads through commands you listed, in a sandbox without a network of its own. What it wants to change is a proposal with the exact command or message, which you approve, edit or turn down in CodeScope.
- **It works with the others** — a bot can ask another one you let it ask, and look in the source code of the repositories you let it read.
- **You can talk to it** — chat on its page, write on a case, open the case's session in a terminal, and look after what it remembers.
- **It reaches you away from your desk** — pair a phone from CodeScope with a QR code, and a page of the host's own, opened with your fingerprint, shows what needs you and lets you answer, approve and make a bot ([pair a phone](docs/guide/how-to/pair-a-phone.md)).

The example bots are Sentinel, which finds out why a server broke, Concierge, which drafts answers to customers, and Herald, which writes your morning briefing. [Install a bot host](docs/bots/install-a-host.md) starts with Sentinel, read-only; then [pair CodeScope with it](docs/guide/how-to/pair-a-bot-host.md). The host is young. It has releases of its own, with the same first two numbers as the CodeScope they go with, and wakes run Claude Code.

### Diff viewer

`Ctrl+Shift+D` (or a worktree's *View changes*) shows the focused worktree's changes against `HEAD`, untracked files included: a resizable file list with per-file `+`/`−` counts on the left, the hunks with line-number gutters and intraline highlights on the right.

### Paste screenshots straight into the prompt

Pasting a clipboard image (`Ctrl+V` or `Ctrl+Shift+V`) stores the bytes under `<working dir>/.codescope/attachments/screenshot-<timestamp>-<hash>.<ext>` and pastes the slash-normalized relative path into the focused terminal — so any agent that accepts a file path (Claude, Codex, OpenCode, …) ingests it without you switching to a file dialog. The path is git-ignored automatically via `.git/info/exclude`, so screenshots don't leak into commits.

### Themes

Six built-ins selectable from the settings dialog (`Ctrl+Shift+,`): `codescope-default`, `vs-code-dark`, `one-dark`, `solarized-dark`, `tokyo-night`, `light`. Live-applied to chrome and the in-tree terminal. Persisted as the `theme` key in `settings.json`, so hand-editing works too.

The same dialog picks the terminal font from a searchable list of installed fonts, plus size, line height, scrollback and cursor; font changes reach running terminals immediately. Its *Agents* page picks the default agent and gives an agent extra arguments, and Claude Code a permission mode, for every tab and dispatch that starts it ([ADR-0031](docs/DECISIONS.md#adr-0031--settings-keeps-per-agent-overrides-beside-the-profiles)). The terminal also keeps a minimum 4.5:1 contrast between text and background, so a TUI theme made for the opposite background (light-on-light, dark-on-dark) stays readable.

### Updates

CodeScope checks GitHub Releases in the background (15 s after launch, then every 3 hours); *Check for updates* in the command palette (`Ctrl+Shift+P`) checks at once. When a newer version is out, a toast offers *Update*: on Windows and Linux it downloads the release, swaps the executable in place and offers *Restart*, which relaunches the new version; on macOS it opens the release page in your browser. The check and the download go through github.com's release pages, not the API, so a network that used up GitHub's API limit without sign-in can still update ([ADR-0034](docs/DECISIONS.md#adr-0034--the-update-check-reads-githubcoms-release-redirect-not-the-api)).

### Also in the box

- **Per-tab agent telemetry** — busy / idle state, model, token and context-window usage, tailed from each agent's own session files (Claude Code, Copilot CLI, OpenCode, Pi).
- **Status bar** — the active tab's project and branch, its context window, and CodeScope's own memory. With Claude Code signed in to a Claude plan, also the plan's 5-hour and 7-day usage, and the monthly one when extra usage is on, refreshed every 2 minutes and amber from 80% ([ADR-0032](docs/DECISIONS.md#adr-0032--status-bar-shows-claude-plan-usage-from-the-clis-oauth-endpoint)). Windows and Linux only: on macOS, Claude Code keeps its login in the Keychain.
- **Claude Code updates without closing CodeScope** — when `claude --version` reports a newer build than a tab runs, the tab gets a `↑` and moves onto the new build by itself once it is idle, holds no draft and isn't in view. *Restart on new Claude version* in the tab menu does it at once ([ADR-0026](docs/DECISIONS.md#adr-0026--restart-claude-tabs-onto-a-new-claude-code-build-in-place)).
- **Pull-request awareness** — the open PR for each worktree's branch and its CI rollup on the worktree row, via the GitHub CLI (`gh`). `Ctrl+Shift+R` opens the PR, `Ctrl+Shift+G` the remote.
- **Notifications** — when an agent finishes its turn, or a Claude Code session waits on you with a question or a permission prompt, while CodeScope isn't the active window, an OS notification fires; the status-bar bell keeps the history with an unread dot. A bot that asks you something rings the bell the same way. The taskbar / dock badge counts busy agents.
- **Clickable terminal output** — `Ctrl+click` opens URLs and file paths.
- **Multi-pane layout persisted** — groups, tabs, widths, focus — all restored on restart.

## Install

Grab the latest release from the [**Releases page**](https://github.com/maui1911/CodeScope/releases/latest). Pick the asset that matches your machine:

| Asset | Platform |
|---|---|
| **`CodeScope-vX.Y.Z-setup.exe`** | Windows 10 22H2+ / Windows 11 (x64) — Inno Setup installer, per-user, no UAC. Installs to `%LOCALAPPDATA%\Programs\CodeScope`. |
| **`codescope-aarch64-apple-darwin.tar.gz`** | macOS 13+ on Apple Silicon — extract and run `./codescope`. Not notarized yet, so Gatekeeper warns on first launch. |
| **`codescope-x86_64-apple-darwin.tar.gz`** | macOS 13+ on Intel — extract and run `./codescope`. Not notarized yet, so Gatekeeper warns on first launch. |
| **`codescope-x86_64-unknown-linux-gnu.tar.gz`** | Linux x64 — extract and run `./codescope`. |

Every asset has a matching `.sha256` file, and `sha256.sum` lists them all. `CodeScope-vX.Y.Z-windows.zip` is the payload the in-app updater downloads on Windows; use the installer for a fresh install. After that, CodeScope updates itself (see [Updates](#updates)).

> **Upgrading from a `codescope-rs` build (v0.3.0 or earlier):** uninstall `codescope-rs` from *Add/Remove Programs* before running the new `CodeScope-vX.Y.Z-setup.exe`. Your projects, layout, and settings (in `%APPDATA%\CodeScope\`) carry over unchanged.

### Requirements

- `git` on `PATH`
- At least one agent CLI on `PATH` (`claude`, `codex`, `copilot`, `opencode`, `pi`, `gemini`, etc.)
- Optional: the GitHub CLI (`gh`), signed in, for the PR and CI status on worktree rows and for a GitHub board
- Optional: Gitea's `gt` 2.0 or later, signed in, for a Gitea board
- **Windows only:** PowerShell 7+ (`pwsh.exe`) on `PATH`. CodeScope spawns `pwsh.exe` for every terminal tab and for the `-Command "& { <agent> }"` wrapper that auto-types the agent CLI — legacy `powershell.exe` (Windows PowerShell 5.1) is not used. Override with the `CODESCOPE_SHELL` env var if you want a different shell.

> **No Rust toolchain needed** — the release is self-contained.

## Build from source

Only needed if you want to contribute or hack on CodeScope itself.

```pwsh
# Prerequisites: stable Rust toolchain (1.100+, edition 2024), git
cargo build --workspace
cargo run --bin codescope
```

Run the tests:

```pwsh
cargo test --workspace
```

Build a release binary:

```pwsh
cargo build --workspace --release
```

For installer packaging see `installer/CodeScope.iss` and `.github/workflows/release.yml`.

### Running a dev build next to an installed one

Set `CODESCOPE_DEV=1` to run a dev build alongside an installed CodeScope without touching its state:

```pwsh
# Windows (PowerShell)
$env:CODESCOPE_DEV = "1"
cargo run --bin codescope
```

```bash
# macOS / Linux
CODESCOPE_DEV=1 cargo run --bin codescope
```

The dev build gets its own single-instance lock (Windows) and its own `CodeScope.Dev` config and state folders (projects, settings, layout, logs), and shows `CodeScope [dev]` in the window title with a `[dev]` badge in the titlebar. See `CLAUDE.md` for the exact paths per platform.

Give the variable a name instead of `1` to run more than one dev build: `CODESCOPE_DEV=dogfood` uses `CodeScope.Dev.dogfood` folders and lock of its own, and shows `[dev dogfood]`.

## Keyboard shortcuts

App chords use `Ctrl+Shift`, never plain `Ctrl+letter`. Plain `Ctrl+letter` belongs to the agent or shell inside the terminal — `Ctrl+W` is backward-kill-word, `Ctrl+R` reverse history search, `Ctrl+T` transpose, `Ctrl+D` EOF — so CodeScope leaves those alone and passes them straight through. On macOS, `Cmd` works in place of `Ctrl`.

| | |
|-|-|
| `Ctrl+Shift+T` | New session in focused group |
| `Ctrl+Shift+W` | Close tab (twice to collapse an empty group) |
| `Ctrl+Shift+\` | Split the focused group right (`Ctrl+Shift+\|` on US layouts) |
| `Alt+←` / `Alt+→` | Cycle focus between groups |
| `Alt+1`…`Alt+9` | Focus group by index (see the note below) |
| `Ctrl+Tab` / `Ctrl+Shift+Tab` | Next / previous tab |
| `Ctrl+Shift+1`…`Ctrl+Shift+9` | Jump to tab by index |
| `Ctrl+Shift+P` | Command palette |
| `Ctrl+Shift+,` | Open settings (appearance, agents, boards, bot hosts) |
| `Ctrl+Shift+B` | Toggle sidebar |
| `Ctrl+Shift+O` | Toggle overview |
| `Ctrl+Shift+D` | Toggle diff viewer |
| `Ctrl+Shift+I` | Toggle the Control room |
| `Ctrl+Shift+G` | Open the active tab's git remote in the browser |
| `Ctrl+Shift+R` | Open the active tab's pull request in the browser |

In the terminal:

| | |
|-|-|
| `Ctrl+C` | Copy when text is selected, otherwise interrupt (`SIGINT`) |
| `Ctrl+Shift+C` | Copy |
| `Ctrl+Shift+V` | Paste |
| `Ctrl+V` | Paste an image (see above); paste text when the running program has bracketed paste on (Claude Code, vim, modern shells), otherwise sent to the program as `Ctrl+V` |
| `Ctrl+click` | Open a URL or file path |

`Alt+1`…`Alt+9` switches groups even with a terminal focused, so the program running in it never receives those chords. When group N doesn't exist the chord does nothing.

## Repository layout

```
src/             GPUI application shell — AppShell, sidebar, dialogs, views
core/            Pure logic — services, models, no UI references
terminal/        GPUI-native ConPTY/PTY terminal view (codescope-terminal crate)
bots/            The bot host (codescope-bots): its compose file, image and example bots
bots-proto/      What the bot host and CodeScope say to each other
examples/        Standalone diagnostics (PTY smoke test)
assets/          App icon and icon resources
installer/       Inno Setup script for the Windows installer (CodeScope.iss)
scripts/         Windows build helpers (cargo inside an MSVC environment)
tools/           Asset generators (app icon)
dist/            Release-validation helpers (truncating download server)
vendor/          Vendored upstream crates (outside the workspace)
docs/
  ARCHITECTURE.md  Crate and runtime architecture
  DESIGN.md      Design tokens
  DECISIONS.md   ADRs
  bots/          The bot host: design, security, installing one
  guide/         User guide for boards and bots
  RELEASE-VALIDATION.md  Manual checklist before announcing a tag
  MIGRATION-csharp-to-rust.md  Historical note on the 2026-05-14 cutover
  design/        Design reference and HTML UI mockups
  superpowers/   Feature plans and specs
  screenshots/   README imagery
Cargo.toml       Workspace root + the `codescope` binary crate
build.rs         Bakes the version string and embeds the Windows icon
```

> Historical note: through `v0.2.6` the canonical tree was a .NET 10 / WPF
> build at `src/CodeScope.{App,Core,Ui}/`, and the Rust port lived under
> `codescope-rs/`. The C# tree is preserved at tag `legacy/v0.2.6-final`;
> the Rust port was flattened to repo root in cutover-3. See
> [docs/MIGRATION-csharp-to-rust.md](docs/MIGRATION-csharp-to-rust.md)
> for the why and how of the cutover.

## Status

Pre-1.0. The core session / worktree / PR workflows are stable and used daily. The C# implementation was retired in `v0.3.0`, the first Rust-only release (its last build is tagged `legacy/v0.2.6-final`); see `docs/MIGRATION-csharp-to-rust.md`.

See `docs/DECISIONS.md` for the architectural record, and the [merged pull requests](https://github.com/maui1911/CodeScope/pulls?q=is%3Apr+is%3Amerged) for what changed and why.

### Code health

<img src="docs/screenshots/desloppify-scorecard.png" width="100%">

Scored by [desloppify](https://github.com/peteromallet/desloppify).

## Contributing

- Conventional commits (`feat:`, `fix:`, `chore:`, `refactor:`, `test:`, `docs:`).
- Read `CLAUDE.md` and `docs/DECISIONS.md` before proposing architecture changes.
- PRs / issues / code / comments in English.

## License

[**FSL-1.1-ALv2**](LICENSE) — Functional Source License, Version 1.1, with Apache 2.0 future grant.

You can read, fork, self-host, and contribute today. Commercial use that competes with CodeScope is restricted while the license is active; each release automatically converts to Apache 2.0 two years after it's published.
