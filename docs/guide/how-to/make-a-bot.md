# Make a bot, change it and remove it

You make a bot by talking to it. It starts empty, asks what it is for, and proposes who it will be.
You read that, tick what it may reach, and it starts. The words *bot*, *case* and *ask* are those of
[the bots design](../../bots/README.md#2-language); how the host does this is in
[a new bot](../../bots/new-bot.md).

This needs a [paired host](pair-a-bot-host.md) that can make bots, and a pairing with `approve`.
Without either, *New bot* and *Remove…* don't show. A [paired phone](pair-a-phone.md) does the same,
as [the end of this page](#on-your-phone) says.

## Make one

1. Click *+ New bot* under the host's bots in the sidebar.
2. Give it a name, of at most 40 characters. If you know what you want from it, write that below,
   or click one of the sentences to begin with. It only opens the conversation, and you can leave
   it empty.
3. Click *Make it*, or press `Enter`. The host commits the bot to the bots repo first, so this can
   take some seconds. When it fails, the dialog says why and keeps what you typed, also when you
   closed it and open it again. Trying again without a change makes no second bot.

On a host that has no Chief yet, the dialog has one tick more: *Make it your Chief*. Read
[Start with Chief](#start-with-chief) for what that is.

The bot's page opens on its chat, where the bot speaks first. Answer its questions as in any
[chat](chat-with-a-bot.md#chat). Until it has proposed itself and you said yes, the sidebar says
*not finished*, and so does its page while it isn't working or waiting for your answer. It can reach nothing, and only you can wake it, so you can leave the
conversation and go on with it another day.

## Read what it proposes

Once it knows enough, the bot puts itself to you on an ask, in its chat and in the
[Control room](watch-your-bots.md#answer-an-ask):

| Part | Shows |
| --- | --- |
| *WHAT I AM FOR* | One line on its purpose. |
| *WHO I AM* | Its whole soul, as it is written: the text every wake of it starts with. |
| *WHEN I WAKE* | Each time in words, such as *weekdays at 07:00 (Europe/Amsterdam) — about 22 times a month*, or the event that wakes it, and what it is told then. |
| *WHAT I CAN DO* | Its skills, whole. |
| *WHAT I GIVE UP* | For a change: the rights, times and skills it drops. |
| *I WOULD LIKE TO REACH* | A tick for each right it asks for, with what that right lets it do. |
| *NOT POSSIBLE YET* | What you asked for that this host can't give it. |

What the bot wrote stands in dark boxes. Outside them, the card itself speaks.

Nothing is ticked beforehand. Tick what you want it to have; what you leave empty it doesn't get,
and it can ask for it again later. An action says when it asks you first and when it runs without asking. A time marked
*only with its tick below* comes only with that right. The last line counts what it gets.

*Start* makes the bot exactly what you read, with the rights you ticked. *Not yet* changes nothing
and keeps the chat open: say what should be different, and it proposes again. When a new proposal
takes the place of the one you were ticking, the ticks start empty again.

The proposal holds for 30 days. After that, or when the bot's files changed in the meantime, the bot
looks again instead. As for any proposal, CodeScope doesn't approve one it can't show whole; update
CodeScope when it says so.

## Connect a service

When a bot needs an online service, such as a bookkeeping package, tell it which one you use, in a
chat you start. If you run the service yourself, say at which address. You need a key of that
service; don't give it in the chat.

1. The bot asks the host to find out how the service works. That takes some minutes, on a case of
   its own called *Working out how to connect …*, and you can go on with the chat.
2. A form comes in the chat, with *CONNECT* and the name of the service. Check these parts. What
   comes from the service's own pages stands in dark boxes.

   | Part | Shows |
   | --- | --- |
   | *ADDRESS* | Where every request goes, and whose pages the host read. |
   | *IT READS* | What the bot can look up, with the exact request. |
   | *IT CHANGES* | What it can change there. It asks you first, each time. |
   | *KEY* | Where the key goes in a request, and where you make one. |

3. Click *Connect*, paste the key and press `Enter`. Give the key no more rights than the form needs.

The host tries the reads with your key first. When they work it keeps the key, and the bot goes on.
Otherwise the card says why:

- The service doesn't take the key, or doesn't answer: the form stays, so check the key and click
  *Connect* again. When you are sure the key is right, send the same one once more. The host then
  looks again at how the service works.
- A read doesn't work: the host mends the connection by itself, and a new form comes. You can leave
  the key empty then, to use the one you gave before.

Each time it doesn't work, a line *Not connected yet* comes in the chat too, with the reason. The
bot can read it, so ask it what went wrong when you don't know how to go on. *The connection is
refused* and *its name leads to no address* are about the network between the host's machine and the
service, and not about your key: the service can work in your browser and still be out of the
host's reach.

*Not yet* connects nothing. Files and signing in with an account don't work yet.

## Connect a mailbox

When a bot should do something with your mail, tell it the address, in a chat you start. Don't give
the password there.

1. A form comes in the chat, with *MAILBOX* and the address. Check these parts:

   | Part | Shows |
   | --- | --- |
   | *SERVERS* | Where the host signs in, with which name, and how it knows these servers. |
   | *WHAT THE BOT MAY DO* | Whether it may answer mail. You approve each answer before it is sent. |
   | *PASSWORD* | Where you make an app password, when your provider wants one. |

2. Click *Connect*, paste the password and press `Enter`.

The host signs in first, without reading or sending anything. When that works it keeps the password.
Otherwise the card says what the server said, and the form stays: check the password and click
*Connect* again. The chat gets a line on it as well, which the bot can read.

When the host can't find the servers, the bot asks you for them. Write them in the chat as your mail
program has them, such as `imap.example.org` and `smtp.example.org:587`.

The bot gets no mail yet. It asks for that next, in its own proposal, where you tick *be woken at
"mail.received"*. From then on new mail wakes it.

To have it look through the mail you have already, tick the read named after the mailbox, such as
*read: ann.mail*. The bot can then search every folder and read each mail, and it changes nothing
there. It can open the PDFs, images and text files in them, but no Word files or zips. When it
works on something someone outside wrote, it can look up mail from that person only, besides the
mails that work is about.

Outlook and Microsoft 365 take only a sign-in with an account, which doesn't work yet.

## Let a bot look in source code

A bot that answers for a product can look in its code: find where an error comes from, or how
something is meant to work.

1. Tell it, in a chat you start: *look in the code of the portal before you answer*.
2. It proposes that as a change of itself. Tick *code: git/acme/portal*.

It can be given each repository on your host's board, and each one under `repos` in `host.json`. If
the repository isn't there yet, add it to one of them first
([The board](../../bots/connectors.md#13-the-board)).

The bot reads all of that repository, at the newest commit of its main branch. It changes nothing
and runs nothing. A line that looks like a password or a key is held back, but don't count on that
for a repository that holds secrets.

## Let bots ask each other

A bot can ask another one for what it knows or does in its line of work. A support bot that gets a
technical question can ask your product manager bot, which looks in the code, files an issue and
answers. Support then drafts the reply to the customer, for you to approve.

1. Tell the bot that asks, in a chat you start: *ask Pam when a customer has a technical question*.
2. It proposes that as a change of itself. Tick *bot: product*, named after the other bot's folder.

Only the bot that asks needs the right. The other one works with what it may reach itself, and can
ask back in its answer. For both ways, give both the right.

You see what they write each other on the timeline of both cases, as *Support asks Product · c_12*,
with the case of the other one. The other bot's case closes by itself once it has answered and has
nothing left to wait for. When an issue it filed closes later, it can tell the first bot, which
then goes on with its own case. A case you closed yourself stays closed.

What the other bot may see can end up in an answer, so give the right only where that is fine. Two
bots send each other at most 20 messages on one case in a day.

## Start with Chief

Chief is the bot for when you don't know which bot to ask. You make it like any other, with the tick
*Make it your Chief* in *New bot*. On a host without bots the tick is on already, and the name
*Chief* is filled in; you can change it. A host has one Chief.

Its interview is short, as what it is for is settled. Say *Start* to what it proposes. After that,
tell it what you want:

- **It can answer that itself:** it does.
- **One of your bots does that:** Chief moves the chat there, with a note. Its page opens by itself
  when you have the chat open. Your last ten messages go along, and the bot goes on from there.
  A change to that bot, such as another time, it proposes to you itself.
- **No bot does that:** Chief asks you to make one. The card, *NEW BOT*, shows its name, what it is
  for, and the words it begins with. Click *Make it*, and the new bot asks you the rest in its own
  chat, under *Bots*. *Not yet* makes nothing.

Chief sees what your bots are for, when they wake and what they may reach, and not their cases. It
can't change them or approve anything for you. In a chat where something from outside came in, such
as a mail, it can't propose a bot: start a new chat with it about that. What you send to your host
from another channel without naming a bot goes to Chief too.

## Change it

Tell the bot what should be different, in a chat you start. It proposes the change the same way,
with *Change it* in place of *Start*. The card then shows only the lines that change in its soul
and its skills, green with *+* for a new line and red with *−* for one that goes, and what its
times were. It has a tick only for a right that the bot doesn't have yet.

## Remove a bot

Click *Remove…* on its page and confirm. The host takes its folder, with its soul, skills and
memory, out of the bots repo, and closes its open cases. Git's history keeps the folder. The host
refuses while the bot works, and for the bot `owner.json` names as the default one; a message says
so.

## On your phone

- **Make one:** open *Bots* and tap *New bot*. Type a name, and what you want from it if you know,
  then tap *Make it* and give your fingerprint. The bot's chat opens.
- **Read what it proposes:** the question is under *Needs you*, with the same parts as the table
  above. Tap the rights you want it to have. The button says how many it gets, and *Start* takes
  your fingerprint.
- **Start with Chief:** *New bot* has the same tick. A bot that Chief asks for is under *Needs you*:
  read it, tap *Make it* and give your fingerprint. A chat that Chief moves opens at the other bot.
- **Connect a service or a mailbox:** the form is under *Needs you*, with the same parts as above. Tap
  *Connect*, paste the key or the password, tap *Connect* and give your fingerprint. When it isn't
  taken, the screen says why and keeps what you typed, so you can correct it.
- **Remove one:** open the bot, tap *Cases* and then *Remove* with its name. Read what goes, confirm
  and give your fingerprint.

While the phone page is [on the internet](pair-a-phone.md#open-it-without-tailscale-on-the-phone), all
of the above takes CodeScope.
