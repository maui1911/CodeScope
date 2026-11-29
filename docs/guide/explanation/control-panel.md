# Why the board is the control panel

CodeScope used to start work only when you opened a tab. With a board, the work comes from GitHub:
you move an item into Research or Ready, and CodeScope carries it as far as it can on its own, in a
tab you can open and steer at any time. The decision is recorded in
[ADR-0027](../../DECISIONS.md#adr-0027--a-board-on-the-host-drives-dispatch).

## GitHub holds what others need to see

A board is shared; a CodeScope is not. Each CodeScope works for one person, on one computer. So
everything a teammate needs to know lives on GitHub: the column, the assignee, the findings, the
answers, the branch and the pull request. Only the sessions and the worktrees stay on your
computer.

That is why CodeScope writes so much to GitHub. It assigns the issue to you when nobody has it, so
another person's tool leaves it alone. It posts the findings as a comment on the issue, where
anyone with write access can answer them. It moves the item through the progress columns, so the
board shows how far each dispatch is.

The price is that CodeScope acts on GitHub as you. A dispatch hands an issue's text to an agent
that can push and post with your account, which makes [who can start a dispatch](who-can-start.md)
a security question.

## The board is the intake

You add a board by its URL, apart from any project. One board can hold issues from several
repositories, and one repository can be on several boards. An item finds its project through its
repository: every project whose remotes point to that repository can work on it. `origin` is often a
fork while the issues live on `upstream`, so all remotes count.

## Turn and needs you

Two things on a card answer "who is this waiting on?":

- The **turn** comes from GitHub alone: the column, the pull request, its checks and its reviews.
  Every teammate sees the same turn on the same card.
- **Needs you** adds what only your own CodeScope knows: that your session waits in its tab, that a
  setup failed, that a choice is yours. Only you see it.

When it is your turn, the item needs you too. Most needs-you lines are not a turn, because
GitHub can't see a session waiting in a tab.

## Several people, one board

The assignee decides whose CodeScope works on an item. A tool never starts on an item assigned only
to others. A lead can hand out work by assigning an item to you and moving it to Ready.

Each person runs one tool per board. GitHub shows two CodeScopes of the same person as that one
person, so both would take the same move. Another tool, such as a script, can share the board by
following the [board protocol](../../board-protocol.md): the column names, the assignee rule and
the comment marker.

## Polling instead of push

CodeScope reads each board every 30 seconds while it runs, whether the board panel is open or not.
GitHub offers no push to a desktop app: the board webhook is for organisations only, in preview,
and needs a public URL. A read costs about one GraphQL point per 100 items, far below the hourly
limit of 5,000 points, so you can add several boards. The price is up to 30 seconds between your
move and the start, and moves made while CodeScope is closed start at its next launch.

## Moves CodeScope makes

CodeScope moves an item in two ways only:

- out of a trigger column into the progress column of the round your move started;
- on from the progress column it put the item in: Researching to Needs decision, In progress to In
  review, once per round.

Any other move is yours. A move into a trigger column hands the item to CodeScope again. A move
anywhere else ends CodeScope's moves for that round. *Move back to Todo* in the drawer is your own
move too. An item GitHub moved to Done stays there.

That holds while a round's worktree is set up too, which can take minutes. Right before CodeScope
moves the item into the progress column, it reads the item's column on GitHub. When you moved it
elsewhere, it stays there and the round doesn't start. GitHub can't make a move depend on the
column an item is in, so a move you make in the second or two between that read and CodeScope's
own move is still overwritten.
