# Settings

Every setting that changes how the board works. CodeScope keeps them in two files, and the bot
hosts in a third, [`bot_hosts.json`](#settings--bot-hosts):

- `settings.json` holds the agents, the boards, the dispatch limit, the free space a start needs
  and the bells.
- `projects.json` holds each project's settings and each dispatch's record on its worktree.

| OS | Folder |
| --- | --- |
| Windows | `%APPDATA%\CodeScope\` |
| macOS | `~/Library/Application Support/CodeScope/` |
| Linux | `~/.config/CodeScope/` |

A dev build started with `CODESCOPE_DEV` uses a folder of its own, such as `CodeScope.Dev`. See
[Run a dev build next to the installed one](../how-to/second-dev-build.md).

## Settings → Agents

The page lists the agents. Click one to show its settings next to the list.

| Label | Key in `settings.json` | Default | What it does |
| --- | --- | --- | --- |
| Default agent | `defaultAgent` | Claude Code | The agent a new session starts, and a project that doesn't pick one. |
| Extra arguments | `agentOverrides.<id>.args` | none | Added to every new and resumed session of that agent, after its own arguments. CodeScope types the command into the shell, so quotes work the way the shell reads them. |
| Permission mode | `agentOverrides.<id>.permissionMode` | Not set | Claude Code only. Adds `--permission-mode <mode>` to every new and resumed session. *Not set* leaves the mode to Claude Code's own settings. See [Set Claude Code's permission mode](../how-to/permission-mode.md). |
| Reach the agents of other projects | `agentOverrides.<id>.reachProjects` | off | Claude Code only. Gives every new and resumed session the tools to find another project's agent, or to start one. See [Let an agent ask the agent of another project](../how-to/reach-other-projects.md). |

A changed agent applies from the next session that starts or resumes; a session that runs keeps
what it started with.

## Settings → Boards

| Label | Key in `settings.json` | Default | What it does |
| --- | --- | --- | --- |
| The sign-in banner | none | | Says whether `gh` is signed in and its token has the `project` scope. Without that scope, CodeScope can't move items. Shown while there is no board, or a GitHub board. |
| Boards, *+ Add board*, *Remove* | `boards[].url`, `boards[].addedAt` | none | The boards CodeScope reads. Moves made before `addedAt` start nothing. |
| The `gt` account of a Gitea board | `boards[].gitea` | none | The `gt` account a Gitea board is read and moved with: its instance URL and user, never a token. *+ Add board* sets it. A board added through `tea` kept `boards[].tea`, with the login's name besides; CodeScope reads it as the same account and saves it as `gitea`. See [Add a Gitea board](../how-to/add-a-board.md#add-a-gitea-board). |
| Dispatches at the same time | `dispatchLimit` | 3 | How many of your dispatches run at once. Items in Researching and In progress count. More [wait for a slot](card-states.md#waits-for-a-slot). |
| Free space a start needs | `dispatchFreeSpaceGb` | 5 | GB a round needs free on the drive of its worktree, and of its repository when that is on another drive. With less, the item [waits for disk space](card-states.md#waits-for-disk-space). 0 turns the check off. |
| Notify me when: Findings are ready | `notify.findings` | on | Rings [Findings are ready](notifications.md#findings-are-ready). |
| Notify me when: A dispatch needs you | `notify.needsYou` | on | Rings [A dispatch needs you](notifications.md#a-dispatch-needs-you). |
| Notify me when: A session may be waiting for you | `notify.mayBeWaiting` | on | Rings [A session may be waiting for you](notifications.md#a-session-may-be-waiting-for-you). |

## Settings → Bot hosts

The bot hosts this CodeScope is paired with. They are kept in `bot_hosts.json` in CodeScope's
state folder, not in `settings.json`, and change at once, without *Save*. See
[Pair with a bot host](../how-to/pair-a-bot-host.md).

| Label | Kept as | What it does |
| --- | --- | --- |
| *+ Add host* | `hosts[]` | Pairs with a host: its address and a code from `codescope-bots ctl pair`. |
| A host's last line | none | What CodeScope found when it asked the host, as the page opened. |
| *Pair again* | `hosts[]` | Shown when the host signed this device out. Opens *+ Add host* with the address filled in. |
| *Phones* | none | Shown while the host is online and serves the phone page. Lists the host's phones, pairs one with a QR code, and signs one out. See [Pair a phone with a bot host](../how-to/pair-a-phone.md). |
| *Forget* | `hosts[]` | Deletes the device token for that host. The host keeps the device until it is revoked there. |

## Board settings

*Board settings* in the board panel's header, per board:

| Label | Key in `settings.json` | Default | What it does |
| --- | --- | --- | --- |
| Map columns | `boards[].columns`, `boards[].remappedAt` | by name | The column each role uses. See [Columns](columns.md#board-settings). |
| Projects | `boards[].projects` | Ask every time | The project that works on items of a repository that several projects have a remote for. |

## Project settings

*Project settings…* in a repository project's context menu in the sidebar. These are yours, not
the repository's: they live in `projects.json`, under the project's `dispatch` key. A field left
empty keeps the default.

| Section | Label | Key | Default | What it does |
| --- | --- | --- | --- | --- |
| SETUP | Setup command | `setupCommand` | Nothing runs | Runs in each new worktree whose default branch has no setup script, before the agent starts: with PowerShell on Windows, `sh -e` elsewhere. |
| SETUP | Take command | `takeCommand` | Nothing runs | Runs each time an item takes a worktree, after the setup, when the default branch has no take script. See [Run a script each time an item takes a worktree](../how-to/project-settings.md#run-a-script-each-time-an-item-takes-a-worktree). |
| SETUP | Leave command | `leaveCommand` | Nothing runs | Runs before the next item takes the worktree, and at the item's cleanup, when the default branch has no leave script. |
| SETUP | Stop after … minutes | `setupMinutes` | 30 | How long the setup, the take and the leave may each run before they stop the round. 1 to 1440. |
| SETUP | Teardown command | `teardownCommand` | Nothing runs | Runs the same way right before a worktree where a setup ran is removed, when the default branch has no teardown script. |
| WORKTREES | A new worktree per item, or These worktrees | `pool.worktrees` | A new worktree per item | The worktrees the project's dispatches take turns in, in order. See [Dispatch into worktrees you already have](../how-to/project-settings.md#dispatch-into-worktrees-you-already-have). |
| WORKTREES | Set up again when these change | `pool.setupInputs` | Only a changed setup runs again | Files and folders, relative to the repository, whose change at a named worktree's commit runs its setup again. |
| AGENTS | Research | `agents.research` | Project's agent | The CLI that runs the research round. |
| AGENTS | Implementation | `agents.implementation` | Project's agent | The CLI that runs implementation, the review rounds and the repairs. |
| SKILLS | Research | `skills.research` | `research` | The skill the research round tells the agent to use. |
| SKILLS | Implementation | `skills.implement` | `implement` | The skill of the implementation round. |
| SKILLS | Review | `skills.addressReview` | `address-review` | The skill of a review round. |
| SKILLS | Repair | `skills.repair` | `repair` | The skill of a repair. |
| REVIEWERS | Reviewers | `reviewers` | Nobody is asked | GitHub logins, or the repository's teams as `org/team`. Asked to review the pull request a dispatch opened each time CodeScope moves its item on to In review. |

A skill name is lowercase letters, digits and single hyphens. A round keeps the agent it started
with, so a changed agent applies from the next round. See
[Set up a project for dispatch](../how-to/project-settings.md).

## Agent profiles

An agent profile is the command a tab runs, such as `claude`. CodeScope has six built in, and
*Settings → Agents* keeps what you change per agent under `agentOverrides`, on top of the profile.
A built-in profile you only gave arguments keeps following CodeScope.

`settings.json` can also hold whole profiles under `agents`, which has no dialog:

- A profile with the id of a built-in one replaces it whole, so later fixes to that built-in
  profile no longer reach you.
- A profile with a new id is a custom agent next to the built-in ones.
- `isDefault` on a profile there makes it the default agent when `defaultAgent` names an agent the
  list leaves out.

| Key | What it does |
| --- | --- |
| `id` | The name `defaultAgent`, `agentOverrides` and a project's agents use. |
| `command` | The program, such as `claude`. |
| `newSessionArgs` | Arguments for a new session. A resumed session doesn't get them. |
| `resumeArgs` | Arguments to resume when CodeScope knows no session id, such as `--continue`. |
| `resumeByIdArgs` | Arguments to resume a session by id, such as `--resume`; the id follows the last one. |
| `launchArgs` | Arguments for every session, new or resumed, after the ones above. *Extra arguments* and *Permission mode* come after these. |

## Fixed values

| Value | |
| --- | --- |
| 30 s | How often CodeScope reads each board, while it runs. |
| 2 min | How long a move may take to show on the item's timeline before the card says [No move on its timeline](card-states.md#no-move-on-its-timeline). Also how long CodeScope waits before it tries a failed post, report or move again, or a start that couldn't reach its remote. |
| 3 | How often a start that couldn't reach its remote tries again by itself, for one move. |
| 2 s | How long Claude Code's terminal title says `✳` mid-turn before the session is [waiting for your answer](card-states.md#waiting-for-your-answer). |
| 3 min | How long a session goes mid-turn with nothing new before it [may be waiting for you](card-states.md#may-be-waiting-for-you). |
| 2 | Repairs in a row before the card says [Failed after two repairs](card-states.md#failed-after-two-repairs). |
| 30 min | How long a setup, take or leave may run before it stops the round, unless the project sets its own minutes. |
| 5 min | How long a teardown may run before it is stopped and its worktree goes anyway. |
