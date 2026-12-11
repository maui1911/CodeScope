//! A wake's one way out of its sandbox: a `CONNECT` proxy on the wake's own socket,
//! `egress.sock`, that opens a tunnel only to the agent's API and to the hosts in the bot's
//! reach, by name, and resolves those names itself. See `security.md` §5.

use std::time::Duration;

use crate::config::BotReach;
use crate::reads;

/// The egress socket's name in a wake's folder.
pub const SOCKET_NAME: &str = "egress.sock";

/// The egress socket inside the sandbox.
pub const SOCKET: &str = "/wake/egress.sock";

/// The agent backends' API hosts, which every wake may reach on 443.
pub const API_HOSTS: [&str; 1] = ["api.anthropic.com"];

/// The longest request head the proxy reads.
pub const HEAD_MAX: usize = 8 * 1024;

/// How long a tunnel's request head and its connection out may take, each.
pub const WITHIN: Duration = Duration::from_secs(10);

/// Where one wake may open a tunnel to: host patterns, each with its one port.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Allowed {
    entries: Vec<(String, u16)>,
}

impl Allowed {
    /// The agent's API and the bot's `reach.http` on 443, its `reach.ssh` on 22.
    pub fn for_bot(reach: &BotReach) -> Self {
        let https = API_HOSTS
            .iter()
            .map(|h| h.to_string())
            .chain(reach.http.iter().cloned());
        let entries = https
            .map(|host| (host, 443))
            .chain(reach.ssh.iter().map(|host| (host.clone(), 22)))
            .collect();
        Allowed { entries }
    }

    /// Exactly `entries`: a pattern as `reads::host_matches` takes it, and a port.
    pub fn only(entries: Vec<(String, u16)>) -> Self {
        Allowed { entries }
    }

    /// Whether a tunnel to `host` on `port` is allowed; `host` must be a lowercase name.
    pub fn allows(&self, host: &str, port: u16) -> bool {
        reads::is_host_name(host)
            && self
                .entries
                .iter()
                .any(|(pattern, allowed)| *allowed == port && reads::host_matches(pattern, host))
    }
}

/// The host and port of a `CONNECT` request head; none for any other request.
pub fn target(head: &str) -> Option<(String, u16)> {
    let line = head.lines().next()?;
    let mut words = line.split(' ');
    let (Some("CONNECT"), Some(authority), Some(version), None) =
        (words.next(), words.next(), words.next(), words.next())
    else {
        return None;
    };
    if !version.starts_with("HTTP/1.") {
        return None;
    }
    let (host, port) = authority.rsplit_once(':')?;
    Some((host.to_ascii_lowercase(), port.parse().ok()?))
}

/// An open egress socket; it closes when dropped.
#[cfg(unix)]
pub struct Egress {
    task: tokio::task::JoinHandle<()>,
    path: std::path::PathBuf,
}

#[cfg(unix)]
impl Drop for Egress {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Opens the egress socket of `wake` at `path`, allowing what `allowed` allows; a refused
/// tunnel is logged as `wake.egress_refused`.
#[cfg(unix)]
pub fn open(
    path: &std::path::Path,
    allowed: Allowed,
    state: crate::api::AppState,
    wake: i64,
) -> anyhow::Result<Egress> {
    use anyhow::Context;

    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(error).with_context(|| format!("clearing {}", path.display()));
        }
        _ => {}
    }
    let listener = tokio::net::UnixListener::bind(path)
        .with_context(|| format!("opening {}", path.display()))?;
    let allowed = std::sync::Arc::new(allowed);
    let task = tokio::spawn(async move {
        let mut tunnels = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => {
                        let (allowed, state) = (allowed.clone(), state.clone());
                        tunnels.spawn(async move {
                            if let Err(error) = tunnel(stream, &allowed, &state, wake).await {
                                eprintln!(
                                    "codescope-bots: the egress of {}: {error:#}",
                                    crate::store::wake_ref(wake)
                                );
                            }
                        });
                    }
                    Err(error) => {
                        eprintln!(
                            "codescope-bots: the egress of {} cannot take a tunnel: {error}",
                            crate::store::wake_ref(wake)
                        );
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                },
                Some(_) = tunnels.join_next(), if !tunnels.is_empty() => {}
            }
        }
    });
    Ok(Egress {
        task,
        path: path.to_path_buf(),
    })
}

#[cfg(unix)]
async fn tunnel(
    mut stream: tokio::net::UnixStream,
    allowed: &Allowed,
    state: &crate::api::AppState,
    wake: i64,
) -> anyhow::Result<()> {
    use tokio::io::AsyncWriteExt;

    let Ok(head) = tokio::time::timeout(WITHIN, read_head(&mut stream)).await else {
        return Ok(());
    };
    let Some(head) = head? else {
        return Ok(());
    };
    let Some((host, port)) = target(&head) else {
        stream
            .write_all(b"HTTP/1.1 405 Method Not Allowed\r\nAllow: CONNECT\r\n\r\n")
            .await?;
        return Ok(());
    };
    if !allowed.allows(&host, port) {
        let shown = crate::reads::clip(&host, 253);
        let now = state.now();
        state
            .db
            .write(move |tx| {
                crate::store::log(
                    tx,
                    now,
                    "wake.egress_refused",
                    serde_json::json!({ "wake": crate::store::wake_ref(wake),
                                        "host": shown, "port": port }),
                )
            })
            .await?;
        stream.write_all(b"HTTP/1.1 403 Forbidden\r\n\r\n").await?;
        return Ok(());
    }
    let connected = tokio::time::timeout(
        WITHIN,
        tokio::net::TcpStream::connect((host.as_str(), port)),
    )
    .await;
    let Ok(Ok(mut out)) = connected else {
        stream
            .write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n")
            .await?;
        return Ok(());
    };
    stream
        .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
        .await?;
    let _ = tokio::io::copy_bidirectional(&mut stream, &mut out).await;
    Ok(())
}

#[cfg(unix)]
async fn read_head(stream: &mut tokio::net::UnixStream) -> anyhow::Result<Option<String>> {
    use tokio::io::AsyncReadExt;

    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= HEAD_MAX {
            anyhow::bail!("a request head over {HEAD_MAX} bytes");
        }
        if stream.read(&mut byte).await? == 0 {
            return Ok(None);
        }
        head.push(byte[0]);
    }
    Ok(Some(String::from_utf8_lossy(&head).into_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wake_reaches_the_api_and_its_reach_on_their_ports_only() {
        let reach = BotReach {
            ssh: vec!["web-*".into()],
            http: vec!["*.example.com".into()],
            reads: vec![],
        };
        let allowed = Allowed::for_bot(&reach);
        assert!(allowed.allows("api.anthropic.com", 443));
        assert!(allowed.allows("status.example.com", 443));
        assert!(allowed.allows("web-1", 22));
        assert!(!allowed.allows("api.anthropic.com", 80));
        assert!(!allowed.allows("web-1", 443));
        assert!(!allowed.allows("status.example.com", 22));
        assert!(!allowed.allows("example.org", 443));
        assert!(!allowed.allows("API.anthropic.com", 443));
        assert!(!allowed.allows("[::1]", 443));
        assert!(!allowed.allows("web-1.attacker.example", 22));
        assert!(!allowed.allows("a.status.example.com", 443));
    }

    #[test]
    fn only_a_connect_request_names_a_target() {
        assert_eq!(
            target("CONNECT API.anthropic.com:443 HTTP/1.1\r\nHost: x\r\n\r\n"),
            Some(("api.anthropic.com".into(), 443))
        );
        for head in [
            "GET http://example.com/ HTTP/1.1\r\n\r\n",
            "CONNECT example.com HTTP/1.1\r\n\r\n",
            "CONNECT example.com:443 HTTP/2\r\n\r\n",
            "CONNECT example.com:99999 HTTP/1.1\r\n\r\n",
            "CONNECT  example.com:443 HTTP/1.1\r\n\r\n",
        ] {
            assert_eq!(target(head), None, "{head:?}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_tunnel_opens_only_where_the_wake_may_go() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let echo = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = echo.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut socket, _) = echo.accept().await.unwrap();
            let mut buffer = [0u8; 4];
            socket.read_exact(&mut buffer).await.unwrap();
            socket.write_all(&buffer).await.unwrap();
        });
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::Db::open(&dir.path().join("host.db")).unwrap();
        let root = dir.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        crate::config::tests::write_repo(&root);
        let repo = crate::config::Repo::load(&root).unwrap();
        let state = crate::api::AppState::new(db, repo, std::sync::Arc::new(|| 1_000));
        let path = dir.path().join(SOCKET_NAME);
        let allowed = Allowed::only(vec![("localhost".into(), port)]);
        let _egress = open(&path, allowed, state.clone(), 7).unwrap();

        let mut stream = tokio::net::UnixStream::connect(&path).await.unwrap();
        let ask = format!("CONNECT localhost:{port} HTTP/1.1\r\nHost: localhost\r\n\r\n");
        stream.write_all(ask.as_bytes()).await.unwrap();
        let mut answer = [0u8; 39];
        stream.read_exact(&mut answer).await.unwrap();
        assert_eq!(&answer[..], b"HTTP/1.1 200 Connection established\r\n\r\n");
        stream.write_all(b"ping").await.unwrap();
        let mut echoed = [0u8; 4];
        stream.read_exact(&mut echoed).await.unwrap();
        assert_eq!(&echoed, b"ping");

        let mut stream = tokio::net::UnixStream::connect(&path).await.unwrap();
        stream
            .write_all(b"CONNECT example.org:443 HTTP/1.1\r\n\r\n")
            .await
            .unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.unwrap();
        assert_eq!(answer, "HTTP/1.1 403 Forbidden\r\n\r\n");
        let logged = state
            .db
            .read(|conn| crate::store::log_after(conn, 0, 10))
            .await
            .unwrap();
        let refused = logged
            .iter()
            .find(|e| e.kind == "wake.egress_refused")
            .unwrap();
        assert_eq!(
            refused.data,
            serde_json::json!({ "wake": "w_7", "host": "example.org", "port": 443 })
        );
    }
}
