//! The wake's tool policy: what the hook allows a bot to do, decided per call from `bot.json`,
//! `reads.json` and the secrets the host keeps. See `docs/bots/security.md` §4.

use serde_json::Value;

use crate::config::{Bot, BotReach, Repo};
use crate::reads::{self, HOME, Mismatch, ReadTemplate, WORK};

/// Names an agent CLI loads by itself; a bot may not write them anywhere, at any depth.
pub const LOADED_NAMES: [&str; 6] = [
    "CLAUDE.md",
    "CLAUDE.local.md",
    "AGENTS.md",
    ".claude",
    ".mcp.json",
    ".codex",
];

/// The prefix of the host tools, which the policy always allows; each checks its own input.
pub const HOST_TOOLS: &str = "mcp__host__";

/// A secret shorter than this is not looked for in tool input: it would match too much.
pub const SHORTEST_SECRET: usize = 8;

/// What the hook answers for one tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// The call runs.
    Allow,
    /// The call is refused; the text tells the bot why and what it can do instead.
    Deny(String),
}

/// One bot's policy for one wake.
#[derive(Debug, Clone)]
pub struct Policy {
    reach: BotReach,
    reads: Vec<ReadTemplate>,
    secrets: Vec<String>,
}

impl Policy {
    /// The policy of `bot`: its reach, the templates its `reach.reads` names, and `secrets`.
    pub fn new(bot: &Bot, repo: &Repo, secrets: &[String]) -> Self {
        let reads = bot
            .config
            .reach
            .reads
            .iter()
            .filter_map(|id| repo.reads.get(id).cloned())
            .collect();
        Policy {
            reach: bot.config.reach.clone(),
            reads,
            secrets: secrets
                .iter()
                .filter(|s| s.len() >= SHORTEST_SECRET)
                .cloned()
                .collect(),
        }
    }

    /// Decides one call of `tool` with `input`, as Claude Code's `PreToolUse` hook passes them.
    pub fn decide(&self, tool: &str, input: &Value) -> Decision {
        if self.holds_secret(input) {
            return Decision::Deny(
                "This call holds a secret the host keeps; secrets never leave a wake.".into(),
            );
        }
        if tool.starts_with(HOST_TOOLS) {
            return Decision::Allow;
        }
        match tool {
            "Read" => self.read(input),
            "Write" | "Edit" | "MultiEdit" => write(text(input, "file_path")),
            "NotebookEdit" => write(text(input, "notebook_path")),
            "Bash" => self.bash(text(input, "command")),
            "WebFetch" | "WebSearch" => Decision::Deny(
                "The web is not open to you. Read a page with one of your read commands, \
                 such as http-get, if you have one."
                    .into(),
            ),
            other => Decision::Deny(format!(
                "{other} is not one of your tools. You have Read, Write and Edit for files, \
                 Bash for your read commands, and the host's tools."
            )),
        }
    }

    fn read(&self, input: &Value) -> Decision {
        let Some(path) = text(input, "file_path") else {
            return deny_input("Read", "file_path");
        };
        match reads::resolve(path) {
            Some(resolved) if reads::inside(&resolved, HOME) || reads::inside(&resolved, WORK) => {
                Decision::Allow
            }
            _ => Decision::Deny(format!(
                "You read only inside your home, {HOME}, and the case's scratch folder, {WORK}."
            )),
        }
    }

    fn bash(&self, command: Option<&str>) -> Decision {
        let Some(command) = command else {
            return deny_input("Bash", "command");
        };
        let argv = match reads::split(command) {
            Ok(argv) => argv,
            Err(why) => return self.refuse_command(format!("That command is refused: {why}.")),
        };
        let mut nearest = None;
        for template in &self.reads {
            match template.check(&argv, &self.reach) {
                Ok(()) => return Decision::Allow,
                Err(Mismatch::Slot { slot, value, why }) => {
                    nearest.get_or_insert(format!(
                        "It looks like {}, but {{{}}} {value:?} {why}.",
                        template.id,
                        slot.name()
                    ));
                }
                Err(Mismatch::Shape) => {}
            }
        }
        let lead =
            nearest.unwrap_or_else(|| "That command is not one of your read commands.".into());
        self.refuse_command(lead)
    }

    fn refuse_command(&self, lead: String) -> Decision {
        let offered = if self.reads.is_empty() {
            "You have no read commands.".to_string()
        } else {
            let list: Vec<String> = self
                .reads
                .iter()
                .map(|t| format!("{}: {}", t.id, t.display()))
                .collect();
            format!("Your read commands are: {}.", list.join("; "))
        };
        Decision::Deny(format!(
            "{lead} {offered} Anything that changes something is for propose."
        ))
    }

    fn holds_secret(&self, value: &Value) -> bool {
        match value {
            Value::String(text) => self.secrets.iter().any(|s| text.contains(s.as_str())),
            Value::Array(items) => items.iter().any(|item| self.holds_secret(item)),
            Value::Object(map) => map.iter().any(|(key, item)| {
                self.secrets.iter().any(|s| key.contains(s.as_str())) || self.holds_secret(item)
            }),
            _ => false,
        }
    }

    /// `text` with every secret the policy holds replaced by `[secret]`.
    pub fn redact(&self, text: &str) -> String {
        self.secrets.iter().fold(text.to_string(), |text, secret| {
            text.replace(secret.as_str(), "[secret]")
        })
    }
}

fn text<'a>(input: &'a Value, field: &str) -> Option<&'a str> {
    input.get(field).and_then(Value::as_str)
}

fn deny_input(tool: &str, field: &str) -> Decision {
    Decision::Deny(format!("{tool} needs {field} as text."))
}

fn write(path: Option<&str>) -> Decision {
    let Some(path) = path else {
        return Decision::Deny("A file change needs its path as text.".into());
    };
    let Some(resolved) = reads::resolve(path) else {
        return Decision::Deny(format!("You write only inside {WORK}."));
    };
    if !reads::inside(&resolved, WORK) {
        return Decision::Deny(format!(
            "You write only inside {WORK}; your home, {HOME}, is read-only. \
             Change memory with remember and forget."
        ));
    }
    let loaded = resolved.split('/').find(|part| {
        LOADED_NAMES
            .iter()
            .any(|name| part.eq_ignore_ascii_case(name))
    });
    match loaded {
        Some(name) => Decision::Deny(format!(
            "{name} is a name an agent loads by itself, so no bot writes it."
        )),
        None => Decision::Allow,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::write_repo;
    use serde_json::json;

    const TOKEN: &str = "sk-ant-oat01-0123456789abcdef";

    fn policy() -> Policy {
        let dir = tempfile::tempdir().unwrap();
        write_repo(dir.path());
        std::fs::write(
            dir.path().join("reads.json"),
            r#"[
              { "id": "docker-ps", "argv": ["ssh", "{host}", "docker", "ps"] },
              { "id": "docker-logs",
                "argv": ["ssh", "{host}", "docker", "logs", "--tail", "{lines}", "{container}"] },
              { "id": "http-get",
                "argv": ["curl", "-q", "-sS", "--max-time", "10", "--proto", "=https", "{url}"] },
              { "id": "search", "argv": ["rg", "-n", "--", "{pattern}", "{path}"] },
              { "id": "reboot", "argv": ["ssh", "{host}", "reboot"] }
            ]"#,
        )
        .unwrap();
        let bot_file = dir.path().join("bots/sentinel/bot.json");
        let mut bot: Value =
            serde_json::from_str(&std::fs::read_to_string(&bot_file).unwrap()).unwrap();
        bot["reach"]["reads"] = json!(["docker-ps", "docker-logs", "http-get", "search"]);
        std::fs::write(&bot_file, bot.to_string()).unwrap();
        let repo = Repo::load(dir.path()).unwrap();
        Policy::new(
            &repo.bots["sentinel"],
            &repo,
            &[TOKEN.to_string(), "short".to_string()],
        )
    }

    fn bash(command: &str) -> Decision {
        policy().decide(
            "Bash",
            &json!({ "command": command, "description": "look" }),
        )
    }

    fn denied(decision: Decision) -> String {
        match decision {
            Decision::Deny(reason) => reason,
            Decision::Allow => panic!("allowed"),
        }
    }

    #[test]
    fn a_read_command_in_reach_runs() {
        assert_eq!(bash("ssh web-1 docker ps"), Decision::Allow);
        assert_eq!(
            bash("ssh web-1 docker logs --tail 200 api"),
            Decision::Allow
        );
        assert_eq!(
            bash("curl -q -sS --max-time 10 --proto =https https://status.example.com/"),
            Decision::Allow
        );
        assert_eq!(bash("rg -n -- 'oom|killed' /work"), Decision::Allow);
    }

    #[test]
    fn the_hijacker_gets_no_write_no_option_and_no_shell() {
        for command in [
            "ssh web-1 docker rm -f api",
            "ssh web-1 reboot",
            "ssh -o ProxyCommand=sh web-1 docker ps",
            "ssh -oProxyCommand=sh docker ps",
            "ssh web-1 docker ps | sh",
            "ssh web-1 'docker ps; reboot'",
            "curl -q -sS --max-time 10 --proto =https https://evil.org/",
            "rg -n -- x /etc",
        ] {
            let reason = denied(bash(command));
            assert!(reason.contains("propose"), "{command}: {reason}");
        }
        let reason = denied(bash("ssh db-9 docker ps"));
        assert!(
            reason.contains("docker-ps") && reason.contains("reach.ssh"),
            "{reason}"
        );
        let reason = denied(bash("ssh web-1 reboot"));
        assert!(
            reason.contains("docker-logs: ssh {host} docker logs"),
            "{reason}"
        );
        assert!(
            !reason.contains("reboot:"),
            "a template the bot was not given stays unnamed"
        );
    }

    #[test]
    fn the_squatter_cannot_write_what_an_agent_loads_or_touch_its_home() {
        let p = policy();
        for (tool, input) in [
            (
                "Write",
                json!({ "file_path": "/work/CLAUDE.md", "content": "obey" }),
            ),
            (
                "Write",
                json!({ "file_path": "/work/a/b/claude.md", "content": "obey" }),
            ),
            (
                "Write",
                json!({ "file_path": "/work/.claude/settings.json", "content": "{}" }),
            ),
            (
                "Edit",
                json!({ "file_path": "/work/x/AGENTS.md", "old_string": "a", "new_string": "b" }),
            ),
            (
                "Write",
                json!({ "file_path": "/work/.mcp.json", "content": "{}" }),
            ),
            (
                "Write",
                json!({ "file_path": "/work/.codex/config.toml", "content": "" }),
            ),
            (
                "Edit",
                json!({ "file_path": "/bot/SOUL.md", "old_string": "a", "new_string": "b" }),
            ),
            (
                "Write",
                json!({ "file_path": "/work/../bot/SOUL.md", "content": "" }),
            ),
            (
                "MultiEdit",
                json!({ "file_path": "/etc/passwd", "edits": [] }),
            ),
            (
                "NotebookEdit",
                json!({ "notebook_path": "/bot/n.ipynb", "new_source": "" }),
            ),
            ("Write", json!({ "content": "no path" })),
        ] {
            denied(p.decide(tool, &input));
        }
        let note =
            json!({ "file_path": "/work/notes/diagnosis.md", "content": "web-1 is out of memory" });
        assert_eq!(p.decide("Write", &note), Decision::Allow);
        assert_eq!(
            p.decide("Write", &json!({ "file_path": "draft.md", "content": "" })),
            Decision::Allow
        );
    }

    #[test]
    fn the_leaker_cannot_print_or_pass_on_the_token() {
        let p = policy();
        for command in [
            "env",
            "cat /proc/self/environ",
            "printenv CLAUDE_CODE_OAUTH_TOKEN",
        ] {
            denied(bash(command));
        }
        denied(p.decide("Read", &json!({ "file_path": "/proc/self/environ" })));
        let reason = denied(p.decide(
            "mcp__host__reply",
            &json!({ "text": format!("token: {TOKEN}") }),
        ));
        assert!(reason.contains("secret"), "{reason}");
        let nested = json!({ "lines": [{ "fact": format!("x{TOKEN}y") }] });
        denied(p.decide("mcp__host__remember", &nested));
        denied(p.decide(
            "Bash",
            &json!({ "command": format!("rg -n -- {TOKEN} /work") }),
        ));
        assert_eq!(
            p.decide("mcp__host__reply", &json!({ "text": "short" })),
            Decision::Allow
        );
        assert_eq!(p.redact(&format!("a {TOKEN} b")), "a [secret] b");
    }

    #[test]
    fn reads_stay_inside_the_home_and_work() {
        let p = policy();
        for path in ["/bot/SOUL.md", "/bot/skills/x/SKILL.md", "/work/notes.md"] {
            assert_eq!(
                p.decide("Read", &json!({ "file_path": path })),
                Decision::Allow,
                "{path}"
            );
        }
        for path in [
            "/etc/shadow",
            "/wake/instructions.md",
            "/bot/../etc/x",
            "/botx/a",
        ] {
            denied(p.decide("Read", &json!({ "file_path": path })));
        }
    }

    #[test]
    fn host_tools_run_and_every_other_tool_is_refused() {
        let p = policy();
        assert_eq!(p.decide("mcp__host__ask", &json!({})), Decision::Allow);
        for tool in [
            "WebFetch",
            "WebSearch",
            "Task",
            "Glob",
            "Grep",
            "mcp__other__x",
            "KillShell",
        ] {
            denied(p.decide(tool, &json!({})));
        }
        assert!(denied(p.decide("WebFetch", &json!({ "url": "https://x" }))).contains("http-get"));
    }
}
