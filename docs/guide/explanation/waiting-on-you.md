# How CodeScope tells an agent waits on you

An agent that asks a question, or a permission, stops until you answer in its tab. CodeScope wants
to tell you, but no agent CLI says so directly. It reads two signals instead, and each has a blind
spot.

## The transcript

The agent CLIs CodeScope knows, such as Claude Code and Codex, write a transcript of each session.
CodeScope follows it and derives a state per tab: working, a tool call pending, or idle at the end
of a turn. That drives the dot on each tab and the end of a round: a round ends when its session is
idle with its result in place. A CLI whose transcript CodeScope can't read counts as working until
its tab is closed.

The blind spot: Claude Code writes a question or a permission prompt to its transcript only once it
is answered. While it waits, the transcript ends with the request to the model, so the session reads
as busy. A long build or a long think looks the same.

## The terminal title

Claude Code sets its terminal's title, and leads it with a glyph: `◐` or `◑` while it works, a
running tool included, and `✳` once it stops, at the end of a turn, at a question or at a
permission prompt. For a Claude Code tab, CodeScope lets the title decide
([ADR-0028](../../DECISIONS.md#adr-0028--claude-codes-terminal-title-tells-when-it-waits-on-the-user)):

- When the transcript says the turn goes on, but the title has said `✳` for 2 seconds, the session
  waits on you. The tab bell *Needs attention* rings, and while CodeScope isn't the active window an
  OS notification does too.
- While the title spins, it works, and nothing rings.

The title only counts once it has spun in that session. Inside tmux, screen or zellij, Claude Code
shows `✳` while it works too. The glyphs are not a documented interface: if Claude Code changes
them, or `CLAUDE_CODE_DISABLE_TERMINAL_TITLE` is set, CodeScope falls back to the transcript alone.
Other agents keep the transcript's state.

## What the board reads

The board reads a dispatched session mid-turn in this order
([ADR-0027](../../DECISIONS.md#adr-0027--a-board-on-the-host-drives-dispatch)):

1. **The terminal title**, for Claude Code, from the same watch as the tab bell, so the two can't
   disagree. While the title spins, the session works, a subagent or a long tool call included, and
   nothing rings however long its transcript stays quiet. Once the title has said `✳` for 2
   seconds, the card says [Waiting for your answer](../reference/card-states.md#waiting-for-your-answer)
   and the bell rings *#N is waiting for you*.
2. **Its subagents' transcripts**, for a Claude Code session whose title says nothing: a write to
   one of them is something new, as a write to its own transcript is. That covers a terminal without
   the title, and a subagent that works on in the background after the main turn ended.
3. **Three minutes with nothing new**, for every other session: the card says
   [may be waiting for you](../reference/card-states.md#may-be-waiting-for-you).

Either way the card turns amber, and the bell rings once per wait when *A session may be waiting
for you* is on.

Three minutes is a trade-off. Shorter, and every long test run rings. Longer, and a question waits
unseen. The line says *may* because a build that runs for four minutes looks exactly like a
question.

## Stops the board knows for sure

Some waits need no guessing, because the round ended without its result:

- research idle without findings;
- implementation idle without a pull request;
- a review round, a repair or a forwarded comment idle without a push or a reply.

Each of those needs you at once, and rings once. See
[A dispatch needs you](../reference/notifications.md#a-dispatch-needs-you).
