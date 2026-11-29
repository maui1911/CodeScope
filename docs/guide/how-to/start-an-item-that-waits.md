# Start an item that waits

An item in Research or Ready that doesn't start shows why on its card. For four of those reasons a
button on the card, and in its drawer, starts it, and a start that failed has *Try again*. For the
other reasons, see
[Why an item waits to start](../reference/card-states.md#why-an-item-waits-to-start).

## Start a move someone else made

The card offers *Start* when who moved the item, or when, is all that holds it:

- [Moved by someone else](../reference/card-states.md#moved-by-someone-else)
- [Moved by a workflow](../reference/card-states.md#moved-by-a-workflow)
- [Moved before the board was added](../reference/card-states.md#moved-before-the-board-was-added)
- [Moved before its column was remapped](../reference/card-states.md#moved-before-its-column-was-remapped)

Click *Start*. It counts that move as yours, so the round starts as if you had made it, with the same
round, dispatch limit, project pick and other holds. It counts that move only: a later move by
someone else waits again.

Moving the item out and back in yourself does the same.

## Start a pull request from a fork

A pull request from a fork shows
[Pull request from a fork](../reference/card-states.md#pull-request-from-a-fork) with *Start…*. The
agent loads skills, `CLAUDE.md` and settings from the pull request's branch, so that branch can run
commands on your computer.

1. On GitHub, look at what the pull request changes, above all in `.claude/`, `.agents/`,
   `CLAUDE.md` and `AGENTS.md`. The setup script doesn't count: it always comes from the default
   branch.
2. Click *Start…*. The dialog *Start #N from a fork?* says where the branch comes from, and whether
   the agent can push to it or only reply.
3. Click *Start*.

## Pick the project

When several projects have a remote for the item's repository, the card shows
[Several projects for its repository](../reference/card-states.md#several-projects-for-its-repository)
with *Start…*.

1. Click *Start…*. The dialog asks *Which project should work on this?*
2. Pick a project. To keep the pick for every item of the repository on this board, leave *Use this
   project for … on this board from now on* on.
3. Click *Start research*. For an item in Ready the button reads *Start implementation*, or *Start a
   review* on a pull request.

*Board settings* shows the kept picks under *Projects*, where *Ask every time* undoes one.

## Clone the repository first

When no project has a remote for the item's repository, the card shows
[No project for its repository](../reference/card-states.md#no-project-for-its-repository) with
*Clone and start*.

1. Click *Clone and start*.
2. Pick the *Parent folder*, and change the folder name if you like.
3. Click *Clone and start*.

CodeScope clones the repository as a new project, and the next board read starts the round. Until
then, the item waits in its column.

## Try a start that failed again

A start that failed shows [Couldn't start](../reference/card-states.md#couldnt-start) with *Try
again*. When the message is longer than the card's line, such as git's whole output, the drawer
shows it under *What went wrong*.

1. Fix the cause, such as a full disk or a local branch in the way.
2. Click *Try again*.

The round starts on the same move, counted as yours. When CodeScope couldn't reach the remote, it
tries again by itself first: at most 3 times, 2 minutes apart.
