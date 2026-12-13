//! The owner's `codescope-bots attach <bot> [case]` (`docs/bots/README.md` §5.8): the command
//! asks `serve`, over a socket in the host's run folder, for an attached session on the case;
//! `serve` starts the bot's agent interactively in a wake's sandbox, under its hook, with its
//! instructions and session, and answers with the command that joins it. The session is a
//! running wake of purpose `attach`, so no other wake starts on the case while it lasts; it ends
//! when the owner leaves, after thirty minutes without a message, or after four hours.

use serde::{Deserialize, Serialize};

/// What `attach` asks for: one JSON line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub bot: String,
    /// The case; the bot's case updated last when absent.
    pub case: Option<i64>,
}

/// What `serve` answers: one JSON line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    /// Started: `join` joins it, on the host.
    Joined { join: Vec<String>, wake: String, case: String },
    /// Not started, and why, for the owner.
    Refused { why: String },
}

/// Reads a case as the owner writes it: `41` or `c_41`.
pub fn case_of(text: &str) -> Option<i64> {
    text.strip_prefix("c_").unwrap_or(text).parse().ok().filter(|id| *id > 0)
}

#[cfg(unix)]
pub use unix::{client, listen};

#[cfg(unix)]
mod unix {
    use std::io::{BufRead, BufReader, Write};
    use std::path::Path;

    use anyhow::{Context, Result, bail};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

    use super::{Reply, Request};
    use crate::runner::{self, Host};
    use crate::store::{case_ref, wake_ref};
    use crate::wakes;

    /// Longest request line `serve` reads.
    const REQUEST_MAX: u64 = 4096;

    /// Serves attach requests on `socket` until `stopping` turns true; then ends every session,
    /// each removing its container, before it returns.
    pub async fn listen(
        host: Host,
        socket: std::path::PathBuf,
        mut stopping: tokio::sync::watch::Receiver<bool>,
    ) {
        let mut sessions = tokio::task::JoinSet::new();
        let ends = stopping.clone();
        let listener = match bind(&socket) {
            Ok(listener) => listener,
            Err(error) => {
                eprintln!("codescope-bots: no attach: {error:#}");
                return;
            }
        };
        loop {
            tokio::select! {
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => {
                        sessions.spawn(serve_one(host.clone(), stream, ends.clone()));
                    }
                    Err(error) => eprintln!("codescope-bots: attach: {error}"),
                },
                _ = stopping.wait_for(|stop| *stop) => break,
                Some(_) = sessions.join_next(), if !sessions.is_empty() => {}
            }
        }
        let _ = std::fs::remove_file(&socket);
        while sessions.join_next().await.is_some() {}
    }

    fn bind(socket: &Path) -> Result<tokio::net::UnixListener> {
        use std::os::unix::fs::PermissionsExt;

        match std::fs::remove_file(socket) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(error).with_context(|| format!("removing {}", socket.display()));
            }
            _ => {}
        }
        let listener = tokio::net::UnixListener::bind(socket)
            .with_context(|| format!("listening on {}", socket.display()))?;
        // Only the host's own user may attach: the session acts as its bots.
        std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600))?;
        Ok(listener)
    }

    async fn serve_one(
        host: Host,
        stream: tokio::net::UnixStream,
        mut stopping: tokio::sync::watch::Receiver<bool>,
    ) {
        let (read, mut write) = stream.into_split();
        let mut read = tokio::io::BufReader::new(read);
        let mut line = String::new();
        let asked = (&mut read).take(REQUEST_MAX).read_line(&mut line).await;
        let request = match asked.map(|_| serde_json::from_str::<Request>(&line)) {
            Ok(Ok(request)) => request,
            _ => {
                let why = "the request does not read".to_string();
                return answer(&mut write, &Reply::Refused { why }).await;
            }
        };
        let (repo, now) = (host.state.repo(), host.state.now());
        let started = host
            .state
            .db
            .write(move |tx| wakes::start_attach(tx, &repo, &request.bot, request.case, now))
            .await;
        let started = match started {
            Ok(started) => started,
            Err(error) => {
                let why = format!("{error:#}");
                return answer(&mut write, &Reply::Refused { why }).await;
            }
        };
        let (wake, case) = (wake_ref(started.wake), case_ref(started.case));
        let (joined_to, joined) = tokio::sync::oneshot::channel();
        // The owner's `attach` holds the socket open while it lasts.
        let gone = async move {
            let left = async {
                let mut buf = [0u8; 64];
                while matches!(read.read(&mut buf).await, Ok(read) if read > 0) {}
            };
            tokio::select! {
                _ = left => "you detached",
                _ = stopping.wait_for(|stop| *stop) => "the host stopped",
            }
        };
        let reply = async move {
            let reply = match joined.await {
                Ok(Ok(join)) => Reply::Joined { join, wake, case },
                Ok(Err(why)) => Reply::Refused { why },
                Err(_) => Reply::Refused { why: "the host stopped".into() },
            };
            answer(&mut write, &reply).await;
            write
        };
        let (ended, _write) = tokio::join!(runner::attach(&host, started, joined_to, gone), reply);
        if let Err(error) = ended {
            eprintln!("codescope-bots: ending an attached session: {error:#}");
        }
    }

    async fn answer(write: &mut tokio::net::unix::OwnedWriteHalf, reply: &Reply) {
        let mut line = serde_json::to_string(reply).unwrap_or_default();
        line.push('\n');
        let _ = write.write_all(line.as_bytes()).await;
    }

    /// `codescope-bots attach`: asks `serve` on `socket` for the session and joins it; returns
    /// the joining command's exit code.
    pub fn client(socket: &Path, request: &Request) -> Result<i32> {
        let mut stream = std::os::unix::net::UnixStream::connect(socket).with_context(|| {
            format!("no codescope-bots serve answers on {}; is it running?", socket.display())
        })?;
        let mut line = serde_json::to_string(request)?;
        line.push('\n');
        stream.write_all(line.as_bytes())?;
        let mut answer = String::new();
        BufReader::new(stream.try_clone()?).read_line(&mut answer)?;
        let (join, wake, case) = match serde_json::from_str(&answer) {
            Ok(Reply::Joined { join, wake, case }) => (join, wake, case),
            Ok(Reply::Refused { why }) => bail!("{why}"),
            Err(_) => bail!("serve did not answer; see its log"),
        };
        let Some((program, args)) = join.split_first() else {
            bail!("serve answered without a command");
        };
        eprintln!(
            "codescope-bots: attached to {} on {case} as {wake}. No other wake starts on {case} \
             while you are here; thirty minutes without a message detaches you, and four hours \
             is the most. Exit the session to leave.",
            request.bot
        );
        let status = std::process::Command::new(program)
            .args(args)
            .status()
            .with_context(|| format!("running {program}"))?;
        drop(stream);
        Ok(status.code().unwrap_or(1))
    }
}

#[cfg(test)]
mod tests {
    use codescope_bots_proto::{CaseKind, Priority};

    use super::*;
    use crate::cases::{self, NewCase};
    use crate::config::Repo;
    use crate::config::tests::write_repo;
    use crate::store::Store;
    use crate::wakes;

    fn case(store: &Store, bot: &str, subject: &str) -> i64 {
        let new = NewCase {
            bot,
            kind: CaseKind::Chat,
            title: "Disk on web-1",
            priority: Priority::Normal,
            subject,
            follows: None,
        };
        cases::open(store.conn(), &new, 1_000).unwrap()
    }

    fn setup() -> (Store, Repo, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        write_repo(dir.path());
        let repo = Repo::load(dir.path()).unwrap();
        (Store::in_memory().unwrap(), repo, dir)
    }

    #[test]
    fn an_attached_session_holds_back_the_cases_wakes_until_it_ends() {
        let (store, repo, _dir) = setup();
        let conn = store.conn();
        let older = case(&store, "sentinel", "host:chat/a");
        let newer = case(&store, "sentinel", "host:chat/b");
        let started = wakes::start_attach(conn, &repo, "sentinel", None, 2_000).unwrap();
        assert_eq!(started.case, newer, "without a case, the one updated last");
        let event = crate::router::record_host_event(
            conn,
            "e1",
            "message",
            "host:chat/b",
            crate::origin::Origin::Owner,
            serde_json::json!({}),
            3_000,
        )
        .unwrap();
        wakes::enqueue(conn, newer, "sentinel", event, None, Priority::Urgent, false, 3_000)
            .unwrap();
        let next = wakes::start_next(conn, &repo, &|_| true, 4_000).unwrap();
        assert!(next.is_none(), "no wake starts on the case while the owner is attached");
        let error = wakes::start_attach(conn, &repo, "sentinel", Some(newer), 4_000).unwrap_err();
        assert!(error.to_string().contains("runs on c_2 now"), "{error}");
        wakes::start_attach(conn, &repo, "sentinel", Some(older), 4_000).unwrap();
        wakes::end_attach(conn, started.wake, "you detached", 5_000).unwrap();
        let next = wakes::start_next(conn, &repo, &|_| true, 6_000).unwrap().unwrap();
        assert_eq!((next.case, next.events), (newer, vec![event]));
        let ended: String = conn
            .query_row("SELECT data FROM timeline WHERE kind = 'attach' ORDER BY id DESC", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(ended.contains(r#""why":"you detached""#), "{ended}");
    }

    #[test]
    fn attached_sessions_leave_the_hosts_wakes_to_other_cases() {
        let (store, repo, _dir) = setup();
        let conn = store.conn();
        let subjects = ["host:chat/a", "host:chat/b", "host:chat/c"];
        for subject in subjects.iter().take(repo.host.max_wakes) {
            let id = case(&store, "sentinel", subject);
            wakes::start_attach(conn, &repo, "sentinel", Some(id), 2_000).unwrap();
        }
        let other = case(&store, "sentinel", "host:chat/other");
        let event = crate::router::record_host_event(
            conn,
            "e1",
            "message",
            "host:chat/other",
            crate::origin::Origin::Owner,
            serde_json::json!({}),
            3_000,
        )
        .unwrap();
        wakes::enqueue(conn, other, "sentinel", event, None, Priority::Urgent, false, 3_000)
            .unwrap();
        let next = wakes::start_next(conn, &repo, &|_| true, 4_000).unwrap();
        assert_eq!(next.map(|started| started.case), Some(other));
    }

    #[test]
    fn attach_refuses_what_is_not_there_or_not_open() {
        let (store, repo, _dir) = setup();
        let conn = store.conn();
        let refused = |bot: &str, case: Option<i64>| {
            format!("{:#}", wakes::start_attach(conn, &repo, bot, case, 2_000).unwrap_err())
        };
        assert!(refused("nobody", None).contains("no bot nobody"));
        assert!(refused("sentinel", None).contains("sentinel has no open case; name one"));
        assert!(refused("sentinel", Some(9)).contains("there is no case c_9"));
        let theirs = case(&store, "host", "host:chat/x");
        assert!(refused("sentinel", Some(theirs)).contains("is host's case, not sentinel's"));
        let resolved = case(&store, "sentinel", "host:chat/y");
        cases::resolve(conn, resolved, "owner", 1_500).unwrap();
        assert!(refused("sentinel", Some(resolved)).contains("is resolved"));
    }

    #[test]
    fn a_restart_ends_an_attached_session_and_never_runs_it_as_a_wake() {
        let (store, repo, _dir) = setup();
        let conn = store.conn();
        let id = case(&store, "sentinel", "host:chat/a");
        let started = wakes::start_attach(conn, &repo, "sentinel", Some(id), 2_000).unwrap();
        let requeued = wakes::recover(conn, 3_000).unwrap();
        assert_eq!(requeued, [started.wake], "returned, so the caller stops its container");
        let sql = "SELECT status || ' ' || outcome FROM wakes WHERE id = ?1";
        let status: String = conn.query_row(sql, [started.wake], |r| r.get(0)).unwrap();
        assert_eq!(status, "finished the host restarted");
        assert!(wakes::start_next(conn, &repo, &|_| true, 4_000).unwrap().is_none());
    }

    #[test]
    fn a_case_reads_with_or_without_its_prefix() {
        assert_eq!(case_of("41"), Some(41));
        assert_eq!(case_of("c_41"), Some(41));
        assert_eq!(case_of("c_0"), None);
        assert_eq!(case_of("w_41"), None);
    }

    #[test]
    fn the_reply_reads_as_it_is_written() {
        let joined = Reply::Joined {
            join: vec!["docker".into(), "attach".into(), "x".into()],
            wake: "w_7".into(),
            case: "c_41".into(),
        };
        let line = serde_json::to_string(&joined).unwrap();
        assert!(line.starts_with(r#"{"joined":{"join":["docker""#), "{line}");
        assert_eq!(serde_json::from_str::<Reply>(&line).unwrap(), joined);
    }
}
