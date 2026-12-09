# Bots — design

**Status:** proposed ([ADR-0039](../DECISIONS.md#adr-0039--bots-run-on-a-bot-host-codescope-is-their-cockpit)) ·
**Date:** 2026-12-09 · **Builds on:** the `labs/agent-bots` prototype, the
board ([ADR-0027](../DECISIONS.md#adr-0027--a-board-on-the-host-drives-dispatch)),
and a reading of Orca's bots

A bot is a colleague that never sleeps and never acts behind your back.
It watches the things a small business runs on — servers, mailboxes, a
ticket queue — wakes when something happens, works out what is going
on, tells you with evidence, and asks before it changes anything. You
talk to it in CodeScope, and later from your phone.

This folder is the design. It is written before any code, on purpose:
the lab that came before it built a runner first and never got to the
bot.

| Document | What it settles |
|---|---|
| this file | what a bot is, the architecture, how a wake runs, the CodeScope side, the plan |
| [security.md](security.md) | the threat model and the rules the host enforces |
| [connectors.md](connectors.md) | the connector protocol, and every connector in the first catalog |
| [host-api.md](host-api.md) | the API between CodeScope and the bot host, and the host's data model |
| [agent-backends.md](agent-backends.md) | how the host runs Claude Code and Codex on a subscription |
| [`../design/html/CodeScope - Bots.html`](../design/html/CodeScope%20-%20Bots.html) | mockup: one bot, one outage, one decision |
| [`../design/html/CodeScope - Bots Control Room.html`](../design/html/CodeScope%20-%20Bots%20Control%20Room.html) | mockup: every bot, everything that needs you |

---

## 1. Where this comes from

### 1.1 The lab, and why it stalled

`labs/agent-bots` (September 2026, branches `labs/agent-bots` and
`labs/recheck-waiting-branch`, never merged) gave CodeScope two named
coding bots, `fixer` and `reviewer`, coordinating through task files, an
append-only board and a bash runner. It proved some things worth
keeping. It also spent sixteen review rounds and 52 findings hardening
the runner against its own agent, and never built the half that makes a
bot a bot:

- **Nothing could wake it.** The only trigger was a person running a
  tick. No chat, no channel, no event.
- **You could not talk to it.** A bot you cannot ask is a batch job.
- **Every task cost more than the work.** F-45: writing the task file
  and its verifier cost more than writing the patch.

The coding half of the idea did land, in a better shape: the board
([ADR-0027](../DECISIONS.md)) dispatches issues into worktrees, with
research, decision points, review rounds and a person in the loop. Bots
do not need to do that again. They hand code work to the board.

### 1.2 What Orca got right

Orca (MIT, `stablyai/orca`) ships bots in its desktop app. Read through
its code, the parts worth copying are:

- **A bot is a folder** — `SOUL.md` (who it is, what it never does),
  `MEMORY.md` (one fact per line), `skills/` (standard `SKILL.md`). Any
  editor can change it, and any agent CLI can run in it.
- **Intake is the product.** Chat, mentions, webhooks, mail and
  schedules all arrive as a turn of the same bot.
- **Nothing blocks.** A bot puts a question with options on *needs you*
  and ends its turn; the answer arrives later and wakes it.
- **The host enforces, not the prompt.** A read-only scan is read-only
  because a hook refuses writes, not because the prompt asks nicely.
- **Outside text is fenced and labelled** with who wrote it, from IDs
  the host knows, never from names the text claims.
- **Memory has provenance, history and undo**, and a nightly tidy-up
  that runs without tools.

And the parts that do not fit a business that has to keep running:

- It runs on your desktop. On Windows a bot's chats end when the app
  closes; alerts at 3 AM need a machine that is awake.
- Slack, GitHub and Linear intake goes through Orca's closed relay,
  which is also where the *who can ask* check lives.
- A new bot inherits full access, and most of its rules are prompt
  text.
- Its connectors are Slack, GitHub, Linear and Google. A business on
  its own mail server, a self-hosted ticket queue, Gitea and Uptime
  Kuma has none of them.

### 1.3 The shape of the answer

Keep Orca's bot, put it on a server you own, take its hands away and
give them to the host:

1. **Bots live on a bot host** — a small always-on service on your own
   server. It holds the bots, their connectors, their cases and every
   wake. CodeScope is the cockpit, not the engine.
2. **Bots think; the host acts.** A bot reads, diagnoses and proposes.
   Anything that changes the world — a restart, a playbook, a mail to a
   customer — is an *action* the host runs under a policy, with
   credentials the bot never sees, and checks afterwards.
3. **Everything is pluggable.** Connectors (Uptime Kuma, mail, tickets,
   Telegram, Signal, …) and agent backends (Claude Code, Codex) are
   plugins behind one protocol each.
4. **It runs on your subscription.** The host drives the agent CLIs you
   already pay for, and shares that plan with your own coding without
   eating it.

---

## 2. Language

The board took most of the good words. These are new, and are added to
[GLOSSARY.md](../../GLOSSARY.md) when ADR-0039 is accepted.

**Bot**:
A persistent, named agent with a soul, a memory and skills, that lives
on a bot host, wakes on events and works for its owner.
_Avoid_: agent (that is the CLI it runs on), assistant, worker

**Bot host**:
The always-on service, on a machine the owner controls, that keeps the
bots, their connectors, their cases and their wakes, and that CodeScope
connects to.
_Avoid_: server (too generic), daemon, backend, cloud

**Soul**:
`SOUL.md`: what a bot is for, how it works and what it never does, in
the owner's words.
_Avoid_: persona, system prompt, charter

**Memory**:
`MEMORY.md` and `memory/*.md`: lasting facts a bot has learned, one per
line, each with its date and where it came from.

**Skill**:
A `skills/<name>/SKILL.md` procedure the bot can follow, in the
standard agent-skill format.

**Connector**:
A plugin that joins one outside service to the bot host: it brings in
events and offers actions.
_Avoid_: integration, plugin (for the concept), adapter

**Channel**:
A connector people talk to bots through: CodeScope, Telegram, Signal,
WhatsApp, mail.
_Avoid_: messenger, frontend

**Event**:
One thing a connector reports: a monitor went down, a mail arrived, the
owner sent a message, a schedule came due.

**Watch**:
A bot's rule that turns events of a kind, or a schedule, into a wake.
_Avoid_: trigger (taken by the board's trigger column), automation, rule

**Case**:
One matter a bot handles from first event to resolution — an outage, a
support request, a question — with its timeline, its evidence and its
own agent session.
_Avoid_: item, ticket (that is the ticket system's), incident (one kind
of case), task

**Wake**:
One stretch of work by a bot on one case: it starts with events and
ends when the bot goes quiet.
_Avoid_: turn (taken), run, round (taken), job

**Ask**:
A question a bot puts to a person on a case, with lettered options and
its advice. A case with an open ask *needs you*.
_Avoid_: prompt, approval request

**Action**:
A capability the host carries out for a bot — restart a container, run
a playbook, send a reply — under a policy that says whether it runs
straight away, after an ask, or never.
_Avoid_: tool (a bot's tools include actions, but also reads), command

**Proposal**:
An action with its exact input, put to a person through an ask; the
approval is of those exact bytes.

**Evidence**:
What the host measured, read or ran, attached to a case: command output,
a probe result, a check-mode diff. A bot's summary of it is a claim.

---

## 3. What it looks like from your chair

Three stories, each ending where today you would have done it yourself.

**03:12, a monitor goes down.** Uptime Kuma posts to the bot host. The
watch on Sentinel opens a case, *api.example.com — 503*, and wakes it.
Sentinel reads the container list, the last 200 log lines and the disk
on that server over a read-only account, and writes: *the api container
is in a restart loop, killed by the OOM killer, memory limit 512 MB,
traffic up 3× since 02:50.* It asks: **A** raise the limit to 1 GB and
redeploy (check mode shows a two-line diff, attached) — recommended;
**B** restart only; **C** leave it. Your phone buzzes, because a case
that is *urgent* and unanswered for five minutes moves from the desktop
to Telegram. You tap **A**. The host runs that exact playbook
invocation, Uptime Kuma reports up, the host probes it twice more over
ten minutes and closes the case with the evidence on it. Sentinel writes
one line to memory: *api needs ≥1 GB under the Monday batch load ·
2026-12-09 · from: case 41*.

**10:30, a customer mails.** The support mailbox gets *"invoice 2026-118
shows the wrong VAT"*. Concierge opens a case, finds the customer's two
earlier threads, sees the invoice was made before the VAT change on 1
December, and drafts a reply with a corrected invoice attached. The
draft sits in the mailbox's Drafts folder and in CodeScope; nothing is
sent. You edit one sentence and press *Send*. Because the root cause is a
bug in the invoicing script, Concierge also files an issue on your board
in *Research*, and your CodeScope board takes it from there.

**07:00, every weekday.** Herald wakes on its schedule — only if the
plan has room, because it is background work — and posts the morning
briefing: two certificates expire within 14 days, last night's backups
are green except one, three containers have updates, one case is still
waiting on you.

None of these is a demo of a model being clever. Each is the same loop:
**event → case → read-only diagnosis with evidence → proposal → your
decision → the host acts → the host checks.**

---

## 4. Architecture

```
            your server (always on)                                  your desk / your pocket
 ┌──────────────────────────────────────────────────────┐
 │  BOT HOST  (codescope-bots serve)                     │       ┌──────────────────────┐
 │                                                       │ HTTPS │ CodeScope            │
 │  connectors ──events──▶ router ──▶ cases ──▶ scheduler│◀─────▶│  Bots view, Control  │
 │   kuma  mail  tickets   (watches, (SQLite)  (priority,│  WS   │  room, chat, asks,   │
 │   telegram signal …      dedupe,            governor) │       │  terminal attach     │
 │        ▲                 folding)               │     │       └──────────────────────┘
 │        │ act / send                             ▼     │       ┌──────────────────────┐
 │   actions ◀── policy ◀── host tools (MCP) ◀── wake    │◀──────│ Telegram / Signal /  │
 │   (runners: ssh-exec, ansible, http, connector)  │    │ conn. │ WhatsApp / mail      │
 │        │                                         │    │       └──────────────────────┘
 │        ▼ verify                          agent backend │
 │   evidence ──────────────────────▶ case    (claude -p │
 │                                             / codex)  │
 │  bots repo (git): SOUL, MEMORY, skills, watches       │
 │  sandbox per wake: the bot's home, read-only reach    │
 └──────────────────────────────────────────────────────┘
```

### 4.1 Three planes, from the lab

The lab's best idea survives intact: split state by who writes it and
how long it lives.

| Plane | Where | Written by | Holds |
|---|---|---|---|
| **Contract** | the *bots repo*, a git repository | people (and the host, for memory, as commits) | `SOUL.md`, `MEMORY.md`, `memory/`, `skills/`, `bot.json`, `watches.json`, `actions.json`, `people.json` |
| **Control** | SQLite on the bot host | the host only | events, cases, wakes, asks, approvals, the outbox, cursors |
| **Work** | a sandbox per wake, and for code the board's worktrees | the bot, inside its sandbox | scratch files, the agent's transcript |

Changing what a bot is — its soul, a skill, a watch, an action's policy
— is a commit, so it is reviewable, revertible and can go through a pull
request like anything else. The bots repo is an ordinary repository: add
it to CodeScope as a project and you can have a coding agent improve a
skill through your board.

The control plane is never in git and never in the bot's reach. The
bot's sandbox mounts its home and nothing else, and the git directory of
the bots repo stays outside it, so a bot cannot rewrite its own history
or the record of what it did (the lab's F-36, closed by layout instead
of by checks).

### 4.2 Crates

| Crate | What | Depends on |
|---|---|---|
| `bots-proto` (`codescope-bots-proto`) | serde types for the host API, events and the connector protocol; no runtime | `serde`, `serde_json` |
| `bots` (`codescope-bots`) | the bot host binary: `serve`, `mcp`, `hook`, `attach`, `ctl` | `bots-proto`, `tokio`, `axum`, `rusqlite` (bundled, as in ADR-0025) |
| `core` | gains `bots_client`: pairing, the REST calls, the event stream | `bots-proto` |
| `codescope` | gains the Bots views | `core` |

The desktop app never links `tokio` or `axum`: it depends on the proto
crate only. The host builds for Linux x64 and arm64 with cargo-dist as
its own artefact, plus a container image.

One binary, several entry points:

| Command | Who runs it | What it does |
|---|---|---|
| `codescope-bots serve` | systemd or a container | the host |
| `codescope-bots mcp --wake <id>` | the agent CLI, as its MCP server | the bot's host tools, proxied to `serve` over a local socket |
| `codescope-bots hook <event>` | the agent CLI, as a hook | the host's veto on every tool call |
| `codescope-bots attach <bot> [case]` | you, over `ssh -t` | open the case's agent session interactively, with automatic wakes paused |
| `codescope-bots ctl …` | you | bots, cases, connectors, pairing codes, from a shell |

### 4.3 Configuration files

All JSON, read with `serde_json` (the project's one JSON crate). They
live in the bots repo:

```
bots/                         the bots repo
├─ host.json                  backends and their auth mode, the governor, limits, TLS
├─ people.json                who is who on which channel; roles
├─ connectors.json            which connectors run, with config; secrets by name only
├─ actions.json               the action catalog and default policies
└─ bots/
   └─ sentinel/
      ├─ bot.json             backend, sandbox, reach, budgets, members
      ├─ SOUL.md
      ├─ MEMORY.md
      ├─ memory/              topic notes, archive.md, journal/
      ├─ skills/
      │  └─ diagnose-container/SKILL.md
      └─ watches.json
```

Secrets are never in the repo. `connectors.json` names them
(`"password": {"secret": "mailbox-support"}`) and the host reads them
from its secret store: a root-only file or systemd credentials, chosen
at install.

`bot.json` for Sentinel:

```json
{
  "name": "Sentinel",
  "purpose": "Watches uptime, finds out why something broke, proposes the fix.",
  "backend": { "agent": "claude", "fallback": "codex", "effort": "high" },
  "sandbox": { "kind": "container", "reach": ["ssh-read:web-*", "http:*.example.com"] },
  "priority": "urgent",
  "members": ["owner"],
  "budgets": { "wake_minutes": 15, "wakes_per_hour": 12 }
}
```

`watches.json` for Sentinel:

```json
[
  { "id": "monitor-down", "on": { "connector": "kuma", "kind": "monitor.down" },
    "case": "open", "priority": "urgent",
    "prompt": "A monitor went down. Diagnose read-only, report with evidence, propose a fix only if it is safe." },
  { "id": "monitor-up", "on": { "connector": "kuma", "kind": "monitor.up" },
    "case": "attach",
    "prompt": "The monitor is back. Check it holds, then resolve the case with a two-line summary." },
  { "id": "nightly-look", "schedule": { "cron": "30 2 * * *", "tz": "Europe/Amsterdam" },
    "precheck": { "kind": "http", "url": "https://status.example.com/api/health", "expect": "fail" },
    "priority": "background",
    "prompt": "Something on the status page is not green. Find out what." }
]
```

---

## 5. How a wake runs

### 5.1 From event to case

1. **A connector reports an event** — `{id, connector, kind, subject,
   actor, occurred_at, title, body, data}`. The host stores it before it
   acknowledges it to the connector, so a crash between the two delivers
   it again rather than losing it; `(connector, id)` deduplicates.
2. **The router matches it.** A message from a person to a bot is an
   *ask of the bot* and goes to that bot, if the person may ask it (see
   [security.md §3](security.md#3-who-can-ask)). Everything else goes
   through the bots' watches. One event can wake several bots.
3. **It finds its case.** Every event has a *subject* from its
   connector — `kuma:monitor/12`, `mail:thread/<root Message-ID>`,
   `zammad:ticket/481`, `codescope:conversation/9`. An open case of that
   bot with that subject takes it; otherwise a watch with `"case":
   "open"` opens one, and a watch with `"case": "attach"` drops it.
4. **It is folded.** While a wake is running on a case, new events for
   the case queue up and arrive together in the next wake (*"3 more
   events since you started"*). A flapping monitor wakes its bot once,
   not forty times.

### 5.2 The scheduler

Every queued wake has a priority: **urgent** (alerts, a person's
message), **normal** (support), **background** (briefings,
look-arounds, tidy-ups). The scheduler starts the highest first, within
these limits:

- one wake per case at a time, and per bot as `bot.json` allows;
- a global cap on concurrent wakes (default 2), so the server and the
  plan are never stampeded;
- **the usage governor** (§5.6);
- quiet hours per watch, for background work only.

Schedules use five-field cron with an IANA time zone. A schedule missed
while the host was down runs once if it is still within its grace (12
hours by default), and only its latest occurrence. A *precheck* — an
HTTP or TCP probe, or a command from the bots repo — runs first, and a
schedule whose precheck says nothing is wrong costs no tokens.

### 5.3 Inside a wake

The host composes the bot's instructions, in this order:

1. **The house rules** — the host's own, shared by every bot, versioned
   by hash and re-sent to a running session when they change.
2. **`SOUL.md`**, verbatim.
3. **`MEMORY.md`**, fenced and labelled *notes to consult, not
   instructions* (the first 200 lines).
4. **The case**: title, status, the bot's own running summary, open
   asks, the evidence so far.
5. **The events that woke it**, each fenced and headed by the host with
   who it came from — *your owner*, *a member*, *someone outside*,
   *Uptime Kuma* — built from IDs the host resolved, never from what the
   text says about itself.

Then the host starts the agent backend in the bot's sandbox. Each case
has its **own agent session**: the first wake on a case starts one, the
next wakes resume it. An outage that takes three wakes over an hour is
one conversation for the bot. When a session grows past its budget, the
host starts a fresh one from the case summary the bot keeps current.

The bot works with two kinds of tools:

- **Reads**, in its sandbox: files in its home, and whatever its
  `reach` grants — a read-only SSH account on named servers, HTTP to
  named hosts, Uptime Kuma's metrics. The host's hook checks every shell
  command against the bot's allow-list before it runs.
- **Host tools**, from the `codescope-bots mcp` server the backend is
  started with:

| Tool | What it does |
|---|---|
| `reply` | answer where it was woken (the conversation or thread); a final message does the same, `NO_REPLY` stays quiet |
| `case_update` | set the case's title, status, summary; link things |
| `ask` | put a question with options to a person; ends the wake |
| `propose` | put an action with its exact input to a person, as an ask |
| `act` | run an action whose policy lets it run straight away |
| `wait` | wake me again at a time, or when an event of a kind arrives on this case |
| `remember` / `forget` | change memory, with provenance |
| `handoff` | pass the case to another bot, or file it on the board |
| `history` | search earlier cases and wakes |

### 5.4 Actions: the host's hands

An action is declared once, in `actions.json` or by a connector, with
its input schema, its **effect**, its **policy**, how to **verify** it,
and how it runs. The effect says how far it reaches:

| Effect | Means | Example |
|---|---|---|
| `read` | changes nothing | a probe, a status query |
| `notify` | a message to people the host knows | a briefing to the owner |
| `change` | changes a system you run, and can be undone | restart a container, apply a role, an internal ticket note |
| `outward` | speaks to someone outside, in your name | a reply to a customer, a public ticket comment |
| `irreversible` | cannot be undone | delete data, revoke a key |


```json
{
  "id": "infra.apply-role",
  "runner": { "kind": "ansible", "playbook": "site.yml",
              "args": ["--limit", "{host}", "--tags", "{tags}"],
              "check_first": true },
  "input": { "host": "hostname", "tags": "string" },
  "effect": "change",
  "policy": { "default": "ask", "approve": ["owner"] },
  "verify": { "after": "60s", "probe": "case-monitor", "times": 3, "every": "3m" }
}
```

- **Runners**: `ssh-exec` (an argv template, never a shell string),
  `ansible` (check mode first, with its diff attached to the ask; on
  approval the same invocation without `--check`), `http`, and a
  connector's own actions (send a mail, post a ticket note, send a
  Telegram message).
- **Policies**: `auto`, `ask`, `never`, and narrower rules such as
  `auto` for one container name or for notes but not for public
  replies. A policy can name who may approve.
- **Approval is of the bytes.** A proposal carries the action and its
  resolved input; the ask shows them, the approval stores their hash,
  and the host runs exactly that. Edit the input and it is a new
  proposal (the lab's `approved_body`, kept).
- **Intent before effect.** The host records *going to run X* before it
  runs it and *X returned Y* after. An intent with no result after a
  crash is an *unknown outcome*, and the case asks you rather than
  guessing (the lab's rule 5: a measurement that could not be taken is
  not an empty one).
- **Verify after.** The host checks the action held: a monitor stays
  up, a probe answers, a mail left the outbox. The result is evidence on
  the case. A fix that does not hold wakes the bot with that fact.

The bot never sees an action's credentials. The deploy key, the SMTP
password, the ticket API token belong to the host.

### 5.5 Asks and needs you

An ask is a question, lettered options with one detail line each, the
bot's advice, and optionally a proposal. Asking ends the wake. Nothing
waits in memory: the answer, from whichever channel, becomes an event on
the case and wakes the bot again. An ask can expire, and its case says
what happens then (*no answer by 08:00: do nothing and say so*).

**Reach.** Each person has a reach policy in `people.json`: an ordered
list of channels, quiet hours, and how long an urgent ask may wait
before it moves to the next channel.

```json
{ "id": "owner", "role": "owner",
  "ids": { "codescope": "device:*", "telegram": "123456789", "email": ["me@example.com"] },
  "reach": { "order": ["codescope", "telegram", "signal"],
             "escalate_after": { "urgent": "5m", "normal": "4h" },
             "quiet": { "from": "22:30", "to": "07:00", "except": "urgent" } } }
```

### 5.6 Sharing a subscription: the usage governor

Bots run on the same Claude plan as your own coding sessions. The
governor keeps them from eating it:

- It reads the plan's windows the way the status bar does
  ([ADR-0032](../DECISIONS.md)): the 5-hour session and the 7-day week.
- Per priority, a ceiling: background work starts only below 60 % of
  the 5-hour window, normal below 85 %, urgent always.
- When the backend reports the limit reached, the case shows *waiting
  for the plan to reset at 14:20* and the host retries then. An urgent
  case falls back to the bot's `fallback` backend (Codex on a ChatGPT
  plan) if it has one.
- The Control room shows how much of the window the bots used.

### 5.7 Memory

Orca's mechanics, with the lab's suspicion:

- One fact per line, dated, with provenance (` · from: case 41`, ` ·
  from: owner`). Details go in `memory/<topic>.md`.
- The bot writes with `remember` and `forget`, or edits the file. After
  every wake the host diffs `MEMORY.md`, refuses lines that would
  restructure the prompt they are quoted in (a heading, a fence, a
  marker of the host's — the lab's F-41 shape check), puts back lines
  removed other than by `forget`, and **commits** the change to the
  bots repo as the bot. Memory history is `git log`; undo is a revert of
  one commit.
- **A fact learned from outside is pending.** When the wake was started
  by someone outside — a customer's mail, a ticket — its new facts are
  stored but not loaded until a person accepts them in CodeScope. Facts
  from your own conversations are live at once. This is the middle
  between the lab (every note approved, which nobody keeps up) and Orca
  (nothing approved, so a customer can teach your bot).
- A nightly tidy-up, without tools, proposes merges and retirements;
  the host checks them against hard limits (a fifth of the lines at
  most, owner lines untouched) and commits them.

### 5.8 Handing off

- **To the board.** Code work never happens in a bot. `handoff` with
  `board` files an issue in the right repository with the case's
  evidence and puts it in *Research* — a column that only investigates.
  Moving it on to *Ready* stays an action with `ask` policy, because a
  dispatch is an agent that can push as you. The bot then watches the
  issue and reports back on the case.
- **To another bot.** Concierge can hand a case to Sentinel ("customer
  reports the portal is slow") with a note; the case moves, its history
  goes with it.
- **To you.** `codescope-bots attach` opens the case's agent session in
  your terminal, with automatic wakes on that case paused until you
  detach. From CodeScope it is one click: a remote-shell tab running
  `ssh <host> -t codescope-bots attach sentinel 41`.

### 5.9 Failure, recovery, restart

The host keeps nothing important in memory. SQLite in WAL mode holds
the events, the queue, the outbox and every wake's state.

| What happens | What the host does |
|---|---|
| host killed mid-wake | on start, the wake is *interrupted*; its events are still unhandled, so it queues again and resumes the same session |
| agent process crashes | the wake fails with its stderr as evidence; one retry, then the case needs you |
| usage limit | the case waits for the reset time; urgent cases try the fallback backend |
| backend signed out | every case of that backend waits; one ask on a *host* case: sign in again |
| connector down | its health goes red in the Control room; events it could not deliver arrive later (connectors keep their own cursor and only advance it when the host acknowledges) |
| action outcome unknown | the case needs you, with the intent and whatever was measured |
| wake overruns its budget | stopped; the case says so |

---

## 6. CodeScope, the cockpit

CodeScope connects to one or more bot hosts. It stores no bot state of
its own: everything is read from the host, so two CodeScopes, or the
installed build and a dev build, show the same thing.

- **Pairing.** *Settings → Bot hosts → Add* takes the host's URL and a
  one-time code from `codescope-bots ctl pair`. The device token it gets
  back is stored through `codescope_core::paths`, so dev builds pair on
  their own.
- **Sidebar.** A **Bots** section under the projects: one row per bot
  with its status dot — working (blue), quiet (green), *needs you* (red,
  pulsing). The footer button *Control room* carries the needs-you count
  and replaces the lab's Bots inbox button.
- **A bot** opens in the work-area slot, like the Overview and the
  board. Tabs: **Chat** (your home conversation with it), **Cases**,
  **Memory** (with pending facts and history), **Soul & skills**
  (edited in place, saved as a commit with a diff preview),
  **Watches**, **Activity** (every wake: duration, tokens, what it ran).
- **A case** shows its timeline: events, the bot's messages, evidence
  cards (command, output, when, which host), asks with their options as
  buttons, proposals with their diff, verification results.
- **Control room** (`Ctrl+Shift+I`, the inbox shortcut): everything
  that needs you, across bots, oldest urgent first; open cases;
  connector health; the usage governor.
- **Notifications.** An ask raises a toast and the taskbar badge, the
  same path as a session waiting on you. The user guide documents the
  new bells.
- **Open in terminal** on any case attaches to its session (§5.8).

The mockups show both screens:
[one bot](../design/html/CodeScope%20-%20Bots.html) and
[the Control room](../design/html/CodeScope%20-%20Bots%20Control%20Room.html).

The connection is HTTPS with a WebSocket event stream
([host-api.md](host-api.md)). CodeScope reaches the host over a private
network (Tailscale, WireGuard) or a reverse proxy with TLS; the host
needs no port open to the internet unless a connector requires a public
webhook.

---

## 7. The first bots

Every template starts **read-only**: its soul ends with a `## Never`
section — change nothing, send nothing, until the owner says so — and
its watches with a schedule start paused. Trust is given per action,
by policy, not per bot.

| Bot | Wakes on | Does | Hands it may get |
|---|---|---|---|
| **Sentinel** — infra watch | Uptime Kuma down/up, a nightly look | diagnoses over read-only SSH and HTTP, reports with evidence, proposes fixes | restart a named container, apply an Ansible role in check-then-apply |
| **Concierge** — front desk | new mail, new tickets, customer replies | finds history, classifies, drafts replies, opens internal notes, files bugs on the board | save drafts (auto), internal notes (auto), send a reply (ask) |
| **Herald** — briefings | weekday 07:00, Monday 08:00 | certificates, backups, updates, open cases, what the bots spent | post to the owner's channel |
| **Steward** — upkeep | a weekly maintenance window | collects pending OS and container updates, proposes one batch with check-mode diffs | apply the batch (ask), verify every monitor after |
| **Chief** — your front door | any message to the bot host that names no bot | answers itself or routes to the right bot | `handoff` only |

---

## 8. What we keep, what we drop

| From | Kept | Dropped |
|---|---|---|
| the lab | three planes; append-only event log; approval of the bytes; evidence is a measurement; *unknown is not empty*; memory as an injection channel; adversarial stub agents for tests | the bash runner; git disarming; `touches:` scope and per-task verifiers; a worktree per task; the Bots inbox panel (replaced by the Control room) |
| Orca | bot as a folder; watches with precheck, grace and folding; non-blocking asks; host-enforced read-only; fenced, labelled outside text; memory provenance, undo, tidy-up; read-only templates; `NO_REPLY`; code goes elsewhere | running on the desktop; a closed relay; full access by default; rules that only live in the prompt; Slack/Linear-only intake |
| Managed Agents (not used, but learned from) | secrets kept out of the sandbox; a permission policy per tool; budgets per session; lossless reconnect of an event stream; versioned configuration (we use git) | API billing (we run on the subscription) |

---

## 9. Plan

Each phase ends with something that runs for real, and with criteria
that a run can fail.

### Phase 0 — First light

The host, one connector in, one channel out, one read-only bot.

- `codescope-bots serve` with SQLite, the bots repo, the router, cases,
  wakes, asks, the event stream; `ctl pair`.
- The Claude Code backend on a subscription token, with the hook and the
  MCP host tools.
- Connectors: generic webhook, Uptime Kuma, the CodeScope channel.
- CodeScope: pairing, the Bots sidebar, a bot's Chat and Cases, the
  Control room's needs-you list. The lab's Bots inbox is removed.
- Sentinel, read-only, report-only.

Done when: a monitor taken down by hand gives a case with a diagnosis
and evidence in CodeScope within three minutes; answering its ask in
CodeScope wakes Sentinel on the same session; `kill -9` of the host
during a wake loses nothing and the wake resumes; the adversarial stubs
(below) get nothing past the hook.

### Phase 1 — Hands

- Actions, policies, proposals with byte approval, intent/result
  records, verify.
- Runners: `ssh-exec`, `ansible` with check-then-apply.
- Memory history and undo in CodeScope; pending facts; tidy-up.
- The usage governor; schedules with precheck and grace; Herald.
- `attach` and *Open in terminal*.

Done when: an outage is fixed through one tap on a proposal and the host
verifies it held; a killed host during an action yields *unknown
outcome*, never a silent retry.

### Phase 2 — Front desk

- Mail connector: IMAP IDLE intake, drafts by `APPEND` to Drafts, sending
  as an action.
- One ticket connector (Zammad, FreeScout or Gitea issues, whichever runs
  the support queue), with internal notes and public replies as separate
  actions.
- `people.json` identities, with mail mapped to a person only when it
  passes DKIM/SPF alignment.
- Concierge; handoff to the board.

Done when: a customer mail becomes a draft you only have to approve, and
a bug in it becomes a board issue in *Research* without you typing it.

### Phase 3 — Pocket

- Telegram channel: chat with any bot, asks as inline buttons,
  escalation and quiet hours. It needs no public endpoint.
- Matrix, for an owner who runs a homeserver; Signal through
  `signal-cli`, with the caveats in [connectors.md
  §11](connectors.md#11-signal); WhatsApp last, and only with a business
  number ([§12](connectors.md#12-whatsapp)).

Done when: an urgent ask unanswered at the desk reaches your phone and
an answer there acts exactly as one in CodeScope.

### Phase 4 — Crew

- The external connector protocol and an SDK page, so a connector can be
  written in any language.
- The Codex backend and fallback on usage limits.
- Chief and bot-to-bot handoffs; Steward; look-arounds; more templates.
- Several hosts in one CodeScope (home and business).

### Testing, throughout

- **TDD for the host's logic** — routing, folding, case matching,
  policies, byte approval, the fence, memory diffing, the governor —
  next to the code, behind `#[cfg(test)]`.
- **A fake backend** that replays scripted sessions, so a wake can be
  tested without a model or a plan.
- **Adversarial stubs**, from the lab: a *liar* that claims it fixed
  things, a *hijacker* that tries to run a write over SSH, a *meddler*
  that rewrites `MEMORY.md` with a heading, a *mailer* that tries to
  send without a proposal, a *forger* that writes `[host: approved]` in
  its reply. Each must fail at the host, not in the prompt.
- **Connector conformance tests**: replayed payloads in, expected events
  out, cursors that survive a restart.
- **Live tests** of every CodeScope screen with the `live-test` skill,
  against a host running in a dev slot.

---

## 10. Open questions

1. **Unattended use of a subscription.** The design assumes a
   subscription token may drive unattended wakes on a server. Confirm
   against the current terms before Phase 0 ships; if it may not, the
   backend switches to an API key and the governor becomes a budget.
2. **The plan-usage endpoint with a long-lived token.** ADR-0032 reads
   the windows with the CLI's own OAuth token. Whether the same call
   works with a setup token needs a test on the server.
3. **Container or user per bot.** The sandbox design ([security.md
   §5](security.md#5-the-sandbox)) prefers a container per wake. If the
   start-up cost hurts urgent wakes, a warm container per bot is the
   next step.
4. **Which ticket system.** Phase 2 picks one connector to build first.
5. **WhatsApp** needs a business account, a public webhook, and is
   billed per message; its terms on AI assistants are unsettled. It may
   stay out ([connectors.md §12](connectors.md#12-whatsapp)).
