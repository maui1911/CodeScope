# Files

The files CodeScope and the agent use in a dispatch's worktree, and in CodeScope's own folders.

## In the worktree

| File | Written by | Read by | What it holds |
| --- | --- | --- | --- |
| `.codescope/dispatch.md` | CodeScope, when a round starts | the agent | The round's task: the item, the findings and answers, and the handover rules. |
| `.codescope/findings.md` | the agent, in the research round | CodeScope | The findings. CodeScope checks their sections and posts them on the issue, or on the pull request for a pull request item. |
| `.codescope/reply.md` | the agent, in a review round or after a forwarded comment | CodeScope | A reply that CodeScope posts on the pull request, and then removes. |
| `.codescope/setup.log` | the setup | you | The output of the setup script or the setup command. |
| `.codescope/.setup.ps1`, `.codescope/.setup.sh` | CodeScope | PowerShell or `sh` | The copy of the setup script that runs. |
| `.codescope/take.log` | the take | you | The output of the take script or the take command. |
| `.codescope/.take.ps1`, `.codescope/.take.sh` | CodeScope | PowerShell or `sh` | The copy of the take script that runs. |
| `.codescope/leave.log` | the leave | you | The output of the leave script or the leave command. |
| `.codescope/.leave.ps1`, `.codescope/.leave.sh` | CodeScope | PowerShell or `sh` | The copy of the leave script that runs. |
| `.codescope/teardown.log` | the teardown | nobody | The output of the teardown script or the teardown command. It goes with the worktree, so its last lines are in the bell or the toast when the teardown fails. |
| `.codescope/.teardown.ps1`, `.codescope/.teardown.sh` | CodeScope | PowerShell or `sh` | The copy of the teardown script that runs. |

CodeScope adds all of these to the worktree's `.git/info/exclude`, so they don't make the worktree
dirty and never end up in a commit.

Findings follow a fixed shape: `## Cause` before `## Approach`, both with text, and when there are
choices to make a last section `## Decision points`, with each point as `### B1 <question>`,
lettered options and a line `Advice: <letter>, <reason>`. When the shape is off, the card says
[Findings incomplete](card-states.md#findings-incomplete). The task in `.codescope/dispatch.md`
spells the shape out for the agent, and the [board protocol](../../board-protocol.md) defines it.

## In the repository

| File | What it does |
| --- | --- |
| `.codescope/setup.ps1` | The setup script on Windows. Runs with PowerShell in each new worktree before the agent starts. |
| `.codescope/setup.sh` | The setup script on macOS and Linux. Runs with `sh -e`, or with the interpreter its shebang names. |
| `.codescope/take.ps1`, `.codescope/take.sh` | The take script. Runs each time an item takes a worktree, after the setup. |
| `.codescope/leave.ps1`, `.codescope/leave.sh` | The leave script. Runs before the next item takes the worktree, and at the item's cleanup. |
| `.codescope/teardown.ps1` | The teardown script on Windows. Runs with PowerShell right before a worktree where a setup ran is removed. |
| `.codescope/teardown.sh` | The teardown script on macOS and Linux. Runs as the setup script does. |

These scripts always come from the remote's default branch, never from the item's branch, so a
pull request can't change what runs on your computer. They run with `CODESCOPE_PROJECT` and
`CODESCOPE_WORKTREE` set; the take and the leave also get the item. A worktree that already ran
the same setup script at the same commit doesn't run it again. What the scripts make should be
ignored by git, or cleanup keeps the worktree for it. See
[Set up a project for dispatch](../how-to/project-settings.md).

The teardown script comes from the default branch too, with the same variables set, and runs in
the worktree while it is still there, so it can read the worktree's own files, such as a `.env`.
See [Stop what the setup started](../how-to/project-settings.md#stop-what-the-setup-started).

## Skills

Each round tells the agent to use a skill, `research`, `implement`, `address-review` or `repair`
unless the project names another. The agent looks for `<folder>/skills/<name>/SKILL.md` in the
worktree first, then in your home folder, where `<folder>` is one of `.claude`, `.agents`,
`.codex`, `.gemini`, `.opencode` and `.github`. Without one, CodeScope's own prompt runs.

A skill replaces only the *Work* paragraph of `.codescope/dispatch.md`, CodeScope's own work for
the round. The item and the handover rules stay. See
[Write a skill per round](../how-to/prepare-a-repository.md#write-a-skill-per-round).

## In CodeScope's folders

| File | What it holds |
| --- | --- |
| `settings.json` | The boards, *Dispatches at the same time*, *Free space a start needs*, the bells and the agent profiles. See [Settings](settings.md). |
| `projects.json` | The projects, each project's dispatch settings and the projects it may reach without asking, and on each worktree the record of its dispatch: the item, the round, the findings and the pull request. |
| `board.log` | A line for each error the board shows: the time in UTC, the board, the item's number, what failed and the whole message, not the excerpt on the card or in the toast. A setup, take or leave that failed adds the path of its own log. A board that can't be read gets a line when the reads start failing and one when it reads again. |
| `board.prev.log` | The lines before those in `board.log`, which moves here once it holds 1 MB. |
| `update.log` | Each update check's route and outcome. |
| `bot_hosts.json` | The bot hosts this CodeScope is paired with: each host's address, name and id, and this device's id, scopes and token. Only your user can read it on Linux and macOS. See [Pair with a bot host](../how-to/pair-a-bot-host.md). |
| `agent_mcp.json` | The MCP server Claude Code gets when it may [reach the agents of other projects](../how-to/reach-other-projects.md). Written at each start. |
| `agent_link.json` | The port and the token with which that server reaches the running CodeScope, new at each start. Only your user can read it on Linux and macOS. |

`settings.json` and `projects.json` are in the folder [Settings](settings.md) names. The other
files are in CodeScope's state folder: `%LOCALAPPDATA%\CodeScope\` on Windows, `~/.local/state/CodeScope/` on
Linux and `~/Library/Application Support/CodeScope/` on macOS. A dev build keeps its own, in a folder
of its own; see [Run a dev build next to the installed one](../how-to/second-dev-build.md).

A line in `board.log` looks like this:

```text
2026-12-01T15:11:46Z https://github.com/users/you/projects/2 #605 Couldn't start implementation on #605: The take command exited with 1: … (see .codescope/take.log) · log: D:\src\app.worktrees\605-fix\.codescope\take.log
```
