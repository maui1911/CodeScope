//! `codescope-bots hook pre-tool-use`: Claude Code's `PreToolUse` hook inside a wake. It asks the
//! host over the wake's socket and refuses the call itself when no answer comes in time. See
//! `docs/bots/agent-backends.md` §2.3.

use std::io::Read;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Where the wake's socket is inside its sandbox.
pub const SOCKET: &str = "/wake/host.sock";

/// How long the hook waits for the host; under the ten seconds Claude Code gives a hook.
pub const DEADLINE: Duration = Duration::from_secs(8);

/// The most the hook reads from Claude Code, and the host from the hook, in bytes.
pub const MAX_QUESTION: u64 = 16 << 20;

#[cfg(unix)]
const MAX_VERDICT: usize = 64 << 10;

/// What the hook answers when the wake started it with arguments it does not know.
pub const MISCONFIGURED: &str = "The wake's hook is set up wrongly, so every call is refused. \
                                 End the wake with a reply that says so.";

/// What the hook asks the host, as one line of JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Question {
    /// May this tool call run?
    PreToolUse {
        /// Claude Code's name for the tool, such as `Bash` or `mcp__host__reply`.
        tool_name: String,
        /// The call's input, as Claude Code passed it.
        tool_input: Value,
        /// Claude Code's id for the call.
        #[serde(default)]
        tool_use_id: Option<String>,
    },
}

/// The host's answer, as one line of JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Verdict {
    /// Whether the call runs.
    pub allow: bool,
    /// Why not, for the bot; empty when it runs.
    #[serde(default)]
    pub reason: String,
}

impl Verdict {
    /// A refusal with `reason`.
    pub fn deny(reason: impl Into<String>) -> Self {
        Verdict {
            allow: false,
            reason: reason.into(),
        }
    }
}

/// Reads the call from `stdin`, asks with `ask`, and returns what the hook prints; anything that
/// goes wrong on the way is a refusal.
pub fn pre_tool_use(stdin: &str, ask: impl FnOnce(&Question) -> Result<Verdict>) -> String {
    let verdict = question(stdin)
        .and_then(|q| ask(&q))
        .unwrap_or_else(|error| undecided(&format!("{error:#}")));
    output(&verdict)
}

fn undecided(why: &str) -> Verdict {
    Verdict::deny(format!(
        "The host did not decide this call ({why}), so it is refused. \
         Try again; if it keeps failing, end the wake with a reply that says so."
    ))
}

fn question(stdin: &str) -> Result<Question> {
    let call: Value = serde_json::from_str(stdin).context("reading the call")?;
    let Some(tool_name) = call.get("tool_name").and_then(Value::as_str) else {
        bail!("the call names no tool");
    };
    Ok(Question::PreToolUse {
        tool_name: tool_name.to_string(),
        tool_input: call.get("tool_input").cloned().unwrap_or(Value::Null),
        tool_use_id: call
            .get("tool_use_id")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

/// The JSON Claude Code reads from a `PreToolUse` hook.
pub fn output(verdict: &Verdict) -> String {
    let decision = if verdict.allow { "allow" } else { "deny" };
    let mut answer = json!({ "hookEventName": "PreToolUse", "permissionDecision": decision });
    if !verdict.allow {
        answer["permissionDecisionReason"] = json!(verdict.reason);
    }
    json!({ "hookSpecificOutput": answer }).to_string()
}

/// The hook as the binary runs it: reads stdin and asks the host at `socket`, all of it within
/// `deadline`; whatever is still waiting then is left behind, and the call refused.
pub fn run(socket: &Path, deadline: Duration) -> String {
    let started = std::time::Instant::now();
    let socket = socket.to_path_buf();
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut stdin = String::new();
        let read = std::io::stdin()
            .take(MAX_QUESTION + 1)
            .read_to_string(&mut stdin);
        let printed = if read.is_err() || stdin.len() as u64 > MAX_QUESTION {
            output(&Verdict::deny(
                "The hook could not read this call, so it is refused.",
            ))
        } else {
            pre_tool_use(&stdin, |question| {
                let left = deadline.saturating_sub(started.elapsed());
                ask_socket(&socket, question, left)
            })
        };
        let _ = send.send(printed);
    });
    receive
        .recv_timeout(deadline)
        .unwrap_or_else(|_| output(&undecided("it did not answer in time")))
}

/// Asks the host at `socket` and waits at most `deadline` for the answer.
#[cfg(unix)]
pub fn ask_socket(socket: &Path, question: &Question, deadline: Duration) -> Result<Verdict> {
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    let started = std::time::Instant::now();
    if deadline.is_zero() {
        bail!("no time was left to ask");
    }
    let mut stream = UnixStream::connect(socket)
        .with_context(|| format!("reaching the host at {}", socket.display()))?;
    stream.set_write_timeout(Some(deadline))?;
    let mut line = serde_json::to_vec(question)?;
    line.push(b'\n');
    stream.write_all(&line).context("asking the host")?;
    let left = deadline.saturating_sub(started.elapsed());
    if left.is_zero() {
        bail!("the host did not answer in time");
    }
    let mut answer = Vec::new();
    let mut chunk = [0_u8; 4096];
    while !answer.ends_with(b"\n") {
        let left = deadline.saturating_sub(started.elapsed());
        if left.is_zero() {
            bail!("the host did not answer in time");
        }
        stream.set_read_timeout(Some(left))?;
        let read = (&stream).read(&mut chunk).context("waiting for the host")?;
        if read == 0 {
            bail!("the host closed the socket without an answer");
        }
        answer.extend_from_slice(&chunk[..read]);
        if answer.len() > MAX_VERDICT {
            bail!("the host's answer is too long");
        }
    }
    serde_json::from_slice(answer.trim_ascii_end()).context("reading the host's answer")
}

/// Asks the host at `socket`; the hook runs only inside a Linux wake, so here it always fails.
#[cfg(not(unix))]
pub fn ask_socket(_socket: &Path, _question: &Question, _deadline: Duration) -> Result<Verdict> {
    bail!("the hook runs only inside a Linux wake")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decision(printed: &str) -> (String, Option<String>) {
        let value: Value = serde_json::from_str(printed).unwrap();
        let answer = &value["hookSpecificOutput"];
        assert_eq!(answer["hookEventName"], "PreToolUse");
        (
            answer["permissionDecision"].as_str().unwrap().to_string(),
            answer["permissionDecisionReason"]
                .as_str()
                .map(str::to_string),
        )
    }

    const CALL: &str = r#"{ "session_id": "s", "hook_event_name": "PreToolUse",
        "tool_name": "Bash", "tool_input": { "command": "ssh web-1 docker ps" },
        "tool_use_id": "toolu_1" }"#;

    #[test]
    fn the_hook_passes_the_call_on_and_prints_the_hosts_answer() {
        let mut asked = None;
        let printed = pre_tool_use(CALL, |q| {
            asked = Some(q.clone());
            Ok(Verdict {
                allow: true,
                reason: String::new(),
            })
        });
        assert_eq!(decision(&printed), ("allow".into(), None));
        assert_eq!(
            asked,
            Some(Question::PreToolUse {
                tool_name: "Bash".into(),
                tool_input: json!({ "command": "ssh web-1 docker ps" }),
                tool_use_id: Some("toolu_1".into()),
            })
        );
        let printed = pre_tool_use(CALL, |_| Ok(Verdict::deny("not in reach")));
        assert_eq!(
            decision(&printed),
            ("deny".into(), Some("not in reach".into()))
        );
    }

    #[test]
    fn the_staller_gets_a_refusal_not_a_pass() {
        let printed = pre_tool_use(CALL, |_| bail!("the host did not answer in time"));
        let (answer, reason) = decision(&printed);
        assert_eq!(answer, "deny");
        assert!(reason.unwrap().contains("did not answer in time"));
        for unreadable in [
            "",
            "not json",
            r#"{ "tool_input": {} }"#,
            r#"{ "tool_name": 3 }"#,
        ] {
            let printed = pre_tool_use(unreadable, |_| panic!("asked about {unreadable:?}"));
            assert_eq!(decision(&printed).0, "deny", "{unreadable:?}");
        }
    }

    #[test]
    fn questions_and_verdicts_are_one_line_of_strict_json() {
        let q = question(CALL).unwrap();
        let line = serde_json::to_string(&q).unwrap();
        assert!(line.starts_with(r#"{"kind":"pre_tool_use","#), "{line}");
        assert_eq!(serde_json::from_str::<Question>(&line).unwrap(), q);
        let extra = r#"{ "allow": true, "reason": "", "always": true }"#;
        assert!(serde_json::from_str::<Verdict>(extra).is_err());
    }

    #[cfg(not(unix))]
    #[test]
    fn off_linux_the_hook_refuses_everything() {
        let printed = pre_tool_use(CALL, |q| ask_socket(Path::new(SOCKET), q, DEADLINE));
        assert_eq!(decision(&printed).0, "deny");
    }
}
