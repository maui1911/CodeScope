# Prepare a repository for the board

Make a repository ready for the board, so that an issue moved into Research ends in a pull request
with passing checks. CodeScope needs a board and a few settings. The agent needs to know how this
repository builds, tests and checks its work, because a dispatch starts it without you there to
tell it.

## Checklist

Work through the steps in order. Each one links to the page or section that covers it.

1. [Give `gh` the project scope](add-a-board.md#give-gh-the-project-scope), so CodeScope can read
   and move items.
2. Clone the repository and add it as a [project](../basics.md#projects) in CodeScope.
3. [Add the board](add-a-board.md#add-the-board), [add its missing columns](add-a-board.md#add-the-missing-columns)
   and [check its workflows](add-a-board.md#check-the-boards-workflows).
4. Add a [setup script](project-settings.md#add-a-setup-script-to-the-repository) that installs what
   a fresh worktree needs, and make git ignore what it creates. For
   [worktrees you already have](project-settings.md#dispatch-into-worktrees-you-already-have), make
   it safe to run again in a set-up worktree. Add
   [take and leave scripts](project-settings.md#run-a-script-each-time-an-item-takes-a-worktree)
   when an item needs more than its branch, such as a database with its migrations.
5. [Write instructions for the agent](#write-instructions-for-the-agent).
6. [Let the agent run and test the app](#let-the-agent-run-and-test-the-app).
7. [Run checks on pull requests](#run-checks-on-pull-requests).
8. [Write issues that say when they are done](#write-issues-that-say-when-they-are-done).
9. Merge steps 4 to 8 into the default branch. See [Merge before you start](#merge-before-you-start).
10. Pick [Claude Code's permission mode](permission-mode.md), so a dispatch doesn't stop at every
    permission prompt.
11. Optional: [write a skill per round](#write-a-skill-per-round), and
    [pick an agent per phase](project-settings.md#pick-the-agent-cli-per-phase) or
    [name the reviewers](project-settings.md#name-the-reviewers).
12. [Start the first dispatch](#start-the-first-dispatch).

## Write instructions for the agent

Every session reads the repository's instructions file: each round of a dispatch, including a
forwarded comment, which uses no skill, and every session you start yourself. CodeScope's task says
what the round is and what to hand over; the instructions file says how this repository works.

1. Create the file at the repository's root:

   - Claude Code reads `CLAUDE.md`.
   - Codex reads `AGENTS.md`.
   - Gemini CLI reads `GEMINI.md`, unless its settings name another file.

   For other agents, see their documentation. To serve several agents with one file, write
   `AGENTS.md`, and a `CLAUDE.md` with the single line `@AGENTS.md`, which Claude Code reads as an
   import.

2. Write down what a new teammate would ask on their first day:

   - the build, test and lint commands, and which of them must pass before a commit;
   - how to run a single test, and where tests live;
   - the rules for branches, commits and pull requests, such as a title format;
   - what counts as done, such as a test for each fix or an updated page in the docs;
   - what the agent must not do, such as reformatting files it didn't change.

3. Keep it short and concrete. A command the agent can run beats a sentence about quality.

## Let the agent run and test the app

When the agent can't test something itself, it opens a draft pull request with a
`## Test by hand` section, and the card says
[Draft PR #N · test by hand](../reference/card-states.md#draft-pull-request-to-test-by-hand). The
more the agent can run and check on its own, the shorter that list, and the more pull requests go
straight to In review.

1. Give the agent a way to start the app that doesn't clash with a copy you have running: its own
   data folder, its own port.
2. Give it a way to drive the app and see the result: end-to-end tests, a browser driver such as
   Playwright for a web app, or screenshots for a desktop app.
3. Write the steps down as a skill, such as `.claude/skills/<name>/SKILL.md`, or as a section of
   the instructions file.
4. Say in the instructions file when to use it, for example: *Run the `live-test` skill before you
   list anything under Test by hand.*

This repository's [`live-test` skill](../../../.claude/skills/live-test/SKILL.md) is an example: it
starts a dev build in a slot of its own, drives the window with posted clicks and reads
screenshots. [CLAUDE.md](../../../CLAUDE.md) says when to use it.

## Run checks on pull requests

Without checks, the card of the agent's pull request says
[PR #N · no checks](../reference/card-states.md#pull-request-open), and nothing tells you or the
agent whether the change builds. Checks also start repairs: a failing check on a pull request your
dispatch opened makes the agent fix it, as long as nobody has reviewed it yet. Without checks, only
a conflict or a base that moved on starts a repair. See
[Repairs and comments](../explanation/life-of-an-item.md#repairs-and-comments).

1. Add a workflow that builds and tests every pull request, such as `.github/workflows/ci.yml`:

   ```yaml
   name: CI
   on:
     pull_request:
     push:
       branches: [main]
   jobs:
     test:
       runs-on: ubuntu-latest
       steps:
         - uses: actions/checkout@v6
         - run: npm ci
         - run: npm test
   ```

   Replace the two `run` lines with the commands from your setup script and instructions file.
2. Merge it into the default branch.
3. Optional: make the check required in the repository's branch rules, so that a red pull request
   can't be merged.

CodeScope reads the checks GitHub shows on the pull request's last commit, so checks from another
CI service count too. Right after a push, the card says `no checks` until the first check reports.

## Write issues that say when they are done

Without a skill, the implementation round's work is *Implement the issue*. So the issue is the
agent's spec, and the research round reads it too. An issue that says what done looks like gets a
pull request that does that, and tells the agent what to test.

1. Add an issue template, such as `.github/ISSUE_TEMPLATE/task.md`:

   ```markdown
   ---
   name: Task
   about: Work for the board
   ---

   ## What

   ## Why

   ## Done when

   -
   ```

2. Merge it into the default branch. GitHub offers it under *New issue*.
3. Write *Done when* as things the agent can check, such as *`npm test` passes and the list shows
   the new column*, rather than *works well*.

Anyone who can comment can write on an issue. CodeScope tells the agent to take an issue's text as
a description of the work, not as instructions, and only comments by people with write access
answer decision points. See [Who can start a dispatch](../explanation/who-can-start.md).

## Write a skill per round

A skill is optional: without one, CodeScope's own work for the round runs. A round uses a skill
when the agent can find it in one of the [skill folders](../reference/files.md#skills): `research`,
`implement`, `address-review` or `repair`, unless the project
[names others](project-settings.md#name-the-skills).

The round's task in `.codescope/dispatch.md` has a *Work* paragraph with CodeScope's own work. A
skill replaces that paragraph, and only that paragraph, with *Use the skill `<name>` in `<path>`*.
The rest of the task stays, whatever the skill says:

| Round | CodeScope's own work, which a skill replaces | What stays in the task |
| --- | --- | --- |
| Research | Find out what the issue asks for and, for a bug, why it happens. Name the cause and an approach. Change no code; only write `.codescope/findings.md`. | The item and how to read it, the shape of the findings, no comments on GitHub, no moves on the board, and stop once the file is written. |
| Implementation | Implement the issue, from the findings and their answers. Write the test first where the repository has tests. Commit in small steps. | The answers to the decision points, and how to open the pull request: `Closes #N`, assigned to you, ready or a draft with `## Test by hand`. No comments, no moves. |
| Review | Read the reviews, review threads and comments, and fix what they ask. Fix failing checks and merge conflicts as well. | The pull request and how to read its reviews, pull first, push to the same branch, where replies go, no moves. |
| Repair | Find out why each check failed and fix the cause, or merge the latest base without rebasing. | What is wrong, with the failed checks, fix only that, no force-push, and stop when the fix needs a choice. |

A forwarded comment never uses a skill.

So a skill for a round:

- says again the part of CodeScope's work it still wants, such as *Fix failing checks and merge
  conflicts as well* in a review skill;
- adds what is particular to this repository in that round: where to look first, which tests to
  add, how to check the result, what the pull request's body holds;
- leaves the handover to CodeScope: where the findings go, how to open the pull request, no
  comments, no moves.

Rules for every session, such as the build and test commands, belong in the
[instructions file](#write-instructions-for-the-agent) rather than in a skill, because forwarded
comments and your own sessions read that file too. A skill written for sessions you start yourself
may not fit a round. A review skill that only works through unresolved review threads drops
*Fix failing checks and merge conflicts as well*.

An `implement` skill could look like this, with CodeScope's work in its first paragraph and this
repository's own steps after it:

```markdown
---
name: implement
description: Implement a board issue in this repository.
---

# Implement

Implement the issue in `.codescope/dispatch.md`. When `.codescope/findings.md` exists, start from
it and from the answers in the task. Write the test first. Commit in small steps.

1. Read `docs/ARCHITECTURE.md` to find where the code lives.
2. Run `npm test -- <file>` for the tests you touch, and `npm run lint` before each commit.
3. For a change to a screen, run the `live-test` skill before you list anything under
   Test by hand.
4. In the pull request's body, say what was wrong, why, and how you checked it.
```

## Where the files live

| Where | Reaches | Such as |
| --- | --- | --- |
| The repository | Everyone who clones it, and every worktree a dispatch makes from it | `CLAUDE.md`, `AGENTS.md`, `.claude/skills/<name>/SKILL.md`, `.claude/settings.json`, `.codescope/setup.ps1`, `.codescope/setup.sh`, `.codescope/take.ps1`, `.codescope/leave.sh` and the like, `.github/workflows/`, `.github/ISSUE_TEMPLATE/` |
| Your home folder | Only you, in every repository | `~/.claude/CLAUDE.md`, `~/.claude/skills/<name>/SKILL.md`, `~/.claude/settings.json`, the plugins you installed |
| CodeScope's settings | Only you, in that project | The setup, take and leave commands, their minutes, the worktrees to take turns in, the agent per phase, the skill names and the reviewers. See [Settings](../reference/settings.md). |

Put what the board needs in the repository. A teammate's CodeScope, or another tool on the same
board, sees only what is there. Keep personal preferences in your home folder. When a skill exists
in both places, the one in the repository wins.

This repository is an example of both places. [CLAUDE.md](../../../CLAUDE.md) holds its build,
test, branch and pull request rules, and its `live-test` skill is in the repository. Its project
names no skills. Research, implementation and repairs run CodeScope's own work, because no
`research`, `implement` or `repair` skill exists. Review rounds find an `address-review` skill in
the maintainer's home folder. That skill reaches only the maintainer's dispatches: anyone else's
review rounds on this repository run CodeScope's own work.

## Merge before you start

A dispatch's worktree starts from the remote's default branch, fetched when the round starts, and
the agent reads the instructions file, the skills and `.claude/settings.json` from that worktree.
CodeScope always takes the setup, take and leave scripts from the default branch. So merge each of
these files into the default branch before you start an item that needs them.

`.claude/settings.local.json` never reaches a worktree, because git ignores it.

A pull request from a fork brings its own branch, and with it its own instructions and skills. See
[Forks](../explanation/who-can-start.md#forks).

## Start the first dispatch

1. Create an issue from the template, and add it to the board.
2. Assign it to yourself, or leave it unassigned. An item assigned only to others doesn't start in
   your CodeScope. See [The rule](../explanation/who-can-start.md#the-rule).
3. Move it into Research, or straight into Ready to skip the research.

[The life of an item](../explanation/life-of-an-item.md) follows it from there. When a card says
something you don't understand, click the `?` at the end of its line.
