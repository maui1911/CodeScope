---
name: live-test
description: Live-test a CodeScope UI change on Windows in a dev slot of its own, driving the window with posted clicks and the wheel and reading screenshots, without taking the user's focus. Use before listing anything under "Test by hand".
---

# Live test

The user works next to the window you test, in the installed build and in the dogfood build (`CodeScope [dev dogfood]`). So every step below leaves their focus, their builds and their boards alone. `LiveTest.psm1` next to this file does the Win32 part.

## Steps

1. **Sort the steps.** Go through the change's manual steps. Everything you can do with a click, the wheel, typing into a dialog's text field or a look is yours. Only these go under *Test by hand*: typing into a terminal (posted keys never reach it without focus), a key with a modifier (Ctrl+V, Shift+Tab), a second GitHub account, and another OS.

2. **Start a copy of your build**, so the running exe never locks your next build. Build in the worktree's own `target` and copy the exe into a folder for the slot. The exe has its assets built in, so the copy runs on its own:

   ```pwsh
   cargo build --bin codescope
   New-Item -ItemType Directory -Force target/live535 | Out-Null
   Copy-Item target/debug/codescope.exe target/live535/
   ```

   Don't build with a `--target-dir` of its own: that builds every crate again, minutes and gigabytes per test. For a newer build, `Stop-LiveSlot -KeepFolders`, copy again and start with `-Reuse`.

3. **Start a slot.** Name it after the issue, such as `w535`. Each PowerShell call is a new process, so import the module in every call:

   ```pwsh
   Import-Module ./.claude/skills/live-test/LiveTest.psm1
   Start-LiveSlot -Slot w535 -Exe target/live535/codescope.exe -Settings $settings -Projects (New-LiveProjects -Path $dir)
   ```

   The slot starts from empty folders (`-Reuse` keeps the last run's). It gets its own lock and window title (`CodeScope [dev w535]`), and a fixed window size from `-Bounds`. Seed only what the test needs, see [Seeds](#seeds). Done when it returns a window with `Foreground : False`.

4. **Drive it in a loop:** take a shot, read the PNG, click a pixel of that PNG, wait for the app, take the next shot.

   ```pwsh
   Save-LiveShot -Slot w535 -Path $png                      # add -Region x,y,w,h to read less
   Send-LiveClick -Slot w535 -X 850 -Y 380                  # -Button Right, -Double
   Send-LiveWheel -Slot w535 -X 1266 -Y 700 -Notches -3     # negative scrolls down
   Send-LiveText -Slot w535 -Text 'https://example.com/a'   # into the focused text field; click it first
                                                            # no Enter, Tab or Escape: click the button instead
   Open-LiveTab -Slot w535                                  # finds the tab strip's + by its pixels
   ```

   Keep shots in your scratchpad, outside the repo. Coordinates are pixels of `Save-LiveShot`'s image. Take a new shot after anything that moves the layout. The board scrolls as a whole, so a wheel moves every column. Find targets that move, like the `+`, with `Find-LiveInk` on a shot, not at a fixed point. Done when every step you sorted as yours has a shot that shows its result.

5. **Check the focus.** `(Get-LiveWindow -Slot w535).Foreground` stays `False` through the test. If it turns `True`, call `Restore-LiveForeground -Slot w535` and say so in the PR.

6. **Close and clean up:** `Stop-LiveSlot -Slot w535`. It checks the title and exe path, closes the window, waits for the exit and removes the slot's folders. Then clean up the [GitHub fixtures](#github-fixtures). Done when `Stop-LiveSlot` returns without a warning, and no fixture issue is open and no test branch is left.

7. **Report.** Put what you tested live under the PR's evidence, with what each shot showed. *Test by hand* keeps only the steps from step 1 that are left.

When the helpers seem broken, run `smoke.ps1 -Exe <exe>` next to this file. It starts a fresh slot, opens a tab with `+`, checks the focus and cleans up.

## Guardrails

- Hand the foreground back; never give it to the dev window. A key the user meant for their own window once landed in a dev window and answered a test question. `Start-LiveSlot` hands it back while the window opens. When Windows refuses, it taps Alt first, as GPUI does to take it.
- Close a slot with `Stop-LiveSlot` only. It closes the window it started and nothing else. When a window won't close, take a shot and look for a dialog. Leave CodeScope, `claude.exe` and the dogfood build running.
- Use your own slot name. `1` and `dogfood` belong to the user's builds, and the module refuses them.
- Use the test board, `https://github.com/users/maui1911/projects/1`. Board 2 is the dogfood board, and every CodeScope that has it dispatches its moves.

## Seeds

`-Settings` and `-Projects` take a hashtable (or JSON text) for the slot's `settings.json` and `projects.json`. Without settings, the default agent is Claude Code, so `+` in a project starts a real `claude`. Seed a marker agent unless the test needs one:

```pwsh
$settings = @{
    defaultAgent = 'marker'
    agents = @(@{ id = 'marker'; displayName = 'Marker'; command = 'Set-Content'
                  newSessionArgs = @('-Path', $markerFile, '-Value', 'opened'); isDefault = $true })
    boards = @(@{ url = 'https://github.com/users/maui1911/projects/1'; columns = @{}
                  addedAt = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ss.fffZ') })
}
```

A tab types the agent's command into PowerShell, so a cmdlet works as `command`. `Get-LiveSlotFolders -Slot w535` gives the config and state folders. The state folder holds `stderr.log`, `boot.log` and `layout.json`.

## GitHub fixtures

A board item that a test dispatches starts a real agent in a worktree, so:

- Create throwaway issues in `maui1911/CodeScope` titled `Live test of … (throwaway)`, with this body: `Live test of <what> (#<pr>). Do nothing: change no files, push nothing, open no pull request, post no comment. Stop at once.` Add them with `gh project item-add 1 --owner maui1911 --url <issue> --format json`, which gives the item id. Move them with `gh project item-edit --project-id <project> --id <item> --field-id <Status> --single-select-option-id <column>`. The project id comes from `gh project view 1 --owner maui1911 --format json`, and the Status field's id and its columns' ids from `gh project field-list 1 --owner maui1911 --format json`.
- A dispatch needs a project for the repo in the slot: `New-LiveProjects -Path D:\Dev\private\CodeScope`. Its worktrees land in `CodeScope.worktrees`.
- To make a move count as made *before the board was added*, make the move first, then seed `addedAt` with the time after it. If the slot already runs, stop it, then start it again with `-Reuse` and new `-Settings`.
- Afterwards, close every fixture issue. Check that no branch or worktree named after them is left: `git branch --list '<n>-*'`, `git ls-remote --heads origin '<n>-*'`, `git worktree list`.

## Why it works this way

- **DPI.** Windows rescales a posted click by the display scale when the sending process isn't DPI aware. At 125%, a click aimed at `+` then lands 25% further out and does nothing. The module makes its process per-monitor aware at import and refuses to load otherwise. A script of your own that posts clicks needs `SetProcessDpiAwarenessContext(-4)` first.
- **Posted input.** Clicks are `WM_MOUSEMOVE`, then `WM_LBUTTONDOWN` (wParam 1) and `WM_LBUTTONUP`, in client coordinates. `WM_MOUSEWHEEL` takes screen coordinates and ±120 per notch in wParam's high word. Text is `WM_CHAR`, one per UTF-16 unit. GPUI hands it only to an input handler, and only a dialog's focused text field registers one (`text_field::TypedText`, #596), which types each character as a key press. A space is a posted `WM_KEYDOWN` of the space bar, as GPUI reports that key without a character and a field can miss it. A terminal tab has none, so posted text never reaches it. A posted `WM_KEYDOWN` reads Shift and Ctrl from `GetKeyState`, which posting doesn't change, so it can't press a key with a modifier.
- **Shots.** `PrintWindow` with `PW_RENDERFULLCONTENT` renders the window even when others cover it.
- **Console.** A debug build is a console app. Started in a console of its own, it opens a Windows Terminal window that takes the foreground. `Start-LiveSlot` starts it in the caller's hidden console, with stdout and stderr going to the state folder.
- **The slot.** `Start-LiveSlot` sets `CODESCOPE_DEV` itself. A tab of CodeScope clears it, so you can't rely on it from your environment (#534).
