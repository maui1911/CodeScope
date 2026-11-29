# Set Claude Code's permission mode

A dispatched Claude Code session asks for permission the same way as any session you start
yourself. An unanswered permission prompt stops the round until you answer it in the tab; the card
then says [Waiting for your answer](../reference/card-states.md#waiting-for-your-answer) within
seconds, or [May be waiting for you](../reference/card-states.md#may-be-waiting-for-you) after 3
minutes when CodeScope can't read Claude Code's terminal title, such as inside tmux.

To let sessions do more on their own, pick a permission mode in CodeScope's settings, or set one in
Claude Code's own settings.

## Pick the mode in CodeScope

1. Open *Settings* with the gear in the status bar or `Ctrl+Shift+,`, and pick *Agents*.
2. Click *Claude Code* in the list.
3. Under *Permission mode*, pick a mode, then click *Save*.

CodeScope then adds `--permission-mode <mode>` to every Claude Code session it starts or resumes:
from the sidebar, for a dispatch, and when it brings back your tabs after a restart. `acceptEdits`
accepts file edits without asking; `plan` only plans. Claude Code's
[settings documentation](https://docs.anthropic.com/en/docs/claude-code/settings) lists every mode.
`bypassPermissions` may ask you once in the tab to accept it, and a dispatch waits for that answer
like for any other.

*Not set* adds no flag, so the mode from Claude Code's own settings applies, as described below.

A session that already runs keeps the mode it started with; switch it in its tab with Shift+Tab.
The new mode applies from its next start or resume.

Other agents have no mode to pick. Type their own flag under *Extra arguments* on the same page.
CodeScope adds those to every new and resumed session of that agent too.

## Set `defaultMode` in Claude Code

1. Pick the settings file:

   | File | Applies to |
   | --- | --- |
   | `~/.claude/settings.json` | every Claude Code session of yours, in every project |
   | `.claude/settings.json` in the repository | every session in that repository, for everyone who checks it out |

   `.claude/settings.local.json` doesn't work for dispatches: git ignores it, so a new worktree
   doesn't have it.
2. Add the mode under `permissions`:

   ```json
   {
     "permissions": {
       "defaultMode": "acceptEdits"
     }
   }
   ```

   The same settings documentation lists the `allow` and `deny` rules that fine-tune a mode.
3. For `.claude/settings.json`, commit it and merge it into the default branch, so new worktrees get
   it.

The mode applies to new and resumed sessions alike. A mode picked in CodeScope is a command-line
flag, and that flag beats `defaultMode`.

## Clean up a hand-written agents list

Before Settings could pick the mode, the way to pass the flag was an `agents` list in CodeScope's
`settings.json` that repeated `--permission-mode` in `newSessionArgs`, `resumeArgs` and
`resumeByIdArgs`. Such a list still works. Once you pick the mode in Settings, delete the list, or
take the flag out of it, so the mode lives in one place and the built-in profiles follow CodeScope
again. See [Agent profiles](../reference/settings.md#agent-profiles).
