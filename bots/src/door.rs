//! A wake's door: the socket the host opens for one wake and mounts into that wake's sandbox only,
//! where the hook asks about tool calls. Which door a question comes through says which wake asks;
//! nothing in the question can claim another. See `docs/bots/agent-backends.md` §2.3.

#[cfg(unix)]
use std::sync::Arc;

use serde_json::{Value, json};

use crate::db::Db;
use crate::hook::{Question, Verdict};
use crate::policy::{Decision, HOST_TOOLS, Policy};
use crate::store::{self, case_ref, wake_ref};
use crate::time::Millis;

const SUMMARY: usize = 300;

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
        let decision = self.policy.decide(&tool_name, &tool_input);
        let verdict = match decision {
            Decision::Allow => Verdict {
                allow: true,
                reason: String::new(),
            },
            Decision::Deny(reason) => Verdict::deny(reason),
        };
        let mut entry = json!({
            "wake": wake_ref(self.wake), "case": case_ref(self.case), "bot": self.bot,
            "tool": tool_name, "call": tool_use_id, "allowed": verdict.allow,
        });
        if let Some(what) = self.summary(&tool_name, &tool_input) {
            entry["what"] = json!(what);
        }
        if !verdict.allow {
            entry["reason"] = json!(verdict.reason);
        }
        match db
            .write(move |tx| store::log(tx, now, "wake.tool", entry))
            .await
        {
            Ok(_) => verdict,
            Err(error) => {
                eprintln!(
                    "codescope-bots: recording a tool call of {}: {error:#}",
                    wake_ref(self.wake)
                );
                Verdict::deny("The host could not record this call, so it is refused.")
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
        let redacted = self.policy.redact(text);
        let mut short: String = redacted.chars().take(SUMMARY).collect();
        if short.len() < redacted.len() {
            short.push('…');
        }
        Some(short)
    }
}

/// An open door; dropping it closes the socket and removes its file.
#[cfg(unix)]
pub struct Door {
    task: tokio::task::JoinHandle<()>,
    path: std::path::PathBuf,
}

#[cfg(unix)]
impl Drop for Door {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.path);
    }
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
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                continue;
            };
            let (state, wake) = (state.clone(), wake.clone());
            tokio::spawn(async move {
                if let Err(error) = serve_one(stream, &state, &wake).await {
                    eprintln!(
                        "codescope-bots: the door of {}: {error:#}",
                        wake_ref(wake.wake)
                    );
                }
            });
        }
    });
    Ok(Door {
        task,
        path: path.to_path_buf(),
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
    BufReader::new(read.take(crate::hook::MAX_QUESTION + 1))
        .read_line(&mut line)
        .await?;
    let verdict = if !line.ends_with('\n') {
        Verdict::deny("The host could not read this call whole, so it is refused.")
    } else {
        match serde_json::from_str::<Question>(line.trim_end()) {
            Ok(question) => wake.answer(&state.db, question, state.now()).await,
            Err(_) => Verdict::deny("The host could not read this call, so it is refused."),
        }
    };
    let mut answer = serde_json::to_vec(&verdict)?;
    answer.push(b'\n');
    write.write_all(&answer).await?;
    write.shutdown().await?;
    Ok(())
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
}
