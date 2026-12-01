# Set up a project for dispatch

Make a project ready for the board's dispatches: install what a fresh worktree needs, dispatch
into worktrees you already have, pick the agent CLI per phase, name the skills and the reviewers.

By default every dispatch works in a new worktree of its own, so whatever your build needs beyond
`git worktree add` has to happen there first, before the agent starts. A project whose worktrees
take long to set up, or need tooling of their own, can have its dispatches take turns in
[worktrees you already have](#dispatch-into-worktrees-you-already-have) instead.

## Add a setup script to the repository

A setup script is part of the repository, so it runs for everyone on the board, whichever tool
starts the session.

1. Add `.codescope/setup.ps1` for Windows, `.codescope/setup.sh` for macOS and Linux, or both.
   Write each for its own shell, for example:

   ```powershell
   npm ci
   ```

   ```sh
   #!/bin/sh
   set -e
   npm ci
   ```

2. Merge it into the default branch. CodeScope takes the script from the remote's default branch,
   never from the item's branch.

The script runs in the new worktree with `CODESCOPE_PROJECT` (the project's folder) and
`CODESCOPE_WORKTREE` (the worktree) set, and logs to `.codescope/setup.log`. PowerShell stops at
the first failing command; pwsh 7.4 and later also stop at a failing program. A script without a
shebang runs with `sh -e`.

A setup that fails, or runs longer than its [time limit](#give-the-setup-more-time), stops the
round: the card says [Couldn't start](../reference/card-states.md#couldnt-start), and *Try again*
on the card, or the next move, runs it again.
Make sure what the script creates is ignored by git, or cleanup keeps the worktree for it.

## Or set a setup command for yourself

When you can't add a script to the repository:

1. Right-click the project in the sidebar and choose *Project settings…*.
2. Under *SETUP*, enter the *Setup command*, such as `npm ci`.
3. Click *Save*.

It runs the same way, but only in your CodeScope, and only when the default branch has no setup
script. It runs again in a worktree once you change it.

## Stop what the setup started

A setup can start things that live outside the worktree, such as a Docker Compose stack, a dev
server or a local service. Removing the worktree's folder leaves those running. A teardown script
stops them:

1. Add `.codescope/teardown.ps1` for Windows, `.codescope/teardown.sh` for macOS and Linux, or
   both, next to the setup script. For example:

   ```powershell
   docker compose -p "app-$(Split-Path -Leaf $env:CODESCOPE_WORKTREE)" down --volumes
   ```

2. Merge it into the default branch.

CodeScope runs it right before it removes a worktree where a setup ran: when cleanup removes a
dispatch's worktree, after the item's [leave](#run-a-script-each-time-an-item-takes-a-worktree),
and when you choose *Remove worktree…* in the sidebar. It runs in the worktree while that is still
there, so it can read the worktree's own files, such as a `.env`, with the same variables as the
setup, and the output in `.codescope/teardown.log`.

A teardown that fails, or runs longer than 5 minutes, is stopped and the worktree goes anyway.
After cleanup the bell says
[The teardown of #N failed](../reference/notifications.md#a-dispatch-needs-you), with the last
lines of its output, and the *Cleaned up* toast says the teardown failed; after *Remove worktree…*
a toast says it. Whatever the setup started may then still run, so look after it by hand. A
teardown runs once per setup: it isn't tried again, even when the removal is.

Like the setup's, what the teardown writes in the worktree should be ignored by git: a new file
that git doesn't ignore, or a changed one, keeps the worktree.

No teardown runs:

- in a worktree where no setup ran, such as one you made yourself;
- in a [worktree you named](#dispatch-into-worktrees-you-already-have), not when it goes to the
  next item, not when you choose *Remove worktree…*, and not once you uncheck it: your own tooling
  stops what runs there;
- when you remove a project from CodeScope, which leaves its folders on disk.

Without a script in the repository, *Teardown command* under *SETUP* in *Project settings…* runs
instead, as the setup command does.

## Run a script each time an item takes a worktree

A take script runs each time an item takes a worktree, after its branch is checked out and after
the setup. A leave script runs before the next item takes that worktree, while the branch of the
item that leaves is still checked out, and at the item's cleanup, before its branch goes. Use them
for what follows an item rather than the worktree, such as a database with the item's migrations,
or services that hold files open.

1. Add `.codescope/take.ps1` and `.codescope/leave.ps1` for Windows, `.codescope/take.sh` and
   `.codescope/leave.sh` for macOS and Linux, or only the ones you need.
2. Merge them into the default branch.

Or, when you can't add them to the repository, enter a *Take command* and a *Leave command* under
*SETUP* in *Project settings…*. Like the setup command, each runs only when the default branch has
no script of its own.

They run in the worktree with the setup's `CODESCOPE_PROJECT` and `CODESCOPE_WORKTREE`, and:

| Variable | Take | Leave | What it holds |
| --- | --- | --- | --- |
| `CODESCOPE_ITEM` | yes | yes | The issue or pull request number of the item that takes or leaves. |
| `CODESCOPE_ITEM_URL` | yes | yes | Its issue or pull request. |
| `CODESCOPE_BRANCH` | yes | yes | Its local branch. |
| `CODESCOPE_ROUND` | yes | | `research`, `implementation` or `review`. |
| `CODESCOPE_LAST_ITEM`, `CODESCOPE_LAST_BRANCH` | yes | | The item that left the worktree last and its branch, or empty. |
| `CODESCOPE_NEXT_ITEM` | | yes | The item that takes the worktree next, or empty at cleanup or when the worktree goes back to you. |

The take runs once per item: the next round of the same item finds the worktree as its take left
it. The leave runs only after a take, so a worktree no item took runs none. Their output goes to
`.codescope/take.log` and `.codescope/leave.log`.

A take that fails, or runs longer than the time limit, stops the round the way a failed setup
does, and *Try again* runs it again. A leave that fails before another item takes the worktree
stops that item's start, and the worktree stays with the item that holds it. A leave that fails at
cleanup keeps the worktree and its branch, and the next cleanup runs it again.

## Give the setup more time

The setup, the take and the leave each stop after 30 minutes. To change that, enter the minutes
next to *Stop after* under *SETUP* in *Project settings…*, up to 1440.

## Dispatch into worktrees you already have

When your worktrees are set up by your own tooling, such as with their own ports, data folders or
test environments, the project's dispatches can take turns in them instead of making a new one
per item. The build output and the installed packages stay in each worktree, so the next item
starts warm.

1. Make the worktrees, with `git worktree add` or your tooling, and give them all the same setup.
   CodeScope adds each one to the project's list in the sidebar.
2. Open *Project settings…*.
3. Under *WORKTREES*, choose *These worktrees* and check the worktrees the dispatches may use, in
   the order you want them taken.
4. Under *Set up again when these change*, enter the files and folders the setup depends on, such
   as `Cargo.lock` or `package-lock.json`, separated by commas.
5. Click *Save*.

A round takes a worktree like this:

- the one its item holds, so the session goes on;
- else the free one its item held last;
- else the first free one in the order you checked them;
- else it [waits for a free worktree](../reference/card-states.md#waits-for-a-free-worktree).

A worktree is free once all of these hold:

- the round of the item that holds it ended;
- it has no changes, and no files that git doesn't ignore;
- every tab on it was opened by that item's dispatch, and nothing works in it;
- no Claude Code runs in it that CodeScope didn't start;
- its folder is there.

A tab you opened on the worktree keeps it busy, even an idle shell, and CodeScope never closes it
or types into it. So does a Claude Code you started there yourself. Another editor or terminal
isn't seen, unless it left changes. A draft pull request for testing by hand keeps the worktree
until the draft is marked ready. The worktrees are separate from *Dispatches at the same time*: a
round needs a place under that limit and a free worktree.

When an item takes a worktree another item held, CodeScope closes that item's tabs, runs its
leave, puts its findings aside and checks out the new item's branch: its own local branch as it
is, or a new one from the default branch. It never commits or throws away work: a worktree with
uncommitted changes stays with its item. What git ignores, such as `target` or `node_modules`,
stays. Make sure what your tooling writes there, such as env files and data folders, is ignored by
git too, or the worktree never passes to the next item.

The setup runs in a worktree the first time an item takes it, and again only when the setup
script, the setup command or one of the files and folders you listed changed. A failed setup runs
again next time. Because it runs again in a warm worktree, write it so it can.

Once an item's work ended, its leave runs, its branch goes and the worktree stays for the next
item. CodeScope never removes a worktree you named, not even one you uncheck later, and never
runs a [teardown](#stop-what-the-setup-started) there. An unchecked worktree goes back to you once
the round of the item that holds it ended: the item's tabs close, its leave runs, and its next
round, repair or reply takes another worktree. The worktree keeps the item's branch checked out,
and cleanup leaves that branch for as long as it does. A worktree whose folder is gone does the
same for its item; the next one made at the same path is taken like a new one.

## Pick the agent CLI per phase

1. Open *Project settings…*.
2. Under *AGENTS*, pick a CLI for *Research* and one for *Implementation*. *Project's agent* is the
   default.
3. Click *Save*.

Implementation also runs the review rounds and the repairs. When implementation runs another CLI
than research, Ready starts a new session in the same worktree, from the findings. A round keeps
the CLI it started with, so a change applies from the next round.

## Name the skills

Each round tells the agent to use a skill: `research`, `implement`, `address-review` and `repair`
by default. To use your team's own:

1. Open *Project settings…*.
2. Under *SKILLS*, enter the name for *Research*, *Implementation*, *Review* or *Repair*: lowercase
   letters, digits and single hyphens.
3. Click *Save*.

The agent finds the skill in the repository, such as `.claude/skills/<name>/SKILL.md`, or in your
home folder. Without one, CodeScope's own prompt runs. See
[Files](../reference/files.md#skills) for every folder it looks in. CodeScope always adds its own
handover rules to the task, so a skill can't break the handover. A skill does replace CodeScope's
own work for the round; [Write a skill per round](prepare-a-repository.md#write-a-skill-per-round)
says what it should keep.

## Name the reviewers

1. Open *Project settings…*.
2. Under *REVIEWERS*, enter GitHub logins, or the repository's teams as `org/team`.
3. Click *Save*.

Each time CodeScope moves an item on to In review, it asks them to review the pull request its
dispatch opened. GitHub doesn't let the pull request's author be asked, so you are never asked for
your own.
