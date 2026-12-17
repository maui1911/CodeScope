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

The first that holds wins: a paused bot with an open ask shows red. Click a bot to open its page;
see [Chat with a bot and follow its cases](chat-with-a-bot.md).

*not finished* after a name marks a bot that doesn't know yet who it is. *+ New bot* under the rows
makes one; it shows for a pairing with `approve`, on a host that can make bots. See
[Make a bot](make-a-bot.md).

A line under the heading says when the bots aren't current:

| Line | Means |
| --- | --- |
| *connecting…* | CodeScope hasn't read the host yet. |
| *unreachable · trying again* | The stream broke and the host doesn't answer. CodeScope tries again by itself, after 2 seconds and then twice as long each time, up to a minute. The bots show as they were last read. |
| *no live updates · trying again* | The host answers, but its stream doesn't connect, for example through a proxy that doesn't pass WebSockets. CodeScope reads the lists each time it tries the stream again, at least once a minute, so the bots and asks still come in. |
| *signed out · pair again* | The host ended this device. See [Pair again after the host signs you out](pair-a-bot-host.md#pair-again-after-the-host-signs-you-out). |
| *its lists can't be read* | The stream works but reading the bots, cases or asks failed. The Control room says why. |

## Open the Control room

Click *Control room* in the sidebar's footer, above *Board*. Its count is the open asks of every
host. `Ctrl+Shift+I` and *Toggle Control room* in the command palette open and close it too, and
a bell entry for an ask opens it. *← Back to workspace* goes back to your tabs.

The Control room takes the place of the tabs, like the board, the Overview and a bot's page;
opening one closes the others. The footer button shows once a host is paired. Without a host, the Control room
offers *Open Settings → Bot hosts*.

While it shows, CodeScope reads a host's lists again once they are a minute old, so ages and
connector times stay current on a quiet host. A host it hasn't read yet says so in both columns
and in the header, instead of an empty list.

## Answer an ask

*NEEDS YOU* lists the open asks of every host: those on an urgent case first, then the oldest. A
card shows the bot that asks, how long ago it asked, the question, its case, a line for each option
that explains itself, and a button for each option. The option the bot advises is the blue one. A
card on an urgent case has a red border.

Click an option; a double click sends one answer. The card says *Answering…* and goes once the
host has the answer; the bot wakes to act on it. When the answer doesn't go through, the card says
why and CodeScope reads the lists again. An ask answered or closed elsewhere then leaves the list,
and a toast keeps the host's reason.

A pairing without `chat` can only read. Its cards say so; pair again with `--scopes read,chat` to
answer.

## Approve a proposal

A bot that wants to change something proposes an action from the host's catalog on one of an
ask's options. The card then shows the proposal under the options:

- a chip with what the action does to the world: *READ*, *CHANGE*, *OUTWARD* (amber) or
  *IRREVERSIBLE* (red), then the proposal's id, the action, the option it rides on, and where it
  runs: *on web-1*, or *from infra @ 0123456789ab* for a playbook, with the commit the host pinned;
- the exact command, `$ docker restart api`, or for a reply by mail (`mail.send`) the message
  itself: *To*, *From*, *Subject*, its whole text, and the Message-ID it goes out with. The host
  asks this for every draft a bot that may send saves, *Send draft 2, the reply on this case?*;
  a newer draft takes the older one's ask away;
- for a FreeScout reply or note (`ticket.reply`, `ticket.note`), the *Ticket* it goes on, `#1017`
  and its subject, whether it is a reply FreeScout mails to the customer, with their address and
  any copies (*cc*, *bcc*), or an internal note the customer never sees, and its whole text;
- for an issue on the board (`board.file`), the *Repo* it goes in, its *Title* and its whole
  text; the host adds the line that says which bot filed it from which case;
- for a change at a service you connected, the whole request: the service, the address, its
  headers, and all that goes along. Your key goes with it and is never shown;
- for the form that [connects a service](make-a-bot.md#connect-a-service), where it goes, what the
  bot can read and change there, and where the key goes; its option asks for that key;
- for the form that [connects a mailbox](make-a-bot.md#connect-a-mailbox), the servers the host signs
  in at and whether the bot may answer mail; its option asks for the password;
- for a playbook, *What its check says it would change*: the first 60 lines of the dry run the
  host ran before anyone could approve it;
- how long it can still be approved.

The option's button says *approves*. Clicking it approves exactly what the card shows: CodeScope
sends the proposal's hash with the answer, so when the proposal changed in the meantime the host
refuses and the card says why. After its hour, the host does not approve it and the bot looks
again.

The button is dimmed, with a line that says why, while the host still checks the proposal, when
its check failed, for a pairing without `approve`, and for a proposal CodeScope can't read whole:
*CodeScope can't read what this does, so it can't approve it.* A newer host can propose something
this CodeScope doesn't know how to show; update CodeScope to approve it.

An *irreversible* proposal asks for your PIN first: the six digits `ctl pair --pin` printed for
this device (see [Pair with a bot host](pair-a-bot-host.md#a-pin-for-irreversible-actions)). Type
them and click *Approve*. A wrong PIN leaves the ask open and the card says how many tries are
left; five wrong in a row, and this device approves nothing irreversible until you pair it again.

A bot can also propose who it is itself, with a tick for each right it asks for; see
[Read what it proposes](make-a-bot.md#read-what-it-proposes).

### Approve a list

A bot can propose the same change of a connected service up to 20 times at once, such as a booking
for each invoice. The card shows them as a table: a row for each, with the values that differ, and
below it *The same in each*. Together that is all that goes out.

Every row is ticked. Click a row to take its tick away, and again to put it back. The option's
button says *approves 9 of 10*, and only what is ticked goes out. The bot hears which rows you left
out, so write to it when something in them was wrong. A list has no *Edit*, and its button is dimmed
when nothing is ticked.

The host makes the changes one after the other. A row the service refuses doesn't stop the rest.
When nobody knows whether one was done, such as after a lost connection, the rest doesn't go out
and the host asks you about that one.

On [a phone](pair-a-phone.md) the rows stand below each other, each with its tick, and your
fingerprint approves the ones that are ticked.

### Edit a proposal

*Edit p_2…* opens the proposal's input, a field per value, such as `host` and `container`. Change
what you want and click *Propose the edit*. The host checks your edit as it checks the bot's, and
puts it on the ask as a new proposal with its own hash; a playbook's is checked again first. The
old one can no longer be approved, and the case's timeline says *You edited p_1; p_2 takes its
place*. When the host refuses the edit, the dialog says why and keeps what you typed. A command
whose input has a value of more than one line has no *Edit*.

A reply by mail (`mail.send`), a FreeScout reply or note, or an issue for the board opens its
whole text instead (an issue keeps its repo and title), in a box that keeps its line breaks:
`Enter` starts a new line, and `Ctrl+Enter` or *Propose the edit* proposes it. For a mail, the
host keeps your text as the case's next draft, to the same address and in the same thread, and
puts it in the mailbox's *Drafts* in place of the bot's; the new proposal sends your words, and
its Message-ID is the new version's. An empty text is refused: *Cancel* keeps the bot's. Should
the bot draft again after your edit, its draft replaces yours, and approving your proposal then
sends nothing: the case says the draft was replaced.

## Open cases

*OPEN CASES* lists the cases that are open or need you: those that need you first, then urgent
ones, then by their last change. Each shows its title, the bot's summary, its id, the bot that holds
it, and how long ago it changed. *NEEDS YOU* marks a case with an open ask; *URGENT* an urgent case
that doesn't need you. The host's own case shows only while it needs you.

Text from the host is cut to fit: a question at 600 characters, a title at 200, a summary at 400.

## The host and its connectors

The right column has a block per host: whether its stream is *live*, *connecting…*, or why it is
down; the host's version and what this pairing may do; then each connector with a dot (green when
the host knows of no problem), its type, when it last reconciled, its problems, and how long ago its
last event arrived. A host that offers no connectors has no connector list.

*The phone page is public.* shows in amber when the internet reaches the page the host serves to
phones; see [Pair a phone with a bot host](pair-a-phone.md#open-it-without-tailscale-on-the-phone).

## The plan

Bots run on the same Claude plan as your own sessions, and the host holds back what may not start
now: background work below 60 % of the 5-hour window and 70 % of the week, normal work below 85 %
and 90 %, urgent work always. Under the connectors, *PLAN* shows what the host knows:

| Line | What it means |
|---|---|
| *5-hour 42 %, resets in 2 h · week 63 %, resets in 3 d* | The last reading, at most 15 minutes old. Orange from 85 % on. |
| *No plan reading (…): background work waits.* | The host can't read the plan, and says why if it knows. Normal and urgent work still run. A host on a token from `claude setup-token` never has a reading: set `"background_without_reading": true` in `host.json` to let background work run anyway. |
| *No reading of the week: …* | The reading lacks one window; background work treats that window as unread, the same way. |
| *No plan reading: background work runs on its bots' budgets.* | `host.json` lets background work run without a reading. Each bot's `wakes_per_hour` still applies. |
| *No plan reading: background work waits 2 h, a wake heard the plan is near a limit.* | A wake heard from the plan that a window is nearly used up. Background work waits until that window resets. |
| *Plan limit: wakes on the subscription wait until it resets in 2 h.* | A wake hit the plan's limit. Every wake on the subscription waits, urgent ones too. |
| *Signed out: no bot on the subscription runs until the host has a new token.* | Claude Code found no valid sign-in. The host asks on its own case: run `claude setup-token` and put the token in the host's secret `claude-oauth-token`. It starts again by itself once the new token is in, or when you answer *It's in*. |
| *Bots' share of this 5-hour window: sentinel 5 %* | An estimate: what the window rose by during each bot's wakes, which also counts what you did in the same minutes. |
| *2 wakes wait on the plan.* | Queued wakes the plan holds back. |

When the plan stops an urgent case, the host asks you on that case: *Sentinel cannot run until
14:20 UTC (plan limit)*, with *Run it on claude-api now* when the bot's `fallback` is a backend on
an API key, *Wait*, and *I'll look myself*, which drops the wake. The ask goes away by itself when
the wake can run again. A host that offers no usage has no *PLAN*.

## The schedules

A watch with a schedule wakes its bot at set times, such as Herald's briefing at 07:00 on weekdays.
Under *PLAN*, *SCHEDULES* has one line per scheduled watch:

| Line | What it means |
|---|---|
| *Herald · weekday-briefing: next in 18 h* | When it comes due next. |
| *… · last 6 h ago: woke the bot* | Its last time opened or joined a case and woke the bot. |
| *… · last 6 h ago: its precheck found nothing wrong* | Its precheck looked first and found what the watch does not wake for, so the bot slept and cost nothing. |
| *… · missed 6 h ago: the host was down past its grace* | The host was down when it came due and came back too late to run it (12 hours by default, or the watch's `grace`). Orange. |
| *Herald · week-ahead: paused* | The watch says `"paused": true` in the bots repo. The example bots' schedules start so; take it out by commit to start them. |

A schedule missed while the host was down runs once when it is back, if it is still within its
grace, and only its latest time. A host that offers no schedules has no *SCHEDULES*.

## The board

A bot hands code work to your board: Concierge finds a bug in a customer's mail, and files it with
`board.file`. The host opens the issue with an account of its own on GitHub or Gitea, never yours,
in one of the repositories its `connectors.json` allows, and only when that repository is private:
a customer's words never go into a public issue. The issue ends with *Filed by the bot concierge
from case c_41*. The host puts it on the board in *Todo* (or *To do*, *Backlog*).

*Todo* starts nothing. Moving the issue into *Research* or *Ready* is yours, on the board, as for
any issue, and only your own move starts CodeScope's work on it. The case shows *Filed
github/acme/portal#11 for the board*, and the run's card has the issue's link. When the host
cannot put it on the board, the card says why; the issue is there, and you can add it yourself.

What happens to the issue comes back to the case that filed it, read every five minutes until
the issue is closed: each comment, a pull request that names it and its merge, and the close. Your
own comments count as yours when the bots repo's `owner.json` names your account, such as
`"git": ["github:ann"]`; anyone else's count as outside text. So does a comment of yours that
someone else edited, and on Gitea, which doesn't say who edited, one you corrected yourself before
the host read it: write a new comment there instead. A bot that should hear the others has
a watch on the board, so it can tell the customer when the fix is in. Concierge's wakes it when the
issue closes; comments and pull requests only land on the case (`"wake": false`), for its next wake
to read, and cost nothing until then.

When a second customer reports the same bug, Concierge finds the issue on the board, files nothing,
and has that case follow the issue: the case shows *Follows github/acme/portal#11, which is on the
board already*. It then hears of the issue as the first case does, so both customers get word of
the fix. An issue you wrote yourself can be followed too, when it was open when the bot found it.

The host files at most once per run: when it stopped while filing, it finds the issue it filed
before it files one, and leaves it where it is on the board. When it cannot tell whether an issue
went in, it asks you, and names the comment the issue's text ends with.

## The bell

An ask that appears rings the bell with *`<bot>` asks you* and the question. The asks a host
already holds when CodeScope starts following it, at start or when you pair, don't ring; one opened
since does, also when the host was out of reach at first. More than three new asks at once ring
one entry, *`<n>` asks on `<host>`*.

While CodeScope isn't the active window, the asks also raise an OS notification: one for each read
of the lists, and at most one every 10 seconds per host. See
[Bells and toasts](../reference/notifications.md#a-bot-asks-you).
