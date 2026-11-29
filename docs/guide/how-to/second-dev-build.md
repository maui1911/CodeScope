# Run a dev build next to the installed one

Run a CodeScope built from source while the installed one keeps hosting your sessions. Each build
then has a slot of its own: its own projects, boards, settings and window.

## Start a dev build

Set `CODESCOPE_DEV` before you start it:

```powershell
$env:CODESCOPE_DEV = "1"
cargo run --bin codescope
```

```sh
CODESCOPE_DEV=1 cargo run --bin codescope
```

The window title reads `CodeScope [dev]`, with a `[dev]` badge next to the wordmark. Its files live
in folders of its own:

| OS | Settings and projects | Layout, window and logs |
| --- | --- | --- |
| Windows | `%APPDATA%\CodeScope.Dev\` | `%LOCALAPPDATA%\CodeScope.Dev\` |
| macOS | `~/Library/Application Support/CodeScope.Dev/` | the same folder |
| Linux | `~/.config/CodeScope.Dev/` | `~/.local/state/CodeScope.Dev/` |

The dev build starts without projects or boards. Add the ones you want to try it on.

## Run more than one

A name instead of `1` gives a slot of its own, so two dev builds can run side by side:

```sh
CODESCOPE_DEV=dogfood cargo run --bin codescope
```

That slot uses `CodeScope.Dev.dogfood` folders and the title `CodeScope [dev dogfood]`. Characters
other than ASCII letters, digits, `-` and `_` become `-`, and the name stops at 32 characters.

## Keep each board in one CodeScope

Add a board to one CodeScope only. GitHub shows every CodeScope of yours as you, so two of them with
the same board would both take the same moves and start the same dispatch twice. Give the dev build
a test board of its own, or remove the board from the installed one first.

Claude Code's transcripts in `~/.claude/projects/` are shared by both builds. That is safe: each
only reads them.
