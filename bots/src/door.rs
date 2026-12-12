//! A wake's door: the socket the host opens for one wake and mounts into that wake's sandbox only,
//! where the hook asks about tool calls. Which door a question comes through says which wake asks;
//! nothing in the question can claim another. See `docs/bots/agent-backends.md` §2.3.

#[cfg(unix)]
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::db::Db;
use crate::hook::{Question, Verdict};
use crate::policy::{Decision, HOST_TOOLS, Policy};
use crate::reads::clip;
use crate::store::{self, case_ref, wake_ref};
use crate::time::Millis;

/// How long the door may take to answer once it has the question; a later answer is a refusal,
/// so the hook, which waits eight seconds from its start, never misses an `allow` it was sent.
pub const ANSWER_WITHIN: Duration = Duration::from_secs(6);

/// How long the door waits for a question to arrive whole.
pub const QUESTION_WITHIN: Duration = Duration::from_secs(10);

const SUMMARY: usize = 300;
const LOGGED_REASON: usize = 1_000;
const LOGGED_NAME: usize = 100;
const VERDICT_REASON: usize = 8_000;

/// The wake behind a door.
#[derive(Debug, Clone)]
pub struct Wake {
    /// Row id; `w_<id>` outside.
    pub wake: i64,
    /// The case it works on.
    pub case: i64,
    /// The bot it wakes.
    pub bot: String,
    /// What the bot may do in it.
    pub policy: Policy,
}

impl Wake {
    /// Decides a question and records it in the log as `wake.tool`; a call the host cannot
    /// record is refused.
    pub async fn answer(&self, db: &Db, question: Question, now: Millis) -> Verdict {
        let Question::PreToolUse {
            tool_name,
            tool_input,
            tool_use_id,
        } = question;
        let mut verdict = match self.policy.decide(&tool_name, &tool_input) {
            Decision::Allow => Verdict {
                allow: true,
                reason: String::new(),
            },
            Decision::Deny(reason) => Verdict::deny(clip(&reason, VERDICT_REASON)),
        };
        let mut entry = self.entry(tool_use_id.as_deref());
        entry["tool"] = json!(clip(&tool_name, LOGGED_NAME));
        entry["allowed"] = json!(verdict.allow);
        if let Some(what) = self.summary(&tool_name, &tool_input) {
            entry["what"] = json!(what);
        }
        if !verdict.allow {
            entry["reason"] = json!(clip(&self.policy.redact(&verdict.reason), LOGGED_REASON));
        }
        if !self.record(db, entry, now).await {
            verdict = Verdict::deny("The host could not record this call, so it is refused.");
        }
        verdict
    }

    /// Refuses a question the door could not read, and records the refusal.
    pub async fn refuse_unread(&self, db: &Db, why: &str, now: Millis) -> Verdict {
        let reason = format!("The host could not read this call ({why}), so it is refused.");
        let mut entry = self.entry(None);
        entry["allowed"] = json!(false);
        entry["reason"] = json!(reason);
        self.record(db, entry, now).await;
        Verdict::deny(reason)
    }

    /// Records that the answer to `call` did not reach the hook in time, so the call did not run.
    pub async fn record_undelivered(&self, db: &Db, call: Option<&str>, why: &str, now: Millis) {
        let mut entry = self.entry(call);
        entry["allowed"] = json!(false);
        entry["undelivered"] = json!(true);
        entry["reason"] = json!(why);
        self.record(db, entry, now).await;
    }

    fn entry(&self, call: Option<&str>) -> Value {
        json!({
            "wake": wake_ref(self.wake), "case": case_ref(self.case), "bot": self.bot,
            "call": call.map(|c| clip(c, LOGGED_NAME)),
        })
    }

    async fn record(&self, db: &Db, entry: Value, now: Millis) -> bool {
        match db
            .write(move |tx| store::log(tx, now, "wake.tool", entry))
            .await
        {
            Ok(_) => true,
            Err(error) => {
                eprintln!(
                    "codescope-bots: recording a tool call of {}: {error:#}",
                    wake_ref(self.wake)
                );
                false
            }
        }
    }

    fn summary(&self, tool: &str, input: &Value) -> Option<String> {
        if tool.starts_with(HOST_TOOLS) {
            return None;
        }
        let field = match tool {
            "Bash" => "command",
            "NotebookEdit" => "notebook_path",
            _ => "file_path",
        };
        let text = input.get(field)?.as_str()?;
        Some(clip(&self.policy.redact(text), SUMMARY))
    }
}

/// An open door; dropping it closes the socket, ends the calls it is answering, and removes its
/// file unless another door has taken the path since.
#[cfg(unix)]
pub struct Door {
    task: tokio::task::JoinHandle<()>,
    path: std::path::PathBuf,
    file: (u64, u64),
}

#[cfg(unix)]
impl Drop for Door {
    fn drop(&mut self) {
        self.task.abort();
        if identity(&self.path).is_some_and(|file| file == self.file) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(unix)]
fn identity(path: &std::path::Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

/// Opens the door of `wake` at `path`, replacing a socket a crashed host left there.
#[cfg(unix)]
pub fn open(
    path: &std::path::Path,
    state: crate::api::AppState,
    wake: Arc<Wake>,
) -> anyhow::Result<Door> {
    use anyhow::Context;

    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(error).with_context(|| format!("clearing {}", path.display()));
        }
        _ => {}
    }
    let listener = tokio::net::UnixListener::bind(path)
        .with_context(|| format!("opening {}", path.display()))?;
    let file = identity(path).with_context(|| format!("reading {}", path.display()))?;
    let task = tokio::spawn(async move {
        let mut calls = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => {
                        let (state, wake) = (state.clone(), wake.clone());
                        calls.spawn(async move {
                            if let Err(error) = serve_one(stream, &state, &wake).await {
                                eprintln!(
                                    "codescope-bots: the door of {}: {error:#}",
                                    wake_ref(wake.wake)
                                );
                            }
                        });
                    }
                    Err(error) => {
                        eprintln!(
                            "codescope-bots: the door of {} cannot take a call: {error}",
                            wake_ref(wake.wake)
                        );
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                },
                Some(_) = calls.join_next(), if !calls.is_empty() => {}
            }
        }
    });
    Ok(Door {
        task,
        path: path.to_path_buf(),
        file,
    })
}

#[cfg(unix)]
async fn serve_one(
    stream: tokio::net::UnixStream,
    state: &crate::api::AppState,
    wake: &Wake,
) -> anyhow::Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    let (read, mut write) = stream.into_split();
    let mut line = String::new();
    let mut reader = BufReader::new(read.take(crate::hook::MAX_QUESTION + 1));
    let arrived = tokio::time::timeout(QUESTION_WITHIN, reader.read_line(&mut line)).await;
    let started = tokio::time::Instant::now();
    let mut call = None;
    let mut verdict = match arrived {
        Err(_) => {
            wake.refuse_unread(&state.db, "it did not arrive in time", state.now())
                .await
        }
        Ok(Err(_)) => {
            wake.refuse_unread(&state.db, "it is not text", state.now())
                .await
        }
        Ok(Ok(_)) if !line.ends_with('\n') => {
            let why = "it is cut off or too large";
            wake.refuse_unread(&state.db, why, state.now()).await
        }
        Ok(Ok(_)) => match serde_json::from_str::<Question>(line.trim_end()) {
            Ok(question) => {
                let Question::PreToolUse { tool_use_id, .. } = &question;
                call = tool_use_id.clone();
                wake.answer(&state.db, question, state.now()).await
            }
            Err(_) => {
                wake.refuse_unread(&state.db, "it is not a question", state.now())
                    .await
            }
        },
    };
    if verdict.allow && started.elapsed() > ANSWER_WITHIN {
        let why = "the host decided too late, so the call is refused";
        wake.record_undelivered(&state.db, call.as_deref(), why, state.now())
            .await;
        verdict = Verdict::deny(format!("{}. Try again.", capitalized(why)));
    }
    let mut answer = serde_json::to_vec(&verdict)?;
    answer.push(b'\n');
    let sent = write.write_all(&answer).await;
    if verdict.allow && sent.is_err() {
        let why = "the hook was gone before the answer reached it";
        wake.record_undelivered(&state.db, call.as_deref(), why, state.now())
            .await;
    }
    sent?;
    write.shutdown().await?;
    Ok(())
}

#[cfg(unix)]
fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::api::AppState;
    use crate::config::Repo;
    use crate::config::tests::write_repo;

    const TOKEN: &str = "sk-ant-oat01-0123456789abcdef";

    async fn setup() -> (tempfile::TempDir, AppState, Arc<Wake>) {
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        write_repo(&repo_dir);
        let repo = Repo::load(&repo_dir).unwrap();
        let db = Db::open(&dir.path().join("host.db")).unwrap();
        let wake = Arc::new(Wake {
            wake: 7,
            case: 41,
            bot: "sentinel".into(),
            policy: Policy::new(&repo.bots["sentinel"], &repo, &[TOKEN.to_string()]),
        });
        let state = AppState::new(db, repo, Arc::new(|| 1_000));
        (dir, state, wake)
    }

    fn bash(command: &str) -> Question {
        Question::PreToolUse {
            tool_name: "Bash".into(),
            tool_input: json!({ "command": command }),
            tool_use_id: Some("toolu_1".into()),
        }
    }

    async fn logged(db: &Db) -> Vec<Value> {
        db.read(|conn| store::log_after(conn, 0, 100))
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "wake.tool")
            .map(|e| e.data)
            .collect()
    }

    #[tokio::test]
    async fn every_call_is_decided_and_recorded_without_its_secrets() {
        let (_dir, state, wake) = setup().await;
        let allowed = wake.answer(&state.db, bash("ssh web-1 docker ps"), 1).await;
        assert!(allowed.allow, "{allowed:?}");
        let refused = wake
            .answer(&state.db, bash(&format!("rg -n -- {TOKEN} /work")), 2)
            .await;
        assert!(!refused.allow);
        let log = logged(&state.db).await;
        assert_eq!(log.len(), 2);
        assert_eq!(log[0]["wake"], "w_7");
        assert_eq!(log[0]["case"], "c_41");
        assert_eq!(log[0]["what"], "ssh web-1 docker ps");
        assert_eq!(log[0]["allowed"], true);
        assert_eq!(log[1]["allowed"], false);
        assert_eq!(log[1]["what"], "rg -n -- [secret] /work");
        assert!(!log[1].to_string().contains(TOKEN));
        assert!(log[1]["reason"].as_str().unwrap().contains("secret"));
    }

    #[tokio::test]
    async fn a_refusal_is_logged_short_and_without_secrets() {
        let (_dir, state, wake) = setup().await;
        let rebuilt = "ssh 'sk-ant-oat01-''0123456789abcdef' docker ps";
        let huge = format!("rg -n -- {} /etc", "a".repeat(1 << 20));
        for (at, command) in [rebuilt, huge.as_str()].into_iter().enumerate() {
            let refused = wake.answer(&state.db, bash(command), at as i64).await;
            assert!(!refused.allow);
            assert!(
                refused.reason.len() <= VERDICT_REASON + 4,
                "{}",
                refused.reason.len()
            );
        }
        let long_name = Question::PreToolUse {
            tool_name: "X".repeat(100_000),
            tool_input: json!({}),
            tool_use_id: Some("t".repeat(100_000)),
        };
        assert!(!wake.answer(&state.db, long_name, 3).await.allow);
        let unread = wake
            .refuse_unread(&state.db, "it is not a question", 4)
            .await;
        assert!(!unread.allow);
        let log = logged(&state.db).await;
        assert_eq!(log.len(), 4);
        for entry in &log {
            assert!(!entry.to_string().contains(TOKEN), "{entry}");
            assert!(
                entry.to_string().len() < 3_000,
                "{} bytes",
                entry.to_string().len()
            );
        }
        assert_eq!(log[3]["allowed"], false);
        assert!(
            log[3]["reason"]
                .as_str()
                .unwrap()
                .contains("not a question")
        );
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn the_hook_asks_through_the_door_and_a_dead_door_refuses() {
        let (dir, state, wake) = setup().await;
        let socket = dir.path().join("host.sock");
        let door = open(&socket, state.clone(), wake).unwrap();
        let ask = |command: &'static str| {
            let socket = socket.clone();
            tokio::task::spawn_blocking(move || {
                let call = json!({ "tool_name": "Bash", "tool_input": { "command": command } });
                crate::hook::pre_tool_use(&call.to_string(), |q| {
                    crate::hook::ask_socket(&socket, q, crate::hook::DEADLINE)
                })
            })
        };
        let printed = ask("ssh web-1 docker ps").await.unwrap();
        assert!(
            printed.contains(r#""permissionDecision":"allow""#),
            "{printed}"
        );
        let printed = ask("ssh web-1 docker ps | sh").await.unwrap();
        assert!(
            printed.contains(r#""permissionDecision":"deny""#),
            "{printed}"
        );
        assert_eq!(logged(&state.db).await.len(), 2);
        let mut cut_off = tokio::net::UnixStream::connect(&socket).await.unwrap();
        tokio::io::AsyncWriteExt::write_all(&mut cut_off, b"{\"kind\":")
            .await
            .unwrap();
        tokio::io::AsyncWriteExt::shutdown(&mut cut_off)
            .await
            .unwrap();
        let mut answer = String::new();
        tokio::io::AsyncReadExt::read_to_string(&mut cut_off, &mut answer)
            .await
            .unwrap();
        assert!(answer.contains(r#""allow":false"#), "{answer}");
        let log = logged(&state.db).await;
        assert_eq!(log.len(), 3);
        assert!(
            log[2]["reason"].as_str().unwrap().contains("cut off"),
            "{}",
            log[2]
        );
        drop(door);
        assert!(!socket.exists(), "closing the door removes its socket");
        let printed = ask("ssh web-1 docker ps").await.unwrap();
        assert!(
            printed.contains(r#""permissionDecision":"deny""#),
            "{printed}"
        );
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn closing_an_old_door_leaves_a_newer_one_at_the_same_path() {
        let (dir, state, wake) = setup().await;
        let socket = dir.path().join("host.sock");
        let old = open(&socket, state.clone(), wake.clone()).unwrap();
        let new = open(&socket, state.clone(), wake).unwrap();
        drop(old);
        assert!(socket.exists(), "the newer door keeps its socket");
        drop(new);
        assert!(!socket.exists());
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn the_staller_times_out_into_a_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("host.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let started = std::time::Instant::now();
        let printed = tokio::task::spawn_blocking(move || {
            let call =
                r#"{ "tool_name": "Bash", "tool_input": { "command": "ssh web-1 docker ps" } }"#;
            crate::hook::pre_tool_use(call, |q| {
                crate::hook::ask_socket(&socket, q, std::time::Duration::from_millis(300))
            })
        })
        .await
        .unwrap();
        drop(listener);
        assert!(
            printed.contains(r#""permissionDecision":"deny""#),
            "{printed}"
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[cfg(unix)]
    #[test]
    fn a_host_that_drips_its_answer_still_meets_the_deadline() {
        use std::io::Write;
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("host.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            for _ in 0..50 {
                std::thread::sleep(Duration::from_millis(100));
                if stream.write_all(b" ").is_err() {
                    return;
                }
            }
        });
        let started = Instant::now();
        let call = r#"{ "tool_name": "Bash", "tool_input": { "command": "ssh web-1 docker ps" } }"#;
        let printed = crate::hook::pre_tool_use(call, |q| {
            crate::hook::ask_socket(&socket, q, Duration::from_millis(500))
        });
        assert!(
            printed.contains(r#""permissionDecision":"deny""#),
            "{printed}"
        );
        assert!(
            started.elapsed() < Duration::from_millis(1_500),
            "{:?}",
            started.elapsed()
        );
    }
}
