# Your first dispatch

In this tutorial you take one issue from the board to a merged pull request, in about 15 minutes.
An agent researches the issue and posts its findings. You answer its questions, and the agent
implements the issue and opens the pull request. You test the change, merge it, and CodeScope
cleans up after it.

You work in a sandbox repository and on a board of your own, so nothing real changes. The pictures
come from one such run, on the sandbox `maui1911/codescope-tutorial` with issue #9. Your numbers,
branch names and the agent's exact findings will differ.

You need:

- CodeScope, with Claude Code as its agent, which is the default.
- The GitHub CLI `gh`, signed in to github.com.
- Python 3, to run the sandbox's small program.

## 1. Make a sandbox and a board

1. Give `gh` the `project` scope, so that CodeScope can read and move the board's items. Run this
   in a terminal of your own, as it asks you to confirm in the browser:

   ```sh
   gh auth refresh -h github.com -s project
   ```

2. Make the sandbox repository from the template, and clone it:

   ```sh
   gh repo create tally --public --template maui1911/codescope-tutorial --clone
   ```

   `tally` is a small `wc` in Python, with tests and a workflow that runs them on every pull
   request.
3. Make a board for it, and link the two:

   ```sh
   gh project create --owner @me --title tally
   gh project link <number> --owner @me --repo <you>/tally
   ```

   `<number>` is the last part of the board's URL, such as `4` in
   `https://github.com/users/<you>/projects/4`. `gh project list --owner @me` lists your boards
   with their numbers.
4. In CodeScope, click *+ New Project* in the sidebar footer and add the `tally` folder you cloned.
   See [Projects](../basics.md#projects).
5. Optional: [pick Claude Code's permission mode](../how-to/permission-mode.md), so that the agent
   doesn't stop at a permission prompt while you aren't looking.

## 2. Add the board

1. Open *Settings* with the gear in the status bar, and pick *Boards*. The banner says that `gh` can
   do what CodeScope needs: *GitHub CLI signed in as `<you>`. The token has the project scope, so
   CodeScope can read and move items.*

   ![Settings → Boards with the sign-in banner and + Add board](../images/tutorial-settings-boards.png)

2. Click *+ Add board*, paste the board's URL and click *Add board*. Then click *Save*.

The board panel opens. It lays the board out by role: *Todo*, the *Research* phase, the
*Implementation* phase and *Done*. A new GitHub board has only *Todo*, *In Progress* and *Done*, so
*Research* says *No column for this on the board*, and a banner lists what is missing: *Not on this
board: Research, Researching, Needs decision, Ready, In review.*

![The board panel right after adding the board, with roles that have no column](../images/tutorial-board-added.png)

3. On GitHub, open the board and add the five missing options to its *Status* field: *Research*,
   *Researching*, *Needs decision*, *Ready* and *In review*. See
   [Add the missing columns](../how-to/add-a-board.md#add-the-missing-columns).
4. Under the board's *Workflows*, turn *Pull request linked to issue* off, and keep *Item closed*
   and *Pull request merged* on. The panel's banner about it goes once it is off. See [Check the board's workflows](../how-to/add-a-board.md#check-the-boards-workflows).

CodeScope reads the board every 30 seconds. After the next read, each phase lists its columns,
with *you move items here* next to *Research* and *Ready*, and *CodeScope moves items here* next to
the others.

## 3. Research an issue

1. Make an issue for the agent, assigned to you, and add it to the board:

   ```sh
   gh issue create --repo <you>/tally --assignee @me --title "Colour the output on a terminal" \
     --body-file issue.md
   gh project item-add <number> --owner @me --url <the issue's URL>
   ```

   With this in `issue.md`:

   ```markdown
   ## What

   When tally writes to a terminal, show the counts in colour, the way `ls` colours its output, so
   the file names stand out from the numbers. When the output goes to a file or a pipe, print it as
   now.

   ## Why

   With many files the columns blur together, and it is hard to find the file you look for.

   ## Done when

   - `python tally.py README.md tally.py` shows colours in a terminal.
   - `python tally.py README.md | cat` prints no escape codes, and a test covers that.
   - `python -m unittest` passes.
   ```

   The issue lands in *Todo*, where nothing runs.
2. On GitHub, move the item to *Research*.

Within 30 seconds, CodeScope starts the research round. It makes a worktree on the branch
`<number>-colour-the-output-on-a-terminal`, opens a Claude Code tab in it, and moves the item to
*Researching*. The card says whose turn it is, `Your agent · 1 min`, and what runs:
[`Research · <branch>`](../reference/card-states.md#research-runs).

![The card in Researching: Your agent and Research with its branch](../images/tutorial-card-researching.png)

The worktree and its tab show in the sidebar, under the project. Click the tab to watch the agent.
It reads the issue and the code, changes nothing, and writes its findings to
`.codescope/findings.md`.

The first time Claude Code runs in the sandbox, the tab asks *Trust this repository?* Pick *Yes, I
trust this repository* there; until then the round waits.

![The research tab: the agent reads the dispatch and writes its findings](../images/tutorial-research-tab.png)

## 4. Answer the decision points

A few minutes later the agent is done. CodeScope posts the findings on the issue as you, and moves
the item to *Needs decision*. The bell rings *Findings on #9: Answer the decision points on the
issue.*

On GitHub, the findings comment has a *Cause*, an *Approach*, and the decision points: the choices
the agent left to you, each with lettered options and its advice.

![The findings comment on the GitHub issue](../images/tutorial-findings-on-github.png)

Now it is your turn, and the turn line says so in amber: `You · under a minute`. The card says
[`3 decision points · decide here or on the issue`](../reference/card-states.md#decision-points-to-decide),
with *Decide*. Your run may have more or fewer.

![The card in Needs decision with Decide](../images/tutorial-card-needs-decision.png)

1. Click *Decide*. The dialog shows each decision point, with the agent's advice selected.

   ![The Decide dialog with the advice selected](../images/tutorial-decide.png)

2. Pick an option per point, or keep the advice.
3. Leave *Move to Ready afterwards, so implementation starts* on, and click *Send answer*.

CodeScope posts your answer on the issue, such as `B1 A, B2 A, B3 A`, and moves the item to
*Ready*. A toast says *Answer posted on #9: It moved to Ready; implementation starts at the next
board read.*, and the card says
[`Answered by you: B1 A, B2 A, B3 A · implementation starts`](../reference/card-states.md#answered-next-round-starts).
See [Answer decision points](../how-to/answer-decision-points.md) for answering on GitHub instead.

## 5. Test the draft pull request

At the next board read, the implementation round starts in the same session, with the findings
and your answers in its task. The card says
[`Implementation · <branch>`](../reference/card-states.md#implementation-runs), and the item moves
to *In progress*. CodeScope creates the branch on GitHub, linked to the issue.

![The card says Implementation with its branch](../images/tutorial-card-implementation.png)

The agent writes the tests and the code, and runs the tests. What colours look like in a terminal
is something it can't see, so it opens its pull request as a draft, with a `## Test by hand`
section. The card says
[`Draft PR #10 · test by hand`](../reference/card-states.md#draft-pull-request-to-test-by-hand)
with *Ready for review*, and the bell rings *Draft PR #10 for #9: Test it by hand, then mark it
ready for review.*

![The bell with Draft PR #10 for #9 and Findings on #9](../images/tutorial-bell.png)

1. Click the card. The drawer's callout *Test this by hand* names the draft, and its *TEST BY HAND*
   section shows the steps from the pull request.

   ![The drawer of the draft pull request: Test this by hand, Ready for review and the steps](../images/tutorial-drawer-draft-pr.png)

2. Click *Open tab*, and run the steps in the worktree, which has the pull request's branch checked
   out. In this run they were: run `python tally.py README.md tally.py` and see the counts in cyan
   and the columns aligned; set `NO_COLOR` to `1` and see no colour.
3. When something is wrong, tell the agent in that tab; it pushes to the same pull request. When it
   looks right, click *Ready for review*.

CodeScope marks the pull request ready on GitHub and moves the item to *In review*. The turn passes
to the reviewers, `Reviewers · under a minute`, and the card follows the checks:
`PR #10 · checks running`, then
[`PR #10 · checks passing`](../reference/card-states.md#pull-request-open).

![The card in In review: PR #10 with checks passing](../images/tutorial-card-in-review.png)

## 6. Merge it and watch the cleanup

1. On GitHub, merge the pull request. It says `Closes #9`, so merging closes the issue.
2. Click *Delete branch* on the pull request. CodeScope deletes the branch it made on GitHub only
   while nothing was pushed to it, and the agent pushed its work there.

GitHub's *Pull request merged* workflow moves the item to *Done*. CodeScope then closes the
worktree's tab, so the session goes to the history, and removes the worktree and its local branch.
The sidebar shows only `main` again, and the card in *Done* is a single line.

![The item in Done after the cleanup](../images/tutorial-card-done.png)

That is the whole loop: you moved the item twice, to *Research* and to *Ready* through *Decide*,
and clicked *Ready for review* once. CodeScope and the agent did the rest.

## Next

- [Prepare a repository for the board](../how-to/prepare-a-repository.md): do the same for a real
  repository, with instructions, checks and skills for the agent.
- [The life of an item](../explanation/life-of-an-item.md): what else can happen, such as a review
  round, repairs and comments.
- [Card states](../reference/card-states.md): every line a card can show.
