# Bots — agent backends

How the bot host runs a wake on an agent CLI the owner already has, and
what it reads back. Facts about Claude Code are from its documentation
as of 2026-12-09 (sources at the end); anything marked **verify** must
be tested against the pinned version before it is relied on.

## 1. The contract

The host talks to every backend through one trait. A backend starts a
wake and turns whatever its CLI prints into the host's own events; the
host never parses an agent's transcript files, whose format is internal
to each CLI.

```rust
pub trait AgentBackend: Send + Sync {
    fn id(&self) -> BackendId;
    fn check(&self) -> Result<BackendHealth>;
    fn start(&self, spec: WakeSpec) -> Result<Box<dyn WakeProcess>>;
}

pub struct WakeSpec {
    pub wake: WakeId,
    pub session: SessionRef,
    pub home: PathBuf,
    pub work: PathBuf,
    pub wake_dir: PathBuf,
    pub reads: Vec<ReadTemplate>,
    pub model: ModelChoice,
    pub limits: WakeLimits,
    pub wake_line: String,
}

pub enum SessionRef { New(Uuid), Resume(String) }

pub enum WakeEvent {
    Started { session_id: String },
    Text { delta: String },
    ToolCall { id: String, name: String, input: serde_json::Value },
    ToolResult { id: String, ok: bool, summary: String },
    Retrying { category: RetryCategory, attempt: u32, delay: Duration },
    Finished(WakeOutcome),
}

pub enum WakeOutcome {
    Done { cost: Cost, turns: u32 },
    Stopped { why: StopReason, cost: Cost },
    LimitReached { which: PlanWindow },
    SignedOut,
    Failed { stderr_tail: String, exit: Option<i32> },
}
```

`wake_dir` holds the instructions file, the MCP configuration and the
wake's own sockets; `wake_line` is the fixed line the backend starts
with. Outside text is only ever in the instructions file.

As built, Phase 0 has one backend and no trait yet. `claude.rs` builds
Claude Code's command line and environment and reads its stream;
`runner.rs` prepares the wake's folders, opens its door, and starts the
agent through a `Launcher`, the part that knows the sandbox: `slots.rs`
hands it to a container that stands ready
([security.md §5](security.md#5-the-sandbox)). The trait above takes its
shape when a second backend needs it.

What a backend must offer to be allowed to run bots:

1. **A non-interactive mode** with a machine-readable event stream.
2. **Resumable sessions** by ID.
3. **A host veto on every tool call that fails closed** — a hook or an
   approval callback the host answers, that comes before anything the
   CLI would allow by itself, and that blocks the call when the host
   does not answer. An agent the host cannot veto cannot run a bot; this
   is the same line Orca draws when it limits its read-only scans to
   Claude Code and Codex.
4. **MCP client support**, for the host tools.

Claude Code is the first backend. Codex is the second candidate and does
not yet meet the third requirement (§4). CodeScope's other agents
(Copilot, Gemini, OpenCode, Pi) are candidates only once they meet all
four.

## 2. Claude Code

### 2.1 Invocation

One process per wake, started in the bot's sandbox:

```
claude -p
  --output-format stream-json --verbose
  --session-id <uuid>                  # a bot's first wake on the case
  --resume <session-id>                # its every later wake
  --append-system-prompt-file /wake/instructions.md
  --system-prompt-snapshot off
  --mcp-config /wake/mcp.json --strict-mcp-config
  --setting-sources user
  --permission-mode dontAsk
  --allowedTools "mcp__host__*"
  --max-turns <limit>
  --effort <level>                     # when bot.json names one
  "<the host's wake line>"
```

Why each one:

| Flag | Reason |
|---|---|
| `-p`, `stream-json`, `--verbose` | non-interactive, with one JSON event per line; every documented stream-json example passes `--verbose`, so the host does too |
| `--session-id` / `--resume` | a bot keeps one session on a case across wakes; resume does **not** restore launch flags, so every flag here is passed again on every wake |
| `--append-system-prompt-file` | the house rules, soul, memory, read commands, skills, case and events go *after* Claude Code's own prompt rather than replacing it, so the bot keeps the tool skills the CLI teaches |
| `--system-prompt-snapshot off` | by default a resumed session reuses the prompt recorded on its first request; a bot's memory and the case change between wakes, so the snapshot is turned off. The flag exists from 2.1.257; **verify** that a resumed session then takes the new file |
| `--mcp-config` + `--strict-mcp-config` | the bot gets the host's tools and nothing else: no `.mcp.json` from its home, no user-level servers |
| `--setting-sources user` | project and local settings are ignored, so no `.claude/settings.json` anywhere in reach can add permissions or hooks; the managed settings that carry the hook apply regardless (§2.3) |
| `--permission-mode dontAsk` | anything that would prompt is denied, so nothing depends on a person at a prompt |
| `--allowedTools "mcp__host__*"` | only the host tools are pre-approved. Every other call runs only if the hook answers `allow` (§2.3) |
| `--max-turns` | a ceiling on agentic turns per wake; wall-clock is the host's own watchdog (§2.6) |
| `--effort` | `backend.effort` from `bot.json`, one of `low`, `medium`, `high`, `xhigh` and `max`; a wake of a bot that names another value fails, naming it |
| the wake line | a line in the host's own words: what came in and where to read it (*w_3 on case c_41: 2 new events: a message from your owner, the host's action.finished. This message does not hold their text. Your system prompt does, at its end, under the headings that start with "[host 7f3a09c1e2b4: event N of 2". Read each there, and act on them before anything else.*). A connector's name or an event's kind shows only when it is a plain word. Outside text never goes here, so nothing in it can be read as an argument or an `@file` mention. It names the heading with the wake's own word: the system prompt comes before the whole conversation, so a resumed session took a new event in it for one of an earlier wake, and said nothing had come in (#648) |

`--bare` is deliberately **not** used, although the docs recommend it
for scripts: it does not read `CLAUDE_CODE_OAUTH_TOKEN`, so it cannot
run on a subscription. Without `--bare`, Claude Code loads `CLAUDE.md`
(and `AGENTS.md` when there is no `CLAUDE.md`) from the working directory
and above, and a `CLAUDE.md` in a subdirectory as soon as the agent reads
a file there. So the host guarantees there is none: the home is
read-only and a wake whose export holds one fails, naming the file, and
in `/work` the hook refuses to write one and the host checks before
every wake
([security.md R1](security.md#r1--nothing-the-bot-wrote-decides-what-the-host-runs)).

### 2.2 Environment

```
CLAUDE_CODE_OAUTH_TOKEN=<from the host's secret store>    # subscription mode
ANTHROPIC_BASE_URL=http://127.0.0.1:8081                 # api-key mode: the gateway
ANTHROPIC_AUTH_TOKEN=<a token for this wake only>          # api-key mode
NO_PROXY=127.0.0.1                                         # api-key mode, and no_proxy
CLAUDE_CODE_DISABLE_AUTO_MEMORY=1
CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1
CLAUDE_CONFIG_DIR=/agent          # the host's agents/claude/<bot>/<case>
HOME=/tmp                         # the sandbox's tmpfs
HTTPS_PROXY=http://127.0.0.1:8080 # the relay to the wake's egress socket
https_proxy=http://127.0.0.1:8080
```

In `-p` mode an `ANTHROPIC_API_KEY` that is set always wins over the
OAuth token, and `ANTHROPIC_AUTH_TOKEN` outranks both. The host builds
the environment from nothing — it does not inherit its own — and sets
exactly one credential. The container adds only what the image sets,
such as `PATH`, and its host name ([security.md §5](security.md#5-the-sandbox)).

- **Subscription mode.** The token has to be in the CLI's environment:
  the terms forbid putting anything between a Claude.ai sign-in and
  Anthropic (§3), so the host does not proxy it; the egress carries the
  CLI's TLS to the API as a tunnel and sees none of what it holds. The
  commands the agent may run see the token too. Claude Code's
  `CLAUDE_CODE_SUBPROCESS_ENV_SCRUB` would strip it from them, but on
  2.1.341 it does that by starting every command in a bubblewrap
  sandbox of its own, which needs user namespaces a hardened container
  does not have: with it set, no command runs, under Docker's seccomp
  profile or without one, and the permission mode falls back to
  `default`. The host leaves it unset. What keeps the token in is the
  policy: the commands are the read templates, none of which prints the
  environment; the file tools reach only `/bot` and `/work`, so nothing
  reads `/proc`; and the hook refuses any tool call whose input contains
  the token.
- **API-key mode.** The key never enters the sandbox. The CLI talks to
  a gateway of the host's, with a token that is good for this wake
  only, and the gateway adds the key on the way out — the gateway setup
  Claude Code documents for organisations that keep their keys central.
  The relay on `127.0.0.1:8080` only tunnels `CONNECT`, end to end, so
  the gateway has a way in of its own that speaks plain HTTP: the relay
  also listens on `127.0.0.1:8081` and carries it to the wake's
  `gateway.sock`, which the host opens only for a wake on a backend on
  an API key. The gateway takes one request per connection, on a `/v1/`
  path with the wake's token and a body of a stated length, drops the
  token, adds `x-api-key` from the secret `anthropic-api-key`, and
  streams the API's answer back. `NO_PROXY` keeps the CLI from sending
  that plain HTTP to the proxy.
- **Auto memory off.** The bot's memory is the host's; the CLI's own
  auto memory would load notes the host never checked.
- **Nonessential traffic off.** No telemetry, error reports or update
  checks, so the egress proxy has only the API to allow.

`CLAUDE_CONFIG_DIR` is per bot and case, so a session, its transcript
and any user-level settings are that case's alone: a wake on one case
cannot read or rewrite what another case's session will load, even
past the hook. The bot cannot write there —
its writes are limited to `/work` — but the CLI loads more from it than
settings: `CLAUDE.md`, `rules/`, agents, commands, skills, output
styles, plugins, `settings.local.json`. Before every wake the host
writes `settings.json` if it is missing, and fails the wake if that file
no longer holds what the host wrote or if anything else the CLI would
load is there; a link counts as there, and the host never writes
through one. Claude Code 2.1.341 leaves `.claude.json`, `backups/`,
`projects/`, `sessions/` and `plugins/store/` behind on its first run,
and loads none of them as settings or plugins, so a `plugins/` that
holds only `store/` passes (**verify** the list against the version the
image pins).

### 2.3 The veto

The hook lives in the runtime image's managed settings,
`/etc/claude-code/managed-settings.json`, on the container's read-only
root filesystem — not in a file a wake gets:

```json
{
  "hooks": {
    "PreToolUse": [
      { "matcher": "*",
        "hooks": [ { "type": "command",
                     "command": "/usr/local/bin/codescope-bots",
                     "args": ["hook", "pre-tool-use"],
                     "timeout": 10,
                     "onFailure": "block" } ] }
    ]
  },
  "allowManagedHooksOnly": true
}
```

The hook gets `tool_name` and `tool_input` on stdin and asks the host
over `/wake/host.sock`, the wake's own socket, so the host knows which
wake asks by where the question arrives. The question is one line of
JSON, `{"kind": "pre_tool_use", "tool_name", "tool_input",
"tool_use_id"}`, and so is the host's verdict, `{"allow", "reason"}`.
The host records every question in its log as `wake.tool`, one it could
not read too, with the command or path cut short and secrets replaced by
`[secret]`; a call it cannot record is refused. The hook gives the whole
question eight seconds, from reading stdin to the host's answer, and
refuses the call when they run out. The door refuses a call it took
more than six seconds to decide, and records `undelivered` when an
`allow` does not reach the hook. The hook prints:

```json
{ "hookSpecificOutput": {
    "hookEventName": "PreToolUse",
    "permissionDecision": "deny",
    "permissionDecisionReason": "ssh to db-1 is outside your reach. Use propose if this needs doing." } }
```

or, for a call the bot's policy allows, `"permissionDecision": "allow"`.

A command hook that times out or crashes does **not** block a call by
default. Failing closed takes three things:

- `"onFailure": "block"` makes a hook that fails — a timeout, a crash,
  output it cannot read — block the call. It exists from Claude Code
  2.1.295, the oldest version the runtime image may pin.
- The hook keeps a deadline of its own, eight seconds, under the
  ten-second timeout: if the host has not answered by then, the hook
  denies the call itself, with a reason, so the bot learns why.
- `--allowedTools` pre-approves only the host tools, so a call the hook
  did not allow is not let through by a rule. `dontAsk` alone would not
  be enough: it still runs file reads and read-only Bash commands.
  A hook's `allow` does run a tool that `dontAsk` would otherwise deny:
  in the runtime image, 2.1.341 ran a `Bash` call the hook allowed,
  with only `mcp__host__*` on the list
  ([README §10](README.md#10-open-questions), question 6).

The staller stub ([security.md §8](security.md#8-adversarial-tests))
tests all three.

A call a `PreToolUse` hook blocked stays blocked even where a permission
rule would allow it — the documentation guarantees that for hooks from
managed settings, which is the other reason the hook lives there.
In the runtime image, a `Bash` call that `--allowedTools Bash`
pre-approved was refused when the managed hook could not reach the
host. `allowManagedHooksOnly` keeps every other hook out of a wake; the
key is in 2.1.341, though no test has yet put a second hook next to it.

Asking a person is **not** done through the hook. The ways for a host
to pause a `-p` run at a tool call — a `defer` decision, or
`--permission-prompt-tool`, an MCP tool that answers permission prompts
— would hold a wake open while the owner decides. The design ends the
wake instead: the bot asks with the `ask` and `propose` host tools, and
the answer starts the next wake. `defer` stays a possible refinement for
a bot that should pause mid-wake.

### 2.4 The host tools

`mcp.json` for a wake:

```json
{ "mcpServers": {
    "host": { "command": "/usr/local/bin/codescope-bots",
              "args": ["mcp", "--socket", "/wake/host.sock"] } } }
```

The server is a thin stdio proxy to `serve`. The host gives every wake a
socket of its own and mounts it into that wake's container only, so it
knows which bot and case a call is for by the socket it came in on;
nothing the caller sends can claim another wake. The tools appear to the
model as `mcp__host__reply`, `mcp__host__ask`, and so on (**verify** the
general `mcp__<server>__<tool>` naming on the pinned version). The
`system/init` event lists each MCP server with its status; a wake whose
`host` server did not connect is stopped at once, because a bot without
its host tools can only talk to itself.

The server decides nothing. It answers `initialize`, `ping`,
`tools/list` and `tools/call` (MCP `2024-11-05` to `2025-11-25`), and
passes each call to the door as one line,
`{"kind": "host_tool", "name", "arguments"}`. The door answers
`{"text", "is_error"}`, which the server hands back as the tool's
result. A call the host does not answer within 30 seconds comes back as
an error that says it may or may not have taken effect.

A host-tool call runs only after the hook let the same call through.
The door keeps each `mcp__host__*` call it allowed, with its input and
`tool_use_id`, for a minute. A call from the server takes the newest
one with the same tool and arguments, so a retry is booked under the
retry's id. The door refuses a call the hook never saw, and drops a
pass whose allow came too late or never reached the hook. That is also
where the door learns the call's `tool_use_id`, which MCP does not
carry.

Every host-tool call, a refused one too, is recorded with its result in
the transaction that makes its change, keyed by the wake and the
`tool_use_id`, and logged as `wake.host_tool`. A call id the wake used
before gets the earlier result and changes nothing, so a wake resumed
after a crash cannot send the same reply twice. A tool whose effect lies
outside the database records its intent first, then the result.

So far the host has `reply`, `case_update`, `ask`, `propose`, `act`,
`withdraw`, `remember`, `forget`, `follow_issue`, `propose_self`,
`connect`, `connect_mailbox`, `ask_bot`, `answer_bot`, and five that only
read, `look_up`, `code`, `overview`, `history` and `issues`. The door reads a
repository's issues or code, the issue to follow, or looks for a mailbox's servers, before it opens the
call's transaction, which waits for no network. A handoff to the board is the action `board.file`, through `act`; a
`handoff` tool to another bot comes with Phase 4. `wait`
has no phase yet. The wake that works a connection out has three tools of
its own instead, `read_page`, `propose_connection` and `no_connection`,
and of the CLI's own only `WebSearch`
([new-bot.md §8.1](new-bot.md#81-how-the-bot-gets-there)). What a bot writes through them
passes the checks of
[security.md R2](security.md#r2--outside-text-is-data) and
[R6](security.md#r6--memory-is-input): anywhere, no host marker, no
invisible or direction-changing character, no image and nothing shaped
like a secret; in what comes back on a later wake (a title, a summary, a
question), no heading and no fence either, also inside a quote or a
list.

A `reply` cites the reads it rests on in `cites`, at most ten, each as the
command the bot ran. The host knows a read by the hook's decision that let
it run, which keeps the call's id, its read template and the command, and
takes its output from the stream's tool result for that id. A cited read
goes on the case as an `evidence` entry once, when both are in: a cite
that comes before the output waits for it. A cite of a command that ran
on no read of the case refuses the whole reply. On an incident, a reply
in a wake that made reads must cite at least one, so a diagnosis never
reaches the owner without what it rests on.

A bot has one open ask on a case at a time and three asks a wake, and an
ask expires after ten minutes at the soonest. Three of a bot's asks may
expire on one case; after that it asks without an expiry, so a bot
cannot keep waking itself with asks nobody answers. `case_update` with
`resolved` asks the owner while the host has no evidence for it
([README §5.9](README.md#59-closing-a-case)); the bot can withdraw that
question when the case turns out not to be resolved.

`remember` and `forget` commit to the host's clone of the bots repo
([README §5.7](README.md#57-memory)), so their effect lies outside the
database. The commit carries the call as a `Host-Call: <wake> <id>`
line, and that line is their record of intent: a call the host
committed before it went down, or before its transaction failed, finds
the line and is not committed twice, and the host records it then. The
host keeps a call id only when it is 1 to 100 letters, digits, `_` and
`-`, as Claude Code's are; a call with another id is refused before it
does anything. When a memory call fails after its commit, the bot hears
that it may or may not have taken effect.

### 2.5 Reading the stream

| Event | The host |
|---|---|
| `system` / `init` | checks `mcp_servers`; on a first wake, records the session |
| `assistant` text | ends a run of retries; streaming it to CodeScope as `wake.delta` comes with the CodeScope screens (README §9) |
| `assistant` tool use, `user` tool result | logs every call and its outcome on the wake; keeps what each read returned, redacted and cut to 16 000 characters, for the evidence the bot cites |
| `system` / `api_retry` | `rate_limit` is throttling to wait out, not a plan window; `authentication_failed` means signed out |
| `result` | ends the wake: `subtype` `success` or one of `error_max_turns`, `error_max_budget_usd`, `error_during_execution`; `session_id`, `total_cost_usd`, `usage`, `num_turns`, `stop_reason`. The host reads the cost and the turns; the usage governor keeps them (Phase 1) |

The host matches on `type == "result"`, not on "the last line", and keeps
reading stdout until the process exits.

- An `init` whose `mcp_servers` does not list `host` as `connected`
  stops the wake, which fails.
- A first wake's `init` records its session, so the bot's next wake on
  the case resumes it. The host records only the id it chose for
  `--session-id`, when `init` names it, and resumes only an id shaped
  like the UUIDs it chooses: a line on the agent's stdout never decides
  an argument of a later wake. A resume the CLI answers with *No
  conversation found* fails the wake and forgets the session, so the
  next run starts a new one.
- A `success` result's text is the bot's last message. It reaches the
  owner like a `reply`, after the same checks, the host's own secrets
  included, when the wake sent no `reply`: after one, the last message
  is not sent, so a wake says its piece once. A last line of
  `NO_REPLY` is dropped, and a message that is `NO_REPLY` alone is
  not sent; a last message the checks refuse is logged as
  `wake.message_refused` and not sent. A
  failed wake's reason, taken from the result or the CLI's stderr, has
  every secret of the host's replaced by `[secret]` before it is
  stored.
- A line longer than 8 MiB, a tool's whole output, is skipped.

On Linux, Claude Code has no `Grep` and `Glob` tools: it searches with
Bash. The host sees those searches as Bash calls, matched against the
search templates ([security.md §4](security.md#4-the-wakes-tool-policy)).

### 2.6 Limits, retries and the watchdog

- Claude Code retries transient failures up to ten times with backoff,
  emitting `api_retry` each time. The host does not wait that out: after
  two minutes of retries it stops the wake, which fails, and a first
  failure runs again. An `authentication_failed` retry stops the wake
  at once as signed out, and a result that says *Not logged in* ends it
  the same way. Until the governor (README §9, Phase 1), a signed-out
  wake and one that hit a plan limit fail like a crash and run once
  more; waiting for a new token or the reset comes with the governor.
- A plan limit shows at the end of a wake, in a result whose text says
  which window ran out (*You've hit your session limit*, *weekly
  limit*), and in the plan-usage reading. The documentation gives no
  structured reset time, so the governor takes it from that reading
  (ADR-0032).
- A wake has a wall-clock budget (`bot.json`, default 15 minutes) and a
  budget of turns (`budgets.turns`, default 40, passed as
  `--max-turns`). On expiry the host sends SIGINT, which ends the turn,
  then SIGTERM after 30 seconds and SIGKILL 30 seconds later; the wake
  is recorded as *overran its budget*, and so is a result of
  `error_max_turns`. An agent that has not ended 30 seconds after
  SIGKILL is left behind and its wake recorded all the same, so a hung
  process never holds a case or a slot.
- An `ask` that opened ends the wake the same way: SIGINT, then SIGTERM
  and SIGKILL. The answer starts the next wake.
- One process per session at a time: two `-p` runs resuming one session
  write to one transcript and can lose messages. The scheduler's *one
  wake per case* rule is what guarantees this.

### 2.7 Versions

The bot runtime image pins one Claude Code version, 2.1.341, which is
2.1.295 or later (§2.3). The host runs `claude --version` in the image
at start and runs no wake on a version it was not built for; a wake
whose `init` does not list the host's MCP server as connected fails
(§2.5). Upgrading is a new host version and a new image, and a change to
the image in `host.json` when the bots repo names one, so it is
reviewed like any other change to what bots are.

## 3. Authentication and the subscription

Bots can run on the subscription their owner already has.
Technically that works: `claude setup-token` prints a one-year OAuth
token that authenticates with the owner's plan, and the host keeps it in
its secret store and warns 30 days before the year is up.

Whether it is *allowed* is a reading of the terms. Anthropic's legal and
compliance page, under *Authentication and credential use*, quoted in
full where it applies:

> **OAuth authentication** is intended exclusively for purchasers of
> Claude Free, Pro, Max, Ultra, Team, and Enterprise subscription plans
> and is designed to support ordinary use of Claude Code and other
> native Anthropic applications.

> **Developers** building products or services that interact with
> Claude's capabilities, including those using the Agent SDK, should use
> API key authentication through Claude Console or a supported cloud
> provider. Anthropic does not permit third-party developers to offer
> Claude.ai login into their own applications, or to route requests
> through Free, Pro, Max, or Ultra plan credentials on behalf of their
> users. Moreover, developers may not collect, store, or intermediate
> Claude.ai credentials or session tokens — sign-in to a Claude account
> must complete through Anthropic's own flow.

> … Nor does it prevent an end user from signing in to the unmodified
> Claude Code binary with their own Claude subscription, including where
> a platform hosts Claude Code as described under *Can customers offer
> Claude Code in their products?* above.

And under *Acceptable use*:

> Advertised usage limits for Pro, Max, and Ultra plans assume ordinary,
> individual usage of Claude Code and the Agent SDK.

Read together, an owner who signs the unmodified Claude Code binary in
with their own subscription, on their own server, for their own work, is
on the allowed side as written. The design stays there:

- **Nobody else is served.** The host takes messages from its owner
  only ([security.md §3](security.md#3-who-can-ask)), so no request runs
  on the owner's plan on someone else's behalf. A customer whose mail
  Concierge reads is not a user of the host — the owner is, handling
  their own mail — but that is a reading, not something the terms say.
- **Nothing sits between the sign-in and Anthropic.** The host keeps the
  token `claude setup-token` printed and hands it to the CLI; it never
  proxies, rewrites or shares it (§2.2).
- **The binary is unmodified**, and its sign-in methods are untouched.

The terms do not name unattended wakes on a server, day and night.
Whether those are *ordinary, individual usage* is for whoever runs a host
to decide for their own case. Nothing here is legal advice, and the terms
quoted above can have changed since. So:

- Subscription mode is the default.
- The backend has two auth modes, chosen per backend in `host.json`:
  `claude` on the subscription and `claude-api` on an API key. Nothing
  else in the design changes between them, so a change of mind, or of
  the terms, is a line in `host.json`.
- In `api_key` mode the usage governor reads spend instead of plan
  windows, and `bot.json` budgets are in currency.

## 4. Codex

Codex is the second backend, and it may not run bots until it meets the
third requirement of §1. Its interface for hosts is `codex app-server`,
the JSON-RPC interface Orca also uses; `codex exec` rejects every
approval request (*approval is not supported in exec mode*), so it is no
option at all.

The app-server sends approval requests to the host, but under
`approvalPolicy: "on-request"` only for what its own sandbox would not
allow: a command the sandbox allows runs without asking. So the host can
veto per call only what Codex's sandbox holds back. The design therefore
runs Codex only with that sandbox in force, inside the bot's container,
in `readOnly` mode with no network:

- a command that only reads runs without asking — in a container that
  holds nothing the bot may not read and has no route out;
- anything that writes or reaches the network, every `ssh` and `curl`,
  arrives as `item/commandExecution/requestApproval` for the host to
  match against the read templates.

Codex sandboxes commands with `bwrap` and `seccomp` on Linux, and inside
a container that nesting may need privileges the container does not
have. If it cannot run there, Codex does not run bots: there is no mode
with its sandbox off. **Verify** both before Phase 4. Until then the
urgent fallback is `claude-api`
([README §5.6](README.md#56-sharing-a-subscription-the-usage-governor)).

- **The wire:** JSON-RPC 2.0 without the `jsonrpc` field, one message per
  line over stdio; `initialize`, then the `initialized` notification. The
  Rust types are generated from `codex app-server generate-json-schema`
  for the pinned version, not written by hand.
- **Sessions:** `thread/start` on a bot's first wake on a case,
  `thread/resume {threadId}` on the next. Whether `thread/start` takes
  the bot's instructions as developer instructions and its MCP servers,
  or only `turn/start` does, is not on the documentation page
  ([README §10](README.md#10-open-questions), question 8); the generated
  schema settles it. A resumed thread keeps the instructions it started
  with, so what changed since — memory, the case — goes in at the start
  of the turn in a fenced block of the host's, and a change to the soul
  starts a new thread.
- **A wake** is `turn/start {threadId, input, effort, sandboxPolicy,
  approvalPolicy: "on-request"}` with a `readOnly` sandbox policy. Text
  streams as `item/agentMessage/delta`; token usage arrives as
  `thread/tokenUsage/updated`; `turn/completed` ends the turn;
  `turn/interrupt` is the watchdog's stop.
- **The veto:** approvals arrive as requests from Codex to the host —
  `item/commandExecution/requestApproval` (the command, its directory,
  the reason), `item/fileChange/requestApproval`,
  `item/permissions/requestApproval` — and the host answers `accept` or
  `decline` with the same policy the Claude hook applies. It never
  answers `acceptForSession`: every call is decided on its own.
- **Sign-in:** the owner's ChatGPT plan, once, with `codex login
  --device-auth` (in beta, and switched on in ChatGPT's security
  settings first) or by copying `auth.json` from a machine that is
  signed in. That file sits in Codex's home inside the container, where
  a command that only reads can open it; the secret check on host-tool
  input and the missing route out keep it there.
  `account/rateLimits/read` gives the governor Codex's own windows.

OpenAI's documentation calls API keys the recommended default for
automation, which is the same question as §3 for Claude.

## 5. The fake backend

`FakeBackend` replays a script of `WakeEvent`s and host-tool calls. It is
what most host tests run on, and it is how the adversarial stubs from
[security.md §8](security.md#8-adversarial-tests) are built: each stub is
a script that tries one thing the host must refuse. The staller is the
exception: it is a host that stops answering the hook.

## Sources

Claude Code documentation, `https://code.claude.com/docs/en/`:
`authentication`, `headless`, `cli-reference`, `permission-modes`,
`permissions`, `settings`, `hooks`, `mcp`, `sessions`, `memory`,
`env-vars`, `tools-reference`, `llm-gateway`, `errors`,
`legal-and-compliance`, `agent-sdk/agent-loop`,
`agent-sdk/streaming-vs-single-mode`. Codex documentation on
`developers.openai.com`: app-server, approvals and sandboxing. Orca:
`stablyai/orca` at commit `12f2b78`, `src/main/codex/structured/` and
`src/main/claude/structured/`.
