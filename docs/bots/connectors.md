# Bots — connectors

A connector joins one outside service to the bot host. It brings events
in and offers actions out, and when people talk to bots through it, it
is also a channel. Everything the owner wants to plug in — a monitor, a
mailbox, a ticket queue, a messenger — is a connector, and all of them
speak the same protocol.

## 1. What a connector declares

When the host starts a connector, the connector says what it is:

```json
{
  "name": "kuma",
  "version": "1.0.0",
  "protocol": 1,
  "events": [ "monitor.down", "monitor.up", "monitor.cert_expiring" ],
  "actions": [
    { "id": "kuma.pause", "effect": "change",
      "input": { "monitor": "integer", "minutes": "integer" } }
  ],
  "probes": [ "monitor.status" ],
  "channel": null,
  "config_schema": { "url": "string", "api_key": { "secret": true } }
}
```

- **events**: the kinds it can report; watches match on them.
- **actions**: what it can do, each with an effect class
  ([security.md R3](security.md#r3--hands-are-the-hosts)); policies for
  them live in `actions.json`, not in the connector.
- **probes**: read-only checks the host can run to verify an action held
  (`monitor.status` answers *up* or *down* for a monitor).
- **channel**: when people talk through it, how — `{"threads": true,
  "buttons": true, "max_text": 4096, "trust": "change"}`.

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
| → host | `event {id, kind, subject, actor, occurred_at, title, body, data, cursor}` | a notification, one per event |
| host → | `ack {cursor}` | the host has stored everything up to here |
| host → | `act {action, input, idempotency_key}` | → `{ok, result, evidence}` |
| host → | `send {conversation, text, buttons?, reply_to?}` | a channel message → `{message_ref}` |
| host → | `probe {probe, input}` | → `{measured: true, value}` or `{measured: false, why}` |
| host → | `health` | → `{ok, detail, lag}` |
| host → | `shutdown` | finish, flush, exit |

Secrets reach a connector only in `initialize`, never on its command
line or in its environment. Its stderr is captured into the host's log
with secret-shaped strings redacted.

## 3. Delivery and subjects

- **At least once, never lost.** A connector keeps its own position in
  the outside service — an IMAP UID, a Telegram `update_id`, a ticket's
  last-seen timestamp — and advances it only when the host acks. A crash
  on either side re-delivers; the host drops duplicates on
  `(connector, id)`.
- **Idempotent outward.** Every `act` and `send` carries an idempotency
  key the host recorded as intent first. A connector whose service
  supports keys passes it on; one that does not records the keys it has
  seen for a day.
- **Subjects** name what an event is about, so the host can find its
  case: `kuma:monitor/12`, `mail:thread/<root Message-ID>`,
  `zammad:ticket/481`, `telegram:chat/123456789`, `codescope:case/c_41`.
  A connector picks subjects that stay the same for the life of the
  thing.
- **Actors** carry the connector's identity for whoever caused the event
  (`{"telegram": "123456789"}`, `{"email": "a@b.example", "dkim":
  "pass"}`). The host turns that into a person or an outsider; the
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
- **Asks:** buttons; full trust.
- **Catch:** only while CodeScope runs, which is why reach policies move
  urgent asks on to a phone channel.

## 5. Generic webhook

Built in. For anything that can POST JSON: a deploy script, a backup
job, a cron on another machine, a monitoring tool without a connector.

- **In:** `POST /hooks/<name>` with the body as the event's data. The
  hook's config in `connectors.json` maps fields to `kind`, `subject` and
  `title` with JSON pointers.
- **Auth:** an HMAC-SHA256 signature header, a static bearer token, or
  both; a hook without either is refused at start-up.
- **Out:** none. Pair it with a channel.
- **Catch:** whoever has the URL and secret can open cases. Keep hooks on
  the private network.

## 6. Uptime Kuma

Built in. The first connector, because outages are the first job.

- **In:** Kuma's *Webhook* notification, body type JSON, posting to the
  host. Kuma sends on state changes — DOWN after UP, UP after DOWN, a
  first beat that is DOWN, PENDING or MAINTENANCE to DOWN — and repeats
  while a monitor stays down, every *resend interval* beats. The body is
  `{heartbeat, monitor, msg}`:
  - `heartbeat.status`: `0` down, `1` up, `2` pending, `3` maintenance;
    also `monitorID`, `time`, `msg`, `ping`, `duration`, `retries`, and
    on recovery `lastDownTime`.
  - `monitor`: `id`, `name`, `url`, `hostname`, `port`, `type`,
    `interval` — Kuma strips its secrets.
  - Kuma's *Test* button sends `heartbeat` and `monitor` as `null`; the
    connector answers it as a `connector.test` event, not a case.
- **Events:** `monitor.down`, `monitor.up`, `monitor.pending`,
  `monitor.maintenance`. Subject `kuma:monitor/<id>`. Repeats of a down
  monitor fold into the open case.
- **Auth:** Kuma cannot sign a webhook. Its *Additional Headers* option
  sends a static `Authorization: Bearer <secret>`, which the connector
  requires; the receiver listens on the private network only.
- **Probes:** `monitor.status` reads Kuma's Prometheus endpoint
  (`GET /metrics`, an API key as basic auth with an empty user):
  `monitor_status{monitor_id="12"}` is `1` up, `0` down, `2` pending, `3`
  maintenance. That is how the host verifies a fix held.
- **Actions:** none in Kuma 2.x, which has no stable API for changing
  monitors. Kuma 3 (in beta) adds an API with keys and an MCP endpoint;
  pausing a monitor during maintenance becomes an action when that is
  stable.

## 7. Mail

Built in. One connector per mailbox (`support@`, `info@`).

- **In:** IMAP IDLE on the inbox, re-issued every 29 minutes as RFC 2177
  asks; new messages since the last acknowledged UID become events.
  Subject `mail:thread/<root Message-ID>`, from `References` and
  `In-Reply-To`, so a customer's reply joins its case.
- **Identity:** the `Authentication-Results` header decides whether the
  From address may map to a person (DKIM or SPF aligned). Everything
  else is an outsider.
- **Actions:**
  - `mail.draft` (`change`, `auto`): `APPEND`
    to the mailbox with the `\Drafts` special-use attribute, flagged
    `\Draft`, with `In-Reply-To` and `References` set so it threads.
  - `mail.send` (`outward`, `ask`): SMTP, with the same headers; a sent
    copy goes to `\Sent`. The approved bytes are the full message.
- **Auth, as of December 2026:**
  - Own mail server: username and password, or a client certificate.
  - Gmail and Google Workspace: OAuth with SASL `XOAUTH2`, or an app
    password where the account still allows one; plain passwords no
    longer work for IMAP and SMTP.
  - Microsoft 365: OAuth only for IMAP. The device-code flow signs the
    host in once; basic auth for SMTP is off by default for existing
    tenants from the end of December 2026.
- **Catch:** mail is the one channel where the sender is easy to forge,
  hence the DKIM rule and no approvals by mail.

## 8. Tickets

One connector per system. The host treats them alike: an event per new
ticket and per customer reply, `ticket.note` (`change`, `auto`) for
internal notes, `ticket.reply` (`outward`, `ask`) for anything the
customer sees.

| | Zammad | FreeScout | Gitea / Forgejo issues |
|---|---|---|---|
| **In** | webhook from a trigger; HMAC in `X-Hub-Signature-256` | webhook (`convo.created`, `convo.customer.reply.created`, …); HMAC in `X-FreeScout-Signature` | webhook (`issues`, `issue_comment`); HMAC-SHA256 in `X-Gitea-Signature` / `X-Forgejo-Signature` |
| **Read** | `GET /api/v1/tickets/{id}`, `/ticket_articles/by_ticket/{id}` | `GET api/conversations/{id}?embed=threads` | `GET /repos/{o}/{r}/issues/{n}` and its comments |
| **Note** | article `type: note`, `internal: true` | thread `type: note` | none: every comment is public to readers; use a private repository |
| **Reply** | article `type: email`, `internal: false` | thread `type: message` | a comment |
| **Auth** | `Authorization: Token token=…` | `X-FreeScout-API-Key` | `Authorization: token …` with `write:issue` |
| **Catch** | an `email` article marked internal is still sent; the connector only ever writes `note` as internal | the API and webhooks are a paid module | no internal notes at all |

Subjects: `zammad:ticket/<id>`, `freescout:conversation/<id>`,
`gitea:<owner>/<repo>#<n>`.

## 9. Telegram

Built in. The first phone channel: an official bot API, buttons, and no
public endpoint needed.

- **In:** `getUpdates` long polling — outbound only, so it works behind
  NAT and the bot host stays private. Updates wait on Telegram's side
  for up to 24 hours; the connector's cursor is the next `offset`.
- **Who:** anyone can message a bot, so the connector passes `from.id`
  and the host's router drops everyone not in `people.json`. A bot
  cannot start a chat: the owner sends it `/start` once.
- **Out:** `sendMessage`, 4096 characters at most; longer text links to
  the case in CodeScope instead.
- **Asks:** an inline keyboard, one button per option. `callback_data`
  holds at most 64 bytes, so it carries the ask's short ID and the
  option, never the proposal. The message itself shows the proposal
  and its short hash, and the host records which hash it rendered in
  which message, so a tap approves what was on that screen. A tap
  arrives as a `callback_query`; the connector answers it at once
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
- **Out:** room messages; **asks** as a numbered message the owner
  answers with a reaction or a reply (`1`, `2`, `A`). No buttons.
- **Catch:** in encrypted rooms the bot needs a persistent crypto store
  and a cross-signed device, or other clients may stop sharing keys with
  it. On a private homeserver an unencrypted room between owner and bot
  is the simpler choice.
- **Trust:** up to `outward` when the homeserver is the owner's.

## 11. Signal

External connector over `signal-cli`, which describes itself as an
unofficial interface; Signal has no bot API.

- **In:** `signal-cli daemon --http` serves JSON-RPC at `/api/v1/rpc` and
  Server-Sent Events at `/api/v1/events`, keeping the last 1000 events
  and replaying from `Last-Event-ID` — that ID is the cursor. Bound to
  localhost; the daemon has no authentication of its own.
- **Account:** a number of the bot's own (registered by SMS or voice).
  Linking as a device of the owner's account would make the bot speak as
  the owner, and a linked device is dropped after 45 days without use.
- **Asks:** no buttons. A numbered message, answered by replying with the
  option or reacting to it.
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
  characters; enough for A, B, C.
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

Built in, as the `handoff` target for code work. It reuses CodeScope's
board knowledge — GitHub through `gh`, Gitea through `gt` (ADR-0036) —
and follows the [board protocol](../board-protocol.md):

- `board.file` (`change`, `auto`): open an issue with the case's evidence
  in the right repository and add it to the board in *Research*.
- `board.ready` (`change`, `ask`): move it to *Ready*. A dispatch is an
  agent that can push as the owner; it starts only with a person's yes.
- Events: the issue's comments, its pull request, its close — subject
  `board:<host>/<owner>/<repo>#<n>`, attached to the case that filed it.

## 14. Writing a connector

An external connector is a program that reads JSON-RPC from stdin and
writes it to stdout ([§2](#2-the-protocol)). It runs with the host's
user, so it is part of the host: its executable path is in
`connectors.json` in the bots repo, and adding one is a reviewed commit.
A conformance kit replays the protocol against it — initialize, a burst
of events with a crash before the ack, an `act` with a repeated
idempotency key — and reports what it got wrong.

## Sources

Uptime Kuma: `louislam/uptime-kuma` (`server/notification-providers/webhook.js`,
`server/prometheus.js`, `src/util.ts`, PR #8072). Telegram:
`core.telegram.org/bots/api`, `/bots/faq`, `telegram.org/tos/bot-developers`.
Signal: `AsamK/signal-cli` (man pages), `signal.org/legal`. WhatsApp:
`developers.facebook.com` WhatsApp Business Platform pages (webhooks,
interactive reply buttons, pricing, messaging limits). Matrix:
`spec.matrix.org` client-server API, MSC4153. Mail: RFC 2177, RFC 9051,
RFC 5322 §3.6.4, Google's transition from less secure apps, Microsoft's
Exchange Online basic-auth deprecation and SMTP AUTH timeline. Tickets:
Zammad admin and API docs, `api-docs.freescout.net`, Gitea and Forgejo
webhook docs. All read 2026-12-09.
