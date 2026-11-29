# Set Claude Code's permission mode

A dispatched Claude Code session asks for permission the same way as any session you start
yourself. CodeScope doesn't change its permission mode. An unanswered permission prompt stops the
round until you answer it in the tab; the card then says
[Waiting for your answer](../reference/card-states.md#waiting-for-your-answer) within seconds, or
[May be waiting for you](../reference/card-states.md#may-be-waiting-for-you) after 3 minutes when
CodeScope can't read Claude Code's terminal title, such as inside tmux.

To let dispatched sessions do more on their own, set the mode in Claude Code's own settings.

## Set `defaultMode`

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

   `acceptEdits` accepts file edits without asking; `plan` only plans. Claude Code's
   [settings documentation](https://docs.anthropic.com/en/docs/claude-code/settings) lists every
   mode, and the `allow` and `deny` rules that fine-tune it.
3. For `.claude/settings.json`, commit it and merge it into the default branch, so new worktrees get
   it.

The mode applies to new and resumed sessions alike. A session that already runs keeps the mode it
started with; switch it in its tab with Shift+Tab.

## Why not a command-line flag

An agent profile in CodeScope's `settings.json` can add `--permission-mode` to `newSessionArgs`.
That flag is lost when CodeScope resumes the session, with `claude --resume <id>`: when Ready
continues a research session whose tab was closed, and when CodeScope restarts. The round then runs
in the default mode again. A non-empty `agents` list also replaces every built-in profile. See
[Settings](../reference/settings.md#agent-profiles).
