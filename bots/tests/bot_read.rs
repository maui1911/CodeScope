//! `server/bot-read`, the forced command of a server's `bot-reader` account: it runs a command
//! only when it fits the remote half of a read template, word for word.
#![cfg(unix)]

use std::path::Path;
use std::process::Command;

const READS: &str = r#"[
  { "id": "count",  "argv": ["ssh", "{host}", "echo", "{lines}"] },
  { "id": "logs",   "argv": ["ssh", "{host}", "echo", "logs", "{container}"] },
  { "id": "unit",   "argv": ["ssh", "{host}", "echo", "unit", "{unit}"] },
  { "id": "page",   "argv": ["ssh", "{host}", "echo", "{url}"] },
  { "id": "local",  "argv": ["echo", "{pattern}"] }
]"#;

/// Where python3 is, found once through the test's own PATH; `None` when it is not there.
fn python() -> Option<std::path::PathBuf> {
    let out = Command::new("sh").args(["-c", "command -v python3"]).output().ok()?;
    let path = String::from_utf8(out.stdout).ok()?;
    let path = path.trim();
    (out.status.success() && !path.is_empty()).then(|| path.into())
}

/// Runs bot-read with `command` as `SSH_ORIGINAL_COMMAND`: its exit code and what it printed.
fn run(reads: &Path, command: Option<&str>) -> (i32, String, String) {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("server/bot-read");
    let mut child = Command::new(python().unwrap());
    child.arg(script).arg(reads).env_clear().env("PATH", "/usr/bin:/bin");
    if let Some(command) = command {
        child.env("SSH_ORIGINAL_COMMAND", command);
    }
    let out = child.output().expect("python3 runs bot-read");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn a_command_runs_only_when_it_fits_a_remote_half_word_for_word() {
    if python().is_none() {
        eprintln!("no python3 here; bot-read runs on the servers, not tested on this machine");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let reads = dir.path().join("reads.json");
    std::fs::write(&reads, READS).unwrap();
    for (command, printed) in [
        ("echo 5", "5\n"),
        ("echo 1000", "1000\n"),
        ("echo 00005", "00005\n"),
        ("echo logs api-1.web", "logs api-1.web\n"),
        ("echo unit nginx@a.service", "unit nginx@a.service\n"),
    ] {
        let (code, out, err) = run(&reads, Some(command));
        assert_eq!((code, out.as_str()), (0, printed), "{command}: {err}");
    }
    for command in [
        "echo 0",
        "echo 1001",
        "echo 5;id",
        "echo 5 6",
        "echo  5",
        " echo 5",
        "echo 5 ",
        "echo\t5",
        "echo logs -rf",
        "echo logs API",
        "echo logs",
        "echo https://a.example.com",
        "echo anything",
        "cat /etc/passwd",
        "",
    ] {
        let (code, out, err) = run(&reads, Some(command));
        assert_eq!(code, 126, "{command:?} ran: {out}");
        assert!(out.is_empty() && err.starts_with("bot-read: refused: "), "{command:?}: {err}");
    }
    let (code, _, err) = run(&reads, None);
    assert_eq!(code, 126);
    assert!(err.contains("runs read commands only"), "{err}");
    let (code, _, err) = run(&dir.path().join("missing.json"), Some("echo 5"));
    assert_eq!(code, 126);
    assert!(err.contains("cannot read"), "{err}");
}

#[test]
fn a_server_may_name_the_containers_whose_logs_it_gives() {
    if python().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let reads = dir.path().join("reads.json");
    let own = r#"[{ "id": "logs-web", "argv": ["ssh", "{host}", "echo", "logs", "{lines}", "web"] }]"#;
    std::fs::write(&reads, own).unwrap();
    assert_eq!(run(&reads, Some("echo logs 5 web")).1, "logs 5 web\n");
    for other in ["echo logs 5 db", "echo logs 5 web-1", "echo logs 5"] {
        assert_eq!(run(&reads, Some(other)).0, 126, "{other}");
    }
}

#[test]
fn the_example_repos_ssh_reads_fit_bot_read() {
    let Some(python) = python() else {
        return;
    };
    let reads = Path::new(env!("CARGO_MANIFEST_DIR")).join("example-repo/reads.json");
    // `true` stands in for each program the servers have, so a fitting command exits 0.
    let dir = tempfile::tempdir().unwrap();
    for program in ["docker", "journalctl", "free", "df"] {
        std::os::unix::fs::symlink("/bin/true", dir.path().join(program)).unwrap();
    }
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("server/bot-read");
    for (command, fits) in [
        ("docker ps -a", true),
        ("docker ps", false),
        ("docker logs --tail 200 api", true),
        ("journalctl -k -n 200 --grep oom", true),
        ("free -m", true),
        ("df -h", true),
        ("docker logs --tail 200 api --follow", false),
        ("docker exec api sh", false),
        ("journalctl -k -n 200 --grep root", false),
    ] {
        let out = Command::new(&python)
            .arg(&script)
            .arg(&reads)
            .env_clear()
            .env("PATH", dir.path())
            .env("SSH_ORIGINAL_COMMAND", command)
            .output()
            .unwrap();
        assert_eq!(out.status.success(), fits, "{command}: {out:?}");
    }
}
