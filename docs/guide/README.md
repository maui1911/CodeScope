# CodeScope board guide

With a board, a GitHub Projects board hands out the work. You move an issue into *Research* or
*Ready*; CodeScope gives it a worktree and an agent session, posts the findings, opens the pull
request through the agent, and moves the item along the board. Each card tells you whose turn it
is and when CodeScope needs you.

This guide uses the words the app shows: *Ready*, *Needs decision*, *Start*, *needs you*. The
[glossary](../../GLOSSARY.md) defines them.

## Where to start

Start with the tutorial, [Your first dispatch](tutorial/first-dispatch.md): about 15 minutes on a
sandbox repository and a board of your own, from an issue to a merged pull request.

New to CodeScope? Read [Projects, worktrees, tabs and agents](basics.md) first. Then
[prepare a repository for the board](how-to/prepare-a-repository.md): a checklist from an empty
repository to a first dispatch.

A card says something you don't understand? Click the `?` at the end of its line, or *Learn more*
in its drawer. Both open its entry in [Card states](reference/card-states.md).

## How-to guides

- [Prepare a repository for the board](how-to/prepare-a-repository.md)
- [Add a board and map its columns](how-to/add-a-board.md)
- [Set up a project for dispatch](how-to/project-settings.md)
- [Answer decision points](how-to/answer-decision-points.md)
- [Start an item that waits](how-to/start-an-item-that-waits.md)
- [Test by hand and mark the PR ready](how-to/test-by-hand.md)
- [Set Claude Code's permission mode](how-to/permission-mode.md)
- [Let an agent ask the agent of another project](how-to/reach-other-projects.md)
- [Run a dev build next to the installed one](how-to/second-dev-build.md)
- [Pair with a bot host](how-to/pair-a-bot-host.md)
- [Pair a phone with a bot host](how-to/pair-a-phone.md)
- [Watch your bots and answer their asks](how-to/watch-your-bots.md)
- [Chat with a bot and follow its cases](how-to/chat-with-a-bot.md)
- [Make a bot, change it and remove it](how-to/make-a-bot.md)

## Reference

- [Columns](reference/columns.md): every column, its role, and who moves items into it.
- [Card states](reference/card-states.md): every line a card shows, what it means, what happens
  next and what you can do.
- [Bells and toasts](reference/notifications.md): every bell entry and toast, and the setting
  that turns it off.
- [Settings](reference/settings.md): every setting the board uses, and where it is stored.
- [Files](reference/files.md): the files CodeScope and the agent write and read.

## Explanation

- [Why the board is the control panel](explanation/control-panel.md)
- [Who can start a dispatch](explanation/who-can-start.md), and why that is a security rule
- [The life of an item](explanation/life-of-an-item.md), through phases and rounds
- [How CodeScope tells an agent waits on you](explanation/waiting-on-you.md)

## For builders

The [board protocol](../board-protocol.md) describes what another tool does to share a board with
CodeScope. [ADR-0027](../DECISIONS.md#adr-0027--a-board-on-the-host-drives-dispatch) records the
design and its trade-offs.
