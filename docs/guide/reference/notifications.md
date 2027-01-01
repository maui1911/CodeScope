# Bells and toasts

How CodeScope tells you what happened on a board or a bot host, outside the cards themselves. `#N`
is the item's number, `#M` the issue a pull request is for.

- **Bell entry:** a line in the bell's list in the status bar. Click it to open the dispatch's tab,
  or the item's card with its drawer when there is no tab. A bot's ask opens the Control room.
- **OS notification:** the same title and text as the bell entry, from your operating system, sent
  only while CodeScope isn't the active window. On Windows a click on it opens nothing; the bell
  entry does.
- **Toast:** a short message in the CodeScope window that goes away on its own, unless it has
  buttons.

Each error a toast, a bell entry or a card shows also gets a line in `board.log`, with the whole
message. See [Files](files.md#in-codescopes-folders).

Only your own dispatches ring. A bell that belongs to a *Notify me when* setting rings only while
that setting is on. Turned off, it adds no bell entry and no OS notification. The settings are in
*Settings → Boards* and are all on by default. See [Settings](settings.md).

## Bells

Each heading below is the label of its setting.

### Findings are ready

| Title | Text |
| --- | --- |
| Findings on #N | Answer the decision points on the issue. (or *on the pull request*) |
| Findings on #N | Move the item to Ready to implement it. |
| Findings on #N | Move the item to Ready for a review round. (a pull request item) |

Rings when a research round's findings are posted. When the move to Needs decision failed, the
text ends with *Couldn't move it to Needs decision:* and the reason.

### A dispatch needs you

| Title | Text | When |
| --- | --- | --- |
| #N waits for you | `<title>`. No project has owner/name as a remote: clone it to start. | [No project for its repository](card-states.md#no-project-for-its-repository) |
| #N waits for you | `<title>`. Several projects have owner/name as a remote: pick the one that works on it. | [Several projects for its repository](card-states.md#several-projects-for-its-repository) |
| #N waits for you | `<title>`. From a fork: look at what its branch changes, then start it. | [Pull request from a fork](card-states.md#pull-request-from-a-fork) |
| Starts wait for space on D: | 2.1 GB free, 5 GB needed. #N starts once there is room. (or *#N and #M start*) | [Waits for disk space](card-states.md#waits-for-disk-space) |
| #N waits for you | Research stopped without findings. (or *…, and its tab is closed.*) | [Research stopped without findings](card-states.md#research-stopped-without-findings) |
| #N waits for you | Implementation stopped without a pull request. | [Implementation stopped without a pull request](card-states.md#implementation-stopped-without-a-pull-request) |
| #N waits for you | Review stopped without a push or a reply. | [Review stopped without a push or a reply](card-states.md#review-stopped-without-a-push-or-a-reply) |
| #N waits for you | The repair stopped without a push. | [Repair stopped without a push](card-states.md#repair-stopped-without-a-push) |
| #N waits for you | Checks failed after 2 repairs. (or the conflict or catch-up) | [Failed after two repairs](card-states.md#failed-after-two-repairs) |
| #N waits for you | Its session stopped without a push or a reply after @login commented. | [Session stopped after a comment](card-states.md#session-stopped-after-a-comment) |
| Draft PR #N for #M | Test it by hand, then mark it ready for review. | [Draft pull request to test by hand](card-states.md#draft-pull-request-to-test-by-hand) |
| Draft PR #N updated | It moves to In review once it is marked ready. | [Draft pull request, moves once ready](card-states.md#draft-pull-request-moves-once-ready) |
| Findings on #N can't be posted yet | `<problems>`. Fix .codescope/findings.md, or have its session fix it. | [Findings incomplete](card-states.md#findings-incomplete) |
| The reply on #N can't be posted yet | `<problems>`. Fix .codescope/reply.md, or have its session fix it. | [Reply incomplete](card-states.md#reply-incomplete) |
| The teardown of #N failed | `<why>`. What its setup started may still run. | Cleanup removed its worktree although the [teardown](../how-to/project-settings.md#stop-what-the-setup-started) failed or was stopped after 5 minutes. |

A choice before a round can start (the first three rows) rings once per move. *Starts wait for
space* rings once for a drive, and again only after a start found room there. A round that stops
rings once per stop. The last two ring only when no idle Claude Code session on the worktree could
be told what to fix. When a draft item has no number, the title reads *An item waits for you*.

### A session may be waiting for you

| Title | Text |
| --- | --- |
| #N is waiting for you | `<title>`. Its session asks you something: a question or a permission prompt. |
| #N may be waiting for you | `<title>`. Nothing new in its session for 3 min: maybe a question or a permission prompt. |

Each rings once per wait:

- *Is waiting* rings at once when a Claude Code session's terminal title stops mid-turn. The card
  shows [Waiting for your answer](card-states.md#waiting-for-your-answer). It adds a bell entry
  only: the tab's own *Needs attention* already raises the OS notification for that stop.
- *May be waiting* rings when a dispatched session has gone 3 minutes mid-turn with nothing new,
  for agents other than Claude Code and for a Claude Code session without a title to read. The
  card shows [May be waiting for you](card-states.md#may-be-waiting-for-you).

### Pull requests

| Title | Text |
| --- | --- |
| PR #N for #M | the item's title |
| PR #N updated | the item's title (a pull request item) |

A ready pull request from a round gets a bell entry but no OS notification, and no setting turns
it off.

### A bot asks you

| Title | Text |
| --- | --- |
| `<bot>` asks you | the question |
| `<n>` asks on `<host>` | Open the Control room to answer them. |

Rings once for each ask that appears on a paired bot host, also one opened while CodeScope couldn't
reach the host. The asks a host already holds when CodeScope starts following it, at start or when
you pair, don't ring. More than three new asks at once ring the second entry instead. While
CodeScope isn't the active window it raises an OS notification too, at most one every 10 seconds per
host, and no setting turns it off. See
[Watch your bots and answer their asks](../how-to/watch-your-bots.md#the-bell).

### Tab bells

The bell also lists entries that aren't about a board: a session that finished a turn or needs
attention in a tab, and a new CodeScope release. See
[Projects, worktrees, tabs and agents](../basics.md#the-bell).

## Toasts

### Agents of other projects

| Toast | Says |
| --- | --- |
| `<project>` wants to reach `<project>` | *Allow*, *Always allow* or *Deny*. Stays up for 5 minutes, and raises an OS notification while CodeScope isn't the active window. See [Let an agent ask the agent of another project](../how-to/reach-other-projects.md). |
| Started an agent in `<project>` | The project whose agent asked for it. |
| Could not keep "Always allow" | Why `projects.json` couldn't be written. This request went through. |

### Starting

| Toast | Says |
| --- | --- |
| Research started on #N | The item's title. Also *Implementation started*, *Review started*. When assigning or moving the item failed: *The board isn't up to date:* and what failed. |
| Didn't start research on #N | *Its board was removed.* or *It moved or closed while its round was being prepared.* |
| Couldn't start #N | What went wrong, and *· tries again at 14:32* when it tries again by itself. A start that tries again by itself shows this toast only the first time, and again when it stops trying. The card shows [Couldn't start](card-states.md#couldnt-start). |
| Cloned owner/name | *Clone and start* cloned the repository as a new project. |

### Findings and answers

| Toast | Says |
| --- | --- |
| Findings on #N | The next step, as the bell says it. |
| Findings on #N can't be posted yet | What is missing, when CodeScope told the session. |
| Couldn't post the findings of #N | GitHub's error. The card shows [Couldn't post the findings](card-states.md#couldnt-post-the-findings). |
| Answer posted on #N | *It moved to Ready; implementation starts at the next board read.*, *Move it to Ready to start implementation.*, *It isn't in Needs decision anymore, so it stays where it is.*, or *Couldn't move it to Ready:* and the reason. |

### The pull request

| Toast | Says |
| --- | --- |
| PR #N for #M | The item's title. |
| Draft PR #N for #M | *Test it by hand, then mark it ready for review.* |
| Couldn't report PR #N on the issue | GitHub's error. |
| Couldn't move #N to In review | GitHub's error. |
| Couldn't ask for a review of PR #N | GitHub's error, when asking the project's reviewers failed. |
| Couldn't mark PR #N ready for review | GitHub's error. |
| PR #N is ready for review | *Ready for review* worked. |
| Can't open its session | *Its worktree folder `<name>` is gone.* |

### Review rounds, comments and repairs

| Toast | Says |
| --- | --- |
| Couldn't report the review of #N | GitHub's error. |
| @login commented on PR #N | *Handed to the session of #N.* |
| Couldn't hand the comments on #N to its session | The reason. |
| Reply posted on PR #N | `.codescope/reply.md` is on the pull request. |
| Couldn't post the reply on PR #N | GitHub's error. |
| Repair started on #N | The fault: *Checks failed*, *It conflicts with its base* or *It must catch up with its base*. |
| Couldn't start the repair of #N | The reason. |

### Cleanup and the board

| Toast | Says |
| --- | --- |
| Cleaned up #N | *Removed its worktree and the branch `<branch>`*, and whether the branch on GitHub went too. *Its teardown failed.* when it did, with the reason in the bell. |
| Kept the worktree of #N | *It has uncommitted changes.* or *Its branch has commits that neither the merge nor the default branch holds.* |
| Couldn't clean up #N | git's error. |
| The teardown in `<worktree>` failed | Why, after *Remove worktree…* in the sidebar. The worktree goes anyway. |
| Couldn't move #N back to Todo | GitHub's error, after *Move back to Todo* in the drawer. |
| Couldn't remove the board | The reason. |
| Can't open project settings | *Couldn't read projects.json:* and the reason. |
