# Make a bot, change it and remove it

You make a bot by talking to it. It starts empty, asks what it is for, and proposes who it will be.
You read that, tick what it may reach, and it starts. The words *bot*, *case* and *ask* are those of
[the bots design](../../bots/README.md#2-language); how the host does this is in
[a new bot](../../bots/new-bot.md).

This needs a [paired host](pair-a-bot-host.md) that can make bots, and a pairing with `approve`.
Without either, *New bot* and *Remove…* don't show.

## Make one

1. Click *+ New bot* under the host's bots in the sidebar.
2. Give it a name, of at most 40 characters. If you know what you want from it, write that below,
   or click one of the sentences to begin with. It only opens the conversation, and you can leave
   it empty.
3. Click *Make it*, or press `Enter`. The host commits the bot to the bots repo first, so this can
   take some seconds. When it fails, the dialog says why and keeps what you typed, also when you
   closed it and open it again. Trying again without a change makes no second bot.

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
