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

## Add a Gitea board

CodeScope also reads a project board on Gitea 28 or later, through Gitea's CLI `gt`
([gitea.com/gitea/cli](https://gitea.com/gitea/cli)) where it uses `gh` for GitHub. Forgejo, and
Gitea before 28, have no API for board columns, so CodeScope refuses their boards and says why.

1. Install `gt` 2.0 or later, as its README says, and restart CodeScope so that it finds `gt` on
   its `PATH`. Its sessions, and the agents in them, use the same `PATH`.
2. Sign in to your instance, in the browser:

   ```sh
   gt auth login --host https://<your-gitea> --oauth
   ```

   Or with a token you make on Gitea under *Settings → Applications*, with the scopes
   `write:issue`, `write:repository`, `read:user` and `read:organization`:

   ```sh
   gt auth login --host https://<your-gitea> --with-token < token.txt
   ```

   `gt auth status` lists the instances and accounts `gt` signs in with.
3. Copy the board's URL from Gitea, such as `https://<your-gitea>/<org>/-/projects/<number>`, or
   `https://<your-gitea>/<owner>/<repo>/projects/<number>` for a repository's board.
4. Click *+ Add board* and paste it. CodeScope uses the `gt` account whose instance URL the
   board's URL starts with, the instance's active account if `gt` has several, and keeps the
   instance and the user with the board: *Settings → Boards* shows the user next to the owner,
   such as `acme · gt as dev`. The agent uses the same account for `gt pr create`.

A board added before CodeScope used `gt` was read through `tea`, which is archived. It keeps its
instance URL and user, and reads on through `gt` once `gt` is signed in to that instance as that
user. Until then the board shows `gt`'s reason, such as *account "dev" is not logged in*.

The rest of this page holds for a Gitea board too, with these differences:

- Add the missing roles as columns of the board on Gitea.
- Gitea moves nothing to Done and has no workflows to check: you move an item to Done once it is
  merged or closed.
- Gitea records who moved an item and when, but not into which column. CodeScope takes the column
  the item is in now, so the item drawer lists each move as *Moved*, and an item in the board's
  default column starts nothing.
- Gitea tells only a repository's admins what another user may do. Unless you are one, a
  teammate's move of an item assigned to you alone waits with
  [Couldn't check write access](../reference/card-states.md#couldnt-check-write-access) until you
  move it yourself.
- A pull request is a draft while its title starts with `WIP:` or `[WIP]`. Marking it ready takes
  that off.
