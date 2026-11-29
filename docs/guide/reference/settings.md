# Settings

Every setting that changes how the board works. CodeScope keeps them in two files:

- `settings.json` holds the boards, the dispatch limit, the free space a start needs and the bells.
- `projects.json` holds each project's settings and each dispatch's record on its worktree.

| OS | Folder |
| --- | --- |
| Windows | `%APPDATA%\CodeScope\` |
| macOS | `~/Library/Application Support/CodeScope/` |
| Linux | `~/.config/CodeScope/` |

A dev build started with `CODESCOPE_DEV` uses a folder of its own, such as `CodeScope.Dev`. See
[Run a dev build next to the installed one](../how-to/second-dev-build.md).

## Settings → Boards

| Label | Key in `settings.json` | Default | What it does |
| --- | --- | --- | --- |
| The sign-in banner | none | | Says whether `gh` is signed in and its token has the `project` scope. Without that scope, CodeScope can't move items. |
| Boards, *+ Add board*, *Remove* | `boards[].url`, `boards[].addedAt` | none | The boards CodeScope reads. Moves made before `addedAt` start nothing. |
| Dispatches at the same time | `dispatchLimit` | 3 | How many of your dispatches run at once. Items in Researching and In progress count. More [wait for a slot](card-states.md#waits-for-a-slot). |
| Free space a start needs | `dispatchFreeSpaceGb` | 5 | GB a round needs free on the drive of its worktree, and of its repository when that is on another drive. With less, the item [waits for disk space](card-states.md#waits-for-disk-space). 0 turns the check off. |
| Notify me when: Findings are ready | `notify.findings` | on | Rings [Findings are ready](notifications.md#findings-are-ready). |
| Notify me when: A dispatch needs you | `notify.needsYou` | on | Rings [A dispatch needs you](notifications.md#a-dispatch-needs-you). |
| Notify me when: A session may be waiting for you | `notify.mayBeWaiting` | on | Rings [A session may be waiting for you](notifications.md#a-session-may-be-waiting-for-you). |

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

An agent profile is the command a tab runs, such as `claude`. Profiles live in `settings.json` under
`agents`, which has no dialog. A non-empty `agents` list replaces the built-in profiles, so it must
list every agent you use.

| Key | What it does |
| --- | --- |
| `command` | The program, such as `claude`. |
| `newSessionArgs` | Arguments for a new session. A resumed session doesn't get them. |
| `resumeByIdArgs` | Arguments to resume a session by id, such as `--resume`; the id follows the last one. |

## Fixed values

| Value | |
| --- | --- |
| 30 s | How often CodeScope reads each board, while it runs. |
| 2 min | How long a move may take to show on the item's timeline before the card says [No move on its timeline](card-states.md#no-move-on-its-timeline). Also how long CodeScope waits before it tries a failed post, report or move again, or a start that couldn't reach its remote. |
| 3 | How often a start that couldn't reach its remote tries again by itself, for one move. |
| 2 s | How long Claude Code's terminal title says `✳` mid-turn before the session is [waiting for your answer](card-states.md#waiting-for-your-answer). |
| 3 min | How long a session goes mid-turn with nothing new before it [may be waiting for you](card-states.md#may-be-waiting-for-you). |
| 2 | Repairs in a row before the card says [Failed after two repairs](card-states.md#failed-after-two-repairs). |
| 30 min | How long a setup may run before it stops the round. |
