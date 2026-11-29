# Columns

The columns of a board are the options of its *Status* field on GitHub, or its columns on Gitea.
CodeScope gives each column a role by its name, ignoring case, punctuation and emoji. The
[board protocol](../../board-protocol.md) uses the same names, so other tools on the board read
the columns the same way.

| Column | Also matches | Kind | Panel subtitle | Who moves items in |
| --- | --- | --- | --- | --- |
| Todo | To do, Backlog | rest | nothing runs | people |
| Research | | trigger | you move items here | people |
| Researching | | progress | CodeScope moves items here | CodeScope |
| Needs decision | | progress | CodeScope moves items here | CodeScope |
| Ready | | trigger | you move items here | people |
| In progress | | progress | CodeScope moves items here | CodeScope |
| In review | | progress | CodeScope moves items here | CodeScope |
| Done | | host | moved by GitHub | GitHub's workflows |

## Kinds

- **Trigger:** a person's move into it starts a round. Research starts the research round. Ready
  starts implementation on an issue, or a review round on a pull request.
- **Progress:** CodeScope moves the item here when its round starts, and on once per round:
  Researching to Needs decision when the findings are posted, In progress to In review when the
  pull request is ready.
- **Rest:** nothing runs. A dispatched item moved here gets nothing more typed into its session,
  posted or rung for it. See [Moved to Todo](card-states.md#moved-to-todo).
- **Host:** GitHub's built-in workflows move items here when an issue closes or a pull request
  merges. CodeScope leaves an item in Done alone. On a Gitea board nothing moves items here: you
  do, and the panel subtitle reads *you move items here*.

Research is optional: an item moved from Todo straight to Ready skips it.

## Board settings

*Board settings* in the board panel's header shows each role with its own text, and the column
mapped to it:

| Role | Board settings text |
| --- | --- |
| Todo | Backlog: Items wait here; Move back to Todo puts them here |
| Research | Start research: You move an item here; CodeScope picks it up |
| Researching | Research running: CodeScope moves the item here when it starts |
| Needs decision | Findings ready: Findings are on the issue; you decide |
| Ready | Start implementation: You move an item here; CodeScope picks it up |
| In progress | Implementation running: CodeScope moves the item here when it starts |
| In review | Pull request open: The agent opened a pull request |
| Done | Done: GitHub's workflows move items here on merge or close |

*Map columns* maps another column to a role. Picking a column another role has swaps the two. A
mapped name is local to your CodeScope: other tools on the board don't see it. A move made before
a remap starts nothing; see [Moved before its column was remapped](card-states.md#moved-before-its-column-was-remapped).

## In the board panel

- A column without a role reads *no role*.
- A role without a column shows *No column for this on the board*, and a banner over the board
  lists them: *Not on this board: Researching, Needs decision. Add them as options of the board's
  Status field on GitHub; CodeScope finds them by name.* On a Gitea board it asks you to *Add
  them as columns of the board on Gitea*.
- When the board's *Pull request linked to issue* workflow is on, a banner warns that it can move
  an item from In review back to In progress, where CodeScope leaves it. GitHub shows a board's
  workflows only to people who may change them, so only they see this banner.
- When CodeScope can't ask `gh` who is signed in, a banner reads *Nothing starts: CodeScope couldn't
  ask gh who is signed in*, with the error.
- The filters *Mine*, *All* and *Needs you* pick the cards. *Mine* shows items assigned to you,
  dispatched by you, or moved by you while nobody is assigned.
