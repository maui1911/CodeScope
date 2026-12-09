# Bots — host API and data model

How CodeScope (and anything else the owner pairs) talks to a bot host,
and what the host keeps. The types are defined once, in the
`codescope-bots-proto` crate, and used by both sides.

## 1. Transport

- **HTTPS** for requests, **one WebSocket** for everything the host
  pushes. JSON bodies, read and written with `serde_json`.
- Paths are versioned: `/v1/…`. `GET /v1/host` returns the host's name,
  version, `api_version` and a `features` list; CodeScope hides what a
  host does not offer instead of failing on it.
- TLS comes from the host itself (a certificate path in `host.json`) or
  from a reverse proxy in front of it. Plain HTTP is accepted only on
  loopback, for development.
- The host listens on a private address by default. Connectors that need
  a public webhook (WhatsApp) get their own path behind the proxy; the
  API does not have to be public for that.

## 2. Pairing and devices

```
server$ codescope-bots ctl pair --device "Desk" --person owner
Pairing code: 7KQ-4HX-29P   (valid 10 minutes, once)
```

CodeScope, *Settings → Bot hosts → Add*:

```
POST /v1/pair
{ "code": "7KQ-4HX-29P", "device": "Desk", "platform": "windows", "app_version": "0.10.0" }

200
{ "host_id": "h_3f2a…", "host_name": "ops", "device_id": "d_91c…",
  "token": "csb_…", "person": "owner" }
```

- The token is sent as `Authorization: Bearer csb_…` and stored by
  CodeScope through `codescope_core::paths`, so a dev build pairs as a
  device of its own.
- A device belongs to one person in `people.json`; its rights are that
  person's, capped by the CodeScope channel's trust.
- `codescope-bots ctl devices` lists devices with their last use;
  `ctl devices revoke <id>` ends one at once. CodeScope shows *signed out
  by the host* and offers to pair again.

## 3. Requests

| Method and path | What |
|---|---|
| `GET /v1/host` | name, version, features, backends and their health |
| `GET /v1/bots` | every bot: name, purpose, status, open cases, needs-you count |
| `GET /v1/bots/{bot}` | one bot with its `bot.json`, watches and recent wakes |
| `GET /v1/bots/{bot}/files/{path}` | `SOUL.md`, a skill, `watches.json` — the version at `HEAD` |
| `PUT /v1/bots/{bot}/files/{path}` | save a file; body has the content and the commit it was based on; the host commits as the person, or answers 409 when the file moved on |
| `GET /v1/bots/{bot}/memory` | the lines, each with date, source and whether it is pending |
| `GET /v1/bots/{bot}/memory/history` | the memory commits, each with its diff and the wake that made it |
| `POST /v1/bots/{bot}/memory/revert` | `{commit}`: revert one memory commit, refusing lines a later commit touched |
| `POST /v1/bots/{bot}/memory/accept` | `{lines}`: make pending facts live; `/reject` drops them |
| `POST /v1/bots/{bot}/pause` · `/resume` | stop or restart a bot's wakes; running wakes finish |
| `GET /v1/cases?bot=&status=&before=` | cases, newest first, paged |
| `GET /v1/cases/{case}` | a case with its timeline |
| `POST /v1/cases` | `{bot, text}`: start a conversation with a bot, which is a new case of kind `chat` |
| `POST /v1/cases/{case}/messages` | `{text, attachments}`: write on a case as the device's person; wakes the bot |
| `POST /v1/cases/{case}/resolve` · `/reopen` · `/handoff` | a person's own moves on a case |
| `POST /v1/asks/{ask}/answer` | `{option}` or `{text}`; for a proposal, the hash the person saw, so an approval can only be of what was shown |
| `GET /v1/wakes/{wake}` | one wake: the events, tool calls, refusals, cost |
| `GET /v1/connectors` | each connector: health, last event, cursor lag |
| `GET /v1/usage` | the governor's view: plan windows, the bots' share, what is held back |
| `GET /v1/log?after=` | the audit log, paged |

Errors share one shape:

```json
{ "error": { "code": "proposal_changed", "message": "The proposal changed after you saw it. Read it again." } }
```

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
| `wake.queued`, `wake.started`, `wake.delta`, `wake.finished` | a wake's life; `delta` carries streamed text for the case that is open on screen |
| `ask.opened`, `ask.answered`, `ask.expired` | the needs-you list |
| `memory.changed` | a memory commit, or pending facts |
| `bot.changed` | soul, skills, watches, status |
| `connector.health` | a connector goes red or green |
| `usage.updated` | the governor's reading |
| `resync` | the client's `after` is older than the host keeps; refetch the lists |

- `seq` is the position in the host's append-only log. A client that
  reconnects passes the last `seq` it applied and gets everything after
  it, in order; nothing is lost across a laptop lid or a restart of
  either side.
- The host keeps the stream's history for seven days. An older cursor
  gets `resync`.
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
  "subjects": ["kuma:monitor/12"],
  "summary": "api container in an OOM restart loop since 02:58; limit 512 MB; traffic 3× normal.",
  "opened_at": "2026-12-09T03:12:41Z", "updated_at": "2026-12-09T03:14:05Z",
  "session": { "backend": "claude", "id": "8d1e…" },
  "open_asks": ["a_77"],
  "links": [ { "kind": "monitor", "url": "https://status.example.com/dashboard/12" } ]
}
```

A timeline entry is one of:

| `kind` | Carries |
|---|---|
| `event` | the connector event, with the host's heading (who, how verified) |
| `message` | text from the bot or a person, with the channel it came through |
| `evidence` | what was run or probed, where, when, the output (redacted), and whether it could be measured |
| `ask` | question, options, advice, expiry, and the proposal if any |
| `approval` | who, on which channel, the hash approved |
| `action` | intent, then result, with its idempotency key |
| `verify` | the probe, its readings, and the verdict |
| `wake` | start, end, outcome, cost, refusals |
| `handoff` | to which bot or which board issue |

An ask with a proposal:

```json
{
  "id": "a_77", "case": "c_41", "bot": "sentinel",
  "question": "Raise the api memory limit to 1 GB and redeploy?",
  "options": [
    { "key": "A", "label": "Apply", "detail": "check mode: 2 lines change in api's compose file", "recommended": true },
    { "key": "B", "label": "Restart only", "detail": "buys time; the loop will likely return under load" },
    { "key": "C", "label": "Leave it", "detail": "I keep watching and tell you if it gets worse" }
  ],
  "proposal": {
    "option": "A",
    "action": "infra.apply-role",
    "input": { "host": "web-2", "tags": "api" },
    "check": { "kind": "ansible-diff", "text": "--- api/compose.yml\n+++ api/compose.yml\n-      memory: 512m\n+      memory: 1g\n" },
    "hash": "sha256:3f9a1c…"
  },
  "expires_at": "2026-12-09T04:14:05Z",
  "on_expiry": "C"
}
```

## 6. What the host keeps

SQLite in WAL mode (`rusqlite`, bundled, as in ADR-0025), one file under
the host's state directory. Writes go through one writer task; readers
use their own connections.

| Table | Rows | Written |
|---|---|---|
| `log` | every change, with `seq`; the stream and the audit read it | append only |
| `events` | connector events as received, deduplicated on `(connector, external_id)` | insert |
| `cases` | one per case; status and summary | update by the host |
| `case_subjects` | which subjects a case holds | insert, delete on resolve |
| `timeline` | the entries above | append only |
| `wakes` | queued, running, finished, interrupted; session, cost, outcome | state transitions |
| `asks` | open, answered, expired; the answer | state transitions |
| `actions` | intent, then result; idempotency key | intent insert, result update once |
| `outbox` | messages and actions owed to connectors, until acknowledged | insert, mark sent |
| `cursors` | each connector's last acknowledged position | update |
| `schedules` | next due time, last run, missed-run state per watch | update |
| `devices` | paired devices, token hashes, last use | insert, revoke |
| `memory_pending` | facts waiting for a person | insert, accept or reject |

The bots repo holds what bots *are*; this database holds what *happened*.
Deleting the database loses history but no bot; deleting the repo loses
the bots but leaves an audit of what they did.
