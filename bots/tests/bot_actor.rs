//! `server/bot-actor`, the forced command of a server's `bot-actor` account: it runs an
//! `ssh-exec` action from its own copy of the catalog, with the input the host sends on stdin.
#![cfg(unix)]

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

const ACTIONS: &str = r#"[
  { "id": "say.restart",
    "runner": { "kind": "ssh-exec", "host": "{host}", "argv": ["echo", "restart", "{container}"] },
    "input": { "host": "host", "container": "container" },
    "hosts": ["web-*"],
    "effect": "change", "policy": { "default": "ask" } },
  { "id": "say.tag",
    "runner": { "kind": "ssh-exec", "host": "web-1", "argv": ["echo", "tag", "{tag}", "{unit}"] },
    "input": { "tag": { "one_of": ["api", "web"] }, "unit": "unit" },
    "effect": "change", "policy": { "default": "ask" } },
  { "id": "say.apply",
    "runner": { "kind": "ansible", "repo": "infra", "playbook": "site.yml" },
    "effect": "change", "policy": { "default": "ask" } },
  { "id": "say.first",
    "runner": { "kind": "ssh-exec", "host": "web-1", "argv": ["{program}"] },
    "input": { "program": { "one_of": ["reboot"] } },
    "effect": "change", "policy": { "default": "ask" } }
]"#;

fn python() -> Option<std::path::PathBuf> {
    let out = Command::new("sh").args(["-c", "command -v python3"]).output().ok()?;
    let path = String::from_utf8(out.stdout).ok()?;
    let path = path.trim();
    (out.status.success() && !path.is_empty()).then(|| path.into())
}

/// Runs bot-actor for action `id` with `stdin`: its exit code and what it printed.
fn run(actions: &Path, id: Option<&str>, stdin: &str) -> (i32, String, String) {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("server/bot-actor");
    let mut command = Command::new(python().unwrap());
    command
        .arg(script)
        .arg(actions)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(id) = id {
        command.env("SSH_ORIGINAL_COMMAND", id);
    }
    let mut child = command.spawn().expect("python3 runs bot-actor");
    child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn an_action_runs_from_the_servers_own_template_with_checked_input() {
    if python().is_none() {
        eprintln!("no python3 here; bot-actor runs on the servers, not tested on this machine");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let actions = dir.path().join("actions.json");
    std::fs::write(&actions, ACTIONS).unwrap();
    let sent = |input: &str, argv: &str| format!(r#"{{"input": {input}, "argv": {argv}}}"#);
    for (id, input, argv, printed) in [
        (
            "say.restart",
            r#"{"host": "web-1", "container": "api"}"#,
            r#"["echo", "restart", "api"]"#,
            "restart api\n",
        ),
        (
            "say.tag",
            r#"{"tag": "web", "unit": "nginx.service"}"#,
            r#"["echo", "tag", "web", "nginx.service"]"#,
            "tag web nginx.service\n",
        ),
    ] {
        let (code, out, err) = run(&actions, Some(id), &sent(input, argv));
        assert_eq!((code, out.as_str()), (0, printed), "{id} {input}: {err}");
        assert_eq!(err, format!("bot-actor: running {id}\n"), "the host's sign it started");
    }
    for (id, input, says) in [
        (None, "{}", "runs actions only"),
        (Some("echo restart api"), "{}", "runs actions only"),
        (Some("say.nothing"), "{}", "is not one action"),
        (Some("say.apply"), "{}", "does not run over ssh-exec"),
        (Some("say.first"), r#"{"program": "reboot"}"#, "the program is always fixed"),
        (Some("say.restart"), "[]", "not one JSON object"),
        (Some("say.restart"), r#"{"host": "web-1"}"#, "got other names"),
        (
            Some("say.restart"),
            r#"{"host": "web-1", "container": "api", "x": "1"}"#,
            "got other names",
        ),
        (Some("say.restart"), r#"{"host": "db-1", "container": "api"}"#, "hosts name"),
        (Some("say.restart"), r#"{"host": "web-1:db-1", "container": "api"}"#, "not a host name"),
        (Some("say.restart"), r#"{"host": "web-1", "container": "--all"}"#, "read as a flag"),
        (Some("say.restart"), r#"{"host": "web-1", "container": "a;b"}"#, "not a container name"),
        (Some("say.restart"), r#"{"host": "web-1", "container": 5}"#, "not a string"),
        (Some("say.tag"), r#"{"tag": "db", "unit": "nginx.service"}"#, "not one of the words"),
    ] {
        let (code, out, err) = run(&actions, id, &sent(input, r#"["echo", "restart", "api"]"#));
        assert_eq!((code, out.as_str()), (126, ""), "{id:?} {input}: {err}");
        assert!(err.starts_with("bot-actor: refused: "), "{err}");
        assert!(err.contains(says), "{id:?} {input}: {err}");
    }
    for (stdin, says) in [
        ("", "stdin is not one JSON object"),
        (r#"{"host": "web-1", "container": "api"}"#, "of input and argv"),
        (
            r#"{"input": {"host": "web-1", "container": "api"}, "argv": "echo restart api"}"#,
            "not a list of words",
        ),
        (
            concat!(
                r#"{"input": {"host": "web-1", "container": "api"}, "#,
                r#""argv": ["echo", "restart", "web"]}"#
            ),
            "the catalogs differ, so nothing ran",
        ),
        (
            concat!(
                r#"{"input": {"host": "web-1", "container": "api"}, "#,
                r#""argv": ["docker", "restart", "api"]}"#
            ),
            "the catalogs differ, so nothing ran",
        ),
    ] {
        let (code, out, err) = run(&actions, Some("say.restart"), stdin);
        assert_eq!((code, out.as_str()), (126, ""), "{stdin}: {err}");
        assert!(err.contains(says), "{stdin}: {err}");
    }
}
