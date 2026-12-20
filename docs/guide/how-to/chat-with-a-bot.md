# Chat with a bot and follow its cases

Click a bot in the sidebar's Bots section to open its page. It takes the place of the tabs, like
the Control room, the board and the Overview; opening one closes the others, and *← Back to
workspace* goes back to your tabs. The words *bot*, *case* and *ask* are those of
[the bots design](../../bots/README.md#2-language). CodeScope needs a
[paired host](pair-a-bot-host.md) for this, and reads everything from it: the page stays current
while the host's stream is live.

The header shows the bot's name, what it is for, and whether it is *quiet*, *working*, *paused*,
*needs you* or *not finished*. *Remove…* takes the bot off its host; see
[Make a bot](make-a-bot.md#remove-a-bot). Three tabs follow: **Chat**, **Cases**, with the count of its cases that aren't
resolved, and **Memory**, with the count of the changes to its memory that wait for you.

## Chat

*Chat* is your home conversation with the bot: its newest chat case. Write in the box at the
bottom and press `Enter` or click *Send*; the message goes on that case and wakes the bot.
`Shift+Enter` starts a new line, and a pasted text keeps its line breaks. The box wraps long lines
and grows to six rows, then scrolls; `↑` and `↓` move between rows.

*New conversation* starts another one: the next message opens a new chat case. A bot without a
chat case starts one with your first message.

When the host refuses a message, the box keeps it and says why; press `Enter` to send it again. A
message sent again to the same case after a failure counts once on the host. Until the bot's
cases are read, *Send* waits: the page doesn't yet know whether a conversation exists.

## Cases

*Cases* lists every case of the bot: those that need you first, then the open ones, then the
resolved ones, each group by its last change. A case shows its title, *NEEDS YOU*, *URGENT* or
*RESOLVED*, its id, its kind, and how long ago it changed. The tab opens on the first case.
*URGENT* comes from what brought the case, such as a monitor that went down. Your own message is
answered first, and doesn't make a case urgent.

Click a case to read it. Its head shows the title, the priority and what it is about, the bot's
summary, and *Resolve myself* or *Reopen*. The host's own case can't be resolved. Write in the box
at the bottom to tell the bot something about the case; it wakes on it.

### Open a case in a terminal

*Open in terminal*, on an open case of the bot's, opens a tab that runs
`ssh <host> -t codescope-bots attach <bot> c_<n>`. It lands in the bot's own agent session for the
case, on the host, in the same sandbox and with the same tools and limits as a wake: you see what
the bot sees and can do what it can, not more. While you are there no other wake starts on the
case; what comes in waits, and gets a wake when you leave. Leave the agent to close it. The host
closes it after thirty minutes without a message, after four hours, or when the connection drops.
Clicking again while the tab is open goes back to that tab. The tab is not reopened when
CodeScope restarts.

`ssh` reaches the host by the host name in its URL. When it needs another name, such as an alias
of your `~/.ssh/config`, add `"ssh": "<name>"` to that host's entry in `bot_hosts.json` and open
*Settings → Bot hosts*, which reads the file again; a new pairing keeps it. Behind a reverse proxy
on another machine you need this, as the URL then leads to the proxy. The button doesn't
show for the host's own case, for a resolved case, or when the name isn't one word.

When the tab shows an error, close it before you click again:

| It says | Do this |
| --- | --- |
| *Connection timed out* or *refused*, with the name in the host's URL | Set `"ssh"` as above. |
| *codescope-bots: command not found* | [Link the command](../../bots/install-a-host.md#the-codescope-bots-command) on the host's machine. |

## The timeline

A case reads oldest first, and goes to the bottom when something new arrives:

| Entry | Shows |
| --- | --- |
| Your message | A bubble on the right, *You*, or *You · <device>* when you wrote it from another device or channel. |
| The bot's message | A bubble on the left with the bot's name. Its Markdown shows as headings, lists, code, bold and italics; a link shows with its whole address. |
| An event | A card with its source, such as *kuma · monitor.down*, its title and its text. *OUTSIDE TEXT* marks text someone outside wrote, such as a customer's mail. A schedule that came due reads *host · schedule*, *The schedule weekday-briefing came due*, and what its precheck found. |
| Evidence | A card for a read command the bot cited: *EVIDENCE*, the read's name, the command it ran and the first 40 lines of what it returned, as the host recorded it, not as the bot retells it. *FAILED* marks a read that failed. The bot's message after it says what it concluded. |
| An ask | A card with the question and its options. While it is open, its buttons answer it as in the [Control room](watch-your-bots.md#answer-an-ask), and a line says which option counts when no answer comes in time. An ask with a proposal shows it, with *Edit*, as in [Approve a proposal](watch-your-bots.md#approve-a-proposal). |
| A run | One line while it is queued and runs, *r_3 · docker.restart on web-1: running*; then a card with *DONE*, *FAILED*, *STALE* or *UNKNOWN*, the command, its exit code and the first 40 lines of its output, secrets hidden by the host. A reply by mail has no command: its line reads *r_7 · mail.send to ann@customer.example*, and a FreeScout reply *r_8 · ticket.reply to ann@customer.example on #1017*. *STALE*: the bots repo or the playbook's repository moved on since you approved it, or the mail draft you approved to send changed or went already, or the FreeScout reply you approved is on the conversation already, so it did not run; the card says which. *UNKNOWN* (red): the host stopped, or the run ran out of time, between starting it and hearing back, or a mail went out and the mail server's answer got lost, so nobody knows whether it changed anything; the card says what happened, and the host asks you what to do. For a mail, it names the Message-ID to look for in the server's log or in Sent, and *It did* counts the reply as sent. For a FreeScout reply, it asks you to look on the conversation; when you answer *It did not* and the reply did go out, the host finds it there and does not post it twice. A playbook's check reads *r_5 checks ansible.site from infra*. What came of an item of a list reads *r_9 · books.draft-booking · 3 of 10*, with no line while it waits; *STALE* there can mean that the one before it on the list is *UNKNOWN*, so the host stopped. |
| A verify | One line each: the watch the host keeps after a run, *v_1 watches kuma:monitor/12 after r_3: 3 readings*, each reading (*up* green, *down* red), and the verdict: *held* (green), *failed* (red) or *unverified*. |
| An approval, an edit | *You approved p_2*, or *You on telegram approved p_4* for one from another channel; *You approved 9 of the 10 in p_5* for [a list](watch-your-bots.md#approve-a-list); *You edited p_1; p_2 takes its place*. |
| A memory change you settled | *You accepted m_3, to remember "…"* (green), or *You rejected m_4, to forget "…"*, on the case that taught it; see [Memory](#memory). |
| An answer, a status, a wake | One line each: *You answered A · Restart*, *You answered A · Restart, which approves p_2*, *You answered A · Start, which approves p_1, with read:docker-ps and without server:web-1* for [a bot's proposal of itself](make-a-bot.md#read-what-it-proposes), *You answered A · Make it, which approves p_1 and makes Scout: …* for [a bot that Chief asked for](make-a-bot.md#start-with-chief), *Resolved by you*, *Sentinel woke · 3 events*, *Sentinel's wake failed: …*. |
| A terminal | *You opened this case in a terminal*, and *The terminal closed: …* with why. |
| What bots write each other | *Support asks Product · c_12*, with the question, and *Product answers Support · c_12*, with the answer. The case behind the dot is the other bot's. A red line says when no answer comes. See [Let bots ask each other](make-a-bot.md#let-bots-ask-each-other). |
| A chat that moved | *Chief moved this chat to Product*, with the note for that bot. When you have the chat open, the page of the bot that has it now opens, with what you were typing. See [Start with Chief](make-a-bot.md#start-with-chief). |
| An issue for the board | *Filed github/acme/portal#11 for the board: "…"* (green), when the bot filed an issue with `board.file`. Its run's card has the issue's link, and says whether it went on the board in *Todo*. Moving it on is yours, on the board; see [The board](watch-your-bots.md#the-board). |
| An issue that was there already | *Follows github/acme/portal#11, which is on the board already*, when the bot found the case's bug on the board and filed nothing. The case hears of the issue as the one that filed it does. |
| An issue gone | *github/acme/portal#11 is gone; the host follows it no further* (grey), when the issue was deleted or moved out of a repository the host still reads. What happens to it no longer comes back to the case. |
| The plan holding a wake back | One line when it starts to: *Sentinel waiting for the plan to reset at 14:20 UTC* (red), or *Concierge background work waits for the plan's week to be below 70 %; it is at 72 %*. A wake the plan stopped reads *Sentinel's wake stopped at a plan limit: … · it waits for the plan*; see [The plan](watch-your-bots.md#the-plan). |

Text from the host is cut to fit: a message or an event's text at 4000 characters, a title at 200,
a question at 600. A long timeline reads its last 200 entries; *Read earlier entries* at its top
reads the 200 before them. It draws up to 1000: the newest, or once you read back, the oldest
read, with *Show the newest* at the bottom.

A pairing without `chat` can only read: the box says so, an ask's buttons are dimmed, and *Resolve
myself* doesn't show. Pair again with `--scopes read,chat` to write.

## Memory

*Memory* shows what the bot remembers, as the bots repo holds it now, and how it got there. See
[the bots design](../../bots/README.md#57-memory) for the rules the host keeps.

On the left, each memory file: `MEMORY.md` first, with how many of the 200 lines a wake loads it
uses, then its topic files. Each fact shows the day it was remembered and whose it is: *yours* for
a line you wrote, *from c_41* for one a case taught. *RETIRED* is `memory/archive.md`, where a
tidy-up moves facts that no longer hold.

Each night (03:30 UTC unless the host's `host.json` says `tidy`), a bot whose memory changed and
holds ten facts or more tidies it, on its own *Memory tidy-up* case: it may merge facts that say
one thing and retire facts that no longer hold, never a line you wrote, and at most a fifth of the
facts. The case ends with *Sentinel tidied its memory: 2 files* (green), *Sentinel's memory needed
no tidying*, or *Sentinel's tidy-up was refused: …* (red) when the plan broke a limit, and none of
it landed.

**WAITING FOR YOU** lists what a bot remembered or forgot on a case with outside text, such as a
customer's mail: *Remember: …* or *Forget: …*, with its id (*m_3*), its file, the case and how long
ago. None of it counts until you accept it. *Accept* commits it as the bot's, noting your device;
*Reject* drops it. *Accept all* and *Reject all* settle every one. A green line says what landed; a
change memory refuses now, such as a fact to forget that is gone already, stays waiting, and a red
line says why.

On the right, **HISTORY** lists the newest 50 commits that changed the bot's memory: what each did,
who made it, the case, the device that accepted or undid it, how long ago, and its first lines
added (green) and removed (red). *Undo* reverts one commit, as a commit of yours: the lines it
added go and the lines it dropped come back. An undone commit is dimmed, with *undone by …*; an
undo can itself be undone. The host refuses an undo when a later commit changed a line the commit
added, as an edit of yours in the bots repo, so that undoing it doesn't undo that too; revert it
in git instead.

Accepting, rejecting and undoing need a pairing with `approve`; without it the tab only reads, and
says so.
