# Who can start a dispatch

A dispatch gives an issue's text to an agent that runs on your computer and can push and post as
you. Whoever can start one can steer that agent. So CodeScope starts a dispatch only on a move it
can trace to you, and makes everything else wait with its reason on the card.

## The rule

A move into Research or Ready starts a dispatch in your CodeScope when all of these hold:

1. The item is an issue or a pull request, open, and not assigned only to others.
2. The move is on the item's timeline on GitHub, made by a person, not by a workflow
   (`wasAutomated` is false).
3. It was made after you added the board, and after the column got its role in *Board settings*.
4. You made it, or someone with write access to the repository made it while the item is assigned
   to you alone.

With several assignees, only the tool of the assignee who made the move starts. Each case that
fails has its own card line; see
[Why an item waits to start](../reference/card-states.md#why-an-item-waits-to-start).

The timeline is the only record of who moved an item. A draft issue has none, so it never starts.
An item you put in its column shows its move on the timeline after a short while; CodeScope gives
it two minutes before it says
[No move on its timeline](../reference/card-states.md#no-move-on-its-timeline).

## Why a lead can start your work

Assigning an item to you and moving it to Ready is how a lead hands out work, so a move by someone
with write access to the repository counts when the item is assigned to you alone. A move by
someone without write access, or by a workflow, starts nothing: otherwise anyone who can edit the
board, or set off a workflow, could put text in front of your agent.

The same goes for comments. A comment by someone without write access answers no decision point,
reaches no session and starts nothing. CodeScope doesn't show its text either, since it comes from
outside the repository: the item drawer only counts such comments since the round started and links
the first on GitHub.

## Start is your consent

Some items wait only because of who moved them, or when: moved by someone else, by a workflow,
before the board was added or before a remap. For those, *Start* on the card counts that one move as
yours. The item then starts as your own move would have started it, with the same round, limit and
project pick.

*Start* never changes anything else. It isn't offered where your own move wouldn't start the item
either, such as an issue with a pull request open elsewhere. It is never offered for a draft issue,
an item assigned only to others, or a pull request from a fork.

## Forks

A pull request from a fork brings its own branch, and the agent loads skills, `CLAUDE.md` and
settings from the branch it works on. Those files can run commands on your computer. So a fork's
pull request needs you every time: *Start…* opens a dialog that says where the branch comes from,
and starts only when you confirm.

## The setup script

The setup script runs before the agent, outside its permission prompts. CodeScope therefore takes it
from the remote's default branch, never from the item's branch: a pull request can't change what
runs, and a script that is a link is refused. A setup command from *Project settings…* runs only in
your own CodeScope, and only when the default branch has no script, so your command never replaces
the team's setup. The take and leave scripts and commands follow the same rules.
