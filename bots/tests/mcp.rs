#![cfg(unix)]

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

use codescope_bots::api::AppState;
use codescope_bots::cases::{self, NewCase};
use codescope_bots::config::Repo;
use codescope_bots::db::Db;
use codescope_bots::door::{self, Wake};
use codescope_bots::policy::Policy;
use codescope_bots_proto::{CaseKind, Priority};
use serde_json::{Value, json};

fn write_repo(root: &Path) {
    let bot = root.join("bots/sentinel");
    std::fs::create_dir_all(&bot).unwrap();
    std::fs::write(
        root.join("host.json"),
        r#"{ "name": "ops", "backends": { "claude": { "auth": "subscription" } } }"#,
    )
    .unwrap();
    std::fs::write(
        root.join("owner.json"),
        r#"{ "ids": { "email": ["me@example.com"] }, "default_bot": "sentinel",
             "reach": { "order": ["codescope"] } }"#,
    )
    .unwrap();
    std::fs::write(
        bot.join("bot.json"),
        r#"{ "name": "Sentinel", "purpose": "Watches uptime.", "backend": { "agent": "claude" },
             "sandbox": { "kind": "container" }, "reach": {}, "actions": [] }"#,
    )
    .unwrap();
}

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "owner")
        .env("GIT_AUTHOR_EMAIL", "owner@example.invalid")
        .env("GIT_COMMITTER_NAME", "owner")
        .env("GIT_COMMITTER_EMAIL", "owner@example.invalid")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn run(binary_args: &[&str], socket: &Path, stdin: String) -> Vec<u8> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_codescope-bots"))
        .args(binary_args)
        .arg("--socket")
        .arg(socket)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    output.stdout
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_code_reaches_the_host_tools_through_the_hook_and_the_mcp_server() {
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join("repo");
    write_repo(&repo_dir);
    git(&repo_dir, &["init", "-q", "-b", "main"]);
    git(&repo_dir, &["add", "-A"]);
    git(&repo_dir, &["commit", "-q", "-m", "bots"]);
    let repo = Repo::load(&repo_dir).unwrap();
    let db = Db::open(&dir.path().join("host.db")).unwrap();
    let (case, wake) = db
        .write(|tx| {
            let case = cases::open(
                tx,
                &NewCase {
                    bot: "sentinel",
                    kind: CaseKind::Incident,
                    title: "api down",
                    priority: Priority::Urgent,
                    subject: "kuma:monitor/12",
                    follows: None,
                },
                1_000,
            )?;
            tx.execute(
                "INSERT INTO wakes (case_id, bot, priority, status, queued_at, started_at)
                 VALUES (?1, 'sentinel', 'urgent', 'running', 1000, 1000)",
                [case],
            )?;
            Ok((case, tx.last_insert_rowid()))
        })
        .await
        .unwrap();
    let policy = Policy::new(&repo.bots["sentinel"], &repo, &[]);
    let state = AppState::new(db, repo, Arc::new(|| 5_000));
    let socket = dir.path().join("host.sock");
    let _door = door::open(
        &socket,
        state.clone(),
        Arc::new(Wake::new(wake, case, "sentinel", policy)),
    )
    .unwrap();

    let arguments = json!({ "text": "api is in an OOM loop; reading its logs." });
    let fact = json!({ "fact": "api needs 1 GB under the Monday batch" });
    for (tool, input, call) in [
        ("mcp__host__reply", &arguments, "toolu_7"),
        ("mcp__host__remember", &fact, "toolu_8"),
    ] {
        let hook_call = json!({ "hook_event_name": "PreToolUse", "tool_name": tool,
                                "tool_input": input, "tool_use_id": call });
        let socket_path = socket.clone();
        let printed = tokio::task::spawn_blocking(move || {
            run(
                &["hook", "pre-tool-use"],
                &socket_path,
                hook_call.to_string(),
            )
        })
        .await
        .unwrap();
        let printed: Value = serde_json::from_slice(&printed).unwrap();
        assert_eq!(printed["hookSpecificOutput"]["permissionDecision"], "allow");
    }

    let session = [
        json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize",
                "params": { "protocolVersion": "2025-06-18", "capabilities": {},
                            "clientInfo": { "name": "claude-code", "version": "2" } } }),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "reply", "arguments": arguments } }),
        json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "remember", "arguments": fact } }),
    ]
    .iter()
    .map(|message| format!("{message}\n"))
    .collect::<String>();
    let socket_path = socket.clone();
    let printed = tokio::task::spawn_blocking(move || run(&["mcp"], &socket_path, session))
        .await
        .unwrap();
    let answers: Vec<Value> = String::from_utf8(printed)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(answers.len(), 4, "{answers:?}");
    assert_eq!(answers[0]["result"]["protocolVersion"], "2025-06-18");
    let listed = answers[1]["result"]["tools"].as_array().unwrap().len();
    assert_eq!(listed, codescope_bots::tools::NAMES.len());
    assert_eq!(answers[2]["result"]["isError"], false, "{}", answers[2]);
    assert_eq!(answers[3]["result"]["isError"], false, "{}", answers[3]);

    let remembered = git(&repo_dir, &["log", "-1", "--format=%an%n%s"]);
    assert_eq!(remembered, "Sentinel\nmemory(sentinel): remember in MEMORY.md\n");
    let memory = git(&repo_dir, &["show", "HEAD:bots/sentinel/MEMORY.md"]);
    let line = "- api needs 1 GB under the Monday batch · 1970-01-01 · from: c_";
    assert!(memory.starts_with(line), "{memory}");

    let timeline: Vec<Value> = state
        .db
        .read(move |conn| {
            let mut stmt =
                conn.prepare("SELECT data FROM timeline WHERE case_id = ?1 AND kind = 'message'")?;
            let rows = stmt.query_map([case], |row| row.get::<_, String>(0))?;
            Ok(rows
                .map(|row| serde_json::from_str(&row.unwrap()).unwrap())
                .collect())
        })
        .await
        .unwrap();
    assert_eq!(timeline.len(), 1);
    assert_eq!(timeline[0]["from"], "sentinel");
    assert_eq!(
        timeline[0]["text"],
        "api is in an OOM loop; reading its logs."
    );
}
