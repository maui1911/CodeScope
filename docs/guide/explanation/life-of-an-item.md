# The life of an item

A dispatch is the work on one board item: a worktree on your computer and the agent session in
it. It goes through two phases, research and implementation, in rounds. Each round starts on one
event and ends with one result.

```mermaid
stateDiagram-v2
    state "Needs decision" as NeedsDecision
    state "In progress" as InProgress
    state "In review" as InReview

    [*] --> Todo
    Todo --> Research: you
    Todo --> Ready: you, skipping research
    Research --> Researching: research round starts
    Researching --> NeedsDecision: findings posted
    NeedsDecision --> Ready: you
    Ready --> InProgress: implementation or review round starts
    InProgress --> InReview: pull request ready
    InReview --> Ready: you, for a review round
    InReview --> Done: merged, by GitHub
    Done --> [*]
```

Only the moves into Research and Ready are yours to make. CodeScope makes the moves into the
progress columns, and GitHub's workflows the move to Done.

## Research

A move into Research starts the research round. CodeScope creates a worktree on a local branch
named `<number>-<slug>`, the name `gh issue develop` would pick, runs the setup, and hands the
`research` skill to a session there. A project that
[dispatches into worktrees you already have](../how-to/project-settings.md#dispatch-into-worktrees-you-already-have)
takes a free one of those instead, and its setup runs only when what it depends on changed. The
agent works out the cause and an approach without
changing code, and writes them to `.codescope/findings.md`.

When the session is idle with that file written, CodeScope checks its shape, posts it on the issue
as you, and moves the item to Needs decision. Choices the agent can't make are decision points,
each with lettered options and its advice. You answer them, or not, and decide whether the item goes
to Ready.

The session gets nothing while the item waits in Needs decision, so it can't start implementing
early. Research is optional: an item moved from Todo straight to Ready skips it.

## Implementation

A move into Ready starts the round that fits the item:

| Item | Round |
| --- | --- |
| An issue without an open pull request | the implementation round, which ends when the agent's pull request is open |
| An issue whose pull request your dispatch opened | a review round on that pull request |
| A pull request that no dispatch of yours opened | a review round on it |
| An issue with a pull request open from elsewhere | nothing; see [Pull request open elsewhere](../reference/card-states.md#pull-request-open-elsewhere) |

After research, Ready continues in the same session, with the findings and the answers in its task.
For Claude Code and Codex, that holds even when the session ended:

- A Claude Code or Codex that waits for a prompt gets the task typed.
- When the session ended but its tab is still open at the shell, CodeScope types the resume command
  there, such as `claude --resume <id> '<task>'` or `codex resume <id> '<task>'`.
- When its tab was closed, CodeScope reopens the session in a new, hidden tab, resumed with the task.

A new session starts in the same worktree, from the findings, when the old one is lost (its
transcript is gone), when implementation runs another CLI than research, or when the CLI is neither
Claude Code nor Codex. Repairs and forwarded comments reach the round's session the same way.

When implementation starts on an issue, CodeScope creates its branch on GitHub, linked to the issue,
so the issue lists it under *Development* before the pull request exists. The agent opens the pull
request assigned to you, with `Closes #N`. Merging it into the default branch closes the issue.
GitHub ignores both for a pull request into another branch, so a stacked pull request leaves its
issue open, and the item waits in *In review* until someone closes it.

The agent opens a ready pull request when it could test everything, and the item moves to In
review. When something needs testing by hand, it opens a draft, and the item stays in *In progress*
until the draft is [marked ready](../how-to/test-by-hand.md). Each time CodeScope moves the item
to In review, it asks the project's reviewers.

## Repairs and comments

Until someone submits a review, CodeScope keeps the pull request its dispatch opened mergeable on
its own:

- **Repairs.** A failing check, a conflict with the base, or a base the branch must catch up with
  starts a repair: the `repair` skill, for that fault only. At most two in a row. The repair stops
  and needs you when a conflict needs a functional choice, or when the failure doesn't come from the
  branch, such as a flaky test or a red base.
- **Forwarded comments.** A conversation comment by someone else with write access goes into the
  session, which handles it in a round of its own and may reply through `.codescope/reply.md`. It
  also resets the count of repairs.

A review round you start before anyone submits a review handles the comments written before your
move, and what is red or conflicting then. Once CodeScope reports the round, repairs start again,
and so do forwarded comments, from the ones written after your move.

After the first review, both stop. A push after a review would invalidate its approvals, so review
comments are yours: handle them in the tab, or move the item to Ready for a review round. That round
handles the review and repairs whatever is red or conflicting too.

## Cleanup

Once the pull request is merged, or the issue is closed without one, CodeScope closes the
worktree's tabs, so the sessions go to the history, and removes the worktree and its local branch.
The branch it created on GitHub goes too while nothing was pushed to it.

It removes nothing that is still yours: a worktree with uncommitted changes, or with commits that
neither the merge nor the default branch holds, stays, and its card says
[Kept its worktree](../reference/card-states.md#kept-its-worktree). It never closes a tab whose
session works.

A worktree you named stays for the next item: the item's leave runs and only its local branch
goes. There, a round's worktree is free again as soon as the round ended, so another item can take
it before the merge. Its tabs close then, and the item takes one of the named worktrees again for
its next round, repair or reply, preferring the one it held last so its session goes on.

## Moving an item out of the way

Moving a dispatched item to Todo, by hand or with *Move back to Todo*, stops CodeScope: nothing more
goes into its session and nothing rings. What the round already produced is still posted. The tab
and the worktree stay, so a later move to Research or Ready goes on where it left off.
