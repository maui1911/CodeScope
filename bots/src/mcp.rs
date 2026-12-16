//! `codescope-bots mcp`: the host tools as an MCP server on stdio, inside a wake. It decides
//! nothing: every call goes over the wake's socket to the door, which runs it. See
//! `docs/bots/agent-backends.md` §2.4.

use std::io::{BufRead, Read, Write};
use std::path::Path;
use std::time::Duration;

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::wire::{self, MAX_QUESTION, Question, ToolResult};

/// The MCP versions the server speaks, newest first; a client that asks for one of them gets it,
/// any other client the newest.
pub const PROTOCOL_VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// How long a tool call waits for the host.
pub const CALL_DEADLINE: Duration = Duration::from_secs(30);

/// Serves MCP over `input` and `output`, one JSON-RPC message per line, until `input` ends;
/// `call` runs a tool by name with its arguments. `tools` is what `tools/list` gives.
pub fn serve(
    mut input: impl BufRead,
    mut output: impl Write,
    tools: &Value,
    mut call: impl FnMut(&str, Value) -> ToolResult,
) -> Result<()> {
    loop {
        let mut line = Vec::new();
        let read = (&mut input)
            .take(MAX_QUESTION + 1)
            .read_until(b'\n', &mut line)?;
        if read == 0 {
            return Ok(());
        }
        if read as u64 > MAX_QUESTION {
            bail!("a message from the client is longer than {MAX_QUESTION} bytes");
        }
        let text = String::from_utf8_lossy(&line);
        if text.trim().is_empty() {
            continue;
        }
        if let Some(response) = respond(text.trim_end(), tools, &mut call) {
            serde_json::to_writer(&mut output, &response)?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
}

/// The server as the binary runs it: on stdio, asking the door at `socket`, with `tools`.
pub fn run(socket: &Path, tools: &Value) -> Result<()> {
    serve(
        std::io::stdin().lock(),
        std::io::stdout().lock(),
        tools,
        |name, arguments| {
            let question = Question::HostTool {
                name: name.to_string(),
                arguments,
            };
            wire::exchange(socket, &question, CALL_DEADLINE).unwrap_or_else(|error| {
                ToolResult::refused(format!(
                    "The host did not answer this call ({error:#}), so it may or may not have \
                     taken effect. Try once more; if that fails too, end the wake."
                ))
            })
        },
    )
}

fn respond(
    line: &str,
    tools: &Value,
    call: &mut impl FnMut(&str, Value) -> ToolResult,
) -> Option<Value> {
    let Ok(message) = serde_json::from_str::<Value>(line) else {
        return Some(error(Value::Null, -32700, "Parse error"));
    };
    let Some(fields) = message.as_object() else {
        return Some(error(
            Value::Null,
            -32600,
            "Invalid Request: one message per line, and no batches",
        ));
    };
    let method = fields.get("method").and_then(Value::as_str)?;
    let id = fields.get("id").cloned()?;
    let params = fields.get("params").cloned().unwrap_or_else(|| json!({}));
    let result = match method {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Value::as_str);
            let version = asked
                .filter(|v| PROTOCOL_VERSIONS.contains(v))
                .unwrap_or(PROTOCOL_VERSIONS[0]);
            json!({
                "protocolVersion": version,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": "codescope-bots", "version": env!("CARGO_PKG_VERSION") }
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools }),
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(error(id, -32602, "Invalid params: tools/call needs a name"));
            };
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if !arguments.is_object() {
                return Some(error(id, -32602, "Invalid params: arguments is an object"));
            }
            let result = call(name, arguments);
            json!({
                "content": [ { "type": "text", "text": result.text } ],
                "isError": result.is_error
            })
        }
        _ => return Some(error(id, -32601, "Method not found")),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

fn error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(lines: &[Value], mut call: impl FnMut(&str, Value) -> ToolResult) -> Vec<Value> {
        let input: String = lines.iter().map(|line| format!("{line}\n")).collect();
        let mut output = Vec::new();
        serve(input.as_bytes(), &mut output, &crate::tools::catalog(), &mut call).unwrap();
        String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn request(id: i64, method: &str, params: Value) -> Value {
        json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
    }

    fn no_calls(name: &str, _: Value) -> ToolResult {
        panic!("called {name}")
    }

    #[test]
    fn the_handshake_agrees_on_a_version_and_offers_tools() {
        let answers = session(
            &[
                request(
                    1,
                    "initialize",
                    json!({ "protocolVersion": "2025-06-18",
                            "capabilities": {},
                            "clientInfo": { "name": "claude-code" } }),
                ),
                json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
                request(2, "initialize", json!({ "protocolVersion": "1999-01-01" })),
                request(3, "ping", json!({})),
            ],
            no_calls,
        );
        assert_eq!(
            answers.len(),
            3,
            "a notification gets no answer: {answers:?}"
        );
        assert_eq!(answers[0]["id"], 1);
        assert_eq!(answers[0]["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(answers[0]["result"]["serverInfo"]["name"], "codescope-bots");
        assert!(answers[0]["result"]["capabilities"]["tools"].is_object());
        assert_eq!(
            answers[1]["result"]["protocolVersion"],
            PROTOCOL_VERSIONS[0]
        );
        assert_eq!(
            answers[2],
            json!({ "jsonrpc": "2.0", "id": 3, "result": {} })
        );
    }

    #[test]
    fn the_tool_list_is_the_hosts() {
        let answers = session(&[request(1, "tools/list", json!({}))], no_calls);
        let tools = answers[0]["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, crate::tools::NAMES);
        for tool in tools {
            assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
            assert_eq!(tool["inputSchema"]["additionalProperties"], false, "{tool}");
            assert!(!tool["description"].as_str().unwrap().is_empty());
        }
    }

    #[test]
    fn a_call_goes_to_the_host_and_comes_back_as_text() {
        let mut asked = Vec::new();
        let answers = session(
            &[
                request(
                    7,
                    "tools/call",
                    json!({ "name": "reply",
                            "arguments": { "text": "web-1 is out of memory" } }),
                ),
                request(8, "tools/call", json!({ "name": "withdraw" })),
            ],
            |name, arguments| {
                asked.push((name.to_string(), arguments));
                if name == "reply" {
                    ToolResult::done("Sent.")
                } else {
                    ToolResult::refused("withdraw needs an ask.")
                }
            },
        );
        assert_eq!(
            asked,
            [
                (
                    "reply".to_string(),
                    json!({ "text": "web-1 is out of memory" })
                ),
                ("withdraw".to_string(), json!({})),
            ]
        );
        assert_eq!(
            answers[0]["result"],
            json!({ "content": [ { "type": "text", "text": "Sent." } ], "isError": false })
        );
        assert_eq!(answers[1]["result"]["isError"], true);
    }

    #[test]
    fn what_the_server_cannot_read_gets_a_json_rpc_error() {
        let input = [
            "not json".to_string(),
            "[1, 2]".to_string(),
            request(1, "resources/list", json!({})).to_string(),
            request(2, "tools/call", json!({})).to_string(),
            request(3, "tools/call", json!({ "name": "reply", "arguments": [] })).to_string(),
            json!({ "jsonrpc": "2.0", "id": 9, "result": {} }).to_string(),
            String::new(),
        ]
        .join("\n");
        let mut output = Vec::new();
        serve(input.as_bytes(), &mut output, &json!([]), no_calls).unwrap();
        let codes: Vec<i64> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| {
                serde_json::from_str::<Value>(line).unwrap()["error"]["code"]
                    .as_i64()
                    .unwrap()
            })
            .collect();
        assert_eq!(codes, [-32700, -32600, -32601, -32602, -32602]);
    }
}
