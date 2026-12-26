# Test by hand and mark the PR ready

When the agent can't test everything itself, such as how a screen looks or another operating
system, it opens its pull request as a draft with a `## Test by hand` section in the body. The item
stays in *In progress*, and the card says
[Draft PR #N · test by hand](../reference/card-states.md#draft-pull-request-to-test-by-hand). The
bell rings *Draft PR #N for #M*.

When it could test everything, it opens a ready pull request and the item moves to In review on
its own.

## Test it

1. Click the card. The drawer's callout *Test this by hand* names the draft, and its *TEST BY HAND*
   section shows the steps from the pull request's body: what stands under `## Test by hand`, up
   to the next heading, or up to Claude Code's *Generated with Claude Code* footer when the
   section ends the body.
2. Click *Open tab* to work in the dispatch's worktree, which has the pull request's branch checked
   out. Run the steps there.
3. When something is wrong, tell the agent in that tab. It pushes to the same pull request.

## Mark it ready

Click *Ready for review* on the card or in the drawer. CodeScope marks the pull request ready on
GitHub, and then:

- moves the item to In review, when the pull request is the dispatch's own and the item hasn't left
  In progress;
- asks the reviewers from the project's settings to review it, each time it moves the item there.

The drawer says beforehand what will happen, for example *Ready for review marks the PR ready,
moves the item to In review and asks lead for a review.*

Marking the draft ready on GitHub has the same effect: CodeScope moves the item on at the next read
of the pull request.
