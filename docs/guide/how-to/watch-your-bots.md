# Watch your bots and answer their asks

Once CodeScope is [paired with a bot host](pair-a-bot-host.md), the sidebar lists the host's bots,
and the *Control room* shows what they ask you, their open cases, and how the host and its
connectors stand. CodeScope follows each host's change stream, so both stay current without a
refresh. The words *bot*, *case* and *ask* are those of
[the bots design](../../bots/README.md#2-language).

## The Bots section in the sidebar

Under the projects, each paired host gets a section headed *BOTS · OPS*, with the host's name in
place of *OPS*. Each bot has a row with its initials, its name and a dot:

| Dot | Means |
| --- | --- |
| Red, pulsing, with a count | The bot asks you something: the count is its open asks. |
| Grey, with *paused* | Its wakes are paused. |
| Blue | A wake of it runs now. |
| Green | Nothing runs. |

The first that holds wins: a paused bot with an open ask shows red. Click a bot to open the
Control room.

A line under the heading says when the bots aren't current:

| Line | Means |
| --- | --- |
| *connecting…* | CodeScope hasn't read the host yet. |
| *unreachable · trying again* | The stream broke. CodeScope tries again by itself, after 2 seconds and then twice as long each time, up to a minute. The bots show as they were last read. |
| *signed out · pair again* | The host ended this device. See [Pair again after the host signs you out](pair-a-bot-host.md#pair-again-after-the-host-signs-you-out). |
| *its lists can't be read* | The stream works but reading the bots, cases or asks failed. The Control room says why. |

## Open the Control room

Click *Control room* in the sidebar's footer, above *Board*. Its count is the open asks of every
host. `Ctrl+Shift+I` and *Toggle Control room* in the command palette open and close it too, and
a bell entry for an ask opens it. *← Back to workspace* goes back to your tabs.

The Control room takes the place of the tabs, like the board and the Overview; opening one closes
the others. The footer button shows once a host is paired. Without a host, the Control room
offers *Open Settings → Bot hosts*.

## Answer an ask

*NEEDS YOU* lists the open asks of every host: those on an urgent case first, then the oldest. A
card shows the bot that asks, how long ago it asked, the question, its case, a line for each option
that explains itself, and a button for each option. The option the bot advises is the blue one. A
card on an urgent case has a red border.

Click an option once. The card says *Answering…* and goes once the host has the answer; the bot
wakes to act on it. When the host refuses, the card keeps the host's reason, such as an ask
answered elsewhere, and CodeScope reads the lists again.

Two kinds of ask have no buttons that work:

- A pairing without `chat` can only read. Its cards say so; pair again with
  `--scopes read,chat` to answer.
- An ask without options takes a written answer, which CodeScope can't give yet.

## Open cases

*OPEN CASES* lists the cases that are open or need you: those that need you first, then urgent
ones, then by their last change. Each shows its title, the bot's summary, its id, the bot that holds
it, and how long ago it changed. *NEEDS YOU* marks a case with an open ask; *URGENT* an urgent case
that doesn't need you. The host's own case shows only while it needs you.

## The host and its connectors

The right column has a block per host: whether its stream is *live*, *connecting…*, or why it is
down; the host's version and what this pairing may do; then each connector with a dot (green when
the host knows of no problem), its type, when it last reconciled, its problems, and how long ago its
last event arrived.

## The bell

An ask that appears rings the bell with *`<bot>` asks you* and the question, and raises an OS
notification while CodeScope isn't the active window. The asks a host already holds when
CodeScope starts or pairs don't ring. See
[Bells and toasts](../reference/notifications.md#a-bot-asks-you).
