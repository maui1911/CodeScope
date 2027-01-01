//! How an agent in a tab reaches the agent of another project (#728).
//!
//! The agent's CLI starts `codescope agent-mcp`, an MCP server on stdio with the tools
//! `list_agents` and `open_agent`. It asks the running CodeScope, over a loopback connection, for
//! the address of a session; the CLI then carries the message itself. CodeScope never sees what
//! the agents say to each other.
//!
//! The port and a token for it are in a file only the user can read, which the tab's environment
//! names ([`LINK_VAR`]). Any program of the user can read that file, so the token keeps other
//! users of the machine out and nothing more.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::agents::claude::live_session::LiveProcess;
use crate::projects::{Project, ProjectKind, ProjectsConfig};

/// The argument that makes the `codescope` binary the MCP server.
pub const MCP_ARG: &str = "agent-mcp";
/// In a tab's environment: the file with the running CodeScope's port and token.
pub const LINK_VAR: &str = "CODESCOPE_AGENT_LINK";
/// In a tab's environment: which tab it is.
pub const TAB_VAR: &str = "CODESCOPE_TAB";

/// How long a call waits for CodeScope, which may be asking the user or starting a session.
const ANSWER_WITHIN: Duration = Duration::from_secs(6 * 60);
/// How long CodeScope waits for the one line a caller sends.
const ASK_WITHIN: Duration = Duration::from_secs(5);
const LONGEST_LINE: u64 = 1 << 20;

const MCP_VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const INSTRUCTIONS: &str = "CodeScope runs the agents of the user's projects. To ask the agent of \
    another project something, get its address here with open_agent, which also starts one when \
    none is open, and send your message to that address with SendMessage. Do this instead of \
    picking a session by its name from ListAgents: those names follow the conversation, don't say \
    which project a session is in, and change.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "tool", rename_all = "snake_case")]
pub enum Call {
    ListAgents,
    OpenAgent { project: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    pub text: String,
    pub is_error: bool,
}

impl Reply {
    pub fn done(text: impl Into<String>) -> Self {
        Self { text: text.into(), is_error: false }
    }

    pub fn refused(text: impl Into<String>) -> Self {
        Self { text: text.into(), is_error: true }
    }
}

#[derive(Serialize, Deserialize)]
struct Link {
    port: u16,
    token: String,
}

#[derive(Serialize, Deserialize)]
struct Question {
    token: String,
    tab: String,
    call: Call,
}

/// Listens on loopback for the calls of this run's tabs, writes how to reach it to `link_file`,
/// and answers each with `answer(tab, call)` on a thread of its own.
pub fn listen(
    link_file: &Path,
    answer: impl Fn(String, Call) -> Reply + Send + Sync + 'static,
) -> Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).context("listen on loopback")?;
    let token = uuid::Uuid::new_v4().to_string();
    let link = Link { port: listener.local_addr()?.port(), token: token.clone() };
    crate::atomic_write::write_atomic_private(link_file, &serde_json::to_vec(&link)?)
        .with_context(|| format!("write {}", link_file.display()))?;
    let answer = Arc::new(answer);
    std::thread::Builder::new().name("agent-link".into()).spawn(move || {
        for stream in listener.incoming().flatten() {
            let (answer, token) = (answer.clone(), token.clone());
            std::thread::spawn(move || {
                if let Err(err) = answer_one(stream, &token, answer.as_ref()) {
                    eprintln!("agent link: {err:#}");
                }
            });
        }
    })?;
    Ok(())
}

fn answer_one(
    stream: TcpStream,
    token: &str,
    answer: &(impl Fn(String, Call) -> Reply + ?Sized),
) -> Result<()> {
    stream.set_read_timeout(Some(ASK_WITHIN))?;
    let question: Question = serde_json::from_str(&read_line(&stream)?).context("read a call")?;
    if question.token != token {
        bail!("a call came without this run's token");
    }
    write_line(&stream, &answer(question.tab, question.call))
}

/// Asks the CodeScope that wrote `link_file`, as the agent in `tab`.
pub fn ask(link_file: &Path, tab: &str, call: Call) -> Result<Reply> {
    let link: Link = serde_json::from_slice(&std::fs::read(link_file)?)?;
    let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, link.port))?;
    stream.set_read_timeout(Some(ANSWER_WITHIN))?;
    write_line(&stream, &Question { token: link.token, tab: tab.to_owned(), call })?;
    Ok(serde_json::from_str(&read_line(&stream)?)?)
}

fn read_line(stream: &TcpStream) -> Result<String> {
    let mut line = String::new();
    BufReader::new(stream.take(LONGEST_LINE)).read_line(&mut line)?;
    Ok(line)
}

fn write_line(mut stream: &TcpStream, value: &impl Serialize) -> Result<()> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    Ok(stream.write_all(&line)?)
}

/// The MCP server as `codescope agent-mcp` runs it, for the tab its environment names.
pub fn run_mcp() -> Result<()> {
    let link = std::env::var_os(LINK_VAR).filter(|link| !link.is_empty());
    let tab = std::env::var(TAB_VAR).unwrap_or_default();
    serve_mcp(std::io::stdin().lock(), std::io::stdout().lock(), |call| {
        let Some(link) = link.as_deref() else {
            return Reply::refused("This agent doesn't run in a CodeScope tab, so CodeScope can't \
                                   find other agents for it.");
        };
        ask(Path::new(link), &tab, call).unwrap_or_else(|err| {
            Reply::refused(format!("CodeScope didn't answer ({err:#})."))
        })
    })
}

/// Serves MCP over `input` and `output`, one JSON-RPC message per line, until `input` ends.
pub fn serve_mcp(
    input: impl BufRead,
    mut output: impl Write,
    mut call: impl FnMut(Call) -> Reply,
) -> Result<()> {
    for line in input.lines() {
        if let Some(response) = respond(&line?, &mut call) {
            serde_json::to_writer(&mut output, &response)?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
    Ok(())
}

fn respond(line: &str, call: &mut impl FnMut(Call) -> Reply) -> Option<Value> {
    if line.trim().is_empty() {
        return None;
    }
    let Ok(message) = serde_json::from_str::<Value>(line) else {
        return Some(failure(Value::Null, -32700, "Parse error"));
    };
    // A message without an id is a notification, and one without a method an answer.
    let (method, id) = (message.get("method")?.as_str()?, message.get("id")?.clone());
    let params = &message["params"];
    let result = match method {
        "initialize" => {
            let asked = params["protocolVersion"].as_str();
            json!({
                "protocolVersion": asked
                    .filter(|version| MCP_VERSIONS.contains(version))
                    .unwrap_or(MCP_VERSIONS[0]),
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "codescope", "version": env!("CARGO_PKG_VERSION") },
                "instructions": INSTRUCTIONS,
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools() }),
        "tools/call" => {
            let mut wanted = params["arguments"].as_object().cloned().unwrap_or_default();
            wanted.insert("tool".into(), params["name"].clone());
            let reply = match serde_json::from_value(Value::Object(wanted)) {
                Ok(wanted) => call(wanted),
                Err(err) => Reply::refused(format!("CodeScope can't read this call: {err}.")),
            };
            json!({
                "content": [{ "type": "text", "text": reply.text }],
                "isError": reply.is_error,
            })
        }
        _ => return Some(failure(id, -32601, "Method not found")),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

fn failure(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn tools() -> Value {
    json!([
        {
            "name": "list_agents",
            "description": "Lists the user's projects whose agent you can reach, each with its \
                group and whether a session is open. Use it to pick the right project before \
                open_agent, and when two projects could be meant.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false },
            "annotations": { "readOnlyHint": true },
        },
        {
            "name": "open_agent",
            "description": "Gives the address of the agent of another project, and starts one \
                when none is open. Pass the address as `to` of SendMessage. The user may be asked \
                first. An address stops working when its session ends: call this again then.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project": {
                        "type": "string",
                        "description": "The project's name as list_agents gives it, or \
                            `group/name` when two projects share the name.",
                    },
                },
                "required": ["project"],
                "additionalProperties": false,
            },
        },
    ])
}

/// The `--mcp-config` file that gives Claude Code this server, run by `exe`.
pub fn mcp_config(exe: &Path) -> Value {
    json!({
        "mcpServers": {
            "codescope": { "type": "stdio", "command": exe, "args": [MCP_ARG] }
        }
    })
}

/// The argument that gives Claude Code the server in `config`, as typed into the tab's shell. With
/// `=`, because Claude Code reads every word after a bare `--mcp-config` as one more file, also the
/// prompt of a dispatch.
pub fn mcp_arg(config: &Path) -> String {
    let quote = if cfg!(windows) { "''" } else { r"'\''" };
    format!("'--mcp-config={}'", config.to_string_lossy().replace('\'', quote))
}

/// The name of the group `project` is in.
pub fn group_of<'a>(config: &'a ProjectsConfig, project: &Project) -> Option<&'a str> {
    let id = project.group_id.as_deref()?;
    config.project_groups.iter().find(|group| group.id == id).map(|group| group.name.as_str())
}

/// The projects an agent can be reached in: the ones with a folder on this machine.
pub fn reachable(config: &ProjectsConfig) -> impl Iterator<Item = &Project> {
    config
        .projects
        .iter()
        .filter(|project| project.kind == ProjectKind::Local && !project.path.is_empty())
}

/// The project `wanted` names, as `name` or `group/name` in any case, or why there is none.
pub fn find_project<'a>(
    config: &'a ProjectsConfig,
    wanted: &str,
) -> std::result::Result<&'a Project, String> {
    let wanted = wanted.trim();
    let in_full = |project: &Project| match group_of(config, project) {
        Some(group) => format!("{group}/{}", project.name),
        None => project.name.clone(),
    };
    let same = |name: &str| name.to_lowercase() == wanted.to_lowercase();
    let found: Vec<&Project> = reachable(config)
        .filter(|project| same(&project.name) || same(&in_full(project)))
        .collect();
    match found.as_slice() {
        [project] => Ok(project),
        [] => Err(format!(
            "CodeScope has no project named \"{wanted}\". Its projects: {}.",
            reachable(config).map(in_full).collect::<Vec<_>>().join(", ")
        )),
        several => Err(format!(
            "Several projects are named \"{wanted}\". Ask for one of these: {}.",
            several.iter().map(|project| in_full(project)).collect::<Vec<_>>().join(", ")
        )),
    }
}

/// The session of `open` that takes a question: one that is idle, else the one that was at work
/// last. Only a session with an inbox can.
pub fn session_to_ask(open: &[LiveProcess]) -> Option<&LiveProcess> {
    open.iter()
        .filter(|session| session.inbox.is_some())
        .max_by_key(|session| (session.is_idle(), session.status_since))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projects::ProjectGroup;

    fn project(name: &str, group: Option<&str>) -> Project {
        let mut project = Project::new(format!("/work/{name}"));
        project.group_id = group.map(str::to_owned);
        project
    }

    fn config(projects: Vec<Project>) -> ProjectsConfig {
        let group = |id: &str, name: &str| ProjectGroup { id: id.into(), name: name.into() };
        ProjectsConfig {
            projects,
            project_groups: vec![group("w", "Work"), group("h", "Home")],
            ..Default::default()
        }
    }

    fn session(pid: u32, status: &str, since: u64, inbox: bool) -> LiveProcess {
        LiveProcess {
            pid,
            session_id: format!("sid-{pid}"),
            cwd: "/work/infra".into(),
            version: None,
            status: Some(status.into()),
            status_since: Some(since),
            inbox: inbox.then(|| format!("/tmp/{pid}.sock")),
        }
    }

    fn mcp(lines: &[Value], call: impl FnMut(Call) -> Reply) -> Vec<Value> {
        let input: String = lines.iter().map(|line| format!("{line}\n")).collect();
        let mut output = Vec::new();
        serve_mcp(input.as_bytes(), &mut output, call).unwrap();
        String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn a_call_reaches_codescope_with_its_tab_and_brings_the_answer_back() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("link.json");
        listen(&link, |tab, call| Reply::done(format!("{tab}: {call:?}"))).unwrap();
        let call = Call::OpenAgent { project: "infra".into() };
        let reply = ask(&link, "7", call.clone()).unwrap();
        assert_eq!(reply, Reply::done(format!("7: {call:?}")));
    }

    #[test]
    fn a_call_without_the_token_gets_no_answer() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("link.json");
        listen(&link, |_, _| Reply::done("secret")).unwrap();
        let mut known: Link = serde_json::from_slice(&std::fs::read(&link).unwrap()).unwrap();
        known.token = "guess".into();
        std::fs::write(&link, serde_json::to_vec(&known).unwrap()).unwrap();
        assert!(ask(&link, "7", Call::ListAgents).is_err());
    }

    #[test]
    fn the_server_names_its_tools_and_says_when_to_use_them() {
        let request = |id: i64, method: &str| json!({ "jsonrpc": "2.0", "id": id, "method": method });
        let answers = mcp(
            &[
                request(1, "initialize"),
                json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
                request(2, "tools/list"),
                request(3, "resources/list"),
            ],
            |_| panic!("no tool was called"),
        );
        assert_eq!(answers.len(), 3, "a notification gets no answer");
        assert!(answers[0]["result"]["instructions"].as_str().unwrap().contains("open_agent"));
        let tools = answers[1]["result"]["tools"].as_array().unwrap();
        let names: Vec<_> = tools.iter().map(|tool| tool["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["list_agents", "open_agent"]);
        assert_eq!(answers[2]["error"]["code"], -32601);
    }

    #[test]
    fn a_tool_call_is_passed_on_and_one_it_cannot_read_is_refused() {
        let request = |name: &str, arguments: Value| {
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                    "params": { "name": name, "arguments": arguments } })
        };
        let mut calls = Vec::new();
        let answers = mcp(
            &[
                request("open_agent", json!({ "project": "infra" })),
                request("list_agents", json!({})),
                request("open_agent", json!({})),
                request("delete_agent", json!({})),
            ],
            |call| {
                calls.push(call);
                Reply::done("ok")
            },
        );
        assert_eq!(calls, [Call::OpenAgent { project: "infra".into() }, Call::ListAgents]);
        let errors: Vec<_> = answers.iter().map(|a| a["result"]["isError"].clone()).collect();
        assert_eq!(errors, [false, false, true, true]);
    }

    #[test]
    fn the_argument_is_one_word_for_the_shell() {
        assert_eq!(mcp_arg(Path::new("/a b/mcp.json")), "'--mcp-config=/a b/mcp.json'");
        let quoted = if cfg!(windows) { "'--mcp-config=/o''b'" } else { r"'--mcp-config=/o'\''b'" };
        assert_eq!(mcp_arg(Path::new("/o'b")), quoted);
    }

    #[test]
    fn a_project_is_found_by_name_in_any_case_or_with_its_group() {
        let config = config(vec![project("infra", Some("h")), project("acme-infra", Some("w"))]);
        for wanted in ["infra", " INFRA ", "home/infra"] {
            assert_eq!(find_project(&config, wanted).unwrap().name, "infra", "{wanted}");
        }
        let missing = find_project(&config, "database").unwrap_err();
        assert!(missing.contains("Home/infra, Work/acme-infra"), "{missing}");
    }

    #[test]
    fn a_name_two_projects_share_needs_the_group() {
        let config = config(vec![project("infra", Some("h")), project("infra", Some("w"))]);
        let both = find_project(&config, "infra").unwrap_err();
        assert!(both.contains("Home/infra, Work/infra"), "{both}");
        let work = find_project(&config, "Work/infra").unwrap();
        assert_eq!(work.group_id.as_deref(), Some("w"));
    }

    #[test]
    fn a_remote_shell_project_is_out_of_reach() {
        let mut remote = project("server", None);
        remote.kind = ProjectKind::RemoteShell;
        assert!(find_project(&config(vec![remote]), "server").is_err());
    }

    #[test]
    fn an_idle_session_is_asked_first_and_else_the_one_used_last() {
        let pick = |open: &[LiveProcess]| session_to_ask(open).map(|session| session.pid);
        assert_eq!(pick(&[session(1, "busy", 90, true), session(2, "idle", 10, true)]), Some(2));
        assert_eq!(pick(&[session(1, "idle", 20, true), session(2, "idle", 10, true)]), Some(1));
        assert_eq!(pick(&[session(1, "busy", 20, true), session(2, "busy", 30, true)]), Some(2));
        assert_eq!(pick(&[session(1, "idle", 20, false)]), None, "no inbox");
    }
}
