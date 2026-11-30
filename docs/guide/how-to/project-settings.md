# Set up a project for dispatch

Make a project ready for the board's dispatches: install what a fresh worktree needs, keep a pool
of set-up worktrees, pick the agent CLI per phase, name the skills and the reviewers.

By default every dispatch works in a new worktree of its own, so whatever your build needs beyond
`git worktree add` has to happen there first, before the agent starts. A project whose build is
slow to start from nothing can keep a [pool of worktrees](#keep-a-pool-of-worktrees) instead.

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

A setup that fails, or runs longer than 30 minutes, stops the round: the card says
[Couldn't start](../reference/card-states.md#couldnt-start), and *Try again* on the card, or the
next move, runs it again.
Make sure what the script creates is ignored by git, or cleanup keeps the worktree for it.

## Or set a setup command for yourself

When you can't add a script to the repository:

1. Right-click the project in the sidebar and choose *Project settings…*.
2. Under *SETUP*, enter the command, such as `npm ci`.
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
dispatch's worktree, and when you choose *Remove worktree…* in the sidebar. It runs in the worktree
while that is still there, so it can read the worktree's own files, such as a `.env`, with the same
variables as the setup, `CODESCOPE_POOL_INDEX` included, and the output in
`.codescope/teardown.log`.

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
- when a pool worktree goes to the next item, so its stack stays warm;
- when you remove a project from CodeScope, which leaves its folders on disk.

Without a script in the repository, *Teardown command* under *SETUP* in *Project settings…* runs
instead, as the setup command does.

## Keep a pool of worktrees

A pool is a few worktrees that the project's items take turns in. The build output and the
installed packages stay in each worktree, so the next item starts warm instead of from nothing.

1. Open *Project settings…*.
2. Under *WORKTREES*, choose *A pool of* and enter how many. It starts at *Dispatches at the same
   time* from *Settings → Boards*.
3. Under *Set up again when these change*, enter the files and folders the setup depends on, such
   as `Cargo.lock` or `package-lock.json`, separated by commas.
4. Click *Save*.

CodeScope makes a pool worktree when a round needs one, up to the number you entered, in
`pool-1`, `pool-2` and so on under the project's worktree folder. A round takes a worktree like
this:

- the one its item holds, so the session goes on;
- else the free one its item held last;
- else the free one with the lowest number;
- else a new one, while the pool has fewer than its size;
- else it [waits for a free worktree](../reference/card-states.md#waits-for-a-free-worktree).

A pool worktree is free once the round of the item that holds it ended, nothing works in its tabs
and it has no uncommitted changes. A draft pull request for testing by hand keeps it until the
draft is marked ready. The pool is separate from *Dispatches at the same time*: a round needs a
place under that limit and a free pool worktree.

When an item takes a worktree another item held, CodeScope closes that item's tabs, puts its
findings aside and checks out the new item's branch: its own local branch as it is, or a new one
from the default branch. It never commits or throws away work: a worktree with uncommitted changes
stays with its item. What git ignores, such as `target` or `node_modules`, stays.

The setup runs in a new pool worktree, and again only when the setup script, the setup command or
one of the files and folders you listed changed. A failed setup runs again next time. The script
gets `CODESCOPE_POOL_INDEX`, the pool worktree's number, so it can give each one its own database
name or ports. Because the script runs again in a warm worktree, write it so it can.

Once an item's work ended, its branch goes and the pool worktree stays for the next item. Worktrees
you made yourself stay out of the pool. A smaller number takes no worktree away; the pool just
uses only the lowest numbers from then on.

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
