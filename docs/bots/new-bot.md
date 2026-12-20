# Bots — a new bot

You make a bot by talking to it. It starts empty, asks what it is for,
and writes down who it is. You read that, tick what it may reach, and it
starts. Changing it later goes the same way.

All parts in [§10](#10-the-parts) are built: the host makes and removes a
bot, the bot interviews you, has the services it needs connected and
proposes itself, Chief sends you to the right bot or proposes a new one,
and CodeScope and the phone do all of that with you
([Make a bot](../guide/how-to/make-a-bot.md)). Why a conversation and not a form or a template is in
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
  and actions there are. When something is missing, it offers to make the
  connection in the same chat ([§8](#8-a-connection-made-in-the-conversation)).
  What can not be connected it lists under *not possible yet*.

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

- **Every right has a tick of its own, and none is ticked beforehand.**
  Without any, the bot starts and can only talk.
- A right is: a read command, a server, a web address, an action, another
  bot it may ask things, and an event that wakes it. A watch on a mailbox hands the bot every mail in
  it, so that is a right too.
- *Not yet* keeps the chat open. Say what should be different, and the
  bot makes a new proposal.
- What you approve is what the host commits, byte for byte, less the
  rights you did not tick. A watch whose event you did not tick is left
  out, or stays as it was. When one of the bot's files changed in git in
  the meantime, or the list a right comes from, the host refuses the
  approval and has the bot look again.
- The bot hears which rights it got and which it did not.

## 4. Changing it later

Say it in a chat: *"keep it shorter"*, *"look at the backups too"*. The
bot proposes the change in the same kind of ask, with the lines that
change, and ticks only for rights it does not have yet. Giving up a
right takes no tick. What only you can set on a watch, such as a pause,
a precheck or a priority, stays when the bot changes it; one that is
woken by something else from then on drops from *urgent* to *normal*.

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
  budgets, its priority above *normal*, schedules that together can
  wake it more than 24 times on one day, a precheck, and anything of
  another bot.
- **Nobody outside writes a soul.** The tool works only in a chat you
  started, on which no outside text has come. Once the bot ran any read
  command there, such as one that shows a log, or read a mail, the host
  refuses the proposal and the bot asks you to start a new chat about
  it. An instruction hidden in a mail can then not become part of who
  the bot is.
- A soul or a skill holds no host heading and no secret-shaped string,
  the checks a reply has, and is limited in size: 200 lines for a soul,
  ten skills of 200 lines, and ten watches.
- A change of its times is refused while its soul or its purpose still
  names the old one, until it gives that along.
- Approving takes what approving an action takes: a device with the
  `approve` scope, and on the phone your fingerprint.

## 6. Chief

Chief is the bot that takes a message that names no other, the
`default_bot` of `owner.json`. It is made like any other bot: *New bot* has
a tick for it as long as the host has no `default_bot`, and on a host
without bots that tick is on. The commit that makes the bot puts it in
`owner.json`, and the bot's interview is shorter, as what it is for is
settled. While a bot is the `default_bot`, the host doesn't remove it.

Bots don't need Chief to work together: each asks another one directly,
with `ask_bot`, when you gave it that right
([README §5.8](README.md#58-handing-off)).

Chief has three tools that other bots lack. The host gives them to the
`default_bot`, whatever its name is, and refuses them to the others:

| Tool | What it does |
|---|---|
| `bots` | lists your bots: what each is for, when it wakes, what it may reach, whether it is busy |
| `hand_over` | moves this chat to another bot, with a note ([README §5.8](README.md#58-handing-off)) |
| `propose_bot` | asks you to make a bot: its name, one line on what it is for, and what you said about it |

Chief can do nothing in another bot's name. It cannot change a bot,
approve for you, or read another bot's cases: `bots` shows how a bot is
set up and whether it works, and no title of a case.

**Moving a chat.** The case itself goes to the other bot, with its
timeline. That bot starts a session of its own, with your last ten
messages of the chat, the note, and what you wrote while it moved. It also
has the chat's title and summary and its scratch folder `/work`. What Chief
said to you before is not in that session; as the case is its own now, it
can look that up with `history` from another one. The host moves only a chat you started, to a bot that
has finished its interview, and not while something would still come back
to Chief: an open ask, a run, a service being connected, or a question to
another bot. A chat you have open in a terminal stays too, until you leave. A chat that outside text came on stays tainted when it moves.
A clean one stays clean, so the other bot can propose a change of itself
there.

**Proposing a bot.** The ask shows the name, the line and the words the new
bot will begin with, and *Make it* makes exactly that: a bot with nothing
it may reach, as when you make one yourself. It then speaks first, in a
chat of its own. Chief can propose one only in a chat that you started and
where nothing came from outside, as `propose_self`
([§5](#5-what-a-bot-cannot-give-itself)).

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
- A host whose clone has no remote makes the commit there.
- The commit names the bot as its author, and the device that approved
  it in `Accepted-By:`. A changed `bot.json` is an event on the host
  case, as any change of policy is.
- **Removing a bot** is a commit that takes its folder away. Its cases
  close and stay readable. A new bot does not take the ID of one that has
  cases, as it would get them as its own past: a second Herald is
  `herald-2`, and still called Herald.
- A bot whose interview you left stays in the list as *not finished*,
  until you go on with its chat or remove it. It costs nothing: only you
  can wake it.

| Method and path | Scope | What |
|---|---|---|
| `POST /v1/bots`, `DELETE /v1/bots/{bot}` | approve | make a bot and open its first chat, or remove one ([host-api.md §3](host-api.md#3-requests)) |
| `POST /v1/asks/{ask}/answer` | approve | `rights`: those you ticked, for an ask that proposes a bot or a change to one ([host-api.md §5](host-api.md#5-shapes)) |

## 8. A connection, made in the conversation

You say *"get the invoices out of my mail and put them in my
bookkeeping"*. The bot asks which package you use, works out how to talk
to it, and asks you for the key. Nobody writes a connector for that
package first, and you edit no file.

That works because a connection is **data and not code**: an address, a
way to sign in, and a list of the requests that may be made. The host has
one program that carries out such a list, for any service with an HTTP
API.

```
CONNECT  Example Books

ADDRESS     https://api.books.example/v1
IT READS    books.suppliers        GET /suppliers?search={name}
IT CHANGES  books.draft-booking    POST /bookings { … }     asks you first, each time
KEY         Authorization: Bearer <key>      made under Settings > API

[ Connect ]   [ Not yet ]
```

*Connect* asks for the key.

### 8.1 How the bot gets there

1. The bot tells the host which service it needs and what it wants to do
   there, with the tool `connect`. It can do so only in a chat you
   started that holds nothing from outside, for one service at a time. The
   address of a service you run yourself counts only as you wrote it in
   that chat.
2. The host starts **a separate wake to work it out**, on a case of its
   own. That wake has nothing of the bot's: no soul, memory, files or
   reads. It searches the web, reads public pages through the host, and
   hands in the connection as fields. The chat goes on meanwhile.
3. The host checks the fields and shows them to you as above. *Connect*
   asks for the key. No bot, case or log sees it, and no request gives it
   back.
4. The host tries the reads with the key: those that need no input, and
   those the wake gave an input for. Only when they work does it commit
   the connection, with all of its requests for this bot. The key waits
   in the secret store under a name nothing reads, and gets its own once
   the host serves the connection. Without one it goes after a day.
5. When a read does not work, the separate wake hears what came back and
   mends the connection, and you get the form again. The host holds your
   key in memory meanwhile, for that address only, so you can leave the
   field empty. A key that the service refuses leaves the form open; the
   same key twice counts as a connection that is wrong.

The chat hears that it works and the names of the requests, that it is
being mended, or why it can not be done, in the host's words.

When your key does not work, or the service can not be reached, the form
says why with the service's own words. The chat gets a line on it too, for
each time you try: that the key is not taken, the connection is refused,
the name leads nowhere, the certificate is not trusted. The bot reads those
lines at its next wake, so you can ask it what went wrong. They are fixed
sentences of the host's, as an answer or a certificate is text from outside,
and they wake no bot.

The wake is separate because documentation is text from outside. In the
chat it would end the bot's right to propose its soul (§5). Of what the
wake found, the bots get the names of the requests and their inputs, in
letters, digits, `-` and `_`, then and later; the descriptions are for
you. `"worked_out": true` in `connectors.json` says so.

### 8.2 What a connection holds

- **One address**, `https`, and the key goes there only. Another address
  is another connection, with its key typed again.
- **The requests**: for each a method, a path, typed inputs, and whether
  it reads or changes. What is not on the list can not be done. Without
  a request that pays, no bot can pay.
- **Every change asks first** at the start. You can let one go without
  asking later, such as making a draft, with its `policy` in
  `connectors.json`. A request that can not be undone always asks.
- **Many at once**: a bot can put the same change for up to 20 invoices
  in one list, and you untick what should not go out.
- **What makes a change the same one**, such as supplier and invoice
  number: the host refuses to do it twice.
- **Files**: an attachment of a mail can go into a request. The host
  moves it; the bot names it.

It ends up in the bots repo as any other connector and its actions, so
you can read it and take it back in git
([connectors.md §14](connectors.md#14-a-service-with-an-http-api)). Another bot can use it once you
tick it there.

### 8.3 What can be connected

| Kind | Needs |
|---|---|
| a mailbox | its address and password; the host knows most providers' servers |
| a service with an HTTP API | a key; signing in with your account at the service comes later (§10) |
| a service that calls you (webhook) | the host gives an address and a token to fill in there |
| a server | one command to run there, which the bot gives you |
| a service that takes mail, such as a package's mail-in address | a mailbox, and that address as the only one it may send to |

Where there is none of these, the bot says so, and what does work.

### 8.4 A mailbox

A mailbox needs no wake to work it out: every provider speaks IMAP and
SMTP, and only the servers differ.

```
MAILBOX  ann@books.example

SERVERS     in   imap.books.example:993 with TLS
            out  smtp.books.example:587 with STARTTLS
            as   ann@books.example
            books.example itself names these servers.
MAY DO      Penny drafts answers to the mail it gets, and sends one only after you approved it.
PASSWORD    Only the host gets it, for these servers; the bot never sees it.

[ Connect ]   [ Not yet ]
```

1. You write the address in the chat, and the bot calls
   `connect_mailbox` with it, under the rule of §8.1: a chat you started
   that holds nothing from outside. It says whether it needs to answer
   mail.
2. The host finds the servers: providers it knows, the settings the
   domain itself publishes, Thunderbird's public list, the same for the
   server that takes the domain's mail, and last the usual names under
   the domain that answer with a right certificate. It tells those the
   domain, never the whole address.
3. Where it finds none, you write them in the chat. The bot can't give a
   server, an address or a user name that you did not write there.
4. *Connect* asks for the password. The host signs in at the server for
   incoming mail, and at the one for outgoing mail when the bot is to
   answer. It reads and sends nothing. Only when that works does it keep
   the password, as §8.1 says for a key, and commit the mailbox. Else the
   form stays open and says what the server said, and the chat gets a line
   on it in the host's words, as in §8.1.

The mailbox is then there, and the bot gets no mail of it: for that it
asks, with a tick of its own for each (§3). A watch wakes it with mail
that comes in from then on. The read `<mailbox>.mail` lets it look
through all mail that is there. With *drafts answers* it has `mail.draft` and
`mail.send` too ([connectors.md §7](connectors.md#7-mail)). A mailbox
connected without that has no server to send on, whatever the bot may do
with another one; adding `smtp` in `connectors.json` gives it one.

- **A provider with an app password**, such as Google or Apple, refuses
  your own one. The form says where to make it.
- **Microsoft 365 and Outlook** take only a sign-in with an account,
  which the host can't do yet (§10). The bot says so.
- **No mail there counts as yours** until you put your receiving server's
  `authserv_id` in `connectors.json`
  ([security.md §3](security.md#3-who-can-ask)). The host can't tell which
  server's word counts, and a wrong guess would let a forged mail pass for
  yours.

## 9. Examples

*New bot* shows a few sentences to begin with, and no finished bots:

- *Watch something, and tell me when it is wrong.*
- *Take in what arrives, and sort it out.*
- *Tell me regularly how things are.*
- *Do a chore I keep putting off.*

A sentence only opens the conversation. Sentinel, Concierge and Herald
in `bots/example-repo` stay what they are: files to read, and to test the
host with.

## 10. The parts

| Part | What | Done when |
|---|---|---|
| 1, built | Host: make and remove a bot, the interview, commits pushed before they count | a bot made through the API asks its first question |
| 2, built | Host: the proposal, its checks, the ticks, the commit | each rule of §5 has a test that tries to get around it |
| 3, built | CodeScope: *New bot*, the ask of §3, *not finished*, *Remove* | live-tested in a dev slot, with a real model |
| 4, built | Host: connections as data, reads and changes, with a key | a made-up service is connected by hand-written fields |
| 5, built | Host and CodeScope: working a connection out, the form, a mailbox the same way | a real model connects a service it was never told about |
| 6, built | Looking through a mailbox, attachments, approving a list at once | the chore of §8 works from mail to draft booking |
| 7, built | The phone: approving a list, making and removing a bot and ticking its rights, connecting a service or a mailbox | walked through in a browser |
| 8a, built | Bots ask each other: `ask_bot`, `answer_bot`, and the right to | a customer's question goes by a second bot and comes back as a draft |
| 8a+, built | A bot looks in source code: `code`, and the right to | that second bot finds the bug in the code |
| 8b, built | Chief: `bots`, `hand_over`, `propose_bot` | a wish told to Chief ends in a working bot |

**Later: signing in with an account.** Microsoft 365 and Outlook take no
password for IMAP, and some services only take OAuth. For Microsoft the
way is the device code flow with `XOAUTH2`: the owner types a code on
Microsoft's page, and the host keeps the refresh token. It needs an app
registered at Microsoft, by the CodeScope project or by each owner, and a
company can block the flow. Google's mail works with an app password.

The trial of the whole is one conversation: *"do my bookkeeping"*, said
to an empty bot, with nothing in the host that knows what bookkeeping is.
