# Answer decision points

After research, findings can ask you to choose: each decision point (`B1`, `B2`, …) has lettered
options and the agent's advice. The item waits in Needs decision with
[Decision points to decide](../reference/card-states.md#decision-points-to-decide) on its card until
someone answers. You can answer in CodeScope or on GitHub.

## Answer in CodeScope

1. Click *Decide* on the card, or in its drawer. The dialog shows each decision point with the
   advice selected. *Read the findings on GitHub* opens the whole comment.
2. Pick an option per point.
3. Optional: under *Anything the agent should know*, add a note.
4. Leave *Move to Ready afterwards* on to start the next round right away, or turn it off to move
   the item yourself later.
5. Click *Send answer*.

CodeScope posts your answer as a comment where the findings are, such as `B1 A, B2 B`, with the note
as a paragraph after it. With *Move to Ready afterwards* on, it moves the item to Ready, and the next
board read starts implementation, or a review round on a pull request item.

*Later* closes the dialog without posting.

## Answer on GitHub

1. Open the issue, or the pull request for a pull request item.
2. Below the findings, add a comment that starts with your choices:

   ```text
   B1 A, B2 B

   Keep the old flag working for one release.
   ```

   `b1: a; b2=b` works too. Text after the choices reaches the agent as a note.
3. Move the item to Ready.

## Who may answer

A conversation comment after the findings counts as an answer when its author has write access to
the repository, so a designer or a teammate can answer as well. Comments by others start nothing.
The drawer's *COMMENTS* section counts them since the round started, such as *2 comments by
others*, and links the first on GitHub. When several answers choose for the same point, the latest
one counts.

The card then says [Answered, move it to Ready](../reference/card-states.md#answered-move-it-to-ready).
While the item waits in Needs decision, the session gets nothing. Moving it to Ready sends the
findings and every answer, with who gave it, to the session in the next round's task.
