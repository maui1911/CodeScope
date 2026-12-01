# Card states

Every line a card on the board can show, what it means, what happens next and what you can do.
Values in a line are written as `#N`, `@login`, `owner/name`, `<branch>` and `N`.

A dispatched card has up to three lines:

- **Top line:** the item's number and repository, and on the right whose turn it is and since when:
  [the turn line](#the-turn-line).
- **Title.**
- **CodeScope's line**, sometimes with a button, and a `?` that opens this page at its entry. Its
  colour is its tone:

| Tone | Colour | Means |
| --- | --- | --- |
| working | accent | CodeScope or the agent is busy with it. |
| waiting | grey | It waits for something that clears on its own, or for a move. |
| needs you | amber | It can't go on without you. It counts in *needs you* and shows under the *Needs you* filter. |
| failed | red | Something went wrong; the line says what. |

Click a card to open its drawer. The drawer repeats the line, explains its button, and has *Learn
more* links to the same entries. Words such as *dispatch*, *round* and *findings* are defined in
the [glossary](../../../GLOSSARY.md).

## The turn line

Only items in Researching, Needs decision, In progress and In review have a turn. It comes from
what GitHub shows, so every teammate sees the same turn. It reads `<who> · <time since>`, and the
time is left out when GitHub doesn't say when the turn began. It is amber when it is your turn,
and the item then needs you.

### Agent's turn

`Your agent · 6 min`, `@sanne's agent · 6 min`, `An agent · 6 min`

- **Means:** an agent works on the item. That is the case in Researching, in *In progress* before
  the pull request is open, and on a pull request with failing checks or a conflict that nobody
  has reviewed yet. `Your agent` when you are the only assignee, `@login's agent` for one other
  assignee, `An agent` otherwise.
- **Next:** the round ends with findings, a pull request, a push or a reply.
- **You can:** open the session with *Open tab* in the drawer and steer it.

### CI's turn

`CI · 2 min`

- **Means:** the checks on its open pull request are running. The time counts from its last commit.
- **Next:** passing checks hand the turn to the reviewers or the assignees. Failing checks hand it
  to the agent, which repairs them on a pull request its dispatch opened.
- **You can:** wait.

### Assignees' turn

`You · 6 min`, `@sanne · 6 min`, `You, @sanne +1`, `Unassigned`

- **Means:** the item waits on the people it is assigned to. That is the case in Needs decision,
  on a draft pull request, on a pull request someone reviewed, and on a reviewed pull request with
  failing checks or a conflict. `You` comes first, then at most one other name, then `+N`.
  `Unassigned` when nobody is.
- **Next:** nothing, until an assignee acts.
- **You can:** answer the decision points and move it to Ready, test a draft by hand and click
  *Ready for review*, or handle a review in the tab or by moving the item to Ready.

### Reviewers' turn

`Reviewers · 1 h`, `You, @lead +2 · 1 h`

- **Means:** its pull request is ready for review and its checks are done. The names are the
  reviewers asked and not heard from yet, with `org/team` for a team. `Reviewers` when nobody was
  asked by name and nobody has reviewed it yet.
- **Next:** a submitted review hands the turn to the assignees.
- **You can:** review it on GitHub when you are asked.

### Nobody's turn

`Nobody`

- **Means:** the item is closed or merged, but still in a progress column.
- **Next:** GitHub's workflows move it to Done; CodeScope cleans up its worktree.
- **You can:** move it to Done yourself if your board has no workflow that does.

## Why an item waits to start

An item in Research or Ready shows one of these lines when its round doesn't start. Most of them
are grey: the item only waits and nothing rings. Where who moved the item, or when, is all that
holds it, the card offers *Start*: it counts that move as yours. See
[who can start a dispatch](../explanation/who-can-start.md).

### Closed

`Closed, so nothing starts`

- **Means:** the issue is closed, or the pull request is closed or merged.
- **Next:** nothing.
- **You can:** reopen it and move it again, or move it out of the column.

### Draft issue

`A draft: convert it to an issue to start`

- **Means:** a draft issue has no repository and no timeline that says who moved it.
- **Next:** nothing.
- **You can:** convert it to an issue on GitHub, then move it again.

### Assigned to someone else

The card shows no line of CodeScope's.

- **Means:** the item is assigned to others and not to you, so their tool works on it.
- **Next:** nothing starts in your CodeScope.
- **You can:** assign it to yourself and move it again to work on it.

### No move on its timeline

`No move on its timeline: move it again to start`

- **Means:** two minutes or more after the item got into this column, its timeline on GitHub still
  shows no move into it.
- **Next:** nothing.
- **You can:** move it out and back in.

### Move not on its timeline yet

`Waits for its move to show on its timeline`

- **Means:** the item got into this column less than two minutes ago, and GitHub doesn't show that
  move on its timeline yet.
- **Next:** it starts at a board read once the move shows. After two minutes without it, the line
  becomes [No move on its timeline](#no-move-on-its-timeline).
- **You can:** wait.

### Moved before the board was added

`Moved before the board was added: move it again to start` · *Start*

- **Means:** it was moved into this column before you added the board to CodeScope. Only later
  moves start anything.
- **Next:** nothing.
- **You can:** click *Start*, or move it again.

### Moved before its column was remapped

`Moved before its column was remapped: move it again to start` · *Start*

- **Means:** it was moved into this column before you mapped the column to its role in *Board
  settings*.
- **Next:** nothing.
- **You can:** click *Start*, or move it again.

### Moved by a workflow

`Moved by a workflow: move it yourself to start` · *Start*

- **Means:** a GitHub workflow or automation made the move. A workflow never starts a dispatch.
- **Next:** nothing.
- **You can:** click *Start*, or move it yourself.

### Moved by someone else

`Moved by @login: move it yourself to start` · *Start*

- **Means:** someone else made the move. A move by someone else starts a dispatch only when they
  have write access to the repository and the item is assigned to you alone.
- **Next:** nothing.
- **You can:** click *Start*, or move it yourself.

### Couldn't check write access

`Couldn't check whether @login can write: retrying`

- **Means:** someone else moved an item assigned to you alone, and GitHub or Gitea didn't answer
  whether they can write to the repository. Gitea answers that only to a repository's admins.
- **Next:** the next board read asks again, and the item starts when they can.
- **You can:** wait, or move it yourself. On Gitea, unless you are an admin of the repository,
  only your own move starts it.

### Already started

The card shows the line of the round that started.

- **Means:** this move already started a round.
- **Next:** see that round's line.
- **You can:** move it again to start another round.

### No project for its repository

`No project has owner/name as a remote` · *Clone and start*

- **Means:** no project in the sidebar has a remote that points to the item's repository. Tone:
  needs you, and the bell rings once for the move.
- **Next:** nothing.
- **You can:** click *Clone and start*. CodeScope clones the repository as a new project, and the
  next board read starts the round.

### Several projects for its repository

`Several projects have owner/name as a remote` · *Start…*

- **Means:** more than one project has a remote for the item's repository. Tone: needs you, and
  the bell rings once for the move.
- **Next:** nothing.
- **You can:** click *Start…* and pick the project that works on it, for this item or for every
  item of the repository on this board. *Board settings* keeps the pick per repository.

### Progress column missing

`Add a column <role> to the board to start`

- **Means:** the board has no column for the progress role this round moves the item into, such as
  Researching or In progress.
- **Next:** nothing.
- **You can:** add the column on GitHub, or map an existing one in *Board settings*. See
  [Add a board and map its columns](../how-to/add-a-board.md).

### Waits for a slot

`Waits: N dispatches are running`

- **Means:** your dispatches already fill *Dispatches at the same time* in *Settings → Boards*.
  Items in Researching and In progress count. Items in Needs decision and In review don't.
- **Next:** it starts at a board read once one of yours leaves those columns.
- **You can:** wait, or raise the limit.

### Waits for disk space

`Waits: 2.1 GB free on D:`

- **Means:** the drive of the item's worktree has less free space than *Free space a start needs*
  in *Settings → Boards*, 5 GB unless you changed it. When the repository is on another drive, the
  drive with less free space counts. On macOS and Linux the card names the folder the drive is
  mounted at, such as `/home`.
- **Next:** it starts at the first board read after there is room again. The bell rings once for the
  drive: see [A dispatch needs you](notifications.md#a-dispatch-needs-you).
- **You can:** free space on that drive, or lower the setting. 0 turns the check off.

### Waits for a free worktree

`Waits for a free worktree`

- **Means:** the project's dispatches take turns in worktrees you named, and every one of them is
  busy. A named worktree is busy while the round of the item that holds it runs, while something
  works in one of its tabs, while it has changes or files git doesn't ignore, while a tab you
  opened or a Claude Code you started is on it, and while its folder is gone. Repairs and replies
  to review comments for an item whose worktree went to another item wait the same way.
- **Next:** it starts at a board read once a named worktree is free. It takes the worktree it held
  last when that one is free, so its session goes on.
- **You can:** wait, close your own tabs on a named worktree, commit or discard the changes in one
  that holds some, or name another worktree in *Project settings…*. See
  [Dispatch into worktrees you already have](../how-to/project-settings.md#dispatch-into-worktrees-you-already-have).

### Pull request open elsewhere

`Pull request #N is open for it: add that to the board to work on it`, or `Pull requests #N and #M
are open for it: add one to the board to work on it`

- **Means:** the issue is in Ready, and a pull request that no dispatch of yours opened is open for
  it.
- **Next:** nothing.
- **You can:** add that pull request to the board and move it to Ready, which starts a review
  round on it.

### Moved while a pull request was open

`Pull request #N was open when it was moved: move it again to start`

- **Means:** the issue was moved to Ready while a pull request from elsewhere was open for it.
  That move starts nothing, even after the pull request closed.
- **Next:** nothing.
- **You can:** move it again.

### Waits for its pull request to be read

`Waits for its pull request to be read`

- **Means:** your dispatch opened a pull request that no board read since CodeScope started has
  seen, so it isn't known yet whether Ready starts a review round or implements again.
- **Next:** it starts at the board read that sees the pull request.
- **You can:** wait.

### Opened by a dispatch

`Opened by the dispatch of #N: move #N to work on it`

- **Means:** this pull request item was opened by your dispatch of issue `#N`, and that dispatch
  already works on it.
- **Next:** nothing.
- **You can:** move issue `#N` to Ready to start a review round.

### Pull request from a fork

`From a fork: its branch steers the agent, so it starts only once you confirm` · *Start…*

- **Means:** the pull request's branch comes from a fork. The agent loads skills, `CLAUDE.md` and
  settings from that branch, so they can run commands on your computer. Tone: needs you, and the
  bell rings once for the move.
- **Next:** nothing.
- **You can:** look at what the pull request changes, then click *Start…*. The dialog says whether
  the agent can push to the fork or only reply.

### Session busy

`Waits for the session in its worktree to be idle`

- **Means:** a session runs in the item's worktree and isn't waiting for a prompt, so it can't take
  the task yet.
- **Next:** it starts once the session is idle.
- **You can:** wait, or finish what runs there.

### Unsent input in its tab

`Waits for Enter in its session's tab: something was typed there`

- **Means:** Claude Code or Codex waits for a prompt in a tab on the item's worktree, or the round's
  own tab is back at its shell, but something was typed there after the last Enter. The task, or
  the command that resumes the session, would join that draft.
- **Next:** it starts once the line is sent or cleared.
- **You can:** press Enter in that tab, or clear what you typed.

### Session stopped with Ctrl+Z

`Waits: its session was stopped with Ctrl+Z; type fg in its tab to resume it`

- **Means:** Claude Code or Codex in a tab on the item's worktree is suspended, so what CodeScope
  types would reach the shell.
- **Next:** it starts once the session runs again and is idle.
- **You can:** type `fg` in that tab.

### Another program in its tab

`Waits: quit what runs in its worktree's tab, or close the tab`

- **Means:** something other than an idle Claude Code or Codex runs in a tab on the item's
  worktree, or CodeScope can't read what runs there, such as a Codex whose turn it hasn't read yet.
- **Next:** it starts once the tab is free.
- **You can:** quit that program, or close the tab.

## Starting a round

### Starting

`Starting research…`, `Starting implementation…`, `Starting review…`

- **Means:** CodeScope creates or reuses the worktree, checks on GitHub that the item is still in
  its trigger column, hands the task to the session, assigns the item to you if nobody is and moves
  it to its progress column. In a worktree another item held, that item's leave runs first, with
  its output in `.codescope/leave.log`.
- **Next:** the round's own line, such as [Research runs](#research-runs).
- **You can:** wait.

### Setting up its worktree

`Setting up its worktree for research…` (or another round)

- **Means:** CodeScope gets the worktree ready before the session gets its task. The repository's
  setup script, or the project's setup command, runs in a new worktree, or where what it depends
  on changed. Then the take runs for this item. Their output goes to `.codescope/setup.log` and
  `.codescope/take.log`.
- **Next:** the round starts when they end well, unless someone moved the item meanwhile: see
  [Moved during setup](#moved-during-setup). One that fails, or runs longer than the project's
  minutes (30 by default), stops the round.
- **You can:** read the logs in the worktree. See
  [Set up a project for dispatch](../how-to/project-settings.md).

### Couldn't start

`Couldn't start: <what went wrong>`, or `Couldn't start: <what went wrong> · tries again at 14:32`

- **Means:** the round failed to start, for example because the setup, the take or the leave
  failed, git couldn't create the worktree or `gh` refused a step. Of a failed git command the card shows the command and the
  line where git says what went wrong. The toast *Couldn't start #N* says the same. When the message
  is longer, the drawer shows all of it under *What went wrong*. The worktree stays.
- **Next:** when CodeScope couldn't reach the remote, or the same worktree was still being created,
  it tries again by itself 2 minutes later, at most 3 times for the move. Otherwise nothing.
- **You can:** fix the cause, then click *Try again* on the card or in the drawer. It starts the
  round on the same move, counted as yours the way *Start* counts it. Moving the item again does
  the same.

### Moved during setup

`Moved to Todo during setup · implementation didn't start` (or another column and round)

- **Means:** someone moved the item out of its trigger column while CodeScope set up the round's
  worktree. Right before it would move the item to its progress column, CodeScope reads the
  item's column on GitHub. It leaves the item where it was put, and the session gets no task. The
  toast *Didn't start implementation on #N* said the same. The worktree stays.
- **Next:** nothing; this move doesn't try again.
- **You can:** move it to Research or Ready to start the round, in the same worktree.

## While a round runs

### Research runs

`Research · <branch>`

- **Means:** the agent works out the cause and an approach in the worktree on `<branch>`, and
  writes them to `.codescope/findings.md`.
- **Next:** once the session is idle with that file written, CodeScope checks it and posts it.
- **You can:** open its tab and steer it.

### Implementation runs

`Implementation · <branch>`

- **Means:** the agent changes the code on `<branch>`. For an issue, CodeScope created that branch
  on GitHub, linked to the issue.
- **Next:** the round ends when the agent's pull request is open. A ready pull request moves the
  item to In review; a draft keeps it in *In progress* for you to test by hand.
- **You can:** open its tab and steer it.

### Review runs

`Review · <branch>`

- **Means:** a review round: the agent handles the review on the pull request, repairs what is red
  or conflicting, and replies.
- **Next:** the round ends when the agent has pushed, replied in the review threads, or written
  `.codescope/reply.md`, and its session is idle.
- **You can:** open its tab and steer it.

### Waiting for your answer

`Waiting for your answer in the tab for 1 min`

- **Means:** a Claude Code session's terminal title has said `✳` for 2 seconds in a turn that goes
  on: it asks you a question or a permission.
- **Next:** the line goes once the session works again or its turn ends, which is normally once
  you answer.
- **You can:** open its tab and answer. See
  [how CodeScope tells an agent waits on you](../explanation/waiting-on-you.md).

### May be waiting for you

`May be waiting for you · nothing new for 4 min`

- **Means:** the session has been mid-turn for 3 minutes or more with nothing new: no write to its
  transcript, nor, for Claude Code, to its subagents' transcripts. This is the rule for agents
  other than Claude Code, and for a Claude Code session whose terminal title CodeScope can't read,
  such as inside tmux. It is often a question or a permission prompt, but a long build looks the
  same.
- **Next:** the line goes once something new reaches a transcript.
- **You can:** open its tab and look. See
  [how CodeScope tells an agent waits on you](../explanation/waiting-on-you.md).

## Findings

### Posting the findings

`Posting the findings…`

- **Means:** CodeScope posts `.codescope/findings.md` as a comment on the issue, or on the pull
  request for a pull request item.
- **Next:** the item moves to Needs decision.
- **You can:** wait.

### Findings incomplete

`Findings incomplete: <problems>`

- **Means:** the findings lack a section or have a decision point in the wrong format.
  CodeScope tells an idle Claude Code session on the worktree what to fix. Otherwise the bell
  rings *Findings on #N can't be posted yet*.
- **Next:** CodeScope checks the file again once the session is idle.
- **You can:** have the session fix the file, or fix it yourself.

### Couldn't post the findings

`Couldn't post the findings: <message>`

- **Means:** GitHub refused the comment.
- **Next:** CodeScope tries again after 2 minutes.
- **You can:** fix the cause, such as the `gh` sign-in.

### Findings posted, not saved

`Findings posted, not saved: <message>`

- **Means:** the comment is on GitHub, but CodeScope couldn't record that in `projects.json`.
- **Next:** CodeScope tries again after 2 minutes.
- **You can:** check that `projects.json` can be written.

### Findings written, tab busy

`Findings written · to post them, quit what runs in its worktree's tab, or close the tab`, or `…
its agent may not be done: to post them, quit what runs in its tab, or close the tab`, or `… to
post them, type fg in its session's tab to resume it, or close the tab`

- **Means:** `.codescope/findings.md` is written, but the tab isn't idle: another program runs
  there, an agent whose turns CodeScope can't read, or a session stopped with Ctrl+Z.
- **Next:** CodeScope posts the findings once the tab is free.
- **You can:** do what the line says.

### Research stopped without findings

`Research stopped without findings · waiting for you in the tab`, or `… its tab is closed`

- **Means:** the research session went idle, or its tab was closed, without writing
  `.codescope/findings.md`. The bell rings once.
- **Next:** nothing.
- **You can:** open the tab and ask the agent to finish, or move the item back to Research to start
  over.

### Findings posted

`Findings posted · move it to Ready`

- **Means:** the findings are on the issue, without decision points.
- **Next:** nothing, until you move it.
- **You can:** read the findings, then move the item to Ready to implement it. On a pull request
  item, Ready starts a review round.

### Decision points posted

`Decision points posted · answer on the issue` (or `on the pull request`)

- **Means:** the findings ask decision points, and CodeScope hasn't read them yet.
- **Next:** once read, the line becomes [Decision points to decide](#decision-points-to-decide).
- **You can:** answer on GitHub. See [Answer decision points](../how-to/answer-decision-points.md).

### Decision points to decide

`2 decision points · decide here or on the issue` · *Decide*

- **Means:** the findings ask decision points, and nobody has answered yet.
- **Next:** nothing, until someone answers.
- **You can:** click *Decide*, or answer on GitHub.

### Answered, move it to Ready

`Answered by you: B1 A, B2 B · move it to Ready`, or `Answered by @login: …`

- **Means:** someone with write access answered the decision points.
- **Next:** nothing, until the item moves to Ready.
- **You can:** move it to Ready. The answers reach the session with the next round's task.

### Answered, next round starts

`Answered by you: B1 A · implementation starts` (or `a review starts`)

- **Means:** you answered with *Decide* and let it move the item to Ready.
- **Next:** the next board read starts the round.
- **You can:** wait.

## The pull request

### Implementation stopped without a pull request

`Waiting for you in the tab`

- **Means:** the implementation session went idle without opening a pull request. Often it asks a
  question. The bell rings once.
- **Next:** nothing.
- **You can:** open the tab and answer or steer the agent.

### Reporting the pull request

`Reporting the pull request…`

- **Means:** the agent opened its pull request. CodeScope reports it on the issue and moves the
  item on.
- **Next:** a ready pull request moves the item to In review; a draft leaves it where it is.
- **You can:** wait.

### Couldn't report the pull request

`Couldn't report the pull request: <message>`

- **Means:** GitHub refused the comment that reports the pull request on the issue.
- **Next:** CodeScope tries again after 2 minutes.
- **You can:** fix the cause, such as the `gh` sign-in.

### Couldn't move it to In review

`Couldn't move it to In review: <message>`

- **Means:** the pull request is ready, but GitHub refused the move to In review.
- **Next:** CodeScope tries again after 2 minutes.
- **You can:** move it to In review yourself.

### Pull request reported, not read yet

`PR #N`

- **Means:** the agent opened `PR #N`, and no board read has read it yet.
- **Next:** the next read shows its checks or its draft state.
- **You can:** wait.

### Draft pull request to test by hand

`Draft PR #N · test by hand` · *Ready for review*

- **Means:** the agent opened a draft because part of the change needs testing by hand. The drawer
  shows the pull request's *Test by hand* section. The bell rings once.
- **Next:** nothing, until the pull request is marked ready.
- **You can:** test it, then click *Ready for review*. See
  [Test by hand and mark the PR ready](../how-to/test-by-hand.md).

### Draft pull request, moves once ready

`Draft PR #N · moves to In review once marked ready` · *Ready for review*

- **Means:** this pull request item is a draft after its round.
- **Next:** it moves to In review once someone marks it ready.
- **You can:** click *Ready for review* when it is.

### Marking it ready for review

`Marking PR #N ready for review…`

- **Means:** you clicked *Ready for review*, and CodeScope marks the pull request ready.
- **Next:** the item moves to In review, and CodeScope asks the project's reviewers.
- **You can:** wait.

### Pull request open

`PR #N · no checks`, `PR #N · checks running`, `PR #N · checks passing`

- **Means:** the pull request is open and ready for review, with this state of its checks.
  `no checks` means no check has reported on its last commit yet: the repository runs none on
  pull requests, or the first hasn't started. See
  [Run checks on pull requests](../how-to/prepare-a-repository.md#run-checks-on-pull-requests).
- **Next:** the reviewers review it. On a pull request your dispatch opened, a failing check, a
  conflict or a base that moved on starts a repair while nobody has reviewed it.
- **You can:** merge it once it is approved. Move it to Ready to hand a review to the agent.

### Checks failing

`PR #N · checks failing`

- **Means:** a check on the pull request failed.
- **Next:** on a pull request your dispatch opened that nobody reviewed yet, CodeScope starts a
  repair. After a review, it waits for you.
- **You can:** move it to Ready for a review round, which repairs the checks too, or fix it in the
  tab.

### Pull request merged

`PR #N merged`

- **Means:** the pull request is merged.
- **Next:** GitHub moves the item to Done, and CodeScope cleans up the worktree.
- **You can:** wait.

## A review round

### Reporting the review

`Reporting the review…`

- **Means:** the review round ended. CodeScope posts `.codescope/reply.md` on the pull request, if
  the agent wrote one, and reports the round on the issue.
- **Next:** the pull request's own line.
- **You can:** wait.

### Couldn't report the review

`Couldn't report the review: <message>`

- **Means:** GitHub refused the reply or the report.
- **Next:** CodeScope tries again after 2 minutes.
- **You can:** fix the cause, such as the `gh` sign-in.

### Review answered, tab busy

`Review answered · to report it, quit what runs in its worktree's tab, or close the tab`, or the
same with `its agent may not be done` or `type fg in its session's tab`

- **Means:** the agent wrote its reply, but the tab isn't idle.
- **Next:** CodeScope reports the review once the tab is free.
- **You can:** do what the line says.

### Review stopped without a push or a reply

`Review stopped without a push or a reply · waiting for you in the tab`

- **Means:** the review session went idle without pushing, replying or writing
  `.codescope/reply.md`. The bell rings once.
- **Next:** nothing.
- **You can:** open the tab and steer the agent.

### Reply incomplete

`Reply incomplete: <problems>`

- **Means:** `.codescope/reply.md` can't be posted as it is. CodeScope tells an idle Claude Code
  session what to fix. Otherwise the bell rings *The reply on #N can't be posted yet*.
- **Next:** CodeScope checks the file again once the session is idle.
- **You can:** have the session fix the file, or fix it yourself.

## Repairs

CodeScope repairs a pull request its dispatch opened, while nobody has reviewed it: failing checks,
a conflict with its base, or a base it must catch up with. It tries twice in a row at most.

### Repairing

`Repairing failed checks · 1 of 2`, `Resolving a conflict with its base · 1 of 2`, `Catching up
with its base · 1 of 2`

- **Means:** the session runs the repair skill on that fault.
- **Next:** the repair ends with a push.
- **You can:** open its tab and steer it.

### Repair waits for its session

`Checks failed · the repair waits for its session`, or `It conflicts with its base · …`, or `It must
catch up with its base · …`

- **Means:** a repair is due, but the session isn't idle.
- **Next:** the repair starts once the session is idle.
- **You can:** wait, or finish what runs there.

### Repair stopped without a push

`The repair stopped without a push · see its session`

- **Means:** the repair session went idle without pushing. It stops on purpose when a conflict
  needs a functional choice, or when the failure doesn't come from its branch. The bell rings once.
- **Next:** nothing.
- **You can:** read the session and decide.

### Failed after two repairs

`Checks failed after 2 repairs · it needs you` (or the conflict or catch-up)

- **Means:** two repairs in a row didn't fix it. The bell rings once.
- **Next:** nothing. A comment by someone else with write access starts the count again.
- **You can:** fix it in the tab, or move the item to Ready for a review round.

## Comments on the pull request

Until its first review, a comment on the pull request your dispatch opened, by someone else with
write access, goes into the session.

### Comment waits for its session

`@login commented · waits for its session`

- **Means:** a comment came in while the session wasn't idle.
- **Next:** CodeScope hands it over once the session is idle.
- **You can:** wait.

### Comment handed to its session

`@login commented · handed to its session`

- **Means:** the agent works on the comment.
- **Next:** it pushes, replies in review threads, or writes `.codescope/reply.md`, which CodeScope
  posts.
- **You can:** open its tab and steer it.

### Posting the reply

`Posting the reply…`

- **Means:** CodeScope posts `.codescope/reply.md` on the pull request.
- **Next:** the pull request's own line.
- **You can:** wait.

### Couldn't post the reply

`Couldn't post the reply: <message>`

- **Means:** GitHub refused the reply.
- **Next:** CodeScope tries again after 2 minutes.
- **You can:** fix the cause, such as the `gh` sign-in.

### Session stopped after a comment

`@login commented · its session stopped without a push or a reply`

- **Means:** the session went idle after the comment without pushing or replying. The bell rings
  once.
- **Next:** nothing.
- **You can:** open the tab and steer the agent.

## Moved out of the way

### Moved to Todo

`Moved to Todo · nothing more runs until it moves again`

- **Means:** someone moved a dispatched item to Todo, by hand or with *Move back to Todo* in the
  drawer. CodeScope sends nothing more into its session, posts nothing for it and rings nothing.
  The tab and the worktree stay. In worktrees you named, another item can take the worktree
  meanwhile; then its tab closes and only its branch stays.
- **Next:** nothing.
- **You can:** move it to Research or Ready to go on, in the same worktree. In worktrees you named
  it goes on in the one it held last when that one is free, else in another free one, and its
  session resumes only in the worktree it ran in.

## Cleanup

Once the pull request is merged, or the issue is closed without one, CodeScope closes the tabs on
the worktree and removes the worktree and its local branch.

### Cleaning up

`Cleaning up…`

- **Means:** CodeScope closes the tabs and removes the worktree.
- **Next:** the toast *Cleaned up #N*, and the line goes.
- **You can:** wait.

### Close its tab to clean up

`Close the <tab> tab to clean up`

- **Means:** that tab runs a program whose turns CodeScope can't read, such as an agent CLI
  without telemetry, so it counts as working. CodeScope never closes a tab that works. A tab that
  works or holds typed text also holds cleanup up, without this line.
- **Next:** cleanup goes on once the tab is closed.
- **You can:** close the tab.

### Kept its worktree

`Kept its worktree · uncommitted changes`, `Kept its worktree · commits of its own`

- **Means:** the worktree holds work that neither the merge nor the default branch has, so
  CodeScope removes nothing.
- **Next:** nothing.
- **You can:** keep or push that work, then remove the worktree yourself from the sidebar.

### Couldn't clean up

`Couldn't clean up: <message>`

- **Means:** git refused to remove the worktree.
- **Next:** CodeScope doesn't close the tabs again.
- **You can:** fix the cause, then remove the worktree from the sidebar.

## Which line a card shows

A card shows one line. Before a round starts, the first of these that applies wins:

1. Starting, or setting up its worktree.
2. Couldn't start.
3. Moved during setup.
4. Why it waits to start.
5. Findings written, tab busy.
6. Couldn't post the findings, or findings posted, not saved.
7. Findings incomplete.
8. Posting the findings.

Otherwise the dispatch's own line, in this order:

1. Cleanup.
2. Moved to Todo.
3. A repair or a comment on the pull request.
4. Waiting for your answer, or may be waiting for you.
5. The round's pull request, its review, or research that stopped.
6. The findings and the decision points, or the round that runs.

## The drawer's callouts

When the card has a button, the drawer explains it in an amber callout:

| Callout | Button | Card states |
| --- | --- | --- |
| Test this by hand | *Ready for review* | [Draft pull request to test by hand](#draft-pull-request-to-test-by-hand) |
| Draft pull request | *Ready for review* | [Draft pull request, moves once ready](#draft-pull-request-moves-once-ready) |
| Decision points | *Decide* | [Decision points to decide](#decision-points-to-decide) |
| A pull request from a fork | *Start…* | [Pull request from a fork](#pull-request-from-a-fork) |
| Waits for your move | *Start* | [Moved before the board was added](#moved-before-the-board-was-added), [before its column was remapped](#moved-before-its-column-was-remapped), [by a workflow](#moved-by-a-workflow), [by someone else](#moved-by-someone-else) |
| Clone it first | *Clone and start* | [No project for its repository](#no-project-for-its-repository) |
| Which project? | *Start…* | [Several projects for its repository](#several-projects-for-its-repository) |
| Couldn't start | *Try again* | [Couldn't start](#couldnt-start) |
