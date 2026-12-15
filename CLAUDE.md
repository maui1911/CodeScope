# CodeScope — Claude Code Rules

## Project

Cross-platform native app (Rust + [GPUI](https://www.gpui.rs/)) for
orchestrating parallel AI coding agent CLI sessions with Git worktree
isolation. Ships on Windows, macOS (arm64 + x64), and Linux x64.

> The original .NET 10 / WPF implementation was retired on 2026-05-14;
> see [ADR-0022](docs/DECISIONS.md) and
> [docs/MIGRATION-csharp-to-rust.md](docs/MIGRATION-csharp-to-rust.md).
> The last buildable C# tree is tagged `legacy/v0.2.6-final`. If you
> are reading historical PRs, expect `src/CodeScope.*/` references that
> no longer exist on `main`.

## Technology decisions (non-negotiable)

- Rust (stable toolchain) — workspace at repo-root `Cargo.toml`
- [GPUI](https://www.gpui.rs/) for the application shell — do not
  suggest egui, iced, or web frontends
- `codescope-terminal` (GPUI-native ConPTY/PTY) for terminal hosting —
  do not suggest xterm.js + WebView2 or wrapping VS Code's terminal
- Shell out to `git` — do not suggest `git2`/libgit2 bindings
- `serde_json` for on-disk state — do not introduce other JSON crates
- `self_update` crate for the in-app update's extract + self-replace;
  detection asks github.com's release pages through `reqwest`
  ([ADR-0034](docs/DECISIONS.md)). Inno Setup for the Windows
  installer. Velopack was retired in #244 after three release-cycle
  crashes; do not reintroduce it.

## Design reference

UI/UX decisions live in `docs/DESIGN.md` and `docs/DECISIONS.md`.
Mirror established patterns in the existing GPUI views and the
`AppShell` / `MainViewModel` parallel when adding features; document
intentional deviations in `docs/DECISIONS.md`.

## Style

- Idiomatic Rust 2024 (workspace pins `edition = "2024"` — needs
  Rust 1.100+)
- **Do not run `cargo fmt`.** The local rustfmt (1.9.0-stable)
  disagrees with whatever formatted this tree and rewrites all 59
  files — and it does that even when given a single file argument
  (`cargo fmt -- src/app.rs`). There is no CI fmt gate, so the only
  cost of skipping it is nothing; the cost of running it is a
  thousand-line diff nobody asked for. Hand-format the hunks you
  touch to match their surroundings
- `cargo clippy --workspace --all-targets` clean on changed files
- Prefer `?` over `match`/`unwrap` for error propagation; reserve
  `unwrap` for proven invariants with a one-line `// SAFETY:` style
  comment explaining why
- Module names `snake_case`, types `CamelCase`
- 4-space indent, 100 char line length guideline (Rust default)

## Builds

- Build into the worktree's own `target`: no `--target-dir`, no
  `CARGO_TARGET_DIR`. Cleanup after the merge removes it with the
  worktree; any other folder stays behind
- Leave the dev profile to `Cargo.toml` (ADR-0030). A
  `CARGO_PROFILE_DEV_*` variable, `--config profile…` or a switched
  `CARGO_INCREMENTAL` on one command gives the crates new hashes, and
  cargo builds them again next to the first copy
- To run a build while you keep building, copy the exe out of
  `target/debug` and start the copy. A running exe locks the file
  cargo writes next

## Running side-by-side with an installed build

The user develops CodeScope *inside* CodeScope — the installed build
hosts the sessions that work on this repo, so closing it to test a dev
build would kill every other project's session. Dev runs therefore
need to coexist with the installed app.

Start the dev build with the `CODESCOPE_DEV` env var set:

```pwsh
# Windows (PowerShell)
$env:CODESCOPE_DEV = "1"
cargo run --bin codescope
```

```bash
# macOS / Linux
CODESCOPE_DEV=1 cargo run --bin codescope
```

`codescope_core::paths::AppPaths::detect()` resolves the env var once
at process start and redirects (paths come from `AppPaths` accessor
methods — `projects_file()`, `layout_file()`, `window_file()`,
`settings_file()`):

- single-instance mutex → `Local\CodeScope.SingleInstance.Dev`
  (Windows only)
- Windows: `%APPDATA%\CodeScope\` → `%APPDATA%\CodeScope.Dev\`
  (`projects.json`, `settings.json`);
  `%LOCALAPPDATA%\CodeScope\` → `%LOCALAPPDATA%\CodeScope.Dev\`
  (`layout.json`, `window.json`, `console.log`, `crash.log`)
- Linux: `~/.config/CodeScope/` → `~/.config/CodeScope.Dev/` (config);
  `~/.local/state/CodeScope/` → `~/.local/state/CodeScope.Dev/` (state)
- macOS: `~/Library/Application Support/CodeScope/` →
  `~/Library/Application Support/CodeScope.Dev/` (both config and
  state — Apple's HIG keeps them together)
- window title → `CodeScope [dev]` (taskbar / alt-tab), plus a
  matching accent-coloured `[dev]` badge next to the wordmark in the
  custom titlebar. Installed builds stay `CodeScope`

A name instead of `1` gives a dev slot of its own, so two dev builds
can run side by side: `CODESCOPE_DEV=dogfood` uses
`CodeScope.Dev.dogfood` folders, the
`Local\CodeScope.SingleInstance.Dev.dogfood` mutex and the title
`CodeScope [dev dogfood]`. Characters other than ASCII letters,
digits, `-` and `_` become `-`, and the name stops at 32 characters.
`CODESCOPE_DEV=1` stays the `CodeScope.Dev` slot above.

The Dev store is independent — projects opened in the dev build are
separate from the installed build's projects. Typical loop: keep the
installed build running with real work, launch dev with a subset of
projects (or different ones) to exercise changes. Claude telemetry
tails at `~/.claude/projects/…` are shared by design — two
FSWatchers, no state conflict.

When adding new on-disk state, thread it through the `paths` module so
dev-mode separation keeps working.

## Workflow

- To pick up where the last session left off, read `git log` and the
  merged PR bodies — they carry the reasoning, the verification, and
  the review round. (There used to be a `docs/HANDOFF.md` narrating
  every session; it grew to 3600 lines, nobody read it, and updating
  it cost a PR per session. Removed 2026-08-16 — `git log` has it.)
- Read `docs/DECISIONS.md` before proposing architecture changes
- Write the test first for `codescope-core` services (TDD for logic,
  not UI). Tests live next to the code they cover, behind
  `#[cfg(test)]`
- Live-test a UI change with the `live-test` skill before you list
  anything under *Test by hand* in a PR
- Keep commits focused; one concern per commit
- Never commit new work directly to `main` — always create a feature
  branch and open a PR (even for small changes). `main` is protected;
  pushing to it bypasses review
- Write the PR body as the durable record: what broke, the root cause,
  how it was verified, and anything left unproven. That body is what a
  future session reads instead of a handoff file, so it has to stand on
  its own
- Never leave `TODO` / `FIXME` without a linked issue number
- A PR that changes how the board behaves, a card line, a bell or a
  setting updates the user guide in `docs/guide/` in the same PR. A new
  card line gets a `CardState` in `src/guide.rs` and an entry in
  `docs/guide/reference/card-states.md`; the guide tests fail when a
  card state or a bell has no entry in the reference
