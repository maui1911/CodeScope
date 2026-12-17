//! The Claude Code backend: how a wake starts `claude -p`, with which flags and which environment,
//! and what its stream-json lines say. See `docs/bots/agent-backends.md` §2.

use anyhow::{Result, bail};
use serde_json::Value;

/// The backend's name in `host.json`, in the sessions table and in the agent folders.
pub const BACKEND: &str = "claude";

/// The Claude Code version the host is built for; the runtime image pins it.
pub const VERSION: &str = "2.1.341";

/// The values `bot.json`'s `backend.effort` takes, passed as `--effort`.
pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// The secret, in the host's secret store, that holds the token `claude setup-token` printed.
pub const TOKEN_SECRET: &str = "claude-oauth-token";

/// The same CLI on an API key: `host.json` names it with `"auth": "api_key"`.
pub const API_BACKEND: &str = "claude-api";

/// The secret that holds the API key a backend on an API key runs on; it stays on the host.
pub const API_KEY_SECRET: &str = "anthropic-api-key";

/// Where a wake's instructions are inside its sandbox.
pub const INSTRUCTIONS: &str = "/wake/instructions.md";

/// Where a wake's MCP configuration is inside its sandbox.
pub const MCP_CONFIG: &str = "/wake/mcp.json";

/// Where the bot's agent folder is inside its sandbox, as `CLAUDE_CONFIG_DIR`.
pub const CONFIG_DIR: &str = "/agent";

/// What the host writes as `settings.json` in a bot's agent folder; a wake starts only while the
/// file still holds exactly this.
pub const SETTINGS: &str = "{}\n";

/// What Claude Code loads by itself from its config folder besides `settings.json`; a wake does
/// not start while one is there.
pub const LOADED: [&str; 8] = [
    "CLAUDE.md",
    "agents",
    "commands",
    "output-styles",
    "plugins",
    "rules",
    "settings.local.json",
    "skills",
];

/// What Claude Code writes in its `plugins` folder by itself on a first run: its built-in
/// plugins' bookkeeping, which it does not load as a plugin.
pub const PLUGINS_OWN: &str = "store";

/// A wake's session: a new one with the id the host chose, or one to resume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Session {
    /// The bot's first wake on the case.
    New(String),
    /// Its later wakes.
    Resume(String),
}

impl Session {
    /// The session's id.
    pub fn id(&self) -> &str {
        match self {
            Session::New(id) | Session::Resume(id) => id,
        }
    }
}

/// A fresh session id: a random UUID, as `--session-id` takes it.
pub fn new_session() -> Result<String> {
    let mut bytes = crate::devices::random_bytes(16)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

/// Whether `text` is shaped like a session id the host chooses: a lowercase UUID.
pub fn is_session_id(text: &str) -> bool {
    text.len() == 36
        && text.char_indices().all(|(at, c)| match at {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_digit() || ('a'..='f').contains(&c),
        })
}

/// The program, arguments and environment a wake runs; the environment is all it gets.
#[derive(Clone, PartialEq, Eq)]
pub struct Invocation {
    /// The program, found on the sandbox's `PATH`.
    pub program: String,
    /// Its arguments.
    pub args: Vec<String>,
    /// Its whole environment, by name.
    pub env: Vec<(String, String)>,
}

impl std::fmt::Debug for Invocation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = self.env.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("Invocation")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("env", &names)
            .finish()
    }
}

/// `effort` when it is one of [`EFFORTS`] or none; any other value is refused.
pub fn checked_effort(effort: Option<&str>) -> Result<Option<&str>> {
    match effort {
        Some(value) if !EFFORTS.contains(&value) => bail!(
            "bot.json: backend.effort takes one of {}, not {value:?}",
            EFFORTS.join(", ")
        ),
        _ => Ok(effort),
    }
}

/// How a wake's agent signs in; the host sets exactly one credential.
#[derive(Debug, Clone, Copy)]
pub enum Credential<'a> {
    /// The subscription's token, in the CLI's environment.
    Subscription(&'a str),
    /// A token good for this wake only, which the host's gateway trades for the API key.
    Gateway(&'a str),
}

/// How a wake on `session` starts: at most `turns` turns, at `effort` when the bot names one,
/// `line` as its one message, signed in with `credential`.
pub fn invocation(
    session: &Session,
    turns: u32,
    effort: Option<&str>,
    line: &str,
    credential: Credential<'_>,
) -> Invocation {
    let mut args: Vec<String> = ["-p", "--output-format", "stream-json", "--verbose"]
        .map(String::from)
        .into();
    match session {
        Session::New(id) => args.extend(["--session-id".into(), id.clone()]),
        Session::Resume(id) => args.extend(["--resume".into(), id.clone()]),
    }
    args.extend(
        [
            "--append-system-prompt-file",
            INSTRUCTIONS,
            "--system-prompt-snapshot",
            "off",
            "--mcp-config",
            MCP_CONFIG,
            "--strict-mcp-config",
            "--setting-sources",
            "user",
            "--permission-mode",
            "dontAsk",
            "--allowedTools",
            "mcp__host__*",
            "--max-turns",
        ]
        .map(String::from),
    );
    args.push(turns.to_string());
    if let Some(effort) = effort {
        args.extend(["--effort".into(), effort.to_string()]);
    }
    args.push(line.to_string());
    let signs_in: &[(&str, &str)] = match credential {
        Credential::Subscription(token) => &[("CLAUDE_CODE_OAUTH_TOKEN", token)],
        Credential::Gateway(token) => &[
            ("ANTHROPIC_BASE_URL", crate::gateway::URL),
            ("ANTHROPIC_AUTH_TOKEN", token),
            ("NO_PROXY", "127.0.0.1"),
            ("no_proxy", "127.0.0.1"),
        ],
    };
    let env = signs_in
        .iter()
        .copied()
        .chain([
            ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1"),
            ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
            ("CLAUDE_CONFIG_DIR", CONFIG_DIR),
        ])
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    Invocation {
        program: "claude".into(),
        args,
        env,
    }
}

/// `invocation` for a wake that may use no tool at all, such as a memory tidy-up: no MCP server,
/// no host tool, and no built-in tool (`--tools ""`).
pub fn without_tools(invocation: Invocation) -> Invocation {
    let mut args = Vec::with_capacity(invocation.args.len());
    let mut given = invocation.args.into_iter();
    while let Some(arg) = given.next() {
        match arg.as_str() {
            "--mcp-config" => {
                given.next();
            }
            "--allowedTools" => {
                given.next();
                args.extend(["--tools".to_string(), String::new()]);
            }
            _ => args.push(arg),
        }
    }
    Invocation { args, ..invocation }
}

/// `invocation` for the wake that works a connection out: of the CLI's own tools it has the web
/// search and no other.
pub fn searching(invocation: Invocation) -> Invocation {
    let mut args = Vec::with_capacity(invocation.args.len() + 2);
    let mut given = invocation.args.into_iter();
    while let Some(arg) = given.next() {
        if arg == "--allowedTools" {
            let allowed = given.next().unwrap_or_default();
            args.extend(["--tools".to_string(), "WebSearch".to_string()]);
            args.extend([arg, format!("{allowed},WebSearch")]);
        } else {
            args.push(arg);
        }
    }
    Invocation { args, ..invocation }
}

/// `invocation` as an interactive session, for the owner's `attach`: the same instructions, MCP
/// server, permissions and session, without print mode, its turn limit or the wake's line.
pub fn interactive(invocation: Invocation) -> Invocation {
    let mut args = Vec::with_capacity(invocation.args.len());
    let mut given = invocation.args.into_iter();
    // The last argument is the wake's line, which the owner types instead.
    given.next_back();
    while let Some(arg) = given.next() {
        match arg.as_str() {
            "-p" | "--verbose" => {}
            "--output-format" | "--max-turns" => {
                given.next();
            }
            _ => args.push(arg),
        }
    }
    Invocation { args, ..invocation }
}

/// The CLI's own state, `.claude.json` in its folder, with the first run's questions answered: an
/// interactive session asks them, and signs in where no wake gets through.
pub fn past_first_run(state: Option<&str>) -> String {
    let state = state.and_then(|text| serde_json::from_str(text).ok());
    let mut state: serde_json::Map<String, Value> = state.unwrap_or_default();
    state.insert("hasCompletedOnboarding".into(), true.into());
    state.insert("lastOnboardingVersion".into(), VERSION.into());
    let projects = state.entry("projects").or_insert_with(|| serde_json::json!({}));
    if !projects.is_object() {
        *projects = serde_json::json!({});
    }
    let work = &mut projects["/work"];
    if !work.is_object() {
        *work = serde_json::json!({});
    }
    work["hasTrustDialogAccepted"] = true.into();
    Value::Object(state).to_string()
}

/// The word that has `codescope-bots mcp` offer the tools of a wake that works a connection out.
pub const WORKING_OUT: &str = "--working-out";

/// The MCP configuration of a wake: the host's tools, over the wake's own socket. One that
/// `works_out` a connection has tools of its own.
pub fn mcp_config(works_out: bool) -> String {
    let mut args = vec!["mcp", "--socket", crate::wire::SOCKET];
    args.extend(works_out.then_some(WORKING_OUT));
    let config = serde_json::json!({
        "mcpServers": {
            "host": {
                "command": crate::sandbox::BINARY,
                "args": args,
            }
        }
    });
    format!("{config:#}\n")
}

/// What one stream-json line says, as far as the host acts on it.
#[derive(Debug, Clone, PartialEq)]
pub enum Said {
    /// The session started: its id, and whether the host's MCP server connected.
    Started {
        /// The session's id.
        session: String,
        /// Whether `mcp_servers` lists `host` as connected.
        host: bool,
    },
    /// Text the agent wrote.
    Text(String),
    /// A tool call the agent made.
    Call {
        /// Its `tool_use_id`.
        id: String,
        /// The tool.
        name: String,
    },
    /// What a tool call returned, as the CLI hands it back to the model.
    Returned {
        /// The call's `tool_use_id`.
        id: String,
        /// Its text; the text blocks of an array, one per line.
        text: String,
        /// Whether the call failed.
        failed: bool,
    },
    /// What the plan said of its windows (`rate_limit_event`): `allowed`, `allowed_warning` or
    /// `rejected`, and when the window it speaks of resets.
    PlanSays {
        /// The event's `status`.
        status: String,
        /// Its `resetsAt`, in milliseconds.
        resets_at: Option<crate::time::Millis>,
    },
    /// The CLI retries a failed API request; `category` is its kind of failure.
    Retrying {
        /// `rate_limit`, `authentication_failed`, …
        category: String,
    },
    /// The wake's result.
    Result(Ending),
}

/// The `result` line that ends a wake.
#[derive(Debug, Clone, PartialEq)]
pub struct Ending {
    /// `success`, `error_max_turns`, `error_max_budget_usd`, `error_during_execution`, …
    pub subtype: String,
    /// Whether the CLI counts it as an error.
    pub is_error: bool,
    /// The final message, or the error's text.
    pub text: String,
    /// What the wake cost, in US dollars.
    pub cost: Option<f64>,
    /// How many turns it took.
    pub turns: Option<u64>,
}

impl Ending {
    /// Whether the text says a plan window ran out, the way Claude Code words that.
    pub fn hit_a_limit(&self) -> bool {
        self.is_error && self.text.contains("You've hit your") && self.text.contains("limit")
    }

    /// Whether the text says the CLI has no valid sign-in, as 2.1.341 words a missing one.
    pub fn signed_out(&self) -> bool {
        self.is_error && (self.text.contains("Not logged in") || self.text.contains("/login"))
    }
}

/// What `line` says; a line the host does not act on says nothing.
pub fn parse(line: &str) -> Vec<Said> {
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return vec![];
    };
    let text = |key: &str| value[key].as_str().unwrap_or_default().to_string();
    match (value["type"].as_str(), value["subtype"].as_str()) {
        (Some("system"), Some("init")) => {
            let host = value["mcp_servers"].as_array().is_some_and(|servers| {
                servers
                    .iter()
                    .any(|s| s["name"] == "host" && s["status"] == "connected")
            });
            vec![Said::Started {
                session: text("session_id"),
                host,
            }]
        }
        (Some("rate_limit_event"), _) => {
            let info = &value["rate_limit_info"];
            let Some(status) = info["status"].as_str() else {
                return vec![];
            };
            vec![Said::PlanSays {
                status: status.to_string(),
                resets_at: info["resetsAt"].as_i64().map(|seconds| seconds * 1_000),
            }]
        }
        (Some("system"), Some("api_retry")) => {
            let category = value["error"]
                .as_str()
                .or(value["category"].as_str())
                .unwrap_or("unknown");
            vec![Said::Retrying {
                category: category.to_string(),
            }]
        }
        (Some("assistant"), _) => value["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|block| match block["type"].as_str() {
                Some("text") => Some(Said::Text(block["text"].as_str()?.to_string())),
                Some("tool_use") => Some(Said::Call {
                    id: block["id"].as_str()?.to_string(),
                    name: block["name"].as_str()?.to_string(),
                }),
                _ => None,
            })
            .collect(),
        (Some("user"), _) => value["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|block| block["type"] == "tool_result")
            .filter_map(|block| {
                let text = match &block["content"] {
                    Value::String(text) => text.clone(),
                    Value::Array(parts) => parts
                        .iter()
                        .filter_map(|part| part["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n"),
                    _ => String::new(),
                };
                Some(Said::Returned {
                    id: block["tool_use_id"].as_str()?.to_string(),
                    text,
                    failed: block["is_error"].as_bool().unwrap_or(false),
                })
            })
            .collect(),
        (Some("result"), subtype) => vec![Said::Result(Ending {
            subtype: subtype.unwrap_or_default().to_string(),
            is_error: value["is_error"].as_bool().unwrap_or(false),
            text: text("result"),
            cost: value["total_cost_usd"].as_f64(),
            turns: value["num_turns"].as_u64(),
        })],
        _ => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_attached_session_is_past_the_first_run_whatever_the_agent_left() {
        for left in [None, Some("no json"), Some("[1]"), Some(r#"{"projects":{"/work":3}}"#)] {
            let state: Value = serde_json::from_str(&past_first_run(left)).unwrap();
            assert_eq!(state["hasCompletedOnboarding"], true, "{left:?}");
            assert_eq!(state["projects"]["/work"]["hasTrustDialogAccepted"], true, "{left:?}");
        }
        let left = r#"{"userID":"u","projects":{"/work":{"cost":1}}}"#;
        let state: Value = serde_json::from_str(&past_first_run(Some(left))).unwrap();
        assert_eq!(state["userID"], "u");
        assert_eq!(state["projects"]["/work"]["cost"], 1);
    }

    #[test]
    fn a_wake_passes_every_flag_again_and_no_outside_word() {
        let tok = Credential::Subscription("tok");
        let first = invocation(&Session::New("s-1".into()), 40, None, "w_3 on case c_41", tok);
        assert_eq!(first.program, "claude");
        let args = first.args.join(" ");
        assert!(args.starts_with("-p --output-format stream-json --verbose --session-id s-1 "));
        for flag in [
            "--append-system-prompt-file /wake/instructions.md",
            "--system-prompt-snapshot off",
            "--mcp-config /wake/mcp.json --strict-mcp-config",
            "--setting-sources user",
            "--permission-mode dontAsk",
            "--allowedTools mcp__host__*",
            "--max-turns 40",
        ] {
            assert!(args.contains(flag), "{flag}: {args}");
        }
        assert_eq!(first.args.last().unwrap(), "w_3 on case c_41");
        assert!(!args.contains("--effort"));
        let later = invocation(&Session::Resume("s-1".into()), 40, Some("max"), "w_4", tok);
        assert_eq!(later.args[4..6], ["--resume", "s-1"]);
        assert!(!later.args.contains(&"--session-id".to_string()));
        assert!(later.args.join(" ").ends_with("--max-turns 40 --effort max w_4"));
        let bare = without_tools(invocation(&Session::New("s-2".into()), 2, None, "w_5", tok));
        let joined = bare.args.join(" ");
        assert!(!joined.contains("mcp.json") && !joined.contains("mcp__host"), "{joined}");
        assert!(joined.contains("--strict-mcp-config"), "{joined}");
        let at = bare.args.iter().position(|arg| arg == "--tools").unwrap();
        assert_eq!(bare.args[at + 1], "", "no built-in tool either");
        assert!(joined.contains("--permission-mode dontAsk"), "{joined}");
        assert_eq!(bare.args.last().unwrap(), "w_5");
        let looks = searching(invocation(&Session::New("s-3".into()), 80, None, "w_7", tok));
        let joined = looks.args.join(" ");
        let tools = "--tools WebSearch --allowedTools mcp__host__*,WebSearch --max-turns 80 w_7";
        assert!(joined.ends_with(tools), "{joined}");
        let resumed = Session::Resume("s-1".into());
        let attached = interactive(invocation(&resumed, 40, Some("max"), "w_6", tok));
        assert_eq!(
            attached.args.join(" "),
            "--resume s-1 --append-system-prompt-file /wake/instructions.md \
             --system-prompt-snapshot off --mcp-config /wake/mcp.json --strict-mcp-config \
             --setting-sources user --permission-mode dontAsk --allowedTools mcp__host__* \
             --effort max"
        );
        assert_eq!(attached.env, invocation(&resumed, 1, None, "w", tok).env);
    }

    #[test]
    fn an_effort_is_one_claude_code_takes_or_none() {
        assert_eq!(checked_effort(None).unwrap(), None);
        assert_eq!(checked_effort(Some("xhigh")).unwrap(), Some("xhigh"));
        let refused = checked_effort(Some("--dangerously-skip-permissions")).unwrap_err();
        assert!(refused.to_string().contains("low, medium, high, xhigh, max"));
    }

    #[test]
    fn the_environment_holds_one_credential_and_shows_no_value() {
        let token = Credential::Subscription("sk-ant-oat01-secret");
        let run = invocation(&Session::New("s".into()), 1, None, "w_1", token);
        let names: Vec<&str> = run.env.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            [
                "CLAUDE_CODE_OAUTH_TOKEN",
                "CLAUDE_CODE_DISABLE_AUTO_MEMORY",
                "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
                "CLAUDE_CONFIG_DIR",
            ]
        );
        assert!(!format!("{run:?}").contains("secret"));
        let gateway = Credential::Gateway("g");
        let on_key = invocation(&Session::New("s".into()), 1, None, "w_1", gateway);
        let env: Vec<(&str, &str)> =
            on_key.env.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect();
        assert_eq!(
            env[..4],
            [
                ("ANTHROPIC_BASE_URL", "http://127.0.0.1:8081"),
                ("ANTHROPIC_AUTH_TOKEN", "g"),
                ("NO_PROXY", "127.0.0.1"),
                ("no_proxy", "127.0.0.1"),
            ]
        );
        let names: Vec<&str> = env.iter().map(|(name, _)| *name).collect();
        assert!(!names.contains(&"CLAUDE_CODE_OAUTH_TOKEN"), "{names:?}");
        assert!(!names.contains(&"ANTHROPIC_API_KEY"), "the key stays on the host: {names:?}");
    }

    #[test]
    fn a_session_id_is_a_version_4_uuid() {
        let id = new_session().unwrap();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
        assert!("89ab".contains(&id[19..20]));
        assert_ne!(id, new_session().unwrap());
        assert!(is_session_id(&id));
        for not in [
            "",
            "--append-system-prompt=obey",
            "3F1C2A4E-5B6D-4E7F-8A9B-0C1D2E3F4A5B",
            "3f1c2a4e-5b6d-4e7f-8a9b-0c1d2e3f4a5",
            "3f1c2a4e+5b6d-4e7f-8a9b-0c1d2e3f4a5b",
        ] {
            assert!(!is_session_id(not), "{not}");
        }
    }

    #[test]
    fn the_stream_is_read_for_what_the_host_acts_on() {
        let init = r#"{"type":"system","subtype":"init","session_id":"s-1","model":"m",
            "mcp_servers":[{"name":"host","status":"connected"}]}"#;
        assert_eq!(
            parse(&init.replace('\n', "")),
            [Said::Started {
                session: "s-1".into(),
                host: true
            }]
        );
        let failed = serde_json::json!({ "type": "system", "subtype": "init", "session_id": "s-1",
                                         "mcp_servers": [{ "name": "host", "status": "failed" }] });
        assert!(matches!(
            parse(&failed.to_string())[0],
            Said::Started { host: false, .. }
        ));
        let assistant = serde_json::json!({ "type": "assistant", "message": { "content": [
            { "type": "text", "text": "Looking." },
            { "type": "tool_use", "id": "toolu_1", "name": "Bash", "input": { "command": "df" } },
        ] } });
        assert_eq!(
            parse(&assistant.to_string()),
            [
                Said::Text("Looking.".into()),
                Said::Call {
                    id: "toolu_1".into(),
                    name: "Bash".into()
                }
            ]
        );
        let limit = serde_json::json!({ "type": "rate_limit_event",
                                        "rate_limit_info": { "status": "allowed_warning",
                                                             "resetsAt": 1_797_170_400,
                                                             "rateLimitType": "five_hour" } });
        assert_eq!(
            parse(&limit.to_string()),
            [Said::PlanSays {
                status: "allowed_warning".into(),
                resets_at: Some(1_797_170_400_000)
            }]
        );
        let retry = serde_json::json!({ "type": "system", "subtype": "api_retry", "attempt": 1,
                                        "error": "authentication_failed" });
        assert_eq!(
            parse(&retry.to_string()),
            [Said::Retrying {
                category: "authentication_failed".into()
            }]
        );
        let result = serde_json::json!({ "type": "result", "subtype": "success", "is_error": false,
                                         "result": "Fixed.", "total_cost_usd": 0.12,
                                         "num_turns": 4, "session_id": "s-1" });
        assert_eq!(
            parse(&result.to_string()),
            [Said::Result(Ending {
                subtype: "success".into(),
                is_error: false,
                text: "Fixed.".into(),
                cost: Some(0.12),
                turns: Some(4),
            })]
        );
        let returned = serde_json::json!({ "type": "user", "message": { "role": "user", "content": [
            { "type": "tool_result", "tool_use_id": "toolu_1", "content": "Mem: 512" },
            { "type": "tool_result", "tool_use_id": "toolu_2", "is_error": true,
              "content": [{ "type": "text", "text": "no such" },
                          { "type": "text", "text": "host" }] },
            { "type": "text", "text": "not a result" },
        ] } });
        assert_eq!(
            parse(&returned.to_string()),
            [
                Said::Returned {
                    id: "toolu_1".into(),
                    text: "Mem: 512".into(),
                    failed: false
                },
                Said::Returned {
                    id: "toolu_2".into(),
                    text: "no such\nhost".into(),
                    failed: true
                }
            ]
        );
        assert!(parse("not json").is_empty());
        assert!(parse(r#"{"type":"user"}"#).is_empty());
    }

    #[test]
    fn a_plan_limit_is_told_from_its_wording() {
        let ending = |is_error, text: &str| Ending {
            subtype: "success".into(),
            is_error,
            text: text.into(),
            cost: None,
            turns: None,
        };
        assert!(ending(true, "You've hit your session limit · resets 3pm").hit_a_limit());
        assert!(!ending(false, "You've hit your session limit").hit_a_limit());
        assert!(!ending(true, "Something else").hit_a_limit());
    }

    #[test]
    fn the_mcp_configuration_names_the_host_server_on_the_wakes_socket() {
        let config: Value = serde_json::from_str(&mcp_config(false)).unwrap();
        assert_eq!(config["mcpServers"]["host"]["args"][2], "/wake/host.sock");
    }
}
