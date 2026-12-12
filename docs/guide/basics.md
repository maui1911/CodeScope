# Projects, worktrees, tabs and agents

The board builds on four things CodeScope has without it. This page names them the way the rest of
the guide does. The [README](../../README.md) describes every feature.

## Projects

A project is an entry in the sidebar: a local folder, normally a git repository, with its worktrees
and sessions. *Add project* adds an existing folder, clones a Git URL, or saves a remote-shell
command. The sidebar reads **Projects → Worktrees → Sessions**.

For the board, a project belongs to every repository any of its remotes points to: `origin` and
`upstream` both count. That is how a board item finds the project that works on it.

## Worktrees

A worktree is a second checkout of the same repository, on a branch of its own. Right-click a project
and choose *New worktree from branch…*: CodeScope runs `git worktree add -b` under
`<repo>.worktrees/`. Worktrees made outside CodeScope show up in the sidebar within 5 seconds.

Agents in different worktrees never touch each other's files. A dispatch therefore always gets a
worktree of its own, named after its branch, such as `540-docs-a-user-guide-for-the-board-system`.

## Tabs and sessions

A tab is a terminal. A session is the agent conversation that runs in it. Each live session has a
row under its worktree in the sidebar, with a dot: busy or idle. Closed sessions stay under their
worktree as history, and reopening one resumes the conversation.

`Ctrl+Shift+\` splits the work area into groups of tabs side by side.

A dispatch opens its session in a hidden tab: its agent works out of view, and the tab strip stays
for your own work. *N out of view* in the status bar lists the hidden tabs with their busy or idle
dot. Any of these shows a hidden tab, where you can read along and type into it:

- *Open tab* in the item's drawer;
- its entry in the bell, such as *#N is waiting for you*;
- its session's row in the sidebar;
- a pick from the *N out of view* list.

*Hide tab* in a tab's right-click menu puts any tab out of view again. Closing a tab is different: it
ends the agent in it, and with that the round that runs.

The board takes the work area's place while it is open. *← Back to workspace* or *Board* in the
sidebar footer brings your tabs back, and so does anything that shows a tab: a session's row in the
sidebar, a double-click on a worktree or a closed session, *Open session* or *New session* in a
sidebar menu, an entry in the bell, a pick from *N out of view*, or *Open tab* in an item's drawer.
A click that only selects a project or a worktree leaves the board open.

## Agents

An agent is a CLI that runs in a tab: `claude`, `codex`, `copilot`, `opencode`, `pi` and `gemini`
are built in. *Settings → Agents* picks the default agent, and gives an agent extra arguments,
such as Claude Code's [permission mode](how-to/permission-mode.md). Each project can pick another
agent. *Project settings…* can pick a CLI per phase for dispatches; see
[Set up a project for dispatch](how-to/project-settings.md).

CodeScope reads each agent's own session files for the tab's state, model and token use. That is
how it knows a session is busy or idle, and when a round has ended.

## The bell

The bell in the status bar keeps a list of what happened, with an unread dot. Its entries come from
tabs and from boards:

| Entry | When |
| --- | --- |
| Ready | An agent finished its turn: *Turn complete*, with how long it took. |
| Needs attention | A session waits on you, with a question or a permission prompt. For Claude Code, CodeScope tells from its terminal title; see [how CodeScope tells an agent waits on you](explanation/waiting-on-you.md). |
| Update available | A newer CodeScope release is out. |
| A bot asks you | A bot of a paired host asks you something. See [Watch your bots](how-to/watch-your-bots.md). |
| Board entries | See [Bells and toasts](reference/notifications.md). |

Click an entry to jump to its tab, to the item's card on the board, or to the Control room. While
CodeScope isn't the active window, a finished turn, a session that waits or a bot's ask also raises
an OS notification.

## Updates

CodeScope looks for a newer release 15 seconds after it starts and then every 3 hours. *Check for
updates* in the command palette (`Ctrl+Shift+P`) looks at once. A newer release shows a toast,
*CodeScope vX.Y.Z is available*, with *Update*, and adds *Update available* to the bell.

| Toast | Says |
| --- | --- |
| CodeScope vX.Y.Z is available | The version you run. *Update* downloads and installs it; on macOS it opens the release page. |
| Update installed | *Restart CodeScope to activate.* *Restart* starts the new version. |
| CodeScope is up to date | The version you run. Only after *Check for updates*. |
| Update check failed | Why. When GitHub's limit for checks without sign-in is used up on your network: *Trying again at 09:46.*, and CodeScope tries again then. |
| Update failed | Where the download or install stopped. |

The check and the download use github.com's release pages, not GitHub's API, so other people on
your network who use up the API's limit don't stop them. Each check's route and outcome goes to
`update.log`; see [Logs](#logs).

## Logs

Two logs in CodeScope's state folder tell afterwards what happened: `%LOCALAPPDATA%\CodeScope\` on
Windows, `~/.local/state/CodeScope/` on Linux and `~/Library/Application Support/CodeScope/` on
macOS.

| File | What it holds |
| --- | --- |
| `update.log` | Each update check's route and outcome. |
| `board.log` | A line for each error the board shows, with the whole message. A toast goes away after 8 seconds and a card shows only the end of the message, so read here what went wrong afterwards, also after a restart. At 1 MB it moves to `board.prev.log`. |

What a line in `board.log` holds is in [Files](reference/files.md#in-codescopes-folders).
