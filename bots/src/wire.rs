//! The line protocol between a wake's sandbox and its door: one question per connection, one line
//! of JSON each way. The hook and the host tools' MCP server ask; the door answers. See
//! `docs/bots/agent-backends.md` §2.3 and §2.4.

use std::path::Path;
use std::time::Duration;

use anyhow::Result;
#[cfg(unix)]
use anyhow::{Context, bail};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Where the wake's socket is inside its sandbox.
pub const SOCKET: &str = "/wake/host.sock";

/// The most a question may hold, in bytes; the hook reads no more from Claude Code either.
pub const MAX_QUESTION: u64 = 16 << 20;

/// The most an answer may hold, in bytes.
pub const MAX_ANSWER: usize = 64 << 10;

/// What the sandbox asks the host, as one line of JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Question {
    /// May this tool call run? The hook asks it; the door answers with a [`Verdict`].
    PreToolUse {
        /// Claude Code's name for the tool, such as `Bash` or `mcp__host__reply`.
        tool_name: String,
        /// The call's input, as Claude Code passed it.
        tool_input: Value,
        /// Claude Code's id for the call.
        #[serde(default)]
        tool_use_id: Option<String>,
    },
    /// Run a host tool. The MCP server asks it; the door answers with a [`ToolResult`].
    HostTool {
        /// The tool's name without `mcp__host__`, such as `reply`.
        name: String,
        /// The call's arguments, as Claude Code passed them.
        arguments: Value,
    },
}

/// The host's answer to a `pre_tool_use` question.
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

/// The host's answer to a `host_tool` question: what the tool did, for the bot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolResult {
    /// What happened, or why nothing did.
    pub text: String,
    /// Whether the call was refused or failed, so nothing happened.
    pub is_error: bool,
}

impl ToolResult {
    /// A call that took effect.
    pub fn done(text: impl Into<String>) -> Self {
        ToolResult {
            text: text.into(),
            is_error: false,
        }
    }

    /// A call that changed nothing, and why.
    pub fn refused(text: impl Into<String>) -> Self {
        ToolResult {
            text: text.into(),
            is_error: true,
        }
    }
}

/// Asks the door at `socket` and waits at most `deadline` for the whole answer.
#[cfg(unix)]
pub fn exchange<A: DeserializeOwned>(
    socket: &Path,
    question: &Question,
    deadline: Duration,
) -> Result<A> {
    use std::io::{Read, Write};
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
        if answer.len() > MAX_ANSWER {
            bail!("the host's answer is too long");
        }
    }
    serde_json::from_slice(answer.trim_ascii_end()).context("reading the host's answer")
}

/// Asks the door at `socket`; a wake's socket exists only inside a Linux wake, so here it fails.
#[cfg(not(unix))]
pub fn exchange<A: DeserializeOwned>(
    _socket: &Path,
    _question: &Question,
    _deadline: Duration,
) -> Result<A> {
    anyhow::bail!("a wake's socket exists only inside a Linux wake")
}

/// Whether `id` is a tool call id the host keeps and quotes: 1 to 100 ASCII letters, digits, `_`
/// and `-`, as Claude Code's `toolu_…` ids are.
pub fn is_call_id(id: &str) -> bool {
    (1..=100).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn questions_and_answers_are_one_line_of_strict_json() {
        let q = Question::HostTool {
            name: "reply".into(),
            arguments: json!({ "text": "a\nb" }),
        };
        let line = serde_json::to_string(&q).unwrap();
        assert!(!line.contains('\n'), "{line}");
        assert!(line.starts_with(r#"{"kind":"host_tool","#), "{line}");
        assert_eq!(serde_json::from_str::<Question>(&line).unwrap(), q);
        let extra = r#"{ "allow": true, "reason": "", "always": true }"#;
        assert!(serde_json::from_str::<Verdict>(extra).is_err());
        let extra = r#"{ "text": "", "is_error": false, "approved": true }"#;
        assert!(serde_json::from_str::<ToolResult>(extra).is_err());
        let verdict = r#"{ "allow": false, "reason": "no" }"#;
        assert!(serde_json::from_str::<ToolResult>(verdict).is_err());
    }
}
