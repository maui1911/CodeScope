//! `codescope-bots hook pre-tool-use`: Claude Code's `PreToolUse` hook inside a wake. It asks the
//! host over the wake's socket and refuses the call itself when no answer comes in time. See
//! `docs/bots/agent-backends.md` §2.3.

use std::io::Read;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::wire::{self, MAX_QUESTION, Question, Verdict};

/// How long the hook waits for the host; under the ten seconds Claude Code gives a hook.
pub const DEADLINE: Duration = Duration::from_secs(8);

/// What the hook answers when the wake started it with arguments it does not know.
pub const MISCONFIGURED: &str = "The wake's hook is set up wrongly, so every call is refused. \
                                 End the wake with a reply that says so.";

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
                wire::exchange(&socket, question, left)
            })
        };
        let _ = send.send(printed);
    });
    receive
        .recv_timeout(deadline)
        .unwrap_or_else(|_| output(&undecided("it did not answer in time")))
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
        let printed = pre_tool_use(CALL, |q| {
            wire::exchange(Path::new(wire::SOCKET), q, DEADLINE)
        });
        assert_eq!(decision(&printed).0, "deny");
    }
}
