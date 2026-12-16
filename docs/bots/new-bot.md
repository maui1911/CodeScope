# Bots — a new bot

You make a bot by talking to it. It starts empty, asks what it is for,
and writes down who it is. You read that, tick what it may reach, and it
starts. Changing it later goes the same way.

Nothing here is built yet; [§9](#9-the-parts) gives the order. Why a
conversation and not a form or a template is in
[ADR-0044](../DECISIONS.md#adr-0044--a-bot-is-made-in-a-conversation-and-proposes-its-own-soul).

## 1. How it goes

**You make one yourself.** *New bot* in CodeScope or on the phone asks
for a name, and takes a line about what you want if you have one. A chat
opens, and the bot speaks first:

> Hi, I'm Herald. I know nothing yet and can reach nothing. What would
> you like me to do for you?

**Or Chief starts it.** You tell Chief *"I want something that keeps an
eye on my backups"*. Chief looks at the bots you have. If one of them
does that, or nearly, it says so and hands you over. If none does, it
proposes a new one, with a name and one line on what it is for. You
approve, and the new bot opens its own chat, knowing what you told
Chief.

Either way the new bot does the interview, so you get to know it while
it gets to know you.

## 2. The interview

The bot wants to know five things:

| It asks | It becomes |
|---|---|
| What am I for? | the purpose, and the first lines of the soul |
| When should I do something? | watches: a schedule, or an event such as a mail |
| What do I need to see? | the reach it will ask for |
| What must I never do? | the soul's `## Never` section |
| How do I talk to you, and how often? | the soul's tone, and when it stays quiet |

- It asks one thing at a time and offers an answer with each question,
  so *yes* is often enough.
- It skips what you already told it or Chief, and stops when it knows
  enough. *"Just fill it in"* makes it propose at once.
- It knows what your host has: which connectors, read commands, servers
  and actions there are. It does not promise what is not there. When you
  want the backups watched and the host cannot see them, it says so, and
  the proposal lists it under *not possible yet*.

The host gives a bot these instructions as long as it has no `SOUL.md`
and only in a chat with you. There is no other mark of a new bot, and
none to forget.

## 3. What you approve

The bot proposes itself in one ask:

```
Herald — tells you every morning what happened overnight

WHO I AM          the whole soul, to read
WHEN I WAKE       weekdays at 07:00 — about 22 times a month
WHAT I CAN DO     skill: write-the-briefing

I WOULD LIKE TO REACH                                  (you tick)
  [ ] read: backup-age        on backup-1
  [ ] read: certificate-days  on *.example.com

NOT POSSIBLE YET  the updates of your NAS: the host has no way to see them

[ Start ]   [ Not yet ]
```

Where the host can connect what is missing, there is a button for it
([§8.1](#81-connecting-what-it-needs)).

- **Every right has a tick of its own, and none is ticked beforehand.**
  Without any, the bot starts and can only talk.
- A right is: a read command, a server, a web address, an action, and an
  event that wakes it. A watch on a mailbox hands the bot every mail in
  it, so that is a right too.
- *Not yet* keeps the chat open. Say what should be different, and the
  bot makes a new proposal.
- What you approve is what the host commits, byte for byte, less the
  rights you did not tick. When one of those files changed in git in the
  meantime, the host refuses the approval and has the bot look again.

## 4. Changing it later

Say it in a chat: *"keep it shorter"*, *"look at the backups too"*. The
bot proposes the change in the same kind of ask, with the lines that
change, and ticks only for rights it does not have yet. Giving up a
right takes no tick.

What it is and how it works goes in the soul. A fact it learned stays in
memory ([README §5.7](README.md#57-memory)), as now.

Editing the files in git stays possible, and is the only way to what a
bot may not propose (§5).

## 5. What a bot cannot give itself

The bot writes its character; what it may do comes from you. The host
enforces that, whatever the bot writes:

- **It proposes fields, not files.** It gives its soul, its skills, its
  schedule and the names of the rights it wants. The host writes
  `bot.json` and `watches.json` from them, loads the whole repository
  with the change in it, and tells the bot why when that fails.
- **It can only ask for what the host has.** A read command, a connector
  or an action it names must be in `reads.json`, `connectors.json` or
  `actions.json`. An action keeps the policy it has there: one that asks
  first still asks first.
- **Some things it cannot propose:** its backend, its sandbox, its
  budgets, its priority above *normal*, a schedule of more than once an
  hour, a precheck that runs a program, and anything of another bot.
- **Nobody outside writes a soul.** The tool works only in a chat you
  started, on which no outside text has come. Once the bot read a mail,
  a log or a web page there, the host refuses the proposal and the bot
  asks you to start a new chat about it. An instruction hidden in a mail
  can then not become part of who the bot is.
- A soul or a skill holds no host heading and no secret-shaped string,
  the checks memory has, and is limited in size: 200 lines for a soul,
  ten skills of 200 lines.
- Approving takes what approving an action takes: a device with the
  `approve` scope, and on the phone your fingerprint.

## 6. Chief

Chief is the bot that takes a message that names no other, the
`default_bot` of `owner.json`. It is made like any other bot. When a
host has no bots yet, *New bot* offers to start with it.

It has three tools that other bots lack:

| Tool | What it does |
|---|---|
| `bots` | lists your bots: what each is for, when it wakes, what it may reach, whether it is busy |
| `hand_over` | moves this chat to another bot, with a note ([README §5.8](README.md#58-handing-off)) |
| `propose_bot` | asks you to make a bot: its name, one line on what it is for, and what you said about it |

Chief can do nothing in another bot's name. It cannot change a bot,
approve for you, or read another bot's cases. A chat that outside text
came on stays tainted when it moves, and `propose_bot` refuses there.

## 7. On the host

- **A new bot is a commit**: a `bot.json` with its name and nothing it
  may reach, and no soul. From then on it is a bot like any other, and
  its interview is a chat like any other.
- **The host makes these commits on the remote's newest one and pushes
  before it counts them.** When the push fails, nothing changed and the
  ask stays open. Such a commit never waits in the clone, so what the
  host does on a conflict ([README §4.4](README.md#44-the-bots-repo-on-the-host))
  stays as it is. The token or key it has must be able to push, as for
  memory.
- The commit names the bot as its author, and the device that approved
  it in `Accepted-By:`. A changed `bot.json` is an event on the host
  case, as any change of policy is.
- **Removing a bot** is a commit that takes its folder away. Its cases
  close and stay readable. A new bot cannot take the ID of one that has
  cases, as it would get them as its own past.
- A bot whose interview you left stays in the list as *not finished*,
  with *Continue* and *Remove*. It costs nothing: only you can wake it.

| Method and path | Scope | What |
|---|---|---|
| `POST /v1/bots` | approve | `{name, note, client_id}`: make a bot and open its first chat; 201 with `{bot, case}` |
| `DELETE /v1/bots/{bot}` | approve | remove a bot; 409 while a wake of it runs, and for the `default_bot` |
| `POST /v1/asks/{ask}/answer` | approve | gains `rights`: those you ticked, for an ask that proposes a bot or a change to one |

## 8. Ready-made bots

A bot for a common job should not start from nothing. *New bot* offers
a few beside the empty one: a bookkeeper, a front desk, a watch on your
servers, a morning briefing. A ready-made bot brings:

- a soul and skills that know the job;
- a list of **what it needs connected**;
- the questions only you can answer, which are all its interview asks.

They come with the host, and grow from `bots/example-repo`, where
Sentinel, Concierge and Herald are now. The copy in your bots repo is
yours; an update of the host does not change it.

### 8.1 Connecting what it needs

Today a service is connected by editing `connectors.json` and placing a
secret on the server. For a ready-made bot that is too much to ask. So
the ask of §3 gets a button at each thing that is missing:

```
I NEED
  [x] a mailbox            administration@…   connected
  [ ] your bookkeeping     [ Connect ]
```

- *Connect* opens a form with the few fields the service needs. The host
  tries it, and says what it found before anything is saved.
- A password or key goes from that form to the host's secret store. No
  bot, case or log sees it, and no request gives it back.
- Changing the address of a service asks for its secret again, so a key
  can not be sent on to another server.
- The host commits `connectors.json` and the service's actions, as it
  does a new bot. Connecting gives no bot anything: that is still a tick.

### 8.2 The bookkeeper

It takes the invoices out of your mail and gets them into your
bookkeeping.

1. A mail with an invoice comes in. The host puts its attachments in the
   wake's folder, and the bot reads the supplier, number, date, amounts,
   VAT and due date from the PDF.
2. It looks in your bookkeeping for the supplier, how you booked them
   before, and whether this invoice is in already.
3. It makes the booking as a **draft**, with the PDF attached. A package
   that takes no drafts over its API, or has none, gets the PDF at its
   mail-in address, if it has one.
4. Once a day you get one list: what it booked and on which account,
   and what it is not sure of. You approve the list, or the lines you
   tick, and the host makes those final.

What it remembers is how you book: *hosting goes on 4500*.

An invoice is a text from a stranger, and some are fraud. So:

- It **never pays**, and has no action that could.
- A draft is the most it makes without you. Final is always yours.
- A bank account that differs from the one known for that supplier, a
  supplier not seen before, and amounts that do not add up are put on top
  of the list, as a question. The host compares the bank account, not the
  bot.
- One invoice is booked once: the host refuses a second with the same
  supplier and number.

For this the host lacks four things: attachments of a mail in a wake; a
connector for a bookkeeping package, one to begin with; an approval of
several proposals at once; and §8.1. An invoice that is only a link to a
supplier's portal comes later: the bot tells you it is there.

## 9. The parts

| Part | What | Done when |
|---|---|---|
| 1 | Host: make and remove a bot, the interview, commits pushed before they count | a bot made through the API asks its first question |
| 2 | Host: the proposal, its checks, the ticks, the commit | each rule of §5 has a test that tries to get around it |
| 3 | CodeScope: *New bot*, the ask of §3, *not finished*, *Remove* | live-tested in a dev slot, and a real model makes Herald |
| 4 | Connecting a service from CodeScope (§8.1), and ready-made bots | a mailbox is connected without a shell on the server |
| 5 | The bookkeeper: attachments, the first package, the daily list | invoices of a test administration are booked as drafts |
| 6 | The phone: *New bot*, and the asks of parts 2 to 5 | walked through in a browser |
| 7 | Chief: `bots`, `hand_over`, `propose_bot` | a wish told to Chief ends in a working bot |

Whether the questions of the interview are the right ones shows only
with a real model in part 3, so the later parts wait for what that
teaches.
