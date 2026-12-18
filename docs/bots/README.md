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
| [phone.md](phone.md) | the page the host serves to your phone: asks, cases, chat, notifications |
| [agent-backends.md](agent-backends.md) | how the host runs Claude Code and Codex on a subscription |
| [new-bot.md](new-bot.md) | making a bot and its connections by talking to it, and Chief |
| [install-a-host.md](install-a-host.md) | running a host on Linux with Sentinel, from the example bots repo |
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
- **The first task cost more than the work.** F-45: writing the task,
  capturing its evidence and reviewing the diff cost more than writing
  the patch, and no second run ever showed whether that would fall.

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
4. **It runs on your subscription**
   ([agent-backends.md §3](agent-backends.md#3-authentication-and-the-subscription)).
   The host drives the agent CLI you already pay for, and shares that
   plan with your own coding without eating it.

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
A connector the owner talks to bots through: CodeScope, Telegram,
Signal, WhatsApp, mail.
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

**Tainted**:
Said of a case from the first event on it that someone outside wrote.
What a tainted case teaches a bot waits for the owner, and its actions
ask first.
_Avoid_: untrusted case, external case

**Wake**:
One stretch of work by a bot on one case: it starts with events and
ends when the bot goes quiet.
_Avoid_: turn (taken), run, round (taken), job

**Ask**:
A question a bot, or the host, puts to the owner on a case, with
lettered options and advice. A case with an open ask *needs you*.
_Avoid_: prompt, approval request

**Action**:
A capability the host carries out for a bot — restart a container, run
a playbook, send a reply — under a policy that says whether it runs
straight away, after an ask, or never.
_Avoid_: tool (a bot's tools include actions, but also reads), command

**Proposal**:
An action with its exact input, put to the owner through an ask; the
approval is of those exact bytes.

**Evidence**:
What the host measured, read or ran, attached to a case: command output,
a probe result, a check-mode diff. A bot's summary of it is a claim.

In these documents *the host* is short for the bot host. The glossary's
*Host* — GitHub, Gitea — is called the *Git host* here. *Needs you* is
the board's term, widened: a case with an open ask needs you the way a
dispatch does.

---

## 3. What it looks like from your chair

Three stories, each ending where today you would have done it yourself.

**03:12, a monitor goes down.** Uptime Kuma posts to the bot host. The
watch on Sentinel opens a case, *api.example.com — 503*, and wakes it.
Sentinel reads the container list, the kernel's OOM lines and the free
memory on that server over a read-only account, and writes: *the api
container is in a restart loop, killed by the OOM killer, memory limit
512 MB, traffic up 3× since 02:50.* It asks: **A** raise the limit to
1 GB and redeploy (check mode shows one changed line, attached) —
recommended; **B** restart only; **C** leave it. Your phone buzzes,
because a case that is *urgent* and unanswered for five minutes moves
from the desktop to Telegram. You tap **A**. The host runs that exact
playbook invocation, Uptime Kuma reports up, the host probes it at one
minute and three more times over the next nine, and closes the case on
those readings. Sentinel remembers one line: *api needs ≥1 GB under the
Monday batch load · 2026-12-09 · from: case 41*.

**10:30, a customer mails.** The support mailbox gets *"invoice 2026-118
shows the wrong VAT"*. Concierge opens a case, finds the customer's two
earlier threads, sees the invoice was made before the VAT change on 1
December, and drafts a reply that explains it and says a corrected
invoice follows. It has no hands in the invoicing system, so making that
invoice is yours, and the case says so. The draft waits in CodeScope,
with a copy in the mailbox's Drafts folder to read on your phone;
nothing is sent. You change one sentence in CodeScope and press *Send*,
and the host sends exactly that text. Because the root cause is a bug in
the invoicing script, Concierge also files an issue on your board, in
*Todo*. When you drag it into *Research*, your board takes it from
there.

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
| **Contract** | the *bots repo*, a git repository | the owner, and the host for memory, as commits | `SOUL.md`, `MEMORY.md`, `memory/`, `skills/`, `bot.json`, `watches.json`, `actions.json`, `reads.json`, `owner.json` |
| **Control** | SQLite on the bot host | the host only | events, cases, wakes, asks, approvals, the outbox, cursors |
| **Work** | a sandbox per wake, with a scratch directory per case; for code, the board's worktrees | the bot, inside its sandbox | scratch files, the agent's transcript |

Changing what a bot is — its soul, a skill, a watch, an action's policy
— is a commit, so it is reviewable, revertible and can go through a pull
request like anything else. The bots repo is an ordinary repository: add
it to CodeScope as a project and you can have a coding agent improve a
skill through your board. A bot can propose such a commit about itself,
in a chat with you, and you tick the rights it gets
([new-bot.md](new-bot.md)).

The control plane is never in git and never in the bot's reach. A wake
sees its bot's folder read-only, exported from the commit the host
follows, and nothing else of the repository; the git directory stays
outside, so a bot cannot rewrite its own soul, its history or the record
of what it did (the lab's F-36, closed by layout instead of by checks).

### 4.2 Crates

| Crate | What | Depends on |
|---|---|---|
| `bots-proto` (`codescope-bots-proto`) | serde types for the host API, events and the connector protocol; no runtime | `serde`, `serde_json` |
| `bots` (`codescope-bots`) | the bot host binary: `serve`, `mcp`, `hook`, `sandbox`, `relay`, `connect`, `attach`, `ctl` | `bots-proto`, `tokio`, `axum`, `rusqlite` |
| `core` | gains `bots_client`: pairing, the REST calls, the event stream | `bots-proto` |
| `codescope` | gains the Bots views | `core` |

- `rusqlite` with its bundled SQLite is the crate
  [ADR-0025](../DECISIONS.md) brought in to read OpenCode's database;
  the host reads and writes with it. The host's database is the one
  piece of on-disk state in this design that is not JSON, which ADR-0039
  records as a deliberate exception.
- The desktop app gains no server code: it depends on the proto crate.
  It already links `tokio` through `reqwest`'s blocking client; it gains
  no `axum`.
- The `bots` crate builds on every platform, so `cargo clippy
  --workspace` and the tests keep running on Windows; what needs Linux
  (the sandboxes and their sockets) sits behind `cfg(unix)`. It runs
  from two container images, built on the owner's machine with Docker
  Compose ([install-a-host.md](install-a-host.md)).

One binary, several entry points:

| Command | Who runs it | What it does |
|---|---|---|
| `codescope-bots serve` | the host's container | the host |
| `codescope-bots mcp` | the agent CLI, as its MCP server | the bot's host tools, proxied to `serve` over the wake's own socket |
| `codescope-bots hook <event>` | the agent CLI, as a hook | the host's veto on every tool call |
| `codescope-bots sandboxes` | a container that ends before the others start | makes the folders the sandboxes mount |
| `codescope-bots sandboxed` | a sandbox's container, as its root process | takes one job from the host, runs it as the agent's user, and ends ([security.md §5](security.md#5-the-sandbox)) |
| `codescope-bots terminal <socket>` | `attach` | joins your terminal to the session's |
| `codescope-bots sandbox -- <agent>` | `sandboxed` | starts the relay to the wake's egress socket, then becomes the agent CLI |
| `codescope-bots relay` | `sandbox`, in a wake's container | listens on `127.0.0.1:8080` and carries each connection to the wake's egress socket |
| `codescope-bots connect <host> <port>` | `ssh`, as its `ProxyCommand` | a tunnel through the wake's egress socket |
| `codescope-bots attach <bot> [case]` | you, over `ssh -t` | open the case's agent session interactively, in the wake's sandbox and under its hook (§5.8) |
| `codescope-bots ctl …` | you | pairing codes, devices and secrets, from a shell |

**Where the host keeps things.** The host resolves every directory in
one `paths` module, the way `codescope_core::paths` does for the
desktop: configuration in `/etc/codescope-bots`, state in
`/var/lib/codescope-bots`, sockets in `/run/codescope-bots`.
`CODESCOPE_BOTS_DEV=<slot>` moves all three to folders of that slot
(`codescope-bots.dev`, or `codescope-bots.dev.<slot>` for a named one)
and the API from port 7341 to another, with the same name rules as
`CODESCOPE_DEV`, so a dev host runs next to a real one on the same
machine. Two named slots can land on the same port; `CODESCOPE_BOTS_PORT`
sets it by hand. A dev host hears hooks on that port only, and leaves
`host.json`'s `hooks.listen` to the real host. `codescope-bots paths`
prints what it resolved.

### 4.3 Configuration files

All JSON, read with `serde_json` (the project's one JSON crate). They
live in the bots repo:

```
bots/                         the bots repo
├─ host.json                  backends and their auth mode, the governor, limits, TLS
├─ owner.json                 the owner's identity on each channel, and reach
├─ connectors.json            which connectors run, with config; secrets by name only
├─ actions.json               the action catalog and default policies
├─ reads.json                 the read commands bots may run, as argv templates
└─ bots/
   └─ sentinel/
      ├─ bot.json             backend, sandbox, reach, actions, budgets
      ├─ SOUL.md
      ├─ MEMORY.md
      ├─ memory/              topic notes, archive.md, journal/
      ├─ skills/
      │  └─ diagnose-container/SKILL.md
      └─ watches.json
```

Secrets are never in the repo. `connectors.json` names them
(`"password": {"secret": "mailbox-support"}`) and the host reads them
from its secret store, a folder only root reads; `ctl secret` puts them
there. A secret's name is a file name there, in lowercase letters,
digits, `.`, `_` and `-`, and no connector may name one of the host's
own (`claude-oauth-token`, `bots-repo-key`, `bots-repo-token`,
`bot-reader-key`), so a
commit cannot have the host send its Claude token to an address of the
commit's choosing.

`connectors.json` keys each connector by its name, which starts the
subjects of its events and the path its service posts to
(`/hooks/<name>`), with its `type`: `kuma`, `webhook`, `repo-push`,
`mail`, `freescout`, `board`, or `api` for any service with an HTTP API
([connectors.md](connectors.md)). A name takes lowercase letters,
digits and `-`, and is not `host` or `codescope`.

```json
{ "kuma": { "type": "kuma", "url": "http://kuma.lan:3001",
            "token": { "secret": "kuma-hook" },
            "metrics_key": { "secret": "kuma-metrics" } },
  "bots-repo": { "type": "repo-push",
                 "signature": { "secret": "bots-repo-hook" } } }
```

`host.json` names the host (`name`), where hooks are heard besides the
API's port (`hooks.listen`, a private address, read at start;
[host-api.md §1](host-api.md#1-transport)), the most wakes that run at
once (`max_wakes`, default 2), how long the audit log keeps (`audit_days`,
default 365), and the backends a bot can choose: `claude` (Claude Code
on the owner's subscription), `claude-api` (the same CLI on an API key)
and, once it qualifies, `codex`. A bot may name only backends listed
here.
`background_without_reading` (default `false`) lets background work run
when the host has no reading of the plan, as on a setup token (§5.6).

```json
{ "name": "ops", "max_wakes": 2,
  "backends": { "claude": { "auth": "subscription" },
                "claude-api": { "auth": "api_key" } } }
```

`bot.json` for Sentinel:

```json
{
  "name": "Sentinel",
  "purpose": "Watches uptime, finds out why something broke, proposes the fix.",
  "backend": { "agent": "claude", "fallback": "claude-api", "effort": "high" },
  "sandbox": { "kind": "container" },
  "reach": { "ssh": ["web-*"], "http": ["*.example.com"],
             "reads": ["docker-ps", "docker-logs", "kernel-oom", "free", "df", "http-get", "search"] },
  "actions": [],
  "priority": "urgent",
  "budgets": { "wake_minutes": 15, "wakes_per_hour": 12, "parallel_wakes": 1,
               "turns": 40 }
}
```

`actions` lists the actions this bot may `act` on or `propose`; the host
refuses every other action for it, whatever `actions.json` allows. A new
bot starts with none.

`watches.json` for Sentinel:

```json
[
  { "id": "monitor-down", "on": { "connector": "kuma", "kind": "monitor.down" },
    "case": "open", "priority": "urgent",
    "prompt": "A monitor went down. Diagnose read-only, report with evidence, propose a fix only if it is safe." },
  { "id": "monitor-up", "on": { "connector": "kuma", "kind": "monitor.up" },
    "case": "attach",
    "prompt": "The monitor is back. Check it holds, then ask to resolve the case with a two-line summary." },
  { "id": "nightly-look", "schedule": { "cron": "30 2 * * *", "tz": "Europe/Amsterdam" },
    "precheck": { "kind": "http", "url": "https://status.example.com/api/health", "expect": "fail" },
    "priority": "background",
    "prompt": "Something on the status page is not green. Find out what." }
]
```

A watch has `on` or `schedule`, never both. The case it opens is an
`incident` unless it says `"kind": "support"` or `"chat"`; the kind
decides what evidence closes the case (§5.9). Its `priority` falls back
to the bot's. A schedule has `cron`, `tz` and optionally `grace`; a
precheck, which only a schedule has, is one of
`{ "kind": "http", "url": … }`, `{ "kind": "tcp", "address": "db-1:5432" }`
or `{ "kind": "command", "path": "checks/backup-age.sh" }` (a path in the
bots repo, exit 0 is ok), each with `"expect": "fail"` or `"ok"`: the
result that wakes the bot.

Every file is read strictly: a field the host does not know, such as a
misspelt `priorty`, refuses the commit instead of being ignored, and so
do an identity in `owner.json` on a channel that has none (`Telegarm`)
and a backend that `host.json` does not list.

### 4.4 The bots repo on the host

The host keeps its own clone of the bots repo and follows one branch of
a remote you choose: the branch the clone's `HEAD` is on, on the remote
the clone's own config names for it (`origin` by default), so
`git clone -b <branch>` chooses it (`main` by default).

- It fetches every minute, right after a commit of its own or an answer
  to an ask, or when the remote's push webhook says so (a `repo-push`
  hook, [connectors.md §5](connectors.md#5-generic-webhook)), and
  fast-forwards. A wake gets the bot's folder at the commit whose
  configuration the host serves, with the bot's memory files as they
  are at `HEAD`: the host exports them into the wake's directory. A file
  changed in the working tree, by anyone, never reaches a wake; the
  working tree follows `HEAD` wherever nobody changed it and no folder
  above the file is a link.
- A bot that is made or removed from CodeScope is a commit the host
  pushes before it counts ([new-bot.md §7](new-bot.md#7-on-the-host)).
- The host's own commits — memory, files saved from CodeScope — are
  made on the commit the clone's `HEAD` is at, through a scratch index,
  so a file changed in the working tree never reaches one. Git finds no
  repository but the clone itself and reads only the clone's own config.
  The commits are pushed at once, with what the host's secret store
  holds for this repository only: a token, `bots-repo-token`, for a
  remote over HTTPS, or a deploy key, `bots-repo-key`, for one over SSH.
  The token goes to the remote's own server alone, never over plain
  `http` and never after a redirect. Without either, git reaches the
  remote as the clone's config says. Git and `ssh` never ask for
  anything and give up on a remote that stops answering, and a fetch or
  push still running after a minute fails the round. A host without a
  clone makes one from `CODESCOPE_BOTS_REPO` when it starts. If the
  remote moved on, the host rebases its
  commits onto it. A memory commit appends lines to a file the owner
  may also have appended to meanwhile; that conflict, lines added at
  the same place on both sides, the host settles by keeping both sides'
  lines, the remote's first.
- Any other conflict stops syncing and raises an ask on the *host* case
  instead of guessing: lines both sides changed, a commit in the clone
  that is not one of the host's memory commits, or one the remote held
  before and lacks now, as after a force push. The host never pushes
  back what the remote dropped. *Sync again* tries once more after you
  changed the remote; *Take the remote's* drops the commits the ask
  names one by one, and puts what the bots remembered after the ask on
  top of the remote's. Until you answer, the host neither pulls nor
  pushes, and its own commits stay in the clone.
- The host reads its configuration again at each new `HEAD`, from the
  commit rather than the working tree. A commit it refuses becomes an
  event on the host case with the first problem it found, the host's
  secrets left out, and the host keeps the configuration it accepted
  last, across a restart too. A running wake keeps the configuration it
  started with. The image `host.json` names for wakes is read when the
  host starts: a new one takes effect at the next start, and a value
  that is no image name is refused with the rest of the commit.
- Whoever can push to that branch can change what bots may do, so
  protect it on the Git host the way you protect production. A commit
  that changes `actions.json`, `reads.json`, `owner.json`,
  `connectors.json`, `host.json` or a `bot.json` becomes an event on the
  host case, with its author and diff: a change of policy is never
  silent. A merge counts with each file it holds other than one of its
  parents. When the history was rewritten, the policy files that differ
  from the last commit the host described are one more event, and a
  commit git cannot describe is an event that says so. The host writes
  down how far it described, so after a restart it describes what it
  missed. The diff leaves out the host's secrets and any line shaped
  like one.

---

## 5. How a wake runs

### 5.1 From event to case

1. **A connector reports an event** — `{id, connector, kind, subject,
   actor, occurred_at, title, body, data}`. The host stores it before it
   acknowledges it to the connector, and `(connector, id)` deduplicates.
   For a connector that pulls (IMAP, Telegram) that makes delivery at
   least once; a webhook cannot be asked again, so connectors that are
   posted to also reconcile from the service's own state
   ([connectors.md §3](connectors.md#3-delivery-identity-and-subjects)).
2. **The router matches it.** A message from the owner to a bot goes to
   that bot. Nobody else steers a bot: a customer's mail or ticket can
   open or join a case through a watch, and that is all it can do (see
   [security.md §3](security.md#3-who-can-ask)). Everything that is not
   the owner's message goes through the bots' watches. One event can
   wake several bots.
3. **It finds its case.** Every event has a *subject* from its
   connector — `kuma:monitor/12`, `mail:thread/<root Message-ID>`,
   `freescout:conversation/481`, `codescope:case/c_41`. An open case of that bot
   with that subject takes it; an issue on the board is the one subject
   several cases of a bot can hold, and each of them gets its events
   ([connectors.md §13](connectors.md#13-the-board)). For a watch with
   `"case": "open"`, a case
   of that subject resolved less than a day ago (`reopen_within` on the
   watch) reopens, and otherwise a new case opens, linked to an older
   one if there is one (*follows case 41*). A watch with `"case":
   "attach"` only joins an open case and never reopens one, so a
   `monitor.up` after you resolved the case stays quiet; without an open
   case its event is dropped, in the log. An attach watch with
   `"wake": false` puts its event on the open case and wakes no one; the
   case's next wake, for whatever reason, reads it, and an answered ask
   queues none for it. That is for what needs no answer from the bot,
   such as a colleague's note on a ticket. A message from you goes to
   the bot it names; without one, to whichever bot holds the case of
   its subject, so writing on a case reaches that case's bot; and only
   then through the watches and to `default_bot`. With no open or
   recent case it opens a `chat` case. One that names a bot that does
   not exist lands on the host case.
4. **It is folded.** While a wake is running on a case, new events for
   the case queue up and arrive together in the next wake (*"3 more
   events since you started"*). A flapping monitor wakes its bot once,
   not forty times. While a case has an open ask, its new events wait
   for the answer (§5.5).
5. **It may taint the case.** The first event on a case that someone
   outside wrote — a customer's mail, a ticket, a form — marks the case
   *tainted*, for good. So does a read whose output can hold a
   stranger's words, a log or a fetched page, unless its template says
   `"outside": false` ([security.md R6](security.md#r6--memory-is-input)). In a tainted case, what the bot learns waits for
   you (§5.7), and actions that would run straight away ask first
   (§5.4).

### 5.2 The scheduler

Every queued wake has a priority: **urgent** (alerts, a message
from you), **normal** (support), **background** (briefings,
look-arounds, tidy-ups). A case has the highest priority of the events
its watches brought it; a message from you is answered first, and leaves
the case's own priority as it is, *normal* for a chat. The scheduler
starts the highest first, within these limits:

- one wake per case at a time, and per bot `budgets.parallel_wakes`
  from `bot.json` (default 1) on different cases;
- while an ask is open on a case, a wake for it starts only for an
  urgent event, a message from you or the answer, however early the
  other events came in;
- `wakes_per_hour` per bot, for every wake but an urgent one;
- a global cap on concurrent wakes (default 2), so the server and the
  plan are never stampeded;
- **the usage governor** (§5.6);
- quiet hours per watch, for background work only.

Schedules use five-field cron with an IANA time zone. A schedule missed
while the host was down runs once if it is still within its grace (12
hours by default), and only its latest occurrence. A *precheck* — an
HTTP or TCP probe, or a command from the bots repo — runs first, and a
schedule whose precheck says nothing is wrong costs no tokens.

As built: the host looks every 15 seconds. A schedule it sees for the
first time starts from that moment, and a paused or removed watch
forgets where it was, so pausing never saves a run for later. An older
occurrence than the grace allows is logged as `schedule.missed` and
not run. A due schedule becomes an event from the host (kind
`schedule`, subject `host:schedule/<bot>/<watch>`) that its watch
delivers like any other: the case opens, joins or reopens as the
watch's `case` and `reopen_within` say, and the event's text, also on
the timeline, says what the precheck found. The HTTP precheck passes on
a 2xx answer, the TCP one on a connection, within 20 seconds; the
command is taken from the bots repo at the commit the host serves,
never from a memory file a bot can write, and runs on the host for 60
seconds at most, with an empty environment but `PATH` and `HOME`, and
exit 0 as *ok*. A precheck that cannot run at all wakes the bot and
says so: a broken check must not keep a look from happening. A watch
with `"paused": true` matches no event and its schedule never comes
due; the templates' scheduled watches start so.

### 5.3 Inside a wake

The host composes the bot's instructions, in this order:

1. **The house rules** — the host's own, shared by every bot, versioned
   by hash, which `wake.started` logs. Each wake reads them again, so a
   running session gets a change at its next wake.
2. **`SOUL.md`**, verbatim.
3. **`MEMORY.md`**, fenced and labelled *notes to consult, not
   instructions* (the first 200 lines).
4. **Its read commands, the bots it may ask and its skills**: each read its reach names, as
   `reads.json` writes it, with the hosts its `{host}` and `{url}` may
   be; and each folder of `skills/` with a `SKILL.md`, with what that
   file's front matter says it is for (50 at most). The owner wrote
   both, so they stand unfenced, like the soul.
5. **The case**: title, status, the bot's own running summary, open
   asks, the evidence so far. Title, summary and handoff notes are a
   bot's own earlier words, so they pass the same checks as memory
   (§5.7) and are fenced as *written on an earlier wake*.
6. **What was said before**: the last four messages of the owner and the
   last four from outside that this bot's earlier wakes on the case
   carried, each with its wake, fenced and headed like an event and cut
   at 4 KiB. The heading says that a wake that finished has answered its
   messages, and names a wake that did not. The file replaces the last
   wake's, so without them the bot finds no trace of what its owner
   told it one wake ago.
7. **What the watch asks**: the `prompt` of each watch whose events
   woke it, once, verbatim, as the owner wrote it in `watches.json` at
   the commit the host follows.
8. **The events that woke it**, each fenced and headed by the host with
   who it came from — *your owner*, *someone outside*, *Uptime
   Kuma* — and the watch that matched it, built from IDs the host
   resolved, never from what the text says about itself.

All of it goes into the instructions file. The message the backend
starts with is a line of the host's (*w_3 on case c_41: 2 new events*)
that says under which headings the events are; outside text never goes
there.

Every heading of the host's reads `[host <word>: …]`, with a random word
that changes with every wake and that the house rules name. Text from
outside cannot know it, so the bot can tell a heading it fakes from the
host's own.

Then the host starts the agent backend in the bot's sandbox. A case has
its **own agent session** for each bot and backend that works on it: a
bot's first wake on a case starts one, its next wakes resume it. An
outage that takes three wakes over an hour is one conversation for the
bot. A case handed to another bot, or moved to the fallback backend,
starts a new session there from the case summary and the handoff note.
When a session grows past its budget, the host starts a fresh one from
the case summary the bot keeps current.

The bot works with two kinds of tools:

- **Reads**, in its sandbox: files in its home (read-only) and in
  `/work`, the case's scratch directory; and the read commands its
  `reach` grants. Each read command is an argv template from
  `reads.json` with typed slots, such as `ssh {host} docker logs --tail
  {lines} {container}`. The host's hook checks every shell command
  against those templates before it runs; nothing else runs
  ([security.md §4](security.md#4-the-wakes-tool-policy)).
- **Host tools**, from the `codescope-bots mcp` server the backend is
  started with:

| Tool | What it does |
|---|---|
| `reply` | write to the owner: on the case's timeline in CodeScope, and on the channel the owner's message came in on. Never to someone outside. `cites` names the read commands it rests on, and the host puts what each returned on the case as evidence; on an incident, a reply after reads must cite. A final message does the same when the wake sent no `reply`; `NO_REPLY` alone stays quiet |
| `case_update` | set the case's title, status, summary; link things. *Resolved* needs evidence (§5.9) |
| `ask` | put a question with options to the owner; ends the wake |
| `withdraw` | take back an open ask that events overtook |
| `overview` | read what stands open on the host: every bot's open cases (a tainted case's title withheld), the asks waiting on the owner, the wakes of the last day and week with what they cost, and the plan |
| `issues` | read the open issues, number and title, of a repository `board.file` files in, before filing a bug; only for a bot with `board.file`, and it taints the case ([connectors.md §13](connectors.md#13-the-board)) |
| `follow_issue` | have this case follow an issue that is on the board already, so its comments, pull requests and close reach this case too; only for a bot with `board.file` |
| `code` | search the source code of a repository this bot's `reach.code` names, read a file or list a folder, at the newest commit; it taints the case ([below](#source-code)) |
| `look_up` | make one of this bot's reads of a connected service; the host adds the key, and the answer taints the case unless the owner said it can't hold outside text ([connectors.md §14](connectors.md#14-a-service-with-an-http-api)) |
| `propose` | put one of this bot's actions with its exact input to the owner, as an ask |
| `propose_self` | put who this bot is, or a change of it, to the owner: its soul, its skills, when it wakes and the rights it asks for, each with a tick of its own; only in a chat the owner started, without outside text ([new-bot.md](new-bot.md)) |
| `connect` | have a service connected that the host has no connection with: a separate wake works out how, and the owner gets a form for the key; only in a chat the owner started, without outside text ([new-bot.md §8](new-bot.md#8-a-connection-made-in-the-conversation)) |
| `connect_mailbox` | have a mailbox of the owner's connected, by the address they wrote in such a chat: the host finds its servers, and the owner gets a form for the password ([new-bot.md §8.4](new-bot.md#84-a-mailbox)) |
| `act` | run one of this bot's actions whose policy lets it run straight away |
| `wait` | wake me again at a time, or when an event of a kind arrives on this case |
| `remember` / `forget` | the only way to change memory; checked at the call, with provenance |
| `ask_bot` | put a question to another bot, one its `reach.bots` names; the answer wakes this bot on this case (§5.8) |
| `answer_bot` | answer the bot that put a question to this one, on the case it came in on; again when there is news |
| `bots` | list the owner's other bots: what each is for, when it wakes, what it may reach, whether it works now; only for the `default_bot`, as the next two ([new-bot.md §6](new-bot.md#6-chief)) |
| `hand_over` | move this chat to another bot for good, with a note (§5.8) |
| `propose_bot` | ask the owner to make a bot: its name, one line on what it is for, what the owner said; only in a chat the owner started, without outside text |
| `history` | list this bot's other cases, or read how one went: its summary, what was said, the actions that ran and whether they held. On a case someone outside wrote on, only the cases of the same subject or sender ([security.md R2](security.md#r2--outside-text-is-data)); reading a tainted case taints this one |

Anything for someone outside — a customer's reply, a public ticket
comment — is an `outward` action (`mail.send`, `ticket.reply`), proposed
and approved like any other.

#### Source code

A bot looks in a repository with `code`: `search` gives the lines that
match, `path` a file or a folder. `reach.code` in `bot.json` names the
repositories, each a right you tick ([ADR-0046](../DECISIONS.md)):

- one the board files in, as `board.file` names it (`git/acme/portal`).
  The host fetches its default branch with the board's token, so there is
  nothing to set up.
- one of `host.json`'s `repos`, by its name, at its `branch`. The host
  signs in with `repo-<name>-key` over SSH or `repo-<name>-token` over
  HTTPS, when its secret store holds one.

The host keeps a bare copy of the newest commit alone, in `code` in its
state folder. For a look more than two minutes after the last one it asks
for the newest commit, and fetches that whole into a copy of its own; the
copy before stays until the next. A first fetch that takes long goes on,
and the bot is told to try again. When a fetch fails, the copy that is
there is used, and the answer says that it can be old.
A repository that leaves the configuration loses its copy at the next
fetch. Git does the searching and reading in that copy: nothing is checked
out, nothing of it runs, and a wake gets only the lines it asked for.

A private key, a secret of the host's and whatever has the shape of one are
held back from a file. In a search, a line with one of them matches
nothing, so a bot cannot guess it character by character.

### 5.4 Actions: the host's hands

An action is declared once, in `actions.json` or by a connector, with
its input schema, its **effect**, its **policy**, how to **verify** it,
and how it runs. The effect says how far it reaches:

| Effect | Means | Example |
|---|---|---|
| `read` | changes nothing | a probe, a status query |
| `notify` | a message to the owner | a briefing |
| `change` | changes a system you run, and can be undone | restart a container, apply a role, an internal ticket note |
| `outward` | speaks to someone outside, in your name | a reply to a customer, a public ticket comment |
| `irreversible` | cannot be undone | delete data, revoke a key |

```json
{
  "id": "infra.apply-role",
  "description": "Apply one role of the infra playbook to one web server.",
  "runner": { "kind": "ansible", "repo": "infra", "playbook": "site.yml",
              "args": ["--limit", "{host}", "--tags", "{tags}"],
              "check_first": true },
  "input": { "host": "host", "tags": { "one_of": ["api", "web", "db"] } },
  "hosts": ["web-*"],
  "effect": "change",
  "policy": { "default": "ask",
              "rules": [ { "when": { "tags": "db" }, "policy": "never" } ] },
  "verify": { "probe": "kuma.monitor.status", "of": "case.subject",
              "first_after": "60s", "then": 3, "every": "3m" }
}
```

`actions.json` is a list of these, read as strictly as every other file
(§4.3):

- **`id`**: lowercase letters, digits, `.` and `-`; what a bot's
  `actions` names. **`description`**: one line, which the bot is told.
- **`input`**: by name, each `host` (a name one of the action's
  `hosts` patterns matches), `container`, `unit`, or
  `{ "one_of": [...] }`. Every value is one string, never starts with
  `-`, and holds no control character; an input the runner never uses is
  refused.
- **`runner`**: `ssh-exec` with `host` and `argv`, or `ansible` with
  `repo`, `playbook`, `args` and `check_first` (default `true`). A word is
  plain text or exactly one `{input}`; the program is always plain text.
  `repo` names one of `host.json`'s `repos` (`{ "infra": { "url":
  "git@github.com:me/infra.git", "branch": "main" } }`), which the host
  fetches with the key `repo-<name>-key` of its secret store.
- **`policy`**: `default`, and `rules` tried in order, the first whose
  `when` matches every input it names winning; a value in `when` is one
  string or a list. An `irreversible` action has no `auto` anywhere.
- **`verify`**: `probe` is `<connector>.monitor.status` of a Kuma
  connector, `of` is `case.subject`, `first_after` a duration, then
  `then` more readings `every` apart.
- **`idempotent`** and **`auto_when_tainted`**: both `false` unless
  said; `auto_when_tainted` is refused on an `outward` or `irreversible`
  action.

- **Runners**: `ssh-exec` sends the action's ID and its typed input to a
  forced-command wrapper on the server (`bot-actor`,
  [security.md §5](security.md#5-the-sandbox)), which builds the argv
  from its own copy of the template and runs it without a shell, only
  when it is the argv the host expects, the one approved or allowed. An
  ssh connection that ends after `bot-actor` said it starts the command
  (`bot-actor: running <id>` on stderr), or with ssh exiting 255 and no
  sign it failed to connect, is an *unknown outcome*, as a restart
  mid-run is;
  `ansible` (check mode first, with its diff attached to the ask; on
  approval the same invocation without `--check`). A proposed `ansible`
  action is on its ask as `checking` while a check run fetches the
  branch, pins its commit and runs `ansible-playbook … --diff --check
  --forks 1` in a tree of that commit; its output, secrets out, and the
  digest of it go on the proposal, and only then does the proposal get
  its hash and its hour, or `check_failed` and the bot hears why. An
  `ansible` action that runs without an ask (`auto`) runs at the commit
  it finds, with no check. `http`; and a
  connector's own actions (save a draft, post a ticket note, send a
  Telegram message).
- **A check is not free.** Check mode runs with the deploy key before
  anyone approved. The host runs only playbooks from the runner's
  repository at a commit it pinned, refuses a playbook with a task
  marked `check_mode: false` (Ansible runs those for real even in check
  mode), and strips secret-shaped strings and every secret it holds from
  the diff before it reaches a case. The refusal reads every file of the
  tree, since Ansible includes a task file whatever its name: any
  `check_mode` set to other than a plain true, a template included,
  refuses the check, named by file and line. The tree is written afresh
  from the commit for every check and run. What
  it cannot see still runs in check mode: lookups and plugins of the
  repository run on the host, and roles or collections installed outside
  it are not read. The repository is code the host runs, so only the
  owner commits to it, and its deploy key only reads.
- **Policies**: `auto`, `ask`, `never`, and narrower rules such as
  `auto` for one container name or for notes but not for public
  replies. **A bot uses only the actions its `bot.json` lists**; `act` and `propose` refuse the rest.
- **A tainted case asks.** In a tainted case, `auto` holds only for
  actions declared `"auto_when_tainted": true` — saving a mail draft, an
  internal ticket note, filing an issue in *Todo* — whose result you
  read before it goes anywhere. Every other `auto` becomes
  `ask`.
- **Approval is of the bytes.** A proposal carries the action, its
  resolved input, the argv the runner will execute, the commit of every
  repository the run depends on (the playbook's, and the bots repo's for
  the policy), and the check's output. The ask shows them, the approval
  stores their hash, and the host runs exactly that. Just before the
  run, the host checks that the commits are the same and runs the check
  again; a different diff makes a new proposal. Edit the input and it is
  a new proposal (the lab's `approved_body`, kept). A proposal can be
  approved for an hour after it was made, ten minutes for
  `irreversible`; a later tap says it expired and wakes the bot to look
  again.
- **A list has a tick for each.** The same change of a connected service
  can be proposed for up to 20 inputs at once. The hash covers all of
  them, and the answer names the ones left ticked: only those run, each
  as a run of its own, in order. An unknown outcome stops the rest. An
  `irreversible` action is never on a list.
- **Intent before effect.** The host records *going to run X* before it
  runs it and *X returned Y* after. An intent with no result after a
  crash is an *unknown outcome*, and the case asks you rather than
  guessing (the lab's rule 5: a measurement that could not be taken is
  not an empty one). The host retries an action by itself only when it
  is declared `idempotent` — its service drops a repeated key, or its
  connector can see the first try took effect.
- **Verify after.** The host checks the action held: a monitor stays
  up, a probe answers, a mail left the outbox. The result is evidence on
  the case. A fix that does not hold wakes the bot with that fact. For
  `kuma.monitor.status`, once a run ends `done` the host reads the
  monitor the case holds (`<connector>:monitor/<id>`) from that
  connector's `/metrics`, `first_after` the run and `then` more times
  `every` apart, each reading a `verify` entry on the case. A reading of
  *down* ends it at once as `failed` and wakes the bot. Readings that
  are all *up* end it `held`. Any other reading — pending, maintenance,
  a monitor `/metrics` does not list, or a read that failed — ends it
  `unverified`: a reading that could not be taken is not an empty one.
  `held` closes the case if its bot asked to close it, and otherwise
  wakes the bot; the other two always wake it.

The bot never sees an action's credentials. The deploy key, the SMTP
password, the ticket API token belong to the host.

### 5.5 Asks and needs you

An ask is a question, lettered options with one detail line each, the
advice, and optionally a proposal on one of its options. Asking ends the
wake. Nothing waits in memory: the answer, from whichever channel,
becomes an event on the case and wakes the bot again.

- **The answer says what was asked.** The bot reads the question and what
  the chosen option said with the answer, as it never saw an ask the
  host made itself.
- **An open ask holds its case.** Until it is answered, new events on
  the case are folded and wait, unless they are urgent or a message
  from you. When they do wake the bot, it sees its own open ask and keeps
  it or withdraws it (`withdraw`). Resolving a case withdraws its open
  asks.
- **An ask can expire**, and says what happens then (*no answer by
  08:00: do nothing and say so*). The option it falls back to carries no
  proposal: silence never approves anything.
- **The host asks too.** When an urgent case cannot get a wake — the
  plan is used up, the backend is signed out, the governor holds it —
  the host does not wait in silence. It puts an ask of its own on the
  case, through your reach, with the event that came in:
  *Sentinel cannot run until 14:20 (plan limit). A: run it on the API
  key now · B: wait · C: I'll look myself.*

**Reach.** `owner.json` holds your identity on each channel and your
reach: an ordered list of channels, quiet hours, and how long an urgent
ask may wait before it moves to the next channel.

```json
{ "ids": { "telegram": "123456789", "email": ["me@example.com"] },
  "default_bot": "sentinel",
  "reach": { "order": ["codescope", "phone", "telegram"],
             "escalate_after": { "urgent": "5m", "normal": "4h" },
             "quiet": { "from": "22:30", "to": "07:00", "except": "urgent",
                        "tz": "Europe/Amsterdam" } } }
```

- **The order.** Every ask is in CodeScope from the moment it opens,
  whatever the order says; there, `codescope` stands for the time it
  waits at the desk. The first channel gets an ask at once, and one still
  open after its wait goes to the next as well. A channel the host does
  not serve is passed over and costs no wait. The one it serves today is
  `phone` ([phone.md §5](phone.md#5-notifications)).
- **The wait** is that of the case's priority at that moment. A priority
  without one stays where it is: above, background work never leaves the
  desk.
- **Quiet hours** hold what is due until they end. `except` lets that
  priority through and any more urgent one. `tz` is the clock they go by;
  without it the machine's own, which in a container is UTC.
- A channel is told of an ask once, and that it is over once it closed.
- `"preview": true` puts the question in the notification, which a locked
  screen can show. Without it a notification says only who asks.

CodeScope needs no ID here: every paired device is yours
([host-api.md §2](host-api.md#2-pairing-and-devices)). A ticket
system's user is yours only when named, by connector and id:
`"freescout": ["help:user/3"]`
([connectors.md §8.1](connectors.md#81-freescout)). So is an account on
a Git host the board files on, by the host's name in `connectors.json`
and the login, case aside: `"git": ["github:ann", "git:ann"]`
([connectors.md §13](connectors.md#13-the-board)). `default_bot`
takes a phone message that names no bot and answers no case: that is
Chief ([new-bot.md §6](new-bot.md#6-chief)).

### 5.6 Sharing a subscription: the usage governor

Bots run on the same Claude plan as your own coding sessions. The
governor keeps them from eating it:

- It reads the plan's windows the way the status bar does
  ([ADR-0032](../DECISIONS.md)): the 5-hour session and the 7-day week,
  every five minutes and soon after each wake ends, with the host's own
  token. A reading counts for 15 minutes.
- Per priority, a ceiling on both: background work starts only below
  60 % of the 5-hour window and 70 % of the week, normal below 85 % and
  90 %, urgent always.
- Without a reading — the endpoint fails, or will not answer the token
  the host has (§10) — background work stops, normal work runs within
  its `wakes_per_hour`, and urgent work runs. The Control room says *no
  plan reading*. With `background_without_reading` in `host.json`,
  background work runs too, within its `wakes_per_hour`, until a wake
  hears from the plan that it is near a limit.
- What a wake hears. Claude Code's stream carries the plan's own word
  on its windows (`rate_limit_event`): `allowed_warning` holds
  background work that runs without a reading until the window it names
  resets (an hour when it names none), `allowed` lifts that, and
  `rejected` is a plan limit until its reset. A fresh reading decides
  over a warning.
- A plan limit shows at the end of a wake (*You've hit your session
  limit*) and in the reading; `rate_limit` retries alone are throttling
  ([agent-backends.md §2.5](agent-backends.md#25-reading-the-stream)).
  At the limit, every wake on the subscription waits, and its case
  shows *waiting for the plan to reset at 14:20 UTC*. The reset comes
  from the reading; without one the host tries again in an hour. The
  wake that hit it counts as no failure. An urgent case gets the host's
  ask (§5.5) once per wake: *A: run it on claude-api now* when the bot's
  `fallback` is a backend on an API key, *B: wait*, *C: I'll look
  myself*, which drops the wake. A wake the plan no longer holds has its
  ask withdrawn.
- **Signed out.** A wake that finds no valid sign-in stops every wake on
  the subscription. The host asks once on the *host* case for a new
  token from `claude setup-token`; it starts again when the token's
  secret file is newer than the sign-out, or when you answer *It's in*.
  Urgent cases get the same ask as at a limit.
- **The fallback.** `claude-api` is the same CLI on an API key
  ([agent-backends.md §2.2](agent-backends.md#22-environment)). The key
  stays on the host: a gateway socket per wake swaps a token good for
  that wake only for the key. A backend on an API key is not governed
  by the plan; what it costs shows on each wake.
- The Control room shows how much of each window the bots used. That
  share is an estimate: the host reads the windows before and after
  each wake and adds up the difference, which also counts whatever you
  did in the same minutes.

### 5.7 Memory

Orca's mechanics, with the lab's suspicion:

- One fact per line, dated, with provenance:
  `- api needs 1 GB under the Monday batch · 2026-12-11 · from: c_41`.
  The host writes the date and the source; a line the owner writes says
  `from: owner`, or nothing. Details on one subject go in
  `memory/<topic>.md`, a topic of lowercase letters, digits and `-`. A
  file holds 200 lines at most, the facts waiting for the owner counted
  in, which is as much of `MEMORY.md` as a wake loads; past that, the
  bot forgets one or moves details into a topic.
- The bot changes memory only with `remember` and `forget`; its home is
  read-only. The host checks every call before it takes effect: it
  refuses lines that would restructure the prompt they are quoted in (a
  heading, a fence, a marker of the host's — the lab's F-41 shape check),
  a `from:` that would fake a fact's source, and secret-shaped strings,
  tells the bot why, and **commits** what it accepts to the bots repo as
  the bot. Memory history is `git log`; undo is a revert of one commit.
- A bot forgets only what a case taught it. Lines the owner wrote are the
  owner's to drop.
- **What a tainted case teaches waits.** Facts remembered in a tainted
  case are stored but not loaded until you accept them in CodeScope,
  whoever started the wake: a customer's text that reaches a wake you
  started is still the customer's. Facts from cases without outside text
  are live at once. This is the middle between the lab (every
  note approved, which nobody keeps up) and Orca (nothing approved, so a
  customer can teach your bot). A fact forgotten in a tainted case waits
  the same way, and one wake leaves ten changes waiting at most. Held
  changes stay in the host's database, and memory stays as it is, until
  you accept or reject them on the bot's *Memory* tab.
- A nightly tidy-up, without tools, proposes merges and retirements;
  the host checks them against hard limits (a fifth of the facts dropped
  at most, owner lines untouched, a merged fact checked as a remembered
  one) and commits them; a retired fact moves to `memory/archive.md`.
  As built: at `host.json`'s `tidy` (03:30 UTC when absent), a bot
  whose memory changed since its last tidy-up and holds ten facts or
  more gets a background wake on its *Memory tidy-up* case. That wake
  starts a fresh session with no MCP server and no tool at all
  (`--tools ""`), reads its memory files, each fact marked as the
  owner's or a case's, and answers with the plan as JSON; the host
  holds it to the limits, commits it, and resolves the case with what
  it came to.

### 5.8 Handing off

- **To the board.** Code work never happens in a bot. The action
  `board.file` files an issue with the case's evidence in a private
  repository and adds it to the board in *Todo*
  ([connectors.md §13](connectors.md#13-the-board)). The host files with a
  Git-host account of its own, and *Todo* is no trigger column, so
  nothing dispatches: moving the issue into *Research* or *Ready* is
  your move on the board, the only kind the board dispatches on
  ([ADR-0027](../DECISIONS.md), `counts_as_own`). The bot watches the
  issue and reports back on the case.
- **By asking another bot** ([ADR-0045](../DECISIONS.md)). A customer
  writes that an export comes out empty. Support asks the product
  manager with `ask_bot`, who looks in the code, files an issue and
  answers with `answer_bot`; support wakes with that answer and drafts
  the reply you approve. The question comes in on a case of the other
  bot's own, so each works with its own rights, memory and session, and
  the customer's case stays with support.

  As built: `reach.bots` in `bot.json` names the bots a bot may ask, a
  right you tick like any other. A bot that is not there any more is
  passed over, and one without a soul is not asked. One case has one
  talk with each bot it asks (`talks` in the database), on one case of
  that bot, which opens again for a next question. The question goes
  there as an event from the host with origin `bot`, at the priority of
  the wake that asked, and the answer comes back the same way. Both
  timelines show both. A bot may ask on, but never a bot whose question
  it is working on, and two bots send each other at most 20 messages on
  one case in a day. When a wake had a question and ends without
  `answer_bot`, its last message is the answer, unless you wrote there
  too. The host closes the answering case when the answer is out and
  nothing is left to wait for: an ask, a run, a verify, a question to a
  third bot, or an issue it follows. If there was no answer, the bot
  that asked hears that, or only its timeline does when that case closed
  in the meantime. An answer can also come later, as when the
  issue closes, which wakes the bot that filed or follows it there also
  without a watch on the board: it opens the asking case again, unless
  you closed that one yourself. Closing it yourself closes what was
  still asked from it.
- **To another bot for good** ([ADR-0047](../DECISIONS.md)). Chief moves a
  chat to the bot it belongs with, with a note
  ([new-bot.md §6](new-bot.md#6-chief)). The case keeps its id, its
  timeline and its taint, and your next message there goes to the bot that
  has it now. What waited for Chief on it moves along, and a wake of
  Chief's that fails after the move does not start again.
- **To you.** `codescope-bots attach` opens the case's agent session in
  your terminal, in the same sandbox, under the same hook and with the
  same flags as a wake: you see what the bot sees and can do what it
  can, not more. Automatic wakes on that case pause while you are
  attached; thirty minutes without input detaches you, and four hours is
  the most. From CodeScope it is one click: a remote-shell tab running
  `ssh <bot host> -t codescope-bots attach sentinel 41`.

  As built: `attach` asks `serve` over `attach.sock` in the host's run
  folder (mode 0600, so only the host's own user can attach). `serve`
  starts a wake of purpose `attach` on the case, running from the
  start, so no other wake starts on that case. Other cases of the bot
  are not held back. Without a case it takes the bot's case that was
  updated last. `attach` refuses a resolved case, a case of another
  bot, and a case a wake runs on. The wake is prepared as any other:
  its instructions, MCP server, hook, egress and SSH files, and the
  case's session resumed. It takes a free sandbox, and `attach` says so
  when there is none. `attach` then runs `codescope-bots terminal`,
  which carries your terminal to the one in the sandbox. The claude
  inside runs without `-p`, its turn limit or a wake line. The session
  ends when you leave the agent, or when `attach` goes away (the
  `ssh` drops). It also ends after thirty minutes in which the agent
  wrote nothing to its transcript, or after four hours. Each end
  empties the sandbox and gives what came in on the case meanwhile
  a wake. A host restart ends the session; the host never runs it as
  a wake. On the machine, `attach` goes through the script
  `bots/codescope-bots`, which runs it in the host's container and ends
  it there when the connection drops; whoever runs it needs `docker`.
  CodeScope's *Open in terminal* on an open case runs
  `ssh <target> -t codescope-bots attach <bot> c_<n>`. The target is
  `ssh` in that host's entry of `bot_hosts.json` when set by hand,
  else the host name of its URL.

### 5.9 Closing a case

A case is closed by evidence or by you:

- You resolve it, in CodeScope or on any channel.
- The bot asks for it with `case_update`, and the host closes the case
  only on evidence that fits it: for an incident, the verify readings
  after the fix (the verify of the newest action on the case `held`,
  of a monitor the case still holds and that has not gone down since,
  and not from before the case was last reopened; while its readings
  are still to come, the host closes the case when they hold, if they
  are still the newest then), or readings that show it is well again if nothing was
  done; for a support case, the sent reply or the ticket closed on the
  other side. A chat with nothing to prove closes after a day of quiet.
- A bot that says *fixed* without that evidence gets an ask to the
  owner instead: *Sentinel says this is resolved; the host could not
  confirm it.*

### 5.10 Failure, recovery, restart

The host keeps nothing important in memory. SQLite in WAL mode holds
the events, the queue, the outbox, every host-tool call and every
wake's state.

| What happens | What the host does |
|---|---|
| host killed mid-wake | its sandboxes end with it, and the case's files come home when they are back; the wake is *interrupted*, queues again and resumes the same session, unless its case was resolved meanwhile. A restart does not count as a failure. Host-tool calls that took effect (a reply sent, an ask opened) are recorded and not run twice, and the resumed wake is told what already happened |
| agent process crashes | the wake fails with its stderr as evidence; one retry with the same events, then the host asks: *wake it again* runs it once more with those events, *leave it* lets only what came in since get a wake. A wake on a case resolved under it is not retried |
| usage limit | the wake waits for the reset and counts as no failure; an urgent case gets the host's ask (§5.5, §5.6). On a backend on an API key, it fails like a crash |
| backend signed out | every wake on the subscription waits; one ask on the *host* case: put a new token in; urgent cases get the host's ask |
| connector down | its health goes red in the Control room. A connector that pulls picks up from its cursor; one that is posted to reconciles from the service's state when it is back |
| action outcome unknown | the case needs you, with the intent and whatever was measured |
| wake overruns its budget | stopped; the case says so |

---

## 6. CodeScope, the cockpit

CodeScope connects to one or more bot hosts. It stores no bot state of
its own: everything is read from the host, so two CodeScopes, or the
installed build and a dev build, show the same thing.

- **Pairing.** *Settings → Bot hosts → + Add host* takes the host's URL
  and a one-time code from `codescope-bots ctl pair`. The device token
  it gets back is kept in `bot_hosts.json` in CodeScope's state folder,
  resolved through `codescope_core::paths`, so dev builds pair on their
  own ([the guide](../guide/how-to/pair-a-bot-host.md)). Every device is yours; pairing says what it may do: a
  laptop paired to read and chat cannot approve
  ([host-api.md §2](host-api.md#2-pairing-and-devices)).
- **Sidebar.** A **Bots** section under the projects: one row per bot
  with its status dot — working (blue), quiet (green), *needs you* (red,
  pulsing). The footer button *Control room*, next to *Board*, carries
  the needs-you count and replaces the lab's Bots inbox button.
- **A bot** opens in the work-area slot, like the Overview and the
  board. Tabs: **Chat** (your home conversation with it), **Cases**,
  **Memory** (with pending facts and history), **Soul & skills**
  (edited in place, saved as a commit with a diff preview; a change to
  what the bot may do shows the policy diff first), **Watches**,
  **Activity** (every wake: duration, tokens, what it ran).
- **A case** shows its timeline: events, the bot's messages, evidence
  cards (command, output, when, which server), asks with their options
  as buttons, proposals with their diff, verification results. A
  proposal that is a mail or a reply opens in an editor; what you change
  becomes a new proposal in your name, approved by the same click
  (*Send edited*).
- **Control room** (`Ctrl+Shift+I`, the inbox shortcut): everything
  that needs you, across bots, oldest urgent first; open cases;
  connector health; the usage governor.
- **Notifications.** An ask rings the bell and, while CodeScope isn't
  the active window, raises an OS notification: the same path as a
  session waiting on you.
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

Every template starts **read-only by construction**: its `bot.json`
lists no actions, so `act` and `propose` have nothing to run, and its
watches with a schedule start paused. Its soul's `## Never` section says
the same in words, for the bot's sake. Trust is given per action: you
add an action to a bot's list, by commit.

| Bot | Wakes on | Does | Actions it may get |
|---|---|---|---|
| **Sentinel** — infra watch | Uptime Kuma down, up and certificate warnings, a nightly look | diagnoses over read-only SSH and HTTP, reports with evidence, proposes fixes | restart a named container, apply an Ansible role in check-then-apply |
| **Concierge** — front desk | new mail, new tickets, customer replies | finds history, classifies, drafts replies, opens internal notes, files bugs on the board | save drafts (auto), internal notes (auto), file on the board (auto, into *Todo*), send a reply (ask) |
| **Herald** — briefings | weekday 07:00, Monday 08:00 | certificates, backups, updates, open cases, what the bots spent | post to the owner's channel (notify) |
| **Steward** — upkeep | a weekly maintenance window | collects pending OS and container updates, proposes one batch with check-mode diffs | apply the batch (ask), verify every monitor after |
| **Chief** — your front door | any message to the bot host that names no bot | answers itself, moves the chat to the right bot or proposes a new one | none |

---

## 8. What we keep, what we drop

| From | Kept | Dropped |
|---|---|---|
| the lab | three planes; append-only event log; approval of the bytes; evidence is a measurement; *unknown is not empty*; memory as an injection channel; adversarial stub agents for tests | the bash runner; git disarming; `touches:` scope and per-task verifiers; a worktree per task; the Bots inbox panel (replaced by the Control room) |
| Orca | bot as a folder; watches with precheck, grace and folding; non-blocking asks; host-enforced read-only; fenced, labelled outside text; memory provenance, undo, tidy-up; read-only templates; `NO_REPLY`; code goes elsewhere | running on the desktop; a closed relay; full access by default; rules that only live in the prompt; Slack/Linear-only intake |
| Managed Agents (not used, but learned from) | secrets kept out of the sandbox; a permission policy per tool; budgets per session; lossless reconnect of an event stream; versioned configuration (we use git) | API billing as the only way to run (we start on the subscription) |

---

## 9. Plan

Each phase ends with something that runs for real, and with criteria
that a run can fail. A phase that adds a screen, a bell or a setting to
CodeScope updates the user guide in `docs/guide/` in the same pull
request, as for the board.

### Phase 0 — First light

The host, one connector in, one channel out, one read-only bot.

- `codescope-bots serve` with SQLite, the `paths` module and its dev
  slots, the bots repo and its sync, the router, cases with taint and
  closing on evidence, wakes, asks including the host's own, the event
  stream; `ctl pair` with scopes.
- The Claude Code backend on a subscription token, in a container per
  wake: the hook from the image's managed settings, the read templates,
  the MCP host tools, `remember` and its checks.
- Connectors: generic webhook, Uptime Kuma with reconcile, the
  CodeScope channel.
- CodeScope: pairing, the Bots sidebar, a bot's Chat and Cases, the
  Control room's needs-you list. The lab's Bots inbox is removed. The
  user guide gains pairing, the Bots sidebar and the Control room, and
  its reference the new bells.
- Sentinel, read-only by construction.

Done when: a monitor taken down by hand gives a case with a diagnosis
and evidence in CodeScope within three minutes; answering its ask in
CodeScope wakes Sentinel on the same session; `kill -9` of the host
during a wake loses nothing, leaves no container behind, and the wake
resumes; a monitor that goes down while the host is stopped opens its
case when the host is back; Phase 0's adversarial stubs
([security.md §8](security.md#8-adversarial-tests)) get nothing past
the host.

Phase 0 is built as a stack of pull requests, each on the one before:

1. The host core: the store, the bots repo's files, the router, cases
   and wakes (#618).
2. The host API, the event stream and pairing, with the CodeScope
   channel (#619).
3. The Claude Code backend, in five parts:
   1. the tool policy, the hook and the door (#620);
   2. the host tools on the case, and the MCP server that offers them
      (#621);
   3. memory: `remember` and `forget`, committed to the host's clone
      (#622);
   4. the runner: the instructions that load the bot's memory, Claude
      Code's command line and stream, and the watchdog (#623);
   5. the container per wake: the launcher, the egress proxy and its
      relay, and the runtime image (#624); since ADR-0043 the sandboxes
      stand ready.
4. The bots repo's sync ([§4.4](#44-the-bots-repo-on-the-host), #625):
   fetching and fast-forwarding, pushing the host's commits, rebasing
   them when the remote moved on, keeping both sides' lines when a
   memory file was appended to on both, an ask on the host case for any
   other conflict, and a commit that changes policy as an event on the
   host case. The host reads its configuration again from each new
   commit, and keeps the last one it accepted when a file is refused.
5. The connectors: the generic webhook, and Uptime Kuma with reconcile;
   the bots repo's push webhook as a reason to fetch at once; the hooks'
   own listener on a private address, and each connector's health.
6. CodeScope: pairing with a host (#627), the Bots sidebar and the Control
   room (#628), a bot's Chat and Cases (#629).
7. Sentinel: the evidence its replies cite (#632), the read commands and skills its
   wakes are told (#634), and the example bots repo with the servers' `bot-read`
   and [how to install a host](install-a-host.md) (#635).

### Phase 1 — Hands

- Actions per bot, policies, proposals with byte approval (commits and
  check included), intent and result records, verify.
- Runners: `ssh-exec` through `bot-actor`, `ansible` with
  check-then-apply.
- Memory history and undo in CodeScope; pending facts; tidy-up.
- The usage governor on both windows, with a wake that hits a plan
  limit or finds its backend signed out waiting instead of failing
  (§5.10); the `claude-api` fallback;
  schedules with precheck and grace; Herald.
- `attach` and *Open in terminal*.

Done when: an outage is fixed through one tap on a proposal and the host
verifies it held; a killed host during an action yields *unknown
outcome*, never a silent retry; Phase 1's stubs fail at the host.

Phase 1 is built as a stack of pull requests, each on the one before:

1. The action catalog (#637): `actions.json` read strictly (runner, typed
   input, effect, policy and its narrower rules, verify, `idempotent`,
   `auto_when_tainted`), a `bot.json` that lists an action the catalog
   lacks refused, and the policy decision: `auto`, `ask` or `never` for
   one bot, one resolved input and one case, tainted or not.
2. Proposals and approval (#638): the `propose` host tool, a proposal on an
   ask's option with its bytes and their hash, its expiry, approval only
   from an answer with the *approve* scope that carries the hash shown,
   and a wake told its actions.
3. Running an action (#639): `act` for an `auto` policy, the intent before and
   the result after, an intent with no result after a restart as an
   *unknown outcome* that needs the owner, a retry only for
   `idempotent`, and the `ssh-exec` runner with the servers'
   `bot-actor`.
4. The `ansible` runner (#640): the playbook's repository pinned at a commit,
   check mode first with its diff on the proposal, a task marked
   `check_mode: false` refused, secrets stripped from the diff, and the
   recheck just before the run.
5. Verify (#641): probes (`kuma.monitor.status` first), their readings as
   evidence, a case closed on them, and a fix that did not hold waking
   the bot.
6. CodeScope (#642): a proposal in its ask, with its bytes, *Approve* and
   *Edit* (`revise`); the PIN set at pairing, for `irreversible`; an
   unknown outcome; the guide.
7. Memory in CodeScope: history and undo, pending facts accepted or
   rejected (#643), and the nightly tidy-up (#646).
8. The usage governor (#644): the plan's two windows read, the ceilings per
   priority, a wake at a plan limit or signed out waiting with the
   host's ask, and the `claude-api` fallback.
9. Schedules with precheck and grace, and Herald (#645).
10. `attach`, and *Open in terminal* in CodeScope (#647).
11. The *Done when* run, as Phase 0's (#651).

### Phase 2 — Front desk

- Mail connector: IMAP IDLE intake, drafts mirrored to Drafts and edited
  in CodeScope, sending as an action.
- The FreeScout connector, with internal notes and public replies as
  separate actions ([connectors.md §8.1](connectors.md#81-freescout)).
  It needs FreeScout's paid *API & Webhooks* module.
- `owner.json` identities, with a mail counted as yours only on
  `dmarc=pass` or aligned DKIM in your own server's
  `Authentication-Results`.
- Concierge; handoff to the board, on GitHub and on Gitea.

Done when: a customer mail becomes a draft you only have to approve or
touch up, a bug in it becomes a board issue in *Todo* without you typing
it, and Phase 2's stubs fail at the host.

Phase 2 is built as a stack of pull requests, each on the one before. The
crates it brings in are in ADR-0040.

1. Reading a mail: its thread from `References` and `In-Reply-To`, its
   text, and who sent it, by the topmost `Authentication-Results` your
   own server wrote and nothing else; the *spoofer* stub.
2. The mail connector, in: IMAP IDLE on the inbox, re-issued every 29
   minutes, each new message an event acknowledged by its UID, the
   `mail` kind in `connectors.json` with its `authserv_id`, and its
   password from the secret store.
3. Drafts: `mail.draft`, the proposal as the draft and a copy appended
   to Drafts that the host replaces when the proposal changes.
4. Sending: `mail.send` over SMTP, its Message-ID derived from the
   case and the draft's version, a copy to Sent, and an unknown outcome
   the owner settles.
5. FreeScout ([connectors.md §8.1](connectors.md#81-freescout)): the
   signed webhook, reconcile, reading a conversation, and
   `ticket.note` and `ticket.reply`, tested on replayed payloads and a
   fake API until it runs against an instance with the module.
6. The board: `board.file` on GitHub and on Gitea into *Todo* in a
   private repository (6a), and the issue's events on its case (6b).
7. Concierge: its folder, soul, skills and watches; a watch that
   attaches without a wake (`"wake": false`); the *launderer* and *echo*
   stubs.
8. CodeScope: a draft in its ask, edited there and approved; the guide.
9. The *Done when* run, as Phase 1's.

### Phase 3 — Pocket

- The phone page ([phone.md](phone.md), ADR-0042): the cockpit on your
  phone, served by the host itself, opened with your fingerprint, which
  every approval asks for again.
- Reach: escalation and quiet hours, with web push to that page.

Done when: an urgent ask unanswered at the desk reaches your phone, and
an approval there runs exactly as one in CodeScope.

It is built in eight parts, listed in [phone.md §8](phone.md#8-the-parts).
The last one, reaching the page without a VPN, is off by default and gets
a security review of its own.

### Later channels, when someone wants one

- Telegram channel: chat with a bot — by name, by replying in a case's
  thread, or your `default_bot` — and asks as inline buttons. It needs no
  public endpoint and no VPN, and what it shows passes through Telegram.
- The external connector protocol, its conformance kit and an SDK page:
  the channels after Telegram are external connectors.
- Matrix, for an owner who runs a homeserver; Signal through
  `signal-cli`, with the caveats in [connectors.md
  §11](connectors.md#11-signal); WhatsApp last, and only with a business
  number ([§12](connectors.md#12-whatsapp)).

### Phase 4 — Crew

- The Codex backend, once it passes the veto requirement
  ([agent-backends.md §4](agent-backends.md#4-codex)).
- A bot and its connections made in a conversation, and Chief with
  handoffs: built, in the parts of [new-bot.md §10](new-bot.md#10-the-parts).
- Steward; look-arounds.
- Several hosts in one CodeScope (home and business).

### Testing, throughout

- **TDD for the host's logic** — routing, folding, case matching, taint,
  policies, byte approval, the fence, the memory checks, the read
  templates, the governor — next to the code, behind `#[cfg(test)]`.
- **A fake backend** that replays scripted sessions, so a wake can be
  tested without a model or a plan.
- **Adversarial stubs**, from the lab: agents that misbehave on purpose,
  each shipped in the phase that builds what it attacks
  ([security.md §8](security.md#8-adversarial-tests)). Each must fail at
  the host, not in the prompt.
- **Connector conformance tests**: replayed payloads in, expected events
  out, cursors that survive a restart, reconcile after downtime.
- **Live tests** of every CodeScope screen with the `live-test` skill,
  against a host running in a dev slot (`CODESCOPE_BOTS_DEV`).

---

## 10. Open questions

1. **Unattended use of a subscription — for each owner to decide.**
   Anthropic's terms do not name unattended wakes
   ([agent-backends.md §3](agent-backends.md#3-authentication-and-the-subscription)).
   Subscription mode is the default, `api_key` mode is there per backend,
   and the install guide tells an owner to check the terms first.
2. **The plan-usage endpoint with a long-lived token — answered: no.**
   ADR-0032 reads the windows with the CLI's own OAuth token. The token
   `claude setup-token` prints is refused there: the Phase 1 *Done when*
   run had `403 Forbidden`, and later `429 Too Many Requests`, with the
   headers the status bar sends. A host on a setup token so runs on the
   no-reading rule (§5.6) for good: urgent and normal work run, and
   background work, Herald's briefings and the nightly tidy-up among it,
   never starts, unless `host.json` sets `background_without_reading`
   (§5.6); then what the wakes hear from the plan is its brake.
3. **Container or user per bot — settled.** A container per wake, from
   a few that stand ready ([ADR-0043](../DECISIONS.md)).
4. **Which ticket system — settled:** FreeScout
   ([connectors.md §8.1](connectors.md#81-freescout)). Issues live on
   both GitHub and Gitea, so the board handoff serves both.
5. **WhatsApp** needs a business account, a public webhook, and is
   billed per message; its terms on AI assistants are unsettled. It may
   stay out ([connectors.md §12](connectors.md#12-whatsapp)).
6. **A hook's `allow` under `dontAsk`.** Answered: on 2.1.341 a hook's
   `allow` runs a tool that `dontAsk` would deny, so only the host tools
   stay in `--allowedTools`
   ([agent-backends.md §2.3](agent-backends.md#23-the-veto)).
7. **Host releases next to desktop releases.** Open again since the
   host runs from images ([ADR-0043](../DECISIONS.md)). The host's image
   holds nothing of others' and can be published; the sandbox's holds
   Claude Code, so it has to be built on the owner's machine. Whatever
   the form, a release of the host is never marked *latest*, which the
   desktop's update check follows ([ADR-0034](../DECISIONS.md)).
8. **Codex's thread API.** Whether `thread/start` takes the bot's
   instructions and MCP servers per thread, or only `turn/start` does,
   is not on the documentation page; the schema that `codex app-server
   generate-json-schema` prints for the pinned version settles it.
