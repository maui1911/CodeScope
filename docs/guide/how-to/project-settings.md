# Set up a project for dispatch

Make a project ready for the board's dispatches: install what a fresh worktree needs, pick the
agent CLI per phase, name the skills and the reviewers.

Every dispatch works in a new worktree of its own, so whatever your build needs beyond `git
worktree add` has to happen there first, before the agent starts.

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
