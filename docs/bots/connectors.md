# Bots — connectors

A connector joins one outside service to the bot host. It brings events
in and offers actions out, and when the owner talks to bots through it,
it is also a channel. Everything the owner wants to plug in — a monitor,
a mailbox, a ticket queue, a messenger — is a connector, and all of them
speak the same protocol.

## 1. What a connector declares

When the host starts a connector, the connector says what it is. The
ticket connector for FreeScout:

```json
{
  "name": "freescout",
  "version": "1.0.0",
  "protocol": 1,
  "delivery": "push",
  "events": [ "ticket.created", "ticket.customer_reply", "ticket.agent_reply",
              "ticket.note_added", "ticket.status_changed" ],
  "actions": [
    { "id": "ticket.note", "effect": "change", "auto_when_tainted": true,
      "input": { "ticket": "integer", "body": "text" } },
    { "id": "ticket.reply", "effect": "outward",
      "input": { "ticket": "integer", "body": "text" } }
  ],
  "probes": [ "ticket.state" ],
  "channel": null,
  "config_schema": { "url": "string", "user": "integer",
                     "api_key": { "secret": true }, "webhook_secret": { "secret": true } }
}
```

- **delivery**: `pull` (the connector asks the service, from a cursor)
  or `push` (the service posts to the host). It decides how the host
  recovers from downtime (§3).
- **events**: the kinds it can report; watches match on them.
- **actions**: what it can do, each with an effect class
  ([README §5.4](README.md#54-actions-the-hosts-hands)).
  `auto_when_tainted` says an `auto` policy may still run it in a
  tainted case, because a person reads its result before it goes
  anywhere; `idempotent` says a repeated call with the same key is safe,
  so the host may retry it. Both default to false. Policies live in
  `actions.json`, and which bots may use an action in each bot's
  `bot.json`, never in the connector.
- **probes**: read-only checks the host can run to verify an action held
  (`ticket.state` answers whether a ticket is open, pending or closed).
- **channel**: when the owner talks through it, how — `{"threads":
  true, "buttons": true, "max_text": 4096}`. What an answer on it is
  worth, its trust, is not the connector's to say: the host has it per
  kind of connector ([security.md R4](security.md#r4--approval-is-of-the-bytes)).

## 2. The protocol

JSON-RPC 2.0, one message per line, over the connector's stdin and
stdout — the shape MCP and LSP use, so any language with a JSON library
can implement it. Built-in connectors implement the same calls as a Rust
trait in the host's process; an external one is any executable named in
`connectors.json`.

| Direction | Call | What |
|---|---|---|
| host → | `initialize {protocol, config, secrets}` | → the declaration above |
| host → | `start {cursor}` | begin delivering events after the last acknowledged position |
| → host | `event {id, kind, subject, actor, occurred_at, title, body, data, cursor?, synthetic?}` | a notification, one per event |
| host → | `ack {cursor}` | the host has stored everything up to here |
| host → | `reconcile {since}` | a push connector compares the service's current state with what it last reported, and sends the difference as events marked `synthetic` |
| host → | `act {action, input, idempotency_key}` | → `{ok, result, evidence}` |
| host → | `send {conversation, text, buttons?, reply_to?, idempotency_key}` | a channel message → `{message_ref}` |
| host → | `probe {probe, input}` | → `{measured: true, value}` or `{measured: false, why}` |
| host → | `health` | → `{ok, detail, lag}` |
| host → | `shutdown` | finish, flush, exit |

Secrets reach a connector only in `initialize`, never on its command
line or in its environment. Its stderr is captured into the host's log
with secret-shaped strings redacted.

## 3. Delivery, identity and subjects

- **A pull connector delivers at least once.** IMAP, Telegram, Matrix
  and Signal keep their own position in the service — an IMAP UID, a
  Telegram `update_id` — and advance it only when the host acks. A crash
  on either side re-delivers; the host drops duplicates on
  `(connector, id)`.
- **A push connector cannot ask again**, so it does three things. It
  answers a webhook only after the host stored the event, so a sender
  that retries loses nothing. It deduplicates on the sender's own event
  ID, or without one on a hash of the body, for a day. And it
  **reconciles**: when it starts and every five minutes, the host calls
  `reconcile`, and the connector reports what changed in the service
  since. A monitor that went down while the host was off arrives as a
  synthetic `monitor.down`; a ticket that changed arrives from an
  *updated since* query. A generic webhook has no state to read, so it is
  only as reliable as its sender's retries.
- **Outward calls carry a key.** Every `act` and `send` carries an
  idempotency key the host recorded as intent first. A connector whose
  service supports keys passes it on; one that does not records the keys
  it has seen for a day. The host retries an `act` only when its action
  is `idempotent`, and a `send` to the owner always, since a message
  that arrives twice does no harm.
- **Subjects** name what an event is about, so the host can find its
  case: `kuma:monitor/12`, `mail:thread/<root Message-ID>`,
  `freescout:conversation/481`, `telegram:chat/123456789`,
  `codescope:case/c_41`.
  A connector picks subjects that stay the same for the life of the
  thing. Its subjects start with its own name; the host refuses others,
  so one connector cannot put events on another connector's cases.
- **Actors** carry the connector's identity for whoever caused the event
  (`{"telegram": "123456789"}`, `{"email": "a@b.example", "dmarc":
  "pass"}`), and only its own kind of identity: a Telegram connector
  reports Telegram user IDs, never an e-mail address or a CodeScope
  device. The host turns that into the owner or an outsider; the
  connector never decides who is trusted.

---

The catalog below is the first set. Each entry says how events come in,
how replies go out, how an answer to an ask works there, and the catch.

## 4. The CodeScope channel

Built into the host. CodeScope is the richest channel: cases, asks as
buttons, proposals with their diffs, memory review, attach.

- **In:** messages and answers through the host API
  ([host-api.md](host-api.md)); the device token is the identity.
- **Out:** the event stream; nothing to deliver, CodeScope reads.
- **Asks:** buttons. **Trust:** everything, within the device's scopes.
- **Catch:** only while CodeScope runs, which is why the owner's reach
  moves urgent asks on to a phone channel.

## 5. Generic webhook

Built in. For anything that can POST JSON: a deploy script, a backup
job, a cron on another machine, a monitoring tool without a connector.

```json
{
  "deploys": { "type": "webhook",
               "signature": { "secret": "deploy-hmac" },
               "map": { "kind": "/event", "subject": "/app", "title": "/message",
                        "id": "/run" } }
}
```

- **In:** `POST /hooks/<name>`
  ([host-api.md §1](host-api.md#1-transport)), a JSON body of at most
  1 MiB. `map` makes the event: `kind`,
  `subject` and `title` are each a JSON pointer into the body (`/event`)
  or fixed text (`"deploy.done"`), and `id`, when the sender has one, a
  pointer to it. The subject is the value after the hook's name and a
  colon (`deploys:web`). A kind takes letters, digits, `.`, `_` and `-`;
  a subject or an ID is one line of at most 200 characters; a title is
  made one line and clipped. The event's text is the body, pretty
  printed and clipped at 20 000 characters, and its data the body
  whole. A body that does not fit the map is refused with 422 and the
  reason, so the sender sees what to fix.
- **Once:** a second delivery of the same kind with the same `id` is
  dropped, so a run's ID serves for each of its events; without an `id`,
  the same bytes within a day are.
- **Auth:** a static `Authorization: Bearer` token (`"token": {"secret":
  …}`), an HMAC-SHA256 of the body as hex in a header (`"signature":
  {"secret": …, "header": …}`, `X-Hub-Signature-256` by default, with or
  without `sha256=`), or both, and then both must hold. A hook without
  either refuses the commit.
- **Who:** a machine of the owner's, so its events taint nothing.
  `"outside": true` marks a hook that carries what a stranger wrote,
  such as a contact form: its events are an outsider's and taint their
  case ([README §5.1](README.md#51-from-event-to-case)).
- **Delivery:** push, with nothing to reconcile from (§3).
- **Out:** none. Pair it with a channel.
- **Catch:** whoever has the URL and secret can open cases. Keep hooks on
  the private network.

**The bots repo's push webhook** is a hook of its own type, `repo-push`,
with a token, a signature or both like a webhook. A request that passes
has the sync run a round at once instead of at its next minute
([README §4.4](README.md#44-the-bots-repo-on-the-host)); it makes no
event, and its body is not read. GitHub, Gitea and Forgejo sign their
push webhooks in `X-Hub-Signature-256`.

## 6. Uptime Kuma

Built in. The first connector, because outages are the first job. It
reads Uptime Kuma 2 or later.

```json
{
  "kuma": { "type": "kuma", "url": "http://kuma.lan:3001",
            "token": { "secret": "kuma-hook" },
            "metrics_key": { "secret": "kuma-metrics" },
            "monitors": ["web-1 https", 13] }
}
```

- **`monitors`** picks the monitors the host takes news of, each by its
  whole name or by its number, the last part of its page's address in
  Kuma. Leave it out and the host follows every monitor of that Kuma,
  *also those whose notifications don't come to the host*, as the
  reconcile below reads them all. News of another monitor is dropped: a
  hook's is answered 202 and logged as `hook.ignored`. A pick that Kuma
  has no active monitor for, as one renamed or paused, is a problem of
  the connector's part `monitors`, which the Control room shows. A case
  open on a monitor you then leave out stays open until you resolve it;
  a check of an action that ran for it still finishes.
- **In:** Kuma's *Webhook* notification, request body *Preset -
  application/json*, posting to `/hooks/kuma`. Kuma notifies on
  important beats only — DOWN after UP, UP after DOWN, a first beat
  that is DOWN — and repeats while a monitor stays down, every *resend
  interval* beats. It never notifies PENDING or MAINTENANCE. The body is
  `{heartbeat, monitor, msg}`:
  - `heartbeat.status`: `0` down, `1` up; also `monitorID`, `time` (UTC,
    `2026-12-11 18:57:26.998`), `msg`, `ping`, `duration`, `retries`,
    `localDateTime`, `timezone`, on recovery `lastDownTime`, and the
    checked page's `response` when the monitor saves it.
  - `monitor`: `id`, `name`, `url`, `hostname`, `port`, `type`,
    `interval` and the rest of the monitor's settings — Kuma strips its
    secrets.

  The event keeps those named fields and leaves `response` and the
  other settings out. Its ID is the monitor, the status and the beat's
  time, so a resend is a new event and a retried post is not.
- **Messages without a monitor.** Kuma's certificate-expiry warnings,
  and its *Test* button, send only `msg`, with `heartbeat` and `monitor`
  as `null`. The connector reads a certificate warning from its text
  (`[<monitor name>][<url>] <type> certificate <name> will expire in <n>
  days`, or Kuma 1's *will be expired in*), finds the monitor's ID
  through `/metrics` by its name, and reports `monitor.cert_expiring`.
  A name that `/metrics` lacks or holds twice, a `/metrics` it cannot
  read, and any other text become a `kuma.message` event, which no watch
  matches by default and the host logs on its host case; the *Test*
  button's says `<notification name> Testing`. Nothing is dropped.
- **Events:** `monitor.down`, `monitor.up`, `monitor.cert_expiring`,
  `kuma.message`. Subject `<name>:monitor/<id>`, and `<name>:message`
  for a message. Repeats of a down monitor fold into the open case.
- **Auth:** Kuma cannot sign a webhook. Its *Additional Headers* option
  sends a static `{ "Authorization": "Bearer <secret>" }`, which the
  connector requires; the receiver listens on the private network only.
- **Delivery:** push. When the host starts and every five minutes it
  reads `/metrics` and compares each monitor's `monitor_status` with
  the last `monitor.down` or `monitor.up` it heard for that monitor. A
  monitor down that it never heard of, or up after it heard down,
  becomes a synthetic event (`"synthetic": true` in its data); pending
  and maintenance are never news. Kuma sets its gauge only after it has
  sent every notification of a beat, so a monitor whose hook arrived
  within two minutes before the read, or while it was being read, waits
  for the next round: the hook and `/metrics` make no false flap. So a
  monitor that went down while the host was stopped opens its case as
  the host starts again. A round reports at most 50 monitors; the rest
  wait for the next, and the log says how many were `held`.
- **`/metrics`** takes a Kuma API key (*Settings → API Keys*) as the
  basic-auth password with an empty user, within 30 seconds and 4 MiB,
  and no redirect is followed: `monitor_status{monitor_id="12"}` is `1`
  up, `0` down, `2` pending, `3` maintenance; pausing a monitor removes
  its series. A Kuma whose Prometheus endpoint is off answers 404, one
  that refuses the key 401, and Kuma 1 names no `monitor_id`: each makes the
  connector `connector.failing` with the reason, which is its health in
  `GET /v1/connectors`, because without `/metrics` neither verify nor
  reconcile works.
- **Probes** (Phase 1): `monitor.status` reads the same endpoint. That
  is how the host verifies a fix held, and actions name it
  `kuma.monitor.status`.
- **Actions:** none in Kuma 2.x, which has no stable API for changing
  monitors. Kuma 3 (in beta) adds an API with keys and an MCP endpoint;
  pausing a monitor during maintenance becomes an action when that is
  stable.

## 7. Mail

Built in. One connector per mailbox (`support@`, `info@`).

- **In:** IMAP IDLE on the inbox, re-issued every 29 minutes as RFC 2177
  asks; new messages since the last acknowledged UID become events
  (pull). Subject `mail:thread/<root Message-ID>`, from `References` and
  `In-Reply-To`, so a customer's reply joins its case.
- **Identity:** only the topmost `Authentication-Results` header with
  your receiving server's authserv-id (`authserv_id` in
  `connectors.json`) counts, and a From address is the owner's only with
  `dmarc=pass` or a DKIM pass whose `header.d` is its domain
  ([security.md §3](security.md#3-who-can-ask)). Every other header of
  that name, which anyone can write into a mail, is ignored. Everyone
  else is an outsider.
- **Actions:**
  - `mail.draft` (`change`, `auto`, `auto_when_tainted`): `APPEND` to
    the mailbox with the `\Drafts` special-use attribute, flagged
    `\Draft`, with `In-Reply-To` and `References` set so it threads. The
    copy in Drafts is a mirror, for reading the draft in a mail client;
    the proposal in CodeScope is the draft. When the proposal changes,
    the host replaces the copy. Edits made to the copy are not read
    back.
  - `mail.send` (`outward`, `ask`): sends the case's draft over SMTP,
    with the same headers and a `Message-ID` the host derives from the
    case and the draft's version; a sent copy goes to `\Sent`. The
    approved bytes are the full message. It is not idempotent: SMTP
    cannot tell whether it saw a message before, so an unknown outcome
    goes to the owner, who can look for that Message-ID in the server's
    log or in Sent.
- **Connecting one:** tell a bot its address in a chat, and the host
  finds the servers and gives you a form for the password
  ([new-bot.md §8.4](new-bot.md#84-a-mailbox)). By hand it is the entry
  below.
- **Auth, as of December 2026:**
  - Own mail server: username and password, or a client certificate.
  - Gmail and Google Workspace: OAuth with SASL `XOAUTH2`, or an app
    password where the account still allows one; plain passwords no
    longer work for IMAP and SMTP.
  - Microsoft 365: OAuth only for IMAP. The device-code flow signs the
    host in once; basic auth for SMTP is off by default for existing
    tenants from the end of December 2026.
- **Catch:** mail is the one channel where the sender is easy to forge,
  hence the authserv-id rule and no approvals by mail.

In `connectors.json`, a mailbox is named by its key, which starts its
subjects (`support:thread/<root Message-ID>`):

```json
{
  "support": {
    "type": "mail",
    "imap": { "host": "imap.example.com" },
    "smtp": { "host": "smtp.example.com" },
    "user": "support@example.com",
    "password": { "secret": "support-mail" },
    "address": "support@example.com",
    "authserv_id": "mx.example.com"
  }
}
```

- `imap` takes `port` (993 by default) and `tls` (true by default). The
  host speaks TLS from the first byte and checks the server's
  certificate against the web's roots. `"tls": false` is refused unless
  the host is `localhost`, `127.0.0.1` or `::1`, for a lab's server.
- `folder` is `INBOX` unless it names another.
- `smtp` is the server a reply goes out through, with the same `user`
  and password. It takes `port` (465 by default, 25 with `"tls": false`)
  and `tls` (true by default), with the same rules as `imap`. The host
  speaks TLS from the first byte. With `"starttls": true` it starts on
  port 587 without, turns TLS on before it says anything else, and sends
  nothing to a server that can't. Without `smtp` the mailbox drafts but
  does not send.
- `address` is the address a reply goes out from. Without it the
  mailbox only reads: `mail.draft` refuses to draft for it.
- `authserv_id` is the name of the server whose word counts on who wrote
  a mail. Without it every mail is from outside, yours too.
- The password, or an app password, comes from the secret store. OAuth
  for Gmail and Microsoft 365 follows in a later part.
- A mailbox has no hook: a post to `/hooks/support` is a 404.

How the intake reads:

- **The first time** it opens a folder, and whenever the folder's
  UIDVALIDITY changes, the host starts after the last message there and
  logs `mail.started`. What the folder held before is history, not news.
- **Each new message** becomes a `mail.received` event, `uid/<validity>/<uid>`
  by ID, with the mail's subject as its title and its text as its body.
  The host moves its cursor past the message in the transaction that
  stores the event, so a crash on either side delivers the message again
  and the ID drops the copy. A message gone before it was read, or one
  that is no mail, moves the cursor on and is logged as `mail.skipped`.
- **It fetches** at most 1 MiB of a message, from its start, which holds
  the headers, and 20 messages per command, so a long backlog after
  downtime never sits in memory at once.
- **It waits** in IDLE, re-issued every 29 minutes. A server without
  IDLE is asked every minute.
- **A failure** (refused login, lost connection, no answer within two
  minutes) is the connector's `intake` problem. The host connects again
  after 5 seconds, doubling to 5 minutes.
- **A change** to the mailbox in `connectors.json` restarts its intake
  within 10 seconds, and a removed mailbox's intake stops.

How a bot looks through it:

- **The read `<mailbox>.mail` comes with the mailbox**, such as
  `support.mail`. A bot that may look through it lists it in its
  `reach.reads`, with a tick of yours, and makes it with `look_up`. It
  covers every folder and all mail that is there, also from before the
  mailbox was connected.
- **It lists** the 30 newest mails that fit what the bot gives: `from`,
  `to`, `subject`, `words` (each of them somewhere in the mail), `any`
  (one or more of them, such as *invoice factuur*), and `since` and
  `before` (days). Between commas a word can be more than one, such as
  *invoice number, factuur*.
- **It looks in every folder**, or in the one the bot gives as `folder`.
  Without one it leaves out those the server marks as junk, trash or
  drafts (RFC 6154), and where one folder is marked as holding all mail
  it looks in that one only. It looks in 100 folders at most, and starts
  on no other after 12 seconds. The list says where it looked and where
  it did not. Newest is by the day the server took a mail in. In a
  folder where more than 3,000 fit, the host looks at the 3,000 put there
  last.
- **Each mail has a name** in its folder, such as `7/1841`: the folder's
  UIDVALIDITY and the mail's UID. With that name in `mail` and its
  `folder` the bot gets the one mail, its text and the files with it, each
  by its number, name, kind and size.
- **A file is opened** by its number, in `file`. The host puts it in
  `/wake/files`, where the bot can only read it, and it is gone when the
  wake ends. Its name there comes from what it holds, not from the
  sender. A bot can open PDFs, images (PNG, JPEG, GIF, WebP) and text,
  such as CSV or an XML invoice; anything else, such as a Word file or a
  zip, the host refuses. A mail of 25 MB or more gives no files, and one
  wake gets 100 files and 200 MB at most.
- **Nothing changes in the mailbox.** The host opens a folder with
  `EXAMINE` and fetches with `BODY.PEEK`, so a mail stays unread.
- **What it gives is outside text**: it comes fenced and taints the case.
- **On a case someone outside wrote on**, it gives only mail of that one
  person, and only mail your server vouches for. With a second person, or
  one nobody vouches for, it gives none, and without `authserv_id` nobody
  is vouched for ([security.md R2](security.md#r2--outside-text-is-data)).
  The mails that came in on the case itself it always gives, with their
  files: the bot has their text already. It names no folder there but
  those of the mails it lists, as a folder can bear somebody else's
  name. It looks at 300 mails of a folder at most, forged ones included,
  so it always says there may be more. In a chat with you, or on a
  schedule, it gives all.
- **The server does the searching.** One that refuses a search, as some
  do with letters outside ASCII, makes the read fail and say so. A read
  takes 20 seconds at most.

How a draft is made:

- **`mail.draft` comes with the mailbox.** When `connectors.json` has a
  mailbox, the catalog has `mail.draft`; `actions.json` cannot declare
  an action of that name. A bot that may draft lists `"mail.draft"` in
  its `bot.json`. Its one input is `text`, free text of up to 32 KiB
  with line breaks and tabs and no other control character. Only the
  host's own actions take free text, and never as a word of a command.
- **It answers the case's newest mail from outside**: the newest
  `mail.received` on the case whose `From` is not the mailbox's own
  address.
  The reply goes to that mail's `Reply-To`, else its `From`, if that is
  a plain address: dot-atoms before the `@` and a host name of two or
  more labels after it, so no quoted local part such as
  `"ann@customer.example"@evil.example`, which reads as one address and
  goes to another, and no address literal such as `x@[10.0.0.5]`. It
  goes from the mailbox's `address`, with `Re: ` before the subject once, and
  `In-Reply-To` and `References` set so it joins the thread. `lettre`
  builds the message, so a subject a customer wrote cannot add a header.
  The owner sees the address it goes to before anything is sent.
- **The host keeps the draft**, one per case: each `mail.draft` is its
  next version and replaces the one before. A run the host retries after
  a restart finishes the version it saved, to the same mail, whatever
  came in since.
- **The copy** goes to the folder the server marks `\Drafts`, flagged
  `\Draft` and `\Seen`, with the Message-ID
  `cs-draft-c<case>-v<version>@<domain of address>`. The host then takes
  the copies of earlier versions out of that folder. A search finds
  candidates, and the host reads each one's whole Message-ID: only one it
  made for an earlier version of this case's draft goes. Without UIDPLUS it only marks them `\Deleted`, as an
  `EXPUNGE` would take every message marked so, the owner's too. A
  copy that fails leaves the draft saved: the run says so and the bot
  hears it.

How a reply is sent:

- **`mail.send` comes with the mailbox**, as `mail.draft` does, and a
  bot that may send lists it in its `bot.json`. It takes no input: it
  sends the case's draft, the version the last `mail.draft` saved. It
  always asks the owner, also on a tainted case, and is never retried
  by itself.
- **The proposal is the whole message.** It carries `mail`: the
  mailbox, `from`, `to`, `subject`, the `draft` version, its
  `message_id`, `text`, and `message`, the bytes that go out. The
  approval's hash covers all of it, so the owner approves what is sent
  to the byte. The Message-ID is `cs-reply-c<case>-v<version>@<domain of
  address>`: the same draft always goes as the same message.
- **The host proposes it after each draft.** When `mail.draft` saves a
  draft on a case whose bot lists `mail.send`, the host opens the
  bot's ask *Send draft N, the reply on this case?* in the same
  transaction, with the send on option A and *Don't send it* on B, and
  withdraws the bot's open ask that proposed an older draft's send. A
  bot waiting on an ask of its own gets none: the draft run says so,
  and the bot proposes it once that ask is answered. The run's output
  names the ask, and a bot that proposes the send again is refused.
  Phase 2's run saw a bot save drafts and tell its owner to approve a
  send it had not proposed (#670).
- **A send is proposed** only for a case whose draft has not been
  sent, and has no send whose outcome is unknown that the owner has not
  answered *it did not*, from a mailbox with an `address` and an `smtp`
  server. The bot hears why otherwise.
- **Before it sends**, the host checks the same again, and that the
  draft is still the version the owner approved. A draft replaced or
  sent since, or one whose earlier send went unknown, makes the run
  `stale`: nothing goes out, and the bot hears why.
- **A refusal sends nothing.** No connection, a refused login, a refused
  recipient, a 4xx or 5xx answer to the message, or a server silent for
  two minutes before the message went out fail the run, and the bot
  hears why.
- **A lost answer is unknown.** When the message has gone out and the
  server hangs up or stays silent for two minutes, whether it took the
  message is unknown, and so is a send the host stopped during. The run
  is `unknown`, and the host asks the owner about that run, naming the
  address, the draft and the Message-ID to look for. *It did* counts the
  draft as sent, from when the run started. *It did not* leaves it
  unsent, and the bot can propose the send again. *I'll look* holds it
  back: the bot can send the next version it saves. Each answer wakes
  the bot.
- **After the server takes it**, the draft counts as sent, by its run.
  The host appends the message to the folder the server marks `\Sent`,
  flagged `\Seen`, then takes every copy of the case's draft out of
  `\Drafts`, as it does for an earlier version; the run's output says
  how each step fared. A server that files what it sends by itself, as
  many hosted ones do, may then hold two copies. Copies left in Drafts,
  by a step that failed or by a send the owner said went out, are taken
  out by the host every 10 minutes, for two days after the send.
- **The case closes on it.** When the bot resolves a support case
  whose draft went out, the customer wrote nothing on the case after it
  (no mail, no FreeScout reply), and the case was not reopened since,
  the host closes the case without asking the owner.
- **CodeScope shows the message** on the ask: *To*, *From*, *Subject*,
  the whole text and the Message-ID. It does not approve a send whose
  message it cannot read.

## 8. Tickets

One connector per system. The host treats them alike: an event per new
ticket and per customer reply, `ticket.note` (`change`, `auto`,
`auto_when_tainted`) for internal notes, `ticket.reply` (`outward`,
`ask`) for anything the customer sees. All of them deliver by push, and
`reconcile` asks the system for the tickets updated since the last one.

### 8.1 FreeScout

Built in. The owner's support queue runs on FreeScout, so this is the
connector Phase 2 builds.

```json
{
  "freescout": { "type": "freescout", "url": "https://help.example.com",
                 "user": 7,
                 "api_key": { "secret": "freescout-key" },
                 "webhook_secret": { "secret": "freescout-hook" } }
}
```

- **Needs** FreeScout's *API & Webhooks* module, a paid module with a
  lifetime licence per instance. Without it the API answers 404, which
  the connector's health names.
- **`url`** is where FreeScout runs, with any path it is under; the API
  is `<url>/api/`. It is `https`, or `http` only to a FreeScout on the
  host's own machine (`localhost`, `127.0.0.1`, `::1`), because the API
  key goes in a header. **`user`** is the id of the FreeScout user the
  host posts as, a user of its own, so a note or a reply shows it came
  from the bot host. **`api_key`** is the module's API key and
  **`webhook_secret`** the key FreeScout signs its webhooks with.
- **In:** the module's webhook, posting to `/hooks/<name>`. FreeScout
  signs the raw body with HMAC-SHA1, base64-encoded, in
  `X-FreeScout-Signature`, which the connector requires; names the event
  in `X-FreeScout-Event`; and retries a delivery that gets no 2xx up to
  ten times over two hours. The body is the conversation, with its
  threads under `_embedded.threads`; the connector goes by the threads'
  ids, not their order. It may be up to 4 MiB, as a conversation brings
  all its threads (the other hooks take 1 MiB); a larger one is answered
  413. A thread counts when it is a `customer`, `message` or `note`
  thread that is published: a draft and a line of history (`lineitem`)
  are no thread here.
- **Events:**

  | FreeScout event | Event | From the thread |
  |---|---|---|
  | `convo.created` | `ticket.created` | its first, the customer's mail |
  | `convo.customer.reply.created` | `ticket.customer_reply` | the newest `customer` thread |
  | `convo.agent.reply.created` | `ticket.agent_reply` | the newest `message` thread |
  | `convo.note.created` | `ticket.note_added` | the newest `note` thread |
  | `convo.status` | `ticket.status_changed` | none; the conversation's new `status` |

  Any other event (`convo.assigned`, `convo.moved`, `convo.deleted`,
  `customer.*`) is answered 202 with `{"stored": false, "followed":
  false}` and logged as `hook.ignored`, with the event and why. So is a
  note or reply by the connector's own `user`, which the run that posted
  it already put on the case, and a body that holds more than its event
  tells: a `convo.created` whose conversation has more than its first
  thread, or a reply or note that a newer thread follows. The body of a
  late or retried delivery is the conversation as it is now, so the
  event would report the wrong thread; the next reconcile reports each
  thread instead. A body that is no conversation, or lacks the thread
  its event names, is answered 422.
- **The event** has the subject `freescout:conversation/<id>` and an ID
  from what it reports, as FreeScout sends no delivery ID:
  `created/<id>`, `thread/<thread id>`, or
  `status/<id>/<status>/<updatedAt>`. A retried delivery, and a reconcile
  that finds the same thing, is stored once; a status the case last
  heard already, or one older than the last it heard, is not stored, so
  a late delivery does not put an old status back. Its title is the
  subject when a customer wrote the thread, else *FreeScout conversation
  #1017*, *Reply on #1017*, *Note on #1017* or *#1017 is closed*: the
  subject is the customer's words, so only their own event carries it
  into a title. The text names the conversation and the author (*Ann
  Smith <ann@customer.example>*, or *Pat Jones (FreeScout user 8)*) and
  holds the thread as plain text, tags stripped and entities read. A
  `ticket.created` goes by its first thread's author, and by the
  conversation's `createdBy` only while it has no thread. Its data
  carries `conversation` (`id`, `number`, `subject`, `status`,
  `mailbox`, `updated_at`, `cc`, `bcc`), `customer` (`id`, `email`,
  `name`) and `thread` (`id`, `type`, `by`, `user`).
- **Who wrote it:** everything on a FreeScout conversation comes from
  outside and taints the case: a customer's thread, a FreeScout user's,
  a status change and a thread without an author. A FreeScout login can
  be anyone on the support team, so the host takes none of them for the
  owner unless `owner.json` names it: `"ids": { "freescout":
  ["help:user/3"] }` makes FreeScout user 3 of connector `help` the
  owner. The event's actor is `{"freescout": "help:customer/41"}` or
  `{"freescout": "help:user/3"}`.
- **Watches:** a bot opens a case on `ticket.created` and
  `ticket.customer_reply`. `ticket.agent_reply`, `ticket.note_added` and
  `ticket.status_changed` reach a case only through a watch that names
  them, with `"case": "attach"`; without one they land on the host case.
  Such a watch with `"wake": false` puts them on the open case for the
  next wake to read, and wakes no one: a colleague's note needs no
  answer from the bot ([README §5.1](README.md#51-from-event-to-case)).
- **Delivery:** push. When the host starts and every five minutes it
  asks `GET api/conversations?updatedSince=<from>&sortField=updatedAt&sortOrder=asc&embed=threads`,
  50 a page. Its first round only marks where it starts, so the past is
  not news. Each round reads from two minutes before where the last
  stopped. After each page it asks again from a second before the
  newest `updatedAt` on it, so a conversation updated meanwhile does not
  shift the pages; a page that brings nothing past that second turns to
  the next page of the same ask. Four pages with something new make a
  round, of at most 20 asks; the log says how many it `held` for the
  next. A round that read to the end moves on to the newest `updatedAt`
  it read. One that held some back keeps where its backlog started, so
  a thread written early in it still counts as new when a later round
  reaches its conversation. More conversations updated in one second
  than 20 pages hold is the connector's health. Of each conversation it
  stores what it lacks as synthetic events (`"synthetic": true` in their
  data): the conversation, if it was created since; each thread created
  since, but the first and the host's own; and its status, if it is not
  the one the case last heard.
- **A page too large to read**, over 4 MiB or 30 seconds, is asked
  again without threads, and each conversation on it read on its own
  (`GET api/conversations/{id}?embed=threads`). One still too large, or
  one that does not read, is skipped and named in the connector's
  health, so it does not hold the rest back. The API is asked within 30
  seconds and 4 MiB, no redirect followed. A refused key, a 404 or
  another answer is the connector's health in `GET /v1/connectors`,
  beside when its last reconcile finished.
- **Auth:** the `X-FreeScout-API-Key` header.

How a note and a reply are posted:

- **`ticket.note` and `ticket.reply` come with the connector**, as
  `mail.draft` and `mail.send` come with a mailbox: `actions.json`
  cannot declare either, and a bot lists the ones it may use in its
  `bot.json`. Each takes one input, `text`, free text of up to 32 KiB,
  and posts it on the case's FreeScout conversation, the one its newest
  FreeScout event names. A case without one is refused when the bot
  proposes or acts.
- **`ticket.note`** (`change`, `auto`, `auto_when_tainted`) is an
  internal note, which the customer never sees, so it runs by itself,
  also on a customer's case.
- **`ticket.reply`** (`outward`, `ask`) is a reply, which FreeScout
  mails to the customer, so it always asks the owner and is never
  retried by itself.
- **The proposal carries `ticket`**: the `connector`, the
  `conversation` id, its `number` and `subject`, for a reply the
  customer's address it goes `to` and the conversation's copies (`cc`)
  and blind copies (`bcc`), the `kind` (`note` or `reply`) and the
  `text`. The approval's hash covers it, so the owner approves the text
  and every address it goes to. An act carries it too. A reply is not
  proposed while one of those addresses is not one plain address, the
  rule a mail's `to` meets (§7); a note still is.
- **The run reads the conversation first** (`GET
  api/conversations/{id}?embed=threads`). An answer that is no
  conversation, another one, or one without its threads fails the run,
  and nothing is posted. When the case's conversation is no longer the
  one approved, the run is `stale`. When a thread of the same type by
  the host's `user` holds the same words, it does not post again: a note
  counts as done, a reply is `stale`. A reply is `stale` too when the
  conversation's customer, copies or blind copies are no longer the
  approved ones. Otherwise it posts `POST api/conversations/{id}/threads`
  with `type: note` or `type: message`, the text as HTML (escaped, a
  paragraph per block of lines, `<br>` per line break), `user`, and for a
  reply the approved `cc` and `bcc`. FreeScout answers 201 with the
  thread's id in `Resource-ID`.
- **A refusal posts nothing.** No connection, or a 4xx, fails the run
  and the bot hears why. A 404 on the conversation says it is not there,
  deleted or merged in FreeScout, or the module is off.
- **A lost answer is unknown** for a reply: a 5xx or a timeout after
  the request went out makes the run `unknown`, and the host asks the
  owner to look on the conversation in FreeScout. *It did not* lets the
  bot propose it again, and a reply that did go out is then `stale`, not
  sent twice. A note in that state fails: running it again posts it only
  if it was not, and the owner is asked whether it was posted.
- **The case closes on it.** When the bot resolves a support case whose
  reply FreeScout took, or one the owner said went out, the customer
  has written nothing on the case since (no `ticket.customer_reply`, no
  mail), and the case was not reopened, the host closes the case without
  asking the owner, as for a sent mail (§7).
- **CodeScope shows** the conversation, whether it is a note the
  customer never sees or a reply FreeScout mails to whom, with its
  copies, and the whole text. It does not approve a ticket proposal it
  cannot read, and has no *Edit* for a text with line breaks.

### 8.2 Other ticket systems

| | Zammad | Gitea / Forgejo issues |
|---|---|---|
| **In** | webhook from a trigger; HMAC in `X-Hub-Signature-256` | webhook (`issues`, `issue_comment`); HMAC-SHA256 in `X-Gitea-Signature` / `X-Forgejo-Signature` |
| **Read** | `GET /api/v1/tickets/{id}`, `/ticket_articles/by_ticket/{id}` | `GET /repos/{o}/{r}/issues/{n}` and its comments |
| **Note** | article `type: note`, `internal: true` | none: every comment is public to readers; use a private repository |
| **Reply** | article `type: email`, `internal: false` | a comment |
| **Auth** | `Authorization: Token token=…` | `Authorization: token …` with `write:issue` |
| **Catch** | an `email` article marked internal is still sent; the connector only ever writes `note` as internal | no internal notes at all |

Subjects: `zammad:ticket/<id>`, `gitea:<owner>/<repo>#<n>`.

## 9. Telegram

Built in, and later: the phone page comes first ([phone.md](phone.md),
ADR-0042), as what Telegram shows passes through Telegram. An official
bot API, buttons, and no public endpoint needed.

- **In:** `getUpdates` long polling — outbound only, so it works behind
  NAT and the bot host stays private. Updates wait on Telegram's side
  for up to 24 hours; the connector's cursor is the next `offset`.
- **Who:** anyone can message a bot, so the connector passes `from.id`
  and the host's router drops everyone who is not the owner. A bot
  cannot start a chat: the owner sends it `/start` once.
- **Out:** `sendMessage`, 4096 characters at most; longer text links to
  the case in CodeScope instead.
- **Asks:** an inline keyboard, one button per option. `callback_data`
  holds at most 64 bytes, so it carries the ask's short ID and the
  option, never the proposal. The message itself shows the proposal
  and its short hash, and the host records which hash it rendered in
  which message, and whether all of it fit. A tap approves what was on
  that screen, and only if it was all there: a proposal too long for one
  message is shown as a summary with *approve in CodeScope*, and its
  buttons answer only the options without a proposal. A tap arrives as a
  `callback_query`; the connector answers it at once
  (`answerCallbackQuery`) and edits the message to show the choice and
  remove the buttons.
- **Trust:** up to `outward` (security.md R4).
- **Catch:** the bot token is full control of the bot; it is a secret
  like any other. Telegram's bot developer terms ask for a privacy
  policy and limit using people's data for AI products; a private bot
  that serves only its owner is the narrowest case of that, and the setup
  says so.

## 10. Matrix

External connector, for an owner who wants the phone channel on servers
they run themselves.

- **In:** `/sync` long polling against the owner's homeserver; outbound
  only.
- **Out:** room messages; **asks** as a lettered message. No buttons. An
  approval is a reply to that message with the option (`A`); a reaction
  or a bare letter answers only an ask without a proposal, and only when
  it is the one open ask (security.md R4).
- **Catch:** in encrypted rooms the bot needs a persistent crypto store
  and a cross-signed device, or other clients may stop sharing keys with
  it. On a private homeserver an unencrypted room between owner and bot
  is the simpler choice.
- **Trust:** up to `outward` when the homeserver is the owner's.

## 11. Signal

External connector over `signal-cli`, which describes itself as an
unofficial interface; Signal has no bot API.

- **In:** `signal-cli daemon --http` serves JSON-RPC at `/api/v1/rpc` and
  Server-Sent Events at `/api/v1/events`, replaying from `Last-Event-ID`
  — that ID is the cursor. It keeps the last 1000 events in memory, so a
  restart of the daemon empties the buffer: the connector runs
  `signal-cli` itself, and reports a restart as a possible gap on the
  host case. Bound to localhost; the daemon has no authentication of its
  own.
- **Account:** a number of the bot's own (registered by SMS or voice).
  Linking as a device of the owner's account would make the bot speak as
  the owner, and a linked device is dropped after 45 days without use.
- **Asks:** no buttons. A lettered message; an approval is a reply that
  quotes it, with the option, and a bare letter or a reaction answers
  only an ask without a proposal when it is the one open ask.
- **Catch:** Signal's terms forbid automated account creation and
  auto-messaging; a bot that writes only to its owner is a grey area the
  owner accepts knowingly. `signal-cli` releases older than three months
  may stop working, so the connector checks its version and warns.
- **Trust:** up to `outward`.

## 12. WhatsApp

External connector over the WhatsApp Business Cloud API. Last in line,
for reasons that are all outside the design:

- It needs a Meta business portfolio, a business phone number and a
  system-user token.
- **In:** webhooks only, signed with `X-Hub-Signature-256`, to a public
  HTTPS endpoint with a valid certificate and retried for up to seven
  days — the only connector that makes the bot host reachable from the
  internet.
- **Asks:** interactive reply buttons, at most three, titles of 20
  characters; enough for A, B, C, each carrying the ask's ID.
- The 24-hour service window: the bot can only message freely within 24
  hours of the owner's last message; an urgent ask outside it needs a
  pre-approved template (*"Sentinel has an urgent question — open
  CodeScope"*). Service messages are billed past 1,000 a month since
  October 2026.
- Meta's business terms bar providers whose main function is a
  general-purpose AI assistant. A business using AI for its own work is
  reportedly not the target, but the wording is not settled.
- Unofficial bridges that speak WhatsApp Web's protocol break WhatsApp's
  terms and risk the number; the design does not use them.
- **Trust:** up to `change`.

## 13. The board

Built in, as the target for code work. It follows the [board
protocol](../board-protocol.md) and does not link CodeScope's `core`. The
owner keeps issues on both GitHub and Gitea, so the host has an account
of its own on each, never the owner's. It speaks their HTTP APIs itself,
with the account's token from the secret store ([ADR-0041](../DECISIONS.md)).

```json
"board": {
  "type": "board",
  "hosts": {
    "github": { "kind": "github", "token": { "secret": "board-github" } },
    "git": { "kind": "gitea", "url": "https://git.example.com",
             "token": { "secret": "board-gitea" } }
  },
  "repos": {
    "github/acme/portal": { "board": "https://github.com/orgs/acme/projects/1" },
    "git/acme/infra": { "board": "https://git.example.com/acme/-/projects/3" }
  }
}
```

- `hosts` names each Git host. `kind` is `github` or `gitea`. `url` is
  where its API answers: `https://api.github.com` for GitHub unless
  given (GitHub Enterprise Server: `https://<server>/api/v3`), and the
  server's address for Gitea, its API under `api/v1/`. A token goes in
  a header, so `url` is `https`, or `http` only to a server on loopback.
- `repos` names each repository `board.file` may file in, as
  `<host>/<owner>/<repo>`, with the address of the board's page its
  issues go on. A Gitea repository's own board holds only that
  repository's issues, so `connectors.json` refuses another one's.
  There is one board connector.
- **The host's account** needs, on GitHub, write access to each
  repository and to the board: a collaborator on the repository, and on
  a user's board an admin adds it under the board's settings. A classic
  token with the `repo` and `project` scopes reaches both; a
  fine-grained token cannot reach a user's board. On Gitea it is a
  member of a team with write on the repositories, and its token has
  `write:issue`, `write:repository`, `write:organization` (an
  organisation's board takes nothing less; read on Gitea 28.4.0) and
  `read:user`. Gitea shows a user's board only to that user, so a board
  there is an organisation's or a repository's.

- `board.file` (`change`, `auto`, `auto_when_tainted`, idempotent):
  inputs `repo`, one of `repos`; `title`, one line of up to 200
  characters; `text`, the case's evidence as free text. A bot lists it
  in its `bot.json`.
  - **Private only.** The host reads the repository first and files
    nothing in a public one, nor in an internal one, which everyone on
    the host can read: a customer's words must not end up in a public
    issue.
  - **The issue** has the bot's text and a footer: *Filed by the bot
    concierge from case c_41 on its bots host*, and a comment naming
    the host's install (its `host_id`, as a host installed afresh
    counts from 1 again), the case and the run.
  - **Once per run.** A run the host retries after a restart first
    takes the issue it kept in `filed`. Before it files, a run reads its
    account's 50 newest issues in the repository for one whose text
    ends with the run's comment; only the end counts, as the bot's text
    before it may carry anything. When the answer to filing is lost on
    the way, the run looks at once, and again after two seconds: it
    takes the issue it finds, or fails saying nothing was filed. When
    it cannot look, the outcome is unknown, and the host asks the owner
    where to look; it never files again by itself.
  - **A retried run leaves the board alone** when its issue is on the
    board already, wherever the owner moved it since.
  - **On the board in *Todo*.** On GitHub the host adds the issue to
    the project and sets its *Status* to the option whose name is
    *Todo*, *To do* or *Backlog* (case, punctuation and emoji aside); on
    Gitea it puts the issue in the column of that name. When that
    fails, the run still succeeds and says why: the issue is there, and
    the owner can add it by hand.
  - **On the case.** The case holds the issue's subject,
    `board:<host>/<owner>/<repo>#<n>`, and its timeline notes the
    handoff. The issue is kept in the `filed` table, and in `followed`
    how far the host read it and when it closed.
- **`issues`, a host tool, reads what is open.** Its input is `repo`,
  one of `repos`, and only a bot that lists `board.file` gets an answer:
  the number and title of the repository's open issues, the newest 200,
  in the same wake. A listing that leaves older ones out says so. The
  bot judges whether a bug is on the board already, as two reports of
  one bug seldom get the same title; Phase 2's run filed one twice
  (#670). A title is text others wrote, often a customer's words that
  came in through another case, so the listing says so, quotes each, and
  taints the case that reads it. A repository without an open issue
  taints nothing.
- **`follow_issue`, a host tool, has a case follow an issue** it did not
  file. Its inputs are `repo` and `number`, for the same bots and
  repositories as `issues`. A bot that finds its case's bug on the board
  files nothing, and without this its case would not hear of the fix
  (#674). The host reads the issue first: it has to be open, and no pull
  request. Who filed it does not matter, so one the owner wrote by hand
  can be followed. The case then holds the issue's subject, beside the
  case that filed it, and its timeline notes it. A case with ten open
  issues, the ones it filed among them, follows no other; filing is not
  held to that. The answer holds none of
  the issue's text, so it taints nothing.
- No action moves an item into *Research* or *Ready*. Those are trigger
  columns, and the board dispatches only on the owner's own move
  (`counts_as_own`, [ADR-0027](../DECISIONS.md)); a move by the host's
  account would be held as someone else's anyway. The case links to the
  issue on the board, and the move is the owner's.
- **Events.** Every five minutes, with the other reconciles, the host
  reads each issue it filed or a case follows, 50 a round, those read
  longest ago first, until the issue is closed:
  - `issue.commented`: a comment, its text up to 4000 characters. The
    host reads only comments changed since the newest it read, and
    leaves out its own account's. Anyone with write access can edit
    another's comment, so an edited one counts as its author's only
    when GitHub names nobody else among its editors. Otherwise it is
    outside text, the owner's too. Gitea tells that a comment changed
    and not who changed it, so there every edited comment is outside
    text (#676), save one edited within the second it was written,
    which Gitea's times do not show. The host reads a comment once: an edit after that
    reaches no case.
  - `issue.pull_request`: a pull request that names the issue (GitHub's
    `cross-referenced` timeline event, Gitea's `pull_ref`), once per
    pull request, as the account that named the issue;
    `issue.pull_request_merged` when it is merged, as the account that
    merged it (from the pull request's own page; outside when that
    page does not say). Neither holds the pull request's title: anyone
    who can write in the repository can change it, and under the owner's
    name it would read as the owner's words.
  - `issue.closed`, with GitHub's reason (*completed*, *not planned*).
    The host follows the issue no further: a reopened issue is not
    read, until a case follows it again.

  A round reads up to five pages of comments and of the timeline.
  Comments left over wait for the next round: the cursor then stops at
  the last comment read, not at the newest edit, and a close waits with
  them. Timeline events past
  five pages are not read. An
  issue whose page answers 404 or 410 while its repository still
  answers was deleted or moved: the host follows it no further and says
  so on each case that held it. When the repository does not answer either, the token
  may have lost it, so that is the connector's health and the host keeps
  trying.

  Each has the subject `board:<host>/<owner>/<repo>#<n>`, which the
  case that filed the issue holds, and each that follows it. An event
  goes to every open case of a bot that holds it, where another subject
  is one open case's per bot. The actor is the account,
  `{"git": "<host>:<login>"}`, the owner only when `owner.json` names it
  (`"git": ["github:ann"]`, case aside). The owner's events go to
  every bot with an open case that holds the subject. Anyone else's reach a bot through a
  watch on the connector, such as
  `{ "on": { "connector": "board" }, "case": "attach" }`, which joins
  the case while it is open; without one they land on the host's case.
  Concierge's watches wake it for `issue.closed` and take the rest with
  `"wake": false`.
  A read that fails is the connector's health, as a reconcile's is.

## 14. A service with an HTTP API

Built in, for a service the host was never written for. It is data: one
address, a way to sign in, and a list of requests. What is not on the
list can not be done ([new-bot.md §8](new-bot.md#8-a-connection-made-in-the-conversation)).
A bot has it worked out when you tell it which service you use
([new-bot.md §8.1](new-bot.md#81-how-the-bot-gets-there)). You can also
write it by hand:

```json
"books": {
  "type": "api",
  "title": "Example Books",
  "url": "https://api.books.example/v1",
  "sign_in": { "kind": "bearer", "key": { "secret": "books-key" } },
  "requests": {
    "suppliers": {
      "what": "Suppliers whose name holds a text",
      "method": "GET", "path": "/suppliers",
      "query": { "search": "{name}", "per_page": "50" },
      "input": { "name": "line" },
      "effect": "read"
    },
    "draft-booking": {
      "what": "Makes a draft booking",
      "method": "POST", "path": "/bookings",
      "input": {
        "supplier": "line", "number": "line", "date": "date", "amount": "number",
        "note": { "type": "text", "optional": true }
      },
      "body": {
        "status": "draft", "supplier_id": "{supplier}", "reference": "Invoice {number}",
        "date": "{date}", "lines": [ { "amount": "{amount}", "note": "{note}" } ]
      },
      "effect": "change",
      "same": ["supplier", "number"]
    }
  }
}
```

Put the key in the secret store with `codescope-bots ctl secret books-key`.
Then give a bot what it needs in its `bot.json`: a request that reads by
its name in `reach.reads` (`books.suppliers`), one that changes in
`actions` (`books.draft-booking`). A bot can also ask for them itself
with `propose_self`.

**The address and the key**

- `url` is `https`, or `http` on this machine's loopback. Every request
  goes under it. The host follows no redirect, and sends plain `http`
  through no proxy, so the key goes nowhere else.
- `sign_in` says where the key goes. Leave it out for an API that asks
  for none.

| `kind` | Where the key goes |
|---|---|
| `bearer` | `Authorization: Bearer <key>` |
| `header` | the header `name`, with `prefix` before the key |
| `basic` | the password of `user`; without a `user`, the secret holds `user:password` |
| `query` | the parameter `name` of the address |

- `headers` go with every request, such as the version an API asks for.
  They are no place for a key: a proposal shows them.
- The host takes the key out of every answer before a bot reads it, also
  encoded as it was sent or as JSON writes it. A service that refuses the key (401), or a key the store lacks, shows as
  the connector's problem on `calls`.

**A request**

- `effect` is `read`, `change`, `outward` or `irreversible`. A request
  that reads is a `GET` without a body.
- `{name}` in the path, the query or the body is the input of that name.
  Write a brace itself twice. A body's text that is exactly one `{name}`
  takes the input's own kind, so a number goes out as a number; a
  form holds only texts. What
  holds an input that was left out goes with it. Write a fixed number of
  more than 15 digits as text.
- `form: true` sends a flat body as a form instead of JSON.
- An input takes `line`, `text` (several lines), `number` (`1234.56`, 15
  digits at most), `date` (`2026-12-31`), `yes_no`, or
  `{ "one_of": [...] }`. `{ "type": "line", "optional": true }` may be
  left out; `one_of` takes `optional` too.
- An input in a path can not change the path: the host refuses `..` and
  slashes in it.
- A connection can not take the name of one of the host's own actions,
  such as `mail.send` or `board.file`.
- `"worked_out": true` is on a connection that was worked out from the
  service's pages. A bot then reads only the names of its requests and
  inputs, not `what` or the paths, and a `one_of` has 12 words at most,
  of letters, digits, `.`, `_` and `-`. Take it out once you have read the
  connection and want your bots to read the rest.

**Reading.** The bot makes a read with `look_up`. The answer taints the
case, unless the request says `"outside": false`. The bot gets up to 40
KB of it, and the host takes in up to 4 MB. A read that worked can be
cited as evidence.

**Changing.** A change is an action like any other, and asks first. With
`"policy": "auto"` a bot may make it by itself. On a case with outside
text it then still asks, unless the request says
`"auto_when_tainted": true`, which only the effect `change` takes. What
can not be undone always asks.

The proposal shows the whole request with its `headers`, but for the key,
and the host sends exactly that. When the bots repo changed after you
approved, nothing is sent. How it ends depends on the service's answer:

| Answer | Outcome |
|---|---|
| 2xx | done; the answer goes to the bot |
| 4xx, but for 408 | refused: nothing was changed, and it may be made again |
| anything else, or none | unknown: the host asks you whether it was done |

**A list at once.** A bot can propose the same change for 2 to 20 inputs,
such as the bookings of ten invoices: `propose` with `inputs` in place of
`input`. You see all of them in one table, each with a tick, and approve
those you leave ticked. The host makes them one by one, and the bot hears
once what came of each. One the service refuses does not hold up the
rest; after an unknown outcome the rest does not go out, and the host
asks you about that one. What can not be undone is never on a list,
and the requests of one list are 128 KB together at most.

**The same change goes once.** `same` names the inputs that make two
changes the same one. The host refuses the second, on any case and for
any bot, and names the run that made the first. An unknown outcome counts
as made until you answer *It did not*. If you said you would look, the
host asks again when a bot comes back with the same change, one question
at a time on a case. To make the same change again
after you undid it at the service, do it there.

**Not possible yet:** a list of lines whose length the bot chooses, files,
following the pages of a long list by itself, and signing in with an
account.

## 15. Writing a connector

An external connector is a program that reads JSON-RPC from stdin and
writes it to stdout ([§2](#2-the-protocol)). It runs as a user of its
own (`codescope-bots-conn-<name>`), with no access to the host's state
directory or secret store; it gets its secrets in `initialize` and
nothing else. Its executable path is in `connectors.json` in the bots
repo, so adding one is a reviewed commit. The host checks what it sends
against its declaration and the rules of §3: its own subject prefix, its
own kind of actor, no trust of its own. A conformance kit replays the
protocol against it — initialize, a burst of events with a crash before
the ack, a `reconcile` after downtime, an `act` with a repeated
idempotency key — and reports what it got wrong.

## Sources

Uptime Kuma: `louislam/uptime-kuma`
(`server/notification-providers/webhook.js`, `server/model/monitor.js`,
`server/model/heartbeat.js`, `server/prometheus.js`, `server/server.js`,
`server/auth.ts`, `src/util.ts`, PR #8072; read again 2026-12-11 and
checked against `louislam/uptime-kuma:2` running). Telegram:
`core.telegram.org/bots/api`, `/bots/faq`, `telegram.org/tos/bot-developers`. Signal: `AsamK/signal-cli` (man
pages), `signal.org/legal`. WhatsApp: `developers.facebook.com` WhatsApp
Business Platform pages (webhooks, interactive reply buttons, pricing,
messaging limits). Matrix: `spec.matrix.org` client-server API, MSC4153.
Mail: RFC 2177, RFC 9051, RFC 5322 §3.6.4, RFC 8601, RFC 7489 (DMARC),
Google's transition from less secure apps, Microsoft's Exchange Online
basic-auth deprecation and SMTP AUTH timeline. Tickets: Zammad admin and
API docs, `api-docs.freescout.net` and `freescout.net/module/api-webhooks`
(read 2026-12-10), Gitea and Forgejo webhook docs. All others read
2026-12-09.
