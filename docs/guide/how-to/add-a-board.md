# Add a board and map its columns

Connect a GitHub Projects board to CodeScope, so that moving an item into Research or Ready starts
a dispatch.

You need the GitHub CLI `gh`, signed in to github.com, and a board whose items are issues or pull
requests in repositories you have cloned as projects in CodeScope.

## Give `gh` the project scope

CodeScope reads and moves items through `gh`, which needs the `project` scope for that:

```sh
gh auth refresh -s project
```

*Settings → Boards* shows whether that worked. *GitHub CLI signed in as `<login>`. The token has
the project scope, so CodeScope can read and move items.* means it did. With only `read:project`,
CodeScope can read the board but not move items.

## Add the board

1. Copy the board's URL from GitHub, such as `https://github.com/users/<you>/projects/<number>` or
   `https://github.com/orgs/<org>/projects/<number>`.
2. Open the board with *Board* in the sidebar footer, or *Toggle board* in the command palette.
3. Click *+ Add board*, paste the URL and click *Add board*. *Settings → Boards* has the same
   button.

CodeScope reads the board at once and then every 30 seconds, and lays its columns out by role.
Only moves made after this point start anything. An item that already sits in Research or Ready
waits with [Moved before the board was added](../reference/card-states.md#moved-before-the-board-was-added)
until you click *Start* or move it again.

## Add the missing columns

A new GitHub board has *Todo*, *In Progress* and *Done*. The board panel names the roles that have
no column yet: *Not on this board: Research, Researching, …*.

1. On GitHub, open the board's *Status* field and add an option for each missing role: *Research*,
   *Researching*, *Needs decision*, *Ready* and *In review*.
2. Wait for the next board read. CodeScope finds the columns by name, ignoring case, punctuation
   and emoji, so `🔍 Research` works too.

See [Columns](../reference/columns.md) for every role. Add the options on GitHub rather than
letting a tool rewrite the *Status* field: rewriting its options can give them new ids.

## Map a column with another name

When your board already has a column for a role under another name, map it instead:

1. Click *Board settings* in the board panel's header.
2. Under *Map columns*, pick the column for the role. Picking a column another role has swaps the
   two.
3. Click *Save*.

A mapping is local to your CodeScope. Other people's tools on the board don't see it, so a shared
board is better off with the standard names.

## Check the board's workflows

On GitHub, open the board's *Workflows*:

- Keep *Item closed* and *Pull request merged* on. They move items to Done, which CodeScope leaves
  to GitHub.
- Turn *Pull request linked to issue* off. It moves an item back to In progress when a pull
  request gets linked, and CodeScope then leaves it there. The board panel warns about it while it
  is on.
