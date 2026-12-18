# Bots — host API and data model

How CodeScope talks to a bot host, and what the host keeps. The types
are defined once, in the `codescope-bots-proto` crate, and used by both
sides.

## 1. Transport

- **HTTPS** for requests, **one WebSocket** for everything the host
  pushes. JSON bodies, read and written with `serde_json`.
- Paths are versioned: `/v1/…`. `GET /v1/host` returns the host's name,
  version, `api_version` and a `features` list; CodeScope hides what a
  host does not offer instead of failing on it. A new value in one of
  the shared enums (case kind, case or ask status, priority) raises
  `api_version` (`codescope_bots_proto::API_VERSION`), so an older
  CodeScope says it needs updating instead of failing to read a case.
- TLS comes from the host itself (a certificate path in `host.json`) or
  from a reverse proxy in front of it. Plain HTTP is accepted only on
  loopback, for development, and for the hooks on a private address
  (below). Until the host serves TLS itself the API listens on
  `127.0.0.1` only, so a proxy, a tunnel or an SSH forward on the same
  machine is how another machine reaches it.
- The host listens on a private address by default, on a port that
  moves with its dev slot ([README §4.2](README.md#42-crates)).
  Connectors that need a public webhook (WhatsApp) get their own path
  behind the proxy; the API does not have to be public for that.
- **Hooks.** What a connector's service posts goes to `POST
  /hooks/<name>`, the connector's name in `connectors.json`
  ([connectors.md §5](connectors.md#5-generic-webhook)). That path is
  part of the API's port, for a proxy, and `host.json` can have the host
  serve it alone on a second address too: `"hooks": { "listen":
  "10.0.0.5:7342" }`, read when the host starts. That address must be
  private — loopback, 10/8, 172.16/12, 192.168/16, 100.64/10 (Tailscale)
  or fc00::/7 — and serves nothing but the hooks, in plain HTTP, so a
  monitor on the same network can post without a proxy while every
  device route stays on loopback. There a connection carries one
  request, has 10 seconds to send its headers and a minute to be
  answered, and at most 256 are open at once, so whoever reaches the
  address cannot tie up the host. A body is at most 1 MiB, or 4 MiB for
  a FreeScout hook, and a larger one is answered 413 `too_large`. A hook
  answers 404 for a name `connectors.json` lacks, 401 without its token
  or signature, 503 while the secret store lacks a key it needs, 422
  with why for a body its connector cannot read, 202 for the bots
  repo's push hook, 202 with `{"stored": false, "followed": false}` for
  a delivery its connector takes no event from (logged as
  `hook.ignored`), and else 200 with `{"stored": true}`, or `false` for
  a second delivery. While the address cannot be bound, the host
  logs `hooks.off` and tries again every minute. A host in a dev slot
  leaves the address to the real host and logs `hooks.off` with why.
- **The phone page** has an address of its own too, `phone` in
  `host.json`, on loopback behind a proxy that brings TLS. What it serves
  is in [phone.md §2](phone.md#2-reaching-the-host). `GET /v1/host` lists
  `phones` under `features` when the host serves it, and `phones_public`
  when the internet reaches it
  ([phone.md §6](phone.md#6-without-tailscale-on-the-phone)).

## 2. Pairing and devices

```
server$ codescope-bots ctl pair --device "Desk" --scopes read,chat,approve --pin
Pairing code: 7KQ-4HX-29P   (valid 10 minutes, once)
PIN for irreversible approvals: 482913   (shown this once; the host keeps only its hash)
```

The code is nine characters from Crockford's base32; case, spaces and
dashes do not matter, and `O`, `I` and `L` read as `0`, `1`, `1`. The
host keeps only its hash. Five wrong codes in a row withdraw every open
code, so a code cannot be guessed: after five tries there is none left.
The count is kept in the database, so a restart does not reset it; a
new code does.

CodeScope, *Settings → Bot hosts → + Add host*:

```
POST /v1/pair
{ "code": "7KQ-4HX-29P", "device": "Desk", "platform": "windows", "app_version": "0.10.0" }

200
{ "host_id": "h_3f2a…", "host_name": "ops", "device_id": "d_91c…",
  "token": "csb_…", "scopes": ["read", "chat", "approve"] }
```

- The token is sent as `Authorization: Bearer csb_…` and stored by
  CodeScope through `codescope_core::paths`, so a dev build pairs as a
  device of its own. The host keeps its hash. CodeScope keeps the token
  in `bot_hosts.json`, which on Unix only its user can read; it sends
  it over plain HTTP only to loopback and never through a proxy there,
  and follows no redirect with it. CodeScope checks a code's shape
  before it sends it, so a pasted line does not count as a wrong code. The device is named after
  `--device` when `ctl pair` had one, else after the body's `device`.
- Every device is the owner's; nobody else pairs. A device acts within
  its scopes and the CodeScope channel's trust. Scopes build on each
  other: `read` always, `approve` only with `chat`. `read` sees bots and
  cases; `chat` adds messages, moves on a case (resolve, reopen, hand
  off), and answers to asks without a proposal; `approve` adds approvals, changes to bots
  and memory. An `irreversible` approval also needs the PIN set at
  pairing: `--pin`, which needs the `approve` scope, makes six random
  digits and prints them once, and the host keeps only a salted hash of
  them on the device. Five wrong PINs in a row, a missing one counting
  as wrong, and the device approves nothing `irreversible` until it is
  paired again; a right one starts the count afresh.
- What a device says about itself (name, platform, app version) is kept
  without control characters and those that hide or turn text, and cut
  at 64 characters.
- Pairing a device tells the owner on every phone that has notifications
  on ([phone.md §5](phone.md#5-notifications)), and leaves a `device`
  entry on the host case.
- `codescope-bots ctl devices` lists devices with their scopes and last
  use; `ctl devices revoke <id>` ends one at once: its requests get 401
  with code `revoked`, and its stream closes with code 4401. CodeScope
  shows *signed out by the host* and offers to pair again.

## 3. Requests

| Method and path | Scope | What |
|---|---|---|
| `GET /v1/host` | read | name, version, features, backends and their health |
| `GET /v1/bots` | read | every bot: name, purpose, whether it is paused, whether a wake of it runs (`working`), whether it has no soul yet (`new`), whether it is the `default_bot` (`by_default`), open cases, needs-you count |
| `POST /v1/bots` | approve | `{name, note, by_default, client_id}`: make a bot ([new-bot.md](new-bot.md)), which then speaks first in a chat of its own; `note` is the owner's first message there, and `by_default` (feature `default-bot`) makes it the `default_bot`, 409 `default_bot` when there is one. 201 with `{bot, case}`, the same again for the same `client_id`. 400 for a name that will not do; 409 `bot_exists`, or one of the codes below |
| `DELETE /v1/bots/{bot}` | approve | take a bot out of the bots repo and close its cases, which stay to be read. 204; 409 `default_bot` for the one `owner.json` names, `bot_working` while a wake of it runs, or one of the codes below |
| `GET /v1/bots/{bot}` | read | one bot as the host loaded it (`bot.json` and watches, defaults filled in) and its recent wakes |
| `GET /v1/bots/{bot}/files/{path}` | read | `SOUL.md`, a skill, `watches.json` — the version at the commit the host follows |
| `PUT /v1/bots/{bot}/files/{path}` | approve | save a file; body has the content and the commit it was based on; the host commits and pushes it, or answers 409 when the file moved on |
| `GET /v1/bots/{bot}/memory` | read | the facts of `MEMORY.md` and the topic notes, each with date and source, and the changes held for the owner, each with its `m_<id>`, `remember` or `forget`, the fact, the case and the wake |
| `GET /v1/bots/{bot}/memory/history` | read | the newest 50 commits that changed the bot's memory, each with its author, first line, the lines it added and removed (40 at most, blank ones left out), whether `/memory/revert` takes it (`revertible`: one parent, one file of this bot's memory), and, from its message, the case and wake that made it, the device that accepted or reverted it (`by`), the commit it `reverts`, and the commit that reverted it (`reverted_by`) |
| `POST /v1/bots/{bot}/memory/revert` | approve | `{commit}`: revert one memory commit, as a commit of the owner's: its lines go, the lines it dropped come back. 200 with `{commit}`, `null` when it was reverted already; 404 for a commit that is not in the history; 409 `not_memory` for a merge or a commit that changes more than one file of this bot's memory (the host commits one file at a time, so a revert of two would be two commits; revert those in git), and `changed_since` when a later commit changed a line it added, so the revert would undo that too |
| `POST /v1/bots/{bot}/memory/accept` | approve | `{pending: ["m_3", …]}`, 1 to 50: make held changes take effect, each as a commit of the bot's that names the device in `Accepted-By:`; `/reject` drops them. 200 with a result per id: `committed` (with `commit`), `unchanged`, `rejected`, `refused` (with `why`: memory refuses it now, as a fact already forgotten; it stays held) or `gone` (no change of this bot waits under that id). Each accept or reject is a `memory` entry on the case that taught it |
| `POST /v1/bots/{bot}/pause` · `/resume` | chat | stop or restart a bot's wakes; running wakes finish |
| `GET /v1/cases?bot=&status=&before=` | read | cases, newest first, paged |
| `GET /v1/cases/{case}` | read | a case with the newest `limit` entries of its timeline (default 200, at most 1000, and no more than 512 KiB of JSON), oldest first; `before=<entry id>` gives the page before that entry, and `older` names the entry to pass as `before` next, absent when nothing is earlier |
| `POST /v1/cases` | chat | `{bot, text, client_id}`: start a conversation with a bot, which is a new case of kind `chat`; 201 with `{case, wake}` |
| `POST /v1/cases/{case}/messages` | chat | `{text, client_id}`: write on a case; wakes the bot. 202 with the case that took it, a new one that follows a case resolved more than a day ago |
| `POST /v1/cases/{case}/resolve` · `/reopen` · `/handoff` | chat | the owner's own moves on a case |
| `GET /v1/asks?status=&case=&before=&limit=` | read | asks, newest first, paged: `limit` 100 by default and at most 500, `next` for `before`; the open ones unless `status` says otherwise (`all` for every one) |
| `POST /v1/asks/{ask}/answer` | chat; approve for a proposal | `{option}` or `{text}`; for an option with a proposal, `hash`: the one shown, so an approval can only be of what was shown (409 `proposal_changed` otherwise), and `pin` for `irreversible`: 403 `pin` for a device paired without one, `pin_wrong` (saying how many tries are left) and `pin_locked`, and the ask stays open. A proposal past `valid_until` is not approved: 409 `proposal_expired`, the ask is answered with `expired` and the bot looks again. A proposal still checked answers 409 `proposal_checking`, one whose check failed 409 `proposal_check_failed`. For an option on which a bot proposes itself, `rights` names the `key` of each right the owner ticked, and `[]` gives none; without it, or with one the proposal does not ask for, 400. For the form that connects a service, `key` is the key the owner typed; without one the host takes the key it was given for the form before, if it goes to the same place, or else answers 400. The host tries the reads first: 409 `key_refused` or `no_answer` leaves the ask open with nothing kept, and `key_not_kept` says what the secret store did not take. Any other answer takes no `key`: 400. For an option with a list, `items` holds the number of each item the owner left ticked, from 1; without it, or with none, one twice or one that is not there, 400, and any other answer takes no `items`. The answer comes when the bots repo's remote has the commit, and the codes below say when it was not made |
| `POST /v1/asks/{ask}/revise` | approve | `{input}`: the owner's edit of the newest proposal on an open ask, such as another container name; or, for a `mail.send`, `{text}`: the draft it sends, which the host keeps as the case's next draft, to the address and thread the one before went to, and puts in the mailbox's Drafts in place of the one before, as `mail.draft` does (a copy that fails leaves the draft saved, and the host's log says why). Not both; `{text}` for any other action is 400, as is a `mail.send` without it, one whose draft the bot has replaced since the proposal (the edit would answer whoever the newer one does), and one whose send is on its way or has an unknown outcome not settled as unsent. A refused edit changes no draft. The input is checked and resolved as the bot's was, and the action's policy for it on this case must not be `never` (400 with why otherwise). The host makes it a new proposal on the same option, with its own hash and hour, checked first again for an `ansible` action; the old one becomes `revised`, so only the new hash approves. Answers 200 `{proposal}`, as the ask shows it. 409 `ask_closed`, `no_proposal`, `proposal_settled` (approved, expired, closed or revised) or `action_gone` |
| `GET /v1/wakes/{wake}` | read | one wake: the events, tool calls, refusals, cost |
| `GET /v1/connectors` | read | each connector of `connectors.json`: its `type`, whether it is `ok`, each problem by the part it is on (`hook`, `reconcile`, `intake` for a mailbox, or `calls` for a connected service), when its last event arrived and when its last reconcile finished. Health is kept in memory: a restart starts healthy and finds out again |
| `GET /v1/schedules` | read | every watch with a schedule, by bot: `cron`, `tz`, `paused`, the `precheck`'s kind, when it comes due next (`next_due`), and the latest occurrence the host settled (`last_due`) with how (`last_outcome`: `woke`, `skipped` when its precheck found nothing wrong, or `missed` when the host was down past its grace) |
| `GET /v1/usage` | read | the governor's view: `five_hour` and `seven_day` (`percent`, `resets_at`), when they were read (`read_at`), whether that reading is `fresh`, why the last read failed (`unread`), `limit_until` and `signed_out`; whether `host.json` lets background work run without a reading (`background_without_reading`) and until when a wake's warning holds it (`warned_until`); each bot's estimated share of both windows (`bots`); and the queued wakes it holds back (`held`: `wake`, `case`, `bot`, `priority`, `why`: `no_reading`, `ceiling`, `plan_limit`, `signed_out` or `warned`) |
| `GET /v1/phones` | read | the phones that are signed in: `id`, `name`, `platform`, `paired_at`, `last_used_at` ([phone.md §3](phone.md#3-pairing-a-phone)) |
| `POST /v1/phones/code` | approve | `{pin, device}`: a `link` that pairs a phone, once, and when it expires (`expires_at`). `pin` is the asking device's, refused as for an `irreversible` approval; `device` names the phone. 409 `phone_page_public` while the internet reaches the page, 409 `no_phone_page` on a host without `phone` in `host.json` |
| `POST /v1/phones/{device}/sign-out` | chat | end a phone's session and its stream at once; 404 for a device that is no phone |
| `GET /v1/log?after=&limit=` | read | the audit log, oldest first, paged: `limit` 200 by default and at most 1000, `next` for `after`. With `order=newest` newest first, and `next` is for `before` |

Making or removing a bot, and approving what one proposes to be, is a
commit, which counts once the bots repo's remote has it. When it was not
made, the answer is a 409:
`repo_refused` (the repo would not load with it), `not_pushed` (the
remote did not take it; the host's log says why), `sync_stopped` (an ask on the host case waits).
Two more mean that it may have been made: `not_served` (it was pushed,
and the host does not serve it, as when a later commit undid it) and
`stopping` (the host stops now). An approval that was not carried out
leaves its ask open, to be answered again; `proposal_outdated` closes it,
as the bot's files changed since it asked, and the bot looks again. While one is being carried out,
another answer to the ask is a 409 `proposal_applying`. A removal that a
stop cut short is finished after the next start. A message on a case whose bot was removed, or
reopening it, is a 409 `bot_gone`.

A message's `client_id` is the client's own ID for it: sending the same
one again changes nothing, so a retry after a dropped connection does
not write twice. A message is at most 20 000 characters. Moves that
change nothing answer 204.

The table is the whole API; a host serves what its `features` list
names. Phase 0 serves the host, bots with pause and resume, cases with
messages, resolve and reopen, asks and answers without a proposal,
wakes, connectors, the log and the stream. Files, memory, proposals,
usage, hand-off and attachments on a message come with the phases that
need them; a request for them is a `not_found`, and a message with
`attachments` a `bad_request`.

Errors share one shape:

```json
{ "error": { "code": "proposal_changed", "message": "The proposal changed after you saw it. Read it again." } }
```

Codes so far: `unauthorized` and `revoked` (401), `scope` and
`pair_refused` (403), `not_found` (404), `method_not_allowed` (405),
`bad_request` (400), `conflict` codes such as `ask_closed` and
`host_case` (409), and `internal` (500).
A body or query field the host does not know is a `bad_request`.

## 4. The stream

```
GET /v1/stream?after=<seq>      (WebSocket upgrade)
```

The host sends every change as one message:

```json
{ "seq": 18842, "at": "2026-12-09T03:12:41Z", "type": "case.opened",
  "data": { "case": "c_41", "bot": "sentinel", "title": "api.example.com — 503", "priority": "urgent" } }
```

| `type` | When |
|---|---|
| `case.opened`, `case.updated`, `case.resolved` | a case starts, changes status, title or summary, or ends |
| `timeline.appended` | anything new on a case: an event, a message, evidence, an action |
| `wake.queued`, `wake.started`, `wake.delta`, `wake.finished` | a wake's life; `delta` carries streamed text for the case that is open on screen. `wake.queued` comes again when a queued wake's priority rises or a wake goes back in the queue; `wake.finished` says `retrying` when it does, and `dropped` for a wake that never ran; `wake.started` names the version of the house rules the wake got |
| `wake.interrupted` | the host started again and found the wake running; a `wake.queued` follows |
| `wake.message_refused` | a wake's last message failed the checks a `reply` passes, so it was not sent: the wake, the case, the bot and why |
| `wake.tool` | the hook asked about a tool call: the tool, the command or path, whether it ran, and why not; `undelivered` when an allow did not reach the hook |
| `wake.host_tool` | a host tool ran or was refused: the tool, the call, whether it took effect, and why not |
| `wake.egress_refused` | a wake's sandbox asked for a connection its bot may not make: the wake, the host name, the port and why (not in reach, or a name for this machine or its link); the first 20 of a wake |
| `wake.egress_refused_more` | a wake's egress closed after refusing more than 20 connections: the wake and how many more |
| `host.wakes_off` | the host runs no wake, and says why: not on Linux, no sandbox that is up, or one of another build; the wakes stay queued, and the host checks again every minute |
| `host.wakes_on` | the host runs wakes again after a `host.wakes_off` |
| `repo.synced` | a round of the bots repo's sync moved `HEAD` or pushed: `from` and `head`, how many of the remote's commits `arrived`, how many of the host's it `rebased`, the host's commits it `dropped` when told to take the remote's, and the commit it `pushed` |
| `repo.sync_stopped` | syncing stopped at a commit the host cannot put on top of the remote's: the `commit`, its first line (`title`), `why`, and the `ask` on the host case that holds the sync until it is answered |
| `repo.sync_off`, `repo.sync_failed`, `repo.sync_resumed` | the bots repo does not sync, and why: the clone follows nothing (`off`), or a fetch or a push failed; once per reason, and tried again every minute. `resumed` when a round works again |
| `repo.loaded`, `repo.refused` | the host serves the configuration at a commit, or refuses the one at `HEAD` and keeps the one it had (`kept`), with why, the host's secrets left out |
| `hooks.on`, `hooks.off` | the host serves the hooks on `host.json`'s `hooks.listen`, or cannot bind it, and why; it tries again every minute |
| `hook.ignored` | a hook delivery the host took no event from: the `connector`, the `event` it named, cut at 100 characters, and `why`, such as an event the host does not follow or a thread it posted itself |
| `connector.failing`, `connector.ok` | a connector has a problem on a part, `hook` (a key the secret store lacks, checked at start, every five minutes and on each post) `reconcile` (its service cannot be read), `monitors` (a Kuma has no active monitor that `connectors.json` picks) or `intake` (a mailbox cannot be read), with why; once per reason, and `ok` when the part works again |
| `mail.started`, `mail.skipped` | a mailbox's intake started reading a folder after its last message (`after_uid`), the first time or after its UIDVALIDITY changed; a message it moved past without an event, by `uid`, with why |
| `connector.reconciled` | a reconcile found what the connector's service says and the host had not heard: the subjects it `reported` as synthetic events, and how many more it `held` for the next round when it found more than a round reports; a reconcile that finds nothing new is not logged |
| `event.received`, `event.dropped` | an event stored, and one that no case took (an `attach` watch without an open case); for the audit, CodeScope may ignore them |
| `ask.opened`, `ask.answered`, `ask.expired`, `ask.withdrawn` | the needs-you list |
| `ask.told` | an ask that waited went to a `channel` of the owner's reach |
| `phone.push_on`, `phone.push_off`, `phone.push_failed` | a phone turned its notifications on or off, or one did not go, with `why`; the same trouble is logged once |
| `memory.changed` | a memory commit (`commit`), or a change held for the owner (`pending`, with its `fact`): the bot, `change` (`remember` or `forget`), the file, the case and the wake |
| `memory.reverted`, `memory.rejected` | the owner reverted a memory commit (`reverts`, the new `commit`), or rejected a held change (`pending`); the bot and the device (`via`) |
| `bot.changed` | soul, skills, watches, status |
| `bot.removed` | the bot is gone from the bots repo; its cases were closed |
| `pair.code`, `pair.burned`, `device.paired`, `device.revoked` | a pairing code made or withdrawn, a device paired or signed out |
| `connector.health` | a connector goes red or green |
| `schedule.fired`, `schedule.skipped`, `schedule.missed` | a schedule came due and woke its bot, its precheck found nothing wrong, or the host was down past its grace |
| `attach.started`, `attach.ended` | the owner opened a case in a terminal (`codescope-bots attach`), and the session ended, with `why` |
| `memory.tidied`, `memory.tidy_skipped` | a nightly tidy-up ended (`outcome`: `done` with its `commits`, `nothing`, or `refused` with `why`), or a bot's memory was too small or unchanged to tidy |
| `usage.updated` | the governor's view changed: a reading moved a whole percent, a read failed or worked again, a plan limit began or ended, or the subscription signed out or in; it carries the view `GET /v1/usage` starts with |
| `usage.heard` | a wake heard the plan's word on its windows: `status` (`allowed`, `allowed_warning`, `rejected`) and `until` |
| `usage.limit`, `usage.signed_out`, `usage.signed_in` | a wake hit a plan limit (`until`), or the subscription signed out (`since`) or got a new token |
| `wake.on_fallback` | the owner chose to run a wake the plan stopped on the bot's fallback |
| `resync` | the client's `after` is older than the stream replays; refetch the lists |

- `seq` is the position in the host's append-only log. A client that
  reconnects passes the last `seq` it applied and gets everything after
  it, in order; nothing is lost across a laptop lid or a restart of
  either side. Without `after`, the stream starts with a `resync` that
  carries the current `seq`: fetch the lists, then apply what follows.
- A change made outside the server, such as `ctl devices revoke`,
  reaches the stream within a second.
- The host pings every 30 seconds, so a proxy keeps the socket open.
  When it stops it closes every stream with code 1001; reconnect with
  the last `seq`.
- The stream replays the last seven days of the log; an older cursor
  gets `resync`. The log itself is kept longer
  ([security.md §7](security.md#7-audit)).
- `wake.delta` is the one exception to *everything is replayed*: deltas
  are sent live only, because the finished wake carries the full text.

## 5. Shapes

A case:

```json
{
  "id": "c_41", "bot": "sentinel", "kind": "incident",
  "title": "api.example.com — 503",
  "status": "needs_you",
  "priority": "urgent",
  "tainted": false,
  "subjects": ["kuma:monitor/12"],
  "summary": "api container in an OOM restart loop since 02:58; limit 512 MB; traffic 3× normal.",
  "opened_at": "2026-12-09T03:12:41Z", "updated_at": "2026-12-09T03:14:05Z",
  "sessions": [ { "bot": "sentinel", "backend": "claude", "id": "8d1e…" } ],
  "open_asks": ["a_77"],
  "links": [ { "kind": "monitor", "url": "https://status.example.com/dashboard/12" } ]
}
```

`background` is true on a `chat` case the host opened for work of its own,
a memory tidy-up, a connection to work out or another bot's question; it
is left out otherwise.
`kind` is `incident`, `support` or `chat`, or `host` for the host's own
case: events no bot took, changes of policy, sign-in trouble. That case
is one per host and never closes. The host reports on it as the
connector `host`, subject `host:repo`: `repo.policy_changed` for a
commit that changes policy, with its author as the `actor` and the
diff in the `body`, and `repo.refused` for a commit whose configuration
it refused, with why. A `repo.policy_changed` without an `actor` covers
a rewritten history, the policy files that differ between the last
commit the host described (`data.from`) and the new one, or a commit
the host could not describe, with git's error as the `body`. Every case also holds the subject
`codescope:case/<id>`, so a message on it from CodeScope finds it.

A timeline entry is one of:

| `kind` | Carries |
|---|---|
| `event` | the connector event, with the host's heading (who, how verified), and its `body`, `actor` and `occurred_at`. A message from the owner is an event from their channel |
| `message` | text from the bot or the owner, with the channel it came through. A client shows a bot's text without fetching anything it names: no images, no link previews |
| `evidence` | what was run or probed, where, when, the output (redacted), and whether it could be measured. A read a bot cited: `read` (its template in `reads.json`), `command`, `ran_at`, `output` (the host's secrets as `[secret]`, cut to 16 000 characters), `clipped`, `failed` (the read itself failed) and `wake` |
| `ask` | question, options, advice, `expires_at` and `on_expiry`, the proposal if any, and who asked: the bot or the host |
| `answer` | the answer to an ask, its expiry to the fallback option, or its withdrawal, and through what; `label` is what the chosen option said, as the ask can be on an earlier page. One that made a bot has `answer.made`, with its `bot` and the `case` it speaks on |
| `status` | the case resolved or reopened, and by whom |
| `approval` | the hash approved, on which channel, through which device or message; for a list also the `items` that were ticked, out of how many (`of`) |
| `revision` | the owner's edit of a proposal: the `ask`, the proposal it replaced (`from`) and the new one (`to`), the `input` as edited, and through which device |
| `action` | one entry per step of a run `r_N` (`"check": true` for a proposal's check run, `repo` for an `ansible` action, and `pinned`, the commit it ran from, on its last entry): `queued` (with the `proposal` it carries out, if any), `running` (the intent, recorded before the runner starts), then `done`, `failed`, `stale` (the bots repo moved on since it was queued, or the draft a `mail.send` was to send changed or went already, or a ticket action's conversation, or a reply's customer, copies or blind copies, are no longer the approved ones, or the same reply is on the conversation already, so it did not run) or `unknown` (the host stopped between intent and result, or a sent message's or posted reply's answer was lost). Each names the `action`, its `argv` and `host`, a `mail.send` the address it goes `to` and its `message_id`, and a ticket action the `conversation` it posts on (`#1017`) and a reply's `to`; the last carries `exit_code`, `output` (secrets as `[secret]`, cut to 16 000 characters), `clipped` and `error`. A run for an item of a list has its number as `item`, out of `of`, and only its last entry: the approval says what goes out |
| `verify` | one entry per step of a verify `v_N` of run `r_N`: `waiting` with the `monitor`, how many `readings` and `first_at`/`last_at`; each reading with `reading` and `of`, its `status` (`up`, `down`, `pending`, `maintenance`, `missing` or `unreadable`, with `why`); then the verdict `held`, `failed` or `unverified` with all `readings`. A case with no monitor of the probe's connector gets one entry, `unverified` with `why`. The verdict reaches the bot as an event `verify.held`, `verify.failed` or `verify.unverified`, unless `held` closed the case its bot asked to close |
| `wake` | start, end, outcome, cost, refusals |
| `handoff` | to which board issue |
| `talk` | what one bot wrote another, on the case of each: `what` (`question`, `answer`, or `none` when no answer comes), `from` and `to` (the bots' ids), `text`, and `other`, the case the other end of it is on |
| `hand_over` | the case moved to another bot: `from` and `to` (the bots' ids), and the `note` for the one that has it now |
| `device` | on the host case: a device paired, with its scopes, or revoked |

An ask with a proposal:

```json
{
  "id": "a_77", "case": "c_41", "asker": "sentinel",
  "question": "Raise the api memory limit to 1 GB and redeploy?",
  "options": [
    { "key": "A", "label": "Apply", "detail": "check mode: 1 line changes in api's compose file", "recommended": true },
    { "key": "B", "label": "Restart only", "detail": "buys time; the loop will likely return under load" },
    { "key": "C", "label": "Leave it", "detail": "I keep watching and tell you if it gets worse" }
  ],
  "proposal": {
    "id": "p_12",
    "option": "A",
    "action": "infra.apply-role",
    "effect": "change",
    "input": { "host": "web-2", "tags": "api" },
    "argv": ["ansible-playbook", "site.yml", "--limit", "web-2", "--tags", "api"],
    "commits": { "infra": "4be1c09", "bots": "a71f3d2" },
    "repo": { "name": "infra", "url": "git@github.com:me/infra.git", "branch": "main" },
    "check_first": true,
    "check": { "output": "TASK [api : compose file] ***\n--- before: /srv/api/compose.yml\n+++ after: /srv/api/compose.yml\n-      memory: 512m\n+      memory: 1g\n", "clipped": false, "digest": "sha256:9be0d4…" },
    "valid_until": "2026-12-09T04:14:05Z",
    "hash": "sha256:3f9a1c…",
    "status": "open"
  },
  "expires_at": "2026-12-09T04:14:05Z",
  "on_expiry": "C"
}
```

`hash` covers everything in the proposal but `id`, `status` and itself:
`sha256:` and the hex digest of those fields as compact JSON, keys
sorted. `host` is there for an `ssh-exec` action. A `mail.send`
proposal has `mail`: the `connector`, `from`, `to`, `subject`, the
`draft` version, `message_id`, `text`, and `message`, the whole message
as it goes out ([connectors.md §7](connectors.md#7-mail)). A
`ticket.note` or `ticket.reply` proposal has `ticket`: the `connector`,
the `conversation` id, its `number` and `subject`, `to`, `cc` and `bcc`
for a reply, `kind` (`note` or `reply`) and `text`
([connectors.md §8.1](connectors.md#81-freescout)). A change of a
connected service has `request`: the `title` of the service, the
`method`, the whole `url`, the connection's `headers` if it has any, the
`body` if it sends one, and `form` when
that goes as a form; never the key
([connectors.md §14](connectors.md#14-a-service-with-an-http-api)).
A list of such changes has `items` in place of `input`, `argv` and
`request`: for each its `input` and its `request`. It is not edited
(`revise` answers 400), and its answer names the ones that go out. An
answer to an approved list carries `approved`, the `items`, their `runs`
and the numbers `left_out`; when all of them ended, the bot gets one
event, `list.finished`, with how many were `approved` and `done`, and of
each item its `run`, `status`, `input` and what `came` of it. As for any
run, the bot of a case that was resolved meanwhile gets none; the
timeline has what came of each.
CodeScope approves only a proposal it reads whole: one that holds a key
it does not know, or runs no command and has no `mail`, `ticket`,
`request` or `items`, it shows as unreadable. An `ansible`
action's proposal has `repo` (`name`, `url`, `branch`), `check_first`,
the commit its check run pinned under `commits`, and `check`: the
check's `output`, secrets out and cut at 16 000 characters, `clipped`,
and `digest`, `sha256:` of all of it, which the check just before the
run must match. `status` is `checking` while that check run goes (`hash` is
empty, and choosing the option answers 409 `proposal_checking`),
`check_failed` when it failed (409 `proposal_check_failed`; the bot
hears why), `open`, `approved`, `expired`, or `closed` when the ask
closed another way; an answer to an approved proposal carries `approved`
with its id and `run` with its run's, so the bot knows. `on_expiry` must
name an option without a proposal; the host refuses an ask that does
not.

A bot's proposal of itself ([new-bot.md §3](new-bot.md#3-what-you-approve))
is on option `A` of its ask, with the `action` `~self`:

```json
{
  "id": "p_14", "option": "A", "action": "~self", "effect": "change",
  "bot": "herald", "name": "Herald", "new": true,
  "purpose": "Tells you every morning what happened overnight",
  "soul": "# Herald\n…",
  "skills": [ { "name": "write-the-briefing", "for": "When it is morning", "text": "# When it is morning\n…" } ],
  "watches": [ { "watch": { "id": "morning", "kind": "chat", "prompt": "Write the briefing.",
                            "schedule": { "cron": "0 7 * * 1-5", "tz": "Europe/Amsterdam" } },
                 "was": null, "a_month": 22 },
               { "watch": { "id": "down", "on": { "connector": "kuma", "kind": "monitor.down" }, "prompt": "…" },
                 "was": null, "right": "event:kuma/monitor.down" } ],
  "rights": [ { "key": "read:backup-age", "kind": "read", "name": "backup-age", "says": "ssh {host} backup-age" },
              { "key": "event:kuma/monitor.down", "kind": "event", "name": "kuma", "event": "monitor.down",
                "says": "every monitor.down of kuma (kuma)" } ],
  "drops": [], "not_possible": ["The updates of your NAS"],
  "was": { "purpose": "New: finding out what it is for", "soul": null },
  "valid_until": "2027-01-08T07:00:00Z", "hash": "sha256:71c0…", "status": "open"
}
```

`rights` are those it does not have yet: `kind` is `read`, `server`,
`web`, `action` (with its `effect`, its `policy`, and the `rules` that
differ from it, each `{when: {<input>: [values]}, policy}`, of which the
first that fits counts) or `event`, and `says` is what it lets the bot
do. A `watch` with a `right` comes only with
that right. `purpose`, `soul` and `skills` hold what changes, and `was`
what those were; `watches` is every watch the bot will have, with the
one it replaces as `was`, and `a_month` how often its schedule comes due
in 30 days. `drops` is what it gives up (`read:<id>`, `server:<name>`,
`web:<name>`, `action:<id>`, `watch:<id>`, `skill:<name>`). `config`,
`base` and `drop_files` are what the host writes and checks the files
against; the hash covers them with the rest. `status` is `open`,
`applying` while the host commits it, or settled as above, and a settled
one leaves out `soul`, `skills`, `was`, `config` and `base`. The answer
the bot gets carries `approved`, `rights` and `not_given`, or `outdated`.

The form that connects a service
([new-bot.md §8](new-bot.md#8-a-connection-made-in-the-conversation)) is
on option `A` of an ask of the host's, with the `action` `~connect`:

```json
{
  "id": "p_15", "option": "A", "action": "~connect", "effect": "change",
  "bot": "penny", "bot_name": "Penny", "name": "books",
  "title": "Example Books", "url": "https://api.books.example/v1",
  "headers": {}, "sources": ["docs.books.example"], "again": false,
  "key": { "goes": "Authorization: Bearer <key>", "help": "Settings, API, New key." },
  "requests": [
    { "id": "books.suppliers", "effect": "read", "what": "Suppliers whose name holds a text",
      "asks": "GET /suppliers?search={name}", "input": "name; name one line",
      "tried_with": { "name": "a" } },
    { "id": "books.draft-booking", "effect": "change", "what": "Makes a draft booking",
      "asks": "POST /bookings", "input": "supplier; supplier one line",
      "body": { "supplier_id": "{supplier}" }, "form": false, "same": ["supplier"] }
  ],
  "valid_until": "2027-01-08T07:00:00Z", "hash": "sha256:5b1e…", "status": "open"
}
```

`key` is null for a service that asks for none. `what`, `help` and the
paths come from pages of the web; `title` is the bot's. `sources` are the
hosts whose pages were read. `again` says that a form for it was approved
before. `hash` also covers `connection` and `tries`, which the host
writes and tries and the view leaves out, as they say the same. The answer
the bot gets carries `approved`, `connected`, `reads`, `actions` and
`reads_tried`, or `mending`, or `outdated`.

The form that connects a mailbox
([new-bot.md §8.4](new-bot.md#84-a-mailbox)) has the `action` `~mailbox`,
and its answer takes the password as `key`:

```json
{
  "id": "p_16", "option": "A", "action": "~mailbox", "effect": "change",
  "bot": "penny", "bot_name": "Penny", "name": "ann",
  "title": "ann@books.example", "user": "ann@books.example",
  "reads_at": "imap.books.example:993 with TLS",
  "sends_at": "smtp.books.example:587 with STARTTLS", "sends": true,
  "found": "books.example itself names these servers.", "help": "",
  "valid_until": "2027-01-08T07:00:00Z", "hash": "sha256:5b1e…", "status": "open"
}
```

`sends` says whether the bot gets `mail.draft` and `mail.send`; without
it `sends_at` is null, and the mailbox has no server to send on. `help` is
the host's line on where the provider's app password is made. `hash` also
covers `connection` and `gives`, which the host writes. A server that does
not take the password answers 409 `key_refused`, one that can't be reached
409 `no_answer`, and the form stays open. The answer the bot gets carries
`approved`, `connected`, `mailbox`, `events` and `actions`, or `outdated`.

A bot that the `default_bot` asks for ([new-bot.md §6](new-bot.md#6-chief))
has the `action` `~bot`, on option `A`. `said` is what the bot hears first:

```json
{
  "id": "p_17", "option": "A", "action": "~bot", "effect": "change",
  "hash": "sha256:…", "status": "open", "by": "chief",
  "name": "Scout", "purpose": "Watches the backups.",
  "said": "Tell me when one is older than a day.",
  "commits": {}, "valid_until": "2027-01-17T09:00:00Z"
}
```

Its answer carries the `hash` and nothing else. The host makes the bot
before it answers, and answers the same again without a second one. 409
`bot_exists` when a bot took the name meanwhile: the bot that asked is told.

## 6. What the host keeps

SQLite in WAL mode, one file under the host's state directory
([README §4.2](README.md#42-crates)): `rusqlite` with its bundled
SQLite, the crate ADR-0025 brought in to read OpenCode's database, here
reading and writing. The server writes through one writer task;
`ctl` writes beside it (pairing codes, revoking a device). Each change
takes the write lock at its start, so the two wait for each other
instead of failing halfway, and only the server migrates: `ctl` refuses
a database at another schema. Readers use their own connections. One
server runs per set of folders, held by a lock file in the run
directory. On Unix the folders are the owner's alone (0700), and so is
the database file (0600).

| Table | Rows | Written |
|---|---|---|
| `log` | every change, with `seq`; the stream and the audit read it | append only; pruned from the oldest end after `audit_days` |
| `events` | connector events as received, deduplicated on `(connector, external_id)` | insert |
| `cases` | one per case; status, summary, tainted | update by the host |
| `case_subjects` | which subjects a case holds, from when until when | insert; closed, never deleted, when the case resolves |
| `sessions` | a case's agent sessions, per bot and backend | insert on a bot's first wake on the case; replaced by a new session, deleted when the CLI lost it |
| `timeline` | the entries above | append only |
| `wakes` | queued, running, finished, failed, dropped; starts, failures, session, cost, outcome | state transitions |
| `case_events` | which event is on which case for which bot, at what priority, through which of its watches, and which wake carried it; none yet while it waits; whether it came through a watch with `"wake": false`, so it queues no wake of its own | insert; the wake set once |
| `host_calls` | every host-tool call, refused ones too, and its result, keyed by wake and `tool_use_id`; a refused call keeps neither its arguments nor a reason that quotes them unchecked | insert, in the transaction of the call's change |
| `asks` | open, answered, expired, withdrawn; the answer; for the host's ask about a run whose outcome is unknown, that run | state transitions |
| `renderings` | every time a channel showed an ask: channel, message, proposal hash, whether all of it fit | insert |
| `approvals` | which hash was approved, on which channel, through which device or message, when | insert |
| `actions` | intent, then result; idempotency key | intent insert, result update once |
| `outbox` | messages and idempotent actions owed to connectors, until acknowledged | insert, mark sent |
| `drafts` | each case's mail draft: whom it answers, its text, its version, how its copy in the mailbox's Drafts folder fared, when it was sent, by which run, and when its copies left Drafts | upsert per version, then the copy's outcome, then the send, then the tidy |
| `draft_runs` | what each `mail.draft` run saved: the case, the version, whom it answers, and what the host said of its send, so a run started again after a restart changes nothing |
| `filed` | each issue `board.file` filed: the case and run, the repository and number, its link and title, and whether it went on the board, into which column, or why not; when the host last read it, the newest comment it read, and when it closed | insert per issue, then its place on the board, then each round that reads it |
| `cursors` | each pull connector's last acknowledged position; a push connector keeps no cursor, as its reconcile compares the service with the events the host stored | update |
| `schedules` | next due time, last run, missed-run state per watch | update |
| `bot_state` | paused or running, since when | update |
| `devices` | paired devices: scopes, token hash, PIN hash, last use | insert, revoke |
| `pairing_codes` | the hash of each code, its scopes and expiry, and whether it was used or withdrawn | insert, then used or burned once |
| `host_meta` | the host's `host_id` | insert once |
| `workings` | each connection a bot asked for: the case it is worked out on, the chat, the service and what is wanted, the form's ask, what was handed in last, the hosts whose pages were read, and where it stands; never a key | insert, then its form and its state |
| `memory_pending` | what a wake on a tainted case remembered or forgot, waiting for the owner | insert; then accepted or rejected once |

The bots repo holds what bots *are*; this database holds what *happened*.
Deleting the database loses history but no bot; deleting the repo loses
the bots but leaves an audit of what they did.
