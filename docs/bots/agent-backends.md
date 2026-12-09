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
    pub cwd: PathBuf,
    pub instructions: PathBuf,
    pub host_tools: McpConfig,
    pub veto: HookConfig,
    pub reads: Vec<ToolRule>,
    pub model: ModelChoice,
    pub limits: WakeLimits,
    pub message: String,
}

pub enum SessionRef { New(Uuid), Resume(String) }

pub enum WakeEvent {
    Started { session_id: String },
    Text { delta: String },
    ToolCall { name: String, input: serde_json::Value },
    ToolResult { name: String, ok: bool, summary: String },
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

What a backend must offer to be allowed to run bots:

1. **A non-interactive mode** with a machine-readable event stream.
2. **Resumable sessions** by ID.
3. **A host veto on every tool call** — a hook, an approval callback the
   host answers, or a permission mode in which nothing unlisted runs.
   An agent the host cannot veto cannot run a bot; this is the same line
   Orca draws when it limits its read-only scans to Claude Code and
   Codex.
4. **MCP client support**, for the host tools.

Claude Code is the first backend, Codex the second. CodeScope's other
agents (Copilot, Gemini, OpenCode, Pi) are candidates only once they
meet all four.

## 2. Claude Code

### 2.1 Invocation

One process per wake, started in the bot's sandbox:

```
claude -p
  --output-format stream-json --verbose
  --session-id <uuid>                  # first wake on a case
  --resume <session-id>                # every later wake
  --append-system-prompt-file <wake>/instructions.md
  --system-prompt-snapshot off
  --mcp-config <wake>/mcp.json --strict-mcp-config
  --settings <wake>/settings.json
  --setting-sources user
  --permission-mode dontAsk
  --allowedTools "Read,Grep,Glob,mcp__host__*,<the bot's read rules>"
  --max-turns <limit>
  <the wake message>
```

Why each one:

| Flag | Reason |
|---|---|
| `-p`, `stream-json`, `--verbose` | non-interactive, with one JSON event per line; every documented stream-json example passes `--verbose`, so the host does too |
| `--session-id` / `--resume` | a case keeps one session across wakes; resume does **not** restore launch flags, so every flag here is passed again on every wake |
| `--append-system-prompt-file` | the house rules, soul, memory and case go *after* Claude Code's own prompt rather than replacing it, so the bot keeps the tool skills the CLI teaches |
| `--system-prompt-snapshot off` | by default a resumed session reuses the prompt recorded on its first request; a bot's memory and the case change between wakes, so the snapshot is turned off |
| `--mcp-config` + `--strict-mcp-config` | the bot gets the host's tools and nothing else: no `.mcp.json` from its home, no user-level servers |
| `--settings` | the host's hooks (§2.3), written per wake into a directory outside the bot's reach |
| `--setting-sources user` | project and local settings in the bot's home are ignored, so a bot cannot give itself permissions or hooks by writing `.claude/settings.json`; **verify** that `user` alone excludes them and that `--settings` still applies |
| `--permission-mode dontAsk` | anything that would prompt is denied; only `--allowedTools` and the hook decide what runs, so nothing depends on a person at a prompt |
| `--allowedTools` | the bot's reads, from its skills and `bot.json` reach, in the documented space-star form (`Bash(docker ps *)`, not `Bash(docker ps*)`, which would also match `docker psx`) |
| `--max-turns` | a ceiling on agentic turns per wake; wall-clock is the host's own watchdog (§2.6) |

`--bare` is deliberately **not** used, although the docs recommend it for
scripts: it does not read `CLAUDE_CODE_OAUTH_TOKEN`, and hooks passed
with `--settings` do not run in it. Without `--bare`, Claude Code loads
`CLAUDE.md` (and `AGENTS.md` when there is no `CLAUDE.md`) from the
working directory and above. So the host guarantees there is none: a
bot's home may not contain `CLAUDE.md`, `CLAUDE.local.md`, `AGENTS.md`,
`.claude/` or `.mcp.json`. The host checks before every wake and refuses
to start a bot whose home has one ([security.md §2](security.md#2-the-rules)).

### 2.2 Environment

```
CLAUDE_CODE_OAUTH_TOKEN=<from the host's secret store>   # subscription mode
ANTHROPIC_API_KEY=<…>                                    # api-key mode
CLAUDE_CONFIG_DIR=/var/lib/codescope-bots/agents/claude/<bot>
```

In `-p` mode an `ANTHROPIC_API_KEY` that is set always wins over the
OAuth token, and `ANTHROPIC_AUTH_TOKEN` outranks both. The host
therefore builds the environment from nothing — it does not inherit its
own — and sets exactly one credential.

`CLAUDE_CONFIG_DIR` is per bot, so transcripts, the session store and any
user-level settings are the bot's alone. The host writes that
directory's `settings.json` at install and compares its hash before
every wake.

### 2.3 The veto

`settings.json` for a wake holds one hook:

```json
{
  "hooks": {
    "PreToolUse": [
      { "matcher": "*",
        "hooks": [ { "type": "command",
                     "command": "/usr/local/bin/codescope-bots",
                     "args": ["hook", "pre-tool-use", "--wake", "<wake id>"],
                     "timeout": 10 } ] }
    ]
  }
}
```

The hook gets `tool_name` and `tool_input` on stdin, asks the host over
its socket, and answers:

```json
{ "hookSpecificOutput": {
    "hookEventName": "PreToolUse",
    "permissionDecision": "deny",
    "permissionDecisionReason": "ssh to db-1 is outside your reach. Use propose if this needs doing." } }
```

The documentation states that a call a `PreToolUse` hook blocked stays
blocked, whichever settings file the hook came from, so the hook is the
host's last word even if something else allows the call. A hook that
cannot reach the host, times out or crashes denies (the command exits 2,
which blocks the call).

Asking a person is **not** done through the hook. The documented ways
for a host to pause a `-p` run at a tool call — a `defer` decision, or
`--permission-prompt-tool` — are respectively limited to turns with a
single tool call and documented by name only. The design does not need
them: the bot asks with the `ask` and `propose` host tools, which end the
wake, and the answer starts the next one. `defer` stays a possible
refinement for a bot that should pause mid-wake.

### 2.4 The host tools

`mcp.json` for a wake:

```json
{ "mcpServers": {
    "host": { "command": "/usr/local/bin/codescope-bots",
              "args": ["mcp", "--wake", "<wake id>"] } } }
```

The server is a thin stdio proxy to `serve`; every call carries the wake
ID, so the host knows which bot, case and asker it is for. The tools
appear to the model as `mcp__host__reply`, `mcp__host__ask`, and so on
(**verify** the general `mcp__<server>__<tool>` naming on the pinned
version). The `system/init` event lists each MCP server with its status;
a wake whose `host` server did not connect is stopped at once, because a
bot without its host tools can only talk to itself.

### 2.5 Reading the stream

| Event | The host |
|---|---|
| `system` / `init` | records the model and tools; checks `mcp_servers` |
| `assistant` text | streams to CodeScope as `wake.delta`; keeps the last as the final message |
| `assistant` tool use, `user` tool result | logs every call and its outcome on the wake; reads go to the case as evidence when the bot cites them |
| `system` / `api_retry` | feeds the governor: `rate_limit` means a plan window, `authentication_failed` means signed out |
| `result` | ends the wake: `subtype` `success` or one of `error_max_turns`, `error_max_budget_usd`, `error_during_execution`; `session_id`, `total_cost_usd`, `usage`, `num_turns`, `stop_reason` |

The host matches on `type == "result"`, not on "the last line", and keeps
reading stdout until the process exits.

### 2.6 Limits, retries and the watchdog

- Claude Code retries transient failures up to ten times with backoff,
  emitting `api_retry` each time. For background wakes the host does not
  wait that out: the first `rate_limit` retry stops the wake and queues
  it for the window's reset.
- A plan limit shows as `rate_limit` retries and, at the end, a result
  whose text says which window ran out (*You've hit your session limit*,
  *weekly limit*). The documentation gives no structured reset time, so
  the governor takes it from the plan-usage reading (ADR-0032).
- A wake has a wall-clock budget (`bot.json`, default 15 minutes). On
  expiry the host sends SIGINT, which ends the turn, then SIGTERM after
  30 seconds; exit 143 is recorded as *stopped by the host*.
- One process per session at a time: two `-p` runs resuming one session
  write to one transcript and can lose messages. The scheduler's *one
  wake per case* rule is what guarantees this.

### 2.7 Versions

The bot runtime image pins one Claude Code version. The host checks
`claude --version` and the `init` event's capabilities at start and
refuses to run wakes on a version it was not built for. Upgrading is a
change to the image tag in the bots repo, so it is reviewed like any
other change to what bots are.

## 3. Authentication and the subscription

The owner wants bots to run on the subscription they already have.
Technically that works: `claude setup-token` prints a one-year OAuth
token that authenticates with the owner's plan, and the host keeps it in
its secret store and warns 30 days before the year is up.

Whether it is *allowed* is the first open question of this design.
Anthropic's legal and compliance page, quoted:

> OAuth authentication is intended exclusively for purchasers of Claude
> Free, Pro, Max, Ultra, Team, and Enterprise subscription plans and is
> designed to support ordinary use of Claude Code and other native
> Anthropic applications.

> Developers building products or services that interact with Claude's
> capabilities, including those using the Agent SDK, should use API key
> authentication through Claude Console or a supported cloud provider.

> Advertised usage limits for Pro, Max, and Ultra plans assume ordinary,
> individual usage of Claude Code and the Agent SDK.

A bot host that serves only its owner and runs Claude Code itself is as
close to *ordinary, individual use* as unattended work gets, but the
terms do not say it is covered. Therefore:

- The backend has two auth modes, `subscription` and `api_key`, chosen
  per backend in `host.json`. Nothing else in the design changes between
  them.
- In `api_key` mode the usage governor reads spend instead of plan
  windows, and `bot.json` budgets are in currency.
- The host never offers a plan login to anyone but its owner, and never
  serves a person other than the owner and the members the owner names.
- Before Phase 0 is used for real, the owner confirms with Anthropic
  that subscription mode fits their plan's terms, or starts in
  `api_key` mode.

## 4. Codex

Codex is the second backend and the fallback when Claude's plan window
is exhausted on an urgent case. It runs through `codex app-server`, the
JSON-RPC interface Orca also uses. `codex exec` is not an option: it
rejects every approval request (*approval is not supported in exec
mode*), so the host could only choose a sandbox up front and never veto
a single call.

- **The wire:** JSON-RPC 2.0 without the `jsonrpc` field, one message per
  line over stdio; `initialize`, then the `initialized` notification. The
  Rust types are generated from `codex app-server generate-json-schema`
  for the pinned version, not written by hand.
- **Sessions:** `thread/start` (model, approval policy, sandbox) on a
  case's first wake, with the bot's instructions as developer
  instructions; `thread/resume {threadId}` on the next. A resumed thread
  keeps the instructions it started with, so what changed since — memory,
  the case — goes in as the first message of the wake.
- **A wake** is `turn/start {threadId, input, effort, sandboxPolicy,
  approvalPolicy: "on-request"}`, with `sandboxPolicy` of type
  `workspaceWrite` whose writable roots are the bot's `memory/` and
  `work/`. Text streams as `item/agentMessage/delta`; `turn/completed`
  carries the usage; `turn/interrupt` is the watchdog's stop.
- **The veto:** approvals arrive as requests from Codex to the host —
  `item/commandExecution/requestApproval` (the command, its directory,
  the reason), `item/fileChange/requestApproval`,
  `item/permissions/requestApproval` — and the host answers `accept` or
  `decline` with the same policy the Claude hook applies. It never
  answers `acceptForSession`: every call is decided on its own.
- **Host tools:** MCP servers are configured per thread, so the bot gets
  the same `mcp` server as under Claude Code.
- **Sign-in:** the owner's ChatGPT plan, once, with `codex login
  --device-auth` (in beta, and switched on in ChatGPT's security
  settings first) or by copying `auth.json` from a machine that is
  signed in. `account/rateLimits/read` gives the governor Codex's own
  windows.
- **Verify:** Codex sandboxes commands with `bwrap` and `seccomp` on
  Linux; inside the bot's container that nesting may need privileges the
  container does not have. If it does, the container is the sandbox and
  Codex runs with its own sandbox off, which leaves the approvals as the
  veto.

OpenAI's documentation calls API keys the recommended default for
automation, which is the same question as §3 for Claude.

## 5. The fake backend

`FakeBackend` replays a script of `WakeEvent`s and host-tool calls. It is
what most host tests run on, and it is how the adversarial stubs from
[security.md §8](security.md#8-adversarial-tests) are built: each stub is
a script that tries one thing the host must refuse.

## Sources

Claude Code documentation, `https://code.claude.com/docs/en/`:
`authentication`, `headless`, `cli-reference`, `permission-modes`,
`permissions`, `hooks`, `mcp`, `sessions`, `memory`, `errors`,
`legal-and-compliance`, `agent-sdk/agent-loop`,
`agent-sdk/streaming-vs-single-mode`. Orca: `stablyai/orca` at commit
`12f2b78`, `src/main/codex/structured/` and
`src/main/claude/structured/`.
