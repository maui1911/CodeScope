# Chat with a bot and follow its cases

Click a bot in the sidebar's Bots section to open its page. It takes the place of the tabs, like
the Control room, the board and the Overview; opening one closes the others, and *← Back to
workspace* goes back to your tabs. The words *bot*, *case* and *ask* are those of
[the bots design](../../bots/README.md#2-language). CodeScope needs a
[paired host](pair-a-bot-host.md) for this, and reads everything from it: the page stays current
while the host's stream is live.

The header shows the bot's name, what it is for, and whether it is *quiet*, *working*, *paused* or
*needs you*. Two tabs follow: **Chat** and **Cases**, with the count of its cases that aren't
resolved.

## Chat

*Chat* is your home conversation with the bot: its newest chat case. Write in the box at the
bottom and press `Enter` or click *Send*; the message goes on that case and wakes the bot.

*New conversation* starts another one: the next message opens a new chat case. A bot without a
chat case starts one with your first message.

When the host refuses a message, the box keeps it and says why; press `Enter` to send it again. A
message sent again to the same case after a failure counts once on the host. Until the bot's
cases are read, *Send* waits: the page doesn't yet know whether a conversation exists.

## Cases

*Cases* lists every case of the bot: those that need you first, then the open ones, then the
resolved ones, each group by its last change. A case shows its title, *NEEDS YOU*, *URGENT* or
*RESOLVED*, its id, its kind, and how long ago it changed. The tab opens on the first case.

Click a case to read it. Its head shows the title, the priority and what it is about, the bot's
summary, and *Resolve myself* or *Reopen*. The host's own case can't be resolved. Write in the box
at the bottom to tell the bot something about the case; it wakes on it.

## The timeline

A case reads oldest first, and goes to the bottom when something new arrives:

| Entry | Shows |
| --- | --- |
| Your message | A bubble on the right, *You*, or *You · <device>* when you wrote it from another device or channel. |
| The bot's message | A bubble on the left with the bot's name. |
| An event | A card with its source, such as *kuma · monitor.down*, its title and its text. *OUTSIDE TEXT* marks text someone outside wrote, such as a customer's mail. |
| Evidence | A card for a read command the bot cited: *EVIDENCE*, the read's name, the command it ran and the first 40 lines of what it returned, as the host recorded it, not as the bot retells it. *FAILED* marks a read that failed. The bot's message after it says what it concluded. |
| An ask | A card with the question and its options. While it is open, its buttons answer it as in the [Control room](watch-your-bots.md#answer-an-ask), and a line says which option counts when no answer comes in time. |
| An answer, a status, a wake | One line each: *You answered A · Restart*, *Resolved by you*, *Sentinel woke · 3 events*, *Sentinel's wake failed: …*. |

Text from the host is cut to fit: a message or an event's text at 4000 characters, a title at 200,
a question at 600. A long timeline shows its last 200 entries.

A pairing without `chat` can only read: the box says so, an ask's buttons are dimmed, and *Resolve
myself* doesn't show. Pair again with `--scopes read,chat` to write.
