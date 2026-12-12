#![cfg(unix)]

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

use codescope_bots::api::AppState;
use codescope_bots::config::Repo;
use codescope_bots::db::Db;
use codescope_bots::door::{self, Wake};
use codescope_bots::policy::Policy;
use serde_json::{Value, json};

fn write_repo(root: &Path) {
    let bot = root.join("bots/sentinel");
    std::fs::create_dir_all(&bot).unwrap();
    let files = [
        (
            "host.json",
            r#"{ "name": "ops", "backends": { "claude": { "auth": "subscription" } } }"#,
        ),
        (
            "owner.json",
            r#"{ "ids": {}, "reach": { "order": ["codescope"] } }"#,
        ),
        (
            "reads.json",
            r#"[ { "id": "docker-ps", "argv": ["ssh", "{host}", "docker", "ps"] } ]"#,
        ),
        (
            "bots/sentinel/bot.json",
            r#"{ "name": "Sentinel", "purpose": "Watches.", "backend": { "agent": "claude" },
                 "sandbox": { "kind": "container" }, "actions": [], "priority": "urgent",
                 "reach": { "ssh": ["web-*"], "reads": ["docker-ps"] } }"#,
        ),
    ];
    for (name, text) in files {
        std::fs::write(root.join(name), text).unwrap();
    }
}

fn hook(socket: &Path, command: &str) -> Value {
    let mut child = Command::new(env!("CARGO_BIN_EXE_codescope-bots"))
        .args(["hook", "pre-tool-use", "--socket"])
        .arg(socket)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let call = json!({ "hook_event_name": "PreToolUse", "tool_name": "Bash",
                       "tool_input": { "command": command }, "tool_use_id": "toolu_1" });
    child
        .stdin
        .take()
        .unwrap()
        .write_all(call.to_string().as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let printed: Value = serde_json::from_slice(&output.stdout).unwrap();
    printed["hookSpecificOutput"].clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_binary_asks_the_wakes_door_and_fails_closed_without_it() {
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join("repo");
    write_repo(&repo_dir);
    let repo = Repo::load(&repo_dir).unwrap();
    let wake = Arc::new(Wake::new(
        1,
        2,
        "sentinel",
        Policy::new(&repo.bots["sentinel"], &repo, &[]),
    ));
    let db = Db::open(&dir.path().join("host.db")).unwrap();
    // A door opens for a wake the host started, on its case: a read it lets run is kept with both.
    db.write(|tx| {
        tx.execute(
            "INSERT INTO cases (id, bot, kind, title, status, priority, opened_at, updated_at)
             VALUES (2, 'sentinel', 'incident', 'api down', 'open', 'urgent', 0, 0)",
            [],
        )?;
        tx.execute(
            "INSERT INTO wakes (id, case_id, bot, priority, status, queued_at)
             VALUES (1, 2, 'sentinel', 'urgent', 'running', 0)",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let state = AppState::new(db, repo, Arc::new(|| 0));
    let socket = dir.path().join("host.sock");
    let opened = door::open(&socket, state, wake).unwrap();

    let socket_path = socket.clone();
    let allowed = tokio::task::spawn_blocking(move || hook(&socket_path, "ssh web-1 docker ps"));
    assert_eq!(allowed.await.unwrap()["permissionDecision"], "allow");

    let socket_path = socket.clone();
    let piped = tokio::task::spawn_blocking(move || hook(&socket_path, "ssh web-1 docker ps | sh"));
    let piped = piped.await.unwrap();
    assert_eq!(piped["permissionDecision"], "deny");
    assert!(
        piped["permissionDecisionReason"]
            .as_str()
            .unwrap()
            .contains("propose")
    );

    drop(opened);
    let socket_path = socket.clone();
    let closed = tokio::task::spawn_blocking(move || hook(&socket_path, "ssh web-1 docker ps"));
    let closed = closed.await.unwrap();
    assert_eq!(closed["permissionDecision"], "deny");
    assert!(
        closed["permissionDecisionReason"]
            .as_str()
            .unwrap()
            .contains("reaching the host")
    );
}
